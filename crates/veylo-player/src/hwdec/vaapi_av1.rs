//! VA-API (libva, DRM render node) AV1 decoding: Main profile (profile 0)
//! 8-bit 4:2:0 read back as NV12 and 10-bit as P010. OBUs are split and
//! every sequence / frame / tile group header is parsed in Rust
//! ([`crate::bitstream::av1`]); the driver gets the picture parameters
//! (with the reference slot surfaces, segmentation, loop filter, CDEF,
//! loop restoration, global motion and film grain) plus one slice
//! parameter per tile over each tile group's data. Frames with film grain
//! decode into a reference surface and a separate display surface the
//! driver applies the grain to. AV1 has no reordering: shown frames come
//! out when decoded, hidden ones later through `show_existing_frame`.

#![allow(non_upper_case_globals)]

use std::ffi::{c_int, c_uint, c_void};
use std::time::Instant;

use super::ffi::{self, *};
use super::vaapi::{copy_plane, hw_err, Display, Readback, ReadbackTrial};
use super::vaapi_hevc::readback_name;
use super::zerocopy::{self, Decoded, ExportInfo, ExportSupport, ZeroCopy, OUTPUT_HOLD};
use crate::bitstream::av1::Av1ColorConfig;
use crate::bitstream::av1::{
    split_obus, Av1Config, Av1FrameHeader, Av1Parser, Av1SequenceHeader, Av1TileGroup, KEY_FRAME, LAST_FRAME, MAX_SEGMENTS, NUM_REF_FRAMES, OBU_FRAME, OBU_FRAME_HEADER,
    OBU_METADATA, OBU_REDUNDANT_FRAME_HEADER, OBU_SEQUENCE_HEADER, OBU_TEMPORAL_DELIMITER,
    OBU_TILE_GROUP, REFS_PER_FRAME,
};
use crate::bitstream::{ColorSignal, PictureColor, StreamLight};
use crate::{
    Packet, PixelFormat, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo,
    ZeroCopyFrame,
};

/// VA objects for one profile / bit depth / maximum frame size.
struct Session {
    profile: VAProfile,
    /// `VA_FOURCC_NV12` or `VA_FOURCC_P010`.
    fourcc: u32,
    config: VAConfigID,
    context: VAContextID,
    surfaces: Vec<VASurfaceID>,
    /// Surface (and context) size: the sequence's maximum frame size.
    width: u32,
    height: u32,
    bit_depth: u8,
    /// The sequence may apply film grain: every slot can need a second
    /// (display) surface, so the pool is twice as large.
    film_grain: bool,
}

/// Surfaces of one reference slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SlotSurfaces {
    /// The decoded frame, before film grain (what later frames predict
    /// from).
    surface: VASurfaceID,
    /// What is shown: `surface` itself, or the copy with film grain.
    display: VASurfaceID,
    /// Shown size (`UpscaledWidth` x `FrameHeight`).
    width: u32,
    height: u32,
}

/// A frame whose header was parsed and whose tile groups are arriving.
struct PendingFrame {
    hdr: Av1FrameHeader,
    /// `None` while skipping the frame (no key frame yet, missing refs).
    target: Option<SlotSurfaces>,
    pts_secs: f64,
    /// Tile group data and the slice parameters of its tiles.
    groups: Vec<(Vec<u8>, Vec<VASliceParameterBufferAV1>)>,
    /// Next tile expected (`tg_start` of the next group).
    next_tile: u32,
}

/// A decoded picture to output.
#[derive(Debug, Clone, Copy)]
struct OutPicture {
    surface: VASurfaceID,
    width: u32,
    height: u32,
    bit_depth: u8,
    color: PictureColor,
    chroma_location: crate::ChromaLocation,
    pts_secs: f64,
}

impl OutPicture {
    fn format(&self) -> PixelFormat {
        if self.bit_depth > 8 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        }
    }

    fn fourcc(&self) -> u32 {
        if self.bit_depth > 8 {
            VA_FOURCC_P010
        } else {
            VA_FOURCC_NV12
        }
    }
}

/// Pictures this far (seconds) before the seek floor are not output.
const EMIT_FLOOR_SLACK: f64 = 0.15;

fn below_seek_floor(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| pts_secs + EMIT_FLOOR_SLACK < f)
}

/// A frame below the seek floor that refreshes no reference slot: it is
/// never shown, and AV1 keeps every piece of decoder state (reference
/// pictures, CDFs, motion fields, segmentation, loop filter deltas, film
/// grain) only through the slots `refresh_frame_flags` names, so not
/// decoding it changes no later picture.
fn skips_before_floor(hdr: &Av1FrameHeader, floor: Option<f64>, pts_secs: f64) -> bool {
    !hdr.show_existing_frame && hdr.refresh_frame_flags == 0 && below_seek_floor(floor, pts_secs)
}

/// VA profile, render-target format and image fourcc for a sequence.
fn va_format(seq: &Av1SequenceHeader) -> Result<(VAProfile, c_uint, u32)> {
    let c = &seq.color;
    if seq.seq_profile != 0 || !c.is_420() {
        return Err(PlayerError::UnsupportedCodec(format!(
            "AV1 profile {}{} (only Main 4:2:0 is supported)",
            seq.seq_profile,
            if c.mono_chrome { " monochrome" } else { "" }
        )));
    }
    match c.bit_depth {
        8 => Ok((VAProfileAV1Profile0, VA_RT_FORMAT_YUV420, VA_FOURCC_NV12)),
        10 => Ok((VAProfileAV1Profile0, VA_RT_FORMAT_YUV420_10, VA_FOURCC_P010)),
        d => Err(PlayerError::UnsupportedCodec(format!(
            "AV1 Main {d}-bit (only 8 and 10 bits are supported)"
        ))),
    }
}

