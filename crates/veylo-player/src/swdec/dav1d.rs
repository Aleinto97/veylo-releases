//! AV1 software decoding through dav1d (`libdav1d.so.7`), loaded at run
//! time. Struct layouts follow `dav1d/{dav1d,data,picture,headers}.h` of
//! API version 7 (checked against `dav1d_version_api()` when loading).
//!
//! Each packet (a temporal unit of low-overhead OBUs) is copied into a
//! `Dav1dData` whose `m.timestamp` carries the PTS in microseconds; the
//! output picture returns it in `m.timestamp`.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::sync::OnceLock;

use libloading::Library;

use super::{
    below_seek_floor, decode_error, decoder_threads_for_track, library_error, load_library, make_frame,
    pack, planar_from_raw, pts_to_us, resolve_color, signal_from_h273, symbol, us_to_pts, Chroma,
};
use crate::bitstream::{self, ColorSignal};
use crate::{HdrMetadata, Packet, PlayerError, Result, VideoDecoder, VideoFrame, VideoTrackInfo};

/// `DAV1D_ERR(EAGAIN)`.
const DAV1D_EAGAIN: c_int = -libc::EAGAIN;
const DAV1D_API_MAJOR: u32 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
struct Dav1dUserData {
    data: *const u8,
    ref_: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dav1dDataProps {
    timestamp: i64,
    duration: i64,
    offset: i64,
    size: usize,
    user_data: Dav1dUserData,
}

#[repr(C)]
struct Dav1dData {
    data: *const u8,
    sz: usize,
    ref_: *mut c_void,
    m: Dav1dDataProps,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dav1dPictureParameters {
    w: c_int,
    h: c_int,
    /// `enum Dav1dPixelLayout`: I400, I420, I422, I444.
    layout: c_int,
    bpc: c_int,
}

/// Leading fields of `Dav1dSequenceHeader` (only read through a pointer).
#[repr(C)]
struct Dav1dSequenceHeaderPrefix {
    profile: u8,
    max_width: c_int,
    max_height: c_int,
    layout: c_int,
    pri: c_int,
    trc: c_int,
    mtrx: c_int,
    chr: c_int,
    hbd: u8,
    color_range: u8,
}

#[repr(C)]
struct Dav1dContentLightLevel {
    max_content_light_level: u16,
    max_frame_average_light_level: u16,
}

#[repr(C)]
struct Dav1dMasteringDisplay {
    primaries: [[u16; 2]; 3],
    white_point: [u16; 2],
    /// 24.8 fixed point.
    max_luminance: u32,
    /// 18.14 fixed point.
    min_luminance: u32,
}

#[repr(C)]
struct Dav1dPicture {
    seq_hdr: *const Dav1dSequenceHeaderPrefix,
    frame_hdr: *const c_void,
    data: [*mut c_void; 3],
    stride: [isize; 2],
    p: Dav1dPictureParameters,
    m: Dav1dDataProps,
    content_light: *const Dav1dContentLightLevel,
    mastering_display: *const Dav1dMasteringDisplay,
    itut_t35: *const c_void,
    n_itut_t35: usize,
    reserved: [usize; 4],
    frame_hdr_ref: *mut c_void,
    seq_hdr_ref: *mut c_void,
    content_light_ref: *mut c_void,
    mastering_display_ref: *mut c_void,
    itut_t35_ref: *mut c_void,
    reserved_ref: [usize; 4],
    ref_: *mut c_void,
    allocator_data: *mut c_void,
}

#[repr(C)]
struct Dav1dSettings {
    n_threads: c_int,
    max_frame_delay: c_int,
    apply_grain: c_int,
    operating_point: c_int,
    all_layers: c_int,
    frame_size_limit: c_uint,
    /// `Dav1dPicAllocator`: cookie + two callbacks.
    allocator: [*mut c_void; 3],
    /// `Dav1dLogger`: cookie + callback.
    logger: [*mut c_void; 2],
    strict_std_compliance: c_int,
    output_invisible_frames: c_int,
    inloop_filters: c_int,
    decode_frame_type: c_int,
    reserved: [u8; 16],
}

type Ctx = c_void;

struct Api {
    _lib: Library,
    version: unsafe extern "C" fn() -> *const c_char,
    default_settings: unsafe extern "C" fn(*mut Dav1dSettings),
    open: unsafe extern "C" fn(*mut *mut Ctx, *const Dav1dSettings) -> c_int,
    close: unsafe extern "C" fn(*mut *mut Ctx),
    flush: unsafe extern "C" fn(*mut Ctx),
    data_create: unsafe extern "C" fn(*mut Dav1dData, usize) -> *mut u8,
    data_unref: unsafe extern "C" fn(*mut Dav1dData),
    send_data: unsafe extern "C" fn(*mut Ctx, *mut Dav1dData) -> c_int,
    get_picture: unsafe extern "C" fn(*mut Ctx, *mut Dav1dPicture) -> c_int,
    picture_unref: unsafe extern "C" fn(*mut Dav1dPicture),
}

/// Library file names to try, best first.
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &["libdav1d.so.7", "libdav1d.so"];
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &["libdav1d.7.dylib", "libdav1d.dylib"];
#[cfg(windows)]
const LIBRARIES: &[&str] = &["dav1d.dll", "libdav1d-7.dll", "libdav1d.dll"];

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let lib = load_library(LIBRARIES)?;
        // SAFETY: the types match the prototypes in dav1d.h / data.h /
        // picture.h of API version 7, checked right below.
        unsafe {
            let version_api: unsafe extern "C" fn() -> c_uint = symbol(&lib, "dav1d_version_api")?;
            let major = (version_api() >> 16) & 0xff;
            if major != DAV1D_API_MAJOR {
                return Err(format!(
                    "dav1d API version {major} (this build expects {DAV1D_API_MAJOR})"
                ));
            }
            Ok(Self {
                version: symbol(&lib, "dav1d_version")?,
                default_settings: symbol(&lib, "dav1d_default_settings")?,
                open: symbol(&lib, "dav1d_open")?,
                close: symbol(&lib, "dav1d_close")?,
                flush: symbol(&lib, "dav1d_flush")?,
                data_create: symbol(&lib, "dav1d_data_create")?,
                data_unref: symbol(&lib, "dav1d_data_unref")?,
                send_data: symbol(&lib, "dav1d_send_data")?,
                get_picture: symbol(&lib, "dav1d_get_picture")?,
                picture_unref: symbol(&lib, "dav1d_picture_unref")?,
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| library_error("dav1d", e))
}

/// True when dav1d (API version 7) loads with every function used here.
pub(super) fn available() -> bool {
    api().is_ok()
}

/// AV1 decoder on dav1d.
pub struct Dav1dDecoder {
    api: &'static Api,
    ctx: *mut Ctx,
    track: VideoTrackInfo,
    /// `configOBUs` of the `av1C` record (normally the sequence header),
    /// sent before the first packet and again after every reset.
    config_obus: Vec<u8>,
    config_pending: bool,
    /// Last static HDR metadata seen in metadata OBUs.
    hdr: HdrMetadata,
    seek_floor: Option<f64>,
}

// SAFETY: the context is only used through `&mut self`; dav1d's worker
// threads synchronise internally.
unsafe impl Send for Dav1dDecoder {}

impl Dav1dDecoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let api = api()?;
        // SAFETY: the settings struct is fully initialised by dav1d.
        let mut settings: Dav1dSettings = unsafe { std::mem::zeroed() };
        unsafe { (api.default_settings)(&mut settings) };
        settings.n_threads =
            decoder_threads_for_track(track.width, track.height, track.fps) as c_int;
        // Scalable streams: decode and output only operating point 0's
        // highest layer, never every spatial layer as its own picture.
        settings.operating_point = 0;
        settings.all_layers = 0;
        let mut ctx = std::ptr::null_mut();
        // SAFETY: valid out-pointer and settings.
        let r = unsafe { (api.open)(&mut ctx, &settings) };
        if r < 0 || ctx.is_null() {
            return Err(PlayerError::HwDec(format!("dav1d_open failed ({r})")));
        }
        // SAFETY: static version string.
        let version = unsafe { CStr::from_ptr((api.version)()) };
        log::debug!(
            "dav1d {} with {} threads",
            version.to_string_lossy(),
            settings.n_threads
        );
        // av1C: marker/version byte 0x81, three header bytes, then configOBUs.
        let config_obus = match track.extra_data.as_slice() {
            [m, _, _, _, obus @ ..] if m & 0x80 != 0 && !obus.is_empty() => obus.to_vec(),
            _ => Vec::new(),
        };
        Ok(Self {
            api,
            ctx,
            track: track.clone(),
            config_pending: !config_obus.is_empty(),
            config_obus,
            hdr: HdrMetadata::default(),
            seek_floor: None,
        })
    }

