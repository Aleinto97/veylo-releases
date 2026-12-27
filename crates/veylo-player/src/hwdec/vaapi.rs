//! VA-API (libva, DRM render node) H.264 decoding. libva is opened at run
//! time with `libloading`; the bitstream is parsed in Rust
//! ([`crate::bitstream`]) and handed to the driver as VA picture, IQ matrix,
//! slice parameter and slice data buffers. Decoded NV12 surfaces are read
//! back into [`VideoFrame`]s in presentation order.

#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::ffi::{self, *};
use super::zerocopy::{self, Decoded, ExportInfo, ExportSupport, ZeroCopy, OUTPUT_HOLD};
use crate::bitstream::h264::{
    recovery_frame_cnt, ParsedNal, Pps, SliceHeader, Sps, NAL_END_SEQUENCE, NAL_END_STREAM,
    NAL_PPS, NAL_SEI, NAL_SLICE, NAL_SLICE_DPA, NAL_SLICE_IDR, NAL_SPS,
};
use crate::bitstream::h264_dpb::{CurrentPicture, Dpb, DpbPicture, Reference, NON_EXISTING};
use crate::bitstream::{
    self, packet_nals, ColorSignal, PictureColor, StreamLight, TrackUnits,
};
use crate::decoders::{CodecDecode, DecodeCaps, MaxPicture};
use crate::{
    ColorSpace, Packet, PixelFormat, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame,
    VideoTrackInfo, ZeroCopyFrame,
};

pub(super) fn hw_err(msg: impl Into<String>) -> PlayerError {
    PlayerError::HwDec(msg.into())
}

/// Copy `rows` rows of `row_bytes` from a mapped VA image plane (`src`
/// starts at the first visible byte; rows are `pitch` apart) into a
/// pooled buffer the [`VideoFrame`] hands back on drop. Unpadded planes
/// are one bulk copy.
pub(super) fn copy_plane(src: &[u8], pitch: usize, rows: usize, row_bytes: usize) -> Vec<u8> {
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

/// Non-reference pictures presented more than this before the seek floor
/// are not decoded at all.
pub(super) const SEEK_SKIP_MARGIN_SECS: f64 = 0.05;
/// Pictures presented more than this before the seek floor are not synced,
/// exported or read back. The margin keeps the last picture before the
/// floor flowing to the engine (its `floor_holdback`).
pub(super) const SEEK_EMIT_MARGIN_SECS: f64 = 0.15;

/// Seek-floor hint ([`VideoDecoder::set_seek_floor`]) shared by the VA-API
/// decoders: which pictures to skip while a seek rebuilds references.
#[derive(Debug, Default)]
pub(super) struct SeekFloor {
    floor: Option<f64>,
    skipped_decodes: u32,
    skipped_exports: u32,
}

impl SeekFloor {
    pub(super) fn set(&mut self, floor: Option<f64>) {
        self.floor = floor.filter(|f| f.is_finite());
        self.skipped_decodes = 0;
        self.skipped_exports = 0;
    }

    /// A non-reference picture at `pts_secs` need not be decoded.
    pub(super) fn skips_decode(&self, pts_secs: f64) -> bool {
        self.floor
            .is_some_and(|f| pts_secs + SEEK_SKIP_MARGIN_SECS < f)
    }

    /// A picture output at `pts_secs` must be synced and exported.
    pub(super) fn should_emit(&self, pts_secs: f64) -> bool {
        self.floor
            .is_none_or(|f| pts_secs + SEEK_EMIT_MARGIN_SECS >= f)
    }

    pub(super) fn note_skipped_decode(&mut self) {
        self.skipped_decodes += 1;
    }

    pub(super) fn note_skipped_export(&mut self) {
        self.skipped_exports += 1;
    }

    /// A picture at `pts_secs` was output: once output reaches the floor,
    /// every later picture is displayed, so the hint is done.
    pub(super) fn note_emitted(&mut self, pts_secs: f64) {
        if self.floor.is_some_and(|f| pts_secs >= f) {
            log::debug!(
                "seek floor reached at {pts_secs:.3} s: {} non-reference pictures not decoded, {} pictures not exported",
                self.skipped_decodes,
                self.skipped_exports
            );
            self.set(None);
        }
    }
}

static API: OnceLock<std::result::Result<Arc<VaApi>, String>> = OnceLock::new();

fn api() -> Result<Arc<VaApi>> {
    API.get_or_init(|| unsafe { VaApi::load() }.map(Arc::new))
        .clone()
        .map_err(hw_err)
}

unsafe extern "C" fn log_va_error(_ctx: *mut c_void, msg: *const c_char) {
    if !msg.is_null() {
        log::warn!(
            "libva: {}",
            CStr::from_ptr(msg).to_string_lossy().trim_end()
        );
    }
}

unsafe extern "C" fn log_va_info(_ctx: *mut c_void, msg: *const c_char) {
    if !msg.is_null() {
        log::debug!(
            "libva: {}",
            CStr::from_ptr(msg).to_string_lossy().trim_end()
        );
    }
}

/// An initialised VA display on a DRM render node: a handle to the one
/// the process shares (see [`Display::open`]).
pub(crate) struct Display {
    pub(super) api: Arc<VaApi>,
    pub(super) dpy: VADisplay,
    pub device_path: String,
    pub major: i32,
    pub minor: i32,
    // Keeps the display initialised while this handle lives.
    _shared: Arc<SharedDisplay>,
}

/// The process's VA display: `vaInitialize` (loading and setting up the
/// driver, tens of milliseconds) runs once, not for every probe, decoder
/// and track switch. Every VA object (config, context, surface, buffer,
/// image) belongs to the decoder that made it and is destroyed by it, so
/// decoders sharing the display see nothing of each other.
struct SharedDisplay {
    api: Arc<VaApi>,
    dpy: VADisplay,
    // Keeps the render node fd open for the display's lifetime.
    _file: File,
    device_path: String,
    major: i32,
    minor: i32,
}

// SAFETY: libva serialises calls on one display internally; separate
// threads (the probe, decoders on their decode threads) using one
// `VADisplay` with their own contexts is what libva supports, as FFmpeg
// and GStreamer do.
unsafe impl Send for SharedDisplay {}
unsafe impl Sync for SharedDisplay {}

impl Drop for SharedDisplay {
    fn drop(&mut self) {
        // Also valid after a failed vaInitialize.
        unsafe {
            (self.api.vaTerminate)(self.dpy);
        }
    }
}

/// The display [`Display::open`] hands out. Kept for the process's life:
/// the driver stays loaded between decoders, as in any player.
static SHARED_DISPLAY: Mutex<Option<Arc<SharedDisplay>>> = Mutex::new(None);

/// Bytes of a NAL unit unescaped for slice-header parsing: headers are a
/// few dozen to a few hundred bytes, so the multi-megabyte slice data
/// behind them is never copied. A header longer than this (huge
/// prediction-weight tables, thousands of entry points) re-parses the
/// whole unit.
pub(super) const SLICE_HEADER_PREFIX: usize = 4096;

impl Display {
    /// `vaCreateBuffer` of one element array, read straight from `data`:
    /// libva copies the contents into its own storage (it never writes
    /// through the pointer), so slices and parameter structs are passed
    /// without a staging copy.
    pub(super) fn create_buffer<T>(
        &self,
        context: VAContextID,
        ty: VABufferType,
        data: &[T],
    ) -> Result<VABufferID> {
        self.create_buffer_elements(context, ty, data, 1)
    }

    /// [`Self::create_buffer`] of `elements` equal-sized elements (an
    /// array of slice parameters, say).
    pub(super) fn create_buffer_elements<T>(
        &self,
        context: VAContextID,
        ty: VABufferType,
        data: &[T],
        elements: usize,
    ) -> Result<VABufferID> {
        let mut id = VA_INVALID_ID;
        // SAFETY: `data` is live and `size_of_val(data)` bytes long for
        // the call; vaCreateBuffer only reads it (the `void *` is not
        // const in the C prototype for historical reasons).
        let status = unsafe {
            (self.api.vaCreateBuffer)(
                self.dpy,
                context,
                ty,
                (std::mem::size_of_val(data) / elements.max(1)) as c_uint,
                elements as c_uint,
                data.as_ptr() as *mut c_void,
                &mut id,
            )
        };
        self.check(status, "vaCreateBuffer")?;
        Ok(id)
    }

    pub(super) fn check(&self, status: VAStatus, what: &str) -> Result<()> {
        if status == VA_STATUS_SUCCESS {
            return Ok(());
        }
        let text = unsafe {
            let p = (self.api.vaErrorStr)(status);
            if p.is_null() {
                "unknown error".into()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        Err(hw_err(format!(
            "{what} failed: {text} (VAStatus {status:#x})"
        )))
    }

    fn open_path(api: &Arc<VaApi>, path: &str) -> Result<SharedDisplay> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)?;
        unsafe {
            let dpy = (api.vaGetDisplayDRM)(file.as_raw_fd());
            if dpy.is_null() {
                return Err(hw_err(format!(
                    "vaGetDisplayDRM({path}) returned no display"
                )));
            }
            (api.vaSetErrorCallback)(dpy, Some(log_va_error), std::ptr::null_mut());
            (api.vaSetInfoCallback)(dpy, Some(log_va_info), std::ptr::null_mut());
            let (mut major, mut minor) = (0, 0);
            let status = (api.vaInitialize)(dpy, &mut major, &mut minor);
            let display = SharedDisplay {
                api: api.clone(),
                dpy,
                _file: file,
                device_path: path.to_string(),
                major,
                minor,
            };
            if status != VA_STATUS_SUCCESS {
                let e = Display::from_shared(Arc::new(display))
                    .check(status, &format!("vaInitialize({path})"))
                    .unwrap_err();
                // Drop calls vaTerminate, which is valid after a failed init.
                return Err(e);
            }
            Ok(display)
        }
    }

    fn from_shared(shared: Arc<SharedDisplay>) -> Self {
        Display {
            api: shared.api.clone(),
            dpy: shared.dpy,
            device_path: shared.device_path.clone(),
            major: shared.major,
            minor: shared.minor,
            _shared: shared,
        }
    }

    /// The process's display: the card that draws, `/dev/dri/renderD128`, else
    /// the first render node that initialises, opened by the first call and
    /// shared after.
    /// A failed open is retried by the next call.
    pub(crate) fn open() -> Result<Self> {
        // Held across the open so concurrent first calls initialise once.
        let mut shared = SHARED_DISPLAY
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(display) = shared.as_ref() {
            return Ok(Self::from_shared(display.clone()));
        }
        let display = Arc::new(Self::open_first()?);
        *shared = Some(display.clone());
        Ok(Self::from_shared(display))
    }

    fn open_first() -> Result<SharedDisplay> {
        let api = api()?;
        let mut nodes: Vec<String> = std::fs::read_dir("/dev/dri")
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| n.starts_with("renderD"))
                    .map(|n| format!("/dev/dri/{n}"))
                    .collect()
            })
            .unwrap_or_default();
        let drawing = super::drawing_card();
        nodes.sort_by_key(|n| {
            let first = "/dev/dri/renderD128";
            (Some(n) != drawing.as_ref(), n != first, n.clone())
        });
        let mut errors = Vec::new();
        for node in &nodes {
            match Self::open_path(&api, node) {
                Ok(d) => return Ok(d),
                Err(e) => errors.push(format!("{node}: {e}")),
            }
        }
        if errors.is_empty() {
            Err(hw_err("no DRM render node found under /dev/dri"))
        } else {
            Err(hw_err(format!(
                "no usable VA-API render node ({})",
                errors.join("; ")
            )))
        }
    }

    pub(crate) fn vendor(&self) -> String {
        unsafe {
            let p = (self.api.vaQueryVendorString)(self.dpy);
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }

    pub(crate) fn profiles(&self) -> Result<Vec<VAProfile>> {
        unsafe {
            let max = (self.api.vaMaxNumProfiles)(self.dpy).max(0) as usize;
            let mut list = vec![0 as VAProfile; max.max(1)];
            let mut n: c_int = 0;
            self.check(
                (self.api.vaQueryConfigProfiles)(self.dpy, list.as_mut_ptr(), &mut n),
                "vaQueryConfigProfiles",
            )?;
            list.truncate((n.max(0) as usize).min(max));
            Ok(list)
        }
    }

    pub(crate) fn entrypoints(&self, profile: VAProfile) -> Result<Vec<VAEntrypoint>> {
        unsafe {
            let max = (self.api.vaMaxNumEntrypoints)(self.dpy).max(0) as usize;
            let mut list = vec![0 as VAEntrypoint; max.max(1)];
            let mut n: c_int = 0;
            self.check(
                (self.api.vaQueryConfigEntrypoints)(self.dpy, profile, list.as_mut_ptr(), &mut n),
                "vaQueryConfigEntrypoints",
            )?;
            list.truncate((n.max(0) as usize).min(max));
            Ok(list)
        }
    }

    /// What decoding `profile` takes: the largest picture, and whether its
    /// surfaces can have 10 bits.
    fn decoding(&self, profile: VAProfile) -> Result<(MaxPicture, bool)> {
        let mut asked = [
            VAConfigAttribMaxPictureWidth,
            VAConfigAttribMaxPictureHeight,
            VAConfigAttribRTFormat,
        ]
        .map(|type_| VAConfigAttrib {
            type_,
            value: VA_ATTRIB_NOT_SUPPORTED,
        });
        // SAFETY: a live display; the list holds as many attributes as told.
        let status = unsafe {
            (self.api.vaGetConfigAttributes)(
                self.dpy,
                profile,
                VAEntrypointVLD,
                asked.as_mut_ptr(),
                asked.len() as c_int,
            )
        };
        self.check(status, "vaGetConfigAttributes")?;
        let told = |a: &VAConfigAttrib| Some(a.value).filter(|v| *v != VA_ATTRIB_NOT_SUPPORTED);
        let [width, height, formats] = &asked;
        Ok((
            MaxPicture::new(told(width).unwrap_or(0), told(height).unwrap_or(0)),
            told(formats).is_none_or(|f| f & VA_RT_FORMAT_YUV420_10 != 0),
        ))
    }

    fn nv12_format(&self) -> VAImageFormat {
        self.image_format(VA_FOURCC_NV12, 12)
    }

    /// The driver's `VAImageFormat` for `fourcc`, else a plain LSB-first one.
    pub(super) fn image_format(&self, fourcc: u32, bits_per_pixel: u32) -> VAImageFormat {
        unsafe {
            let max = (self.api.vaMaxNumImageFormats)(self.dpy).max(0) as usize;
            let mut list = vec![VAImageFormat::default(); max.max(1)];
            let mut n: c_int = 0;
            if (self.api.vaQueryImageFormats)(self.dpy, list.as_mut_ptr(), &mut n)
                == VA_STATUS_SUCCESS
            {
                if let Some(f) = list
                    .iter()
                    .take(n.max(0) as usize)
                    .find(|f| f.fourcc == fourcc)
                {
                    return *f;
                }
            }
        }
        VAImageFormat {
            fourcc,
            byte_order: VA_LSB_FIRST,
            bits_per_pixel,
            ..Default::default()
        }
    }
}

