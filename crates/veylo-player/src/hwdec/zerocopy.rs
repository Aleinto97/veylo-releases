//! Shared plumbing for zero-copy output: what a decode step produced
//! (a CPU copy or an exported DMA-BUF), the export of one decoded VA
//! surface, and the leases that keep a decoder from reusing a surface
//! whose exported frame is still alive (queued, pending or on screen).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use super::dmabuf;
use super::ffi::VASurfaceID;
use super::vaapi::Display;
use crate::bitstream::PictureColor;
use crate::{
    DmaBufExport, DmaBufObject, LeaseNotify, PixelFormat, Result, SurfaceLease, SurfaceLeaseInner,
    VideoFrame, ZeroCopyFrame,
};

/// Spare surfaces every decoder's pool gets on top of its DPB, for
/// exported frames that are still alive: 1 queued in the engine, 1 in the
/// frame channel, 1 pending and 1 latest (paused) in the host, plus
/// headroom. A surface with a live [`ZeroCopyFrame`] is never reused (see
/// [`ZeroCopy::pick_free`]).
///
/// Spare surface IDs cost nothing until first decoded into: on V4L2
/// request drivers (Apple AVD) each surface's CAPTURE buffer comes out of
/// contiguous CMA memory (~36 MiB for 4K P010) the first time it is used,
/// so `pick_free` always takes the lowest free index and surfaces past
/// what playback really needs are never touched.
pub(super) const OUTPUT_HOLD: usize = 6;

/// One output picture of a decode call.
#[derive(Debug)]
pub(super) enum Decoded {
    Frame(VideoFrame),
    DmaBuf(ZeroCopyFrame),
}

/// Split decode output into CPU frames (the copy path never yields
/// DMA-BUFs; a stray one is dropped with its fd).
pub(super) fn into_frames(out: Vec<Decoded>) -> Vec<VideoFrame> {
    out.into_iter()
        .filter_map(|d| match d {
            Decoded::Frame(f) => Some(f),
            Decoded::DmaBuf(_) => None,
        })
        .collect()
}

/// Split decode output into zero-copy frames.
pub(super) fn into_dmabufs(out: Vec<Decoded>) -> Vec<ZeroCopyFrame> {
    out.into_iter()
        .filter_map(|d| match d {
            Decoded::DmaBuf(f) => Some(f),
            Decoded::Frame(_) => None,
        })
        .collect()
}

/// Describes the picture held by an exported surface.
pub(super) struct ExportInfo {
    pub display_width: u32,
    pub display_height: u32,
    pub pts_secs: f64,
    pub format: PixelFormat,
    /// Colour, range, HDR metadata, aspect ratio and rotation.
    pub color: PictureColor,
    /// Top-left corner of the visible picture in the surface (the
    /// conformance window's left / top offsets).
    pub crop_origin: (u32, u32),
    /// Where the chroma samples sit.
    pub chroma_location: crate::ChromaLocation,
}

/// A CPU-memory picture described by `color`.
#[allow(clippy::too_many_arguments)]
pub(super) fn video_frame(
    width: u32,
    height: u32,
    pts_secs: f64,
    format: PixelFormat,
    color: &PictureColor,
    y_plane: Vec<u8>,
    y_stride: u32,
    uv_plane: Vec<u8>,
    uv_stride: u32,
) -> VideoFrame {
    VideoFrame {
        width,
        height,
        pts_secs,
        format,
        color_space: color.color_space,
        transfer: color.transfer,
        color_range: color.color_range,
        hdr_metadata: color.hdr_metadata,
        sar: color.sar,
        rotation_deg: color.rotation_deg,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        chroma_location: crate::ChromaLocation::default(),
        dovi: None,
    }
}

/// The same buffers under new fds (`F_DUPFD_CLOEXEC`).
fn duplicate_export(export: &DmaBufExport) -> std::io::Result<DmaBufExport> {
    Ok(DmaBufExport {
        width: export.width,
        height: export.height,
        fourcc: export.fourcc,
        modifier: export.modifier,
        fd: export.fd.try_clone()?,
        second: match &export.second {
            Some(second) => Some(DmaBufObject {
                fd: second.fd.try_clone()?,
                modifier: second.modifier,
            }),
            None => None,
        },
        planes: export.planes.clone(),
    })
}

/// Whether DMA-BUF export works for a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExportSupport {
    Unknown,
    Works,
    Unsupported,
}

