//! MediaCodec hardware decoding on Android.
//!
//! The NDK `AMediaCodec` API (`libmediandk.so`) is opened at run time with
//! `libloading`, so the library is not in the binary's `NEEDED` list and
//! the crate links against API 24 stubs; only symbols from API 21–26 are
//! required (`AMediaFormat_getRect`, API 28, is optional). Format keys are
//! plain string literals rather than the exported `AMEDIAFORMAT_KEY_*`
//! data symbols, many of which only exist from API 28.
//!
//! Zero-copy (the default where the renderer can import hardware buffers,
//! see [`android_image`]): the codec renders every picture into an
//! `AImageReader` Surface and the engine gets [`ZeroCopyFrame`]s holding
//! the `AHardwareBuffer` ([`VideoDecoder::decode_dmabuf`]); the GPU
//! samples it directly. Output buffers are rendered one at a time, each
//! acquired from the reader before the next is rendered, and only while
//! the reader can hand out one more image; the others stay dequeued in
//! [`MediaCodecDecoder::held`] (backpressure: a reader whose BufferQueue
//! drops un-acquired pictures loses none). The codec opens on the first
//! decode, in the mode the engine asks for.
//!
//! A codec that worked and then fails (a damaged stretch, a restarted media
//! server, the system took it back for another app) is opened again as it
//! was. One that never gave a picture, or fails again and again, gives way
//! to the next kind of output ([`surface_out::next_output`]: the display's
//! own window, the image reader, system memory last), which decodes the
//! packets since the last keyframe again, and is not asked for the same
//! output at that picture size for a while.
//!
//! In system memory, or when the engine asks for CPU frames
//! ([`VideoDecoder::decode`]), the codec is (re)opened without a Surface:
//!
//! Decoding is synchronous and CPU-side: compressed access units go in as
//! Annex B (H.264 / HEVC) or raw (VP9 / AV1) input buffers, decoded
//! pictures come back in `ByteBuffer` output buffers described by the
//! output format (`color-format`, `stride`, `slice-height`, the crop
//! rectangle and, where the codec reports one, the `image-data`
//! `MediaImage2` plane layout), and are packed into NV12 or P010
//! [`VideoFrame`]s. Vendor tiled / compressed layouts are refused with
//! [`PlayerError::HwDec`] so the engine falls back to software decoding.
//!
//! On a thread that opted in with [`set_nonblocking_input`] (the engine's
//! worker), a codec without a free input buffer never holds the caller up:
//! [`VideoDecoder::decode`] drains ready output once and, if the codec
//! still has no free input, returns [`PlayerError::Io`] with
//! [`std::io::ErrorKind::WouldBlock`] without consuming the packet (the
//! caller decodes it again shortly). End of stream still drains fully.
//!
//! Which codec opens is deterministic: the app registers the device's
//! decoder catalog once ([`register_device_codecs`], from Android's
//! `MediaCodecList`); hardware decoders come first on real devices (10-bit
//! capable ones for 10-bit / HDR / Dolby Vision Profile 5 streams, never
//! `.secure` or emulator `goldfish` ones), then, up to 1440p, Android's
//! software decoders (`c2.android.*`, then `OMX.google.*`). Without a
//! catalog (standalone tools, tests) the platform picks through
//! `AMediaCodec_createDecoderByType`.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::android_image::{self, Acquired, HardwareBufferImage, ImageReader};
use super::HwProbe;
use super::{direct_output as policy, surface_out};
use surface_out::{BufferFormat, Faults, Output, RateLimited, Refusals, Rendered, Replay};

/// Direct-to-display output (the codec renders into the display's window).
pub mod direct;
use crate::bitstream::av1::Av1Config;
use crate::bitstream::dovi_rpu;
use crate::bitstream::hevc::HvccConfig;
use crate::decoders::AndroidDecoder;
use crate::bitstream::{self, AuScan, AvccConfig, ColorSignal, NalCodec, PreRollGate};
use crate::{
    ColorRange, ColorSpace, DmaBufExport, HdrMetadata, Packet, PixelFormat, PlayerError, Result,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo, ZeroCopyFrame,
};

// ---------------------------------------------------------------------------
// Device codec catalog
// ---------------------------------------------------------------------------

struct Catalog {
    codecs: Vec<AndroidDecoder>,
    emulator: bool,
}

static CATALOG: RwLock<Option<Catalog>> = RwLock::new(None);

/// A codec configuration that opened.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opened {
    /// `None`: the platform's choice for the MIME type.
    name: Option<String>,
    color_format: i32,
    /// The configuration carried `operating-rate`.
    operating_rate: bool,
}

/// The configuration that last opened per `(MIME type, 10-bit)`. Later
/// opens try it first, skipping the create / configure / release of
/// candidates that failed before it.
static OPENED: Mutex<Option<HashMap<(&'static str, bool), Opened>>> = Mutex::new(None);

fn remembered_choice(mime: &'static str, ten_bit: bool) -> Option<Opened> {
    OPENED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&(mime, ten_bit))
        .cloned()
}

fn remember_choice(mime: &'static str, ten_bit: bool, opened: Opened) {
    OPENED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert((mime, ten_bit), opened);
}

/// `(name, colour format)` attempts, name by name. The remembered pair
/// goes first when it is one of them, unless that would put an Android
/// software codec ahead of a hardware one (whose earlier failure may have
/// been passing, such as another instance holding the decoder).
fn ordered_attempts(
    names: &[Option<String>],
    color_formats: &[i32],
    remembered: Option<&Opened>,
) -> Vec<(Option<String>, i32)> {
    let mut attempts: Vec<(Option<String>, i32)> = names
        .iter()
        .flat_map(|n| color_formats.iter().map(move |&cf| (n.clone(), cf)))
        .collect();
    let Some(r) = remembered else {
        return attempts;
    };
    let Some(pos) = attempts
        .iter()
        .position(|(n, cf)| *n == r.name && *cf == r.color_format)
    else {
        return attempts;
    };
    let to_software = r.name.as_deref().is_some_and(is_android_software);
    let jumps_hardware = attempts[..pos]
        .iter()
        .any(|(n, _)| *n != r.name && n.as_deref().is_some_and(|n| !is_android_software(n)));
    if !(to_software && jumps_hardware) {
        let first = attempts.remove(pos);
        attempts.insert(0, first);
    }
    attempts
}

/// `configure` refused a format that carried `operating-rate`.
struct OperatingRateRefused;

impl OperatingRateRefused {
    const TAG: &'static str = "configuration with operating-rate refused";

    fn into_error(self, codec: &str, color_format: i32, status: i32) -> PlayerError {
        hwdec(format!(
            "{}: {codec} (colour format {color_format:#x}): status {status}",
            Self::TAG
        ))
    }

    fn is(e: &PlayerError) -> bool {
        matches!(e, PlayerError::HwDec(m) if m.starts_with(Self::TAG))
    }
}

/// `operating-rate` for a stream: its frame rate, or `Short.MAX_VALUE`
/// ("as fast as possible") for 4K at 50 fps and up, so the SoC clocks the
/// decoder for the load up front instead of ramping. `None` when the
/// frame rate is unknown.
fn operating_rate(width: u32, height: u32, fps: f64) -> Option<i32> {
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    if u64::from(width) * u64::from(height) >= 3840 * 2160 && fps >= 49.0 {
        return Some(i16::MAX as i32);
    }
    Some((fps.ceil() as i32).clamp(1, i16::MAX as i32))
}

/// Registers the device's video decoders (once per process is enough;
/// a later call replaces the list). `is_emulator`: an Android emulator,
/// whose virtual hardware decoders are skipped for the software ones.
pub fn register_device_codecs(codecs: Vec<AndroidDecoder>, is_emulator: bool) {
    let hardware = codecs.iter().filter(|c| c.hardware).count();
    log::info!(
        "mediacodec: {} video decoders registered ({hardware} hardware){}",
        codecs.len(),
        if is_emulator { ", emulator" } else { "" }
    );
    let mut catalog = CATALOG.write().unwrap_or_else(|e| e.into_inner());
    *catalog = Some(Catalog {
        codecs,
        emulator: is_emulator,
    });
}

/// The decoder catalog the app registered ([`register_device_codecs`]) and
/// whether it is an emulator's; None until it is registered.
pub fn registered_codecs() -> Option<(Vec<AndroidDecoder>, bool)> {
    CATALOG
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|c| (c.codecs.clone(), c.emulator))
}

/// Whether this is an Android emulator: as registered with
/// [`register_device_codecs`], else from the `ro.kernel.qemu` /
/// `ro.hardware` system properties.
pub fn is_emulator() -> bool {
    if let Some(c) = CATALOG.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return c.emulator;
    }
    system_property("ro.kernel.qemu").as_deref() == Some("1")
        || system_property("ro.boot.qemu").as_deref() == Some("1")
        || matches!(
            system_property("ro.hardware").as_deref(),
            Some("goldfish" | "ranchu")
        )
}

#[cfg(target_os = "android")]
fn system_property(name: &str) -> Option<String> {
    let name = CString::new(name).ok()?;
    let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: `value` holds PROP_VALUE_MAX bytes, the most the call writes
    // (including the NUL).
    let len = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    if len <= 0 {
        return None;
    }
    // SAFETY: the call NUL-terminated the value inside `value`.
    let s = unsafe { CStr::from_ptr(value.as_ptr()) };
    Some(s.to_string_lossy().into_owned())
}

#[cfg(not(target_os = "android"))]
fn system_property(_name: &str) -> Option<String> {
    None
}

/// The codecs this backend handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    H264,
    Hevc,
    Vp9,
    Av1,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::H264, Kind::Hevc, Kind::Vp9, Kind::Av1];

    fn from_codec(codec: &VideoCodec) -> Option<Self> {
        match codec {
            VideoCodec::H264 => Some(Self::H264),
            VideoCodec::Hevc => Some(Self::Hevc),
            VideoCodec::Vp9 => Some(Self::Vp9),
            VideoCodec::Av1 => Some(Self::Av1),
            VideoCodec::Unknown(_) => None,
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::H264 => "video/avc",
            Self::Hevc => "video/hevc",
            Self::Vp9 => "video/x-vnd.on2.vp9",
            Self::Av1 => "video/av01",
        }
    }

    fn mime_c(self) -> &'static CStr {
        match self {
            Self::H264 => c"video/avc",
            Self::Hevc => c"video/hevc",
            Self::Vp9 => c"video/x-vnd.on2.vp9",
            Self::Av1 => c"video/av01",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Vp9 => "vp9",
            Self::Av1 => "av1",
        }
    }

    /// Android's own software decoders, best first.
    fn software_names(self) -> &'static [&'static str] {
        match self {
            Self::H264 => &["c2.android.avc.decoder", "OMX.google.h264.decoder"],
            Self::Hevc => &["c2.android.hevc.decoder", "OMX.google.hevc.decoder"],
            Self::Vp9 => &["c2.android.vp9.decoder", "OMX.google.vp9.decoder"],
            Self::Av1 => &["c2.android.av1.decoder", "c2.android.av1-dav1d.decoder"],
        }
    }

    /// Annex B NAL framing (H.264 / HEVC) rather than raw packets.
    fn uses_nals(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc)
    }
}

fn is_secure(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".secure")
}

fn is_goldfish(name: &str) -> bool {
    name.to_ascii_lowercase().contains("goldfish")
}

fn is_android_software(name: &str) -> bool {
    name.starts_with("c2.android.") || name.starts_with("OMX.google.")
}

/// Whether a `max_w` x `max_h` decoder takes a `w` x `h` picture (either
/// orientation; 0 is unknown and fits).
fn fits(c: &AndroidDecoder, w: u32, h: u32) -> bool {
    if c.max_width == 0 || c.max_height == 0 || w == 0 || h == 0 {
        return true;
    }
    (w <= c.max_width && h <= c.max_height) || (w <= c.max_height && h <= c.max_width)
}

/// Codec names to try, in order, for one stream: matching hardware
/// decoders (10-bit capable when `ten_bit`; none on an emulator), then
/// software ones (`c2.android.*` before `OMX.google.*` before others),
/// then Android's standard software names, then the hardware decoders that
/// do not say they take such a picture (its size, 10 bits). Pictures of the
/// 4K class are far too much for software: where the device has hardware for
/// the codec there is only that. Never `.secure` or `goldfish`.
fn candidate_names(
    codecs: &[AndroidDecoder],
    emulator: bool,
    kind: Kind,
    ten_bit: bool,
    width: u32,
    height: u32,
) -> Vec<String> {
    let ours = |c: &&AndroidDecoder| {
        c.mime.eq_ignore_ascii_case(kind.mime()) && !is_secure(&c.name) && !is_goldfish(&c.name)
    };
    let usable = |c: &&AndroidDecoder| ours(c) && fits(c, width, height);
    fn push(names: &mut Vec<String>, name: &str) {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    let mut names: Vec<String> = Vec::new();
    if !emulator {
        for c in codecs
            .iter()
            .filter(usable)
            .filter(|c| c.hardware && (!ten_bit || c.supports_10bit))
        {
            push(&mut names, &c.name);
        }
    }
    let too_much = surface_out::uhd_class(width, height)
        && !emulator
        && codecs.iter().filter(ours).any(|c| c.hardware);
    let mut software: Vec<&AndroidDecoder> = codecs
        .iter()
        .filter(usable)
        .filter(|c| !c.hardware && !too_much)
        .collect();
    // Stable: catalog order inside each group.
    software.sort_by_key(|c| {
        if c.name.starts_with("c2.android.") {
            0
        } else if c.name.starts_with("OMX.google.") {
            1
        } else {
            2
        }
    });
    for c in software {
        push(&mut names, &c.name);
    }
    if !too_much {
        for name in kind.software_names() {
            push(&mut names, name);
        }
    }
    if !emulator {
        for c in codecs.iter().filter(ours).filter(|c| c.hardware) {
            push(&mut names, &c.name);
        }
    }
    names
}

/// `names` in runs of hardware and software decoders: a decoder of the one
/// kind gets every kind of output before one of the other is asked.
fn runs(names: &[Option<String>]) -> impl Iterator<Item = &[Option<String>]> {
    let software = |n: &Option<String>| n.as_deref().is_some_and(is_android_software);
    names.chunk_by(move |a, b| software(a) == software(b))
}

// ---------------------------------------------------------------------------
// libmediandk.so
// ---------------------------------------------------------------------------

#[repr(C)]
struct AMediaCodec {
    _private: [u8; 0],
}

#[repr(C)]
struct AMediaFormat {
    _private: [u8; 0],
}

/// `AMediaCodecBufferInfo` from `<media/NdkMediaCodec.h>`: the same 24
/// bytes on 32- and 64-bit ABIs (the `int64_t` is 8-aligned on both).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AMediaCodecBufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

const _: () = assert!(std::mem::size_of::<AMediaCodecBufferInfo>() == 24);

/// `media_status_t` `AMEDIA_OK`.
const AMEDIA_OK: i32 = 0;
const BUFFER_FLAG_CODEC_CONFIG: u32 = 2;
const BUFFER_FLAG_END_OF_STREAM: u32 = 4;
const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

// `MediaCodecInfo.CodecCapabilities` colour formats.
const COLOR_FORMAT_YUV420_PLANAR: i32 = 19;
const COLOR_FORMAT_YUV420_PACKED_PLANAR: i32 = 20;
const COLOR_FORMAT_YUV420_SEMIPLANAR: i32 = 21;
const COLOR_FORMAT_YUV420_PACKED_SEMIPLANAR: i32 = 39;
const COLOR_FORMAT_YUVP010: i32 = 54;
const COLOR_FORMAT_TI_YUV420_PACKED_SEMIPLANAR: i32 = 0x7F00_0100;
const COLOR_FORMAT_YUV420_FLEXIBLE: i32 = 0x7F42_0888;
/// `COLOR_FormatSurface`: output rendered into the configured Surface.
const COLOR_FORMAT_SURFACE: i32 = 0x7F00_0789;
/// `QOMX_COLOR_FormatYVU420SemiPlanar` (NV21).
const COLOR_FORMAT_QCOM_YVU420_SEMIPLANAR: i32 = 0x7FA3_0C00;
/// `QOMX_COLOR_FORMATYUV420PackedSemiPlanar32m`: linear NV12 with a
/// 128-byte aligned stride and 32-line aligned planes (Venus).
const COLOR_FORMAT_QCOM_NV12_32M: i32 = 0x7FA3_0C04;

// `MediaFormat` colour keys.
const COLOR_STANDARD_BT709: i32 = 1;
const COLOR_STANDARD_BT601_PAL: i32 = 2;
const COLOR_STANDARD_BT601_NTSC: i32 = 4;
const COLOR_STANDARD_BT2020: i32 = 6;
const COLOR_STANDARD_BT2020_CONSTANT: i32 = 7;
const COLOR_TRANSFER_SDR_VIDEO: i32 = 3;
const COLOR_TRANSFER_ST2084: i32 = 6;
const COLOR_TRANSFER_HLG: i32 = 7;
const COLOR_RANGE_FULL: i32 = 1;
const COLOR_RANGE_LIMITED: i32 = 2;

type CreateFn = unsafe extern "C" fn(*const c_char) -> *mut AMediaCodec;
type CodecStatusFn = unsafe extern "C" fn(*mut AMediaCodec) -> i32;
type ConfigureFn = unsafe extern "C" fn(
    *mut AMediaCodec,
    *const AMediaFormat,
    *mut c_void,
    *mut c_void,
    u32,
) -> i32;
type GetBufferFn = unsafe extern "C" fn(*mut AMediaCodec, usize, *mut usize) -> *mut u8;
type DequeueInputFn = unsafe extern "C" fn(*mut AMediaCodec, i64) -> isize;
/// `offset` is `off_t`: 32-bit on armeabi-v7a.
type QueueInputFn =
    unsafe extern "C" fn(*mut AMediaCodec, usize, libc::off_t, usize, u64, u32) -> i32;
type DequeueOutputFn =
    unsafe extern "C" fn(*mut AMediaCodec, *mut AMediaCodecBufferInfo, i64) -> isize;
type GetOutputFormatFn = unsafe extern "C" fn(*mut AMediaCodec) -> *mut AMediaFormat;
type ReleaseOutputFn = unsafe extern "C" fn(*mut AMediaCodec, usize, bool) -> i32;
type FormatNewFn = unsafe extern "C" fn() -> *mut AMediaFormat;
type FormatDeleteFn = unsafe extern "C" fn(*mut AMediaFormat) -> i32;
type FormatGetInt32Fn = unsafe extern "C" fn(*mut AMediaFormat, *const c_char, *mut i32) -> bool;
type FormatGetBufferFn =
    unsafe extern "C" fn(*mut AMediaFormat, *const c_char, *mut *mut c_void, *mut usize) -> bool;
type FormatGetRectFn = unsafe extern "C" fn(
    *mut AMediaFormat,
    *const c_char,
    *mut i32,
    *mut i32,
    *mut i32,
    *mut i32,
) -> bool;
type FormatSetInt32Fn = unsafe extern "C" fn(*mut AMediaFormat, *const c_char, i32);
type FormatSetStringFn = unsafe extern "C" fn(*mut AMediaFormat, *const c_char, *const c_char);
type FormatSetBufferFn =
    unsafe extern "C" fn(*mut AMediaFormat, *const c_char, *const c_void, usize);
type SetParametersFn = unsafe extern "C" fn(*mut AMediaCodec, *const AMediaFormat) -> i32;

/// The resolved entry points; the library stays loaded for the process.
struct Api {
    create_by_name: CreateFn,
    create_by_type: CreateFn,
    delete: CodecStatusFn,
    configure: ConfigureFn,
    start: CodecStatusFn,
    stop: CodecStatusFn,
    flush: CodecStatusFn,
    get_input_buffer: GetBufferFn,
    get_output_buffer: GetBufferFn,
    dequeue_input: DequeueInputFn,
    queue_input: QueueInputFn,
    dequeue_output: DequeueOutputFn,
    get_output_format: GetOutputFormatFn,
    release_output: ReleaseOutputFn,
    format_new: FormatNewFn,
    format_delete: FormatDeleteFn,
    format_get_int32: FormatGetInt32Fn,
    format_get_buffer: FormatGetBufferFn,
    /// API 28+.
    format_get_rect: Option<FormatGetRectFn>,
    format_set_int32: FormatSetInt32Fn,
    format_set_string: FormatSetStringFn,
    format_set_buffer: FormatSetBufferFn,
    /// API 26+.
    set_parameters: Option<SetParametersFn>,
    _lib: libloading::Library,
}

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let err = |e: libloading::Error| format!("libmediandk.so: {e}");
        // SAFETY: loading a system library whose initialisers are benign;
        // every symbol is cast to its exact `<media/NdkMedia*.h>` signature.
        unsafe {
            let lib = libloading::Library::new("libmediandk.so").map_err(err)?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(err)?
                };
            }
            let format_get_rect = lib
                .get::<FormatGetRectFn>(b"AMediaFormat_getRect\0")
                .ok()
                .map(|s| *s);
            let set_parameters = lib
                .get::<SetParametersFn>(b"AMediaCodec_setParameters\0")
                .ok()
                .map(|s| *s);
            Ok(Self {
                create_by_name: sym!("AMediaCodec_createCodecByName"),
                create_by_type: sym!("AMediaCodec_createDecoderByType"),
                delete: sym!("AMediaCodec_delete"),
                configure: sym!("AMediaCodec_configure"),
                start: sym!("AMediaCodec_start"),
                stop: sym!("AMediaCodec_stop"),
                flush: sym!("AMediaCodec_flush"),
                get_input_buffer: sym!("AMediaCodec_getInputBuffer"),
                get_output_buffer: sym!("AMediaCodec_getOutputBuffer"),
                dequeue_input: sym!("AMediaCodec_dequeueInputBuffer"),
                queue_input: sym!("AMediaCodec_queueInputBuffer"),
                dequeue_output: sym!("AMediaCodec_dequeueOutputBuffer"),
                get_output_format: sym!("AMediaCodec_getOutputFormat"),
                release_output: sym!("AMediaCodec_releaseOutputBuffer"),
                format_new: sym!("AMediaFormat_new"),
                format_delete: sym!("AMediaFormat_delete"),
                format_get_int32: sym!("AMediaFormat_getInt32"),
                format_get_buffer: sym!("AMediaFormat_getBuffer"),
                format_get_rect,
                format_set_int32: sym!("AMediaFormat_setInt32"),
                format_set_string: sym!("AMediaFormat_setString"),
                format_set_buffer: sym!("AMediaFormat_setBuffer"),
                set_parameters,
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| PlayerError::HwDec(e.clone()))
}