    /// Send one buffer (copied) and collect what the decoder outputs.
    fn send(&mut self, bytes: &[u8], pts_us: i64, out: &mut Vec<VideoFrame>) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        // SAFETY: `data` is initialised by dav1d_data_create.
        let mut data: Dav1dData = unsafe { std::mem::zeroed() };
        let buf = unsafe { (self.api.data_create)(&mut data, bytes.len()) };
        if buf.is_null() {
            return Err(PlayerError::HwDec("dav1d_data_create failed".into()));
        }
        // SAFETY: `buf` has room for `bytes.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len()) };
        data.m.timestamp = pts_us;
        loop {
            // SAFETY: valid context and data.
            let r = unsafe { (self.api.send_data)(self.ctx, &mut data) };
            if r < 0 && r != DAV1D_EAGAIN {
                // SAFETY: drops our reference to the rejected buffer.
                unsafe { (self.api.data_unref)(&mut data) };
                return Err(decode_error(format!("dav1d_send_data failed ({r})")));
            }
            // One non-draining get_picture per send keeps frame threads busy.
            let got = self.get_picture(out)?;
            if data.sz == 0 {
                return Ok(());
            }
            if r == DAV1D_EAGAIN && !got {
                // Neither input nor output moved: try the output once more,
                // then give up on this buffer rather than spin.
                if !self.get_picture(out)? {
                    // SAFETY: drops our reference to the unsent rest.
                    unsafe { (self.api.data_unref)(&mut data) };
                    return Err(decode_error("dav1d stalled on input"));
                }
            }
        }
    }

