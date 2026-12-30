//! VP9 bitstream: superframe splitting, the uncompressed frame header
//! (VP9 Bitstream & Decoding Process Specification v0.6, section 6.2) with
//! the state it carries between frames (loop filter deltas, segmentation
//! features, colour config), the per-segment dequantiser / loop filter
//! level derivation a VA-API driver expects, and the 8-slot reference
//! frame pool.
//!
//! The compressed header and tile data are left to the hardware.

use super::{BitReader, ColorSignal};
use crate::{ColorRange, ColorSpace, PlayerError, Result};
use veylo_base::log;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

/// Number of reference frame slots (`NUM_REF_FRAMES`).
pub const NUM_REF_FRAMES: usize = 8;
/// Number of segments (`MAX_SEGMENTS`).
pub const MAX_SEGMENTS: usize = 8;
/// Segment feature: alternate quantizer.
pub const SEG_LVL_ALT_Q: usize = 0;
/// Segment feature: alternate loop filter level.
pub const SEG_LVL_ALT_L: usize = 1;
/// Segment feature: fixed reference frame.
pub const SEG_LVL_REF_FRAME: usize = 2;
/// Segment feature: skip residual / force ZEROMV.
pub const SEG_LVL_SKIP: usize = 3;
const SEG_LVL_MAX: usize = 4;
const SEGMENTATION_FEATURE_BITS: [u32; SEG_LVL_MAX] = [8, 6, 2, 0];
const SEGMENTATION_FEATURE_SIGNED: [bool; SEG_LVL_MAX] = [true, true, false, false];
const MAX_LOOP_FILTER: i32 = 63;
const FRAME_SYNC_CODE: u32 = 0x49_83_42;

/// Split a VP9 packet into its frames in decode order. A superframe ends
/// with an index (`marker`, frame sizes, `marker`) where the marker byte is
/// `0b110mmfff`; anything without a valid index is a single frame.
/// Zero-sized entries are dropped.
pub fn split_vp9_superframe(data: &[u8]) -> Vec<&[u8]> {
    let Some(&last) = data.last() else {
        return Vec::new();
    };
    if last & 0xe0 == 0xc0 {
        let frames = (last & 0x7) as usize + 1;
        let mag = ((last >> 3) & 0x3) as usize + 1;
        let index_size = 2 + mag * frames;
        if data.len() >= index_size && data[data.len() - index_size] == last {
            let index = &data[data.len() - index_size + 1..data.len() - 1];
            let payload = &data[..data.len() - index_size];
            let mut out = Vec::with_capacity(frames);
            let mut offset = 0usize;
            for entry in index.chunks_exact(mag) {
                let size = entry
                    .iter()
                    .rev()
                    .fold(0usize, |acc, &b| (acc << 8) | b as usize);
                let Some(end) = offset.checked_add(size).filter(|&e| e <= payload.len()) else {
                    log::warn!("VP9 superframe index exceeds the packet; decoding it whole");
                    return vec![data];
                };
                if size > 0 {
                    out.push(&payload[offset..end]);
                }
                offset = end;
            }
            return out;
        }
    }
    vec![data]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vp9FrameType {
    #[default]
    Key,
    Inter,
}

/// `color_space` of the colour config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vp9ColorSpace {
    #[default]
    Unknown,
    Bt601,
    Bt709,
    Smpte170,
    Smpte240,
    Bt2020,
    Reserved,
    Rgb,
}

impl Vp9ColorSpace {
    fn from_raw(v: u32) -> Self {
        match v {
            1 => Self::Bt601,
            2 => Self::Bt709,
            3 => Self::Smpte170,
            4 => Self::Smpte240,
            5 => Self::Bt2020,
            6 => Self::Reserved,
            7 => Self::Rgb,
            _ => Self::Unknown,
        }
    }
}

/// Bit depth, colour space and chroma subsampling (`color_config()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9ColorConfig {
    pub bit_depth: u8,
    pub color_space: Vp9ColorSpace,
    /// `true` = full (studio swing off) range.
    pub color_range: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
}

impl Default for Vp9ColorConfig {
    /// What profile 0 intra-only frames imply: 8-bit 4:2:0 BT.601.
    fn default() -> Self {
        Self {
            bit_depth: 8,
            color_space: Vp9ColorSpace::Bt601,
            color_range: false,
            subsampling_x: true,
            subsampling_y: true,
        }
    }
}

impl Vp9ColorConfig {
    /// YUV matrix for presentation. Unspecified spaces follow the usual
    /// SD/HD convention on the coded height.
    pub fn matrix(&self, height: u32) -> ColorSpace {
        match self.color_space {
            Vp9ColorSpace::Bt601 | Vp9ColorSpace::Smpte170 => ColorSpace::Bt601,
            Vp9ColorSpace::Bt709 => ColorSpace::Bt709,
            Vp9ColorSpace::Bt2020 => ColorSpace::Bt2020,
            _ if height > 576 => ColorSpace::Bt709,
            _ => ColorSpace::Bt601,
        }
    }

    pub fn is_420(&self) -> bool {
        self.subsampling_x && self.subsampling_y
    }

    /// YUV matrix only when the stream names one the renderer knows.
    pub fn signalled_matrix(&self) -> Option<ColorSpace> {
        match self.color_space {
            Vp9ColorSpace::Bt601 | Vp9ColorSpace::Smpte170 => Some(ColorSpace::Bt601),
            Vp9ColorSpace::Bt709 => Some(ColorSpace::Bt709),
            Vp9ColorSpace::Bt2020 => Some(ColorSpace::Bt2020),
            _ => None,
        }
    }

    /// Sample range (`color_range`: studio swing or full swing).
    pub fn color_range(&self) -> ColorRange {
        super::color_range_from_flag(self.color_range)
    }

    /// What the frame header signals: matrix and range. VP9 has no
    /// transfer, aspect ratio or HDR metadata in the bitstream; those
    /// come from the container.
    pub fn color_signal(&self) -> ColorSignal {
        ColorSignal {
            color_space: self.signalled_matrix(),
            color_range: Some(self.color_range()),
            rgb: self.color_space == Vp9ColorSpace::Rgb,
            ..Default::default()
        }
    }
}

/// Interpolation filter (`interp_filter`), in specification numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vp9InterpolationFilter {
    EightTapSmooth,
    #[default]
    EightTap,
    EightTapSharp,
    Bilinear,
    Switchable,
}

impl Vp9InterpolationFilter {
    /// `literal_to_type[]` of `read_interpolation_filter()`.
    fn from_literal(v: u32) -> Self {
        match v {
            0 => Self::EightTapSmooth,
            1 => Self::EightTap,
            2 => Self::EightTapSharp,
            _ => Self::Bilinear,
        }
    }

    /// libvpx `INTERP_FILTER` numbering (`EIGHTTAP` = 0, `EIGHTTAP_SMOOTH` =
    /// 1, ...), which VA-API's `mcomp_filter_type` uses.
    pub fn libvpx_value(self) -> u32 {
        match self {
            Self::EightTap => 0,
            Self::EightTapSmooth => 1,
            Self::EightTapSharp => 2,
            Self::Bilinear => 3,
            Self::Switchable => 4,
        }
    }
}

/// `loop_filter_params()`. The deltas persist across frames and reset on
/// intra-only, key and error-resilient frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9LoopFilter {
    pub level: u8,
    pub sharpness: u8,
    pub mode_ref_delta_enabled: bool,
    pub mode_ref_delta_update: bool,
    /// INTRA, LAST, GOLDEN, ALTREF.
    pub ref_deltas: [i8; 4],
    pub mode_deltas: [i8; 2],
}

impl Default for Vp9LoopFilter {
    /// `setup_past_independence()` values.
    fn default() -> Self {
        Self {
            level: 0,
            sharpness: 0,
            mode_ref_delta_enabled: true,
            mode_ref_delta_update: false,
            ref_deltas: [1, 0, -1, -1],
            mode_deltas: [0, 0],
        }
    }
}

/// `quantization_params()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Vp9Quantization {
    pub base_q_idx: u8,
    pub delta_q_y_dc: i8,
    pub delta_q_uv_dc: i8,
    pub delta_q_uv_ac: i8,
}

impl Vp9Quantization {
    pub fn lossless(&self) -> bool {
        self.base_q_idx == 0
            && self.delta_q_y_dc == 0
            && self.delta_q_uv_dc == 0
            && self.delta_q_uv_ac == 0
    }
}

