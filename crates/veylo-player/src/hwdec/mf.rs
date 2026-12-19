//! Media Foundation video decoding (Windows).
//!
//! A synchronous `IMFTransform` decoder (H.264, HEVC Main / Main10 including
//! the Dolby Vision Profile 5 base layer, VP9, AV1) found with `MFTEnumEx`.
//! When the MFT is D3D11-aware it gets an `IMFDXGIDeviceManager` on a
//! video-capable D3D11 device, so it decodes on the GPU (DXVA); otherwise,
//! or when the GPU refuses the stream, it decodes in software. Either way
//! the pictures come back as NV12 / P010 [`VideoFrame`]s in system memory
//! (cropped to the display aperture) for the D3D11 presenter to upload.
//!
//! Every free function of `mfplat.dll` is resolved at run time from
//! System32 ([`MfApi`]): a static import would stop the whole app from
//! starting on Windows N / KN editions and Server installs without the
//! Media Foundation feature. There [`probe`] and [`create_video_decoder`]
//! report [`PlayerError::HwDec`] and the engine uses its software decoders.
//! Only COM interfaces (vtable calls) and `d3d11.dll` / `dxgi.dll` / ole32
//! imports are used directly.

use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::core::{Interface, GUID, HRESULT, PWSTR};
use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_9_3,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMF2DBuffer2, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaType, IMFSample, IMFTransform, MF2DBuffer_LockFlags_Read, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFSampleExtension_Discontinuity, MFT_FRIENDLY_NAME_Attribute,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_I420,
    MFVideoFormat_IYUV, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_VP90,
    MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL, MF_MT_MAX_LUMINANCE_LEVEL,
    MF_MT_MAX_MASTERING_LUMINANCE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MIN_MASTERING_LUMINANCE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

use crate::bitstream::{
    self, av1::Av1Config, hevc::HvccConfig, AuScan, AvccConfig, ColorSignal, NalCodec, PreRollGate,
};
use crate::{
    ColorRange, ColorSpace, HdrMetadata, Packet, PixelFormat, PlayerError, Result,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo,
};

use super::HwProbe;

/// `MF_VERSION` (`MF_SDK_VERSION << 16 | MF_API_VERSION`).
const MF_VERSION: u32 = 0x0002_0070;
/// `MFSTARTUP_LITE`: no socket library (we only use transforms).
const MFSTARTUP_LITE: u32 = 1;
/// Media Foundation time unit: 100 ns.
const HNS_PER_SEC: f64 = 10_000_000.0;
/// Back-to-back stream changes / type renegotiations tolerated in one pull.
const MAX_RENEGOTIATIONS: u32 = 4;
/// Most output pictures pulled in one call (a drain holds at most a DPB).
const MAX_OUTPUTS_PER_PULL: usize = 64;

fn hwdec_err(what: &str, e: windows::core::Error) -> PlayerError {
    PlayerError::HwDec(format!("Media Foundation: {what} failed: {e}"))
}

// ---------------------------------------------------------------------------
// Run-time loaded mfplat.dll
// ---------------------------------------------------------------------------

type MfStartupFn = unsafe extern "system" fn(u32, u32) -> HRESULT;
type MfCreateObjectFn = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type MfCreateMemoryBufferFn = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type MftEnumExFn = unsafe extern "system" fn(
    GUID,
    u32,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut *mut *mut c_void,
    *mut u32,
) -> HRESULT;
type MfCreateDxgiDeviceManagerFn = unsafe extern "system" fn(*mut u32, *mut *mut c_void) -> HRESULT;

/// The `mfplat.dll` entry points this backend uses, resolved once.
struct MfApi {
    /// Keeps the module mapped for the process lifetime.
    _lib: Library,
    create_media_type: MfCreateObjectFn,
    create_sample: MfCreateObjectFn,
    create_memory_buffer: MfCreateMemoryBufferFn,
    enum_ex: MftEnumExFn,
    /// Windows 8+; without it decoding stays in software.
    create_dxgi_device_manager: Option<MfCreateDxgiDeviceManagerFn>,
}

static MF_API: OnceLock<std::result::Result<MfApi, String>> = OnceLock::new();