/// What [`super::probe_vaapi`] reports.
pub(crate) fn probe() -> Result<super::VaapiProbeInfo> {
    let d = Display::open()?;
    let profiles = d.profiles()?;
    Ok(super::VaapiProbeInfo {
        device_path: d.device_path.clone(),
        vendor: d.vendor(),
        major_version: d.major,
        minor_version: d.minor,
        profiles: profiles.into_iter().map(profile_name).collect(),
    })
}

/// What the decoders of this module and its neighbours take on this machine
/// (`choose_profile` in each): see [`crate::decoders`].
pub(crate) fn decodes() -> Result<DecodeCaps> {
    let d = Display::open()?;
    let offered = d.profiles()?;
    let decoding = |profile: VAProfile| {
        let entry = || d.entrypoints(profile).ok();
        (offered.contains(&profile) && entry()?.contains(&VAEntrypointVLD))
            .then(|| d.decoding(profile).unwrap_or((MaxPicture::ANY, true)))
    };
    let limit = |profile| decoding(profile).map(|(limit, _)| limit);
    let av1 = decoding(VAProfileAV1Profile0);
    let hardware = |eight, ten| CodecDecode {
        hardware: eight,
        hardware_10bit: ten,
        ..CodecDecode::default()
    };
    Ok(DecodeCaps {
        // Films are in the High profile. High 10 is not decoded here.
        h264: hardware(limit(VAProfileH264High), None),
        hevc: hardware(limit(VAProfileHEVCMain), limit(VAProfileHEVCMain10)),
        vp9: hardware(limit(VAProfileVP9Profile0), limit(VAProfileVP9Profile2)),
        // One profile for both depths.
        av1: hardware(
            av1.map(|(limit, _)| limit),
            av1.filter(|(_, ten_bit)| *ten_bit).map(|(limit, _)| limit),
        ),
        older: CodecDecode::default(),
    })
}

