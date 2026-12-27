//! Decoded pictures as retained `CVPixelBuffer`s (macOS).
//!
//! VideoToolbox decodes into IOSurface-backed pixel buffers. A
//! [`PixelBufferImage`] keeps one alive and hands it on as it is: the engine
//! carries it in [`crate::DmaBufExport::pixel_buffer`], and the host gives it
//! to a system video layer (`render/video_layer_macos.rs`) without locking
//! its base address or copying a byte. Where the layer cannot take a picture
//! [`copy_to_cpu`] makes the [`VideoFrame`] the GPU renderer draws, which is
//! the copy the decoder used to make for every picture. The other way round,
//! [`PixelBufferPool::upload`] puts a CPU picture (a software decoder's) into
//! a pixel buffer so it can reach the layer too, which is how HDR from a
//! software decoder leaves as HDR.
//!
//! Every image holds a lease in the process's
//! [`BufferLedger`](super::video_output_macos::BufferLedger), so the number
//! of retained buffers can be watched (`Veylo playback buffers` profile
//! line).

use std::ffi::c_void;
use std::ptr;

use super::video_output_macos::{
    content_light_level_payload, mastering_display_payload, BufferLease, BufferLedger, ColorTags,
    MatrixTag, PrimariesTag, TransferTag,
};
use super::videotoolbox::ffi::{
    kCFBooleanTrue, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, CFRelease, CFRetain, CFStringRef, CFTypeRef,
    CVImageBufferRef, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth, CVPixelBufferIsPlanar,
    CVPixelBufferLockBaseAddress, CVPixelBufferUnlockBaseAddress, PIXEL_BUFFER_LOCK_READ_ONLY,
};
use super::videotoolbox::imp::{cf_data, cf_dictionary, cf_i32, cf_set};
use super::videotoolbox::{
    describe_pixel_format, fourcc_name, output_pixel_format, pack_rows, plane_geometry,
};
use crate::{
    ColorRange, HdrMetadata, PixelFormat, PlayerError, Result, TransferFunction, VideoFrame,
    ZeroCopyFrame,
};

/// `kCVAttachmentMode_ShouldPropagate`.
const ATTACHMENT_SHOULD_PROPAGATE: u32 = 1;
/// The largest picture side a pixel buffer is made for.
const MAX_SIDE: u32 = 16_384;

#[allow(non_upper_case_globals, non_snake_case)]
mod ffi {
    use std::ffi::c_void;

    use super::super::videotoolbox::ffi::{
        CFAllocatorRef, CFDictionaryRef, CFStringRef, CFTypeRef, CVImageBufferRef,
    };

    pub type CVPixelBufferPoolRef = *mut c_void;

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        pub static kCVPixelBufferWidthKey: CFStringRef;
        pub static kCVPixelBufferHeightKey: CFStringRef;

        pub static kCVImageBufferColorPrimariesKey: CFStringRef;
        pub static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
        pub static kCVImageBufferColorPrimaries_ITU_R_2020: CFStringRef;
        pub static kCVImageBufferTransferFunctionKey: CFStringRef;
        pub static kCVImageBufferTransferFunction_sRGB: CFStringRef;
        pub static kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ: CFStringRef;
        pub static kCVImageBufferTransferFunction_ITU_R_2100_HLG: CFStringRef;
        pub static kCVImageBufferYCbCrMatrixKey: CFStringRef;
        pub static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
        pub static kCVImageBufferYCbCrMatrix_ITU_R_601_4: CFStringRef;
        pub static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFStringRef;
        pub static kCVImageBufferMasteringDisplayColorVolumeKey: CFStringRef;
        pub static kCVImageBufferContentLightLevelInfoKey: CFStringRef;
        pub static kCVImageBufferAmbientViewingEnvironmentKey: CFStringRef;