impl MfApi {
    /// The loaded API, or why Media Foundation is unavailable.
    fn get() -> Result<&'static MfApi> {
        MF_API
            .get_or_init(Self::load)
            .as_ref()
            .map_err(|e| PlayerError::HwDec(format!("Media Foundation unavailable: {e}")))
    }

    fn load() -> std::result::Result<MfApi, String> {
        ensure_com();
        // SAFETY: loading a system DLL from System32 only; its DllMain is
        // Microsoft's own.
        let lib = unsafe { Library::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .map_err(|e| format!("mfplat.dll: {e}"))?;
        // SAFETY: the symbol types match the documented mfplat.h prototypes.
        unsafe {
            fn sym<T: Copy>(lib: &Library, name: &[u8]) -> std::result::Result<T, String> {
                // SAFETY: forwarded from the caller (matching prototype).
                unsafe { lib.get::<T>(name) }.map(|s| *s).map_err(|e| {
                    format!(
                        "{}: {e}",
                        String::from_utf8_lossy(name.strip_suffix(b"\0").unwrap_or(name))
                    )
                })
            }
            let startup: MfStartupFn = sym(&lib, b"MFStartup\0")?;
            let api = MfApi {
                create_media_type: sym(&lib, b"MFCreateMediaType\0")?,
                create_sample: sym(&lib, b"MFCreateSample\0")?,
                create_memory_buffer: sym(&lib, b"MFCreateMemoryBuffer\0")?,
                enum_ex: sym(&lib, b"MFTEnumEx\0")?,
                create_dxgi_device_manager: sym(&lib, b"MFCreateDXGIDeviceManager\0").ok(),
                _lib: lib,
            };
            // Never shut down: decoders may live on any thread until exit.
            startup(MF_VERSION, MFSTARTUP_LITE)
                .ok()
                .map_err(|e| format!("MFStartup: {e}"))?;
            Ok(api)
        }
    }

    fn media_type(&self) -> Result<IMFMediaType> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: out pointer receives an owned reference on success.
        unsafe {
            (self.create_media_type)(&mut raw)
                .ok()
                .map_err(|e| hwdec_err("MFCreateMediaType", e))?;
            Ok(IMFMediaType::from_raw(raw))
        }
    }

    fn sample(&self) -> Result<IMFSample> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as above.
        unsafe {
            (self.create_sample)(&mut raw)
                .ok()
                .map_err(|e| hwdec_err("MFCreateSample", e))?;
            Ok(IMFSample::from_raw(raw))
        }
    }

    fn memory_buffer(&self, len: u32) -> Result<IMFMediaBuffer> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: as above.
        unsafe {
            (self.create_memory_buffer)(len.max(1), &mut raw)
                .ok()
                .map_err(|e| hwdec_err("MFCreateMemoryBuffer", e))?;
            Ok(IMFMediaBuffer::from_raw(raw))
        }
    }

    /// Synchronous (and hardware) video decoders taking `subtype`, best
    /// first.
    fn decoders(&self, subtype: &GUID) -> Result<Vec<IMFActivate>> {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: *subtype,
        };
        let flags = (MFT_ENUM_FLAG_SYNCMFT.0
            | MFT_ENUM_FLAG_HARDWARE.0
            | MFT_ENUM_FLAG_SORTANDFILTER.0) as u32;
        let mut array: *mut *mut c_void = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: MFTEnumEx fills a CoTaskMem array of `count` owned
        // IMFActivate pointers, freed below after taking ownership.
        unsafe {
            (self.enum_ex)(
                MFT_CATEGORY_VIDEO_DECODER,
                flags,
                &input,
                std::ptr::null(),
                &mut array,
                &mut count,
            )
            .ok()
            .map_err(|e| hwdec_err("MFTEnumEx", e))?;
            let mut out = Vec::with_capacity(count as usize);
            if !array.is_null() {
                for i in 0..count as usize {
                    let raw = *array.add(i);
                    if !raw.is_null() {
                        out.push(IMFActivate::from_raw(raw));
                    }
                }
                CoTaskMemFree(Some(array as *const c_void));
            }
            Ok(out)
        }
    }
}

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Joins this thread to the multithreaded apartment once (an STA thread,
/// `RPC_E_CHANGED_MODE`, is fine too: the MFTs are free-threaded).
fn ensure_com() {
    COM_READY.with(|ready| {
        if ready.get() {
            return;
        }
        // SAFETY: plain COM initialisation of the calling thread; never
        // uninitialised (the thread keeps using COM objects until it ends).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() || hr == RPC_E_CHANGED_MODE {
            ready.set(true);
        }
    });
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

const CODECS: [(&str, GUID); 4] = [
    ("h264", MFVideoFormat_H264),
    ("hevc", MFVideoFormat_HEVC),
    ("vp9", MFVideoFormat_VP90),
    ("av1", MFVideoFormat_AV1),
];

/// What Media Foundation on this machine offers: the codecs with a
/// synchronous or hardware decoder MFT, the MFTs' names as profiles, and
/// the default adapter the DXVA path would decode on.
pub fn probe() -> Result<HwProbe> {
    let api = MfApi::get()?;
    ensure_com();
    let mut codecs = Vec::new();
    let mut profiles: Vec<String> = Vec::new();
    for (codec, subtype) in CODECS {
        let decoders = api.decoders(&subtype).unwrap_or_default();
        if decoders.is_empty() {
            continue;
        }
        codecs.push(codec);
        for activate in &decoders {
            if let Some(name) = friendly_name(activate) {
                let entry = format!("{codec}: {name}");
                if !profiles.contains(&entry) {
                    profiles.push(entry);
                }
            }
        }
    }
    if codecs.is_empty() {
        return Err(PlayerError::HwDec(
            "Media Foundation has no video decoder for H.264, HEVC, VP9 or AV1".into(),
        ));
    }
    Ok(HwProbe {
        backend: "mediafoundation",
        device: default_adapter_name().unwrap_or_else(|| "default adapter".into()),
        vendor: "Microsoft Media Foundation".into(),
        profiles,
        codecs,
        zero_copy: false,
    })
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut value = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: GetAllocatedString returns a CoTaskMem string we free.
    unsafe {
        activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut value, &mut len)
            .ok()?;
        if value.is_null() {
            return None;
        }
        let name = value.to_string().ok();
        CoTaskMemFree(Some(value.0 as *const c_void));
        name
    }
}

fn default_adapter_name() -> Option<String> {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapters1(0).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        Some(String::from_utf16_lossy(&desc.Description[..end]))
    }
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// A Media Foundation decoder for `track`: the first synchronous decoder
/// MFT that accepts the stream, on the GPU when it is D3D11-aware.
pub fn create_video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    super::check_dolby_vision(track)?;
    let subtype = match track.codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
        VideoCodec::Vp9 => MFVideoFormat_VP90,
        VideoCodec::Av1 => MFVideoFormat_AV1,
        ref other => {
            return Err(PlayerError::UnsupportedCodec(format!(
                "no Media Foundation decoder for {other:?}"
            )))
        }
    };
    let api = MfApi::get()?;
    ensure_com();
    let decoders = api.decoders(&subtype)?;
    if decoders.is_empty() {
        return Err(PlayerError::HwDec(format!(
            "Media Foundation has no {:?} decoder",
            track.codec
        )));
    }
    let mut last_err = None;
    for activate in decoders {
        match MfVideoDecoder::new(api, &activate, track, subtype) {
            Ok(decoder) => return Ok(Box::new(decoder)),
            Err(e) => {
                // SAFETY: releases what ActivateObject created, if anything.
                let _ = unsafe { activate.ShutdownObject() };
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| PlayerError::HwDec("no usable decoder MFT".into())))
}

