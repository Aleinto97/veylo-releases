//! VP9 software decoding through libvpx (`libvpx.so.12`, falling back to
//! older sonames with the same decoder ABI), loaded at run time. Layouts
//! follow `vpx/vpx_codec.h`, `vpx_decoder.h` and `vpx_image.h` with
//! `VPX_DECODER_ABI_VERSION` 12.
//!
//! VP9 has no reordering: each `vpx_codec_decode` call (one superframe)
//! shows at most one frame, so a per-packet sequence number rides along
//! as the `user_priv` pointer and comes back on the image, where
//! [`PtsTags`] maps it to the packet PTS. The PTS itself is not passed:
//! a pointer is 32 bits on armv7 and microseconds wrap there after
//! ~35.8 minutes.

use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr};
use std::sync::OnceLock;

use libloading::Library;

use super::{
    below_seek_floor, decode_error, decoder_threads_for_track, library_error, load_library,
    make_frame, pack, planar_from_raw, pts_to_us, resolve_color, symbol, us_to_pts, Chroma,
};
use crate::bitstream::{self, ColorSignal};
use crate::{ColorSpace, Packet, PlayerError, Result, VideoDecoder, VideoFrame, VideoTrackInfo};

/// `VPX_DECODER_ABI_VERSION` = 3 + (4 + `VPX_IMAGE_ABI_VERSION` 5).
const VPX_DECODER_ABI_VERSION: c_int = 12;
const VPX_CODEC_OK: c_int = 0;
/// `VP9D_SET_ROW_MT` (`VP8_DECODER_CTRL_ID_START` 256 + 12).
const VP9D_SET_ROW_MT: c_int = 268;
const VPX_IMG_FMT_PLANAR: c_int = 0x100;
const VPX_IMG_FMT_HIGHBITDEPTH: c_int = 0x800;

#[repr(C)]
struct VpxCodecCtx {
    name: *const c_char,
    iface: *const c_void,
    err: c_int,
    err_detail: *const c_char,
    init_flags: c_long,
    config: *const c_void,
    priv_: *mut c_void,
}

#[repr(C)]
struct VpxDecCfg {
    threads: c_uint,
    w: c_uint,
    h: c_uint,
}

#[repr(C)]
struct VpxImage {
    fmt: c_int,
    cs: c_int,
    range: c_int,
    w: c_uint,
    h: c_uint,
    bit_depth: c_uint,
    d_w: c_uint,
    d_h: c_uint,
    r_w: c_uint,
    r_h: c_uint,
    x_chroma_shift: c_uint,
    y_chroma_shift: c_uint,
    planes: [*mut u8; 4],
    stride: [c_int; 4],
    bps: c_int,
    user_priv: *mut c_void,
    img_data: *mut u8,
    img_data_owner: c_int,
    self_allocd: c_int,
    fb_priv: *mut c_void,
}

struct Api {
    _lib: Library,
    vp9_dx: unsafe extern "C" fn() -> *const c_void,
    dec_init_ver: unsafe extern "C" fn(
        *mut VpxCodecCtx,
        *const c_void,
        *const VpxDecCfg,
        c_long,
        c_int,
    ) -> c_int,
    decode: unsafe extern "C" fn(*mut VpxCodecCtx, *const u8, c_uint, *mut c_void, c_long) -> c_int,
    get_frame: unsafe extern "C" fn(*mut VpxCodecCtx, *mut *const c_void) -> *mut VpxImage,
    destroy: unsafe extern "C" fn(*mut VpxCodecCtx) -> c_int,
    control: unsafe extern "C" fn(*mut VpxCodecCtx, c_int, ...) -> c_int,
    error: unsafe extern "C" fn(*const VpxCodecCtx) -> *const c_char,
    error_detail: unsafe extern "C" fn(*const VpxCodecCtx) -> *const c_char,
}

