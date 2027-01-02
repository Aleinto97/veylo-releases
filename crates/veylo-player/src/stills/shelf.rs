//! The stills a host shows beside the film: made on threads of their own, those wanted most first.
//!
//! One takes a television more than a second, and nobody waits that long to choose a place. So
//! while nothing is wanted they are made ahead ([`Stills::prepare`]): one at a time, with rests in
//! between, of what the film has loaded anyway. They are kept packed and are there in a moment.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use veylo_base::log;

use super::KeyPictures;
use crate::demux::keys::{KeyIndex, KeyReader};
use crate::io::film::Place;
use crate::io::http::{Blocks, SideNotes};
use crate::io::HttpStatsHandle;
use crate::{Result, VideoFrame, VideoTrackInfo};

/// With fewer key pictures than this a film cannot be looked through, nor with an index that names
/// one in more than so many seconds, or none in its last tenth.
const FEWEST: usize = 4;
const SPARSE: f64 = 30.0;
/// Stills read at once over a good line: a server takes a while to answer, most of it waiting.
const READS: usize = 5;
/// The line has room for one more read with each so many bytes in a second.
const PER_READ: u64 = 1 << 19;
/// Threads at most: those that still read what nobody wants any more hold nobody up.
const THREADS: usize = 8;
/// How long a thread without work stays.
const REST: Duration = Duration::from_secs(8);
/// How long a still that could not be read is left alone, and at most, when
/// those made ahead fail one after the other: each time twice as long.
const RETRY: Duration = Duration::from_secs(4);
const LONGEST_RETRY: Duration = Duration::from_secs(300);
/// This many of them in a row, and none is made ahead any more: the server
/// allows the film no second connection, and blocks who asks on and on.
const NOT_AHEAD: u32 = 6;
/// This many that cannot be made, or this many that cannot be read, and none that could: the film
/// has none for us.
const HOPELESS: u32 = 3;
const UNREADABLE: u32 = 6;
/// The stills whose bytes are kept, for the film to go on from.
const BYTES_KEPT: usize = 4;
/// After one made ahead a thread rests so many times as long as that took, after the first few of
/// them hardly.
const REST_AFTER: f32 = 1.5;
const FIRST: usize = 10;
const REST_AFTER_FIRST: f32 = 0.25;
/// What may be loaded for stills made ahead, but for the most useful ones: this part of the film,
/// within these bounds.
const NEAREST: usize = 6;
const PART_LOADED: u64 = 250;
const LEAST_LOADED: u64 = 24 << 20;
const MOST_LOADED: u64 = 96 << 20;

/// The film as a maker of stills needs it; see [`crate::engine::PlayerHandle::still_source`].
#[derive(Clone)]
pub struct StillSource(Arc<Film>);

/// A bar tells no more places apart than this, and nobody misses more seconds than that.
const PLACES: f64 = 600.;
const MISSED: f64 = 8.;
/// [`StillSource::about`].
fn about(times: &[f64], secs: f64, length: f64, good: impl Fn(f64) -> bool) -> Option<f64> {
    let far = (length / PLACES).min(MISSED);
    if !(far > 0. && secs.is_finite()) {
        return None;
    }
    let from = times.partition_point(|t| *t < secs - far);
    let to = times.partition_point(|t| *t <= secs + far / 2.).max(from);
    let away = |t: f64| if t > secs { (t - secs) * 2. } else { secs - t };
    let there = times[from..to].iter().copied().filter(|t| good(*t));
    there.min_by(|a, b| away(*a).total_cmp(&away(*b)))
}
struct Film {
    track: VideoTrackInfo,
    keys: Arc<KeyIndex>,
    file: Place,
    /// What a key picture of it takes, as far as seen.
    usual: AtomicU64,
}

impl StillSource {
    /// `None` where its stills cannot be made.
    pub(crate) fn new(
        track: &VideoTrackInfo,
        keys: KeyIndex,
        http: Option<&HttpStatsHandle>,
        path: Option<PathBuf>,
    ) -> Option<Self> {
        let turned = track.rotation_deg % 360 != 0;
        let (count, last) = (keys.times.len(), *keys.times.last()?);
        let whole = track.duration_secs - last <= (track.duration_secs * 0.1).max(SPARSE);
        if count < FEWEST || last > count as f64 * SPARSE || !whole || turned {
            return None;
        }
        if !KeyPictures::new(track).ok()?.possible() {
            return None;
        }
        let (file, len) = match http {
            Some(http) => (Place::Http(http.clone()), http.content_length()),
            None => (Place::Local(path?), 0),
        };
        // What a tenth of a second takes, to begin with: some three average pictures.
        let per_sec = len as f64 / track.duration_secs.max(60.0);
        let usual = ((per_sec * 0.12) as u64).clamp(1 << 18, 1 << 20);
        Some(Self(Arc::new(Film {
            track: track.clone(),
            keys: Arc::new(keys),
            file,
            usual: AtomicU64::new(usual),
        })))
    }
    /// When the key pictures are shown (seconds, rising).
    pub fn times(&self) -> &[f64] {
        &self.0.keys.times
    }
    /// The last key picture no later than `secs`, by its number.
    pub fn before(&self, secs: f64) -> usize {
        let after = self.times().partition_point(|t| *t <= secs + 0.001);
        after.saturating_sub(1)
    }
    /// The key picture nearest to `secs`, for somebody who only meant somewhere there: a film goes
    /// on from one at once, and from a place between two only once all from the one before it has
    /// come and was decoded. No further away than a bar tells from this place, and rather before it
    /// than after; only one that is `good`.
    pub fn about(&self, secs: f64, length: f64, good: impl Fn(f64) -> bool) -> Option<f64> {
        about(self.times(), secs, length, good)
    }
    /// Makes one still by itself, `width` columns or so, on the caller's thread, which waits for
    /// it. The film may be closed by then: what it still has at hand is used, the rest is read.
    pub fn make(&self, i: usize, width: usize) -> Result<VideoFrame> {
        let mut maker = Maker::new(&self.0, true)?;
        let (packet, _) = maker.read(i)?;
        let made = AssertUnwindSafe(|| maker.pictures.small(&packet, width));
        std::panic::catch_unwind(made)
            .unwrap_or_else(|_| Err(crate::PlayerError::Bitstream("a broken key picture".into())))
    }
}

