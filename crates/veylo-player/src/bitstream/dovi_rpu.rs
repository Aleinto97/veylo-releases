//! Dolby Vision RPU (reference processing unit) parsing and the per-frame
//! reshaping it describes.
//!
//! A Dolby Vision HEVC stream carries one RPU per access unit in an
//! `UNSPEC62` NAL unit (`7C 01`, then the `0x19` prefix byte). It says how
//! the decoded base layer maps to the "VDR" signal the display pipeline
//! works on: per component a piecewise curve over pivots, each piece a
//! polynomial (order 1 or 2) or, for chroma, a multivariate multiple
//! regression (MMR, order 1..3) of all three input components. For
//! Profile 5 (IPT-PQ-c2) that reshaping is part of the colour decode: the
//! base layer is not IPT until it is applied. The RPU also carries display
//! management metadata (`vdr_dm_data`): the IPT -> LMS and RGB -> LMS
//! matrices and extension blocks such as L1 (per-scene min / max / average
//! PQ), L2 (trims) and L6 (MaxCLL / MaxFALL).
//!
//! The syntax follows what FFmpeg (`libavcodec/dovi_rpudec.c`) and
//! dovi_tool parse; the reshaping is evaluated as libplacebo's
//! `pl_shader_dovi_reshape` does. [`RpuParser`] keeps the mappings an RPU
//! may refer back to (`use_prev_vdr_rpu_flag`), [`DoviReshape`] is the
//! per-frame result the renderers upload ([`DoviReshape::gpu_data`]), and
//! [`RpuTracker`] pairs the RPUs of the packets with the decoded frames.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::Arc;

use super::{ebsp_from_rbsp, err, rbsp_from_ebsp, BitReader, BitWriter};
use crate::{HdrMetadata, Packet, Result, VideoCodec, VideoTrackInfo};

/// First byte of an RPU after its NAL header (`rpu_nal_prefix`).
pub const RPU_PREFIX: u8 = 0x19;
/// Most pieces of one reshaping curve (`num_pivots_minus2` <= 7).
pub const MAX_PIECES: usize = 8;
/// Highest `vdr_rpu_id` / DM metadata id.
const MAX_RPU_ID: u32 = 15;
/// Most MMR orders.
const MAX_MMR_ORDER: usize = 3;

/// `rpu_data_header()`: what the RPU is and how its coefficients are coded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RpuHeader {
    pub rpu_type: u8,
    pub rpu_format: u16,
    pub vdr_rpu_profile: u8,
    pub vdr_rpu_level: u8,
    /// This RPU carried its own sequence info; when not, the fields below
    /// come from the last RPU that did.
    pub vdr_seq_info_present: bool,
    pub chroma_resampling_explicit_filter_flag: bool,
    /// 0: fixed point (`coefficient_log2_denom` fraction bits), 1: IEEE
    /// single-precision floats.
    pub coefficient_data_type: u8,
    pub coefficient_log2_denom: u32,
    pub vdr_rpu_normalized_idc: u8,
    pub bl_video_full_range_flag: bool,
    /// Base layer bit depth (the pivots' unit); 0 when the RPU format
    /// carries no bit depths.
    pub bl_bit_depth: u8,
    /// Enhancement layer bit depth (low byte of `el_bit_depth_minus8` + 8).
    pub el_bit_depth: u8,
    /// High bits of `el_bit_depth_minus8` (`ext_mapping_idc`).
    pub ext_mapping_idc: u32,
    pub vdr_bit_depth: u8,
    pub spatial_resampling_filter_flag: bool,
    pub el_spatial_resampling_filter_flag: bool,
    pub disable_residual_flag: bool,
    pub vdr_dm_metadata_present: bool,
    pub use_prev_vdr_rpu: bool,
    /// The mapping this RPU reuses when `use_prev_vdr_rpu`.
    pub prev_vdr_rpu_id: u8,
}

impl RpuHeader {
    /// The Dolby Vision profile the header points to, as dovi_tool and
    /// FFmpeg guess it for HEVC: 5 for a full-range profile-0 RPU (IPT-PQ-c2
    /// base layer), 7 / 4 when a residual enhancement layer is used (7 for
    /// a 12-bit VDR), else 8 for profile 1; 0 when unknown.
    pub fn guessed_profile(&self) -> u8 {
        match self.vdr_rpu_profile {
            0 if self.bl_video_full_range_flag => 5,
            1 if self.el_spatial_resampling_filter_flag && !self.disable_residual_flag => {
                if self.vdr_bit_depth == 12 {
                    7
                } else {
                    4
                }
            }
            1 => 8,
            _ => 0,
        }
    }

    /// The RPU format signals the bit depths and residual flags.
    fn has_bit_depths(&self) -> bool {
        self.rpu_format & 0x700 == 0
    }

    /// A non-linear quantiser (enhancement layer residual) follows the
    /// curves.
    fn uses_nlq(&self) -> bool {
        self.has_bit_depths() && !self.disable_residual_flag
    }
}

/// One piece of a reshaping curve, coefficients as real numbers in the
/// normalised domain (input: base layer code / (2^bl_bit_depth - 1);
/// output: 0..=1).
#[derive(Debug, Clone, PartialEq)]
pub enum ReshapePiece {
    /// `a0 + a1 x + a2 x^2` (`order` 1 or 2; unused terms are 0).
    Polynomial { order: u8, coef: [f64; 3] },
    /// Linear interpolation from `start` (at the piece's first pivot) to
    /// `end` (at its last), `linear_interp_flag`.
    LinearInterp { start: f64, end: f64 },
    /// Multivariate multiple regression over the three input components:
    /// `constant` plus, for each order k, the seven coefficients of
    /// `(c0, c1, c2, c0 c1, c0 c2, c1 c2, c0 c1 c2)^k`.
    Mmr {
        order: u8,
        constant: f64,
        coef: [[f64; 7]; MAX_MMR_ORDER],
    },
}

/// The curve of one component: cumulative pivots in base layer codes, one
/// piece between each pair.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReshapeCurve {
    pub pivots: Vec<u16>,
    pub pieces: Vec<ReshapePiece>,
}

/// NLQ (non-linear quantisation) parameters of one component, used to add
/// a full enhancement layer's residual. Parsed and kept; applying them
/// needs the enhancement layer, which is not decoded.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NlqComponent {
    pub offset: u32,
    pub vdr_in_max: f64,
    pub linear_deadzone_slope: f64,
    pub linear_deadzone_threshold: f64,
}

