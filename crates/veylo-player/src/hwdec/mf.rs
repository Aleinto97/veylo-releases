//! Media Foundation video decoding (Windows).
//!
//! An `IMFTransform` decoder (H.264, HEVC Main / Main10 including the Dolby
//! Vision Profile 5 base layer, VP9, AV1) found with `MFTEnumEx`. The GPU
//! vendor's own hardware MFTs (Intel, NVIDIA, AMD: asynchronous, driven by
//! their `METransformNeedInput` / `METransformHaveOutput` events) come first,
//! then Microsoft's synchronous decoders; an asynchronous decoder that
//! refuses the stream or stalls hands over to a synchronous one. When the
//! MFT is D3D11-aware it gets an `IMFDXGIDeviceManager` on the video-capable
//! D3D11 device it shares with the presenter, so it decodes on the GPU
//! (DXVA) and its NV12 / P010 textures can be drawn where they are
//! ([`VideoDecoder::decode_dmabuf`]); otherwise, or when the GPU refuses the
//! stream, it decodes in software and the pictures come back as
//! [`VideoFrame`]s in system memory (cropped to the display aperture).
//! A decoder is shut down (`IMFActivate::ShutdownObject`) when dropped.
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
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::core::{Interface, GUID, HRESULT, PWSTR};
use windows::Win32::Foundation::{E_UNEXPECTED, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoDevice, D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
    D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10,
    D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0,
    D3D11_TEXTURE2D_DESC, D3D11_VIDEO_DECODER_DESC,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMF2DBuffer2, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MF2DBuffer_LockFlags_Read, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFSampleExtension_Discontinuity, MFT_FRIENDLY_NAME_Attribute,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_I420,
    MFVideoFormat_IYUV, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_VP90,
    MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT,
    MF_E_DXGI_DEVICE_NOT_INITIALIZED, MF_E_DXGI_NEW_VIDEO_DEVICE, MF_E_NOTACCEPTING,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_SAMPLEALLOCATOR_EMPTY, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MAX_FRAME_AVERAGE_LUMINANCE_LEVEL, MF_MT_MAX_LUMINANCE_LEVEL,
    MF_MT_MAX_MASTERING_LUMINANCE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MIN_MASTERING_LUMINANCE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_SA_D3D11_BINDFLAGS,
    MF_SA_D3D11_SHARED_WITHOUT_MUTEX, MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT,
    MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT_PROGRESSIVE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

use crate::bitstream::{
    self, av1::Av1Config, AnnexB, AuScan, ColorSignal, NalCodec, PreRollGate, StreamLight,
    TrackUnits,
};
use crate::decoders::{on_the_processor, CodecDecode, DecodeCaps, MaxPicture};
use crate::{
    ColorRange, ColorSpace, DmaBufExport, HdrMetadata, Packet, PixelFormat, PlayerError, Result,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo, ZeroCopyFrame,
};

use super::d3d11_windows::{self, D3d11Picture, DecodePath, DetachPool, SharedDevice};
use super::direct_output::{video_output_pref, VideoOutputPref};
use super::texture_hold::{Hold, HoldBook, DISPLAY_WAIT, HOLD_BUDGET};
use super::windows_rules::{self as rules, Sequence};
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
/// An asynchronous decoder that asks for no input this long (while it is
/// given every picture it has) is tried once without being asked, then
/// given up on.
const ASYNC_INPUT_WAIT: Duration = Duration::from_millis(1000);
/// The longest an asynchronous drain may take.
const ASYNC_DRAIN_WAIT: Duration = Duration::from_millis(3000);
/// Input refusals (`MF_E_NOTACCEPTING`) in a row before a packet fails.
const MAX_REFUSALS: u32 = 3;
/// How often a graphics driver that went away is looked for.
const DRIVER_WAIT: Duration = Duration::from_millis(500);
/// The makers' own decoders, driven by events.
const MAKERS_DECODERS: i32 =
    MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0;
/// The others: Microsoft's, which decode on the graphics chip too. (With
/// `MFT_ENUM_FLAG_HARDWARE` the makers' would be among them, and first.)
const OTHER_DECODERS: i32 = MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0;

fn hwdec_err(what: &str, e: windows::core::Error) -> PlayerError {
    PlayerError::HwDec(format!("Media Foundation: {what} failed: {e}"))
}

/// Not now: the packet is offered again.
fn would_block() -> PlayerError {
    PlayerError::Io(std::io::ErrorKind::WouldBlock.into())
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

    /// Video decoders taking `subtype`, best first: the vendors' hardware
    /// (asynchronous) MFTs, unless `VEYLO_MF_ASYNC=0`, then the synchronous
    /// ones.
    fn decoders(&self, subtype: &GUID) -> Result<Decoders> {
        let asynchronous = if async_allowed() {
            self.enumerate(subtype, MAKERS_DECODERS)
                .unwrap_or_else(|e| {
                    log::debug!("mf: no hardware decoder list: {e}");
                    Vec::new()
                })
        } else {
            Vec::new()
        };
        let synchronous = self.enumerate(subtype, OTHER_DECODERS);
        // One list failing is fine while the other has decoders.
        let synchronous = match synchronous {
            Ok(list) => list,
            Err(_) if !asynchronous.is_empty() => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Decoders {
            asynchronous,
            synchronous,
        })
    }

    /// `MFTEnumEx` for video decoders taking `subtype`.
    fn enumerate(&self, subtype: &GUID, flags: i32) -> Result<Vec<IMFActivate>> {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: *subtype,
        };
        let flags = flags as u32;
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

/// The decoder MFTs for one subtype, each list best first.
#[derive(Default)]
struct Decoders {
    /// The vendors' hardware MFTs (asynchronous).
    asynchronous: Vec<IMFActivate>,
    /// Microsoft's (and other) synchronous MFTs, DXVA when D3D11-aware.
    synchronous: Vec<IMFActivate>,
}

impl Decoders {
    fn is_empty(&self) -> bool {
        self.asynchronous.is_empty() && self.synchronous.is_empty()
    }

    fn iter(&self) -> impl Iterator<Item = &IMFActivate> {
        self.asynchronous.iter().chain(&self.synchronous)
    }
}

/// `VEYLO_MF_ASYNC=0` keeps to the synchronous decoders.
fn async_allowed() -> bool {
    std::env::var("VEYLO_MF_ASYNC").map_or(true, |v| v.trim() != "0")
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
        for activate in decoders.iter() {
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
        // Decoder textures reach the screen without a copy on a GPU (see
        // `d3d11_windows`); a software adapter keeps the copy path.
        zero_copy: primary_adapter_is_hardware(),
    })
}

/// What [`create_video_decoder`] takes on this machine: the codecs Windows has
/// a decoder for (HEVC and AV1 come with an extension from its store, which
/// many do not have), on the graphics chip as far as that decodes them, else
/// on the processor.
pub fn decodes() -> Result<DecodeCaps> {
    let api = MfApi::get()?;
    ensure_com();
    let chip = d3d11_windows::shared_device()
        .ok()
        .filter(|d| d.video && !d.software)
        .and_then(|d| d.device.cast::<ID3D11VideoDevice>().ok());
    let limit = on_the_processor();
    let codec = |subtype: GUID, eight: GUID, ten: Option<GUID>| -> CodecDecode {
        let installed = !api.decoders(&subtype).unwrap_or_default().is_empty();
        let takes = |profile: GUID, format| {
            let chip = chip.as_ref().filter(|_| installed)?;
            chip_takes(chip, &profile, format)
        };
        let gpu = [
            takes(eight, DXGI_FORMAT_NV12),
            ten.and_then(|ten| takes(ten, DXGI_FORMAT_P010)),
        ];
        rules::of_codec(installed, gpu, ten.is_some(), limit)
    };
    let av1 = D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0;
    Ok(DecodeCaps {
        // Baseline, Main and High, says its documentation.
        h264: codec(
            MFVideoFormat_H264,
            D3D11_DECODER_PROFILE_H264_VLD_NOFGT,
            None,
        ),
        hevc: codec(
            MFVideoFormat_HEVC,
            D3D11_DECODER_PROFILE_HEVC_VLD_MAIN,
            Some(D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10),
        ),
        vp9: codec(
            MFVideoFormat_VP90,
            D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0,
            Some(D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2),
        ),
        av1: codec(MFVideoFormat_AV1, av1, Some(av1)),
        older: CodecDecode::default(),
        vc1: CodecDecode::default(),
    })
}

/// The largest pictures the graphics chip decodes with `profile` into
/// `format`.
fn chip_takes(chip: &ID3D11VideoDevice, profile: &GUID, format: DXGI_FORMAT) -> Option<MaxPicture> {
    // SAFETY: plain queries of a live device.
    let knows = unsafe { chip.CheckVideoDecoderFormat(profile, format) };
    if !knows.is_ok_and(|yes| yes.as_bool()) {
        return None;
    }
    rules::largest(|width, height| {
        let wanted = D3D11_VIDEO_DECODER_DESC {
            Guid: *profile,
            SampleWidth: width,
            SampleHeight: height,
            OutputFormat: format,
        };
        // SAFETY: as above.
        unsafe { chip.GetVideoDecoderConfigCount(&wanted) }.is_ok_and(|n| n > 0)
    })
}

/// The primary adapter has a GPU behind it (not WARP / the Basic Render
/// Driver).
fn primary_adapter_is_hardware() -> bool {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return false;
        };
        let Ok(adapter) = factory.EnumAdapters1(0) else {
            return false;
        };
        adapter.GetDesc1().is_ok_and(|d| {
            d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0
                && !(d.VendorId == 0x1414 && d.DeviceId == 0x8c)
        })
    }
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