/// VA objects sized for one SPS configuration.
struct Session {
    profile: VAProfile,
    config: VAConfigID,
    context: VAContextID,
    surfaces: Vec<VASurfaceID>,
    coded_width: u32,
    coded_height: u32,
    crop_left: u32,
    crop_top: u32,
    width: u32,
    height: u32,
    /// What the active SPS's VUI signals (matrix, transfer, range, SAR).
    signal: ColorSignal,
    /// Matrix for streams that signal none (SD/HD convention).
    guess_space: ColorSpace,
    key: SessionKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionKey {
    profile_idc: u8,
    constraint_flags: u8,
    width_mbs: u32,
    height_mbs: u32,
    dpb_frames: usize,
    crop: (u32, u32, u32, u32),
}

impl SessionKey {
    fn of(sps: &Sps) -> Self {
        Self {
            profile_idc: sps.profile_idc,
            constraint_flags: sps.constraint_flags,
            width_mbs: sps.pic_width_in_mbs(),
            height_mbs: sps.frame_height_in_mbs(),
            dpb_frames: sps.dpb_frames(),
            crop: (
                sps.crop_left(),
                sps.crop_top(),
                sps.cropped_width(),
                sps.cropped_height(),
            ),
        }
    }
}

struct PendingSlice {
    header: SliceHeader,
    /// Raw NAL unit (header byte + EBSP), as VA-API slice data.
    data: Vec<u8>,
    /// Slice data bit offset: NAL header + slice header bits (RBSP count,
    /// the convention FFmpeg and GStreamer use).
    bit_offset: usize,
    ref_lists: [Vec<Option<DpbPicture>>; 2],
}

struct PendingPicture {
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    cur: CurrentPicture,
    pts_secs: f64,
    slices: Vec<PendingSlice>,
    skip: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Readback {
    /// Try `vaDeriveImage` (zero-copy map of the surface).
    Derive,
    /// `vaCreateImage` + `vaGetImage` copy (drivers without derive support).
    GetImage,
}

/// Frames timed per readback path before [`ReadbackTrial`] picks one.
pub(super) const READBACK_TRIAL_FRAMES: usize = 4;

/// Times the two CPU readback paths on a decoder's first frames and keeps
/// the faster. `vaDeriveImage` maps the surface itself, which some drivers
/// back with uncached (write-combined) or tiled memory that CPU reads crawl
/// through, while `vaGetImage` first has the GPU copy the picture into a
/// cacheable linear image. Both give the same pixels, so the trial frames
/// look no different.
#[derive(Debug, Clone, Default)]
pub(super) struct ReadbackTrial {
    derive: Vec<Duration>,
    get_image: Vec<Duration>,
    done: bool,
}

impl ReadbackTrial {
    /// The path to time on the next frame; `None` once decided.
    /// Alternates, derive first, so both see the same warm-up and content.
    pub(super) fn next(&self) -> Option<Readback> {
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
    pub(super) fn record(&mut self, path: Readback, took: Duration) -> Option<Readback> {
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
    pub(super) fn stop(&mut self) {
        self.done = true;
    }

    /// The median time per path so far, `(derive, get_image)`.
    pub(super) fn medians(&self) -> (Duration, Duration) {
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

/// Decoding began at a recovery point (D.2.8) of a stream without whole
/// intra pictures: each picture mends a part of what the next ones are made
/// from, and all of them are right from the `count`th frame on. Those before
/// it are decoded, not shown.
#[derive(Debug, Clone, Copy)]
struct Refresh {
    /// The `frame_num` decoding began at.
    began: u32,
    count: u32,
    /// Where the pictures are right, by time: infinite until it is reached.
    shown_from: f64,
}

/// Hardware H.264 decoder over VA-API.
pub struct VaapiH264Decoder {
    session: Option<Session>,
    nv12_image: Option<VAImage>,
    /// The CPU readback path in use (the one decided, or tried last).
    readback: Readback,
    /// Picks between the paths on the first frames read back.
    trial: ReadbackTrial,
    name: String,
    /// 0 = Annex B input, otherwise the AVCC length-prefix size.
    nal_length_size: u8,
    sps: HashMap<u32, Arc<Sps>>,
    pps_raw: HashMap<u32, Vec<u8>>,
    /// Parsed PPS, shared with the pictures that use it (no deep copy
    /// per slice or picture).
    pps_cache: HashMap<u32, Arc<Pps>>,
    dpb: Dpb,
    current: Option<PendingPicture>,
    /// Skip pictures until an IDR or I picture, or a recovery point (start /
    /// after a seek).
    need_keyframe: bool,
    /// `recovery_frame_cnt`, if the access unit being read has one.
    recovery_point: Option<u32>,
    refresh: Option<Refresh>,
    /// POC of a non-IDR recovery keyframe: earlier-POC (leading) pictures
    /// reference data before the seek point and are dropped.
    recovery_poc: Option<i32>,
    /// Seek-floor hint: pre-floor non-reference pictures are skipped and
    /// pre-floor output is not synced or exported.
    seek: SeekFloor,
    /// Last output picture withheld by the seek floor, while its surface
    /// is untouched: shown at end of stream if nothing newer comes.
    seek_held: Option<DpbPicture>,
    available_profiles: Vec<VAProfile>,
    /// Container-level colour, HDR metadata, aspect ratio and rotation:
    /// the fallback for everything the bitstream does not signal.
    track_signal: ColorSignal,
    /// What the SEI messages said so far.
    light: StreamLight,
    zc: ZeroCopy,
    display: Display,
}

// SAFETY: the VA display and all VA objects are only touched through
// `&mut self`, so the decoder moves between threads but is never shared.
unsafe impl Send for VaapiH264Decoder {}

impl VaapiH264Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        if track.codec != VideoCodec::H264 {
            return Err(PlayerError::UnsupportedCodec(format!(
                "VA-API H.264 decoder got {:?}",
                track.codec
            )));
        }
        let display = Display::open()?;
        let mut available_profiles = Vec::new();
        for p in display.profiles()? {
            if matches!(
                p,
                VAProfileH264ConstrainedBaseline | VAProfileH264Main | VAProfileH264High
            ) && display.entrypoints(p)?.contains(&VAEntrypointVLD)
            {
                available_profiles.push(p);
            }
        }
        if available_profiles.is_empty() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} ({}) offers no H.264 VLD decoding",
                display.device_path,
                display.vendor()
            )));
        }
        let units = TrackUnits::of(track)?;
        let zc = ZeroCopy::on(&display.device_path);
        let name = format!("vaapi-h264 ({}, {})", display.device_path, display.vendor());
        let mut dec = Self {
            session: None,
            nv12_image: None,
            readback: Readback::Derive,
            trial: ReadbackTrial::default(),
            name,
            nal_length_size: units.nal_length_size,
            sps: HashMap::new(),
            pps_raw: HashMap::new(),
            pps_cache: HashMap::new(),
            dpb: Dpb::new(),
            current: None,
            need_keyframe: true,
            recovery_point: None,
            refresh: None,
            recovery_poc: None,
            seek: SeekFloor::default(),
            seek_held: None,
            available_profiles,
            track_signal: ColorSignal::from_track(track),
            light: StreamLight::default(),
            zc,
            display,
        };
        for nal in &units.nals {
            if let Err(e) = dec.handle_parameter_set(nal) {
                log::warn!("H.264 parameter set of the container ignored: {e}");
            }
        }
        // Reject an unsupported stream before consuming its first keyframe.
        // A short High 10 clip can otherwise reach EOF before runtime fallback.
        // Mixed configurations still choose a profile per active SPS.
        if let Some(first) = dec.sps.values().next() {
            if !dec.sps.values().any(|sps| dec.choose_profile(sps).is_ok()) {
                dec.choose_profile(first)?;
            }
        }
        Ok(dec)
    }

    fn api(&self) -> &VaApi {
        &self.display.api
    }

    fn dpy(&self) -> VADisplay {
        self.display.dpy
    }

    fn handle_parameter_set(&mut self, raw: &[u8]) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        match nal.header.nal_unit_type {
            NAL_SPS => {
                let sps = Sps::parse(&nal.rbsp)?;
                self.sps.insert(sps.seq_parameter_set_id, Arc::new(sps));
                self.pps_cache.clear();
                self.light.new_sequence();
            }
            NAL_PPS => {
                let (pps_id, _) = Pps::peek_ids(&nal.rbsp)?;
                if pps_id > 255 {
                    return Err(PlayerError::Bitstream(
                        "pic_parameter_set_id out of range".into(),
                    ));
                }
                self.pps_raw.insert(pps_id, nal.rbsp);
                self.pps_cache.remove(&pps_id);
            }
            _ => {}
        }
        Ok(())
    }

    fn lookup_pps(&mut self, pps_id: u32) -> Result<(Arc<Sps>, Arc<Pps>)> {
        if let Some(pps) = self.pps_cache.get(&pps_id) {
            if let Some(sps) = self.sps.get(&pps.seq_parameter_set_id) {
                return Ok((Arc::clone(sps), Arc::clone(pps)));
            }
        }
        let raw = self.pps_raw.get(&pps_id).ok_or_else(|| {
            PlayerError::Bitstream(format!("slice references unknown PPS {pps_id}"))
        })?;
        let (_, sps_id) = Pps::peek_ids(raw)?;
        let sps = self
            .sps
            .get(&sps_id)
            .ok_or_else(|| {
                PlayerError::Bitstream(format!("PPS {pps_id} references unknown SPS {sps_id}"))
            })?
            .clone();
        let pps = Arc::new(Pps::parse(raw, &sps)?);
        self.pps_cache.insert(pps_id, Arc::clone(&pps));
        Ok((sps, pps))
    }

    fn choose_profile(&self, sps: &Sps) -> Result<VAProfile> {
        if sps.bit_depth_luma_minus8 != 0 || sps.bit_depth_chroma_minus8 != 0 {
            return Err(PlayerError::UnsupportedCodec(format!(
                "H.264 {}-bit decoding (only 8-bit NV12 output is supported)",
                sps.bit_depth_luma_minus8 + 8
            )));
        }
        if sps.chroma_format_idc != 1 {
            return Err(PlayerError::UnsupportedCodec(format!(
                "H.264 chroma_format_idc {} (only 4:2:0 is supported)",
                sps.chroma_format_idc
            )));
        }
        let wanted: &[VAProfile] = match sps.profile_idc {
            66 => &[
                VAProfileH264ConstrainedBaseline,
                VAProfileH264Main,
                VAProfileH264High,
            ],
            77 | 88 => &[VAProfileH264Main, VAProfileH264High],
            _ => &[VAProfileH264High],
        };
        wanted
            .iter()
            .copied()
            .find(|p| self.available_profiles.contains(p))
            .ok_or_else(|| {
                PlayerError::UnsupportedCodec(format!(
                    "H.264 profile_idc {} has no matching VA profile on {}",
                    sps.profile_idc, self.display.device_path
                ))
            })
    }

    fn destroy_session(&mut self) {
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            if let Some(img) = self.nv12_image.take() {
                (api.vaDestroyImage)(dpy, img.image_id);
            }
            if let Some(mut s) = self.session.take() {
                (api.vaDestroyContext)(dpy, s.context);
                (api.vaDestroySurfaces)(dpy, s.surfaces.as_mut_ptr(), s.surfaces.len() as c_int);
                (api.vaDestroyConfig)(dpy, s.config);
            }
        }
        // Exported dma-bufs keep their own storage; nothing to hold back.
        self.zc.release_all();
        self.seek_held = None;
    }

    /// Make sure VA config/context/surfaces match `sps`. A configuration
    /// change drains pictures decoded with the old surfaces first.
    fn ensure_session(&mut self, sps: &Sps) -> Result<Vec<Decoded>> {
        let key = SessionKey::of(sps);
        if let Some(s) = self.session.as_mut().filter(|s| s.key == key) {
            s.signal = sps.color_signal();
            s.guess_space = sps.guess_color_space();
            return Ok(Vec::new());
        }
        let mut frames = Vec::new();
        if self.session.is_some() {
            for pic in self.dpb.flush() {
                frames.push(self.emit(&pic)?);
            }
        }
        self.destroy_session();
        let profile = self.choose_profile(sps)?;
        let (w, h) = (sps.coded_width(), sps.coded_height());
        // DPB + the current picture + one spare, plus OUTPUT_HOLD for
        // exported frames still alive (their surfaces are leased).
        let count = ((sps.dpb_frames() + 2).min(18) + OUTPUT_HOLD) as c_uint;
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            let mut attrib = VAConfigAttrib {
                type_: VAConfigAttribRTFormat,
                value: VA_RT_FORMAT_YUV420,
            };
            let mut config = VA_INVALID_ID;
            self.display.check(
                (api.vaCreateConfig)(dpy, profile, VAEntrypointVLD, &mut attrib, 1, &mut config),
                "vaCreateConfig",
            )?;
            let mut surfaces = vec![VA_INVALID_SURFACE; count as usize];
            let status = (api.vaCreateSurfaces)(
                dpy,
                VA_RT_FORMAT_YUV420,
                w,
                h,
                surfaces.as_mut_ptr(),
                count,
                std::ptr::null_mut(),
                0,
            );
            if let Err(e) = self.display.check(status, "vaCreateSurfaces") {
                (api.vaDestroyConfig)(dpy, config);
                return Err(e);
            }
            let mut context = VA_INVALID_ID;
            let status = (api.vaCreateContext)(
                dpy,
                config,
                w as c_int,
                h as c_int,
                VA_PROGRESSIVE,
                surfaces.as_mut_ptr(),
                count as c_int,
                &mut context,
            );
            if let Err(e) = self.display.check(status, "vaCreateContext") {
                (api.vaDestroySurfaces)(dpy, surfaces.as_mut_ptr(), count as c_int);
                (api.vaDestroyConfig)(dpy, config);
                return Err(e);
            }
            log::info!(
                "VA-API H.264 session: {} {}x{} (coded {w}x{h}), {count} surfaces on {}",
                profile_name(profile),
                sps.cropped_width(),
                sps.cropped_height(),
                self.display.device_path
            );
            self.session = Some(Session {
                profile,
                config,
                context,
                surfaces,
                coded_width: w,
                coded_height: h,
                crop_left: sps.crop_left(),
                crop_top: sps.crop_top(),
                width: sps.cropped_width(),
                height: sps.cropped_height(),
                signal: sps.color_signal(),
                guess_space: sps.guess_color_space(),
                key,
            });
        }
        Ok(frames)
    }

    fn handle_slice(&mut self, raw: &[u8], pts_secs: f64, frames: &mut Vec<Decoded>) -> Result<()> {
        // Only the slice header is parsed: unescape a prefix, and the
        // whole unit only when the header runs past it.
        let nal = ParsedNal::new_prefix(raw, SLICE_HEADER_PREFIX)?;
        let (first_mb, pps_id) = SliceHeader::peek_pps_id(&nal.rbsp)?;
        let (sps, pps) = match self.lookup_pps(pps_id) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("dropping slice: {e}");
                return Ok(());
            }
        };
        let parse = |nal: &ParsedNal<'_>| {
            SliceHeader::parse(
                &nal.rbsp,
                nal.header.nal_unit_type,
                nal.header.nal_ref_idc,
                &sps,
                &pps,
            )
        };
        let sh = match parse(&nal) {
            Err(_) if nal.is_prefix() => parse(&ParsedNal::new(raw)?)?,
            r => r?,
        };

        if first_mb == 0 || self.current.is_none() {
            self.finish_picture(frames)?;
            self.start_picture(&sps, &pps, &sh, pts_secs, frames)?;
        }
        let Some(pic) = self.current.as_mut() else {
            return Ok(());
        };
        if pic.skip {
            return Ok(());
        }
        let mut ref_lists = self.dpb.ref_pic_lists(&pic.cur, &sh)?;
        let any_ref = self.dpb.references().find(|p| !p.non_existing).cloned();
        let mut missing = false;
        for list in ref_lists.iter_mut() {
            let fallback = list
                .iter()
                .flatten()
                .find(|p| !p.non_existing)
                .cloned()
                .or_else(|| any_ref.clone());
            for entry in list.iter_mut() {
                let bad = match entry {
                    None => true,
                    Some(p) => p.non_existing,
                };
                if bad {
                    missing = true;
                    *entry = fallback.clone();
                }
            }
        }
        // Leading pictures before a non-IDR start were skipped already. From
        // the recovery point on, an entry a list only names (and no block
        // uses) must not cost the picture, and with it the ones after it:
        // the fallback stands in, as after an IDR.
        if missing && any_ref.is_none() {
            log::debug!(
                "skipping picture with missing references (POC {})",
                pic.cur.poc()
            );
            pic.skip = true;
            return Ok(());
        }
        let bit_offset = 8 + sh.header_bit_size;
        pic.slices.push(PendingSlice {
            header: sh,
            data: raw.to_vec(),
            bit_offset,
            ref_lists,
        });
        Ok(())
    }

    fn start_picture(
        &mut self,
        sps: &Arc<Sps>,
        pps: &Arc<Pps>,
        sh: &SliceHeader,
        pts_secs: f64,
        frames: &mut Vec<Decoded>,
    ) -> Result<()> {
        let intra = sh.is_idr() || sh.slice_type.is_intra();
        let refresh = self.recovery_point.filter(|_| !intra);
        // 7.4.1: nal_ref_idc == 0 pictures are never references and leave
        // the POC / frame_num history alone (h264_dpb only updates
        // prev_poc_* and prev_ref_frame_num for references; the FrameNumOffset
        // wrap is detected the same by the next picture). Before a seek floor
        // they are not displayed either, so they need no decoding.
        let seek_skip =
            !self.need_keyframe && sh.nal_ref_idc == 0 && self.seek.skips_decode(pts_secs);
        if seek_skip {
            self.seek.note_skipped_decode();
        }
        if self.need_keyframe && !intra && refresh.is_none() || seek_skip {
            self.current = Some(PendingPicture {
                sps: Arc::clone(sps),
                pps: Arc::clone(pps),
                cur: CurrentPicture {
                    frame_num: sh.frame_num,
                    is_idr: false,
                    nal_ref_idc: sh.nal_ref_idc,
                    top_field_order_cnt: 0,
                    bottom_field_order_cnt: 0,
                    pic_order_cnt_msb: 0,
                    pic_order_cnt_lsb: 0,
                    frame_num_offset: 0,
                    marking: Default::default(),
                },
                pts_secs,
                slices: Vec::new(),
                skip: true,
            });
            return Ok(());
        }
        frames.extend(self.ensure_session(sps)?);
        if sh.is_idr() || sh.has_mmco5() {
            self.recovery_poc = None;
        }
        let (cur, out) = self.dpb.begin_picture(sps, sh)?;
        for p in out {
            self.output(p, frames)?;
        }
        let mut skip = false;
        if let Some(count) = refresh.filter(|_| self.need_keyframe) {
            self.need_keyframe = false;
            self.refresh = Some(Refresh {
                began: cur.frame_num,
                count,
                shown_from: f64::INFINITY,
            });
            // Whatever is on it: nothing made from it is shown.
            let surface = self.free_surface()?;
            self.dpb.stand_in(surface, &cur);
        } else if self.need_keyframe {
            self.need_keyframe = false;
            // (An MMCO 5 makes this picture POC 0 when it is done, and what
            // follows counts from there: nothing leads it.)
            if !sh.is_idr() && !sh.has_mmco5() {
                self.recovery_poc = Some(cur.poc());
            }
        } else if self.recovery_poc.is_some_and(|k| cur.poc() < k) {
            log::debug!(
                "dropping leading picture POC {} before recovery point",
                cur.poc()
            );
            skip = true;
        }
        if let Some(refresh) = self.refresh.as_mut() {
            let most = sps.max_frame_num();
            let gone = (cur.frame_num + most - refresh.began) % most;
            let mended = intra || cur.is_reference() && gone >= refresh.count;
            if mended && refresh.shown_from.is_infinite() {
                refresh.shown_from = pts_secs;
            }
        }
        self.current = Some(PendingPicture {
            sps: Arc::clone(sps),
            pps: Arc::clone(pps),
            cur,
            pts_secs,
            slices: Vec::new(),
            skip,
        });
        Ok(())
    }

    /// A surface no picture is on that is still needed.
    fn free_surface(&mut self) -> Result<VASurfaceID> {
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session for picture"))?;
        let in_use: Vec<u32> = self.dpb.ids_in_use().collect();
        self.zc
            .pick_free(&session.surfaces, |s| in_use.contains(&s))
            .ok_or_else(|| hw_err("no free VA surface (DPB larger than the surface pool)"))
    }

    fn finish_picture(&mut self, frames: &mut Vec<Decoded>) -> Result<()> {
        let Some(pic) = self.current.take() else {
            return Ok(());
        };
        if pic.skip || pic.slices.is_empty() {
            return Ok(());
        }
        let surface = self.free_surface()?;
        if self.seek_held.as_ref().is_some_and(|h| h.id == surface) {
            self.seek_held = None;
        }
        self.submit(&pic, surface)?;
        let out = self.dpb.end_picture(pic.cur, surface, pic.pts_secs);
        for p in out {
            self.output(p, frames)?;
        }
        Ok(())
    }

    /// Output a picture bumped from the DPB, unless the seek floor says
    /// nobody will display it (then skip the sync / export / readback).
    fn output(&mut self, pic: DpbPicture, frames: &mut Vec<Decoded>) -> Result<()> {
        if self.refresh.is_some_and(|r| pic.pts_secs < r.shown_from) {
            return Ok(());
        }
        if !self.seek.should_emit(pic.pts_secs) {
            self.seek.note_skipped_export();
            self.seek_held = Some(pic);
            return Ok(());
        }
        self.seek_held = None;
        self.seek.note_emitted(pic.pts_secs);
        frames.push(self.emit(&pic)?);
        Ok(())
    }

    fn va_picture(p: &DpbPicture) -> VAPictureH264 {
        let flags = match p.reference {
            Reference::ShortTerm => VA_PICTURE_H264_SHORT_TERM_REFERENCE,
            Reference::LongTerm => VA_PICTURE_H264_LONG_TERM_REFERENCE,
            Reference::None => 0,
        };
        VAPictureH264 {
            picture_id: p.id,
            frame_idx: if p.reference == Reference::LongTerm {
                p.long_term_frame_idx
            } else {
                p.frame_num
            },
            flags,
            TopFieldOrderCnt: p.top_field_order_cnt,
            BottomFieldOrderCnt: p.bottom_field_order_cnt,
            va_reserved: [0; 4],
        }
    }

    fn build_picture_params(
        &self,
        pic: &PendingPicture,
        surface: VASurfaceID,
    ) -> VAPictureParameterBufferH264 {
        let (sps, pps, cur) = (&pic.sps, &pic.pps, &pic.cur);
        let mut pp: VAPictureParameterBufferH264 = ffi::zeroed();
        pp.CurrPic = VAPictureH264 {
            picture_id: surface,
            frame_idx: cur.frame_num,
            flags: if cur.is_reference() {
                if cur.marking.long_term_reference_flag
                    || cur.marking.mmcos.iter().any(|m| m.op == 6)
                {
                    VA_PICTURE_H264_LONG_TERM_REFERENCE
                } else {
                    VA_PICTURE_H264_SHORT_TERM_REFERENCE
                }
            } else {
                0
            },
            TopFieldOrderCnt: cur.top_field_order_cnt,
            BottomFieldOrderCnt: cur.bottom_field_order_cnt,
            va_reserved: [0; 4],
        };
        pp.ReferenceFrames = [VAPictureH264::INVALID; 16];
        for (slot, r) in pp.ReferenceFrames.iter_mut().zip(
            self.dpb
                .references()
                .filter(|p| !p.non_existing && p.id != NON_EXISTING),
        ) {
            *slot = Self::va_picture(r);
        }
        pp.picture_width_in_mbs_minus1 = sps.pic_width_in_mbs_minus1 as u16;
        pp.picture_height_in_mbs_minus1 = (sps.frame_height_in_mbs() - 1) as u16;
        pp.bit_depth_luma_minus8 = sps.bit_depth_luma_minus8 as u8;
        pp.bit_depth_chroma_minus8 = sps.bit_depth_chroma_minus8 as u8;
        pp.num_ref_frames = sps.max_num_ref_frames as u8;
        use seq_bits::*;
        pp.seq_fields = (sps.chroma_format_idc & 3) << CHROMA_FORMAT_IDC
            | (sps.separate_colour_plane_flag as u32) << RESIDUAL_COLOUR_TRANSFORM_FLAG
            | (sps.gaps_in_frame_num_value_allowed_flag as u32)
                << GAPS_IN_FRAME_NUM_VALUE_ALLOWED_FLAG
            | (sps.frame_mbs_only_flag as u32) << FRAME_MBS_ONLY_FLAG
            | (sps.mb_adaptive_frame_field_flag as u32) << MB_ADAPTIVE_FRAME_FIELD_FLAG
            | (sps.direct_8x8_inference_flag as u32) << DIRECT_8X8_INFERENCE_FLAG
            | ((sps.level_idc >= 31) as u32) << MIN_LUMA_BI_PRED_SIZE8X8
            | (sps.log2_max_frame_num_minus4 & 0xf) << LOG2_MAX_FRAME_NUM_MINUS4
            | (sps.pic_order_cnt_type & 3) << PIC_ORDER_CNT_TYPE
            | (sps.log2_max_pic_order_cnt_lsb_minus4 & 0xf) << LOG2_MAX_PIC_ORDER_CNT_LSB_MINUS4
            | (sps.delta_pic_order_always_zero_flag as u32) << DELTA_PIC_ORDER_ALWAYS_ZERO_FLAG;
        pp.num_slice_groups_minus1 = pps.num_slice_groups_minus1 as u8;
        pp.slice_group_map_type = pps.slice_group_map_type as u8;
        pp.slice_group_change_rate_minus1 = pps.slice_group_change_rate_minus1 as u16;
        pp.pic_init_qp_minus26 = pps.pic_init_qp_minus26 as i8;
        pp.pic_init_qs_minus26 = pps.pic_init_qs_minus26 as i8;
        pp.chroma_qp_index_offset = pps.chroma_qp_index_offset as i8;
        pp.second_chroma_qp_index_offset = pps.second_chroma_qp_index_offset as i8;
        use pic_bits::*;
        pp.pic_fields = (pps.entropy_coding_mode_flag as u32) << ENTROPY_CODING_MODE_FLAG
            | (pps.weighted_pred_flag as u32) << WEIGHTED_PRED_FLAG
            | (pps.weighted_bipred_idc & 3) << WEIGHTED_BIPRED_IDC
            | (pps.transform_8x8_mode_flag as u32) << TRANSFORM_8X8_MODE_FLAG
            | (pic.slices[0].header.field_pic_flag as u32) << FIELD_PIC_FLAG
            | (pps.constrained_intra_pred_flag as u32) << CONSTRAINED_INTRA_PRED_FLAG
            | (pps.bottom_field_pic_order_in_frame_present_flag as u32) << PIC_ORDER_PRESENT_FLAG
            | (pps.deblocking_filter_control_present_flag as u32)
                << DEBLOCKING_FILTER_CONTROL_PRESENT_FLAG
            | (pps.redundant_pic_cnt_present_flag as u32) << REDUNDANT_PIC_CNT_PRESENT_FLAG
            | (cur.is_reference() as u32) << REFERENCE_PIC_FLAG;
        pp.frame_num = cur.frame_num as u16;
        pp
    }

    fn build_iq_matrix(pps: &Pps) -> VAIQMatrixBufferH264 {
        let mut iq: VAIQMatrixBufferH264 = ffi::zeroed();
        // va.h: VAIQMatrixBufferH264 lists are in raster scan order; the
        // parser keeps them in coded (zig-zag) order.
        for (i, list) in iq.ScalingList4x4.iter_mut().enumerate() {
            *list = pps.scaling_lists.raster_4x4(i);
        }
        // 8x8 lists: Intra Y and Inter Y (4:2:0 has no chroma 8x8 lists).
        iq.ScalingList8x8[0] = pps.scaling_lists.raster_8x8(0);
        iq.ScalingList8x8[1] = pps.scaling_lists.raster_8x8(1);
        iq
    }

    fn build_slice_params(slice: &PendingSlice) -> VASliceParameterBufferH264 {
        let sh = &slice.header;
        let mut sp: VASliceParameterBufferH264 = ffi::zeroed();
        sp.slice_data_size = slice.data.len() as u32;
        sp.slice_data_offset = 0;
        sp.slice_data_flag = VA_SLICE_DATA_FLAG_ALL;
        sp.slice_data_bit_offset = slice.bit_offset as u16;
        sp.first_mb_in_slice = sh.first_mb_in_slice as u16;
        sp.slice_type = sh.slice_type.raw();
        sp.direct_spatial_mv_pred_flag = sh.direct_spatial_mv_pred_flag as u8;
        sp.num_ref_idx_l0_active_minus1 = if sh.slice_type.is_intra() {
            0
        } else {
            sh.num_ref_idx_l0_active_minus1 as u8
        };
        sp.num_ref_idx_l1_active_minus1 = if sh.slice_type.is_b() {
            sh.num_ref_idx_l1_active_minus1 as u8
        } else {
            0
        };
        sp.cabac_init_idc = sh.cabac_init_idc as u8;
        sp.slice_qp_delta = sh.slice_qp_delta as i8;
        sp.disable_deblocking_filter_idc = sh.disable_deblocking_filter_idc as u8;
        sp.slice_alpha_c0_offset_div2 = sh.slice_alpha_c0_offset_div2 as i8;
        sp.slice_beta_offset_div2 = sh.slice_beta_offset_div2 as i8;
        sp.RefPicList0 = [VAPictureH264::INVALID; 32];
        sp.RefPicList1 = [VAPictureH264::INVALID; 32];
        for (dst, src) in [
            (&mut sp.RefPicList0, &slice.ref_lists[0]),
            (&mut sp.RefPicList1, &slice.ref_lists[1]),
        ] {
            for (d, s) in dst.iter_mut().zip(src.iter()) {
                if let Some(p) = s {
                    *d = Self::va_picture(p);
                }
            }
        }
        match &sh.pred_weight_table {
            Some(t) => {
                sp.luma_log2_weight_denom = t.luma_log2_weight_denom as u8;
                sp.chroma_log2_weight_denom = t.chroma_log2_weight_denom as u8;
                sp.luma_weight_l0_flag = t.luma_weight_flag[0] as u8;
                sp.chroma_weight_l0_flag = t.chroma_weight_flag[0] as u8;
                sp.luma_weight_l1_flag = t.luma_weight_flag[1] as u8;
                sp.chroma_weight_l1_flag = t.chroma_weight_flag[1] as u8;
                for i in 0..t.luma_weight[0].len().min(32) {
                    sp.luma_weight_l0[i] = t.luma_weight[0][i];
                    sp.luma_offset_l0[i] = t.luma_offset[0][i];
                    sp.chroma_weight_l0[i] = t.chroma_weight[0][i];
                    sp.chroma_offset_l0[i] = t.chroma_offset[0][i];
                }
                for i in 0..t.luma_weight[1].len().min(32) {
                    sp.luma_weight_l1[i] = t.luma_weight[1][i];
                    sp.luma_offset_l1[i] = t.luma_offset[1][i];
                    sp.chroma_weight_l1[i] = t.chroma_weight[1][i];
                    sp.chroma_offset_l1[i] = t.chroma_offset[1][i];
                }
            }
            None => {
                sp.luma_weight_l0 = [1; 32];
                sp.luma_weight_l1 = [1; 32];
                sp.chroma_weight_l0 = [[1; 2]; 32];
                sp.chroma_weight_l1 = [[1; 2]; 32];
            }
        }
        sp
    }

    fn create_buffer<T>(
        &self,
        context: VAContextID,
        ty: VABufferType,
        data: &[T],
    ) -> Result<VABufferID> {
        self.display.create_buffer(context, ty, data)
    }

    fn submit(&self, pic: &PendingPicture, surface: VASurfaceID) -> Result<()> {
        let context = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?
            .context;
        let mut buffers: Vec<VABufferID> = Vec::new();
        let result = (|| -> Result<()> {
            let api = self.api();
            let dpy = self.dpy();
            let pp = [self.build_picture_params(pic, surface)];
            let iq = [Self::build_iq_matrix(&pic.pps)];
            buffers.push(self.create_buffer(context, VAPictureParameterBufferType, &pp)?);
            buffers.push(self.create_buffer(context, VAIQMatrixBufferType, &iq)?);
            let mut slice_bufs = Vec::with_capacity(pic.slices.len());
            for slice in &pic.slices {
                let sp = [Self::build_slice_params(slice)];
                let p = self.create_buffer(context, VASliceParameterBufferType, &sp)?;
                buffers.push(p);
                let d = self.create_buffer(context, VASliceDataBufferType, &slice.data[..])?;
                buffers.push(d);
                slice_bufs.push([p, d]);
            }
            unsafe {
                self.display.check(
                    (api.vaBeginPicture)(dpy, context, surface),
                    "vaBeginPicture",
                )?;
                let mut head = [buffers[0], buffers[1]];
                let mut status = (api.vaRenderPicture)(dpy, context, head.as_mut_ptr(), 2);
                for sb in slice_bufs.iter_mut() {
                    if status != VA_STATUS_SUCCESS {
                        break;
                    }
                    status = (api.vaRenderPicture)(dpy, context, sb.as_mut_ptr(), 2);
                }
                // vaEndPicture must follow vaBeginPicture even after a failed render.
                let end = (api.vaEndPicture)(dpy, context);
                self.display.check(status, "vaRenderPicture")?;
                self.display.check(end, "vaEndPicture")?;
            }
            Ok(())
        })();
        unsafe {
            for b in buffers {
                (self.api().vaDestroyBuffer)(self.dpy(), b);
            }
        }
        result
    }

    /// Output `pic` as a DMA-BUF (during `decode_dmabuf`) or a CPU copy.
    /// Exports carry the cropped size and the crop's top-left corner.
    fn emit(&mut self, pic: &DpbPicture) -> Result<Decoded> {
        if self.zc.active {
            let s = self
                .session
                .as_ref()
                .ok_or_else(|| hw_err("no VA session"))?;
            let info = ExportInfo {
                display_width: s.width,
                display_height: s.height,
                pts_secs: pic.pts_secs,
                format: PixelFormat::Nv12,
                color: self.picture_color(s),
                crop_origin: (s.crop_left, s.crop_top),
                chroma_location: crate::ChromaLocation::default(),
            };
            return Ok(Decoded::DmaBuf(self.zc.export(
                &self.display,
                pic.id,
                info,
            )?));
        }
        self.read_frame(pic).map(Decoded::Frame)
    }

    /// Sync `pic`'s surface and copy it out as an NV12 [`VideoFrame`],
    /// timing the readback paths on the first frames (see [`ReadbackTrial`]).
    fn read_frame(&mut self, pic: &DpbPicture) -> Result<VideoFrame> {
        let surface = pic.id;
        let dpy = self.dpy();
        let api = self.display.api.clone();
        unsafe {
            self.display
                .check((api.vaSyncSurface)(dpy, surface), "vaSyncSurface")?;
        }
        let path = self.trial.next().unwrap_or(self.readback);
        if path == Readback::GetImage && self.trial.next().is_some() {
            // Creating the image is a one-time cost, not the path's.
            if let Err(e) = self.ensure_nv12_image() {
                log::info!("vaCreateImage failed ({e}), keeping vaDeriveImage");
                self.trial.stop();
                self.readback = Readback::Derive;
                return self.read_derived_or_copied(surface, pic.pts_secs);
            }
        }
        let started = Instant::now();
        let frame = match path {
            Readback::Derive => match self.derive_frame(surface, pic.pts_secs)? {
                Some(frame) => frame,
                None => {
                    self.trial.stop();
                    self.readback = Readback::GetImage;
                    return self.get_image_frame(surface, pic.pts_secs);
                }
            },
            Readback::GetImage => match self.get_image_frame(surface, pic.pts_secs) {
                Ok(frame) => frame,
                Err(e) if self.trial.next().is_some() => {
                    // Mid-trial: derive already worked, keep it.
                    log::info!("vaGetImage failed ({e}), keeping vaDeriveImage");
                    self.trial.stop();
                    self.readback = Readback::Derive;
                    return self.read_derived_or_copied(surface, pic.pts_secs);
                }
                Err(e) => return Err(e),
            },
        };
        self.readback = path;
        if let Some(keep) = self.trial.record(path, started.elapsed()) {
            let (derive, get_image) = self.trial.medians();
            log::info!(
                "VA readback: vaDeriveImage {:.2} ms, vaGetImage {:.2} ms per frame: keeping {}",
                derive.as_secs_f64() * 1e3,
                get_image.as_secs_f64() * 1e3,
                match keep {
                    Readback::Derive => "vaDeriveImage",
                    Readback::GetImage => "vaGetImage",
                }
            );
            self.readback = keep;
        }
        Ok(frame)
    }

    /// Read back through `vaDeriveImage`, or `vaGetImage` for good if the
    /// driver cannot derive an NV12 image.
    fn read_derived_or_copied(
        &mut self,
        surface: VASurfaceID,
        pts_secs: f64,
    ) -> Result<VideoFrame> {
        if let Some(frame) = self.derive_frame(surface, pts_secs)? {
            return Ok(frame);
        }
        self.readback = Readback::GetImage;
        self.get_image_frame(surface, pts_secs)
    }

    /// Map `surface` with `vaDeriveImage` and copy it out; `Ok(None)` when
    /// the driver cannot derive an NV12 image (logged once per decoder:
    /// the caller then moves to `vaGetImage`).
    fn derive_frame(&mut self, surface: VASurfaceID, pts_secs: f64) -> Result<Option<VideoFrame>> {
        let dpy = self.dpy();
        let api = self.display.api.clone();
        let mut image = VAImage::default();
        let status = unsafe { (api.vaDeriveImage)(dpy, surface, &mut image) };
        if status == VA_STATUS_SUCCESS && image.format.fourcc == VA_FOURCC_NV12 {
            let frame = self.copy_image(&image, pts_secs);
            unsafe {
                (api.vaDestroyImage)(dpy, image.image_id);
            }
            return frame.map(Some);
        }
        if status == VA_STATUS_SUCCESS {
            unsafe {
                (api.vaDestroyImage)(dpy, image.image_id);
            }
            log::info!(
                "vaDeriveImage gave fourcc {:#x}, using vaGetImage",
                image.format.fourcc
            );
        } else {
            log::info!("vaDeriveImage unsupported (VAStatus {status:#x}), using vaGetImage");
        }
        Ok(None)
    }

    /// The session's NV12 image for `vaGetImage`, created on first use.
    fn ensure_nv12_image(&mut self) -> Result<VAImage> {
        if let Some(img) = self.nv12_image {
            return Ok(img);
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?;
        let dpy = self.dpy();
        let api = self.display.api.clone();
        let mut format = self.display.nv12_format();
        let mut image = VAImage::default();
        unsafe {
            self.display.check(
                (api.vaCreateImage)(
                    dpy,
                    &mut format,
                    session.coded_width as c_int,
                    session.coded_height as c_int,
                    &mut image,
                ),
                "vaCreateImage",
            )?;
        }
        self.nv12_image = Some(image);
        Ok(image)
    }

    /// Copy `surface` into the session image with `vaGetImage`, then out.
    fn get_image_frame(&mut self, surface: VASurfaceID, pts_secs: f64) -> Result<VideoFrame> {
        let image = self.ensure_nv12_image()?;
        let dpy = self.dpy();
        let api = self.display.api.clone();
        unsafe {
            self.display.check(
                (api.vaGetImage)(
                    dpy,
                    surface,
                    0,
                    0,
                    image.width as c_uint,
                    image.height as c_uint,
                    image.image_id,
                ),
                "vaGetImage",
            )?;
        }
        self.copy_image(&image, pts_secs)
    }

    fn copy_image(&self, image: &VAImage, pts_secs: f64) -> Result<VideoFrame> {
        let s = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?;
        if image.num_planes < 2 {
            return Err(hw_err(format!(
                "NV12 image has {} planes",
                image.num_planes
            )));
        }
        let (w, h) = (s.width as usize, s.height as usize);
        let (cl, ct) = (s.crop_left as usize & !1, s.crop_top as usize & !1);
        let (yp, uvp) = (image.pitches[0] as usize, image.pitches[1] as usize);
        let (yo, uvo) = (image.offsets[0] as usize, image.offsets[1] as usize);
        let uv_w = w.div_ceil(2) * 2;
        let uv_h = h.div_ceil(2);
        let size = image.data_size as usize;
        let y_end = yo + (ct + h - 1) * yp + cl + w;
        let uv_end = uvo + (ct / 2 + uv_h - 1) * uvp + cl + uv_w;
        if (cl + w) > yp || (cl + uv_w) > uvp || y_end > size || uv_end > size {
            return Err(hw_err(format!(
                "VA image layout too small: pitches {yp}/{uvp}, offsets {yo}/{uvo}, size {size} for {w}x{h}"
            )));
        }
        let api = self.api();
        let dpy = self.dpy();
        let mut ptr: *mut c_void = std::ptr::null_mut();
        unsafe {
            self.display
                .check((api.vaMapBuffer)(dpy, image.buf, &mut ptr), "vaMapBuffer")?;
        }
        if ptr.is_null() {
            unsafe {
                (api.vaUnmapBuffer)(dpy, image.buf);
            }
            return Err(hw_err("vaMapBuffer returned a null pointer"));
        }
        // SAFETY: the driver mapped `data_size` bytes at `ptr` until unmap;
        // every row read below was bounds-checked against data_size.
        let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, size) };
        let y_plane = copy_plane(&data[yo + ct * yp + cl..], yp, h, w);
        let uv_plane = copy_plane(&data[uvo + ct / 2 * uvp + cl..], uvp, uv_h, uv_w);
        unsafe {
            (api.vaUnmapBuffer)(dpy, image.buf);
        }
        Ok(zerocopy::video_frame(
            s.width,
            s.height,
            pts_secs,
            PixelFormat::Nv12,
            &self.picture_color(s),
            y_plane,
            w as u32,
            uv_plane,
            uv_w as u32,
        ))
    }

    /// Colour description of pictures decoded in session `s`: the SPS's
    /// VUI and SEI HDR metadata over the track's values.
    fn picture_color(&self, s: &Session) -> PictureColor {
        ColorSignal {
            hdr_metadata: self.light.metadata,
            ..s.signal
        }
        .or(&self.track_signal)
        .resolve(s.guess_space)
    }

    /// Take what an SEI NAL unit (header + EBSP) says of the stream's light
    /// and of where it can be entered.
    fn handle_sei(&mut self, raw: &[u8]) {
        self.light.take_sei(&raw[1..]);
        self.recovery_point = recovery_frame_cnt(&raw[1..]).or(self.recovery_point);
    }

    /// Whether frames are read back with `vaDeriveImage` (false once the
    /// driver forced the `vaCreateImage` + `vaGetImage` copy path, or the
    /// first frames found that copy faster; during that trial, the path
    /// the last frame used).
    pub fn uses_derive_image(&self) -> bool {
        self.readback == Readback::Derive
    }

    /// Always read back through `vaGetImage` (test hook for the fallback).
    #[cfg(test)]
    pub(crate) fn force_get_image(&mut self) {
        self.trial.stop();
        self.readback = Readback::GetImage;
    }

    /// The VA profile in use, once the first SPS configured a session.
    pub fn active_profile(&self) -> Option<String> {
        self.session.as_ref().map(|s| profile_name(s.profile))
    }
}

