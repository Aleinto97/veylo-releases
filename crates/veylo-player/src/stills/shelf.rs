//! The stills a host shows beside the film: made on threads of their own, those wanted most first.

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::KeyPictures;
use crate::demux::keys::{KeyIndex, KeyReader};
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
/// How long a still that could not be read is left alone.
const RETRY: Duration = Duration::from_secs(4);
/// This many that cannot be made, or this many that cannot be read, and none that could: the film
/// has none for us.
const HOPELESS: u32 = 3;
const UNREADABLE: u32 = 6;
/// The stills whose bytes are kept, for the film to go on from.
const BYTES_KEPT: usize = 4;

/// The film as a maker of stills needs it; see [`crate::engine::PlayerHandle::still_source`].
#[derive(Clone)]
pub struct StillSource(Arc<Film>);
struct Film {
    track: VideoTrackInfo,
    keys: Arc<KeyIndex>,
    file: File,
    /// What a key picture of it takes, as far as seen.
    usual: AtomicU64,
}
enum File {
    Http(HttpStatsHandle),
    Local(PathBuf),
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
            Some(http) => (File::Http(http.clone()), http.content_length()),
            None => (File::Local(path?), 0),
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
        let (reader, notes): (Box<dyn crate::ReadSeek>, _) = match &film.file {
            File::Http(http) => {
                let (reader, notes) = http.side_reader(alone);
                (Box::new(reader), Some(notes))
            }
            File::Local(path) => (Box::new(std::fs::File::open(path)?), None),
        };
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

struct State<T> {
    /// The one looked at.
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
    threads: usize,
    here: u32,
    refused: u32,
    unread: u32,
    gone: bool,
}
impl<T> State<T> {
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
                threads: 0,
                here: 0,
                refused: 0,
                unread: 0,
                gone: false,
            }),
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
        while st.threads < most {
            let shared = self.0.clone();
            let thread = std::thread::Builder::new()
                .name("veylo-stills".into())
                .spawn(move || work(&shared));
            if thread.is_err() {
                break;
            }
            st.threads += 1;
        }
        drop(st);
        self.0.work.notify_all();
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
        if let File::Http(http) = &self.0.film.file {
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
        if let (File::Http(http), Some((_, blocks))) = (&self.0.film.file, read) {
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

impl Film {
    /// Stills to read at once: over a slow line fewer, or none would arrive for long.
    fn reads(&self) -> usize {
        match &self.file {
            File::Local(_) => makers(),
            File::Http(http) => match http.stats().throughput_bps {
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

/// The calling thread goes behind the film's own, where the system lets a thread step back by
/// itself.
pub fn step_back() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: a plain call without pointers; 0 stands for the calling thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

fn work<T: Send + Sync + 'static>(shared: &Shared<T>) {
    step_back();
    let mut maker = None;
    while let Some(i) = next(shared) {
        // A picture so broken that a decoder of ours fails on it is one that cannot be made.
        let made = AssertUnwindSafe(|| one(shared, &mut maker, i));
        let still = std::panic::catch_unwind(made).unwrap_or_else(|_| {
            maker = None;
            Some((Made::Refused, Vec::new()))
        });
        let mut st = shared.lock();
        st.doing.retain(|d| *d != i);
        st.made.retain(|m| m.0 != i);
        match still {
            Some((made, blocks)) => {
                match &made {
                    Made::Here(_) => st.here += 1,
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
    }
}

/// The next still to make; `None` when the thread is no longer needed.
fn next<T>(shared: &Shared<T>) -> Option<usize> {
    let mut st = shared.lock();
    let since = Instant::now();
    loop {
        let next = st.next().filter(|_| !st.gone);
        if let Some(i) = next {
            st.doing.push(i);
            return Some(i);
        }
        let left = REST.saturating_sub(since.elapsed());
        if st.gone || left.is_zero() {
            st.threads -= 1;
            return None;
        }
        let waited = shared.work.wait_timeout(st, left);
        st = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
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
        let lost = st.gone || !st.wanted.contains(&i);
        let ours = first == Some(i) && st.making < makers();
        if lost || ours {
            st.read.retain(|r| *r != i);
            st.making += usize::from(!lost);
            drop(st);
            return (!lost).then_some(Turn(shared));
        }
        st = shared.work.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

/// Reads and makes one. `None`: it was no longer wanted once it had been read.
fn one<T>(shared: &Shared<T>, maker: &mut Option<Maker>, i: usize) -> Option<(Made<T>, Blocks)> {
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
    use crate::demux::test_util::ffmpeg_sample;
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::io::HttpConfig;
    use crate::TrackKind;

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
        let file = std::fs::read(path).unwrap();
        assert!(file.len() > 24 << 20, "{}", file.len());
        let server = TestServer::start(vec![("/film.mkv", file)], ServerOptions::default());
        let config = HttpConfig {
            block_size: 64 << 10,
            max_cached_blocks: 40,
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
        let since = Instant::now();
        while ahead() < 28 {
            assert!(since.elapsed() < Duration::from_secs(10), "{}", ahead());
            std::thread::sleep(Duration::from_millis(5));
        }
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
        let place = asked.iter().map(|r| from(r)).max().unwrap();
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
        let Some(path) = steps("steps-444.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv444p"]) else {
            return;
        };
        let demuxer = crate::demux::open_file(&path).unwrap();
        let track = demuxer.info().video.clone().unwrap();
        let keys = demuxer.key_index().unwrap();
        assert!(StillSource::new(&track, keys, None, Some(path)).is_none());
    }
}
