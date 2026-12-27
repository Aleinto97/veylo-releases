//! VA-API (libva, DRM render node) HEVC / H.265 decoding: Main (8-bit,
//! read back as NV12) and Main10 (10-bit, read back as P010 with 16-bit
//! little-endian samples). The bitstream is parsed in Rust
//! ([`crate::bitstream::hevc`], [`crate::bitstream::hevc_dpb`]) and handed
//! to the driver as VA picture, IQ matrix, slice parameter and slice data
//! buffers; decoded surfaces come back in presentation order.

#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::ffi::{c_int, c_uint, c_void};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::ffi::{self, *};
use super::vaapi::{
    copy_plane, hw_err, Display, Readback, ReadbackTrial, SeekFloor, SLICE_HEADER_PREFIX,
};
use super::zerocopy::{self, Decoded, ExportInfo, ExportSupport, ZeroCopy, OUTPUT_HOLD};
use crate::bitstream::hevc::{
    is_slice, is_sub_layer_non_ref, sei_dynamic_hdr_metadata, sei_hdr_metadata, HevcNalHeader,
    HvccConfig, ParsedNal, Pps, SliceSegmentHeader, Sps, Vps, NAL_AUD, NAL_EOB, NAL_EOS, NAL_PPS,
    NAL_PREFIX_SEI, NAL_SPS, NAL_SUFFIX_SEI, NAL_VPS,
};
use crate::bitstream::hevc_dpb::{CurrentPicture, HevcDpb, HevcPicture, Reference, RpsCurr};
use crate::bitstream::{self, ColorSignal, PictureColor};
use crate::{
    ColorRange, ColorSpace, HdrMetadata, Packet, PixelFormat, PlayerError, Result,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo, ZeroCopyFrame,
};

/// Shared with every backend: see [`super::check_dolby_vision`].
pub(super) use super::check_dolby_vision;

/// Colour of a Dolby Vision Profile 5 picture: full-range IPT-PQ-c2,
/// whatever the VUI says (Profile 5 streams usually signal "unspecified"
/// or a BT.2020 matrix that does not describe the samples).
pub(super) fn dolby_vision_ipt_color(mut color: PictureColor) -> PictureColor {
    color.color_space = ColorSpace::DolbyVisionIpt;
    color.transfer = TransferFunction::Pq;
    color.color_range = ColorRange::Full;
    color
}

/// Largest HEVC picture (sum of its slice NAL units) sent to Apple AVD.
///
/// The M1 AVD (`v4l2-request` VA driver over the `avd` kernel driver) maps
/// a picture's slice data through a 4 MiB (4_194_304 B) DART IOVA window.
/// A bigger picture faults the IOMMU (`apple-dart ... NO PTE FOR IOVA` on
/// `/dev/video11`), the firmware times out after 2 s, the decoder resets,
/// and repeated faults lock every AVD client out for ~52 s. Pictures of
/// 3.73 MB decode cleanly; more slices per picture do not help (AVD
/// decodes whole frames). Pictures over this margin are never submitted.
const AVD_MAX_HEVC_SLICE_BYTES: usize = 3_900_000;

/// Prefix of the error for an over-sized picture on Apple AVD; the engine
/// switches to software decoding on it right away.
const AVD_BITSTREAM_LIMIT: &str = "avd-bitstream-limit";

/// Whether a VA vendor string names Apple's AVD behind the `v4l2-request`
/// driver (e.g. `v4l2-request (omarchy-m1-video 1.3.r11)`). Other
/// `v4l2-request` decoders (Rockchip, Allwinner) and Intel / AMD / Mesa
/// drivers do not have the 4 MiB limit.
fn is_apple_avd_vendor(vendor: &str) -> bool {
    let v = vendor.to_ascii_lowercase();
    let request = ["v4l2-request", "v4l2_request", "v4l2request"]
        .iter()
        .any(|k| v.contains(k));
    request
        && ["avd", "apple", "omarchy-m1", "m1-video"]
            .iter()
            .any(|k| v.contains(k))
}

/// `Err` (without touching VA-API) when Apple AVD would fault on a picture
/// with `slice_bytes` of slice data.
fn check_avd_slice_budget(is_apple_avd: bool, slice_bytes: usize) -> Result<()> {
    if is_apple_avd && slice_bytes > AVD_MAX_HEVC_SLICE_BYTES {
        return Err(hw_err(format!(
            "{AVD_BITSTREAM_LIMIT}: HEVC frame slice data ({slice_bytes} B) exceeds \
             Apple AVD 4 MiB limit"
        )));
    }
    Ok(())
}

/// Smallest picture (luma samples) whose 10-bit CPU readback is too slow
/// on Apple AVD: 3840x1600 (UHD scope). Measured on M1 Asahi Linux,
/// 3840x2160 Main10 takes ~103 ms (`vaDeriveImage`) / ~106 ms
/// (`vaGetImage`) a frame against a 41.7 ms budget at 24 fps.
const AVD_SLOW_READBACK_MIN_PIXELS: u64 = 3840 * 1600;

/// Whether Apple AVD's CPU readback is known to be too slow for a stream
/// of `shape` (`(bit_depth, width, height)` from a parsed SPS): only a
/// positively identified AVD with a known >= 10-bit stream of at least
/// [`AVD_SLOW_READBACK_MIN_PIXELS`]. An unknown shape, 8-bit, smaller
/// pictures and other drivers stay on hardware.
fn avd_cpu_readback_too_slow(is_apple_avd: bool, shape: Option<(u32, u32, u32)>) -> bool {
    let Some((bit_depth, width, height)) = shape else {
        return false;
    };
    is_apple_avd
        && bit_depth >= 10
        && u64::from(width) * u64::from(height) >= AVD_SLOW_READBACK_MIN_PIXELS
}

/// `(bit_depth, width, height)` the stream is known to have: the active
/// session's, else the parsed SPSs' when they all agree. `None` when
/// nothing is parsed yet or the SPSs disagree.
fn known_stream_shape<'a>(
    session: Option<(u32, u32, u32)>,
    sps: impl IntoIterator<Item = &'a Sps>,
) -> Option<(u32, u32, u32)> {
    if session.is_some() {
        return session;
    }
    let mut shape = None;
    for s in sps {
        let this = (s.bit_depth_luma(), s.cropped_width(), s.cropped_height());
        match shape {
            None => shape = Some(this),
            Some(seen) if seen != this => return None,
            Some(_) => {}
        }
    }
    shape
}

/// VA objects sized for one SPS configuration.
struct Session {
    profile: VAProfile,
    /// `VA_FOURCC_NV12` or `VA_FOURCC_P010`.
    fourcc: u32,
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

impl Session {
    fn bytes_per_sample(&self) -> usize {
        if self.fourcc == VA_FOURCC_P010 {
            2
        } else {
            1
        }
    }