impl VideoDecoder for VaapiH264Decoder {
    fn name(&self) -> &str {
        &self.name
    }

    /// Decode one packet. Packets must hold whole access units (MP4/MKV
    /// samples, or Annex B access units when the track has no `avcC`).
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.decode_packet(packet).map(zerocopy::into_frames)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.drain().map(zerocopy::into_frames)
    }

    fn reset(&mut self) -> Result<()> {
        self.current = None;
        self.dpb.clear();
        self.need_keyframe = true;
        self.recovery_poc = None;
        self.refresh = None;
        self.seek.set(None);
        self.seek_held = None;
        Ok(())
    }

    /// Its pictures come once the stream has mended itself.
    fn refreshing(&self) -> bool {
        self.refresh.is_some_and(|r| r.shown_from.is_infinite())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek.set(floor_secs);
        if floor_secs.is_none() {
            self.seek_held = None;
        }
    }

    fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.zc.support == ExportSupport::Unsupported {
            return Ok(None);
        }
        self.zc.active = true;
        let out = self.decode_packet(packet);
        self.zc.active = false;
        out.map(|o| Some(zerocopy::into_dmabufs(o)))
    }

    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.zc.support == ExportSupport::Unsupported {
            return Ok(None);
        }
        self.zc.active = true;
        let out = self.drain();
        self.zc.active = false;
        out.map(|o| Some(zerocopy::into_dmabufs(o)))
    }
}

