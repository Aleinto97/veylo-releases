//! H.264 software decoding through Cisco's OpenH264 (`libopenh264.so.8`,
//! falling back to older sonames), loaded at run time. The C interface is
//! the `ISVCDecoderVtbl` vtable of `wels/codec_api.h`; `SBufferInfo` and
//! `SDecodingParam` follow `codec_def.h` / `codec_app_def.h`.
//!
//! OpenH264 takes Annex B: length-prefixed packets are rewritten with
//! start codes and the `avcC` SPS / PPS go in front of the first one. The
//! PTS (microseconds) goes in as `uiInBsTimeStamp` and comes back as
//! `uiOutYuvTimeStamp` after the decoder's B-frame reordering. OpenH264
//! decodes 8-bit 4:2:0 (Constrained Baseline / Main / High) only.
//!
//! Calling convention: `codec_api.h` declares the vtable methods and
//! `WelsCreateDecoder` `__cdecl` (`EXTAPI`) on Windows, so they stay
//! `extern "C"` everywhere (`"system"` would be `__stdcall` on 32-bit x86).

use std::ffi::{c_int, c_long, c_uchar, c_uint, c_void};
use std::sync::OnceLock;

use libloading::Library;

use super::{
    below_seek_floor, decode_error, library_error, load_library, make_frame, pack, packet_nals,
    planar_from_raw, pts_to_us, resolve_color, symbol, us_to_pts, Chroma,
};
use crate::bitstream::h264::{ParsedNal, Sps};
use crate::bitstream::{self, AuScan, AvccConfig, ColorSignal, NalCodec, PreRollGate};
use crate::{Packet, PlayerError, Result, VideoDecoder, VideoFrame, VideoTrackInfo};

/// `DECODING_STATE` bits that leave the decoder unusable.
const DS_FATAL: c_int = 0x1000 | 0x2000 | 0x4000;
const DECODER_OPTION_TRACE_LEVEL: c_int = 9;
const DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER: c_int = 18;
const WELS_LOG_QUIET: c_int = 0;
/// `ERROR_CON_SLICE_MV_COPY_CROSS_IDR_FREEZE_RES_CHANGE`, OpenH264's default.
const ERROR_CON_DEFAULT: c_int = 7;
const VIDEO_BITSTREAM_AVC: c_int = 0;
const NAL_SPS: u8 = 7;

#[repr(C)]
struct SVideoProperty {
    size: c_uint,
    e_video_bs_type: c_int,
}

#[repr(C)]
struct SDecodingParam {
    p_file_name_restructed: *mut i8,
    ui_cpu_load: c_uint,
    ui_target_dq_layer: c_uchar,
    e_ec_active_idc: c_int,
    b_parse_only: bool,
    s_video_property: SVideoProperty,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SSysMemBuffer {
    i_width: c_int,
    i_height: c_int,
    i_format: c_int,
    i_stride: [c_int; 2],
}

#[repr(C)]
struct SBufferInfo {
    i_buffer_status: c_int,
    ui_in_bs_time_stamp: u64,
    ui_out_yuv_time_stamp: u64,
    /// `union { SSysMEMBuffer sSystemBuffer; } UsrData`.
    usr_data: SSysMemBuffer,
    p_dst: [*mut c_uchar; 3],
}

type Decoder = *const ISVCDecoderVtbl;

#[repr(C)]
struct ISVCDecoderVtbl {
    initialize: unsafe extern "C" fn(*mut Decoder, *const SDecodingParam) -> c_long,
    uninitialize: unsafe extern "C" fn(*mut Decoder) -> c_long,
    decode_frame: *const c_void,
    decode_frame_no_delay: unsafe extern "C" fn(
        *mut Decoder,
        *const c_uchar,
        c_int,
        *mut *mut c_uchar,
        *mut SBufferInfo,
    ) -> c_int,
    decode_frame2: *const c_void,
    flush_frame: unsafe extern "C" fn(*mut Decoder, *mut *mut c_uchar, *mut SBufferInfo) -> c_int,
    decode_parser: *const c_void,
    decode_frame_ex: *const c_void,
    set_option: unsafe extern "C" fn(*mut Decoder, c_int, *mut c_void) -> c_long,
    get_option: unsafe extern "C" fn(*mut Decoder, c_int, *mut c_void) -> c_long,
}

struct Api {
    _lib: Library,
    create: unsafe extern "C" fn(*mut *mut Decoder) -> c_long,
    destroy: unsafe extern "C" fn(*mut Decoder),
}

/// Library file names to try, best first.
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &[
    "libopenh264.so.8",
    "libopenh264.so.7",
    "libopenh264.so.6",
    "libopenh264.so",
];
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &[
    "libopenh264.8.dylib",
    "libopenh264.7.dylib",
    "libopenh264.dylib",
];
#[cfg(windows)]
const LIBRARIES: &[&str] = &[
    "openh264-2.5.0-win64.dll",
    "openh264-2.4.1-win64.dll",
    "libopenh264-7.dll",
    "openh264.dll",
];

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let lib = load_library(LIBRARIES)?;
        // SAFETY: the types match WelsCreateDecoder / WelsDestroyDecoder.
        unsafe {
            Ok(Self {
                create: symbol(&lib, "WelsCreateDecoder")?,
                destroy: symbol(&lib, "WelsDestroyDecoder")?,
                _lib: lib,
            })
        }
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| library_error("OpenH264", e))
}

