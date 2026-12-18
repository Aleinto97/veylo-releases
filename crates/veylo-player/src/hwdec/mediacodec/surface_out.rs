//! Bookkeeping of MediaCodec's zero-copy output, free of FFI so it can be
//! tested on any host: which image-reader picture belongs to which
//! rendered output buffer, when the reader has room for one more, how many
//! images a reader may hold, which `AHardwareBuffer` formats carry YUV,
//! and the visible rectangle of a padded buffer.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// An output buffer released into the image reader (`render = true`)
/// whose picture was not acquired yet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rendered {
    /// The timestamp MediaCodec stamps on the rendered picture (ns).
    pub ts_ns: i64,
    /// Presentation time in seconds.
    pub pts: f64,
    /// When it was released.
    pub at: Instant,
}

/// The presentation time of the rendered picture whose reader image is
/// stamped `ts_ns`. Only an exact match counts: it is removed together
/// with the pictures rendered before it (the reader lost those). Without
/// a match the queue is left alone: the image is stale (rendered before a
/// flush or seek, possibly at a later time than every picture of the new
/// position) and the caller drops it.
pub(crate) fn take_rendered(pending: &mut VecDeque<Rendered>, ts_ns: i64) -> Option<f64> {
    let i = pending.iter().position(|r| r.ts_ns == ts_ns)?;
    let pts = pending[i].pts;
    pending.drain(..=i);
    Some(pts)
}

/// Forgets the pictures rendered at least `after` before `now` whose
/// image never arrived (a codec that dropped them), oldest first, so the
/// output does not wait for them forever. Returns how many it forgot.
pub(crate) fn expire_lost(
    pending: &mut VecDeque<Rendered>,
    now: Instant,
    after: Duration,
) -> usize {
    let mut n = 0;
    while pending
        .front()
        .is_some_and(|r| now.saturating_duration_since(r.at) >= after)
    {
        pending.pop_front();
        n += 1;
    }
    n
}

/// Pictures rendered into the reader and not acquired yet, at most. The
/// reader's BufferQueue may replace a queued picture nobody acquired with
/// the next one (frame dropping, the default before API 31), so a picture
/// is only rendered once the previous one was acquired.
pub(crate) const MAX_IN_FLIGHT: usize = 1;

/// Whether one more output buffer may be rendered into a reader allowing
/// `max_images` acquired images, with `alive` acquired images not deleted
/// yet (queued in the engine, on screen, ...) and `in_flight` rendered but
/// not acquired: each rendered picture must still be acquirable.
pub(crate) fn may_render(alive: usize, in_flight: usize, max_images: usize) -> bool {
    in_flight < MAX_IN_FLIGHT && alive.saturating_add(in_flight) < max_images
}

/// Reader images held outside the engine's zero-copy queue: the frame
/// channel / the host pump's frame in hand, the host's pending picture,
/// the picture on screen (drawn, until the next draw replaces it) and the
/// decoder's own (a picture just acquired, the engine's seek-floor
/// holdback). When the display side holds more, the decoder only renders
/// less ahead: every holder hands its picture on or drops it once a newer
/// one is drawn, so the pipeline never needs more images to move.
pub(crate) const HOST_IMAGE_SLOTS: usize = 4;
/// Fewest / most images a reader allows. Each costs a decoder buffer
/// (4K P010: ~25 MB) on top of the codec's own reference pictures, which
/// a 1.8 GB TV cannot spare many of.
pub(crate) const MIN_READER_IMAGES: usize = 4;
pub(crate) const MAX_READER_IMAGES: usize = 8;

/// `maxImages` of the image reader for an engine whose zero-copy queue
/// holds `queue_limit` pictures of this stream (see
/// `engine::zero_copy_queue_limit`): 4K (queue 2) 6, 1080p (queue 4) 8.
pub(crate) fn reader_max_images(queue_limit: usize) -> i32 {
    queue_limit
        .saturating_add(HOST_IMAGE_SLOTS)
        .clamp(MIN_READER_IMAGES, MAX_READER_IMAGES) as i32
}

