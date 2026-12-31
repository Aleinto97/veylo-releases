//! Hardware video decoding, one backend per OS behind [`create_video_decoder`]
//! and [`probe`]:
//!
//! * Linux: VA-API through a DRM render node, with libva loaded at run time
//!   (no build-time C dependency). H.264, HEVC (Main / Main10), VP9
//!   (profiles 0 / 2) and AV1 (Main, 8 / 10-bit) decode to NV12 / P010,
//!   either copied to system memory or exported as zero-copy DMA-BUFs
//!   ([`crate::VideoDecoder::decode_dmabuf`]).
//! * macOS: VideoToolbox ([`videotoolbox`]).
//! * Windows: Media Foundation / D3D11 ([`mf`]).
//! * Android: MediaCodec ([`mediacodec`]).
//! * LG televisions (feature `webos`): the system's media pipeline
//!   (`starfish`), picture and sound, on a layer under the interface.

#[cfg(target_os = "linux")]
pub(crate) mod dmabuf;
#[cfg(target_os = "linux")]
mod ffi;
#[cfg(target_os = "linux")]
mod readback;
#[cfg(target_os = "linux")]
mod vaapi;
#[cfg(target_os = "linux")]
mod vaapi_av1;
#[cfg(target_os = "linux")]
mod vaapi_hevc;
#[cfg(target_os = "linux")]
mod vaapi_vp9;
#[cfg(target_os = "linux")]
mod zerocopy;

#[cfg(target_os = "android")]
pub mod android_image;
#[cfg(windows)]
pub mod d3d11_windows;
/// Direct-to-display output (MediaCodec into the display's window): policy
/// and bookkeeping, no FFI (tested on every host).
pub mod direct_output;
/// Decoded `CVPixelBuffer`s handed on without a copy (macOS).
#[cfg(any(target_os = "macos", test))]
mod field_pairs;
#[cfg(windows)]
mod foundation;
#[cfg(target_os = "android")]
pub mod mediacodec;
#[cfg(windows)]
pub mod mf;
#[cfg(target_os = "macos")]
pub mod pixel_buffer_macos;
/// LG televisions (webOS): the system's own pipeline decodes and shows the picture.
#[cfg(feature = "webos")]
pub mod starfish;
/// Bookkeeping and rules of MediaCodec's zero-copy output, no FFI (tested on every host).
#[cfg(any(target_os = "android", test))]
#[path = "mediacodec/surface_out.rs"]
pub(crate) mod surface_out;
/// How many decoder textures the display may hold (Windows D3D11 decode);
/// no OS types, tested on every host.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod texture_hold;
/// macOS output through a system video layer: policy, HDR metadata and
/// buffer bookkeeping, no FFI (tested on every host).
pub mod video_output_macos;
/// (Its helpers are tested on every host; the decoder is macOS only.)
#[cfg(any(target_os = "macos", test))]
pub mod videotoolbox;
/// What `mf` goes by, no OS types (tested on every host).
#[cfg(any(windows, test))]
pub(crate) mod windows_rules;

#[cfg(target_os = "linux")]
pub use vaapi::VaapiH264Decoder;
#[cfg(target_os = "linux")]
pub use vaapi_av1::VaapiAv1Decoder;
#[cfg(target_os = "linux")]
pub use vaapi_hevc::VaapiHevcDecoder;
#[cfg(target_os = "linux")]
pub use vaapi_vp9::VaapiVp9Decoder;

use crate::decoders::DecodeCaps;
#[cfg(target_os = "linux")]
use crate::{DmaBufExport, PixelFormat};
use crate::{PlayerError, Result, VideoCodec, VideoDecoder, VideoTrackInfo};

const fn drm_fourcc(c: &[u8; 4]) -> u32 {
    (c[0] as u32) | (c[1] as u32) << 8 | (c[2] as u32) << 16 | (c[3] as u32) << 24
}

// DRM fourccs (drm_fourcc.h). Plain numbers, defined on every OS so the
// renderer and diagnostics need no per-OS branches.
pub const DRM_FORMAT_NV12: u32 = drm_fourcc(b"NV12");
pub const DRM_FORMAT_P010: u32 = drm_fourcc(b"P010");
pub const DRM_FORMAT_R8: u32 = drm_fourcc(b"R8  ");
pub const DRM_FORMAT_GR88: u32 = drm_fourcc(b"GR88");
pub const DRM_FORMAT_R16: u32 = drm_fourcc(b"R16 ");
pub const DRM_FORMAT_GR1616: u32 = drm_fourcc(b"GR32");

