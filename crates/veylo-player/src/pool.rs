//! Bounded plane-buffer pool for CPU [`crate::VideoFrame`]s and process
//! allocator trimming.
//!
//! Decoded 1080p/4K frames allocate 3–25 MiB per frame. Returning those
//! `Vec<u8>` allocations to a small bounded pool on [`crate::VideoFrame::drop`]
//! eliminates per-frame `mmap`/`munmap` syscalls, thousands of minor page
//! faults per frame, and redundant kernel page-zeroing while keeping RAM
//! tightly bounded and immediately reclaimable via [`clear`].

use std::sync::{Mutex, MutexGuard};

/// Buffers smaller than this are left to the standard allocator (avoids pool
/// overhead for tiny test frames).
const MIN_POOLED_BYTES: usize = 64 * 1024;
/// Maximum number of plane buffers kept idle in the pool at once: two
/// frames of three planes (I420) or three of two (NV12/P010).
const MAX_POOLED_BUFFERS: usize = 6;
/// Total capacity (bytes) held idle across all pooled plane buffers for
/// frames up to 4K NV12 (two frames of ~12.4 MiB) and 1080p of any format.
const MAX_POOLED_TOTAL_BYTES: usize = 28 * 1024 * 1024;
/// The budget follows the resolution class: this many times the largest
/// pooled plane, so two whole 4:2:0 frames always fit (a frame is its luma
/// plane plus half that again in chroma). For 4K P010 (16.6 MiB luma) that
/// is ~50 MiB, two frames, where the fixed budget held one and every other
/// frame went back to the allocator.
const BUDGET_PER_LARGEST_PLANE: usize = 3;
/// Largest single plane eligible for pooling (covers 4K P010 luma ~16.6 MiB).
const MAX_SINGLE_POOLED_BYTES: usize = 20 * 1024 * 1024;

/// The idle budget for a pool whose largest plane is `largest` bytes.
fn budget_for(largest: usize) -> usize {
    MAX_POOLED_TOTAL_BYTES.max(largest.saturating_mul(BUDGET_PER_LARGEST_PLANE))
}

struct PoolState {
    buffers: Vec<Vec<u8>>,
    total_cap: usize,
}

impl PoolState {
    const fn new() -> Self {
        Self {
            buffers: Vec::new(),
            total_cap: 0,
        }
    }
}

static PLANE_POOL: Mutex<PoolState> = Mutex::new(PoolState::new());

fn pool() -> &'static Mutex<PoolState> {
    #[cfg(test)]
    if let Some(own) = OWN.get() {
        return own;
    }
    &PLANE_POOL
}
/// Locks the pool. A thread that panicked while holding it (nothing in
/// here panics, but a poisoned lock must not disable pooling for the rest
/// of the process) leaves buffers that are still valid: the lock is taken
/// over and the byte count recomputed.
fn lock_pool() -> MutexGuard<'static, PoolState> {
    let pool = pool();
    pool.lock().unwrap_or_else(|poisoned| {
        pool.clear_poison();
        let mut pool = poisoned.into_inner();
        pool.total_cap = pool.buffers.iter().map(Vec::capacity).sum();
        pool
    })
}

/// Returns whether a buffer of capacity `cap` is a good fit for `need` bytes
/// without wasting excessive RAM.
#[inline]
fn fits(cap: usize, need: usize) -> bool {
    let max = need.saturating_add(need / 4).saturating_add(64 * 1024);
    (need..=max).contains(&cap)
}

/// Take a reusable buffer with at least `capacity` bytes reserved and `len == 0`,
/// ready for `extend_from_slice` without zero-filling.
pub fn take_plane_empty(capacity: usize) -> Vec<u8> {
    if capacity >= MIN_POOLED_BYTES {
        let mut pool = lock_pool();
        if let Some(idx) = pool
            .buffers
            .iter()
            .position(|b| fits(b.capacity(), capacity))
        {
            let mut buf = pool.buffers.swap_remove(idx);
            pool.total_cap = pool.total_cap.saturating_sub(buf.capacity());
            buf.clear();
            return buf;
        }
    }
    Vec::with_capacity(capacity)
}

