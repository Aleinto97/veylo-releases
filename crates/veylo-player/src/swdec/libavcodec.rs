//! Software decoding through FFmpeg's `libavcodec` / `libavutil`, loaded at
//! run time (no FFmpeg crate, no headers, no link-time dependency). It is
//! the first choice for HEVC and H.264 (FFmpeg's decoders are much faster
//! than libde265 / OpenH264, and decode 10-bit H.264), and a fallback for
//! VP9 and AV1.
//!
//! # ABI
//!
//! Only FFmpeg 6 to 9 are accepted: `libavcodec` majors 60–63, each paired
//! with the `libavutil` major it was released with (58–61). Anything else
//! refuses to load, so the caller falls back to the other backends.
//!
//! Structs are touched as little as possible:
//! * `AVCodecContext` stays opaque: options go through `av_opt_set_int`
//!   and colour comes back through `av_opt_get_int`, both by name.
//! * `AVPacket`: `buf`, `pts`, `dts`, `data`, `size` lead the struct
//!   unchanged since FFmpeg 4.
//! * `AVFrame`: `data[8]`, `linesize[8]`, `extended_data`, `width`,
//!   `height`, `nb_samples`, `format` lead the struct unchanged since
//!   FFmpeg 1; `pts` follows `[key_frame,] pict_type, sample_aspect_ratio`
//!   (`key_frame` was dropped in later majors, which moves `pts` on 32-bit
//!   targets only).
//! * Pixel formats are matched by `av_get_pix_fmt_name`, not enum value.
//!
//! When the library loads, a freshly allocated packet and frame are
//! checked against the documented defaults (`AV_NOPTS_VALUE` timestamps,
//! `format == -1`, `extended_data == data`, `av_new_packet` filling
//! `data` / `size`), which also picks the `AVFrame.pts` offset. A layout
//! that does not match refuses to load instead of reading garbage.
//!
//! The `libavutil` functions are looked up through the `libavcodec` handle
//! first (on ELF and Mach-O that searches its own dependencies, so both
//! libraries are guaranteed to match), then through a separately loaded
//! `libavutil` of the paired major (Windows).
//!
//! # Bitstream
//!
//! H.264 / HEVC go in as Annex B: length-prefixed packets are rewritten
//! with start codes and the `avcC` / `hvcC` parameter sets go in front of
//! the first packet (and again after a reset), like the OpenH264 backend,
//! so no `extradata` field has to be written. Colour comes from the SPS,
//! HEVC HDR metadata from SEI. VP9 and AV1 packets pass through unchanged.
//! The PTS goes in as integer microseconds in `AVPacket.pts` and comes
//! back, reordered, in `AVFrame.pts`.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::mem::offset_of;
use std::sync::OnceLock;

use libloading::Library;

use super::{
    below_seek_floor, decode_error, decoder_threads_for_track, library_error, load_library,
    make_frame, pack, pack_semi_planar_raw, packet_nals, planar_from_raw, pts_to_us, resolve_color,
    us_to_pts, Chroma, SignalLog,
};
use crate::bitstream::{self, av1, hevc, AuScan, AvccConfig, ColorSignal, NalCodec, PreRollGate};
use crate::{
    ColorRange, HdrMetadata, Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame,
    VideoTrackInfo,
};

type AvCodec = c_void;
type AvCodecContext = c_void;
type AvPacket = c_void;
type AvFrame = c_void;

const AV_NOPTS_VALUE: i64 = i64::MIN;
/// `AV_LOG_ERROR`.
const AV_LOG_ERROR: c_int = 16;
/// `FF_THREAD_FRAME | FF_THREAD_SLICE`.
const THREAD_FRAME_AND_SLICE: i64 = 1 | 2;
/// `AV_CODEC_FLAG_UNALIGNED`: a picture cropped on its left is handed over
/// from the first column shown. Without it libavcodec keeps up to 31 hidden
/// columns (the plane would start at an unaligned address) and calls the
/// picture that much wider.
const FLAG_UNALIGNED: i64 = 1;
/// `FF_COMPLIANCE_STRICT`: a stream that does not say how far its pictures are
/// reordered is taken at its level's word. Otherwise libavcodec starts with no
/// reordering at all and loses pictures until it has seen enough of it.
const COMPLIANCE_STRICT: i64 = 1;
/// `AVCOL_RANGE_JPEG`.
const AVCOL_RANGE_JPEG: i64 = 2;
/// `AVCOL_RANGE_UNSPECIFIED` / `AVCOL_*_UNSPECIFIED` (H.273 code 2).
const AVCOL_RANGE_UNSPECIFIED: i64 = 0;
const H273_UNSPECIFIED: i64 = 2;

/// `FFERRTAG(a, b, c, d)` from `libavutil/error.h`.
const fn fferrtag(a: u8, b: u8, c: u8, d: u8) -> c_int {
    -((a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24) as c_int)
}
const AVERROR_EOF: c_int = fferrtag(b'E', b'O', b'F', b' ');
const AVERROR_INVALIDDATA: c_int = fferrtag(b'I', b'N', b'D', b'A');
/// `AVERROR(EAGAIN)`: FFmpeg negates the platform's errno value.
const AVERROR_EAGAIN: c_int = -libc::EAGAIN;

const HEVC_NAL_SPS: u8 = 33;
const HEVC_NAL_PREFIX_SEI: u8 = 39;
const HEVC_NAL_SUFFIX_SEI: u8 = 40;
const H264_NAL_SPS: u8 = 7;

/// `libavcodec` majors this backend knows the ABI of; `libavutil` must be
/// the major released alongside (`avcodec major - 2`).
const SUPPORTED_AVCODEC_MAJORS: std::ops::RangeInclusive<u32> = 60..=63;

fn paired_avutil_major(avcodec_major: u32) -> u32 {
    avcodec_major - 2
}

// ---------------------------------------------------------------------------
// Struct prefixes
// ---------------------------------------------------------------------------

/// The leading `AVPacket` fields (`libavcodec/packet.h`), unchanged since
/// FFmpeg 4.
#[repr(C)]
struct PacketHead {
    buf: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
}

/// The leading `AVFrame` fields shared by every supported major
/// (`libavutil/frame.h`).
#[repr(C)]
#[derive(Clone, Copy)]
struct FrameHead {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
}

/// `AVFrame` up to `pkt_dts` while it still had `int key_frame`.
#[repr(C)]
struct FrameWithKeyFrame {
    head: FrameHead,
    key_frame: c_int,
    pict_type: c_int,
    sample_aspect_ratio: [c_int; 2],
    pts: i64,
    pkt_dts: i64,
}

/// `AVFrame` up to `pkt_dts` without `key_frame` (libavutil 61, FFmpeg 9).
#[repr(C)]
struct FrameWithoutKeyFrame {
    head: FrameHead,
    pict_type: c_int,
    sample_aspect_ratio: [c_int; 2],
    pts: i64,
    pkt_dts: i64,
}

