//! Blu-ray HDMV Presentation Graphics (PGS / `.sup`) decoding, in pure Rust.
//!
//! A PGS stream is a sequence of segments, `[type: u8][length: u16 BE]
//! [payload]`, optionally behind a 13-byte `PG` header carrying 90 kHz
//! timestamps (`.sup` files). Segments group into *display sets*:
//!
//! * `0x16` PCS (presentation composition): video size, composition state
//!   (epoch start / acquisition point / normal), the palette to use and the
//!   placed objects (with optional cropping). No objects clears the screen.
//! * `0x17` WDS (window definition).
//! * `0x14` PDS (palette): `index, Y, Cr, Cb, alpha` entries.
//! * `0x15` ODS (object): an RLE-compressed 8-bit indexed bitmap, possibly
//!   split across several segments.
//! * `0x80` END: the display set is complete and is shown at the PCS time.
//!
//! [`PgsDecoder`] keeps the epoch state (palettes and objects), composites
//! each display set into one straight-alpha RGBA [`SubtitleBitmap`] and
//! keeps a short timeline of what is on screen when. Matroska tracks that
//! mkvmerge stored zlib-compressed are inflated transparently. Corrupt input
//! is skipped; nothing panics and allocations are bounded.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use crate::{Packet, SubtitleBitmap};

pub const SEGMENT_PDS: u8 = 0x14;
pub const SEGMENT_ODS: u8 = 0x15;
pub const SEGMENT_PCS: u8 = 0x16;
pub const SEGMENT_WDS: u8 = 0x17;
pub const SEGMENT_END: u8 = 0x80;

/// Largest object (and composed bitmap) accepted.
pub const MAX_OBJECT_WIDTH: u32 = 4096;
pub const MAX_OBJECT_HEIGHT: u32 = 2160;
/// How long a display set stays up while no later one is known, in a track
/// that is read as it plays: the next set comes a few seconds before its
/// time, however long the one before it stands, so this is only for one that
/// never comes.
pub const FALLBACK_DISPLAY_SECS: f64 = 600.0;
/// How long the last display set of a file stays up.
const LAST_DISPLAY_SECS: f64 = 30.0;

/// Display sets ending this long before the newest one are dropped.
const KEEP_BEHIND_SECS: f64 = 30.0;
/// Hard cap on the timeline length.
const MAX_EVENTS: usize = 128;
/// Hard cap on the RGBA bytes the streamed timeline holds (a few full-size
/// bitmaps would otherwise exhaust a low-RAM phone); oldest events go first.
pub const MAX_EVENT_BYTES: usize = 24 << 20;
/// PGS allows 64 objects per epoch.
const MAX_OBJECTS: usize = 64;
const SAME_PTS_EPSILON: f64 = 1e-3;
const PTS_HZ: f64 = 90_000.0;
/// Bound on inflated zlib packets.
const MAX_INFLATED_BYTES: usize = 32 << 20;

/// PCS `composition_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositionState {
    /// `0x00`: an update within the epoch.
    Normal,
    /// `0x40`: a refresh point repeating the epoch state.
    AcquisitionPoint,
    /// `0x80`: a new epoch; earlier palettes and objects are discarded.
    EpochStart,
}

/// A cropping rectangle in object coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// One object placed by a PCS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositionObject {
    pub object_id: u16,
    pub window_id: u8,
    pub x: u16,
    pub y: u16,
    /// Shown even when subtitles are off on players honouring the flag.
    pub forced: bool,
    pub crop: Option<Crop>,
}

/// A parsed Presentation Composition Segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composition {
    pub video_width: u16,
    pub video_height: u16,
    pub composition_number: u16,
    pub state: CompositionState,
    pub palette_update: bool,
    pub palette_id: u8,
    pub objects: Vec<CompositionObject>,
}

/// A window from a Window Definition Segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub id: u8,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// What is on screen from `start_secs` until `end_secs` (`None`: nothing).
#[derive(Debug, Clone, PartialEq)]
pub struct PgsEvent {
    pub start_secs: f64,
    pub end_secs: f64,
    /// Shared so the engine can hand the picture to the renderer with an
    /// `Arc::clone` instead of copying the RGBA bytes.
    pub bitmap: Option<Arc<SubtitleBitmap>>,
}

/// RGBA bytes held by an event.
fn event_bytes(e: &PgsEvent) -> usize {
    e.bitmap.as_ref().map_or(0, |b| b.rgba.len())
}

/// An object of the epoch. The RLE data is kept as received and expanded to
/// 8-bit palette indices only when a composition first needs the picture, so
/// the earlier display sets of an epoch replayed for a seek cost almost
/// nothing.
#[derive(Debug, Clone)]
struct Object {
    width: u32,
    height: u32,
    /// RLE bytes until decoded (then empty).
    rle: Vec<u8>,
    /// Palette indices, row-major, once decoded.
    pixels: Option<Vec<u8>>,
}

impl Object {
    fn ensure_pixels(&mut self) {
        if self.pixels.is_none() {
            let rle = std::mem::take(&mut self.rle);
            // Sizes were validated when the object was stored.
            self.pixels = Some(decode_rle(&rle, self.width, self.height).unwrap_or_default());
        }
    }
}

/// An ODS being assembled from fragments.
#[derive(Debug, Clone)]
struct PendingObject {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// Raw `[Y, Cr, Cb, A]` palette entries; undefined entries are transparent.
const TRANSPARENT_ENTRY: [u8; 4] = [16, 128, 128, 0];

/// A palette with its RGBA conversion cached: the table of packed
/// little-endian `0xAABBGGRR` pixels is rebuilt only after an entry changed
/// (or the colour matrix switched), not on every composition.
#[derive(Debug, Clone)]
struct Palette {
    raw: Box<[[u8; 4]; 256]>,
    lut: Box<[u32; 256]>,
    /// The matrix `lut` was built for (`None`: stale).
    lut_matrix: Option<bool>,
}

impl Palette {
    fn new() -> Self {
        Self {
            raw: Box::new([TRANSPARENT_ENTRY; 256]),
            lut: Box::new([0; 256]),
            lut_matrix: None,
        }
    }

    fn set(&mut self, index: u8, entry: [u8; 4]) {
        let slot = &mut self.raw[usize::from(index)];
        if *slot != entry {
            *slot = entry;
            self.lut_matrix = None;
        }
    }