/// True when OpenH264 loads.
pub(super) fn available() -> bool {
    api().is_ok()
}

/// H.264 decoder on OpenH264.
pub struct OpenH264Decoder {
    api: &'static Api,
    dec: *mut Decoder,
    track: VideoTrackInfo,
    nal_length_size: u8,
    /// Annex B SPS + PPS of the `avcC` record, put in front of the first
    /// packet and again after every reset.
    config: Vec<u8>,
    config_pending: bool,
    /// Colour description of the latest SPS.
    signal: ColorSignal,
    seek_floor: Option<f64>,
    /// Annex B staging buffer, reused between packets.
    annexb: Vec<u8>,
    /// Which access units a seek pre-roll may leave undecoded.
    pre_roll: PreRollGate,
    /// A key frame went in since open / the last reset.
    keyframe_seen: bool,
    /// Access units dropped undecoded before the current seek floor.
    pub(super) skipped_decodes: u32,
}

// SAFETY: the decoder is only used through `&mut self`.
unsafe impl Send for OpenH264Decoder {}

impl OpenH264Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let api = api()?;
        let mut dec = Self {
            api,
            dec: std::ptr::null_mut(),
            track: track.clone(),
            nal_length_size: 0,
            config: Vec::new(),
            config_pending: false,
            signal: ColorSignal::default(),
            seek_floor: None,
            annexb: Vec::new(),
            pre_roll: PreRollGate::new(NalCodec::H264),
            keyframe_seen: false,
            skipped_decodes: 0,
        };
        if !track.extra_data.is_empty() {
            let cfg = AvccConfig::parse(&track.extra_data)?;
            dec.nal_length_size = cfg.nal_length_size;
            dec.pre_roll
                .observe_config(cfg.sps.iter().chain(&cfg.pps).map(Vec::as_slice));
            for nal in cfg.sps.iter().chain(&cfg.pps) {
                dec.inspect_nal(nal);
                dec.config.extend_from_slice(&[0, 0, 0, 1]);
                dec.config.extend_from_slice(nal);
            }
            dec.config_pending = !dec.config.is_empty();
        } else if (1..=4).contains(&track.nal_length_size) && track.nal_length_size != 3 {
            dec.nal_length_size = track.nal_length_size;
        }
        dec.open()?;
        Ok(dec)
    }

    fn vtbl(&self) -> &ISVCDecoderVtbl {
        // SAFETY: `dec` is a live decoder whose first word is its vtable.
        unsafe { &**self.dec }
    }

    fn open(&mut self) -> Result<()> {
        let mut dec = std::ptr::null_mut();
        // SAFETY: valid out-pointer.
        let r = unsafe { (self.api.create)(&mut dec) };
        if r != 0 || dec.is_null() {
            return Err(PlayerError::HwDec(format!(
                "WelsCreateDecoder failed ({r})"
            )));
        }
        self.dec = dec;
        let mut level = WELS_LOG_QUIET;
        // SAFETY: TRACE_LEVEL takes an int*.
        unsafe {
            (self.vtbl().set_option)(
                self.dec,
                DECODER_OPTION_TRACE_LEVEL,
                (&mut level as *mut c_int).cast(),
            )
        };
        let param = SDecodingParam {
            p_file_name_restructed: std::ptr::null_mut(),
            ui_cpu_load: 0,
            ui_target_dq_layer: u8::MAX,
            e_ec_active_idc: ERROR_CON_DEFAULT,
            b_parse_only: false,
            s_video_property: SVideoProperty {
                size: std::mem::size_of::<SVideoProperty>() as c_uint,
                e_video_bs_type: VIDEO_BITSTREAM_AVC,
            },
        };
        // SAFETY: valid decoder and parameters.
        let r = unsafe { (self.vtbl().initialize)(self.dec, &param) };
        if r != 0 {
            self.close();
            return Err(PlayerError::HwDec(format!(
                "OpenH264 Initialize failed ({r})"
            )));
        }
        Ok(())
    }

    fn close(&mut self) {
        if !self.dec.is_null() {
            // SAFETY: live decoder, released once.
            unsafe {
                (self.vtbl().uninitialize)(self.dec);
                (self.api.destroy)(self.dec);
            }
            self.dec = std::ptr::null_mut();
        }
    }

    fn inspect_nal(&mut self, nal: &[u8]) {
        if nal.first().is_some_and(|b| b & 0x1f == NAL_SPS) {
            if let Ok(parsed) = ParsedNal::new(nal) {
                if let Ok(sps) = Sps::parse(&parsed.rbsp) {
                    self.signal = sps.color_signal();
                }
            }
        }
    }

    /// Whether a seek pre-roll may drop this access unit undecoded.
    fn pre_roll_skips(&self, scan: &AuScan, pts_secs: f64) -> bool {
        self.keyframe_seen
            && !self.config_pending
            && bitstream::seek_skips_decode(self.seek_floor, pts_secs)
            && self.pre_roll.disposable(scan)
    }

    fn check_state(&self, state: c_int, what: &str) -> Result<()> {
        if state & DS_FATAL != 0 {
            return Err(decode_error(format!(
                "OpenH264 {what} failed (state {state:#x})"
            )));
        }
        if state != 0 {
            log::debug!("OpenH264 {what}: state {state:#x}");
        }
        Ok(())
    }

    fn take_output(
        &self,
        dst: &[*mut c_uchar; 3],
        info: &SBufferInfo,
    ) -> Result<Option<VideoFrame>> {
        if info.i_buffer_status != 1 {
            return Ok(None);
        }
        let pts = us_to_pts(info.ui_out_yuv_time_stamp as i64);
        if below_seek_floor(self.seek_floor, pts) {
            return Ok(None);
        }
        let buf = info.usr_data;
        let (width, height) = (buf.i_width.max(0) as usize, buf.i_height.max(0) as usize);
        // OpenH264 hands back pointers in `ppDst` and mirrors them in pDst.
        let planes = if dst[0].is_null() { info.p_dst } else { *dst };
        // SAFETY: I420 planes of the decoder's current picture, valid until
        // the next decoder call.
        let planar = unsafe {
            planar_from_raw(
                width,
                height,
                8,
                Chroma::I420,
                planes.map(|p| p.cast_const()),
                [
                    buf.i_stride[0] as isize,
                    buf.i_stride[1] as isize,
                    buf.i_stride[1] as isize,
                ],
            )?
        };
        let packed = pack(&planar);
        let color = resolve_color(&self.signal, &self.track, height as u32);
        Ok(Some(make_frame(
            packed,
            width as u32,
            height as u32,
            pts,
            color,
        )))
    }

    fn decode_annexb(&mut self, pts_us: i64) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        let mut dst: [*mut c_uchar; 3] = [std::ptr::null_mut(); 3];
        // SAFETY: zero is a valid SBufferInfo.
        let mut info: SBufferInfo = unsafe { std::mem::zeroed() };
        info.ui_in_bs_time_stamp = pts_us as u64;
        let buf = std::mem::take(&mut self.annexb);
        // SAFETY: valid decoder; `buf` outlives the call.
        let state = unsafe {
            (self.vtbl().decode_frame_no_delay)(
                self.dec,
                buf.as_ptr(),
                buf.len() as c_int,
                dst.as_mut_ptr(),
                &mut info,
            )
        };
        self.annexb = buf;
        self.check_state(state, "DecodeFrameNoDelay")?;
        if let Some(frame) = self.take_output(&dst, &info)? {
            out.push(frame);
        }
        Ok(out)
    }
}

