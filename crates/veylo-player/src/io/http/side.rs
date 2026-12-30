//! The same resource read beside the film, for its stills: what the film's reader has in memory or
//! on disk is taken from there, the rest comes in bounded requests of its own. The film's stream
//! stays where it is.

use super::*;
use veylo_base::log;

/// Most blocks one request brings, and most kept for [`HttpStatsHandle::hand_over`] (4 MiB).
const MOST_BLOCKS: u64 = 16;

/// Blocks of the resource, by their number.
pub(crate) type Blocks = Vec<(u64, Block)>;

/// What a side reader and its owner tell each other once it moved into a demuxer.
#[derive(Default)]
pub(crate) struct SideNotes {
    /// Bytes to be read from where it goes next, as far as known.
    expected: AtomicU64,
    /// Bytes its requests brought since that was asked last.
    loaded: AtomicU64,
    used: Mutex<Blocks>,
}
impl SideNotes {
    /// About `bytes` will be read from the next place on.
    pub fn expect(&self, bytes: u64) {
        self.expected.store(bytes, Ordering::Relaxed);
        self.blocks().clear();
    }
    /// What was loaded, in whole blocks, since this was asked last.
    pub fn take_loaded(&self) -> u64 {
        self.loaded.swap(0, Ordering::Relaxed)
    }
    /// The blocks read since.
    pub fn take_used(&self) -> Blocks {
        std::mem::take(&mut self.blocks())
    }
    fn blocks(&self) -> MutexGuard<'_, Blocks> {
        self.used.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct SideReader {
    of: HttpStatsHandle,
    shared: Arc<Shared>,
    fetcher: Fetcher,
    notes: Arc<SideNotes>,
    pos: u64,
    /// What the last request brought.
    run: Blocks,
}

impl HttpStatsHandle {
    /// Another reader of the resource, for a thread of its own. It stops with the film, unless it
    /// is to `outlive` it.
    pub(crate) fn side_reader(&self, outlive: bool) -> (SideReader, Arc<SideNotes>) {
        let notes = Arc::new(SideNotes::default());
        let shared = self.shared();
        let mut fetcher = shared.fetcher.beside();
        if outlive {
            fetcher.cancel = Some(crate::io::CancelToken::new());
        }
        let reader = SideReader {
            of: self.clone(),
            shared,
            fetcher,
            notes: notes.clone(),
            pos: 0,
            run: Vec::new(),
        };
        (reader, notes)
    }

    /// Whether these bytes are here already, without the server being asked.
    pub(crate) fn at_hand(&self, bytes: std::ops::Range<u64>) -> bool {
        let shared = self.shared();
        let block = |byte: u64| byte / shared.block_size;
        let st = shared.lock();
        (block(bytes.start)..=block(bytes.end.saturating_sub(1))).all(|b| st.have(b))
    }

    /// The film stands still, and what is read beside it is wanted sooner than what follows there:
    /// its stream loads no more for now. Until it is told that this is over.
    pub(crate) fn give_way(&self, on: bool) {
        let shared = self.shared();
        shared.lock().gives_way = on;
        shared.cond.notify_all();
    }

    /// Gives the film's reader blocks read beside it: it goes there next. (What they push out goes
    /// to the disk behind the caller's back, who may be drawing.)
    pub(crate) fn hand_over(&self, blocks: Blocks) {
        let shared = self.shared();
        let mut st = shared.lock();
        if st.shutdown {
            // Closed: nobody would ever read them.
            return;
        }
        for (idx, block) in blocks {
            if !st.have(idx) {
                st.insert_block(idx, block);
            }
        }
        let spilled = st.take_spill();
        drop(st);
        if !spilled.is_empty() {
            let _ = std::thread::Builder::new()
                .name("veylo-http-spill".into())
                .spawn(move || shared.spill(spilled));
        }
    }
}

impl Fetcher {
    /// Another one for the same resource, with figures and patience of its own.
    fn beside(&self) -> Self {
        Self {
            spec: self.spec.clone(),
            client_gen: AtomicU64::new(self.client_gen.load(Ordering::Relaxed)),
            client_resets: AtomicU64::new(0),
            origin: self.origin.clone(),
            url: Mutex::new(self.url()),
            label: self.label.clone(),
            max_retries: 1,
            cancel: self.cancel.clone(),
            unanswered: net::Unanswered::default(),
            cookies: self.cookies.clone(),
            given_up: AtomicBool::new(false),
            len: AtomicU64::new(self.len.load(Ordering::Relaxed)),
            resets: false,
            requests: AtomicU64::new(0),
            retries: AtomicU64::new(0),
            failed_requests: AtomicU64::new(0),
        }
    }
}

impl SideReader {
    /// The film's source may have been opened again since: its reader now has what was loaded, and
    /// a link that works.
    fn follow(&mut self) {
        let now = self.of.shared();
        let same = now.len == self.shared.len && now.block_size == self.shared.block_size;
        if same && !Arc::ptr_eq(&now, &self.shared) {
            let cancel = self.fetcher.cancel.take();
            self.fetcher = now.fetcher.beside();
            self.fetcher.cancel = cancel;
            self.shared = now;
        }
    }