/// Reads and makes the stills of one thread.
struct Maker {
    film: Arc<Film>,
    reader: KeyReader,
    notes: Option<Arc<SideNotes>>,
    pictures: KeyPictures,
}
impl Maker {
    /// `alone`: it goes on when the film is closed.
    fn new(film: &Arc<Film>, alone: bool) -> Result<Self> {
        let (reader, notes) = film.file.open(alone)?;
        Ok(Self {
            film: film.clone(),
            reader: KeyReader::open(film.keys.clone(), reader)?,
            notes,
            pictures: KeyPictures::new(&film.track)?,
        })
    }
    fn read(&mut self, i: usize) -> Result<(Vec<u8>, Blocks)> {
        let usual = &self.film.usual;
        if let Some(notes) = &self.notes {
            let (bytes, exactly) = self.film.keys.bytes(i);
            let guess = usual.load(Ordering::Relaxed).max(1 << 17);
            notes.expect(if exactly { bytes } else { bytes.min(guess) });
        }
        let packet = self.reader.packet(i)?;
        // Rather a little too much than a second request.
        let (was, now) = (usual.load(Ordering::Relaxed), packet.len() as u64 * 5 / 4);
        usual.store(now.max((was * 3 + now) / 4), Ordering::Relaxed);
        let blocks = self.notes.as_ref().map(|n| n.take_used());
        Ok((packet, blocks.unwrap_or_default()))
    }
}

/// What became of a still that was wanted.
enum Made<T> {
    Here(Arc<T>),
    Refused,
    /// Not read, then.
    Unread(Instant),
}

/// One to be made before anybody asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Soon {
    pub still: usize,
    /// It is worth loading by itself. Else it is made once the film has loaded what it is made of.
    pub load: bool,
}
type Packed = Arc<[u8]>;

struct State<T> {
    /// The one looked at, or where the film is.
    middle: usize,
    /// The most wanted first.
    wanted: Vec<usize>,
    doing: Vec<usize>,
    /// Those of them that are read and wait to be made, and how many are being made.
    read: Vec<usize>,
    making: usize,
    /// The last one used last.
    made: Vec<(usize, Made<T>)>,
    bytes: Vec<(usize, Blocks)>,
    /// Those to be made ahead, the most useful first, and those of them passed over for now.
    soon: Vec<Soon>,
    passed: Vec<usize>,
    /// Those nobody can make, and those that found no place once they were
    /// made: not before the film has moved on.
    never: Vec<usize>,
    no_place: Vec<usize>,
    /// One is being made ahead, and the next one not before then.
    ahead: bool,
    not_before: Option<Instant>,
    /// The film stands, and minds nothing.
    calm: bool,
    /// What was made, small, the bytes it takes and may take; what was loaded for those made
    /// ahead.
    packed: BTreeMap<usize, Packed>,
    weighs: usize,
    most: usize,
    loaded: u64,
    threads: usize,
    here: u32,
    refused: u32,
    unread: u32,
    /// Those made ahead that could not be read, one after the other.
    unread_ahead: u32,
    gone: bool,
}
enum Job {
    Wanted(usize),
    /// And its rank among those to be made ahead.
    Ahead(Soon, usize),
}
impl<T> State<T> {
    /// The next one to be made ahead: nobody looks at any now, and there is room for it.
    fn next_ahead(&self) -> Option<(Soon, usize)> {
        if self.ahead || !self.wanted.is_empty() {
            return None;
        }
        let open = |s: &Soon| {
            let i = s.still;
            let settled = [&self.passed, &self.never, &self.no_place, &self.doing];
            !(self.packed.contains_key(&i) || settled.iter().any(|v| v.contains(&i)))
        };
        let mut ranked = self.soon.iter().copied().zip(0..);
        let next = ranked.find(|(s, _)| open(s))?;
        let one = self.weighs / self.packed.len().max(1);
        let room = self.weighs + one <= self.most;
        let less_use = || {
            self.least_useful()
                .is_some_and(|i| self.use_of(i).0 > next.1)
        };
        (room || less_use()).then_some(next)
    }
    /// The less, the greater: its rank among those to be made ahead, and after all of these how
    /// far away it is.
    fn use_of(&self, i: usize) -> (usize, usize) {
        let rank = self.soon.iter().position(|s| s.still == i);
        (rank.unwrap_or(usize::MAX), i.abs_diff(self.middle))
    }
    fn least_useful(&self) -> Option<usize> {
        self.packed.keys().copied().max_by_key(|i| self.use_of(*i))
    }
    fn put_away(&mut self, i: usize, packed: Packed) {
        self.weighs += packed.len();
        let old = self.packed.insert(i, packed);
        self.weighs -= old.map_or(0, |o| o.len());
        while self.weighs > self.most {
            let Some(least) = self.least_useful() else {
                break;
            };
            self.weighs -= self.packed.remove(&least).map_or(0, |g| g.len());
            if least == i {
                self.no_place.push(i);
            }
        }
    }
    fn next(&self) -> Option<usize> {
        let free = |i: &usize| {
            let settled = self
                .made
                .iter()
                .find(|m| m.0 == *i)
                .is_some_and(|m| match &m.1 {
                    Made::Unread(at) => at.elapsed() < RETRY,
                    _ => true,
                });
            !settled && !self.doing.contains(i)
        };
        self.wanted.iter().copied().find(free)
    }
}

type Make<T> = Box<dyn Fn(&VideoFrame) -> T + Send + Sync>;
struct Shared<T> {
    film: Arc<Film>,
    make: Make<T>,
    ready: Box<dyn Fn() + Send + Sync>,
    /// Columns of a still, about.
    width: usize,
    /// Stills kept.
    keep: usize,
    pack: Option<Pack<T>>,
    state: Mutex<State<T>>,
    work: Condvar,
}
impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// How a host wants its stills.
pub struct Wish<T> {
    /// Columns of a still, about.
    pub width: usize,
    /// Stills kept.
    pub keep: usize,
    /// Turns one into what the host keeps, on the thread that made it.
    pub make: Make<T>,
    /// Another one is here (or will never be).
    pub ready: Box<dyn Fn() + Send + Sync>,
    /// How they are kept that are made ahead; without it none is.
    pub pack: Option<Pack<T>>,
}
type Fold<T> = Box<dyn Fn(&T) -> Option<Vec<u8>> + Send + Sync>;
type Unfold<T> = Box<dyn Fn(&[u8]) -> Option<T> + Send + Sync>;
/// How a still is kept until somebody looks at it.
pub struct Pack<T> {
    pub pack: Fold<T>,
    pub unpack: Unfold<T>,
    /// Bytes they may take together.
    pub most: usize,
}

/// The stills of a film, as `T`. Dropping it lets its threads go.
pub struct Stills<T: Send + Sync + 'static>(Arc<Shared<T>>);