/// `rpu_data_nlq()`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NlqData {
    /// 0: linear with dead zone (the only method in use).
    pub method_idc: u8,
    pub pivots: [u16; 2],
    pub components: [NlqComponent; 3],
}

impl NlqData {
    /// The enhancement layer adds nothing (a "minimal" one, MEL): the
    /// curves alone make the picture.
    fn adds_nothing(&self) -> bool {
        self.components.iter().all(|c| {
            c.offset == 0
                && c.vdr_in_max == 1.0
                && c.linear_deadzone_slope == 0.0
                && c.linear_deadzone_threshold == 0.0
        })
    }
}

/// `vdr_rpu_data_payload()`: the reshaping of one `vdr_rpu_id`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RpuDataMapping {
    pub vdr_rpu_id: u8,
    pub mapping_color_space: u32,
    pub mapping_chroma_format_idc: u32,
    pub num_x_partitions: u32,
    pub num_y_partitions: u32,
    /// Base layer bit depth the pivots are coded in.
    pub bl_bit_depth: u8,
    pub curves: [ReshapeCurve; 3],
    pub nlq: Option<NlqData>,
}

/// Level 1 extension block: per-scene PQ statistics (12-bit PQ codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DmLevel1 {
    pub min_pq: u16,
    pub max_pq: u16,
    pub avg_pq: u16,
}

/// Level 2 extension block: trims for one target display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DmLevel2 {
    pub target_max_pq: u16,
    pub trim_slope: u16,
    pub trim_offset: u16,
    pub trim_power: u16,
    pub trim_chroma_weight: u16,
    pub trim_saturation_gain: u16,
    pub ms_weight: i16,
}

/// Level 5 extension block: active area offsets in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DmLevel5 {
    pub left: u16,
    pub right: u16,
    pub top: u16,
    pub bottom: u16,
}

/// Level 6 extension block: static HDR10-style metadata (nits; the
/// mastering minimum in 0.0001 nits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DmLevel6 {
    pub max_display_mastering_luminance: u16,
    pub min_display_mastering_luminance: u16,
    pub max_content_light_level: u16,
    pub max_frame_average_light_level: u16,
}

/// `vdr_dm_data_payload()`: display management metadata.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DmData {
    pub affected_dm_metadata_id: u8,
    pub current_dm_metadata_id: u8,
    pub scene_refresh_flag: u32,
    /// Y'CbCr (here I'P'T') -> R'G'B' (L'M'S') matrix, row major, / 2^13.
    pub ycc_to_rgb_coef: [i16; 9],
    /// Offsets subtracted before that matrix, / 2^28.
    pub ycc_to_rgb_offset: [u32; 3],
    /// RGB -> LMS matrix, row major, / 2^14.
    pub rgb_to_lms_coef: [i16; 9],
    pub signal_eotf: u16,
    pub signal_eotf_param: [u32; 3],
    pub signal_bit_depth: u8,
    pub signal_color_space: u8,
    pub signal_chroma_format: u8,
    pub signal_full_range_flag: u8,
    pub source_min_pq: u16,
    pub source_max_pq: u16,
    pub source_diagonal: u16,
    pub level1: Option<DmLevel1>,
    pub level2: Vec<DmLevel2>,
    pub level5: Option<DmLevel5>,
    pub level6: Option<DmLevel6>,
    /// Level of every extension block seen, parsed or skipped, in order.
    pub ext_block_levels: Vec<u8>,
}

impl DmData {
    /// The `ycc_to_rgb_offset` as fractions of full scale.
    pub fn nonlinear_offset(&self) -> [f32; 3] {
        self.ycc_to_rgb_offset
            .map(|o| (f64::from(o) / f64::from(1u32 << 28)) as f32)
    }
}

/// One parsed RPU, its mapping resolved (a `use_prev_vdr_rpu` RPU gets the
/// mapping it points to).
#[derive(Debug, Clone, PartialEq)]
pub struct DoviRpu {
    pub header: RpuHeader,
    pub mapping: Arc<RpuDataMapping>,
    pub dm: Option<DmData>,
}

impl DoviRpu {
    /// The frame-ready reshaping of this RPU.
    pub fn reshape(&self) -> DoviReshape {
        DoviReshape::new(self)
    }
}

/// Keeps what later RPUs may rely on: the mappings by `vdr_rpu_id`
/// (`use_prev_vdr_rpu_flag`) and the last sequence info (RPUs without
/// `vdr_seq_info_present_flag`).
#[derive(Debug, Default, Clone)]
pub struct RpuParser {
    seq: Option<RpuHeader>,
    /// Where the last header read has its
    /// `el_spatial_resampling_filter_flag` (then `disable_residual_flag`),
    /// in bits.
    residual_flags_at: Option<usize>,
    mappings: [Option<Arc<RpuDataMapping>>; MAX_RPU_ID as usize + 1],
}