/// A Media Foundation decoder for `track`: the first decoder MFT that
/// accepts the stream (the vendors' hardware MFTs first), on the GPU when
/// it is D3D11-aware.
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
    if let Some(why) = refused_config(track) {
        return Err(PlayerError::UnsupportedCodec(why));
    }
    let api = MfApi::get()?;
    ensure_com();
    let decoders = api.decoders(&subtype)?;
    if decoders.is_empty() {
        return Err(PlayerError::HwDec(format!(
            "Media Foundation has no {:?} decoder",
            track.codec
        )));
    }
    let Decoders {
        asynchronous,
        synchronous,
    } = decoders;
    let mut last_err = None;
    for activate in &asynchronous {
        match MfVideoDecoder::new(api, activate, track, subtype) {
            Ok(mut decoder) => {
                // What takes over should this one fail while decoding.
                decoder.sync_fallback = synchronous;
                return Ok(Box::new(decoder));
            }
            Err(e) => {
                log::info!("mf: hardware decoder MFT not used: {e}");
                last_err = Some(e);
            }
        }
    }
    match first_usable(api, &synchronous, track, subtype) {
        Ok(decoder) => Ok(Box::new(decoder)),
        Err(e) => Err(e
            .or(last_err)
            .unwrap_or_else(|| PlayerError::HwDec("no usable decoder MFT".into()))),
    }
}

/// Why Windows' decoders cannot take what the container says of `track`.
fn refused_config(track: &VideoTrackInfo) -> Option<String> {
    let units = TrackUnits::of(track).ok()?;
    let mut sequences = units
        .nals
        .iter()
        .filter_map(|nal| Sequence::of(&track.codec, nal));
    sequences.find_map(|s| s.refusal(&track.codec))
}