/// What the hardware decoder on this machine offers, whatever the backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwProbe {
    /// `"vaapi"`, `"videotoolbox"`, `"mediafoundation"` or `"mediacodec"`.
    pub backend: &'static str,
    /// Device the backend decodes on (render node, adapter, codec name).
    pub device: String,
    /// Driver / vendor description.
    pub vendor: String,
    /// Backend-specific profile names (e.g. `VAProfileHEVCMain10`).
    pub profiles: Vec<String>,
    /// Codecs with a hardware decoder: a subset of `"h264"`, `"hevc"`,
    /// `"vp9"`, `"av1"`.
    pub codecs: Vec<&'static str>,
    /// Decoded pictures can reach the renderer without a CPU copy.
    pub zero_copy: bool,
}

/// The DRM render node of the graphics card that draws the interface (Linux).
#[cfg(target_os = "linux")]
static DRAWING_CARD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Says which graphics card draws: in a computer with two, films are decoded by the one that can
/// show what it decoded.
#[cfg(target_os = "linux")]
pub fn set_drawing_card(node: Option<String>) {
    if let Some(node) = &node {
        veylo_base::log::info!("hwdec: the interface is drawn by {node}");
    }
    *DRAWING_CARD.lock().unwrap_or_else(|e| e.into_inner()) = node;
}

#[cfg(target_os = "linux")]
pub(crate) fn drawing_card() -> Option<String> {
    DRAWING_CARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Probe this OS's hardware decoder (VA-API, VideoToolbox, Media
/// Foundation or MediaCodec).
pub fn probe() -> Result<HwProbe> {
    #[cfg(target_os = "linux")]
    {
        let info = probe_vaapi()?;
        Ok(HwProbe {
            backend: "vaapi",
            codecs: vaapi_codecs(&info.profiles),
            device: info.device_path,
            vendor: format!(
                "{} (VA-API {}.{})",
                info.vendor, info.major_version, info.minor_version
            ),
            profiles: info.profiles,
            zero_copy: dmabuf::probe(PixelFormat::Nv12, 64, 64).is_ok(),
        })
    }
    #[cfg(target_os = "macos")]
    {
        videotoolbox::probe()
    }
    #[cfg(windows)]
    {
        mf::probe()
    }
    #[cfg(target_os = "android")]
    {
        mediacodec::probe()
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        windows,
        target_os = "android"
    )))]
    {
        Err(PlayerError::HwDec(
            "no hardware decoder backend on this OS".into(),
        ))
    }
}

/// What [`create_video_decoder`] has a hardware decoder for on this machine,
/// and up to which size; the processor's part stays empty. An error where the
/// system has no decoders to ask for.
pub fn decodes() -> Result<DecodeCaps> {
    #[cfg(feature = "webos")]
    if let Some(caps) = starfish::decodes() {
        return Ok(caps);
    }
    #[cfg(target_os = "linux")]
    {
        vaapi::decodes()
    }
    #[cfg(target_os = "macos")]
    {
        Ok(videotoolbox::decodes())
    }
    #[cfg(windows)]
    {
        mf::decodes()
    }
    // Android's list comes from the host: `decoders::from_android`.
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        Err(PlayerError::HwDec(
            "this system's decoders are not asked for here".into(),
        ))
    }
}

/// Codecs a VA-API profile list can decode.
#[cfg(target_os = "linux")]
fn vaapi_codecs(profiles: &[String]) -> Vec<&'static str> {
    [
        ("h264", "VAProfileH264"),
        ("hevc", "VAProfileHEVC"),
        ("vp9", "VAProfileVP9"),
        ("av1", "VAProfileAV1"),
    ]
    .into_iter()
    .filter(|(_, prefix)| profiles.iter().any(|p| p.starts_with(prefix)))
    .map(|(codec, _)| codec)
    .collect()
}

/// Reject a picture in Dolby Vision's own colours
/// ([`VideoTrackInfo::dolby_vision_ipt`]) on anything but HEVC, whose
/// decoders tag the frames [`crate::ColorSpace::DolbyVisionIpt`] so that the
/// renderer reshapes IPT-PQ-c2 to BT.2020 by the metadata beside them: that
/// of AV1 (profile 10.0) is not read. Every other profile carries an HDR10 /
/// SDR / HLG compatible base layer and decodes normally with every codec.
pub fn check_dolby_vision(track: &VideoTrackInfo) -> Result<()> {
    if track.dolby_vision_ipt() && track.codec != VideoCodec::Hevc {
        return Err(PlayerError::UnsupportedCodec(format!(
            "Dolby Vision Profile {} without another picture on {:?} is not supported",
            track.dolby_vision_profile.unwrap_or_default(),
            track.codec
        )));
    }
    Ok(())
}