impl RpuParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets every stored mapping and sequence info.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Parses one RPU: an HEVC `UNSPEC62` NAL unit (2-byte header, with
    /// emulation prevention), or the bare RPU without NAL header (already
    /// unescaped), with or without its `0x19` prefix. The CRC32 is checked.
    pub fn parse(&mut self, data: &[u8]) -> Result<DoviRpu> {
        let payload = rpu_payload(data)?;
        let mut r = BitReader::new(&payload);
        let header = self.parse_header(&mut r)?;
        let mapping = if header.use_prev_vdr_rpu {
            self.mappings[usize::from(header.prev_vdr_rpu_id)]
                .clone()
                .ok_or_else(|| {
                    err(format!(
                        "Dolby Vision RPU reuses mapping {} it has not seen",
                        header.prev_vdr_rpu_id
                    ))
                })?
        } else {
            let mapping = Arc::new(parse_mapping(&mut r, &header)?.0);
            self.mappings[usize::from(mapping.vdr_rpu_id)] = Some(Arc::clone(&mapping));
            mapping
        };
        let dm = if header.vdr_dm_metadata_present {
            Some(parse_dm(&mut r)?)
        } else {
            None
        };
        Ok(DoviRpu {
            header,
            mapping,
            dm,
        })
    }

    /// The RPU of a Blu-ray's two layers (profile 7) as one for its base
    /// layer alone (profile 8.1), a NAL unit with its header: televisions
    /// and phones that show Dolby Vision mostly take the single layer only,
    /// and would show such a film as plain HDR10. What dovi_tool's mode 2
    /// makes: the residual's parameters go, the curves stay unless they
    /// were made for a residual that is not there, and the colour matrices
    /// are the base layer's. An RPU of another profile comes back as it is.
    pub fn to_profile81(&mut self, nal: &[u8]) -> Result<Vec<u8>> {
        let payload = rpu_payload(nal)?;
        let mut r = BitReader::new(&payload);
        let header = self.parse_header(&mut r)?;
        if header.guessed_profile() != 7 {
            return Ok(nal.to_vec());
        }
        let header_end = r.position();
        let mut from = BitReader::new(&payload);
        let mut w = BitWriter::default();
        w.put(u64::from(RPU_PREFIX), 8);
        if let Some(at) = self.residual_flags_at {
            w.copy(&mut from, at)?;
            from.skip_bits(2)?;
            w.put(0b01, 2);
        }
        let rest = header_end - from.position();
        w.copy(&mut from, rest)?;
        if !header.use_prev_vdr_rpu {
            let (mapping, marks) = parse_mapping(&mut r, &header)?;
            let whole = mapping.nlq.as_ref().is_none_or(NlqData::adds_nothing);
            if whole {
                let pivots = marks.pivots_end - from.position();
                w.copy(&mut from, pivots)?;
            } else {
                w.ue(u32::from(mapping.vdr_rpu_id));
                w.ue(mapping.mapping_color_space);
                w.ue(mapping.mapping_chroma_format_idc);
                let bits = u32::from(mapping.bl_bit_depth);
                for _ in 0..3 {
                    // One piece from the first code to the last.
                    w.ue(0);
                    w.put(0, bits);
                    w.put((1 << bits) - 1, bits);
                }
            }
            w.ue(0);
            w.ue(0);
            if whole {
                from.skip_bits(marks.curves_start - from.position())?;
                w.copy(&mut from, marks.curves_end - marks.curves_start)?;
            } else {
                for _ in 0..3 {
                    // A polynomial of order 1, 0 + 1 x: nothing changes.
                    w.ue(0);
                    w.ue(0);
                    w.bit(false);
                    for one in [0, 1] {
                        if header.coefficient_data_type == 1 {
                            w.put(u64::from((one as f32).to_bits()), 32);
                        } else {
                            w.se(one);
                            w.put(0, header.coefficient_log2_denom);
                        }
                    }
                }
            }
        }
        if header.vdr_dm_metadata_present {
            dm_to_profile81(&mut r, &mut w)?;
        }
        w.align();
        let mut rpu = w.into_bytes();
        // The prefix is not part of what is summed.
        let crc = crc32_mpeg2(&rpu[1..]);
        rpu.extend_from_slice(&crc.to_be_bytes());
        rpu.push(0x80);
        let mut out = vec![62 << 1, 1];
        ebsp_from_rbsp(&rpu, &mut out);
        Ok(out)
    }

    fn parse_header(&mut self, r: &mut BitReader) -> Result<RpuHeader> {
        self.residual_flags_at = None;
        let mut h = RpuHeader {
            rpu_type: r.read_bits(6)? as u8,
            ..Default::default()
        };
        if h.rpu_type != 2 {
            return Err(err(format!(
                "Dolby Vision RPU type {} is not supported",
                h.rpu_type
            )));
        }
        h.rpu_format = r.read_bits(11)? as u16;
        h.vdr_rpu_profile = r.read_bits(4)? as u8;
        h.vdr_rpu_level = r.read_bits(4)? as u8;
        h.vdr_seq_info_present = r.read_flag()?;
        if h.vdr_seq_info_present {
            h.chroma_resampling_explicit_filter_flag = r.read_flag()?;
            h.coefficient_data_type = r.read_bits(2)? as u8;
            h.coefficient_log2_denom = match h.coefficient_data_type {
                0 => {
                    let denom = r.read_ue()?;
                    if !(13..=32).contains(&denom) {
                        return Err(err(format!(
                            "Dolby Vision RPU coefficient_log2_denom {denom}"
                        )));
                    }
                    denom
                }
                1 => 32,
                t => return Err(err(format!("Dolby Vision RPU coefficient data type {t}"))),
            };
            h.vdr_rpu_normalized_idc = r.read_bits(2)? as u8;
            h.bl_video_full_range_flag = r.read_flag()?;
            if h.has_bit_depths() {
                let bl = r.read_ue()?;
                let el = r.read_ue()?;
                let vdr = r.read_ue()?;
                if bl > 8 || (el & 0xff) > 8 || vdr > 8 {
                    return Err(err("Dolby Vision RPU bit depth out of range"));
                }
                h.bl_bit_depth = bl as u8 + 8;
                h.el_bit_depth = (el & 0xff) as u8 + 8;
                h.ext_mapping_idc = el >> 8;
                h.vdr_bit_depth = vdr as u8 + 8;
                h.spatial_resampling_filter_flag = r.read_flag()?;
                r.skip_bits(3)?; // reserved_zero_3bits
                self.residual_flags_at = Some(r.position());
                h.el_spatial_resampling_filter_flag = r.read_flag()?;
                h.disable_residual_flag = r.read_flag()?;
            }
        } else {
            let seq = self
                .seq
                .as_ref()
                .ok_or_else(|| err("Dolby Vision RPU without sequence info"))?;
            h.chroma_resampling_explicit_filter_flag = seq.chroma_resampling_explicit_filter_flag;
            h.coefficient_data_type = seq.coefficient_data_type;
            h.coefficient_log2_denom = seq.coefficient_log2_denom;
            h.vdr_rpu_normalized_idc = seq.vdr_rpu_normalized_idc;
            h.bl_video_full_range_flag = seq.bl_video_full_range_flag;
            h.bl_bit_depth = seq.bl_bit_depth;
            h.el_bit_depth = seq.el_bit_depth;
            h.ext_mapping_idc = seq.ext_mapping_idc;
            h.vdr_bit_depth = seq.vdr_bit_depth;
            h.spatial_resampling_filter_flag = seq.spatial_resampling_filter_flag;
            h.el_spatial_resampling_filter_flag = seq.el_spatial_resampling_filter_flag;
            h.disable_residual_flag = seq.disable_residual_flag;
        }
        h.vdr_dm_metadata_present = r.read_flag()?;
        h.use_prev_vdr_rpu = r.read_flag()?;
        if h.use_prev_vdr_rpu {
            let id = r.read_ue()?;
            if id > MAX_RPU_ID {
                return Err(err(format!("Dolby Vision prev_vdr_rpu_id {id}")));
            }
            h.prev_vdr_rpu_id = id as u8;
        }
        if h.vdr_seq_info_present {
            self.seq = Some(h.clone());
        }
        Ok(h)
    }
}

