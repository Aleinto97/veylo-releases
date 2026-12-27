//! A source read on a thread of its own: its reads may wait for the network,
//! or for a drive to wake up.
//!
//! The engine's thread decodes, hands the pictures over in time and keeps the
//! sound going. A read that waits there holds all of that up, however much was
//! read before it: on a line a little slower than the film every second
//! picture came late for as long as the last seconds of it lasted.
//! [`ReadAhead`] leaves the source to another thread, a few packets ahead of
//! the engine, which takes what is there ([`Demuxer::poll_packet`]).
//!
//! The source is in one hand at a time. The thread has it while it reads;
//! whatever else is done with it (a seek, a track) takes it back first
//! ([`Demuxer::hold`]), and a read that waits for data is given up for that.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::Poll;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};

use super::Reserve;
use crate::io::CancelToken;
use crate::{Demuxer, MediaInfo, Packet, PlayerError, Result};

/// The packets read ahead of the engine at most, and their bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Most {
    packets: usize,
    bytes: usize,
}

impl Most {
    /// No reserve for a slow line (that is the HTTP cache and what the engine
    /// holds): enough for the engine to find one whenever the source has some.
    pub const NETWORK: Self = Self {
        packets: 32,
        bytes: 4 << 20,
    };
    /// Some seconds: a drive that went to sleep takes that long to be there
    /// again, and a share over Wi-Fi has bad moments.
    pub const FILE: Self = Self {
        packets: 512,
        bytes: 16 << 20,
    };
}

/// How long dropping it waits for a read under way. One that will not give up
/// is left to end alone.
const LEAVE_WAIT: Duration = Duration::from_millis(150);

struct State {
    /// The source; the thread has it while it reads.
    source: Option<Box<dyn Demuxer>>,
    packets: VecDeque<Packet>,
    bytes: usize,
    /// What follows the packets: the end of the stream, or an error.
    end: Option<Result<()>>,
    live: bool,
    /// See [`Demuxer::live_begin`] and [`Demuxer::live_end`].
    live_span: [Option<f64>; 2],
    /// See [`Demuxer::quality`] and [`Demuxer::holes`].
    quality: Option<u64>,
    holes: Vec<(f64, f64)>,
    /// How long the film is, as far as the source knows now.
    length: f64,
    /// Asked for packets since the last seek: the thread reads on.
    reading: bool,
    /// The source is wanted back, or was taken back.
    held: bool,
    /// A read was given up half way: the source is nowhere until a seek.
    lost_place: bool,
    /// The engine found nothing and waits to be told.
    awaited: bool,
    most: Most,
    /// The thread rests until half of what it may hold was taken.
    full: bool,
    stop: bool,
    /// The thread is gone.
    gone: bool,
}

impl State {
    fn half_empty(&self) -> bool {
        self.packets.len() <= self.most.packets / 2 && self.bytes <= self.most.bytes / 2
    }

    /// The source comes back, with what it knows by now.
    fn put_back(&mut self, source: Box<dyn Demuxer>) {
        self.live = source.is_live();
        self.live_span = [source.live_begin(), source.live_end()];
        self.quality = source.quality();
        self.holes = source.holes();
        self.length = source.info().duration_secs;
        self.source = Some(source);
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    arrived: Sender<()>,
    cancel: CancelToken,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Plain data: a panic elsewhere cannot leave it half written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, st: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(st).unwrap_or_else(|e| e.into_inner())
    }
}

/// Tells of the thread's end, however it comes.
struct Gone<'a>(&'a Shared);

impl Drop for Gone<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.gone = true;
        if !st.stop && st.end.is_none() {
            st.end = Some(Err(lost()));
        }
        drop(st);
        let _ = self.0.arrived.try_send(());
        self.0.changed.notify_all();
    }
}

fn lost() -> PlayerError {
    PlayerError::Demux("the reading thread is gone".into())
}

fn read_on(shared: &Shared) {
    // A new thread has the priority of the one that made it, here the player's own, raised one: the
    // network and all it starts are not to go before the interface.
    #[cfg(target_os = "android")]
    // SAFETY: a plain system call; 0 is this thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 0);
    }
    let _gone = Gone(shared);
    let mut st = shared.lock();
    loop {
        if st.stop {
            return;
        }
        st.full = st.full && !st.half_empty()
            || st.packets.len() >= st.most.packets
            || st.bytes >= st.most.bytes;
        let wanted = st.reading && !st.held && !st.lost_place && st.end.is_none() && !st.full;
        let Some(mut source) = wanted.then(|| st.source.take()).flatten() else {
            st = shared.wait(st);
            continue;
        };
        drop(st);
        CancelToken::begin_ahead();
        let read = source.next_packet();
        let given_up = CancelToken::end_ahead();
        st = shared.lock();
        st.put_back(source);
        match read {
            _ if given_up => st.lost_place = true,
            Ok(Some(packet)) => {
                st.bytes += packet.data.len();
                st.packets.push_back(packet);
            }
            Ok(None) => st.end = Some(Ok(())),
            Err(e) => st.end = Some(Err(e)),
        }
        if std::mem::take(&mut st.awaited) {
            let _ = shared.arrived.try_send(());
        }
        shared.changed.notify_all();
    }
}

