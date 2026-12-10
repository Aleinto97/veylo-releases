//! Bounded plane-buffer pool for CPU [`crate::VideoFrame`]s and process
//! allocator trimming.
//!
//! Decoded 1080p/4K frames allocate 3–25 MiB per frame. Returning those
//! `Vec<u8>` allocations to a small bounded pool on [`crate::VideoFrame::drop`]
//! eliminates per-frame `mmap`/`munmap` syscalls, thousands of minor page
//! faults per frame, and redundant kernel page-zeroing while keeping RAM
//! tightly bounded and immediately reclaimable via [`clear`].

use std::sync::Mutex;

/// Buffers smaller than this are left to the standard allocator (avoids pool
/// overhead for tiny test frames).
const MIN_POOLED_BYTES: usize = 64 * 1024;
/// Maximum number of plane buffers kept idle in the pool at once.
const MAX_POOLED_BUFFERS: usize = 4;
/// Maximum total capacity (bytes) held idle across all pooled plane buffers:
/// enough for one full 4K P010 frame (~25 MiB), two 4K NV12 frames, or four
/// 1080p NV12 frames without bloating idle RSS.
const MAX_POOLED_TOTAL_BYTES: usize = 28 * 1024 * 1024;
/// Largest single plane eligible for pooling (covers 4K P010 luma ~16.6 MiB).
const MAX_SINGLE_POOLED_BYTES: usize = 20 * 1024 * 1024;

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
        if let Ok(mut pool) = PLANE_POOL.lock() {
            if let Some(idx) = pool.buffers.iter().position(|b| fits(b.capacity(), capacity)) {
                let mut buf = pool.buffers.swap_remove(idx);
                pool.total_cap = pool.total_cap.saturating_sub(buf.capacity());
                buf.clear();
                return buf;
            }
        }
    }
    Vec::with_capacity(capacity)
}

/// Take a reusable buffer of exact length `len` whose contents will be
/// completely overwritten by the caller.
///
/// Recycled buffers retain their previous initialized length so reusing a
/// same-sized plane avoids `memset(0)` entirely in safe Rust.
pub fn take_plane_writable(len: usize) -> Vec<u8> {
    if len >= MIN_POOLED_BYTES {
        if let Ok(mut pool) = PLANE_POOL.lock() {
            if let Some(idx) = pool.buffers.iter().position(|b| fits(b.capacity(), len)) {
                let mut buf = pool.buffers.swap_remove(idx);
                pool.total_cap = pool.total_cap.saturating_sub(buf.capacity());
                if buf.len() >= len {
                    buf.truncate(len);
                } else {
                    buf.resize(len, 0);
                }
                return buf;
            }
        }
    }
    vec![0u8; len]
}

/// Return a plane buffer to the pool if it is large enough to benefit from
/// reuse and fits within the pool's memory budget.
pub fn recycle_plane(buf: Vec<u8>) {
    let cap = buf.capacity();
    if !(MIN_POOLED_BYTES..=MAX_SINGLE_POOLED_BYTES).contains(&cap) {
        return;
    }
    let Ok(mut pool) = PLANE_POOL.lock() else {
        return;
    };
    while pool.buffers.len() >= MAX_POOLED_BUFFERS
        || pool.total_cap.saturating_add(cap) > MAX_POOLED_TOTAL_BYTES
    {
        if pool.buffers.is_empty() {
            break;
        }
        let evicted = pool.buffers.remove(0);
        pool.total_cap = pool.total_cap.saturating_sub(evicted.capacity());
    }
    if pool.total_cap.saturating_add(cap) <= MAX_POOLED_TOTAL_BYTES {
        pool.total_cap += cap;
        pool.buffers.push(buf);
    }
}

/// Drop every pooled plane buffer so memory is released on playback stop/close.
pub fn clear() {
    if let Ok(mut pool) = PLANE_POOL.lock() {
        pool.buffers.clear();
        pool.total_cap = 0;
    }
}

/// Hint the platform C allocator to return freed heap arenas to the OS.
/// Useful after closing a player session (large decoder/frame buffers).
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycles_and_clears_large_planes() {
        clear();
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
}