    /// Fetch one picture if ready; returns whether one came out.
    fn get_picture(&mut self, out: &mut Vec<VideoFrame>) -> Result<bool> {
        // SAFETY: zeroed is the documented initial state of an output picture.
        let mut pic: Dav1dPicture = unsafe { std::mem::zeroed() };
        let r = unsafe { (self.api.get_picture)(self.ctx, &mut pic) };
        if r == DAV1D_EAGAIN {
            return Ok(false);
        }
        if r < 0 {
            return Err(decode_error(format!("dav1d_get_picture failed ({r})")));
        }
        let frame = self.convert(&pic);
        // SAFETY: releases the reference get_picture gave us.
        unsafe { (self.api.picture_unref)(&mut pic) };
        if let Some(frame) = frame? {
            out.push(frame);
        }
        Ok(true)
    }

    fn convert(&mut self, pic: &Dav1dPicture) -> Result<Option<VideoFrame>> {
        let pts = us_to_pts(pic.m.timestamp);
        // SAFETY: optional metadata pointers are null or valid while `pic` is.
        unsafe {
            if let Some(cll) = pic.content_light.as_ref() {
                self.hdr.max_cll = Some(u32::from(cll.max_content_light_level));
                self.hdr.max_fall = Some(u32::from(cll.max_frame_average_light_level));
            }
            if let Some(md) = pic.mastering_display.as_ref() {
                if md.max_luminance > 0 {
                    self.hdr.mastering_max_luminance = Some(md.max_luminance as f32 / 256.0);
                    self.hdr.mastering_min_luminance = Some(md.min_luminance as f32 / 16384.0);
                }
            }
        }
        if below_seek_floor(self.seek_floor, pts) {
            return Ok(None);
        }
        let width = pic.p.w.max(0) as usize;
        let height = pic.p.h.max(0) as usize;
        let chroma = match pic.p.layout {
            0 => Chroma::Mono,
            1 => Chroma::I420,
            2 => Chroma::I422,
            _ => Chroma::I444,
        };
        // SAFETY: plane pointers and strides describe the live picture.
        let planar = unsafe {
            planar_from_raw(
                width,
                height,
                pic.p.bpc.clamp(8, 16) as u32,
                chroma,
                [pic.data[0].cast(), pic.data[1].cast(), pic.data[2].cast()],
                [pic.stride[0], pic.stride[1], pic.stride[1]],
            )?
        };
        let packed = pack(&planar);
        let mut signal = ColorSignal::default();
        // SAFETY: the sequence header lives as long as the picture.
        if let Some(seq) = unsafe { pic.seq_hdr.as_ref() } {
            let full = seq.color_range != 0;
            signal = signal_from_h273(seq.mtrx as u8, seq.trc as u8, full);
            // AV1 always codes color_range.
            signal.color_range = Some(bitstream::color_range_from_flag(full));
        }
        signal.hdr_metadata = self.hdr;
        let color = resolve_color(&signal, &self.track, height as u32);
        Ok(Some(make_frame(
            packed,
            width as u32,
            height as u32,
            pts,
            color,
        )))
    }
}