/// The header of an RPU alone (no state needed or kept), for telling the
/// profile of a stream from its first RPU. `None` when `data` is no valid
/// RPU (see [`RpuParser::parse`] for the forms accepted).
pub fn parse_header(data: &[u8]) -> Option<RpuHeader> {
    let payload = rpu_payload(data).ok()?;
    let mut parser = RpuParser::new();
    parser.parse_header(&mut BitReader::new(&payload)).ok()
}

/// The RPU bytes after the `0x19` prefix and before the CRC32, unescaped,
/// once the CRC matches.
fn rpu_payload(data: &[u8]) -> Result<Vec<u8>> {
    // An HEVC UNSPEC62 NAL unit: header `7C 01` (type 62, layer 0, tid 1).
    let mut bytes = if data.len() >= 2 && (data[0] >> 1) & 0x3f == 62 && data[0] & 0x80 == 0 {
        rbsp_from_ebsp(&data[2..])
    } else {
        data.to_vec()
    };
    if bytes.first() == Some(&RPU_PREFIX) {
        bytes.remove(0);
    }
    // `rpu_data_crc32` and the 0x80 terminator byte end the RPU;
    // trailing zero bytes may follow in an Annex B stream.
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.pop() != Some(0x80) {
        return Err(err("Dolby Vision RPU without its 0x80 terminator"));
    }
    if bytes.len() < 4 + 3 {
        return Err(err("Dolby Vision RPU too short"));
    }
    let body = bytes.len() - 4;
    let stored = u32::from_be_bytes(bytes[body..].try_into().unwrap());
    if crc32_mpeg2(&bytes[..body]) != stored {
        return Err(err("Dolby Vision RPU CRC mismatch"));
    }
    bytes.truncate(body);
    Ok(bytes)
}

/// CRC-32/MPEG-2: polynomial 0x04C11DB7, MSB first, initial value all
/// ones, no final XOR (the `rpu_data_crc32` checksum).
fn crc32_mpeg2(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = (i as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 {
                    (c << 1) ^ 0x04C1_1DB7
                } else {
                    c << 1
                };
            }
            *slot = c;
        }
        t
    });
    data.iter().fold(u32::MAX, |crc, &b| {
        (crc << 8) ^ table[((crc >> 24) ^ u32::from(b)) as usize]
    })
}

/// A coefficient: fixed point (`int` Exp-Golomb, signed or not, then
/// `coefficient_log2_denom` fraction bits) or an IEEE float.
fn read_coef(r: &mut BitReader, h: &RpuHeader, signed: bool) -> Result<f64> {
    if h.coefficient_data_type == 1 {
        return Ok(f64::from(f32::from_bits(r.read_bits(32)?)));
    }
    let int = if signed {
        i64::from(r.read_se()?)
    } else {
        i64::from(r.read_ue()?)
    };
    let frac = r.read_bits(h.coefficient_log2_denom)?;
    Ok(int as f64 + f64::from(frac) / (1u64 << h.coefficient_log2_denom) as f64)
}

/// Where the parts of a mapping are in its RPU, in bits.
struct MappingMarks {
    pivots_end: usize,
    curves_start: usize,
    curves_end: usize,
}

/// `rpu_data_header()`'s mapping part and `vdr_rpu_data_payload()`.
fn parse_mapping(r: &mut BitReader, h: &RpuHeader) -> Result<(RpuDataMapping, MappingMarks)> {
    if !h.has_bit_depths() || h.bl_bit_depth == 0 {
        return Err(err("Dolby Vision RPU mapping without bit depths"));
    }
    let bl_bits = u32::from(h.bl_bit_depth);
    let vdr_rpu_id = r.read_ue()?;
    if vdr_rpu_id > MAX_RPU_ID {
        return Err(err(format!("Dolby Vision vdr_rpu_id {vdr_rpu_id}")));
    }
    let mut m = RpuDataMapping {
        vdr_rpu_id: vdr_rpu_id as u8,
        mapping_color_space: r.read_ue()?,
        mapping_chroma_format_idc: r.read_ue()?,
        bl_bit_depth: h.bl_bit_depth,
        ..Default::default()
    };
    for curve in &mut m.curves {
        let num_pivots = r.read_ue()? as usize + 2;
        if num_pivots > MAX_PIECES + 1 {
            return Err(err(format!("Dolby Vision curve with {num_pivots} pivots")));
        }
        // Each pivot is coded as the step from the previous one.
        let mut pivot = 0u32;
        for _ in 0..num_pivots {
            pivot += r.read_bits(bl_bits)?;
            curve.pivots.push(pivot.min(u32::from(u16::MAX)) as u16);
        }
    }
    let pivots_end = r.position();
    let mut nlq = None;
    if h.uses_nlq() {
        let method_idc = r.read_bits(3)? as u8;
        let mut pivots = [0u16; 2];
        let mut pivot = 0u32;
        for p in &mut pivots {
            pivot += r.read_bits(bl_bits)?;
            *p = pivot.min(u32::from(u16::MAX)) as u16;
        }
        // The other method the patent names (mu-law) is documented
        // nowhere; FFmpeg refuses it as well.
        if method_idc != 0 {
            return Err(err(format!("Dolby Vision NLQ method {method_idc}")));
        }
        nlq = Some(NlqData {
            method_idc,
            pivots,
            ..Default::default()
        });
    }
    m.num_x_partitions = r.read_ue()?.saturating_add(1);
    m.num_y_partitions = r.read_ue()?.saturating_add(1);
    let curves_start = r.position();

    for curve in &mut m.curves {
        let pieces = curve.pivots.len() - 1;
        // The value at the current piece's first pivot, for linear
        // interpolation pieces (each one codes only its end value after
        // the first).
        let mut value_at_pivot: Option<f64> = None;
        for i in 0..pieces {
            let mapping_idc = r.read_ue()?;
            let piece = match mapping_idc {
                0 => {
                    let order_minus1 = r.read_ue()?;
                    if order_minus1 > 1 {
                        return Err(err(format!(
                            "Dolby Vision polynomial order {}",
                            order_minus1 + 1
                        )));
                    }
                    let linear_interp = order_minus1 == 0 && r.read_flag()?;
                    if linear_interp {
                        let start = if i == 0 {
                            read_coef(r, h, false)?
                        } else {
                            value_at_pivot.ok_or_else(|| {
                                err("Dolby Vision linear interpolation without a start value")
                            })?
                        };
                        let end = read_coef(r, h, false)?;
                        ReshapePiece::LinearInterp { start, end }
                    } else {
                        let order = order_minus1 as u8 + 1;
                        let mut coef = [0.0; 3];
                        for c in coef.iter_mut().take(usize::from(order) + 1) {
                            *c = read_coef(r, h, true)?;
                        }
                        ReshapePiece::Polynomial { order, coef }
                    }
                }
                1 => {
                    let order = r.read_bits(2)? as u8 + 1;
                    if usize::from(order) > MAX_MMR_ORDER {
                        return Err(err("Dolby Vision MMR order 4"));
                    }
                    let constant = read_coef(r, h, true)?;
                    let mut coef = [[0.0; 7]; MAX_MMR_ORDER];
                    for row in coef.iter_mut().take(usize::from(order)) {
                        for c in row.iter_mut() {
                            *c = read_coef(r, h, true)?;
                        }
                    }
                    ReshapePiece::Mmr {
                        order,
                        constant,
                        coef,
                    }
                }
                idc => return Err(err(format!("Dolby Vision mapping_idc {idc}"))),
            };
            // Where the next piece starts: this piece's value at its end.
            let hi = f64::from(curve.pivots[i + 1]) / f64::from((1u32 << bl_bits) - 1);
            value_at_pivot = match &piece {
                ReshapePiece::Polynomial { coef, .. } => {
                    Some(coef[0] + coef[1] * hi + coef[2] * hi * hi)
                }
                ReshapePiece::LinearInterp { end, .. } => Some(*end),
                ReshapePiece::Mmr { .. } => None,
            };
            curve.pieces.push(piece);
        }
    }

    let marks = MappingMarks {
        pivots_end,
        curves_start,
        curves_end: r.position(),
    };
    if let Some(nlq) = nlq.as_mut() {
        let el_bits = u32::from(h.el_bit_depth);
        for c in &mut nlq.components {
            c.offset = r.read_bits(el_bits)?;
            c.vdr_in_max = read_coef(r, h, false)?;
            c.linear_deadzone_slope = read_coef(r, h, false)?;
            c.linear_deadzone_threshold = read_coef(r, h, false)?;
        }
    }
    m.nlq = nlq;
    Ok((m, marks))
}