impl VaapiH264Decoder {
    fn decode_packet(&mut self, packet: &Packet) -> Result<Vec<Decoded>> {
        let mut frames = Vec::new();
        let nals = packet_nals(&packet.data, self.nal_length_size)?;
        self.recovery_point = None;
        for raw in nals {
            let header = match bitstream::NalHeader::parse(raw) {
                Ok(h) => h,
                Err(e) => {
                    log::warn!("skipping NAL unit: {e}");
                    continue;
                }
            };
            match header.nal_unit_type {
                NAL_SPS | NAL_PPS => {
                    self.finish_picture(&mut frames)?;
                    if let Err(e) = self.handle_parameter_set(raw) {
                        log::warn!("ignoring parameter set: {e}");
                    }
                }
                NAL_SLICE | NAL_SLICE_IDR => {
                    if let Err(e) = self.handle_slice(raw, packet.pts_secs, &mut frames) {
                        if matches!(e, PlayerError::UnsupportedCodec(_) | PlayerError::HwDec(_)) {
                            return Err(e);
                        }
                        log::warn!("dropping corrupt slice: {e}");
                    }
                }
                NAL_SLICE_DPA..=4 => log::warn!("data-partitioned slices are not supported"),
                NAL_SEI => self.handle_sei(raw),
                NAL_END_SEQUENCE | NAL_END_STREAM => self.finish_picture(&mut frames)?,
                _ => {}
            }
        }
        // Each packet is an access unit: submit its picture now.
        self.finish_picture(&mut frames)?;
        Ok(frames)
    }