fn hwdec(msg: impl Into<String>) -> PlayerError {
    PlayerError::HwDec(msg.into())
}

/// An owned `AMediaFormat`, deleted on drop.
struct Format {
    api: &'static Api,
    ptr: *mut AMediaFormat,
}

impl Format {
    fn new(api: &'static Api) -> Result<Self> {
        // SAFETY: plain constructor.
        let ptr = unsafe { (api.format_new)() };
        if ptr.is_null() {
            return Err(hwdec("AMediaFormat_new failed"));
        }
        Ok(Self { api, ptr })
    }

    fn set_i32(&self, key: &CStr, value: i32) {
        // SAFETY: live format, NUL-terminated key.
        unsafe { (self.api.format_set_int32)(self.ptr, key.as_ptr(), value) }
    }

    fn set_str(&self, key: &CStr, value: &CStr) {
        // SAFETY: live format; the format copies the string.
        unsafe { (self.api.format_set_string)(self.ptr, key.as_ptr(), value.as_ptr()) }
    }

    fn set_buffer(&self, key: &CStr, data: &[u8]) {
        // SAFETY: live format; the format copies `data`.
        unsafe {
            (self.api.format_set_buffer)(self.ptr, key.as_ptr(), data.as_ptr().cast(), data.len())
        }
    }

    fn i32(&self, key: &CStr) -> Option<i32> {
        let mut v = 0i32;
        // SAFETY: live format, valid out pointer.
        unsafe { (self.api.format_get_int32)(self.ptr, key.as_ptr(), &mut v) }.then_some(v)
    }

    fn buffer(&self, key: &CStr) -> Option<Vec<u8>> {
        let mut data: *mut c_void = std::ptr::null_mut();
        let mut size = 0usize;
        // SAFETY: live format, valid out pointers; the data is owned by the
        // format and copied before it can go away.
        unsafe {
            if !(self.api.format_get_buffer)(self.ptr, key.as_ptr(), &mut data, &mut size)
                || data.is_null()
            {
                return None;
            }
            Some(std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec())
        }
    }

    fn rect(&self, key: &CStr) -> Option<(i32, i32, i32, i32)> {
        let get = self.api.format_get_rect?;
        let (mut l, mut t, mut r, mut b) = (0, 0, 0, 0);
        // SAFETY: live format, valid out pointers.
        unsafe { get(self.ptr, key.as_ptr(), &mut l, &mut t, &mut r, &mut b) }
            .then_some((l, t, r, b))
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: created by AMediaFormat_new / getOutputFormat, freed once.
        unsafe { (self.api.format_delete)(self.ptr) };
    }
}

/// The decoders of this process that are open. A box has one or two at 4K,
/// and a film that is being closed may still hold the one the next needs.
static OPEN: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
/// How long such a film is waited for.
const OTHERS_LEAVE: Duration = Duration::from_millis(1500);

fn others_open() -> bool {
    *OPEN.0.lock().unwrap_or_else(|e| e.into_inner()) > 0
}

/// Waits for the decoders of this process to be closed, a moment at most.
/// `true`: there was one, and it has gone.
fn others_left() -> bool {
    let mut open = OPEN.0.lock().unwrap_or_else(|e| e.into_inner());
    let before = *open;
    let deadline = Instant::now() + OTHERS_LEAVE;
    while *open > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        open = OPEN
            .1
            .wait_timeout(open, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    *open < before
}

/// A started `AMediaCodec`, stopped and deleted on drop (TVs often have a
/// single hardware decoder instance: it must never leak).
struct Codec {
    api: &'static Api,
    ptr: *mut AMediaCodec,
    name: String,
    /// Direct-to-display output: the leases' state and the display window
    /// (closed before the codec goes, handed back after).
    direct: Option<direct::Binding>,
}

// SAFETY: an AMediaCodec may be used from any thread, one call at a time;
// the decoder only touches it through `&mut self`.
unsafe impl Send for Codec {}

impl Codec {
    /// Takes over a codec just created (not null).
    fn new(api: &'static Api, ptr: *mut AMediaCodec, name: &str) -> Self {
        *OPEN.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Self {
            api,
            ptr,
            name: name.to_owned(),
            direct: None,
        }
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        // No lease may touch the codec from here on.
        if let Some(direct) = &self.direct {
            direct.shared.closed();
        }
        // SAFETY: the codec is live and deleted exactly once; stop on a
        // codec that is not running just returns an error.
        unsafe {
            (self.api.stop)(self.ptr);
            (self.api.delete)(self.ptr);
        }
        *OPEN.0.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        OPEN.1.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Codec-specific data
// ---------------------------------------------------------------------------

/// What the configuration record gives the codec.
#[derive(Debug, Clone, Default, PartialEq)]
struct Csd {
    /// `csd-0`: Annex B SPS (H.264) or VPS+SPS+PPS (HEVC); `av1C` (AV1).
    csd0: Option<Vec<u8>>,
    /// `csd-1`: Annex B PPS (H.264).
    csd1: Option<Vec<u8>>,
    /// Annex B parameter sets re-sent ahead of the first keyframe after a
    /// flush (H.264 / HEVC).
    prefix: Vec<u8>,
    /// HDR static metadata from declarative SEI arrays (hvcC).
    hdr: HdrMetadata,
    /// Bit depth above 8 announced by the record.
    ten_bit: bool,
    /// The transfer the sequence parameter set signals (H.264 / HEVC VUI),
    /// for streams whose container says nothing about it.
    transfer: Option<TransferFunction>,
}

const H264_NAL_IDR: u8 = 5;
const H264_NAL_SPS: u8 = 7;
const H264_NAL_PPS: u8 = 8;
const HEVC_NAL_VPS: u8 = 32;
const HEVC_NAL_SPS: u8 = 33;
const HEVC_NAL_PPS: u8 = 34;
const HEVC_NAL_PREFIX_SEI: u8 = 39;

fn h264_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

fn hevc_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| (b >> 1) & 0x3f)
}

/// Annex B CSD from parameter-set NAL units (with headers), in the order
/// codecs expect: H.264 SPS in `csd-0`, PPS in `csd-1`; HEVC VPS, SPS and
/// PPS together in `csd-0`. `None` when the units lack an SPS (or PPS).
fn csd_from_nals(kind: Kind, nals: &[&[u8]]) -> Option<Csd> {
    match kind {
        Kind::H264 => {
            let sps: Vec<&[u8]> = nals
                .iter()
                .copied()
                .filter(|n| h264_type(n) == H264_NAL_SPS)
                .collect();
            let pps: Vec<&[u8]> = nals
                .iter()
                .copied()
                .filter(|n| h264_type(n) == H264_NAL_PPS)
                .collect();
            if sps.is_empty() || pps.is_empty() {
                return None;
            }
            let csd0 = bitstream::avcc_to_annexb_from(&sps);
            let csd1 = bitstream::avcc_to_annexb_from(&pps);
            let mut prefix = csd0.clone();
            prefix.extend_from_slice(&csd1);
            // High 10 / High 4:2:2 / High 4:4:4 Predictive.
            let ten_bit = sps
                .first()
                .and_then(|s| s.get(1))
                .is_some_and(|&p| matches!(p, 110 | 122 | 244));
            let transfer = sps
                .first()
                .and_then(|n| n.get(1..))
                .and_then(|ebsp| bitstream::h264::Sps::parse(&bitstream::rbsp_from_ebsp(ebsp)).ok())
                .and_then(|s| s.color_signal().transfer);
            Some(Csd {
                csd0: Some(csd0),
                csd1: Some(csd1),
                prefix,
                hdr: HdrMetadata::default(),
                ten_bit,
                transfer,
            })
        }
        Kind::Hevc => {
            let mut sets: Vec<&[u8]> = Vec::new();
            for ty in [HEVC_NAL_VPS, HEVC_NAL_SPS, HEVC_NAL_PPS] {
                sets.extend(nals.iter().copied().filter(|n| hevc_type(n) == ty));
            }
            if !sets.iter().any(|n| hevc_type(n) == HEVC_NAL_SPS)
                || !sets.iter().any(|n| hevc_type(n) == HEVC_NAL_PPS)
            {
                return None;
            }
            let cfg = HvccConfig::from_parameter_sets(4, &sets);
            let csd0 = bitstream::avcc_to_annexb_from(&sets);
            let hdr = nals
                .iter()
                .filter_map(|n| bitstream::hevc::sei_hdr_metadata(n))
                .fold(HdrMetadata::default(), |acc, h| h.merge_fallback(&acc));
            let transfer = sets
                .iter()
                .find(|n| hevc_type(n) == HEVC_NAL_SPS)
                .and_then(|n| bitstream::hevc::ParsedNal::new(n).ok())
                .and_then(|p| bitstream::hevc::Sps::parse(&p.rbsp).ok())
                .and_then(|s| s.color_signal().transfer);
            Some(Csd {
                prefix: csd0.clone(),
                csd0: Some(csd0),
                csd1: None,
                hdr,
                ten_bit: cfg.bit_depth_luma_minus8 > 0 || cfg.general_profile_idc == 2,
                transfer,
            })
        }
        Kind::Vp9 | Kind::Av1 => None,
    }
}

/// CSD and NAL length size from the track's configuration record; `None`
/// CSD for H.264 / HEVC tracks without one (MPEG-TS / HLS), whose
/// parameter sets arrive in band.
fn csd_from_track(kind: Kind, track: &VideoTrackInfo) -> Result<(Option<Csd>, u8)> {
    let extra = &track.extra_data;
    let track_nls = match track.nal_length_size {
        n @ (1 | 2 | 4) => n,
        _ => 0,
    };
    match kind {
        Kind::H264 | Kind::Hevc if extra.is_empty() => Ok((None, track_nls)),
        Kind::H264 | Kind::Hevc if bitstream::looks_like_annexb(extra) => {
            // Some Matroska muxers store Annex B parameter sets.
            let nals = bitstream::split_annexb_nals(extra);
            Ok((csd_from_nals(kind, &nals), track_nls))
        }
        Kind::H264 => {
            let cfg = AvccConfig::parse(extra)?;
            let nals: Vec<&[u8]> = cfg
                .sps
                .iter()
                .chain(cfg.pps.iter())
                .map(Vec::as_slice)
                .collect();
            let mut csd = csd_from_nals(kind, &nals);
            if let Some(csd) = csd.as_mut() {
                csd.ten_bit |= matches!(cfg.profile_indication, 110 | 122 | 244);
            }
            Ok((csd, cfg.nal_length_size))
        }
        Kind::Hevc => {
            let cfg = HvccConfig::parse(extra)?;
            let mut nals: Vec<Vec<u8>> = cfg.parameter_sets();
            for array in &cfg.arrays {
                if array.nal_unit_type == HEVC_NAL_PREFIX_SEI {
                    nals.extend(array.nalus.iter().cloned());
                }
            }
            let refs: Vec<&[u8]> = nals.iter().map(Vec::as_slice).collect();
            let mut csd = csd_from_nals(kind, &refs);
            if let Some(csd) = csd.as_mut() {
                csd.ten_bit |= cfg.bit_depth_luma_minus8 > 0 || cfg.general_profile_idc == 2;
            }
            Ok((csd, cfg.nal_length_size))
        }
        Kind::Av1 => {
            let csd = match Av1Config::parse(extra) {
                Ok(cfg) => Csd {
                    csd0: Some(extra.clone()),
                    ten_bit: cfg.bit_depth() > 8,
                    ..Default::default()
                },
                Err(_) => Csd::default(),
            };
            Ok((Some(csd), 0))
        }
        Kind::Vp9 => Ok((Some(Csd::default()), 0)),
    }
}

/// Whether the stream wants a 10-bit capable decoder (and P010 output).
fn wants_ten_bit(track: &VideoTrackInfo, csd: Option<&Csd>) -> bool {
    track.dolby_vision_profile == Some(5)
        || matches!(
            track.transfer,
            Some(TransferFunction::Pq | TransferFunction::Hlg)
        )
        || csd.is_some_and(|c| c.ten_bit)
}

/// NAL units of one packet: length-prefixed when the stream has a NAL
/// length size, Annex B otherwise or when the length walk fails on data
/// that starts with a start code.
fn packet_nals(data: &[u8], nal_length_size: u8) -> Result<Vec<&[u8]>> {
    if nal_length_size == 0 {
        return Ok(bitstream::split_annexb_nals(data));
    }
    match bitstream::split_avcc_nals(data, nal_length_size) {
        Ok(nals) => Ok(nals),
        Err(_) if bitstream::looks_like_annexb(data) => Ok(bitstream::split_annexb_nals(data)),
        Err(e) => Err(e),
    }
}

/// The access unit holds a random access point (IDR / IRAP picture).
fn has_random_access(kind: Kind, nals: &[&[u8]]) -> bool {
    match kind {
        Kind::H264 => nals.iter().any(|n| h264_type(n) == H264_NAL_IDR),
        Kind::Hevc => nals.iter().any(|n| bitstream::hevc::is_irap(hevc_type(n))),
        Kind::Vp9 | Kind::Av1 => false,
    }
}

fn has_parameter_sets(kind: Kind, nals: &[&[u8]]) -> bool {
    match kind {
        Kind::H264 => nals.iter().any(|n| h264_type(n) == H264_NAL_SPS),
        Kind::Hevc => nals.iter().any(|n| hevc_type(n) == HEVC_NAL_SPS),
        Kind::Vp9 | Kind::Av1 => true,
    }
}

// ---------------------------------------------------------------------------
// Output layout
// ---------------------------------------------------------------------------

/// One plane of `MediaImage2` (`<media/hardware/VideoAPI.h>`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PlaneInfo {
    offset: u32,
    col_inc: i32,
    row_inc: i32,
    horiz_subsampling: u32,
    vert_subsampling: u32,
}

/// `MediaImage2`, the `image-data` buffer of a flexible-format output
/// format. All fields are 32-bit, so the layout is the same on 32- and
/// 64-bit ABIs: 104 bytes (100 for the older `MediaImage`, which lacks
/// `mBitDepthAllocated`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct MediaImage2 {
    kind: u32,
    num_planes: u32,
    width: u32,
    height: u32,
    bit_depth: u32,
    bit_depth_allocated: u32,
    planes: [PlaneInfo; 4],
}

const MEDIA_IMAGE_TYPE_YUV: u32 = 1;
const MEDIA_IMAGE2_SIZE: usize = 104;
const MEDIA_IMAGE_V1_SIZE: usize = 100;

impl MediaImage2 {
    fn parse(data: &[u8]) -> Option<Self> {
        let v2 = match data.len() {
            n if n >= MEDIA_IMAGE2_SIZE => true,
            n if n >= MEDIA_IMAGE_V1_SIZE => false,
            _ => return None,
        };
        let word = |i: usize| -> u32 {
            let b = &data[i * 4..i * 4 + 4];
            u32::from_ne_bytes([b[0], b[1], b[2], b[3]])
        };
        let header = if v2 { 6 } else { 5 };
        let bit_depth = word(4);
        let mut image = Self {
            kind: word(0),
            num_planes: word(1),
            width: word(2),
            height: word(3),
            bit_depth,
            bit_depth_allocated: if v2 {
                word(5)
            } else if bit_depth > 8 {
                16
            } else {
                8
            },
            planes: [PlaneInfo::default(); 4],
        };
        for (p, plane) in image.planes.iter_mut().enumerate() {
            let base = header + p * 5;
            *plane = PlaneInfo {
                offset: word(base),
                col_inc: word(base + 1) as i32,
                row_inc: word(base + 2) as i32,
                horiz_subsampling: word(base + 3),
                vert_subsampling: word(base + 4),
            };
        }
        Some(image)
    }
}