/// Take a reusable buffer of exact length `len` whose contents will be
/// completely overwritten by the caller.
///
/// Recycled buffers retain their previous initialized length so reusing a
/// same-sized plane avoids `memset(0)` entirely in safe Rust. Among the
/// buffers that fit, one already initialized to at least `len` bytes is
/// preferred, so only a pool holding nothing but shorter buffers pays a
/// (tail-only) zero fill.
///
/// The contents are unspecified: stale bytes of an earlier frame when a
/// pooled buffer is reused, zeros when it is freshly allocated (or for a
/// size the pool does not cover). They are always initialized, so this is
/// sound, but a caller must write every byte it later reads; one that
/// needs zeros (padding, a partial write) must clear the buffer itself.
pub fn take_plane_writable(len: usize) -> Vec<u8> {
    if len >= MIN_POOLED_BYTES {
        let mut pool = lock_pool();
        if let Some(idx) = pick_writable(&pool.buffers, len) {
            let mut buf = pool.buffers.swap_remove(idx);
            pool.total_cap = pool.total_cap.saturating_sub(buf.capacity());
            drop(pool);
            if buf.len() >= len {
                buf.truncate(len);
            } else {
                // Zero only the never-initialized tail, outside the lock.
                buf.resize(len, 0);
            }
            return buf;
        }
    }
    vec![0u8; len]
}

/// The pooled buffer to reuse for a `len`-byte writable plane: the first
/// fitting buffer whose initialized length already covers `len` (no zero
/// fill at all), else the fitting buffer with the longest initialized
/// prefix (smallest tail to zero).
fn pick_writable(buffers: &[Vec<u8>], len: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (i, b) in buffers.iter().enumerate() {
        if !fits(b.capacity(), len) {
            continue;
        }
        if b.len() >= len {
            return Some(i);
        }
        if best.is_none_or(|(_, l)| b.len() > l) {
            best = Some((i, b.len()));
        }
    }
    best.map(|(i, _)| i)
}

/// Return a plane buffer to the pool if it is large enough to benefit from
/// reuse and fits within the pool's memory budget.
pub fn recycle_plane(buf: Vec<u8>) {
    let cap = buf.capacity();
    if !(MIN_POOLED_BYTES..=MAX_SINGLE_POOLED_BYTES).contains(&cap) {
        return;
    }
    // Evicted buffers (and `buf` itself when it no longer fits) are dropped
    // after the lock is released: freeing a multi-MiB plane is a `munmap`,
    // which must never stall decoders waiting on `PLANE_POOL`.
    let mut evicted: Vec<Vec<u8>> = Vec::new();
    let rejected = {
        let mut pool = lock_pool();
        // The resolution class of what is being pooled now: the newest
        // plane counts, so a drop from 4K to 1080p shrinks the budget
        // again as the large planes are evicted.
        let largest = pool
            .buffers
            .iter()
            .map(Vec::capacity)
            .chain(std::iter::once(cap))
            .max()
            .unwrap_or(cap);
        let budget = budget_for(largest);
        while pool.buffers.len() >= MAX_POOLED_BUFFERS
            || pool.total_cap.saturating_add(cap) > budget
        {
            if pool.buffers.is_empty() {
                break;
            }
            let old = pool.buffers.remove(0);
            pool.total_cap = pool.total_cap.saturating_sub(old.capacity());
            evicted.push(old);
        }
        if pool.total_cap.saturating_add(cap) <= budget {
            pool.total_cap += cap;
            pool.buffers.push(buf);
            None
        } else {
            Some(buf)
        }
    };
    drop(rejected);
    drop(evicted);
}

/// Drop every pooled plane buffer so memory is released on playback stop/close.
///
/// The buffers are moved out under the lock and freed after it is released.
pub fn clear() {
    let drained = {
        let mut pool = lock_pool();
        pool.total_cap = 0;
        std::mem::take(&mut pool.buffers)
    };
    drop(drained);
}

/// Idle plane buffers and their total capacity in bytes (diagnostics/tests).
pub fn stats() -> (usize, usize) {
    let pool = lock_pool();
    (pool.buffers.len(), pool.total_cap)
}