        pub fn CVBufferSetAttachment(
            buffer: CVImageBufferRef,
            key: CFStringRef,
            value: CFTypeRef,
            attachment_mode: u32,
        );
        pub fn CVBufferRemoveAttachment(buffer: CVImageBufferRef, key: CFStringRef);
        pub fn CVPixelBufferGetIOSurface(pixel_buffer: CVImageBufferRef) -> *mut c_void;
        pub fn CVPixelBufferPoolCreate(
            allocator: CFAllocatorRef,
            pool_attributes: CFDictionaryRef,
            pixel_buffer_attributes: CFDictionaryRef,
            pool_out: *mut CVPixelBufferPoolRef,
        ) -> i32;
        pub fn CVPixelBufferPoolCreatePixelBuffer(
            allocator: CFAllocatorRef,
            pixel_buffer_pool: CVPixelBufferPoolRef,
            pixel_buffer_out: *mut CVImageBufferRef,
        ) -> i32;
    }
}

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::HwDec(msg.into())
}

/// A retained `CVPixelBuffer`: a decoded picture still in its IOSurface.
/// Cloning retains the same buffer once more; the last drop releases it
/// (back to VideoToolbox's pool).
#[derive(Debug)]
pub struct PixelBufferImage {
    raw: CVImageBufferRef,
    _lease: BufferLease,
}

// SAFETY: CVPixelBuffers are reference counted thread-safely; an image is
// read (plane queries, a read-only base address lock) or handed to the
// system as a whole, and tagged only through `&mut self`.
unsafe impl Send for PixelBufferImage {}

impl Clone for PixelBufferImage {
    fn clone(&self) -> Self {
        // SAFETY: `raw` is valid for as long as `self` is.
        unsafe { Self::retain(self.raw) }
    }
}

impl Drop for PixelBufferImage {
    fn drop(&mut self) {
        // SAFETY: this image owns one reference.
        unsafe { CFRelease(self.raw as CFTypeRef) };
    }
}

/// Unlocks a pixel buffer's base address on drop.
struct BaseAddressLock(CVImageBufferRef, u64);

impl Drop for BaseAddressLock {
    fn drop(&mut self) {
        // SAFETY: locked with the same flags by whoever made this guard.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, self.1) };
    }
}

/// A decoded picture's pixels, tightly packed.
pub(crate) struct CopiedPicture {
    pub format: PixelFormat,
    pub range: ColorRange,
    pub width: u32,
    pub height: u32,
    pub y_plane: Vec<u8>,
    pub uv_plane: Vec<u8>,
}

impl PixelBufferImage {
    /// # Safety
    /// `raw` must be a valid `CVPixelBuffer`.
    pub(crate) unsafe fn retain(raw: CVImageBufferRef) -> Self {
        CFRetain(raw as CFTypeRef);
        Self::adopt(raw)
    }

    /// # Safety
    /// `raw` must be a valid `CVPixelBuffer` whose one reference the caller
    /// gives away.
    unsafe fn adopt(raw: CVImageBufferRef) -> Self {
        Self {
            raw,
            _lease: BufferLedger::shared().lease(),
        }
    }

    /// The `CVPixelBufferRef`, valid while this image lives.
    pub fn as_ptr(&self) -> *mut c_void {
        self.raw
    }