impl Drop for OpenH264Decoder {
    fn drop(&mut self) {
        self.close();
    }
}

impl VideoDecoder for OpenH264Decoder {
    fn name(&self) -> &str {
        "sw-h264 (openh264)"
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        let data = &packet.data[..];
        let mut buf = std::mem::take(&mut self.annexb);
        buf.clear();
        let mut scan = AuScan::default();
        if self.nal_length_size == 4 && bitstream::walk_avcc4(data, |_| {}) {
            // Single copy: the packet goes in whole and its 4-byte lengths
            // become start codes in place (the bytes the NAL-by-NAL path
            // builds).
            bitstream::walk_avcc4(data, |nal| {
                self.inspect_nal(nal);
                self.pre_roll.scan(&mut scan, nal);
            });
            if self.pre_roll_skips(&scan, packet.pts_secs) {
                self.skipped_decodes += 1;
                self.annexb = buf;
                return Ok(Vec::new());
            }
            if self.config_pending {
                self.config_pending = false;
                buf.extend_from_slice(&self.config);
            }
            let at = buf.len();
            buf.extend_from_slice(data);
            let rewritten = bitstream::avcc4_to_annexb_in_place(&mut buf[at..]);
            debug_assert!(rewritten);
        } else {
            let nals = match packet_nals(data, self.nal_length_size) {
                Ok(n) => n,
                Err(e) => {
                    // A packet that cannot be framed still uses up the
                    // pending parameter sets.
                    self.config_pending = false;
                    self.annexb = buf;
                    return Err(e);
                }
            };
            for &nal in &nals {
                self.inspect_nal(nal);
                self.pre_roll.scan(&mut scan, nal);
            }
            if self.pre_roll_skips(&scan, packet.pts_secs) {
                self.skipped_decodes += 1;
                self.annexb = buf;
                return Ok(Vec::new());
            }
            if self.config_pending {
                self.config_pending = false;
                buf.extend_from_slice(&self.config);
            }
            for nal in nals {
                buf.extend_from_slice(&[0, 0, 0, 1]);
                buf.extend_from_slice(nal);
            }
        }
        self.annexb = buf;
        if self.annexb.is_empty() {
            return Ok(Vec::new());
        }
        self.keyframe_seen |= packet.is_keyframe;
        self.decode_annexb(pts_to_us(packet.pts_secs))
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        let mut remaining: c_int = 0;
        // SAFETY: the option takes an int*.
        unsafe {
            (self.vtbl().get_option)(
                self.dec,
                DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER,
                (&mut remaining as *mut c_int).cast(),
            )
        };
        // Bounded by the reorder depth; the guard stops a misbehaving count.
        for _ in 0..remaining.clamp(0, 64) {
            let mut dst: [*mut c_uchar; 3] = [std::ptr::null_mut(); 3];
            // SAFETY: zero is a valid SBufferInfo.
            let mut info: SBufferInfo = unsafe { std::mem::zeroed() };
            // SAFETY: valid decoder and out-pointers.
            let state = unsafe { (self.vtbl().flush_frame)(self.dec, dst.as_mut_ptr(), &mut info) };
            self.check_state(state, "FlushFrame")?;
            match self.take_output(&dst, &info)? {
                Some(frame) => out.push(frame),
                None if info.i_buffer_status != 1 => break,
                None => {}
            }
        }
        Ok(out)
    }

    fn reset(&mut self) -> Result<()> {
        self.close();
        self.open()?;
        self.config_pending = !self.config.is_empty();
        self.seek_floor = None;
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
                "OpenH264: {} access units before the seek floor not decoded",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod layout_tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// Sizes and offsets measured from the C headers on a 64-bit host.
    #[test]
    fn struct_layouts_match_codec_api() {
        assert_eq!(size_of::<SBufferInfo>(), 72);
        assert_eq!(offset_of!(SBufferInfo, ui_in_bs_time_stamp), 8);
        assert_eq!(offset_of!(SBufferInfo, usr_data), 24);
        assert_eq!(offset_of!(SBufferInfo, p_dst), 48);
        assert_eq!(size_of::<SDecodingParam>(), 32);
        assert_eq!(offset_of!(SDecodingParam, e_ec_active_idc), 16);
        assert_eq!(offset_of!(SDecodingParam, b_parse_only), 20);
        assert_eq!(offset_of!(SDecodingParam, s_video_property), 24);
        assert_eq!(size_of::<ISVCDecoderVtbl>(), 10 * size_of::<usize>());
    }
}