    /// The straight-alpha RGBA table (`u32::from_le_bytes([r, g, b, a])`).
    fn lut(&mut self, bt709: bool) -> &[u32; 256] {
        if self.lut_matrix != Some(bt709) {
            for (dst, &[y, cr, cb, a]) in self.lut.iter_mut().zip(self.raw.iter()) {
                *dst = u32::from_le_bytes(ycbcr_to_rgba(y, cr, cb, a, bt709));
            }
            self.lut_matrix = Some(bt709);
        }
        &self.lut
    }
}

/// Alpha byte of a packed LUT pixel.
#[inline(always)]
fn lut_alpha(px: u32) -> u8 {
    (px >> 24) as u8
}

/// Stateful PGS display-set decoder with an on-screen timeline.
#[derive(Debug, Clone, Default)]
pub struct PgsDecoder {
    palettes: HashMap<u8, Palette>,
    objects: HashMap<u16, Object>,
    pending: HashMap<u16, PendingObject>,
    /// PCS of the display set being read, with its presentation time.
    composition: Option<(f64, Composition)>,
    windows: Vec<Window>,
    events: Vec<PgsEvent>,
    /// Last bitmap id handed out (never reset, so ids stay unique).
    last_id: u64,
    /// When set, only the display set presented at this time is composed:
    /// earlier ones of an epoch replay just update palettes, objects and
    /// windows (see [`SupTimeline`]).
    compose_only_at: Option<f64>,
}

impl PgsDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one demuxed packet (Matroska block, M2TS PES payload, or a
    /// chunk of a `.sup` file), timed by its `pts_secs` unless it carries
    /// `PG` headers.
    pub fn push_packet(&mut self, packet: &Packet) {
        self.push_data(&packet.data, packet.pts_secs);
    }

    /// Feeds raw PGS bytes: bare segments timed by `pts_secs`, `PG`-prefixed
    /// segments timed by their own header, or a zlib stream of either.
    pub fn push_data(&mut self, data: &[u8], pts_secs: f64) {
        if is_zlib(data) {
            if let Some(inflated) = inflate_zlib(data, MAX_INFLATED_BYTES) {
                self.push_segments(&inflated, pts_secs);
            }
            return;
        }
        self.push_segments(data, pts_secs);
    }

    fn push_segments(&mut self, data: &[u8], pts_secs: f64) {
        let mut pos = 0usize;
        while pos < data.len() {
            let (seg_pts, header) = if data[pos..].starts_with(b"PG") {
                let Some(pts) = data.get(pos + 2..pos + 6) else {
                    return;
                };
                let pts = u32::from_be_bytes([pts[0], pts[1], pts[2], pts[3]]);
                (f64::from(pts) / PTS_HZ, pos + 10)
            } else {
                (pts_secs, pos)
            };
            let Some(head) = data.get(header..header + 3) else {
                return;
            };
            let kind = head[0];
            let len = usize::from(u16::from_be_bytes([head[1], head[2]]));
            let body_start = header + 3;
            let Some(payload) = data.get(body_start..body_start + len) else {
                return; // truncated segment
            };
            self.segment(kind, payload, seg_pts);
            pos = body_start + len;
        }
    }

    fn segment(&mut self, kind: u8, payload: &[u8], pts_secs: f64) {
        match kind {
            SEGMENT_PCS => {
                let Some(comp) = parse_pcs(payload) else {
                    return;
                };
                if comp.state == CompositionState::EpochStart {
                    self.palettes.clear();
                    self.objects.clear();
                    self.pending.clear();
                    self.windows.clear();
                }
                self.composition = Some((pts_secs, comp));
            }
            SEGMENT_WDS => {
                if let Some(windows) = parse_wds(payload) {
                    self.windows = windows;
                }
            }
            SEGMENT_PDS => self.palette(payload),
            SEGMENT_ODS => self.object(payload),
            SEGMENT_END => self.end_display_set(),
            _ => {}
        }
    }

    fn palette(&mut self, payload: &[u8]) {
        let Some(&id) = payload.first() else {
            return;
        };
        let entries = payload.get(2..).unwrap_or(&[]);
        let palette = self.palettes.entry(id).or_insert_with(Palette::new);
        for e in entries.chunks_exact(5) {
            palette.set(e[0], [e[1], e[2], e[3], e[4]]);
        }
    }

    fn object(&mut self, payload: &[u8]) {
        if payload.len() < 4 {
            return;
        }
        let id = u16::from_be_bytes([payload[0], payload[1]]);
        let flags = payload[3];
        let first = flags & 0x80 != 0;
        let last = flags & 0x40 != 0;
        if first {
            let Some(h) = payload.get(4..11) else {
                self.pending.remove(&id);
                return;
            };
            let width = u32::from(u16::from_be_bytes([h[3], h[4]]));
            let height = u32::from(u16::from_be_bytes([h[5], h[6]]));
            if !valid_size(width, height) {
                self.pending.remove(&id);
                return;
            }
            if self.pending.len() >= MAX_OBJECTS && !self.pending.contains_key(&id) {
                return;
            }
            let mut data = Vec::new();
            append_bounded(&mut data, &payload[11..], width, height);
            self.pending.insert(
                id,
                PendingObject {
                    width,
                    height,
                    data,
                },
            );
        } else if let Some(p) = self.pending.get_mut(&id) {
            append_bounded(&mut p.data, &payload[4..], p.width, p.height);
        } else {
            return; // continuation without a start
        }
        if last {
            let Some(p) = self.pending.remove(&id) else {
                return;
            };
            if self.objects.len() >= MAX_OBJECTS && !self.objects.contains_key(&id) {
                return;
            }
            // The RLE is expanded lazily, when a composition shows it.
            self.objects.insert(
                id,
                Object {
                    width: p.width,
                    height: p.height,
                    rle: p.data,
                    pixels: None,
                },
            );
        }
    }

    fn end_display_set(&mut self) {
        let Some((pts, comp)) = self.composition.take() else {
            return;
        };
        if !pts.is_finite() {
            return;
        }
        if let Some(target) = self.compose_only_at {
            // Replaying an epoch for one display set: the others only had to
            // update the state above.
            if (target - pts).abs() > SAME_PTS_EPSILON {
                return;
            }
        }
        let bitmap = if comp.objects.is_empty() {
            None
        } else {
            self.compose(&comp).map(Arc::new)
        };
        self.insert_event(pts, bitmap);
    }

    /// Composites the placed objects into one bitmap covering the visible
    /// (non-transparent) part of their bounding box. `None` when nothing
    /// visible results (missing palette or objects, e.g. right after a seek
    /// into an epoch).
    ///
    /// The bitmap is cropped to the tightest box holding every pixel with
    /// alpha > 0: the cropped-away border is fully transparent, so the
    /// picture on the video is unchanged while the composition, the RGBA
    /// bytes and the texture upload shrink to the visible area.
    fn compose(&mut self, comp: &Composition) -> Option<SubtitleBitmap> {
        let palette = self.palettes.get_mut(&comp.palette_id)?;
        let bt709 = comp.video_height >= 720;
        let lut: [u32; 256] = *palette.lut(bt709);
        let (vw, vh) = (u32::from(comp.video_width), u32::from(comp.video_height));

        // Expand the RLE of the objects this display set actually shows.
        for co in &comp.objects {
            if let Some(obj) = self.objects.get_mut(&co.object_id) {
                obj.ensure_pixels();
            }
        }

        struct Piece<'a> {
            width: usize,
            pixels: &'a [u8],
            sx: u32,
            sy: u32,
            w: u32,
            h: u32,
            dx: u32,
            dy: u32,
        }
        let mut pieces = Vec::with_capacity(comp.objects.len());
        // Any object flagged forced makes the picture a forced one.
        let mut forced = false;
        for co in &comp.objects {
            let Some(obj) = self.objects.get(&co.object_id) else {
                continue;
            };
            let Some(pixels) = obj.pixels.as_deref() else {
                continue;
            };
            if pixels.len() < obj.width as usize * obj.height as usize {
                continue;
            }
            let (sx, sy, mut w, mut h) = match co.crop {
                Some(c) => {
                    let sx = u32::from(c.x).min(obj.width);
                    let sy = u32::from(c.y).min(obj.height);
                    (
                        sx,
                        sy,
                        u32::from(c.width).min(obj.width - sx),
                        u32::from(c.height).min(obj.height - sy),
                    )
                }
                None => (0, 0, obj.width, obj.height),
            };
            let (dx, dy) = (u32::from(co.x), u32::from(co.y));
            if vw > 0 && vh > 0 {
                if dx >= vw || dy >= vh {
                    continue;
                }
                w = w.min(vw - dx);
                h = h.min(vh - dy);
            }
            if w == 0 || h == 0 {
                continue;
            }
            forced |= co.forced;
            pieces.push(Piece {
                width: obj.width as usize,
                pixels,
                sx,
                sy,
                w,
                h,
                dx,
                dy,
            });
        }
        let x0 = pieces.iter().map(|p| p.dx).min()?;
        let y0 = pieces.iter().map(|p| p.dy).min()?;
        let x1 = pieces.iter().map(|p| p.dx + p.w).max()?;
        let y1 = pieces.iter().map(|p| p.dy + p.h).max()?;
        let bw = (x1 - x0).min(MAX_OBJECT_WIDTH) as usize;
        let bh = (y1 - y0).min(MAX_OBJECT_HEIGHT) as usize;
        // Untouched pages of this zeroed allocation are never faulted in.
        let mut rgba = vec![0u8; bw * bh * 4];
        // Bounding box of the pixels written, in canvas coordinates.
        let (mut min_x, mut max_x) = (usize::MAX, 0usize);
        let (mut min_y, mut max_y) = (usize::MAX, 0usize);
        // Index 0 is transparent in practically every palette: lets runs of
        // it be skipped eight pixels at a time.
        let zero_clear = lut_alpha(lut[0]) == 0;
        for p in &pieces {
            let tx0 = (p.dx - x0) as usize;
            let ty0 = (p.dy - y0) as usize;
            if tx0 >= bw || ty0 >= bh {
                continue;
            }
            let w = (p.w as usize).min(bw - tx0);
            let h = (p.h as usize).min(bh - ty0);
            for row in 0..h {
                let src_at = (p.sy as usize + row) * p.width + p.sx as usize;
                let src = &p.pixels[src_at..src_at + w];
                let Some(lo) = first_visible(src, &lut, zero_clear) else {
                    continue;
                };
                // `lo` exists, so does a last visible pixel.
                let hi = last_visible(src, &lut, zero_clear).unwrap_or(lo);
                let ty = ty0 + row;
                let at = (ty * bw + tx0 + lo) * 4;
                let dst = &mut rgba[at..at + (hi - lo + 1) * 4];
                for (&index, d) in src[lo..=hi].iter().zip(dst.chunks_exact_mut(4)) {
                    let px = lut[usize::from(index)];
                    let sa = lut_alpha(px);
                    if sa == 0 {
                        continue;
                    }
                    if sa == 255 || d[3] == 0 {
                        d.copy_from_slice(&px.to_le_bytes());
                    } else {
                        blend_over(d, px.to_le_bytes());
                    }
                }
                min_x = min_x.min(tx0 + lo);
                max_x = max_x.max(tx0 + hi);
                min_y = min_y.min(ty);
                max_y = max_y.max(ty);
            }
        }
        if min_y == usize::MAX {
            return None;
        }
        let (cw, ch) = (max_x - min_x + 1, max_y - min_y + 1);
        if (cw, ch) != (bw, bh) {
            let mut cropped = Vec::with_capacity(cw * ch * 4);
            for row in min_y..=max_y {
                let at = (row * bw + min_x) * 4;
                cropped.extend_from_slice(&rgba[at..at + cw * 4]);
            }
            rgba = cropped;
        }
        self.last_id += 1;
        Some(SubtitleBitmap {
            id: self.last_id,
            width: cw as u32,
            height: ch as u32,
            x: x0 + min_x as u32,
            y: y0 + min_y as u32,
            video_width: vw,
            video_height: vh,
            rgba,
            forced,
        })
    }