/// `vdr_dm_data_payload()` as it is but for the matrices, which become the
/// ones of a profile 8.1 base layer (BT.2020 Y'CbCr, limited range).
fn dm_to_profile81(r: &mut BitReader, w: &mut BitWriter) -> Result<()> {
    const YCC_TO_RGB: [i16; 9] = [9574, 0, 13802, 9574, -1540, -5348, 9574, 17610, 0];
    const OFFSETS: [u32; 3] = [1 << 24, 1 << 27, 1 << 27];
    const RGB_TO_LMS: [i16; 9] = [7222, 8771, 390, 2654, 12430, 1300, 0, 422, 15962];
    for _ in 0..3 {
        // The metadata ids and the scene refresh flag.
        w.ue(r.read_ue()?);
    }
    r.skip_bits(9 * 16 + 3 * 32 + 9 * 16)?;
    for c in YCC_TO_RGB {
        w.put(u64::from(c as u16), 16);
    }
    for o in OFFSETS {
        w.put(u64::from(o), 32);
    }
    for c in RGB_TO_LMS {
        w.put(u64::from(c as u16), 16);
    }
    // The transfer and the bit depth; the colour space; the rest.
    w.copy(r, 16 + 16 + 16 + 32 + 5)?;
    r.skip_bits(2)?;
    w.put(0, 2);
    w.copy(r, 2 + 2 + 12 + 12 + 10)?;
    copy_ext_blocks(r, w)?;
    if r.bits_left() >= 8 {
        copy_ext_blocks(r, w)?;
    }
    Ok(())
}

/// One `ext_metadata_block` list as it is ([`parse_ext_blocks`]), aligned
/// where it lands.
fn copy_ext_blocks(r: &mut BitReader, w: &mut BitWriter) -> Result<()> {
    let count = r.read_ue()?;
    w.ue(count);
    let misaligned = r.position() % 8;
    if misaligned != 0 {
        r.skip_bits(8 - misaligned)?;
    }
    w.align();
    for _ in 0..count {
        let length = r.read_ue()?;
        w.ue(length);
        // The level, then `length` bytes.
        w.copy(r, 8 + length as usize * 8)?;
    }
    Ok(())
}

/// `vdr_dm_data_payload()` with its extension blocks (CM v2.9, then the
/// CM v4.0 ones when bits are left).
fn parse_dm(r: &mut BitReader) -> Result<DmData> {
    let affected = r.read_ue()?;
    let current = r.read_ue()?;
    if affected > MAX_RPU_ID || current > MAX_RPU_ID {
        return Err(err("Dolby Vision DM metadata id out of range"));
    }
    let mut dm = DmData {
        affected_dm_metadata_id: affected as u8,
        current_dm_metadata_id: current as u8,
        scene_refresh_flag: r.read_ue()?,
        ..Default::default()
    };
    for c in &mut dm.ycc_to_rgb_coef {
        *c = r.read_bits(16)? as u16 as i16;
    }
    for o in &mut dm.ycc_to_rgb_offset {
        *o = r.read_bits(32)?;
    }
    for c in &mut dm.rgb_to_lms_coef {
        *c = r.read_bits(16)? as u16 as i16;
    }
    dm.signal_eotf = r.read_bits(16)? as u16;
    dm.signal_eotf_param = [r.read_bits(16)?, r.read_bits(16)?, r.read_bits(32)?];
    dm.signal_bit_depth = r.read_bits(5)? as u8;
    dm.signal_color_space = r.read_bits(2)? as u8;
    dm.signal_chroma_format = r.read_bits(2)? as u8;
    dm.signal_full_range_flag = r.read_bits(2)? as u8;
    dm.source_min_pq = r.read_bits(12)? as u16;
    dm.source_max_pq = r.read_bits(12)? as u16;
    dm.source_diagonal = r.read_bits(10)? as u16;
    parse_ext_blocks(r, &mut dm)?;
    // CM v4.0 blocks follow in a second list; a v2.9 RPU ends here (only
    // alignment bits were left before the CRC).
    if r.bits_left() >= 8 {
        parse_ext_blocks(r, &mut dm)?;
    }
    Ok(dm)
}