    fn block(&mut self, idx: u64) -> io::Result<Block> {
        self.follow();
        let here = |blocks: &Blocks| blocks.iter().find(|b| b.0 == idx).map(|b| b.1.clone());
        if let Some(block) = here(&self.notes.blocks()) {
            return Ok(block);
        }
        let cached = here(&self.run).or_else(|| {
            let st = self.shared.lock();
            st.blocks.get(&idx).cloned().or_else(|| st.spilled(idx))
        });
        let block = match cached.or_else(|| self.on_disk(idx)) {
            Some(block) => block,
            None => {
                self.run = self.fetch(idx)?;
                here(&self.run).ok_or(io::ErrorKind::UnexpectedEof)?
            }
        };
        let mut used = self.notes.blocks();
        if (used.len() as u64) < MOST_BLOCKS {
            used.push((idx, block.clone()));
        }
        Ok(block)
    }

    fn on_disk(&self, idx: u64) -> Option<Block> {
        let disk = self.shared.disk()?;
        let mut data = Vec::new();
        disk.get_into(idx, &mut data).then(|| Arc::new(data))
    }

    /// Block `idx` and those that will be read after it, in one request.
    fn fetch(&self, idx: u64) -> io::Result<Blocks> {
        let bs = self.shared.block_size;
        let expected = self.notes.expected.load(Ordering::Relaxed).max(1);
        let count = (self.pos % bs + expected).div_ceil(bs);
        let last = (idx + count.clamp(1, MOST_BLOCKS) - 1).min(self.shared.block_count() - 1);
        let last = {
            let st = self.shared.lock();
            let known = (idx + 1..=last).find(|b| st.have(*b));
            known.map_or(last, |b| b - 1)
        };
        let end = ((last + 1) * bs).min(self.shared.len) - 1;
        let fetcher = &self.fetcher;
        let began = Instant::now();
        // (Each comes over the line that the film's own loading is measured
        // on: it counts there, block by block.)
        let counted = |size: usize| {
            self.shared
                .downloaded
                .fetch_add(size as u64, Ordering::Relaxed);
            self.notes.loaded.fetch_add(size as u64, Ordering::Relaxed);
            vec![0; size]
        };
        let blocks = fetcher
            .with_retries("GET", &mut |d| fetcher.sleep(d), |f| {
                f.try_blocks(idx * bs, end, bs, &counted)
            })
            .map_err(io::Error::other)?;
        log::debug!(
            "still fetched {} KB (for {} KB) in {} ms",
            (end + 1 - idx * bs) / 1024,
            expected / 1024,
            began.elapsed().as_millis()
        );
        // Should that not have been all of it, about half as much is still to come.
        self.notes.expected.store(expected / 2, Ordering::Relaxed);
        Ok((idx..).zip(blocks.into_iter().map(Arc::new)).collect())
    }
}

impl Read for SideReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.shared.len {
            return Ok(0);
        }
        let bs = self.shared.block_size;
        let block = self.block(self.pos / bs)?;
        let from = (self.pos % bs) as usize;
        let n = buf.len().min(block.len().saturating_sub(from));
        buf[..n].copy_from_slice(&block[from..from + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for SideReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.shared.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}