    fn insert_event(&mut self, pts: f64, bitmap: Option<Arc<SubtitleBitmap>>) {
        // The same display set read again after a seek: keep the cached id
        // when the picture is unchanged.
        if let Some(e) = self
            .events
            .iter_mut()
            .find(|e| (e.start_secs - pts).abs() <= SAME_PTS_EPSILON)
        {
            let same = match (&e.bitmap, &bitmap) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || same_picture(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same {
                e.bitmap = bitmap;
            }
            return;
        }
        let at = self.events.partition_point(|e| e.start_secs <= pts);
        let next_start = self.events.get(at).map_or(f64::INFINITY, |e| e.start_secs);
        let end_secs = (pts + FALLBACK_DISPLAY_SECS).min(next_start);
        if at > 0 {
            // A display set stays until the next one, however late it comes.
            self.events[at - 1].end_secs = pts;
        }
        self.events.insert(
            at,
            PgsEvent {
                start_secs: pts,
                end_secs,
                bitmap,
            },
        );
        self.events.retain(|e| e.end_secs >= pts - KEEP_BEHIND_SECS);
        if self.events.len() > MAX_EVENTS {
            let excess = self.events.len() - MAX_EVENTS;
            self.events.drain(..excess);
        }
        // Bounded bytes as well as count: evict the oldest, but always keep
        // the newest event.
        let mut total: usize = self
            .events
            .iter()
            .fold(0usize, |acc, e| acc.saturating_add(event_bytes(e)));
        let mut evict = 0;
        while total > MAX_EVENT_BYTES && evict + 1 < self.events.len() {
            total -= event_bytes(&self.events[evict]);
            evict += 1;
        }
        self.events.drain(..evict);
    }

    /// The bitmap on screen at `time_secs` (stream time, no delay).
    pub fn active_at(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        if !time_secs.is_finite() {
            return None;
        }
        let idx = self.events.partition_point(|e| e.start_secs <= time_secs);
        let e = self.events.get(idx.checked_sub(1)?)?;
        if time_secs < e.end_secs {
            e.bitmap.as_deref()
        } else {
            None
        }
    }

    /// Like [`PgsDecoder::active_at`], but a shared handle: cloning it copies
    /// no pixels.
    pub fn active_bitmap_arc_at(&self, time_secs: f64) -> Option<Arc<SubtitleBitmap>> {
        if !time_secs.is_finite() {
            return None;
        }
        let idx = self.events.partition_point(|e| e.start_secs <= time_secs);
        let e = self.events.get(idx.checked_sub(1)?)?;
        if time_secs < e.end_secs {
            e.bitmap.clone()
        } else {
            None
        }
    }

    /// Bytes of the pictures held.
    pub(crate) fn held(&self) -> usize {
        self.events.iter().map(event_bytes).sum()
    }

    /// Drops what was over before `time_secs`.
    pub(crate) fn drop_before(&mut self, time_secs: f64) {
        self.events.retain(|e| e.end_secs >= time_secs);
    }

    /// The timeline, sorted by start time.
    pub fn events(&self) -> &[PgsEvent] {
        &self.events
    }

    /// Windows of the current epoch (from the last WDS).
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    /// Forgets all decoding state and the timeline (seek / track switch).
    /// Bitmap ids keep increasing.
    pub fn reset(&mut self) {
        let last_id = self.last_id;
        *self = Self {
            last_id,
            ..Self::default()
        };
    }
}

/// Marks bitmap ids handed out by a [`SupTimeline`], so they never equal
/// ids of a streamed [`PgsDecoder`].
const SUP_ID_TAG: u64 = 1 << 63;
/// Display sets one `.sup` file may hold (a feature film has a few
/// thousand).
const MAX_SUP_DISPLAY_SETS: usize = 1 << 20;
/// Decoded `.sup` bitmaps kept around the playback position by
/// [`SupTimeline::trim_cache`].
const SUP_CACHE_KEEP: usize = 4;
/// Display sets decoded ahead of the playback position.
const SUP_PREFETCH: usize = 2;

/// Distinguishes the bitmap ids of different loaded `.sup` files.
static SUP_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One display set of a `.sup` file.
#[derive(Debug, Clone, PartialEq)]
pub struct SupDisplaySet {
    /// Presentation time of its PCS.
    pub start_secs: f64,
    /// When the next display set replaces it (or half a minute later for the
    /// last one).
    pub end_secs: f64,
    /// Whether the PCS places any object (`false`: it clears the screen).
    pub has_objects: bool,
    /// Byte range to replay to decode this set: from the start of its epoch
    /// (the last epoch start or acquisition point) to the end of its END
    /// segment.
    replay_from: usize,
    replay_to: usize,
}

/// The bitmap timeline of an external Blu-ray `.sup` file.
///
/// Loading only indexes the display sets; each bitmap is decoded when first
/// looked up (by replaying its epoch through a fresh [`PgsDecoder`]) and
/// cached, so a whole film never sits decoded in memory at once.
/// [`SupTimeline::trim_cache`] drops cached bitmaps away from the playback
/// position.
#[derive(Debug, Clone)]
pub struct SupTimeline {
    /// The file as loaded: the `Vec` is moved into the `Arc`, never copied.
    data: std::sync::Arc<Vec<u8>>,
    sets: Vec<SupDisplaySet>,
    /// Shared with the prefetch worker, which fills the slots of the sets
    /// about to be shown.
    cache: Vec<Arc<std::sync::OnceLock<Option<Arc<SubtitleBitmap>>>>>,
    /// A prefetch worker is running.
    prefetching: Arc<std::sync::atomic::AtomicBool>,
    serial: u64,
    /// The window centre of the last [`SupTimeline::trim_cache`], so an
    /// unchanged position costs nothing.
    last_centre: Option<usize>,
}

impl SupTimeline {
    /// Indexes a `.sup` file: a sequence of `PG` segments (`"PG"`, 32-bit
    /// 90 kHz PTS and DTS, segment type, 16-bit length, payload). Corrupt
    /// data ends the index early. `None` when no display set is found.
    pub fn parse(data: impl Into<std::sync::Arc<Vec<u8>>>) -> Option<Self> {
        let data: std::sync::Arc<Vec<u8>> = data.into();
        let mut sets: Vec<SupDisplaySet> = Vec::new();
        // PCS of the display set being read: (pts, segment offset, objects?).
        let mut open: Option<(f64, usize, bool)> = None;
        let mut epoch_from = 0usize;
        let mut pos = 0usize;
        while let Some(header) = data.get(pos..pos + 13) {
            if &header[..2] != b"PG" {
                // Resynchronise on the next magic (some rips pad segments).
                match find_magic(&data[pos + 1..]) {
                    Some(skip) => {
                        pos += 1 + skip;
                        continue;
                    }
                    None => break,
                }
            }
            let pts = f64::from(u32::from_be_bytes([
                header[2], header[3], header[4], header[5],
            ])) / PTS_HZ;
            let kind = header[10];
            let len = usize::from(u16::from_be_bytes([header[11], header[12]]));
            let body = pos + 13;
            let Some(payload) = data.get(body..body + len) else {
                break; // truncated file
            };
            match kind {
                SEGMENT_PCS => {
                    if let Some(comp) = parse_pcs(payload) {
                        if comp.state != CompositionState::Normal {
                            epoch_from = pos;
                        }
                        open = Some((pts, pos, !comp.objects.is_empty()));
                    }
                }
                SEGMENT_END => {
                    if let Some((start, _, has_objects)) = open.take() {
                        if sets.len() >= MAX_SUP_DISPLAY_SETS {
                            break;
                        }
                        let set = SupDisplaySet {
                            start_secs: start,
                            end_secs: start + LAST_DISPLAY_SECS,
                            has_objects,
                            replay_from: epoch_from,
                            replay_to: body + len,
                        };
                        // A set at the same time as the previous replaces it.
                        match sets.last_mut() {
                            Some(last) if (last.start_secs - start).abs() <= SAME_PTS_EPSILON => {
                                *last = set
                            }
                            _ => sets.push(set),
                        }
                    }
                }
                _ => {}
            }
            pos = body + len;
        }
        if sets.is_empty() {
            return None;
        }
        // Files are written in order; sort anyway (stable) for odd muxers.
        sets.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        for i in 0..sets.len() {
            if let Some(next) = sets.get(i + 1).map(|s| s.start_secs) {
                // A display set stays until the next one, however long.
                sets[i].end_secs = next;
            }
        }
        let cache = (0..sets.len())
            .map(|_| Arc::new(std::sync::OnceLock::new()))
            .collect();
        Some(Self {
            data,
            sets,
            cache,
            prefetching: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            serial: SUP_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            last_centre: None,
        })
    }

    /// The display sets, sorted by start time.
    pub fn display_sets(&self) -> &[SupDisplaySet] {
        &self.sets
    }

    /// Index of the display set on screen at `time_secs`.
    fn index_at(&self, time_secs: f64) -> Option<usize> {
        if !time_secs.is_finite() {
            return None;
        }
        let i = self
            .sets
            .partition_point(|s| s.start_secs <= time_secs)
            .checked_sub(1)?;
        let set = &self.sets[i];
        (time_secs < set.end_secs && set.has_objects).then_some(i)
    }

    /// The bitmap on screen at `time_secs` (file time, no delay), decoded on
    /// first use.
    pub fn active_at(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        let i = self.index_at(time_secs)?;
        self.cache[i]
            .get_or_init(|| decode_set(&self.data, &self.sets[i], self.serial, i))
            .as_deref()
    }

    /// Like [`SupTimeline::active_at`], but a shared handle: cloning it
    /// copies no pixels.
    pub fn active_bitmap_arc_at(&self, time_secs: f64) -> Option<Arc<SubtitleBitmap>> {
        let i = self.index_at(time_secs)?;
        self.cache[i]
            .get_or_init(|| decode_set(&self.data, &self.sets[i], self.serial, i))
            .clone()
    }

    /// Drops cached bitmaps other than the few around `time_secs`, bounding
    /// memory during long playback.
    pub fn trim_cache(&mut self, time_secs: f64) {
        let centre = if time_secs.is_finite() {
            self.sets.partition_point(|s| s.start_secs <= time_secs)
        } else {
            0
        };
        // Lookups only decode the set on screen, which is inside the window
        // around `centre`: nothing to drop until the position moves on.
        if self.last_centre == Some(centre) {
            return;
        }
        self.last_centre = Some(centre);
        let keep = centre.saturating_sub(SUP_CACHE_KEEP)..centre + SUP_CACHE_KEEP;
        for (i, slot) in self.cache.iter_mut().enumerate() {
            if !keep.contains(&i) && slot.get().is_some() {
                *slot = Arc::new(std::sync::OnceLock::new());
            }
        }
        self.prefetch(centre);
    }

