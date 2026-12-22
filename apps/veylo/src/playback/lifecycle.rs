//! Session lifecycle helpers ported from the Flutter bridge's `rust_player.rs`:
//!
//! - [`OpenTicket`]: ends an open that was cancelled or superseded while it was starting.
//! - [`DeferredTrim`]: hands pooled plane buffers and free allocator arenas back to the OS shortly
//!   after a session ends, unless a new session opens first and can reuse them.
//! - [`StillWatch`]: whether the picture holds still (paused, ended, no session), which decides
//!   whether a zero-copy frame is kept for redraws or released to the decoder after presenting.
//! - [`TempSubCleanup`]: downloaded subtitle files that are removed when the session ends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use veylo_player::engine::{EngineFrame, StateWatch};
use veylo_player::io::CancelToken;

// ------------------------------------------------------------------ OpenEpoch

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
        open: impl FnOnce(CancelToken) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let token = CancelToken::new();
        {
            let mut t = self.lock();
            anyhow::ensure!(!t.cancelled, "open cancelled");
            t.opening = Some(token.clone());
        }
        let opened = open(token);
        let cancelled = {
            let mut t = self.lock();
            t.opening = None;
            t.cancelled
        };
        anyhow::ensure!(!cancelled, "open cancelled");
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

// ------------------------------------------------------------------ StillWatch

/// How a presented frame holds its pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// Pixels in system memory: cheap to keep for redraws.
    Cpu,
    /// A decoder surface (VA-API, MediaCodec, ...) exported as a DMA-BUF: holding it keeps a
    /// surface from the decoder's small pool.
    ZeroCopy,
}

pub fn frame_kind(frame: &EngineFrame) -> FrameKind {
    match frame {
        EngineFrame::Cpu(_) => FrameKind::Cpu,
        EngineFrame::ZeroCopy(_) => FrameKind::ZeroCopy,
    }
}

/// Whether a presented frame of `kind` must be kept for redraws. While playing a zero-copy
/// frame is released right after it was presented so its surface returns to the decoder (the
/// next one is coming anyway); a still picture (paused, ended) keeps it so the view can be
/// redrawn (resize, expose). CPU frames are always kept.
pub fn retain_after_present(kind: FrameKind, still: bool) -> bool {
    match kind {
        FrameKind::Cpu => true,
        FrameKind::ZeroCopy => still,
    }
}

/// The frame pump's view of the engine's published state: follows the state revision (one
/// atomic load per check; the state itself is shared, never copied) and keeps a shared still
/// flag the render side reads with [`StillWatch::still_flag`].
///
/// Without a session the picture counts as still, so whatever is on screen is kept.
#[derive(Debug)]
pub struct StillWatch {
    watch: Option<StateWatch>,
    rev: Option<u64>,
    still: Arc<AtomicBool>,
}

impl StillWatch {
    /// How often a frame pump without new frames should call [`StillWatch::check`], so a pause,
    /// the end or a resume is followed within this long.
    pub const INTERVAL: Duration = Duration::from_millis(40);

    pub fn new(watch: StateWatch) -> Self {
        Self {
            watch: Some(watch),
            rev: None,
            still: Arc::new(AtomicBool::new(true)),
        }
    }

    /// A watch fed only through [`StillWatch::set_still`].
    pub fn detached() -> Self {
        Self {
            watch: None,
            rev: None,
            still: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Re-reads the engine's state when its revision moved. `true` when stillness changed: a
    /// picture that went still must be redrawn and kept, so the caller should wake the presenter.
    pub fn check(&mut self) -> bool {
        let Some(watch) = &self.watch else {
            return false;
        };
        let rev = watch.rev();
        if self.rev == Some(rev) {
            return false;
        }
        self.rev = Some(rev);
        let st = watch.state_arc();
        self.set_still(st.paused || st.ended)
    }

    /// Sets stillness directly; `true` when it changed.
    pub fn set_still(&self, still: bool) -> bool {
        self.still.swap(still, Ordering::AcqRel) != still
    }

    pub fn is_still(&self) -> bool {
        self.still.load(Ordering::Acquire)
    }

    /// The flag for the render thread (it never clones the engine's state).
    pub fn still_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.still)
    }