/// `segmentation_params()`. Feature data persists across frames (until a
/// frame updates it, or a key / intra-only / error-resilient frame resets
/// it); the map probabilities belong to the frame that codes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub tree_probs: [u8; 7],
    pub pred_probs: [u8; 3],
    pub temporal_update: bool,
    pub update_data: bool,
    /// `true`: feature values replace the frame values (`SEGMENT_ABSDATA`).
    pub abs_or_delta_update: bool,
    pub feature_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    pub feature_data: [[i16; SEG_LVL_MAX]; MAX_SEGMENTS],
}

impl Default for Vp9Segmentation {
    fn default() -> Self {
        Self {
            enabled: false,
            update_map: false,
            tree_probs: [255; 7],
            pred_probs: [255; 3],
            temporal_update: false,
            update_data: false,
            abs_or_delta_update: false,
            feature_enabled: [[false; SEG_LVL_MAX]; MAX_SEGMENTS],
            feature_data: [[0; SEG_LVL_MAX]; MAX_SEGMENTS],
        }
    }
}

impl Vp9Segmentation {
    /// `seg_feature_active()`.
    pub fn feature_active(&self, segment: usize, feature: usize) -> bool {
        self.enabled && self.feature_enabled[segment][feature]
    }
}

/// One parsed uncompressed frame header.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Vp9FrameHeader {
    pub profile: u8,
    pub show_existing_frame: bool,
    pub frame_to_show_map_idx: u8,
    pub frame_type: Vp9FrameType,
    pub show_frame: bool,
    pub error_resilient_mode: bool,
    pub intra_only: bool,
    pub reset_frame_context: u8,
    pub color: Vp9ColorConfig,
    pub width: u32,
    pub height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub refresh_frame_flags: u8,
    /// LAST, GOLDEN, ALTREF slot indices.
    pub ref_frame_idx: [u8; 3],
    /// Sign bias of LAST, GOLDEN, ALTREF.
    pub ref_frame_sign_bias: [bool; 3],
    pub allow_high_precision_mv: bool,
    pub interpolation_filter: Vp9InterpolationFilter,
    pub refresh_frame_context: bool,
    pub frame_parallel_decoding_mode: bool,
    /// Effective context index: forced to 0 on intra / error-resilient
    /// frames, as `setup_past_independence()` does.
    pub frame_context_idx: u8,
    /// The coded `frame_context_idx` before that override.
    pub coded_frame_context_idx: u8,
    pub loop_filter: Vp9LoopFilter,
    pub quant: Vp9Quantization,
    pub segmentation: Vp9Segmentation,
    pub tile_cols_log2: u8,
    pub tile_rows_log2: u8,
    /// Size of the compressed header (`header_size_in_bytes`, a.k.a.
    /// `first_partition_size`).
    pub header_size_in_bytes: u16,
    /// Bytes taken by the uncompressed header (including trailing bits).
    pub uncompressed_header_size: usize,
}

impl Vp9FrameHeader {
    /// Parse a frame header with no history (a fresh [`Vp9Parser`] and an
    /// empty reference pool). Inter frames that take their size from a
    /// reference fail; use [`Vp9Parser::parse`] for streams.
    pub fn parse(data: &[u8]) -> Result<Self> {
        Vp9Parser::new().parse(data, &Vp9RefPool::new())
    }

    pub fn is_keyframe(&self) -> bool {
        self.frame_type == Vp9FrameType::Key
    }

    /// `FrameIsIntra`.
    pub fn is_intra(&self) -> bool {
        self.is_keyframe() || self.intra_only
    }

    pub fn lossless(&self) -> bool {
        self.quant.lossless()
    }

    /// `get_qindex()` for `segment`.
    pub fn segment_qindex(&self, segment: usize) -> u8 {
        let seg = &self.segmentation;
        let base = i32::from(self.quant.base_q_idx);
        if seg.feature_active(segment, SEG_LVL_ALT_Q) {
            let data = i32::from(seg.feature_data[segment][SEG_LVL_ALT_Q]);
            let q = if seg.abs_or_delta_update {
                data
            } else {
                base + data
            };
            q.clamp(0, 255) as u8
        } else {
            base as u8
        }
    }

    /// Dequantiser scales of `segment`: (luma DC, luma AC, chroma DC,
    /// chroma AC), from the bit-depth's `dc_q()` / `ac_q()` tables.
    pub fn segment_dequant(&self, segment: usize) -> (i16, i16, i16, i16) {
        let q = i32::from(self.segment_qindex(segment));
        let b = match self.color.bit_depth {
            10 => 1,
            12 => 2,
            _ => 0,
        };
        let look = |table: &[[u16; 256]; 3], delta: i8| {
            table[b][(q + i32::from(delta)).clamp(0, 255) as usize] as i16
        };
        (
            look(&DC_QLOOKUP, self.quant.delta_q_y_dc),
            look(&AC_QLOOKUP, 0),
            look(&DC_QLOOKUP, self.quant.delta_q_uv_dc),
            look(&AC_QLOOKUP, self.quant.delta_q_uv_ac),
        )
    }

    /// Loop filter levels of `segment` as `[ref_frame][mode]` (ref 0 =
    /// intra, 1..=3 = LAST/GOLDEN/ALTREF; mode 0 = ZEROMV, 1 = other), as
    /// libvpx's `vp9_loop_filter_frame_init()` derives `lfi->lvl[seg]`.
    /// All zero when the frame's filter level is zero (no filtering).
    pub fn segment_filter_levels(&self, segment: usize) -> [[u8; 2]; 4] {
        let lf = &self.loop_filter;
        let default = i32::from(lf.level);
        if default == 0 {
            return [[0; 2]; 4];
        }
        let seg = &self.segmentation;
        let mut lvl_seg = default;
        if seg.feature_active(segment, SEG_LVL_ALT_L) {
            let data = i32::from(seg.feature_data[segment][SEG_LVL_ALT_L]);
            lvl_seg = if seg.abs_or_delta_update {
                data
            } else {
                default + data
            }
            .clamp(0, MAX_LOOP_FILTER);
        }
        if !lf.mode_ref_delta_enabled {
            return [[lvl_seg as u8; 2]; 4];
        }
        let scale = 1 << (default >> 5);
        let clamp = |v: i32| v.clamp(0, MAX_LOOP_FILTER) as u8;
        let mut out = [[0u8; 2]; 4];
        let intra = clamp(lvl_seg + i32::from(lf.ref_deltas[0]) * scale);
        out[0] = [intra, intra];
        for (r, row) in out.iter_mut().enumerate().skip(1) {
            for (m, v) in row.iter_mut().enumerate() {
                *v = clamp(
                    lvl_seg
                        + i32::from(lf.ref_deltas[r]) * scale
                        + i32::from(lf.mode_deltas[m]) * scale,
                );
            }
        }
        out
    }
}

/// Frame state that carries over from one frame header to the next.
#[derive(Debug, Clone, Default)]
pub struct Vp9Parser {
    color: Option<Vp9ColorConfig>,
    loop_filter: Vp9LoopFilter,
    segmentation: Vp9Segmentation,
}