impl<T: Send + Sync + 'static> Stills<T> {
    pub fn new(source: &StillSource, wish: Wish<T>) -> Self {
        Self(Arc::new(Shared {
            film: source.0.clone(),
            make: wish.make,
            ready: wish.ready,
            width: wish.width,
            keep: wish.keep.max(1),
            state: Mutex::new(State {
                middle: 0,
                wanted: Vec::new(),
                doing: Vec::new(),
                read: Vec::new(),
                making: 0,
                made: Vec::new(),
                bytes: Vec::new(),
                soon: Vec::new(),
                passed: Vec::new(),
                never: Vec::new(),
                no_place: Vec::new(),
                ahead: false,
                not_before: None,
                calm: false,
                packed: BTreeMap::new(),
                weighs: 0,
                most: wish.pack.as_ref().map_or(0, |p| p.most),
                loaded: 0,
                threads: 0,
                here: 0,
                refused: 0,
                unread: 0,
                unread_ahead: 0,
                gone: false,
            }),
            pack: wish.pack,
            work: Condvar::new(),
        }))
    }

    /// When the key pictures are shown (seconds, rising); their places here are their numbers.
    pub fn times(&self) -> &[f64] {
        &self.0.film.keys.times
    }

    /// The stills missing around `middle`, the one looked at, the most wanted first; what was asked
    /// for before and has not begun is forgotten.
    pub fn want(&self, middle: usize, which: &[usize]) {
        let count = self.times().len();
        let mut st = self.0.lock();
        st.middle = middle;
        if st.wanted == which && st.next().is_none() {
            return;
        }
        st.wanted.clear();
        st.wanted.extend(which.iter().filter(|i| **i < count));
        let open = {
            let made = |i: &&usize| !st.made.iter().any(|m| m.0 == **i);
            st.wanted.iter().filter(made).count()
        };
        let stale = st.doing.iter().filter(|i| !st.wanted.contains(i)).count();
        let most = (self.0.film.reads().min(open) + stale).min(THREADS);
        self.0.staff(&mut st, most);
        drop(st);
        self.0.work.notify_all();
    }

    /// Those worth having before anybody asks, the most useful first; `middle`: where the film is.
    /// They are made one at a time while nothing is wanted, with rests in between unless the film
    /// is `calm`: it stands. To be told again every second or two, as the film goes on.
    pub fn prepare(&self, middle: usize, soon: Vec<Soon>, calm: bool) {
        if self.0.pack.is_none() {
            return;
        }
        let mut st = self.0.lock();
        if st.wanted.is_empty() && st.middle != middle {
            st.middle = middle;
            st.no_place.clear();
        }
        st.soon = soon;
        st.passed.clear();
        st.calm = calm;
        if calm && st.unread_ahead == 0 {
            st.not_before = None;
        }
        if st.next_ahead().is_some() {
            let one = st.threads.max(1);
            self.0.staff(&mut st, one);
        }
        drop(st);
        self.0.work.notify_all();
    }

    /// The still no further than `secs` from `i` that is there in a moment, `i` itself if it is.
    pub fn at_hand(&self, i: usize, secs: f64) -> Option<usize> {
        let st = self.0.lock();
        let of = |k: usize| (self.times()[k] - self.times()[i]).abs();
        let before = st.packed.range(..=i).next_back();
        let after = st.packed.range(i..).next();
        let near = [before, after].into_iter().flatten().map(|(k, _)| *k);
        near.min_by(|a, b| of(*a).total_cmp(&of(*b)))
            .filter(|k| of(*k) <= secs)
    }

    /// Still `i`, once it is here.
    pub fn get(&self, i: usize) -> Option<Arc<T>> {
        let mut st = self.0.lock();
        let at = st.made.iter().position(|m| m.0 == i)?;
        let Made::Here(still) = &st.made[at].1 else {
            return None;
        };
        let still = still.clone();
        let last = st.made.remove(at);
        st.made.push(last);
        Some(still)
    }

    /// Whether none of this film's can be made, which only trying tells.
    pub fn hopeless(&self) -> bool {
        let st = self.0.lock();
        st.here == 0 && (st.refused >= HOPELESS || st.unread >= UNREADABLE)
    }

    /// The film stands still while they are looked at (`on`): its own loading gives way to theirs,
    /// until [`Self::go_to`] or [`Self::rest`].
    pub fn film_waits(&self, on: bool) {
        if let Place::Http(http) = &self.0.film.file {
            http.give_way(on);
        }
    }

    /// The film goes to key picture `i` now: it begins there with what was read for the still.
    /// Nothing else is kept.
    pub fn go_to(&self, i: usize) {
        let mut st = self.0.lock();
        let bytes = std::mem::take(&mut st.bytes);
        drop(st);
        let read = bytes.into_iter().find(|b| b.0 == i);
        if let (Place::Http(http), Some((_, blocks))) = (&self.0.film.file, read) {
            http.hand_over(blocks);
        }
        self.rest();
    }

    /// Nobody looks at them now: nothing more is made, and what is kept goes.
    pub fn rest(&self) {
        {
            let mut st = self.0.lock();
            st.wanted.clear();
            st.made.clear();
            st.bytes.clear();
        }
        // Those that wait for their turn have waited in vain.
        self.0.work.notify_all();
        self.film_waits(false);
    }
}
impl<T: Send + Sync + 'static> Drop for Stills<T> {
    fn drop(&mut self) {
        self.0.lock().gone = true;
        self.0.work.notify_all();
        self.film_waits(false);
    }
}

impl<T: Send + Sync + 'static> Shared<T> {
    /// Sees to it that `most` threads are there.
    fn staff(self: &Arc<Self>, st: &mut State<T>, most: usize) {
        while st.threads < most {
            let shared = self.clone();
            let thread = std::thread::Builder::new()
                .name("veylo-stills".into())
                .spawn(move || work(&shared));
            if thread.is_err() {
                break;
            }
            st.threads += 1;
        }
    }
}

impl Film {
    /// Whether the film has loaded what picture `i` is made of, as far as can be told.
    fn has_loaded(&self, i: usize) -> bool {
        let Place::Http(http) = &self.file else {
            return true;
        };
        let (most, exactly) = self.keys.bytes(i);
        let usual = self.usual.load(Ordering::Relaxed);
        let bytes = if exactly { most } else { most.min(usual) };
        let from = self.keys.place(i);
        http.at_hand(from..from + bytes.max(1))
    }
    /// What may be loaded for those made ahead, in all.
    fn allowance(&self) -> u64 {
        match &self.file {
            Place::Http(http) => {
                (http.content_length() / PART_LOADED).clamp(LEAST_LOADED, MOST_LOADED)
            }
            Place::Local(_) => u64::MAX,
        }
    }
    /// Stills to read at once: over a slow line fewer, or none would arrive for long.
    fn reads(&self) -> usize {
        match &self.file {
            Place::Local(_) => makers(),
            Place::Http(http) => match http.stats().throughput_bps {
                0 => 3,
                per_sec => usize::try_from(per_sec / PER_READ).map_or(READS, |n| n.clamp(2, READS)),
            },
        }
    }
}