/// What an `AHardwareBuffer` format (`AHardwareBuffer_Desc::format`) holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferFormat {
    /// 4:2:0 YUV with 8-bit samples.
    Yuv8,
    /// 4:2:0 YUV with 10-bit samples.
    Yuv10,
    /// The gralloc's private layout (`IMPLEMENTATION_DEFINED`) or a vendor
    /// code: a video decoder's output, so YUV, of the stream's depth.
    Yuv,
    /// RGB(A), depth, raw or unknown public formats: not sampled as video
    /// (the decoder decodes to system memory instead).
    NotYuv,
}

/// `AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420`.
pub(crate) const AHB_FORMAT_Y8CB8CR8_420: u32 = 0x23;
/// `AHARDWAREBUFFER_FORMAT_YCbCr_P010`.
pub(crate) const AHB_FORMAT_YCBCR_P010: u32 = 0x36;
/// `HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED`.
const HAL_IMPLEMENTATION_DEFINED: u32 = 0x22;
/// Formats from `0x100` up are vendor (gralloc-private) codes, except the
/// fourcc-style public ones listed here as not YUV 4:2:0.
const VENDOR_FORMATS_FROM: u32 = 0x100;
/// `HAL_PIXEL_FORMAT_Y8` / `Y16` (grey, fourcc-coded).
const NOT_YUV420_FOURCCS: [u32; 2] = [0x2020_3859, 0x2036_3159];

/// Formats that carry 8-bit 4:2:0 YUV (public and Qualcomm codes).
const YUV8_FORMATS: [u32; 5] = [
    AHB_FORMAT_Y8CB8CR8_420,
    0x11,        // HAL_PIXEL_FORMAT_YCrCb_420_SP (NV21)
    0x3231_5659, // HAL_PIXEL_FORMAT_YV12
    0x7FA3_0C04, // QCOM NV12 (Venus)
    0x7FA3_0C06, // QCOM NV12 UBWC
];
/// Formats that carry 10-bit 4:2:0 YUV (public and Qualcomm codes).
const YUV10_FORMATS: [u32; 4] = [
    AHB_FORMAT_YCBCR_P010,
    0x7FA3_0C09, // QCOM TP10 UBWC
    0x7FA3_0C0A, // QCOM P010 UBWC
    0x7FA3_0C0B, // QCOM P010 (Venus)
];

pub(crate) fn classify_ahb_format(format: u32) -> BufferFormat {
    if YUV8_FORMATS.contains(&format) {
        BufferFormat::Yuv8
    } else if YUV10_FORMATS.contains(&format) {
        BufferFormat::Yuv10
    } else if format == HAL_IMPLEMENTATION_DEFINED
        || (format >= VENDOR_FORMATS_FROM && !NOT_YUV420_FOURCCS.contains(&format))
    {
        BufferFormat::Yuv
    } else {
        // 0 (unknown), RGBA_8888 (1), RGBX (2), RGB_888 (3), RGB_565 (4),
        // BGRA (5), RGBA_FP16 (0x16), RGBA_1010102 (0x2b), BLOB, depth, raw...
        BufferFormat::NotYuv
    }
}

/// Whether a buffer of `format` holds 10-bit samples (`stream_ten_bit`
/// decides for formats that do not say).
pub(crate) fn ahb_is_ten_bit(format: u32, stream_ten_bit: bool) -> bool {
    match classify_ahb_format(format) {
        BufferFormat::Yuv10 => true,
        BufferFormat::Yuv8 => false,
        BufferFormat::Yuv | BufferFormat::NotYuv => stream_ten_bit,
    }
}