    /// End of stream: submit the pending picture and output the DPB.
    fn drain(&mut self) -> Result<Vec<Decoded>> {
        let mut frames = Vec::new();
        self.finish_picture(&mut frames)?;
        let mut rest = self.dpb.flush();
        if let Some(refresh) = self.refresh.take() {
            rest.retain(|p| !(p.pts_secs < refresh.shown_from));
        }
        // A seek past the last picture: the newest withheld one is all
        // there is to show (its surface was not reused since).
        if let Some(held) = self.seek_held.take().filter(|_| rest.is_empty()) {
            frames.push(self.emit(&held)?);
        }
        for pic in rest {
            frames.push(self.emit(&pic)?);
        }
        self.seek.set(None);
        self.need_keyframe = true;
        self.recovery_poc = None;
        Ok(frames)
    }
}

impl Drop for VaapiH264Decoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

#[cfg(test)]
impl SeekFloor {
    /// (non-reference pictures not decoded, pictures not exported) so far.
    pub(super) fn skipped(&self) -> (u32, u32) {
        (self.skipped_decodes, self.skipped_exports)
    }
}

/// Seek-floor tests shared by the H.264 and HEVC decoders: a clip encoded
/// by `ffmpeg` into Matroska (real presentation timestamps), decoded with
/// and without [`VideoDecoder::set_seek_floor`].
#[cfg(test)]
pub(super) mod seek_tests {
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::{Packet, TrackKind};