    /// Visible width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        // SAFETY: plain queries on a retained buffer.
        let (w, h) = unsafe {
            (
                CVPixelBufferGetWidth(self.raw),
                CVPixelBufferGetHeight(self.raw),
            )
        };
        (
            u32::try_from(w).unwrap_or(u32::MAX),
            u32::try_from(h).unwrap_or(u32::MAX),
        )
    }

    /// The buffer's four-character pixel format.
    pub fn pixel_format(&self) -> u32 {
        // SAFETY: plain query on a retained buffer.
        unsafe { CVPixelBufferGetPixelFormatType(self.raw) }
    }

    /// The frame layout and range the pixel format holds (`None` for one
    /// the player does not ask for).
    pub fn layout(&self) -> Option<(PixelFormat, ColorRange)> {
        describe_pixel_format(self.pixel_format())
    }

    /// Whether the pixels live in an IOSurface (what the window server
    /// shows without a copy).
    pub fn has_iosurface(&self) -> bool {
        !self.iosurface().is_null()
    }

    /// The `IOSurfaceRef` of the pixels, valid while this image lives; null
    /// when they are in memory of another kind.
    pub fn iosurface(&self) -> *mut c_void {
        // SAFETY: plain query on a retained buffer.
        unsafe { ffi::CVPixelBufferGetIOSurface(self.raw) }
    }

    /// Copy the visible pixels out.
    pub(crate) fn copy_out(&self) -> Result<CopiedPicture> {
        let pb = self.raw;
        // SAFETY: `pb` is retained by `self`; the plane addresses are read
        // between lock and unlock, and every slice stays within
        // `stride * plane_rows` bytes of its plane.
        unsafe {
            let code = CVPixelBufferGetPixelFormatType(pb);
            let (format, range) = describe_pixel_format(code).ok_or_else(|| {
                err(format!(
                    "VideoToolbox returned an unexpected pixel format '{}'",
                    fourcc_name(code)
                ))
            })?;
            if CVPixelBufferIsPlanar(pb) == 0 || CVPixelBufferGetPlaneCount(pb) < 2 {
                return Err(err("VideoToolbox returned a non-planar picture"));
            }
            if CVPixelBufferLockBaseAddress(pb, PIXEL_BUFFER_LOCK_READ_ONLY) != 0 {
                return Err(err("could not lock a decoded picture"));
            }
            let _unlock = BaseAddressLock(pb, PIXEL_BUFFER_LOCK_READ_ONLY);
            let width = CVPixelBufferGetWidth(pb);
            let height = CVPixelBufferGetHeight(pb);
            let bps = if format == PixelFormat::P010 { 2 } else { 1 };
            let (y_row, uv_row, uv_rows) = plane_geometry(width, height, bps);
            let plane = |index: usize, row: usize, rows: usize| -> Result<Vec<u8>> {
                let base = CVPixelBufferGetBaseAddressOfPlane(pb, index) as *const u8;
                let stride = CVPixelBufferGetBytesPerRowOfPlane(pb, index);
                // A plane shorter than the picture needs would leave the
                // reported height unbacked: refuse it rather than pad.
                if CVPixelBufferGetHeightOfPlane(pb, index) < rows {
                    return Err(err("a decoded picture plane is shorter than the picture"));
                }
                if base.is_null() || rows == 0 || row > stride {
                    return Err(err("a decoded picture plane is not readable"));
                }
                let src = std::slice::from_raw_parts(base, stride * (rows - 1) + row);
                pack_rows(src, stride, row, rows)
                    .ok_or_else(|| err("a decoded picture plane is too small"))
            };
            Ok(CopiedPicture {
                format,
                range,
                width: width as u32,
                height: height as u32,
                y_plane: plane(0, y_row, height)?,
                uv_plane: plane(1, uv_row, uv_rows)?,
            })
        }
    }

    /// Say what the samples mean, so the system converts them for the
    /// screen: primaries, transfer function and matrix, for a PQ picture the
    /// mastering display and content light level the stream carries, and for
    /// an HDR one the light of the room it was made for (removed otherwise: a
    /// recycled buffer must not keep another picture's). The attachments
    /// travel with the buffer.
    pub fn tag(&mut self, tags: ColorTags, transfer: TransferFunction, hdr: &HdrMetadata) {
        // SAFETY: CoreVideo's constant strings; `raw` is retained, and
        // `&mut self` keeps other users of this image away meanwhile.
        unsafe {
            let primaries = match tags.primaries {
                PrimariesTag::Bt709 => ffi::kCVImageBufferColorPrimaries_ITU_R_709_2,
                PrimariesTag::Bt2020 => ffi::kCVImageBufferColorPrimaries_ITU_R_2020,
            };
            let function = match tags.transfer {
                TransferTag::Srgb => ffi::kCVImageBufferTransferFunction_sRGB,
                TransferTag::Pq => ffi::kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ,
                TransferTag::Hlg => ffi::kCVImageBufferTransferFunction_ITU_R_2100_HLG,
            };
            let matrix = match tags.matrix {
                MatrixTag::Bt709 => ffi::kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                MatrixTag::Bt601 => ffi::kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                MatrixTag::Bt2020 => ffi::kCVImageBufferYCbCrMatrix_ITU_R_2020,
            };
            self.attach(ffi::kCVImageBufferColorPrimariesKey, primaries);
            self.attach(ffi::kCVImageBufferTransferFunctionKey, function);
            self.attach(ffi::kCVImageBufferYCbCrMatrixKey, matrix);
            let pq = transfer == TransferFunction::Pq;
            self.attach_bytes(
                ffi::kCVImageBufferMasteringDisplayColorVolumeKey,
                mastering_display_payload(hdr)
                    .filter(|_| pq)
                    .as_ref()
                    .map(|p| &p[..]),
            );
            self.attach_bytes(
                ffi::kCVImageBufferContentLightLevelInfoKey,
                content_light_level_payload(hdr)
                    .filter(|_| pq)
                    .as_ref()
                    .map(|p| &p[..]),
            );
            let ambient = hdr
                .ambient_viewing
                .filter(|_| transfer != TransferFunction::Sdr);
            self.attach_bytes(
                ffi::kCVImageBufferAmbientViewingEnvironmentKey,
                ambient.as_ref().map(|p| &p[..]),
            );
        }
    }

    /// # Safety
    /// `key` and `value` must be valid CoreFoundation objects.
    unsafe fn attach(&mut self, key: CFStringRef, value: CFTypeRef) {
        ffi::CVBufferSetAttachment(self.raw, key, value, ATTACHMENT_SHOULD_PROPAGATE);
    }

    /// # Safety
    /// `key` must be a valid CoreFoundation string.
    unsafe fn attach_bytes(&mut self, key: CFStringRef, bytes: Option<&[u8]>) {
        match bytes.map(cf_data) {
            Some(Ok(data)) => self.attach(key, data.0),
            // No metadata (or no memory for it): none is attached.
            Some(Err(_)) | None => ffi::CVBufferRemoveAttachment(self.raw, key),
        }
    }
}