/// Tells the C library of Linux how to keep memory, once, when the app begins.
///
/// Large pieces by themselves for good, each of which goes back to the system once it is freed. It
/// begins like that, but moves its bound up with the first such piece that is freed, to as much as
/// 32 MB: from then on pictures lie between the small things of whichever threads asked for them, and
/// what they leave stays with these. (384 KB: more than what comes and goes with every picture on the
/// screen. A film in 4K takes some 40 MB less at its most, and 100 and more once it plays.)
///
/// And eight places in all for small things. It gives each new thread one of its own, eight for every
/// core there is, and what is freed in one is of no use in another. (Some 20 MB on Home.)
pub fn settle_the_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const TRIM_THRESHOLD: libc::c_int = -1;
        const MMAP_THRESHOLD: libc::c_int = -3;
        const ARENA_MAX: libc::c_int = -8;
        const LARGE: libc::c_int = 384 << 10;
        unsafe extern "C" {
            fn mallopt(which: libc::c_int, value: libc::c_int) -> libc::c_int;
        }
        // SAFETY: each only sets a bound, and takes no pointers.
        unsafe {
            mallopt(ARENA_MAX, 8);
            mallopt(MMAP_THRESHOLD, LARGE);
            // (Twice as much, as the library itself has it.)
            mallopt(TRIM_THRESHOLD, 2 * LARGE);
        }
    }
}

/// Hint the platform C allocator to return freed heap arenas to the OS.
/// Useful after closing a player session (large decoder/frame buffers).
///
/// glibc Linux: `malloc_trim(0)`. Android: bionic `mallopt(M_PURGE, 0)`
/// (API 28+), looked up at run time so older releases (no `mallopt`, or
/// one that rejects `M_PURGE`) simply skip it.
pub fn trim_process_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: glibc `malloc_trim(0)` is thread-safe and takes no pointers.
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> libc::c_int;
        }
        unsafe {
            let _ = malloc_trim(0);
        }
    }
    #[cfg(target_os = "android")]
    {
        android_purge();
    }
}

#[cfg(target_os = "android")]
fn android_purge() {
    use std::sync::OnceLock;
    /// bionic `M_PURGE` (API 28+): release all cached/free pages.
    const M_PURGE: libc::c_int = -101;
    type Mallopt = unsafe extern "C" fn(libc::c_int, libc::c_int) -> libc::c_int;
    static MALLOPT: OnceLock<Option<Mallopt>> = OnceLock::new();
    let f = MALLOPT.get_or_init(|| {
        // SAFETY: looking up a libc symbol by a NUL-terminated name.
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallopt".as_ptr()) };
        if sym.is_null() {
            None
        } else {
            // SAFETY: bionic's `int mallopt(int, int)`.
            Some(unsafe { std::mem::transmute::<*mut libc::c_void, Mallopt>(sym) })
        }
    });
    if let Some(mallopt) = f {
        // SAFETY: thread-safe; an unsupported option just returns 0.
        let _ = unsafe { mallopt(M_PURGE, 0) };
    }
}