// ---------------------------------------------------------------------------
// Library
// ---------------------------------------------------------------------------

struct Api {
    _avcodec: Library,
    _avutil: Option<Library>,
    avcodec_major: u32,
    avutil_major: u32,
    /// Byte offset of `AVFrame.pts`, confirmed at load.
    frame_pts_offset: usize,

    find_decoder_by_name: unsafe extern "C" fn(*const c_char) -> *const AvCodec,
    alloc_context3: unsafe extern "C" fn(*const AvCodec) -> *mut AvCodecContext,
    free_context: unsafe extern "C" fn(*mut *mut AvCodecContext),
    open2: unsafe extern "C" fn(*mut AvCodecContext, *const AvCodec, *mut *mut c_void) -> c_int,
    send_packet: unsafe extern "C" fn(*mut AvCodecContext, *const AvPacket) -> c_int,
    receive_frame: unsafe extern "C" fn(*mut AvCodecContext, *mut AvFrame) -> c_int,
    flush_buffers: unsafe extern "C" fn(*mut AvCodecContext),
    packet_alloc: unsafe extern "C" fn() -> *mut AvPacket,
    new_packet: unsafe extern "C" fn(*mut AvPacket, c_int) -> c_int,
    packet_unref: unsafe extern "C" fn(*mut AvPacket),
    packet_free: unsafe extern "C" fn(*mut *mut AvPacket),
    frame_alloc: unsafe extern "C" fn() -> *mut AvFrame,
    frame_unref: unsafe extern "C" fn(*mut AvFrame),
    frame_free: unsafe extern "C" fn(*mut *mut AvFrame),
    opt_set_int: unsafe extern "C" fn(*mut c_void, *const c_char, i64, c_int) -> c_int,
    opt_get_int: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut i64) -> c_int,
    pix_fmt_name: unsafe extern "C" fn(c_int) -> *const c_char,
    strerror: unsafe extern "C" fn(c_int, *mut c_char, usize) -> c_int,
}

/// `libavcodec` file names to try, newest first.
#[cfg(not(any(target_os = "macos", windows)))]
const AVCODEC_LIBRARIES: &[&str] = &[
    "libavcodec.so.63",
    "libavcodec.so.62",
    "libavcodec.so.61",
    "libavcodec.so.60",
    "libavcodec.so",
];
#[cfg(target_os = "macos")]
const AVCODEC_LIBRARIES: &[&str] = &[
    "libavcodec.63.dylib",
    "libavcodec.62.dylib",
    "libavcodec.61.dylib",
    "libavcodec.60.dylib",
    "libavcodec.dylib",
];
#[cfg(windows)]
const AVCODEC_LIBRARIES: &[&str] = &[
    "avcodec-63.dll",
    "avcodec-62.dll",
    "avcodec-61.dll",
    "avcodec-60.dll",
];

/// `libavutil` file names for `major`, versioned first.
fn avutil_libraries(major: u32) -> Vec<String> {
    if cfg!(windows) {
        vec![format!("avutil-{major}.dll")]
    } else if cfg!(target_os = "macos") {
        vec![format!("libavutil.{major}.dylib"), "libavutil.dylib".into()]
    } else {
        vec![format!("libavutil.so.{major}"), "libavutil.so".into()]
    }
}

