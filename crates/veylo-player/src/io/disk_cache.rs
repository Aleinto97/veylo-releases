//! On-disk ring cache for [`super::HttpRangeReader`] blocks.
//!
//! [`DiskCache`] keeps up to `max_bytes / block_size` fixed-size slots in one
//! temporary file and maps block indices to slots in a small in-memory table
//! (a few dozen bytes per slot: ~32 KiB of RAM for 256 MiB on disk). Blocks
//! are written once and never change, so a slot is simply reused when its
//! block is evicted. Eviction protects what the reader still needs: the
//! oldest block behind the reader (`consumer`) goes first; with nothing
//! behind it, the block furthest ahead goes, and a new block further ahead
//! than every cached one (or a played one) is not stored at all. So the stream's look-ahead on
//! disk is never overwritten by played media, and recently played media
//! stays on disk for backward seeks.
//!
//! Crash safety: on Unix the file is unlinked right after it is created, so
//! the kernel frees its space when the last descriptor closes, even after a
//! crash or `SIGKILL`; no stale file is ever left behind. On Windows it is
//! opened with `FILE_FLAG_DELETE_ON_CLOSE`, so the system deletes it when
//! the last handle closes, also when the process is killed. Elsewhere the
//! file is removed on `Drop`.
//!
//! Privacy: the file name holds only the process id, a timestamp and a
//! counter; nothing about the source (URL, host, tokens) is written to disk
//! besides the media bytes themselves.
//!
//! Concurrency: the slot table lives in RAM behind a read/write lock that is
//! never held across file I/O (positional `pread`/`pwrite`), so
//! [`DiskCache::contains`] and friends never wait for a 256 KiB read or
//! write in progress on another thread, and reads and writes overlap.
//!
//! Standard library only.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use veylo_base::log;

