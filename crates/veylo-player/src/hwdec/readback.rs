//! A decoded VA surface copied out into system memory, for whoever cannot
//! draw it from where it is: one way for all four decoders.
//!
//! There are two paths with the same pixels. `vaDeriveImage` maps the
//! surface itself, which some drivers back with uncached (write-combined) or
//! tiled memory that the processor reads at a crawl; `vaGetImage` first has
//! the GPU copy the picture into a linear, cacheable image. The first
//! pictures of every session are read by both in turn, and the faster one
//! stays ([`ReadbackTrial`]). A path that fails leaves the field to the other.

use std::ffi::{c_int, c_uint, c_void};
use std::time::{Duration, Instant};
use veylo_base::log;

use super::ffi::*;
use super::vaapi::{hw_err, Display};
use super::zerocopy;
use crate::bitstream::PictureColor;
use crate::{PixelFormat, Result, VideoFrame};

/// A picture on a surface that is to be copied out.
#[derive(Debug, Clone, Copy)]
pub(super) struct Picture {
    pub surface: VASurfaceID,
    /// `VA_FOURCC_NV12` or `VA_FOURCC_P010`.
    pub fourcc: u32,
    /// The size of the session's surfaces.
    pub coded: (u32, u32),
    /// The part that is shown: its top-left corner and its size.
    pub origin: (u32, u32),
    pub size: (u32, u32),
    pub pts_secs: f64,
    pub color: PictureColor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readback {
    /// Try `vaDeriveImage` (zero-copy map of the surface).
    Derive,
    /// `vaCreateImage` + `vaGetImage` copy (drivers without derive support).
    GetImage,
}

impl Readback {
    fn name(self) -> &'static str {
        match self {
            Self::Derive => "vaDeriveImage",
            Self::GetImage => "vaGetImage",
        }
    }
}

/// Reads one decoder's pictures back.
#[derive(Debug)]
pub(super) struct Reader {
    /// The path in use (the one decided, or tried last).
    path: Readback,
    /// Picks between the paths on each session's first pictures.
    trial: ReadbackTrial,
    /// `vaDeriveImage` read a picture back in this session, so it can take
    /// over if `vaGetImage` fails.
    derive_works: bool,
    /// `vaGetImage` was forced (test hook): kept across sessions.
    forced_copy: bool,
    /// The session's image for `vaGetImage`, created on first use and
    /// reused for every picture until the session changes.
    image: Option<VAImage>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            path: Readback::Derive,
            trial: ReadbackTrial::default(),
            derive_works: false,
            forced_copy: false,
            image: None,
        }
    }
}

impl Reader {
    /// The session's surfaces go. The next ones (another size, bit depth or
    /// format) can favour the other path: both are timed again.
    pub(super) fn end_session(&mut self, display: &Display) {
        self.drop_image(display);
        self.derive_works = false;
        if !self.forced_copy {
            self.trial = ReadbackTrial::default();
            self.path = Readback::Derive;
        }
    }

    /// Waits for `pic` to be decoded and copies it out.
    pub(super) fn read(&mut self, display: &Display, pic: &Picture) -> Result<VideoFrame> {
        display.sync(pic.surface)?;
        let trial = self.trial.next();
        let path = trial.unwrap_or(self.path);
        if path == Readback::GetImage && trial.is_some() {
            // Creating the image is a one-time setup cost, not the path's.
            if let Err(e) = self.ensure_image(display, pic) {
                log::info!("vaCreateImage failed ({e}), keeping vaDeriveImage");
                return self.settle_on_derive(display, pic);
            }
        }
        let started = Instant::now();
        let frame = match path {
            Readback::Derive => match self.derive(display, pic) {
                Some(frame) => frame,
                None => {
                    self.trial.stop();
                    self.path = Readback::GetImage;
                    return self.get_image(display, pic);
                }
            },
            Readback::GetImage => match self.get_image(display, pic) {
                Ok(frame) => frame,
                // Derive already read this session's pictures: keep it.
                Err(e) if self.derive_works && !self.forced_copy => {
                    log::info!("vaGetImage failed ({e}), keeping vaDeriveImage");
                    return self.settle_on_derive(display, pic);
                }
                Err(e) => return Err(e),
            },
        };
        let took = started.elapsed();
        self.path = path;
        if let Some(keep) = self.trial.record(path, took) {
            let (derive, get_image) = self.trial.medians();
            log::info!(
                "VA readback: vaDeriveImage {:.2} ms, vaGetImage {:.2} ms a picture: keeping {}",
                derive.as_secs_f64() * 1e3,
                get_image.as_secs_f64() * 1e3,
                keep.name()
            );
            self.path = keep;
        }
        Ok(frame)
    }