/// See the module.
pub(crate) struct ReadAhead {
    shared: Arc<Shared>,
    arrivals: Receiver<()>,
    info: MediaInfo,
    begins: f64,
    reserves: Vec<Arc<Reserve>>,
    started: bool,
}

impl ReadAhead {
    /// `cancel` is the playback's token, which the source's own waits look at.
    pub(crate) fn around(
        source: Box<dyn Demuxer>,
        cancel: CancelToken,
        most: Most,
    ) -> Box<dyn Demuxer> {
        let (arrived, arrivals) = crossbeam_channel::bounded(1);
        Box::new(Self {
            info: source.info().clone(),
            begins: source.begins_at(),
            reserves: source.reserves(),
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    live: source.is_live(),
                    live_span: [source.live_begin(), source.live_end()],
                    quality: source.quality(),
                    holes: source.holes(),
                    length: source.info().duration_secs,
                    source: Some(source),
                    packets: VecDeque::new(),
                    bytes: 0,
                    end: None,
                    reading: false,
                    held: false,
                    lost_place: false,
                    awaited: false,
                    most,
                    full: false,
                    stop: false,
                    gone: false,
                }),
                changed: Condvar::new(),
                arrived,
                cancel,
            }),
            arrivals,
            started: false,
        })
    }

    /// The thread, on the first packet asked for. Whether there is one.
    fn start(&mut self) -> bool {
        if !self.started {
            let shared = Arc::clone(&self.shared);
            let thread = std::thread::Builder::new().name("veylo-demux".into());
            self.started = thread.spawn(move || read_on(&shared)).is_ok();
        }
        self.started
    }

    /// Does `job` with the source in this thread's hand.
    fn with_source<T>(&mut self, job: impl FnOnce(&mut dyn Demuxer) -> Result<T>) -> Result<T> {
        self.hold();
        let Some(mut source) = self.shared.lock().source.take() else {
            return Err(lost());
        };
        let done = job(source.as_mut());
        self.shared.lock().put_back(source);
        done
    }
}

impl Demuxer for ReadAhead {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Poll::Ready(packet) = self.poll_packet()? {
                return Ok(packet);
            }
            let _ = self.arrivals.recv();
        }
    }

    fn poll_packet(&mut self) -> Result<Poll<Option<Packet>>> {
        if !self.start() {
            // No thread to spare: read here.
            return self.with_source(|s| s.next_packet()).map(Poll::Ready);
        }
        let mut st = self.shared.lock();
        let was_held = std::mem::take(&mut st.held);
        let was_reading = std::mem::replace(&mut st.reading, true);
        if let Some(packet) = st.packets.pop_front() {
            self.info.duration_secs = st.length;
            st.bytes -= packet.data.len();
            let wake = was_held || !was_reading || st.full && st.half_empty();
            drop(st);
            if wake {
                self.shared.changed.notify_all();
            }
            return Ok(Poll::Ready(Some(packet)));
        }
        match st.end.take() {
            Some(Ok(())) => {
                st.end = Some(Ok(()));
                return Ok(Poll::Ready(None));
            }
            // Told once: asked again, the source is read again.
            Some(Err(e)) => {
                st.reading = false;
                return Err(e);
            }
            None if st.gone => return Err(lost()),
            None => {}
        }
        st.awaited = true;
        drop(st);
        self.shared.changed.notify_all();
        Ok(Poll::Pending)
    }

    fn arrivals(&self) -> Option<Receiver<()>> {
        Some(self.arrivals.clone())
    }

    fn hold(&mut self) {
        let mut st = self.shared.lock();
        st.held = true;
        if st.source.is_some() || st.gone {
            return;
        }
        self.shared.cancel.take_back(true);
        while st.source.is_none() && !st.gone {
            st = self.shared.wait(st);
        }
        self.shared.cancel.take_back(false);
    }

    fn needs_seek(&self) -> bool {
        self.shared.lock().lost_place
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let sought = self.with_source(|source| source.seek(time_secs));
        let mut st = self.shared.lock();
        // A seek that failed leaves the source where it was, and what was
        // read there is still to come.
        if sought.is_ok() {
            st.packets.clear();
            st.bytes = 0;
            st.end = None;
        }
        st.lost_place = false;
        st.reading = false;
        st.awaited = false;
        let _ = self.arrivals.try_recv();
        sought
    }

    fn is_live(&self) -> bool {
        self.shared.lock().live
    }

    fn begins_at(&self) -> f64 {
        self.begins
    }

    fn live_begin(&self) -> Option<f64> {
        self.shared.lock().live_span[0]
    }

    fn live_end(&self) -> Option<f64> {
        self.shared.lock().live_span[1]
    }

    fn holes(&self) -> Vec<(f64, f64)> {
        self.shared.lock().holes.clone()
    }

    fn quality(&self) -> Option<u64> {
        self.shared.lock().quality
    }

    fn reserves(&self) -> Vec<Arc<Reserve>> {
        self.reserves.clone()
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let info = self.with_source(|source| {
            source.select_audio_track(track_id)?;
            Ok(source.info().clone())
        })?;
        // The source may know the track's real format only now.
        self.info.audio = info.audio;
        self.info.audio_tracks = info.audio_tracks;
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        self.with_source(|source| source.select_subtitle_track(track_id))
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.with_source(|source| source.subtitles_beside(track_id))
    }
}