/// `VADecPictureParameterBufferAV1` for `hdr`. `refs` are the surfaces of
/// the eight reference slots (`VA_INVALID_SURFACE` when empty).
fn build_picture_params(
    seq: &Av1SequenceHeader,
    hdr: &Av1FrameHeader,
    refs: [VASurfaceID; NUM_REF_FRAMES],
    current: VASurfaceID,
    display: VASurfaceID,
) -> VADecPictureParameterBufferAV1 {
    let b = |v: bool| v as u32;
    let mut pp: VADecPictureParameterBufferAV1 = ffi::zeroed();
    let c = &seq.color;
    pp.profile = seq.seq_profile;
    pp.order_hint_bits_minus_1 = seq.order_hint_bits.saturating_sub(1) as u8;
    pp.bit_depth_idx = match c.bit_depth {
        10 => 1,
        12 => 2,
        _ => 0,
    };
    pp.matrix_coefficients = c.matrix_coefficients;
    {
        use av1_seq_bits::*;
        pp.seq_info_fields = b(seq.still_picture) << STILL_PICTURE
            | b(seq.use_128x128_superblock) << USE_128X128_SUPERBLOCK
            | b(seq.enable_filter_intra) << ENABLE_FILTER_INTRA
            | b(seq.enable_intra_edge_filter) << ENABLE_INTRA_EDGE_FILTER
            | b(seq.enable_interintra_compound) << ENABLE_INTERINTRA_COMPOUND
            | b(seq.enable_masked_compound) << ENABLE_MASKED_COMPOUND
            | b(seq.enable_dual_filter) << ENABLE_DUAL_FILTER
            | b(seq.enable_order_hint) << ENABLE_ORDER_HINT
            | b(seq.enable_jnt_comp) << ENABLE_JNT_COMP
            | b(seq.enable_cdef) << ENABLE_CDEF
            | b(c.mono_chrome) << MONO_CHROME
            | b(c.color_range) << COLOR_RANGE
            | b(c.subsampling_x) << SUBSAMPLING_X
            | b(c.subsampling_y) << SUBSAMPLING_Y
            | (u32::from(c.chroma_sample_position) & 1) << CHROMA_SAMPLE_POSITION
            | b(seq.film_grain_params_present) << FILM_GRAIN_PARAMS_PRESENT;
    }
    pp.current_frame = current;
    pp.current_display_picture = display;
    pp.anchor_frames_num = 0;
    pp.anchor_frames_list = std::ptr::null_mut();
    pp.frame_width_minus1 = (hdr.upscaled_width - 1) as u16;
    pp.frame_height_minus1 = (hdr.frame_height - 1) as u16;
    // A shown key frame resets every slot: no references.
    pp.ref_frame_map = if hdr.frame_type == KEY_FRAME && hdr.show_frame {
        [VA_INVALID_SURFACE; NUM_REF_FRAMES]
    } else {
        refs
    };
    pp.ref_frame_idx = hdr.ref_frame_idx;
    pp.primary_ref_frame = hdr.primary_ref_frame;
    pp.order_hint = hdr.order_hint as u8;

    let seg = &hdr.segmentation;
    {
        use av1_seg_bits::*;
        pp.seg_info.segment_info_fields = b(seg.enabled) << ENABLED
            | b(seg.update_map) << UPDATE_MAP
            | b(seg.temporal_update) << TEMPORAL_UPDATE
            | b(seg.update_data) << UPDATE_DATA;
    }
    if seg.enabled {
        pp.seg_info.feature_data = seg.feature_data;
        for (i, m) in pp
            .seg_info
            .feature_mask
            .iter_mut()
            .enumerate()
            .take(MAX_SEGMENTS)
        {
            *m = seg.feature_mask(i);
        }
    }

    let g = &hdr.film_grain;
    if g.apply_grain {
        use av1_grain_bits::*;
        let fg = &mut pp.film_grain_info;
        fg.film_grain_info_fields = 1 << APPLY_GRAIN
            | b(g.chroma_scaling_from_luma) << CHROMA_SCALING_FROM_LUMA
            | (u32::from(g.grain_scaling_minus_8) & 3) << GRAIN_SCALING_MINUS_8
            | (u32::from(g.ar_coeff_lag) & 3) << AR_COEFF_LAG
            | (u32::from(g.ar_coeff_shift_minus_6) & 3) << AR_COEFF_SHIFT_MINUS_6
            | (u32::from(g.grain_scale_shift) & 3) << GRAIN_SCALE_SHIFT
            | b(g.overlap_flag) << OVERLAP_FLAG
            | b(g.clip_to_restricted_range) << CLIP_TO_RESTRICTED_RANGE;
        fg.grain_seed = g.grain_seed;
        fg.num_y_points = g.num_y_points;
        fg.point_y_value = g.point_y_value;
        fg.point_y_scaling = g.point_y_scaling;
        fg.num_cb_points = g.num_cb_points;
        fg.point_cb_value = g.point_cb_value;
        fg.point_cb_scaling = g.point_cb_scaling;
        fg.num_cr_points = g.num_cr_points;
        fg.point_cr_value = g.point_cr_value;
        fg.point_cr_scaling = g.point_cr_scaling;
        let centre = |v: u8| (i16::from(v) - 128) as i8;
        for (o, &v) in fg.ar_coeffs_y.iter_mut().zip(&g.ar_coeffs_y_plus_128) {
            *o = centre(v);
        }
        for (o, &v) in fg.ar_coeffs_cb.iter_mut().zip(&g.ar_coeffs_cb_plus_128) {
            *o = centre(v);
        }
        for (o, &v) in fg.ar_coeffs_cr.iter_mut().zip(&g.ar_coeffs_cr_plus_128) {
            *o = centre(v);
        }
        fg.cb_mult = g.cb_mult;
        fg.cb_luma_mult = g.cb_luma_mult;
        fg.cb_offset = g.cb_offset;
        fg.cr_mult = g.cr_mult;
        fg.cr_luma_mult = g.cr_luma_mult;
        fg.cr_offset = g.cr_offset;
    }

    let t = &hdr.tile_info;
    pp.tile_cols = t.tile_cols as u8;
    pp.tile_rows = t.tile_rows as u8;
    for (o, &v) in pp
        .width_in_sbs_minus_1
        .iter_mut()
        .zip(&t.width_in_sbs_minus_1)
    {
        *o = v;
    }
    for (o, &v) in pp
        .height_in_sbs_minus_1
        .iter_mut()
        .zip(&t.height_in_sbs_minus_1)
    {
        *o = v;
    }
    pp.tile_count_minus_1 = (t.num_tiles() - 1) as u16;
    pp.context_update_tile_id = t.context_update_tile_id as u16;
    {
        use av1_pic_bits::*;
        pp.pic_info_fields = (u32::from(hdr.frame_type) & 3) << FRAME_TYPE
            | b(hdr.show_frame) << SHOW_FRAME
            | b(hdr.showable_frame) << SHOWABLE_FRAME
            | b(hdr.error_resilient_mode) << ERROR_RESILIENT_MODE
            | b(hdr.disable_cdf_update) << DISABLE_CDF_UPDATE
            | b(hdr.allow_screen_content_tools) << ALLOW_SCREEN_CONTENT_TOOLS
            | b(hdr.force_integer_mv) << FORCE_INTEGER_MV
            | b(hdr.allow_intrabc) << ALLOW_INTRABC
            | b(hdr.use_superres) << USE_SUPERRES
            | b(hdr.allow_high_precision_mv) << ALLOW_HIGH_PRECISION_MV
            | b(hdr.is_motion_mode_switchable) << IS_MOTION_MODE_SWITCHABLE
            | b(hdr.use_ref_frame_mvs) << USE_REF_FRAME_MVS
            | b(hdr.disable_frame_end_update_cdf) << DISABLE_FRAME_END_UPDATE_CDF
            | b(t.uniform_tile_spacing_flag) << UNIFORM_TILE_SPACING_FLAG
            | b(hdr.allow_warped_motion) << ALLOW_WARPED_MOTION;
    }
    pp.superres_scale_denominator = hdr.superres_denom as u8;
    pp.interp_filter = hdr.interpolation_filter;

    let lf = &hdr.loop_filter;
    pp.filter_level = [lf.level[0], lf.level[1]];
    pp.filter_level_u = lf.level[2];
    pp.filter_level_v = lf.level[3];
    {
        use av1_lf_bits::*;
        pp.loop_filter_info_fields = (lf.sharpness & 7) << SHARPNESS_LEVEL
            | u8::from(lf.delta_enabled) << MODE_REF_DELTA_ENABLED
            | u8::from(lf.delta_update) << MODE_REF_DELTA_UPDATE;
    }
    pp.ref_deltas = lf.ref_deltas;
    pp.mode_deltas = lf.mode_deltas;

    let q = &hdr.quant;
    pp.base_qindex = q.base_q_idx;
    pp.y_dc_delta_q = q.delta_q_y_dc;
    pp.u_dc_delta_q = q.delta_q_u_dc;
    pp.u_ac_delta_q = q.delta_q_u_ac;
    pp.v_dc_delta_q = q.delta_q_v_dc;
    pp.v_ac_delta_q = q.delta_q_v_ac;
    {
        use av1_qm_bits::*;
        pp.qmatrix_fields = u16::from(q.using_qmatrix) << USING_QMATRIX
            | (u16::from(q.qm_y) & 15) << QM_Y
            | (u16::from(q.qm_u) & 15) << QM_U
            | (u16::from(q.qm_v) & 15) << QM_V;
    }
    {
        use av1_mode_bits::*;
        pp.mode_control_fields = b(hdr.delta_q_present) << DELTA_Q_PRESENT_FLAG
            | (u32::from(hdr.delta_q_res) & 3) << LOG2_DELTA_Q_RES
            | b(hdr.delta_lf_present) << DELTA_LF_PRESENT_FLAG
            | (u32::from(hdr.delta_lf_res) & 3) << LOG2_DELTA_LF_RES
            | b(hdr.delta_lf_multi) << DELTA_LF_MULTI
            | (u32::from(hdr.tx_mode) & 3) << TX_MODE
            | b(hdr.reference_select) << REFERENCE_SELECT
            | b(hdr.reduced_tx_set) << REDUCED_TX_SET_USED
            | b(hdr.skip_mode_present) << SKIP_MODE_PRESENT;
    }

    let cd = &hdr.cdef;
    pp.cdef_damping_minus_3 = cd.damping_minus_3;
    pp.cdef_bits = cd.bits;
    for i in 0..8 {
        pp.cdef_y_strengths[i] = (cd.y_pri_strength[i] << 2) | (cd.y_sec_strength[i] & 3);
        pp.cdef_uv_strengths[i] = (cd.uv_pri_strength[i] << 2) | (cd.uv_sec_strength[i] & 3);
    }
    {
        use av1_lr_bits::*;
        let lr = &hdr.lr;
        pp.loop_restoration_fields = (u16::from(lr.frame_restoration_type[0]) & 3)
            << YFRAME_RESTORATION_TYPE
            | (u16::from(lr.frame_restoration_type[1]) & 3) << CBFRAME_RESTORATION_TYPE
            | (u16::from(lr.frame_restoration_type[2]) & 3) << CRFRAME_RESTORATION_TYPE
            | (u16::from(lr.unit_shift) & 3) << LR_UNIT_SHIFT
            | (u16::from(lr.uv_shift) & 1) << LR_UV_SHIFT;
    }
    for (i, wm) in pp.wm.iter_mut().enumerate().take(REFS_PER_FRAME) {
        let rf = LAST_FRAME + i;
        wm.wmtype = c_int::from(hdr.gm_type[rf]);
        wm.wmmat[..6].copy_from_slice(&hdr.gm_params[rf]);
        wm.invalid = u8::from(hdr.gm_invalid[rf]);
    }
    pp
}

