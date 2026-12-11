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
//! image hands its buffer back to the decoder.
//!
//! The renderer reports whether it can import these buffers
//! ([`set_gpu_import_supported`], [`note_gpu_import_failed`]); the
//! MediaCodec decoder only renders into a reader while that holds and
//! decodes to system memory otherwise.

use std::ffi::c_void;
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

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
pub const AHB_FORMAT_YCBCR_P010: u32 = 0x36;
/// `AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420`.
pub const AHB_FORMAT_Y8CB8CR8_420: u32 = 0x23;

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

struct Api {
    reader_new: ReaderNewFn,
    reader_get_window: ReaderGetWindowFn,
    reader_acquire_next: ReaderAcquireFn,
    reader_delete: ReaderDeleteFn,
    image_delete: ImageDeleteFn,
    image_delete_async: ImageDeleteAsyncFn,
    image_get_hardware_buffer: ImageGetBufferFn,
    image_get_timestamp: ImageGetI64Fn,
    image_get_width: ImageGetI32Fn,
    image_get_height: ImageGetI32Fn,
    image_get_crop_rect: ImageGetCropFn,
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
                lib.get::<BufferDescribeFn>(b"AHardwareBuffer_describe\0").ok().map(|s| *s)
            });
            Ok(Self {
                reader_new: sym!("AImageReader_newWithUsage"),
                reader_get_window: sym!("AImageReader_getWindow"),
                reader_acquire_next: sym!("AImageReader_acquireNextImage"),
                reader_delete: sym!("AImageReader_delete"),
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
        let _ = GPU_IMPORT.compare_exchange(IMPORT_UNKNOWN, IMPORT_SUPPORTED, Ordering::AcqRel, Ordering::Acquire);
    } else {
        GPU_IMPORT.store(IMPORT_UNSUPPORTED, Ordering::Release);
    }
}

/// A draw could not import a [`HardwareBufferImage`]: decoders switch back
/// to system-memory output (once, for the rest of the process).
pub fn note_gpu_import_failed() {
    if GPU_IMPORT.swap(IMPORT_UNSUPPORTED, Ordering::AcqRel) != IMPORT_UNSUPPORTED {
        log::warn!("android_image: the renderer cannot import hardware buffers; decoding to system memory");
    }
}

/// Whether decoders should render into an [`ImageReader`].
pub fn gpu_import_allowed() -> bool {
    GPU_IMPORT.load(Ordering::Acquire) != IMPORT_UNSUPPORTED
}

// ------------------------------------------------------------------ reader

/// An `AImageReader`, deleted once the decoder and every image let go.
struct ReaderInner {
    api: &'static Api,
    ptr: *mut c_void,
}

// SAFETY: AImageReader is internally locked; acquire happens on the decode
// thread, image deletion on whichever thread drops the image.
unsafe impl Send for ReaderInner {}
unsafe impl Sync for ReaderInner {}

impl Drop for ReaderInner {
    fn drop(&mut self) {
        // SAFETY: created by AImageReader_newWithUsage, deleted once, after
        // every image (each holds an Arc) was deleted.
        unsafe { (self.api.reader_delete)(self.ptr) };
    }
}

/// The decoder's side of an `AImageReader`: its Surface (`ANativeWindow`)
/// for `AMediaCodec_configure`, and the pictures rendered into it.
pub(crate) struct ImageReader {
    inner: Arc<ReaderInner>,
    window: *mut c_void,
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
            (api.reader_new)(w, h, AIMAGE_FORMAT_PRIVATE, USAGE_GPU_SAMPLED_IMAGE, max_images, &mut ptr)
        };
        if status != AMEDIA_OK || ptr.is_null() {
            return Err(format!("AImageReader_newWithUsage: status {status}"));
        }
        let inner = Arc::new(ReaderInner { api, ptr });
        let mut window = std::ptr::null_mut();
        // SAFETY: live reader; the window stays owned by it.
        let status = unsafe { (api.reader_get_window)(ptr, &mut window) };
        if status != AMEDIA_OK || window.is_null() {
            return Err(format!("AImageReader_getWindow: status {status}"));
        }
        Ok(Self { inner, window })
    }

    /// The `ANativeWindow*` to configure the codec with (owned by the reader).
    pub(crate) fn window(&self) -> *mut c_void {
        self.window
    }

    /// The next rendered picture, `Ok(None)` when none is waiting (or the
    /// display side holds every image the reader allows).
    pub(crate) fn acquire(&self) -> Result<Option<HardwareBufferImage>, String> {
        let api = self.inner.api;
        let mut image = std::ptr::null_mut();
        // SAFETY: live reader, valid out pointer. The blocking variant
        // waits for the codec's fence, so the picture is complete.
        let status = unsafe { (api.reader_acquire_next)(self.inner.ptr, &mut image) };
        match status {
            AMEDIA_OK if !image.is_null() => {}
            NO_BUFFER_AVAILABLE | MAX_IMAGES_ACQUIRED => return Ok(None),
            AMEDIA_OK => return Err("AImageReader_acquireNextImage gave no image".into()),
            other => return Err(format!("AImageReader_acquireNextImage: status {other}")),
        }
        // From here the image is deleted on every path.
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
        // SAFETY: live image; the buffer stays valid while the image lives.
        unsafe {
            let status = (api.image_get_hardware_buffer)(image, &mut buffer);
            if status != AMEDIA_OK || buffer.is_null() {
                return Err(format!("AImage_getHardwareBuffer: status {status}"));
            }
            (api.image_get_timestamp)(image, &mut ts);
            (api.image_get_width)(image, &mut w);
            (api.image_get_height)(image, &mut h);
            if (api.image_get_crop_rect)(image, &mut crop) != AMEDIA_OK {
                crop = AImageCropRect { left: 0, top: 0, right: w, bottom: h };
            }
        }
        out.buffer = buffer;
        out.timestamp_ns = ts;
        out.width = w.max(0) as u32;
        out.height = h.max(0) as u32;
        let clamp = |v: i32, max: u32| v.clamp(0, max as i32) as u32;
        out.crop = (
            clamp(crop.left, out.width),
            clamp(crop.top, out.height),
            clamp(crop.right, out.width),
            clamp(crop.bottom, out.height),
        );
        if let Some(describe) = api.buffer_describe {
            let mut desc = AHardwareBufferDesc::default();
            // SAFETY: live buffer, valid out pointer.
            unsafe { describe(buffer, &mut desc) };
            out.format = desc.format;
            if out.width == 0 || out.height == 0 {
                out.width = desc.width;
                out.height = desc.height;
            }
        }
        Ok(Some(out))
    }

    /// Deletes every picture waiting in the reader (after a codec flush:
    /// they belong to the old position).
    pub(crate) fn discard_waiting(&self) -> usize {
        let mut n = 0;
        while let Ok(Some(image)) = self.acquire() {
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

    /// The buffer's size in pixels (the coded picture, padding included).
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The visible rectangle `(left, top, right, bottom)` within [`Self::size`].
    pub fn crop(&self) -> (u32, u32, u32, u32) {
        self.crop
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
        let fence = self.release_fence.get_mut().unwrap_or_else(|p| p.into_inner()).take();
        // SAFETY: acquired from the reader this holds alive; deleted once.
        // AImage_deleteAsync takes ownership of the fence fd.
        unsafe {
            match fence {
                Some(fd) => (self.reader.api.image_delete_async)(self.image, fd.into_raw_fd()),
                None => (self.reader.api.image_delete)(self.image),
            }
        }
    }
}
