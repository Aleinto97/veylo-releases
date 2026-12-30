//! A resource whose server knows no byte ranges: one `GET`, read from front
//! to back.
//!
//! A thread of its own reads ahead of the reader. What went by last stays at
//! hand, as a film's picture and sound lie side by side but not in the order
//! they are read in; so does the very beginning, which is looked at more
//! than once. Any other step back opens the resource again and goes through
//! it up to there. A server may not say how long the resource is, and then
//! may be sending a channel that has no end.

use super::*;
use veylo_base::log;

/// Start of a resource that is kept, so container probes that seek back to it
/// cost no new request.
const HEAD_KEEP: usize = 1 << 20;
/// Most bytes one read of the connection brings.
const CHUNK: usize = 64 << 10;
/// Reconnects in a row before a read fails.
const RECONNECTS: u32 = 3;
/// Most bytes read ahead, and most kept behind the reader.
const MOST_AHEAD: usize = 48 << 20;
const MOST_BEHIND: usize = 16 << 20;
/// Least of either, whatever the memory for the film.
const LEAST: usize = 1 << 20;
/// How much of the beginning tells whether two answers are the same resource.
const SAME_START: usize = 4096;

/// The bytes read ahead that nobody has taken yet.
struct Room {
    /// How many, and whether the reader is gone.
    waiting: Mutex<(usize, bool)>,
    changed: Condvar,
    most: usize,
}

impl Room {
    fn lock(&self) -> MutexGuard<'_, (usize, bool)> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until `n` more bytes may be read ahead; `false`: nobody wants
    /// them any more.
    fn enter(&self, n: usize) -> bool {
        let full = |w: &mut (usize, bool)| w.0 >= self.most && !w.1;
        let mut waiting = self
            .changed
            .wait_while(self.lock(), full)
            .unwrap_or_else(|e| e.into_inner());
        waiting.0 += n;
        !waiting.1
    }

    fn leave(&self, n: usize) {
        let mut waiting = self.lock();
        waiting.0 = waiting.0.saturating_sub(n);
        self.changed.notify_all();
    }
}

/// One streaming `GET` of the whole resource, read on a background thread.
struct Pump {
    rx: Receiver<io::Result<Vec<u8>>>,
    room: Arc<Room>,
}

impl Pump {
    /// Starts reading `resp` (positioned at byte 0) on a detached thread; it
    /// ends at the end of the body, on an error, or once the pump is dropped.
    fn start(mut resp: Response, most: usize) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let room = Arc::new(Room {
            waiting: Mutex::default(),
            changed: Condvar::new(),
            most,
        });
        let ahead = Arc::clone(&room);
        std::thread::Builder::new()
            .name("veylo-http-seq".into())
            .spawn(move || loop {
                let mut buf = vec![0u8; CHUNK];
                match resp.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.truncate(n);
                        // (A connection may bring them in small pieces.)
                        buf.shrink_to_fit();
                        if !ahead.enter(n) || tx.send(Ok(buf)).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::new(e.kind(), "reading stream")));
                        break;
                    }
                }
            })?;
        Ok(Self { rx, room })
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.room.lock().1 = true;
        self.room.changed.notify_all();
    }
}

/// See the module. `SeekFrom::End` needs a length the server states. Same
/// privacy rules as [`HttpRangeReader`].
pub struct SequentialHttpReader {
    fetcher: Arc<Fetcher>,
    label: String,
    len: Option<u64>,
    pos: u64,
    /// Bytes `0..head.len()` of the resource.
    head: Vec<u8>,
    pump: Option<Pump>,
    /// The chunks that came last, each with its place in the resource.
    window: VecDeque<(u64, Vec<u8>)>,
    window_len: usize,
    /// Where the stream goes on: the end of the window.
    next: u64,
    ahead: usize,
    behind: usize,
    /// Longest wait for the next chunk.
    timeout: Duration,
}