/// Look `name` up in each library in turn.
///
/// # Safety
/// `T` must be the symbol's real type.
unsafe fn symbol_in<T: Copy>(libs: &[&Library], name: &str) -> std::result::Result<T, String> {
    let mut last = String::new();
    for lib in libs {
        // SAFETY: forwarded to the caller.
        match unsafe { super::symbol::<T>(lib, name) } {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let avcodec = load_library(AVCODEC_LIBRARIES)?;
        // SAFETY: `unsigned avcodec_version(void)`.
        let avcodec_version: unsafe extern "C" fn() -> c_uint =
            unsafe { super::symbol(&avcodec, "avcodec_version")? };
        // SAFETY: no preconditions.
        let avcodec_major = unsafe { avcodec_version() } >> 16;
        if !SUPPORTED_AVCODEC_MAJORS.contains(&avcodec_major) {
            return Err(format!(
                "libavcodec major {avcodec_major} has an unverified ABI (supported: {}..={})",
                SUPPORTED_AVCODEC_MAJORS.start(),
                SUPPORTED_AVCODEC_MAJORS.end()
            ));
        }
        let expected_avutil = paired_avutil_major(avcodec_major);
        let names = avutil_libraries(expected_avutil);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let avutil = load_library(&names).ok();
        let libs: Vec<&Library> = std::iter::once(&avcodec).chain(avutil.as_ref()).collect();

        // SAFETY: every type matches its prototype in the FFmpeg headers
        // (avcodec.h, codec.h, packet.h, frame.h, opt.h, pixdesc.h,
        // error.h, log.h, avutil.h).
        unsafe {
            let avutil_version: unsafe extern "C" fn() -> c_uint =
                symbol_in(&libs, "avutil_version")?;
            let avutil_major = avutil_version() >> 16;
            if avutil_major != expected_avutil {
                return Err(format!(
                    "libavutil major {avutil_major} does not match libavcodec {avcodec_major} \
                     (expected {expected_avutil})"
                ));
            }
            let log_set_level: unsafe extern "C" fn(c_int) = symbol_in(&libs, "av_log_set_level")?;
            let mut api = Self {
                avcodec_major,
                avutil_major,
                frame_pts_offset: 0,
                find_decoder_by_name: symbol_in(&libs, "avcodec_find_decoder_by_name")?,
                alloc_context3: symbol_in(&libs, "avcodec_alloc_context3")?,
                free_context: symbol_in(&libs, "avcodec_free_context")?,
                open2: symbol_in(&libs, "avcodec_open2")?,
                send_packet: symbol_in(&libs, "avcodec_send_packet")?,
                receive_frame: symbol_in(&libs, "avcodec_receive_frame")?,
                flush_buffers: symbol_in(&libs, "avcodec_flush_buffers")?,
                packet_alloc: symbol_in(&libs, "av_packet_alloc")?,
                new_packet: symbol_in(&libs, "av_new_packet")?,
                packet_unref: symbol_in(&libs, "av_packet_unref")?,
                packet_free: symbol_in(&libs, "av_packet_free")?,
                frame_alloc: symbol_in(&libs, "av_frame_alloc")?,
                frame_unref: symbol_in(&libs, "av_frame_unref")?,
                frame_free: symbol_in(&libs, "av_frame_free")?,
                opt_set_int: symbol_in(&libs, "av_opt_set_int")?,
                opt_get_int: symbol_in(&libs, "av_opt_get_int")?,
                pix_fmt_name: symbol_in(&libs, "av_get_pix_fmt_name")?,
                strerror: symbol_in(&libs, "av_strerror")?,
                _avcodec: avcodec,
                _avutil: avutil,
            };
            api.check_packet_layout()?;
            api.frame_pts_offset = api.check_frame_layout()?;
            // FFmpeg logs to stderr; keep only real errors.
            log_set_level(AV_LOG_ERROR);
            Ok(api)
        }
    }

    /// Confirm the `AVPacket` prefix against `av_packet_alloc` /
    /// `av_new_packet` defaults.
    fn check_packet_layout(&self) -> std::result::Result<(), String> {
        // SAFETY: plain allocator; the packet is freed below.
        let mut pkt = unsafe { (self.packet_alloc)() };
        if pkt.is_null() {
            return Err("av_packet_alloc failed".into());
        }
        let head = pkt as *const PacketHead;
        // SAFETY: `pkt` is a live AVPacket, which starts with PacketHead
        // on every supported major (checked here).
        let ok = unsafe {
            let fresh = (*head).pts == AV_NOPTS_VALUE
                && (*head).dts == AV_NOPTS_VALUE
                && (*head).data.is_null()
                && (*head).size == 0
                && (*head).buf.is_null();
            let filled = fresh && (self.new_packet)(pkt, 16) == 0;
            let sized = filled
                && !(*head).data.is_null()
                && !(*head).buf.is_null()
                && (*head).size == 16
                && (*head).pts == AV_NOPTS_VALUE;
            (self.packet_unref)(pkt);
            let cleared = (*head).data.is_null() && (*head).size == 0;
            (self.packet_free)(&mut pkt);
            sized && cleared
        };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "AVPacket layout of libavcodec {} does not match",
                self.avcodec_major
            ))
        }
    }

    /// Confirm the `AVFrame` prefix against `av_frame_alloc` defaults and
    /// return the offset of `pts`.
    fn check_frame_layout(&self) -> std::result::Result<usize, String> {
        // SAFETY: plain allocator; the frame is freed below.
        let mut frame = unsafe { (self.frame_alloc)() };
        if frame.is_null() {
            return Err("av_frame_alloc failed".into());
        }
        let candidates = if self.avutil_major >= 61 {
            [
                offset_of!(FrameWithoutKeyFrame, pts),
                offset_of!(FrameWithKeyFrame, pts),
            ]
        } else {
            [
                offset_of!(FrameWithKeyFrame, pts),
                offset_of!(FrameWithoutKeyFrame, pts),
            ]
        };
        // SAFETY: `frame` is a live AVFrame (well over 200 bytes on every
        // supported major), so the head and both candidate `pts` /
        // `pkt_dts` pairs are in bounds.
        let found = unsafe {
            let head = std::ptr::read(frame as *const FrameHead);
            let head_ok = head.extended_data == frame.cast::<*mut u8>()
                && head.format == -1
                && head.width == 0
                && head.height == 0
                && head.data.iter().all(|p| p.is_null());
            let read = |off: usize| frame.cast::<u8>().add(off).cast::<i64>().read_unaligned();
            let found = candidates
                .into_iter()
                .find(|&off| read(off) == AV_NOPTS_VALUE && read(off + 8) == AV_NOPTS_VALUE);
            (self.frame_free)(&mut frame);
            found.filter(|_| head_ok)
        };
        found.ok_or_else(|| {
            format!(
                "AVFrame layout of libavutil {} does not match",
                self.avutil_major
            )
        })
    }

    fn error_text(&self, err: c_int) -> String {
        let mut buf = [0 as c_char; 128];
        // SAFETY: `buf` is writable for its length; av_strerror always
        // NUL-terminates.
        unsafe {
            (self.strerror)(err, buf.as_mut_ptr(), buf.len());
            CStr::from_ptr(buf.as_ptr())
        }
        .to_string_lossy()
        .into_owned()
    }

    fn find_decoder(&self, kind: Kind) -> Option<(*const AvCodec, &'static str)> {
        kind.decoder_names().iter().find_map(|name| {
            // SAFETY: NUL-terminated name.
            let codec = unsafe { (self.find_decoder_by_name)(name.as_ptr()) };
            (!codec.is_null()).then(|| (codec, name.to_str().unwrap_or("?")))
        })
    }

    /// Read an integer option of a codec context by name.
    fn opt_int(&self, ctx: *mut AvCodecContext, name: &CStr) -> Option<i64> {
        let mut v = 0i64;
        // SAFETY: valid context, NUL-terminated name, valid out-pointer.
        let r = unsafe { (self.opt_get_int)(ctx, name.as_ptr(), 0, &mut v) };
        (r >= 0).then_some(v)
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| library_error("libavcodec", e))
}

/// True when libavcodec loads with a verified ABI and has a decoder for
/// `codec`.
pub(super) fn supports(codec: &VideoCodec) -> bool {
    match (api(), Kind::of(codec)) {
        (Ok(api), Some(kind)) => api.find_decoder(kind).is_some(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Codecs and pixel formats
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    H264,
    Hevc,
    Vp9,
    Av1,
    Mpeg2,
    Mpeg4,
    Vp8,
    Vc1,
}

impl Kind {
    fn of(codec: &VideoCodec) -> Option<Self> {
        match codec {
            VideoCodec::H264 => Some(Self::H264),
            VideoCodec::Hevc => Some(Self::Hevc),
            VideoCodec::Vp9 => Some(Self::Vp9),
            VideoCodec::Av1 => Some(Self::Av1),
            VideoCodec::Unknown(id) => match id.trim().to_ascii_lowercase().as_str() {
                "mpeg2" | "mpeg2video" | "v_mpeg2" => Some(Self::Mpeg2),
                "mpeg4" | "v_mpeg4/iso/asp" | "v_mpeg4/iso/sp" | "v_mpeg4/iso/ap" | "mp4v" => {
                    Some(Self::Mpeg4)
                }
                "vp8" | "v_vp8" | "vp08" => Some(Self::Vp8),
                "vc1" | "wvc1" | "vc-1" => Some(Self::Vc1),
                _ => None,
            },
        }
    }

    /// FFmpeg software decoders, best first. The native `av1` decoder is
    /// hardware-only, so AV1 needs a wrapped library.
    fn decoder_names(self) -> &'static [&'static CStr] {
        match self {
            Self::H264 => &[c"h264"],
            Self::Hevc => &[c"hevc"],
            Self::Vp9 => &[c"vp9"],
            Self::Av1 => &[c"libdav1d", c"libaom-av1"],
            Self::Mpeg2 => &[c"mpeg2video"],
            Self::Mpeg4 => &[c"mpeg4"],
            Self::Vp8 => &[c"vp8"],
            Self::Vc1 => &[c"vc1"],
        }
    }

    /// The decoder's [`VideoDecoder::name`]; the `sw-<codec>` prefix is what
    /// diagnostics classify by.
    fn label(self) -> &'static str {
        match self {
            Self::H264 => "sw-h264 (libavcodec)",
            Self::Hevc => "sw-hevc (libavcodec)",
            Self::Vp9 => "sw-vp9 (libavcodec)",
            Self::Av1 => "sw-av1 (libavcodec)",
            Self::Mpeg2 => "sw-mpeg2 (libavcodec)",
            Self::Mpeg4 => "sw-mpeg4 (libavcodec)",
            Self::Vp8 => "sw-vp8 (libavcodec)",
            Self::Vc1 => "sw-vc1 (libavcodec)",
        }
    }

    fn is_nal_based(self) -> bool {
        matches!(self, Self::H264 | Self::Hevc)
    }
}