    /// Read back through `vaDeriveImage` from now on, or `vaGetImage` for
    /// good if the driver cannot derive an image after all.
    fn settle_on_derive(&mut self, display: &Display, pic: &Picture) -> Result<VideoFrame> {
        self.trial.stop();
        self.path = Readback::Derive;
        if let Some(frame) = self.derive(display, pic) {
            return Ok(frame);
        }
        self.path = Readback::GetImage;
        self.get_image(display, pic)
    }

    /// Maps the surface with `vaDeriveImage` and copies it out; `None`
    /// (logged) when the driver cannot derive an image of its format or the
    /// copy fails: the caller then reads this picture with `vaGetImage`.
    fn derive(&mut self, display: &Display, pic: &Picture) -> Option<VideoFrame> {
        let mut image = VAImage::default();
        // SAFETY: a live display and surface; the image is destroyed below.
        let status = unsafe { (display.api.vaDeriveImage)(display.dpy, pic.surface, &mut image) };
        if status != VA_STATUS_SUCCESS {
            log::info!("vaDeriveImage unsupported (VAStatus {status:#x}), using vaGetImage");
            return None;
        }
        let frame = if image.format.fourcc == pic.fourcc {
            copy_out(display, &image, pic)
                .map_err(|e| log::info!("vaDeriveImage readback failed ({e}), using vaGetImage"))
                .ok()
        } else {
            log::info!(
                "vaDeriveImage gave fourcc {:#x} (wanted {:#x}), using vaGetImage",
                image.format.fourcc,
                pic.fourcc
            );
            None
        };
        // SAFETY: the image just derived.
        unsafe { (display.api.vaDestroyImage)(display.dpy, image.image_id) };
        self.derive_works |= frame.is_some();
        frame
    }

    /// Copies the surface into the session's image with `vaGetImage`, then
    /// out.
    fn get_image(&mut self, display: &Display, pic: &Picture) -> Result<VideoFrame> {
        let image = self.ensure_image(display, pic)?;
        let (right, bottom) = (pic.origin.0 + pic.size.0, pic.origin.1 + pic.size.1);
        if right > u32::from(image.width) || bottom > u32::from(image.height) {
            return Err(hw_err(format!(
                "a picture up to {right}x{bottom} exceeds the {}x{} readback image",
                image.width, image.height
            )));
        }
        // SAFETY: a live display, surface and image, the whole of it.
        let status = unsafe {
            (display.api.vaGetImage)(
                display.dpy,
                pic.surface,
                0,
                0,
                image.width as c_uint,
                image.height as c_uint,
                image.image_id,
            )
        };
        display.check(status, "vaGetImage")?;
        copy_out(display, &image, pic)
    }

    fn ensure_image(&mut self, display: &Display, pic: &Picture) -> Result<VAImage> {
        if let Some(image) = self.image.filter(|i| i.format.fourcc == pic.fourcc) {
            return Ok(image);
        }
        self.drop_image(display);
        let bits_per_pixel = if pic.fourcc == VA_FOURCC_P010 { 24 } else { 12 };
        let mut format = display.image_format(pic.fourcc, bits_per_pixel);
        let mut image = VAImage::default();
        let (w, h) = (pic.coded.0 as c_int, pic.coded.1 as c_int);
        // SAFETY: a live display and valid out-pointers.
        let status =
            unsafe { (display.api.vaCreateImage)(display.dpy, &mut format, w, h, &mut image) };
        display.check(status, "vaCreateImage")?;
        self.image = Some(image);
        Ok(image)
    }

    fn drop_image(&mut self, display: &Display) {
        if let Some(image) = self.image.take() {
            // SAFETY: an image of this display, destroyed once.
            unsafe { (display.api.vaDestroyImage)(display.dpy, image.image_id) };
        }
    }

    /// Whether pictures are read back with `vaDeriveImage`.
    pub(super) fn derives(&self) -> bool {
        self.path == Readback::Derive
    }

    /// Always read back through `vaGetImage`, in this and later sessions.
    #[cfg(test)]
    pub(super) fn force_get_image(&mut self) {
        self.forced_copy = true;
        self.trial.stop();
        self.path = Readback::GetImage;
    }
}

/// Where a picture lies in a mapped image, checked against its size.
#[derive(Debug, PartialEq, Eq)]
struct Layout {
    /// First byte shown, the distance of two rows, the rows and the bytes of
    /// one, for luma and for the interleaved chroma.
    planes: [(usize, usize, usize, usize); 2],
}

