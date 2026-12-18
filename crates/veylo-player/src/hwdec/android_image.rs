//! Android zero-copy output: MediaCodec renders decoded pictures into an
//! `AImageReader`'s Surface, and each picture reaches the renderer as an
//! `AHardwareBuffer` ([`HardwareBufferImage`]) that the GPU samples
//! directly (`EGL_ANDROID_get_native_client_buffer` +
//! `EGL_ANDROID_image_native_buffer`). No pixel goes through the CPU.
//!
//! `AImageReader` / `AImage` (`libmediandk.so`, API 26) and
//! `AHardwareBuffer_describe` (`libandroid.so`, API 26) are opened at run
//! time like the rest of the MediaCodec bindings.
//!
//! Lifetimes: a [`HardwareBufferImage`] keeps its reader alive (an
//! `Arc`), so an image still queued or on screen after its decoder closed
//! stays valid; the reader is deleted with its last image. Dropping an
//! image hands its buffer back to the decoder. The reader counts its
//! images alive ([`ImageReader::alive`]) so the decoder only renders a
//! picture it will be able to acquire.
//!
//! Geometry: [`HardwareBufferImage::size`] is the buffer's coded size from
//! `AHardwareBuffer_describe` (e.g. 1920x1088, padding included; required,
//! as `AImage_getWidth` / `getHeight` give the crop size), and
//! [`HardwareBufferImage::crop`] the visible rectangle inside it, whose
//! top-left corner may be off the origin.
//!
//! The renderer reports whether it can import these buffers
//! ([`set_gpu_import_supported`], [`note_gpu_import_failed`]) and whether
//! it can sample them as raw Y'CbCr ([`set_yuv_target_supported`], which
//! Dolby Vision Profile 5 needs); the MediaCodec decoder only renders into
//! a reader while that holds and decodes to system memory otherwise.

use std::ffi::c_void;
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::mediacodec::surface_out;

/// `AIMAGE_FORMAT_PRIVATE`: the decoder's own (possibly tiled or
/// compressed) layout, readable by the GPU only.
const AIMAGE_FORMAT_PRIVATE: i32 = 0x22;
/// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE`.
const USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
const AMEDIA_OK: i32 = 0;
/// `AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE`.
pub(crate) const NO_BUFFER_AVAILABLE: i32 = -30001;
/// `AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED`.
pub(crate) const MAX_IMAGES_ACQUIRED: i32 = -30002;

/// `AHARDWAREBUFFER_FORMAT_YCbCr_P010`.
pub const AHB_FORMAT_YCBCR_P010: u32 = surface_out::AHB_FORMAT_YCBCR_P010;
/// `AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420`.
pub const AHB_FORMAT_Y8CB8CR8_420: u32 = surface_out::AHB_FORMAT_Y8CB8CR8_420;

/// `AImageReader_ImageListener`.
#[repr(C)]
struct ImageListener {
    context: *mut c_void,
    on_image_available: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct AImageCropRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// `AHardwareBuffer_Desc`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct AHardwareBufferDesc {
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
    usage: u64,
    stride: u32,
    rfu0: u32,
    rfu1: u64,
}

const _: () = assert!(std::mem::size_of::<AHardwareBufferDesc>() == 40);

type ReaderNewFn = unsafe extern "C" fn(i32, i32, i32, u64, i32, *mut *mut c_void) -> i32;
type ReaderGetWindowFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
type ReaderAcquireFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
type ReaderDeleteFn = unsafe extern "C" fn(*mut c_void);
type ImageDeleteFn = unsafe extern "C" fn(*mut c_void);
type ImageDeleteAsyncFn = unsafe extern "C" fn(*mut c_void, i32);
type ImageGetBufferFn = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
type ImageGetI64Fn = unsafe extern "C" fn(*const c_void, *mut i64) -> i32;
type ImageGetI32Fn = unsafe extern "C" fn(*const c_void, *mut i32) -> i32;
type ImageGetCropFn = unsafe extern "C" fn(*const c_void, *mut AImageCropRect) -> i32;
type BufferDescribeFn = unsafe extern "C" fn(*const c_void, *mut AHardwareBufferDesc);
type ReaderSetListenerFn = unsafe extern "C" fn(*mut c_void, *mut ImageListener) -> i32;