/// The [`VideoFrame`] of a zero-copy picture: its pixels copied out of the
/// pixel buffer, its timing and colour as the decoder reported them. For
/// pictures the system video layer cannot take.
pub fn copy_to_cpu(frame: &ZeroCopyFrame) -> Result<VideoFrame> {
    let image = frame
        .dmabuf
        .pixel_buffer
        .as_ref()
        .ok_or_else(|| err("the picture has no pixel buffer"))?;
    let CopiedPicture {
        format,
        range,
        width,
        height,
        y_plane,
        uv_plane,
    } = image.copy_out()?;
    let bps = if format == PixelFormat::P010 { 2 } else { 1 };
    let (y_row, uv_row, _) = plane_geometry(width as usize, height as usize, bps);
    Ok(VideoFrame {
        width,
        height,
        pts_secs: frame.pts_secs,
        format,
        color_space: frame.color_space,
        transfer: frame.transfer,
        // The buffer's pixel format says which range its samples use.
        color_range: range,
        hdr_metadata: frame.hdr_metadata,
        sar: frame.sar,
        rotation_deg: frame.rotation_deg,
        y_plane,
        y_stride: y_row as u32,
        uv_plane,
        uv_stride: uv_row as u32,
        chroma_location: frame.chroma_location,
        dovi: frame.dovi.clone(),
    })
}

/// Pixel buffers for CPU pictures: IOSurface-backed, recycled by CoreVideo,
/// remade when the picture's size or format changes.
#[derive(Debug)]
pub struct PixelBufferPool {
    raw: ffi::CVPixelBufferPoolRef,
    shape: (u32, u32, u32),
}

// SAFETY: a CVPixelBufferPool may be used from any thread, one at a time
// (`&mut self`).
unsafe impl Send for PixelBufferPool {}

impl Default for PixelBufferPool {
    fn default() -> Self {
        Self {
            raw: ptr::null_mut(),
            shape: (0, 0, 0),
        }
    }
}

impl Drop for PixelBufferPool {
    fn drop(&mut self) {
        self.release();
    }
}