/// How a decoded picture's planes are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixLayout {
    /// Three planes (one for `Mono`), samples deeper than 8 bits in 16-bit
    /// LE words with the value in the low bits.
    Planar { chroma: Chroma, bit_depth: u32 },
    /// NV12 / P010-style luma plus interleaved chroma, deep samples in the
    /// high bits already.
    SemiPlanar { high: bool },
}

/// Layout and "full range implied" for an FFmpeg pixel format name.
fn pix_layout(name: &str) -> Option<(PixLayout, bool)> {
    use Chroma::*;
    let planar = |chroma, bit_depth| PixLayout::Planar { chroma, bit_depth };
    Some(match name {
        "yuv420p" => (planar(I420, 8), false),
        "yuvj420p" => (planar(I420, 8), true),
        "yuv422p" => (planar(I422, 8), false),
        "yuvj422p" => (planar(I422, 8), true),
        "yuv444p" => (planar(I444, 8), false),
        "yuvj444p" => (planar(I444, 8), true),
        "gray" => (planar(Mono, 8), false),
        "yuv420p10le" => (planar(I420, 10), false),
        "yuv422p10le" => (planar(I422, 10), false),
        "yuv444p10le" => (planar(I444, 10), false),
        "gray10le" => (planar(Mono, 10), false),
        "yuv420p12le" => (planar(I420, 12), false),
        "yuv422p12le" => (planar(I422, 12), false),
        "yuv444p12le" => (planar(I444, 12), false),
        "gray12le" => (planar(Mono, 12), false),
        "nv12" => (PixLayout::SemiPlanar { high: false }, false),
        "p010le" | "p012le" | "p016le" => (PixLayout::SemiPlanar { high: true }, false),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// Video decoder on FFmpeg's libavcodec.
pub struct LibavcodecDecoder {
    api: &'static Api,
    kind: Kind,
    ctx: *mut AvCodecContext,
    pkt: *mut AvPacket,
    frame: *mut AvFrame,
    track: VideoTrackInfo,
    /// NAL length prefix of H.264 / HEVC packets (0: Annex B).
    nal_length_size: u8,
    /// Annex B parameter sets (and HEVC SEI) of the configuration record,
    /// put in front of the first packet and again after every reset.
    config: Vec<u8>,
    config_pending: bool,
    /// Colour description of the latest SPS (H.264 / HEVC).
    signal: ColorSignal,
    /// Static HDR metadata of the latest SEI messages (HEVC).
    sei_hdr: HdrMetadata,
    /// [`Self::signal`] and [`Self::sei_hdr`] at each packet sent.
    signals: SignalLog,
    /// True once static CTA-861.3 `content_light_level_info` provided `max_cll`.
    has_static_max_cll: bool,
    seek_floor: Option<f64>,
    /// End of stream was sent; the next packet needs a flush first.
    draining: bool,
    /// PTS of the last picture handed out, for pictures without one.
    last_pts: Option<f64>,
    /// Annex B staging buffer, reused between packets.
    annexb: Vec<u8>,
    /// Which access units a seek pre-roll may leave undecoded (H.264 /
    /// HEVC).
    pre_roll: Option<PreRollGate>,
    /// A key frame went in since open / the last reset: pre-roll skips
    /// only start after one.
    keyframe_seen: bool,
    /// Access units dropped undecoded before the current seek floor.
    pub(super) skipped_decodes: u32,
    /// AV1: the active sequence header, for reading frame headers.
    av1_seq: Option<av1::Av1SequenceHeader>,
    /// Worker threads the context was opened with.
    threads: usize,
    /// Layout of the last `AVFrame.format` seen, so the name lookup and
    /// match run once per stream rather than per picture.
    last_pix_fmt: Option<(c_int, PixLayout, bool)>,
    /// Context colour (VP9, AV1) read for the last picture's
    /// (width, height, format).
    ctx_signal: Option<((c_int, c_int, c_int), ColorSignal)>,
    /// Pictures still to re-read the context colour for after a key
    /// frame went in (a new sequence may change it at the same size;
    /// frame threads delay its output by up to `threads` pictures).
    ctx_signal_refresh: usize,
}

// SAFETY: the context, packet and frame are only touched through
// `&mut self`; FFmpeg's worker threads synchronise internally.
unsafe impl Send for LibavcodecDecoder {}

impl LibavcodecDecoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let api = api()?;
        let kind = Kind::of(&track.codec).ok_or_else(|| {
            PlayerError::UnsupportedCodec(format!("libavcodec: no decoder for {:?}", track.codec))
        })?;
        let (codec, codec_name) = api.find_decoder(kind).ok_or_else(|| {
            PlayerError::UnsupportedCodec(format!(
                "this libavcodec has no software {kind:?} decoder"
            ))
        })?;
        let mut dec = Self {
            api,
            kind,
            ctx: std::ptr::null_mut(),
            pkt: std::ptr::null_mut(),
            frame: std::ptr::null_mut(),
            track: track.clone(),
            nal_length_size: 0,
            config: Vec::new(),
            config_pending: false,
            signal: ColorSignal::default(),
            sei_hdr: HdrMetadata::default(),
            signals: SignalLog::default(),
            has_static_max_cll: false,
            seek_floor: None,
            draining: false,
            last_pts: None,
            annexb: Vec::new(),
            pre_roll: match kind {
                Kind::H264 => Some(PreRollGate::new(NalCodec::H264)),
                Kind::Hevc => Some(PreRollGate::new(NalCodec::Hevc)),
                _ => None,
            },
            keyframe_seen: false,
            skipped_decodes: 0,
            av1_seq: None,
            threads: 0,
            last_pix_fmt: None,
            ctx_signal: None,
            ctx_signal_refresh: 0,
        };
        dec.read_config(track)?;
        dec.open(codec, codec_name)?;
        Ok(dec)
    }

    /// Parameter sets of the `avcC` / `hvcC` record as Annex B, and the
    /// NAL length size of the packets.
    fn read_config(&mut self, track: &VideoTrackInfo) -> Result<()> {
        if self.kind == Kind::Av1 {
            // av1C: marker/version byte, three header bytes, configOBUs.
            if let [m, _, _, _, obus @ ..] = track.extra_data.as_slice() {
                if m & 0x80 != 0 {
                    self.inspect_av1(obus);
                }
            }
        }
        if self.kind == Kind::Mpeg4 && !track.extra_data.is_empty() {
            self.config = track.extra_data.clone();
            self.config_pending = true;
            return Ok(());
        }
        if self.kind == Kind::Vc1 && !track.extra_data.is_empty() {
            let seq = if track.extra_data.starts_with(&[0, 0, 1]) {
                Some(track.extra_data.as_slice())
            } else if track.extra_data.len() > 40
                && track.extra_data[16..20].eq_ignore_ascii_case(b"WVC1")
            {
                track.extra_data[40..]
                    .windows(3)
                    .position(|w| w == [0, 0, 1])
                    .map(|p| &track.extra_data[40 + p..])
            } else {
                None
            };
            if let Some(seq) = seq {
                self.config = seq.to_vec();
                self.config_pending = true;
            }
            return Ok(());
        }
        if !self.kind.is_nal_based() {
            return Ok(());
        }
        let valid_len = |n: u8| (1..=4).contains(&n) && n != 3;
        let nals: Vec<Vec<u8>> = if track.extra_data.is_empty() {
            self.nal_length_size = if valid_len(track.nal_length_size) {
                track.nal_length_size
            } else {
                0
            };
            Vec::new()
        } else if self.kind == Kind::Hevc {
            let cfg = hevc::HvccConfig::parse(&track.extra_data)?;
            self.nal_length_size = cfg.nal_length_size;
            let mut nals = cfg.parameter_sets();
            nals.extend(
                cfg.arrays
                    .iter()
                    .filter(|a| {
                        matches!(a.nal_unit_type, HEVC_NAL_PREFIX_SEI | HEVC_NAL_SUFFIX_SEI)
                    })
                    .flat_map(|a| a.nalus.iter().cloned()),
            );
            nals
        } else {
            let cfg = AvccConfig::parse(&track.extra_data)?;
            self.nal_length_size = cfg.nal_length_size;
            cfg.sps.into_iter().chain(cfg.pps).collect()
        };
        if let Some(gate) = self.pre_roll.as_mut() {
            gate.observe_config(nals.iter().map(Vec::as_slice));
        }
        for nal in &nals {
            self.inspect_nal(nal);
            self.config.extend_from_slice(&[0, 0, 0, 1]);
            self.config.extend_from_slice(nal);
        }
        self.config_pending = !self.config.is_empty();
        Ok(())
    }

    fn open(&mut self, codec: *const AvCodec, codec_name: &str) -> Result<()> {
        let api = self.api;
        // SAFETY: `codec` came from avcodec_find_decoder_by_name.
        self.ctx = unsafe { (api.alloc_context3)(codec) };
        if self.ctx.is_null() {
            return Err(PlayerError::HwDec("avcodec_alloc_context3 failed".into()));
        }
        // Frame threads each hold their own pictures: fewer for 4K keeps
        // tens of MiB of decoder buffers back without dropping below
        // real time.
        self.threads =
            decoder_threads_for_track(self.track.width, self.track.height, self.track.fps);
        let threads = self.threads as i64;
        let mut options = vec![
            (c"threads", threads),
            (c"thread_type", THREAD_FRAME_AND_SLICE),
            (c"flags", FLAG_UNALIGNED),
        ];
        if self.kind == Kind::H264 {
            options.push((c"strict", COMPLIANCE_STRICT));
        }
        for (name, value) in options {
            // SAFETY: valid context; all are `AVCodecContext` options.
            let r = unsafe { (api.opt_set_int)(self.ctx, name.as_ptr(), value, 0) };
            if r < 0 {
                log::warn!(
                    "libavcodec: cannot set {}: {}",
                    name.to_string_lossy(),
                    api.error_text(r)
                );
            }
        }
        // SAFETY: valid context and codec; no options dictionary.
        let r = unsafe { (api.open2)(self.ctx, codec, std::ptr::null_mut()) };
        if r < 0 {
            return Err(PlayerError::HwDec(format!(
                "avcodec_open2({codec_name}): {}",
                api.error_text(r)
            )));
        }
        // SAFETY: plain allocators.
        unsafe {
            self.pkt = (api.packet_alloc)();
            self.frame = (api.frame_alloc)();
        }
        if self.pkt.is_null() || self.frame.is_null() {
            return Err(PlayerError::HwDec(
                "av_packet_alloc / av_frame_alloc failed".into(),
            ));
        }
        log::debug!(
            "libavcodec {} ({codec_name}): {threads} threads, frame+slice",
            self.api.avcodec_major
        );
        Ok(())
    }

    /// Track colour and HDR state from parameter sets and SEI.
    fn inspect_nal(&mut self, nal: &[u8]) {
        let Some(&first) = nal.first() else { return };
        match self.kind {
            Kind::Hevc => match (first >> 1) & 0x3f {
                HEVC_NAL_SPS => {
                    if let Ok(parsed) = hevc::ParsedNal::new(nal) {
                        if let Ok(sps) = hevc::Sps::parse(&parsed.rbsp) {
                            self.signal = sps.color_signal();
                        }
                    }
                }
                HEVC_NAL_PREFIX_SEI | HEVC_NAL_SUFFIX_SEI => {
                    if let Some(hdr) = hevc::sei_hdr_metadata(nal) {
                        if hdr.max_cll.is_some() {
                            self.has_static_max_cll = true;
                        }
                        self.sei_hdr = hdr.merge_fallback(&self.sei_hdr);
                    }
                    if !self.has_static_max_cll {
                        if let Some(crate::bitstream::DynamicHdrMetadata::Hdr10Plus(hdr10p)) =
                            hevc::sei_dynamic_hdr_metadata(nal)
                        {
                            if let Some(peak) = hdr10p.peak_nits() {
                                self.sei_hdr.max_cll =
                                    Some(peak.round().clamp(1.0, 10_000.0) as u32);
                            }
                        }
                    }
                }
                _ => {}
            },
            Kind::H264 if first & 0x1f == H264_NAL_SPS => {
                use crate::bitstream::h264::{ParsedNal, Sps};
                if let Ok(parsed) = ParsedNal::new(nal) {
                    if let Ok(sps) = Sps::parse(&parsed.rbsp) {
                        self.signal = sps.color_signal();
                    }
                }
            }
            _ => {}
        }
    }

    /// Static HDR metadata of the metadata OBUs in an AV1 temporal unit
    /// (or `av1C` configOBUs): libavcodec's AV1 wrappers do not hand it
    /// back through the API used here.
    fn inspect_av1(&mut self, data: &[u8]) {
        let Ok(obus) = av1::split_obus(data) else {
            return;
        };
        for obu in obus {
            match obu.obu_type {
                av1::OBU_METADATA => {
                    if let Ok(Some(hdr)) = av1::parse_metadata_hdr(obu.payload) {
                        if hdr.max_cll.is_some() {
                            self.has_static_max_cll = true;
                        }
                        self.sei_hdr = hdr.merge_fallback(&self.sei_hdr);
                    }
                    if !self.has_static_max_cll {
                        if let Some(crate::bitstream::DynamicHdrMetadata::Hdr10Plus(hdr10p)) =
                            av1::parse_metadata_dynamic_hdr(obu.payload)
                        {
                            if let Some(peak) = hdr10p.peak_nits() {
                                self.sei_hdr.max_cll =
                                    Some(peak.round().clamp(1.0, 10_000.0) as u32);
                            }
                        }
                    }
                }
                av1::OBU_SEQUENCE_HEADER => {
                    self.av1_seq = av1::Av1SequenceHeader::parse(obu.payload).ok();
                }
                _ => {}
            }
        }
    }

    /// Build this packet's Annex B payload in `self.annexb` (the
    /// copying path, for 1- and 2-byte length prefixes, Annex B input and
    /// packets the 4-byte walk refuses). Returns the pre-roll scan.
    fn stage_annexb(&mut self, data: &[u8]) -> Result<AuScan> {
        let mut buf = std::mem::take(&mut self.annexb);
        buf.clear();
        let nals = match packet_nals(data, self.nal_length_size) {
            Ok(n) => n,
            Err(e) => {
                // As before: a packet that cannot be framed still uses up
                // the pending parameter sets.
                self.config_pending = false;
                self.annexb = buf;
                return Err(e);
            }
        };
        if self.config_pending {
            buf.extend_from_slice(&self.config);
        }
        let mut scan = AuScan::default();
        for nal in nals {
            self.inspect_nal(nal);
            if let Some(gate) = self.pre_roll.as_mut() {
                gate.scan(&mut scan, nal);
            }
            buf.extend_from_slice(&[0, 0, 0, 1]);
            buf.extend_from_slice(nal);
        }
        self.annexb = buf;
        Ok(scan)
    }

    /// Walk a 4-byte length-prefixed packet for the single-copy path:
    /// inspects every NAL unit and scans it for the pre-roll. `None` when
    /// the packet needs the copying path (the walk inspects nothing then:
    /// it fails before any unit or the packet is refused as a whole).
    fn walk_len4(&mut self, data: &[u8]) -> Option<AuScan> {
        if self.nal_length_size != 4 || !bitstream::walk_avcc4(data, |_| {}) {
            return None;
        }
        let mut scan = AuScan::default();
        bitstream::walk_avcc4(data, |nal| {
            self.inspect_nal(nal);
            if let Some(gate) = self.pre_roll.as_mut() {
                gate.scan(&mut scan, nal);
            }
        });
        Some(scan)
    }

    /// Whether a pre-roll may drop this access unit: before the seek
    /// floor, after a key frame, and nothing later depends on it.
    fn pre_roll_skips(&self, scan: &AuScan, pts_secs: f64) -> bool {
        self.keyframe_seen
            && !self.config_pending
            && bitstream::seek_skips_decode(self.seek_floor, pts_secs)
            && self.pre_roll.as_ref().is_some_and(|g| g.disposable(scan))
    }

    /// AV1: whether a pre-roll may drop this temporal unit (no frame in it
    /// refreshes a reference slot).
    fn av1_pre_roll_skips(&self, data: &[u8], pts_secs: f64) -> bool {
        self.keyframe_seen
            && bitstream::seek_skips_decode(self.seek_floor, pts_secs)
            && self
                .av1_seq
                .as_ref()
                .is_some_and(|seq| av1::temporal_unit_is_disposable(seq, data))
    }

    /// Send a 4-byte length-prefixed packet, copied once straight into the
    /// `AVPacket` (after the pending parameter sets) with its lengths
    /// overwritten by start codes in place: the same bytes the copying
    /// path builds.
    fn send_len4(&mut self, data: &[u8], pts_us: i64, out: &mut Vec<VideoFrame>) -> Result<()> {
        let prefix = if self.config_pending {
            self.config_pending = false;
            std::mem::take(&mut self.config)
        } else {
            Vec::new()
        };
        let r = self.send_with(prefix.len() + data.len(), pts_us, out, |dst| {
            dst[..prefix.len()].copy_from_slice(&prefix);
            dst[prefix.len()..].copy_from_slice(data);
            let rewritten = bitstream::avcc4_to_annexb_in_place(&mut dst[prefix.len()..]);
            debug_assert!(rewritten, "walk_avcc4 accepted the packet");
        });
        if !prefix.is_empty() {
            self.config = prefix;
        }
        r
    }

    /// Send one packet (`None`: end of stream), receiving pictures whenever
    /// the decoder's input queue is full.
    fn send(&mut self, payload: Option<(&[u8], i64)>, out: &mut Vec<VideoFrame>) -> Result<()> {
        match payload {
            Some((bytes, pts_us)) => {
                self.send_with(bytes.len(), pts_us, out, |dst| dst.copy_from_slice(bytes))
            }
            None => self.send_packet(std::ptr::null(), out),
        }
    }

    /// Send a `len`-byte packet whose payload `fill` writes straight into
    /// the `AVPacket`.
    fn send_with(
        &mut self,
        len: usize,
        pts_us: i64,
        out: &mut Vec<VideoFrame>,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<()> {
        let api = self.api;
        let size =
            c_int::try_from(len).map_err(|_| decode_error("libavcodec: packet too large"))?;
        // SAFETY: valid packet; av_new_packet allocates `size` bytes plus
        // zeroed padding and resets the other fields.
        let r = unsafe { (api.new_packet)(self.pkt, size) };
        if r < 0 {
            return Err(decode_error(format!(
                "av_new_packet: {}",
                api.error_text(r)
            )));
        }
        // SAFETY: `data` holds at least `len` bytes (checked at load that
        // av_new_packet fills `data` / `size`); the slice ends before the
        // packet is sent or unreferenced.
        unsafe {
            let head = self.pkt as *mut PacketHead;
            fill(std::slice::from_raw_parts_mut((*head).data, len));
            std::ptr::addr_of_mut!((*head).pts).write(pts_us);
        }
        let in_force = ColorSignal {
            hdr_metadata: self.sei_hdr,
            ..self.signal
        };
        self.signals.note(pts_us, in_force);
        self.send_packet(self.pkt, out)
    }

    /// `avcodec_send_packet` of a filled packet (or null: end of stream).
    fn send_packet(&mut self, pkt: *const AvPacket, out: &mut Vec<VideoFrame>) -> Result<()> {
        let api = self.api;
        let mut result = Ok(());
        let mut stalls = 0;
        loop {
            // SAFETY: valid context; `pkt` is a filled packet or null.
            let r = unsafe { (api.send_packet)(self.ctx, pkt) };
            if r == AVERROR_EAGAIN {
                // The output must be read before more input is accepted.
                match self.receive(out) {
                    Ok(0) if stalls >= 2 => {
                        result = Err(decode_error("libavcodec accepts neither input nor output"));
                        break;
                    }
                    Ok(0) => stalls += 1,
                    Ok(_) => stalls = 0,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
                continue;
            }
            if r == AVERROR_INVALIDDATA {
                log::warn!("libavcodec: skipped a corrupt packet");
            } else if r < 0 && r != AVERROR_EOF {
                result = Err(decode_error(format!(
                    "avcodec_send_packet: {}",
                    api.error_text(r)
                )));
            }
            break;
        }
        if !pkt.is_null() {
            // SAFETY: the decoder took its own reference.
            unsafe { (api.packet_unref)(self.pkt) };
        }
        result?;
        self.receive(out)?;
        Ok(())
    }

    /// Take every picture the decoder has ready; returns how many came out
    /// (including ones dropped below the seek floor).
    fn receive(&mut self, out: &mut Vec<VideoFrame>) -> Result<usize> {
        let mut n = 0;
        let mut errors = 0;
        loop {
            // SAFETY: valid context and frame.
            let r = unsafe { (self.api.receive_frame)(self.ctx, self.frame) };
            if r == AVERROR_EAGAIN || r == AVERROR_EOF {
                return Ok(n);
            }
            if r == AVERROR_INVALIDDATA && errors < 64 {
                // One picture failed; the decoder carries on with the next.
                errors += 1;
                log::warn!("libavcodec: dropped a corrupt picture");
                continue;
            }
            if r < 0 {
                return Err(decode_error(format!(
                    "avcodec_receive_frame: {}",
                    self.api.error_text(r)
                )));
            }
            n += 1;
            let frame = self.convert();
            // SAFETY: the picture is not used after this.
            unsafe { (self.api.frame_unref)(self.frame) };
            if let Some(frame) = frame? {
                out.push(frame);
            }
        }
    }

    /// Pack the picture in `self.frame`.
    fn convert(&mut self) -> Result<Option<VideoFrame>> {
        let api = self.api;
        // SAFETY: `frame` holds a decoded picture; the head and `pts` are
        // at offsets confirmed at load.
        let (head, raw_pts) = unsafe {
            (
                std::ptr::read(self.frame as *const FrameHead),
                self.frame
                    .cast::<u8>()
                    .add(api.frame_pts_offset)
                    .cast::<i64>()
                    .read_unaligned(),
            )
        };
        let pts = if raw_pts == AV_NOPTS_VALUE {
            let step = if self.track.fps > 0.0 {
                1.0 / self.track.fps
            } else {
                0.0
            };
            self.last_pts.map_or(0.0, |p| p + step)
        } else {
            us_to_pts(raw_pts)
        };
        self.last_pts = Some(pts);
        if below_seek_floor(self.seek_floor, pts) {
            return Ok(None);
        }
        let (width, height) = (head.width.max(0) as usize, head.height.max(0) as usize);
        let (layout, full_range) = match self.last_pix_fmt {
            Some((format, layout, full)) if format == head.format => (layout, full),
            _ => {
                let found = self.pix_layout_of(head.format)?;
                self.last_pix_fmt = Some((head.format, found.0, found.1));
                found
            }
        };
        let ptrs = head.data.map(|p| p.cast_const());
        let strides = head.linesize.map(|s| s as isize);
        let packed = match layout {
            PixLayout::Planar { chroma, bit_depth } => {
                // SAFETY: the planes of a live picture of this size and
                // format, valid until av_frame_unref.
                let planar = unsafe {
                    planar_from_raw(
                        width,
                        height,
                        bit_depth,
                        chroma,
                        [ptrs[0], ptrs[1], ptrs[2]],
                        [strides[0], strides[1], strides[2]],
                    )?
                };
                pack(&planar)
            }
            PixLayout::SemiPlanar { high } => {
                // SAFETY: as above, for a two-plane picture.
                unsafe {
                    pack_semi_planar_raw(
                        width,
                        height,
                        high,
                        [ptrs[0], ptrs[1]],
                        [strides[0], strides[1]],
                    )?
                }
            }
        };
        let now = ColorSignal {
            hdr_metadata: self.sei_hdr,
            ..self.signal
        };
        let sent = self.signals.take(raw_pts).unwrap_or(now);
        let mut signal = if self.kind.is_nal_based() {
            sent
        } else {
            let key = (head.width, head.height, head.format);
            match self.ctx_signal {
                Some((k, signal)) if k == key && self.ctx_signal_refresh == 0 => signal,
                _ => {
                    self.ctx_signal_refresh = self.ctx_signal_refresh.saturating_sub(1);
                    let signal = self.context_signal();
                    self.ctx_signal = Some((key, signal));
                    signal
                }
            }
        };
        signal.hdr_metadata = sent.hdr_metadata;
        if full_range && signal.color_range.is_none() {
            signal.color_range = Some(ColorRange::Full);
        }
        let color = resolve_color(&signal, &self.track, height as u32);
        Ok(Some(make_frame(
            packed,
            width as u32,
            height as u32,
            pts,
            color,
        )))
    }

    /// Layout of FFmpeg pixel format `format`, looked up by name.
    fn pix_layout_of(&self, format: c_int) -> Result<(PixLayout, bool)> {
        // SAFETY: returns a static string or null.
        let name = unsafe { (self.api.pix_fmt_name)(format) };
        let name = if name.is_null() {
            String::new()
        } else {
            // SAFETY: NUL-terminated static string.
            unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned()
        };
        pix_layout(&name).ok_or_else(|| {
            PlayerError::UnsupportedCodec(format!(
                "libavcodec returned pixel format {name:?} ({format})"
            ))
        })
    }

    /// Colour description the decoder exported on its context (VP9, AV1),
    /// read through the AVOption table so no struct offset is involved.
    fn context_signal(&self) -> ColorSignal {
        let get = |name: &CStr| self.api.opt_int(self.ctx, name);
        let code = |name: &CStr| {
            get(name)
                .filter(|&v| v != H273_UNSPECIFIED && (0..=255).contains(&v))
                .map(|v| v as u8)
        };
        ColorSignal {
            color_space: code(c"colorspace").and_then(bitstream::color_space_from_matrix),
            transfer: code(c"color_trc").and_then(bitstream::transfer_from_characteristics),
            color_range: get(c"color_range")
                .filter(|&r| r != AVCOL_RANGE_UNSPECIFIED)
                .map(|r| bitstream::color_range_from_flag(r == AVCOL_RANGE_JPEG)),
            ..Default::default()
        }
    }

    fn note_skipped_decode(&mut self) {
        self.skipped_decodes += 1;
    }

    fn close(&mut self) {
        let api = self.api;
        // SAFETY: each pointer is live or null; the free functions accept
        // null and reset the pointer.
        unsafe {
            if !self.frame.is_null() {
                (api.frame_free)(&mut self.frame);
            }
            if !self.pkt.is_null() {
                (api.packet_free)(&mut self.pkt);
            }
            if !self.ctx.is_null() {
                (api.free_context)(&mut self.ctx);
            }
        }
    }
}

impl Drop for LibavcodecDecoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl VideoDecoder for LibavcodecDecoder {
    fn name(&self) -> &str {
        self.kind.label()
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        if self.draining {
            // SAFETY: valid context; leaves the end-of-stream state.
            unsafe { (self.api.flush_buffers)(self.ctx) };
            self.draining = false;
            self.config_pending = !self.config.is_empty();
            self.keyframe_seen = false;
        }
        let pts_us = pts_to_us(packet.pts_secs);
        let mut out = Vec::new();
        if self.kind.is_nal_based() {
            if let Some(scan) = self.walk_len4(&packet.data) {
                if self.pre_roll_skips(&scan, packet.pts_secs) {
                    self.note_skipped_decode();
                    return Ok(out);
                }
                self.keyframe_seen |= packet.is_keyframe;
                self.send_len4(&packet.data, pts_us, &mut out)?;
                return Ok(out);
            }
            let scan = self.stage_annexb(&packet.data)?;
            if self.annexb.is_empty() {
                return Ok(out);
            }
            if self.pre_roll_skips(&scan, packet.pts_secs) {
                self.note_skipped_decode();
                return Ok(out);
            }
            self.config_pending = false;
            self.keyframe_seen |= packet.is_keyframe;
            let buf = std::mem::take(&mut self.annexb);
            let r = self.send(Some((&buf, pts_us)), &mut out);
            self.annexb = buf;
            r?;
        } else {
            if packet.data.is_empty() {
                return Ok(out);
            }
            if self.kind == Kind::Av1 {
                self.inspect_av1(&packet.data);
                if self.av1_pre_roll_skips(&packet.data, packet.pts_secs) {
                    self.note_skipped_decode();
                    return Ok(out);
                }
            }
            if packet.is_keyframe {
                self.ctx_signal_refresh = self.threads + 4;
            }
            self.keyframe_seen |= packet.is_keyframe;
            if self.config_pending {
                self.config_pending = false;
                let mut combined = Vec::with_capacity(self.config.len() + packet.data.len());
                combined.extend_from_slice(&self.config);
                combined.extend_from_slice(&packet.data);
                self.send(Some((&combined, pts_us)), &mut out)?;
            } else {
                self.send(Some((&packet.data, pts_us)), &mut out)?;
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        if !self.draining {
            self.draining = true;
            self.send(None, &mut out)?;
        }
        self.receive(&mut out)?;
        Ok(out)
    }

    fn reset(&mut self) -> Result<()> {
        // SAFETY: valid context.
        unsafe { (self.api.flush_buffers)(self.ctx) };
        self.draining = false;
        self.config_pending = !self.config.is_empty();
        self.seek_floor = None;
        self.last_pts = None;
        self.signals.clear();
        self.ctx_signal = None;
        self.ctx_signal_refresh = 0;
        self.keyframe_seen = false;
        Ok(())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
        if self.skipped_decodes > 0 {
            log::debug!(
                "libavcodec: {} access units before the seek floor not decoded",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_tags_match_ffmpeg() {
        // Values from libavutil/error.h on this platform.
        assert_eq!(AVERROR_EOF, -541_478_725);
        assert_eq!(AVERROR_INVALIDDATA, -1_094_995_529);
        #[cfg(target_os = "linux")]
        assert_eq!(AVERROR_EAGAIN, -11);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn struct_prefixes_match_the_headers() {
        // Offsets measured from FFmpeg 9.1 headers on a 64-bit host.
        assert_eq!(offset_of!(PacketHead, pts), 8);
        assert_eq!(offset_of!(PacketHead, dts), 16);
        assert_eq!(offset_of!(PacketHead, data), 24);
        assert_eq!(offset_of!(PacketHead, size), 32);
        assert_eq!(offset_of!(FrameHead, linesize), 64);
        assert_eq!(offset_of!(FrameHead, extended_data), 96);
        assert_eq!(offset_of!(FrameHead, width), 104);
        assert_eq!(offset_of!(FrameHead, height), 108);
        assert_eq!(offset_of!(FrameHead, format), 116);
        assert_eq!(offset_of!(FrameWithoutKeyFrame, pts), 136);
        assert_eq!(offset_of!(FrameWithKeyFrame, pts), 136);
    }

    #[test]
    fn pixel_formats_map_by_name() {
        assert_eq!(
            pix_layout("yuv420p10le"),
            Some((
                PixLayout::Planar {
                    chroma: Chroma::I420,
                    bit_depth: 10
                },
                false
            ))
        );
        assert_eq!(
            pix_layout("yuvj420p").map(|l| l.1),
            Some(true),
            "yuvj implies full range"
        );
        assert_eq!(
            pix_layout("p010le"),
            Some((PixLayout::SemiPlanar { high: true }, false))
        );
        assert_eq!(
            pix_layout("nv12"),
            Some((PixLayout::SemiPlanar { high: false }, false))
        );
        assert!(pix_layout("yuv420p10be").is_none());
        assert!(pix_layout("rgb24").is_none());
    }

    /// The host's FFmpeg loads, its ABI checks pass and it names the pixel
    /// formats this backend relies on (skips when FFmpeg is absent).
    #[test]
    fn probe_loads_and_checks_the_abi() {
        let api = match api() {
            Ok(api) => api,
            Err(e) => {
                assert!(
                    std::env::var("VEYLO_REQUIRE_SWDEC").as_deref() != Ok("1"),
                    "libavcodec required: {e}"
                );
                eprintln!("skipping: {e}");
                return;
            }
        };
        eprintln!(
            "libavcodec {} / libavutil {}, AVFrame.pts at {}",
            api.avcodec_major, api.avutil_major, api.frame_pts_offset
        );
        assert_eq!(paired_avutil_major(api.avcodec_major), api.avutil_major);
        assert!(supports(&VideoCodec::Hevc), "no hevc decoder");
        assert!(supports(&VideoCodec::H264), "no h264 decoder");
        assert!(
            supports(&VideoCodec::Unknown("mpeg2".into())),
            "no mpeg2video decoder"
        );
        assert!(
            supports(&VideoCodec::Unknown("mpeg4".into())),
            "no mpeg4 decoder"
        );
        assert!(
            supports(&VideoCodec::Unknown("vp8".into())),
            "no vp8 decoder"
        );
        assert!(
            supports(&VideoCodec::Unknown("vc1".into())),
            "no vc1 decoder"
        );
        assert!(!supports(&VideoCodec::Unknown("mpeg1".into())));
        let name = |f: c_int| unsafe { CStr::from_ptr((api.pix_fmt_name)(f)) }.to_owned();
        // Enum values from libavutil/pixfmt.h that are stable across 6..9.
        assert_eq!(name(0).as_c_str(), c"yuv420p");
        assert_eq!(name(12).as_c_str(), c"yuvj420p");
        assert_eq!(name(23).as_c_str(), c"nv12");
        assert_eq!(name(62).as_c_str(), c"yuv420p10le");
        assert_eq!(name(123).as_c_str(), c"yuv420p12le");
        // P010's value moved between majors (158 in FFmpeg 7+, after
        // videotoolbox_vld in 6.x): production code matches formats by name,
        // so only check that the name lookup finds it.
        assert!((0..400).any(|f| {
            let p = unsafe { (api.pix_fmt_name)(f) };
            !p.is_null() && unsafe { CStr::from_ptr(p) } == c"p010le"
        }));
        assert_eq!(api.error_text(AVERROR_EOF), "End of file");
    }
}