#[cfg(test)]
thread_local! {
    static OWN: std::cell::Cell<Option<&'static Mutex<PoolState>>> =
        const { std::cell::Cell::new(None) };
}
/// Tests run side by side, and their decoders all use the process' pool: one that looks at what is in it has a pool
/// of its own, for its thread.
#[cfg(test)]
pub(crate) fn own_pool() {
    OWN.set(Some(Box::leak(Box::new(Mutex::new(PoolState::new())))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycles_and_clears_large_planes() {
        own_pool();
        let len = 128 * 1024;
        let mut buf = take_plane_writable(len);
        assert_eq!(buf.len(), len);
        buf[0] = 42;
        let ptr = buf.as_ptr();
        recycle_plane(buf);

        let reused = take_plane_writable(len);
        assert_eq!(reused.len(), len);
        assert_eq!(reused.as_ptr(), ptr, "pooled buffer should be reused");
        recycle_plane(reused);

        let empty = take_plane_empty(len);
        assert!(empty.is_empty());
        assert!(empty.capacity() >= len);
        assert_eq!(empty.as_ptr(), ptr);
        recycle_plane(empty);

        clear();
    }

    #[test]
    fn writable_prefers_initialized_buffers() {
        own_pool();
        let len = 256 * 1024;
        let short = Vec::<u8>::with_capacity(len + 1024);
        let short_ptr = short.as_ptr();
        let mut full = vec![7u8; len + 1024];
        full.truncate(len + 512);
        let full_ptr = full.as_ptr();
        recycle_plane(short);
        recycle_plane(full);

        let got = take_plane_writable(len);
        assert_eq!(got.len(), len);
        assert_eq!(got.as_ptr(), full_ptr, "initialized buffer preferred");
        assert!(got.iter().all(|&b| b == 7), "no zero fill of reused bytes");

        // Only the short one left: it is zero-filled up to `len`.
        let tail = take_plane_writable(len);
        assert_eq!(tail.as_ptr(), short_ptr);
        assert_eq!(tail.len(), len);
        assert!(tail.iter().all(|&b| b == 0));
        clear();
    }

    #[test]
    fn eviction_and_clear_keep_the_budget() {
        own_pool();
        let len = 128 * 1024;
        for _ in 0..(MAX_POOLED_BUFFERS + 3) {
            recycle_plane(vec![1u8; len]);
        }
        let (n, total) = stats();
        assert_eq!(n, MAX_POOLED_BUFFERS);
        assert!(total <= MAX_POOLED_TOTAL_BYTES);
        // A plane too big for the remaining budget evicts older ones.
        recycle_plane(vec![2u8; MAX_SINGLE_POOLED_BYTES]);
        let (_, total) = stats();
        assert!(total <= MAX_POOLED_TOTAL_BYTES);
        clear();
        assert_eq!(stats(), (0, 0));
        // Trimming is always safe to call.
        trim_process_memory();
    }

    /// 4K P010: 16.6 MB luma and 8.3 MB interleaved chroma per frame.
    const UHD_P010_LUMA: usize = 3840 * 2160 * 2;
    const UHD_P010_CHROMA: usize = UHD_P010_LUMA / 2;

    #[test]
    fn two_4k_p010_frames_stay_pooled() {
        own_pool();
        for _ in 0..2 {
            recycle_plane(vec![0u8; UHD_P010_LUMA]);
            recycle_plane(vec![0u8; UHD_P010_CHROMA]);
        }
        let (n, total) = stats();
        assert_eq!(n, 4, "both frames' planes are kept");
        assert_eq!(total, 2 * (UHD_P010_LUMA + UHD_P010_CHROMA));
        // A 1080p plane afterwards keeps the budget of the 4K class while
        // 4K planes are still pooled, and it stays bounded.
        recycle_plane(vec![0u8; 1920 * 1080]);
        let (_, total) = stats();
        assert!(total <= budget_for(UHD_P010_LUMA));
        // Small frames alone keep the small fixed budget.
        clear();
        for _ in 0..MAX_POOLED_BUFFERS {
            recycle_plane(vec![0u8; 1920 * 1080 * 2]);
        }
        let (_, total) = stats();
        assert!(total <= MAX_POOLED_TOTAL_BYTES);
        clear();
    }

    #[test]
    fn a_poisoned_lock_does_not_disable_the_pool() {
        own_pool();
        recycle_plane(vec![0u8; 256 * 1024]);
        let own = pool();
        let _ = std::thread::spawn(|| {
            let _held = own.lock().unwrap_or_else(|p| p.into_inner());
            panic!("poison the pool");
        })
        .join();
        assert_eq!(stats(), (1, 256 * 1024), "the pool is recovered");
        assert!(!own.is_poisoned());
        let len = 256 * 1024;
        let got = take_plane_writable(len);
        assert_eq!(got.len(), len);
        recycle_plane(got);
        assert_eq!(stats().0, 1, "still pooling");
        clear();
    }

    #[test]
    fn clear_does_not_hold_the_lock_while_freeing() {
        own_pool();
        recycle_plane(vec![0u8; 512 * 1024]);
        clear();
        // The lock is free (and not poisoned) right after.
        assert!(pool().try_lock().is_ok());
    }
}