/// The first of `activates` that accepts the stream and is not driven by
/// events (what one of those failed at is not another one's turn); the last
/// error otherwise (`None` for an empty list).
fn first_usable(
    api: &'static MfApi,
    activates: &[IMFActivate],
    track: &VideoTrackInfo,
    subtype: GUID,
) -> std::result::Result<MfVideoDecoder, Option<PlayerError>> {
    let mut last_err = None;
    for activate in activates {
        match MfVideoDecoder::new(api, activate, track, subtype) {
            Ok(decoder) if decoder.events.is_none() => return Ok(decoder),
            Ok(other) => log::debug!("mf: passed over: {}", other.name),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err)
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
    /// The device the MFT decodes on (shared with the presenter) and the
    /// manager it reaches it through.
    dxva: Option<(Arc<SharedDevice>, IMFDXGIDeviceManager)>,
    hardware: bool,
    /// Pictures may leave as textures ([`VideoDecoder::decode_dmabuf`]).
    texture_out: bool,
    /// Why they may not, for the stats (`""` while they may).
    declined: String,
    /// Decoder textures the display side holds.
    hold: HoldBook,
    /// Textures of ours for pictures the pool cannot spare.
    detach_pool: Arc<DetachPool>,
    /// `VEYLO_D3D11_COPY=1`: always copy on the GPU, never hand out the
    /// decoder's own texture.
    force_copy: bool,
    /// CPU pictures made while handing out textures (an output that was
    /// not a texture after all): returned by the next `decode`.
    pending_cpu: Vec<VideoFrame>,
    /// What made this decoder, to make it again after a device loss; it is
    /// shut down when the decoder is dropped.
    origin: Option<(IMFActivate, Box<VideoTrackInfo>, GUID)>,
    /// An asynchronous (hardware) MFT: its event queue.
    events: Option<IMFMediaEventGenerator>,
    /// `METransformNeedInput` events not answered yet.
    need_input: u32,
    /// `METransformDrainComplete` arrived.
    drained: bool,
    /// The synchronous decoders that take over when an asynchronous one
    /// fails (empty for a synchronous decoder, or once used).
    sync_fallback: Vec<IMFActivate>,
    /// A call failed because the Direct3D device is gone.
    device_gone: bool,
    /// Rebuilds since the last decoded picture.
    rebuilds: u32,
    /// The device is gone and no other can be had yet: a packet is looked
    /// at again after [`DRIVER_WAIT`].
    without_driver: bool,
    /// After a rebuild: nothing decodes before the next key frame.
    await_keyframe: bool,
    /// See [`VideoDecoder::restarted`].
    restarted: bool,
    /// The stream turned out to be one no decoder here has an output for:
    /// the transform is not called again (some never return).
    refused: Option<String>,
    /// Pictures the stream refers to at most.
    references: u32,
    /// The pool was measured (see [`rules::spare_textures`]).
    pool_known: bool,
    asked_textures: usize,
    /// Pictures decoded, and `VEYLO_TEST_DEVICE_LOSS=<n>`: behave once as
    /// if the device was lost after that many (exercises the rebuild).
    pictures: u64,
    test_loss_after: Option<u64>,
    codec: VideoCodec,
    track_w: u32,
    track_h: u32,
    track_signal: ColorSignal,
    dolby_vision_p5: bool,
    want_10bit: bool,
    nal_length_size: u8,
    /// What the stream's messages say of its light.
    light: StreamLight,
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
            let transform: IMFTransform = activate.ActivateObject().map_err(|e| {
                let _ = activate.ShutdownObject();
                hwdec_err("IMFActivate::ActivateObject", e)
            })?;
            let attributes = transform.GetAttributes().ok();
            let name = friendly_name(activate).unwrap_or_else(|| "Media Foundation".into());
            // An asynchronous MFT (a vendor's hardware decoder) is unlocked
            // before anything else and then driven by its events.
            let mut events = None;
            if let Some(attrs) = &attributes {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    let refused = |what: &str, e: windows::core::Error| {
                        let _ = activate.ShutdownObject();
                        PlayerError::HwDec(format!(
                            "{name}: asynchronous decoder: {what} ({:#010x})",
                            e.code().0 as u32
                        ))
                    };
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(|e| refused("MF_TRANSFORM_ASYNC_UNLOCK", e))?;
                    events = Some(
                        transform
                            .cast::<IMFMediaEventGenerator>()
                            .map_err(|e| refused("no event generator", e))?,
                    );
                }
            }

            let mut dxva = None;
            let mut declined = String::new();
            let d3d_aware = attributes
                .as_ref()
                .is_some_and(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0);
            let dxva_allowed = std::env::var("VEYLO_MF_DXVA").map_or(true, |v| v != "0");
            let forced = video_output_pref() == VideoOutputPref::Direct;
            if !dxva_allowed {
                declined = "VEYLO_MF_DXVA=0".into();
            } else if !d3d_aware {
                declined = "no hardware decoder (the decoder is not Direct3D 11 aware)".into();
            } else {
                match api.dxva_manager() {
                    // A software adapter decodes on the CPU either way:
                    // the MFT's own memory output is the shortest path
                    // (unless asked for, to exercise the texture path).
                    Ok((device, _)) if device.software && !forced => {
                        declined = format!("software adapter ({})", device.adapter_name);
                    }
                    Ok((device, _)) if !device.video => {
                        declined =
                            format!("adapter without video decoding ({})", device.adapter_name);
                    }
                    Ok(pair) => {
                        match transform
                            .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, pair.1.as_raw() as usize)
                        {
                            Ok(()) => dxva = Some(pair),
                            Err(e) => {
                                let _ = transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                                declined = format!(
                                    "the decoder refused the Direct3D 11 device ({:#010x})",
                                    e.code().0 as u32
                                );
                            }
                        }
                    }
                    Err(why) => declined = format!("no hardware decoder ({why})"),
                }
            }
            // A vendor's MFT is only worth it on the shared device: without
            // it a synchronous decoder does the same, with fewer moving parts.
            if events.is_some() && dxva.is_none() {
                let _ = activate.ShutdownObject();
                return Err(PlayerError::HwDec(format!(
                    "{name}: asynchronous decoder without the shared device ({declined})"
                )));
            }
            // Decoder textures the presenter can sample, and enough spare
            // ones for the pictures the display side holds.
            let mut budget = 2;
            if dxva.is_some() {
                // One more than are kept: the next picture comes out of the
                // decoder before it is copied and given back.
                let wanted = HOLD_BUDGET as u32 + 1;
                let binds = (D3D11_BIND_DECODER.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
                let stream = transform.GetOutputStreamAttributes(0).ok();
                for attrs in [stream.as_ref(), attributes.as_ref()].into_iter().flatten() {
                    let _ = attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, binds);
                    // Drivers for Intel's chips up to the 10th generation
                    // may crash in making views of textures without this.
                    let _ = attrs.SetUINT32(&MF_SA_D3D11_SHARED_WITHOUT_MUTEX, 1);
                    let asked = attrs
                        .SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, wanted)
                        .is_ok();
                    let _ = attrs.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT_PROGRESSIVE, wanted);
                    if asked {
                        budget = HOLD_BUDGET;
                    }
                }
            }

            let want_10bit = wants_10bit(track);
            let mut decoder = MfVideoDecoder {
                name: String::new(),
                api,
                transform,
                hardware: dxva.is_some(),
                texture_out: dxva.is_some(),
                dxva,
                declined,
                hold: HoldBook::new(budget),
                detach_pool: Arc::default(),
                force_copy: std::env::var("VEYLO_D3D11_COPY").is_ok_and(|v| v == "1"),
                pending_cpu: Vec::new(),
                origin: Some((activate.clone(), Box::new(track.clone()), subtype)),
                events,
                need_input: 0,
                drained: false,
                sync_fallback: Vec::new(),
                device_gone: false,
                rebuilds: 0,
                without_driver: false,
                await_keyframe: false,
                restarted: false,
                refused: None,
                // (VP9 and AV1 have eight, whatever the stream.)
                references: 8,
                pool_known: false,
                asked_textures: budget,
                pictures: 0,
                test_loss_after: std::env::var("VEYLO_TEST_DEVICE_LOSS")
                    .ok()
                    .and_then(|v| v.trim().parse().ok()),
                codec: track.codec.clone(),
                track_w: track.width,
                track_h: track.height,
                track_signal: ColorSignal::of_track(track),
                dolby_vision_p5: track.dolby_vision_ipt(),
                want_10bit,
                nal_length_size: track.nal_length_size,
                light: StreamLight::default(),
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
                // The GPU refuses this stream (profile, size): software.
                if !decoder.leave_the_gpu() {
                    return Err(e);
                }
                decoder.set_input_type(track, subtype)?;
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
                match (decoder.hardware, decoder.events.is_some()) {
                    (true, true) => ", hardware MFT",
                    (true, false) => ", DXVA",
                    _ => "",
                }
            );
            decoder.publish_path();
            Ok(decoder)
        }
    }

    /// Tells the stats how this decoder hands its pictures out.
    fn publish_path(&self) {
        if !self.declined.is_empty() {
            log::info!("mf: {}: copied pictures ({})", self.name, self.declined);
        }
        d3d11_windows::set_decode_path(DecodePath {
            decoder: self.name.clone(),
            gpu_decode: self.hardware,
            textures: self.texture_out,
            declined: self.declined.clone(),
        });
    }

    /// The same decoder on the processor, for a stream the graphics chip does
    /// not take. `false`: it is there already, or is the chip's maker's.
    fn leave_the_gpu(&mut self) -> bool {
        if !self.hardware || self.events.is_some() {
            return false;
        }
        // SAFETY: COM call on the live transform; 0 takes the device away.
        let _ = unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0)
        };
        self.dxva = None;
        self.hardware = false;
        self.texture_out = false;
        self.declined = "no hardware decoder (the GPU refused this stream)".into();
        true
    }

    /// From now on pictures are copied, in this same session.
    fn decline_textures(&mut self, why: &str) {
        if self.texture_out {
            self.texture_out = false;
            self.declined = why.into();
            self.publish_path();
        }
    }

    /// What the container says of an H.264 or HEVC stream: its parameter
    /// sets, as Annex B, and how its packets are put together.
    fn parse_config(&mut self, track: &VideoTrackInfo) {
        if !matches!(track.codec, VideoCodec::H264 | VideoCodec::Hevc) {
            return;
        }
        let units = match TrackUnits::of(track) {
            Ok(units) => units,
            Err(e) => {
                log::warn!("mf: configuration record ignored ({e})");
                return;
            }
        };
        self.nal_length_size = units.nal_length_size;
        if let Some(gate) = self.pre_roll.as_mut() {
            gate.observe_config(units.units());
        }
        for nal in &units.nals {
            self.take_notes(nal);
        }
        let hevc = track.codec == VideoCodec::Hevc;
        self.headers = units.annexb(|nal| match nal.first() {
            Some(b) if hevc => matches!((b >> 1) & 0x3f, 32..=34),
            Some(b) => matches!(b & 0x1f, 7 | 8),
            None => false,
        });
    }

    /// Notes what a unit says of the stream: its light, which the decoder's
    /// output type leaves out, and what it takes to decode it.
    fn take_notes(&mut self, nal: &[u8]) {
        let Some(&first) = nal.first() else {
            return;
        };
        let message = match (&self.codec, first & 0x1f, (first >> 1) & 0x3f) {
            (VideoCodec::H264, 7, _) | (VideoCodec::Hevc, _, 33) => {
                // (The message comes again behind it, if it still holds.)
                self.light.new_sequence();
                if let Some(sequence) = Sequence::of(&self.codec, nal) {
                    self.want_10bit |= sequence.bit_depth > 8;
                    self.references = sequence.references;
                    if self.refused.is_none() {
                        self.refused = sequence.refusal(&self.codec);
                    }
                }
                return;
            }
            (VideoCodec::H264, 6, _) => nal.get(1..),
            (VideoCodec::Hevc, _, 39 | 40) => nal.get(2..),
            _ => None,
        };
        if let Some(ebsp) = message {
            self.light.take_sei(ebsp);
        }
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
            // A new output type comes with a new pool of textures.
            self.hold.new_pool();
            self.pool_known = false;
            if self.texture_out && !provides {
                self.decline_textures("the decoder's output is not a texture");
            }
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
    fn input_bytes<'a>(&mut self, packet: &'a Packet) -> Result<Option<(bool, AnnexB<'a>)>> {
        match self.codec {
            VideoCodec::H264 | VideoCodec::Hevc => {
                let mut scan = AuScan::default();
                let body = AnnexB::of(&packet.data, self.nal_length_size)?;
                body.for_each(|nal| {
                    if let Some(gate) = self.pre_roll.as_mut() {
                        gate.scan(&mut scan, nal);
                    }
                    self.take_notes(nal);
                });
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
                AnnexB::Bytes(Cow::Borrowed(packet.data.as_slice())),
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
    fn make_sample(&self, prefix: &[u8], body: &AnnexB<'_>, packet: &Packet) -> Result<IMFSample> {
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
            body.write(&mut dst[prefix.len()..]);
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

    /// Takes every picture the transform has ready into `sink`; returns
    /// how many.
    fn pull(&mut self, sink: &mut Sink<'_>) -> Result<usize> {
        let mut renegotiations = 0;
        let mut produced = 0;
        while produced < MAX_OUTPUTS_PER_PULL {
            match self.output_once(sink, &mut renegotiations)? {
                Step::Out(n) => produced += n,
                Step::NeedInput => return Ok(produced),
                Step::Again => {}
            }
        }
        Ok(produced)
    }

    /// One `ProcessOutput`: a picture into `sink` (`Out(0)` for one before
    /// the seek floor), no picture until more input, or a new output type
    /// to try again with.
    fn output_once(&mut self, sink: &mut Sink<'_>, renegotiations: &mut u32) -> Result<Step> {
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
                *renegotiations = 0;
                let Some(sample) = sample else {
                    return Ok(Step::Out(0));
                };
                self.pictures += 1;
                self.rebuilds = 0;
                let produced = usize::from(self.take_picture(sample, sink)?);
                if self.test_loss_after.is_some_and(|n| self.pictures >= n) {
                    self.test_loss_after = None;
                    self.device_gone = true;
                    return Err(PlayerError::HwDec(
                        "VEYLO_TEST_DEVICE_LOSS: acting as if the device was lost".into(),
                    ));
                }
                Ok(Step::Out(produced))
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Step::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                *renegotiations += 1;
                if *renegotiations > MAX_RENEGOTIATIONS {
                    return Err(hwdec_err("output renegotiation", e));
                }
                if let Err(e) = self.negotiate_output() {
                    // As Windows' own players do: once more without the
                    // graphics chip.
                    if self.events.is_some() {
                        return Err(e);
                    }
                    if !self.leave_the_gpu() || self.negotiate_output().is_err() {
                        self.refused = Some(format!("Windows' decoder has no output for it ({e})"));
                        return Err(self.refusal());
                    }
                    log::info!("mf: {}: decoded on the processor from here on", self.name);
                    self.publish_path();
                }
                Ok(Step::Again)
            }
            // What was announced before a flush is not there any more.
            Err(e) if e.code() == E_UNEXPECTED && self.events.is_some() => Ok(Step::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_TYPE_NOT_SET => {
                *renegotiations += 1;
                // No output type on offer yet: it comes with the first
                // sequence header, so feed more input first.
                if *renegotiations > MAX_RENEGOTIATIONS || self.negotiate_output().is_err() {
                    return Ok(Step::NeedInput);
                }
                Ok(Step::Again)
            }
            Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                // Every texture of the pool is out: the pictures held
                // come back as they are shown. From now on none keeps
                // the decoder's own texture.
                if !self.force_copy {
                    log::warn!(
                        "mf: the decoder ran out of output textures ({} held); \
                         copying pictures on the GPU from now on",
                        self.hold.outstanding()
                    );
                    self.force_copy = true;
                }
                Err(PlayerError::HwDec(
                    "the decoder is out of output textures (surface allocation)".into(),
                ))
            }
            Err(e) => {
                self.note_device_error(&e);
                Err(hwdec_err("IMFTransform::ProcessOutput", e))
            }
        }
    }

    // --- Asynchronous MFTs -------------------------------------------------
    //
    // A vendor's hardware MFT asks for input (`METransformNeedInput`) and
    // announces pictures (`METransformHaveOutput`) through its event queue;
    // `ProcessInput` / `ProcessOutput` are called once per event. The queue
    // is polled (never a blocking wait): a decoder that goes quiet fails the
    // packet after [`ASYNC_INPUT_WAIT`] instead of hanging the decode thread.

    /// The next event of an asynchronous MFT, waiting up to `wait`; `None`
    /// when none came.
    fn next_event(&mut self, wait: Duration) -> Result<Option<i32>> {
        let Some(events) = self.events.clone() else {
            return Ok(None);
        };
        let deadline = Instant::now() + wait;
        loop {
            // SAFETY: COM call on the live event generator.
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    // SAFETY: COM calls on the event just taken.
                    let (kind, status) = unsafe { (event.GetType(), event.GetStatus()) };
                    let kind = kind.map_err(|e| hwdec_err("IMFMediaEvent::GetType", e))? as i32;
                    if let Ok(status) = status {
                        if status.is_err() {
                            let e = windows::core::Error::from(status);
                            self.note_device_error(&e);
                            return Err(hwdec_err("decoder event", e));
                        }
                    }
                    return Ok(Some(kind));
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_micros(500));
                }
                Err(e) => {
                    self.note_device_error(&e);
                    return Err(hwdec_err("IMFMediaEventGenerator::GetEvent", e));
                }
            }
        }
    }

    /// Answers one event: counts input requests, takes announced pictures
    /// into `sink`, notes a finished drain.
    fn on_event(&mut self, kind: i32, sink: &mut Sink<'_>) -> Result<()> {
        if kind == METransformNeedInput.0 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 {
            self.take_announced(sink)?;
        } else if kind == METransformDrainComplete.0 {
            self.drained = true;
        }
        Ok(())
    }

    /// Every event already queued, without waiting.
    fn take_events(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        while let Some(kind) = self.next_event(Duration::ZERO)? {
            self.on_event(kind, sink)?;
        }
        Ok(())
    }

    /// The `ProcessOutput` a `METransformHaveOutput` allows. A new output
    /// type is followed by one more call at once; its failure is not the
    /// stream's (the MFT may want to announce the picture again).
    fn take_announced(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        let mut renegotiations = 0;
        let mut retried = false;
        loop {
            match self.output_once(sink, &mut renegotiations) {
                Ok(Step::Out(_) | Step::NeedInput) => return Ok(()),
                Ok(Step::Again) => retried = true,
                Err(e) if retried && !self.device_gone => {
                    log::debug!("mf: output after a format change: {e}");
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// One sample into an asynchronous MFT, when it asks for one; the
    /// pictures it announces meanwhile into `sink`.
    fn feed_async(&mut self, sample: &IMFSample, sink: &mut Sink<'_>) -> Result<()> {
        self.take_events(sink)?;
        let mut refusals = 0;
        loop {
            if self.need_input == 0 {
                self.await_input(sink)?;
            }
            // SAFETY: COM call on the live transform.
            match unsafe { self.transform.ProcessInput(0, sample, 0) } {
                Ok(()) => {
                    self.need_input = self.need_input.saturating_sub(1);
                    break;
                }
                // Asked for less than counted (input requests from before a
                // flush): wait for the next request.
                Err(e) if e.code() == MF_E_NOTACCEPTING && refusals + 1 < MAX_REFUSALS => {
                    refusals += 1;
                    self.need_input = 0;
                }
                Err(e) => {
                    self.note_device_error(&e);
                    return Err(hwdec_err("IMFTransform::ProcessInput", e));
                }
            }
        }
        // Pictures already announced; the rest come with later packets.
        self.take_events(sink)
    }

    /// Waits for an input request, taking the pictures announced
    /// meanwhile. A decoder that asks for nothing for [`ASYNC_INPUT_WAIT`]
    /// is offered the input anyway (its refusal then fails the packet).
    fn await_input(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        let deadline = Instant::now() + ASYNC_INPUT_WAIT;
        while self.need_input == 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_event(left)? {
                Some(kind) => self.on_event(kind, sink)?,
                None => {
                    log::debug!("mf: the hardware decoder asked for no input; offering it anyway");
                    self.need_input = 1;
                }
            }
        }
        Ok(())
    }

    /// End of stream on an asynchronous MFT: every picture it holds into
    /// `sink`, until `METransformDrainComplete`.
    fn drain_async(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        self.drained = false;
        // SAFETY: COM call on the live transform.
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| hwdec_err("MFT_MESSAGE_COMMAND_DRAIN", e))?;
        let deadline = Instant::now() + ASYNC_DRAIN_WAIT;
        while !self.drained {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_event(left)? {
                Some(kind) => self.on_event(kind, sink)?,
                None => {
                    log::warn!("mf: the hardware decoder did not finish draining");
                    break;
                }
            }
        }
        Ok(())
    }

    /// The error of a stream that cannot be decoded here ([`Self::refused`]).
    fn refusal(&self) -> PlayerError {
        PlayerError::UnsupportedCodec(self.refused.clone().unwrap_or_default())
    }

    /// An asynchronous decoder failed with `cause`: the first synchronous
    /// decoder that takes the stream carries on from the next key frame.
    /// `cause` is returned when none does (the engine then decodes in
    /// software).
    fn fall_back_to_sync(&mut self, cause: PlayerError) -> Result<()> {
        let fallback = std::mem::take(&mut self.sync_fallback);
        let Some((_, track, subtype)) = self.origin.as_ref() else {
            return Err(cause);
        };
        if fallback.is_empty() {
            return Err(cause);
        }
        log::warn!(
            "mf: {}: {cause}; a synchronous decoder takes over",
            self.name
        );
        let (track, subtype) = (track.clone(), *subtype);
        let mut fresh = match first_usable(self.api, &fallback, &track, subtype) {
            Ok(fresh) => fresh,
            Err(e) => {
                if let Some(e) = e {
                    log::warn!("mf: no synchronous decoder took over: {e}");
                }
                return Err(cause);
            }
        };
        fresh.seek_floor = self.seek_floor;
        fresh.pictures = self.pictures;
        fresh.test_loss_after = None;
        fresh.await_keyframe = true;
        fresh.pending_cpu = std::mem::take(&mut self.pending_cpu);
        // The old decoder is shut down as it is dropped here.
        *self = fresh;
        Ok(())
    }

    /// Notes an error that means the Direct3D device is gone.
    fn note_device_error(&mut self, e: &windows::core::Error) {
        let code = e.code();
        let gone = code == MF_E_DXGI_DEVICE_NOT_INITIALIZED
            || code == MF_E_DXGI_NEW_VIDEO_DEVICE
            || code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == DXGI_ERROR_DEVICE_HUNG
            || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR;
        if gone || self.dxva.as_ref().is_some_and(|(d, _)| d.is_lost()) {
            self.device_gone = true;
        }
    }

    /// One output sample into `sink`, as a texture or copied; `false` for
    /// a picture before the seek floor.
    fn take_picture(&mut self, sample: IMFSample, sink: &mut Sink<'_>) -> Result<bool> {
        match sink {
            Sink::Cpu(frames) => Ok(match self.frame_from(&sample)? {
                Some(frame) => {
                    frames.push(frame);
                    true
                }
                None => false,
            }),
            Sink::Textures(frames) => match self.texture_from(sample)? {
                Textured::Frame(frame) => {
                    frames.push(*frame);
                    Ok(true)
                }
                Textured::BeforeFloor => Ok(false),
                Textured::NotATexture(sample, why) => {
                    self.decline_textures(why);
                    if let Some(frame) = self.frame_from(&sample)? {
                        self.pending_cpu.push(frame);
                    }
                    Ok(true)
                }
            },
        }
    }

    /// One output sample as a picture on the shared device: the decoder's
    /// own texture while the pool can spare it, else a GPU copy.
    fn texture_from(&mut self, sample: IMFSample) -> Result<Textured> {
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
                return Ok(Textured::BeforeFloor);
            }
        }
        let Some((device, _)) = &self.dxva else {
            return Ok(Textured::NotATexture(sample, "no Direct3D 11 device"));
        };
        let device = device.clone();
        // SAFETY: COM calls on the output sample; out values are owned.
        let located = unsafe {
            match sample.GetBufferCount() {
                Ok(1) => sample.GetBufferByIndex(0).ok(),
                _ => None,
            }
            .and_then(|buffer| buffer.cast::<IMFDXGIBuffer>().ok())
            .and_then(|dxgi| {
                let mut raw = std::ptr::null_mut();
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
                if raw.is_null() {
                    return None;
                }
                let texture = ID3D11Texture2D::from_raw(raw);
                Some((texture, dxgi.GetSubresourceIndex().ok()?))
            })
        };
        let Some((texture, index)) = located else {
            return Ok(Textured::NotATexture(
                sample,
                "the decoder's output is not a texture",
            ));
        };
        let info = d3d11_windows::texture_info(&texture);
        let Some(format) = d3d11_windows::pixel_format_of(info.format) else {
            return Ok(Textured::NotATexture(
                sample,
                "the decoder's texture is neither NV12 nor P010",
            ));
        };
        let (ax, ay, w, h) = out.aperture;
        let fits =
            |start: u32, len: u32, max: u32| start.checked_add(len).is_some_and(|e| e <= max);
        if w == 0 || h == 0 || !fits(ax, w, info.width) || !fits(ay, h, info.height) {
            return Ok(Textured::NotATexture(
                sample,
                "the decoder's texture is smaller than its picture",
            ));
        }
        if !std::mem::replace(&mut self.pool_known, true) {
            let spare = rules::spare_textures(info.slices, self.references, self.asked_textures);
            if spare < self.asked_textures {
                log::info!(
                    "mf: the decoder has {} textures and refers to {}: {spare} at most are lent",
                    info.slices,
                    self.references
                );
            }
            self.hold.allow(spare);
        }
        let hold = if info.shader_resource && !self.force_copy {
            self.hold.take(DISPLAY_WAIT)
        } else {
            Hold::Detach
        };
        let (picture, surface_lease) = match hold {
            Hold::Direct(lease) => (
                D3d11Picture::direct(device, texture, index, info, out.aperture, sample),
                Some(lease),
            ),
            Hold::Detach => {
                let made = D3d11Picture::detached(
                    device,
                    &self.detach_pool,
                    &texture,
                    index,
                    info,
                    out.aperture,
                );
                // The decoder's texture goes back to its pool now.
                drop(sample);
                match made {
                    Ok(picture) => (picture, None),
                    Err(e) => {
                        self.note_device_error(&e);
                        return Err(hwdec_err("texture allocation for a decoded picture", e));
                    }
                }
            }
        };
        let color = self.picture_color(&out);
        Ok(Textured::Frame(Box::new(ZeroCopyFrame {
            dmabuf: DmaBufExport {
                width: info.width,
                height: info.height,
                fourcc: if format == PixelFormat::P010 {
                    super::DRM_FORMAT_P010
                } else {
                    super::DRM_FORMAT_NV12
                },
                modifier: 0,
                planes: Vec::new(),
                d3d11: Some(picture),
            },
            display_width: w,
            display_height: h,
            pts_secs: pts,
            format,
            color_space: color.color_space,
            transfer: color.transfer,
            color_range: color.color_range,
            hdr_metadata: color.hdr_metadata,
            sar: color.sar,
            rotation_deg: color.rotation_deg,
            crop_origin: (0, 0),
            chroma_location: color.chroma_location,
            deinterlace: None,
            surface_lease,
            dovi: None,
        })))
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
            chroma_location: color.chroma_location,
            dovi: None,
        }))
    }

    /// Pictures leave as textures right now: the decoder can, a presenter
    /// on the shared device is there to draw them, and no copied picture
    /// is still waiting to go out.
    fn textures_now(&self) -> bool {
        self.texture_out
            && self.pending_cpu.is_empty()
            && d3d11_windows::texture_sink_ready()
            && self.out.is_none_or(|out| out.provides_samples)
    }

    /// One packet in, the pictures it completes into `sink`. A lost
    /// device rebuilds the decoder; decoding then resumes at the next key
    /// frame.
    fn decode_into(&mut self, packet: &Packet, sink: &mut Sink<'_>) -> Result<()> {
        ensure_com();
        if self.refused.is_some() {
            return Err(self.refusal());
        }
        if self.await_keyframe {
            if !packet.is_keyframe {
                return Ok(());
            }
            self.await_keyframe = false;
        }
        let result = match self.without_driver {
            true => Err(PlayerError::HwDec("the graphics driver went away".into())),
            false => self.decode_once(packet, sink),
        };
        let taken_over = match result {
            Err(_) if self.refused.is_some() => Err(self.refusal()),
            Err(e) if self.without_driver || std::mem::take(&mut self.device_gone) => {
                self.rebuild(e)
            }
            Err(e) if self.events.is_some() => self.fall_back_to_sync(e),
            result => return result,
        };
        taken_over?;
        // Another decoder, which has seen nothing yet: from this packet on if
        // it can begin there, else from where the film is.
        if packet.is_keyframe {
            self.await_keyframe = false;
            return self.decode_once(packet, sink);
        }
        self.restarted = true;
        Ok(())
    }

    fn decode_once(&mut self, packet: &Packet, sink: &mut Sink<'_>) -> Result<()> {
        let Some((headers, body)) = self.input_bytes(packet)? else {
            return Ok(());
        };
        if self.refused.is_some() {
            // (Its first parameter set came with this very packet.)
            return Err(self.refusal());
        }
        let prefix: &[u8] = if headers { &self.headers } else { &[] };
        if prefix.is_empty() && body.is_empty() {
            return Ok(());
        }
        let sample = self.make_sample(prefix, &body, packet)?;
        self.keyframe_seen |= packet.is_keyframe;
        if self.events.is_some() {
            self.feed_async(&sample, sink)?;
            self.discontinuity = false;
            return Ok(());
        }
        let mut attempts = 0;
        loop {
            // SAFETY: COM call on the live transform.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING && attempts < 3 => {
                    attempts += 1;
                    self.pull(sink)?;
                }
                Err(e) => {
                    self.note_device_error(&e);
                    return Err(hwdec_err("IMFTransform::ProcessInput", e));
                }
            }
        }
        self.discontinuity = false;
        self.pull(sink)?;
        Ok(())
    }

    /// End of stream: everything the transform still holds into `sink`.
    fn drain_into(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        ensure_com();
        if self.events.is_some() {
            self.drain_async(sink)?;
            self.discontinuity = true;
            return Ok(());
        }
        // SAFETY: COM call on the live transform.
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| hwdec_err("MFT_MESSAGE_COMMAND_DRAIN", e))?;
        while self.pull(sink)? >= MAX_OUTPUTS_PER_PULL {}
        self.discontinuity = true;
        Ok(())
    }

    /// The Direct3D device is gone (driver update or crash, GPU removed):
    /// a new decoder on a new shared device takes over, and decoding
    /// resumes at the next key frame. `cause` is returned when that is
    /// not possible (the engine then moves to software decoding).
    fn rebuild(&mut self, cause: PlayerError) -> Result<()> {
        const MAX_REBUILDS: u32 = 2;
        let Some((activate, track, subtype)) = self.origin.take() else {
            return Err(cause);
        };
        if self.rebuilds >= MAX_REBUILDS {
            self.origin = Some((activate, track, subtype));
            self.without_driver = false;
            return Err(cause);
        }
        if let Some((device, _)) = &self.dxva {
            device.mark_lost();
        }
        // A driver that is being replaced is back in a few seconds.
        if let Err(e) = d3d11_windows::shared_device() {
            if !std::mem::replace(&mut self.without_driver, true) {
                log::warn!("mf: {cause}; waiting for the graphics driver ({e})");
            }
            self.origin = Some((activate, track, subtype));
            return Err(would_block());
        }
        log::warn!("mf: {cause}; rebuilding the decoder on a new device");
        // SAFETY: lets go of the transform the activation object made, so
        // the next activation makes a new one.
        let _ = unsafe { activate.ShutdownObject() };
        let mut fresh = match Self::new(self.api, &activate, &track, subtype) {
            Ok(fresh) => fresh,
            Err(e) => {
                log::warn!("mf: the decoder could not be rebuilt: {e}");
                self.origin = Some((activate, track, subtype));
                return Err(cause);
            }
        };
        fresh.seek_floor = self.seek_floor;
        fresh.rebuilds = self.rebuilds + 1;
        fresh.pictures = self.pictures;
        fresh.test_loss_after = None;
        fresh.await_keyframe = true;
        fresh.pending_cpu = std::mem::take(&mut self.pending_cpu);
        fresh.sync_fallback = std::mem::take(&mut self.sync_fallback);
        *self = fresh;
        Ok(())
    }

    fn picture_color(&self, out: &OutputFormat) -> bitstream::PictureColor {
        let guess = if out.aperture.3 <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        };
        // The stream's own words over what the decoder makes of them.
        let said = ColorSignal {
            hdr_metadata: self.light.metadata.merge_fallback(&out.signal.hdr_metadata),
            ..out.signal
        };
        let color = said.or(&self.track_signal).resolve(guess);
        if self.dolby_vision_p5 {
            color.dolby_vision_ipt()
        } else {
            color
        }
    }
}