impl Drop for ReadAhead {
    fn drop(&mut self) {
        let mut st = self.shared.lock();
        st.stop = true;
        self.shared.changed.notify_all();
        if !self.started || st.gone {
            return;
        }
        self.shared.cancel.take_back(true);
        let until = Instant::now() + LEAVE_WAIT;
        while !st.gone {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let waited = self.shared.changed.wait_timeout(st, left);
            st = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
        self.shared.cancel.take_back(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackKind;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Packets numbered from 0, at 10 a second; `gate` closed, a read waits
    /// the way a network source does.
    struct Source {
        info: MediaInfo,
        next: usize,
        until: usize,
        gate: Arc<AtomicBool>,
        cancel: CancelToken,
        reads: Arc<AtomicUsize>,
        fail_at: Option<usize>,
        seeks: bool,
    }

    impl Source {
        fn new(until: usize) -> Self {
            Self {
                info: MediaInfo::default(),
                next: 0,
                until,
                gate: Arc::new(AtomicBool::new(true)),
                cancel: CancelToken::new(),
                reads: Arc::default(),
                fail_at: None,
                seeks: true,
            }
        }

        fn ahead(self) -> Box<dyn Demuxer> {
            let cancel = self.cancel.clone();
            ReadAhead::around(Box::new(self), cancel, Most::NETWORK)
        }
    }

    impl Demuxer for Source {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            let began = Instant::now();
            while !self.gate.load(Ordering::Acquire) {
                if self.cancel.is_cancelled() || self.cancel.gives_way(began) {
                    return Err(PlayerError::Network("read interrupted".into()));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            self.reads.fetch_add(1, Ordering::AcqRel);
            if self.fail_at.take_if(|at| *at == self.next).is_some() {
                return Err(PlayerError::Network("broke off".into()));
            }
            if self.next >= self.until {
                return Ok(None);
            }
            let n = self.next;
            self.next += 1;
            Ok(Some(Packet {
                track_id: 1,
                kind: TrackKind::Video,
                data: vec![0; 100],
                pts_secs: n as f64 / 10.0,
                dts_secs: n as f64 / 10.0,
                duration_secs: 0.1,
                is_keyframe: true,
            }))
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            if !self.seeks {
                return Err(PlayerError::Demux("no index".into()));
            }
            self.next = (time_secs * 10.0).round() as usize;
            Ok(())
        }
    }

    fn number(p: Option<Packet>) -> Option<usize> {
        p.map(|p| (p.pts_secs * 10.0).round() as usize)
    }

    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < until, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn every_packet_comes_in_order_and_then_the_end() {
        let mut d = Source::new(200).ahead();
        for n in 0..200 {
            assert_eq!(number(d.next_packet().unwrap()), Some(n));
        }
        assert!(d.next_packet().unwrap().is_none());
        assert!(matches!(d.poll_packet(), Ok(Poll::Ready(None))), "still");
        // Back to where there are some.
        d.seek(19.8).unwrap();
        assert_eq!(number(d.next_packet().unwrap()), Some(198));
    }

    #[test]
    fn it_reads_a_little_ahead_and_only_once_asked() {
        let source = Source::new(1000);
        let reads = Arc::clone(&source.reads);
        let mut d = source.ahead();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(reads.load(Ordering::Acquire), 0, "nobody asked yet");
        assert_eq!(number(d.next_packet().unwrap()), Some(0));
        eventually("fills up", || {
            reads.load(Ordering::Acquire) >= Most::NETWORK.packets
        });
        std::thread::sleep(Duration::from_millis(20));
        assert!(reads.load(Ordering::Acquire) <= Most::NETWORK.packets + 2);
        // Not one read for every packet taken: it rests until half are gone.
        let full = reads.load(Ordering::Acquire);
        for _ in 0..Most::NETWORK.packets / 2 - 2 {
            d.next_packet().unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(reads.load(Ordering::Acquire), full);
    }

    #[test]
    fn a_source_that_waits_keeps_nobody_waiting() {
        let source = Source::new(100);
        let gate = Arc::clone(&source.gate);
        gate.store(false, Ordering::Release);
        let mut d = source.ahead();
        let asked = Instant::now();
        assert!(matches!(d.poll_packet(), Ok(Poll::Pending)));
        assert!(asked.elapsed() < Duration::from_secs(3));
        let arrivals = d.arrivals().expect("tells of packets");
        assert!(arrivals.recv_timeout(Duration::from_millis(30)).is_err());
        gate.store(true, Ordering::Release);
        arrivals
            .recv_timeout(Duration::from_secs(5))
            .expect("told of it");
        assert!(matches!(d.poll_packet(), Ok(Poll::Ready(Some(_)))));
    }

    #[test]
    fn a_seek_does_not_wait_for_data_that_does_not_come() {
        let source = Source::new(100);
        let gate = Arc::clone(&source.gate);
        let mut d = source.ahead();
        assert_eq!(number(d.next_packet().unwrap()), Some(0));
        eventually("reads ahead", || {
            gate.store(false, Ordering::Release);
            matches!(d.poll_packet(), Ok(Poll::Pending))
        });
        let asked = Instant::now();
        d.seek(5.0).unwrap();
        assert!(asked.elapsed() < Duration::from_secs(3));
        assert!(!d.needs_seek(), "it has just been sought");
        gate.store(true, Ordering::Release);
        assert_eq!(
            number(d.next_packet().unwrap()),
            Some(50),
            "none from before"
        );
        // Anything else that takes the source from a read under way costs its place.
        eventually("runs dry", || {
            gate.store(false, Ordering::Release);
            matches!(d.poll_packet(), Ok(Poll::Pending))
        });
        d.select_subtitle_track(None).unwrap();
        assert!(d.needs_seek());
        d.seek(2.0).unwrap();
        assert!(!d.needs_seek());
    }

    #[test]
    fn an_error_is_told_once_and_after_what_came_before_it() {
        let mut source = Source::new(100);
        source.fail_at = Some(3);
        let mut d = source.ahead();
        for n in 0..3 {
            assert_eq!(number(d.next_packet().unwrap()), Some(n));
        }
        assert!(matches!(d.next_packet(), Err(PlayerError::Network(_))));
        assert_eq!(number(d.next_packet().unwrap()), Some(3), "reads on");
    }

    #[test]
    fn a_seek_that_fails_loses_nothing() {
        let mut source = Source::new(40);
        source.seeks = false;
        let mut d = source.ahead();
        assert_eq!(number(d.next_packet().unwrap()), Some(0));
        assert!(d.seek(3.0).is_err());
        for n in 1..40 {
            assert_eq!(number(d.next_packet().unwrap()), Some(n));
        }
    }

    #[test]
    fn dropping_it_ends_a_read_under_way() {
        let source = Source::new(100);
        source.gate.store(false, Ordering::Release);
        let reads = Arc::downgrade(&source.reads);
        let mut d = source.ahead();
        assert!(matches!(d.poll_packet(), Ok(Poll::Pending)));
        let asked = Instant::now();
        drop(d);
        assert!(asked.elapsed() < Duration::from_secs(2));
        eventually("the source goes", || reads.upgrade().is_none());
    }

    #[test]
    fn a_thread_that_dies_is_an_error_not_a_wait() {
        struct Dies(MediaInfo);
        impl Demuxer for Dies {
            fn info(&self) -> &MediaInfo {
                &self.0
            }
            fn next_packet(&mut self) -> Result<Option<Packet>> {
                panic!("a damaged file")
            }
            fn seek(&mut self, _: f64) -> Result<()> {
                Ok(())
            }
        }
        let dies = Box::new(Dies(MediaInfo::default()));
        let mut d = ReadAhead::around(dies, CancelToken::new(), Most::NETWORK);
        assert!(d.next_packet().is_err());
        assert!(d.next_packet().is_err() && d.seek(1.0).is_err());
    }
}