impl Vp9Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget all history (e.g. after a seek).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Parse the uncompressed header of one frame (not a superframe; see
    /// [`split_vp9_superframe`]). Persistent state is updated only when
    /// the whole header parses.
    pub fn parse(&mut self, data: &[u8], pool: &Vp9RefPool) -> Result<Vp9FrameHeader> {
        let mut next = self.clone();
        let hdr = next.parse_inner(data, pool)?;
        *self = next;
        Ok(hdr)
    }

    fn parse_inner(&mut self, data: &[u8], pool: &Vp9RefPool) -> Result<Vp9FrameHeader> {
        let mut r = BitReader::new(data);
        let mut h = Vp9FrameHeader::default();
        if r.read_bits(2)? != 2 {
            return Err(err("VP9 frame_marker is not 2"));
        }
        let low = r.read_bits(1)?;
        let high = r.read_bits(1)?;
        h.profile = ((high << 1) | low) as u8;
        if h.profile == 3 && r.read_bit()? {
            return Err(err("VP9 profile 3 reserved bit set"));
        }
        h.show_existing_frame = r.read_bit()?;
        if h.show_existing_frame {
            h.frame_to_show_map_idx = r.read_bits(3)? as u8;
            h.show_frame = true;
            h.frame_type = Vp9FrameType::Inter;
            h.uncompressed_header_size = r.position().div_ceil(8);
            h.color = self.color.unwrap_or_default();
            if let Some(slot) = pool.get(h.frame_to_show_map_idx as usize) {
                h.width = slot.width;
                h.height = slot.height;
                h.render_width = slot.width;
                h.render_height = slot.height;
                h.color.bit_depth = slot.bit_depth;
            }
            return Ok(h);
        }
        h.frame_type = if r.read_bit()? {
            Vp9FrameType::Inter
        } else {
            Vp9FrameType::Key
        };
        h.show_frame = r.read_bit()?;
        h.error_resilient_mode = r.read_bit()?;
        if h.is_keyframe() {
            Self::frame_sync_code(&mut r)?;
            h.color = Self::color_config(&mut r, h.profile)?;
            Self::frame_size(&mut r, &mut h)?;
            Self::render_size(&mut r, &mut h)?;
            h.refresh_frame_flags = 0xff;
        } else {
            h.intra_only = if h.show_frame { false } else { r.read_bit()? };
            h.reset_frame_context = if h.error_resilient_mode {
                0
            } else {
                r.read_bits(2)? as u8
            };
            if h.intra_only {
                Self::frame_sync_code(&mut r)?;
                h.color = if h.profile > 0 {
                    Self::color_config(&mut r, h.profile)?
                } else {
                    Vp9ColorConfig::default()
                };
                h.refresh_frame_flags = r.read_bits(8)? as u8;
                Self::frame_size(&mut r, &mut h)?;
                Self::render_size(&mut r, &mut h)?;
            } else {
                h.color = self
                    .color
                    .ok_or_else(|| err("VP9 inter frame before any key / intra-only frame"))?;
                h.refresh_frame_flags = r.read_bits(8)? as u8;
                for i in 0..3 {
                    h.ref_frame_idx[i] = r.read_bits(3)? as u8;
                    h.ref_frame_sign_bias[i] = r.read_bit()?;
                }
                // frame_size_with_refs()
                let mut found = false;
                for i in 0..3 {
                    if r.read_bit()? {
                        let idx = h.ref_frame_idx[i] as usize;
                        let slot = pool.get(idx).ok_or_else(|| {
                            err(format!(
                                "VP9 frame size taken from empty reference slot {idx}"
                            ))
                        })?;
                        h.width = slot.width;
                        h.height = slot.height;
                        found = true;
                        break;
                    }
                }
                if !found {
                    Self::frame_size(&mut r, &mut h)?;
                }
                Self::render_size(&mut r, &mut h)?;
                h.allow_high_precision_mv = r.read_bit()?;
                h.interpolation_filter = if r.read_bit()? {
                    Vp9InterpolationFilter::Switchable
                } else {
                    Vp9InterpolationFilter::from_literal(r.read_bits(2)?)
                };
            }
        }
        if !h.error_resilient_mode {
            h.refresh_frame_context = r.read_bit()?;
            h.frame_parallel_decoding_mode = r.read_bit()?;
        } else {
            h.refresh_frame_context = false;
            h.frame_parallel_decoding_mode = true;
        }
        h.coded_frame_context_idx = r.read_bits(2)? as u8;
        h.frame_context_idx = h.coded_frame_context_idx;
        if h.is_intra() || h.error_resilient_mode {
            // setup_past_independence()
            self.loop_filter = Vp9LoopFilter::default();
            self.segmentation = Vp9Segmentation::default();
            h.frame_context_idx = 0;
        }
        self.loop_filter_params(&mut r)?;
        h.loop_filter = self.loop_filter;
        h.quant = Self::quantization_params(&mut r)?;
        self.segmentation_params(&mut r)?;
        h.segmentation = self.segmentation;
        Self::tile_info(&mut r, &mut h)?;
        h.header_size_in_bytes = r.read_bits(16)? as u16;
        if h.header_size_in_bytes == 0 {
            return Err(err("VP9 header_size_in_bytes is 0"));
        }
        h.uncompressed_header_size = r.position().div_ceil(8);
        if h.uncompressed_header_size + h.header_size_in_bytes as usize > data.len() {
            return Err(err(format!(
                "VP9 compressed header ({} bytes) overruns the {}-byte frame",
                h.header_size_in_bytes,
                data.len()
            )));
        }
        self.color = Some(h.color);
        Ok(h)
    }

    fn frame_sync_code(r: &mut BitReader) -> Result<()> {
        if r.read_bits(24)? != FRAME_SYNC_CODE {
            return Err(err("VP9 frame sync code mismatch"));
        }
        Ok(())
    }

    fn color_config(r: &mut BitReader, profile: u8) -> Result<Vp9ColorConfig> {
        let bit_depth = if profile >= 2 {
            if r.read_bit()? {
                12
            } else {
                10
            }
        } else {
            8
        };
        let color_space = Vp9ColorSpace::from_raw(r.read_bits(3)?);
        let odd_profile = profile == 1 || profile == 3;
        let (color_range, subsampling_x, subsampling_y);
        if color_space != Vp9ColorSpace::Rgb {
            color_range = r.read_bit()?;
            if odd_profile {
                subsampling_x = r.read_bit()?;
                subsampling_y = r.read_bit()?;
                if r.read_bit()? {
                    return Err(err("VP9 colour config reserved bit set"));
                }
            } else {
                subsampling_x = true;
                subsampling_y = true;
            }
        } else {
            color_range = true;
            if !odd_profile {
                return Err(err(format!("VP9 profile {profile} cannot code RGB")));
            }
            subsampling_x = false;
            subsampling_y = false;
            if r.read_bit()? {
                return Err(err("VP9 colour config reserved bit set"));
            }
        }
        Ok(Vp9ColorConfig {
            bit_depth,
            color_space,
            color_range,
            subsampling_x,
            subsampling_y,
        })
    }

    fn frame_size(r: &mut BitReader, h: &mut Vp9FrameHeader) -> Result<()> {
        h.width = r.read_bits(16)? + 1;
        h.height = r.read_bits(16)? + 1;
        Ok(())
    }

    fn render_size(r: &mut BitReader, h: &mut Vp9FrameHeader) -> Result<()> {
        if r.read_bit()? {
            h.render_width = r.read_bits(16)? + 1;
            h.render_height = r.read_bits(16)? + 1;
        } else {
            h.render_width = h.width;
            h.render_height = h.height;
        }
        Ok(())
    }

    fn read_su(r: &mut BitReader, bits: u32) -> Result<i32> {
        let v = r.read_bits(bits)? as i32;
        Ok(if r.read_bit()? { -v } else { v })
    }

    fn loop_filter_params(&mut self, r: &mut BitReader) -> Result<()> {
        let lf = &mut self.loop_filter;
        lf.level = r.read_bits(6)? as u8;
        lf.sharpness = r.read_bits(3)? as u8;
        lf.mode_ref_delta_enabled = r.read_bit()?;
        lf.mode_ref_delta_update = false;
        if lf.mode_ref_delta_enabled {
            lf.mode_ref_delta_update = r.read_bit()?;
            if lf.mode_ref_delta_update {
                for d in lf.ref_deltas.iter_mut() {
                    if r.read_bit()? {
                        *d = Self::read_su(r, 6)? as i8;
                    }
                }
                for d in lf.mode_deltas.iter_mut() {
                    if r.read_bit()? {
                        *d = Self::read_su(r, 6)? as i8;
                    }
                }
            }
        }
        Ok(())
    }

    fn quantization_params(r: &mut BitReader) -> Result<Vp9Quantization> {
        let delta = |r: &mut BitReader| -> Result<i8> {
            Ok(if r.read_bit()? {
                Self::read_su(r, 4)? as i8
            } else {
                0
            })
        };
        let base_q_idx = r.read_bits(8)? as u8;
        Ok(Vp9Quantization {
            base_q_idx,
            delta_q_y_dc: delta(r)?,
            delta_q_uv_dc: delta(r)?,
            delta_q_uv_ac: delta(r)?,
        })
    }

    fn read_prob(r: &mut BitReader) -> Result<u8> {
        Ok(if r.read_bit()? {
            r.read_bits(8)? as u8
        } else {
            255
        })
    }

    fn segmentation_params(&mut self, r: &mut BitReader) -> Result<()> {
        let seg = &mut self.segmentation;
        seg.update_map = false;
        seg.update_data = false;
        seg.temporal_update = false;
        seg.enabled = r.read_bit()?;
        if !seg.enabled {
            return Ok(());
        }
        seg.update_map = r.read_bit()?;
        if seg.update_map {
            for p in seg.tree_probs.iter_mut() {
                *p = Self::read_prob(r)?;
            }
            seg.temporal_update = r.read_bit()?;
            for p in seg.pred_probs.iter_mut() {
                *p = if seg.temporal_update {
                    Self::read_prob(r)?
                } else {
                    255
                };
            }
        }
        seg.update_data = r.read_bit()?;
        if seg.update_data {
            seg.abs_or_delta_update = r.read_bit()?;
            for i in 0..MAX_SEGMENTS {
                for j in 0..SEG_LVL_MAX {
                    let enabled = r.read_bit()?;
                    let mut value = 0i32;
                    if enabled {
                        value = r.read_bits(SEGMENTATION_FEATURE_BITS[j])? as i32;
                        if SEGMENTATION_FEATURE_SIGNED[j] && r.read_bit()? {
                            value = -value;
                        }
                    }
                    seg.feature_enabled[i][j] = enabled;
                    seg.feature_data[i][j] = value as i16;
                }
            }
        }
        Ok(())
    }

    fn tile_info(r: &mut BitReader, h: &mut Vp9FrameHeader) -> Result<()> {
        let mi_cols = (h.width + 7) >> 3;
        let sb64_cols = (mi_cols + 7) >> 3;
        let mut min_log2 = 0u32;
        while (64u32 << min_log2) < sb64_cols {
            min_log2 += 1;
        }
        let mut max_log2 = 1u32;
        while (sb64_cols >> max_log2) >= 4 {
            max_log2 += 1;
        }
        let max_log2 = max_log2 - 1;
        let mut cols = min_log2;
        while cols < max_log2 {
            if r.read_bit()? {
                cols += 1;
            } else {
                break;
            }
        }
        h.tile_cols_log2 = cols as u8;
        let mut rows = r.read_bits(1)?;
        if rows == 1 {
            rows += r.read_bits(1)?;
        }
        h.tile_rows_log2 = rows as u8;
        Ok(())
    }
}