/// How long [`ZeroCopy::pick_free`] waits for a delivered frame to give
/// its surface back before growing the pool instead: one 60 Hz vsync
/// (16.7 ms) plus a GPU draw with margin, and short enough not to matter
/// if the display side holds the frame for long (paused, minimized).
const DISPLAY_LEASE_WAIT: Duration = Duration::from_millis(50);

/// One exported frame's lease as the decoder sees it.
struct LeaseWatch {
    surface: VASurfaceID,
    /// Alive while any clone of the frame's lease is.
    lease: Weak<SurfaceLeaseInner>,
    /// Whether the frame went to the display side.
    delivered: Arc<AtomicBool>,
    /// Which delivery it was (0: none yet), see [`SurfaceLease::watch_turn`].
    turn: Arc<AtomicU64>,
}

/// Zero-copy state each decoder carries.
pub(super) struct ZeroCopy {
    /// Set while a `decode_dmabuf` / `flush_dmabuf` call is running.
    pub active: bool,
    pub support: ExportSupport,
    /// One entry per exported frame; a surface is leased while any of its
    /// frames is alive.
    leases: Vec<LeaseWatch>,
    /// Signalled whenever a lease of this decoder drops.
    notify: LeaseNotify,
    /// Surfaces exported at least once, so known to own a decoded buffer
    /// (on V4L2 request drivers, a CMA CAPTURE buffer). Reusing one costs
    /// nothing; any other surface may need a fresh allocation.
    allocated: Vec<VASurfaceID>,
    /// One export per surface of the current pool, reused for its later
    /// frames (each frame gets a `dup` of the fd): `vaExportSurfaceHandle`
    /// is a driver round trip with its own allocations, and the same
    /// buffer lets the renderer reuse its EGLImages. Cleared with the pool.
    exports: Vec<(VASurfaceID, DmaBufExport)>,
}

impl ZeroCopy {
    /// For surfaces decoded by the card with this DRM node. Another card cannot show them where
    /// they are (its driver takes no other maker's buffers): they are copied, as without it.
    pub fn on(card: &str) -> Self {
        let mut zc = Self::new();
        if super::drawing_card().is_some_and(|drawing| drawing != card) {
            log::info!("hwdec: {card} decodes, another card draws: pictures are copied");
            zc.support = ExportSupport::Unsupported;
        }
        zc
    }

    pub fn new() -> Self {
        Self {
            active: false,
            support: ExportSupport::Unknown,
            leases: Vec::new(),
            notify: Default::default(),
            allocated: Vec::new(),
            exports: Vec::new(),
        }
    }

    /// Forget leased surfaces (their pool was destroyed; frames still
    /// alive keep their DMA-BUF memory through their own fds).
    pub fn release_all(&mut self) {
        self.leases.clear();
        self.allocated.clear();
        // The pool's surfaces are gone, and the driver may hand out the
        // same ids for the next one.
        self.exports.clear();
    }

    /// A DMA-BUF of `surface`: a duplicate of its cached export, or a new
    /// export (then cached).
    fn export_cached(&mut self, display: &Display, surface: VASurfaceID) -> Result<DmaBufExport> {
        if let Some((_, cached)) = self.exports.iter().find(|(s, _)| *s == surface) {
            match duplicate_export(cached) {
                Ok(dup) => return Ok(dup),
                Err(e) => {
                    log::debug!("dup of a cached VA export failed ({e}); exporting again");
                    self.exports.retain(|(s, _)| *s != surface);
                }
            }
        }
        let export = dmabuf::export_surface(display, surface)?;
        let dup = duplicate_export(&export).map_err(|e| {
            crate::PlayerError::HwDec(format!("duplicating a VA export failed: {e}"))
        })?;
        // A pool holds a few dozen surfaces at most.
        if self.exports.len() >= 64 {
            self.exports.remove(0);
        }
        self.exports.push((surface, export));
        Ok(dup)
    }

    /// Record a new exported frame of `surface`; the returned lease goes
    /// into that frame.
    fn lease(&mut self, surface: VASurfaceID) -> SurfaceLease {
        self.prune_leases();
        if !self.allocated.contains(&surface) {
            self.allocated.push(surface);
        }
        let lease = SurfaceLease::new(Arc::clone(&self.notify));
        let (weak, delivered) = lease.watch();
        self.leases.push(LeaseWatch {
            surface,
            lease: weak,
            delivered,
            turn: lease.watch_turn(),
        });
        lease
    }