    /// Decodes the next display sets on a worker thread, so the frame that
    /// first needs one finds it ready instead of replaying its epoch on the
    /// render path. One worker at a time; a position that moves on meanwhile
    /// just starts the next one.
    fn prefetch(&self, centre: usize) {
        use std::sync::atomic::Ordering;
        let end = (centre + SUP_PREFETCH).min(self.sets.len());
        let jobs: Vec<_> = (centre..end)
            .filter(|&i| self.cache[i].get().is_none() && self.sets[i].has_objects)
            .map(|i| (i, Arc::clone(&self.cache[i]), self.sets[i].clone()))
            .collect();
        if jobs.is_empty() || self.prefetching.swap(true, Ordering::AcqRel) {
            return;
        }
        let data = Arc::clone(&self.data);
        let serial = self.serial;
        let flag = Arc::clone(&self.prefetching);
        let spawned = std::thread::Builder::new()
            .name("sup-prefetch".into())
            .spawn(move || {
                for (i, slot, set) in jobs {
                    slot.get_or_init(|| decode_set(&data, &set, serial, i));
                }
                flag.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.prefetching.store(false, Ordering::Release);
        }
    }

    /// Number of decoded bitmaps currently cached.
    pub fn cached_count(&self) -> usize {
        self.cache.iter().filter(|s| s.get().is_some()).count()
    }
}

/// Decodes display set `i` of a `.sup` file by replaying its epoch.
fn decode_set(
    data: &[u8],
    set: &SupDisplaySet,
    serial: u64,
    i: usize,
) -> Option<Arc<SubtitleBitmap>> {
    let bytes = data.get(set.replay_from..set.replay_to)?;
    let mut decoder = PgsDecoder::new();
    // Replay the epoch up to this set, but compose only this set: the
    // earlier ones just feed palettes, objects and windows.
    decoder.compose_only_at = Some(set.start_secs);
    decoder.push_data(bytes, f64::NAN);
    let event = decoder
        .events
        .iter_mut()
        .find(|e| (e.start_secs - set.start_secs).abs() <= SAME_PTS_EPSILON)?;
    // The decoder is throwaway: take the picture instead of copying it.
    let mut bitmap = event.bitmap.take()?;
    // Stable per file and display set, distinct from streamed ids. The
    // handle is unique here, so this does not copy.
    Arc::make_mut(&mut bitmap).id = SUP_ID_TAG | ((serial & 0x7FFF_FFFF) << 32) | (i as u64 + 1);
    Some(bitmap)
}

/// What a display set needs: whether it builds on the ones before it, or `None` when it clears the
/// screen (or is none at all).
pub(crate) fn stands_on_earlier(data: &[u8]) -> Option<bool> {
    let inflated = is_zlib(data).then(|| inflate_zlib(data, MAX_INFLATED_BYTES));
    let data = inflated.as_ref().map_or(Some(data), |d| d.as_deref())?;
    let at = if data.starts_with(b"PG") { 10 } else { 0 };
    let head = data.get(at..at + 3)?;
    let composition = (head[0] == SEGMENT_PCS).then(|| parse_pcs(&data[at + 3..]))??;
    let shows = !composition.objects.is_empty();
    shows.then_some(composition.state == CompositionState::Normal)
}

/// Offset of the next `PG` magic in `data`.
fn find_magic(data: &[u8]) -> Option<usize> {
    data.windows(2).position(|w| w == b"PG")
}

/// Whether `data` starts like a `.sup` file (a `PG` segment header with a
/// known segment type).
pub fn looks_like_sup(data: &[u8]) -> bool {
    data.len() >= 13
        && data.starts_with(b"PG")
        && matches!(
            data[10],
            SEGMENT_PCS | SEGMENT_WDS | SEGMENT_PDS | SEGMENT_ODS | SEGMENT_END
        )
}

fn valid_size(width: u32, height: u32) -> bool {
    (1..=MAX_OBJECT_WIDTH).contains(&width) && (1..=MAX_OBJECT_HEIGHT).contains(&height)
}

/// Appends RLE bytes, capped at the worst-case encoding size of a
/// `width x height` object (4 bytes per pixel plus 2 per line end).
fn append_bounded(data: &mut Vec<u8>, more: &[u8], width: u32, height: u32) {
    let cap = (width as usize * height as usize * 4) + height as usize * 2 + 16;
    let room = cap.saturating_sub(data.len());
    data.extend_from_slice(&more[..more.len().min(room)]);
}

fn same_picture(a: &SubtitleBitmap, b: &SubtitleBitmap) -> bool {
    (a.width, a.height, a.x, a.y, a.video_width, a.video_height)
        == (b.width, b.height, b.x, b.y, b.video_width, b.video_height)
        && a.rgba == b.rgba
}

/// Index of the first pixel whose palette entry is not fully transparent.
fn first_visible(src: &[u8], lut: &[u32; 256], zero_clear: bool) -> Option<usize> {
    let mut i = 0;
    if zero_clear {
        while let Some(word) = src.get(i..i + 8) {
            if u64::from_ne_bytes([
                word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7],
            ]) != 0
            {
                break;
            }
            i += 8;
        }
    }
    while i < src.len() {
        if lut_alpha(lut[usize::from(src[i])]) != 0 {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Index of the last pixel whose palette entry is not fully transparent.
fn last_visible(src: &[u8], lut: &[u32; 256], zero_clear: bool) -> Option<usize> {
    let mut end = src.len();
    if zero_clear {
        while end >= 8 {
            let w = &src[end - 8..end];
            if u64::from_ne_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]) != 0 {
                break;
            }
            end -= 8;
        }
    }
    (0..end)
        .rev()
        .find(|&i| lut_alpha(lut[usize::from(src[i])]) != 0)
}

/// Straight-alpha "source over destination".
fn blend_over(dst: &mut [u8], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    let da = u32::from(dst[3]);
    if sa == 255 || da == 0 {
        dst.copy_from_slice(&src);
        return;
    }
    // Alphas scaled to 0..=255*255.
    let out_a = sa * 255 + da * (255 - sa);
    for i in 0..3 {
        let c = (u32::from(src[i]) * sa * 255 + u32::from(dst[i]) * da * (255 - sa) + out_a / 2)
            / out_a;
        dst[i] = c.min(255) as u8;
    }
    dst[3] = ((out_a + 127) / 255).min(255) as u8;
}

/// Parses a Presentation Composition Segment payload.
pub fn parse_pcs(p: &[u8]) -> Option<Composition> {
    let be16 = |i: usize| -> Option<u16> { Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?])) };
    let video_width = be16(0)?;
    let video_height = be16(2)?;
    let composition_number = be16(5)?;
    let state = match *p.get(7)? {
        s if s & 0x80 != 0 => CompositionState::EpochStart,
        s if s & 0x40 != 0 => CompositionState::AcquisitionPoint,
        _ => CompositionState::Normal,
    };
    let palette_update = *p.get(8)? & 0x80 != 0;
    let palette_id = *p.get(9)?;
    let count = *p.get(10)?;
    let mut objects = Vec::with_capacity(usize::from(count));
    let mut i = 11;
    for _ in 0..count {
        let object_id = be16(i)?;
        let window_id = *p.get(i + 2)?;
        let flags = *p.get(i + 3)?;
        let x = be16(i + 4)?;
        let y = be16(i + 6)?;
        i += 8;
        let crop = if flags & 0x80 != 0 {
            let c = Crop {
                x: be16(i)?,
                y: be16(i + 2)?,
                width: be16(i + 4)?,
                height: be16(i + 6)?,
            };
            i += 8;
            Some(c)
        } else {
            None
        };
        objects.push(CompositionObject {
            object_id,
            window_id,
            x,
            y,
            forced: flags & 0x40 != 0,
            crop,
        });
    }
    Some(Composition {
        video_width,
        video_height,
        composition_number,
        state,
        palette_update,
        palette_id,
        objects,
    })
}

/// Parses a Window Definition Segment payload.
pub fn parse_wds(p: &[u8]) -> Option<Vec<Window>> {
    let count = usize::from(*p.first()?);
    let be16 = |i: usize| -> Option<u16> { Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?])) };
    (0..count)
        .map(|n| {
            let i = 1 + n * 9;
            Some(Window {
                id: *p.get(i)?,
                x: be16(i + 1)?,
                y: be16(i + 3)?,
                width: be16(i + 5)?,
                height: be16(i + 7)?,
            })
        })
        .collect()
}

/// Converts a limited-range PGS palette entry to straight RGBA8, with the
/// BT.709 matrix (HD/UHD video) or BT.601 (SD).
pub fn ycbcr_to_rgba(y: u8, cr: u8, cb: u8, alpha: u8, bt709: bool) -> [u8; 4] {
    let y = (f32::from(y) - 16.0) * 1.164_383;
    let cb = f32::from(cb) - 128.0;
    let cr = f32::from(cr) - 128.0;
    let (r, g, b) = if bt709 {
        (
            y + 1.792_741 * cr,
            y - 0.213_249 * cb - 0.532_909 * cr,
            y + 2.112_402 * cb,
        )
    } else {
        (
            y + 1.596_027 * cr,
            y - 0.391_762 * cb - 0.812_968 * cr,
            y + 2.017_232 * cb,
        )
    };
    let clamp = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    [clamp(r), clamp(g), clamp(b), alpha]
}