struct Api {
    reader_new: ReaderNewFn,
    reader_get_window: ReaderGetWindowFn,
    reader_acquire_next: ReaderAcquireFn,
    reader_delete: ReaderDeleteFn,
    /// `AImageReader_setImageListener`; without it waits poll.
    reader_set_listener: Option<ReaderSetListenerFn>,
    image_delete: ImageDeleteFn,
    image_delete_async: ImageDeleteAsyncFn,
    image_get_hardware_buffer: ImageGetBufferFn,
    image_get_timestamp: ImageGetI64Fn,
    image_get_width: ImageGetI32Fn,
    image_get_height: ImageGetI32Fn,
    image_get_crop_rect: ImageGetCropFn,
    /// Required for zero-copy output ([`zero_copy_available`]): the
    /// buffer's coded size and format.
    buffer_describe: Option<BufferDescribeFn>,
    _media: libloading::Library,
    _android: Option<libloading::Library>,
}

impl Api {
    fn load() -> Result<Self, String> {
        let err = |e: libloading::Error| format!("AImageReader: {e}");
        // SAFETY: system libraries already loaded in every app process;
        // each symbol is cast to its exact `<media/NdkImage*.h>` /
        // `<android/hardware_buffer.h>` signature.
        unsafe {
            let media = libloading::Library::new("libmediandk.so").map_err(err)?;
            let android = libloading::Library::new("libandroid.so").ok();
            macro_rules! sym {
                ($name:literal) => {
                    *media.get(concat!($name, "\0").as_bytes()).map_err(err)?
                };
            }
            let buffer_describe = android.as_ref().and_then(|lib| {
                lib.get::<BufferDescribeFn>(b"AHardwareBuffer_describe\0")
                    .ok()
                    .map(|s| *s)
            });
            let reader_set_listener = media
                .get::<ReaderSetListenerFn>(b"AImageReader_setImageListener\0")
                .ok()
                .map(|s| *s);
            Ok(Self {
                reader_new: sym!("AImageReader_newWithUsage"),
                reader_get_window: sym!("AImageReader_getWindow"),
                reader_acquire_next: sym!("AImageReader_acquireNextImage"),
                reader_delete: sym!("AImageReader_delete"),
                reader_set_listener,
                image_delete: sym!("AImage_delete"),
                image_delete_async: sym!("AImage_deleteAsync"),
                image_get_hardware_buffer: sym!("AImage_getHardwareBuffer"),
                image_get_timestamp: sym!("AImage_getTimestamp"),
                image_get_width: sym!("AImage_getWidth"),
                image_get_height: sym!("AImage_getHeight"),
                image_get_crop_rect: sym!("AImage_getCropRect"),
                buffer_describe,
                _media: media,
                _android: android,
            })
        }
    }
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref().map_err(Clone::clone)
}

/// Whether this device can hand decoded pictures over as hardware
/// buffers: the reader API and `AHardwareBuffer_describe` (the buffer's
/// coded size, which nothing else reports) both load.
pub(crate) fn zero_copy_available() -> Result<(), String> {
    match api()?.buffer_describe {
        Some(_) => Ok(()),
        None => Err("AHardwareBuffer_describe unavailable".into()),
    }
}

// ------------------------------------------------------------------ renderer capability

const IMPORT_UNKNOWN: u8 = 0;
const IMPORT_SUPPORTED: u8 = 1;
const IMPORT_UNSUPPORTED: u8 = 2;
static GPU_IMPORT: AtomicU8 = AtomicU8::new(IMPORT_UNKNOWN);