/// Sample layout of the negotiated output type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutLayout {
    Nv12,
    P010,
    /// Planar 4:2:0 (I420 / IYUV), interleaved into NV12 on copy.
    I420,
}

impl OutLayout {
    fn of(subtype: &GUID) -> Option<Self> {
        match *subtype {
            s if s == MFVideoFormat_NV12 => Some(Self::Nv12),
            s if s == MFVideoFormat_P010 => Some(Self::P010),
            s if s == MFVideoFormat_I420 || s == MFVideoFormat_IYUV => Some(Self::I420),
            _ => None,
        }
    }

    fn bytes_per_sample(self) -> usize {
        match self {
            Self::P010 => 2,
            Self::Nv12 | Self::I420 => 1,
        }
    }
}

/// The negotiated output picture.
#[derive(Debug, Clone, Copy)]
struct OutputFormat {
    layout: OutLayout,
    /// Coded (allocated) size from `MF_MT_FRAME_SIZE`.
    coded_w: u32,
    coded_h: u32,
    /// `MF_MT_DEFAULT_STRIDE`, bytes per luma row of a contiguous buffer.
    stride: Option<u32>,
    /// Visible picture: x, y, width, height.
    aperture: (u32, u32, u32, u32),
    /// What the output type says about colour (from the bitstream).
    signal: ColorSignal,
    /// The MFT allocates output samples itself.
    provides_samples: bool,
    /// Output buffer size to allocate otherwise.
    sample_size: u32,
}

pub struct MfVideoDecoder {
    name: String,
    api: &'static MfApi,
    transform: IMFTransform,
    /// Keeps the DXVA device alive while the MFT uses it.
    _dxva: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
    hardware: bool,
    codec: VideoCodec,
    track_w: u32,
    track_h: u32,
    track_signal: ColorSignal,
    dolby_vision_p5: bool,
    want_10bit: bool,
    nal_length_size: u8,
    /// Annex B parameter sets sent before the first packet and after every
    /// reset (H.264 SPS/PPS, HEVC VPS/SPS/PPS).
    headers: Vec<u8>,
    send_headers: bool,
    discontinuity: bool,
    /// Output buffer handed to a software MFT (it does not allocate its
    /// own), reused for every picture of one output size: a fresh 4K
    /// buffer per frame was 12-25 MB of allocation and page faults.
    out_buffer: Option<(u32, IMFMediaBuffer)>,
    out: Option<OutputFormat>,
    seek_floor: Option<f64>,
    frame_duration: f64,
    last_pts: f64,
    /// Which access units a seek pre-roll may leave unsent (H.264 / HEVC).
    pre_roll: Option<PreRollGate>,
    /// A key frame went in since open / the last reset.
    keyframe_seen: bool,
    /// Access units not sent before the current seek floor.
    skipped_decodes: u32,
}

/// One packet's payload as the MFT wants it, before the copy into the MF
/// buffer.
enum Body<'a> {
    /// Sent as they are (Annex B, VP9, AV1, or a rewritten copy).
    Bytes(Cow<'a, [u8]>),
    /// 4-byte length-prefixed NAL units that [`bitstream::walk_avcc4`]
    /// accepted: copied once into the locked buffer, lengths overwritten
    /// by start codes there.
    Len4(&'a [u8]),
}

impl Body<'_> {
    fn len(&self) -> usize {
        match self {
            Body::Bytes(b) => b.len(),
            Body::Len4(b) => b.len(),
        }
    }
}

// SAFETY: the MFT, its D3D11 device and manager are free-threaded COM
// objects in the MTA; the decoder is used by one thread at a time (moved
// between threads at most), and every entry point joins the MTA first.
unsafe impl Send for MfVideoDecoder {}