/// Inclusive crop rectangle (`left, top, right, bottom`).
type Crop = (i32, i32, i32, i32);

/// The output format's picture description.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OutLayout {
    color_format: i32,
    width: u32,
    height: u32,
    /// Row stride as reported (0: not reported).
    stride: u32,
    /// Rows in the luma plane's allocation (0: not reported).
    slice_height: u32,
    crop: Option<Crop>,
    image: Option<MediaImage2>,
}

/// One plane in a decoded buffer: byte offset of the top-left sample and
/// byte increments between columns and rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plane {
    offset: usize,
    col_inc: usize,
    row_inc: usize,
}

/// Visible picture rectangle in luma samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Visible {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// Where Y, U and V live in a decoded buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Planes {
    y: Plane,
    u: Plane,
    v: Plane,
    /// 16-bit samples (P010 output) rather than 8-bit (NV12).
    high: bool,
    /// Left shift that puts a 16-bit sample's value in the upper bits
    /// (0 for MSB-aligned P010).
    shift: u32,
    visible: Visible,
}

fn align(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

/// The visible rectangle: the crop when it is sane, else the buffer size
/// trimmed to the track's size when the difference is alignment padding.
fn visible_rect(layout: &OutLayout, track_w: u32, track_h: u32) -> Result<Visible> {
    let (w, h) = (layout.width, layout.height);
    if w == 0 || h == 0 {
        return Err(hwdec("MediaCodec output format has no picture size"));
    }
    if let Some((l, t, r, b)) = layout.crop {
        if l >= 0 && t >= 0 && r >= l && b >= t && (r as u32) < w && (b as u32) < h {
            return Ok(Visible {
                left: l as usize,
                top: t as usize,
                width: (r - l + 1) as usize,
                height: (b - t + 1) as usize,
            });
        }
    }
    let trim = |full: u32, track: u32| {
        if track > 0 && track <= full && full - track < 16 {
            track
        } else {
            full
        }
    };
    Ok(Visible {
        left: 0,
        top: 0,
        width: trim(w, track_w) as usize,
        height: trim(h, track_h) as usize,
    })
}

/// Plane geometry of a decoded buffer from the output format. `software`:
/// the codec is one of Android's software decoders (planar I420 when a
/// flexible format comes without `image-data`).
fn planes_for(layout: &OutLayout, track_w: u32, track_h: u32, software: bool) -> Result<Planes> {
    let visible = visible_rect(layout, track_w, track_h)?;
    if let Some(image) = layout
        .image
        .filter(|i| i.kind == MEDIA_IMAGE_TYPE_YUV && i.num_planes >= 3)
    {
        return planes_from_image(&image, visible);
    }
    let w = layout.width;
    let h = layout.height;
    let stride = |min: u32| {
        if layout.stride >= min {
            layout.stride
        } else {
            min
        }
    };
    let slice = |min: u32| {
        if layout.slice_height >= min {
            layout.slice_height
        } else {
            min
        }
    };
    let mut format = layout.color_format;
    if format == COLOR_FORMAT_YUV420_FLEXIBLE {
        // Without image-data the layout is the codec's choice: Android's
        // software decoders write I420, vendor ones NV12.
        format = if software {
            COLOR_FORMAT_YUV420_PLANAR
        } else {
            COLOR_FORMAT_YUV420_SEMIPLANAR
        };
    }
    let semi = |stride: usize, slice: usize, swap: bool, bps: usize| {
        let uv = stride * slice;
        let (u, v) = if swap { (uv + bps, uv) } else { (uv, uv + bps) };
        Planes {
            y: Plane {
                offset: 0,
                col_inc: bps,
                row_inc: stride,
            },
            u: Plane {
                offset: u,
                col_inc: 2 * bps,
                row_inc: stride,
            },
            v: Plane {
                offset: v,
                col_inc: 2 * bps,
                row_inc: stride,
            },
            high: bps == 2,
            shift: 0,
            visible,
        }
    };
    match format {
        COLOR_FORMAT_YUV420_SEMIPLANAR
        | COLOR_FORMAT_YUV420_PACKED_SEMIPLANAR
        | COLOR_FORMAT_TI_YUV420_PACKED_SEMIPLANAR => {
            Ok(semi(stride(w) as usize, slice(h) as usize, false, 1))
        }
        COLOR_FORMAT_QCOM_YVU420_SEMIPLANAR => {
            Ok(semi(stride(w) as usize, slice(h) as usize, true, 1))
        }
        COLOR_FORMAT_QCOM_NV12_32M => {
            let stride = if layout.stride >= w {
                layout.stride
            } else {
                align(w, 128)
            };
            let slice = if layout.slice_height >= h {
                layout.slice_height
            } else {
                align(h, 32)
            };
            Ok(semi(stride as usize, slice as usize, false, 1))
        }
        COLOR_FORMAT_YUVP010 => {
            // `stride` is in bytes; some codecs report it in samples.
            let mut stride = layout.stride;
            if stride < 2 * w {
                stride = if stride >= w { stride * 2 } else { 2 * w };
            }
            Ok(semi(stride as usize, slice(h) as usize, false, 2))
        }
        COLOR_FORMAT_YUV420_PLANAR | COLOR_FORMAT_YUV420_PACKED_PLANAR => {
            let stride = stride(w) as usize;
            let slice = slice(h) as usize;
            let c_stride = stride.div_ceil(2);
            let u = stride * slice;
            let v = u + c_stride * slice.div_ceil(2);
            Ok(Planes {
                y: Plane {
                    offset: 0,
                    col_inc: 1,
                    row_inc: stride,
                },
                u: Plane {
                    offset: u,
                    col_inc: 1,
                    row_inc: c_stride,
                },
                v: Plane {
                    offset: v,
                    col_inc: 1,
                    row_inc: c_stride,
                },
                high: false,
                shift: 0,
                visible,
            })
        }
        other => Err(hwdec(format!(
            "MediaCodec output colour format {other:#x} is not supported \
             (vendor tiled or compressed layout)"
        ))),
    }
}

fn planes_from_image(image: &MediaImage2, visible: Visible) -> Result<Planes> {
    let high = image.bit_depth_allocated > 8;
    let bps = if high { 2 } else { 1 };
    let plane = |p: &PlaneInfo, subsampled: bool| -> Result<Plane> {
        if p.col_inc <= 0 || p.row_inc <= 0 {
            return Err(hwdec(format!(
                "MediaCodec image-data plane increments {}/{} are not supported",
                p.col_inc, p.row_inc
            )));
        }
        let sub = (p.horiz_subsampling, p.vert_subsampling);
        if subsampled && sub != (2, 2) || !subsampled && sub != (1, 1) {
            return Err(hwdec(format!(
                "MediaCodec image-data subsampling {}x{} is not 4:2:0",
                sub.0, sub.1
            )));
        }
        Ok(Plane {
            offset: p.offset as usize,
            col_inc: p.col_inc as usize,
            row_inc: p.row_inc as usize,
        })
    };
    let y = plane(&image.planes[0], false)?;
    let u = plane(&image.planes[1], true)?;
    let v = plane(&image.planes[2], true)?;
    if y.col_inc < bps || u.col_inc < bps || v.col_inc < bps {
        return Err(hwdec(
            "MediaCodec image-data column increment below sample size",
        ));
    }
    // 16-bit semi-planar is P010 (value in the upper bits); 16-bit planar
    // layouts keep the value in the lower bits.
    let semi_planar = u.col_inc == 2 * bps;
    let shift = if high && !semi_planar {
        16 - image.bit_depth.clamp(8, 16)
    } else {
        0
    };
    Ok(Planes {
        y,
        u,
        v,
        high,
        shift,
        visible,
    })
}

/// `len` bytes at `start`, or an error when the buffer is too short.
fn span(buf: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    start
        .checked_add(len)
        .and_then(|end| buf.get(start..end))
        .ok_or_else(|| hwdec("MediaCodec output buffer is smaller than its layout"))
}

/// Bytes a row of `n` samples spans in a plane with `col_inc`.
fn row_span(n: usize, col_inc: usize, bps: usize) -> usize {
    if n == 0 {
        0
    } else {
        (n - 1) * col_inc + bps
    }
}

/// A packed picture: format, Y plane and stride, UV plane and stride.
type Packed = (PixelFormat, Vec<u8>, u32, Vec<u8>, u32);

/// Pack the visible part of a decoded buffer into NV12 (8-bit) or P010
/// (16-bit) with tight strides.
fn pack_frame(buf: &[u8], p: &Planes) -> Result<Packed> {
    let Visible {
        left,
        top,
        width: vw,
        height: vh,
    } = p.visible;
    if vw == 0 || vh == 0 {
        return Err(hwdec("MediaCodec picture is empty"));
    }
    let bps = if p.high { 2 } else { 1 };
    let cw = vw.div_ceil(2);
    let ch = vh.div_ceil(2);
    let (cl, ct) = (left / 2, top / 2);
    let y_origin = p.y.offset + top * p.y.row_inc + left * p.y.col_inc;
    let u_origin = p.u.offset + ct * p.u.row_inc + cl * p.u.col_inc;
    let v_origin = p.v.offset + ct * p.v.row_inc + cl * p.v.col_inc;

    // Planar 8-bit: the software decoders' shared I420 packer.
    if !p.high && p.y.col_inc == 1 && p.u.col_inc == 1 && p.v.col_inc == 1 {
        let need = |origin: usize, rows: usize, row_inc: usize, cols: usize| {
            span(buf, origin, (rows - 1) * row_inc + cols).map(|_| ())
        };
        need(y_origin, vh, p.y.row_inc, vw)?;
        need(u_origin, ch, p.u.row_inc, cw)?;
        need(v_origin, ch, p.v.row_inc, cw)?;
        let (y, uv) = crate::swdec::i420_to_nv12(
            vw,
            vh,
            (&buf[y_origin..], p.y.row_inc),
            (&buf[u_origin..], p.u.row_inc),
            (&buf[v_origin..], p.v.row_inc),
        );
        return Ok((PixelFormat::Nv12, y, vw as u32, uv, (cw * 2) as u32));
    }

    let shift = p.shift;
    let put = |out: &mut [u8], src: &[u8]| {
        if bps == 2 && shift > 0 {
            let s = u16::from_le_bytes([src[0], src[1]]) << shift;
            out.copy_from_slice(&s.to_le_bytes());
        } else {
            out.copy_from_slice(&src[..bps]);
        }
    };

    // Both planes come from the frame pool (handed back when the
    // `VideoFrame` drops) and every byte is written below. Contiguous rows
    // are copied, or shifted by the vector packers for 16-bit samples.
    let y_stride = vw * bps;
    let mut y_plane = crate::pool::take_plane_writable(y_stride * vh);
    for (r, out) in y_plane.chunks_exact_mut(y_stride).enumerate() {
        let start = y_origin + r * p.y.row_inc;
        let row = span(buf, start, row_span(vw, p.y.col_inc, bps))?;
        if p.y.col_inc == bps && shift == 0 {
            out.copy_from_slice(&row[..y_stride]);
        } else if p.y.col_inc == bps && bps == 2 {
            crate::swdec::shift_row_16(out, &row[..y_stride], shift);
        } else {
            for (c, o) in out.chunks_exact_mut(bps).enumerate() {
                put(o, &row[c * p.y.col_inc..]);
            }
        }
    }

    let uv_stride = cw * 2 * bps;
    let mut uv_plane = crate::pool::take_plane_writable(uv_stride * ch);
    let interleaved = p.u.col_inc == 2 * bps
        && p.v.col_inc == p.u.col_inc
        && p.v.row_inc == p.u.row_inc
        && p.v.offset == p.u.offset + bps;
    // NV21 (`VUVU...`, 8-bit): one pair swap per row.
    let swapped = bps == 1
        && p.u.col_inc == 2
        && p.v.col_inc == 2
        && p.v.row_inc == p.u.row_inc
        && p.u.offset == p.v.offset + 1;
    for (r, out) in uv_plane.chunks_exact_mut(uv_stride).enumerate() {
        if interleaved && (shift == 0 || bps == 2) {
            let row = span(buf, u_origin + r * p.u.row_inc, uv_stride)?;
            if shift == 0 {
                out.copy_from_slice(row);
            } else {
                crate::swdec::shift_row_16(out, row, shift);
            }
            continue;
        }
        if swapped {
            // The same bytes the per-sample walk reads: V from v_origin,
            // U one byte on, through v_origin + 2 * cw.
            let row = span(buf, v_origin + r * p.v.row_inc, uv_stride)?;
            crate::swdec::swap_pairs_row_8(out, row);
            continue;
        }
        let u_row = span(
            buf,
            u_origin + r * p.u.row_inc,
            row_span(cw, p.u.col_inc, bps),
        )?;
        let v_row = span(
            buf,
            v_origin + r * p.v.row_inc,
            row_span(cw, p.v.col_inc, bps),
        )?;
        if bps == 2 && p.u.col_inc == 2 && p.v.col_inc == 2 {
            crate::swdec::interleave_row_16(out, u_row, v_row, shift);
            continue;
        }
        if bps == 1 && p.u.col_inc == 1 && p.v.col_inc == 1 {
            crate::swdec::interleave_row_8(out, u_row, v_row);
            continue;
        }
        for (c, o) in out.chunks_exact_mut(2 * bps).enumerate() {
            let (ou, ov) = o.split_at_mut(bps);
            put(ou, &u_row[c * p.u.col_inc..]);
            put(ov, &v_row[c * p.v.col_inc..]);
        }
    }
    Ok((
        if p.high {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        y_plane,
        y_stride as u32,
        uv_plane,
        uv_stride as u32,
    ))
}

/// Colour the output format reports (the codec's reading of the VUI).
fn signal_from_format(
    standard: Option<i32>,
    transfer: Option<i32>,
    range: Option<i32>,
) -> ColorSignal {
    ColorSignal {
        color_space: match standard {
            Some(COLOR_STANDARD_BT709) => Some(ColorSpace::Bt709),
            Some(COLOR_STANDARD_BT601_PAL | COLOR_STANDARD_BT601_NTSC) => Some(ColorSpace::Bt601),
            Some(COLOR_STANDARD_BT2020 | COLOR_STANDARD_BT2020_CONSTANT) => {
                Some(ColorSpace::Bt2020)
            }
            _ => None,
        },
        transfer: match transfer {
            Some(COLOR_TRANSFER_SDR_VIDEO) => Some(TransferFunction::Sdr),
            Some(COLOR_TRANSFER_ST2084) => Some(TransferFunction::Pq),
            Some(COLOR_TRANSFER_HLG) => Some(TransferFunction::Hlg),
            _ => None,
        },
        color_range: match range {
            Some(COLOR_RANGE_FULL) => Some(ColorRange::Full),
            Some(COLOR_RANGE_LIMITED) => Some(ColorRange::Limited),
            _ => None,
        },
        ..Default::default()
    }
}

/// `MediaFormat` colour keys for what the container signals.
fn format_color_keys(track: &VideoTrackInfo) -> (Option<i32>, Option<i32>, Option<i32>) {
    let standard = track.color_space.and_then(|c| match c {
        ColorSpace::Bt709 => Some(COLOR_STANDARD_BT709),
        ColorSpace::Bt601 => Some(COLOR_STANDARD_BT601_NTSC),
        ColorSpace::Bt2020 => Some(COLOR_STANDARD_BT2020),
        ColorSpace::DolbyVisionIpt => None,
    });
    let transfer = track.transfer.map(|t| match t {
        TransferFunction::Sdr => COLOR_TRANSFER_SDR_VIDEO,
        TransferFunction::Pq => COLOR_TRANSFER_ST2084,
        TransferFunction::Hlg => COLOR_TRANSFER_HLG,
    });
    let range = track.color_range.map(|r| match r {
        ColorRange::Full => COLOR_RANGE_FULL,
        ColorRange::Limited => COLOR_RANGE_LIMITED,
    });
    (standard, transfer, range)
}

fn guess_color_space(height: u32) -> ColorSpace {
    if height <= 576 {
        ColorSpace::Bt601
    } else {
        ColorSpace::Bt709
    }
}

/// `max-input-size` for a `w` x `h` stream: half an uncompressed 4:2:0
/// picture (6 MiB at 4K, 1.5 MiB at 1080p, far above real IDR frames),
/// at least 256 KiB. Codecs allocate every input buffer at this size, so
/// a whole picture per buffer cost 25-50 MB at 4K for nothing.
fn max_input_size(w: u32, h: u32) -> i32 {
    let w = if w == 0 { 1920 } else { w } as u64;
    let h = if h == 0 { 1080 } else { h } as u64;
    (w * h * 3 / 4).clamp(256 * 1024, i32::MAX as u64) as i32
}

fn pts_to_us(pts_secs: f64) -> i64 {
    if pts_secs.is_finite() {
        (pts_secs * 1_000_000.0).round() as i64
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// What MediaCodec on this machine offers: codecs with a usable decoder,
/// from the registered catalog (hardware ones; software ones on an
/// emulator), else by creating a decoder per MIME type.
pub fn probe() -> Result<HwProbe> {
    let api = api()?;
    let catalog = CATALOG.read().unwrap_or_else(|e| e.into_inner());
    let mut codecs = Vec::new();
    let mut profiles = Vec::new();
    let vendor = match catalog.as_ref() {
        Some(cat) => {
            for kind in Kind::ALL {
                let usable: Vec<&AndroidDecoder> = cat
                    .codecs
                    .iter()
                    .filter(|c| {
                        c.mime.eq_ignore_ascii_case(kind.mime())
                            && !is_secure(&c.name)
                            && !is_goldfish(&c.name)
                            && (c.hardware != cat.emulator)
                    })
                    .collect();
                if !usable.is_empty() {
                    codecs.push(kind.label());
                }
                for c in usable {
                    profiles.push(format!(
                        "{}: {}{}{}",
                        kind.label(),
                        c.name,
                        if c.supports_10bit { " (10-bit)" } else { "" },
                        if c.max_width > 0 {
                            format!(" up to {}x{}", c.max_width, c.max_height)
                        } else {
                            String::new()
                        }
                    ));
                }
            }
            if cat.emulator {
                "MediaCodec (emulator: Android software decoders)".to_owned()
            } else {
                format!(
                    "MediaCodec ({} hardware video decoders)",
                    cat.codecs.iter().filter(|c| c.hardware).count()
                )
            }
        }
        None => {
            for kind in Kind::ALL {
                // SAFETY: valid MIME string; a created codec is deleted at once.
                let codec = unsafe { (api.create_by_type)(kind.mime_c().as_ptr()) };
                if !codec.is_null() {
                    // SAFETY: created above, deleted once.
                    unsafe { (api.delete)(codec) };
                    codecs.push(kind.label());
                    profiles.push(format!("{}: {}", kind.label(), kind.mime()));
                }
            }
            "MediaCodec (platform default decoders)".to_owned()
        }
    };
    Ok(HwProbe {
        backend: "mediacodec",
        device: "libmediandk.so".to_owned(),
        vendor,
        profiles,
        codecs,
        zero_copy: false,
    })
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// Longest wait for a free input buffer while output keeps not draining.
const INPUT_STALL: Duration = Duration::from_secs(2);
/// Longest wait for the end-of-stream buffer when draining.
const EOS_DRAIN: Duration = Duration::from_secs(2);
/// Output wait per poll while blocked on input or draining (µs).
const POLL_US: i64 = 10_000;
/// Gap between two attempts at a free input buffer (non-blocking input)
/// after which the stall timer starts over: the caller stopped feeding for
/// a while (paused, or a full picture queue), which is no stall.
const INPUT_RETRY_GAP: Duration = Duration::from_millis(250);
/// Keyframes without parameter sets after which an H.264 / HEVC stream
/// without a configuration record is opened anyway (in-band only).
const KEYFRAMES_WITHOUT_PS: u32 = 3;
/// Packets dropped while waiting for a keyframe after which the decoder
/// stops waiting (a demuxer that never flags keyframes).
const MAX_KEYFRAME_WAIT: u32 = 600;
/// CPU pictures unpacked per drain (system-memory output). A hardware
/// decoder that ran ahead can hold a burst of finished pictures; unpacking
/// a dozen 4K P010 ones (~18 MB each, often from uncached memory) in one
/// call held the engine for ~160 ms. The rest stay in the codec, finished,
/// and come out on the next calls.
const MAX_CPU_OUTPUTS_PER_DRAIN: usize = 2;
/// Zero-copy: longest wait for a rendered picture to reach the image
/// reader, from its release (spread over calls: later ones only look).
const PICTURE_WAIT: Duration = Duration::from_millis(6);
/// Zero-copy: a rendered picture whose image did not arrive in this long
/// was dropped by the codec; the output stops waiting for it.
const PICTURE_LOST_AFTER: Duration = Duration::from_millis(250);
/// Least gap between two warnings about the same zero-copy hiccup.
const HICCUP_LOG_EVERY: Duration = Duration::from_secs(10);
/// `MediaFormat.KEY_ALLOW_FRAME_DROP` exists from this API level.
const API_ALLOW_FRAME_DROP: u32 = 31;

/// The device's API level (`ro.build.version.sdk`; 0 when unknown).
fn device_api_level() -> u32 {
    static LEVEL: OnceLock<u32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        system_property("ro.build.version.sdk")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    })
}

/// Codecs (by name, or MIME type for the platform's choice) whose
/// zero-copy output failed for a picture-size class (too few 4K GPU
/// buffers, an error before the first picture, RGB buffers): they get no
/// image reader there for a while, so the next titles do not pay for the
/// failed attempt again.
static SURFACE_REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());

fn surface_refused_for(codec: &str, uhd: bool) -> bool {
    SURFACE_REFUSALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refused(codec, uhd, Instant::now())
}

/// `lasting`: it is so by its nature. Else it counts for a while, and not at
/// all while another film of ours holds a decoder, which may be all that was
/// wrong.
fn refuse_surface(codec: &str, uhd: bool, lasting: bool) {
    if !lasting && others_open() {
        return;
    }
    let now = Instant::now();
    let until = (!lasting).then(|| now + surface_out::REFUSED_FOR);
    let mut refusals = SURFACE_REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    if refusals.refuse(codec, uhd, until, now) {
        log::info!(
            "mediacodec: {codec} gets no image reader for {} pictures {}",
            if uhd { "4K-class" } else { "sub-4K" },
            if lasting { "any more" } else { "for a while" }
        );
    }
}

/// Zero-copy start-up: packets kept for decoding again with the next kind
/// of output if this one fails before its first picture.
const REPLAY_MAX_PACKETS: usize = 96;
const REPLAY_MAX_BYTES: usize = 24 << 20;
/// Pictures of such a replay that are shown (the latest ones); the
/// earlier ones only rebuild references, like a seek pre-roll.
const REPLAY_SHOWN: usize = 3;

/// Blocking input on this thread while it lives (restores the previous
/// [`set_nonblocking_input`] setting).
struct BlockingInput(bool);

impl BlockingInput {
    fn new() -> Self {
        let was = nonblocking_input();
        set_nonblocking_input(false);
        Self(was)
    }
}

impl Drop for BlockingInput {
    fn drop(&mut self) {
        set_nonblocking_input(self.0);
    }
}

/// `maxImages` of the zero-copy image reader for `track`: the engine's
/// zero-copy queue depth for its picture size plus the display side's
/// own holders ([`surface_out::reader_max_images`]); 4K sized when the
/// size is unknown.
fn reader_max_images(track: &VideoTrackInfo, ten_bit: bool) -> i32 {
    let (w, h) = match (track.width, track.height) {
        (0, _) | (_, 0) => (3840, 2160),
        (w, h) => (w, h),
    };
    let format = if ten_bit {
        PixelFormat::P010
    } else {
        PixelFormat::Nv12
    };
    surface_out::reader_max_images(crate::engine::zero_copy_queue_limit(w, h, format, false))
}

thread_local! {
    /// Whether MediaCodec decoders called on this thread turn a packet away
    /// instead of waiting for a free input buffer.
    static NONBLOCKING_INPUT: Cell<bool> = const { Cell::new(false) };
}

/// Make MediaCodec decoders called on this thread return
/// [`PlayerError::Io`] with [`std::io::ErrorKind::WouldBlock`] when the
/// codec has no free input buffer, instead of waiting for one: the packet
/// was not consumed and is decoded again later. Pictures drained meanwhile
/// come out of the next decode or flush. The engine's worker opts in so a
/// busy codec never makes a due picture late; other callers keep the
/// blocking behaviour.
pub fn set_nonblocking_input(on: bool) {
    NONBLOCKING_INPUT.with(|c| c.set(on));
}

fn nonblocking_input() -> bool {
    NONBLOCKING_INPUT.with(Cell::get)
}

fn would_block() -> PlayerError {
    PlayerError::Io(std::io::ErrorKind::WouldBlock.into())
}

fn is_would_block(e: &PlayerError) -> bool {
    matches!(e, PlayerError::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// When a codec that keeps turning input away has stalled: attempts made
/// without long gaps between them found no free input buffer for
/// [`INPUT_STALL`].
#[derive(Debug, Default)]
struct InputStall {
    since: Option<Instant>,
    last: Option<Instant>,
}

impl InputStall {
    /// Note an attempt at `now` that found no free input buffer; `true`
    /// once the codec counts as stalled.
    fn blocked(&mut self, now: Instant) -> bool {
        let resumed = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) > INPUT_RETRY_GAP);
        if resumed || self.since.is_none() {
            self.since = Some(now);
        }
        self.last = Some(now);
        self.since
            .is_some_and(|since| now.saturating_duration_since(since) > INPUT_STALL)
    }

    /// An input buffer came free.
    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// A MediaCodec decoder for `track`.
pub fn create_video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(MediaCodecDecoder::new(track)?))
}

/// Input of one packet for [`MediaCodecDecoder::queue`].
enum Input<'a> {
    /// Queued as they are.
    Bytes(Cow<'a, [u8]>),
    /// 4-byte length-prefixed NAL units, turned into Annex B in place in
    /// the codec's input buffer (one copy instead of two).
    Len4(&'a [u8]),
}

/// One decoded picture: unpacked into system memory, or still in the
/// codec's hardware buffer (zero-copy).
#[derive(Debug)]
enum Out {
    Cpu(VideoFrame),
    Gpu(ZeroCopyFrame),
}

fn cpu_frames(out: Vec<Out>) -> Vec<VideoFrame> {
    out.into_iter()
        .filter_map(|o| match o {
            Out::Cpu(f) => Some(f),
            Out::Gpu(_) => None,
        })
        .collect()
}

fn gpu_frames(out: Vec<Out>) -> Vec<ZeroCopyFrame> {
    out.into_iter()
        .filter_map(|o| match o {
            Out::Gpu(f) => Some(f),
            Out::Cpu(_) => None,
        })
        .collect()
}

/// A picture dequeued from the codec in zero-copy mode and not rendered
/// yet: it waits for room in the image reader.
#[derive(Debug, Clone, Copy)]
struct HeldOutput {
    idx: usize,
    ts_ns: i64,
    pts: f64,
}

struct MediaCodecDecoder {
    api: &'static Api,
    kind: Kind,
    track: VideoTrackInfo,
    codec: Option<Codec>,
    name: String,
    /// `None` until the parameter sets are known (in-band streams).
    csd: Option<Csd>,
    nal_length_size: u8,
    ten_bit: bool,
    need_keyframe: bool,
    keyframe_wait: u32,
    keyframes_without_ps: u32,
    resend_csd: bool,
    /// Annex B staging buffer of [`Self::prepare`], reused per packet.
    stage: Vec<u8>,
    eos_sent: bool,
    layout: Option<OutLayout>,
    planes: Option<Planes>,
    /// Colour from the output format.
    signal: ColorSignal,
    track_signal: ColorSignal,
    sei_hdr: HdrMetadata,
    /// The stream carries HDR10+ (ST 2094-40) SEI messages.
    hdr10_plus: bool,
    seek_floor: Option<f64>,
    /// Which access units a seek pre-roll may leave unqueued (H.264 /
    /// HEVC).
    pre_roll: Option<PreRollGate>,
    /// Access units not queued before the current seek floor.
    skipped_decodes: u32,
    /// Configure with `operating-rate` (cleared for a codec that refused
    /// a configuration carrying it).
    use_operating_rate: bool,
    /// An input buffer dequeued before [`Self::prepare`] (non-blocking
    /// input) and not filled yet. Invalid after `AMediaCodec_flush` or a
    /// reopen, so both clear it.
    free_input: Option<usize>,
    /// Pictures drained while a packet was turned away for want of an
    /// input buffer, handed out first by the next decode or flush.
    ready: Vec<Out>,
    input_stall: InputStall,
    /// The codec renders into [`Self::reader`] (zero-copy) instead of
    /// handing out ByteBuffers.
    surface_mode: bool,
    /// The first decode chose the output mode (the codec opens then).
    mode_chosen: bool,
    /// The image reader failed for this stream (no reader, no codec took
    /// the Surface, or its buffers are not YUV).
    surface_refused: bool,
    /// Input was queued since the codec opened (a mode switch then waits
    /// for the next keyframe).
    queued_any: bool,
    /// The zero-copy output's image reader. Declared after `codec`, so a
    /// dropped decoder deletes the codec before the reader (images still
    /// on screen keep the reader itself alive).
    reader: Option<ImageReader>,
    /// Zero-copy: output buffers dequeued and waiting for room in the
    /// reader, oldest first. Their indices are invalid after a flush or
    /// once the codec is gone, so both clear it.
    held: VecDeque<HeldOutput>,
    /// Pictures rendered into the reader and not acquired yet, oldest
    /// first (at most [`surface_out::MAX_IN_FLIGHT`]).
    rendered: VecDeque<Rendered>,
    /// The end-of-stream output buffer came out (after [`Self::eos_sent`]).
    eos_out: bool,
    /// Zero-copy end of stream: when the last picture came out (the
    /// drain gives up after [`EOS_DRAIN`] without one).
    eos_progress: Option<Instant>,
    /// Acquires refused with `MAX_IMAGES_ACQUIRED`.
    reader_full: RateLimited,
    /// Rendered pictures whose image never arrived.
    lost_pictures: RateLimited,
    /// Logged the first zero-copy picture's buffer format.
    logged_buffer: bool,
    /// The stream's pictures are in the 4K class ([`surface_out::uhd_class`]).
    uhd: bool,
    /// This kind of output showed a picture in this stream: from then on an
    /// error is no longer taken as the decoder not being able to.
    pictures_shown: bool,
    /// Errors since the last picture.
    faults: Faults,
    /// When the codec was opened again after failing in mid-stream.
    reopens: Vec<Instant>,
    /// It was just now, and knows nothing of the film
    /// ([`VideoDecoder::restarted`]).
    restarted: bool,
    /// The film's speed, for the codec's clock.
    speed: f64,
    /// The device's own decoders took the stream and could not decode it:
    /// Android's.
    software_only: bool,
    /// Packets since the last keyframe before the first zero-copy picture.
    replay: Replay<Packet>,
    /// Pictures before this time (s) of a replay are not shown.
    replay_floor: Option<f64>,
    /// Direct-to-display output of this stream ([`direct`]).
    direct: direct::DirectState,
    /// Zero-copy start-up watchdog: packets fed to this codec and when the
    /// first was, while it gave out no output buffer at all.
    silent_inputs: u32,
    silent_since: Option<Instant>,
    /// This codec gave out an output buffer.
    outputs_seen: bool,
}

impl MediaCodecDecoder {
    fn new(track: &VideoTrackInfo) -> Result<Self> {
        let kind = Kind::from_codec(&track.codec).ok_or_else(|| {
            PlayerError::UnsupportedCodec(format!("no MediaCodec decoder for {:?}", track.codec))
        })?;
        let api = api()?;
        let (csd, nal_length_size) = match csd_from_track(kind, track) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("mediacodec: configuration record ignored ({e}); waiting for in-band parameter sets");
                let nls = match track.nal_length_size {
                    n @ (1 | 2 | 4) => n,
                    _ => 0,
                };
                (None, nls)
            }
        };
        let mut dec = Self {
            api,
            kind,
            ten_bit: wants_ten_bit(track, csd.as_ref()),
            sei_hdr: csd.as_ref().map(|c| c.hdr).unwrap_or_default(),
            hdr10_plus: false,
            track: track.clone(),
            codec: None,
            name: "mediacodec".to_owned(),
            csd,
            nal_length_size,
            need_keyframe: true,
            keyframe_wait: 0,
            keyframes_without_ps: 0,
            resend_csd: false,
            stage: Vec::new(),
            eos_sent: false,
            layout: None,
            planes: None,
            signal: ColorSignal::default(),
            track_signal: ColorSignal::from_track(track),
            seek_floor: None,
            pre_roll: match kind {
                Kind::H264 => Some(PreRollGate::new(NalCodec::H264)),
                Kind::Hevc => Some(PreRollGate::new(NalCodec::Hevc)),
                Kind::Vp9 | Kind::Av1 => None,
            },
            skipped_decodes: 0,
            use_operating_rate: true,
            free_input: None,
            ready: Vec::new(),
            input_stall: InputStall::default(),
            surface_mode: false,
            mode_chosen: false,
            surface_refused: false,
            queued_any: false,
            reader: None,
            held: VecDeque::new(),
            rendered: VecDeque::new(),
            eos_out: false,
            eos_progress: None,
            reader_full: RateLimited::default(),
            lost_pictures: RateLimited::default(),
            logged_buffer: false,
            uhd: surface_out::uhd_class(track.width, track.height),
            pictures_shown: false,
            faults: Faults::default(),
            reopens: Vec::new(),
            restarted: false,
            speed: 1.0,
            software_only: false,
            replay: Replay::new(REPLAY_MAX_PACKETS, REPLAY_MAX_BYTES),
            replay_floor: None,
            direct: direct::DirectState::default(),
            silent_inputs: 0,
            silent_since: None,
            outputs_seen: false,
        };
        dec.note_csd();
        // The codec opens on the first decode, in the output mode that
        // asks for (zero-copy or system memory): opening it here would
        // guess the mode and open twice when the guess is wrong. A refusal
        // then fails the first decodes, which the engine answers with the
        // software decoder.
        Ok(dec)
    }

    /// Input format for one attempt with `color_format`.
    fn input_format(&self, color_format: i32) -> Result<Format> {
        let f = Format::new(self.api)?;
        let (w, h) = match (self.track.width, self.track.height) {
            (0, _) | (_, 0) => (1920, 1080),
            (w, h) => (w, h),
        };
        f.set_str(c"mime", self.kind.mime_c());
        f.set_i32(c"width", w as i32);
        f.set_i32(c"height", h as i32);
        f.set_i32(c"max-input-size", max_input_size(w, h));
        f.set_i32(c"color-format", color_format);
        // Realtime.
        f.set_i32(c"priority", 0);
        if color_format == COLOR_FORMAT_SURFACE && device_api_level() >= API_ALLOW_FRAME_DROP {
            // The reader's BufferQueue would otherwise replace a picture
            // not acquired yet with the next; the output only renders a
            // picture the reader has room for (see `held`).
            f.set_i32(c"allow-frame-drop", 0);
        }
        if self.use_operating_rate {
            if let Some(rate) = self.rate() {
                f.set_i32(c"operating-rate", rate);
            }
        }
        let (standard, transfer, range) = format_color_keys(&self.track);
        if let Some(v) = standard {
            f.set_i32(c"color-standard", v);
        }
        if let Some(v) = transfer {
            f.set_i32(c"color-transfer", v);
        }
        if let Some(v) = range {
            f.set_i32(c"color-range", v);
        }
        if let Some(csd) = &self.csd {
            if let Some(c) = &csd.csd0 {
                f.set_buffer(c"csd-0", c);
            }
            if let Some(c) = &csd.csd1 {
                f.set_buffer(c"csd-1", c);
            }
        }
        Ok(f)
    }

    /// `operating-rate` for this film at its speed.
    fn rate(&self) -> Option<i32> {
        let (w, h) = (self.track.width, self.track.height);
        operating_rate(w, h, self.track.fps * self.speed)
    }

    /// Opens one codec with `open`: asking for the film's rate (if `rate`),
    /// without where it refuses that; and once more when a film that is being
    /// closed held a decoder until now.
    fn open_one(&mut self, rate: bool, open: impl Fn(&Self) -> Result<Codec>) -> Result<Codec> {
        let once = |dec: &mut Self| {
            dec.use_operating_rate = rate;
            let opened = open(dec);
            if rate && opened.as_ref().is_err_and(OperatingRateRefused::is) {
                // Some codecs refuse a configuration carrying
                // `operating-rate`: the same codec once more without it.
                dec.use_operating_rate = false;
                return open(dec);
            }
            opened
        };
        match once(self) {
            Err(e) if others_left() => {
                log::info!("mediacodec: {e}; asking again now that the film before let go");
                once(self)
            }
            done => done,
        }
    }

    /// Create, configure and start one codec (`name`, or the platform's
    /// choice for the MIME type).
    fn try_open(&self, name: Option<&str>, color_format: i32) -> Result<Codec> {
        let api = self.api;
        let ptr = match name {
            Some(n) => {
                let cname = CString::new(n).map_err(|_| hwdec("codec name contains NUL"))?;
                // SAFETY: valid NUL-terminated name.
                unsafe { (api.create_by_name)(cname.as_ptr()) }
            }
            // SAFETY: valid NUL-terminated MIME type.
            None => unsafe { (api.create_by_type)(self.kind.mime_c().as_ptr()) },
        };
        if ptr.is_null() {
            return Err(hwdec(format!(
                "cannot create {}",
                name.unwrap_or(self.kind.mime())
            )));
        }
        // From here the codec is stopped and deleted on every error path.
        let codec = Codec::new(api, ptr, name.unwrap_or(self.kind.mime()));
        let format = self.input_format(color_format)?;
        let window = if color_format == COLOR_FORMAT_SURFACE {
            self.reader
                .as_ref()
                .map(ImageReader::window)
                .ok_or_else(|| hwdec("no image reader for Surface output"))?
        } else {
            std::ptr::null_mut()
        };
        // SAFETY: live codec and format; the reader's window (zero-copy) or
        // no surface (ByteBuffer output), no crypto, decoder flags. The
        // reader outlives the codec (see `MediaCodecDecoder::reader`).
        let status =
            unsafe { (api.configure)(codec.ptr, format.ptr, window, std::ptr::null_mut(), 0) };
        drop(format);
        if status != AMEDIA_OK && self.use_operating_rate && self.rate().is_some() {
            return Err(OperatingRateRefused.into_error(&codec.name, color_format, status));
        }
        if status != AMEDIA_OK {
            return Err(hwdec(format!(
                "{} refused the configuration (colour format {color_format:#x}): status {status}",
                codec.name
            )));
        }
        // SAFETY: configured codec.
        let status = unsafe { (api.start)(codec.ptr) };
        if status != AMEDIA_OK {
            return Err(hwdec(format!(
                "{} did not start: status {status}",
                codec.name
            )));
        }
        Ok(codec)
    }

    /// The decoders to try for this stream, in order (`None`: the platform's
    /// choice, which is all there is without a catalog).
    fn candidates(&self) -> Vec<Option<String>> {
        let catalog = CATALOG.read().unwrap_or_else(|e| e.into_inner());
        let Some(c) = catalog.as_ref() else {
            return vec![None];
        };
        let (w, h) = (self.track.width, self.track.height);
        candidate_names(&c.codecs, c.emulator, self.kind, self.ten_bit, w, h)
            .into_iter()
            .filter(|n| !self.software_only || is_android_software(n))
            .map(Some)
            .collect()
    }

    /// The device's decoder took the stream and gives errors instead of
    /// pictures: Android's own, if one takes pictures of this size.
    fn go_on_in_software(&mut self, reason: &str) -> bool {
        let software = |n: &Option<String>| n.as_deref().is_some_and(is_android_software);
        if self.pictures_shown || self.software_only || !self.candidates().iter().any(software) {
            return false;
        }
        log::warn!("{} cannot decode this ({reason}); Android's own", self.name);
        self.software_only = true;
        self.restarted = true;
        self.close_codec();
        true
    }

    /// Opens the codec for the stream, in the output mode chosen or the next
    /// one that can be had.
    fn open_codec(&mut self) -> Result<()> {
        self.direct.single_layer = None;
        let names = self.candidates();
        let surface = self.surface_mode;
        let mut last = hwdec(format!("no MediaCodec decoder for {}", self.kind.mime()));
        for (i, names) in runs(&names).enumerate() {
            // (What only software can decode needs no window of its own.)
            self.surface_mode = surface && (i == 0 || self.reader_possible());
            match self.open_first_of(names, i == 0) {
                Ok(()) => return Ok(()),
                Err(e) if is_would_block(&e) => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Opens the first of `names` that opens at all: on the display's window
    /// (`display`, and the stream is to go there), into an image reader, in
    /// system memory.
    fn open_first_of(&mut self, names: &[Option<String>], display: bool) -> Result<()> {
        if self.surface_mode && display && self.wants_direct() {
            match self.open_direct_codec(names) {
                Ok(()) => return Ok(()),
                Err(_) if self.window_died_while_opening() => return Err(would_block()),
                Err(e) => self.direct_refused(&e),
            }
        }
        if self.surface_mode && self.reader_possible() {
            match self.open_surface_codec(names) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::warn!("mediacodec: zero-copy refused: {e}; using system-memory output");
                    self.surface_refused = true;
                }
            }
        }
        self.surface_mode = false;
        self.reader = None;
        let color_formats: &[i32] = if self.ten_bit {
            &[COLOR_FORMAT_YUVP010, COLOR_FORMAT_YUV420_FLEXIBLE]
        } else {
            &[COLOR_FORMAT_YUV420_FLEXIBLE]
        };
        let mime = self.kind.mime();
        let remembered = remembered_choice(mime, self.ten_bit);
        let attempts = ordered_attempts(names, color_formats, remembered.as_ref());
        let mut last = hwdec(format!("no MediaCodec decoder for {mime}"));
        for (name, cf) in &attempts {
            let (name, cf) = (name.as_deref(), *cf);
            // The remembered pair also says whether it took
            // `operating-rate`.
            let remembered_rate = remembered
                .as_ref()
                .filter(|r| r.name.as_deref() == name && r.color_format == cf)
                .map(|r| r.operating_rate);
            let rate = remembered_rate.unwrap_or(true);
            match self.open_one(rate, |dec| dec.try_open(name, cf)) {
                Ok(codec) => {
                    remember_choice(
                        mime,
                        self.ten_bit,
                        Opened {
                            name: name.map(str::to_owned),
                            color_format: cf,
                            operating_rate: self.use_operating_rate,
                        },
                    );
                    log::info!(
                        "mediacodec: {} decoding {} {}x{}{}",
                        codec.name,
                        self.kind.label(),
                        self.track.width,
                        self.track.height,
                        if self.ten_bit { " (10-bit)" } else { "" }
                    );
                    self.name = format!("mediacodec ({})", codec.name);
                    self.codec = Some(codec);
                    self.opened();
                    return Ok(());
                }
                Err(e) => {
                    log::debug!("mediacodec: {e}");
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// State reset for a freshly opened codec.
    fn opened(&mut self) {
        self.free_input = None;
        self.input_stall.clear();
        self.layout = None;
        self.planes = None;
        self.eos_sent = false;
        self.need_keyframe = true;
        self.queued_any = false;
        self.outputs_seen = false;
        self.silent_inputs = 0;
        self.silent_since = None;
        self.faults.clear();
        self.clear_surface_output();
    }

    /// Closes the codec, and the reader it renders into after it. The next
    /// one opens with a later packet and starts at a keyframe.
    fn close_codec(&mut self) {
        self.codec = None;
        self.reader = None;
        self.ready.clear();
        self.clear_surface_output();
        self.free_input = None;
        self.input_stall.clear();
        self.need_keyframe = true;
        self.resend_csd = true;
        self.faults.clear();
    }

    /// Forgets the zero-copy output state of a codec that was flushed or
    /// closed (its output indices are invalid now).
    fn clear_surface_output(&mut self) {
        self.held.clear();
        self.rendered.clear();
        self.eos_out = false;
        self.eos_progress = None;
    }

    /// Opens the first of `names` that renders into an image reader
    /// (zero-copy output).
    fn open_surface_codec(&mut self, names: &[Option<String>]) -> Result<()> {
        android_image::zero_copy_available().map_err(hwdec)?;
        let mime = self.kind.mime();
        let names: Vec<&Option<String>> = names
            .iter()
            .filter(|n| !surface_refused_for(n.as_deref().unwrap_or(mime), self.uhd))
            .collect();
        if names.is_empty() {
            return Err(hwdec(format!(
                "it failed before on this decoder at this picture size ({}x{})",
                self.track.width, self.track.height
            )));
        }
        if self.reader.is_none() {
            let max_images = reader_max_images(&self.track, self.ten_bit);
            let reader =
                ImageReader::new(self.track.width, self.track.height, max_images).map_err(hwdec)?;
            log::debug!("mediacodec: image reader holds {max_images} pictures");
            self.reader = Some(reader);
        }
        let mut last = hwdec(format!("no MediaCodec decoder for {}", self.kind.mime()));
        for name in names {
            let name = name.as_deref();
            match self.open_one(true, |dec| dec.try_open(name, COLOR_FORMAT_SURFACE)) {
                Ok(codec) => {
                    log::info!(
                        "mediacodec: {} decoding {} {}x{}{} into hardware buffers",
                        codec.name,
                        self.kind.label(),
                        self.track.width,
                        self.track.height,
                        if self.ten_bit { " (10-bit)" } else { "" }
                    );
                    self.name = format!("mediacodec ({}, zero-copy)", codec.name);
                    self.codec = Some(codec);
                    self.opened();
                    if let Some(reader) = &self.reader {
                        reader.discard_waiting();
                    }
                    return Ok(());
                }
                Err(e) => {
                    log::debug!("mediacodec: {e}");
                    refuse_surface(name.unwrap_or(mime), self.uhd, false);
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Switches between zero-copy and system-memory output. The first
    /// call only picks the mode (the codec opens with the first input);
    /// later switches reopen the codec (now, when its configuration is
    /// known), and after queued input the next picture waits for a
    /// keyframe.
    fn set_surface_mode(&mut self, surface: bool) -> Result<()> {
        if !self.mode_chosen && self.codec.is_none() {
            self.mode_chosen = true;
            self.surface_mode = surface;
            if !surface {
                self.reader = None;
            }
            return Ok(());
        }
        self.mode_chosen = true;
        if self.surface_mode == surface {
            return Ok(());
        }
        log::info!(
            "mediacodec: switching to {} output",
            if surface {
                "zero-copy"
            } else {
                "system-memory"
            }
        );
        self.close_codec();
        self.pictures_shown = false;
        self.surface_mode = surface;
        if self.csd.is_some() {
            self.open_codec()?;
        }
        Ok(())
    }

    /// Feed the parameter sets of the configuration record to the
    /// pre-roll gate.
    fn note_csd(&mut self) {
        if let (Some(gate), Some(csd)) = (self.pre_roll.as_mut(), self.csd.as_ref()) {
            gate.observe_config(bitstream::split_annexb_nals(&csd.prefix));
        }
    }

    /// Reads what a packet says about its stream before a decoder is chosen
    /// for it. `false`: nothing can begin with it, and it is left out.
    fn begins_with(&mut self, packet: &Packet) -> bool {
        if !self.kind.uses_nals() {
            return true;
        }
        let Ok(nals) = packet_nals(&packet.data, self.nal_length_size) else {
            // (What is wrong with it is said where it is decoded.)
            return true;
        };
        if !packet.is_keyframe && !has_random_access(self.kind, &nals) {
            return false;
        }
        self.note_keyframe(&nals);
        true
    }

    /// The HDR10, HDR10+ and Dolby Vision metadata that a keyframe carries.
    fn note_keyframe(&mut self, nals: &[&[u8]]) {
        if self.kind != Kind::Hevc {
            return;
        }
        if self.codec.is_none() {
            self.direct.rpu = dovi_rpu::has_rpu(nals);
        }
        for nal in nals {
            if let Some(h) = bitstream::hevc::sei_hdr_metadata(nal) {
                self.sei_hdr = h.merge_fallback(&self.sei_hdr);
            }
            if !self.hdr10_plus
                && matches!(
                    bitstream::hevc::sei_dynamic_hdr_metadata(nal),
                    Some(bitstream::DynamicHdrMetadata::Hdr10Plus(_))
                )
            {
                // In-band ST 2094-40 SEI: a decoder that knows HDR10+
                // passes it on with its pictures (direct output).
                self.hdr10_plus = true;
            }
        }
    }

    /// Input bytes for one packet (Annex B for H.264 / HEVC, parameter
    /// sets re-sent ahead of the first keyframe after a flush), or `None`
    /// to skip it while waiting for a keyframe / parameter sets, or while
    /// a seek pre-roll drops an access unit nothing depends on. VP9 / AV1
    /// packets are borrowed as they are, and so are 4-byte length-prefixed
    /// ones (rewritten in the codec's input buffer, [`Input::Len4`]); the
    /// other Annex B rewrites reuse [`Self::stage`] (handed back with
    /// [`Self::restage`]).
    fn prepare<'a>(&mut self, packet: &'a Packet) -> Result<Option<Input<'a>>> {
        if !self.kind.uses_nals() {
            if self.need_keyframe && !packet.is_keyframe {
                self.keyframe_wait += 1;
                if self.keyframe_wait < MAX_KEYFRAME_WAIT {
                    return Ok(None);
                }
            }
            if self.codec.is_none() {
                self.open_codec()?;
            }
            self.need_keyframe = false;
            self.keyframe_wait = 0;
            return Ok(Some(Input::Bytes(Cow::Borrowed(&packet.data))));
        }
        let nals = packet_nals(&packet.data, self.nal_length_size)?;
        let keyframe = packet.is_keyframe || has_random_access(self.kind, &nals);
        let mut scan = AuScan::default();
        if let Some(gate) = self.pre_roll.as_mut() {
            for nal in &nals {
                gate.scan(&mut scan, nal);
            }
        }
        // Seek pre-roll: an access unit no later picture depends on, well
        // before the floor, is not queued at all (its picture would only
        // be dropped on output).
        if !self.need_keyframe
            && self.codec.is_some()
            && bitstream::seek_skips_decode(self.seek_floor, packet.pts_secs)
            && self.pre_roll.as_ref().is_some_and(|g| g.disposable(&scan))
        {
            self.skipped_decodes += 1;
            return Ok(None);
        }
        if self.need_keyframe && !keyframe {
            self.keyframe_wait += 1;
            if self.keyframe_wait < MAX_KEYFRAME_WAIT || self.codec.is_none() {
                return Ok(None);
            }
        }
        if keyframe {
            self.note_keyframe(&nals);
        }
        if self.codec.is_none() {
            if self.csd.is_none() {
                match csd_from_nals(self.kind, &nals) {
                    Some(csd) => {
                        self.ten_bit |= csd.ten_bit;
                        self.sei_hdr = csd.hdr.merge_fallback(&self.sei_hdr);
                        self.csd = Some(csd);
                        self.note_csd();
                    }
                    None => {
                        self.keyframes_without_ps += 1;
                        if self.keyframes_without_ps < KEYFRAMES_WITHOUT_PS {
                            return Ok(None);
                        }
                        log::info!(
                            "mediacodec: no parameter sets on keyframes; configuring without CSD"
                        );
                        self.csd = Some(Csd::default());
                    }
                }
            }
            self.open_codec()?;
        }
        let single = self.direct.single_layer.as_mut();
        let single = single.map(|layers| layers.access_unit(&nals));
        let nals: Vec<&[u8]> = match &single {
            Some(units) => units.iter().map(AsRef::as_ref).collect(),
            None => nals,
        };
        let in_band = has_parameter_sets(self.kind, &nals);
        let prefix = (keyframe && self.resend_csd && !in_band)
            .then(|| self.csd.as_ref().map(|c| c.prefix.as_slice()))
            .flatten()
            .filter(|p| !p.is_empty());
        let single_copy = prefix.is_none()
            && single.is_none()
            && self.nal_length_size == 4
            && bitstream::walk_avcc4(&packet.data, |_| {});
        let input = if single_copy {
            Input::Len4(&packet.data)
        } else {
            let mut out = std::mem::take(&mut self.stage);
            out.clear();
            out.reserve(packet.data.len() + nals.len() * 4 + 256);
            if let Some(prefix) = prefix {
                out.extend_from_slice(prefix);
            }
            for nal in &nals {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
            Input::Bytes(Cow::Owned(out))
        };
        if keyframe {
            self.resend_csd = false;
        }
        self.need_keyframe = false;
        self.keyframe_wait = 0;
        Ok(Some(input))
    }

    /// Keep an Annex B buffer from [`Self::prepare`] for the next packet
    /// (unless it grew far beyond a normal access unit).
    fn restage(&mut self, data: Cow<'_, [u8]>) {
        if let Cow::Owned(buf) = data {
            if buf.capacity() <= 8 << 20 {
                self.stage = buf;
            }
        }
    }

    fn codec_ptr(&self) -> Result<*mut AMediaCodec> {
        self.codec
            .as_ref()
            .map(|c| c.ptr)
            .ok_or_else(|| hwdec("MediaCodec is not open"))
    }

    /// Queue one input buffer, draining output while the codec has no
    /// free input buffer. With `len4_in_place`, `data` is 4-byte length-
    /// prefixed NAL units that [`bitstream::walk_avcc4`] accepted: their
    /// lengths become start codes in the input buffer after the copy.
    fn queue(
        &mut self,
        data: &[u8],
        len4_in_place: bool,
        pts_us: i64,
        flags: u32,
        frames: &mut Vec<Out>,
    ) -> Result<()> {
        let api = self.api;
        let start = Instant::now();
        let mut timeout = 0i64;
        let mut free = self.free_input.take();
        loop {
            let codec = self.codec_ptr()?;
            let idx = match free.take() {
                Some(idx) => idx as isize,
                // SAFETY: live codec.
                None => unsafe { (api.dequeue_input)(codec, timeout) },
            };
            if let Some(idx) = surface_out::buffer_index(idx) {
                let mut cap = 0usize;
                // SAFETY: `idx` was just dequeued; the buffer is valid for
                // `cap` bytes until queued.
                let ptr = unsafe { (api.get_input_buffer)(codec, idx, &mut cap) };
                let (len, flags) = if ptr.is_null() || data.len() > cap {
                    log::warn!(
                        "mediacodec: {}-byte access unit does not fit the {cap}-byte input buffer; skipped",
                        data.len()
                    );
                    self.need_keyframe = true;
                    (0, flags)
                } else {
                    // SAFETY: `ptr` is valid for `cap >= data.len()` bytes,
                    // ours until the buffer is queued below.
                    unsafe {
                        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                        if len4_in_place {
                            let buf = std::slice::from_raw_parts_mut(ptr, data.len());
                            let rewritten = bitstream::avcc4_to_annexb_in_place(buf);
                            debug_assert!(rewritten, "walk_avcc4 accepted the packet");
                        }
                    }
                    (data.len(), flags)
                };
                // SAFETY: returns the dequeued buffer with `len` valid bytes.
                let status = unsafe {
                    (api.queue_input)(codec, idx, 0 as libc::off_t, len, pts_us as u64, flags)
                };
                if status != AMEDIA_OK {
                    self.faults.note_answer(status.into());
                    return Err(hwdec(format!(
                        "AMediaCodec_queueInputBuffer: status {status}"
                    )));
                }
                self.queued_any = true;
                return Ok(());
            }
            if idx != INFO_TRY_AGAIN_LATER {
                self.faults.note_answer(idx as i64);
                return Err(hwdec(format!("AMediaCodec_dequeueInputBuffer: {idx}")));
            }
            // No free input: take pictures out so the codec can move on.
            let before = frames.len();
            self.drain(frames, POLL_US)?;
            timeout = if frames.len() > before { 0 } else { POLL_US };
            if start.elapsed() > INPUT_STALL {
                return Err(hwdec("MediaCodec stopped accepting input"));
            }
        }
    }

    /// A free input buffer without waiting: ready output is drained once
    /// in between when the codec has none. `None` while it still has none
    /// (an error once that went on for [`INPUT_STALL`]).
    fn try_dequeue_input(&mut self, frames: &mut Vec<Out>) -> Result<Option<usize>> {
        let api = self.api;
        for attempt in 0..2 {
            let codec = self.codec_ptr()?;
            // SAFETY: live codec.
            let idx = unsafe { (api.dequeue_input)(codec, 0) };
            if let Some(idx) = surface_out::buffer_index(idx) {
                self.input_stall.clear();
                return Ok(Some(idx));
            }
            if idx != INFO_TRY_AGAIN_LATER {
                self.faults.note_answer(idx as i64);
                return Err(hwdec(format!("AMediaCodec_dequeueInputBuffer: {idx}")));
            }
            if attempt == 0 {
                // Taking pictures out is what lets the codec move on.
                self.drain(frames, 0)?;
            }
        }
        if (!self.held.is_empty() && !self.reader_has_room()) || self.direct_full(false) {
            // Zero-copy backpressure, not a stall: the display side holds
            // every image the reader allows (or every buffer direct output
            // may lend) and the codec's finished pictures wait for one to
            // come back.
            self.input_stall.clear();
            return Ok(None);
        }
        if self.input_stall.blocked(Instant::now()) {
            return Err(hwdec("MediaCodec stopped accepting input"));
        }
        Ok(None)
    }

    /// Decode `packet` into `frames`; see [`set_nonblocking_input`] for
    /// the would-block case (checked before the packet is looked at, so a
    /// packet turned away leaves no trace).
    fn decode_into(&mut self, packet: &Packet, frames: &mut Vec<Out>) -> Result<()> {
        if nonblocking_input() && self.codec.is_some() && self.free_input.is_none() {
            let idx = self.try_dequeue_input(frames)?.ok_or_else(would_block)?;
            self.free_input = Some(idx);
        }
        let Some(input) = self.prepare(packet)? else {
            return Ok(());
        };
        let pts_us = pts_to_us(packet.pts_secs);
        let queued = match input {
            Input::Len4(data) => self.queue(data, true, pts_us, 0, frames),
            Input::Bytes(data) => {
                let queued = self.queue(&data, false, pts_us, 0, frames);
                self.restage(data);
                queued
            }
        };
        queued?;
        self.drain(frames, 0)?;
        Ok(())
    }

    /// Take every ready output buffer (waiting up to `timeout_us` for the
    /// first). `true` once the end-of-stream buffer came out.
    ///
    /// System-memory output unpacks at most [`MAX_CPU_OUTPUTS_PER_DRAIN`]
    /// pictures per call; zero-copy output dequeues every ready buffer
    /// into [`Self::held`] and renders as many into the image reader as it
    /// has room for ([`Self::pump_surface`]).
    fn drain(&mut self, frames: &mut Vec<Out>, timeout_us: i64) -> Result<bool> {
        let api = self.api;
        if self.surface_mode {
            // Rendering held pictures first hands buffers back to the codec.
            self.pump_surface(frames)?;
        }
        let mut timeout = timeout_us;
        let mut unpacked = 0usize;
        let result = loop {
            if !self.surface_mode && unpacked >= MAX_CPU_OUTPUTS_PER_DRAIN {
                break Ok(false);
            }
            if self.direct_full(timeout_us > 0) {
                // Direct output lent out all it may: the rest stay in the
                // codec until a lease comes back.
                break Ok(false);
            }
            let codec = self.codec_ptr()?;
            let mut info = AMediaCodecBufferInfo::default();
            // SAFETY: live codec, valid info pointer.
            let idx = unsafe { (api.dequeue_output)(codec, &mut info, timeout) };
            timeout = 0;
            let Some(idx) = surface_out::buffer_index(idx) else {
                match idx {
                    INFO_TRY_AGAIN_LATER => break Ok(false),
                    INFO_OUTPUT_FORMAT_CHANGED => self.read_output_format()?,
                    INFO_OUTPUT_BUFFERS_CHANGED => {}
                    other => {
                        self.faults.note_answer(other as i64);
                        return Err(hwdec(format!("AMediaCodec_dequeueOutputBuffer: {other}")));
                    }
                }
                continue;
            };
            let eos = info.flags & BUFFER_FLAG_END_OF_STREAM != 0;
            self.outputs_seen = true;
            self.faults.clear();
            if self.direct_active() {
                frames.extend(self.direct_output(codec, idx, &info));
            } else if self.surface_mode {
                self.hold_output(codec, idx, &info);
            } else {
                let before = frames.len();
                let res = self.take_output(codec, idx, &info, frames);
                // SAFETY: `idx` was dequeued above and is released once.
                unsafe { (api.release_output)(codec, idx, false) };
                res?;
                unpacked += frames.len() - before;
            }
            if eos {
                break Ok(true);
            }
        };
        if self.surface_mode {
            self.pump_surface(frames)?;
        }
        result
    }

    /// Zero-copy: keeps the output buffer `idx` described by `info` in
    /// [`Self::held`] when it is a picture to show, else releases it
    /// unrendered (codec config, empty end of stream, before the seek
    /// floor).
    fn hold_output(&mut self, codec: *mut AMediaCodec, idx: usize, info: &AMediaCodecBufferInfo) {
        let pts = info.presentation_time_us as f64 / 1_000_000.0;
        let picture = info.flags & BUFFER_FLAG_CODEC_CONFIG == 0
            && !(info.size <= 0 && info.flags & BUFFER_FLAG_END_OF_STREAM != 0)
            && self.is_to_show(pts);
        if !picture {
            // SAFETY: `idx` was just dequeued and is released once.
            unsafe { (self.api.release_output)(codec, idx, false) };
            return;
        }
        self.held.push_back(HeldOutput {
            idx,
            // MediaCodec stamps a rendered picture with its presentation
            // time in ns.
            ts_ns: info.presentation_time_us.saturating_mul(1000),
            pts,
        });
    }

    /// Whether a picture that came out is one to show: not before a jump's
    /// target, nor one of a replay's first ([`Self::replay_floor`]).
    fn is_to_show(&mut self, pts: f64) -> bool {
        if self.seek_floor.is_some_and(|f| pts < f - 0.001) {
            return false;
        }
        if self.replay_floor.is_some_and(|f| pts < f - 0.001) {
            return false;
        }
        self.replay_floor = None;
        true
    }

    /// Zero-copy: the reader can hand out the image of one more rendered
    /// picture ([`surface_out::may_render`]).
    fn reader_has_room(&self) -> bool {
        self.reader.as_ref().is_some_and(|r| {
            surface_out::may_render(r.alive(), self.rendered.len(), r.max_images())
        })
    }

    /// Zero-copy: collects the image of the picture in flight (waiting for
    /// it up to [`PICTURE_WAIT`] after its release), then renders the next
    /// held picture while the reader has room, one at a time, each
    /// acquired before the next is rendered.
    fn pump_surface(&mut self, frames: &mut Vec<Out>) -> Result<()> {
        loop {
            if let Some(front) = self.rendered.front() {
                let deadline = front.at + PICTURE_WAIT;
                if self.collect_rendered(frames, deadline)? {
                    continue;
                }
                let lost = surface_out::expire_lost(
                    &mut self.rendered,
                    Instant::now(),
                    PICTURE_LOST_AFTER,
                );
                if lost == 0 {
                    // Still on its way: collected by a later call.
                    return Ok(());
                }
                if !self.pictures_shown {
                    // The reader never got a buffer (e.g. none could be
                    // allocated): zero-copy output does not work here.
                    return Err(hwdec(
                        "the first rendered picture never reached the image reader",
                    ));
                }
                if let Some(n) = self.lost_pictures.note(Instant::now(), HICCUP_LOG_EVERY) {
                    log::warn!(
                        "mediacodec: rendered picture never reached the image reader ({n} so far)"
                    );
                }
                continue;
            }
            if self.held.is_empty() || !self.reader_has_room() {
                return Ok(());
            }
            let Some(next) = self.held.pop_front() else {
                return Ok(());
            };
            let codec = self.codec_ptr()?;
            // SAFETY: `next.idx` was dequeued from this codec (held entries
            // are cleared on flush and reopen) and is released once.
            let status = unsafe { (self.api.release_output)(codec, next.idx, true) };
            if status != AMEDIA_OK {
                log::debug!("mediacodec: rendering an output buffer failed (status {status})");
                continue;
            }
            self.rendered.push_back(Rendered {
                ts_ns: next.ts_ns,
                pts: next.pts,
                at: Instant::now(),
            });
        }
    }

    /// Zero-copy: acquires reader images (waiting until `deadline`) until
    /// one is a picture in [`Self::rendered`], dropping stale ones
    /// (rendered before a flush, or forgotten as lost). `true` when one was
    /// collected into `frames` (or turned away as not YUV).
    fn collect_rendered(&mut self, frames: &mut Vec<Out>, deadline: Instant) -> Result<bool> {
        loop {
            let Some(reader) = self.reader.as_ref() else {
                return Ok(false);
            };
            let image = match reader.acquire_until(deadline).map_err(hwdec)? {
                Acquired::Image(image) => image,
                Acquired::Empty => return Ok(false),
                Acquired::Full => {
                    if !self.pictures_shown {
                        return Err(hwdec("the image reader refused its first picture"));
                    }
                    if let Some(n) = self.reader_full.note(Instant::now(), HICCUP_LOG_EVERY) {
                        log::warn!(
                            "mediacodec: image reader full ({} images held, {n} times so far)",
                            reader.alive()
                        );
                    }
                    return Ok(false);
                }
            };
            let Some(pts) = surface_out::take_rendered(&mut self.rendered, image.timestamp_ns())
            else {
                // Rendered before a flush or seek: not ours any more.
                continue;
            };
            if let Some(frame) = self.zero_copy_frame(image, pts) {
                self.pictures_shown = true;
                frames.push(Out::Gpu(frame));
            }
            return Ok(true);
        }
    }

    /// The engine's frame for a reader image: the buffer's coded size in
    /// `dmabuf.width` x `height`, the crop's size in `display_width` x
    /// `display_height` (its offset is the image's
    /// [`HardwareBufferImage::crop`]). `None` for a buffer that is not YUV:
    /// the stream then switches to system-memory output.
    fn zero_copy_frame(&mut self, image: HardwareBufferImage, pts: f64) -> Option<ZeroCopyFrame> {
        let (width, height) = image.size();
        let (left, top, right, bottom) = image.crop();
        let (vis_w, vis_h) = (right - left, bottom - top);
        if surface_out::classify_ahb_format(image.format()) == BufferFormat::NotYuv {
            if self.surface_refused {
                return None;
            }
            let key = self.codec_key().to_owned();
            log::warn!(
                "mediacodec: zero-copy refused: {key} renders buffer format {:#x}, not YUV",
                image.format()
            );
            // Whatever the picture size.
            refuse_surface(&key, true, true);
            refuse_surface(&key, false, true);
            // (`decode_dmabuf` goes on with another output.)
            self.surface_refused = true;
            return None;
        }
        let ten_bit = surface_out::ahb_is_ten_bit(image.format(), self.ten_bit);
        if !self.logged_buffer {
            self.logged_buffer = true;
            log::info!(
                "mediacodec: zero-copy pictures {width}x{height} (visible {vis_w}x{vis_h} at {left},{top}), buffer format {:#x}, {}-bit",
                image.format(),
                if ten_bit { 10 } else { 8 }
            );
        }
        let mut color = self
            .signal
            .or(&self.track_signal)
            .resolve(guess_color_space(vis_h));
        color.hdr_metadata = self.sei_hdr.merge_fallback(&self.track.hdr_metadata);
        if self.track.dolby_vision_profile == Some(5) {
            color.color_space = ColorSpace::DolbyVisionIpt;
            color.transfer = TransferFunction::Pq;
            color.color_range = ColorRange::Full;
        }
        let (format, fourcc) = if ten_bit {
            (PixelFormat::P010, super::DRM_FORMAT_P010)
        } else {
            (PixelFormat::Nv12, super::DRM_FORMAT_NV12)
        };
        Some(ZeroCopyFrame {
            dmabuf: DmaBufExport {
                width,
                height,
                fourcc,
                modifier: 0,
                planes: Vec::new(),
                hardware_buffer: Some(image),
                direct: None,
            },
            display_width: vis_w,
            display_height: vis_h,
            pts_secs: pts,
            format,
            color_space: color.color_space,
            transfer: color.transfer,
            color_range: color.color_range,
            hdr_metadata: color.hdr_metadata,
            sar: color.sar,
            rotation_deg: color.rotation_deg,
            surface_lease: None,
            crop_origin: (0, 0),
            chroma_location: crate::ChromaLocation::default(),
            deinterlace: None,
            dovi: None,
        })
    }

    fn read_output_format(&mut self) -> Result<()> {
        let codec = self.codec_ptr()?;
        // SAFETY: live codec; the returned format is owned and deleted.
        let ptr = unsafe { (self.api.get_output_format)(codec) };
        if ptr.is_null() {
            return Err(hwdec("AMediaCodec_getOutputFormat failed"));
        }
        let f = Format { api: self.api, ptr };
        let get = |k: &CStr| f.i32(k);
        let crop = f.rect(c"crop").or_else(|| {
            Some((
                get(c"crop-left")?,
                get(c"crop-top")?,
                get(c"crop-right")?,
                get(c"crop-bottom")?,
            ))
        });
        let layout = OutLayout {
            color_format: get(c"color-format").unwrap_or(COLOR_FORMAT_YUV420_FLEXIBLE),
            width: get(c"width").unwrap_or(0).max(0) as u32,
            height: get(c"height").unwrap_or(0).max(0) as u32,
            stride: get(c"stride").unwrap_or(0).max(0) as u32,
            slice_height: get(c"slice-height").unwrap_or(0).max(0) as u32,
            crop,
            image: f.buffer(c"image-data").and_then(|b| MediaImage2::parse(&b)),
        };
        self.signal = signal_from_format(
            get(c"color-standard"),
            get(c"color-transfer"),
            get(c"color-range"),
        );
        drop(f);
        if self.surface_mode {
            // Rendered into the reader: only the colour matters here.
            log::info!(
                "mediacodec: output {}x{} into hardware buffers",
                layout.width,
                layout.height
            );
            self.layout = Some(layout);
            return Ok(());
        }
        let software = self
            .codec
            .as_ref()
            .is_some_and(|c| is_android_software(&c.name));
        let planes = planes_for(&layout, self.track.width, self.track.height, software);
        log::info!(
            "mediacodec: output {}x{} colour format {:#x} stride {} slice {} crop {:?}{} ({})",
            layout.width,
            layout.height,
            layout.color_format,
            layout.stride,
            layout.slice_height,
            layout.crop,
            if layout.image.is_some() {
                " image-data"
            } else {
                ""
            },
            match &planes {
                Ok(p) if p.high => "P010",
                Ok(_) => "NV12",
                Err(_) => "unsupported",
            }
        );
        self.layout = Some(layout);
        self.planes = Some(planes?);
        Ok(())
    }

    fn take_output(
        &mut self,
        codec: *mut AMediaCodec,
        idx: usize,
        info: &AMediaCodecBufferInfo,
        frames: &mut Vec<Out>,
    ) -> Result<()> {
        if info.size <= 0 || info.flags & BUFFER_FLAG_CODEC_CONFIG != 0 {
            return Ok(());
        }
        let pts = info.presentation_time_us as f64 / 1_000_000.0;
        if !self.is_to_show(pts) {
            return Ok(());
        }
        if self.planes.is_none() {
            self.read_output_format()?;
        }
        let planes = self
            .planes
            .ok_or_else(|| hwdec("MediaCodec output layout unknown"))?;
        let mut cap = 0usize;
        // SAFETY: `idx` is a dequeued output buffer, valid for `cap` bytes
        // until released (after this returns).
        let ptr = unsafe { (self.api.get_output_buffer)(codec, idx, &mut cap) };
        if ptr.is_null() {
            return Err(hwdec("AMediaCodec_getOutputBuffer returned no buffer"));
        }
        let offset = info.offset.max(0) as usize;
        if offset >= cap {
            return Err(hwdec("MediaCodec output offset beyond its buffer"));
        }
        // SAFETY: `ptr` is valid for `cap` bytes while the buffer is held.
        let buf = unsafe { std::slice::from_raw_parts(ptr.cast_const(), cap) };
        let (format, y_plane, y_stride, uv_plane, uv_stride) = pack_frame(&buf[offset..], &planes)?;
        let height = planes.visible.height as u32;
        let mut color = self
            .signal
            .or(&self.track_signal)
            .resolve(guess_color_space(height));
        color.hdr_metadata = self.sei_hdr.merge_fallback(&self.track.hdr_metadata);
        if self.track.dolby_vision_profile == Some(5) {
            color.color_space = ColorSpace::DolbyVisionIpt;
            color.transfer = TransferFunction::Pq;
            color.color_range = ColorRange::Full;
        }
        frames.push(Out::Cpu(VideoFrame {
            width: planes.visible.width as u32,
            height,
            pts_secs: pts,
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
        }));
        self.pictures_shown = true;
        Ok(())
    }

    /// `AMediaCodec_flush`; on failure the codec is dropped and reopened
    /// at the next keyframe.
    fn flush_codec(&mut self) {
        if let Some(codec) = &self.codec {
            for held in self.held.drain(..) {
                // SAFETY: dequeued from this codec and not released yet.
                unsafe { (self.api.release_output)(codec.ptr, held.idx, false) };
            }
            // Lent buffers become the codec's again: stale leases keep off.
            if let Some(direct) = &codec.direct {
                direct.shared.flushed();
            }
            // SAFETY: live codec.
            let status = unsafe { (self.api.flush)(codec.ptr) };
            if status != AMEDIA_OK {
                log::warn!("mediacodec: flush failed (status {status}); reopening");
                self.codec = None;
            }
        }
        self.eos_sent = false;
        self.need_keyframe = true;
        self.keyframe_wait = 0;
        self.resend_csd = true;
        self.free_input = None;
        self.ready.clear();
        self.input_stall.clear();
        self.clear_surface_output();
        self.replay.clear();
        self.replay_floor = None;
        self.faults.clear();
        self.silent_inputs = 0;
        self.silent_since = None;
        // Pictures rendered before the flush belong to the old position.
        // Any the display side's full reader keeps from being discarded
        // here match nothing in `rendered` and are dropped when acquired.
        if let Some(reader) = &self.reader {
            reader.discard_waiting();
        }
    }

    /// Decode in the current output mode.
    fn decode_out(&mut self, packet: &Packet) -> Result<Vec<Out>> {
        if self.eos_sent {
            self.flush_codec();
        }
        let mut frames = std::mem::take(&mut self.ready);
        match self.decode_into(packet, &mut frames) {
            Ok(()) => Ok(frames),
            Err(e) => {
                // Pictures drained before the error come out next time.
                self.ready = frames;
                Err(e)
            }
        }
    }

    /// End of stream in the current output mode. Zero-copy output hands
    /// out what the image reader has room for and keeps the rest held
    /// ([`VideoDecoder::has_pending_output`]): the engine calls again once
    /// it took those.
    fn flush_out(&mut self) -> Result<Vec<Out>> {
        let mut frames = std::mem::take(&mut self.ready);
        if self.codec.is_none() {
            return Ok(frames);
        }
        if self.eos_sent {
            if !self.surface_pending() {
                return Ok(frames);
            }
            // A later batch: each call may wait EOS_DRAIN without a picture
            // (the time in between, e.g. paused, does not count).
            self.eos_progress = Some(Instant::now());
        } else {
            self.queue(&[], false, 0, BUFFER_FLAG_END_OF_STREAM, &mut frames)?;
            self.eos_sent = true;
            self.eos_out = false;
            self.eos_progress = Some(Instant::now());
        }
        loop {
            let before = frames.len();
            if !self.eos_out {
                self.eos_out = self.drain(&mut frames, POLL_US)?;
            } else if self.surface_mode {
                // Held pictures, and the one on its way into the reader.
                self.pump_surface(&mut frames)?;
            }
            let now = Instant::now();
            if frames.len() > before || self.eos_progress.is_none() {
                self.eos_progress = Some(now);
            }
            if self.eos_out && !self.surface_pending() {
                return Ok(frames);
            }
            if (self.surface_mode && !self.held.is_empty() && !self.reader_has_room())
                || self.direct_full(false)
            {
                // The display side holds every image the reader allows (or
                // every buffer direct output may lend): this batch now, the
                // rest once the engine took it.
                return Ok(frames);
            }
            if self
                .eos_progress
                .is_some_and(|at| now.saturating_duration_since(at) > EOS_DRAIN)
            {
                log::warn!(
                    "mediacodec: {} after {EOS_DRAIN:?} without a picture; ending the stream",
                    if self.eos_out {
                        "pictures still held"
                    } else {
                        "no end-of-stream buffer"
                    }
                );
                self.abandon_surface_output();
                return Ok(frames);
            }
            if self.eos_out && self.held.is_empty() {
                // Only a rendered picture still to arrive.
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Zero-copy end of stream: pictures not handed out yet (the end of
    /// stream to come out, held or rendered ones).
    fn surface_pending(&self) -> bool {
        self.surface_mode
            && self.codec.is_some()
            && self.eos_sent
            && (!self.eos_out || !self.held.is_empty() || !self.rendered.is_empty())
    }

    /// Gives up on the zero-copy output still pending at end of stream:
    /// held buffers go back unrendered, pictures in flight are forgotten.
    fn abandon_surface_output(&mut self) {
        if let Some(codec) = &self.codec {
            for held in self.held.drain(..) {
                // SAFETY: dequeued from this codec and not released yet.
                unsafe { (self.api.release_output)(codec.ptr, held.idx, false) };
            }
        }
        self.held.clear();
        self.rendered.clear();
        self.eos_out = true;
    }

    /// The codec's name (the MIME type for the platform's choice), for
    /// [`SURFACE_REFUSALS`].
    fn codec_key(&self) -> &str {
        self.codec
            .as_ref()
            .map_or(self.kind.mime(), |c| c.name.as_str())
    }

    /// What this stream's pictures go into now.
    fn output(&self) -> Output {
        if self.direct_active() {
            Output::Display {
                dolby_vision: self.direct.dolby_vision,
            }
        } else if self.surface_mode {
            Output::Reader
        } else {
            Output::Memory
        }
    }

    /// The codec failed (`reason`): the same again where it worked before,
    /// else the next kind of output. Returns zero-copy pictures still waiting
    /// to go out; the new codec's come with the next packet.
    fn replace_codec(&mut self, reason: &str) -> Result<Vec<ZeroCopyFrame>> {
        if self.reopen(reason) {
            return Ok(Vec::new());
        }
        self.change_output(reason)
    }

    /// Closes a codec that worked and then failed, to be opened again as it
    /// was, unless that was done too often lately ([`policy::after_failure`]).
    fn reopen(&mut self, reason: &str) -> bool {
        let now = Instant::now();
        self.reopens
            .retain(|&at| now.saturating_duration_since(at) < policy::REOPEN_WINDOW);
        let next = policy::after_failure(self.pictures_shown, self.reopens.len());
        if next != policy::CodecFailure::Reopen {
            return false;
        }
        log::warn!("{} failed ({reason}); opening it again", self.name);
        // From where the film is; where that did not help, it is something in
        // the film there, and it goes on from the next keyframe.
        self.restarted = self.reopens.is_empty();
        self.reopens.push(now);
        self.close_codec();
        true
    }

    /// This kind of output failed (`reason`): the stream goes on with the
    /// next one ([`surface_out::next_output`]) and a new codec (same track,
    /// parameter sets sent again). Before the first picture the packets since
    /// the last keyframe are decoded again ([`Self::replay`]), so nothing
    /// waits for the next one, and the codec is not asked for this output at
    /// this picture size for a while.
    fn change_output(&mut self, reason: &str) -> Result<Vec<ZeroCopyFrame>> {
        let failed = self.output();
        let before_first = !self.pictures_shown;
        let key = self.codec_key().to_owned();
        log::warn!("mediacodec: {key} fails with {failed:?}: {reason}");
        let replay = self.replay.take();
        let replay = if before_first { replay } else { Vec::new() };
        let gpu = gpu_frames(std::mem::take(&mut self.ready));
        // The codec goes first, with its reader or its window: the next one
        // may need what it had.
        self.close_codec();
        match failed {
            Output::Display { dolby_vision } => {
                self.direct_failed(&key, dolby_vision, before_first);
            }
            Output::Reader => {
                self.surface_refused = true;
                if before_first {
                    refuse_surface(&key, self.uhd, false);
                }
            }
            Output::Memory => {}
        }
        let next = surface_out::next_output(failed, self.redecide(), self.reader_possible());
        log::info!("mediacodec: going on with {next:?}");
        self.pictures_shown = false;
        self.mode_chosen = true;
        self.surface_mode = next != Output::Memory;
        if self.csd.is_none() {
            // Its parameter sets come with a keyframe, and the codec then.
            return Ok(gpu);
        }
        self.open_codec()?;
        if !replay.is_empty() {
            let pts: Vec<f64> = replay.iter().map(|p| p.pts_secs).collect();
            self.replay_floor = surface_out::replay_floor(&pts, REPLAY_SHOWN);
            log::info!("mediacodec: decoding {} packets again", replay.len());
            let mut frames = Vec::new();
            let _blocking = BlockingInput::new();
            for packet in replay {
                let done = self.decode_into(&packet, &mut frames);
                if self.surface_mode && !self.pictures_shown {
                    // This one may fail as well.
                    let size = packet.data.len();
                    let keyframe = packet.is_keyframe;
                    self.replay.push(packet, size, keyframe);
                }
                if let Err(e) = done {
                    self.ready = frames;
                    return Err(e);
                }
            }
            self.ready = frames;
        }
        Ok(gpu)
    }

    /// Zero-copy start-up bookkeeping after `packet` was decoded: keeps it
    /// for a replay, and says when a codec just opened stayed silent too long
    /// ([`surface_out::surface_silent`]).
    fn note_surface_packet(&mut self, packet: &Packet) -> bool {
        if self.pictures_shown {
            if self.replay.len() > 0 {
                self.replay.clear();
            }
        } else {
            self.replay
                .push(packet.clone(), packet.data.len(), packet.is_keyframe);
        }
        if self.codec.is_none() || self.outputs_seen || !self.queued_any {
            return false;
        }
        let since = *self.silent_since.get_or_insert_with(Instant::now);
        self.silent_inputs = self.silent_inputs.saturating_add(1);
        surface_out::surface_silent(self.silent_inputs, since.elapsed(), self.outputs_seen)
    }

    /// Whether the GPU can take this stream's pictures: the renderer imports
    /// hardware buffers (and samples them as raw Y'CbCr, for Dolby Vision
    /// Profile 5), and the image reader did not fail for this stream.
    fn reader_possible(&self) -> bool {
        android_image::gpu_import_allowed()
            && !self.surface_refused
            && (self.track.dolby_vision_profile != Some(5) || android_image::yuv_target_supported())
    }

    /// Whether zero-copy output is wanted and still possible, and a switch
    /// would not cut into a stream already being decoded to system memory.
    fn wants_surface(&self) -> bool {
        self.reader_possible() && (self.surface_mode || !self.queued_any)
    }
}

impl VideoDecoder for MediaCodecDecoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.set_surface_mode(false)?;
        match self.decode_out(packet) {
            Err(PlayerError::HwDec(reason)) => {
                if self.faults.note(self.pictures_shown)
                    && (self.reopen(&reason) || self.go_on_in_software(&reason))
                {
                    return Ok(Vec::new());
                }
                Err(PlayerError::HwDec(reason))
            }
            out => out.map(cpu_frames),
        }
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.set_surface_mode(false)?;
        self.flush_out().map(cpu_frames)
    }

    fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.direct_window_gone() {
            // Direct output without a display window: nothing to show, and
            // nothing to read on for.
            return Err(would_block());
        }
        if self.codec.is_none() && !self.begins_with(packet) {
            // Nothing is chosen, and nothing opened, before a keyframe says
            // what the stream is.
            return Ok(Some(Vec::new()));
        }
        let surface = self.wants_surface() || self.wants_direct();
        self.set_surface_mode(surface)?;
        if self.surface_mode && self.codec.is_none() && self.csd.is_some() {
            // Open before the packet so a refusal of zero-copy output
            // hands this packet to the system-memory decode.
            self.open_codec()?;
        }
        if !self.surface_mode {
            return Ok(None);
        }
        let out = match self.decode_out(packet) {
            Ok(out) => out,
            // Bitstream errors are no zero-copy failure.
            Err(e) if !matches!(e, PlayerError::HwDec(_)) => return Err(e),
            // The codec failed because its window went away: it waits for
            // one, or opens again on the new one.
            Err(_)
                if self.direct_active() && (self.direct_window_gone() || !self.direct_active()) =>
            {
                return Err(would_block());
            }
            Err(e) => {
                if !self.surface_mode || !self.faults.note(self.pictures_shown) {
                    return Err(e);
                }
                if !self.pictures_shown {
                    self.replay
                        .push(packet.clone(), packet.data.len(), packet.is_keyframe);
                }
                return self.replace_codec(&e.to_string()).map(Some);
            }
        };
        if !self.surface_mode {
            // Zero-copy failed while opening on this packet: its pictures
            // come out of the next (system-memory) decode.
            self.ready = out;
            return Ok(Some(Vec::new()));
        }
        let silent = self.note_surface_packet(packet);
        if self.surface_refused && !self.direct_active() {
            self.ready = out;
            return self.change_output("its buffers are not YUV").map(Some);
        }
        if silent {
            self.ready = out;
            let reason = format!(
                "no output after {} packets in {:?}",
                self.silent_inputs,
                self.silent_since.map(|t| t.elapsed()).unwrap_or_default()
            );
            return self.replace_codec(&reason).map(Some);
        }
        Ok(Some(gpu_frames(out)))
    }

    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.direct_window_gone() {
            return Ok(Some(Vec::new()));
        }
        if !self.surface_mode {
            return Ok(None);
        }
        match self.flush_out() {
            Ok(out) => Ok(Some(gpu_frames(out))),
            Err(e) => {
                // No further batches after an error.
                self.abandon_surface_output();
                Err(e)
            }
        }
    }

    fn has_pending_output(&self) -> bool {
        self.surface_pending()
    }

    fn restarted(&mut self) -> bool {
        std::mem::take(&mut self.restarted)
    }

    fn rest(&mut self) {
        if self.codec.is_some() {
            log::info!("mediacodec: nobody sees the film: the decoder is let go");
        }
        self.close_codec();
        self.direct.window_lost = false;
    }

    fn set_speed(&mut self, speed: f64) -> bool {
        self.speed = speed;
        let rate = self.rate().filter(|_| self.use_operating_rate);
        if let (Some(codec), Some(set), Some(rate)) = (&self.codec, self.api.set_parameters, rate) {
            if let Ok(format) = Format::new(self.api) {
                format.set_i32(c"operating-rate", rate);
                // SAFETY: live codec and format, which the call copies. A
                // codec that does not take it says so, and stays as it was.
                unsafe { set(codec.ptr, format.ptr) };
            }
        }
        false
    }

    fn held_retry(&self) -> Option<Duration> {
        self.window_retry()
    }

    fn picture_queue_limit(&self) -> Option<usize> {
        // One of the lent buffers is with the display side.
        self.direct_active()
            .then_some(crate::hwdec::direct_output::MAX_DIRECT_LEASES - 1)
    }

    fn reset(&mut self) -> Result<()> {
        // Before the flush: a codec that is to go needs none.
        self.direct_redecide();
        self.flush_codec();
        self.seek_floor = None;
        Ok(())
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
        if self.skipped_decodes > 0 {
            log::debug!(
                "mediacodec: {} access units before the seek floor not queued",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    fn desc(name: &str, mime: &str, hardware: bool, ten: bool) -> AndroidDecoder {
        AndroidDecoder {
            name: name.into(),
            mime: mime.into(),
            hardware,
            supports_10bit: ten,
            max_width: 4096,
            max_height: 2304,
        }
    }

    fn track(codec: VideoCodec) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 1920,
            height: 1080,
            fps: 24.0,
            timescale: 1000,
            duration_secs: 1.0,
            extra_data: Vec::new(),
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: Default::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
        }
    }

    #[test]
    fn input_stall_needs_attempts_without_long_gaps() {
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        // Attempts every 2 ms: a stall only once they went on for INPUT_STALL.
        let mut stall = InputStall::default();
        let mut t = t0;
        while t < t0 + INPUT_STALL {
            assert!(!stall.blocked(t));
            t += ms(2);
        }
        assert!(stall.blocked(t0 + INPUT_STALL + ms(3)));
        // A caller that stopped feeding for a while (paused) starts over.
        let mut stall = InputStall::default();
        assert!(!stall.blocked(t0));
        assert!(!stall.blocked(t0 + INPUT_STALL * 3));
        assert!(!stall.blocked(t0 + INPUT_STALL * 3 + ms(2)));
        // A free input buffer clears it.
        let mut stall = InputStall::default();
        let mut t = t0;
        while t < t0 + INPUT_STALL - ms(10) {
            assert!(!stall.blocked(t));
            t += ms(2);
        }
        stall.clear();
        assert!(!stall.blocked(t0 + INPUT_STALL + ms(5)));
    }

    #[test]
    fn nonblocking_input_is_per_thread() {
        assert!(!nonblocking_input());
        set_nonblocking_input(true);
        assert!(nonblocking_input());
        std::thread::spawn(|| assert!(!nonblocking_input()))
            .join()
            .expect("thread");
        set_nonblocking_input(false);
        assert!(!nonblocking_input());
        assert!(matches!(
            would_block(),
            PlayerError::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn buffer_info_matches_ndk_layout() {
        assert_eq!(size_of::<AMediaCodecBufferInfo>(), 24);
        assert_eq!(align_of::<AMediaCodecBufferInfo>(), 8);
        assert_eq!(offset_of!(AMediaCodecBufferInfo, offset), 0);
        assert_eq!(offset_of!(AMediaCodecBufferInfo, size), 4);
        assert_eq!(offset_of!(AMediaCodecBufferInfo, presentation_time_us), 8);
        assert_eq!(offset_of!(AMediaCodecBufferInfo, flags), 16);
    }

    fn image_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_ne_bytes()).collect()
    }

    /// MediaImage2 words for a `w` x `h` buffer with `stride`/`slice`.
    fn nv12_image(w: u32, h: u32, stride: u32, slice: u32, depth: u32) -> Vec<u32> {
        let bps = if depth > 8 { 2 } else { 1 };
        let uv = stride * slice;
        vec![
            MEDIA_IMAGE_TYPE_YUV,
            3,
            w,
            h,
            depth,
            if depth > 8 { 16 } else { 8 },
            0,
            bps,
            stride,
            1,
            1,
            uv,
            2 * bps,
            stride,
            2,
            2,
            uv + bps,
            2 * bps,
            stride,
            2,
            2,
            0,
            0,
            0,
            0,
            0,
        ]
    }

    #[test]
    fn media_image2_parses_v2_and_v1() {
        let words = nv12_image(1920, 1080, 2048, 1088, 8);
        assert_eq!(words.len() * 4, MEDIA_IMAGE2_SIZE);
        let img = MediaImage2::parse(&image_bytes(&words)).unwrap();
        assert_eq!(
            (img.kind, img.num_planes, img.width, img.height),
            (1, 3, 1920, 1080)
        );
        assert_eq!((img.bit_depth, img.bit_depth_allocated), (8, 8));
        assert_eq!(
            img.planes[1],
            PlaneInfo {
                offset: 2048 * 1088,
                col_inc: 2,
                row_inc: 2048,
                horiz_subsampling: 2,
                vert_subsampling: 2
            }
        );
        assert_eq!(img.planes[2].offset, 2048 * 1088 + 1);

        // MediaImage (v1): no mBitDepthAllocated.
        let mut v1 = words.clone();
        v1.remove(5);
        v1[4] = 10;
        let img = MediaImage2::parse(&image_bytes(&v1)).unwrap();
        assert_eq!((img.bit_depth, img.bit_depth_allocated), (10, 16));
        assert_eq!(img.planes[0].row_inc, 2048);
        assert!(MediaImage2::parse(&[0u8; 64]).is_none());
    }

    fn layout(
        format: i32,
        w: u32,
        h: u32,
        stride: u32,
        slice: u32,
        crop: Option<Crop>,
    ) -> OutLayout {
        OutLayout {
            color_format: format,
            width: w,
            height: h,
            stride,
            slice_height: slice,
            crop,
            image: None,
        }
    }

    #[test]
    fn crop_and_padding_set_the_visible_rect() {
        let l = layout(
            COLOR_FORMAT_YUV420_SEMIPLANAR,
            1920,
            1088,
            1920,
            1088,
            Some((0, 0, 1919, 1079)),
        );
        let v = visible_rect(&l, 0, 0).unwrap();
        assert_eq!((v.left, v.top, v.width, v.height), (0, 0, 1920, 1080));
        // No crop: alignment padding trimmed to the track size.
        let l = layout(COLOR_FORMAT_YUV420_SEMIPLANAR, 1920, 1088, 0, 0, None);
        let v = visible_rect(&l, 1920, 1080).unwrap();
        assert_eq!((v.width, v.height), (1920, 1080));
        // A track width far from the buffer's (anamorphic tkhd) is ignored;
        // the height still loses its padding.
        let v = visible_rect(&l, 1440, 1080).unwrap();
        assert_eq!((v.width, v.height), (1920, 1080));
        // A crop outside the buffer is ignored.
        let l = layout(
            COLOR_FORMAT_YUV420_SEMIPLANAR,
            64,
            64,
            0,
            0,
            Some((0, 0, 99, 99)),
        );
        assert_eq!(visible_rect(&l, 0, 0).unwrap().width, 64);
    }

    #[test]
    fn direct_formats_map_to_planes() {
        let l = layout(COLOR_FORMAT_YUV420_SEMIPLANAR, 1920, 1080, 2048, 1088, None);
        let p = planes_for(&l, 1920, 1080, false).unwrap();
        assert!(!p.high);
        assert_eq!(
            p.y,
            Plane {
                offset: 0,
                col_inc: 1,
                row_inc: 2048
            }
        );
        assert_eq!(
            p.u,
            Plane {
                offset: 2048 * 1088,
                col_inc: 2,
                row_inc: 2048
            }
        );
        assert_eq!(p.v.offset, 2048 * 1088 + 1);

        // Unreported stride / slice height default to the picture size.
        let l = layout(COLOR_FORMAT_YUV420_PLANAR, 320, 240, 0, 0, None);
        let p = planes_for(&l, 320, 240, true).unwrap();
        assert_eq!(
            p.u,
            Plane {
                offset: 320 * 240,
                col_inc: 1,
                row_inc: 160
            }
        );
        assert_eq!(p.v.offset, 320 * 240 + 160 * 120);

        // P010 stride reported in samples is converted to bytes.
        let l = layout(COLOR_FORMAT_YUVP010, 3840, 2160, 3840, 2160, None);
        let p = planes_for(&l, 3840, 2160, false).unwrap();
        assert!(p.high);
        assert_eq!(p.y.row_inc, 7680);
        assert_eq!(
            p.u,
            Plane {
                offset: 7680 * 2160,
                col_inc: 4,
                row_inc: 7680
            }
        );
        assert_eq!(p.v.offset, 7680 * 2160 + 2);

        // Qualcomm Venus NV12: 128-aligned stride, 32-aligned planes.
        let l = layout(COLOR_FORMAT_QCOM_NV12_32M, 1920, 1080, 0, 0, None);
        let p = planes_for(&l, 1920, 1080, false).unwrap();
        assert_eq!(p.y.row_inc, 1920);
        assert_eq!(p.u.offset, 1920 * 1088);

        // Flexible without image-data: I420 for Android's software codecs.
        let l = layout(COLOR_FORMAT_YUV420_FLEXIBLE, 64, 64, 64, 64, None);
        assert_eq!(planes_for(&l, 64, 64, true).unwrap().u.col_inc, 1);
        assert_eq!(planes_for(&l, 64, 64, false).unwrap().u.col_inc, 2);

        // Tiled vendor layouts are refused.
        let l = layout(0x7FA3_0C03, 1920, 1080, 0, 0, None);
        match planes_for(&l, 1920, 1080, false) {
            Err(PlayerError::HwDec(msg)) => assert!(msg.contains("0x7fa30c03"), "{msg}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn image_data_overrides_colour_format() {
        let mut l = layout(
            COLOR_FORMAT_YUV420_FLEXIBLE,
            1920,
            1088,
            0,
            0,
            Some((0, 0, 1919, 1079)),
        );
        l.image = MediaImage2::parse(&image_bytes(&nv12_image(1920, 1088, 1920, 1088, 10)));
        let p = planes_for(&l, 1920, 1080, false).unwrap();
        assert!(p.high);
        assert_eq!(p.shift, 0);
        assert_eq!(p.y.col_inc, 2);
        assert_eq!(p.u.col_inc, 4);
        assert_eq!(p.visible.height, 1080);
    }

    /// A `w` x `h` NV12 buffer with `stride` / `slice` padding, Y = row*16+col,
    /// U = 100 + row, V = 200 + col.
    fn nv12_buffer(w: usize, h: usize, stride: usize, slice: usize) -> Vec<u8> {
        let mut buf = vec![0xEEu8; stride * slice + stride * slice.div_ceil(2)];
        for r in 0..h {
            for c in 0..w {
                buf[r * stride + c] = (r * 16 + c) as u8;
            }
        }
        for r in 0..h / 2 {
            for c in 0..w / 2 {
                buf[stride * slice + r * stride + 2 * c] = (100 + r) as u8;
                buf[stride * slice + r * stride + 2 * c + 1] = (200 + c) as u8;
            }
        }
        buf
    }

    #[test]
    fn nv12_packs_with_stride_and_crop() {
        let buf = nv12_buffer(8, 8, 16, 10);
        let l = layout(
            COLOR_FORMAT_YUV420_SEMIPLANAR,
            8,
            8,
            16,
            10,
            Some((2, 2, 5, 5)),
        );
        let p = planes_for(&l, 8, 8, false).unwrap();
        let (fmt, y, ys, uv, uvs) = pack_frame(&buf, &p).unwrap();
        assert_eq!(fmt, PixelFormat::Nv12);
        assert_eq!((ys, uvs), (4, 4));
        assert_eq!(&y[..4], &[34, 35, 36, 37]);
        assert_eq!(&y[12..], &[82, 83, 84, 85]);
        assert_eq!(uv, vec![101, 201, 101, 202, 102, 201, 102, 202]);
    }

    #[test]
    fn i420_and_nv21_pack_to_nv12() {
        // I420 4x4, stride 6, slice 4.
        let (w, h, stride, slice) = (4usize, 4usize, 6usize, 4usize);
        let cs = stride / 2;
        let mut buf = vec![0u8; stride * slice + 2 * cs * slice / 2];
        for r in 0..h {
            for c in 0..w {
                buf[r * stride + c] = (r * 4 + c) as u8;
            }
        }
        let u0 = stride * slice;
        let v0 = u0 + cs * slice / 2;
        for r in 0..2 {
            for c in 0..2 {
                buf[u0 + r * cs + c] = (50 + r * 2 + c) as u8;
                buf[v0 + r * cs + c] = (90 + r * 2 + c) as u8;
            }
        }
        let l = layout(COLOR_FORMAT_YUV420_PLANAR, 4, 4, 6, 4, None);
        let (fmt, y, ys, uv, uvs) = pack_frame(&buf, &planes_for(&l, 4, 4, true).unwrap()).unwrap();
        assert_eq!((fmt, ys, uvs), (PixelFormat::Nv12, 4, 4));
        assert_eq!(y, (0..16).collect::<Vec<u8>>());
        assert_eq!(uv, vec![50, 90, 51, 91, 52, 92, 53, 93]);

        // NV21 (Qualcomm YVU) swaps the chroma order.
        let buf = nv12_buffer(4, 4, 4, 4);
        let l = layout(COLOR_FORMAT_QCOM_YVU420_SEMIPLANAR, 4, 4, 4, 4, None);
        let (_, _, _, uv, _) = pack_frame(&buf, &planes_for(&l, 4, 4, false).unwrap()).unwrap();
        assert_eq!(uv, vec![200, 100, 201, 100, 200, 101, 201, 101]);
    }

    #[test]
    fn wide_nv21_swaps_pairs_like_the_sample_walk() {
        // 1918x6 in a 1920-stride buffer with pseudo-random chroma.
        let (w, h, stride, slice) = (1918usize, 6usize, 1920usize, 6usize);
        let mut buf = vec![0u8; stride * slice + stride * slice / 2];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8;
        }
        let l = layout(
            COLOR_FORMAT_QCOM_YVU420_SEMIPLANAR,
            w as u32,
            h as u32,
            stride as u32,
            slice as u32,
            None,
        );
        let (fmt, _, _, uv, uvs) =
            pack_frame(&buf, &planes_for(&l, w as u32, h as u32, false).unwrap()).unwrap();
        assert_eq!((fmt, uvs as usize), (PixelFormat::Nv12, w));
        let base = stride * slice;
        for r in 0..h / 2 {
            for c in 0..w / 2 {
                let at = base + r * stride + 2 * c;
                assert_eq!(uv[r * w + 2 * c], buf[at + 1], "U r={r} c={c}");
                assert_eq!(uv[r * w + 2 * c + 1], buf[at], "V r={r} c={c}");
            }
        }
    }

    #[test]
    fn remembered_codec_goes_first_but_never_software_over_hardware() {
        let names = vec![
            Some("c2.qti.hevc.decoder".to_owned()),
            Some("c2.android.hevc.decoder".to_owned()),
        ];
        let cfs = [COLOR_FORMAT_YUVP010, COLOR_FORMAT_YUV420_FLEXIBLE];
        let plain = ordered_attempts(&names, &cfs, None);
        assert_eq!(plain.len(), 4);
        assert_eq!(plain[0], (names[0].clone(), COLOR_FORMAT_YUVP010));
        // The hardware codec took the flexible format: tried first.
        let hw = Opened {
            name: names[0].clone(),
            color_format: COLOR_FORMAT_YUV420_FLEXIBLE,
            operating_rate: true,
        };
        let got = ordered_attempts(&names, &cfs, Some(&hw));
        assert_eq!(got[0], (names[0].clone(), COLOR_FORMAT_YUV420_FLEXIBLE));
        assert_eq!(got.len(), 4);
        // The software codec won once: hardware still goes first.
        let sw = Opened {
            name: names[1].clone(),
            color_format: COLOR_FORMAT_YUVP010,
            operating_rate: false,
        };
        assert_eq!(ordered_attempts(&names, &cfs, Some(&sw)), plain);
        // A remembered codec that is not a candidate changes nothing.
        let gone = Opened {
            name: Some("c2.exynos.hevc.decoder".to_owned()),
            ..hw
        };
        assert_eq!(ordered_attempts(&names, &cfs, Some(&gone)), plain);
    }

    #[test]
    fn operating_rate_follows_frame_rate() {
        assert_eq!(operating_rate(1920, 1080, 0.0), None);
        assert_eq!(operating_rate(1920, 1080, f64::NAN), None);
        assert_eq!(operating_rate(1920, 1080, 23.976), Some(24));
        assert_eq!(operating_rate(1920, 1080, 60.0), Some(60));
        assert_eq!(operating_rate(3840, 2160, 30.0), Some(30));
        assert_eq!(operating_rate(3840, 2160, 59.94), Some(32767));
        assert!(OperatingRateRefused::is(
            &OperatingRateRefused.into_error("c", 0x15, -10000)
        ));
        assert!(!OperatingRateRefused::is(&hwdec("other")));
    }

    #[test]
    fn p010_and_lsb_aligned_16_bit() {
        // P010 2x2: Y 0x0040.., UV pair.
        let mut buf = Vec::new();
        for v in [0x0040u16, 0x0080, 0x00C0, 0x0100, 0x1000, 0x2000] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        let l = layout(COLOR_FORMAT_YUVP010, 2, 2, 4, 2, None);
        let p = planes_for(&l, 2, 2, false).unwrap();
        let (fmt, y, ys, uv, uvs) = pack_frame(&buf, &p).unwrap();
        assert_eq!((fmt, ys, uvs), (PixelFormat::P010, 4, 4));
        assert_eq!(y, buf[..8].to_vec());
        assert_eq!(uv, buf[8..].to_vec());

        // 16-bit planar (I010, value in the low 10 bits): shifted up.
        let words = vec![
            MEDIA_IMAGE_TYPE_YUV,
            3,
            2,
            2,
            10,
            16,
            0,
            2,
            4,
            1,
            1,
            8,
            2,
            2,
            2,
            2,
            10,
            2,
            2,
            2,
            2,
            0,
            0,
            0,
            0,
            0,
        ];
        let mut l = layout(COLOR_FORMAT_YUV420_FLEXIBLE, 2, 2, 0, 0, None);
        l.image = MediaImage2::parse(&image_bytes(&words));
        let p = planes_for(&l, 2, 2, false).unwrap();
        assert_eq!(p.shift, 6);
        let mut buf = Vec::new();
        for v in [1u16, 2, 3, 4, 512, 1023] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        let (fmt, y, _, uv, _) = pack_frame(&buf, &p).unwrap();
        assert_eq!(fmt, PixelFormat::P010);
        assert_eq!(u16::from_le_bytes([y[0], y[1]]), 1 << 6);
        assert_eq!(u16::from_le_bytes([uv[0], uv[1]]), 512 << 6);
        assert_eq!(u16::from_le_bytes([uv[2], uv[3]]), 1023 << 6);
    }

    #[test]
    fn short_buffers_are_errors_not_panics() {
        let l = layout(COLOR_FORMAT_YUV420_SEMIPLANAR, 64, 64, 64, 64, None);
        let p = planes_for(&l, 64, 64, false).unwrap();
        assert!(matches!(
            pack_frame(&[0u8; 100], &p),
            Err(PlayerError::HwDec(_))
        ));
        let l = layout(COLOR_FORMAT_YUV420_PLANAR, 64, 64, 64, 64, None);
        let p = planes_for(&l, 64, 64, true).unwrap();
        assert!(matches!(
            pack_frame(&[0u8; 100], &p),
            Err(PlayerError::HwDec(_))
        ));
    }

    #[test]
    fn candidates_prefer_hardware_then_android_software() {
        let codecs = vec![
            desc("OMX.google.hevc.decoder", "video/hevc", false, false),
            desc("c2.qti.hevc.decoder", "video/hevc", true, true),
            desc("c2.qti.hevc.decoder.secure", "video/hevc", true, true),
            desc("c2.android.hevc.decoder", "video/hevc", false, true),
            desc("c2.mtk.hevc.decoder.8bit", "video/hevc", true, false),
            desc("c2.qti.avc.decoder", "video/avc", true, false),
        ];
        let names = candidate_names(&codecs, false, Kind::Hevc, false, 1920, 1080);
        assert_eq!(
            names,
            [
                "c2.qti.hevc.decoder",
                "c2.mtk.hevc.decoder.8bit",
                "c2.android.hevc.decoder",
                "OMX.google.hevc.decoder"
            ]
        );
        let names = candidate_names(&codecs, false, Kind::Hevc, true, 1920, 1080);
        assert_eq!(
            names,
            [
                "c2.qti.hevc.decoder",
                "c2.android.hevc.decoder",
                "OMX.google.hevc.decoder",
                "c2.mtk.hevc.decoder.8bit"
            ]
        );
        // The hardware first with every kind of output, then the software.
        let names: Vec<_> = names.into_iter().map(Some).collect();
        let runs: Vec<_> = runs(&names).map(<[_]>::len).collect();
        assert_eq!(runs, [1, 2, 1]);
        assert_eq!(super::runs(&[None]).count(), 1);
        // 4K is for hardware alone.
        let names = candidate_names(&codecs, false, Kind::Hevc, true, 3840, 2160);
        assert_eq!(names, ["c2.qti.hevc.decoder", "c2.mtk.hevc.decoder.8bit"]);
        // Emulator: software only, never goldfish.
        let mut emu = codecs.clone();
        emu.push(desc("c2.goldfish.hevc.decoder", "video/hevc", true, false));
        let names = candidate_names(&emu, true, Kind::Hevc, false, 1920, 1080);
        assert_eq!(
            names,
            ["c2.android.hevc.decoder", "OMX.google.hevc.decoder"]
        );
        // Larger than any says it takes: they may all the same.
        let names = candidate_names(&codecs, false, Kind::Hevc, false, 7680, 4320);
        assert_eq!(names, ["c2.qti.hevc.decoder", "c2.mtk.hevc.decoder.8bit"]);
        let mut small = codecs.clone();
        small.retain(|c| c.name != "c2.mtk.hevc.decoder.8bit");
        small[1].max_width = 1280;
        small[1].max_height = 720;
        let names = candidate_names(&small, false, Kind::Hevc, false, 1920, 1080);
        assert_eq!(
            names,
            [
                "c2.android.hevc.decoder",
                "OMX.google.hevc.decoder",
                "c2.qti.hevc.decoder"
            ]
        );
        // Nothing registered for AV1: Android's software names.
        let names = candidate_names(&codecs, false, Kind::Av1, false, 1920, 1080);
        assert_eq!(
            names,
            ["c2.android.av1.decoder", "c2.android.av1-dav1d.decoder"]
        );
    }

    #[test]
    fn avcc_becomes_annexb_csd() {
        let sps = [0x67u8, 0x64, 0x00, 0x28, 0xAC];
        let pps = [0x68u8, 0xEE, 0x3C, 0x80];
        let mut avcc = vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&pps);
        let mut t = track(VideoCodec::H264);
        t.extra_data = avcc;
        let (csd, nls) = csd_from_track(Kind::H264, &t).unwrap();
        let csd = csd.unwrap();
        assert_eq!(nls, 4);
        assert_eq!(
            csd.csd0.as_deref(),
            Some(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xAC][..])
        );
        assert_eq!(
            csd.csd1.as_deref(),
            Some(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80][..])
        );
        assert_eq!(csd.prefix.len(), 17);
        assert!(!csd.ten_bit);

        // No record (MPEG-TS): deferred until the parameter sets arrive.
        let mut t = track(VideoCodec::H264);
        t.nal_length_size = 0;
        assert_eq!(csd_from_track(Kind::H264, &t).unwrap(), (None, 0));
        let au: Vec<&[u8]> = vec![&sps, &pps, &[0x65u8, 0x88]];
        assert!(has_random_access(Kind::H264, &au));
        assert!(csd_from_nals(Kind::H264, &au).is_some());
        assert!(csd_from_nals(Kind::H264, &[&[0x65u8, 0x88][..]]).is_none());
        // VP9 needs no CSD.
        assert_eq!(
            csd_from_track(Kind::Vp9, &track(VideoCodec::Vp9)).unwrap(),
            (Some(Csd::default()), 0)
        );
    }

    #[test]
    fn hevc_parameter_sets_go_in_csd0_in_order() {
        let vps = [0x40u8, 0x01, 0x0C];
        let sps = [0x42u8, 0x01, 0x01];
        let pps = [0x44u8, 0x01, 0xC1];
        let au: [&[u8]; 4] = [&pps, &sps, &vps, &[0x26, 0x01, 0xAF]];
        let csd = csd_from_nals(Kind::Hevc, &au).unwrap();
        let expect: Vec<u8> = [&vps[..], &sps, &pps]
            .iter()
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect();
        assert_eq!(csd.csd0.as_deref(), Some(&expect[..]));
        assert!(csd.csd1.is_none());
        assert!(has_random_access(Kind::Hevc, &[&[0x26u8, 0x01, 0xAF][..]]));
        assert!(!has_random_access(Kind::Hevc, &[&[0x02u8, 0x01, 0xAF][..]]));
    }

    #[test]
    fn ten_bit_and_colour_keys() {
        let mut t = track(VideoCodec::Hevc);
        assert!(!wants_ten_bit(&t, None));
        t.dolby_vision_profile = Some(5);
        assert!(wants_ten_bit(&t, None));
        t.dolby_vision_profile = None;
        t.transfer = Some(TransferFunction::Pq);
        t.color_space = Some(ColorSpace::Bt2020);
        t.color_range = Some(ColorRange::Limited);
        assert!(wants_ten_bit(&t, None));
        assert_eq!(
            format_color_keys(&t),
            (
                Some(COLOR_STANDARD_BT2020),
                Some(COLOR_TRANSFER_ST2084),
                Some(COLOR_RANGE_LIMITED)
            )
        );
        let s = signal_from_format(Some(6), Some(7), Some(1));
        assert_eq!(s.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(s.transfer, Some(TransferFunction::Hlg));
        assert_eq!(s.color_range, Some(ColorRange::Full));
        assert_eq!(
            signal_from_format(Some(0), None, Some(9)),
            ColorSignal::default()
        );
    }

    #[test]
    fn reader_images_follow_the_engine_zero_copy_queue() {
        let mut t = track(VideoCodec::Hevc);
        // 4K: the engine queues two pictures, the reader holds six.
        (t.width, t.height) = (3840, 2160);
        assert_eq!(reader_max_images(&t, true), 6);
        assert_eq!(reader_max_images(&t, false), 6);
        // 1080p: four queued, eight in the reader.
        (t.width, t.height) = (1920, 1080);
        assert_eq!(reader_max_images(&t, false), 8);
        // Unknown size: sized for 4K.
        (t.width, t.height) = (0, 0);
        assert_eq!(reader_max_images(&t, true), 6);
    }

    #[test]
    fn input_size_and_timestamps() {
        assert_eq!(max_input_size(3840, 2160), 3840 * 2160 * 3 / 4);
        assert_eq!(max_input_size(320, 240), 256 * 1024);
        assert_eq!(max_input_size(0, 0), 1920 * 1080 * 3 / 4);
        assert_eq!(pts_to_us(1.5), 1_500_000);
        assert_eq!(pts_to_us(f64::NAN), 0);
        // Negative timestamps survive the u64 round trip through the codec.
        assert_eq!(pts_to_us(-0.042) as u64 as i64, -42_000);
    }
}