/// One `VASliceParameterBufferAV1` per tile of `group` (offsets into the
/// group's data).
fn build_slice_params(group: &Av1TileGroup) -> Vec<VASliceParameterBufferAV1> {
    group
        .tiles
        .iter()
        .map(|t| {
            let mut sp: VASliceParameterBufferAV1 = ffi::zeroed();
            sp.slice_data_size = t.size as u32;
            sp.slice_data_offset = t.offset as u32;
            sp.slice_data_flag = VA_SLICE_DATA_FLAG_ALL;
            sp.tile_row = t.tile_row as u16;
            sp.tile_column = t.tile_col as u16;
            sp.tg_start = group.tg_start as u16;
            sp.tg_end = group.tg_end as u16;
            sp
        })
        .collect()
}

/// Hardware AV1 decoder over VA-API (Main profile, 8 and 10 bits).
pub struct VaapiAv1Decoder {
    session: Option<Session>,
    image: Option<VAImage>,
    readback: Readback,
    /// Picks between the paths on each session's first frames read back.
    trial: ReadbackTrial,
    /// `vaDeriveImage` read a frame back in this session, so it can take
    /// over if `vaGetImage` fails.
    derive_works: bool,
    /// `vaGetImage` was forced (test hook): kept across sessions.
    forced_copy: bool,
    /// Reused VA buffer-ID list in `submit` (avoids per-frame allocations).
    buffer_scratch: Vec<VABufferID>,
    name: String,
    parser: Av1Parser,
    slots: [Option<SlotSurfaces>; NUM_REF_FRAMES],
    pending: Option<PendingFrame>,
    /// Skip frames until a key frame (start / after a seek or error).
    need_keyframe: bool,
    /// Seek target: pictures well before it are decoded (they may be
    /// references) but never output.
    seek_floor: Option<f64>,
    /// Frames before the seek floor left undecoded since it was set.
    skipped_decodes: u32,
    available_profiles: Vec<VAProfile>,
    /// Container-level colour, HDR metadata, aspect ratio and rotation.
    track_signal: ColorSignal,
    /// What the metadata OBUs said so far.
    light: StreamLight,
    /// The biggest layer yet of the temporal unit being read, where the
    /// stream has several: only the last one is shown (7.18.1).
    layer: Option<OutPicture>,
    zc: ZeroCopy,
    display: Display,
}

// SAFETY: the VA display and all VA objects are only touched through
// `&mut self`, so the decoder moves between threads but is never shared.
unsafe impl Send for VaapiAv1Decoder {}