/// The visible rectangle `(left, top, right, bottom)` of a picture in a
/// buffer of `buffer` = (width, height) (`AHardwareBuffer_describe`, the
/// coded size with its padding): the image's crop rectangle clamped to the
/// buffer, else the image's own size (`AImage_getWidth` / `getHeight`,
/// which give the crop size) from the top-left corner, else the whole
/// buffer.
pub(crate) fn visible_crop(
    buffer: (u32, u32),
    crop: Option<(i32, i32, i32, i32)>,
    image_size: (i32, i32),
) -> (u32, u32, u32, u32) {
    let (bw, bh) = buffer;
    let clamp = |v: i32, max: u32| (v.max(0) as u32).min(max);
    if let Some((l, t, r, b)) = crop {
        let rect = (clamp(l, bw), clamp(t, bh), clamp(r, bw), clamp(b, bh));
        if rect.2 > rect.0 && rect.3 > rect.1 {
            return rect;
        }
    }
    let (w, h) = (clamp(image_size.0, bw), clamp(image_size.1, bh));
    if w > 0 && h > 0 {
        (0, 0, w, h)
    } else {
        (0, 0, bw, bh)
    }
}

/// Counts an event and says when to log it: the first time, then at most
/// once per `every`.
#[derive(Debug, Default)]
pub(crate) struct RateLimited {
    count: u64,
    logged_at: Option<Instant>,
}

impl RateLimited {
    /// Notes one event at `now`; `Some(total so far)` when it should be logged.
    pub(crate) fn note(&mut self, now: Instant, every: Duration) -> Option<u64> {
        self.count += 1;
        let due = self
            .logged_at
            .is_none_or(|at| now.saturating_duration_since(at) >= every);
        due.then(|| {
            self.logged_at = Some(now);
            self.count
        })
    }
}

/// Pictures larger than this (2560x1440) are the "4K" class: zero-copy
/// failures there (too few GPU buffers of that size) say nothing about
/// smaller pictures, and the other way round.
const UHD_PIXELS_ABOVE: u64 = 2560 * 1440;

/// Whether a `width` x `height` picture is in the 4K class.
pub(crate) fn uhd_class(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) > UHD_PIXELS_ABOVE
}

/// Codecs whose zero-copy output failed, per picture-size class
/// ([`uhd_class`]): they decode to system memory there from then on.
#[derive(Debug, Default)]
pub(crate) struct Refusals {
    entries: Vec<(String, bool)>,
}

impl Refusals {
    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Notes that `codec` failed zero-copy output for the `uhd` class.
    /// `true` when this is news.
    pub(crate) fn refuse(&mut self, codec: &str, uhd: bool) -> bool {
        if self.refused(codec, uhd) {
            return false;
        }
        self.entries.push((codec.to_owned(), uhd));
        true
    }

    pub(crate) fn refused(&self, codec: &str, uhd: bool) -> bool {
        self.entries.iter().any(|(c, u)| c == codec && *u == uhd)
    }
}

/// Packets fed since the last keyframe while zero-copy output has not
/// shown a picture yet: if it fails then, the system-memory codec decodes
/// them again instead of waiting for the next keyframe. Bounded; past the
/// bounds it holds nothing until the next keyframe.
#[derive(Debug)]
pub(crate) struct Replay<T> {
    items: Vec<T>,
    bytes: usize,
    max_items: usize,
    max_bytes: usize,
}