/// The renderer can (or cannot) sample [`HardwareBufferImage`]s: called
/// when it starts on its GL context. Until a renderer says otherwise the
/// decoder assumes it can (every API 26+ device has the EGL extensions).
pub fn set_gpu_import_supported(supported: bool) {
    if supported {
        // A failure noted by a draw is never undone by a later start.
        let _ = GPU_IMPORT.compare_exchange(
            IMPORT_UNKNOWN,
            IMPORT_SUPPORTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    } else {
        GPU_IMPORT.store(IMPORT_UNSUPPORTED, Ordering::Release);
    }
}

/// A draw could not import a [`HardwareBufferImage`]: decoders switch back
/// to system-memory output (once, for the rest of the process).
pub fn note_gpu_import_failed() {
    if GPU_IMPORT.swap(IMPORT_UNSUPPORTED, Ordering::AcqRel) != IMPORT_UNSUPPORTED {
        log::warn!(
            "android_image: the renderer cannot import hardware buffers; decoding to system memory"
        );
    }
}

/// Whether decoders should render into an [`ImageReader`].
pub fn gpu_import_allowed() -> bool {
    GPU_IMPORT.load(Ordering::Acquire) != IMPORT_UNSUPPORTED
}

static YUV_TARGET: AtomicU8 = AtomicU8::new(IMPORT_UNKNOWN);

/// The renderer can (or cannot) sample [`HardwareBufferImage`]s as raw
/// Y'CbCr (`GL_EXT_YUV_target`): called when it starts on its GL context,
/// next to [`set_gpu_import_supported`]. Dolby Vision Profile 5 (IPT-PQ-c2,
/// a matrix the driver's YUV conversion does not know) is drawn zero-copy
/// only with it; without it those streams decode to system memory while
/// every other stream stays zero-copy.
pub fn set_yuv_target_supported(supported: bool) {
    YUV_TARGET.store(
        if supported {
            IMPORT_SUPPORTED
        } else {
            IMPORT_UNSUPPORTED
        },
        Ordering::Release,
    );
}

/// Whether the renderer can sample hardware buffers as raw Y'CbCr (assumed
/// until a renderer says otherwise, like [`gpu_import_allowed`]).
pub fn yuv_target_supported() -> bool {
    YUV_TARGET.load(Ordering::Acquire) != IMPORT_UNSUPPORTED
}

// ------------------------------------------------------------------ reader

/// Wakes a decoder waiting for a rendered picture: a counter of
/// `onImageAvailable` calls plus a condvar.
#[derive(Default)]
struct ImageSignal {
    available: Mutex<u64>,
    cond: Condvar,
}

/// `AImageReader_ImageListener::onImageAvailable`, on the reader's
/// callback thread.
unsafe extern "C" fn on_image_available(context: *mut c_void, _reader: *mut c_void) {
    // SAFETY: `context` is the `ImageSignal` the reader's `ReaderInner`
    // keeps alive until after `AImageReader_delete` (which stops callbacks).
    let signal = unsafe { &*(context as *const ImageSignal) };
    let mut n = signal.available.lock().unwrap_or_else(|p| p.into_inner());
    *n = n.wrapping_add(1);
    signal.cond.notify_all();
}

/// An `AImageReader`, deleted once the decoder and every image let go.
struct ReaderInner {
    api: &'static Api,
    ptr: *mut c_void,
    /// Images acquired and not deleted yet.
    alive: AtomicUsize,
    /// `Some` while the listener is set (the reader holds a pointer into it).
    signal: Option<Box<ImageSignal>>,
}

// SAFETY: AImageReader is internally locked; acquire happens on the decode
// thread, image deletion on whichever thread drops the image.
unsafe impl Send for ReaderInner {}
unsafe impl Sync for ReaderInner {}

impl Drop for ReaderInner {
    fn drop(&mut self) {
        // SAFETY: created by AImageReader_newWithUsage, deleted once, after
        // every image (each holds an Arc) was deleted. Deleting stops the
        // listener's callbacks before `signal` is dropped (fields drop
        // after this body).
        unsafe { (self.api.reader_delete)(self.ptr) };
    }
}

/// One attempt at the next rendered picture.
pub(crate) enum Acquired {
    Image(HardwareBufferImage),
    /// Nothing rendered is waiting.
    Empty,
    /// The reader already handed out `maxImages` images
    /// (`AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED`).
    Full,
}

/// The decoder's side of an `AImageReader`: its Surface (`ANativeWindow`)
/// for `AMediaCodec_configure`, and the pictures rendered into it.
pub(crate) struct ImageReader {
    inner: Arc<ReaderInner>,
    window: *mut c_void,
    max_images: usize,
}

// SAFETY: see ReaderInner; the window pointer is owned by the reader.
unsafe impl Send for ImageReader {}

impl ImageReader {
    /// A reader of GPU-sampled private-format buffers, `width` x `height`
    /// as a size hint (the codec sets its own), holding at most
    /// `max_images` pictures acquired at once.
    pub(crate) fn new(width: u32, height: u32, max_images: i32) -> Result<Self, String> {
        let api = api()?;
        let (w, h) = match (width, height) {
            (0, _) | (_, 0) => (1920, 1080),
            (w, h) => (w.min(i32::MAX as u32) as i32, h.min(i32::MAX as u32) as i32),
        };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: valid out pointer.
        let status = unsafe {
            (api.reader_new)(
                w,
                h,
                AIMAGE_FORMAT_PRIVATE,
                USAGE_GPU_SAMPLED_IMAGE,
                max_images,
                &mut ptr,
            )
        };
        if status != AMEDIA_OK || ptr.is_null() {
            return Err(format!("AImageReader_newWithUsage: status {status}"));
        }
        let mut inner = ReaderInner {
            api,
            ptr,
            alive: AtomicUsize::new(0),
            signal: None,
        };
        if let Some(set_listener) = api.reader_set_listener {
            let signal = Box::new(ImageSignal::default());
            let mut listener = ImageListener {
                context: &*signal as *const ImageSignal as *mut c_void,
                on_image_available,
            };
            // SAFETY: live reader; the reader copies the listener struct,
            // and `signal` (its context) lives in `inner` until after the
            // reader is deleted.
            if unsafe { set_listener(ptr, &mut listener) } == AMEDIA_OK {
                inner.signal = Some(signal);
            }
        }
        let inner = Arc::new(inner);
        let mut window = std::ptr::null_mut();
        // SAFETY: live reader; the window stays owned by it.
        let status = unsafe { (api.reader_get_window)(ptr, &mut window) };
        if status != AMEDIA_OK || window.is_null() {
            return Err(format!("AImageReader_getWindow: status {status}"));
        }
        Ok(Self {
            inner,
            window,
            max_images: max_images.max(1) as usize,
        })
    }

    /// `maxImages`: images the reader hands out at once.
    pub(crate) fn max_images(&self) -> usize {
        self.max_images
    }

    /// Images acquired from this reader and not deleted yet (in the
    /// engine's queue, on their way to the screen, on screen).
    pub(crate) fn alive(&self) -> usize {
        self.inner.alive.load(Ordering::Acquire)
    }

    /// [`Self::acquire`], waiting until `deadline` for a picture to arrive
    /// (woken by the reader's listener; short sleeps without one).
    pub(crate) fn acquire_until(&self, deadline: Instant) -> Result<Acquired, String> {
        loop {
            let seen = self
                .inner
                .signal
                .as_ref()
                .map(|s| *s.available.lock().unwrap_or_else(|p| p.into_inner()));
            let got = self.acquire()?;
            let now = Instant::now();
            if !matches!(got, Acquired::Empty) || now >= deadline {
                return Ok(got);
            }
            let left = deadline - now;
            match (self.inner.signal.as_ref(), seen) {
                (Some(signal), Some(seen)) => {
                    let n = signal.available.lock().unwrap_or_else(|p| p.into_inner());
                    // A picture that arrived since `seen` wakes us at once;
                    // the cap covers a callback that never comes.
                    let _ = signal
                        .cond
                        .wait_timeout_while(n, left.min(Duration::from_millis(4)), |n| *n == seen)
                        .unwrap_or_else(|p| p.into_inner());
                }
                _ => std::thread::sleep(left.min(Duration::from_micros(500))),
            }
        }
    }

    /// The `ANativeWindow*` to configure the codec with (owned by the reader).
    pub(crate) fn window(&self) -> *mut c_void {
        self.window
    }

    /// The next rendered picture, without waiting.
    pub(crate) fn acquire(&self) -> Result<Acquired, String> {
        let api = self.inner.api;
        let describe = api
            .buffer_describe
            .ok_or_else(|| "AHardwareBuffer_describe unavailable".to_owned())?;
        let mut image = std::ptr::null_mut();
        // SAFETY: live reader, valid out pointer. The blocking variant
        // waits for the codec's fence, so the picture is complete.
        let status = unsafe { (api.reader_acquire_next)(self.inner.ptr, &mut image) };
        match status {
            AMEDIA_OK if !image.is_null() => {}
            NO_BUFFER_AVAILABLE => return Ok(Acquired::Empty),
            MAX_IMAGES_ACQUIRED => return Ok(Acquired::Full),
            AMEDIA_OK => return Err("AImageReader_acquireNextImage gave no image".into()),
            other => return Err(format!("AImageReader_acquireNextImage: status {other}")),
        }
        // From here the image is deleted (and uncounted) on every path.
        self.inner.alive.fetch_add(1, Ordering::AcqRel);
        let mut out = HardwareBufferImage {
            reader: Arc::clone(&self.inner),
            image,
            buffer: std::ptr::null_mut(),
            timestamp_ns: 0,
            width: 0,
            height: 0,
            crop: (0, 0, 0, 0),
            format: 0,
            release_fence: Mutex::new(None),
        };
        let mut buffer = std::ptr::null_mut();
        let mut ts = 0i64;
        let (mut w, mut h) = (0i32, 0i32);
        let mut crop = AImageCropRect::default();
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: live image; the buffer stays valid while the image lives.
        let has_crop = unsafe {
            let status = (api.image_get_hardware_buffer)(image, &mut buffer);
            if status != AMEDIA_OK || buffer.is_null() {
                return Err(format!("AImage_getHardwareBuffer: status {status}"));
            }
            describe(buffer, &mut desc);
            (api.image_get_timestamp)(image, &mut ts);
            (api.image_get_width)(image, &mut w);
            (api.image_get_height)(image, &mut h);
            (api.image_get_crop_rect)(image, &mut crop) == AMEDIA_OK
        };
        if desc.width == 0 || desc.height == 0 {
            return Err("AHardwareBuffer_describe gave an empty buffer".into());
        }
        out.buffer = buffer;
        out.timestamp_ns = ts;
        // The buffer's own (coded) size: AImage_getWidth / getHeight give
        // the crop size, which would make the renderer sample padding.
        out.width = desc.width;
        out.height = desc.height;
        out.format = desc.format;
        out.crop = surface_out::visible_crop(
            (desc.width, desc.height),
            has_crop.then_some((crop.left, crop.top, crop.right, crop.bottom)),
            (w, h),
        );
        Ok(Acquired::Image(out))
    }

    /// Deletes every picture waiting in the reader (after a codec flush:
    /// they belong to the old position). Stops early, leaving the rest,
    /// when the display side holds every image the reader allows.
    pub(crate) fn discard_waiting(&self) -> usize {
        let mut n = 0;
        while let Ok(Acquired::Image(image)) = self.acquire() {
            drop(image);
            n += 1;
        }
        n
    }
}

/// One decoded picture in an `AHardwareBuffer`, owned until dropped
/// (`AImage_delete` hands the buffer back to the decoder).
pub struct HardwareBufferImage {
    reader: Arc<ReaderInner>,
    image: *mut c_void,
    buffer: *mut c_void,
    timestamp_ns: i64,
    width: u32,
    height: u32,
    crop: (u32, u32, u32, u32),
    format: u32,
    /// Signals when the GPU finished reading the buffer (the last draw):
    /// the decoder may only write it again after that.
    release_fence: Mutex<Option<OwnedFd>>,
}

// SAFETY: AImage_delete may run on any thread (the reader is locked
// internally); the buffer pointer is only read.
unsafe impl Send for HardwareBufferImage {}
unsafe impl Sync for HardwareBufferImage {}

impl std::fmt::Debug for HardwareBufferImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardwareBufferImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("crop", &self.crop)
            .field("format", &format_args!("{:#x}", self.format))
            .field("timestamp_ns", &self.timestamp_ns)
            .finish()
    }
}