impl MfApi {
    /// The Direct3D 11 device shared with the presenter (video-capable
    /// and multithread-protected where the adapter allows) and a DXGI
    /// device manager around it, for DXVA decoding.
    fn dxva_manager(
        &self,
    ) -> std::result::Result<(Arc<SharedDevice>, IMFDXGIDeviceManager), String> {
        let create = self
            .create_dxgi_device_manager
            .ok_or("MFCreateDXGIDeviceManager is not available")?;
        let device = d3d11_windows::shared_device()?;
        // SAFETY: plain COM calls; out values owned.
        unsafe {
            let mut token = 0u32;
            let mut raw = std::ptr::null_mut();
            create(&mut token, &mut raw)
                .ok()
                .map_err(|e| format!("MFCreateDXGIDeviceManager: {e}"))?;
            if raw.is_null() {
                return Err("MFCreateDXGIDeviceManager returned nothing".into());
            }
            let manager = IMFDXGIDeviceManager::from_raw(raw);
            manager
                .ResetDevice(&device.device, token)
                .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice: {e}"))?;
            Ok((device, manager))
        }
    }
}

/// Where [`MfVideoDecoder::pull`] puts the pictures.
/// What one `ProcessOutput` came to.
enum Step {
    /// Output taken: one picture into the sink, or none (before the seek
    /// floor, or a call that returned no sample).
    Out(usize),
    /// Nothing until more input.
    NeedInput,
    /// A new output type was set: call again.
    Again,
}