impl std::fmt::Debug for SequentialHttpReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SequentialHttpReader")
            .field("host", &self.label)
            .field("len", &self.len)
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl SequentialHttpReader {
    /// Continues `resp` (a `200` to the open probe) when there is one, else
    /// sends a plain `GET`. `memory`: the bytes a film may take.
    pub(super) fn start(
        fetcher: Arc<Fetcher>,
        resp: Option<Response>,
        timeout: Duration,
        memory: usize,
    ) -> Result<Self> {
        let label = fetcher.label.clone();
        let ahead = (memory / 4 * 3).clamp(LEAST, MOST_AHEAD);
        let mut reader = Self {
            fetcher,
            label,
            len: None,
            pos: 0,
            head: Vec::new(),
            pump: None,
            window: VecDeque::new(),
            window_len: 0,
            next: 0,
            ahead,
            behind: (memory / 4).clamp(LEAST, MOST_BEHIND),
            timeout,
        };
        let resp = match resp {
            Some(r) => {
                reader.len = r.content_length();
                r
            }
            None => reader.get()?,
        };
        reader.pump = Some(Pump::start(resp, ahead)?);
        Ok(reader)
    }

    /// `host[:port]` of the source, safe to show or log.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The length the server stated, if any.
    pub fn content_length(&self) -> Option<u64> {
        self.len
    }

    /// Where the requests go now (the final URL after redirects); never log it.
    pub(crate) fn final_url(&self) -> Url {
        self.fetcher.url()
    }

    /// What its servers have set so far.
    pub(crate) fn cookies(&self) -> Cookies {
        self.fetcher.cookies.clone()
    }

    /// A fresh `GET` of the whole resource (with retries; interruptible).
    fn get(&mut self) -> Result<Response> {
        let fetcher = Arc::clone(&self.fetcher);
        let (resp, len) =
            net::interruptible(self.fetcher.cancel.as_ref(), &self.label, move || {
                fetcher.with_retries("GET", &mut |d| fetcher.sleep(d), Fetcher::try_get_whole)
            })?;
        if self.len.is_none() {
            self.len = len;
        }
        Ok(resp)
    }

    /// The next chunk of the stream: `None` at the end of the body.
    /// `began`: the read it is for.
    fn next_chunk(&self, pump: &Pump, began: Instant) -> io::Result<Option<Vec<u8>>> {
        let started = Instant::now();
        let token = self.fetcher.cancel.as_ref();
        loop {
            // (A read only slow for a moment goes on: what comes after one given up is read from
            // the start of the file again.)
            let long = began.elapsed() >= net::READ_STALL;
            if self.fetcher.cancelled() || long && token.is_some_and(|c| c.gives_way(began)) {
                return Err(io::Error::other(net::cancelled(&self.label)));
            }
            match pump.rx.recv_timeout(net::POLL) {
                Ok(Ok(c)) => {
                    pump.room.leave(c.len());
                    return Ok(Some(c));
                }
                Ok(Err(e)) => return Err(e),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {
                    if started.elapsed() >= self.timeout {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "stream stalled"));
                    }
                }
            }
        }
    }

    /// Adds what came to the window, which forgets the oldest.
    fn take(&mut self, chunk: Vec<u8>) {
        let at = usize::try_from(self.next).unwrap_or(usize::MAX);
        if at == self.head.len() && at < HEAD_KEEP {
            let keep = chunk.len().min(HEAD_KEEP - at);
            self.head.extend_from_slice(&chunk[..keep]);
        }
        let len = chunk.len();
        self.window.push_back((self.next, chunk));
        self.window_len += len;
        self.next += len as u64;
        while let Some((_, oldest)) = self.window.front() {
            if self.window_len - oldest.len() < self.behind {
                break;
            }
            self.window_len -= oldest.len();
            self.window.pop_front();
        }
    }

    /// Copies what is at `pos` out of the window: `None` when it is not there.
    fn out_of_window(&mut self, buf: &mut [u8]) -> Option<usize> {
        let after = self.window.partition_point(|(at, _)| *at <= self.pos);
        let (at, chunk) = self.window.get(after.checked_sub(1)?)?;
        let rest = chunk.get(usize::try_from(self.pos - at).ok()?..)?;
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos += n as u64;
        (n > 0).then_some(n)
    }

    /// Opens the resource again, from its byte 0.
    fn restart(&mut self, began: Instant) -> io::Result<()> {
        self.pump = None;
        self.window.clear();
        self.window_len = 0;
        self.next = 0;
        let resp = self.get().map_err(io::Error::other)?;
        let pump = Pump::start(resp, self.ahead)?;
        if self.len.is_none() {
            // A channel goes on from now, not from where it began.
            if let Some(first) = self.next_chunk(&pump, began)? {
                let n = first.len().min(self.head.len()).min(SAME_START);
                if first[..n] != self.head[..n] {
                    self.next = self.pos;
                }
                self.take(first);
            }
        }
        self.pump = Some(pump);
        Ok(())
    }

    /// Reads at `pos` from the stream: goes on to it, or opens it again when
    /// that place went by.
    fn read_stream(&mut self, buf: &mut [u8], began: Instant) -> io::Result<usize> {
        loop {
            if let Some(n) = self.out_of_window(buf) {
                return Ok(n);
            }
            let went_by = self.pos < self.next;
            let Some(pump) = self.pump.take().filter(|_| !went_by) else {
                self.restart(began)?;
                continue;
            };
            let next = self.next_chunk(&pump, began);
            // (Kept at its end too, so the next read reports the end again.)
            self.pump = Some(pump);
            match next? {
                Some(chunk) => self.take(chunk),
                None if self.len.is_some_and(|l| self.next < l) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "stream ended early",
                    ));
                }
                None => return Ok(0),
            }
        }
    }
}