impl VaapiAv1Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        if track.codec != VideoCodec::Av1 {
            return Err(PlayerError::UnsupportedCodec(format!(
                "VA-API AV1 decoder got {:?}",
                track.codec
            )));
        }
        super::vaapi_hevc::check_dolby_vision(track)?;
        let display = Display::open()?;
        let mut available_profiles = Vec::new();
        for p in display.profiles()? {
            if p == VAProfileAV1Profile0 && display.entrypoints(p)?.contains(&VAEntrypointVLD) {
                available_profiles.push(p);
            }
        }
        if available_profiles.is_empty() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} ({}) offers no AV1 VLD decoding",
                display.device_path,
                display.vendor()
            )));
        }
        let zc = ZeroCopy::on(&display.device_path);
        let name = format!("vaapi-av1 ({}, {})", display.device_path, display.vendor());
        let mut dec = Self {
            session: None,
            image: None,
            readback: Readback::Derive,
            trial: ReadbackTrial::default(),
            derive_works: false,
            forced_copy: false,
            buffer_scratch: Vec::new(),
            name,
            parser: Av1Parser::new(),
            slots: [None; NUM_REF_FRAMES],
            pending: None,
            need_keyframe: true,
            seek_floor: None,
            skipped_decodes: 0,
            available_profiles,
            track_signal: ColorSignal::from_track(track),
            light: StreamLight::default(),
            layer: None,
            zc,
            display,
        };
        // av1C (MP4 / Matroska): its configOBUs carry the sequence header
        // and static HDR metadata. Some muxers store bare OBUs instead.
        let extra = &track.extra_data;
        let config_obus = if extra.first().is_some_and(|&b| b == 0x81) {
            Av1Config::parse(extra)?.config_obus
        } else {
            extra.clone()
        };
        if !config_obus.is_empty() {
            match split_obus(&config_obus) {
                Ok(obus) => {
                    for obu in obus {
                        dec.handle_config_obu(obu.obu_type, obu.payload);
                    }
                }
                Err(e) => log::warn!("AV1 configOBUs ignored: {e}"),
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

    /// Sequence header and metadata OBUs (from av1C or in-band).
    fn handle_config_obu(&mut self, obu_type: u8, payload: &[u8]) {
        match obu_type {
            OBU_SEQUENCE_HEADER => match self.parser.set_sequence_header(payload) {
                Ok(true) => log::debug!("AV1 sequence header: {:?}", self.parser.seq),
                Ok(false) => {}
                Err(e) => log::warn!("ignoring AV1 sequence header: {e}"),
            },
            OBU_METADATA => {
                if let Err(e) = self.light.take_av1(payload) {
                    log::debug!("ignoring AV1 metadata OBU: {e}");
                }
            }
            _ => {}
        }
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
        self.slots = [None; NUM_REF_FRAMES];
        self.pending = None;
        self.layer = None;
        // Exported dma-bufs keep their own storage; nothing to hold back.
        self.zc.release_all();
        // A new session (size, bit depth, fourcc) can favour the other
        // path: time both again on its first frames.
        self.derive_works = false;
        if !self.forced_copy {
            self.trial = ReadbackTrial::default();
            self.readback = Readback::Derive;
        }
    }

    /// Make the VA session fit the active sequence header. A new session
    /// drops the reference surfaces: returns `false` when `hdr` then cannot
    /// be decoded (it is not a key frame).
    fn ensure_session(&mut self, hdr: &Av1FrameHeader) -> Result<bool> {
        let (profile, rt_format, fourcc, w, h, bit_depth, film_grain) = {
            let seq = self
                .parser
                .seq
                .as_ref()
                .ok_or_else(|| hw_err("AV1 frame without a sequence header"))?;
            let (profile, rt_format, fourcc) = va_format(seq)?;
            (
                profile,
                rt_format,
                fourcc,
                seq.max_width(),
                seq.max_height(),
                seq.color.bit_depth,
                seq.film_grain_params_present,
            )
        };
        if !self.available_profiles.contains(&profile) {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} is not offered by {}",
                profile_name(profile),
                self.display.device_path
            )));
        }
        if let Some(s) = &self.session {
            if s.profile == profile
                && s.bit_depth == bit_depth
                && (s.width, s.height) == (w, h)
                && s.film_grain == film_grain
            {
                return Ok(true);
            }
        }
        self.destroy_session();
        let count = surface_count(film_grain) as c_uint;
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
                "VA-API AV1 session: {} {}-bit {w}x{h}, {count} surfaces on {}",
                profile_name(profile),
                bit_depth,
                self.display.device_path
            );
            self.session = Some(Session {
                profile,
                fourcc,
                config,
                context,
                surfaces,
                width: w,
                height: h,
                bit_depth,
                film_grain,
            });
        }
        if hdr.frame_type != KEY_FRAME {
            self.need_keyframe = true;
            return Ok(false);
        }
        Ok(true)
    }

    fn pick_surface(&mut self, also_busy: Option<VASurfaceID>) -> Result<VASurfaceID> {
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session for the AV1 frame"))?;
        let slots = &self.slots;
        let pending_target = self.pending.as_ref().and_then(|p| p.target);
        let layer = self.layer.map(|l| l.surface);
        self.zc
            .pick_free(&session.surfaces, |s| {
                Some(s) == also_busy
                    || Some(s) == layer
                    || slots
                        .iter()
                        .flatten()
                        .any(|slot| slot.surface == s || slot.display == s)
                    || pending_target.is_some_and(|t| t.surface == s || t.display == s)
            })
            .ok_or_else(|| hw_err("no free VA surface for the AV1 frame"))
    }

    /// Colour description of the active sequence's pictures.
    fn picture_color(&self, height: u32) -> PictureColor {
        let seq_signal = self
            .parser
            .seq
            .as_ref()
            .map(|s| s.color.color_signal())
            .unwrap_or_default();
        ColorSignal {
            hdr_metadata: self.light.metadata,
            ..seq_signal
        }
        .or(&self.track_signal)
        .resolve(Av1ColorConfig::guess_color_space(height))
    }

    fn out_picture(&self, slot: &SlotSurfaces, pts_secs: f64) -> OutPicture {
        OutPicture {
            surface: slot.display,
            width: slot.width,
            height: slot.height,
            bit_depth: self.session.as_ref().map_or(8, |s| s.bit_depth),
            color: self.picture_color(slot.height),
            chroma_location: crate::ChromaLocation::from_av1(
                self.parser
                    .seq
                    .as_ref()
                    .map_or(0, |s| s.color.chroma_sample_position),
            ),
            pts_secs,
        }
    }

    /// A frame header OBU (or the header of an `OBU_FRAME`) arrived.
    fn begin_frame(
        &mut self,
        hdr: Av1FrameHeader,
        pts_secs: f64,
        out: &mut Vec<Decoded>,
    ) -> Result<()> {
        if hdr.show_existing_frame {
            let idx = hdr.frame_to_show_map_idx as usize;
            let Some(slot) = self.slots[idx] else {
                log::debug!("AV1 show_existing_frame of slot {idx} without a picture");
                return Ok(());
            };
            if hdr.frame_type == KEY_FRAME {
                // The frame loading process: the key frame becomes every
                // reference and decoding restarts from it.
                self.slots = [Some(slot); NUM_REF_FRAMES];
                self.need_keyframe = false;
            } else if self.need_keyframe {
                return Ok(());
            }
            self.parser.finish_frame(&hdr);
            return self.show(&slot, pts_secs, out);
        }
        let mut pending = PendingFrame {
            hdr,
            target: None,
            pts_secs,
            groups: Vec::new(),
            next_tile: 0,
        };
        let hdr = &pending.hdr;
        if self.need_keyframe && hdr.frame_type != KEY_FRAME {
            log::debug!("skipping AV1 frame before a key frame");
            self.pending = Some(pending);
            return Ok(());
        }
        if !self.ensure_session(hdr)? {
            self.pending = Some(pending);
            return Ok(());
        }
        let refs_ok = hdr.frame_type == KEY_FRAME && hdr.show_frame
            || hdr.is_intra()
            || hdr
                .ref_frame_idx
                .iter()
                .all(|&i| self.slots[i as usize].is_some());
        if !refs_ok {
            log::warn!(
                "AV1 frame references missing slots {:?}; waiting for a key frame",
                hdr.ref_frame_idx
            );
            self.need_keyframe = true;
            self.pending = Some(pending);
            return Ok(());
        }
        if skips_before_floor(hdr, self.seek_floor, pts_secs) {
            // Never output, and nothing is kept from it: no surface, no
            // tile data, no submit (`finish_frame` drops target-less
            // frames, and the parser keeps nothing from it either).
            self.skipped_decodes += 1;
            self.pending = Some(pending);
            return Ok(());
        }
        let surface = self.pick_surface(None)?;
        let display = if hdr.film_grain.apply_grain {
            self.pick_surface(Some(surface))?
        } else {
            surface
        };
        pending.target = Some(SlotSurfaces {
            surface,
            display,
            width: hdr.upscaled_width,
            height: hdr.frame_height,
        });
        self.pending = Some(pending);
        Ok(())
    }

    /// A tile group of the pending frame (`data`: from the tile group
    /// header on).
    fn tile_group(&mut self, data: &[u8], out: &mut Vec<Decoded>) -> Result<()> {
        let Some(pending) = self.pending.as_mut() else {
            log::debug!("AV1 tile group without a frame header");
            return Ok(());
        };
        let group = match Av1TileGroup::parse(data, &pending.hdr) {
            Ok(g) => g,
            Err(e) => {
                log::warn!("dropping AV1 frame with a corrupt tile group: {e}");
                self.pending = None;
                self.need_keyframe = true;
                return Ok(());
            }
        };
        if group.tg_start != pending.next_tile {
            log::warn!(
                "AV1 tile group starts at tile {} (expected {}); dropping the frame",
                group.tg_start,
                pending.next_tile
            );
            self.pending = None;
            self.need_keyframe = true;
            return Ok(());
        }
        pending.next_tile = group.tg_end + 1;
        let last = group.is_last(&pending.hdr);
        if pending.target.is_some() {
            pending
                .groups
                .push((data.to_vec(), build_slice_params(&group)));
        }
        if last {
            let frame = self.pending.take().expect("pending frame");
            self.finish_frame(frame, out)?;
        }
        Ok(())
    }

    /// All tiles of `frame` arrived: decode it and update the references.
    fn finish_frame(&mut self, frame: PendingFrame, out: &mut Vec<Decoded>) -> Result<()> {
        let Some(target) = frame.target else {
            return Ok(());
        };
        let hdr = &frame.hdr;
        let pp = {
            let seq = self
                .parser
                .seq
                .as_ref()
                .ok_or_else(|| hw_err("AV1 frame without a sequence header"))?;
            let refs = self
                .slots
                .map(|s| s.map_or(VA_INVALID_SURFACE, |s| s.surface));
            build_picture_params(seq, hdr, refs, target.surface, target.display)
        };
        self.submit(pp, &frame.groups, target.surface)?;
        self.parser.finish_frame(hdr);
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if hdr.refresh_frame_flags & (1 << i) != 0 {
                *slot = Some(target);
            }
        }
        if hdr.frame_type == KEY_FRAME {
            self.need_keyframe = false;
        }
        // Every frame is decoded even before the seek floor (references,
        // CDFs and motion fields carry over); only output is skipped.
        if hdr.show_frame {
            self.show(&target, frame.pts_secs, out)?;
        }
        Ok(())
    }

    /// Hands a picture out, unless nobody sees it; one of several layers
    /// waits for the end of its temporal unit.
    fn show(
        &mut self,
        slot: &SlotSurfaces,
        pts_secs: f64,
        out: &mut Vec<Decoded>,
    ) -> Result<()> {
        if below_seek_floor(self.seek_floor, pts_secs) {
            return Ok(());
        }
        let pic = self.out_picture(slot, pts_secs);
        if self.parser.seq.as_ref().is_some_and(|s| s.spatial_layers() > 1) {
            self.layer = Some(pic);
        } else {
            out.push(self.emit(pic)?);
        }
        Ok(())
    }

    fn create_buffer<T>(
        &self,
        context: VAContextID,
        ty: VABufferType,
        data: &[T],
        elements: usize,
    ) -> Result<VABufferID> {
        self.display
            .create_buffer_elements(context, ty, data, elements)
    }

    fn submit(
        &mut self,
        pp: VADecPictureParameterBufferAV1,
        groups: &[(Vec<u8>, Vec<VASliceParameterBufferAV1>)],
        surface: VASurfaceID,
    ) -> Result<()> {
        let context = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?
            .context;
        let mut buffers = std::mem::take(&mut self.buffer_scratch);
        buffers.clear();
        buffers.reserve(1 + groups.len() * 2);
        let result = (|| -> Result<()> {
            buffers.push(self.create_buffer(context, VAPictureParameterBufferType, &[pp], 1)?);
            for (data, params) in groups {
                buffers.push(self.create_buffer(
                    context,
                    VASliceParameterBufferType,
                    params,
                    params.len(),
                )?);
                buffers.push(self.create_buffer(context, VASliceDataBufferType, data, 1)?);
            }
            let api = self.api();
            let dpy = self.dpy();
            unsafe {
                self.display.check(
                    (api.vaBeginPicture)(dpy, context, surface),
                    "vaBeginPicture",
                )?;
                let status = (api.vaRenderPicture)(
                    dpy,
                    context,
                    buffers.as_mut_ptr(),
                    buffers.len() as c_int,
                );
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

    fn decode_packet(&mut self, packet: &Packet) -> Result<Vec<Decoded>> {
        let mut out = Vec::new();
        let obus = match split_obus(&packet.data) {
            Ok(o) => o,
            Err(e) => {
                log::warn!("dropping corrupt AV1 temporal unit: {e}");
                self.pending = None;
                self.need_keyframe = true;
                return Ok(out);
            }
        };
        for obu in obus {
            if obu.has_extension
                && self
                    .parser
                    .seq
                    .as_ref()
                    .is_some_and(|s| !s.in_operating_point(obu.temporal_id, obu.spatial_id))
            {
                continue;
            }
            match obu.obu_type {
                OBU_SEQUENCE_HEADER | OBU_METADATA => {
                    self.handle_config_obu(obu.obu_type, obu.payload)
                }
                OBU_TEMPORAL_DELIMITER => {
                    if self.pending.take().is_some() {
                        log::warn!("AV1 temporal unit ended inside a frame; dropped it");
                        self.need_keyframe = true;
                    }
                }
                OBU_FRAME_HEADER | OBU_REDUNDANT_FRAME_HEADER | OBU_FRAME => {
                    if obu.obu_type != OBU_FRAME && self.pending.is_some() {
                        // A redundant copy of the header being decoded.
                        continue;
                    }
                    let hdr = match self.parser.parse_frame_header(
                        obu.payload,
                        obu.temporal_id,
                        obu.spatial_id,
                    ) {
                        Ok(h) => h,
                        Err(e) => {
                            if self.need_keyframe {
                                log::debug!("skipping AV1 frame before a key frame: {e}");
                            } else {
                                log::warn!("dropping corrupt AV1 frame header: {e}");
                                self.need_keyframe = true;
                            }
                            self.pending = None;
                            continue;
                        }
                    };
                    let header_bytes = hdr.header_bytes;
                    let show_existing = hdr.show_existing_frame;
                    self.begin_frame(hdr, packet.pts_secs, &mut out)?;
                    if obu.obu_type == OBU_FRAME && !show_existing {
                        let data = obu.payload.get(header_bytes..).unwrap_or_default();
                        self.tile_group(data, &mut out)?;
                    }
                }
                OBU_TILE_GROUP => self.tile_group(obu.payload, &mut out)?,
                _ => {}
            }
        }
        if let Some(layer) = self.layer.take() {
            out.push(self.emit(layer)?);
        }
        Ok(out)
    }

    /// Output `pic` as a DMA-BUF (during `decode_dmabuf`) or a CPU copy.
    fn emit(&mut self, pic: OutPicture) -> Result<Decoded> {
        if self.zc.active {
            let info = ExportInfo {
                display_width: pic.width,
                display_height: pic.height,
                pts_secs: pic.pts_secs,
                format: pic.format(),
                color: pic.color,
                crop_origin: (0, 0),
                chroma_location: pic.chroma_location,
            };
            return Ok(Decoded::DmaBuf(self.zc.export(
                &self.display,
                pic.surface,
                info,
            )?));
        }
        let mut frame = self.read_frame(&pic)?;
        frame.chroma_location = pic.chroma_location;
        Ok(Decoded::Frame(frame))
    }

    /// Sync `pic`'s surface and copy it out as an NV12 / P010 frame,
    /// timing the readback paths on the session's first frames (see
    /// [`ReadbackTrial`]).
    fn read_frame(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        unsafe {
            let status = (self.api().vaSyncSurface)(self.dpy(), pic.surface);
            self.display.check(status, "vaSyncSurface")?;
        }
        let trial = self.trial.next();
        let path = trial.unwrap_or(self.readback);
        let fourcc = pic.fourcc();
        if path == Readback::GetImage && trial.is_some() {
            // Creating the image is a one-time setup cost, not the path's.
            if let Err(e) = self.ensure_image(fourcc) {
                log::info!("vaCreateImage failed ({e}), keeping vaDeriveImage");
                self.trial.stop();
                self.readback = Readback::Derive;
                return self.read_derived_or_copied(pic);
            }
        }
        let started = Instant::now();
        let frame = match path {
            Readback::Derive => match self.derive_frame(pic) {
                Some(frame) => frame,
                None => {
                    self.trial.stop();
                    self.readback = Readback::GetImage;
                    return self.get_image_frame(pic);
                }
            },
            Readback::GetImage => match self.get_image_frame(pic) {
                Ok(frame) => frame,
                Err(e) if self.derive_works && !self.forced_copy => {
                    log::info!("vaGetImage failed ({e}), keeping vaDeriveImage");
                    self.trial.stop();
                    self.readback = Readback::Derive;
                    return self.read_derived_or_copied(pic);
                }
                Err(e) => return Err(e),
            },
        };
        let took = started.elapsed();
        self.readback = path;
        if let Some(keep) = self.trial.record(path, took) {
            let (derive, get_image) = self.trial.medians();
            log::info!(
                "VA AV1 readback: vaDeriveImage {:.2} ms, vaGetImage {:.2} ms per frame: keeping {}",
                derive.as_secs_f64() * 1e3,
                get_image.as_secs_f64() * 1e3,
                readback_name(keep)
            );
            self.readback = keep;
        }
        Ok(frame)
    }

    fn read_derived_or_copied(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        if let Some(frame) = self.derive_frame(pic) {
            return Ok(frame);
        }
        self.readback = Readback::GetImage;
        self.get_image_frame(pic)
    }

    fn derive_frame(&mut self, pic: &OutPicture) -> Option<VideoFrame> {
        let fourcc = pic.fourcc();
        let dpy = self.dpy();
        let mut image = VAImage::default();
        let status = unsafe { (self.api().vaDeriveImage)(dpy, pic.surface, &mut image) };
        if status != VA_STATUS_SUCCESS {
            log::info!("vaDeriveImage unsupported (VAStatus {status:#x}), using vaGetImage");
            return None;
        }
        let frame = if image.format.fourcc == fourcc {
            match self.copy_image(&image, pic) {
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

    fn ensure_image(&mut self, fourcc: u32) -> Result<VAImage> {
        if let Some(img) = self.image.filter(|img| img.format.fourcc == fourcc) {
            return Ok(img);
        }
        let (w, h) = self
            .session
            .as_ref()
            .map(|s| (s.width, s.height))
            .ok_or_else(|| hw_err("no VA session"))?;
        let dpy = self.dpy();
        if let Some(old) = self.image.take() {
            unsafe {
                (self.api().vaDestroyImage)(dpy, old.image_id);
            }
        }
        let bpp = if fourcc == VA_FOURCC_P010 { 24 } else { 12 };
        let mut format = self.display.image_format(fourcc, bpp);
        let mut image = VAImage::default();
        unsafe {
            let status =
                (self.api().vaCreateImage)(dpy, &mut format, w as c_int, h as c_int, &mut image);
            self.display.check(status, "vaCreateImage")?;
        }
        self.image = Some(image);
        Ok(image)
    }

    fn get_image_frame(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        let image = self.ensure_image(pic.fourcc())?;
        if pic.width > u32::from(image.width) || pic.height > u32::from(image.height) {
            return Err(hw_err(format!(
                "AV1 picture {}x{} exceeds the {}x{} readback image",
                pic.width, pic.height, image.width, image.height
            )));
        }
        unsafe {
            let status = (self.api().vaGetImage)(
                self.dpy(),
                pic.surface,
                0,
                0,
                image.width as c_uint,
                image.height as c_uint,
                image.image_id,
            );
            self.display.check(status, "vaGetImage")?;
        }
        self.copy_image(&image, pic)
    }

    fn copy_image(&self, image: &VAImage, pic: &OutPicture) -> Result<VideoFrame> {
        if image.num_planes < 2 {
            return Err(hw_err(format!(
                "{:#x} image has {} planes",
                image.format.fourcc, image.num_planes
            )));
        }
        let bps = if pic.bit_depth > 8 { 2 } else { 1 };
        let (w, h) = (pic.width as usize, pic.height as usize);
        let (yp, uvp) = (image.pitches[0] as usize, image.pitches[1] as usize);
        let (yo, uvo) = (image.offsets[0] as usize, image.offsets[1] as usize);
        let y_row = w * bps;
        let uv_row = w.div_ceil(2) * 2 * bps;
        let uv_h = h.div_ceil(2);
        let size = image.data_size as usize;
        let y_end = yo + (h - 1) * yp + y_row;
        let uv_end = uvo + (uv_h - 1) * uvp + uv_row;
        if y_row > yp || uv_row > uvp || y_end > size || uv_end > size {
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
        let y_plane = copy_plane(&data[yo..], yp, h, y_row);
        let uv_plane = copy_plane(&data[uvo..], uvp, uv_h, uv_row);
        unsafe {
            (api.vaUnmapBuffer)(dpy, image.buf);
        }
        Ok(zerocopy::video_frame(
            pic.width,
            pic.height,
            pic.pts_secs,
            pic.format(),
            &pic.color,
            y_plane,
            y_row as u32,
            uv_plane,
            uv_row as u32,
        ))
    }

    /// Whether frames are read back with `vaDeriveImage` (false once the
    /// driver forced the `vaCreateImage` + `vaGetImage` copy path).
    pub fn uses_derive_image(&self) -> bool {
        self.readback == Readback::Derive
    }

    /// Always read back through `vaGetImage`, in this and later sessions
    /// (test hook for the fallback).
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn force_get_image(&mut self) {
        self.forced_copy = true;
        self.trial.stop();
        self.readback = Readback::GetImage;
    }

    /// The VA profile in use, once the first key frame configured a session.
    pub fn active_profile(&self) -> Option<String> {
        self.session.as_ref().map(|s| profile_name(s.profile))
    }

    /// Output pixel format of the active session (NV12 or P010).
    pub fn output_format(&self) -> Option<PixelFormat> {
        self.session.as_ref().map(|s| {
            if s.fourcc == VA_FOURCC_P010 {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            }
        })
    }
}

impl VideoDecoder for VaapiAv1Decoder {
    fn name(&self) -> &str {
        &self.name
    }

    /// Decode one packet: an AV1 temporal unit (MP4 / Matroska sample or a
    /// low-overhead OBU stream chunk).
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.decode_packet(packet).map(zerocopy::into_frames)
    }

    /// AV1 outputs every shown frame at once: nothing is held back. A frame
    /// whose tile groups never completed is dropped.
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if self.pending.take().is_some_and(|p| p.target.is_some()) {
            log::warn!("AV1 stream ended inside a frame; dropped it");
        }
        self.need_keyframe = true;
        Ok(Vec::new())
    }

    fn reset(&mut self) -> Result<()> {
        self.parser.reset();
        self.slots = [None; NUM_REF_FRAMES];
        self.pending = None;
        self.layer = None;
        self.need_keyframe = true;
        self.seek_floor = None;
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
                "vaapi-av1: {} frames before the seek floor not decoded",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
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
        self.flush()?;
        Ok(Some(Vec::new()))
    }
}

impl Drop for VaapiAv1Decoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

/// VA surfaces of a session: the reference slots, the frame being
/// decoded and a spare, plus [`OUTPUT_HOLD`] for exported frames still
/// alive. A sequence with film grain needs a display surface next to
/// each slot and the current frame (the driver writes the grained copy
/// there), which at 4K 10-bit is ~150-250 MB more video memory, so only
/// those sessions get them.
fn surface_count(film_grain: bool) -> usize {
    if film_grain {
        2 * NUM_REF_FRAMES + 3 + OUTPUT_HOLD
    } else {
        NUM_REF_FRAMES + 2 + OUTPUT_HOLD
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::av1::{
        tests::write_sequence_header, Av1Tile, GM_ROTZOOM, IDENTITY_GM, INTER_FRAME,
        RESTORE_SGRPROJ, RESTORE_WIENER, TX_MODE_SELECT,
    };

    #[test]
    fn seek_floor_skips_only_pictures_well_before_it() {
        assert!(!below_seek_floor(None, 0.0));
        assert!(below_seek_floor(Some(10.0), 9.8));
        assert!(!below_seek_floor(Some(10.0), 9.9));
        assert!(!below_seek_floor(Some(10.0), 12.0));
    }

    #[test]
    fn only_unreferenced_frames_well_before_the_floor_go_undecoded() {
        let mut h = sample_header();
        // Refreshes slots 1 and 2: later frames predict from it.
        assert!(!skips_before_floor(&h, Some(10.0), 2.0));
        h.refresh_frame_flags = 0;
        assert!(skips_before_floor(&h, Some(10.0), 2.0));
        // Within the output slack, or no floor: decoded and shown.
        assert!(!skips_before_floor(&h, Some(10.0), 9.9));
        assert!(!skips_before_floor(&h, None, 2.0));
        h.show_existing_frame = true;
        assert!(!skips_before_floor(&h, Some(10.0), 2.0));
    }

    #[test]
    fn film_grain_surfaces_only_when_signalled() {
        assert_eq!(surface_count(true), 2 * NUM_REF_FRAMES + 3 + OUTPUT_HOLD);
        assert_eq!(surface_count(false), NUM_REF_FRAMES + 2 + OUTPUT_HOLD);
    }

    #[test]
    fn va_formats() {
        let mut seq = Av1SequenceHeader::parse(&write_sequence_header(false, false)).unwrap();
        assert_eq!(
            va_format(&seq).unwrap(),
            (VAProfileAV1Profile0, VA_RT_FORMAT_YUV420, VA_FOURCC_NV12)
        );
        seq.color.bit_depth = 10;
        assert_eq!(
            va_format(&seq).unwrap(),
            (VAProfileAV1Profile0, VA_RT_FORMAT_YUV420_10, VA_FOURCC_P010)
        );
        seq.color.bit_depth = 12;
        assert!(matches!(
            va_format(&seq),
            Err(PlayerError::UnsupportedCodec(_))
        ));
        seq.color.bit_depth = 8;
        seq.color.mono_chrome = true;
        assert!(va_format(&seq).is_err());
        seq.color.mono_chrome = false;
        seq.seq_profile = 1;
        assert!(va_format(&seq).is_err());
    }

    fn sample_header() -> Av1FrameHeader {
        let mut h = Av1FrameHeader {
            frame_type: INTER_FRAME,
            show_frame: true,
            showable_frame: true,
            order_hint: 37,
            primary_ref_frame: 2,
            refresh_frame_flags: 0b0000_0110,
            upscaled_width: 1920,
            frame_width: 1920,
            frame_height: 1080,
            superres_denom: 8,
            ref_frame_idx: [0, 1, 2, 3, 4, 5, 6],
            allow_high_precision_mv: true,
            interpolation_filter: 4,
            is_motion_mode_switchable: true,
            use_ref_frame_mvs: true,
            reference_select: true,
            skip_mode_present: true,
            allow_warped_motion: true,
            tx_mode: TX_MODE_SELECT,
            delta_q_present: true,
            delta_q_res: 2,
            gm_params: [IDENTITY_GM; 8],
            ..Default::default()
        };
        h.tile_info.uniform_tile_spacing_flag = true;
        h.tile_info.tile_cols = 2;
        h.tile_info.tile_rows = 1;
        h.tile_info.width_in_sbs_minus_1 = vec![14, 14];
        h.tile_info.height_in_sbs_minus_1 = vec![16];
        h.tile_info.context_update_tile_id = 1;
        h.quant.base_q_idx = 120;
        h.quant.delta_q_u_ac = -4;
        h.quant.using_qmatrix = true;
        h.quant.qm_y = 3;
        h.quant.qm_u = 9;
        h.quant.qm_v = 15;
        h.segmentation.enabled = true;
        h.segmentation.update_data = true;
        h.segmentation.feature_enabled[3][0] = true;
        h.segmentation.feature_data[3][0] = -20;
        h.segmentation.feature_enabled[3][5] = true;
        h.segmentation.feature_data[3][5] = 4;
        h.loop_filter.level = [8, 9, 10, 11];
        h.loop_filter.sharpness = 5;
        h.loop_filter.delta_enabled = true;
        h.cdef.damping_minus_3 = 2;
        h.cdef.bits = 1;
        h.cdef.y_pri_strength[1] = 15;
        h.cdef.y_sec_strength[1] = 3;
        h.cdef.uv_pri_strength[0] = 2;
        h.cdef.uv_sec_strength[0] = 1;
        h.lr.frame_restoration_type = [RESTORE_WIENER, 0, RESTORE_SGRPROJ];
        h.lr.unit_shift = 2;
        h.lr.uv_shift = 1;
        h.gm_type[LAST_FRAME + 1] = GM_ROTZOOM;
        h.gm_params[LAST_FRAME + 1] = [100, -200, 70000, 300, -300, 70000];
        h.gm_invalid[LAST_FRAME + 2] = true;
        h.film_grain.apply_grain = true;
        h.film_grain.update_grain = true;
        h.film_grain.grain_seed = 0xbeef;
        h.film_grain.num_y_points = 2;
        h.film_grain.point_y_value[1] = 200;
        h.film_grain.ar_coeff_lag = 3;
        h.film_grain.ar_coeffs_y_plus_128[0] = 100;
        h.film_grain.ar_coeffs_cr_plus_128[24] = 255;
        h.film_grain.cb_offset = 300;
        h.film_grain.overlap_flag = true;
        h
    }

    #[test]
    fn picture_params_carry_the_frame_header() {
        let seq = Av1SequenceHeader::parse(&write_sequence_header(false, true)).unwrap();
        let h = sample_header();
        let refs = [10, 11, 12, 13, 14, 15, 16, VA_INVALID_SURFACE];
        let pp = build_picture_params(&seq, &h, refs, 20, 21);
        assert_eq!(
            (pp.profile, pp.order_hint_bits_minus_1, pp.bit_depth_idx),
            (0, 6, 0)
        );
        assert_eq!(pp.matrix_coefficients, 9);
        let seq_bits = pp.seq_info_fields;
        assert_ne!(seq_bits & 1 << av1_seq_bits::ENABLE_ORDER_HINT, 0);
        assert_ne!(seq_bits & 1 << av1_seq_bits::COLOR_RANGE, 0);
        assert_ne!(seq_bits & 1 << av1_seq_bits::SUBSAMPLING_X, 0);
        assert_ne!(seq_bits & 1 << av1_seq_bits::FILM_GRAIN_PARAMS_PRESENT, 0);
        assert_eq!(seq_bits & 1 << av1_seq_bits::ENABLE_DUAL_FILTER, 0);
        assert_eq!((pp.current_frame, pp.current_display_picture), (20, 21));
        assert_eq!(
            (pp.frame_width_minus1, pp.frame_height_minus1),
            (1919, 1079)
        );
        assert_eq!(pp.ref_frame_map, refs);
        assert_eq!(pp.ref_frame_idx, [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!((pp.primary_ref_frame, pp.order_hint), (2, 37));
        assert_eq!(pp.seg_info.segment_info_fields, 0b1001);
        assert_eq!(pp.seg_info.feature_mask[3], 0b10_0001);
        assert_eq!(pp.seg_info.feature_data[3][0], -20);
        assert_eq!(pp.seg_info.feature_data[3][5], 4);
        let fg = pp.film_grain_info;
        assert_eq!(fg.film_grain_info_fields, 1 | 3 << 4 | 1 << 10);
        assert_eq!(
            (fg.grain_seed, fg.num_y_points, fg.point_y_value[1]),
            (0xbeef, 2, 200)
        );
        assert_eq!(
            (fg.ar_coeffs_y[0], fg.ar_coeffs_cr[24], fg.ar_coeffs_cb[0]),
            (-28, 127, -128)
        );
        assert_eq!(fg.cb_offset, 300);
        assert_eq!(
            (pp.tile_cols, pp.tile_rows, pp.tile_count_minus_1),
            (2, 1, 1)
        );
        assert_eq!(&pp.width_in_sbs_minus_1[..3], &[14, 14, 0]);
        assert_eq!(pp.height_in_sbs_minus_1[0], 16);
        assert_eq!(pp.context_update_tile_id, 1);
        let pic = pp.pic_info_fields;
        use av1_pic_bits::*;
        assert_eq!(pic & 3, u32::from(INTER_FRAME));
        for bit in [
            SHOW_FRAME,
            SHOWABLE_FRAME,
            ALLOW_HIGH_PRECISION_MV,
            IS_MOTION_MODE_SWITCHABLE,
            USE_REF_FRAME_MVS,
            UNIFORM_TILE_SPACING_FLAG,
            ALLOW_WARPED_MOTION,
        ] {
            assert_ne!(pic & 1 << bit, 0, "bit {bit}");
        }
        assert_eq!(pic & 1 << ERROR_RESILIENT_MODE, 0);
        assert_eq!((pp.superres_scale_denominator, pp.interp_filter), (8, 4));
        assert_eq!(
            (pp.filter_level, pp.filter_level_u, pp.filter_level_v),
            ([8, 9], 10, 11)
        );
        assert_eq!(pp.loop_filter_info_fields, 5 | 1 << 3);
        assert_eq!(pp.ref_deltas, [1, 0, 0, 0, -1, 0, -1, -1]);
        assert_eq!((pp.base_qindex, pp.u_ac_delta_q), (120, -4));
        assert_eq!(pp.qmatrix_fields, 1 | 3 << 1 | 9 << 5 | 15 << 9);
        assert_eq!(
            pp.mode_control_fields,
            1 | 2 << 1 | 2 << 7 | 1 << 9 | 1 << 11
        );
        assert_eq!((pp.cdef_damping_minus_3, pp.cdef_bits), (2, 1));
        assert_eq!((pp.cdef_y_strengths[1], pp.cdef_uv_strengths[0]), (63, 9));
        assert_eq!(pp.loop_restoration_fields, 1 | 2 << 4 | 2 << 6 | 1 << 8);
        assert_eq!(pp.wm[1].wmtype, GM_ROTZOOM as c_int);
        assert_eq!(pp.wm[1].wmmat, [100, -200, 70000, 300, -300, 70000, 0, 0]);
        assert_eq!((pp.wm[0].wmtype, pp.wm[0].wmmat[2]), (0, 1 << 16));
        assert_eq!((pp.wm[1].invalid, pp.wm[2].invalid), (0, 1));
        assert!(pp.anchor_frames_list.is_null());

        // A shown key frame names no references; no grain means one surface.
        let mut key = sample_header();
        key.frame_type = KEY_FRAME;
        key.film_grain = Default::default();
        let pp = build_picture_params(&seq, &key, refs, 20, 20);
        assert_eq!(pp.ref_frame_map, [VA_INVALID_SURFACE; 8]);
        assert_eq!(pp.film_grain_info.film_grain_info_fields, 0);
    }

    #[test]
    fn slice_params_per_tile() {
        let group = Av1TileGroup {
            tg_start: 2,
            tg_end: 3,
            tiles: vec![
                Av1Tile {
                    tile_row: 1,
                    tile_col: 0,
                    offset: 1,
                    size: 100,
                },
                Av1Tile {
                    tile_row: 1,
                    tile_col: 1,
                    offset: 103,
                    size: 50,
                },
            ],
        };
        let sp = build_slice_params(&group);
        assert_eq!(sp.len(), 2);
        assert_eq!((sp[0].slice_data_offset, sp[0].slice_data_size), (1, 100));
        assert_eq!((sp[1].slice_data_offset, sp[1].slice_data_size), (103, 50));
        assert_eq!((sp[1].tile_row, sp[1].tile_column), (1, 1));
        assert_eq!((sp[0].tg_start, sp[0].tg_end), (2, 3));
        assert_eq!(sp[0].slice_data_flag, VA_SLICE_DATA_FLAG_ALL);
    }
}