fn beyond_chips() -> PlayerError {
    PlayerError::UnsupportedCodec("H.264 of a kind no graphics chip has".into())
}

#[cfg(target_os = "linux")]
/// What the VA-API driver on this machine offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaapiProbeInfo {
    pub device_path: String,
    pub vendor: String,
    pub major_version: i32,
    pub minor_version: i32,
    /// Supported `VAProfile` names, e.g. `VAProfileH264High`.
    pub profiles: Vec<String>,
}

#[cfg(target_os = "linux")]
/// Open the first usable render node and report the driver's capabilities.
pub fn probe_vaapi() -> Result<VaapiProbeInfo> {
    vaapi::probe()
}

#[cfg(target_os = "linux")]
/// Check zero-copy support: create a bare 1280x720 NV12 surface on the
/// render node and export it with `vaExportSurfaceHandle` (DRM PRIME 2,
/// read-only, separate layers, falling back to composed layers). The
/// returned [`DmaBufExport`] owns the exported dma-buf fd.
pub fn probe_vaapi_dmabuf() -> Result<DmaBufExport> {
    probe_vaapi_dmabuf_with(PixelFormat::Nv12, 1280, 720)
}

#[cfg(target_os = "linux")]
/// Like [`probe_vaapi_dmabuf`] for an NV12 or P010 surface of the given size.
pub fn probe_vaapi_dmabuf_with(
    format: PixelFormat,
    width: u32,
    height: u32,
) -> Result<DmaBufExport> {
    dmabuf::probe(format, width, height)
}