/// One occupied reference slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9RefSlot {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub color_space: Vp9ColorSpace,
    /// Full-range samples (`color_range`).
    pub color_range: bool,
    /// Decoder-owned picture handle (a VA surface ID for VA-API).
    pub surface: u32,
}

impl Vp9RefSlot {
    /// The colour config the slot's frame was coded with.
    pub fn color(&self) -> Vp9ColorConfig {
        Vp9ColorConfig {
            bit_depth: self.bit_depth,
            color_space: self.color_space,
            color_range: self.color_range,
            subsampling_x: self.subsampling_x,
            subsampling_y: self.subsampling_y,
        }
    }
}

/// The eight reference frame slots (`ref_frame_idx` / `refresh_frame_flags`
/// address them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vp9RefPool {
    slots: [Option<Vp9RefSlot>; NUM_REF_FRAMES],
}

impl Vp9RefPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.slots = [None; NUM_REF_FRAMES];
    }

    pub fn get(&self, idx: usize) -> Option<&Vp9RefSlot> {
        self.slots.get(idx).and_then(Option::as_ref)
    }

    /// Store `slot` in every slot whose bit is set in `refresh_frame_flags`.
    pub fn refresh(&mut self, refresh_frame_flags: u8, slot: Vp9RefSlot) {
        for (i, s) in self.slots.iter_mut().enumerate() {
            if refresh_frame_flags & (1 << i) != 0 {
                *s = Some(slot);
            }
        }
    }

    /// Whether every reference an inter frame names is present and
    /// compatible (same bit depth and subsampling).
    pub fn has_references(&self, h: &Vp9FrameHeader) -> bool {
        if h.is_intra() {
            return true;
        }
        h.ref_frame_idx.iter().all(|&i| {
            self.get(i as usize).is_some_and(|s| {
                s.bit_depth == h.color.bit_depth
                    && s.subsampling_x == h.color.subsampling_x
                    && s.subsampling_y == h.color.subsampling_y
            })
        })
    }

    /// Surface of each slot, `invalid` where empty.
    pub fn surfaces(&self, invalid: u32) -> [u32; NUM_REF_FRAMES] {
        let mut out = [invalid; NUM_REF_FRAMES];
        for (o, s) in out.iter_mut().zip(&self.slots) {
            if let Some(s) = s {
                *o = s.surface;
            }
        }
        out
    }

    pub fn contains_surface(&self, surface: u32) -> bool {
        self.slots.iter().flatten().any(|s| s.surface == surface)
    }
}