impl Read for SequentialHttpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.len.is_some_and(|l| self.pos >= l) {
            return Ok(0);
        }
        if let Ok(at) = usize::try_from(self.pos) {
            if at < self.head.len() {
                let n = (self.head.len() - at).min(buf.len());
                buf[..n].copy_from_slice(&self.head[at..at + n]);
                self.pos += n as u64;
                return Ok(n);
            }
        }
        let began = Instant::now();
        let mut reconnects = 0;
        let token = self.fetcher.cancel.clone();
        let given_up = || token.as_ref().is_some_and(CancelToken::given_up);
        loop {
            match self.read_stream(buf, began) {
                Ok(n) => return Ok(n),
                Err(e) if self.fetcher.cancelled() || given_up() || reconnects >= RECONNECTS => {
                    // As a network error: a demuxer takes a bare "unexpected
                    // end" for the end of the file, and the film for over.
                    return Err(match e.get_ref() {
                        Some(inner) if inner.is::<PlayerError>() => e,
                        _ => io::Error::other(PlayerError::Network(format!("{}: {e}", self.label))),
                    });
                }
                Err(e) => {
                    reconnects += 1;
                    log::warn!(
                        "http: {} stream broke off ({}); reopening ({reconnects} of {RECONNECTS})",
                        self.label,
                        e.kind()
                    );
                    self.pump = None;
                }
            }
        }
    }
}