/// Library file names to try, best first.
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &["libvpx.so.12", "libvpx.so.9", "libvpx.so.8", "libvpx.so"];
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &[
    "libvpx.9.dylib",
    "libvpx.11.dylib",
    "libvpx.8.dylib",
    "libvpx.dylib",
];
#[cfg(windows)]
const LIBRARIES: &[&str] = &["vpx.dll", "libvpx-1.dll"];

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let lib = load_library(LIBRARIES)?;
        // SAFETY: the types match the prototypes in vpx_codec.h,
        // vpx_decoder.h and vp8dx.h.
        unsafe {
            Ok(Self {
                vp9_dx: symbol(&lib, "vpx_codec_vp9_dx")?,
                dec_init_ver: symbol(&lib, "vpx_codec_dec_init_ver")?,
                decode: symbol(&lib, "vpx_codec_decode")?,
                get_frame: symbol(&lib, "vpx_codec_get_frame")?,
                destroy: symbol(&lib, "vpx_codec_destroy")?,
                control: symbol(&lib, "vpx_codec_control_")?,
                error: symbol(&lib, "vpx_codec_error")?,
                error_detail: symbol(&lib, "vpx_codec_error_detail")?,
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| library_error("libvpx", e))
}

/// True when libvpx loads with a VP9 decoder.
pub(super) fn available() -> bool {
    api().is_ok()
}

/// VP9 decoder on libvpx.
pub struct VpxDecoder {
    api: &'static Api,
    /// Boxed: libvpx keeps pointers into the context.
    ctx: Box<VpxCodecCtx>,
    open: bool,
    track: VideoTrackInfo,
    seek_floor: Option<f64>,
    tags: PtsTags,
}

/// Maps the small sequence numbers passed through libvpx's pointer-sized
/// `user_priv` back to 64-bit PTS values.
#[derive(Default)]
struct PtsTags {
    next: usize,
    pending: std::collections::VecDeque<(usize, i64)>,
}

impl PtsTags {
    /// More than libvpx ever holds back (frame-parallel mode keeps a few).
    const CAPACITY: usize = 64;

    /// A non-zero tag for `pts_us` (0 marks the end-of-stream call).
    fn tag(&mut self, pts_us: i64) -> usize {
        self.next = self.next.wrapping_add(1).max(1);
        if self.pending.len() == Self::CAPACITY {
            self.pending.pop_front();
        }
        self.pending.push_back((self.next, pts_us));
        self.next
    }

    /// The PTS of `tag`, forgetting it and every older entry.
    fn take(&mut self, tag: usize) -> Option<i64> {
        let at = self.pending.iter().position(|&(t, _)| t == tag)?;
        let pts = self.pending[at].1;
        self.pending.drain(..=at);
        Some(pts)
    }

    fn clear(&mut self) {
        self.pending.clear();
    }
}

// SAFETY: the context is only used through `&mut self`.
unsafe impl Send for VpxDecoder {}

impl VpxDecoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let api = api()?;
        let mut dec = Self {
            api,
            // SAFETY: an all-zero context is what vpx_codec_dec_init expects.
            ctx: Box::new(unsafe { std::mem::zeroed() }),
            open: false,
            track: track.clone(),
            seek_floor: None,
            tags: PtsTags::default(),
        };
        dec.init()?;
        Ok(dec)
    }

    fn init(&mut self) -> Result<()> {
        let cfg = VpxDecCfg {
            // The same resolution / frame-rate aware cap as the other
            // backends: tile and row threads past it only cost wakeups.
            threads: decoder_threads_for_track(self.track.width, self.track.height, self.track.fps)
                as c_uint,
            w: 0,
            h: 0,
        };
        // SAFETY: zeroed context, valid interface and config.
        let err = unsafe {
            *self.ctx = std::mem::zeroed();
            (self.api.dec_init_ver)(
                &mut *self.ctx,
                (self.api.vp9_dx)(),
                &cfg,
                0,
                VPX_DECODER_ABI_VERSION,
            )
        };
        if err != VPX_CODEC_OK {
            return Err(PlayerError::UnsupportedCodec(format!(
                "libvpx VP9 decoder init failed: {}",
                self.error_text()
            )));
        }
        self.open = true;
        // Row-based multithreading; harmless when it is unavailable.
        // SAFETY: VP9D_SET_ROW_MT takes an int.
        let _ = unsafe { (self.api.control)(&mut *self.ctx, VP9D_SET_ROW_MT, 1 as c_int) };
        Ok(())
    }

    fn close(&mut self) {
        if self.open {
            // SAFETY: initialised context, destroyed once.
            unsafe { (self.api.destroy)(&mut *self.ctx) };
            self.open = false;
        }
    }

    fn error_text(&self) -> String {
        // SAFETY: both return static or context-owned strings (or null).
        unsafe {
            let msg = (self.api.error)(&*self.ctx);
            let detail = (self.api.error_detail)(&*self.ctx);
            let mut s = if msg.is_null() {
                "unknown error".to_owned()
            } else {
                CStr::from_ptr(msg).to_string_lossy().into_owned()
            };
            if !detail.is_null() {
                s.push_str(": ");
                s.push_str(&CStr::from_ptr(detail).to_string_lossy());
            }
            s
        }
    }

    fn collect(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        let mut iter: *const c_void = std::ptr::null();
        loop {
            // SAFETY: valid context and iterator.
            let img = unsafe { (self.api.get_frame)(&mut *self.ctx, &mut iter) };
            // SAFETY: images stay valid until the next decode call.
            let Some(img) = (unsafe { img.as_ref() }) else {
                return Ok(());
            };
            if let Some(frame) = self.convert(img)? {
                out.push(frame);
            }
        }
    }

    fn convert(&mut self, img: &VpxImage) -> Result<Option<VideoFrame>> {
        let Some(pts_us) = self.tags.take(img.user_priv as usize) else {
            log::warn!("libvpx: dropping a frame with an unknown tag");
            return Ok(None);
        };
        let pts = us_to_pts(pts_us);
        if below_seek_floor(self.seek_floor, pts) {
            return Ok(None);
        }
        if img.fmt & VPX_IMG_FMT_PLANAR == 0 {
            return Err(decode_error(format!(
                "libvpx returned packed format {:#x}",
                img.fmt
            )));
        }
        let chroma = match (img.x_chroma_shift, img.y_chroma_shift) {
            (1, 1) => Chroma::I420,
            (1, 0) => Chroma::I422,
            (0, 0) => Chroma::I444,
            (x, y) => {
                return Err(decode_error(format!(
                    "unsupported VP9 chroma subsampling {x}/{y}"
                )))
            }
        };
        let bit_depth = if img.fmt & VPX_IMG_FMT_HIGHBITDEPTH != 0 {
            img.bit_depth.clamp(9, 16)
        } else {
            8
        };
        let (width, height) = (img.d_w as usize, img.d_h as usize);
        // SAFETY: plane pointers and strides describe the live image.
        let planar = unsafe {
            planar_from_raw(
                width,
                height,
                bit_depth,
                chroma,
                [img.planes[0], img.planes[1], img.planes[2]].map(|p| p.cast_const()),
                [img.stride[0], img.stride[1], img.stride[2]].map(|s| s as isize),
            )?
        };
        let packed = pack(&planar);
        let signal = ColorSignal {
            color_space: match img.cs {
                1 | 3 => Some(ColorSpace::Bt601),
                2 => Some(ColorSpace::Bt709),
                5 => Some(ColorSpace::Bt2020),
                _ => None,
            },
            color_range: Some(bitstream::color_range_from_flag(img.range == 1)),
            ..Default::default()
        };
        let color = resolve_color(&signal, &self.track, height as u32);
        Ok(Some(make_frame(
            packed,
            width as u32,
            height as u32,
            pts,
            color,
        )))
    }

    fn decode_buffer(&mut self, data: &[u8], pts_us: i64) -> Result<Vec<VideoFrame>> {
        let (ptr, len) = if data.is_empty() {
            (std::ptr::null(), 0)
        } else {
            (data.as_ptr(), data.len() as c_uint)
        };
        let tag = if data.is_empty() {
            0
        } else {
            self.tags.tag(pts_us)
        };
        // SAFETY: valid context; `data` outlives the call. The tag is an
        // opaque integer libvpx never dereferences.
        let err = unsafe { (self.api.decode)(&mut *self.ctx, ptr, len, tag as *mut c_void, 0) };
        let mut out = Vec::new();
        if err != VPX_CODEC_OK {
            let msg = self.error_text();
            // Frames decoded before the error are still good.
            self.collect(&mut out)?;
            if out.is_empty() {
                return Err(decode_error(format!("vpx_codec_decode: {msg}")));
            }
            log::warn!("libvpx: {msg}");
            return Ok(out);
        }
        self.collect(&mut out)?;
        Ok(out)
    }
}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl VideoDecoder for VpxDecoder {
    fn name(&self) -> &str {
        "sw-vp9 (libvpx)"
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        if packet.data.is_empty() {
            return Ok(Vec::new());
        }
        self.decode_buffer(&packet.data, pts_to_us(packet.pts_secs))
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        // A null buffer signals end of stream (frame-parallel leftovers).
        let out = self.decode_buffer(&[], 0);
        self.tags.clear();
        out
    }

    fn reset(&mut self) -> Result<()> {
        // libvpx has no reset; start a fresh decoder.
        self.close();
        self.tags.clear();
        self.init()?;
        self.seek_floor = None;
        Ok(())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
    }
}