impl HardwareBufferImage {
    /// The `AHardwareBuffer*` (not acquired: valid while `self` lives).
    pub fn hardware_buffer(&self) -> *mut c_void {
        self.buffer
    }

    /// The buffer's size in pixels (`AHardwareBuffer_describe`: the coded
    /// picture, padding included, e.g. 1920x1088). The same as the frame's
    /// `DmaBufExport::width` x `height`.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The visible rectangle `(left, top, right, bottom)` within
    /// [`Self::size`], never empty: `right - left` x `bottom - top` is the
    /// frame's `display_width` x `display_height`.
    pub fn crop(&self) -> (u32, u32, u32, u32) {
        self.crop
    }

    /// Left edge of the visible rectangle ([`Self::crop`]) in pixels.
    pub fn crop_left(&self) -> u32 {
        self.crop.0
    }

    /// Top edge of the visible rectangle ([`Self::crop`]) in pixels.
    pub fn crop_top(&self) -> u32 {
        self.crop.1
    }

    /// `AHardwareBuffer_Desc::format` (0 when unknown): a public
    /// `AHARDWAREBUFFER_FORMAT_*` or a vendor format.
    pub fn format(&self) -> u32 {
        self.format
    }

    /// The codec's timestamp: the picture's presentation time in ns.
    pub fn timestamp_ns(&self) -> i64 {
        self.timestamp_ns
    }

    /// A native fence (`eglDupNativeFenceFDANDROID` after the draw that
    /// sampled this buffer): the buffer goes back to the decoder only once
    /// it signals. Android has no implicit sync on these buffers, so every
    /// draw sets one; a newer fence replaces the older (same GL context,
    /// in-order GPU work).
    pub fn set_release_fence(&self, fence: OwnedFd) {
        *self.release_fence.lock().unwrap_or_else(|p| p.into_inner()) = Some(fence);
    }
}

impl Drop for HardwareBufferImage {
    fn drop(&mut self) {
        let fence = self
            .release_fence
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        // SAFETY: acquired from the reader this holds alive; deleted once.
        // AImage_deleteAsync takes ownership of the fence fd.
        unsafe {
            match fence {
                Some(fd) => (self.reader.api.image_delete_async)(self.image, fd.into_raw_fd()),
                None => (self.reader.api.image_delete)(self.image),
            }
        }
        // The reader may hand out another image now.
        self.reader.alive.fetch_sub(1, Ordering::AcqRel);
    }
}