/// The embedder's cache home, set with [`set_cache_root`].
static CACHE_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Sets the application's own cache directory (Android
/// `Context.getCacheDir()`, a sandboxed macOS container, ...). The stream
/// cache then lives in `<dir>/veylo/stream-cache`, ahead of every
/// environment-derived directory in [`DiskCache::default_dirs`]. Needed on
/// Android, where `HOME` is unset and the system temp dir
/// (`/data/local/tmp`) is not writable by apps.
pub fn set_cache_root(dir: PathBuf) {
    *CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

/// The directory given to [`set_cache_root`], if any.
pub fn cache_root() -> Option<PathBuf> {
    CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Forgets [`set_cache_root`] (tests).
#[cfg(test)]
fn clear_cache_root() {
    *CACHE_ROOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Less than this is not worth a file.
const LEAST: u64 = 64 << 20;

/// What of `wanted` bytes a disk with `free` ones left can spare: a full disk
/// stops everything else from being saved, where a film was left too.
fn to_spare(wanted: u64, free: Option<u64>) -> Option<u64> {
    let room = free.map_or(wanted, |f| f.saturating_sub(super::KEEP_FREE).min(wanted));
    (room >= wanted.min(LEAST)).then_some(room)
}

/// Distinguishes cache files created by one process in the same instant.
static FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Where a cached block lives in the file.
#[derive(Debug, Clone, Copy)]
struct Entry {
    slot: usize,
    /// Valid bytes in the slot.
    len: usize,
    /// Distinguishes two lives of the same block in the same slot, so a
    /// positional read that raced an eviction is never mistaken for valid.
    generation: u64,
}

/// The in-RAM index: it alone answers `contains`/`len`, so those never wait
/// for a read or write of block data (neither holds the index lock while the
/// kernel moves the bytes).
struct Index {
    /// Block index -> where it is stored. Only blocks whose bytes are fully
    /// written are listed.
    map: HashMap<u64, Entry>,
    /// Cached block indices, oldest first.
    order: VecDeque<u64>,
    /// Slots never used or freed by a failed write.
    free: Vec<usize>,
    used: u64,
    next_generation: u64,
}

impl Index {
    fn touch(&mut self, block_idx: u64) {
        if self.order.back() == Some(&block_idx) {
            return;
        }
        if let Some(p) = self.order.iter().rposition(|&b| b == block_idx) {
            self.order.remove(p);
        }
        self.order.push_back(block_idx);
    }
}

/// Fixed-slot ring cache of blocks in one (unlinked) temporary file.
///
/// All methods take `&self`: readers and writers on several threads run
/// their (positional) file I/O side by side, and only the short index
/// updates around them are serialised.
pub struct DiskCache {
    /// `None` only while dropping (non-Unix: closed before removal).
    file: Option<File>,
    /// Set while the file still has a name on disk (non-Unix, or when the
    /// early unlink failed); removed on drop.
    path: Option<PathBuf>,
    block_size: usize,
    slots: usize,
    index: RwLock<Index>,
    hits: AtomicU64,
    /// A block could not be written.
    write_failed: AtomicBool,
    /// Serialises seek + read/write pairs where there is no positional I/O.
    #[cfg(not(any(unix, windows)))]
    io_lock: Mutex<()>,
}

impl std::fmt::Debug for DiskCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskCache")
            .field("block_size", &self.block_size)
            .field("slots", &self.slots)
            .field("cached_blocks", &self.len())
            .field("used_bytes", &self.used_bytes())
            .field("hits", &self.hits())
            .finish_non_exhaustive()
    }
}

impl DiskCache {
    /// Default directory: the first of [`DiskCache::default_dirs`], normally
    /// `$XDG_CACHE_HOME/veylo/stream-cache` or `~/.cache/veylo/stream-cache`
    /// (on disk), never `/tmp` while either is known: `/tmp` is `tmpfs`, that
    /// is RAM, on most systemd distributions.
    pub fn default_dir() -> PathBuf {
        Self::default_dirs()
            .into_iter()
            .next()
            .unwrap_or_else(Self::temp_fallback_dir)
    }

    /// Candidate directories, best first: `<cache root>/veylo/stream-cache`
    /// when [`set_cache_root`] was called; the platform cache home
    /// (`%LOCALAPPDATA%\veylo\stream-cache` on Windows,
    /// `~/Library/Caches/veylo/stream-cache` on macOS);
    /// `$XDG_CACHE_HOME/veylo/stream-cache`, `$HOME/.cache/veylo/stream-cache`;
    /// then `<system temp dir>/veylo-cache`.
    pub fn default_dirs() -> Vec<PathBuf> {
        let mut first: Vec<PathBuf> = cache_root()
            .and_then(|root| usable_base(Some(root.into_os_string())))
            .map(Self::dir_in)
            .into_iter()
            .collect();
        #[cfg(windows)]
        if let Some(base) = usable_base(std::env::var_os("LOCALAPPDATA")) {
            first.push(Self::dir_in(base));
        }
        #[cfg(target_os = "macos")]
        if let Some(home) = usable_base(std::env::var_os("HOME")) {
            first.push(Self::dir_in(home.join("Library").join("Caches")));
        }
        let rest = dirs_from(
            std::env::var_os("XDG_CACHE_HOME"),
            std::env::var_os("HOME"),
            Self::temp_fallback_dir(),
        );
        for dir in rest {
            if !first.contains(&dir) {
                first.push(dir);
            }
        }
        first
    }

    /// The stream cache directory inside the cache home `base`:
    /// `<base>/veylo/stream-cache`.
    pub fn dir_in(base: PathBuf) -> PathBuf {
        CACHE_SUBDIR.iter().fold(base, |p, s| p.join(s))
    }

    /// The last resort: `<system temp dir>/veylo-cache`.
    pub fn temp_fallback_dir() -> PathBuf {
        std::env::temp_dir().join("veylo-cache")
    }

    /// [`DiskCache::new`] in the first of [`DiskCache::default_dirs`] that
    /// works (a cache dir that cannot be created falls through to the next).
    pub fn in_default_dir(block_size: usize, max_bytes: u64) -> io::Result<Self> {
        let mut last = None;
        for dir in Self::default_dirs() {
            match Self::fitting(&dir, block_size, max_bytes) {
                Ok(c) => return Ok(c),
                // Bad sizes fail the same way everywhere. (And where the disk
                // is full the next directory may be memory.)
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidInput | io::ErrorKind::StorageFull
                    ) =>
                {
                    return Err(e)
                }
                Err(e) => {
                    log::debug!(
                        "disk cache: directory unusable ({}), trying the next",
                        e.kind()
                    );
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| io::Error::other("no disk cache directory")))
    }

    /// [`DiskCache::new`] with what the disk can spare of `max_bytes`; fails
    /// where that is too little to be worth it.
    pub fn fitting(dir: &Path, block_size: usize, max_bytes: u64) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let bytes =
            to_spare(max_bytes, super::free_space(dir)).ok_or(io::ErrorKind::StorageFull)?;
        Self::new(dir, block_size, bytes)
    }

    /// Creates a cache of `max_bytes / block_size` slots in a new file inside
    /// `dir` (created if missing). Fails when not even one slot fits.
    pub fn new(dir: &Path, block_size: usize, max_bytes: u64) -> io::Result<Self> {
        if block_size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "disk cache block size is zero",
            ));
        }
        let slots = usize::try_from(max_bytes / block_size as u64).unwrap_or(usize::MAX);
        if slots == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "disk cache smaller than one block",
            ));
        }
        std::fs::create_dir_all(dir)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "veylo-ring-{}-{nanos:x}-{}.cache",
            std::process::id(),
            FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(name);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_DELETE_ON_CLOSE: the system deletes the file when
            // its last handle closes, even if the process is killed.
            options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
            // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, which a
            // delete-on-close file needs to stay openable.
            options.share_mode(0x1 | 0x2 | 0x4);
        }
        let file = options.open(&path)?;
        // Unix: drop the name at once; the open descriptor keeps the data
        // reachable and the kernel reclaims it when the process ends, however
        // it ends.
        #[cfg(unix)]
        let path = match std::fs::remove_file(&path) {
            Ok(()) => None,
            Err(_) => Some(path),
        };
        // Windows: the delete-on-close handle removes it.
        #[cfg(windows)]
        let path: Option<PathBuf> = {
            drop(path);
            None
        };
        #[cfg(not(any(unix, windows)))]
        let path = Some(path);
        Ok(Self {
            file: Some(file),
            path,
            block_size,
            slots,
            index: RwLock::new(Index {
                map: HashMap::with_capacity(slots.min(1 << 16)),
                order: VecDeque::with_capacity(slots.min(1 << 16)),
                free: (0..slots).rev().collect(),
                used: 0,
                next_generation: 0,
            }),
            hits: AtomicU64::new(0),
            write_failed: AtomicBool::new(false),
            #[cfg(not(any(unix, windows)))]
            io_lock: Mutex::new(()),
        })
    }

    /// [`DiskCache::new`] in [`DiskCache::temp_fallback_dir`] (`/tmp` is
    /// often RAM: prefer [`DiskCache::in_default_dir`]).
    pub fn in_temp_dir(block_size: usize, max_bytes: u64) -> io::Result<Self> {
        Self::new(&Self::temp_fallback_dir(), block_size, max_bytes)
    }

    fn read_index(&self) -> RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_index(&self) -> RwLockWriteGuard<'_, Index> {
        self.index.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Bytes of block data currently cached.
    pub fn used_bytes(&self) -> u64 {
        self.read_index().used
    }

    /// Most bytes the cache can hold (`slots * block_size`).
    pub fn capacity_bytes(&self) -> u64 {
        self.slots as u64 * self.block_size as u64
    }

    /// Lookups served by [`DiskCache::get`].
    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// This cache with every write failing, as on a full disk.
    #[cfg(test)]
    pub(crate) fn refusing_writes(mut self) -> Self {
        self.file = None;
        self
    }

    /// Whether a block could not be written (storage full, say).
    pub fn write_failed(&self) -> bool {
        self.write_failed.load(Ordering::Relaxed)
    }

    /// Number of block slots.
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// Slot size in bytes.
    pub fn block_size(&self) -> usize {
        self.block_size
    }

    /// Blocks currently cached.
    pub fn len(&self) -> usize {
        self.read_index().map.len()
    }

    /// Whether no block is cached.
    pub fn is_empty(&self) -> bool {
        self.read_index().map.is_empty()
    }

    /// Whether `block_idx` is cached. Answered from the in-RAM index: never
    /// waits for the file.
    pub fn contains(&self, block_idx: u64) -> bool {
        self.read_index().map.contains_key(&block_idx)
    }

    /// The bytes of `block_idx`, or `None` when not cached (or unreadable).
    pub fn get(&self, block_idx: u64) -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        self.get_into(block_idx, &mut buf).then_some(buf)
    }

    /// Reads `block_idx` into `buf` (resized to the block's length; a
    /// recycled buffer that is already long enough is not zeroed again).
    /// `false` when the block is not cached or unreadable; `buf` is then
    /// unspecified.
    pub fn get_into(&self, block_idx: u64, buf: &mut Vec<u8>) -> bool {
        let Some(entry) = self.read_index().map.get(&block_idx).copied() else {
            return false;
        };
        if buf.len() > entry.len {
            buf.truncate(entry.len);
        } else {
            buf.resize(entry.len, 0);
        }
        // The index lock is not held while the kernel copies the bytes.
        if let Err(e) = self.read_slot(entry.slot, buf) {
            log::debug!("disk cache: read failed ({})", e.kind());
            return false;
        }
        // The slot may have been reclaimed (and rewritten) meanwhile: only a
        // block still listed under the same life is what was read.
        let intact = self
            .read_index()
            .map
            .get(&block_idx)
            .is_some_and(|e| e.generation == entry.generation);
        if intact {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        intact
    }

    /// Stores `data` (at most one block) as `block_idx`. A full cache first
    /// evicts its oldest block behind `consumer`; with none behind, its block
    /// furthest ahead, unless `block_idx` lies even further ahead or behind
    /// `consumer` (then the new block is not stored). Write errors are not fatal: the block is
    /// simply not cached. Returns the block this evicted, if any.
    ///
    /// The slot is chosen under the index lock, the bytes are written
    /// without it, and the block becomes visible only once they are on
    /// their way to the file: lookups never wait for the write.
    pub fn put(&self, block_idx: u64, data: &[u8], consumer: u64) -> Option<u64> {
        if data.is_empty() || data.len() > self.block_size {
            return None;
        }
        let (slot, evicted) = {
            let mut ix = self.write_index();
            if let Some(&entry) = ix.map.get(&block_idx) {
                // Blocks never change: refresh its age (and fix a short copy).
                ix.touch(block_idx);
                if entry.len == data.len() {
                    return None;
                }
                ix.map.remove(&block_idx);
                if let Some(p) = ix.order.iter().position(|&b| b == block_idx) {
                    ix.order.remove(p);
                }
                ix.used -= entry.len as u64;
                (entry.slot, None)
            } else if let Some(s) = ix.free.pop() {
                (s, None)
            } else {
                let victim = match ix.order.iter().position(|&b| b < consumer) {
                    Some(p) => p,
                    None => {
                        // Everything cached is still ahead of the reader:
                        // drop what it needs last, never a nearer block.
                        let (p, &far) = ix.order.iter().enumerate().max_by_key(|&(_, &b)| b)?;
                        if block_idx < consumer || far <= block_idx {
                            return None;
                        }
                        p
                    }
                };
                let old = ix.order.remove(victim)?;
                let entry = ix.map.remove(&old)?;
                ix.used -= entry.len as u64;
                (entry.slot, Some(old))
            }
        };
        let written = self.write_slot(slot, data);
        let mut ix = self.write_index();
        match written {
            Ok(()) if ix.map.contains_key(&block_idx) => {
                // Another thread stored the same block meanwhile.
                ix.free.push(slot);
            }
            Ok(()) => {
                let generation = ix.next_generation;
                ix.next_generation += 1;
                ix.map.insert(
                    block_idx,
                    Entry {
                        slot,
                        len: data.len(),
                        generation,
                    },
                );
                ix.order.push_back(block_idx);
                ix.used += data.len() as u64;
            }
            Err(e) => {
                log::debug!("disk cache: write failed ({})", e.kind());
                self.write_failed.store(true, Ordering::Relaxed);
                ix.free.push(slot);
            }
        }
        evicted
    }

    /// Forgets every block (the file keeps its size until reused or dropped).
    pub fn clear(&mut self) {
        let slots = self.slots;
        let mut ix = self.write_index();
        ix.map.clear();
        ix.order.clear();
        ix.free = (0..slots).rev().collect();
        ix.used = 0;
    }

    fn file(&self) -> io::Result<&File> {
        self.file
            .as_ref()
            .ok_or_else(|| io::Error::other("disk cache closed"))
    }

    fn offset(&self, slot: usize) -> u64 {
        slot as u64 * self.block_size as u64
    }

    #[cfg(unix)]
    fn read_slot(&self, slot: usize, buf: &mut [u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let file = self.file()?;
        file.read_exact_at(buf, self.offset(slot))?;
        // The block is going to live in the RAM cache: do not keep a second
        // copy in the kernel's page cache.
        drop_page_cache(file, self.offset(slot), buf.len());
        Ok(())
    }

    #[cfg(unix)]
    fn write_slot(&self, slot: usize, data: &[u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let file = self.file()?;
        file.write_all_at(data, self.offset(slot))?;
        // Written blocks were in RAM already (and a ring this size is only
        // re-read after a backwards seek): do not let them sit in the page
        // cache as a second copy. Starts writeback, then drops clean pages.
        drop_page_cache(file, self.offset(slot), data.len());
        Ok(())
    }

    // Windows has positional I/O too (`seek_read` / `seek_write` move the
    // handle's cursor, which nothing here uses), so readers and writers do
    // not serialise on a lock.
    #[cfg(windows)]
    fn read_slot(&self, slot: usize, buf: &mut [u8]) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        let file = self.file()?;
        let mut offset = self.offset(slot);
        let mut rest = buf;
        while !rest.is_empty() {
            match file.seek_read(rest, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    offset += n as u64;
                    rest = &mut std::mem::take(&mut rest)[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    fn write_slot(&self, slot: usize, data: &[u8]) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        let file = self.file()?;
        let mut offset = self.offset(slot);
        let mut rest = data;
        while !rest.is_empty() {
            match file.seek_write(rest, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    offset += n as u64;
                    rest = &rest[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    fn read_slot(&self, slot: usize, buf: &mut [u8]) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.file()?;
        f.seek(SeekFrom::Start(self.offset(slot)))?;
        f.read_exact(buf)
    }

    #[cfg(not(any(unix, windows)))]
    fn write_slot(&self, slot: usize, data: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = self.file()?;
        f.seek(SeekFrom::Start(self.offset(slot)))?;
        f.write_all(data)
    }
}

/// Subdirectory of a cache home the stream cache lives in.
const CACHE_SUBDIR: [&str; 2] = ["veylo", "stream-cache"];

/// `FILE_FLAG_DELETE_ON_CLOSE` (winbase.h).
#[cfg(windows)]
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

/// A usable base directory from an environment value: set, non-empty and
/// absolute (the XDG spec says relative values are to be ignored).
/// `posix_fadvise(DONTNEED)` on a byte range (Linux and Android; a hint,
/// failures are ignored).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn drop_page_cache(file: &File, offset: u64, len: usize) {
    use std::os::fd::AsRawFd;
    let (Ok(off), Ok(len)) = (libc::off_t::try_from(offset), libc::off_t::try_from(len)) else {
        return;
    };
    // SAFETY: plain syscall on a file descriptor owned by `file`.
    unsafe {
        libc::posix_fadvise(file.as_raw_fd(), off, len, libc::POSIX_FADV_DONTNEED);
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn drop_page_cache(_file: &File, _offset: u64, _len: usize) {}

fn usable_base(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let path = PathBuf::from(value?);
    (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
}

/// [`DiskCache::default_dirs`] from explicit `XDG_CACHE_HOME` / `HOME`
/// values (pure, so tests never read or touch the real environment).
fn dirs_from(
    xdg_cache_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    temp_fallback: PathBuf,
) -> Vec<PathBuf> {
    let with_subdir = DiskCache::dir_in;
    let mut dirs = Vec::with_capacity(3);
    if let Some(base) = usable_base(xdg_cache_home) {
        dirs.push(with_subdir(base));
    }
    if let Some(home) = usable_base(home) {
        let dir = with_subdir(home.join(".cache"));
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if !dirs.contains(&temp_fallback) {
        dirs.push(temp_fallback);
    }
    dirs
}

impl Drop for DiskCache {
    fn drop(&mut self) {
        // Close before removing (required on Windows).
        drop(self.file.take());
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh, empty directory under the system temp dir; removed on drop.
    pub(crate) struct TestDir(pub PathBuf);

    impl TestDir {
        pub fn new(tag: &str) -> Self {
            let n = FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "veylo-disk-cache-test-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub fn entries(&self) -> usize {
            std::fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn block(idx: u64, len: usize) -> Vec<u8> {
        (0..len).map(|i| (idx as usize * 31 + i) as u8).collect()
    }

    #[test]
    fn round_trip() {
        let dir = TestDir::new("rt");
        let mut c = DiskCache::new(&dir.0, 64, 64 * 4).unwrap();
        assert_eq!(c.capacity_bytes(), 256);
        assert!(c.is_empty());
        assert_eq!(c.get(3), None);
        for i in 0..4 {
            c.put(i, &block(i, 64), 0);
        }
        assert_eq!(c.used_bytes(), 256);
        for i in 0..4 {
            assert!(c.contains(i));
            assert_eq!(c.get(i).unwrap(), block(i, 64));
        }
        assert_eq!(c.hits(), 4);
        // Oversized and empty blocks are refused.
        c.put(9, &[0u8; 65], 0);
        c.put(10, &[], 0);
        assert!(!c.contains(9) && !c.contains(10));
        c.clear();
        assert_eq!((c.used_bytes(), c.len()), (0, 0));
    }

    #[test]
    fn concurrent_readers_and_a_writer_never_see_torn_blocks() {
        use std::sync::Arc;
        let dir = TestDir::new("conc");
        let c = Arc::new(DiskCache::new(&dir.0, 256, 256 * 8).unwrap());
        let writer = {
            let c = Arc::clone(&c);
            std::thread::spawn(move || {
                // Twice the capacity: slots are recycled under the readers.
                for round in 0..4u64 {
                    for i in 0..16 {
                        c.put(i, &block(i, 256), round);
                    }
                }
            })
        };
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let c = Arc::clone(&c);
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    for _ in 0..400 {
                        for i in 0..16 {
                            if c.get_into(i, &mut buf) {
                                assert_eq!(buf, block(i, 256), "block {i} torn");
                            }
                        }
                    }
                })
            })
            .collect();
        writer.join().unwrap();
        for r in readers {
            r.join().unwrap();
        }
        // Whatever stayed is intact, and the index agrees with the disk.
        for i in 0..16 {
            if c.contains(i) {
                assert_eq!(c.get(i).unwrap(), block(i, 256));
            }
        }
        assert!(c.len() <= 8);
    }

    #[test]
    fn ring_wraps_and_evicts_behind_the_consumer_first() {
        let dir = TestDir::new("ring");
        let c = DiskCache::new(&dir.0, 16, 16 * 4).unwrap();
        // Ahead of the consumer first (oldest), then played blocks.
        for i in [10, 11, 12, 3] {
            c.put(i, &block(i, 16), 10);
        }
        c.put(13, &block(13, 16), 10);
        assert!(!c.contains(3), "played block goes first");
        assert!((10..=13).all(|b| c.contains(b)));
        // Nothing behind the consumer: the look-ahead is kept and a block
        // further ahead than all of it is not stored...
        c.put(14, &block(14, 16), 10);
        assert!(!c.contains(14));
        assert!((10..=13).all(|b| c.contains(b)));
        // ...while a nearer one replaces the block furthest ahead.
        c.put(9, &block(9, 16), 9);
        assert!(c.contains(9) && !c.contains(13));
        assert_eq!(c.get(9).unwrap(), block(9, 16));
        // Wraparound: many more blocks than slots, contents stay exact.
        for i in 100..140 {
            c.put(i, &block(i, 16), i);
        }
        assert_eq!(c.len(), 4);
        assert_eq!(c.used_bytes(), 64);
        for i in 136..140 {
            assert_eq!(c.get(i).unwrap(), block(i, 16));
        }
        // Re-putting a cached block refreshes its age instead of rewriting.
        c.put(136, &block(136, 16), 140);
        c.put(200, &block(200, 16), 140);
        assert!(c.contains(136) && !c.contains(137));
    }

    #[test]
    fn look_ahead_survives_played_blocks() {
        let dir = TestDir::new("ahead");
        let c = DiskCache::new(&dir.0, 16, 16 * 4).unwrap();
        // The stream's look-ahead fills the ring (reader at block 49).
        for i in 50..54 {
            c.put(i, &block(i, 16), 49);
        }
        // Blocks evicted from RAM behind the reader never displace it.
        for i in 40..49 {
            c.put(i, &block(i, 16), 49);
        }
        assert!((50..54).all(|b| c.contains(b)));
        assert!((40..49).all(|b| !c.contains(b)));
        // Once the reader passes them, played blocks are evicted first.
        c.put(54, &block(54, 16), 52);
        assert!(!c.contains(50) && c.contains(54));
        c.put(55, &block(55, 16), 53);
        assert!(!c.contains(51) && c.contains(55));
        assert_eq!(c.get(53).unwrap(), block(53, 16));
    }

    #[test]
    fn short_last_block() {
        let dir = TestDir::new("short");
        let c = DiskCache::new(&dir.0, 32, 32 * 2).unwrap();
        c.put(0, &block(0, 32), 0);
        c.put(1, &block(1, 7), 0);
        assert_eq!(c.get(1).unwrap(), block(1, 7));
        assert_eq!(c.used_bytes(), 39);
        // The short slot is reused by a full block cleanly.
        c.put(2, &block(2, 32), 5);
        c.put(3, &block(3, 32), 5);
        assert_eq!(c.get(3).unwrap(), block(3, 32));
        assert_eq!(c.used_bytes(), 64);
    }

    #[test]
    fn default_dirs_prefer_the_xdg_cache_over_tmp() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let xdg_dir = PathBuf::from(root).join("x").join("cache");
        let home_dir = PathBuf::from(root).join("home").join("u");
        let tmp = PathBuf::from(root).join("tmp").join("veylo-cache");
        let os = |p: &Path| Some(p.as_os_str().to_os_string());
        assert_eq!(
            dirs_from(os(&xdg_dir), os(&home_dir), tmp.clone()),
            vec![
                xdg_dir.join("veylo").join("stream-cache"),
                home_dir.join(".cache").join("veylo").join("stream-cache"),
                tmp.clone(),
            ]
        );
        // Unset, empty or relative XDG_CACHE_HOME: ~/.cache.
        for xdg in [
            None,
            Some(std::ffi::OsString::from("")),
            Some(std::ffi::OsString::from("relative/cache")),
        ] {
            assert_eq!(
                dirs_from(xdg, os(&home_dir), tmp.clone()),
                vec![
                    home_dir.join(".cache").join("veylo").join("stream-cache"),
                    tmp.clone()
                ]
            );
        }
        // XDG_CACHE_HOME = ~/.cache: listed once.
        assert_eq!(
            dirs_from(os(&home_dir.join(".cache")), os(&home_dir), tmp.clone()).len(),
            2
        );
        // Neither known: the temp dir only.
        assert_eq!(
            dirs_from(None, Some(std::ffi::OsString::from("")), tmp.clone()),
            vec![tmp.clone()]
        );
        // The real default is never under the temp dir while HOME/LOCALAPPDATA is known.
        let has_home = std::env::var_os("HOME").is_some_and(|h| Path::new(&h).is_absolute())
            || (cfg!(windows)
                && std::env::var_os("LOCALAPPDATA").is_some_and(|h| Path::new(&h).is_absolute()));
        if has_home {
            assert!(DiskCache::default_dir().ends_with("veylo/stream-cache"));
        }
    }

    /// Serialises the tests that change the process-wide cache root.
    static ROOT_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cache_root_comes_first() {
        let _lock = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("veylo-root-test-{}", std::process::id()));
        let previous = cache_root();
        set_cache_root(root.clone());
        let dirs = DiskCache::default_dirs();
        match previous {
            Some(p) => set_cache_root(p),
            None => clear_cache_root(),
        }
        assert_eq!(dirs[0], root.join("veylo").join("stream-cache"));
        assert_eq!(dirs.last(), Some(&DiskCache::temp_fallback_dir()));
        assert_eq!(
            dirs.iter().filter(|d| **d == dirs[0]).count(),
            1,
            "listed once: {dirs:?}"
        );
    }

    #[test]
    fn relative_cache_root_is_ignored() {
        // Like a relative XDG_CACHE_HOME.
        let _lock = ROOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let previous = cache_root();
        set_cache_root(PathBuf::from("relative/root"));
        let dirs = DiskCache::default_dirs();
        match previous {
            Some(p) => set_cache_root(p),
            None => clear_cache_root(),
        }
        assert!(dirs.iter().all(|d| !d.starts_with("relative")), "{dirs:?}");
    }

    #[test]
    fn explicit_dir_is_used_as_given() {
        let dir = TestDir::new("explicit");
        let nested = dir.0.join("a/b");
        let c = DiskCache::new(&nested, 32, 64).unwrap();
        c.put(0, &block(0, 32), 0);
        assert_eq!(c.get(0).unwrap(), block(0, 32));
        assert!(nested.is_dir(), "created in the given directory");
    }

    #[test]
    fn leaves_no_file_behind() {
        let dir = TestDir::new("drop");
        let c = DiskCache::new(&dir.0, 128, 128 * 8).unwrap();
        c.put(0, &block(0, 128), 0);
        // (Windows lists a delete-on-close file until its handle closes.)
        #[cfg(unix)]
        assert_eq!(dir.entries(), 0, "unlinked at creation");
        drop(c);
        assert_eq!(dir.entries(), 0, "removed on drop");
        assert!(
            DiskCache::new(&dir.0, 128, 64).is_err(),
            "less than one slot"
        );
    }

    #[test]
    fn a_full_disk_is_left_alone() {
        const MB: u64 = 1 << 20;
        assert_eq!(to_spare(256 * MB, None), Some(256 * MB));
        assert_eq!(to_spare(256 * MB, Some(900 * MB)), Some(256 * MB));
        assert_eq!(to_spare(256 * MB, Some(600 * MB)), Some(100 * MB));
        assert_eq!(
            to_spare(256 * MB, Some(540 * MB)),
            None,
            "40 MB are not worth it"
        );
        assert_eq!(to_spare(256 * MB, Some(100 * MB)), None);
        let free = crate::io::free_space(&std::env::temp_dir());
        assert!(free.is_some_and(|f| f > 0), "{free:?}");
        assert_eq!(crate::io::free_space(Path::new("/nowhere/at/all")), None);
    }
}