#[cfg(test)]
mod tag_tests {
    use super::PtsTags;

    /// Two hours in microseconds does not fit a 32-bit pointer; the tags
    /// carry it anyway, in order, and forget older entries once taken.
    #[test]
    fn tags_round_trip_pts_past_32_bits() {
        let mut tags = PtsTags::default();
        let late = 7_200_000_000_i64;
        let a = tags.tag(late);
        let b = tags.tag(late + 41_708);
        assert_ne!(a, 0);
        assert!(a < u32::MAX as usize && b < u32::MAX as usize);
        assert_eq!(tags.take(b), Some(late + 41_708));
        // `a` was older than `b` and is gone with it.
        assert_eq!(tags.take(a), None);
        assert_eq!(tags.take(0), None);
    }

    #[test]
    fn tags_stay_bounded() {
        let mut tags = PtsTags::default();
        for i in 0..1000 {
            tags.tag(i);
        }
        assert_eq!(tags.pending.len(), PtsTags::CAPACITY);
        tags.clear();
        assert!(tags.pending.is_empty());
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod layout_tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Sizes and offsets measured from the C headers on a 64-bit host.
    #[test]
    fn struct_layouts_match_libvpx_abi_12() {
        assert_eq!(size_of::<VpxCodecCtx>(), 56);
        assert_eq!(size_of::<VpxDecCfg>(), 12);
        assert_eq!(size_of::<VpxImage>(), 136);
        assert_eq!(offset_of!(VpxImage, planes), 48);
        assert_eq!(offset_of!(VpxImage, stride), 80);
        assert_eq!(offset_of!(VpxImage, user_priv), 104);
    }
}