    fn prune_leases(&mut self) {
        self.leases.retain(|l| l.lease.strong_count() > 0);
    }

    fn live_leases(&self, surface: VASurfaceID) -> impl Iterator<Item = &LeaseWatch> {
        self.leases
            .iter()
            .filter(move |l| l.surface == surface && l.lease.strong_count() > 0)
    }

    /// Whether a frame exported from `surface` is still alive.
    fn is_leased(&self, surface: VASurfaceID) -> bool {
        self.live_leases(surface).next().is_some()
    }

    /// Whether `surface` is leased only by frames already delivered to the
    /// display side, which hands them back within a frame or two. Frames
    /// still on the decode thread (the engine queue, a decode call's
    /// output) are not waited for: they may only drop after this call.
    fn is_only_delivered_leased(&self, surface: VASurfaceID) -> bool {
        let mut live = self.live_leases(surface).peekable();
        live.peek().is_some() && live.all(|l| l.delivered.load(Ordering::Acquire))
    }

    /// The surface of the picture delivered last. The display side shows it
    /// until the next one is delivered, and the thread that decodes is the
    /// one that delivers: it never comes back while the decoder waits.
    fn on_screen(&self) -> Option<VASurfaceID> {
        self.leases
            .iter()
            .filter(|l| l.lease.strong_count() > 0)
            .map(|l| (l.turn.load(Ordering::Acquire), l.surface))
            .filter(|&(turn, _)| turn > 0)
            .max()
            .map(|(_, surface)| surface)
    }

    /// Wait for `surface` and export it as a DMA-BUF.
    pub fn export(
        &mut self,
        display: &Display,
        surface: VASurfaceID,
        info: ExportInfo,
    ) -> Result<ZeroCopyFrame> {
        display.sync(surface)?;
        let dmabuf = match self.export_cached(display, surface) {
            Ok(d) => d,
            Err(e) => {
                if self.support == ExportSupport::Unknown {
                    log::warn!("VA surface DMA-BUF export unavailable: {e}");
                    self.support = ExportSupport::Unsupported;
                }
                return Err(e);
            }
        };
        self.support = ExportSupport::Works;
        let lease = self.lease(surface);
        Ok(ZeroCopyFrame {
            dmabuf,
            display_width: info.display_width,
            display_height: info.display_height,
            pts_secs: info.pts_secs,
            format: info.format,
            color_space: info.color.color_space,
            transfer: info.color.transfer,
            surface_lease: Some(lease),
            color_range: info.color.color_range,
            hdr_metadata: info.color.hdr_metadata,
            sar: info.color.sar,
            rotation_deg: info.color.rotation_deg,
            crop_origin: info.crop_origin,
            chroma_location: info.chroma_location,
            deinterlace: None,
            dovi: None,
        })
    }