/// Stills made at once: the film may be playing beside them.
fn makers() -> usize {
    match std::thread::available_parallelism().map_or(1, |n| n.get()) {
        0..=2 => 1,
        3..=5 => 2,
        _ => 3,
    }
}

/// The calling thread goes behind the film's own.
pub fn step_back() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let _ = veylo_base::unix::step(10);
    #[cfg(target_os = "macos")]
    veylo_base::unix::step_back();
    #[cfg(windows)]
    {
        use crate::system_windows::{GetCurrentThread, SetThreadPriority};
        const THREAD_PRIORITY_LOWEST: i32 = -2;
        // SAFETY: the calling thread's own handle, which nobody closes.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
    }
}

fn work<T: Send + Sync + 'static>(shared: &Shared<T>) {
    step_back();
    let mut maker = None;
    while let Some(job) = next(shared) {
        let i = match job {
            Job::Wanted(i) => i,
            Job::Ahead(soon, rank) => {
                make_ahead(shared, &mut maker, soon, rank);
                continue;
            }
        };
        // A picture so broken that a decoder of ours fails on it is one that cannot be made.
        let made = AssertUnwindSafe(|| one(shared, &mut maker, i));
        let still = std::panic::catch_unwind(made).unwrap_or_else(|_| {
            maker = None;
            Some((Made::Refused, Vec::new()))
        });
        let mut st = shared.lock();
        st.doing.retain(|d| *d != i);
        st.made.retain(|m| m.0 != i);
        let mut fresh = None;
        match still {
            Some((made, blocks)) => {
                match &made {
                    Made::Here(still) => {
                        st.here += 1;
                        fresh = (!st.packed.contains_key(&i)).then(|| still.clone());
                    }
                    Made::Refused => st.refused += 1,
                    Made::Unread(_) => st.unread += 1,
                }
                st.made.push((i, made));
                if !blocks.is_empty() {
                    st.bytes.push((i, blocks));
                }
            }
            // Nobody waits for it any more.
            None => continue,
        }
        if st.made.len() > shared.keep {
            // Those wanted stay.
            let old = st.made.iter().position(|m| !st.wanted.contains(&m.0));
            if let Some(old) = old {
                st.made.remove(old);
            }
        }
        if st.bytes.len() > BYTES_KEPT {
            let far = |n: &usize| st.bytes[*n].0.abs_diff(st.middle);
            if let Some(farthest) = (0..st.bytes.len()).max_by_key(far) {
                st.bytes.swap_remove(farthest);
            }
        }
        drop(st);
        (shared.ready)();
        // Whoever comes back to it has it at once.
        if let (Some(still), Some(pack)) = (fresh, &shared.pack) {
            if let Some(packed) = (pack.pack)(&still) {
                shared.lock().put_away(i, packed.into());
            }
        }
    }
}