fn layout(image: &VAImage, pic: &Picture) -> Result<Layout> {
    if image.num_planes < 2 {
        return Err(hw_err(format!(
            "{:#x} image has {} planes",
            image.format.fourcc, image.num_planes
        )));
    }
    let sample = if pic.fourcc == VA_FOURCC_P010 { 2 } else { 1 };
    let (w, h) = (pic.size.0 as usize, pic.size.1 as usize);
    if w == 0 || h == 0 {
        return Err(hw_err("an empty picture"));
    }
    // (Chroma has one sample pair for two columns and rows.)
    let (left, top) = (pic.origin.0 as usize & !1, pic.origin.1 as usize & !1);
    let of = |plane: usize, first_row: usize, rows: usize, columns: usize| {
        let (pitch, offset) = (image.pitches[plane] as usize, image.offsets[plane] as usize);
        let start = offset + first_row * pitch + left * sample;
        let bytes = columns * sample;
        let fits = left * sample + bytes <= pitch
            && start + (rows - 1) * pitch + bytes <= image.data_size as usize;
        fits.then_some((start, pitch, rows, bytes))
    };
    let luma = of(0, top, h, w);
    let chroma = of(1, top / 2, h.div_ceil(2), w.div_ceil(2) * 2);
    match (luma, chroma) {
        (Some(luma), Some(chroma)) => Ok(Layout {
            planes: [luma, chroma],
        }),
        _ => Err(hw_err(format!(
            "VA image layout too small: pitches {:?}, offsets {:?}, size {} for {w}x{h}",
            &image.pitches[..2],
            &image.offsets[..2],
            image.data_size
        ))),
    }
}

fn copy_out(display: &Display, image: &VAImage, pic: &Picture) -> Result<VideoFrame> {
    let Layout { planes } = layout(image, pic)?;
    let api = &display.api;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: a live image's buffer, unmapped below.
    let status = unsafe { (api.vaMapBuffer)(display.dpy, image.buf, &mut ptr) };
    display.check(status, "vaMapBuffer")?;
    if ptr.is_null() {
        // SAFETY: mapped just now.
        unsafe { (api.vaUnmapBuffer)(display.dpy, image.buf) };
        return Err(hw_err("vaMapBuffer returned a null pointer"));
    }
    // SAFETY: the driver mapped `data_size` bytes at `ptr` until unmap;
    // `layout` checked every row read below against it.
    let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, image.data_size as usize) };
    let [y_plane, uv_plane] =
        planes.map(|(start, pitch, rows, bytes)| copy_plane(&data[start..], pitch, rows, bytes));
    // SAFETY: mapped above; `data` is not used any more.
    unsafe { (api.vaUnmapBuffer)(display.dpy, image.buf) };
    Ok(zerocopy::video_frame(
        pic.size.0,
        pic.size.1,
        pic.pts_secs,
        if pic.fourcc == VA_FOURCC_P010 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        &pic.color,
        y_plane,
        planes[0].3 as u32,
        uv_plane,
        planes[1].3 as u32,
    ))
}

/// Copy `rows` rows of `row_bytes` from a mapped VA image plane (`src`
/// starts at the first visible byte; rows are `pitch` apart) into a
/// pooled buffer the [`VideoFrame`] hands back on drop. Unpadded planes
/// are one bulk copy.
fn copy_plane(src: &[u8], pitch: usize, rows: usize, row_bytes: usize) -> Vec<u8> {
    let total = rows
        .checked_mul(row_bytes)
        .expect("plane byte size overflows usize");
    let mut out = crate::pool::take_plane_empty(total);
    if total == 0 {
        return out;
    }
    assert!(pitch >= row_bytes, "VA plane pitch smaller than row width");
    let need = (rows - 1)
        .checked_mul(pitch)
        .and_then(|o| o.checked_add(row_bytes))
        .expect("source plane span overflows usize");
    assert!(src.len() >= need, "source plane shorter than expected");
    assert!(out.capacity() >= total, "output plane capacity too small");
    if pitch == row_bytes {
        out.extend_from_slice(&src[..total]);
    } else {
        let dst = out.as_mut_ptr();
        // SAFETY: `out.capacity() >= total` and `src.len() >= (rows - 1) * pitch + row_bytes`
        // with `pitch >= row_bytes` were just asserted; `out` is a fresh/pooled heap
        // allocation that cannot overlap `src`. After copying every row, all `total`
        // bytes are initialized.
        unsafe {
            for row in 0..rows {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(row * pitch),
                    dst.add(row * row_bytes),
                    row_bytes,
                );
            }
            out.set_len(total);
        }
    }
    out
}