/// One `ext_metadata_block` list: count, byte alignment, then each block
/// as length (bytes), level and payload; unknown levels and the unread
/// rest of a known one are skipped by the length.
fn parse_ext_blocks(r: &mut BitReader, dm: &mut DmData) -> Result<()> {
    let count = r.read_ue()?;
    let misaligned = r.position() % 8;
    if misaligned != 0 {
        r.skip_bits(8 - misaligned)?;
    }
    for _ in 0..count {
        let length = r.read_ue()? as usize;
        let level = r.read_bits(8)? as u8;
        let start = r.position();
        if length * 8 > r.bits_left() {
            return Err(err("Dolby Vision extension block past the RPU's end"));
        }
        dm.ext_block_levels.push(level);
        match level {
            1 if length >= 5 => {
                dm.level1 = Some(DmLevel1 {
                    min_pq: r.read_bits(12)? as u16,
                    max_pq: r.read_bits(12)? as u16,
                    avg_pq: r.read_bits(12)? as u16,
                });
            }
            2 if length >= 11 => {
                let mut l2 = DmLevel2 {
                    target_max_pq: r.read_bits(12)? as u16,
                    trim_slope: r.read_bits(12)? as u16,
                    trim_offset: r.read_bits(12)? as u16,
                    trim_power: r.read_bits(12)? as u16,
                    trim_chroma_weight: r.read_bits(12)? as u16,
                    trim_saturation_gain: r.read_bits(12)? as u16,
                    ms_weight: 0,
                };
                // 13-bit two's complement.
                let w = r.read_bits(13)? as i32;
                l2.ms_weight = (if w >= 1 << 12 { w - (1 << 13) } else { w }) as i16;
                dm.level2.push(l2);
            }
            5 if length >= 7 => {
                dm.level5 = Some(DmLevel5 {
                    left: r.read_bits(13)? as u16,
                    right: r.read_bits(13)? as u16,
                    top: r.read_bits(13)? as u16,
                    bottom: r.read_bits(13)? as u16,
                });
            }
            6 if length >= 8 => {
                dm.level6 = Some(DmLevel6 {
                    max_display_mastering_luminance: r.read_bits(16)? as u16,
                    min_display_mastering_luminance: r.read_bits(16)? as u16,
                    max_content_light_level: r.read_bits(16)? as u16,
                    max_frame_average_light_level: r.read_bits(16)? as u16,
                });
            }
            _ => {}
        }
        let used = r.position() - start;
        r.skip_bits(length * 8 - used)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Frame-ready reshaping
// ---------------------------------------------------------------------------

/// `vec4`s of one component in [`DoviReshape::gpu_data`]: bounds, two of
/// interior pivots, one per piece of coefficients and six per piece of
/// MMR weights.
pub const DOVI_COMP_VEC4S: usize = 1 + 2 + MAX_PIECES + MAX_PIECES * 2 * MAX_MMR_ORDER;
/// `vec4`s of [`DoviReshape::gpu_data`]: the offset vector, then each
/// component's block.
pub const DOVI_GPU_VEC4S: usize = 1 + 3 * DOVI_COMP_VEC4S;
/// Pivot that no normalised sample reaches: fills unused pivot slots.
const PIVOT_SENTINEL: f32 = 1e9;

/// One piece, in the form the shaders evaluate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DoviPiece {
    /// `c[0] + c[1] x + c[2] x^2` of the component itself.
    Poly([f32; 3]),
    /// MMR of all three components (see [`ReshapePiece::Mmr`]).
    Mmr {
        order: u8,
        constant: f32,
        coef: [[f32; 7]; MAX_MMR_ORDER],
    },
}

/// The curve of one component, normalised: pivots as fractions of the
/// base layer's full scale.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DoviComponent {
    pub pivots: Vec<f32>,
    pub pieces: Vec<DoviPiece>,
}

impl DoviComponent {
    /// The piece `s` falls in: one past every interior pivot it reaches.
    fn piece_index(&self, s: f32) -> usize {
        let interior = &self.pivots[1..self.pivots.len().saturating_sub(1).max(1)];
        interior.iter().filter(|&&p| s >= p).count()
    }

    /// Reshapes component `c` of the clamped input `sig`.
    fn eval(&self, c: usize, sig: [f32; 3]) -> f32 {
        if self.pieces.is_empty() {
            return sig[c];
        }
        let s = sig[c];
        let i = self.piece_index(s).min(self.pieces.len() - 1);
        let v = match self.pieces[i] {
            DoviPiece::Poly([a0, a1, a2]) => (a2 * s + a1) * s + a0,
            DoviPiece::Mmr {
                order,
                constant,
                coef,
            } => {
                let x = mmr_terms(sig);
                let mut v = constant;
                let mut pow = x;
                for row in coef.iter().take(usize::from(order)) {
                    v += row.iter().zip(&pow).map(|(a, b)| a * b).sum::<f32>();
                    for (p, t) in pow.iter_mut().zip(&x) {
                        *p *= t;
                    }
                }
                v
            }
        };
        let lo = self.pivots[0];
        let hi = *self.pivots.last().unwrap();
        v.clamp(lo.min(hi), hi.max(lo))
    }
}

/// The seven MMR terms of the input components.
fn mmr_terms([a, b, c]: [f32; 3]) -> [f32; 7] {
    [a, b, c, a * b, a * c, b * c, a * b * c]
}

/// Level 1 values of a frame, as PQ signals in 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoviL1 {
    pub min_pq: f32,
    pub max_pq: f32,
    pub avg_pq: f32,
}

/// The Dolby Vision reshaping of one decoded frame, ready for the
/// renderers: per component the normalised curve, the offset the I'P'T'
/// -> L'M'S' matrix subtracts, and the dynamic metadata a tone mapper may
/// use. Renderers apply it to [`crate::ColorSpace::DolbyVisionIpt`]
/// pictures, before the IPT -> LMS matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct DoviReshape {
    /// Profile the RPU's header points to ([`RpuHeader::guessed_profile`]).
    pub profile: u8,
    pub components: [DoviComponent; 3],
    /// Offsets subtracted from the reshaped I, P, T before the IPT -> LMS
    /// matrix (`ycc_to_rgb_offset`; (0, 0.5, 0.5) without DM metadata).
    pub nonlinear_offset: [f32; 3],
    /// Scene statistics (L1).
    pub l1: Option<DoviL1>,
    /// Trims (L2), one per target display.
    pub l2: Vec<DmLevel2>,
    /// Static metadata (L6).
    pub l6: Option<DmLevel6>,
    /// `source_max_pq` of the DM metadata (12-bit PQ code), when present.
    pub source_max_pq: Option<u16>,
    gpu: Vec<[f32; 4]>,
}