    pub(in crate::hwdec) fn skip(why: &str) {
        let required = std::env::var("VEYLO_REQUIRE_VAAPI").is_ok_and(|v| v == "1");
        assert!(!required, "VA-API test required but unavailable: {why}");
        eprintln!("skipping VA-API seek test: {why}");
    }

    struct TempFile(PathBuf);

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Encode 2 s of 320x240 testsrc2 at 30 fps (one 60-frame GOP) with
    /// `codec_args` into Matroska; returns its video track and packets.
    fn encode_mkv(codec_args: &[&str]) -> Option<(VideoTrackInfo, Vec<Packet>)> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("veylo-hwdec-seek-{}-{n}.mkv", std::process::id()));
        let file = TempFile(path);
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=320x240:rate=30", "-t", "2"])
            .args(["-pix_fmt", "yuv420p"])
            .args(codec_args)
            .arg(&file.0)
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                skip(&format!(
                    "ffmpeg could not encode: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ));
                return None;
            }
            Err(e) => {
                skip(&format!("ffmpeg not found: {e}"));
                return None;
            }
        }
        let mut demux = crate::demux::open_file(&file.0).expect("open mkv");
        let track = demux.info().video.clone().expect("video track");
        let mut packets = Vec::new();
        while let Some(p) = demux.next_packet().expect("demux") {
            if p.kind == TrackKind::Video {
                packets.push(p);
            }
        }
        Some((track, packets))
    }

    /// Visible luma + chroma bytes of an NV12 / P010 frame.
    fn visible_bytes(f: &VideoFrame) -> Vec<u8> {
        let bps = if f.format == PixelFormat::P010 { 2 } else { 1 };
        let mut v = Vec::with_capacity(f.y_plane.len() + f.uv_plane.len());
        let y_row = f.width as usize * bps;
        for row in f.y_plane.chunks(f.y_stride as usize) {
            v.extend_from_slice(&row[..y_row]);
        }
        let uv_row = f.width.div_ceil(2) as usize * 2 * bps;
        for row in f.uv_plane.chunks(f.uv_stride as usize) {
            v.extend_from_slice(&row[..uv_row]);
        }
        v
    }

    fn decode_all<D: VideoDecoder>(
        dec: &mut D,
        packets: &[Packet],
        skipped: impl Fn(&D) -> (u32, u32),
    ) -> (Vec<VideoFrame>, (u32, u32)) {
        let mut frames = Vec::new();
        let mut most = (0, 0);
        for p in packets {
            frames.extend(dec.decode(p).expect("decode"));
            let s = skipped(dec);
            most = (most.0.max(s.0), most.1.max(s.1));
        }
        frames.extend(dec.flush().expect("flush"));
        (frames, most)
    }

    fn find(frames: &[VideoFrame], pts: f64) -> Option<&VideoFrame> {
        frames.iter().find(|f| (f.pts_secs - pts).abs() < 1e-6)
    }

    /// Decode the clip in full, then again with a seek floor in the middle
    /// of its GOP: pre-floor non-reference pictures must be skipped,
    /// pre-floor output withheld, and every displayed picture (the one at
    /// the floor first) bit-identical to the full decode. A floor past the
    /// end must still show the last picture.
    pub(in crate::hwdec) fn check_seek_floor<D: VideoDecoder>(
        label: &str,
        codec_args: &[&str],
        open: impl Fn(&VideoTrackInfo) -> Result<D>,
        skipped: impl Fn(&D) -> (u32, u32) + Copy,
        expect_skipped_decodes: bool,
    ) {
        let Some((track, packets)) = encode_mkv(codec_args) else {
            return;
        };
        let mut full_dec = match open(&track) {
            Ok(d) => d,
            Err(e) => {
                skip(&format!("{label}: cannot open decoder: {e}"));
                return;
            }
        };
        let (full, _) = decode_all(&mut full_dec, &packets, skipped);
        assert_eq!(
            full.len(),
            packets.len(),
            "{label}: full decode frame count"
        );
        let target = full[45].pts_secs;

        let mut dec = open(&track).expect("second decoder");
        dec.set_seek_floor(Some(target));
        let (got, (decodes, exports)) = decode_all(&mut dec, &packets, skipped);
        eprintln!(
            "{label}: floor {target:.3} s: {decodes} pictures not decoded, {exports} not exported, {} of {} output",
            got.len(),
            full.len()
        );
        if expect_skipped_decodes {
            assert!(decodes > 0, "{label}: no non-reference picture skipped");
        }
        assert!(exports > 0, "{label}: no pre-floor export skipped");
        assert!(
            got.iter()
                .all(|f| f.pts_secs + SEEK_EMIT_MARGIN_SECS >= target),
            "{label}: pre-floor picture exported"
        );
        let first = got.first().expect("frames after the floor").pts_secs;
        assert!(first <= target, "{label}: first output {first} after floor");
        // Pictures just before the floor may be skipped non-references;
        // from the skip margin on, every picture is shown.
        for want in full
            .iter()
            .filter(|f| f.pts_secs + SEEK_SKIP_MARGIN_SECS >= target)
        {
            assert!(
                find(&got, want.pts_secs).is_some(),
                "{label}: picture at {:.3} s missing",
                want.pts_secs
            );
        }
        assert!(
            got.windows(2).all(|w| w[0].pts_secs < w[1].pts_secs),
            "{label}: output order"
        );
        for g in &got {
            let want = find(&full, g.pts_secs).expect("picture in the full decode");
            assert!(
                visible_bytes(g) == visible_bytes(want),
                "{label}: picture at {:.3} s differs from the full decode",
                g.pts_secs
            );
        }
        assert!(
            find(&got, target).is_some(),
            "{label}: target picture missing"
        );

        // Seeking past the end: only what the end-of-stream flush holds
        // is exported, and the last of it is the last picture.
        let mut dec = open(&track).expect("third decoder");
        dec.set_seek_floor(Some(1000.0));
        let (got, _) = decode_all(&mut dec, &packets, skipped);
        let last = full.last().unwrap();
        assert!(
            (1..=8).contains(&got.len()),
            "{label}: past-end seek output {} pictures",
            got.len()
        );
        let shown = got.last().unwrap();
        assert!(
            (shown.pts_secs - last.pts_secs).abs() < 1e-6
                && visible_bytes(shown) == visible_bytes(last),
            "{label}: past-end seek must show the last picture"
        );
    }

    #[test]
    fn seek_floor_margins() {
        let mut s = SeekFloor::default();
        assert!(!s.skips_decode(0.0) && s.should_emit(0.0));
        s.set(Some(10.0));
        assert!(s.skips_decode(9.94));
        assert!(!s.skips_decode(9.96));
        assert!(!s.should_emit(9.84));
        assert!(s.should_emit(9.86));
        assert!(s.should_emit(10.5));
        // Output before the floor leaves the hint; reaching it clears it.
        s.note_emitted(9.9);
        assert!(!s.should_emit(9.0));
        s.note_emitted(10.0);
        assert!(s.should_emit(0.0) && !s.skips_decode(0.0));
        s.set(Some(f64::NAN));
        assert!(s.should_emit(0.0) && !s.skips_decode(0.0));
    }

    /// Broadcast TS and many Blu-ray remuxes start their GOPs with an I
    /// picture that is no IDR: a decode from there shows every picture,
    /// though the first lists still name ones from before it.
    #[test]
    fn h264_decodes_every_picture_from_a_non_idr_intra_picture() {
        let Some((track, packets)) = encode_mkv(&[
            "-vf",
            "negate=enable='gte(n,30)'",
            "-c:v",
            "libx264",
            "-x264-params",
            // The cut to the negative leaves nothing worth predicting
            // from before it, so no block really uses those pictures.
            "bframes=0:ref=4:keyint=infinite:min-keyint=1000:scenecut=80:weightp=0",
        ]) else {
            return;
        };
        let mut dec = match VaapiH264Decoder::new(&track) {
            Ok(d) => d,
            Err(e) => {
                skip(&format!("cannot open decoder: {e}"));
                return;
            }
        };
        let (full, _) = decode_all(&mut dec, &packets, |_| (0, 0));
        assert_eq!(full.len(), 60);
        dec.reset().expect("reset");
        let (got, _) = decode_all(&mut dec, &packets[30..], |_| (0, 0));
        assert_eq!(got.len(), 30, "pictures from the I picture on");
        for (g, want) in got.iter().zip(&full[30..]) {
            assert!(
                visible_bytes(g) == visible_bytes(want),
                "picture at {:.3} s differs from the full decode",
                g.pts_secs
            );
        }
    }

    #[test]
    fn h264_seek_floor_skips_non_ref_b_frames() {
        check_seek_floor(
            "h264-b-pyramid",
            &[
                "-c:v",
                "libx264",
                "-x264-params",
                "bframes=3:b-pyramid=normal:ref=4:keyint=60:min-keyint=60:scenecut=0",
            ],
            VaapiH264Decoder::new,
            |d: &VaapiH264Decoder| d.seek.skipped(),
            true,
        );
    }

    #[test]
    fn h264_seek_floor_without_b_frames() {
        // Every picture is a reference and leaves the DPB at once: only
        // exports are skipped, and a past-end seek shows the withheld one.
        check_seek_floor(
            "h264-ip",
            &[
                "-c:v",
                "libx264",
                "-x264-params",
                "bframes=0:keyint=60:min-keyint=60:scenecut=0",
            ],
            VaapiH264Decoder::new,
            |d: &VaapiH264Decoder| d.seek.skipped(),
            false,
        );
    }
}

#[cfg(test)]
mod readback_tests {
    use super::{typical, Readback, ReadbackTrial, READBACK_TRIAL_FRAMES};
    use std::time::Duration;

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
}