    /// Whether a presented frame of `kind` is kept for redraws now.
    pub fn retain(&self, kind: FrameKind) -> bool {
        retain_after_present(kind, self.is_still())
    }

    /// After `frame` was presented: gives it back to keep for redraws, or drops it (returning a
    /// zero-copy surface to the decoder) while playing.
    pub fn after_present(&self, frame: EngineFrame) -> Option<EngineFrame> {
        self.retain(frame_kind(&frame)).then_some(frame)
    }
}

// ------------------------------------------------------------------ TempSubCleanup

/// Subtitle files downloaded for a session; removed when this is dropped (session closed, open
/// superseded or failed). Removal errors are ignored and nothing is logged.
#[derive(Debug, Default)]
pub struct TempSubCleanup {
    paths: Vec<PathBuf>,
}

impl TempSubCleanup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    /// Adds the temporary file of a fetched subtitle, if it has one.
    pub fn track(&mut self, temp: Option<PathBuf>) {
        self.paths.extend(temp);
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Moves every tracked file into another cleanup (from an open into its session).
    pub fn absorb(&mut self, mut other: TempSubCleanup) {
        self.paths.append(&mut other.paths);
    }

    /// Removes the tracked files now.
    pub fn clean(&mut self) {
        for path in self.paths.drain(..) {
            remove_quietly(&path);
        }
    }
}

impl Drop for TempSubCleanup {
    fn drop(&mut self) {
        self.clean();
    }
}

fn remove_quietly(path: &Path) {
    let _ = std::fs::remove_file(path);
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

    #[test]
    fn zero_copy_released_while_playing_kept_while_still() {
        assert!(!retain_after_present(FrameKind::ZeroCopy, false));
        assert!(retain_after_present(FrameKind::ZeroCopy, true));
        assert!(retain_after_present(FrameKind::Cpu, false));
        assert!(retain_after_present(FrameKind::Cpu, true));
    }

    #[test]
    fn still_watch_follows_pause_and_resume() {
        let watch = StillWatch::detached();
        // No session yet: still, so whatever is on screen is kept.
        assert!(watch.is_still());
        assert!(watch.retain(FrameKind::ZeroCopy));
        assert!(watch.set_still(false));
        assert!(!watch.set_still(false), "no change, no wake");
        assert!(!watch.retain(FrameKind::ZeroCopy));
        assert!(watch.retain(FrameKind::Cpu));
        let flag = watch.still_flag();
        assert!(watch.set_still(true));
        assert!(flag.load(Ordering::Acquire));
        assert!(watch.retain(FrameKind::ZeroCopy));
    }

    #[test]
    fn detached_watch_check_is_a_no_op() {
        let mut watch = StillWatch::detached();
        assert!(!watch.check());
        assert!(watch.is_still());
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "veylo-playback-lifecycle-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn temp_subtitles_removed_on_drop() {
        let dir = temp_dir();
        let a = dir.join("a.srt");
        let b = dir.join("b.vtt");
        std::fs::write(&a, "1").unwrap();
        std::fs::write(&b, "2").unwrap();
        {
            let mut cleanup = TempSubCleanup::new();
            cleanup.track(Some(a.clone()));
            cleanup.track(None);
            cleanup.push(b.clone());
            // A file that is already gone is no error.
            cleanup.push(dir.join("missing.srt"));
            assert_eq!(cleanup.len(), 3);
        }
        assert!(!a.exists() && !b.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absorbed_files_follow_the_new_owner() {
        let dir = temp_dir();
        let a = dir.join("c.ass");
        std::fs::write(&a, "x").unwrap();
        let mut session = TempSubCleanup::new();
        let mut open = TempSubCleanup::new();
        open.push(a.clone());
        session.absorb(open);
        assert!(a.exists(), "the drained open must not remove it");
        assert_eq!(session.paths(), std::slice::from_ref(&a));
        session.clean();
        assert!(!a.exists());
        assert!(session.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