/// The next still to make; `None` when the thread is no longer needed.
fn next<T>(shared: &Shared<T>) -> Option<Job> {
    let mut st = shared.lock();
    let since = Instant::now();
    loop {
        if let Some(i) = st.next().filter(|_| !st.gone) {
            st.doing.push(i);
            return Some(Job::Wanted(i));
        }
        let mut left = REST.saturating_sub(since.elapsed());
        if st.gone || left.is_zero() {
            st.threads -= 1;
            return None;
        }
        if let Some((soon, rank)) = st.next_ahead() {
            let rest = st
                .not_before
                .map(|t| t.saturating_duration_since(Instant::now()));
            match rest.filter(|r| !r.is_zero()) {
                Some(rest) => left = left.min(rest),
                None => {
                    st.ahead = true;
                    st.doing.push(soon.still);
                    return Some(Job::Ahead(soon, rank));
                }
            }
        }
        let waited = shared.work.wait_timeout(st, left);
        st = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// What became of one that was to be made ahead.
enum Early {
    Made(Packed),
    /// The film has not loaded it yet, or it could not be read now.
    NotYet,
    Unread,
    /// No decoder of ours makes it.
    Never,
}

/// Makes one before anybody asks for it.
fn early<T>(shared: &Shared<T>, maker: &mut Option<Maker>, i: usize, load: bool) -> Early {
    let Some(pack) = shared.pack.as_ref().filter(|_| load) else {
        return Early::NotYet;
    };
    if maker.is_none() {
        *maker = Maker::new(&shared.film, false).ok();
    }
    let Some(maker) = maker.as_mut() else {
        return Early::Unread;
    };
    let Ok((packet, _)) = maker.read(i) else {
        return Early::Unread;
    };
    let made = maker.pictures.small(&packet, shared.width);
    let packed = made.ok().and_then(|f| (pack.pack)(&(shared.make)(&f)));
    packed.map_or(Early::Never, |p| Early::Made(p.into()))
}

/// The thread's part of it: it is put away, and the thread rests.
fn make_ahead<T>(shared: &Shared<T>, maker: &mut Option<Maker>, soon: Soon, rank: usize) {
    let i = soon.still;
    let here = shared.film.has_loaded(i);
    let within = {
        let st = shared.lock();
        let room = rank < NEAREST || st.loaded < shared.film.allowance();
        room && st.unread_ahead < NOT_AHEAD
    };
    let load = here || soon.load && within;
    let began = Instant::now();
    let made = std::panic::catch_unwind(AssertUnwindSafe(|| early(shared, maker, i, load)));
    let made = made.unwrap_or_else(|_| {
        *maker = None;
        Early::Never
    });
    let took = began.elapsed();
    let notes = maker.as_ref().and_then(|m| m.notes.as_ref());
    let loaded = notes.map_or(0, |n| n.take_loaded());
    let mut st = shared.lock();
    st.doing.retain(|d| *d != i);
    st.ahead = false;
    st.loaded += loaded;
    let rest = match made {
        Early::Made(packed) => {
            log::debug!(
                "still {i} ahead: {} KB in {} ms",
                packed.len() / 1024,
                took.as_millis()
            );
            st.here += 1;
            if !here {
                st.unread_ahead = 0;
            }
            st.put_away(i, packed);
            took.mul_f32(if rank < FIRST {
                REST_AFTER_FIRST
            } else {
                REST_AFTER
            })
        }
        Early::NotYet => {
            st.passed.push(i);
            Duration::ZERO
        }
        Early::Unread => {
            st.passed.push(i);
            let longer = RETRY * (1 << st.unread_ahead.min(8));
            st.unread_ahead += 1;
            longer.min(LONGEST_RETRY)
        }
        Early::Never => {
            log::debug!("still {i} cannot be made");
            st.refused += 1;
            st.never.push(i);
            took
        }
    };
    // (While the film stands nothing is in the way of the next, but for a
    // server that does not want to be asked.)
    let waits = !st.calm || st.unread_ahead > 0;
    st.not_before = waits.then(|| Instant::now() + rest);
    drop(st);
    shared.work.notify_all();
}

/// While it lives a still is being made.
struct Turn<'a, T>(&'a Shared<T>);
impl<T> Drop for Turn<'_, T> {
    fn drop(&mut self) {
        self.0.lock().making -= 1;
        self.0.work.notify_all();
    }
}
/// Waits until still `i`, read by now, may be made: a few at a time, the most wanted first.
/// `None`: nobody wants it any more.
fn turn<T>(shared: &Shared<T>, i: usize) -> Option<Turn<'_, T>> {
    let mut st = shared.lock();
    st.read.push(i);
    loop {
        let first = st.wanted.iter().find(|w| st.read.contains(w)).copied();
        if st.gone || !st.wanted.contains(&i) {
            st.read.retain(|r| *r != i);
            return None;
        }
        if first == Some(i) && st.making < makers() {
            st.read.retain(|r| *r != i);
            st.making += 1;
            // (Nowhere else: it gives back, when it goes, what was taken here.)
            return Some(Turn(shared));
        }
        st = shared.work.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

/// Reads and makes one. `None`: it was no longer wanted once it had been read.
fn one<T>(shared: &Shared<T>, maker: &mut Option<Maker>, i: usize) -> Option<(Made<T>, Blocks)> {
    let packed = shared.lock().packed.get(&i).cloned();
    if let (Some(packed), Some(pack)) = (packed, &shared.pack) {
        if let Some(still) = (pack.unpack)(&packed) {
            return Some((Made::Here(Arc::new(still)), Vec::new()));
        }
        let mut st = shared.lock();
        st.weighs -= st.packed.remove(&i).map_or(0, |p| p.len());
    }
    let unread = |e| {
        log::debug!("still {i} not read: {e}");
        Some((Made::Unread(Instant::now()), Vec::new()))
    };
    if maker.is_none() {
        match Maker::new(&shared.film, false) {
            Ok(m) => *maker = Some(m),
            Err(e) => return unread(e),
        }
    }
    let maker = maker.as_mut()?;
    let began = Instant::now();
    let (packet, blocks) = match maker.read(i) {
        Ok(read) => read,
        Err(e) => return unread(e),
    };
    let read = began.elapsed();
    let _turn = turn(shared, i)?;
    let began = Instant::now();
    match maker.pictures.small(&packet, shared.width) {
        Ok(frame) => {
            let still = Arc::new((shared.make)(&frame));
            log::debug!(
                "still {i}: {} KB read in {} ms, made in {} ms",
                packet.len() / 1024,
                read.as_millis(),
                began.elapsed().as_millis()
            );
            Some((Made::Here(still), blocks))
        }
        Err(e) => {
            log::debug!("still {i} not made: {e}");
            Some((Made::Refused, blocks))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::test_util::{ffmpeg_sample, remove};
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::io::HttpConfig;
    use crate::TrackKind;

    #[test]
    fn a_place_on_the_bar_is_the_key_picture_near_it() {
        let times: Vec<f64> = (0..1440).map(|i| f64::from(i) * 5.).collect();
        let any = |_: f64| true;
        // Two hours: eight seconds before it, four after.
        assert_eq!(about(&times, 3604., 7200., any), Some(3605.));
        assert_eq!(about(&times, 3603., 7200., any), Some(3600.));
        assert_eq!(about(&times, 3603., 7200., |t| t != 3600.), Some(3605.));
        assert_eq!(about(&times, 3600.5, 7200., |t| t != 3600.), Some(3595.));
        assert_eq!(about(&times, 3602., 7200., |_| false), None);
        // A clip is told apart better, and a stream without an end not at all.
        assert_eq!(about(&times, 32.4, 90., any), None);
        assert_eq!(about(&times, 30.1, 90., any), Some(30.));
        assert_eq!(about(&times, 30., 0., any), None);
        assert_eq!(about(&times, f64::NAN, 7200., any), None);
        assert_eq!(about(&[], 30., 7200., any), None);
    }

    /// Ten seconds in steps of light, one a second, each beginning with a key picture; with sound.
    fn steps(name: &str, video: &[&str]) -> Option<PathBuf> {
        let light = "color=gray:s=320x240:r=24:d=10,geq=lum='40+16*floor(T)':cb=128:cr=128";
        let mut args = vec!["-f", "lavfi", "-i", light];
        args.extend(["-f", "lavfi", "-i", "sine=duration=10", "-g", "24"]);
        args.extend(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k"]);
        args.extend(video);
        ffmpeg_sample(name, &args)
    }
    fn light(frame: &VideoFrame) -> u32 {
        let sum: u32 = frame.y_plane.iter().map(|v| u32::from(*v)).sum();
        (sum + frame.y_plane.len() as u32 / 2) / frame.y_plane.len() as u32
    }
    fn stills(source: &StillSource, keep: usize) -> Stills<(u32, u32)> {
        let make = Box::new(|f: &VideoFrame| (f.width, light(f)));
        let (width, ready) = (160, Box::new(|| {}));
        Stills::new(
            source,
            Wish {
                width,
                keep,
                make,
                ready,
                pack: None,
            },
        )
    }
    fn wait(stills: &Stills<(u32, u32)>, i: usize) -> (u32, u32) {
        let since = Instant::now();
        loop {
            if let Some(still) = stills.get(i) {
                return *still;
            }
            assert!(
                since.elapsed() < Duration::from_secs(20),
                "still {i} never came"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn near(still: (u32, u32), i: usize) {
        let want = 40 + 16 * i as u32;
        assert_eq!(still.0, 160);
        assert!(
            still.1.abs_diff(want) <= 1,
            "still {i}: {} for {want}",
            still.1
        );
    }

    #[test]
    fn a_files_stills_are_its_key_pictures() {
        for (name, video) in [
            ("steps.mkv", &["-c:v", "libx264"][..]),
            ("steps.mp4", &["-c:v", "libx264", "-bf", "2"]),
            ("steps-422.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv422p"]),
            ("steps-444.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv444p"]),
            (
                "steps-hevc.mkv",
                &[
                    "-c:v",
                    "libx265",
                    "-x265-params",
                    "log-level=none:open-gop=0",
                ],
            ),
        ] {
            let Some(path) = steps(name, video) else {
                continue;
            };
            let demuxer = crate::demux::open_file(&path).unwrap();
            let track = demuxer.info().video.clone().unwrap();
            let keys = demuxer.key_index().unwrap();
            let source = StillSource::new(&track, keys, None, Some(path)).unwrap();
            let stills = stills(&source, 3);
            let times = stills.times().to_vec();
            assert!(times.len() >= 10, "{name}: {times:?}");
            // An encoder may add a key picture where the light changes.
            let at = |secs: f64| times.iter().position(|t| (t - secs).abs() < 0.05).unwrap();
            let which: Vec<usize> = [5., 4., 6., 0., 9.].map(at).to_vec();
            stills.want(which[0], &which);
            near(wait(&stills, which[0]), 5);
            for (i, step) in which.iter().zip([5, 4, 6, 0, 9]).skip(1) {
                near(wait(&stills, *i), step);
            }
            // No more than wanted are kept.
            stills.want(at(1.), &[at(1.), at(2.)]);
            near(wait(&stills, at(2.)), 2);
            near(wait(&stills, at(1.)), 1);
            assert!(stills.0.lock().made.len() <= 5, "{name}");
            assert!(!stills.hopeless());
        }
    }

    fn soon(which: &[usize], load: bool) -> Vec<Soon> {
        let one = |still: &usize| Soon {
            still: *still,
            load,
        };
        which.iter().map(one).collect()
    }
    /// Stills that are kept, `most` bytes of them at eight each, and how many were made. The one
    /// of picture `slow` is made while `open` says so.
    fn kept(source: &StillSource, most: usize, slow: usize) -> (Stills<(u32, u32)>, Arc<Kept>) {
        let kept = Arc::new(Kept::default());
        let k = kept.clone();
        let make = move |f: &VideoFrame| {
            k.made.fetch_add(1, Ordering::Relaxed);
            let of = light(f).abs_diff(40 + 16 * slow as u32) <= 1;
            while of && !k.open.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            (f.width, light(f))
        };
        let pack = |s: &(u32, u32)| Some([s.0.to_le_bytes(), s.1.to_le_bytes()].concat());
        let unpack = |b: &[u8]| {
            let of = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
            Some((of(0)?, of(4)?))
        };
        let wish = Wish {
            width: 160,
            keep: 8,
            make: Box::new(make),
            ready: Box::new(|| {}),
            pack: Some(Pack {
                pack: Box::new(pack),
                unpack: Box::new(unpack),
                most,
            }),
        };
        (Stills::new(source, wish), kept)
    }
    #[derive(Default)]
    struct Kept {
        made: std::sync::atomic::AtomicUsize,
        open: std::sync::atomic::AtomicBool,
    }
    fn until(what: &str, met: impl Fn() -> bool) {
        let since = Instant::now();
        while !met() {
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn local(name: &str) -> Option<(StillSource, PathBuf)> {
        let video = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "18"];
        let path = steps(name, &video)?;
        let film = crate::demux::open_source(path.to_str().unwrap(), &[]).unwrap();
        let track = film.info().video.clone().unwrap();
        let keys = film.key_index().unwrap();
        let source = StillSource::new(&track, keys, None, Some(path.clone())).unwrap();
        Some((source, path))
    }

    #[test]
    fn those_made_ahead_are_there_at_once_and_made_only_once() {
        let Some((source, path)) = local("ahead.mkv") else {
            return;
        };
        let (stills, kept) = kept(&source, 1 << 20, 7);
        assert_eq!(stills.at_hand(4, 100.), None);
        stills.prepare(3, soon(&[3, 4, 2, 5], false), true);
        until("all four", || stills.0.lock().packed.len() == 4);
        assert_eq!(kept.made.load(Ordering::Relaxed), 4);
        // The nearest within so many seconds.
        assert_eq!(stills.at_hand(4, 0.), Some(4));
        assert_eq!(
            (stills.at_hand(9, 3.), stills.at_hand(9, 4.1)),
            (None, Some(5))
        );
        stills.want(4, &[4, 5, 3]);
        for i in [4, 5, 3] {
            near(wait(&stills, i), i);
        }
        // They stay when nobody looks any more, and those made when wanted do as well.
        stills.want(8, &[8]);
        near(wait(&stills, 8), 8);
        stills.rest();
        until("the wanted one too", || stills.at_hand(8, 0.) == Some(8));
        stills.want(5, &[5, 8]);
        near(wait(&stills, 5), 5);
        near(wait(&stills, 8), 8);
        assert_eq!(kept.made.load(Ordering::Relaxed), 5);
        remove(&path);
    }

    #[test]
    fn whoever_looks_comes_before_those_made_ahead() {
        let Some((source, path)) = local("first.mkv") else {
            return;
        };
        let (stills, kept) = kept(&source, 1 << 20, 3);
        stills.prepare(2, soon(&[3, 4, 5, 6], false), true);
        until("one is under way", || {
            kept.made.load(Ordering::Relaxed) == 1
        });
        // It takes its time, and nobody waits for it.
        stills.want(8, &[8, 7]);
        near(wait(&stills, 8), 8);
        near(wait(&stills, 7), 7);
        assert!(stills.0.lock().ahead);
        stills.want(3, &[3]);
        std::thread::sleep(Duration::from_millis(20));
        assert!(stills.get(3).is_none());
        kept.open.store(true, Ordering::Relaxed);
        near(wait(&stills, 3), 3);
        assert_eq!(kept.made.load(Ordering::Relaxed), 3, "not a second time");
        // The rest follow once nothing is wanted.
        assert_eq!(stills.at_hand(5, 0.), None);
        stills.want(3, &[]);
        until("the others", || {
            (3..9).all(|i| stills.at_hand(i, 0.) == Some(i))
        });
        remove(&path);
    }

    #[test]
    fn only_as_many_are_kept_as_there_is_room_for() {
        let Some((source, path)) = local("room.mkv") else {
            return;
        };
        let (stills, kept) = kept(&source, 4 * 8, 99);
        let there = |which: &[usize]| {
            let st = stills.0.lock();
            let rests = !st.ahead && st.next_ahead().is_none();
            st.weighs == 32 && rests && st.packed.keys().eq(which)
        };
        // The most useful ones, and then no more.
        stills.prepare(5, soon(&[0, 9, 5, 6, 4, 7], false), true);
        until("four of them", || there(&[0, 5, 6, 9]));
        // Those of no use any more make room, the farthest first.
        stills.prepare(6, soon(&[5, 6, 7], false), true);
        until("one goes", || there(&[5, 6, 7, 9]));
        stills.prepare(6, soon(&[6, 5, 7, 8, 4], false), true);
        until("another one", || there(&[5, 6, 7, 8]));
        assert_eq!(kept.made.load(Ordering::Relaxed), 6);
        remove(&path);
    }

    #[test]
    fn nothing_is_loaded_for_them_that_is_not_worth_it() {
        let noise = "color=gray:s=320x240:r=24:d=10,noise=alls=50:allf=t";
        let mut args = vec!["-f", "lavfi", "-i", noise, "-g", "24", "-qp", "14"];
        args.extend(["-c:v", "libx264", "-preset", "ultrafast"]);
        args.extend(["-pix_fmt", "yuv420p"]);
        let Some(path) = ffmpeg_sample("worth.mkv", &args) else {
            return;
        };
        let file = std::fs::read(&path).unwrap();
        remove(&path);
        let server = TestServer::start(vec![("/film.mkv", file)], ServerOptions::default());
        let config = HttpConfig {
            block_size: 16 << 10,
            max_cached_blocks: 24,
            ..HttpConfig::default()
        };
        let (film, http) = crate::demux::open_http(&server.url("/film.mkv"), config).unwrap();
        let http = http.unwrap();
        let track = film.info().video.clone().unwrap();
        let source =
            StillSource::new(&track, film.key_index().unwrap(), Some(&http), None).unwrap();
        let (stills, kept) = kept(&source, 1 << 20, 99);
        std::thread::sleep(Duration::from_millis(200));
        let asked = server.state.seen().len();
        stills.prepare(0, soon(&[8, 7, 9], false), true);
        until("looked at", || stills.0.lock().passed.len() == 3);
        assert_eq!(
            server.state.seen().len(),
            asked,
            "the film has not come there"
        );
        assert_eq!(kept.made.load(Ordering::Relaxed), 0);
        stills.prepare(0, soon(&[8], true), true);
        until("loaded for itself", || stills.at_hand(8, 0.) == Some(8));
        assert!(server.state.seen().len() > asked);
        // What came is counted, in whole blocks.
        let ranges = server.state.ranges();
        let bytes = |r: &String| {
            let (from, to) = r.strip_prefix("bytes=")?.split_once('-')?;
            Some(to.parse::<u64>().ok()? + 1 - from.parse::<u64>().ok()?)
        };
        let own: u64 = ranges[asked..].iter().filter_map(bytes).sum();
        assert!(own > 0);
        assert_eq!(stills.0.lock().loaded, own);
    }

    /// Found on a television: whoever moved on before a still was ready got none ever after.
    #[test]
    fn those_nobody_waits_for_any_more_take_no_ones_turn() {
        let video = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "18"];
        let Some(path) = steps("turns.mkv", &video) else {
            return;
        };
        let film = crate::demux::open_source(path.to_str().unwrap(), &[]).unwrap();
        let track = film.info().video.clone().unwrap();
        let keys = film.key_index().unwrap();
        let source = StillSource::new(&track, keys, None, Some(path.clone())).unwrap();
        // The makers are held at their work.
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = open.clone();
        let make = move |f: &VideoFrame| {
            while !gate.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            (f.width, light(f))
        };
        let stills = Stills::new(
            &source,
            Wish {
                width: 160,
                keep: 8,
                make: Box::new(make),
                ready: Box::new(|| {}),
                pack: None,
            },
        );
        type Met<'a> = &'a dyn Fn(&State<(u32, u32)>) -> bool;
        let until = |what: &str, met: Met| {
            let since = Instant::now();
            while !met(&stills.0.lock()) {
                assert!(since.elapsed() < Duration::from_secs(20), "{what}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        stills.want(1, &[0, 1, 2]);
        until("all makers at work", &|st| st.making == makers());
        // Others are read and wait for their turn; then the viewer is somewhere else.
        stills.want(6, &[5, 6, 7]);
        until("some wait", &|st| st.read.iter().any(|i| *i > 4));
        stills.want(9, &[9]);
        until("they go", &|st| !st.read.iter().any(|i| (5..8).contains(i)));
        open.store(true, Ordering::Relaxed);
        near(wait(&stills, 9), 9);
        stills.want(4, &[4, 5, 3, 6]);
        for i in [4, 5, 3, 6] {
            near(wait(&stills, i), i);
        }
        until("every turn given back", &|st| st.making == 0);
        assert_eq!(stills.0.lock().refused, 0);
        remove(&path);
    }

    #[test]
    fn stills_leave_the_films_stream_alone_and_the_film_goes_on_from_their_bytes() {
        // Noise, for a file larger than what the reader has at hand.
        let noise = "color=gray:s=640x480:r=24:d=12,noise=alls=60:allf=t";
        let mut args = vec!["-f", "lavfi", "-i", noise, "-g", "24", "-qp", "14"];
        args.extend([
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ]);
        let Some(path) = ffmpeg_sample("noise.mkv", &args) else {
            return;
        };
        let file = std::fs::read(&path).unwrap();
        remove(&path);
        assert!(file.len() > 24 << 20, "{}", file.len());
        let server = TestServer::start(vec![("/film.mkv", file)], ServerOptions::default());
        let config = HttpConfig {
            block_size: 64 << 10,
            // What is ahead of the film leaves room for a still's bytes.
            max_cached_blocks: 64,
            ..HttpConfig::default()
        };
        let (mut film, http) = crate::demux::open_http(&server.url("/film.mkv"), config).unwrap();
        let http = http.unwrap();
        let track = film.info().video.clone().unwrap();
        let keys = film.key_index().unwrap();
        let source = StillSource::new(&track, keys, Some(&http), None).unwrap();
        // The film plays its first second. While it waits for its stills it loads hardly more.
        let stills = stills(&source, 8);
        stills.film_waits(true);
        http.reads_on();
        while film.next_packet().unwrap().unwrap().pts_secs < 1. {}
        let ahead = || http.stats().prefetch_ahead_bytes >> 16;
        std::thread::sleep(Duration::from_millis(200));
        assert!(ahead() <= 9, "{}", ahead());
        stills.rest();
        until("the film loads on", || ahead() >= 28);
        let before = server.state.ranges().len();
        stills.want(9, &[9, 8]);
        wait(&stills, 9);
        wait(&stills, 8);
        let asked = server.state.ranges().split_off(before);
        assert!((2..=6).contains(&asked.len()), "{asked:?}");
        assert!(asked.iter().all(|r| !r.ends_with('-')), "{asked:?}");
        // The film goes on where it was, with nothing asked for again.
        while film.next_packet().unwrap().unwrap().pts_secs < 2. {}
        assert_eq!(server.state.ranges().len(), before + asked.len());
        // Going to a still, its picture is there at once: all that is asked for is what follows.
        stills.go_to(9);
        film.seek(stills.times()[9]).unwrap();
        http.reads_on();
        let picture = film.next_packet().unwrap().unwrap();
        assert_eq!(
            (picture.kind, picture.is_keyframe),
            (TrackKind::Video, true)
        );
        assert!((picture.pts_secs - stills.times()[9]).abs() < 1e-9);
        let from = |range: &str| -> u64 {
            let (from, _) = range.trim_start_matches("bytes=").split_once('-').unwrap();
            from.parse().unwrap()
        };
        // (Its first part: on a busy machine it comes in several.)
        let place = from(&asked[0]);
        for range in server.state.ranges().split_off(before + asked.len()) {
            assert!(
                from(&range) > place + picture.data.len() as u64 / 2,
                "{range}"
            );
        }
    }

    #[test]
    fn one_still_can_be_made_once_the_film_is_closed() {
        let Some(path) = steps("steps-closed.mkv", &["-c:v", "libx264"]) else {
            return;
        };
        let file = std::fs::read(&path).unwrap();
        let server = TestServer::start(vec![("/film.mkv", file)], ServerOptions::default());
        let cancel = crate::io::CancelToken::new();
        let config = HttpConfig {
            cancel: Some(cancel.clone()),
            ..HttpConfig::default()
        };
        let (film, http) = crate::demux::open_http(&server.url("/film.mkv"), config).unwrap();
        let track = film.info().video.clone().unwrap();
        let source = StillSource::new(&track, film.key_index().unwrap(), http.as_ref(), None);
        let source = source.unwrap();
        let at = |secs: f64| {
            let i = source.before(secs);
            let still = source.make(i, 160).unwrap();
            (source.times()[i], (still.width, light(&still)))
        };
        near(at(3.5).1, 3);
        cancel.cancel();
        drop((film, http));
        for (secs, step) in [(7.9, 7), (0., 0), (6., 6), (99., 9)] {
            let (time, still) = at(secs);
            assert!(time <= secs + 0.001, "{time} for {secs}");
            near(still, step);
        }
    }

    #[test]
    fn a_film_that_cannot_be_read_beside_itself_has_no_stills() {
        let Some(path) = steps("steps-gone.mkv", &["-c:v", "libx264"]) else {
            return;
        };
        let demuxer = crate::demux::open_file(&path).unwrap();
        let track = demuxer.info().video.clone().unwrap();
        let gone = Some(path.with_extension("gone"));
        let source = StillSource::new(&track, demuxer.key_index().unwrap(), None, gone).unwrap();
        let stills = stills(&source, 3);
        assert!(!stills.hopeless());
        stills.want(0, &[0, 1, 2, 3, 4, 5, 6]);
        let since = Instant::now();
        while !stills.hopeless() {
            assert!(since.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stills.get(0).is_none());
    }

    #[test]
    fn what_cannot_be_made_is_said() {
        let Some(path) = steps("steps-unknown.mkv", &["-c:v", "libx264"]) else {
            return;
        };
        let demuxer = crate::demux::open_file(&path).unwrap();
        let mut track = demuxer.info().video.clone().unwrap();
        track.codec = crate::VideoCodec::Unknown("prores".into());
        let keys = demuxer.key_index().unwrap();
        assert!(StillSource::new(&track, keys, None, Some(path)).is_none());
    }

    /// Regression: a server that lets the film have one connection was asked for another every
    /// few seconds, and without a pause while the film stood.
    #[test]
    fn a_server_that_refuses_is_left_in_peace() {
        let Some(path) = steps("steps-refused.mkv", &["-c:v", "libx264"]) else {
            return;
        };
        let file = std::fs::read(&path).unwrap();
        remove(&path);
        let server = TestServer::start(vec![("/film.mkv", file)], ServerOptions::default());
        let config = HttpConfig {
            block_size: 4096,
            max_cached_blocks: 8,
            ..HttpConfig::default()
        };
        let (film, http) = crate::demux::open_http(&server.url("/film.mkv"), config).unwrap();
        let http = http.unwrap();
        let track = film.info().video.clone().unwrap();
        let source =
            StillSource::new(&track, film.key_index().unwrap(), Some(&http), None).unwrap();
        let (stills, _) = kept(&source, 1 << 20, 99);
        std::thread::sleep(Duration::from_millis(200));
        server.state.fail_gets.store(usize::MAX, Ordering::SeqCst);
        let asked = server.state.seen().len();
        // It stands, and says so with every picture drawn.
        for _ in 0..24 {
            stills.prepare(0, soon(&[3, 4, 5, 6, 7, 8, 9], true), true);
            std::thread::sleep(Duration::from_millis(50));
        }
        let first = server.state.seen().len() - asked;
        assert!((1..=4).contains(&first), "{first}");
        // Once the pauses are over it is asked a few times more, and then no more.
        let mut last = Duration::ZERO;
        for _ in 0..40 {
            let mut st = stills.0.lock();
            if let Some(at) = st.not_before.take() {
                last = last.max(at.saturating_duration_since(Instant::now()));
            }
            drop(st);
            stills.prepare(0, soon(&[3, 4, 5, 6, 7, 8, 9], true), true);
            std::thread::sleep(Duration::from_millis(40));
        }
        let all = server.state.seen().len() - asked;
        assert!(all <= 4 * NOT_AHEAD as usize, "{all}");
        assert!(last > RETRY * 8, "longer each time: {last:?}");
        assert!(stills.0.lock().unread_ahead >= NOT_AHEAD);
    }

    /// Regression: one that weighed more than there was room for was put away, thrown out and made
    /// again, for as long as the film stood.
    #[test]
    fn one_without_a_place_is_not_made_again_and_again() {
        let Some((source, path)) = local("no-place.mkv") else {
            return;
        };
        let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = made.clone();
        let light = move |f: &VideoFrame| {
            count.fetch_add(1, Ordering::Relaxed);
            light(f)
        };
        // The fifth weighs more than the others.
        let heavy = 40 + 16 * 5;
        let pack =
            move |light: &u32| Some(vec![0; if light.abs_diff(heavy) <= 1 { 12 } else { 8 }]);
        let wish = Wish {
            width: 160,
            keep: 8,
            make: Box::new(light),
            ready: Box::new(|| {}),
            pack: Some(Pack {
                pack: Box::new(pack),
                unpack: Box::new(|_| None),
                most: 41,
            }),
        };
        let stills = Stills::new(&source, wish);
        for _ in 0..20 {
            stills.prepare(1, soon(&[1, 2, 3, 4, 5], false), true);
            std::thread::sleep(Duration::from_millis(30));
        }
        until("all are made", || made.load(Ordering::Relaxed) >= 5);
        assert_eq!(made.load(Ordering::Relaxed), 5);
        assert_eq!(stills.0.lock().no_place, [5]);
        // Once the film has moved on it is tried again.
        stills.prepare(2, soon(&[1, 2, 3, 4, 5], false), true);
        until("one more", || made.load(Ordering::Relaxed) == 6);
        remove(&path);
    }
}