impl<T> Replay<T> {
    pub(crate) fn new(max_items: usize, max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            bytes: 0,
            max_items,
            max_bytes,
        }
    }

    /// Keeps `item` (`bytes` long): a keyframe starts over, anything else
    /// joins a run that started with one.
    pub(crate) fn push(&mut self, item: T, bytes: usize, keyframe: bool) {
        if keyframe {
            self.clear();
        } else if self.items.is_empty() {
            return;
        }
        if self.items.len() >= self.max_items || self.bytes.saturating_add(bytes) > self.max_bytes {
            // Too long a run to decode again: wait for a keyframe instead.
            self.clear();
            return;
        }
        self.bytes += bytes;
        self.items.push(item);
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }

    pub(crate) fn take(&mut self) -> Vec<T> {
        self.bytes = 0;
        std::mem::take(&mut self.items)
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

/// Presentation time below which pictures of a replayed run are not
/// shown: only the `keep` latest (by `pts`) are, so a long run does not
/// unpack a burst of large pictures at once. `None` keeps them all.
pub(crate) fn replay_floor(pts: &[f64], keep: usize) -> Option<f64> {
    if keep == 0 || pts.len() <= keep {
        return None;
    }
    let mut sorted: Vec<f64> = pts.iter().copied().filter(|p| p.is_finite()).collect();
    if sorted.len() <= keep {
        return None;
    }
    sorted.sort_by(|a, b| b.total_cmp(a));
    Some(sorted[keep - 1])
}

/// Zero-copy errors in a row after pictures were shown that switch the
/// stream to system-memory output (fewer than the engine's own limit
/// before it gives up on hardware decoding).
pub(crate) const MID_STREAM_SURFACE_ERRORS: u32 = 2;

/// What a zero-copy decode error means for the stream: before the first
/// picture any error is a zero-copy failure; after it, only
/// [`MID_STREAM_SURFACE_ERRORS`] in a row (one could be a bad packet).
pub(crate) fn surface_error_is_fatal(pictures_shown: bool, errors_in_a_row: u32) -> bool {
    !pictures_shown || errors_in_a_row >= MID_STREAM_SURFACE_ERRORS
}

/// Zero-copy start-up watchdog: inputs queued and time since the first
/// one without any output buffer at all, after which the codec counts as
/// stuck (a decoder that failed to allocate its output buffers can go
/// silent instead of reporting an error).
pub(crate) const SILENT_INPUTS: u32 = 48;
pub(crate) const SILENT_FOR: Duration = Duration::from_secs(3);

pub(crate) fn surface_silent(inputs: u32, since_first: Duration, outputs_seen: bool) -> bool {
    !outputs_seen && inputs >= SILENT_INPUTS && since_first >= SILENT_FOR
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(ts_secs: &[f64], at: Instant) -> VecDeque<Rendered> {
        ts_secs
            .iter()
            .map(|&s| Rendered {
                ts_ns: (s * 1e9) as i64,
                pts: s,
                at,
            })
            .collect()
    }

    fn ns(s: f64) -> i64 {
        (s * 1e9) as i64
    }

    #[test]
    fn exact_match_takes_the_picture_and_those_rendered_before_it() {
        let now = Instant::now();
        let mut q = queue(&[1.0, 1.04, 1.08], now);
        assert_eq!(take_rendered(&mut q, ns(1.04)), Some(1.04));
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].pts, 1.08);
        assert_eq!(take_rendered(&mut q, ns(1.08)), Some(1.08));
        assert!(q.is_empty());
        assert_eq!(take_rendered(&mut q, ns(1.08)), None);
    }

    #[test]
    fn stale_image_after_a_backward_seek_leaves_the_queue_alone() {
        let now = Instant::now();
        // Seeked back from 600 s to 10 s: a picture rendered at 600 s
        // arrives after the new position's first one was rendered.
        let mut q = queue(&[10.0, 10.04], now);
        assert_eq!(take_rendered(&mut q, ns(600.0)), None);
        assert_eq!(
            q.len(),
            2,
            "a larger stale stamp must not pop the new pictures"
        );
        // Also one between the new pictures that was never rendered.
        assert_eq!(take_rendered(&mut q, ns(10.02)), None);
        assert_eq!(q.len(), 2);
        assert_eq!(take_rendered(&mut q, ns(10.0)), Some(10.0));
        assert_eq!(take_rendered(&mut q, ns(10.04)), Some(10.04));
    }

    #[test]
    fn stale_image_after_a_forward_seek_is_not_matched_either() {
        let now = Instant::now();
        let mut q = queue(&[600.0], now);
        assert_eq!(take_rendered(&mut q, ns(10.0)), None);
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn lost_pictures_expire_oldest_first() {
        let t0 = Instant::now();
        let mut q = queue(&[1.0], t0);
        q.push_back(Rendered {
            ts_ns: ns(1.04),
            pts: 1.04,
            at: t0 + Duration::from_millis(100),
        });
        let after = Duration::from_millis(250);
        assert_eq!(
            expire_lost(&mut q, t0 + Duration::from_millis(200), after),
            0
        );
        assert_eq!(
            expire_lost(&mut q, t0 + Duration::from_millis(260), after),
            1
        );
        assert_eq!(q.len(), 1);
        assert_eq!(
            expire_lost(&mut q, t0 + Duration::from_millis(400), after),
            1
        );
        assert!(q.is_empty());
    }

    #[test]
    fn renders_one_at_a_time_and_only_with_room() {
        // Empty reader.
        assert!(may_render(0, 0, 6));
        // One rendered and not acquired yet: wait for it first.
        assert!(!may_render(0, 1, 6));
        // Five images held by the display side: one more fits.
        assert!(may_render(5, 0, 6));
        // Six held: the reader could not hand out another.
        assert!(!may_render(6, 0, 6));
        assert!(!may_render(7, 0, 6));
        assert!(!may_render(usize::MAX, 0, 6));
    }

    #[test]
    fn reader_images_follow_the_engine_queue() {
        // 4K (queue 2) and 1080p (queue 4).
        assert_eq!(reader_max_images(2), 6);
        assert_eq!(reader_max_images(4), 8);
        // Allocation-tight engine queue of one.
        assert_eq!(reader_max_images(1), 5);
        assert_eq!(reader_max_images(0), MIN_READER_IMAGES as i32);
        assert_eq!(reader_max_images(100), MAX_READER_IMAGES as i32);
        // Every picture the display side can hold in steady state fits.
        assert!(reader_max_images(2) as usize >= 2 + HOST_IMAGE_SLOTS);
    }

    #[test]
    fn only_yuv_buffers_are_sampled_as_video() {
        assert_eq!(
            classify_ahb_format(AHB_FORMAT_Y8CB8CR8_420),
            BufferFormat::Yuv8
        );
        assert_eq!(classify_ahb_format(0x11), BufferFormat::Yuv8);
        assert_eq!(classify_ahb_format(0x7FA3_0C06), BufferFormat::Yuv8);
        assert_eq!(
            classify_ahb_format(AHB_FORMAT_YCBCR_P010),
            BufferFormat::Yuv10
        );
        assert_eq!(classify_ahb_format(0x7FA3_0C09), BufferFormat::Yuv10);
        assert_eq!(classify_ahb_format(0x22), BufferFormat::Yuv);
        assert_eq!(classify_ahb_format(0x7FA3_0C99), BufferFormat::Yuv);
        assert_eq!(classify_ahb_format(0x105), BufferFormat::Yuv);
        for rgb in [0, 1, 2, 3, 4, 5, 0x16, 0x2b, 0x21, 0x30, 0x38, 0x2020_3859] {
            assert_eq!(classify_ahb_format(rgb), BufferFormat::NotYuv, "{rgb:#x}");
        }
        assert!(ahb_is_ten_bit(AHB_FORMAT_YCBCR_P010, false));
        assert!(!ahb_is_ten_bit(AHB_FORMAT_Y8CB8CR8_420, true));
        assert!(ahb_is_ten_bit(0x22, true));
        assert!(!ahb_is_ten_bit(0x22, false));
    }

    #[test]
    fn padded_buffers_keep_their_coded_size_and_crop() {
        // 1080p in a 1088-row buffer: AImage_getHeight says 1080.
        assert_eq!(
            visible_crop((1920, 1088), Some((0, 0, 1920, 1080)), (1920, 1080)),
            (0, 0, 1920, 1080)
        );
        // A crop with an offset is kept as it is.
        assert_eq!(
            visible_crop((1920, 1088), Some((8, 4, 1912, 1084)), (1904, 1080)),
            (8, 4, 1912, 1084)
        );
        // Out-of-range edges are clamped to the buffer.
        assert_eq!(
            visible_crop((1920, 1088), Some((-2, 0, 4000, 1080)), (1920, 1080)),
            (0, 0, 1920, 1080)
        );
        // No (or an empty) crop: the image's size from the corner.
        assert_eq!(
            visible_crop((1920, 1088), None, (1920, 1080)),
            (0, 0, 1920, 1080)
        );
        assert_eq!(
            visible_crop((1920, 1088), Some((0, 0, 0, 0)), (1920, 1080)),
            (0, 0, 1920, 1080)
        );
        // Nothing usable: the whole buffer.
        assert_eq!(visible_crop((1920, 1088), None, (0, 0)), (0, 0, 1920, 1088));
    }

    #[test]
    fn rate_limited_logs_first_then_periodically() {
        let t0 = Instant::now();
        let every = Duration::from_secs(5);
        let mut r = RateLimited::default();
        assert_eq!(r.note(t0, every), Some(1));
        assert_eq!(r.note(t0 + Duration::from_secs(1), every), None);
        assert_eq!(r.note(t0 + Duration::from_secs(2), every), None);
        assert_eq!(r.note(t0 + Duration::from_secs(6), every), Some(4));
    }

    #[test]
    fn uhd_class_splits_at_1440p() {
        assert!(uhd_class(3840, 2160));
        assert!(uhd_class(3840, 1600));
        assert!(uhd_class(4096, 1716));
        assert!(!uhd_class(2560, 1440));
        assert!(!uhd_class(1920, 1080));
        assert!(!uhd_class(0, 0));
    }

    #[test]
    fn refusals_are_per_codec_and_class() {
        let mut r = Refusals::new();
        assert!(!r.refused("OMX.realtek.video.decoder", true));
        assert!(r.refuse("OMX.realtek.video.decoder", true));
        assert!(!r.refuse("OMX.realtek.video.decoder", true), "noted once");
        assert!(r.refused("OMX.realtek.video.decoder", true));
        // 1080p on the same codec keeps zero-copy.
        assert!(!r.refused("OMX.realtek.video.decoder", false));
        assert!(!r.refused("c2.other.hevc.decoder", true));
    }

    #[test]
    fn replay_keeps_the_run_since_the_last_keyframe() {
        let mut r = Replay::new(4, 100);
        // Nothing before a keyframe.
        r.push(0, 10, false);
        assert_eq!(r.len(), 0);
        r.push(1, 10, true);
        r.push(2, 10, false);
        r.push(3, 10, false);
        assert_eq!(r.len(), 3);
        // A new keyframe starts over.
        r.push(4, 10, true);
        r.push(5, 10, false);
        assert_eq!(r.take(), vec![4, 5]);
        assert_eq!(r.len(), 0);
        // Too many packets: dropped until the next keyframe.
        for (i, key) in [
            (6, true),
            (7, false),
            (8, false),
            (9, false),
            (10, false),
            (11, false),
        ] {
            r.push(i, 1, key);
        }
        assert_eq!(r.len(), 0);
        r.push(12, 1, true);
        assert_eq!(r.len(), 1);
        // Too many bytes likewise.
        r.push(13, 200, false);
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn replay_floor_keeps_the_latest_pictures() {
        assert_eq!(replay_floor(&[0.0, 0.04], 4), None);
        // Decode order with B-frames: keep the four latest presentation times.
        let pts = [0.0, 0.16, 0.08, 0.04, 0.12, 0.32, 0.24, 0.20, 0.28];
        assert_eq!(replay_floor(&pts, 4), Some(0.20));
        assert_eq!(replay_floor(&pts, 1), Some(0.32));
        assert_eq!(replay_floor(&pts, 0), None);
    }

    #[test]
    fn surface_errors_before_the_first_picture_are_fatal_at_once() {
        assert!(surface_error_is_fatal(false, 1));
        assert!(!surface_error_is_fatal(true, 1));
        assert!(surface_error_is_fatal(true, MID_STREAM_SURFACE_ERRORS));
    }

    #[test]
    fn silent_codec_counts_as_stuck_only_after_inputs_and_time() {
        assert!(!surface_silent(SILENT_INPUTS, SILENT_FOR, true));
        assert!(!surface_silent(SILENT_INPUTS - 1, SILENT_FOR, false));
        assert!(!surface_silent(SILENT_INPUTS, SILENT_FOR / 2, false));
        assert!(surface_silent(SILENT_INPUTS, SILENT_FOR, false));
    }
}