impl DoviReshape {
    fn new(rpu: &DoviRpu) -> Self {
        let m = &rpu.mapping;
        let norm = 1.0 / f64::from((1u32 << m.bl_bit_depth.clamp(8, 16)) - 1);
        let components = std::array::from_fn(|c| {
            let curve = &m.curves[c];
            let pivots: Vec<f64> = curve.pivots.iter().map(|&p| f64::from(p) * norm).collect();
            let pieces = curve
                .pieces
                .iter()
                .enumerate()
                .map(|(i, piece)| match *piece {
                    ReshapePiece::Polynomial { coef, .. } => {
                        DoviPiece::Poly(coef.map(|v| v as f32))
                    }
                    ReshapePiece::LinearInterp { start, end } => {
                        let (x0, x1) = (pivots[i], pivots[i + 1]);
                        let slope = if x1 > x0 {
                            (end - start) / (x1 - x0)
                        } else {
                            0.0
                        };
                        DoviPiece::Poly([(start - slope * x0) as f32, slope as f32, 0.0])
                    }
                    ReshapePiece::Mmr {
                        order,
                        constant,
                        coef,
                    } => DoviPiece::Mmr {
                        order,
                        constant: constant as f32,
                        coef: coef.map(|row| row.map(|v| v as f32)),
                    },
                })
                .collect();
            DoviComponent {
                pivots: pivots.iter().map(|&p| p as f32).collect(),
                pieces,
            }
        });
        let dm = rpu.dm.as_ref();
        let mut reshape = Self {
            profile: rpu.header.guessed_profile(),
            components,
            nonlinear_offset: dm.map_or([0.0, 0.5, 0.5], DmData::nonlinear_offset),
            l1: dm.and_then(|d| d.level1).map(|l1| DoviL1 {
                min_pq: f32::from(l1.min_pq) / 4095.0,
                max_pq: f32::from(l1.max_pq) / 4095.0,
                avg_pq: f32::from(l1.avg_pq) / 4095.0,
            }),
            l2: dm.map(|d| d.level2.clone()).unwrap_or_default(),
            l6: dm.and_then(|d| d.level6),
            source_max_pq: dm.map(|d| d.source_max_pq),
            gpu: Vec::new(),
        };
        reshape.gpu = reshape.pack();
        reshape
    }

    /// Reshapes one sample: the base layer's components as fractions of
    /// full scale (code / (2^bits - 1)) in, the reshaped I, P, T (before
    /// [`Self::nonlinear_offset`]) out. The CPU twin of the shaders.
    pub fn apply(&self, sig: [f32; 3]) -> [f32; 3] {
        let sig = sig.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) });
        std::array::from_fn(|c| self.components[c].eval(c, sig))
    }

    /// [`DOVI_GPU_VEC4S`] `vec4`s for the shaders, in this layout:
    ///
    /// - `[0]`: `nonlinear_offset.xyz`, `w` = 1;
    /// - per component `c`, from `base = 1 + c * DOVI_COMP_VEC4S`:
    ///   - `base`: (first pivot, last pivot, pieces, 0): the output clamp;
    ///   - `base + 1 ..= base + 2`: the interior pivots, then
    ///     [`PIVOT_SENTINEL`]s;
    ///   - `base + 3 + i`: piece `i`: polynomial `(a0, a1, a2, 0)`, or MMR
    ///     `(constant, 0, 0, order)` (`w` > 0 marks MMR);
    ///   - `base + 11 + 6 i + 2 (k - 1)`: MMR order `k` of piece `i`:
    ///     `(c0, c1, c2, 0)` for the components, then `(c3, c4, c5, c6)`
    ///     for their products.
    pub fn gpu_data(&self) -> &[[f32; 4]] {
        &self.gpu
    }

    fn pack(&self) -> Vec<[f32; 4]> {
        let mut out = vec![[0.0f32; 4]; DOVI_GPU_VEC4S];
        let [o0, o1, o2] = self.nonlinear_offset;
        out[0] = [o0, o1, o2, 1.0];
        for (c, comp) in self.components.iter().enumerate() {
            let base = 1 + c * DOVI_COMP_VEC4S;
            let (lo, hi) = match (comp.pivots.first(), comp.pivots.last()) {
                (Some(&lo), Some(&hi)) => (lo.min(hi), hi.max(lo)),
                _ => (0.0, 1.0),
            };
            out[base] = [lo, hi, comp.pieces.len() as f32, 0.0];
            let mut pivots = [PIVOT_SENTINEL; 8];
            let interior = comp.pivots.len().saturating_sub(2).min(MAX_PIECES - 1);
            pivots[..interior].copy_from_slice(&comp.pivots[1..1 + interior]);
            out[base + 1] = [pivots[0], pivots[1], pivots[2], pivots[3]];
            out[base + 2] = [pivots[4], pivots[5], pivots[6], pivots[7]];
            for (i, piece) in comp.pieces.iter().take(MAX_PIECES).enumerate() {
                match *piece {
                    DoviPiece::Poly([a0, a1, a2]) => out[base + 3 + i] = [a0, a1, a2, 0.0],
                    DoviPiece::Mmr {
                        order,
                        constant,
                        coef,
                    } => {
                        out[base + 3 + i] = [constant, 0.0, 0.0, f32::from(order)];
                        let mmr = base + 3 + MAX_PIECES + 2 * MAX_MMR_ORDER * i;
                        for (k, row) in coef.iter().take(usize::from(order)).enumerate() {
                            out[mmr + 2 * k] = [row[0], row[1], row[2], 0.0];
                            out[mmr + 2 * k + 1] = [row[3], row[4], row[5], row[6]];
                        }
                    }
                }
            }
        }
        out
    }

    /// The scene's brightest level in nits from L1 (`max_pq`), for tone
    /// mapping.
    pub fn peak_nits(&self) -> Option<f32> {
        let l1 = self.l1?;
        (l1.max_pq > 0.0).then(|| pq_to_nits(l1.max_pq))
    }

    /// Static metadata from L6 (MaxCLL, MaxFALL, mastering luminance);
    /// zero values count as absent.
    pub fn hdr_metadata(&self) -> HdrMetadata {
        let Some(l6) = self.l6 else {
            return HdrMetadata::default();
        };
        let nz = |v: u16| (v > 0).then_some(u32::from(v));
        HdrMetadata {
            max_cll: nz(l6.max_content_light_level),
            max_fall: nz(l6.max_frame_average_light_level),
            mastering_max_luminance: nz(l6.max_display_mastering_luminance).map(|v| v as f32),
            mastering_min_luminance: nz(l6.min_display_mastering_luminance)
                .map(|v| v as f32 / 10_000.0),
            ..Default::default()
        }
    }
}