impl MfVideoDecoder {
    fn new(
        api: &'static MfApi,
        activate: &IMFActivate,
        track: &VideoTrackInfo,
        subtype: GUID,
    ) -> Result<Self> {
        // SAFETY: COM calls on live interfaces; every out value is owned.
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| hwdec_err("IMFActivate::ActivateObject", e))?;
            let attributes = transform.GetAttributes().ok();
            if let Some(attrs) = &attributes {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    return Err(PlayerError::HwDec(
                        "asynchronous decoder MFTs are not supported".into(),
                    ));
                }
            }
            let name = friendly_name(activate).unwrap_or_else(|| "Media Foundation".into());

            let mut dxva = None;
            let d3d_aware = attributes
                .as_ref()
                .is_some_and(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0);
            let dxva_allowed = std::env::var("VEYLO_MF_DXVA").map_or(true, |v| v != "0");
            if d3d_aware && dxva_allowed {
                if let Some(pair) = api.dxva_manager() {
                    if transform
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, pair.1.as_raw() as usize)
                        .is_ok()
                    {
                        dxva = Some(pair);
                    } else {
                        let _ = transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                    }
                }
            }

            let want_10bit = wants_10bit(track);
            let mut decoder = MfVideoDecoder {
                name: String::new(),
                api,
                transform,
                hardware: dxva.is_some(),
                _dxva: dxva,
                codec: track.codec.clone(),
                track_w: track.width,
                track_h: track.height,
                track_signal: ColorSignal::from_track(track),
                dolby_vision_p5: track.dolby_vision_profile == Some(5),
                want_10bit,
                nal_length_size: match track.nal_length_size {
                    1 | 2 | 4 => track.nal_length_size,
                    _ => 4,
                },
                headers: Vec::new(),
                send_headers: true,
                out_buffer: None,
                discontinuity: true,
                out: None,
                seek_floor: None,
                frame_duration: if track.fps.is_finite() && track.fps > 1.0 {
                    1.0 / track.fps
                } else {
                    1.0 / 24.0
                },
                last_pts: 0.0,
                pre_roll: match track.codec {
                    VideoCodec::H264 => Some(PreRollGate::new(NalCodec::H264)),
                    VideoCodec::Hevc => Some(PreRollGate::new(NalCodec::Hevc)),
                    _ => None,
                },
                keyframe_seen: false,
                skipped_decodes: 0,
            };
            decoder.parse_config(track);

            if let Err(e) = decoder.set_input_type(track, subtype) {
                if decoder.hardware {
                    // The GPU refuses this stream (profile, size): software.
                    let _ = decoder
                        .transform
                        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                    decoder._dxva = None;
                    decoder.hardware = false;
                    decoder.set_input_type(track, subtype)?;
                } else {
                    return Err(e);
                }
            }
            // Many decoders offer output types only after the first
            // sequence header: a stream change negotiates them then.
            let _ = decoder.negotiate_output();
            let _ = decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            decoder.name = format!(
                "mediafoundation-{} ({}{})",
                codec_name(&decoder.codec),
                name,
                if decoder.hardware { ", DXVA" } else { "" }
            );
            Ok(decoder)
        }
    }

    /// Parameter sets from the configuration record, as Annex B.
    fn parse_config(&mut self, track: &VideoTrackInfo) {
        let extra = &track.extra_data;
        if extra.is_empty() || bitstream::looks_like_annexb(extra) {
            // Annex B extradata (TS, some MKV): already in-band or usable as is.
            if bitstream::looks_like_annexb(extra) {
                self.headers = extra.clone();
                if let Some(gate) = self.pre_roll.as_mut() {
                    gate.observe_config(bitstream::split_annexb_nals(extra));
                }
            }
            return;
        }
        let sets: Vec<Vec<u8>> = match track.codec {
            VideoCodec::H264 => match AvccConfig::parse(extra) {
                Ok(cfg) => {
                    self.nal_length_size = cfg.nal_length_size;
                    cfg.sps.into_iter().chain(cfg.pps).collect()
                }
                Err(_) => Vec::new(),
            },
            VideoCodec::Hevc => match HvccConfig::parse(extra) {
                Ok(cfg) => {
                    self.nal_length_size = cfg.nal_length_size;
                    cfg.parameter_sets()
                }
                Err(_) => Vec::new(),
            },
            _ => Vec::new(),
        };
        let refs: Vec<&[u8]> = sets.iter().map(Vec::as_slice).collect();
        if let Some(gate) = self.pre_roll.as_mut() {
            gate.observe_config(refs.iter().copied());
        }
        self.headers = bitstream::avcc_to_annexb_from(&refs);
    }

    fn set_input_type(&self, track: &VideoTrackInfo, subtype: GUID) -> Result<()> {
        let sequence_header = match track.codec {
            VideoCodec::Av1 => Av1Config::parse(&track.extra_data)
                .map(|c| c.config_obus)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let attempt = |with_header: bool| -> Result<()> {
            let mt = self.api.media_type()?;
            // SAFETY: attribute setters on a fresh media type.
            unsafe {
                let set =
                    |r: windows::core::Result<()>| r.map_err(|e| hwdec_err("IMFMediaType::Set", e));
                set(mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video))?;
                set(mt.SetGUID(&MF_MT_SUBTYPE, &subtype))?;
                if track.width > 0 && track.height > 0 {
                    set(mt.SetUINT64(
                        &MF_MT_FRAME_SIZE,
                        (u64::from(track.width) << 32) | u64::from(track.height),
                    ))?;
                }
                if track.fps.is_finite() && track.fps > 0.0 {
                    let num = (track.fps * 1000.0).round().clamp(1.0, u32::MAX as f64) as u64;
                    set(mt.SetUINT64(&MF_MT_FRAME_RATE, (num << 32) | 1000))?;
                }
                set(mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32))?;
                if with_header && !sequence_header.is_empty() {
                    set(mt.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &sequence_header))?;
                }
                self.transform
                    .SetInputType(0, &mt, 0)
                    .map_err(|e| hwdec_err("IMFTransform::SetInputType", e))
            }
        };
        match attempt(true) {
            Err(_) if !sequence_header.is_empty() => attempt(false),
            other => other,
        }
    }

    /// Picks the output type: P010 for 10-bit / HDR streams, else NV12,
    /// then whatever 4:2:0 layout the MFT offers.
    fn negotiate_output(&mut self) -> Result<()> {
        // SAFETY: COM calls on the live transform.
        unsafe {
            let mut offered: Vec<(OutLayout, IMFMediaType)> = Vec::new();
            for index in 0..64 {
                let Ok(mt) = self.transform.GetOutputAvailableType(0, index) else {
                    break;
                };
                if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                    if let Some(layout) = OutLayout::of(&sub) {
                        offered.push((layout, mt));
                    }
                }
            }
            if offered.is_empty() {
                return Err(PlayerError::HwDec(
                    "the decoder offers no NV12 / P010 / I420 output".into(),
                ));
            }
            let order: &[OutLayout] = if self.want_10bit {
                &[OutLayout::P010, OutLayout::Nv12, OutLayout::I420]
            } else {
                &[OutLayout::Nv12, OutLayout::I420, OutLayout::P010]
            };
            let mut chosen = None;
            for want in order {
                if let Some((layout, mt)) = offered.iter().find(|(l, _)| l == want) {
                    if self.transform.SetOutputType(0, mt, 0).is_ok() {
                        chosen = Some(*layout);
                        break;
                    }
                }
            }
            let layout = chosen.ok_or_else(|| {
                PlayerError::HwDec("the decoder refused every output type".into())
            })?;
            let mt = self
                .transform
                .GetOutputCurrentType(0)
                .map_err(|e| hwdec_err("IMFTransform::GetOutputCurrentType", e))?;
            let info = self
                .transform
                .GetOutputStreamInfo(0)
                .map_err(|e| hwdec_err("IMFTransform::GetOutputStreamInfo", e))?;
            let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            let (coded_w, coded_h) = ((size >> 32) as u32, size as u32);
            if coded_w == 0 || coded_h == 0 {
                return Err(PlayerError::HwDec(
                    "output type without a frame size".into(),
                ));
            }
            let stride = mt
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .ok()
                .map(|s| (s as i32).unsigned_abs())
                .filter(|&s| s > 0);
            let aperture = self.aperture(&mt, coded_w, coded_h);
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;
            let fallback_size = coded_w
                .saturating_mul(coded_h)
                .saturating_mul(3)
                .saturating_mul(layout.bytes_per_sample() as u32)
                / 2;
            self.out = Some(OutputFormat {
                layout,
                coded_w,
                coded_h,
                stride,
                aperture,
                signal: output_signal(&mt),
                provides_samples: provides,
                sample_size: if info.cbSize > 0 {
                    info.cbSize
                } else {
                    fallback_size
                },
            });
            Ok(())
        }
    }

    /// Visible rectangle: the minimum display aperture, else the track
    /// size when it is the coded size minus alignment padding.
    fn aperture(&self, mt: &IMFMediaType, coded_w: u32, coded_h: u32) -> (u32, u32, u32, u32) {
        let mut blob = [0u8; 16];
        let mut len = 0u32;
        // SAFETY: GetBlob writes at most 16 bytes (an MFVideoArea).
        let got = unsafe { mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, Some(&mut len)) };
        if got.is_ok() && len as usize >= blob.len() {
            let x = i16::from_le_bytes([blob[2], blob[3]]).max(0) as u32;
            let y = i16::from_le_bytes([blob[6], blob[7]]).max(0) as u32;
            let w = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]).max(0) as u32;
            let h = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]).max(0) as u32;
            if w > 0 && h > 0 && x + w <= coded_w && y + h <= coded_h {
                return (x, y, w, h);
            }
        }
        let padded = |track: u32, coded: u32| track > 0 && track <= coded && coded - track < 64;
        if padded(self.track_w, coded_w) && padded(self.track_h, coded_h) {
            (0, 0, self.track_w, self.track_h)
        } else {
            (0, 0, coded_w, coded_h)
        }
    }

    /// One packet as the MFT wants it: whether the parameter sets go
    /// first, and the body, borrowed when it already is (VP9, AV1, Annex
    /// B) or 4-byte length-prefixed (rewritten in the MF buffer), so only
    /// the copy into the MF buffer remains. `None` when a seek pre-roll
    /// drops the access unit.
    fn input_bytes<'a>(&mut self, packet: &'a Packet) -> Result<Option<(bool, Body<'a>)>> {
        match self.codec {
            VideoCodec::H264 | VideoCodec::Hevc => {
                let mut scan = AuScan::default();
                let body = if bitstream::looks_like_annexb(&packet.data) {
                    if let Some(gate) = self.pre_roll.as_mut() {
                        bitstream::for_each_annexb_nal(&packet.data, |n| gate.scan(&mut scan, n));
                    }
                    Body::Bytes(Cow::Borrowed(packet.data.as_slice()))
                } else if self.nal_length_size == 4 && bitstream::walk_avcc4(&packet.data, |_| {}) {
                    if let Some(gate) = self.pre_roll.as_mut() {
                        bitstream::walk_avcc4(&packet.data, |n| gate.scan(&mut scan, n));
                    }
                    Body::Len4(&packet.data)
                } else {
                    let annexb = bitstream::avcc_to_annexb(&packet.data, self.nal_length_size)?;
                    if let Some(gate) = self.pre_roll.as_mut() {
                        bitstream::for_each_annexb_nal(&annexb, |n| gate.scan(&mut scan, n));
                    }
                    Body::Bytes(Cow::Owned(annexb))
                };
                let headers = self.send_headers && !self.headers.is_empty();
                self.send_headers = false;
                if !headers
                    && self.keyframe_seen
                    && bitstream::seek_skips_decode(self.seek_floor, packet.pts_secs)
                    && self.pre_roll.as_ref().is_some_and(|g| g.disposable(&scan))
                {
                    self.skipped_decodes += 1;
                    return Ok(None);
                }
                Ok(Some((headers, body)))
            }
            _ => Ok(Some((
                false,
                Body::Bytes(Cow::Borrowed(packet.data.as_slice())),
            ))),
        }
    }

    /// The reusable output buffer for a software MFT, `size` bytes. A
    /// fresh sample wraps it every time, so no sample time or flag of an
    /// earlier picture can leak into the next.
    fn output_sample(&mut self, size: u32) -> Result<IMFSample> {
        let buffer = match &self.out_buffer {
            Some((len, buffer)) if *len == size => buffer.clone(),
            _ => {
                let buffer = self.api.memory_buffer(size)?;
                self.out_buffer = Some((size, buffer.clone()));
                buffer
            }
        };
        // SAFETY: COM calls on a buffer only this decoder references
        // between pictures, and a fresh sample.
        unsafe {
            buffer
                .SetCurrentLength(0)
                .map_err(|e| hwdec_err("IMFMediaBuffer::SetCurrentLength", e))?;
            let sample = self.api.sample()?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| hwdec_err("IMFSample::AddBuffer", e))?;
            Ok(sample)
        }
    }

    /// One input sample: `prefix` then `body`, copied straight into the
    /// locked MF buffer.
    fn make_sample(&self, prefix: &[u8], body: &Body<'_>, packet: &Packet) -> Result<IMFSample> {
        let total = prefix.len() + body.len();
        let len =
            u32::try_from(total).map_err(|_| PlayerError::HwDec("packet too large".into()))?;
        let buffer = self.api.memory_buffer(len)?;
        // SAFETY: the locked buffer holds at least `len` bytes, ours until
        // Unlock.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| hwdec_err("IMFMediaBuffer::Lock", e))?;
            let dst = std::slice::from_raw_parts_mut(ptr, total);
            dst[..prefix.len()].copy_from_slice(prefix);
            match body {
                Body::Bytes(b) => dst[prefix.len()..].copy_from_slice(b),
                Body::Len4(b) => {
                    dst[prefix.len()..].copy_from_slice(b);
                    let rewritten = bitstream::avcc4_to_annexb_in_place(&mut dst[prefix.len()..]);
                    debug_assert!(rewritten, "walk_avcc4 accepted the packet");
                }
            }
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(len)
                .map_err(|e| hwdec_err("IMFMediaBuffer::SetCurrentLength", e))?;
            let sample = self.api.sample()?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| hwdec_err("IMFSample::AddBuffer", e))?;
            if packet.pts_secs.is_finite() {
                let _ = sample.SetSampleTime((packet.pts_secs * HNS_PER_SEC).round() as i64);
            }
            if packet.duration_secs.is_finite() && packet.duration_secs > 0.0 {
                let _ =
                    sample.SetSampleDuration((packet.duration_secs * HNS_PER_SEC).round() as i64);
            }
            if packet.is_keyframe {
                let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            }
            if self.discontinuity {
                let _ = sample.SetUINT32(&MFSampleExtension_Discontinuity, 1);
            }
            Ok(sample)
        }
    }

    /// Pulls every picture the MFT has ready.
    fn pull(&mut self, frames: &mut Vec<VideoFrame>) -> Result<()> {
        let mut renegotiations = 0;
        let start = frames.len();
        while frames.len() - start < MAX_OUTPUTS_PER_PULL {
            let provided = match self.out {
                Some(out) if !out.provides_samples => Some(self.output_sample(out.sample_size)?),
                _ => None,
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(provided),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: one output buffer for stream 0; the sample and event
            // collection references are taken back (and released) below.
            let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            drop(unsafe { ManuallyDrop::take(&mut buffers[0].pEvents) });
            match result {
                Ok(()) => {
                    renegotiations = 0;
                    if let Some(sample) = sample {
                        if let Some(frame) = self.frame_from(&sample)? {
                            frames.push(frame);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    renegotiations += 1;
                    if renegotiations > MAX_RENEGOTIATIONS {
                        return Err(hwdec_err("output renegotiation", e));
                    }
                    self.negotiate_output()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_TYPE_NOT_SET => {
                    renegotiations += 1;
                    // No output type on offer yet: it comes with the first
                    // sequence header, so feed more input first.
                    if renegotiations > MAX_RENEGOTIATIONS || self.negotiate_output().is_err() {
                        return Ok(());
                    }
                }
                Err(e) => return Err(hwdec_err("IMFTransform::ProcessOutput", e)),
            }
        }
        Ok(())
    }

    /// Copies one output sample into a cropped NV12 / P010 frame; `None`
    /// for a picture before the seek floor.
    fn frame_from(&mut self, sample: &IMFSample) -> Result<Option<VideoFrame>> {
        let out = self
            .out
            .ok_or_else(|| PlayerError::HwDec("output picture before an output type".into()))?;
        // SAFETY: COM calls on the output sample.
        let pts = unsafe { sample.GetSampleTime() }
            .map(|t| t as f64 / HNS_PER_SEC)
            .unwrap_or(self.last_pts + self.frame_duration);
        self.last_pts = pts;
        if let Some(floor) = self.seek_floor {
            if pts < floor - 0.001 {
                return Ok(None);
            }
        }
        let buffer = unsafe {
            match sample.GetBufferCount() {
                Ok(1) => sample.GetBufferByIndex(0),
                _ => sample.ConvertToContiguousBuffer(),
            }
        }
        .map_err(|e| hwdec_err("IMFSample buffer", e))?;
        let locked = LockedPicture::lock(&buffer, &out)?;
        let color = self.picture_color(&out);
        let (ax, ay, w, h) = out.aperture;
        let bpp = out.layout.bytes_per_sample();
        let format = if out.layout == OutLayout::P010 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        };
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        let (w, h) = (w as usize, h as usize);
        let (ax, ay) = (ax as usize, ay as usize);
        let pitch = locked.pitch;
        let rows = locked.luma_rows;
        let src = locked.bytes();
        let row = |offset: usize, len: usize| -> Result<&[u8]> {
            src.get(offset..offset + len)
                .ok_or_else(|| PlayerError::HwDec("decoded picture smaller than its type".into()))
        };
        // Planes come from the frame pool (the `VideoFrame` hands them
        // back on drop); unpadded rows are one bulk copy.
        let y_stride = w * bpp;
        let mut y_plane = crate::pool::take_plane_empty(y_stride * h);
        if pitch == y_stride && ax == 0 {
            y_plane.extend_from_slice(row(ay * pitch, y_stride * h)?);
        } else {
            for r in 0..h {
                y_plane.extend_from_slice(row((ay + r) * pitch + ax * bpp, y_stride)?);
            }
        }
        let uv_stride = cw * 2 * bpp;
        let uv_plane = match out.layout {
            OutLayout::Nv12 | OutLayout::P010 => {
                let base = rows * pitch;
                let mut uv_plane = crate::pool::take_plane_empty(uv_stride * ch);
                if pitch == uv_stride && ax == 0 {
                    uv_plane.extend_from_slice(row(base + (ay / 2) * pitch, uv_stride * ch)?);
                } else {
                    for r in 0..ch {
                        uv_plane.extend_from_slice(row(
                            base + (ay / 2 + r) * pitch + (ax / 2) * 2 * bpp,
                            uv_stride,
                        )?);
                    }
                }
                uv_plane
            }
            OutLayout::I420 => {
                let chroma_pitch = pitch / 2;
                let u_base = rows * pitch;
                let v_base = u_base + rows.div_ceil(2) * chroma_pitch;
                let mut uv_plane = crate::pool::take_plane_writable(uv_stride * ch);
                if uv_stride > 0 {
                    for (r, out_row) in uv_plane.chunks_exact_mut(uv_stride).enumerate() {
                        let off = (ay / 2 + r) * chroma_pitch + ax / 2;
                        let u = row(u_base + off, cw)?;
                        let v = row(v_base + off, cw)?;
                        crate::swdec::interleave_row_8(out_row, u, v);
                    }
                }
                uv_plane
            }
        };
        drop(locked);
        Ok(Some(VideoFrame {
            width: w as u32,
            height: h as u32,
            pts_secs: pts,
            format,
            color_space: color.color_space,
            transfer: color.transfer,
            color_range: color.color_range,
            hdr_metadata: color.hdr_metadata,
            sar: color.sar,
            rotation_deg: color.rotation_deg,
            y_plane,
            y_stride: y_stride as u32,
            uv_plane,
            uv_stride: uv_stride as u32,
            chroma_location: crate::ChromaLocation::default(),
        }))
    }

    fn picture_color(&self, out: &OutputFormat) -> bitstream::PictureColor {
        let guess = if out.aperture.3 <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        };
        let mut color = out.signal.or(&self.track_signal).resolve(guess);
        if self.dolby_vision_p5 {
            color.color_space = ColorSpace::DolbyVisionIpt;
            color.transfer = TransferFunction::Pq;
            color.color_range = ColorRange::Full;
        }
        color
    }
}

impl MfApi {
    /// A video-capable, multithread-protected D3D11 device on the default
    /// adapter and a DXGI device manager around it, for DXVA decoding.
    fn dxva_manager(&self) -> Option<(ID3D11Device, IMFDXGIDeviceManager)> {
        let create = self.create_dxgi_device_manager?;
        let levels: [D3D_FEATURE_LEVEL; 5] = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
            D3D_FEATURE_LEVEL_9_3,
        ];
        // SAFETY: plain device creation and COM calls; out values owned.
        unsafe {
            let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let mut device: Option<ID3D11Device> = None;
            let mut made = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            );
            if made.is_err() {
                // Windows 7 without the platform update rejects 11_1.
                made = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    flags,
                    Some(&levels[1..]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                );
            }
            made.ok()?;
            let device = device?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let mut token = 0u32;
            let mut raw = std::ptr::null_mut();
            create(&mut token, &mut raw).ok().ok()?;
            if raw.is_null() {
                return None;
            }
            let manager = IMFDXGIDeviceManager::from_raw(raw);
            manager.ResetDevice(&device, token).ok()?;
            Some((device, manager))
        }
    }
}