enum Sink<'a> {
    /// Copied to system memory.
    Cpu(&'a mut Vec<VideoFrame>),
    /// Left on the GPU.
    Textures(&'a mut Vec<ZeroCopyFrame>),
}

/// What [`MfVideoDecoder::texture_from`] made of an output sample.
enum Textured {
    Frame(Box<ZeroCopyFrame>),
    BeforeFloor,
    /// The sample (to be copied instead) and why it is no texture.
    NotATexture(IMFSample, &'static str),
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
            ..Default::default()
        }
    }
}

/// Whether the stream is (or is likely) 10-bit: HDR / BT.2020 signalling,
/// Dolby Vision Profile 5, or a 10-bit configuration record.
fn wants_10bit(track: &VideoTrackInfo) -> bool {
    if track.dolby_vision_ipt()
        || matches!(
            track.transfer,
            Some(TransferFunction::Pq | TransferFunction::Hlg)
        )
        || track.color_space == Some(ColorSpace::Bt2020)
    {
        return true;
    }
    match track.codec {
        VideoCodec::Hevc => TrackUnits::of(track).is_ok_and(|units| units.ten_bit),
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

impl Drop for MfVideoDecoder {
    /// Shuts the MFT down (the activation object owns it; a decoder handed
    /// over to after a device loss or a failure took the activation along
    /// and leaves `origin` empty here).
    fn drop(&mut self) {
        let Some((activate, _, _)) = self.origin.take() else {
            return;
        };
        ensure_com();
        // SAFETY: COM calls on the live transform and its activation object;
        // decoder textures still held keep their own references.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = activate.ShutdownObject();
        }
    }
}

impl VideoDecoder for MfVideoDecoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        let mut frames = std::mem::take(&mut self.pending_cpu);
        self.decode_into(packet, &mut Sink::Cpu(&mut frames))?;
        Ok(frames)
    }

    fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if !self.textures_now() {
            return Ok(None);
        }
        let mut frames = Vec::new();
        self.decode_into(packet, &mut Sink::Textures(&mut frames))?;
        Ok(Some(frames))
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut frames = std::mem::take(&mut self.pending_cpu);
        self.drain_into(&mut Sink::Cpu(&mut frames))?;
        Ok(frames)
    }

    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if !self.textures_now() {
            return Ok(None);
        }
        let mut frames = Vec::new();
        self.drain_into(&mut Sink::Textures(&mut frames))?;
        Ok(Some(frames))
    }

    fn reset(&mut self) -> Result<()> {
        ensure_com();
        if self.without_driver {
            // Nothing works on the device that is gone; what comes next is for
            // another decoder.
            return Ok(());
        }
        // SAFETY: COM call on the live transform.
        unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) }
            .map_err(|e| hwdec_err("MFT_MESSAGE_COMMAND_FLUSH", e))?;
        // Asynchronous MFTs: the pictures announced before the flush are gone,
        // and asking for one is an error. Input requests stay counted, and a
        // refusal corrects the count. A failure here is the next packet's to
        // report (a lost device stays noted and rebuilds the decoder then).
        loop {
            match self.next_event(Duration::ZERO) {
                Ok(Some(kind)) if kind == METransformNeedInput.0 => self.need_input += 1,
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    log::debug!("mf: events after a flush: {e}");
                    break;
                }
            }
        }
        // SAFETY: as above.
        let _ = unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        };
        self.drained = false;
        self.restarted = false;
        self.discontinuity = true;
        self.send_headers = true;
        self.keyframe_seen = false;
        self.pending_cpu.clear();
        Ok(())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn restarted(&mut self) -> bool {
        std::mem::take(&mut self.restarted)
    }

    /// Without a graphics driver there is nothing to decode with.
    fn held_retry(&self) -> Option<Duration> {
        self.without_driver.then_some(DRIVER_WAIT)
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