    fn pixel_format(&self) -> PixelFormat {
        if self.fourcc == VA_FOURCC_P010 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionKey {
    profile_idc: u8,
    bit_depth: u32,
    width: u32,
    height: u32,
    dpb_pictures: usize,
    crop: (u32, u32, u32, u32),
}

impl SessionKey {
    fn of(sps: &Sps) -> Self {
        Self {
            profile_idc: sps.profile_tier_level.general_profile_idc,
            bit_depth: sps.bit_depth_luma(),
            width: sps.coded_width(),
            height: sps.coded_height(),
            dpb_pictures: sps.max_dec_pic_buffering(),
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
    header: SliceSegmentHeader,
    /// Raw NAL unit (2 header bytes + EBSP), as VA-API slice data.
    data: Vec<u8>,
    /// Emulation-prevention bytes inside the slice segment header.
    header_epb: usize,
    ref_lists: [Vec<Option<HevcPicture>>; 2],
}

struct PendingPicture {
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    /// `None` while skipping (waiting for an IRAP, or an undecodable RASL).
    cur: Option<CurrentPicture>,
    pts_secs: f64,
    slices: Vec<PendingSlice>,
    /// Latest independent slice segment header (for dependent segments).
    last_independent: Option<SliceSegmentHeader>,
    skip: bool,
}

/// Hardware HEVC decoder over VA-API (Main and Main10).
pub struct VaapiHevcDecoder {
    session: Option<Session>,
    /// The session's image for `vaGetImage`, created on first use and
    /// reused for every frame until the session changes.
    image: Option<VAImage>,
    /// The CPU readback path in use (the one decided, or tried last).
    readback: Readback,
    /// Picks between the paths on each session's first frames read back.
    trial: ReadbackTrial,
    /// `vaDeriveImage` read a frame back in this session, so it can take
    /// over if `vaGetImage` fails.
    derive_works: bool,
    /// `vaGetImage` was forced (test hook): kept across sessions.
    forced_copy: bool,
    name: String,
    /// 0 = Annex B input, otherwise the `hvcC` length-prefix size.
    nal_length_size: u8,
    vps: HashMap<u8, Vps>,
    sps: HashMap<u32, Arc<Sps>>,
    pps_raw: HashMap<u32, Vec<u8>>,
    /// Parsed PPS, shared with the pictures that use it (no deep copy
    /// per slice or picture).
    pps_cache: HashMap<u32, Arc<Pps>>,
    dpb: HevcDpb,
    current: Option<PendingPicture>,
    /// Skip pictures until an IRAP picture (start / after a seek).
    need_keyframe: bool,
    /// Seek-floor hint: pre-floor non-reference pictures are skipped and
    /// pre-floor output is not synced or exported.
    seek: SeekFloor,
    /// Last output picture withheld by the seek floor, while its surface
    /// is untouched: shown at end of stream if nothing newer comes.
    seek_held: Option<HevcPicture>,
    available_profiles: Vec<VAProfile>,
    /// Container-level colour, HDR metadata, aspect ratio and rotation:
    /// the fallback for everything the bitstream does not signal.
    track_signal: ColorSignal,
    /// Static HDR metadata from prefix / suffix SEI (MDCV, CLL), newest
    /// message per field.
    sei_hdr: HdrMetadata,
    /// [`Self::sei_hdr`] when the picture in each surface was decoded: it
    /// is output later, when the next scene's peak may be in force.
    picture_hdr: HashMap<VASurfaceID, HdrMetadata>,
    /// True once static CTA-861.3 `content_light_level_info` provided `max_cll`,
    /// so per-scene HDR10+ peaks only populate `max_cll` when static CLL is absent.
    has_static_max_cll: bool,
    /// Dolby Vision Profile 5: every picture is IPT-PQ-c2.
    dolby_vision_ipt: bool,
    /// Apple AVD: pictures over [`AVD_MAX_HEVC_SLICE_BYTES`] are refused.
    is_apple_avd: bool,
    /// Reused VA buffer-ID list in `submit` (avoids per-frame allocations).
    buffer_scratch: Vec<VABufferID>,
    zc: ZeroCopy,
    display: Display,
}

// SAFETY: the VA display and all VA objects are only touched through
// `&mut self`, so the decoder moves between threads but is never shared.
unsafe impl Send for VaapiHevcDecoder {}

impl VaapiHevcDecoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        if track.codec != VideoCodec::Hevc {
            return Err(PlayerError::UnsupportedCodec(format!(
                "VA-API HEVC decoder got {:?}",
                track.codec
            )));
        }
        check_dolby_vision(track)?;
        let display = Display::open()?;
        let mut available_profiles = Vec::new();
        for p in display.profiles()? {
            if matches!(p, VAProfileHEVCMain | VAProfileHEVCMain10)
                && display.entrypoints(p)?.contains(&VAEntrypointVLD)
            {
                available_profiles.push(p);
            }
        }
        if available_profiles.is_empty() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} ({}) offers no HEVC VLD decoding",
                display.device_path,
                display.vendor()
            )));
        }
        let vendor = display.vendor();
        let is_apple_avd = is_apple_avd_vendor(&vendor);
        if is_apple_avd {
            log::debug!(
                "Apple AVD: HEVC pictures over {AVD_MAX_HEVC_SLICE_BYTES} B go to software"
            );
        }
        let zc = ZeroCopy::on(&display.device_path);
        let name = format!("vaapi-hevc ({}, {vendor})", display.device_path);
        let mut dec = Self {
            session: None,
            image: None,
            readback: Readback::Derive,
            trial: ReadbackTrial::default(),
            derive_works: false,
            forced_copy: false,
            name,
            nal_length_size: 0,
            vps: HashMap::new(),
            sps: HashMap::new(),
            pps_raw: HashMap::new(),
            pps_cache: HashMap::new(),
            dpb: HevcDpb::new(),
            current: None,
            need_keyframe: true,
            seek: SeekFloor::default(),
            seek_held: None,
            available_profiles,
            track_signal: ColorSignal::from_track(track),
            dolby_vision_ipt: track.dolby_vision_profile == Some(5),
            sei_hdr: HdrMetadata::default(),
            picture_hdr: HashMap::new(),
            has_static_max_cll: false,
            is_apple_avd,
            buffer_scratch: Vec::new(),
            zc,
            display,
        };
        let extra = &track.extra_data;
        if bitstream::looks_like_annexb(extra) {
            // Some Matroska muxers store Annex B parameter sets instead of hvcC.
            for nal in bitstream::split_annexb_nals(extra) {
                dec.handle_sei(nal);
                if let Err(e) = dec.handle_parameter_set(nal) {
                    log::warn!("HEVC extradata parameter set ignored: {e}");
                }
            }
            if (1..=4).contains(&track.nal_length_size) && track.nal_length_size != 3 {
                dec.nal_length_size = track.nal_length_size;
            }
        } else if !extra.is_empty() {
            let cfg = HvccConfig::parse(extra)?;
            dec.nal_length_size = cfg.nal_length_size;
            for nal in cfg.parameter_sets() {
                if let Err(e) = dec.handle_parameter_set(&nal) {
                    log::warn!("hvcC parameter set ignored: {e}");
                }
            }
            // Declarative SEI arrays (HDR10 mastering display / light level).
            for array in &cfg.arrays {
                if matches!(array.nal_unit_type, NAL_PREFIX_SEI | NAL_SUFFIX_SEI) {
                    for nal in &array.nalus {
                        dec.handle_sei(nal);
                    }
                }
            }
        } else if (1..=4).contains(&track.nal_length_size) && track.nal_length_size != 3 {
            dec.nal_length_size = track.nal_length_size;
        }
        Ok(dec)
    }

    fn api(&self) -> &VaApi {
        &self.display.api
    }

    fn dpy(&self) -> VADisplay {
        self.display.dpy
    }

    fn split<'a>(&self, data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        if self.nal_length_size == 0 {
            return Ok(bitstream::split_annexb_nals(data));
        }
        match bitstream::split_avcc_nals(data, self.nal_length_size) {
            Ok(n) => Ok(n),
            Err(_) if bitstream::looks_like_annexb(data) => Ok(bitstream::split_annexb_nals(data)),
            Err(e) => Err(e),
        }
    }

    fn handle_parameter_set(&mut self, raw: &[u8]) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        if nal.header.nuh_layer_id != 0 {
            return Ok(());
        }
        match nal.header.nal_unit_type {
            NAL_VPS => {
                let vps = Vps::parse(&nal.rbsp)?;
                self.vps.insert(vps.vps_video_parameter_set_id, vps);
            }
            NAL_SPS => {
                let sps = Sps::parse(&nal.rbsp)?;
                self.sps.insert(sps.sps_seq_parameter_set_id, Arc::new(sps));
                self.pps_cache.clear();
            }
            NAL_PPS => {
                let (pps_id, _) = Pps::peek_ids(&nal.rbsp)?;
                if pps_id > 63 {
                    return Err(PlayerError::Bitstream(
                        "pps_pic_parameter_set_id out of range".into(),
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
            if let Some(sps) = self.sps.get(&pps.pps_seq_parameter_set_id) {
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

    /// VA profile and (RT format, image fourcc) for `sps`.
    fn choose_profile(&self, sps: &Sps) -> Result<(VAProfile, c_uint, u32)> {
        if sps.chroma_format_idc != 1 || sps.separate_colour_plane_flag {
            return Err(PlayerError::UnsupportedCodec(format!(
                "HEVC chroma_format_idc {} (only 4:2:0 is supported)",
                sps.chroma_format_idc
            )));
        }
        if sps.bit_depth_luma() != sps.bit_depth_chroma() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "HEVC with {}-bit luma and {}-bit chroma",
                sps.bit_depth_luma(),
                sps.bit_depth_chroma()
            )));
        }
        let ptl = &sps.profile_tier_level;
        let rext_tools = sps.extended_precision_processing_flag
            || sps.implicit_rdpcm_enabled_flag
            || sps.explicit_rdpcm_enabled_flag
            || sps.transform_skip_rotation_enabled_flag
            || sps.transform_skip_context_enabled_flag
            || sps.persistent_rice_adaptation_enabled_flag
            || sps.cabac_bypass_alignment_enabled_flag
            || sps.high_precision_offsets_enabled_flag
            || sps.intra_smoothing_disabled_flag;
        if rext_tools || !(1..=3).contains(&ptl.general_profile_idc) && !ptl.is_profile(2) {
            return Err(PlayerError::UnsupportedCodec(format!(
                "HEVC profile_idc {} (only Main / Main 10 are supported)",
                ptl.general_profile_idc
            )));
        }
        let wanted: &[(VAProfile, c_uint, u32)] = match sps.bit_depth_luma() {
            8 => &[
                (VAProfileHEVCMain, VA_RT_FORMAT_YUV420, VA_FOURCC_NV12),
                (VAProfileHEVCMain10, VA_RT_FORMAT_YUV420, VA_FOURCC_NV12),
            ],
            10 => &[(VAProfileHEVCMain10, VA_RT_FORMAT_YUV420_10, VA_FOURCC_P010)],
            d => {
                return Err(PlayerError::UnsupportedCodec(format!(
                    "HEVC {d}-bit decoding (8-bit NV12 and 10-bit P010 are supported)"
                )))
            }
        };
        wanted
            .iter()
            .copied()
            .find(|(p, _, _)| self.available_profiles.contains(p))
            .ok_or_else(|| {
                PlayerError::UnsupportedCodec(format!(
                    "{}-bit HEVC has no matching VA profile on {}",
                    sps.bit_depth_luma(),
                    self.display.device_path
                ))
            })
    }

    fn destroy_session(&mut self) {
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            if let Some(img) = self.image.take() {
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
        // A new session (size, bit depth, fourcc) can favour the other
        // path: time both again on its first frames.
        self.derive_works = false;
        if !self.forced_copy {
            self.trial = ReadbackTrial::default();
            self.readback = Readback::Derive;
        }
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
            self.dpb.clear();
        }
        self.destroy_session();
        let (profile, rt_format, fourcc) = self.choose_profile(sps)?;
        let (w, h) = (sps.coded_width(), sps.coded_height());
        // DPB (current picture included) + two spares, plus OUTPUT_HOLD for
        // exported frames still alive (their surfaces are leased). 4K P010
        // is ~46 MiB a surface, so this stays well under 20.
        let count = ((sps.max_dec_pic_buffering() + 2).min(18) + OUTPUT_HOLD) as c_uint;
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            let mut attrib = VAConfigAttrib {
                type_: VAConfigAttribRTFormat,
                value: rt_format,
            };
            let mut config = VA_INVALID_ID;
            self.display.check(
                (api.vaCreateConfig)(dpy, profile, VAEntrypointVLD, &mut attrib, 1, &mut config),
                "vaCreateConfig",
            )?;
            let mut surfaces = vec![VA_INVALID_SURFACE; count as usize];
            let status = (api.vaCreateSurfaces)(
                dpy,
                rt_format,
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
                "VA-API HEVC session: {} {}-bit {}x{} (coded {w}x{h}), {count} surfaces on {}",
                profile_name(profile),
                sps.bit_depth_luma(),
                sps.cropped_width(),
                sps.cropped_height(),
                self.display.device_path
            );
            self.session = Some(Session {
                profile,
                fourcc,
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
        // Only the slice segment header is parsed: unescape a prefix, and
        // the whole unit only when the header runs past it.
        let mut nal = ParsedNal::new_prefix(raw, SLICE_HEADER_PREFIX)?;
        let t = nal.header.nal_unit_type;
        let (first, pps_id) = SliceSegmentHeader::peek_pps_id(&nal.rbsp, t)?;
        let (sps, pps) = match self.lookup_pps(pps_id) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("dropping slice: {e}");
                return Ok(());
            }
        };
        let prev = if first {
            None
        } else {
            self.current
                .as_ref()
                .and_then(|p| p.last_independent.as_ref())
        };
        let sh = match SliceSegmentHeader::parse(&nal.rbsp, &nal.header, &sps, &pps, prev) {
            Err(_) if nal.is_prefix() => {
                nal = ParsedNal::new(raw)?;
                SliceSegmentHeader::parse(&nal.rbsp, &nal.header, &sps, &pps, prev)?
            }
            r => r?,
        };

        if first || self.current.is_none() {
            self.finish_picture(frames)?;
            self.start_picture(&sps, &pps, &sh, pts_secs, frames)?;
        }
        let Some(pic) = self.current.as_mut() else {
            return Ok(());
        };
        if !sh.dependent_slice_segment_flag {
            pic.last_independent = Some(sh.clone());
        }
        if pic.skip {
            return Ok(());
        }
        let Some(cur) = pic.cur.as_ref() else {
            return Ok(());
        };
        let ref_lists = self.dpb.ref_pic_lists(cur, &sh)?;
        if ref_lists.iter().flatten().any(|e| e.is_none()) {
            log::debug!("skipping picture POC {} with missing references", cur.poc);
            pic.skip = true;
            return Ok(());
        }
        let header_epb = nal.epb_count_before(sh.header_bit_size / 8);
        pic.slices.push(PendingSlice {
            header: sh,
            data: raw.to_vec(),
            header_epb,
            ref_lists,
        });
        Ok(())
    }

    fn start_picture(
        &mut self,
        sps: &Arc<Sps>,
        pps: &Arc<Pps>,
        sh: &SliceSegmentHeader,
        pts_secs: f64,
        frames: &mut Vec<Decoded>,
    ) -> Result<()> {
        let skipped = |cur| PendingPicture {
            sps: Arc::clone(sps),
            pps: Arc::clone(pps),
            cur,
            pts_secs,
            slices: Vec::new(),
            last_independent: None,
            skip: true,
        };
        if self.need_keyframe && !sh.is_irap() {
            self.current = Some(skipped(None));
            return Ok(());
        }
        if !self.need_keyframe && self.seek.skips_decode(pts_secs) && is_discardable(sps, sh) {
            self.seek.note_skipped_decode();
            self.current = Some(skipped(None));
            return Ok(());
        }
        frames.extend(self.ensure_session(sps)?);
        let (cur, out) = self.dpb.begin_picture(sps, sh)?;
        for p in out {
            self.output(p, frames)?;
        }
        self.need_keyframe = false;
        let Some(cur) = cur else {
            log::debug!("dropping RASL picture of a sequence-starting CRA");
            self.current = Some(skipped(None));
            return Ok(());
        };
        if cur.rps.missing_curr() {
            log::debug!("skipping picture POC {} with missing references", cur.poc);
            self.current = Some(skipped(Some(cur)));
            return Ok(());
        }
        self.current = Some(PendingPicture {
            sps: Arc::clone(sps),
            pps: Arc::clone(pps),
            cur: Some(cur),
            pts_secs,
            slices: Vec::new(),
            last_independent: None,
            skip: false,
        });
        Ok(())
    }

    fn finish_picture(&mut self, frames: &mut Vec<Decoded>) -> Result<()> {
        let Some(pic) = self.current.take() else {
            return Ok(());
        };
        if pic.skip || pic.slices.is_empty() {
            return Ok(());
        }
        let Some(cur) = pic.cur.clone() else {
            return Ok(());
        };
        // Checked before any VA call: an over-sized picture must never
        // reach the kernel driver (see AVD_MAX_HEVC_SLICE_BYTES).
        let slice_bytes: usize = pic.slices.iter().map(|s| s.data.len()).sum();
        if let Err(e) = check_avd_slice_budget(self.is_apple_avd, slice_bytes) {
            // The picture is gone: later ones may not reference it.
            self.dpb.clear();
            self.need_keyframe = true;
            return Err(e);
        }
        let surface = {
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| hw_err("no VA session for picture"))?;
            let dpb = &self.dpb;
            self.zc
                .pick_free(&session.surfaces, |s| dpb.ids_in_use().any(|id| id == s))
                .ok_or_else(|| hw_err("no free VA surface (DPB larger than the surface pool)"))?
        };
        if self.seek_held.as_ref().is_some_and(|h| h.id == surface) {
            self.seek_held = None;
        }
        self.submit(&pic, &cur, surface)?;
        self.picture_hdr.insert(surface, self.sei_hdr);
        let out = self.dpb.end_picture(cur, surface, pic.pts_secs);
        for p in out {
            self.output(p, frames)?;
        }
        Ok(())
    }

    /// Whether a picture output at `pts_secs` is synced and exported (not
    /// discarded as reference-only seek preroll).
    fn should_emit(&self, pts_secs: f64) -> bool {
        self.seek.should_emit(pts_secs)
    }

    /// Output a picture bumped from the DPB, unless the seek floor says
    /// nobody will display it (then skip the sync / export / readback).
    fn output(&mut self, pic: HevcPicture, frames: &mut Vec<Decoded>) -> Result<()> {
        if !self.should_emit(pic.pts_secs) {
            self.seek.note_skipped_export();
            self.seek_held = Some(pic);
            return Ok(());
        }
        self.seek_held = None;
        self.seek.note_emitted(pic.pts_secs);
        frames.push(self.emit(&pic)?);
        Ok(())
    }

    /// `ReferenceFrames[]` for the current picture: every DPB reference,
    /// flagged with its current-picture RPS subset.
    fn reference_frames(&self, cur: &CurrentPicture) -> [VAPictureHEVC; 15] {
        let mut frames = [VAPictureHEVC::INVALID; 15];
        for (slot, p) in frames.iter_mut().zip(self.dpb.references()) {
            let mut flags = if p.reference == Reference::LongTerm {
                VA_PICTURE_HEVC_LONG_TERM_REFERENCE
            } else {
                0
            };
            flags |= match cur.rps.curr_kind(p.id) {
                Some(RpsCurr::StCurrBefore) => VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE,
                Some(RpsCurr::StCurrAfter) => VA_PICTURE_HEVC_RPS_ST_CURR_AFTER,
                Some(RpsCurr::LtCurr) => VA_PICTURE_HEVC_RPS_LT_CURR,
                None => 0,
            };
            *slot = VAPictureHEVC {
                picture_id: p.id,
                pic_order_cnt: p.poc,
                flags,
                va_reserved: [0; 4],
            };
        }
        frames
    }

    fn build_picture_params(
        pic: &PendingPicture,
        cur: &CurrentPicture,
        surface: VASurfaceID,
        reference_frames: [VAPictureHEVC; 15],
    ) -> VAPictureParameterBufferHEVC {
        let (sps, pps) = (&pic.sps, &pic.pps);
        let first = &pic.slices[0].header;
        let mut pp: VAPictureParameterBufferHEVC = ffi::zeroed();
        pp.CurrPic = VAPictureHEVC {
            picture_id: surface,
            pic_order_cnt: cur.poc,
            flags: 0,
            va_reserved: [0; 4],
        };
        pp.ReferenceFrames = reference_frames;
        pp.pic_width_in_luma_samples = sps.pic_width_in_luma_samples as u16;
        pp.pic_height_in_luma_samples = sps.pic_height_in_luma_samples as u16;
        let no_bi_pred = !pic.slices.iter().any(|s| s.header.slice_type.is_b());
        use hevc_pic_bits::*;
        pp.pic_fields = (sps.chroma_format_idc & 3) << CHROMA_FORMAT_IDC
            | (sps.separate_colour_plane_flag as u32) << SEPARATE_COLOUR_PLANE_FLAG
            | (sps.pcm_enabled_flag as u32) << PCM_ENABLED_FLAG
            | (sps.scaling_list_enabled_flag as u32) << SCALING_LIST_ENABLED_FLAG
            | (pps.transform_skip_enabled_flag as u32) << TRANSFORM_SKIP_ENABLED_FLAG
            | (sps.amp_enabled_flag as u32) << AMP_ENABLED_FLAG
            | (sps.strong_intra_smoothing_enabled_flag as u32)
                << STRONG_INTRA_SMOOTHING_ENABLED_FLAG
            | (pps.sign_data_hiding_enabled_flag as u32) << SIGN_DATA_HIDING_ENABLED_FLAG
            | (pps.constrained_intra_pred_flag as u32) << CONSTRAINED_INTRA_PRED_FLAG
            | (pps.cu_qp_delta_enabled_flag as u32) << CU_QP_DELTA_ENABLED_FLAG
            | (pps.weighted_pred_flag as u32) << WEIGHTED_PRED_FLAG
            | (pps.weighted_bipred_flag as u32) << WEIGHTED_BIPRED_FLAG
            | (pps.transquant_bypass_enabled_flag as u32) << TRANSQUANT_BYPASS_ENABLED_FLAG
            | (pps.tiles_enabled_flag as u32) << TILES_ENABLED_FLAG
            | (pps.entropy_coding_sync_enabled_flag as u32) << ENTROPY_CODING_SYNC_ENABLED_FLAG
            | (pps.pps_loop_filter_across_slices_enabled_flag as u32)
                << PPS_LOOP_FILTER_ACROSS_SLICES_ENABLED_FLAG
            | (pps.loop_filter_across_tiles_enabled_flag as u32)
                << LOOP_FILTER_ACROSS_TILES_ENABLED_FLAG
            | (sps.pcm_loop_filter_disabled_flag as u32) << PCM_LOOP_FILTER_DISABLED_FLAG
            | ((sps.max_num_reorder_pics() == 0) as u32) << NO_PIC_REORDERING_FLAG
            | (no_bi_pred as u32) << NO_BI_PRED_FLAG;
        pp.sps_max_dec_pic_buffering_minus1 = (sps.max_dec_pic_buffering() - 1) as u8;
        pp.bit_depth_luma_minus8 = sps.bit_depth_luma_minus8 as u8;
        pp.bit_depth_chroma_minus8 = sps.bit_depth_chroma_minus8 as u8;
        if sps.pcm_enabled_flag {
            pp.pcm_sample_bit_depth_luma_minus1 = sps.pcm_sample_bit_depth_luma_minus1 as u8;
            pp.pcm_sample_bit_depth_chroma_minus1 = sps.pcm_sample_bit_depth_chroma_minus1 as u8;
            pp.log2_min_pcm_luma_coding_block_size_minus3 =
                sps.log2_min_pcm_luma_coding_block_size_minus3 as u8;
            pp.log2_diff_max_min_pcm_luma_coding_block_size =
                sps.log2_diff_max_min_pcm_luma_coding_block_size as u8;
        }
        pp.log2_min_luma_coding_block_size_minus3 =
            sps.log2_min_luma_coding_block_size_minus3 as u8;
        pp.log2_diff_max_min_luma_coding_block_size =
            sps.log2_diff_max_min_luma_coding_block_size as u8;
        pp.log2_min_transform_block_size_minus2 =
            sps.log2_min_luma_transform_block_size_minus2 as u8;
        pp.log2_diff_max_min_transform_block_size =
            sps.log2_diff_max_min_luma_transform_block_size as u8;
        pp.max_transform_hierarchy_depth_intra = sps.max_transform_hierarchy_depth_intra as u8;
        pp.max_transform_hierarchy_depth_inter = sps.max_transform_hierarchy_depth_inter as u8;
        pp.init_qp_minus26 = pps.init_qp_minus26 as i8;
        pp.diff_cu_qp_delta_depth = pps.diff_cu_qp_delta_depth as u8;
        pp.pps_cb_qp_offset = pps.pps_cb_qp_offset as i8;
        pp.pps_cr_qp_offset = pps.pps_cr_qp_offset as i8;
        pp.log2_parallel_merge_level_minus2 = pps.log2_parallel_merge_level_minus2 as u8;
        if pps.tiles_enabled_flag {
            pp.num_tile_columns_minus1 = pps.num_tile_columns_minus1 as u8;
            pp.num_tile_rows_minus1 = pps.num_tile_rows_minus1 as u8;
            for (d, s) in pp
                .column_width_minus1
                .iter_mut()
                .zip(&pps.column_width_minus1)
            {
                *d = *s as u16;
            }
            for (d, s) in pp.row_height_minus1.iter_mut().zip(&pps.row_height_minus1) {
                *d = *s as u16;
            }
        }
        use hevc_slice_parsing_bits::*;
        let t = cur.nal_unit_type;
        pp.slice_parsing_fields = (pps.lists_modification_present_flag as u32)
            << LISTS_MODIFICATION_PRESENT_FLAG
            | (sps.long_term_ref_pics_present_flag as u32) << LONG_TERM_REF_PICS_PRESENT_FLAG
            | (sps.sps_temporal_mvp_enabled_flag as u32) << SPS_TEMPORAL_MVP_ENABLED_FLAG
            | (pps.cabac_init_present_flag as u32) << CABAC_INIT_PRESENT_FLAG
            | (pps.output_flag_present_flag as u32) << OUTPUT_FLAG_PRESENT_FLAG
            | (pps.dependent_slice_segments_enabled_flag as u32)
                << DEPENDENT_SLICE_SEGMENTS_ENABLED_FLAG
            | (pps.pps_slice_chroma_qp_offsets_present_flag as u32)
                << PPS_SLICE_CHROMA_QP_OFFSETS_PRESENT_FLAG
            | (sps.sample_adaptive_offset_enabled_flag as u32)
                << SAMPLE_ADAPTIVE_OFFSET_ENABLED_FLAG
            | (pps.deblocking_filter_override_enabled_flag as u32)
                << DEBLOCKING_FILTER_OVERRIDE_ENABLED_FLAG
            | (pps.pps_deblocking_filter_disabled_flag as u32)
                << PPS_DISABLE_DEBLOCKING_FILTER_FLAG
            | (pps.slice_segment_header_extension_present_flag as u32)
                << SLICE_SEGMENT_HEADER_EXTENSION_PRESENT_FLAG
            | (crate::bitstream::hevc::is_irap(t) as u32) << RAP_PIC_FLAG
            | (crate::bitstream::hevc::is_idr(t) as u32) << IDR_PIC_FLAG
            | (crate::bitstream::hevc::is_irap(t) as u32) << INTRA_PIC_FLAG;
        pp.log2_max_pic_order_cnt_lsb_minus4 = sps.log2_max_pic_order_cnt_lsb_minus4 as u8;
        pp.num_short_term_ref_pic_sets = sps.short_term_ref_pic_sets.len() as u8;
        pp.num_long_term_ref_pic_sps = sps.lt_ref_pic_poc_lsb_sps.len() as u8;
        pp.num_ref_idx_l0_default_active_minus1 = pps.num_ref_idx_l0_default_active_minus1 as u8;
        pp.num_ref_idx_l1_default_active_minus1 = pps.num_ref_idx_l1_default_active_minus1 as u8;
        pp.pps_beta_offset_div2 = pps.pps_beta_offset_div2 as i8;
        pp.pps_tc_offset_div2 = pps.pps_tc_offset_div2 as i8;
        pp.num_extra_slice_header_bits = pps.num_extra_slice_header_bits as u8;
        pp.st_rps_bits = if first.short_term_ref_pic_set_sps_flag {
            0
        } else {
            first.st_rps_bits
        };
        pp
    }

    fn build_iq_matrix(pps: &Pps) -> VAIQMatrixBufferHEVC {
        // va_dec_hevc.h: lists are in raster scan order, which is how the
        // parser stores them; 32x32 uses matrixId 0 and 3.
        let l = &pps.scaling_list;
        let mut iq: VAIQMatrixBufferHEVC = ffi::zeroed();
        for m in 0..6 {
            iq.ScalingList4x4[m] = l.list_4x4(m);
            iq.ScalingList8x8[m] = l.lists[1][m];
            iq.ScalingList16x16[m] = l.lists[2][m];
            iq.ScalingListDC16x16[m] = l.dc[0][m];
        }
        for i in 0..2 {
            iq.ScalingList32x32[i] = l.lists[3][i * 3];
            iq.ScalingListDC32x32[i] = l.dc[1][i * 3];
        }
        iq
    }

    fn build_slice_params(
        slice: &PendingSlice,
        reference_frames: &[VAPictureHEVC; 15],
        last: bool,
    ) -> VASliceParameterBufferHEVC {
        let sh = &slice.header;
        let mut sp: VASliceParameterBufferHEVC = ffi::zeroed();
        sp.slice_data_size = slice.data.len() as u32;
        sp.slice_data_offset = 0;
        sp.slice_data_flag = VA_SLICE_DATA_FLAG_ALL;
        sp.slice_data_byte_offset = sh.slice_data_byte_offset() as u32;
        sp.slice_segment_address = sh.slice_segment_address;
        sp.RefPicList = [[0xff; 15]; 2];
        for (dst, src) in sp.RefPicList.iter_mut().zip(slice.ref_lists.iter()) {
            for (d, s) in dst.iter_mut().zip(src.iter()) {
                if let Some(p) = s {
                    if let Some(i) = reference_frames.iter().position(|r| {
                        r.flags & VA_PICTURE_HEVC_INVALID == 0 && r.picture_id == p.id
                    }) {
                        *d = i as u8;
                    }
                }
            }
        }
        use hevc_long_slice_bits::*;
        sp.LongSliceFlags = (last as u32) << LAST_SLICE_OF_PIC
            | (sh.dependent_slice_segment_flag as u32) << DEPENDENT_SLICE_SEGMENT_FLAG
            | (sh.slice_type.raw() as u32 & 3) << SLICE_TYPE
            | (sh.colour_plane_id as u32 & 3) << COLOR_PLANE_ID
            | (sh.slice_sao_luma_flag as u32) << SLICE_SAO_LUMA_FLAG
            | (sh.slice_sao_chroma_flag as u32) << SLICE_SAO_CHROMA_FLAG
            | (sh.mvd_l1_zero_flag as u32) << MVD_L1_ZERO_FLAG
            | (sh.cabac_init_flag as u32) << CABAC_INIT_FLAG
            | (sh.slice_temporal_mvp_enabled_flag as u32) << SLICE_TEMPORAL_MVP_ENABLED_FLAG
            | (sh.slice_deblocking_filter_disabled_flag as u32)
                << SLICE_DEBLOCKING_FILTER_DISABLED_FLAG
            | (sh.collocated_from_l0_flag as u32) << COLLOCATED_FROM_L0_FLAG
            | (sh.slice_loop_filter_across_slices_enabled_flag as u32)
                << SLICE_LOOP_FILTER_ACROSS_SLICES_ENABLED_FLAG;
        sp.collocated_ref_idx = if sh.slice_temporal_mvp_enabled_flag {
            sh.collocated_ref_idx as u8
        } else {
            0xff
        };
        if !sh.slice_type.is_intra() {
            sp.num_ref_idx_l0_active_minus1 = sh.num_ref_idx_l0_active_minus1 as u8;
        }
        if sh.slice_type.is_b() {
            sp.num_ref_idx_l1_active_minus1 = sh.num_ref_idx_l1_active_minus1 as u8;
        }
        sp.slice_qp_delta = sh.slice_qp_delta as i8;
        sp.slice_cb_qp_offset = sh.slice_cb_qp_offset as i8;
        sp.slice_cr_qp_offset = sh.slice_cr_qp_offset as i8;
        sp.slice_beta_offset_div2 = sh.slice_beta_offset_div2 as i8;
        sp.slice_tc_offset_div2 = sh.slice_tc_offset_div2 as i8;
        if let Some(t) = &sh.pred_weight_table {
            let clamp8 = |v: i16| v.clamp(i8::MIN as i16, i8::MAX as i16) as i8;
            sp.luma_log2_weight_denom = t.luma_log2_weight_denom as u8;
            sp.delta_chroma_log2_weight_denom = t.delta_chroma_log2_weight_denom as i8;
            let lists = [
                (
                    &mut sp.delta_luma_weight_l0,
                    &mut sp.luma_offset_l0,
                    &mut sp.delta_chroma_weight_l0,
                    &mut sp.ChromaOffsetL0,
                ),
                (
                    &mut sp.delta_luma_weight_l1,
                    &mut sp.luma_offset_l1,
                    &mut sp.delta_chroma_weight_l1,
                    &mut sp.ChromaOffsetL1,
                ),
            ];
            for (l, (dlw, lo, dcw, co)) in lists.into_iter().enumerate() {
                for i in 0..t.delta_luma_weight[l].len().min(15) {
                    dlw[i] = clamp8(t.delta_luma_weight[l][i]);
                    lo[i] = clamp8(t.luma_offset[l][i]);
                    for j in 0..2 {
                        dcw[i][j] = clamp8(t.delta_chroma_weight[l][i][j]);
                        co[i][j] = clamp8(t.chroma_offset[l][i][j]);
                    }
                }
            }
        }
        sp.five_minus_max_num_merge_cand = sh.five_minus_max_num_merge_cand as u8;
        sp.num_entry_point_offsets = sh.num_entry_point_offsets as u16;
        sp.entry_offset_to_subset_array = 0;
        sp.slice_data_num_emu_prevn_bytes = slice.header_epb as u16;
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

    fn submit(
        &mut self,
        pic: &PendingPicture,
        cur: &CurrentPicture,
        surface: VASurfaceID,
    ) -> Result<()> {
        let context = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?
            .context;
        let reference_frames = self.reference_frames(cur);
        let head_count = 1 + usize::from(pic.sps.scaling_list_enabled_flag);
        let mut buffers = std::mem::take(&mut self.buffer_scratch);
        buffers.clear();
        buffers.reserve(head_count + pic.slices.len() * 2);
        let result = (|| -> Result<()> {
            let pp = [Self::build_picture_params(
                pic,
                cur,
                surface,
                reference_frames,
            )];
            buffers.push(self.create_buffer(context, VAPictureParameterBufferType, &pp)?);
            if pic.sps.scaling_list_enabled_flag {
                let iq = [Self::build_iq_matrix(&pic.pps)];
                buffers.push(self.create_buffer(context, VAIQMatrixBufferType, &iq)?);
            }
            let head = buffers.len();
            for (i, slice) in pic.slices.iter().enumerate() {
                let last = i + 1 == pic.slices.len();
                let sp = [Self::build_slice_params(slice, &reference_frames, last)];
                buffers.push(self.create_buffer(context, VASliceParameterBufferType, &sp)?);
                buffers.push(self.create_buffer(
                    context,
                    VASliceDataBufferType,
                    &slice.data[..],
                )?);
            }
            let api = self.api();
            let dpy = self.dpy();
            unsafe {
                self.display.check(
                    (api.vaBeginPicture)(dpy, context, surface),
                    "vaBeginPicture",
                )?;
                let mut status =
                    (api.vaRenderPicture)(dpy, context, buffers.as_mut_ptr(), head as c_int);
                for pair in buffers[head..].chunks_exact_mut(2) {
                    if status != VA_STATUS_SUCCESS {
                        break;
                    }
                    status = (api.vaRenderPicture)(dpy, context, pair.as_mut_ptr(), 2);
                }
                // vaEndPicture must follow vaBeginPicture even after a failed render.
                let end = (api.vaEndPicture)(dpy, context);
                self.display.check(status, "vaRenderPicture")?;
                self.display.check(end, "vaEndPicture")?;
            }
            Ok(())
        })();
        unsafe {
            for &b in &buffers {
                (self.api().vaDestroyBuffer)(self.dpy(), b);
            }
        }
        buffers.clear();
        self.buffer_scratch = buffers;
        result
    }

    /// Sync `pic`'s surface and copy it out as an NV12 / P010 [`VideoFrame`].
    /// Output `pic` as a DMA-BUF (during `decode_dmabuf`) or a CPU copy.
    /// Exports carry the cropped size and the window's top-left corner.
    fn emit(&mut self, pic: &HevcPicture) -> Result<Decoded> {
        if self.zc.active {
            let s = self
                .session
                .as_ref()
                .ok_or_else(|| hw_err("no VA session"))?;
            let info = ExportInfo {
                display_width: s.width,
                display_height: s.height,
                pts_secs: pic.pts_secs,
                format: s.pixel_format(),
                color: self.picture_color(s, pic.id),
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

    /// Sync `pic`'s surface and copy it out as an NV12 / P010 [`VideoFrame`],
    /// timing the readback paths on the session's first frames (see
    /// [`ReadbackTrial`]). Some drivers back the derived mapping with
    /// uncached or tiled memory that CPU reads crawl through, while
    /// `vaGetImage` has the GPU write a linear, cacheable image.
    fn read_frame(&mut self, pic: &HevcPicture) -> Result<VideoFrame> {
        let surface = pic.id;
        unsafe {
            let status = (self.api().vaSyncSurface)(self.dpy(), surface);
            self.display.check(status, "vaSyncSurface")?;
        }
        let trial = self.trial.next();
        let path = trial.unwrap_or(self.readback);
        if path == Readback::GetImage && trial.is_some() {
            // Creating the image is a one-time setup cost, not the path's.
            if let Err(e) = self.ensure_image() {
                log::info!("vaCreateImage failed ({e}), keeping vaDeriveImage");
                self.trial.stop();
                self.readback = Readback::Derive;
                return self.read_derived_or_copied(surface, pic.pts_secs);
            }
        }
        let started = Instant::now();
        let frame = match path {
            Readback::Derive => match self.derive_frame(surface, pic.pts_secs) {
                Some(frame) => frame,
                None => {
                    self.trial.stop();
                    self.readback = Readback::GetImage;
                    return self.get_image_frame(surface, pic.pts_secs);
                }
            },
            Readback::GetImage => match self.get_image_frame(surface, pic.pts_secs) {
                Ok(frame) => frame,
                // Derive already read this session's frames: keep it.
                Err(e) if self.derive_works && !self.forced_copy => {
                    log::info!("vaGetImage failed ({e}), keeping vaDeriveImage");
                    self.trial.stop();
                    self.readback = Readback::Derive;
                    return self.read_derived_or_copied(surface, pic.pts_secs);
                }
                Err(e) => return Err(e),
            },
        };
        let took = started.elapsed();
        self.readback = path;
        if let Some(keep) = self.trial.record(path, took) {
            let (derive, get_image) = self.trial.medians();
            log::info!(
                "VA HEVC readback: vaDeriveImage {:.2} ms, vaGetImage {:.2} ms per frame: keeping {}",
                derive.as_secs_f64() * 1e3,
                get_image.as_secs_f64() * 1e3,
                readback_name(keep)
            );
            if std::env::var_os("VEYLO_PROFILE").is_some() {
                let p010 = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.fourcc == VA_FOURCC_P010);
                let bits = if p010 { 10 } else { 8 };
                eprintln!("{}", readback_profile_line(bits, derive, get_image, keep));
            }
            self.readback = keep;
        }
        Ok(frame)
    }

    /// Read back through `vaDeriveImage`, or `vaGetImage` for good if the
    /// driver cannot derive an image of the session's format.
    fn read_derived_or_copied(
        &mut self,
        surface: VASurfaceID,
        pts_secs: f64,
    ) -> Result<VideoFrame> {
        if let Some(frame) = self.derive_frame(surface, pts_secs) {
            return Ok(frame);
        }
        self.readback = Readback::GetImage;
        self.get_image_frame(surface, pts_secs)
    }

    /// Map `surface` with `vaDeriveImage` and copy it out; `None` (logged)
    /// when the driver cannot derive an image of the session's fourcc or
    /// the copy fails: the caller then reads this frame with `vaGetImage`.
    fn derive_frame(&mut self, surface: VASurfaceID, pts_secs: f64) -> Option<VideoFrame> {
        let fourcc = self.session.as_ref()?.fourcc;
        let dpy = self.dpy();
        let mut image = VAImage::default();
        let status = unsafe { (self.api().vaDeriveImage)(dpy, surface, &mut image) };
        if status != VA_STATUS_SUCCESS {
            log::info!("vaDeriveImage unsupported (VAStatus {status:#x}), using vaGetImage");
            return None;
        }
        let frame = if image.format.fourcc == fourcc {
            match self.copy_image(&image, surface, pts_secs) {
                Ok(frame) => Some(frame),
                Err(e) => {
                    log::info!("vaDeriveImage readback failed ({e}), using vaGetImage");
                    None
                }
            }
        } else {
            log::info!(
                "vaDeriveImage gave fourcc {:#x} (wanted {fourcc:#x}), using vaGetImage",
                image.format.fourcc
            );
            None
        };
        unsafe {
            (self.api().vaDestroyImage)(dpy, image.image_id);
        }
        self.derive_works |= frame.is_some();
        frame
    }

    /// The session's NV12 / P010 image for `vaGetImage`, created on first use.
    fn ensure_image(&mut self) -> Result<VAImage> {
        if let Some(img) = self.image {
            return Ok(img);
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?;
        let (fourcc, w, h) = (session.fourcc, session.coded_width, session.coded_height);
        let dpy = self.dpy();
        let mut format = self
            .display
            .image_format(fourcc, image_bits_per_pixel(fourcc));
        let mut image = VAImage::default();
        unsafe {
            let status =
                (self.api().vaCreateImage)(dpy, &mut format, w as c_int, h as c_int, &mut image);
            self.display.check(status, "vaCreateImage")?;
        }
        self.image = Some(image);
        Ok(image)
    }

    /// Copy `surface` into the session image with `vaGetImage`, then out.
    fn get_image_frame(&mut self, surface: VASurfaceID, pts_secs: f64) -> Result<VideoFrame> {
        let image = self.ensure_image()?;
        let dpy = self.dpy();
        unsafe {
            let status = (self.api().vaGetImage)(
                dpy,
                surface,
                0,
                0,
                image.width as c_uint,
                image.height as c_uint,
                image.image_id,
            );
            self.display.check(status, "vaGetImage")?;
        }
        self.copy_image(&image, surface, pts_secs)
    }

    fn copy_image(
        &self,
        image: &VAImage,
        surface: VASurfaceID,
        pts_secs: f64,
    ) -> Result<VideoFrame> {
        let s = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?;
        if image.num_planes < 2 {
            return Err(hw_err(format!(
                "{:#x} image has {} planes",
                image.format.fourcc, image.num_planes
            )));
        }
        let bps = s.bytes_per_sample();
        let (w, h) = (s.width as usize, s.height as usize);
        let (cl, ct) = ((s.crop_left as usize & !1) * bps, s.crop_top as usize & !1);
        let (yp, uvp) = (image.pitches[0] as usize, image.pitches[1] as usize);
        let (yo, uvo) = (image.offsets[0] as usize, image.offsets[1] as usize);
        let y_row = w * bps;
        let uv_row = w.div_ceil(2) * 2 * bps;
        let uv_h = h.div_ceil(2);
        let size = image.data_size as usize;
        let y_end = yo + (ct + h - 1) * yp + cl + y_row;
        let uv_end = uvo + (ct / 2 + uv_h - 1) * uvp + cl + uv_row;
        if (cl + y_row) > yp || (cl + uv_row) > uvp || y_end > size || uv_end > size {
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
        let y_plane = copy_plane(&data[yo + ct * yp + cl..], yp, h, y_row);
        let uv_plane = copy_plane(&data[uvo + ct / 2 * uvp + cl..], uvp, uv_h, uv_row);
        unsafe {
            (api.vaUnmapBuffer)(dpy, image.buf);
        }
        Ok(zerocopy::video_frame(
            s.width,
            s.height,
            pts_secs,
            s.pixel_format(),
            &self.picture_color(s, surface),
            y_plane,
            y_row as u32,
            uv_plane,
            uv_row as u32,
        ))
    }

    /// Colour description of the picture decoded into `surface` in session
    /// `s`: the SPS's VUI and SEI HDR metadata over the track's values.
    fn picture_color(&self, s: &Session, surface: VASurfaceID) -> PictureColor {
        let color = ColorSignal {
            hdr_metadata: self
                .picture_hdr
                .get(&surface)
                .copied()
                .unwrap_or(self.sei_hdr),
            ..s.signal
        }
        .or(&self.track_signal)
        .resolve(s.guess_space);
        if self.dolby_vision_ipt {
            dolby_vision_ipt_color(color)
        } else {
            color
        }
    }

    /// Whether this decoder tags its pictures as Dolby Vision IPT-PQ-c2.
    pub fn is_dolby_vision_ipt(&self) -> bool {
        self.dolby_vision_ipt
    }

    /// Record the static HDR metadata of a prefix / suffix SEI NAL unit,
    /// falling back to HDR10+ (ST 2094-40) peak luminance when static
    /// MaxCLL is absent.
    fn handle_sei(&mut self, raw: &[u8]) {
        if let Some(hdr) = sei_hdr_metadata(raw) {
            if hdr.max_cll.is_some() {
                self.has_static_max_cll = true;
            }
            self.sei_hdr = hdr.merge_fallback(&self.sei_hdr);
        }
        if !self.has_static_max_cll {
            if let Some(bitstream::DynamicHdrMetadata::Hdr10Plus(hdr10p)) =
                sei_dynamic_hdr_metadata(raw)
            {
                if let Some(peak) = hdr10p.peak_nits() {
                    let nits = peak.round().clamp(1.0, 10_000.0) as u32;
                    self.sei_hdr.max_cll = Some(nits);
                }
            }
        }
    }

    /// Whether frames are read back with `vaDeriveImage` (false once the
    /// driver forced the `vaCreateImage` + `vaGetImage` copy path, or the
    /// first frames found that copy faster; during that trial, the path
    /// the last frame used).
    pub fn uses_derive_image(&self) -> bool {
        self.readback == Readback::Derive
    }

    /// Always read back through `vaGetImage`, in this and later sessions
    /// (test hook for the fallback).
    #[cfg(test)]
    pub(crate) fn force_get_image(&mut self) {
        self.forced_copy = true;
        self.trial.stop();
        self.readback = Readback::GetImage;
    }

    /// The VA profile in use, once the first SPS configured a session.
    pub fn active_profile(&self) -> Option<String> {
        self.session.as_ref().map(|s| profile_name(s.profile))
    }

    /// Output pixel format of the active session (NV12 or P010).
    pub fn output_format(&self) -> Option<PixelFormat> {
        self.session.as_ref().map(Session::pixel_format)
    }

    /// Output every remaining picture (end of sequence / stream).
    fn drain(&mut self, frames: &mut Vec<Decoded>) -> Result<()> {
        self.finish_picture(frames)?;
        let rest = self.dpb.flush();
        // A seek past the last picture: the newest withheld one is all
        // there is to show (its surface was not reused since).
        if let Some(held) = self.seek_held.take().filter(|_| rest.is_empty()) {
            frames.push(self.emit(&held)?);
        }
        for pic in rest {
            frames.push(self.emit(&pic)?);
        }
        Ok(())
    }
}

/// A picture no later picture can reference (so skippable during a seek):
/// a sub-layer non-reference picture (`TRAIL_N`, `TSA_N`, `STSA_N`,
/// `RADL_N`, `RASL_N`, 7.4.2.2) in the highest sub-layer. Lower sub-layer
/// `*_N` pictures may still be referenced by higher sub-layers (H.265
/// clause 3, "sub-layer non-reference picture"). Skipping one leaves the
/// DPB consistent: such pictures never update `prev_tid0_poc` (8.3.1), and
/// the next picture's RPS re-derives the reference marking (8.3.2).
/// `vaCreateImage` bits per pixel of a 4:2:0 image in `fourcc`.
fn image_bits_per_pixel(fourcc: u32) -> u32 {
    if fourcc == VA_FOURCC_P010 {
        24
    } else {
        12
    }
}

pub(super) fn readback_name(path: Readback) -> &'static str {
    match path {
        Readback::Derive => "vaDeriveImage",
        Readback::GetImage => "vaGetImage",
    }
}

/// The `VEYLO_PROFILE` line for a decided readback trial: numbers and
/// fixed words only.
fn readback_profile_line(
    bits: u32,
    derive: Duration,
    get_image: Duration,
    keep: Readback,
) -> String {
    format!(
        "vaapi-hevc readback {bits}-bit median us: derive {} getimage {} keep {}",
        derive.as_micros(),
        get_image.as_micros(),
        match keep {
            Readback::Derive => "derive",
            Readback::GetImage => "getimage",
        }
    )
}

fn is_discardable(sps: &Sps, sh: &SliceSegmentHeader) -> bool {
    is_non_ref_hevc(sh.nal_unit_type) && sh.temporal_id >= sps.sps_max_sub_layers_minus1
}

/// `TRAIL_N`, `TSA_N`, `STSA_N`, `RADL_N` or `RASL_N`.
fn is_non_ref_hevc(nal_unit_type: u8) -> bool {
    is_slice(nal_unit_type) && nal_unit_type <= 9 && is_sub_layer_non_ref(nal_unit_type)
}

impl VideoDecoder for VaapiHevcDecoder {
    fn name(&self) -> &str {
        &self.name
    }

    /// Decode one packet. Packets must hold whole access units (MP4/MKV
    /// samples, or Annex B access units when the track has no `hvcC`).
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.decode_packet(packet).map(zerocopy::into_frames)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.end_of_stream().map(zerocopy::into_frames)
    }

    fn reset(&mut self) -> Result<()> {
        self.current = None;
        self.dpb.clear();
        self.need_keyframe = true;
        self.seek.set(None);
        self.seek_held = None;
        Ok(())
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
        let out = self.end_of_stream();
        self.zc.active = false;
        out.map(|o| Some(zerocopy::into_dmabufs(o)))
    }

    /// Apple AVD reads a UHD 10-bit picture back in ~100 ms, well over a
    /// 24 fps frame: software keeps up better on the CPU-frame path.
    fn prefer_software_for_cpu_frames(&self) -> bool {
        let session = self
            .session
            .as_ref()
            .map(|s| (s.key.bit_depth, s.width, s.height));
        let shape = known_stream_shape(session, self.sps.values().map(|s| &**s));
        avd_cpu_readback_too_slow(self.is_apple_avd, shape)
    }
}

impl VaapiHevcDecoder {
    fn decode_packet(&mut self, packet: &Packet) -> Result<Vec<Decoded>> {
        let mut frames = Vec::new();
        let nals = self.split(&packet.data)?;
        for raw in nals {
            let header = match HevcNalHeader::parse(raw) {
                Ok(h) => h,
                Err(e) => {
                    log::warn!("skipping NAL unit: {e}");
                    continue;
                }
            };
            if header.nuh_layer_id != 0 {
                continue;
            }
            match header.nal_unit_type {
                NAL_VPS | NAL_SPS | NAL_PPS => {
                    if let Err(e) = self.handle_parameter_set(raw) {
                        log::warn!("ignoring parameter set: {e}");
                    }
                }
                t if is_slice(t) => {
                    if let Err(e) = self.handle_slice(raw, packet.pts_secs, &mut frames) {
                        if matches!(e, PlayerError::UnsupportedCodec(_) | PlayerError::HwDec(_)) {
                            return Err(e);
                        }
                        log::warn!("dropping corrupt slice: {e}");
                    }
                }
                NAL_AUD => self.finish_picture(&mut frames)?,
                NAL_EOS | NAL_EOB => self.drain(&mut frames)?,
                NAL_PREFIX_SEI | NAL_SUFFIX_SEI => self.handle_sei(raw),
                _ => {}
            }
        }
        // Each packet is an access unit: submit its picture now.
        self.finish_picture(&mut frames)?;
        Ok(frames)
    }

    fn end_of_stream(&mut self) -> Result<Vec<Decoded>> {
        let mut frames = Vec::new();
        self.drain(&mut frames)?;
        self.seek.set(None);
        self.need_keyframe = true;
        Ok(frames)
    }
}

impl Drop for VaapiHevcDecoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

#[cfg(test)]
mod tests {
    use super::super::vaapi::seek_tests::check_seek_floor;
    use super::*;

    #[test]
    fn copy_plane_fast_unpadded_and_padded() {
        // Unpadded plane: rows are contiguous.
        let unpadded: Vec<u8> = (0..12u8).collect();
        assert_eq!(copy_plane(&unpadded, 4, 3, 4), unpadded);

        // Padded plane: sentinel bytes between rows must be skipped.
        let padded = [
            1, 2, 3, 4, 0xAA, 0xBB, // row 0 (pitch 6, row_bytes 4)
            5, 6, 7, 8, 0xCC, 0xDD, // row 1
            9, 10, 11, 12, // row 2 (exact end: no trailing padding required)
        ];
        assert_eq!(
            copy_plane(&padded, 6, 3, 4),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );

        // Empty dimensions return an empty buffer without touching `src`.
        assert!(copy_plane(&[], 0, 0, 4).is_empty());
        assert!(copy_plane(&[], 0, 4, 0).is_empty());
    }

    #[test]
    #[should_panic(expected = "VA plane pitch smaller than row width")]
    fn copy_plane_fast_rejects_narrow_pitch() {
        let _ = copy_plane(&[0; 16], 3, 2, 4);
    }

    #[test]
    #[should_panic(expected = "source plane shorter than expected")]
    fn copy_plane_fast_rejects_short_source() {
        let _ = copy_plane(&[0; 10], 6, 3, 4);
    }

    #[test]
    fn readback_image_formats() {
        assert_eq!(image_bits_per_pixel(VA_FOURCC_NV12), 12);
        assert_eq!(image_bits_per_pixel(VA_FOURCC_P010), 24);
        assert_eq!(readback_name(Readback::Derive), "vaDeriveImage");
        assert_eq!(readback_name(Readback::GetImage), "vaGetImage");
    }

    #[test]
    fn readback_profile_line_is_numeric() {
        let us = Duration::from_micros;
        assert_eq!(
            readback_profile_line(10, us(129_400), us(8_250), Readback::GetImage),
            "vaapi-hevc readback 10-bit median us: derive 129400 getimage 8250 keep getimage"
        );
        assert_eq!(
            readback_profile_line(8, us(3_000), us(3_100), Readback::Derive),
            "vaapi-hevc readback 8-bit median us: derive 3000 getimage 3100 keep derive"
        );
    }

    #[test]
    fn non_reference_nal_types() {
        for t in [0, 2, 4, 6, 8] {
            assert!(is_non_ref_hevc(t), "type {t} is a sub-layer non-reference");
        }
        // *_R, IRAP, reserved and non-VCL types are never skipped.
        for t in [1, 3, 5, 7, 9, 10, 12, 14, 16, 19, 20, 21, 22, 32, 34, 35] {
            assert!(!is_non_ref_hevc(t), "type {t} must be decoded");
        }
    }

    #[test]
    fn apple_avd_vendor_strings() {
        for v in [
            "v4l2-request (omarchy-m1-video 1.3.r11)",
            "V4L2-Request (omarchy-m1-video 2.0)",
            "v4l2_request avd",
            "libva-v4l2request (Apple AVD)",
        ] {
            assert!(is_apple_avd_vendor(v), "{v}");
        }
        for v in [
            "",
            "Intel iHD driver for Intel(R) Gen Graphics - 24.4.4 ()",
            "Intel i965 driver for Intel(R) Coffee Lake - 2.4.1",
            "Mesa Gallium driver 24.3.0 for AMD Radeon RX 6800 XT (radeonsi, navi21, LLVM 19.1.4)",
            "Mesa Gallium driver 25.0.0 for Apple M1 (G13G B1)",
            "v4l2-request (rkvdec)",
            "v4l2-request",
            "Splitted-Desktop Systems VDPAU backend for VA-API - 0.7.4",
        ] {
            assert!(!is_apple_avd_vendor(v), "{v}");
        }
    }

    #[test]
    fn apple_avd_slice_budget() {
        // Below and at the margin (3.73 MB pictures decode cleanly).
        assert!(check_avd_slice_budget(true, 0).is_ok());
        assert!(check_avd_slice_budget(true, 3_730_000).is_ok());
        assert!(check_avd_slice_budget(true, AVD_MAX_HEVC_SLICE_BYTES).is_ok());
        // Above: refused, with the marker the engine switches on.
        for bytes in [AVD_MAX_HEVC_SLICE_BYTES + 1, 4_194_304, 9_000_000] {
            let Err(PlayerError::HwDec(msg)) = check_avd_slice_budget(true, bytes) else {
                panic!("{bytes} B must be refused on AVD");
            };
            assert!(msg.starts_with(AVD_BITSTREAM_LIMIT), "{msg}");
            assert!(msg.contains(&format!("{bytes} B")), "{msg}");
        }
        // Other drivers take any size.
        assert!(check_avd_slice_budget(false, 9_000_000).is_ok());
        const { assert!(AVD_MAX_HEVC_SLICE_BYTES < 4 * 1024 * 1024) };
    }

    #[test]
    fn avd_slow_readback_needs_known_uhd_10_bit() {
        let uhd10 = Some((10, 3840, 2160));
        // Positively identified AVD with a known UHD / scope 10-bit stream.
        assert!(avd_cpu_readback_too_slow(true, uhd10));
        assert!(avd_cpu_readback_too_slow(true, Some((10, 3840, 1600))));
        assert!(avd_cpu_readback_too_slow(true, Some((10, 4096, 2160))));
        assert!(avd_cpu_readback_too_slow(true, Some((10, 4096, 1716))));
        // Other drivers, unknown shape, 8-bit and smaller pictures: no.
        assert!(!avd_cpu_readback_too_slow(false, uhd10));
        assert!(!avd_cpu_readback_too_slow(true, None));
        assert!(!avd_cpu_readback_too_slow(true, Some((8, 3840, 2160))));
        assert!(!avd_cpu_readback_too_slow(true, Some((10, 1920, 1080))));
        assert!(!avd_cpu_readback_too_slow(true, Some((10, 2560, 1440))));
        assert!(!avd_cpu_readback_too_slow(true, Some((10, 3840, 1590))));
        assert!(!avd_cpu_readback_too_slow(true, Some((10, 0, 0))));
    }

    #[test]
    fn known_stream_shape_prefers_session_and_never_guesses() {
        let none: [&Sps; 0] = [];
        // Nothing parsed: unknown.
        assert_eq!(known_stream_shape(None, none), None);
        // The active session's shape wins.
        assert_eq!(
            known_stream_shape(Some((10, 3840, 2160)), none),
            Some((10, 3840, 2160))
        );
    }

    #[test]
    fn hevc_seek_floor_skips_non_ref_b_frames() {
        check_seek_floor(
            "hevc-b-pyramid",
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=4:b-pyramid=1:ref=4:keyint=60:min-keyint=60:scenecut=0",
            ],
            VaapiHevcDecoder::new,
            |d: &VaapiHevcDecoder| d.seek.skipped(),
            true,
        );
    }

    #[test]
    fn hevc_seek_floor_with_temporal_layers() {
        // TSA_N pictures in sub-layer 1 can be referenced by sub-layer 2:
        // only the top sub-layer's are skipped, and the output still
        // matches the full decode bit for bit.
        check_seek_floor(
            "hevc-temporal-layers",
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=4:b-pyramid=1:keyint=60:min-keyint=60:scenecut=0:temporal-layers=3",
            ],
            VaapiHevcDecoder::new,
            |d: &VaapiHevcDecoder| d.seek.skipped(),
            true,
        );
    }
}