// Dequantiser tables (`dc_qlookup` / `ac_qlookup` and their 10- and 12-bit
// variants), indexed [bit depth 8/10/12][q index].
const DC_QLOOKUP: [[u16; 256]; 3] = [
    [
        4, 8, 8, 9, 10, 11, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 23, 24, 25, 26, 26,
        27, 28, 29, 30, 31, 32, 32, 33, 34, 35, 36, 37, 38, 38, 39, 40, 41, 42, 43, 43, 44, 45, 46,
        47, 48, 48, 49, 50, 51, 52, 53, 53, 54, 55, 56, 57, 57, 58, 59, 60, 61, 62, 62, 63, 64, 65,
        66, 66, 67, 68, 69, 70, 70, 71, 72, 73, 74, 74, 75, 76, 77, 78, 78, 79, 80, 81, 81, 82, 83,
        84, 85, 85, 87, 88, 90, 92, 93, 95, 96, 98, 99, 101, 102, 104, 105, 107, 108, 110, 111,
        113, 114, 116, 117, 118, 120, 121, 123, 125, 127, 129, 131, 134, 136, 138, 140, 142, 144,
        146, 148, 150, 152, 154, 156, 158, 161, 164, 166, 169, 172, 174, 177, 180, 182, 185, 187,
        190, 192, 195, 199, 202, 205, 208, 211, 214, 217, 220, 223, 226, 230, 233, 237, 240, 243,
        247, 250, 253, 257, 261, 265, 269, 272, 276, 280, 284, 288, 292, 296, 300, 304, 309, 313,
        317, 322, 326, 330, 335, 340, 344, 349, 354, 359, 364, 369, 374, 379, 384, 389, 395, 400,
        406, 411, 417, 423, 429, 435, 441, 447, 454, 461, 467, 475, 482, 489, 497, 505, 513, 522,
        530, 539, 549, 559, 569, 579, 590, 602, 614, 626, 640, 654, 668, 684, 700, 717, 736, 755,
        775, 796, 819, 843, 869, 896, 925, 955, 988, 1022, 1058, 1098, 1139, 1184, 1232, 1282,
        1336,
    ],
    [
        4, 9, 10, 13, 15, 17, 20, 22, 25, 28, 31, 34, 37, 40, 43, 47, 50, 53, 57, 60, 64, 68, 71,
        75, 78, 82, 86, 90, 93, 97, 101, 105, 109, 113, 116, 120, 124, 128, 132, 136, 140, 143,
        147, 151, 155, 159, 163, 166, 170, 174, 178, 182, 185, 189, 193, 197, 200, 204, 208, 212,
        215, 219, 223, 226, 230, 233, 237, 241, 244, 248, 251, 255, 259, 262, 266, 269, 273, 276,
        280, 283, 287, 290, 293, 297, 300, 304, 307, 310, 314, 317, 321, 324, 327, 331, 334, 337,
        343, 350, 356, 362, 369, 375, 381, 387, 394, 400, 406, 412, 418, 424, 430, 436, 442, 448,
        454, 460, 466, 472, 478, 484, 490, 499, 507, 516, 525, 533, 542, 550, 559, 567, 576, 584,
        592, 601, 609, 617, 625, 634, 644, 655, 666, 676, 687, 698, 708, 718, 729, 739, 749, 759,
        770, 782, 795, 807, 819, 831, 844, 856, 868, 880, 891, 906, 920, 933, 947, 961, 975, 988,
        1001, 1015, 1030, 1045, 1061, 1076, 1090, 1105, 1120, 1137, 1153, 1170, 1186, 1202, 1218,
        1236, 1253, 1271, 1288, 1306, 1323, 1342, 1361, 1379, 1398, 1416, 1436, 1456, 1476, 1496,
        1516, 1537, 1559, 1580, 1601, 1624, 1647, 1670, 1692, 1717, 1741, 1766, 1791, 1817, 1844,
        1871, 1900, 1929, 1958, 1990, 2021, 2054, 2088, 2123, 2159, 2197, 2236, 2276, 2319, 2363,
        2410, 2458, 2508, 2561, 2616, 2675, 2737, 2802, 2871, 2944, 3020, 3102, 3188, 3280, 3375,
        3478, 3586, 3702, 3823, 3953, 4089, 4236, 4394, 4559, 4737, 4929, 5130, 5347,
    ],
    [
        4, 12, 18, 25, 33, 41, 50, 60, 70, 80, 91, 103, 115, 127, 140, 153, 166, 180, 194, 208,
        222, 237, 251, 266, 281, 296, 312, 327, 343, 358, 374, 390, 405, 421, 437, 453, 469, 484,
        500, 516, 532, 548, 564, 580, 596, 611, 627, 643, 659, 674, 690, 706, 721, 737, 752, 768,
        783, 798, 814, 829, 844, 859, 874, 889, 904, 919, 934, 949, 964, 978, 993, 1008, 1022,
        1037, 1051, 1065, 1080, 1094, 1108, 1122, 1136, 1151, 1165, 1179, 1192, 1206, 1220, 1234,
        1248, 1261, 1275, 1288, 1302, 1315, 1329, 1342, 1368, 1393, 1419, 1444, 1469, 1494, 1519,
        1544, 1569, 1594, 1618, 1643, 1668, 1692, 1717, 1741, 1765, 1789, 1814, 1838, 1862, 1885,
        1909, 1933, 1957, 1992, 2027, 2061, 2096, 2130, 2165, 2199, 2233, 2267, 2300, 2334, 2367,
        2400, 2434, 2467, 2499, 2532, 2575, 2618, 2661, 2704, 2746, 2788, 2830, 2872, 2913, 2954,
        2995, 3036, 3076, 3127, 3177, 3226, 3275, 3324, 3373, 3421, 3469, 3517, 3565, 3621, 3677,
        3733, 3788, 3843, 3897, 3951, 4005, 4058, 4119, 4181, 4241, 4301, 4361, 4420, 4479, 4546,
        4612, 4677, 4742, 4807, 4871, 4942, 5013, 5083, 5153, 5222, 5291, 5367, 5442, 5517, 5591,
        5665, 5745, 5825, 5905, 5984, 6063, 6149, 6234, 6319, 6404, 6495, 6587, 6678, 6769, 6867,
        6966, 7064, 7163, 7269, 7376, 7483, 7599, 7715, 7832, 7958, 8085, 8214, 8352, 8492, 8635,
        8788, 8945, 9104, 9275, 9450, 9639, 9832, 10031, 10245, 10465, 10702, 10946, 11210, 11482,
        11776, 12081, 12409, 12750, 13118, 13501, 13913, 14343, 14807, 15290, 15812, 16356, 16943,
        17575, 18237, 18949, 19718, 20521, 21387,
    ],
];
const AC_QLOOKUP: [[u16; 256]; 3] = [
    [
        4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52,
        53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75,
        76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98,
        99, 100, 101, 102, 104, 106, 108, 110, 112, 114, 116, 118, 120, 122, 124, 126, 128, 130,
        132, 134, 136, 138, 140, 142, 144, 146, 148, 150, 152, 155, 158, 161, 164, 167, 170, 173,
        176, 179, 182, 185, 188, 191, 194, 197, 200, 203, 207, 211, 215, 219, 223, 227, 231, 235,
        239, 243, 247, 251, 255, 260, 265, 270, 275, 280, 285, 290, 295, 300, 305, 311, 317, 323,
        329, 335, 341, 347, 353, 359, 366, 373, 380, 387, 394, 401, 408, 416, 424, 432, 440, 448,
        456, 465, 474, 483, 492, 501, 510, 520, 530, 540, 550, 560, 571, 582, 593, 604, 615, 627,
        639, 651, 663, 676, 689, 702, 715, 729, 743, 757, 771, 786, 801, 816, 832, 848, 864, 881,
        898, 915, 933, 951, 969, 988, 1007, 1026, 1046, 1066, 1087, 1108, 1129, 1151, 1173, 1196,
        1219, 1243, 1267, 1292, 1317, 1343, 1369, 1396, 1423, 1451, 1479, 1508, 1537, 1567, 1597,
        1628, 1660, 1692, 1725, 1759, 1793, 1828,
    ],
    [
        4, 9, 11, 13, 16, 18, 21, 24, 27, 30, 33, 37, 40, 44, 48, 51, 55, 59, 63, 67, 71, 75, 79,
        83, 88, 92, 96, 100, 105, 109, 114, 118, 122, 127, 131, 136, 140, 145, 149, 154, 158, 163,
        168, 172, 177, 181, 186, 190, 195, 199, 204, 208, 213, 217, 222, 226, 231, 235, 240, 244,
        249, 253, 258, 262, 267, 271, 275, 280, 284, 289, 293, 297, 302, 306, 311, 315, 319, 324,
        328, 332, 337, 341, 345, 349, 354, 358, 362, 367, 371, 375, 379, 384, 388, 392, 396, 401,
        409, 417, 425, 433, 441, 449, 458, 466, 474, 482, 490, 498, 506, 514, 523, 531, 539, 547,
        555, 563, 571, 579, 588, 596, 604, 616, 628, 640, 652, 664, 676, 688, 700, 713, 725, 737,
        749, 761, 773, 785, 797, 809, 825, 841, 857, 873, 889, 905, 922, 938, 954, 970, 986, 1002,
        1018, 1038, 1058, 1078, 1098, 1118, 1138, 1158, 1178, 1198, 1218, 1242, 1266, 1290, 1314,
        1338, 1362, 1386, 1411, 1435, 1463, 1491, 1519, 1547, 1575, 1603, 1631, 1663, 1695, 1727,
        1759, 1791, 1823, 1859, 1895, 1931, 1967, 2003, 2039, 2079, 2119, 2159, 2199, 2239, 2283,
        2327, 2371, 2415, 2459, 2507, 2555, 2603, 2651, 2703, 2755, 2807, 2859, 2915, 2971, 3027,
        3083, 3143, 3203, 3263, 3327, 3391, 3455, 3523, 3591, 3659, 3731, 3803, 3876, 3952, 4028,
        4104, 4184, 4264, 4348, 4432, 4516, 4604, 4692, 4784, 4876, 4972, 5068, 5168, 5268, 5372,
        5476, 5584, 5692, 5804, 5916, 6032, 6148, 6268, 6388, 6512, 6640, 6768, 6900, 7036, 7172,
        7312,
    ],
    [
        4, 13, 19, 27, 35, 44, 54, 64, 75, 87, 99, 112, 126, 139, 154, 168, 183, 199, 214, 230,
        247, 263, 280, 297, 314, 331, 349, 366, 384, 402, 420, 438, 456, 475, 493, 511, 530, 548,
        567, 586, 604, 623, 642, 660, 679, 698, 716, 735, 753, 772, 791, 809, 828, 846, 865, 884,
        902, 920, 939, 957, 976, 994, 1012, 1030, 1049, 1067, 1085, 1103, 1121, 1139, 1157, 1175,
        1193, 1211, 1229, 1246, 1264, 1282, 1299, 1317, 1335, 1352, 1370, 1387, 1405, 1422, 1440,
        1457, 1474, 1491, 1509, 1526, 1543, 1560, 1577, 1595, 1627, 1660, 1693, 1725, 1758, 1791,
        1824, 1856, 1889, 1922, 1954, 1987, 2020, 2052, 2085, 2118, 2150, 2183, 2216, 2248, 2281,
        2313, 2346, 2378, 2411, 2459, 2508, 2556, 2605, 2653, 2701, 2750, 2798, 2847, 2895, 2943,
        2992, 3040, 3088, 3137, 3185, 3234, 3298, 3362, 3426, 3491, 3555, 3619, 3684, 3748, 3812,
        3876, 3941, 4005, 4069, 4149, 4230, 4310, 4390, 4470, 4550, 4631, 4711, 4791, 4871, 4967,
        5064, 5160, 5256, 5352, 5448, 5544, 5641, 5737, 5849, 5961, 6073, 6185, 6297, 6410, 6522,
        6650, 6778, 6906, 7034, 7162, 7290, 7435, 7579, 7723, 7867, 8011, 8155, 8315, 8475, 8635,
        8795, 8956, 9132, 9308, 9484, 9660, 9836, 10028, 10220, 10412, 10604, 10812, 11020, 11228,
        11437, 11661, 11885, 12109, 12333, 12573, 12813, 13053, 13309, 13565, 13821, 14093, 14365,
        14637, 14925, 15213, 15502, 15806, 16110, 16414, 16734, 17054, 17390, 17726, 18062, 18414,
        18766, 19134, 19502, 19886, 20270, 20670, 21070, 21486, 21902, 22334, 22766, 23214, 23662,
        24126, 24590, 25070, 25551, 26047, 26559, 27071, 27599, 28143, 28687, 29247,
    ],
];