/// Create a hardware decoder for `track` on this OS's backend.
///
/// Dolby Vision Profile 5 (HEVC, no backward-compatible base layer)
/// decodes its 10-bit base layer and tags every picture
/// [`crate::ColorSpace::DolbyVisionIpt`] / PQ / full range, for the
/// renderer's IPT-PQ-c2 → BT.2020 path; profiles 7 and 8 decode their
/// HDR10 / SDR / HLG base layer normally. Profile 5 on any other codec is
/// refused with [`PlayerError::UnsupportedCodec`] before any backend work, and
/// so are H.264 of a kind no chip has and pictures of green, blue and red,
/// which a chip that takes them would hand on for luma and chroma.
pub fn create_video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    check_dolby_vision(track)?;
    if track.codec == VideoCodec::H264 {
        use crate::bitstream::h264;
        let units = crate::bitstream::TrackUnits::of(track).unwrap_or_default();
        if h264::any_parameters(&units.nals, h264::beyond_chips) {
            return Err(beyond_chips());
        }
        #[cfg(target_os = "macos")]
        if h264::any_parameters(&units.nals, h264::weighs_fields_by_nearness) {
            let what = "interlaced H.264 that Apple's decoder weighs wrongly";
            return Err(PlayerError::UnsupportedCodec(what.into()));
        }
    }
    if crate::bitstream::ColorSignal::of_track(track).rgb {
        let what = "pictures of green, blue and red are for our own decoders";
        return Err(PlayerError::UnsupportedCodec(what.into()));
    }
    #[cfg(feature = "webos")]
    if let Some(dec) = starfish::create_video_decoder(track).map_or_else(
        // Off a television (the interface run on a computer) VA-API goes on.
        |e| {
            veylo_base::log::info!("{e}");
            (cfg!(target_abi = "eabi")).then_some(Err(e))
        },
        |dec| Some(Ok(dec)),
    ) {
        return dec;
    }
    #[cfg(target_os = "linux")]
    {
        match track.codec {
            VideoCodec::H264 => Ok(Box::new(VaapiH264Decoder::new(track)?)),
            VideoCodec::Hevc => Ok(Box::new(VaapiHevcDecoder::new(track)?)),
            VideoCodec::Vp9 => Ok(Box::new(VaapiVp9Decoder::new(track)?)),
            VideoCodec::Av1 => Ok(Box::new(VaapiAv1Decoder::new(track)?)),
            ref other => Err(PlayerError::UnsupportedCodec(format!(
                "no hardware decoder for {other:?}"
            ))),
        }
    }
    #[cfg(target_os = "macos")]
    {
        videotoolbox::create_video_decoder(track)
    }
    #[cfg(windows)]
    {
        mf::create_video_decoder(track)
    }
    #[cfg(target_os = "android")]
    {
        mediacodec::create_video_decoder(track)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        windows,
        target_os = "android"
    )))]
    {
        Err(PlayerError::UnsupportedCodec(format!(
            "no hardware decoder for {:?} on this OS",
            track.codec
        )))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[cfg(test)]
mod portable_tests {
    use super::*;

    fn track(codec: VideoCodec, dv: Option<u8>) -> VideoTrackInfo {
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
            dolby_vision_profile: dv,
            dolby_vision_base: None,
        }
    }

    #[test]
    fn dolby_vision_profile_5_is_hevc_only() {
        assert!(check_dolby_vision(&track(VideoCodec::Hevc, Some(5))).is_ok());
        for codec in [VideoCodec::H264, VideoCodec::Av1, VideoCodec::Vp9] {
            match check_dolby_vision(&track(codec.clone(), Some(5))) {
                Err(PlayerError::UnsupportedCodec(msg)) => {
                    assert!(msg.contains("Dolby Vision Profile 5"), "{msg}")
                }
                other => panic!("{codec:?}: {other:?}"),
            }
            assert!(check_dolby_vision(&track(codec.clone(), Some(8))).is_ok());
            assert!(check_dolby_vision(&track(codec, None)).is_ok());
        }
    }

    /// What drivers would take and show as garbage never gets to one.
    #[test]
    fn what_no_chip_has_is_not_offered_to_one() {
        let clips = [
            &include_bytes!("../swdec/h264/clips/groups.mkv")[..],
            &include_bytes!("../swdec/h264/clips/plain.mkv")[..],
            &include_bytes!("../swdec/h264/clips/switch.mkv")[..],
        ];
        for clip in clips {
            let film = crate::demux::open_reader(Box::new(std::io::Cursor::new(clip))).unwrap();
            let track = film.info().video.clone().unwrap();
            match create_video_decoder(&track) {
                Err(PlayerError::UnsupportedCodec(why)) => {
                    assert!(why.contains("no graphics chip"), "{why}");
                }
                Err(other) => panic!("{other}"),
                Ok(decoder) => panic!("{} took it", decoder.name()),
            }
        }
    }

    /// AV1 in Dolby Vision whose record says that nothing else shows it.
    #[test]
    fn dolby_vision_without_another_picture_is_refused_on_av1() {
        let record = |base: u8| [1, 0, 10 << 1, (9 << 3) | 0b101, base << 4];
        for (base, fine) in [(0, false), (1, true), (4, true)] {
            let mut t = track(VideoCodec::Av1, crate::demux::dovi_profile(&record(base)));
            t.dolby_vision_base = crate::demux::dovi_base(&record(base));
            assert_eq!(t.dolby_vision_profile, Some(10));
            assert_eq!(check_dolby_vision(&t).is_ok(), fine, "10.{base}");
            assert_eq!(t.dolby_vision_ipt(), !fine);
        }
        // A manifest that names the profile alone: taken at its word.
        assert!(check_dolby_vision(&track(VideoCodec::Av1, Some(10))).is_ok());
        // Stereo HEVC goes the way of profile 5.
        let mut t = track(VideoCodec::Hevc, Some(20));
        t.dolby_vision_base = Some(0);
        assert!(t.dolby_vision_ipt() && check_dolby_vision(&t).is_ok());
    }

    #[test]
    fn drm_fourccs_match_drm_fourcc_h() {
        assert_eq!(DRM_FORMAT_NV12, 0x3231_564e);
        assert_eq!(DRM_FORMAT_P010, 0x3031_3050);
        assert_eq!(DRM_FORMAT_R8, 0x2020_3852);
        assert_eq!(DRM_FORMAT_GR88, 0x3838_5247);
        assert_eq!(DRM_FORMAT_R16, 0x2036_3152);
        assert_eq!(DRM_FORMAT_GR1616, 0x3233_5247);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vaapi_profiles_map_to_codecs() {
        let profiles: Vec<String> = [
            "VAProfileH264High",
            "VAProfileHEVCMain10",
            "VAProfileVP9Profile0",
            "VAProfileJPEGBaseline",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(vaapi_codecs(&profiles), vec!["h264", "hevc", "vp9"]);
        assert!(vaapi_codecs(&[]).is_empty());
    }
}