/// ST 2084 EOTF: PQ signal -> nits.
fn pq_to_nits(signal: f32) -> f32 {
    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    let p = f64::from(signal.clamp(0.0, 1.0)).powf(1.0 / M2);
    (((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10_000.0) as f32
}

// ---------------------------------------------------------------------------
// Packets -> frames
// ---------------------------------------------------------------------------

/// The RPU NAL unit of one HEVC access unit, if it carries one:
/// length-prefixed NAL units when `nal_length_size` is 1, 2 or 4 (falling
/// back to Annex B when the data starts with a start code and the length
/// walk fails), Annex B otherwise.
pub fn find_rpu_nal(data: &[u8], nal_length_size: u8) -> Option<&[u8]> {
    let is_rpu = |nal: &[u8]| nal.len() > 2 && (nal[0] >> 1) & 0x3f == 62 && nal[0] & 0x80 == 0;
    let mut found = None;
    if matches!(nal_length_size, 1 | 2 | 4) {
        if let Ok(nals) = super::split_avcc_nals(data, nal_length_size) {
            return nals.into_iter().find(|n| is_rpu(n));
        }
        if !super::looks_like_annexb(data) {
            return None;
        }
    }
    super::for_each_annexb_nal(data, |nal| {
        if found.is_none() && is_rpu(nal) {
            found = Some(nal);
        }
    });
    found
}

/// Whether an access unit carries an RPU.
pub fn has_rpu(nals: &[&[u8]]) -> bool {
    nals.iter().any(|n| nal_kind(n) == Some(62))
}

fn nal_kind(nal: &[u8]) -> Option<u8> {
    (nal.len() > 2).then(|| (nal[0] >> 1) & 0x3f)
}

/// Makes the access units of a two-layer stream (profile 7, a Blu-ray's)
/// single-layer ones (profile 8.1), for a decoder that takes only those.
#[derive(Debug, Default)]
pub struct SingleLayer {
    parser: RpuParser,
    failures: u64,
}

impl SingleLayer {
    /// The access unit without its enhancement layer, its RPU made for the
    /// base layer alone ([`RpuParser::to_profile81`]); one that cannot be
    /// read is left out.
    pub fn access_unit<'a>(&mut self, nals: &[&'a [u8]]) -> Vec<Cow<'a, [u8]>> {
        let mut out = Vec::with_capacity(nals.len());
        for &nal in nals {
            match nal_kind(nal) {
                Some(63) => {}
                Some(62) => match self.parser.to_profile81(nal) {
                    Ok(rpu) => out.push(Cow::Owned(rpu)),
                    Err(e) => {
                        self.failures += 1;
                        if self.failures % 256 == 1 {
                            log::warn!("Dolby Vision RPU left out: {e}");
                        }
                    }
                },
                _ => out.push(Cow::Borrowed(nal)),
            }
        }
        out
    }
}

/// Most RPUs waiting for their frame: decoders hold a few pictures for
/// reordering (HEVC's DPB has at most 16) plus their own queues.
const MAX_PENDING: usize = 64;
/// How far a frame's time may be from its packet's and still match (the
/// decoders round to microseconds at worst).
const PTS_MATCH_SECS: f64 = 0.001;

/// Pairs the RPUs of a Dolby Vision HEVC track's packets with the frames
/// the decoder returns, by presentation time, whatever the decoder (it
/// never sees the RPUs' content). Bounded: RPUs whose frame never comes
/// (dropped, skipped) are pushed out by newer ones.
#[derive(Debug)]
pub struct RpuTracker {
    parser: RpuParser,
    nal_length_size: u8,
    pending: VecDeque<(f64, Arc<DoviReshape>)>,
    /// The last reshaping handed to a frame, for frames whose packet's RPU
    /// was missing or did not parse.
    last: Option<Arc<DoviReshape>>,
    failures: u64,
}

impl RpuTracker {
    /// A tracker for `track` when it is Dolby Vision HEVC.
    pub fn for_track(track: &VideoTrackInfo) -> Option<Self> {
        (track.codec == VideoCodec::Hevc && track.dolby_vision_profile.is_some()).then(|| Self {
            parser: RpuParser::new(),
            nal_length_size: track.nal_length_size,
            pending: VecDeque::new(),
            last: None,
            failures: 0,
        })
    }

    /// Reads the RPU of a packet about to be decoded. Offering the same
    /// packet again (a decoder that had no room) replaces its entry.
    pub fn push_packet(&mut self, packet: &Packet) {
        let Some(nal) = find_rpu_nal(&packet.data, self.nal_length_size) else {
            return;
        };
        match self.parser.parse(nal) {
            Ok(rpu) => {
                let reshape = Arc::new(rpu.reshape());
                let pts = packet.pts_secs;
                self.pending
                    .retain(|(t, _)| (t - pts).abs() > PTS_MATCH_SECS / 2.0);
                if self.pending.len() >= MAX_PENDING {
                    self.pending.pop_front();
                }
                self.pending.push_back((pts, reshape));
            }
            Err(e) => {
                self.failures += 1;
                // The first failure and then every 256th: a broken RPU
                // usually repeats on every frame.
                if self.failures % 256 == 1 {
                    log::warn!("Dolby Vision RPU at {:.3} s: {e}", packet.pts_secs);
                }
            }
        }
    }

    /// The reshaping of the frame presented at `pts_secs`: its packet's
    /// RPU, else the last one handed out (reshaping changes per scene, not
    /// per frame, so that is the best guess for a frame whose RPU is
    /// missing).
    pub fn take(&mut self, pts_secs: f64) -> Option<Arc<DoviReshape>> {
        let best = self
            .pending
            .iter()
            .enumerate()
            .map(|(i, (t, _))| (i, (t - pts_secs).abs()))
            .filter(|&(_, d)| d <= PTS_MATCH_SECS)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        if let Some(i) = best {
            let (_, reshape) = self.pending.remove(i)?;
            self.last = Some(Arc::clone(&reshape));
            return Some(reshape);
        }
        self.last.clone()
    }

    /// Forgets the RPUs of packets that will not be decoded (a seek or a
    /// decoder reset). Stored mappings stay: the next RPUs may refer to
    /// them.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.last = None;
    }
}

#[cfg(test)]
pub(crate) mod tests;