#[cfg(test)]
mod tests {
    use super::*;

    /// MSB-first bit writer for synthetic headers.
    #[derive(Default)]
    struct W {
        bytes: Vec<u8>,
        bits: usize,
    }

    impl W {
        fn put(&mut self, n: u32, v: u32) -> &mut Self {
            for i in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (v >> i) & 1 == 1 {
                    *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
                }
                self.bits += 1;
            }
            self
        }
        fn flag(&mut self, b: bool) -> &mut Self {
            self.put(1, b as u32)
        }
        fn su(&mut self, n: u32, v: i32) -> &mut Self {
            self.put(n, v.unsigned_abs()).flag(v < 0)
        }
        /// Finish the header: `header_size_in_bytes`, then that many
        /// payload bytes.
        fn finish(&mut self, compressed: u16) -> Vec<u8> {
            self.put(16, compressed as u32);
            let mut out = self.bytes.clone();
            out.extend(std::iter::repeat_n(0xaa, compressed as usize));
            out
        }
    }

    fn start(w: &mut W, profile: u8) {
        w.put(2, 2)
            .put(1, (profile & 1) as u32)
            .put(1, (profile >> 1) as u32);
        if profile == 3 {
            w.put(1, 0);
        }
    }

    /// Loop filter / quant / segmentation / tile fields with no updates;
    /// tiles at the minimum column count for `width`, one row.
    fn plain_tail(w: &mut W, level: u32, base_q: u32, width: u32) {
        w.put(6, level).put(3, 2).flag(true).flag(false); // lf, delta enabled, no update
        w.put(8, base_q).flag(false).flag(false).flag(false); // quant
        w.flag(false); // segmentation disabled
        let sb64_cols = (width.div_ceil(8) + 7) >> 3;
        let (mut min, mut max) = (0, 1);
        while (64 << min) < sb64_cols {
            min += 1;
        }
        while (sb64_cols >> max) >= 4 {
            max += 1;
        }
        if min < max - 1 {
            w.flag(false); // no tile column increment
        }
        w.flag(false); // tile rows log2 = 0
    }

    fn keyframe(profile: u8, ten_or_twelve: bool, cs: u32, w_: u32, h_: u32) -> Vec<u8> {
        keyframe_range(profile, ten_or_twelve, cs, false, w_, h_)
    }

    fn keyframe_range(
        profile: u8,
        ten_or_twelve: bool,
        cs: u32,
        full_range: bool,
        w_: u32,
        h_: u32,
    ) -> Vec<u8> {
        let mut w = W::default();
        start(&mut w, profile);
        w.flag(false).flag(false).flag(true).flag(false); // show_existing, key, show, !err_res
        w.put(24, FRAME_SYNC_CODE);
        if profile >= 2 {
            w.flag(ten_or_twelve);
        }
        w.put(3, cs).flag(full_range); // color space, range
        w.put(16, w_ - 1).put(16, h_ - 1).flag(false); // size, render == frame
        w.flag(true).flag(false).put(2, 3); // refresh ctx, !parallel, ctx idx 3
        plain_tail(&mut w, 36, 60, w_);
        w.finish(5)
    }

    #[test]
    fn superframe_split_and_passthrough() {
        let single = [0x82u8, 0x49, 0x83, 0x42, 0x00];
        assert_eq!(split_vp9_superframe(&single), vec![&single[..]]);
        assert!(split_vp9_superframe(&[]).is_empty());

        // Two frames (3 and 2 bytes), 2-byte sizes: marker 0b110_01_001.
        let marker = 0xc0 | (1 << 3) | 1;
        let mut sf = vec![1, 2, 3, 4, 5, marker, 3, 0, 2, 0, marker];
        let parts = split_vp9_superframe(&sf);
        assert_eq!(parts, vec![&[1u8, 2, 3][..], &[4, 5][..]]);

        // A trailing marker without the matching leading one: one frame.
        sf[5] = 0;
        assert_eq!(split_vp9_superframe(&sf).len(), 1);

        // Sizes past the payload: decoded whole.
        let bad = [1u8, 2, 0xc1, 9, 9, 0xc1];
        assert_eq!(split_vp9_superframe(&bad), vec![&bad[..]]);

        // Zero-sized entries are dropped.
        let z = [7u8, 0xc1, 1, 0, 0xc1];
        assert_eq!(split_vp9_superframe(&z), vec![&[7u8][..]]);
    }

    #[test]
    fn color_range_and_signal() {
        let h = Vp9FrameHeader::parse(&keyframe_range(2, false, 5, true, 3840, 2160)).unwrap();
        assert!(h.color.color_range);
        assert_eq!(h.color.color_range(), ColorRange::Full);
        let sig = h.color.color_signal();
        assert_eq!(sig.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(sig.color_range, Some(ColorRange::Full));
        assert_eq!(sig.transfer, None);
        let h = Vp9FrameHeader::parse(&keyframe(0, false, 2, 1280, 720)).unwrap();
        assert_eq!(h.color.color_range(), ColorRange::Limited);
        assert_eq!(h.color.color_signal().color_space, Some(ColorSpace::Bt709));
        // CS_UNKNOWN: the matrix is left to the container / size guess.
        let h = Vp9FrameHeader::parse(&keyframe(0, false, 0, 1280, 720)).unwrap();
        assert_eq!(h.color.signalled_matrix(), None);
        let slot = Vp9RefSlot {
            width: 64,
            height: 64,
            bit_depth: 10,
            subsampling_x: true,
            subsampling_y: true,
            color_space: Vp9ColorSpace::Bt2020,
            color_range: true,
            surface: 3,
        };
        assert_eq!(slot.color().color_range(), ColorRange::Full);
        assert_eq!(slot.color().bit_depth, 10);
    }

    #[test]
    fn parses_profile0_keyframe() {
        let data = keyframe(0, false, 2, 1920, 1080);
        let h = Vp9FrameHeader::parse(&data).unwrap();
        assert_eq!(h.profile, 0);
        assert!(h.is_keyframe() && h.show_frame && !h.show_existing_frame);
        assert_eq!((h.width, h.height), (1920, 1080));
        assert_eq!((h.render_width, h.render_height), (1920, 1080));
        assert_eq!(h.color.bit_depth, 8);
        assert_eq!(h.color.color_space, Vp9ColorSpace::Bt709);
        assert_eq!(h.color.matrix(1080), ColorSpace::Bt709);
        assert!(h.color.is_420());
        assert_eq!(h.refresh_frame_flags, 0xff);
        assert_eq!(h.coded_frame_context_idx, 3);
        assert_eq!(h.frame_context_idx, 0, "intra frames use context 0");
        assert!(h.refresh_frame_context && !h.frame_parallel_decoding_mode);
        assert_eq!(h.loop_filter.level, 36);
        assert_eq!(h.loop_filter.sharpness, 2);
        assert_eq!(h.loop_filter.ref_deltas, [1, 0, -1, -1]);
        assert_eq!(h.quant.base_q_idx, 60);
        assert!(!h.lossless());
        // 1920 wide: 30 SB64 columns -> min log2 0, max log2 2; we coded a 0.
        assert_eq!((h.tile_cols_log2, h.tile_rows_log2), (0, 0));
        assert_eq!(h.header_size_in_bytes, 5);
        assert_eq!(h.uncompressed_header_size + 5, data.len());
    }

    #[test]
    fn parses_profile2_ten_bit_bt2020_keyframe() {
        let data = keyframe(2, false, 5, 3840, 2160);
        let h = Vp9FrameHeader::parse(&data).unwrap();
        assert_eq!(h.profile, 2);
        assert_eq!(h.color.bit_depth, 10);
        assert_eq!(h.color.matrix(2160), ColorSpace::Bt2020);
        let twelve = Vp9FrameHeader::parse(&keyframe(2, true, 0, 64, 64)).unwrap();
        assert_eq!(twelve.color.bit_depth, 12);
        assert_eq!(twelve.color.matrix(64), ColorSpace::Bt601);
    }

    #[test]
    fn rejects_bad_headers() {
        let mut data = keyframe(0, false, 1, 64, 64);
        data[0] &= 0x3f; // frame_marker 0
        assert!(Vp9FrameHeader::parse(&data).is_err());
        let mut data = keyframe(0, false, 1, 64, 64);
        data[1] ^= 0xff; // sync code
        assert!(Vp9FrameHeader::parse(&data).is_err());
        let data = keyframe(0, false, 1, 64, 64);
        assert!(Vp9FrameHeader::parse(&data[..data.len() - 1]).is_err());
        // RGB in profile 0 is invalid.
        assert!(Vp9FrameHeader::parse(&keyframe(0, false, 7, 64, 64)).is_err());
    }

    /// Optional new loop filter ref / mode deltas.
    type LfUpdate = ([Option<i32>; 4], [Option<i32>; 2]);

    fn inter_frame(
        refresh: u8,
        refs: [u8; 3],
        size_from: Option<usize>,
        lf_update: Option<LfUpdate>,
        seg: impl FnOnce(&mut W),
    ) -> Vec<u8> {
        let mut w = W::default();
        start(&mut w, 0);
        w.flag(false).flag(true).flag(true).flag(false); // inter, shown, !err_res
        w.put(2, 0); // reset_frame_context
        w.put(8, refresh as u32);
        for (i, r) in refs.iter().enumerate() {
            w.put(3, *r as u32).flag(i == 2); // altref sign bias
        }
        for i in 0..3 {
            let hit = size_from == Some(i);
            w.flag(hit);
            if hit {
                break;
            }
        }
        if size_from.is_none() {
            w.put(16, 31).put(16, 15);
        }
        w.flag(false); // render size
        w.flag(true); // allow_high_precision_mv
        w.flag(false).put(2, 0); // not switchable, literal 0 = smooth
        w.flag(false).flag(true).put(2, 2); // ctx: no refresh, parallel, idx 2
        w.put(6, 40).put(3, 0).flag(true);
        match lf_update {
            None => {
                w.flag(false);
            }
            Some((r, m)) => {
                w.flag(true);
                for d in r {
                    w.flag(d.is_some());
                    if let Some(d) = d {
                        w.su(6, d);
                    }
                }
                for d in m {
                    w.flag(d.is_some());
                    if let Some(d) = d {
                        w.su(6, d);
                    }
                }
            }
        }
        w.put(8, 100)
            .flag(true)
            .su(4, -3)
            .flag(false)
            .flag(true)
            .su(4, 2);
        seg(&mut w);
        w.flag(false);
        w.finish(3)
    }

    fn seg_off(w: &mut W) {
        w.flag(false);
    }

    fn slot(width: u32, height: u32, surface: u32) -> Vp9RefSlot {
        Vp9RefSlot {
            width,
            height,
            bit_depth: 8,
            subsampling_x: true,
            subsampling_y: true,
            color_space: Vp9ColorSpace::Bt601,
            color_range: false,
            surface,
        }
    }

    #[test]
    fn inter_frames_use_ref_sizes_and_persist_loop_filter_deltas() {
        let mut p = Vp9Parser::new();
        let mut pool = Vp9RefPool::new();
        // Inter frames need a key frame's colour config first.
        let early = inter_frame(1, [0, 1, 2], None, None, seg_off);
        assert!(p.parse(&early, &pool).is_err());

        let key = p.parse(&keyframe(0, false, 1, 32, 16), &pool).expect("key");
        pool.refresh(key.refresh_frame_flags, slot(32, 16, 100));
        assert_eq!(pool.surfaces(u32::MAX), [100; 8]);

        let deltas = ([Some(2), None, Some(-5), None], [Some(-1), Some(3)]);
        let h = p
            .parse(
                &inter_frame(0x02, [0, 1, 2], Some(1), Some(deltas), seg_off),
                &pool,
            )
            .expect("inter");
        assert_eq!(h.frame_type, Vp9FrameType::Inter);
        assert_eq!((h.width, h.height), (32, 16));
        assert_eq!(h.ref_frame_idx, [0, 1, 2]);
        assert_eq!(h.ref_frame_sign_bias, [false, false, true]);
        assert!(h.allow_high_precision_mv);
        assert_eq!(
            h.interpolation_filter,
            Vp9InterpolationFilter::EightTapSmooth
        );
        assert_eq!(h.interpolation_filter.libvpx_value(), 1);
        assert_eq!((h.frame_context_idx, h.coded_frame_context_idx), (2, 2));
        assert!(h.frame_parallel_decoding_mode);
        assert_eq!(h.loop_filter.ref_deltas, [2, 0, -5, -1]);
        assert_eq!(h.loop_filter.mode_deltas, [-1, 3]);
        assert_eq!(
            (
                h.quant.delta_q_y_dc,
                h.quant.delta_q_uv_dc,
                h.quant.delta_q_uv_ac
            ),
            (-3, 0, 2)
        );
        assert!(pool.has_references(&h));
        pool.refresh(h.refresh_frame_flags, slot(32, 16, 101));
        assert_eq!(pool.get(1).unwrap().surface, 101);
        assert_eq!(pool.get(0).unwrap().surface, 100);
        assert!(pool.contains_surface(101));

        // Deltas persist into the next frame that does not update them.
        let h2 = p
            .parse(&inter_frame(0, [0, 1, 2], None, None, seg_off), &pool)
            .unwrap();
        assert_eq!((h2.width, h2.height), (32, 16));
        assert_eq!(h2.loop_filter.ref_deltas, [2, 0, -5, -1]);
        assert_eq!(h2.loop_filter.mode_deltas, [-1, 3]);

        // A key frame resets them.
        let k2 = p.parse(&keyframe(0, false, 1, 32, 16), &pool).unwrap();
        assert_eq!(k2.loop_filter.ref_deltas, [1, 0, -1, -1]);
        assert_eq!(k2.loop_filter.mode_deltas, [0, 0]);

        // Size from an empty slot is an error, and a failed parse keeps state.
        let mut empty = Vp9RefPool::new();
        empty.refresh(0x01, slot(32, 16, 7));
        let before = p.clone();
        assert!(p
            .parse(&inter_frame(0, [3, 1, 2], Some(0), None, seg_off), &empty)
            .is_err());
        assert_eq!(format!("{before:?}"), format!("{p:?}"));
        // References in empty slots are reported.
        let h3 = p
            .parse(&inter_frame(0, [0, 5, 6], Some(0), None, seg_off), &empty)
            .unwrap();
        assert!(!empty.has_references(&h3));
        empty.clear();
        assert!(empty.get(0).is_none());
    }

    #[test]
    fn segmentation_persists_and_derives_levels() {
        let mut p = Vp9Parser::new();
        let mut pool = Vp9RefPool::new();
        let key = p.parse(&keyframe(0, false, 1, 32, 16), &pool).unwrap();
        pool.refresh(key.refresh_frame_flags, slot(32, 16, 1));
        let with_seg = |w: &mut W| {
            w.flag(true); // enabled
            w.flag(true); // update_map
            for i in 0..7 {
                w.flag(i % 2 == 0);
                if i % 2 == 0 {
                    w.put(8, 10 + i);
                }
            }
            w.flag(true); // temporal update
            w.flag(true).put(8, 77).flag(false).flag(true).put(8, 99);
            w.flag(true); // update_data
            w.flag(false); // delta values
            for s in 0..8u32 {
                // ALT_Q: segment 1 = -20; ALT_L: segment 2 = +10;
                // REF: segment 3 = 2; SKIP: segment 4.
                w.flag(s == 1);
                if s == 1 {
                    w.put(8, 20).flag(true);
                }
                w.flag(s == 2);
                if s == 2 {
                    w.put(6, 10).flag(false);
                }
                w.flag(s == 3);
                if s == 3 {
                    w.put(2, 2);
                }
                w.flag(s == 4);
            }
        };
        let h = p
            .parse(&inter_frame(0, [0, 0, 0], Some(0), None, with_seg), &pool)
            .unwrap();
        let s = &h.segmentation;
        assert!(s.enabled && s.update_map && s.temporal_update && s.update_data);
        assert_eq!(s.tree_probs, [10, 255, 12, 255, 14, 255, 16]);
        assert_eq!(s.pred_probs, [77, 255, 99]);
        assert!(!s.abs_or_delta_update);
        assert_eq!(s.feature_data[1][SEG_LVL_ALT_Q], -20);
        assert!(s.feature_active(3, SEG_LVL_REF_FRAME));
        assert_eq!(s.feature_data[3][SEG_LVL_REF_FRAME], 2);
        assert!(s.feature_active(4, SEG_LVL_SKIP));
        assert_eq!(h.segment_qindex(0), 100);
        assert_eq!(h.segment_qindex(1), 80);
        // q 100, y_dc delta -3, uv_ac delta +2 (8-bit tables).
        assert_eq!(
            h.segment_dequant(0),
            (
                DC_QLOOKUP[0][97] as i16,
                AC_QLOOKUP[0][100] as i16,
                DC_QLOOKUP[0][100] as i16,
                AC_QLOOKUP[0][102] as i16,
            )
        );
        // Level 40 (scale 2), ref deltas [1, 0, -1, -1], mode deltas [0, 0].
        assert_eq!(
            h.segment_filter_levels(0),
            [[42, 42], [40, 40], [38, 38], [38, 38]]
        );
        // Segment 2: 40 + 10 = 50.
        assert_eq!(
            h.segment_filter_levels(2),
            [[52, 52], [50, 50], [48, 48], [48, 48]]
        );

        // The next frame keeps the feature data but not the map probs.
        let keep = |w: &mut W| {
            w.flag(true).flag(false).flag(false);
        };
        let h2 = p
            .parse(&inter_frame(0, [0, 0, 0], Some(0), None, keep), &pool)
            .unwrap();
        assert!(h2.segmentation.enabled && !h2.segmentation.update_map);
        assert!(!h2.segmentation.temporal_update);
        assert_eq!(h2.segmentation.feature_data[1][SEG_LVL_ALT_Q], -20);
        assert_eq!(h2.segment_qindex(1), 80);

        // Disabled segmentation ignores the stored features.
        let h3 = p
            .parse(&inter_frame(0, [0, 0, 0], Some(0), None, seg_off), &pool)
            .unwrap();
        assert_eq!(h3.segment_qindex(1), 100);

        // A key frame clears them.
        p.parse(&keyframe(0, false, 1, 32, 16), &pool).unwrap();
        let h4 = p
            .parse(&inter_frame(0, [0, 0, 0], Some(0), None, keep), &pool)
            .unwrap();
        assert!(!h4.segmentation.feature_enabled[1][SEG_LVL_ALT_Q]);
        assert_eq!(h4.segment_qindex(1), 100);
    }

    #[test]
    fn show_existing_and_intra_only() {
        let mut p = Vp9Parser::new();
        let mut pool = Vp9RefPool::new();
        let key = p.parse(&keyframe(0, false, 2, 48, 32), &pool).unwrap();
        pool.refresh(key.refresh_frame_flags, slot(48, 32, 9));

        let mut w = W::default();
        start(&mut w, 0);
        w.flag(true).put(3, 5);
        let h = p.parse(&w.bytes, &pool).unwrap();
        assert!(h.show_existing_frame && h.show_frame);
        assert_eq!(h.frame_to_show_map_idx, 5);
        assert_eq!((h.width, h.height), (48, 32));
        assert_eq!(h.refresh_frame_flags, 0);
        assert_eq!(h.uncompressed_header_size, 1);

        // Intra-only, profile 0: implied BT.601 8-bit 4:2:0, own size.
        let mut w = W::default();
        start(&mut w, 0);
        w.flag(false).flag(true).flag(false).flag(false); // inter type, hidden, !err_res
        w.flag(true).put(2, 3); // intra_only, reset_frame_context 3
        w.put(24, FRAME_SYNC_CODE);
        w.put(8, 0x24).put(16, 15).put(16, 7).flag(false);
        w.flag(false).flag(false).put(2, 1);
        plain_tail(&mut w, 0, 0, 16);
        let h = p.parse(&w.finish(1), &pool).unwrap();
        assert!(h.intra_only && h.is_intra() && !h.show_frame);
        assert_eq!(h.reset_frame_context, 3);
        assert_eq!(h.refresh_frame_flags, 0x24);
        assert_eq!((h.width, h.height), (16, 8));
        assert_eq!(h.color, Vp9ColorConfig::default());
        assert_eq!(h.frame_context_idx, 0);
        assert!(h.lossless());
        assert_eq!(h.segment_filter_levels(0), [[0; 2]; 4]);
    }

    #[test]
    fn tile_columns_follow_frame_width() {
        // 4096 wide: 64 SB64 columns -> min 0, max 4; code "1, 1, 0" = 2.
        let mut w = W::default();
        start(&mut w, 0);
        w.flag(false).flag(false).flag(true).flag(false);
        w.put(24, FRAME_SYNC_CODE).put(3, 2).flag(false);
        w.put(16, 4095).put(16, 2159).flag(false);
        w.flag(false).flag(false).put(2, 0);
        w.put(6, 10).put(3, 0).flag(false); // no deltas
        w.put(8, 1).flag(false).flag(false).flag(false);
        w.flag(false);
        w.flag(true).flag(true).flag(false); // cols log2 2
        w.flag(true).flag(true); // rows log2 2
        let h = Vp9FrameHeader::parse(&w.finish(2)).unwrap();
        assert_eq!((h.tile_cols_log2, h.tile_rows_log2), (2, 2));
        assert!(!h.loop_filter.mode_ref_delta_enabled);
        // No deltas: every reference uses the segment level.
        assert_eq!(h.segment_filter_levels(0), [[10; 2]; 4]);
    }

    #[test]
    fn dequant_tables_match_the_specification() {
        // Spot values of the VP9 spec tables (section 10.7).
        assert_eq!((DC_QLOOKUP[0][0], DC_QLOOKUP[0][255]), (4, 1336));
        assert_eq!((AC_QLOOKUP[0][0], AC_QLOOKUP[0][255]), (4, 1828));
        assert_eq!((DC_QLOOKUP[1][0], DC_QLOOKUP[1][255]), (4, 5347));
        assert_eq!((AC_QLOOKUP[1][0], AC_QLOOKUP[1][255]), (4, 7312));
        assert_eq!((DC_QLOOKUP[2][0], DC_QLOOKUP[2][255]), (4, 21387));
        assert_eq!((AC_QLOOKUP[2][0], AC_QLOOKUP[2][255]), (4, 29247));
        for t in DC_QLOOKUP.iter().chain(AC_QLOOKUP.iter()) {
            assert!(t.windows(2).all(|w| w[0] <= w[1]));
        }
        let mut h = Vp9FrameHeader::parse(&keyframe(2, false, 5, 64, 64)).unwrap();
        h.quant = Vp9Quantization {
            base_q_idx: 255,
            delta_q_y_dc: 15,
            delta_q_uv_dc: -15,
            delta_q_uv_ac: 0,
        };
        assert_eq!(
            h.segment_dequant(0),
            (5347, 7312, DC_QLOOKUP[1][240] as i16, 7312)
        );
    }
    #[test]
    fn damaged_headers_and_superframes_do_not_panic() {
        for (what, data) in [
            ("vp9 profile 0 key frame", keyframe(0, false, 2, 1920, 1080)),
            ("vp9 profile 2 key frame", keyframe(2, true, 9, 3840, 2160)),
            ("vp9 profile 1 key frame", keyframe(1, false, 7, 640, 360)),
        ] {
            crate::robust::hammer(what, &data, |b| {
                let Ok(h) = Vp9FrameHeader::parse(&b) else {
                    return false;
                };
                let _ = (h.is_keyframe(), h.lossless(), h.color.color_signal());
                for segment in 0..8 {
                    let _ = h.segment_dequant(segment);
                }
                true
            });
        }
        let marker = 0xc0 | (1 << 3) | 1;
        let sf = vec![1u8, 2, 3, 4, 5, marker, 3, 0, 2, 0, marker];
        crate::robust::hammer("vp9 superframe", &sf, |b| {
            let parts = split_vp9_superframe(&b);
            parts.iter().map(|p| p.len()).sum::<usize>() <= b.len()
        });
    }
}