/// A locked output buffer: the luma plane starts at offset 0 of
/// [`LockedPicture::bytes`]; chroma follows `luma_rows` rows later.
struct LockedPicture {
    kind: LockKind,
    ptr: *const u8,
    len: usize,
    pitch: usize,
    luma_rows: usize,
}

enum LockKind {
    TwoD2(IMF2DBuffer2),
    TwoD(IMF2DBuffer),
    Linear(IMFMediaBuffer),
}

impl LockedPicture {
    fn lock(buffer: &IMFMediaBuffer, out: &OutputFormat) -> Result<Self> {
        let bpp = out.layout.bytes_per_sample();
        // Rows of the luma plane in the buffer: the D3D11 texture's height
        // for DXVA output, else the coded height.
        let texture_rows = buffer
            .cast::<IMFDXGIBuffer>()
            .ok()
            .and_then(|dxgi| {
                let mut raw = std::ptr::null_mut();
                // SAFETY: GetResource returns an owned texture reference.
                unsafe {
                    dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
                    let texture = ID3D11Texture2D::from_raw(raw);
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    texture.GetDesc(&mut desc);
                    Some(desc.Height as usize)
                }
            })
            .filter(|&h| h >= out.coded_h as usize);
        let luma_rows = texture_rows.unwrap_or(out.coded_h as usize);
        // SAFETY: the buffer stays locked until `Drop`; `len` bounds every
        // read of the returned slice.
        unsafe {
            if let Ok(b2) = buffer.cast::<IMF2DBuffer2>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                let mut start = std::ptr::null_mut();
                let mut total = 0u32;
                if b2
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut scan0,
                        &mut pitch,
                        &mut start,
                        &mut total,
                    )
                    .is_ok()
                {
                    let picture = Self {
                        kind: LockKind::TwoD2(b2),
                        ptr: scan0,
                        len: (total as usize).saturating_sub(scan0 as usize - start as usize),
                        pitch: pitch.max(0) as usize,
                        luma_rows,
                    };
                    return picture.checked(bpp, out);
                }
            }
            if let Ok(b) = buffer.cast::<IMF2DBuffer>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b.Lock2D(&mut scan0, &mut pitch).is_ok() {
                    let pitch = pitch.max(0) as usize;
                    // A 4:2:0 picture in a 2D buffer spans 1.5 luma planes.
                    let len = pitch * (luma_rows + luma_rows.div_ceil(2));
                    let picture = Self {
                        kind: LockKind::TwoD(b),
                        ptr: scan0,
                        len,
                        pitch,
                        luma_rows,
                    };
                    return picture.checked(bpp, out);
                }
            }
            let mut ptr = std::ptr::null_mut();
            let mut current = 0u32;
            buffer
                .Lock(&mut ptr, None, Some(&mut current))
                .map_err(|e| hwdec_err("IMFMediaBuffer::Lock", e))?;
            let pitch = out
                .stride
                .map(|s| s as usize)
                .unwrap_or(out.coded_w as usize * bpp);
            let picture = Self {
                kind: LockKind::Linear(buffer.clone()),
                ptr,
                len: current as usize,
                pitch,
                luma_rows: out.coded_h as usize,
            };
            picture.checked(bpp, out)
        }
    }

    /// Rejects a lock whose pitch cannot hold a row; re-derives the luma
    /// rows from the buffer size when the plane offset would not fit.
    fn checked(mut self, bpp: usize, out: &OutputFormat) -> Result<Self> {
        if self.ptr.is_null() || self.pitch < out.aperture.2 as usize * bpp {
            return Err(PlayerError::HwDec("decoded picture has a bad pitch".into()));
        }
        let needed = self.pitch * (self.luma_rows + self.luma_rows.div_ceil(2));
        if needed > self.len {
            let rows_total = self.len / self.pitch;
            self.luma_rows = rows_total * 2 / 3;
        }
        Ok(self)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` / `len` describe the locked region, valid until drop.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for LockedPicture {
    fn drop(&mut self) {
        // SAFETY: unlocks the lock taken in `lock`.
        unsafe {
            let _ = match &self.kind {
                LockKind::TwoD2(b) => b.Unlock2D(),
                LockKind::TwoD(b) => b.Unlock2D(),
                LockKind::Linear(b) => b.Unlock(),
            };
        }
    }
}

/// Colour the output type reports (the decoder reads the VUI / sequence
/// header); unknown values stay unsignalled.
fn output_signal(mt: &IMFMediaType) -> ColorSignal {
    // SAFETY: attribute getters on a live media type.
    unsafe {
        let u32_of = |key: &GUID| mt.GetUINT32(key).ok();
        let color_space = match u32_of(&MF_MT_YUV_MATRIX) {
            Some(1) => Some(ColorSpace::Bt709),
            Some(2) => Some(ColorSpace::Bt601),
            Some(4) | Some(5) => Some(ColorSpace::Bt2020),
            _ => None,
        };
        let transfer = match u32_of(&MF_MT_TRANSFER_FUNCTION) {
            Some(15) => Some(TransferFunction::Pq),
            Some(16) => Some(TransferFunction::Hlg),
            Some(0) | None => None,
            Some(_) => Some(TransferFunction::Sdr),
        };
        let color_range = match u32_of(&MF_MT_VIDEO_NOMINAL_RANGE) {
            Some(1) => Some(ColorRange::Full),
            Some(2) => Some(ColorRange::Limited),
            _ => None,
        };
        // Decoders report 1:1 when nothing is signalled: only a real
        // anamorphic ratio overrides the container.
        let sar = mt
            .GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO)
            .ok()
            .map(|v| ((v >> 32) as u32, v as u32))
            .filter(|&(n, d)| n > 0 && d > 0 && n != d);
        let nonzero = |v: Option<u32>| v.filter(|&v| v > 0);
        let hdr_metadata = HdrMetadata {
            max_cll: nonzero(u32_of(&MF_MT_MAX_LUMINANCE_LEVEL)),
            max_fall: nonzero(u32_of(&MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL)),
            mastering_max_luminance: nonzero(u32_of(&MF_MT_MAX_MASTERING_LUMINANCE))
                .map(|v| v as f32),
            // Units of 0.0001 cd/m².
            mastering_min_luminance: nonzero(u32_of(&MF_MT_MIN_MASTERING_LUMINANCE))
                .map(|v| v as f32 / 10_000.0),
            ..Default::default()
        };
        ColorSignal {
            color_space,
            transfer,
            color_range,
            sar,
            hdr_metadata,
            rotation_deg: None,
        }
    }
}

/// Whether the stream is (or is likely) 10-bit: HDR / BT.2020 signalling,
/// Dolby Vision Profile 5, or a 10-bit configuration record.
fn wants_10bit(track: &VideoTrackInfo) -> bool {
    if track.dolby_vision_profile == Some(5)
        || matches!(
            track.transfer,
            Some(TransferFunction::Pq | TransferFunction::Hlg)
        )
        || track.color_space == Some(ColorSpace::Bt2020)
    {
        return true;
    }
    match track.codec {
        VideoCodec::Hevc => HvccConfig::parse(&track.extra_data)
            .is_ok_and(|c| c.bit_depth_luma_minus8 > 0 || c.general_profile_idc == 2),
        VideoCodec::Av1 => Av1Config::parse(&track.extra_data).is_ok_and(|c| c.bit_depth() > 8),
        // ISO-BMFF vpcC (version 1): bitDepth in the high nibble of byte 6.
        VideoCodec::Vp9 => {
            track.extra_data.len() >= 7 && track.extra_data[0] == 1 && track.extra_data[6] >> 4 > 8
        }
        _ => false,
    }
}

fn codec_name(codec: &VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
        VideoCodec::Vp9 => "vp9",
        VideoCodec::Av1 => "av1",
        VideoCodec::Unknown(_) => "unknown",
    }
}

impl VideoDecoder for MfVideoDecoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        ensure_com();
        let Some((headers, body)) = self.input_bytes(packet)? else {
            return Ok(Vec::new());
        };
        let prefix: &[u8] = if headers { &self.headers } else { &[] };
        if prefix.is_empty() && body.len() == 0 {
            return Ok(Vec::new());
        }
        let sample = self.make_sample(prefix, &body, packet)?;
        self.keyframe_seen |= packet.is_keyframe;
        let mut frames = Vec::new();
        let mut attempts = 0;
        loop {
            // SAFETY: COM call on the live transform.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING && attempts < 3 => {
                    attempts += 1;
                    self.pull(&mut frames)?;
                }
                Err(e) => return Err(hwdec_err("IMFTransform::ProcessInput", e)),
            }
        }
        self.discontinuity = false;
        self.pull(&mut frames)?;
        Ok(frames)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        ensure_com();
        // SAFETY: COM call on the live transform.
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| hwdec_err("MFT_MESSAGE_COMMAND_DRAIN", e))?;
        let mut frames = Vec::new();
        loop {
            let before = frames.len();
            self.pull(&mut frames)?;
            if frames.len() - before < MAX_OUTPUTS_PER_PULL {
                break;
            }
        }
        self.discontinuity = true;
        Ok(frames)
    }

    fn reset(&mut self) -> Result<()> {
        ensure_com();
        // SAFETY: COM calls on the live transform.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)
                .map_err(|e| hwdec_err("MFT_MESSAGE_COMMAND_FLUSH", e))?;
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        self.discontinuity = true;
        self.send_headers = true;
        self.keyframe_seen = false;
        Ok(())
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
        if self.skipped_decodes > 0 {
            log::debug!(
                "mf: {} access units before the seek floor not sent",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
    }
}