/// Pictures timed per path before [`ReadbackTrial`] picks one.
const READBACK_TRIAL_FRAMES: usize = 4;

/// Times the two paths on a session's first pictures and keeps the faster.
#[derive(Debug, Clone, Default)]
struct ReadbackTrial {
    derive: Vec<Duration>,
    get_image: Vec<Duration>,
    done: bool,
}

impl ReadbackTrial {
    /// The path to time on the next frame; `None` once decided.
    /// Alternates, derive first, so both see the same warm-up and content.
    fn next(&self) -> Option<Readback> {
        if self.done {
            None
        } else if self.derive.len() <= self.get_image.len() {
            Some(Readback::Derive)
        } else {
            Some(Readback::GetImage)
        }
    }

    /// `path` read a frame back in `took`. Once both paths have
    /// [`READBACK_TRIAL_FRAMES`] samples, returns the one to keep: the copy
    /// only when clearly (10%) faster, since mapping costs no GPU blit and
    /// no extra image memory.
    fn record(&mut self, path: Readback, took: Duration) -> Option<Readback> {
        if self.done {
            return None;
        }
        match path {
            Readback::Derive => self.derive.push(took),
            Readback::GetImage => self.get_image.push(took),
        }
        if self.derive.len() < READBACK_TRIAL_FRAMES || self.get_image.len() < READBACK_TRIAL_FRAMES
        {
            return None;
        }
        self.done = true;
        let (derive, get_image) = (typical(&mut self.derive), typical(&mut self.get_image));
        Some(if get_image.as_secs_f64() < derive.as_secs_f64() * 0.9 {
            Readback::GetImage
        } else {
            Readback::Derive
        })
    }

    /// Stop timing: one path failed or was forced.
    fn stop(&mut self) {
        self.done = true;
    }

    /// The median time per path so far, `(derive, get_image)`.
    fn medians(&self) -> (Duration, Duration) {
        (
            typical(&mut self.derive.clone()),
            typical(&mut self.get_image.clone()),
        )
    }
}