    /// A surface of `pool` to decode into: one neither `in_use` by the
    /// decoder nor leased by a live exported frame, preferring surfaces
    /// that already own a buffer.
    ///
    /// A surface is free again as soon as its last frame is dropped: the
    /// renderer submits (`glFlush`) its draw before the host drops the
    /// frame, so the GPU's read fence sits on the DMA-BUF, and the driver
    /// waits on that fence before decoding into it again.
    ///
    /// On V4L2 request drivers each surface first decoded into allocates
    /// a CAPTURE buffer from contiguous CMA memory (~49 MiB for 4K P010),
    /// which can run out. So, in order:
    /// 1. the lowest free surface that was exported before;
    /// 2. if none, but one is held only by a frame the display side had
    ///    before the one on screen, wait up to [`DISPLAY_LEASE_WAIT`] for it
    ///    to come back (a few ms) rather than touch a new surface;
    /// 3. the lowest free surface of the whole pool.
    pub fn pick_free(
        &mut self,
        pool: &[VASurfaceID],
        in_use: impl Fn(VASurfaceID) -> bool,
    ) -> Option<VASurfaceID> {
        self.prune_leases();
        let free_allocated = |zc: &Self| {
            pool.iter()
                .copied()
                .find(|&s| zc.allocated.contains(&s) && !in_use(s) && !zc.is_leased(s))
        };
        let on_screen = self.on_screen();
        let displaying = |zc: &Self| {
            pool.iter().any(|&s| {
                zc.allocated.contains(&s)
                    && !in_use(s)
                    && Some(s) != on_screen
                    && zc.is_only_delivered_leased(s)
            })
        };

        // Step 1: an already allocated surface is free.
        if let Some(s) = free_allocated(self) {
            return Some(s);
        }

        // Step 2: one is about to be released by the display side.
        if displaying(self) {
            let notify = Arc::clone(&self.notify);
            let deadline = Instant::now() + DISPLAY_LEASE_WAIT;
            // Lease drops lock this mutex after their strong count reaches
            // 0, so checking under it and then waiting loses no wakeup.
            let mut guard = notify.0.lock().unwrap_or_else(|e| e.into_inner());
            let found = loop {
                if let Some(s) = free_allocated(self) {
                    break Some(s);
                }
                if !displaying(self) {
                    break None;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break None;
                }
                let (g, res) = notify
                    .1
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
                if res.timed_out() {
                    break free_allocated(self);
                }
            };
            drop(guard);
            self.prune_leases();
            if found.is_some() {
                return found;
            }
            log::debug!(
                "display side kept its surface for {DISPLAY_LEASE_WAIT:?}; growing the pool"
            );
        }

        // Step 3: any free surface, growing the set ever decoded into.
        let s = pool
            .iter()
            .copied()
            .find(|&s| !in_use(s) && !self.is_leased(s));
        if s.is_none() {
            log::warn!(
                "no free VA surface: {} leased by live frames, pool of {}",
                self.leases.len(),
                pool.len()
            );
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorSpace, TransferFunction};

    #[test]
    fn pick_free_takes_the_lowest_free_index() {
        let mut zc = ZeroCopy::new();
        let pool = [1, 2, 3, 4];
        assert_eq!(zc.pick_free(&pool, |_| false), Some(1));
        assert_eq!(zc.pick_free(&pool, |s| s == 1), Some(2));
        assert_eq!(zc.pick_free(&pool, |s| s <= 3), Some(4));
        assert_eq!(zc.pick_free(&pool, |_| true), None);
        // A frame just exported and dropped is the first pick again, not a
        // fresh surface further up the pool.
        let lease = zc.lease(1);
        drop(lease);
        assert_eq!(zc.pick_free(&pool, |_| false), Some(1));
        zc.release_all();
        assert_eq!(zc.pick_free(&pool, |_| false), Some(1));
        let out = vec![Decoded::Frame(VideoFrame {
            width: 2,
            height: 2,
            pts_secs: 0.0,
            format: PixelFormat::Nv12,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            y_plane: vec![0; 4],
            y_stride: 2,
            uv_plane: vec![128; 2],
            uv_stride: 2,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        })];
        assert!(into_dmabufs(out).is_empty());
    }

    #[test]
    fn leased_surface_is_never_picked_while_its_frame_lives() {
        let mut zc = ZeroCopy::new();
        let pool = [1, 2, 3, 4];
        // Surface 1's frame is still alive (queued, pending or shown): it
        // is skipped even though it is the lowest index and not in use.
        let lease = zc.lease(1);
        assert_eq!(zc.pick_free(&pool, |_| false), Some(2));
        assert_eq!(zc.pick_free(&pool, |s| s != 1), None);
        assert_eq!(zc.pick_free(&pool, |s| s == 2), Some(3));
        // More live frames: each leased surface is skipped.
        let others: Vec<_> = [2, 3].iter().map(|&s| zc.lease(s)).collect();
        assert_eq!(zc.pick_free(&pool, |_| false), Some(4));
        assert_eq!(zc.pick_free(&pool, |s| s == 4), None);
        drop(others);
        assert_eq!(zc.pick_free(&pool, |_| false), Some(2));

        // The frame is dropped: the surface is the lowest-index pick again.
        drop(lease);
        assert!(!zc.is_leased(1));
        assert_eq!(zc.pick_free(&pool, |_| false), Some(1));
        assert!(zc.leases.is_empty());
    }

    #[test]
    fn steady_playback_cycles_through_few_surfaces() {
        // One frame queued and one on screen at a time: decoding never
        // touches more than the in-use references plus those two.
        let mut zc = ZeroCopy::new();
        let pool: Vec<VASurfaceID> = (0..12).collect();
        let mut queued = None;
        let mut highest = 0;
        for _ in 0..100 {
            let s = zc.pick_free(&pool, |_| false).unwrap();
            highest = highest.max(s);
            let frame = zc.lease(s);
            // The previously queued frame is shown, then dropped.
            drop(queued.replace(frame));
        }
        assert!(highest <= 1, "touched surface {highest}");
    }

    #[test]
    fn leases_follow_every_clone_of_the_frame() {
        let mut zc = ZeroCopy::new();
        let pool = [7, 8];
        let a = zc.lease(7);
        let b = a.clone();
        let c = zc.lease(7); // a second frame of the same surface
        drop(a);
        assert_eq!(zc.pick_free(&pool, |s| s == 8), None);
        drop(b);
        assert_eq!(zc.pick_free(&pool, |s| s == 8), None);
        drop(c);
        assert_eq!(zc.pick_free(&pool, |s| s == 8), Some(7));
        zc.lease(8);
        zc.release_all();
        assert!(zc.leases.is_empty());
    }

    /// Surfaces 0..=3 in the DPB, surface 4 exported and drawn by the
    /// display side; 5 and up were never decoded into.
    fn dpb_full_with_displayed_frame(zc: &mut ZeroCopy) -> SurfaceLease {
        for s in 0..4 {
            drop(zc.lease(s));
        }
        zc.lease(4)
    }

    #[test]
    fn waits_for_a_delivered_frame_instead_of_a_new_surface() {
        let mut zc = ZeroCopy::new();
        let pool: Vec<VASurfaceID> = (0..10).collect();
        let shown = dpb_full_with_displayed_frame(&mut zc);
        shown.mark_delivered();
        // The next picture is on its way to the screen and replaces it.
        let next = zc.lease(9);
        next.mark_delivered();
        let renderer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            drop(shown);
        });
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(4));
        assert!(start.elapsed() < DISPLAY_LEASE_WAIT);
        renderer.join().unwrap();
        drop(next);
        zc.prune_leases();
        assert!(zc.leases.is_empty());
    }

    /// The start of every film: the display keeps the only picture it has
    /// until the decoder's thread brings the next one. Waiting for it cost
    /// 50 ms per new surface, a stall of up to 170 ms in the first pictures.
    #[test]
    fn the_picture_on_screen_is_not_waited_for() {
        let mut zc = ZeroCopy::new();
        let pool: Vec<VASurfaceID> = (0..10).collect();
        let on_screen = dpb_full_with_displayed_frame(&mut zc);
        on_screen.mark_delivered();
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(5));
        assert!(start.elapsed() < Duration::from_millis(10));
        drop(on_screen);
    }

    #[test]
    fn frames_still_on_the_decode_thread_are_not_waited_for() {
        // Queued in the engine (not delivered): it cannot drop while the
        // decoder blocks, so a new surface is taken at once.
        let mut zc = ZeroCopy::new();
        let pool: Vec<VASurfaceID> = (0..10).collect();
        let queued = dpb_full_with_displayed_frame(&mut zc);
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(5));
        assert!(start.elapsed() < Duration::from_millis(10));
        // A delivered clone of a surface also leased by an undelivered
        // frame is not waited for either.
        let other = zc.lease(4);
        other.mark_delivered();
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(5));
        assert!(start.elapsed() < Duration::from_millis(10));
        drop((queued, other));
    }

    #[test]
    fn a_frame_the_display_keeps_only_delays_by_the_timeout() {
        let mut zc = ZeroCopy::new();
        let pool: Vec<VASurfaceID> = (0..10).collect();
        let paused = dpb_full_with_displayed_frame(&mut zc);
        paused.mark_delivered();
        let newer = zc.lease(9);
        newer.mark_delivered();
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(5));
        let waited = start.elapsed();
        assert!(waited >= DISPLAY_LEASE_WAIT && waited < Duration::from_secs(1));
        // Surface 5 is now owned; the next frame reuses it with no wait.
        drop(zc.lease(5));
        let start = Instant::now();
        assert_eq!(zc.pick_free(&pool, |s| s < 4), Some(5));
        assert!(start.elapsed() < Duration::from_millis(10));
        drop((paused, newer));
    }

    #[test]
    fn allocated_surfaces_are_preferred_over_lower_new_ones() {
        let mut zc = ZeroCopy::new();
        let pool = [1, 2, 3];
        drop(zc.lease(3));
        assert_eq!(zc.pick_free(&pool, |_| false), Some(3));
        zc.release_all();
        assert!(zc.allocated.is_empty());
        assert_eq!(zc.pick_free(&pool, |_| false), Some(1));
    }
}