impl PixelBufferPool {
    fn release(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: the pool owns one reference; buffers taken from it
            // keep it alive themselves.
            unsafe { CFRelease(self.raw as CFTypeRef) };
            self.raw = ptr::null_mut();
        }
    }

    fn ensure(&mut self, width: u32, height: u32, pixel_format: u32) -> Result<()> {
        let shape = (width, height, pixel_format);
        if !self.raw.is_null() && self.shape == shape {
            return Ok(());
        }
        self.release();
        let attributes = cf_dictionary()?;
        let format = cf_i32(pixel_format as i32)?;
        let (w, h) = (cf_i32(width as i32)?, cf_i32(height as i32)?);
        let iosurface = cf_dictionary()?;
        // SAFETY: CoreVideo / CoreFoundation constants; the dictionary
        // retains its values.
        unsafe {
            cf_set(&attributes, kCVPixelBufferPixelFormatTypeKey, format.0);
            cf_set(&attributes, ffi::kCVPixelBufferWidthKey, w.0);
            cf_set(&attributes, ffi::kCVPixelBufferHeightKey, h.0);
            cf_set(
                &attributes,
                kCVPixelBufferIOSurfacePropertiesKey,
                iosurface.0,
            );
            cf_set(
                &attributes,
                kCVPixelBufferMetalCompatibilityKey,
                kCFBooleanTrue,
            );
        }
        let mut raw: ffi::CVPixelBufferPoolRef = ptr::null_mut();
        // SAFETY: valid attributes; the pool copies what it needs.
        let status = unsafe {
            ffi::CVPixelBufferPoolCreate(ptr::null(), ptr::null(), attributes.0, &mut raw)
        };
        if status != 0 || raw.is_null() {
            return Err(err(format!(
                "could not create a pixel buffer pool (CVReturn {status})"
            )));
        }
        self.raw = raw;
        self.shape = shape;
        Ok(())
    }

    /// A pixel buffer holding `frame`'s pixels (one copy, as a texture
    /// upload would make). NV12 and P010 only.
    pub fn upload(&mut self, frame: &VideoFrame) -> Result<PixelBufferImage> {
        let ten_bit = match frame.format {
            PixelFormat::Nv12 => false,
            PixelFormat::P010 => true,
            PixelFormat::Rgba8 => return Err(err("RGBA pictures have no pixel buffer form")),
        };
        let (width, height) = (frame.width, frame.height);
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(err("the picture's size has no pixel buffer form"));
        }
        let bps = if ten_bit { 2 } else { 1 };
        let (y_row, uv_row, uv_rows) = plane_geometry(width as usize, height as usize, bps);
        // Each source plane must hold its rows before anything is made.
        let planes = [
            (
                &frame.y_plane,
                frame.y_stride as usize,
                y_row,
                height as usize,
            ),
            (&frame.uv_plane, frame.uv_stride as usize, uv_row, uv_rows),
        ];
        for (data, stride, row, rows) in planes {
            let need = stride
                .checked_mul(rows - 1)
                .and_then(|n| n.checked_add(row));
            if row > stride || need.is_none_or(|n| data.len() < n) {
                return Err(err("a picture plane is too small"));
            }
        }
        let full = frame.color_range == ColorRange::Full;
        self.ensure(width, height, output_pixel_format(ten_bit, full))?;
        let mut raw: CVImageBufferRef = ptr::null_mut();
        // SAFETY: a valid pool.
        let status =
            unsafe { ffi::CVPixelBufferPoolCreatePixelBuffer(ptr::null(), self.raw, &mut raw) };
        if status != 0 || raw.is_null() {
            return Err(err(format!(
                "could not take a pixel buffer from the pool (CVReturn {status})"
            )));
        }
        // SAFETY: the pool handed over one reference.
        let image = unsafe { PixelBufferImage::adopt(raw) };
        // SAFETY: the buffer is locked for writing while its planes are
        // filled, and every write stays within `stride * rows` of a plane
        // (`row <= dst_stride`, `rows <= plane rows`).
        unsafe {
            if CVPixelBufferIsPlanar(raw) == 0 || CVPixelBufferGetPlaneCount(raw) < 2 {
                return Err(err("the pool returned a non-planar pixel buffer"));
            }
            if CVPixelBufferLockBaseAddress(raw, 0) != 0 {
                return Err(err("could not lock a pixel buffer"));
            }
            let _unlock = BaseAddressLock(raw, 0);
            for (index, (data, stride, row, rows)) in planes.into_iter().enumerate() {
                let base = CVPixelBufferGetBaseAddressOfPlane(raw, index) as *mut u8;
                let dst_stride = CVPixelBufferGetBytesPerRowOfPlane(raw, index);
                if base.is_null()
                    || row > dst_stride
                    || rows > CVPixelBufferGetHeightOfPlane(raw, index)
                {
                    return Err(err("a pixel buffer plane is not writable"));
                }
                for (y, src) in data.chunks(stride).take(rows).enumerate() {
                    ptr::copy_nonoverlapping(src.as_ptr(), base.add(y * dst_stride), row);
                }
            }
        }
        Ok(image)
    }
}