impl Seek for SequentialHttpReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => match self.len {
                Some(len) => len.checked_add_signed(d),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "the server states no length to seek from",
                    ))
                }
            },
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        let target = target.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek to a negative or overflowing position",
            )
        })?;
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{pattern, small_blocks};
    use super::*;
    use crate::io::test_server::{ServerOptions, TestServer};

    fn server(data: &[u8], no_length: bool) -> TestServer {
        let opts = ServerOptions {
            ignore_ranges: true,
            no_length,
            ..ServerOptions::default()
        };
        TestServer::start(vec![("/v.bin", data.to_vec())], opts)
    }

    fn open(server: &TestServer, config: HttpConfig) -> SequentialHttpReader {
        match open_http_source(&server.url("/v.bin"), config).unwrap() {
            HttpSource::Sequential(r) => r,
            HttpSource::Ranged(_) => panic!("expected the sequential fallback"),
        }
    }

    fn gets(server: &TestServer) -> usize {
        server.state.gets.load(Ordering::SeqCst)
    }

    #[test]
    fn is_read_front_to_back() {
        let data = pattern(6 << 20);
        let server = server(&data, false);
        assert!(HttpRangeReader::open(&server.url("/v.bin"), small_blocks()).is_err());
        let before = gets(&server);
        let mut r = open(&server, small_blocks());
        assert_eq!(r.content_length(), Some(data.len() as u64));
        // The probe's own response is read: no second request.
        let mut head = vec![0u8; 1000];
        r.read_exact(&mut head).unwrap();
        assert_eq!(head, data[..1000]);
        assert_eq!(gets(&server), before + 1);
        // Forward seeks skip through the stream; back within the kept
        // start, or to what went by just now, is served from memory.
        let mut mid = vec![0u8; 4096];
        for at in [4 << 20, 10, (4 << 20) - 500_000, 4 << 20] {
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            r.read_exact(&mut mid).unwrap();
            assert_eq!(mid, data[at..at + 4096], "at {at}");
        }
        assert_eq!(gets(&server), before + 1);
        // Back past both: reopened from byte 0 and skipped.
        let at = (1 << 20) + 5;
        r.seek(SeekFrom::Start(at as u64)).unwrap();
        r.read_exact(&mut mid).unwrap();
        assert_eq!(mid, data[at..at + 4096]);
        assert_eq!(gets(&server), before + 2);
        r.seek(SeekFrom::End(-10)).unwrap();
        let mut tail = Vec::new();
        r.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[data.len() - 10..]);
    }

    /// Picture and sound of an MP4 lie in turns, and are read in turns.
    #[test]
    fn steps_back_and_forth_take_one_request() {
        let data = pattern(12 << 20);
        let server = server(&data, false);
        let mut r = open(&server, HttpConfig::default());
        let before = gets(&server);
        let mut some = vec![0u8; 3000];
        for chunk in 0..11 {
            for step in 0..20 {
                for track in [0, 500_000] {
                    let at = (chunk << 20) + track + step * 20_000;
                    r.seek(SeekFrom::Start(at as u64)).unwrap();
                    r.read_exact(&mut some).unwrap();
                    assert!(some == data[at..at + 3000], "at {at}");
                }
            }
        }
        assert_eq!(gets(&server), before);
        assert!(r.window_len <= r.behind + CHUNK);
    }

    /// The reader stands still (a pause): no more is read ahead than there is
    /// room for, however small the pieces are that come.
    #[test]
    fn reading_ahead_has_an_end() {
        let data = pattern(24 << 20);
        let server = server(&data, false);
        let config = HttpConfig {
            block_size: 256 << 10,
            max_cached_blocks: 16,
            ..HttpConfig::default()
        };
        let mut r = open(&server, config);
        r.read_exact(&mut [0; 100]).unwrap();
        assert_eq!((r.ahead, r.behind), (3 << 20, 1 << 20));
        let waiting = || r.pump.as_ref().unwrap().room.lock().0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while waiting() < r.ahead && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!((r.ahead..r.ahead + CHUNK).contains(&waiting()));
        let mut rest = vec![0u8; data.len()];
        r.seek(SeekFrom::Start(0)).unwrap();
        r.read_exact(&mut rest).unwrap();
        assert!(rest == data);
    }

    /// A server that says no length: the end shows itself.
    #[test]
    fn a_length_nobody_states() {
        let data = pattern(3 << 20);
        let server = server(&data, true);
        let mut r = open(&server, small_blocks());
        assert_eq!(r.content_length(), None);
        assert!(r.seek(SeekFrom::End(0)).is_err());
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert!(all == data);
        // A file is found again from its beginning.
        r.seek(SeekFrom::Start((1 << 20) + 7)).unwrap();
        let mut some = vec![0u8; 5000];
        r.read_exact(&mut some).unwrap();
        assert_eq!(some, data[(1 << 20) + 7..(1 << 20) + 5007]);
    }

    /// A channel answers with what is on now: a connection that breaks off
    /// goes on with that, not with a way through it up to the old place.
    #[test]
    fn a_channel_goes_on_from_now() {
        let server = server(&pattern(400_000), true);
        let mut r = open(&server, small_blocks());
        let mut some = vec![0u8; 100_000];
        r.read_exact(&mut some).unwrap();
        // (As if another part of it had been on at the start.)
        r.head[..8].copy_from_slice(b"yesterda");
        r.head.truncate(100_000);
        r.pump = None;
        r.window.clear();
        r.window_len = 0;
        r.read_exact(&mut some).unwrap();
        assert!(
            some == pattern(100_000),
            "its first bytes, at the place read up to"
        );
        assert_eq!(r.pos, 200_000);
    }

    /// Regression: a step back in a film from a server without ranges loaded all that lies before
    /// it once more, and neither the next press nor a stop ended that.
    #[test]
    fn a_way_through_the_whole_file_can_be_ended() {
        let data = pattern(24 << 20);
        let server = server(&data, false);
        let cancel = CancelToken::new();
        let config = HttpConfig {
            cancel: Some(cancel.clone()),
            ..small_blocks()
        };
        let mut r = open(&server, config);
        let mut some = vec![0u8; 4096];
        r.seek(SeekFrom::Start(20 << 20)).unwrap();
        r.read_exact(&mut some).unwrap();
        let before = gets(&server);
        // Four seconds of loading.
        server.state.bytes_per_sec.store(4 << 20, Ordering::SeqCst);
        r.seek(SeekFrom::Start(16 << 20)).unwrap();
        cancel.begin_read(true);
        cancel.interrupt();
        let began = Instant::now();
        assert!(r.read_exact(&mut some).is_err());
        assert!(began.elapsed() < Duration::from_millis(1500));
        assert!(cancel.end_read(), "given up, not failed");
        // What came is not loaded once more.
        server.state.bytes_per_sec.store(0, Ordering::SeqCst);
        r.read_exact(&mut some).unwrap();
        assert_eq!(some, data[16 << 20..(16 << 20) + 4096]);
        assert_eq!(gets(&server), before + 1);
        // A stop ends it as well.
        server.state.bytes_per_sec.store(4 << 20, Ordering::SeqCst);
        r.seek(SeekFrom::Start(12 << 20)).unwrap();
        let stop = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.cancel();
        });
        let began = Instant::now();
        assert!(r.read_exact(&mut some).is_err());
        assert!(began.elapsed() < Duration::from_millis(1200));
    }

    /// Regression: a connection cut half way read as "unexpected end", which
    /// the MKV demuxer takes for the end of the film.
    #[test]
    fn a_cut_stream_is_a_network_error() {
        let data = pattern(200_000);
        let server = server(&data, false);
        server.state.cut_after.store(100_000, Ordering::SeqCst);
        server.state.cut_gets.store(100, Ordering::SeqCst);
        let mut r = open(&server, small_blocks());
        let mut out = Vec::new();
        let e = r.read_to_end(&mut out).unwrap_err();
        assert!(out == data[..100_000]);
        assert_ne!(e.kind(), io::ErrorKind::UnexpectedEof);
        let inner = e.get_ref().and_then(|e| e.downcast_ref::<PlayerError>());
        assert!(matches!(inner, Some(PlayerError::Network(_))), "{e}");
    }
}