impl Drop for Dav1dDecoder {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: valid context, closed once (dav1d nulls the pointer).
            unsafe { (self.api.close)(&mut self.ctx) };
        }
    }
}

impl VideoDecoder for Dav1dDecoder {
    fn name(&self) -> &str {
        "sw-av1 (dav1d)"
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        let pts_us = pts_to_us(packet.pts_secs);
        let mut out = Vec::new();
        if self.config_pending {
            self.config_pending = false;
            let obus = std::mem::take(&mut self.config_obus);
            if let Err(e) = self.send(&obus, pts_us, &mut out) {
                log::debug!("dav1d ignored the av1C configOBUs: {e}");
            }
            self.config_obus = obus;
        }
        self.send(&packet.data, pts_us, &mut out)?;
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        // With no input pending get_picture drains the frame threads.
        while self.get_picture(&mut out)? {}
        Ok(out)
    }

    fn reset(&mut self) -> Result<()> {
        // SAFETY: valid context.
        unsafe { (self.api.flush)(self.ctx) };
        self.config_pending = !self.config_obus.is_empty();
        self.seek_floor = None;
        Ok(())
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod layout_tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Sizes and offsets measured from the C headers on a 64-bit host.
    #[test]
    fn struct_layouts_match_dav1d_api_7() {
        assert_eq!(size_of::<Dav1dSettings>(), 96);
        assert_eq!(offset_of!(Dav1dSettings, logger), 48);
        assert_eq!(offset_of!(Dav1dSettings, decode_frame_type), 76);
        assert_eq!(size_of::<Dav1dDataProps>(), 48);
        assert_eq!(size_of::<Dav1dData>(), 72);
        assert_eq!(offset_of!(Dav1dData, m), 24);
        assert_eq!(size_of::<Dav1dPicture>(), 272);
        assert_eq!(offset_of!(Dav1dPicture, data), 16);
        assert_eq!(offset_of!(Dav1dPicture, stride), 40);
        assert_eq!(offset_of!(Dav1dPicture, p), 56);
        assert_eq!(offset_of!(Dav1dPicture, m), 72);
        assert_eq!(offset_of!(Dav1dPicture, content_light), 120);
        assert_eq!(offset_of!(Dav1dPicture, mastering_display), 128);
        assert_eq!(offset_of!(Dav1dPicture, ref_), 256);
        assert_eq!(offset_of!(Dav1dSequenceHeaderPrefix, layout), 12);
        assert_eq!(offset_of!(Dav1dSequenceHeaderPrefix, mtrx), 24);
        assert_eq!(offset_of!(Dav1dSequenceHeaderPrefix, hbd), 32);
        assert_eq!(offset_of!(Dav1dSequenceHeaderPrefix, color_range), 33);
        #[cfg(any(target_os = "linux", target_os = "android", windows))]
        assert_eq!(DAV1D_EAGAIN, -11);
        #[cfg(target_vendor = "apple")]
        assert_eq!(DAV1D_EAGAIN, -35);
    }
}