/// Decodes PGS run-length data into `width * height` palette indices.
///
/// Codes: a non-zero byte is one pixel of that colour; `00 00` ends a line;
/// `00 0L` / `00 4L LL` are runs of colour 0 (6 / 14-bit length);
/// `00 8L CC` / `00 CL LL CC` are runs of colour `CC`. Runs past the line
/// end are clipped, data past the last line is ignored, and pixels never
/// written stay 0. `None` for sizes outside 1..=4096 x 1..=2160.
pub fn decode_rle(data: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if !valid_size(width, height) {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let mut out = vec![0u8; w * h];
    let (mut x, mut y) = (0usize, 0usize);
    let mut i = 0usize;
    while i < data.len() && y < h {
        let b = data[i];
        i += 1;
        let (len, color) = if b != 0 {
            (1, b)
        } else {
            let Some(&b2) = data.get(i) else { break };
            i += 1;
            if b2 == 0 {
                x = 0;
                y += 1;
                continue;
            }
            let mut len = usize::from(b2 & 0x3F);
            if b2 & 0x40 != 0 {
                let Some(&lo) = data.get(i) else { break };
                i += 1;
                len = (len << 8) | usize::from(lo);
            }
            let color = if b2 & 0x80 != 0 {
                let Some(&c) = data.get(i) else { break };
                i += 1;
                c
            } else {
                0
            };
            (len, color)
        };
        let run = len.min(w - x);
        if run > 0 {
            let start = y * w + x;
            out[start..start + run].fill(color);
            x += run;
        }
    }
    Some(out)
}

/// A zlib header (`CMF`/`FLG`, deflate, valid check bits). PGS segment
/// types and `PG` never look like one.
fn is_zlib(d: &[u8]) -> bool {
    d.len() >= 2
        && d[0] & 0x0F == 8
        && d[0] >> 4 <= 7
        && (u16::from(d[0]) << 8 | u16::from(d[1])) % 31 == 0
}

/// Inflates a zlib stream (RFC 1950/1951). `None` on corrupt or truncated
/// data, a preset dictionary, or output beyond `max_out` bytes. The Adler-32
/// trailer is not checked (the deflate body is inflated on its own).
pub fn inflate_zlib(data: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if !is_zlib(data) || data[1] & 0x20 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len().saturating_mul(4).min(max_out).min(1 << 20));
    // One byte past the limit tells "exactly full" from "too big".
    let mut decoder =
        flate2::read::DeflateDecoder::new(&data[2..]).take((max_out as u64).saturating_add(1));
    decoder.read_to_end(&mut out).ok()?;
    (out.len() <= max_out).then_some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::TrackKind;

    fn seg(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![kind];
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// PCS payload; objects are `(object_id, x, y, crop)`.
    fn pcs(
        w: u16,
        h: u16,
        state: u8,
        palette_id: u8,
        objects: &[(u16, u16, u16, Option<[u16; 4]>)],
    ) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&w.to_be_bytes());
        p.extend_from_slice(&h.to_be_bytes());
        p.push(0x10);
        p.extend_from_slice(&1u16.to_be_bytes());
        p.push(state);
        p.push(0);
        p.push(palette_id);
        p.push(objects.len() as u8);
        for &(id, x, y, crop) in objects {
            p.extend_from_slice(&id.to_be_bytes());
            p.push(0);
            p.push(if crop.is_some() { 0x80 } else { 0 });
            p.extend_from_slice(&x.to_be_bytes());
            p.extend_from_slice(&y.to_be_bytes());
            if let Some(c) = crop {
                for v in c {
                    p.extend_from_slice(&v.to_be_bytes());
                }
            }
        }
        p
    }

    /// PDS payload from `(index, Y, Cr, Cb, A)`.
    fn pds(id: u8, entries: &[[u8; 5]]) -> Vec<u8> {
        let mut p = vec![id, 0];
        for e in entries {
            p.extend_from_slice(e);
        }
        p
    }

    /// ODS segments for an object, split into `parts` fragments.
    fn ods(id: u16, w: u16, h: u16, rle: &[u8], parts: usize) -> Vec<Vec<u8>> {
        let chunk = rle.len().div_ceil(parts).max(1);
        let pieces: Vec<&[u8]> = if rle.is_empty() {
            vec![&[][..]]
        } else {
            rle.chunks(chunk).collect()
        };
        let n = pieces.len();
        pieces
            .into_iter()
            .enumerate()
            .map(|(i, piece)| {
                let mut flags = 0u8;
                if i == 0 {
                    flags |= 0x80;
                }
                if i == n - 1 {
                    flags |= 0x40;
                }
                let mut p = id.to_be_bytes().to_vec();
                p.push(0);
                p.push(flags);
                if i == 0 {
                    let len = (rle.len() + 4) as u32;
                    p.extend_from_slice(&len.to_be_bytes()[1..]);
                    p.extend_from_slice(&w.to_be_bytes());
                    p.extend_from_slice(&h.to_be_bytes());
                }
                p.extend_from_slice(piece);
                seg(SEGMENT_ODS, &p)
            })
            .collect()
    }

    fn end() -> Vec<u8> {
        seg(SEGMENT_END, &[])
    }

    fn packet(pts: f64, data: Vec<u8>) -> Packet {
        Packet {
            track_id: 1,
            kind: TrackKind::Subtitle,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 0.0,
            is_keyframe: true,
            data,
        }
    }

    const WHITE: [u8; 5] = [1, 235, 128, 128, 255];
    const HALF_RED: [u8; 5] = [2, 63, 240, 102, 128];

    /// A 1080p display set: a 2x2 white object at (100, 900).
    pub(crate) fn white_display_set() -> Vec<u8> {
        let mut d = seg(
            SEGMENT_PCS,
            &pcs(1920, 1080, 0x80, 0, &[(0, 100, 900, None)]),
        );
        d.extend(seg(SEGMENT_WDS, &[1, 0, 0, 100, 3, 132, 0, 2, 0, 2]));
        d.extend(seg(SEGMENT_PDS, &pds(0, &[WHITE])));
        d.extend(ods(0, 2, 2, &[1, 1, 0, 0, 0, 0x82, 1, 0, 0], 1).concat());
        d.extend(end());
        d
    }

    pub(crate) fn clear_display_set() -> Vec<u8> {
        let mut d = seg(SEGMENT_PCS, &pcs(1920, 1080, 0x00, 0, &[]));
        d.extend(end());
        d
    }

    /// Wraps bare segments in `.sup` framing, every segment at `pts`.
    pub(crate) fn sup_frame(segments: &[u8], pts_secs: f64) -> Vec<u8> {
        let pts = (pts_secs * PTS_HZ).round() as u32;
        let mut out = Vec::new();
        let mut pos = 0;
        while pos + 3 <= segments.len() {
            let len = usize::from(u16::from_be_bytes([segments[pos + 1], segments[pos + 2]]));
            out.extend_from_slice(b"PG");
            out.extend_from_slice(&pts.to_be_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&segments[pos..pos + 3 + len]);
            pos += 3 + len;
        }
        out
    }

    /// A `.sup` file: white at 10 s, cleared at 12 s, a normal-state
    /// palette update to red at 20 s (same epoch), cleared at 22 s.
    pub(crate) fn sample_sup() -> Vec<u8> {
        let mut sup = sup_frame(&white_display_set(), 10.0);
        sup.extend(sup_frame(&clear_display_set(), 12.0));
        let mut update = seg(
            SEGMENT_PCS,
            &pcs(1920, 1080, 0x00, 0, &[(0, 100, 900, None)]),
        );
        update.extend(seg(SEGMENT_PDS, &pds(0, &[[1, 63, 240, 102, 255]])));
        update.extend(end());
        sup.extend(sup_frame(&update, 20.0));
        sup.extend(sup_frame(&clear_display_set(), 22.0));
        sup
    }

    #[test]
    fn sup_file_is_indexed_and_decoded_lazily() {
        let sup = sample_sup();
        assert!(looks_like_sup(&sup));
        assert!(!looks_like_sup(b"1\n00:00:01,000 --> 00:00:02,000\n"));
        let timeline = SupTimeline::parse(sup).expect("display sets");
        let sets = timeline.display_sets();
        assert_eq!(sets.len(), 4);
        assert_eq!(
            sets.iter()
                .map(|s| (s.start_secs, s.end_secs, s.has_objects))
                .collect::<Vec<_>>(),
            [
                (10.0, 12.0, true),
                (12.0, 20.0, false),
                (20.0, 22.0, true),
                (22.0, 52.0, false)
            ]
        );
        assert_eq!(timeline.cached_count(), 0);

        let white = timeline.active_at(11.0).expect("white bitmap");
        assert_eq!(
            (white.width, white.height, white.x, white.y),
            (2, 2, 100, 900)
        );
        assert_eq!(white.rgba, [255u8, 255, 255, 255].repeat(4));
        assert!(timeline.active_at(9.9).is_none());
        assert!(timeline.active_at(12.0).is_none());
        assert!(timeline.active_at(f64::NAN).is_none());

        // The update needs the object from the earlier display set in its epoch.
        let red = timeline.active_at(21.0).expect("red bitmap");
        assert!(
            red.rgba[0] >= 254 && red.rgba[1] <= 2,
            "{:?}",
            &red.rgba[..4]
        );
        assert_ne!(red.id, white.id);
        assert_eq!(timeline.active_at(10.5).unwrap().id, white.id);
        assert!(white.id & SUP_ID_TAG != 0);
        assert_eq!(timeline.cached_count(), 2);
    }

    #[test]
    fn trimming_decodes_the_next_sets_ahead() {
        let mut long = Vec::new();
        for i in 0..10 {
            long.extend(sup_frame(&white_display_set(), f64::from(i) * 10.0));
            long.extend(sup_frame(&clear_display_set(), f64::from(i) * 10.0 + 2.0));
        }
        let mut timeline = SupTimeline::parse(long).unwrap();
        assert_eq!(timeline.cached_count(), 0);
        // On the first clear: the next picture set (at 10 s) is prefetched.
        timeline.trim_cache(5.0);
        let started = std::time::Instant::now();
        while timeline.cached_count() == 0 && started.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(timeline.cached_count(), 1);
        let ahead = timeline.active_at(10.5).expect("ready").id;
        assert_ne!(ahead, 0);
        // Forced flag defaults to false for this set.
        assert!(!timeline.active_at(10.5).unwrap().forced);
    }

    #[test]
    fn sup_cache_trim_and_corrupt_files() {
        // 40 subtitles, 10 s apart, each cleared after 2 s.
        let mut long = Vec::new();
        for i in 0..40 {
            long.extend(sup_frame(&white_display_set(), f64::from(i) * 10.0));
            long.extend(sup_frame(&clear_display_set(), f64::from(i) * 10.0 + 2.0));
        }
        let mut timeline = SupTimeline::parse(long).unwrap();
        assert_eq!(timeline.display_sets().len(), 80);
        let id = timeline.active_at(1.0).unwrap().id;
        for i in 0..40 {
            assert!(timeline.active_at(f64::from(i) * 10.0 + 1.0).is_some());
        }
        assert_eq!(timeline.cached_count(), 40);
        timeline.trim_cache(201.0);
        let kept = timeline.cached_count();
        assert!(kept > 0 && kept <= SUP_CACHE_KEEP * 2, "{kept}");
        assert!(timeline.active_at(201.0).is_some());
        timeline.trim_cache(-1000.0);
        assert!(timeline.cached_count() <= SUP_CACHE_KEEP);
        // Re-decoding gives the same id.
        assert_eq!(timeline.active_at(1.0).unwrap().id, id);

        // Garbage before, between and after segments is skipped.
        let mut noisy = b"junk".to_vec();
        noisy.extend(sup_frame(&white_display_set(), 1.0));
        noisy.extend_from_slice(&[0, 1, 2]);
        noisy.extend(sup_frame(&clear_display_set(), 2.0));
        noisy.extend_from_slice(b"PG\x00");
        let t = SupTimeline::parse(noisy).unwrap();
        assert!(t.active_at(1.5).is_some());
        assert!(t.active_at(2.5).is_none());

        // Every truncation parses or fails without panicking.
        let full = sample_sup();
        for cut in 0..full.len() {
            if let Some(t) = SupTimeline::parse(full[..cut].to_vec()) {
                let _ = t.active_at(11.0);
                let _ = t.active_at(21.0);
            }
        }
        assert!(SupTimeline::parse(Vec::new()).is_none());
        assert!(SupTimeline::parse(b"not a sup file at all".to_vec()).is_none());
    }

    #[test]
    fn palette_conversion_bt709_and_bt601() {
        assert_eq!(
            ycbcr_to_rgba(235, 128, 128, 255, true),
            [255, 255, 255, 255]
        );
        assert_eq!(ycbcr_to_rgba(16, 128, 128, 7, true), [0, 0, 0, 7]);
        let [r, g, b, a] = ycbcr_to_rgba(63, 240, 102, 200, true);
        assert!(r >= 254 && g <= 2 && b <= 2, "{r} {g} {b}");
        assert_eq!(a, 200);
        // BT.601 red differs.
        let [r, g, b, _] = ycbcr_to_rgba(81, 240, 90, 255, false);
        assert!(r >= 254 && g <= 2 && b <= 2, "{r} {g} {b}");
        let bt709 = ycbcr_to_rgba(81, 240, 90, 255, true);
        assert_ne!(bt709, ycbcr_to_rgba(81, 240, 90, 255, false));
        // Extreme values clamp.
        assert_eq!(ycbcr_to_rgba(255, 255, 255, 1, true)[0], 255);
        assert_eq!(ycbcr_to_rgba(0, 0, 0, 1, true)[0], 0);
    }

    #[test]
    fn rle_literals_and_runs() {
        // Line 0: 1, 2, run of 3 zeros (00 03), run of 2 x colour 5 (00 82 05).
        // Line 1: long zero run of 4 (00 40 04), then long run of 3 x 9 (00 C0 03 09), clipped at 7.
        let rle = [
            1, 2, 0, 3, 0, 0x82, 5, 0, 0, 0, 0x40, 4, 0, 0xC0, 3, 9, 0, 0,
        ];
        let px = decode_rle(&rle, 7, 2).unwrap();
        assert_eq!(&px[..7], &[1, 2, 0, 0, 0, 5, 5]);
        assert_eq!(&px[7..], &[0, 0, 0, 0, 9, 9, 9]);

        // Long run of 300 pixels of colour 4: 00 C1 2C 04.
        let px = decode_rle(&[0, 0xC1, 0x2C, 4, 0, 0], 300, 1).unwrap();
        assert!(px.iter().all(|&p| p == 4));
    }

    #[test]
    fn rle_malformed_input_is_safe() {
        // Runs past the line end, extra lines, truncated codes.
        let px = decode_rle(&[0, 0xFF, 0xFF, 7, 0, 0, 3, 3, 3, 0, 0, 1, 0, 0, 1], 4, 2).unwrap();
        assert_eq!(px, vec![7, 7, 7, 7, 3, 3, 3, 0]);
        for data in [&[0][..], &[0, 0x40], &[0, 0xC0, 1], &[0, 0x80], &[]] {
            assert_eq!(decode_rle(data, 3, 3).unwrap().len(), 9);
        }
        assert!(decode_rle(&[1], 0, 1).is_none());
        assert!(decode_rle(&[1], 4097, 1).is_none());
        assert!(decode_rle(&[1], 1, 2161).is_none());
        assert!(decode_rle(&[1], 4096, 2160).is_some());
    }

    #[test]
    fn decodes_display_set_into_bitmap() {
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(10.0, white_display_set()));
        let bmp = d.active_at(10.5).expect("bitmap");
        assert_eq!((bmp.x, bmp.y, bmp.width, bmp.height), (100, 900, 2, 2));
        assert_eq!((bmp.video_width, bmp.video_height), (1920, 1080));
        assert_eq!(bmp.rgba, [255u8, 255, 255, 255].repeat(4));
        assert_eq!(d.windows().len(), 1);
        assert_eq!(
            (d.windows()[0].x, d.windows()[0].y, d.windows()[0].width),
            (100, 900, 2)
        );
        assert!(d.active_at(9.99).is_none());
        // No clear arrives: falls back after FALLBACK_DISPLAY_SECS.
        assert!(d.active_at(10.0 + FALLBACK_DISPLAY_SECS - 0.01).is_some());
        assert!(d.active_at(10.0 + FALLBACK_DISPLAY_SECS).is_none());
    }

    #[test]
    fn a_long_display_set_stays_until_it_is_cleared() {
        // Far past any fallback, and with the clear read only seconds ahead.
        for clear_at in [25.0, 90.0] {
            let mut d = PgsDecoder::new();
            d.push_packet(&packet(10.0, white_display_set()));
            assert!(d.active_at(20.0).is_some(), "the clear is not read yet");
            d.push_packet(&packet(clear_at, clear_display_set()));
            assert!(d.active_at(clear_at - 0.1).is_some());
            assert!(d.active_at(clear_at).is_none());

            let mut sup = sup_frame(&white_display_set(), 10.0);
            sup.extend(sup_frame(&clear_display_set(), clear_at));
            let sup = SupTimeline::parse(sup).unwrap();
            assert!(sup.active_at(clear_at - 0.1).is_some());
            assert!(sup.active_at(clear_at).is_none());
        }
    }

    #[test]
    fn zero_object_composition_clears_screen() {
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(10.0, white_display_set()));
        d.push_packet(&packet(12.0, clear_display_set()));
        assert!(d.active_at(11.9).is_some());
        assert!(d.active_at(12.0).is_none());
        assert!(d.active_at(15.0).is_none());
        assert_eq!(d.events().len(), 2);
        assert_eq!(d.events()[0].end_secs, 12.0);
        assert!(d.events()[1].bitmap.is_none());
    }

    #[test]
    fn multi_fragment_ods_and_sup_headers() {
        // 3x2 object: line 0 = 1 1 1, line 1 = 1 0 1, split into 3 fragments.
        let rle = [1, 1, 1, 0, 0, 1, 0, 1, 1, 0, 0];
        let mut segments = vec![seg(
            SEGMENT_PCS,
            &pcs(720, 480, 0x80, 3, &[(7, 10, 20, None)]),
        )];
        segments.push(seg(SEGMENT_PDS, &pds(3, &[WHITE])));
        segments.extend(ods(7, 3, 2, &rle, 3));
        segments.push(end());
        // `.sup` framing: "PG", pts (90 kHz), dts, then the segment.
        let mut sup = Vec::new();
        for s in &segments {
            sup.extend_from_slice(b"PG");
            sup.extend_from_slice(&(90_000u32 * 5).to_be_bytes());
            sup.extend_from_slice(&0u32.to_be_bytes());
            sup.extend_from_slice(s);
        }
        let mut d = PgsDecoder::new();
        d.push_data(&sup, f64::NAN);
        let bmp = d.active_at(5.0).expect("bitmap from .sup");
        assert_eq!((bmp.width, bmp.height, bmp.x, bmp.y), (3, 2, 10, 20));
        let alpha: Vec<u8> = bmp.rgba.chunks(4).map(|p| p[3]).collect();
        assert_eq!(alpha, [255, 255, 255, 255, 0, 255]);
        // SD video: BT.601 is used (white is white either way).
        assert_eq!(&bmp.rgba[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn multi_object_composition_with_crop() {
        let mut d = PgsDecoder::new();
        let mut set = seg(
            SEGMENT_PCS,
            &pcs(
                1920,
                1080,
                0x80,
                0,
                &[(0, 100, 50, None), (1, 110, 60, Some([1, 0, 2, 1]))],
            ),
        );
        set.extend(seg(SEGMENT_PDS, &pds(0, &[WHITE, HALF_RED])));
        set.extend(ods(0, 2, 1, &[1, 1, 0, 0], 1).concat());
        // Object 1: 4x1 = 2 2 2 2; crop takes x 1..3 of row 0.
        set.extend(ods(1, 4, 1, &[0, 0x84, 2, 0, 0], 1).concat());
        set.extend(end());
        d.push_packet(&packet(1.0, set));
        let bmp = d.active_at(1.0).unwrap();
        // Bounding box: x 100..112, y 50..61.
        assert_eq!((bmp.x, bmp.y, bmp.width, bmp.height), (100, 50, 12, 11));
        let px = |x: u32, y: u32| {
            let i = ((y * bmp.width + x) * 4) as usize;
            [
                bmp.rgba[i],
                bmp.rgba[i + 1],
                bmp.rgba[i + 2],
                bmp.rgba[i + 3],
            ]
        };
        assert_eq!(px(0, 0), [255, 255, 255, 255]);
        assert_eq!(px(1, 0), [255, 255, 255, 255]);
        assert_eq!(px(2, 0)[3], 0);
        let red = px(10, 10);
        assert!(red[0] >= 254 && red[3] == 128, "{red:?}");
        assert_eq!(px(11, 10), red);
        assert_eq!(px(5, 5)[3], 0);
    }

    #[test]
    fn epoch_start_drops_old_objects_and_palette_updates_recomposite() {
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(1.0, white_display_set()));
        let first_id = d.active_at(1.0).unwrap().id;

        // Normal-state palette update reusing object 0 with a new colour.
        let mut update = seg(
            SEGMENT_PCS,
            &pcs(1920, 1080, 0x00, 0, &[(0, 100, 900, None)]),
        );
        update.extend(seg(SEGMENT_PDS, &pds(0, &[[1, 63, 240, 102, 255]])));
        update.extend(end());
        d.push_packet(&packet(2.0, update));
        let bmp = d.active_at(2.0).unwrap();
        assert!(bmp.id > first_id);
        assert!(bmp.rgba[0] >= 254 && bmp.rgba[1] <= 2);

        // A new epoch that references object 0 without sending it: nothing shows.
        let mut epoch = seg(
            SEGMENT_PCS,
            &pcs(1920, 1080, 0x80, 0, &[(0, 100, 900, None)]),
        );
        epoch.extend(seg(SEGMENT_PDS, &pds(0, &[WHITE])));
        epoch.extend(end());
        d.push_packet(&packet(3.0, epoch));
        assert!(d.active_at(3.0).is_none());
        assert!(d.active_at(2.5).is_some());
    }

    #[test]
    fn re_read_display_set_keeps_id_and_reset_keeps_ids_growing() {
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(4.0, white_display_set()));
        let id = d.active_at(4.0).unwrap().id;
        d.push_packet(&packet(4.0, white_display_set()));
        assert_eq!(d.events().len(), 1);
        assert_eq!(d.active_at(4.0).unwrap().id, id);
        d.reset();
        assert!(d.active_at(4.0).is_none());
        assert!(d.events().is_empty());
        d.push_packet(&packet(4.0, white_display_set()));
        assert!(d.active_at(4.0).unwrap().id > id);
    }

    #[test]
    fn corrupt_and_truncated_packets_never_panic() {
        let full = white_display_set();
        let mut d = PgsDecoder::new();
        for cut in 0..full.len() {
            d.push_packet(&packet(1.0, full[..cut].to_vec()));
            d.reset();
        }
        // Garbage, oversized object, END without PCS, ODS continuation without start.
        d.push_data(&[0xFF; 64], 0.0);
        d.push_data(&end(), 0.0);
        let mut big = seg(SEGMENT_PCS, &pcs(1920, 1080, 0x80, 0, &[(0, 0, 0, None)]));
        big.extend(seg(SEGMENT_PDS, &pds(0, &[WHITE])));
        big.extend(ods(0, 5000, 10, &[1, 0, 0], 1).concat());
        let mut cont = ods(9, 2, 2, &[1, 1, 0, 0, 1, 1, 0, 0], 2);
        big.extend(cont.remove(1));
        big.extend(end());
        d.push_data(&big, 0.0);
        assert!(d.active_at(0.0).is_none());
        // Objects placed outside the video are skipped.
        let mut off = seg(
            SEGMENT_PCS,
            &pcs(1920, 1080, 0x80, 0, &[(0, 3000, 10, None)]),
        );
        off.extend(seg(SEGMENT_PDS, &pds(0, &[WHITE])));
        off.extend(ods(0, 2, 2, &[1, 1, 0, 0, 1, 1, 0, 0], 1).concat());
        off.extend(end());
        d.push_data(&off, 1.0);
        assert!(d.active_at(1.0).is_none());
        // A non-finite pts never enters the timeline.
        d.push_data(&white_display_set(), f64::NAN);
        assert!(d.events().iter().all(|e| e.start_secs.is_finite()));
    }

    #[test]
    fn timeline_is_pruned() {
        let mut d = PgsDecoder::new();
        for i in 0..400 {
            d.push_packet(&packet(f64::from(i), white_display_set()));
        }
        assert!(d.events().len() <= MAX_EVENTS);
        assert!(d.active_at(399.5).is_some());
        assert!(d.active_at(10.0).is_none());
    }

    fn big_bitmap(bytes: usize) -> Arc<SubtitleBitmap> {
        Arc::new(SubtitleBitmap {
            id: 0,
            width: 1,
            height: 1,
            x: 0,
            y: 0,
            video_width: 1,
            video_height: 1,
            rgba: vec![0u8; bytes],
            forced: false,
        })
    }

    #[test]
    fn timeline_bytes_are_bounded() {
        let mut d = PgsDecoder::new();
        // Ten 6 MiB pictures, 1 s apart: only the newest few fit the budget.
        for i in 0..10 {
            d.insert_event(f64::from(i), Some(big_bitmap(6 << 20)));
        }
        let bytes: usize = d.events().iter().map(event_bytes).sum();
        assert!(bytes <= MAX_EVENT_BYTES, "{bytes}");
        assert_eq!(d.events().len(), 4);
        assert_eq!(d.events().last().map(|e| e.start_secs), Some(9.0));
        // One picture over the budget alone is still kept.
        let mut d = PgsDecoder::new();
        d.insert_event(0.0, Some(big_bitmap(MAX_EVENT_BYTES + 1)));
        assert_eq!(d.events().len(), 1);
    }

    /// The pre-optimisation compositor: an uncropped bounding-box bitmap,
    /// per-pixel float palette conversion, byte-wise blending.
    fn reference_canvas(
        palette: &[[u8; 4]; 256],
        objects: &[TestObject],
        video: (u32, u32),
    ) -> Vec<[u8; 4]> {
        let bt709 = video.1 >= 720;
        let lut: Vec<[u8; 4]> = palette
            .iter()
            .map(|&[y, cr, cb, a]| ycbcr_to_rgba(y, cr, cb, a, bt709))
            .collect();
        let mut canvas = vec![[0u8; 4]; (video.0 * video.1) as usize];
        for (x, y, w, h, pixels, crop) in objects {
            let (sx, sy, cw, ch) = match crop {
                Some([cx, cy, cw, ch]) => (
                    u32::from(*cx).min(u32::from(*w)),
                    u32::from(*cy).min(u32::from(*h)),
                    u32::from(*cw),
                    u32::from(*ch),
                ),
                None => (0, 0, u32::from(*w), u32::from(*h)),
            };
            let cw = cw.min(u32::from(*w) - sx);
            let ch = ch.min(u32::from(*h) - sy);
            for row in 0..ch {
                for col in 0..cw {
                    let (tx, ty) = (u32::from(*x) + col, u32::from(*y) + row);
                    if tx >= video.0 || ty >= video.1 {
                        continue;
                    }
                    let idx = pixels[((sy + row) * u32::from(*w) + sx + col) as usize];
                    let src = lut[usize::from(idx)];
                    if src[3] == 0 {
                        continue;
                    }
                    let at = (ty * video.0 + tx) as usize;
                    blend_over(&mut canvas[at], src);
                }
            }
        }
        canvas
    }

    fn rasterize(b: &SubtitleBitmap) -> Vec<[u8; 4]> {
        let mut canvas = vec![[0u8; 4]; (b.video_width * b.video_height) as usize];
        for row in 0..b.height {
            for col in 0..b.width {
                let i = ((row * b.width + col) * 4) as usize;
                let at = ((b.y + row) * b.video_width + b.x + col) as usize;
                canvas[at] = [b.rgba[i], b.rgba[i + 1], b.rgba[i + 2], b.rgba[i + 3]];
            }
        }
        canvas
    }

    /// RLE-encodes `pixels` (rows of `w`) with the run codes the decoder knows.
    fn encode_rle(pixels: &[u8], w: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for row in pixels.chunks(w) {
            let mut i = 0;
            while i < row.len() {
                let c = row[i];
                let mut n = 1;
                while i + n < row.len() && row[i + n] == c && n < 0x3FFF {
                    n += 1;
                }
                if c == 0 {
                    out.extend_from_slice(&[0, 0x40 | (n >> 8) as u8, n as u8]);
                } else if n > 2 {
                    out.extend_from_slice(&[0, 0xC0 | (n >> 8) as u8, n as u8, c]);
                } else {
                    out.extend(std::iter::repeat_n(c, n));
                }
                i += n;
            }
            out.extend_from_slice(&[0, 0]);
        }
        out
    }

    #[test]
    fn composition_matches_reference_and_is_cropped_to_visible_pixels() {
        // Two overlapping objects with semi-transparent colours, a fully
        // transparent coloured index, a transparent border and a crop.
        let (w0, h0, w1, h1) = (9u16, 7u16, 6u16, 5u16);
        let mut a = vec![0u8; usize::from(w0) * usize::from(h0)];
        for y in 2..5 {
            for x in 3..8 {
                a[y * usize::from(w0) + x] = if (x + y) % 3 == 0 { 2 } else { 1 };
            }
        }
        a[2 * usize::from(w0) + 4] = 4; // transparent index 4 inside
        let mut b = vec![0u8; usize::from(w1) * usize::from(h1)];
        for y in 1..4 {
            for x in 0..5 {
                b[y * usize::from(w1) + x] = 3;
            }
        }
        let mut palette = [TRANSPARENT_ENTRY; 256];
        palette[1] = [235, 128, 128, 255];
        palette[2] = [63, 240, 102, 128];
        palette[3] = [180, 100, 150, 200];
        palette[4] = [120, 128, 128, 0];
        let mut set = seg(
            SEGMENT_PCS,
            &pcs(
                1920,
                1080,
                0x80,
                0,
                &[(0, 100, 50, None), (1, 103, 52, Some([1, 0, 4, 4]))],
            ),
        );
        set.extend(seg(
            SEGMENT_PDS,
            &pds(
                0,
                &[
                    [1, 235, 128, 128, 255],
                    [2, 63, 240, 102, 128],
                    [3, 180, 100, 150, 200],
                    [4, 120, 128, 128, 0],
                ],
            ),
        ));
        set.extend(ods(0, w0, h0, &encode_rle(&a, usize::from(w0)), 2).concat());
        set.extend(ods(1, w1, h1, &encode_rle(&b, usize::from(w1)), 1).concat());
        set.extend(end());
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(1.0, set));
        let bmp = d.active_at(1.0).expect("bitmap");
        let reference = reference_canvas(
            &palette,
            &[
                (100, 50, w0, h0, a.clone(), None),
                (103, 52, w1, h1, b.clone(), Some([1, 0, 4, 4])),
            ],
            (1920, 1080),
        );
        assert_eq!(
            rasterize(bmp),
            reference,
            "picture differs from the reference"
        );
        // Cropped to the visible box: every edge row and column has a pixel.
        let px = |x: u32, y: u32| bmp.rgba[((y * bmp.width + x) * 4 + 3) as usize];
        assert!((0..bmp.width).any(|x| px(x, 0) != 0));
        assert!((0..bmp.width).any(|x| px(x, bmp.height - 1) != 0));
        assert!((0..bmp.height).any(|y| px(0, y) != 0));
        assert!((0..bmp.height).any(|y| px(bmp.width - 1, y) != 0));
        assert!((bmp.width, bmp.height) < (u32::from(w0), u32::from(h0)));
        // The shared handle is the stored picture.
        let arc = d.active_bitmap_arc_at(1.0).unwrap();
        assert!(std::ptr::eq(&*arc, bmp));
        assert!(d.active_bitmap_arc_at(0.5).is_none());
    }

    #[test]
    fn fully_transparent_composition_shows_nothing() {
        let mut set = seg(SEGMENT_PCS, &pcs(1920, 1080, 0x80, 0, &[(0, 10, 10, None)]));
        set.extend(seg(SEGMENT_PDS, &pds(0, &[[1, 235, 128, 128, 0]])));
        set.extend(ods(0, 2, 2, &[1, 1, 0, 0, 1, 1, 0, 0], 1).concat());
        set.extend(end());
        let mut d = PgsDecoder::new();
        d.push_packet(&packet(1.0, set));
        assert!(d.active_at(1.0).is_none());
        assert_eq!(d.events().len(), 1);
    }

    #[test]
    fn palette_lut_follows_palette_updates() {
        let mut p = Palette::new();
        assert_eq!(lut_alpha(p.lut(true)[5]), 0);
        p.set(5, [235, 128, 128, 255]);
        assert_eq!(p.lut(true)[5], u32::from_le_bytes([255, 255, 255, 255]));
        let before = p.lut(true)[5];
        p.set(5, [63, 240, 102, 255]);
        assert_ne!(p.lut(true)[5], before);
        // The colour matrix is part of the cache key.
        p.set(6, [81, 240, 90, 255]);
        let bt709 = p.lut(true)[6];
        assert_ne!(bt709, p.lut(false)[6]);
        assert_eq!(
            p.lut(false)[6],
            u32::from_le_bytes(ycbcr_to_rgba(81, 240, 90, 255, false))
        );
    }

    /// `(x, y, width, height, pixels, crop)` of one test object.
    type TestObject = (u16, u16, u16, u16, Vec<u8>, Option<[u16; 4]>);

    /// One epoch of several display sets: the first opens it with two
    /// objects, later ones switch objects, palettes and positions.
    fn multi_set_epoch() -> (Vec<u8>, Vec<f64>) {
        let mut sup = Vec::new();
        let mut times = Vec::new();
        let obj = |w: usize, h: usize, seed: usize| -> Vec<u8> {
            (0..w * h)
                .map(|i| match (i * 7 + seed) % 11 {
                    0..=5 => 0,
                    6 | 7 => 1,
                    8 => 2,
                    _ => 3,
                })
                .collect()
        };
        for i in 0..6u16 {
            let t = 1.0 + f64::from(i) * 2.0;
            times.push(t);
            let state = if i == 0 { 0x80 } else { 0x00 };
            let objects: Vec<(u16, u16, u16, Option<[u16; 4]>)> = match i % 3 {
                0 => vec![(0, 100, 900, None)],
                1 => vec![(1, 140, 920, None), (0, 130, 905, Some([2, 1, 10, 6]))],
                _ => vec![(1, 300, 800, None)],
            };
            let mut set = seg(SEGMENT_PCS, &pcs(1920, 1080, state, 0, &objects));
            set.extend(seg(
                SEGMENT_PDS,
                &pds(
                    0,
                    &[
                        [1, 235, 128, 128, 255],
                        [2, 63, 240, 102, 128 + i as u8],
                        [3, 180, 100, 150, 90],
                    ],
                ),
            ));
            if i == 0 {
                set.extend(ods(0, 16, 9, &encode_rle(&obj(16, 9, 1), 16), 2).concat());
                set.extend(ods(1, 12, 8, &encode_rle(&obj(12, 8, 5), 12), 1).concat());
            }
            set.extend(end());
            sup.extend(sup_frame(&set, t));
        }
        (sup, times)
    }

    #[test]
    fn sup_replay_composes_only_the_target_and_matches_streaming() {
        let (sup, times) = multi_set_epoch();
        // Streamed: every display set is composed in order.
        let mut streamed = PgsDecoder::new();
        streamed.push_data(&sup, f64::NAN);
        assert_eq!(streamed.events().len(), times.len());
        let timeline = SupTimeline::parse(sup).unwrap();
        // Look the sets up out of order, so each one replays its epoch.
        for &i in &[4usize, 0, 5, 2, 1, 3] {
            let at = times[i] + 0.5;
            let want = streamed.active_at(at).expect("streamed bitmap");
            let got = timeline.active_at(at).expect("sup bitmap");
            assert_eq!(
                (got.x, got.y, got.width, got.height, &got.rgba),
                (want.x, want.y, want.width, want.height, &want.rgba),
                "set {i}"
            );
            assert_eq!(rasterize(got), rasterize(want), "set {i}");
            let arc = timeline.active_bitmap_arc_at(at).unwrap();
            assert!(std::ptr::eq(&*arc, got));
        }
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// The display set `white_display_set`-like stream (8x4 video, one 2x2
    /// object), as produced by Python's `zlib` (stored and fixed Huffman).
    const DS_HEX: &str = "16001300080004100001800000010001000000020001140007000001eb8080ff150014000100c000000d00020002010100000082010000800000";

    #[test]
    fn zlib_compressed_packets_are_inflated() {
        let plain = hex(DS_HEX);
        let stored = hex("7801013a00c5ff16001300080004100001800000010001000000020001140007000001eb8080ff150014000100c000000d00020002010100000082010000800000982e05d2");
        let fixed = hex("780113631066e060601160606c6060600442060626064611067620ef7543c37f510611a0e00106065ea038132348be094800150300982e05d2");
        assert_eq!(inflate_zlib(&stored, 1 << 20).unwrap(), plain);
        assert_eq!(inflate_zlib(&fixed, 1 << 20).unwrap(), plain);
        assert!(inflate_zlib(&fixed, 10).is_none());
        assert!(inflate_zlib(&fixed[..20], 1 << 20).is_none());

        let mut d = PgsDecoder::new();
        d.push_packet(&packet(3.0, fixed));
        let bmp = d.active_at(3.0).expect("bitmap from zlib packet");
        assert_eq!((bmp.width, bmp.height), (2, 2));
        assert_eq!(bmp.rgba, [255u8, 255, 255, 255].repeat(4));
    }

    #[test]
    fn inflates_dynamic_huffman() {
        let expected: String = (0..40)
            .map(|i| {
                format!(
                    "Veylo PGS line {}: the quick brown fox jumps over the lazy dog\n",
                    i * i % 97
                )
            })
            .collect();
        let z = hex("78daa5953b0ec23010447b4eb147208ebf5c801609293d1f030193854080707a243a4af46a6bb4b3333be3268f4565315f4a69bb2cd399dc0f59ae43bb39c9bad767273b7dc971385f6ea28fdc7f9fcbea3dca56f793e6175d21b445e8c4987b04370ec16b36ddb2dd3d133e32d76b263ce36e038207c3c833e198ee9e4d4ff0e299ed01f614dbdd31f209a61df6242c69b83b23ef98ef9125869dbc615d131979c784372c3111fe50f08b61c6556c7a6471f77fc23ffcd565d3");
        assert_eq!(inflate_zlib(&z, 1 << 20).unwrap(), expected.as_bytes());
        // Corrupting the stream fails cleanly.
        let mut bad = z.clone();
        for b in bad.iter_mut().skip(2) {
            *b ^= 0x5A;
        }
        let _ = inflate_zlib(&bad, 1 << 20);
        assert!(!is_zlib(&[SEGMENT_PCS, 0]) && !is_zlib(b"PG") && !is_zlib(&[SEGMENT_END, 0, 0]));
    }

    #[test]
    fn pending_ods_fragments_are_capped_and_inflate_handles_max_limit() {
        let mut dec = PgsDecoder::new();
        for id in 0..(MAX_OBJECTS as u16 + 16) {
            let mut payload = Vec::with_capacity(12);
            payload.extend_from_slice(&id.to_be_bytes());
            payload.push(0); // version
            payload.push(0x80); // first, not last
            payload.extend_from_slice(&[0, 0, 1]); // data length
            payload.extend_from_slice(&1u16.to_be_bytes()); // width
            payload.extend_from_slice(&1u16.to_be_bytes()); // height
            payload.push(1);
            dec.object(&payload);
        }
        assert!(dec.pending.len() <= MAX_OBJECTS);

        // Passing usize::MAX must not overflow max_out + 1.
        assert!(inflate_zlib(
            &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
            usize::MAX
        )
        .is_some());
    }
}