/// Median of `samples` (mean of the middle two for an even count), so one
/// preempted frame or a first-use page fault does not decide.
fn typical(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    match samples.len() {
        0 => Duration::ZERO,
        n if n % 2 == 1 => samples[n / 2],
        n => (samples[n / 2 - 1] + samples[n / 2]) / 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    /// Run a whole trial with per-path times; returns the order tried and
    /// the path kept.
    fn run(derive: &[u64], get_image: &[u64]) -> (Vec<Readback>, Option<Readback>) {
        let mut t = ReadbackTrial::default();
        let (mut d, mut g) = (derive.iter(), get_image.iter());
        let mut order = Vec::new();
        let mut keep = None;
        while let Some(path) = t.next() {
            order.push(path);
            let took = match path {
                Readback::Derive => *d.next().unwrap(),
                Readback::GetImage => *g.next().unwrap(),
            };
            if let Some(k) = t.record(path, ms(took)) {
                assert!(keep.is_none(), "decided twice");
                keep = Some(k);
            }
        }
        // Decided for good: nothing more is timed.
        assert_eq!(t.next(), None);
        assert_eq!(t.record(Readback::Derive, ms(1)), None);
        (order, keep)
    }

    #[test]
    fn alternates_then_keeps_the_faster_path() {
        // A mapped surface in write-combined memory: 9 ms against 3 ms.
        let (order, keep) = run(&[9, 9, 9, 9], &[3, 3, 3, 3]);
        assert_eq!(order.len(), 2 * READBACK_TRIAL_FRAMES);
        assert!(order
            .chunks(2)
            .all(|p| p == [Readback::Derive, Readback::GetImage]));
        assert_eq!(keep, Some(Readback::GetImage));
        // Cached mapping: derive wins.
        assert_eq!(run(&[2, 2, 2, 2], &[4, 4, 4, 4]).1, Some(Readback::Derive));
    }

    #[test]
    fn mapping_stays_unless_the_copy_is_clearly_faster() {
        // 5% faster is not worth a GPU blit and an extra image.
        assert_eq!(
            run(&[20, 20, 20, 20], &[19, 19, 19, 19]).1,
            Some(Readback::Derive)
        );
        // 15% is.
        assert_eq!(
            run(&[20, 20, 20, 20], &[17, 17, 17, 17]).1,
            Some(Readback::GetImage)
        );
        // A tie keeps the mapping.
        assert_eq!(run(&[5, 5, 5, 5], &[5, 5, 5, 5]).1, Some(Readback::Derive));
    }

    #[test]
    fn one_slow_frame_does_not_decide() {
        // A preempted or page-faulting first frame on either side.
        assert_eq!(run(&[60, 2, 2, 2], &[3, 3, 3, 3]).1, Some(Readback::Derive));
        assert_eq!(
            run(&[9, 9, 9, 9], &[40, 3, 3, 3]).1,
            Some(Readback::GetImage)
        );
    }

    #[test]
    fn a_stopped_trial_times_nothing() {
        let mut t = ReadbackTrial::default();
        assert_eq!(t.next(), Some(Readback::Derive));
        assert_eq!(t.record(Readback::Derive, ms(3)), None);
        assert_eq!(t.next(), Some(Readback::GetImage));
        t.stop();
        assert_eq!(t.next(), None);
        assert_eq!(t.record(Readback::GetImage, ms(1)), None);
    }

    #[test]
    fn typical_is_the_median() {
        assert_eq!(typical(&mut []), Duration::ZERO);
        assert_eq!(typical(&mut [ms(7)]), ms(7));
        assert_eq!(typical(&mut [ms(9), ms(1), ms(5)]), ms(5));
        assert_eq!(
            typical(&mut [ms(40), ms(2), ms(4), ms(3)]),
            Duration::from_micros(3500)
        );
    }

    fn image(pitch: u32, uv_offset: u32, size: u32) -> VAImage {
        VAImage {
            width: 64,
            height: 48,
            num_planes: 2,
            pitches: [pitch, pitch, 0],
            offsets: [0, uv_offset, 0],
            data_size: size,
            ..VAImage::default()
        }
    }

    fn picture(fourcc: u32, origin: (u32, u32), size: (u32, u32)) -> Picture {
        Picture {
            surface: 1,
            fourcc,
            coded: (64, 48),
            origin,
            size,
            pts_secs: 0.0,
            color: PictureColor::default(),
        }
    }

    #[test]
    fn a_picture_is_found_in_its_image_or_refused() {
        let whole = picture(VA_FOURCC_NV12, (0, 0), (64, 48));
        let mapped = image(64, 64 * 48, 64 * 72);
        assert_eq!(
            layout(&mapped, &whole).unwrap().planes,
            [(0, 64, 48, 64), (64 * 48, 64, 24, 64)]
        );
        // Cropped, at an odd corner and of an odd size, in 10 bits.
        let cropped = picture(VA_FOURCC_P010, (5, 3), (33, 21));
        let mapped = image(256, 256 * 48, 256 * 72);
        assert_eq!(
            layout(&mapped, &cropped).unwrap().planes,
            [(2 * 256 + 8, 256, 21, 66), (256 * 49 + 8, 256, 11, 68)]
        );
        // The last row ends the buffer; one byte less does not hold it.
        assert!(layout(&image(64, 64 * 48, 64 * 72), &whole).is_ok());
        assert!(layout(&image(64, 64 * 48, 64 * 72 - 1), &whole).is_err());
        assert!(layout(&image(63, 64 * 48, 64 * 72), &whole).is_err());
        assert!(layout(
            &image(64, 64 * 48, 64 * 72),
            &picture(VA_FOURCC_NV12, (0, 0), (0, 8))
        )
        .is_err());
        let one_plane = VAImage {
            num_planes: 1,
            ..image(64, 0, 64 * 72)
        };
        assert!(layout(&one_plane, &whole).is_err());
    }

    #[test]
    fn copy_plane_fast_unpadded_and_padded() {
        // Unpadded plane: rows are contiguous.
        let unpadded: Vec<u8> = (0..12u8).collect();
        assert_eq!(copy_plane(&unpadded, 4, 3, 4), unpadded);

        // Padded plane: sentinel bytes between rows must be skipped.
        let padded = [
            1, 2, 3, 4, 0xAA, 0xBB, // row 0 (pitch 6, row_bytes 4)
            5, 6, 7, 8, 0xCC, 0xDD, // row 1
            9, 10, 11, 12, // row 2 (exact end: no trailing padding required)
        ];
        assert_eq!(
            copy_plane(&padded, 6, 3, 4),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );

        // Empty dimensions return an empty buffer without touching `src`.
        assert!(copy_plane(&[], 0, 0, 4).is_empty());
        assert!(copy_plane(&[], 0, 4, 0).is_empty());
    }

    #[test]
    #[should_panic(expected = "VA plane pitch smaller than row width")]
    fn copy_plane_fast_rejects_narrow_pitch() {
        let _ = copy_plane(&[0; 16], 3, 2, 4);
    }

    #[test]
    #[should_panic(expected = "source plane shorter than expected")]
    fn copy_plane_fast_rejects_short_source() {
        let _ = copy_plane(&[0; 10], 6, 3, 4);
    }
}
