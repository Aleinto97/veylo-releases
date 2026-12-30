//! H.264 / AVC syntax parsers (ITU-T H.264 clause 7): sequence and picture
//! parameter sets and slice headers. All parsers take an RBSP *without* the
//! one-byte NAL header (see [`super::rbsp_from_ebsp`]).

use super::{BitReader, ColorSignal, NalHeader};
use crate::{ColorRange, ColorSpace, PlayerError, Result, TransferFunction};
use veylo_base::log;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

pub const NAL_SLICE: u8 = 1;
/// The three parts of a slice whose coefficients come apart from the rest: all but these, those of intra
/// macroblocks, and those of the others.
pub const NAL_SLICE_DPA: u8 = 2;
pub const NAL_SLICE_DPB: u8 = 3;
pub const NAL_SLICE_DPC: u8 = 4;
pub const NAL_SLICE_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;
pub const NAL_END_SEQUENCE: u8 = 10;
pub const NAL_END_STREAM: u8 = 11;
pub const NAL_FILLER: u8 = 12;
pub const NAL_SPS_EXT: u8 = 13;

/// Default_4x4_Intra (Table 7-3), in zig-zag (bitstream) order.
pub const DEFAULT_4X4_INTRA: [u8; 16] = [
    6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42,
];
/// Default_4x4_Inter (Table 7-3), in zig-zag order.
pub const DEFAULT_4X4_INTER: [u8; 16] = [
    10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34,
];
/// Default_8x8_Intra (Table 7-4), in zig-zag order.
pub const DEFAULT_8X8_INTRA: [u8; 64] = [
    6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23, 23, 23, 23, 23, 23, 25, 25, 25,
    25, 25, 25, 25, 27, 27, 27, 27, 27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31,
    31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42,
];
/// Default_8x8_Inter (Table 7-4), in zig-zag order.
pub const DEFAULT_8X8_INTER: [u8; 64] = [
    9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21, 21, 21, 21, 21, 21, 22, 22, 22,
    22, 22, 22, 22, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27,
    27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35,
];

/// Frame zig-zag scan for 4x4 blocks: coded index -> raster index.
pub const ZIGZAG_4X4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// Frame zig-zag scan for 8x8 blocks: coded index -> raster index.
pub const ZIGZAG_8X8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Scaling matrices in zig-zag order, indexed like the syntax: 4x4 lists
/// 0..6 (Intra Y/Cb/Cr, Inter Y/Cb/Cr) and 8x8 lists 0..6 (Intra Y, Inter Y,
/// Intra Cb, Inter Cb, Intra Cr, Inter Cr).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalingLists {
    pub list_4x4: [[u8; 16]; 6],
    pub list_8x8: [[u8; 64]; 6],
}

impl ScalingLists {
    /// 4x4 list `i` in raster order (weightScale4x4, 8.5.6).
    pub fn raster_4x4(&self, i: usize) -> [u8; 16] {
        let mut out = [0; 16];
        for (k, &v) in self.list_4x4[i].iter().enumerate() {
            out[ZIGZAG_4X4[k]] = v;
        }
        out
    }

    /// 8x8 list `i` in raster order (weightScale8x8, 8.5.7).
    pub fn raster_8x8(&self, i: usize) -> [u8; 64] {
        let mut out = [0; 64];
        for (k, &v) in self.list_8x8[i].iter().enumerate() {
            out[ZIGZAG_8X8[k]] = v;
        }
        out
    }
}

impl Default for ScalingLists {
    /// Flat_4x4_16 / Flat_8x8_16.
    fn default() -> Self {
        Self {
            list_4x4: [[16; 16]; 6],
            list_8x8: [[16; 64]; 6],
        }
    }
}

/// Parse one `scaling_list()`; returns `true` when useDefaultScalingMatrixFlag.
fn parse_scaling_list(r: &mut BitReader, list: &mut [u8]) -> Result<bool> {
    let mut last_scale: i32 = 8;
    let mut next_scale: i32 = 8;
    for (j, entry) in list.iter_mut().enumerate() {
        if next_scale != 0 {
            let delta = r.read_se()?;
            if !(-128..=127).contains(&delta) {
                return Err(err("delta_scale out of range"));
            }
            next_scale = (last_scale + delta + 256) % 256;
            if j == 0 && next_scale == 0 {
                return Ok(true);
            }
        }
        *entry = if next_scale == 0 {
            last_scale
        } else {
            next_scale
        } as u8;
        last_scale = *entry as i32;
    }
    Ok(false)
}

/// Parse the scaling lists of an SPS (`fallback == None`, rule A) or a PPS
/// (`fallback == Some(sps lists)`, rule B).
fn parse_scaling_matrix(
    r: &mut BitReader,
    count: usize,
    fallback: Option<&ScalingLists>,
) -> Result<ScalingLists> {
    let mut m = ScalingLists::default();
    for i in 0..count {
        let present = r.read_flag()?;
        if i < 6 {
            let use_default = if present {
                parse_scaling_list(r, &mut m.list_4x4[i])?
            } else {
                false
            };
            if !present {
                m.list_4x4[i] = match (i, fallback) {
                    (0, None) => DEFAULT_4X4_INTRA,
                    (3, None) => DEFAULT_4X4_INTER,
                    (0, Some(f)) => f.list_4x4[0],
                    (3, Some(f)) => f.list_4x4[3],
                    _ => m.list_4x4[i - 1],
                };
            } else if use_default {
                m.list_4x4[i] = if i < 3 {
                    DEFAULT_4X4_INTRA
                } else {
                    DEFAULT_4X4_INTER
                };
            }
        } else {
            let k = i - 6;
            let use_default = if present {
                parse_scaling_list(r, &mut m.list_8x8[k])?
            } else {
                false
            };
            if !present {
                m.list_8x8[k] = match (k, fallback) {
                    (0, None) => DEFAULT_8X8_INTRA,
                    (1, None) => DEFAULT_8X8_INTER,
                    (0, Some(f)) => f.list_8x8[0],
                    (1, Some(f)) => f.list_8x8[1],
                    _ => m.list_8x8[k - 2],
                };
            } else if use_default {
                m.list_8x8[k] = if k % 2 == 0 {
                    DEFAULT_8X8_INTRA
                } else {
                    DEFAULT_8X8_INTER
                };
            }
        }
    }
    // 8x8 lists that were not coded at all (4:2:0 chroma, or a PPS without
    // transform_8x8_mode_flag) follow fall-back rule A/B as well.
    for k in count.saturating_sub(6)..6 {
        m.list_8x8[k] = match (k, fallback) {
            (0, None) => DEFAULT_8X8_INTRA,
            (1, None) => DEFAULT_8X8_INTER,
            (0, Some(f)) => f.list_8x8[0],
            (1, Some(f)) => f.list_8x8[1],
            _ => m.list_8x8[k - 2],
        };
    }
    Ok(m)
}

fn parse_hrd(r: &mut BitReader) -> Result<()> {
    let cpb_cnt_minus1 = r.read_ue()?;
    if cpb_cnt_minus1 > 31 {
        return Err(err("cpb_cnt_minus1 out of range"));
    }
    r.read_bits(4)?; // bit_rate_scale
    r.read_bits(4)?; // cpb_size_scale
    for _ in 0..=cpb_cnt_minus1 {
        r.read_ue()?; // bit_rate_value_minus1
        r.read_ue()?; // cpb_size_value_minus1
        r.read_flag()?; // cbr_flag
    }
    r.read_bits(5)?; // initial_cpb_removal_delay_length_minus1
    r.read_bits(5)?; // cpb_removal_delay_length_minus1
    r.read_bits(5)?; // dpb_output_delay_length_minus1
    r.read_bits(5)?; // time_offset_length
    Ok(())
}

/// Video usability information (Annex E), the parts a player needs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Vui {
    pub aspect_ratio_idc: u8,
    pub sar_width: u16,
    pub sar_height: u16,
    pub video_signal_type_present_flag: bool,
    pub video_format: u8,
    pub video_full_range_flag: bool,
    pub colour_description_present_flag: bool,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    /// `chroma_sample_loc_type_top_field`, where it is stated.
    pub chroma_sample_loc_type: Option<u32>,
    pub timing_info_present_flag: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub fixed_frame_rate_flag: bool,
    pub bitstream_restriction_flag: bool,
    pub max_num_reorder_frames: u32,
    pub max_dec_frame_buffering: u32,
}

impl Vui {
    /// What the VUI says as far as it can be read: a stream is played
    /// without the end of it, and shape and colours come first.
    fn parse(r: &mut BitReader) -> Self {
        let mut v = Vui {
            colour_primaries: 2,
            transfer_characteristics: 2,
            matrix_coefficients: 2,
            ..Default::default()
        };
        if let Err(e) = v.read(r) {
            log::debug!("H.264 VUI read in part: {e}");
        }
        v
    }

    fn read(&mut self, r: &mut BitReader) -> Result<()> {
        let v = self;
        if r.read_flag()? {
            v.aspect_ratio_idc = r.read_bits(8)? as u8;
            if v.aspect_ratio_idc == 255 {
                v.sar_width = r.read_bits(16)? as u16;
                v.sar_height = r.read_bits(16)? as u16;
            }
        }
        if r.read_flag()? {
            r.read_flag()?; // overscan_appropriate_flag
        }
        v.video_signal_type_present_flag = r.read_flag()?;
        if v.video_signal_type_present_flag {
            v.video_format = r.read_bits(3)? as u8;
            v.video_full_range_flag = r.read_flag()?;
            v.colour_description_present_flag = r.read_flag()?;
            if v.colour_description_present_flag {
                v.colour_primaries = r.read_bits(8)? as u8;
                v.transfer_characteristics = r.read_bits(8)? as u8;
                v.matrix_coefficients = r.read_bits(8)? as u8;
            }
        }
        if r.read_flag()? {
            v.chroma_sample_loc_type = Some(r.read_ue()?);
            r.read_ue()?; // chroma_sample_loc_type_bottom_field
        }
        if r.read_flag()? {
            v.num_units_in_tick = r.read_bits(32)?;
            v.time_scale = r.read_bits(32)?;
            v.fixed_frame_rate_flag = r.read_flag()?;
            v.timing_info_present_flag = true;
        }
        let nal_hrd = r.read_flag()?;
        if nal_hrd {
            parse_hrd(r)?;
        }
        let vcl_hrd = r.read_flag()?;
        if vcl_hrd {
            parse_hrd(r)?;
        }
        if nal_hrd || vcl_hrd {
            r.read_flag()?; // low_delay_hrd_flag
        }
        r.read_flag()?; // pic_struct_present_flag
        if r.read_flag()? {
            r.read_flag()?; // motion_vectors_over_pic_boundaries_flag
            r.read_ue()?; // max_bytes_per_pic_denom
            r.read_ue()?; // max_bits_per_mb_denom
            r.read_ue()?; // log2_max_mv_length_horizontal
            r.read_ue()?; // log2_max_mv_length_vertical
            v.max_num_reorder_frames = r.read_ue()?;
            v.max_dec_frame_buffering = r.read_ue()?;
            // Said only now: half of it would size the buffer for nothing.
            v.bitstream_restriction_flag = true;
        }
        Ok(())
    }
}

/// `recovery_frame_cnt` of the recovery point message (D.1.8, payload type
/// 6) in an SEI unit without its header (EBSP): how many frames after this
/// one a decoder that starts here shows right pictures.
pub fn recovery_frame_cnt(ebsp: &[u8]) -> Option<u32> {
    // Sizes count the bytes before emulation prevention was added.
    let rbsp = super::rbsp_from_ebsp(ebsp);
    let mut rest = &rbsp[..];
    let number = |rest: &mut &[u8]| {
        let mut value = 0usize;
        loop {
            let (&b, after) = rest.split_first()?;
            *rest = after;
            value = value.saturating_add(usize::from(b));
            if b != 0xff {
                return Some(value);
            }
        }
    };
    loop {
        let kind = number(&mut rest)?;
        let size = number(&mut rest)?;
        if kind == 6 {
            return BitReader::new(rest).read_ue().ok();
        }
        rest = rest.get(size..)?;
    }
}

/// Which build of x264 wrote a stream, as it says in a message (a unit of SEI) with the first picture.
pub fn x264_build(unit: &[u8]) -> Option<u32> {
    const WORDS: &[u8] = b"x264 - core ";
    let at = unit.windows(WORDS.len()).position(|w| w == WORDS)?;
    let digits = unit[at + WORDS.len()..].iter().take(6);
    let digits = digits.take_while(|b| b.is_ascii_digit());
    digits.fold(None, |v: Option<u32>, b| {
        Some(v.unwrap_or(0) * 10 + u32::from(b - b'0'))
    })
}

/// Sequence parameter set (7.3.2.1.1).
#[derive(Debug, Clone, PartialEq)]
pub struct Sps {
    pub profile_idc: u8,
    /// constraint_set0..5 flags in bits 7..2 (as coded).
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub seq_parameter_set_id: u32,
    pub chroma_format_idc: u32,
    pub separate_colour_plane_flag: bool,
    pub bit_depth_luma_minus8: u32,
    pub bit_depth_chroma_minus8: u32,
    pub qpprime_y_zero_transform_bypass_flag: bool,
    pub seq_scaling_matrix_present_flag: bool,
    /// Effective SPS scaling lists (Flat_16 when none are coded).
    pub scaling_lists: ScalingLists,
    pub log2_max_frame_num_minus4: u32,
    pub pic_order_cnt_type: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    pub delta_pic_order_always_zero_flag: bool,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub offset_for_ref_frame: Vec<i32>,
    pub max_num_ref_frames: u32,
    pub gaps_in_frame_num_value_allowed_flag: bool,
    pub pic_width_in_mbs_minus1: u32,
    pub pic_height_in_map_units_minus1: u32,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub frame_cropping_flag: bool,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: bool,
    pub vui: Option<Vui>,
}

impl Sps {
    pub fn parse(rbsp: &[u8]) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let profile_idc = r.read_bits(8)? as u8;
        let constraint_flags = r.read_bits(8)? as u8;
        let level_idc = r.read_bits(8)? as u8;
        let seq_parameter_set_id = r.read_ue()?;
        if seq_parameter_set_id > 31 {
            return Err(err(format!(
                "seq_parameter_set_id {seq_parameter_set_id} out of range"
            )));
        }
        let mut chroma_format_idc = 1;
        let mut separate_colour_plane_flag = false;
        let mut bit_depth_luma_minus8 = 0;
        let mut bit_depth_chroma_minus8 = 0;
        let mut qpprime_y_zero_transform_bypass_flag = false;
        let mut seq_scaling_matrix_present_flag = false;
        let mut scaling_lists = ScalingLists::default();
        if matches!(
            profile_idc,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            chroma_format_idc = r.read_ue()?;
            if chroma_format_idc > 3 {
                return Err(err(format!(
                    "chroma_format_idc {chroma_format_idc} out of range"
                )));
            }
            if chroma_format_idc == 3 {
                separate_colour_plane_flag = r.read_flag()?;
            }
            bit_depth_luma_minus8 = r.read_ue()?;
            bit_depth_chroma_minus8 = r.read_ue()?;
            if bit_depth_luma_minus8 > 6 || bit_depth_chroma_minus8 > 6 {
                return Err(err("bit depth out of range"));
            }
            qpprime_y_zero_transform_bypass_flag = r.read_flag()?;
            seq_scaling_matrix_present_flag = r.read_flag()?;
            if seq_scaling_matrix_present_flag {
                let count = if chroma_format_idc != 3 { 8 } else { 12 };
                scaling_lists = parse_scaling_matrix(&mut r, count, None)?;
            }
        }
        let log2_max_frame_num_minus4 = r.read_ue()?;
        if log2_max_frame_num_minus4 > 12 {
            return Err(err("log2_max_frame_num_minus4 out of range"));
        }
        let pic_order_cnt_type = r.read_ue()?;
        let mut log2_max_pic_order_cnt_lsb_minus4 = 0;
        let mut delta_pic_order_always_zero_flag = false;
        let mut offset_for_non_ref_pic = 0;
        let mut offset_for_top_to_bottom_field = 0;
        let mut offset_for_ref_frame = Vec::new();
        match pic_order_cnt_type {
            0 => {
                log2_max_pic_order_cnt_lsb_minus4 = r.read_ue()?;
                if log2_max_pic_order_cnt_lsb_minus4 > 12 {
                    return Err(err("log2_max_pic_order_cnt_lsb_minus4 out of range"));
                }
            }
            1 => {
                delta_pic_order_always_zero_flag = r.read_flag()?;
                offset_for_non_ref_pic = r.read_se()?;
                offset_for_top_to_bottom_field = r.read_se()?;
                let n = r.read_ue()?;
                if n > 255 {
                    return Err(err("num_ref_frames_in_pic_order_cnt_cycle out of range"));
                }
                for _ in 0..n {
                    offset_for_ref_frame.push(r.read_se()?);
                }
            }
            2 => {}
            other => return Err(err(format!("pic_order_cnt_type {other} out of range"))),
        }
        let max_num_ref_frames = r.read_ue()?;
        if max_num_ref_frames > 16 {
            return Err(err("max_num_ref_frames out of range"));
        }
        let gaps_in_frame_num_value_allowed_flag = r.read_flag()?;
        let pic_width_in_mbs_minus1 = r.read_ue()?;
        let pic_height_in_map_units_minus1 = r.read_ue()?;
        if pic_width_in_mbs_minus1 > 1023 || pic_height_in_map_units_minus1 > 1023 {
            return Err(err("picture size out of range"));
        }
        let frame_mbs_only_flag = r.read_flag()?;
        let mb_adaptive_frame_field_flag = if !frame_mbs_only_flag {
            r.read_flag()?
        } else {
            false
        };
        let direct_8x8_inference_flag = r.read_flag()?;
        let frame_cropping_flag = r.read_flag()?;
        let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0, 0, 0, 0);
        if frame_cropping_flag {
            crop_l = r.read_ue()?;
            crop_r = r.read_ue()?;
            crop_t = r.read_ue()?;
            crop_b = r.read_ue()?;
        }
        let vui_parameters_present_flag = r.read_flag()?;
        let vui = vui_parameters_present_flag.then(|| Vui::parse(&mut r));

        let sps = Sps {
            profile_idc,
            constraint_flags,
            level_idc,
            seq_parameter_set_id,
            chroma_format_idc,
            separate_colour_plane_flag,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            qpprime_y_zero_transform_bypass_flag,
            seq_scaling_matrix_present_flag,
            scaling_lists,
            log2_max_frame_num_minus4,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb_minus4,
            delta_pic_order_always_zero_flag,
            offset_for_non_ref_pic,
            offset_for_top_to_bottom_field,
            offset_for_ref_frame,
            max_num_ref_frames,
            gaps_in_frame_num_value_allowed_flag,
            pic_width_in_mbs_minus1,
            pic_height_in_map_units_minus1,
            frame_mbs_only_flag,
            mb_adaptive_frame_field_flag,
            direct_8x8_inference_flag,
            frame_cropping_flag,
            frame_crop_left_offset: crop_l,
            frame_crop_right_offset: crop_r,
            frame_crop_top_offset: crop_t,
            frame_crop_bottom_offset: crop_b,
            vui_parameters_present_flag,
            vui,
        };
        // Saturating: offsets of a malformed SPS must not wrap round to a
        // crop that looks harmless.
        let (cw, ch) = (
            sps.crop_unit_x()
                .saturating_mul(crop_l.saturating_add(crop_r)),
            sps.crop_unit_y()
                .saturating_mul(crop_t.saturating_add(crop_b)),
        );
        if cw >= sps.coded_width() || ch >= sps.coded_height() {
            return Err(err("frame cropping removes the whole picture"));
        }
        Ok(sps)
    }

    pub fn constraint_set_flag(&self, n: u8) -> bool {
        n < 6 && self.constraint_flags & (0x80 >> n) != 0
    }

    pub fn max_frame_num(&self) -> u32 {
        1 << (self.log2_max_frame_num_minus4 + 4)
    }

    pub fn max_pic_order_cnt_lsb(&self) -> u32 {
        1 << (self.log2_max_pic_order_cnt_lsb_minus4 + 4)
    }

    /// ChromaArrayType.
    pub fn chroma_array_type(&self) -> u32 {
        if self.separate_colour_plane_flag {
            0
        } else {
            self.chroma_format_idc
        }
    }

    pub fn pic_width_in_mbs(&self) -> u32 {
        self.pic_width_in_mbs_minus1 + 1
    }

    pub fn frame_height_in_mbs(&self) -> u32 {
        (2 - self.frame_mbs_only_flag as u32) * (self.pic_height_in_map_units_minus1 + 1)
    }

    pub fn coded_width(&self) -> u32 {
        self.pic_width_in_mbs() * 16
    }

    pub fn coded_height(&self) -> u32 {
        self.frame_height_in_mbs() * 16
    }

    fn crop_unit_x(&self) -> u32 {
        match self.chroma_array_type() {
            1 | 2 => 2,
            _ => 1,
        }
    }

    fn crop_unit_y(&self) -> u32 {
        let field = 2 - self.frame_mbs_only_flag as u32;
        match self.chroma_array_type() {
            1 => 2 * field,
            _ => field,
        }
    }

    /// Left/top crop offset in luma samples.
    pub fn crop_left(&self) -> u32 {
        self.crop_unit_x() * self.frame_crop_left_offset
    }

    pub fn crop_top(&self) -> u32 {
        self.crop_unit_y() * self.frame_crop_top_offset
    }

    /// Display width after frame cropping.
    pub fn cropped_width(&self) -> u32 {
        self.coded_width()
            - self.crop_unit_x() * (self.frame_crop_left_offset + self.frame_crop_right_offset)
    }

    /// Display height after frame cropping.
    pub fn cropped_height(&self) -> u32 {
        self.coded_height()
            - self.crop_unit_y() * (self.frame_crop_top_offset + self.frame_crop_bottom_offset)
    }

    /// Colour matrix from the VUI; unspecified streams guess by size
    /// (SD -> BT.601, HD -> BT.709), like common players do.
    pub fn color_space(&self) -> ColorSpace {
        self.signalled_color_space()
            .unwrap_or_else(|| self.guess_color_space())
    }

    fn colour_description(&self) -> Option<&Vui> {
        self.vui
            .as_ref()
            .filter(|v| v.colour_description_present_flag)
    }

    /// Colour matrix only when the VUI states one.
    pub fn signalled_color_space(&self) -> Option<ColorSpace> {
        self.colour_description()
            .and_then(|v| super::color_space_from_matrix(v.matrix_coefficients))
    }

    /// SD/HD matrix convention for streams that do not state one.
    pub fn guess_color_space(&self) -> ColorSpace {
        if self.cropped_height() <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        }
    }

    /// Transfer function, when the VUI states one.
    pub fn transfer(&self) -> Option<TransferFunction> {
        self.colour_description()
            .and_then(|v| super::transfer_from_characteristics(v.transfer_characteristics))
    }

    /// Sample range, when the VUI carries `video_signal_type`.
    pub fn color_range(&self) -> Option<ColorRange> {
        self.vui
            .as_ref()
            .filter(|v| v.video_signal_type_present_flag)
            .map(|v| super::color_range_from_flag(v.video_full_range_flag))
    }

    /// Sample aspect ratio from the VUI `aspect_ratio_info`.
    pub fn sar(&self) -> Option<(u32, u32)> {
        self.vui.as_ref().and_then(|v| {
            super::sar_from_aspect_ratio_idc(v.aspect_ratio_idc, v.sar_width, v.sar_height)
        })
    }

    /// Everything the SPS signals about the picture's colour and shape.
    pub fn color_signal(&self) -> ColorSignal {
        ColorSignal {
            color_space: self.signalled_color_space(),
            transfer: self.transfer(),
            color_range: self.color_range(),
            sar: self.sar(),
            chroma_location: (self.vui.as_ref())
                .and_then(|v| v.chroma_sample_loc_type)
                .map(crate::ChromaLocation::from_h273),
            rgb: self.chroma_format_idc == 3
                && (self.vui.as_ref()).is_some_and(|v| v.matrix_coefficients == 0),
            ..Default::default()
        }
    }

    /// MaxDpbMbs from Table A-1.
    fn max_dpb_mbs(&self) -> u32 {
        match self.level_idc {
            9 => 396,
            10 => 396,
            11 if self.constraint_set_flag(3) && matches!(self.profile_idc, 66 | 77 | 88) => 396,
            11 => 900,
            12 | 13 | 20 => 2376,
            21 => 4752,
            22 | 30 => 8100,
            31 => 18000,
            32 => 20480,
            40 | 41 => 32768,
            42 => 34816,
            50 => 110400,
            51 | 52 => 184320,
            _ => 696320,
        }
    }

    /// Number of frame buffers the DPB needs (max_dec_frame_buffering).
    pub fn dpb_frames(&self) -> usize {
        let from_level =
            self.max_dpb_mbs() / (self.pic_width_in_mbs() * self.frame_height_in_mbs()).max(1);
        let mut frames = from_level.min(16);
        if let Some(v) = self.vui.as_ref().filter(|v| v.bitstream_restriction_flag) {
            frames = v.max_dec_frame_buffering.min(16);
        }
        frames.max(self.max_num_ref_frames).max(1) as usize
    }

    /// Frames the output process may hold back for reordering.
    pub fn max_reorder_frames(&self) -> usize {
        if let Some(v) = self.vui.as_ref().filter(|v| v.bitstream_restriction_flag) {
            return (v.max_num_reorder_frames as usize).min(self.dpb_frames());
        }
        // Intra-only/baseline-style streams and POC type 2 output in decode order.
        if self.pic_order_cnt_type == 2
            || (matches!(self.profile_idc, 44 | 86 | 100 | 110 | 122 | 244)
                && self.constraint_set_flag(3))
        {
            return 0;
        }
        self.dpb_frames()
    }
}

/// Picture parameter set (7.3.2.2).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pps {
    pub pic_parameter_set_id: u32,
    pub seq_parameter_set_id: u32,
    pub entropy_coding_mode_flag: bool,
    pub bottom_field_pic_order_in_frame_present_flag: bool,
    pub num_slice_groups_minus1: u32,
    pub slice_group_map_type: u32,
    pub slice_group_change_direction_flag: bool,
    pub slice_group_change_rate_minus1: u32,
    /// What the kinds 0, 2 and 6 of the map say: the lengths of runs less one, the corners of rectangles (upper
    /// left and lower right by turns), or the group of each unit.
    pub slice_groups: Vec<u32>,
    pub num_ref_idx_l0_default_active_minus1: u32,
    pub num_ref_idx_l1_default_active_minus1: u32,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i32,
    pub pic_init_qs_minus26: i32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_filter_control_present_flag: bool,
    pub constrained_intra_pred_flag: bool,
    pub redundant_pic_cnt_present_flag: bool,
    pub transform_8x8_mode_flag: bool,
    pub pic_scaling_matrix_present_flag: bool,
    /// Effective scaling lists for pictures using this PPS.
    pub scaling_lists: ScalingLists,
    pub second_chroma_qp_index_offset: i32,
}

impl Pps {
    /// `(pic_parameter_set_id, seq_parameter_set_id)` without a full parse,
    /// to find the SPS a PPS depends on.
    pub fn peek_ids(rbsp: &[u8]) -> Result<(u32, u32)> {
        let mut r = BitReader::new(rbsp);
        Ok((r.read_ue()?, r.read_ue()?))
    }

    pub fn parse(rbsp: &[u8], sps: &Sps) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let pic_parameter_set_id = r.read_ue()?;
        if pic_parameter_set_id > 255 {
            return Err(err("pic_parameter_set_id out of range"));
        }
        let seq_parameter_set_id = r.read_ue()?;
        if seq_parameter_set_id != sps.seq_parameter_set_id {
            return Err(err(format!(
                "PPS references SPS {seq_parameter_set_id}, got SPS {}",
                sps.seq_parameter_set_id
            )));
        }
        let entropy_coding_mode_flag = r.read_flag()?;
        let bottom_field_pic_order_in_frame_present_flag = r.read_flag()?;
        let num_slice_groups_minus1 = r.read_ue()?;
        if num_slice_groups_minus1 > 7 {
            return Err(err("num_slice_groups_minus1 out of range"));
        }
        let mut slice_group_map_type = 0;
        let mut slice_group_change_direction_flag = false;
        let mut slice_group_change_rate_minus1 = 0;
        let mut slice_groups = Vec::new();
        if num_slice_groups_minus1 > 0 {
            slice_group_map_type = r.read_ue()?;
            match slice_group_map_type {
                0 => {
                    for _ in 0..=num_slice_groups_minus1 {
                        slice_groups.push(r.read_ue()?); // run_length_minus1
                    }
                }
                2 => {
                    for _ in 0..num_slice_groups_minus1 {
                        slice_groups.push(r.read_ue()?); // top_left
                        slice_groups.push(r.read_ue()?); // bottom_right
                    }
                }
                3..=5 => {
                    slice_group_change_direction_flag = r.read_flag()?;
                    slice_group_change_rate_minus1 = r.read_ue()?;
                }
                6 => {
                    let pic_size_in_map_units_minus1 = r.read_ue()?;
                    let bits = 32 - num_slice_groups_minus1.leading_zeros(); // Ceil(Log2(n + 1))
                    for _ in 0..=pic_size_in_map_units_minus1 {
                        slice_groups.push(r.read_bits(bits)?); // slice_group_id
                    }
                }
                1 => {}
                other => return Err(err(format!("slice_group_map_type {other} out of range"))),
            }
        }
        let num_ref_idx_l0_default_active_minus1 = r.read_ue()?;
        let num_ref_idx_l1_default_active_minus1 = r.read_ue()?;
        if num_ref_idx_l0_default_active_minus1 > 31 || num_ref_idx_l1_default_active_minus1 > 31 {
            return Err(err("num_ref_idx default out of range"));
        }
        let weighted_pred_flag = r.read_flag()?;
        let weighted_bipred_idc = r.read_bits(2)?;
        let pic_init_qp_minus26 = r.read_se()?;
        let pic_init_qs_minus26 = r.read_se()?;
        let chroma_qp_index_offset = r.read_se()?;
        let deblocking_filter_control_present_flag = r.read_flag()?;
        let constrained_intra_pred_flag = r.read_flag()?;
        let redundant_pic_cnt_present_flag = r.read_flag()?;
        let mut transform_8x8_mode_flag = false;
        let mut pic_scaling_matrix_present_flag = false;
        let mut scaling_lists = sps.scaling_lists;
        let mut second_chroma_qp_index_offset = chroma_qp_index_offset;
        if r.more_rbsp_data() {
            transform_8x8_mode_flag = r.read_flag()?;
            pic_scaling_matrix_present_flag = r.read_flag()?;
            if pic_scaling_matrix_present_flag {
                let count = 6 + if sps.chroma_format_idc != 3 { 2 } else { 6 }
                    * transform_8x8_mode_flag as usize;
                // Fall-back rule B uses the SPS lists, unless the SPS coded none (rule A).
                let fallback = sps
                    .seq_scaling_matrix_present_flag
                    .then_some(&sps.scaling_lists);
                scaling_lists = parse_scaling_matrix(&mut r, count, fallback)?;
            }
            second_chroma_qp_index_offset = r.read_se()?;
        }
        Ok(Pps {
            pic_parameter_set_id,
            seq_parameter_set_id,
            entropy_coding_mode_flag,
            bottom_field_pic_order_in_frame_present_flag,
            num_slice_groups_minus1,
            slice_group_map_type,
            slice_group_change_direction_flag,
            slice_group_change_rate_minus1,
            slice_groups,
            num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_default_active_minus1,
            weighted_pred_flag,
            weighted_bipred_idc,
            pic_init_qp_minus26,
            pic_init_qs_minus26,
            chroma_qp_index_offset,
            deblocking_filter_control_present_flag,
            constrained_intra_pred_flag,
            redundant_pic_cnt_present_flag,
            transform_8x8_mode_flag,
            pic_scaling_matrix_present_flag,
            scaling_lists,
            second_chroma_qp_index_offset,
        })
    }
}

/// Whether a stream may use what no graphics chip has, though its driver may say nothing of it and show
/// garbage: macroblocks without a transform (nothing of the film is lost then), macroblocks dealt out to slice
/// groups, or what only the Extended profile has.
pub fn beyond_chips(sps: &Sps, pps: &Pps) -> bool {
    // (Some of that profile say that they are of the Main one too.)
    let extended = sps.profile_idc == 88 && !sps.constraint_set_flag(1);
    sps.qpprime_y_zero_transform_bypass_flag || pps.num_slice_groups_minus1 > 0 || extended
}
/// Whether a stream may have pictures whose macroblocks are of frames and of fields by turns, and mixes two others as
/// near as each is. Apple's decoder reckons the weights of those of fields as if they were of frames, and what is made
/// from such a picture is off as well.
// (Asked on a Mac alone.)
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn weighs_fields_by_nearness(sps: &Sps, pps: &Pps) -> bool {
    let pairs = sps.mb_adaptive_frame_field_flag && !sps.frame_mbs_only_flag;
    pairs && pps.weighted_bipred_idc == 2
}
/// Whether any parameter sets among the units a container has of a stream are so.
pub fn any_parameters(units: &[Vec<u8>], so: fn(&Sps, &Pps) -> bool) -> bool {
    let of = |kind: u8| {
        let parsed = units.iter().filter_map(|unit| ParsedNal::new(unit).ok());
        parsed.filter(move |unit| unit.header.nal_unit_type == kind)
    };
    let sequences = of(NAL_SPS).filter_map(|unit| Sps::parse(&unit.rbsp).ok());
    let sequences: Vec<Sps> = sequences.collect();
    let mut both = of(NAL_PPS).flat_map(|unit| {
        let pictures = sequences.iter().filter_map(move |sps| {
            let pps = Pps::parse(&unit.rbsp, sps).ok()?;
            Some((sps, pps))
        });
        pictures.collect::<Vec<_>>()
    });
    both.any(|(sps, pps)| so(sps, &pps))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceType {
    P,
    B,
    I,
    Sp,
    Si,
}

impl SliceType {
    pub fn from_raw(raw: u32) -> Result<Self> {
        Ok(match raw % 5 {
            0 => SliceType::P,
            1 => SliceType::B,
            2 => SliceType::I,
            3 => SliceType::Sp,
            _ => SliceType::Si,
        })
    }

    /// Value in 0..5 (P, B, I, SP, SI), as VA-API and the syntax use it.
    pub fn raw(self) -> u8 {
        match self {
            SliceType::P => 0,
            SliceType::B => 1,
            SliceType::I => 2,
            SliceType::Sp => 3,
            SliceType::Si => 4,
        }
    }

    pub fn is_intra(self) -> bool {
        matches!(self, SliceType::I | SliceType::Si)
    }

    pub fn is_b(self) -> bool {
        self == SliceType::B
    }

    pub fn is_p(self) -> bool {
        matches!(self, SliceType::P | SliceType::Sp)
    }
}

/// One `ref_pic_list_modification` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefPicListModification {
    /// modification_of_pic_nums_idc (0, 1 or 2).
    pub idc: u32,
    /// abs_diff_pic_num_minus1 (idc 0/1) or long_term_pic_num (idc 2).
    pub value: u32,
}

/// One memory_management_control_operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mmco {
    pub op: u32,
    pub difference_of_pic_nums_minus1: u32,
    pub long_term_pic_num: u32,
    pub long_term_frame_idx: u32,
    pub max_long_term_frame_idx_plus1: u32,
}

/// Explicit weighted prediction table, with inferred defaults filled in.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PredWeightTable {
    pub luma_log2_weight_denom: u32,
    pub chroma_log2_weight_denom: u32,
    /// Per list: was any luma / chroma weight coded.
    pub luma_weight_flag: [bool; 2],
    pub chroma_weight_flag: [bool; 2],
    /// `[list][ref_idx]`.
    pub luma_weight: [Vec<i16>; 2],
    pub luma_offset: [Vec<i16>; 2],
    /// `[list][ref_idx][cb/cr]`.
    pub chroma_weight: [Vec<[i16; 2]>; 2],
    pub chroma_offset: [Vec<[i16; 2]>; 2],
}

/// `dec_ref_pic_marking()`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DecRefPicMarking {
    pub no_output_of_prior_pics_flag: bool,
    pub long_term_reference_flag: bool,
    pub adaptive_ref_pic_marking_mode_flag: bool,
    pub mmcos: Vec<Mmco>,
}

/// Slice header (7.3.3).
#[derive(Debug, Clone, PartialEq)]
pub struct SliceHeader {
    pub nal_unit_type: u8,
    pub nal_ref_idc: u8,
    pub first_mb_in_slice: u32,
    /// slice_type as coded (0..=9).
    pub slice_type_raw: u32,
    pub slice_type: SliceType,
    pub pic_parameter_set_id: u32,
    pub colour_plane_id: u32,
    pub frame_num: u32,
    pub field_pic_flag: bool,
    pub bottom_field_flag: bool,
    pub idr_pic_id: u32,
    pub pic_order_cnt_lsb: u32,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt: [i32; 2],
    pub redundant_pic_cnt: u32,
    pub direct_spatial_mv_pred_flag: bool,
    pub num_ref_idx_active_override_flag: bool,
    pub num_ref_idx_l0_active_minus1: u32,
    pub num_ref_idx_l1_active_minus1: u32,
    pub ref_pic_list_modification_flag: [bool; 2],
    pub ref_pic_list_modifications: [Vec<RefPicListModification>; 2],
    pub pred_weight_table: Option<PredWeightTable>,
    pub dec_ref_pic_marking: DecRefPicMarking,
    pub cabac_init_idc: u32,
    pub slice_qp_delta: i32,
    pub sp_for_switch_flag: bool,
    pub slice_qs_delta: i32,
    pub disable_deblocking_filter_idc: u32,
    pub slice_alpha_c0_offset_div2: i32,
    pub slice_beta_offset_div2: i32,
    pub slice_group_change_cycle: u32,
    /// Size of `slice_header()` in bits within the RBSP passed to
    /// [`SliceHeader::parse`] (no NAL header, emulation prevention removed).
    pub header_bit_size: usize,
}

impl SliceHeader {
    pub fn is_idr(&self) -> bool {
        self.nal_unit_type == NAL_SLICE_IDR
    }

    /// `first_mb_in_slice` and `pic_parameter_set_id` without a full parse.
    pub fn peek_pps_id(rbsp: &[u8]) -> Result<(u32, u32)> {
        let mut r = BitReader::new(rbsp);
        let first_mb = r.read_ue()?;
        r.read_ue()?;
        Ok((first_mb, r.read_ue()?))
    }

    /// Whether `mmco == 5` occurs in this slice's marking.
    pub fn has_mmco5(&self) -> bool {
        self.dec_ref_pic_marking.mmcos.iter().any(|m| m.op == 5)
    }

    pub fn parse(
        rbsp: &[u8],
        nal_unit_type: u8,
        nal_ref_idc: u8,
        sps: &Sps,
        pps: &Pps,
    ) -> Result<Self> {
        if !matches!(nal_unit_type, NAL_SLICE | NAL_SLICE_DPA | NAL_SLICE_IDR) {
            return Err(err(format!(
                "NAL type {nal_unit_type} is not a coded slice"
            )));
        }
        let idr = nal_unit_type == NAL_SLICE_IDR;
        let mut r = BitReader::new(rbsp);
        let first_mb_in_slice = r.read_ue()?;
        let slice_type_raw = r.read_ue()?;
        if slice_type_raw > 9 {
            return Err(err(format!("slice_type {slice_type_raw} out of range")));
        }
        let slice_type = SliceType::from_raw(slice_type_raw)?;
        if idr && !slice_type.is_intra() {
            return Err(err("IDR slice is not intra"));
        }
        let pic_parameter_set_id = r.read_ue()?;
        if pic_parameter_set_id != pps.pic_parameter_set_id {
            return Err(err("slice PPS id does not match the given PPS"));
        }
        let max_mbs = sps.pic_width_in_mbs() * sps.frame_height_in_mbs();
        if first_mb_in_slice >= max_mbs {
            return Err(err("first_mb_in_slice out of range"));
        }
        let colour_plane_id = if sps.separate_colour_plane_flag {
            r.read_bits(2)?
        } else {
            0
        };
        let frame_num = r.read_bits(sps.log2_max_frame_num_minus4 + 4)?;
        let mut field_pic_flag = false;
        let mut bottom_field_flag = false;
        if !sps.frame_mbs_only_flag {
            field_pic_flag = r.read_flag()?;
            if field_pic_flag {
                bottom_field_flag = r.read_flag()?;
            }
        }
        let idr_pic_id = if idr { r.read_ue()? } else { 0 };
        let mut pic_order_cnt_lsb = 0;
        let mut delta_pic_order_cnt_bottom = 0;
        let mut delta_pic_order_cnt = [0; 2];
        if sps.pic_order_cnt_type == 0 {
            pic_order_cnt_lsb = r.read_bits(sps.log2_max_pic_order_cnt_lsb_minus4 + 4)?;
            if pps.bottom_field_pic_order_in_frame_present_flag && !field_pic_flag {
                delta_pic_order_cnt_bottom = r.read_se()?;
            }
        }
        if sps.pic_order_cnt_type == 1 && !sps.delta_pic_order_always_zero_flag {
            delta_pic_order_cnt[0] = r.read_se()?;
            if pps.bottom_field_pic_order_in_frame_present_flag && !field_pic_flag {
                delta_pic_order_cnt[1] = r.read_se()?;
            }
        }
        let redundant_pic_cnt = if pps.redundant_pic_cnt_present_flag {
            r.read_ue()?
        } else {
            0
        };
        let direct_spatial_mv_pred_flag = if slice_type.is_b() {
            r.read_flag()?
        } else {
            false
        };
        let mut num_ref_idx_active_override_flag = false;
        let mut l0 = pps.num_ref_idx_l0_default_active_minus1;
        let mut l1 = pps.num_ref_idx_l1_default_active_minus1;
        if slice_type.is_p() || slice_type.is_b() {
            num_ref_idx_active_override_flag = r.read_flag()?;
            if num_ref_idx_active_override_flag {
                l0 = r.read_ue()?;
                if slice_type.is_b() {
                    l1 = r.read_ue()?;
                }
            }
        }
        let max_idx = if field_pic_flag { 31 } else { 15 };
        if l0 > max_idx || l1 > max_idx {
            return Err(err("num_ref_idx_active_minus1 out of range"));
        }
        if slice_type.is_intra() {
            l0 = 0;
            l1 = 0;
        } else if !slice_type.is_b() {
            l1 = 0;
        }

        // ref_pic_list_modification()
        let mut ref_pic_list_modification_flag = [false; 2];
        let mut ref_pic_list_modifications: [Vec<RefPicListModification>; 2] = Default::default();
        let lists = if slice_type.is_b() {
            2
        } else if slice_type.is_intra() {
            0
        } else {
            1
        };
        for list in 0..lists {
            ref_pic_list_modification_flag[list] = r.read_flag()?;
            if ref_pic_list_modification_flag[list] {
                loop {
                    let idc = r.read_ue()?;
                    match idc {
                        0..=2 => {
                            let value = r.read_ue()?;
                            ref_pic_list_modifications[list]
                                .push(RefPicListModification { idc, value });
                            if ref_pic_list_modifications[list].len() > 33 {
                                return Err(err("too many ref_pic_list_modification operations"));
                            }
                        }
                        3 => break,
                        other => {
                            return Err(err(format!(
                                "modification_of_pic_nums_idc {other} out of range"
                            )))
                        }
                    }
                }
            }
        }

        // pred_weight_table()
        let pred_weight_table = if (pps.weighted_pred_flag && slice_type.is_p())
            || (pps.weighted_bipred_idc == 1 && slice_type.is_b())
        {
            let mut t = PredWeightTable {
                luma_log2_weight_denom: r.read_ue()?,
                ..Default::default()
            };
            if t.luma_log2_weight_denom > 7 {
                return Err(err("luma_log2_weight_denom out of range"));
            }
            let chroma = sps.chroma_array_type() != 0;
            if chroma {
                t.chroma_log2_weight_denom = r.read_ue()?;
                if t.chroma_log2_weight_denom > 7 {
                    return Err(err("chroma_log2_weight_denom out of range"));
                }
            }
            let counts = [l0 + 1, if slice_type.is_b() { l1 + 1 } else { 0 }];
            for list in 0..2 {
                for _ in 0..counts[list] {
                    let mut lw = 1i16 << t.luma_log2_weight_denom;
                    let mut lo = 0i16;
                    if r.read_flag()? {
                        t.luma_weight_flag[list] = true;
                        lw = r.read_se()? as i16;
                        lo = r.read_se()? as i16;
                    }
                    t.luma_weight[list].push(lw);
                    t.luma_offset[list].push(lo);
                    let dw = 1i16 << t.chroma_log2_weight_denom;
                    let mut cw = [dw, dw];
                    let mut co = [0i16; 2];
                    if chroma && r.read_flag()? {
                        t.chroma_weight_flag[list] = true;
                        for j in 0..2 {
                            cw[j] = r.read_se()? as i16;
                            co[j] = r.read_se()? as i16;
                        }
                    }
                    t.chroma_weight[list].push(cw);
                    t.chroma_offset[list].push(co);
                }
            }
            Some(t)
        } else {
            None
        };

        // dec_ref_pic_marking()
        let mut marking = DecRefPicMarking::default();
        if nal_ref_idc != 0 {
            if idr {
                marking.no_output_of_prior_pics_flag = r.read_flag()?;
                marking.long_term_reference_flag = r.read_flag()?;
            } else {
                marking.adaptive_ref_pic_marking_mode_flag = r.read_flag()?;
                if marking.adaptive_ref_pic_marking_mode_flag {
                    loop {
                        let op = r.read_ue()?;
                        if op == 0 {
                            break;
                        }
                        if op > 6 {
                            return Err(err(format!(
                                "memory_management_control_operation {op} out of range"
                            )));
                        }
                        let mut m = Mmco {
                            op,
                            ..Default::default()
                        };
                        if op == 1 || op == 3 {
                            m.difference_of_pic_nums_minus1 = r.read_ue()?;
                        }
                        if op == 2 {
                            m.long_term_pic_num = r.read_ue()?;
                        }
                        if op == 3 || op == 6 {
                            m.long_term_frame_idx = r.read_ue()?;
                        }
                        if op == 4 {
                            m.max_long_term_frame_idx_plus1 = r.read_ue()?;
                        }
                        marking.mmcos.push(m);
                        if marking.mmcos.len() > 66 {
                            return Err(err("too many memory management operations"));
                        }
                    }
                }
            }
        }

        let cabac_init_idc = if pps.entropy_coding_mode_flag && !slice_type.is_intra() {
            r.read_ue()?
        } else {
            0
        };
        if cabac_init_idc > 2 {
            return Err(err("cabac_init_idc out of range"));
        }
        let slice_qp_delta = r.read_se()?;
        let mut sp_for_switch_flag = false;
        let mut slice_qs_delta = 0;
        if matches!(slice_type, SliceType::Sp | SliceType::Si) {
            if slice_type == SliceType::Sp {
                sp_for_switch_flag = r.read_flag()?;
            }
            slice_qs_delta = r.read_se()?;
        }
        let mut disable_deblocking_filter_idc = 0;
        let mut slice_alpha_c0_offset_div2 = 0;
        let mut slice_beta_offset_div2 = 0;
        if pps.deblocking_filter_control_present_flag {
            disable_deblocking_filter_idc = r.read_ue()?;
            if disable_deblocking_filter_idc > 2 {
                return Err(err("disable_deblocking_filter_idc out of range"));
            }
            if disable_deblocking_filter_idc != 1 {
                slice_alpha_c0_offset_div2 = r.read_se()?;
                slice_beta_offset_div2 = r.read_se()?;
            }
        }
        let mut slice_group_change_cycle = 0;
        if pps.num_slice_groups_minus1 > 0 && (3..=5).contains(&pps.slice_group_map_type) {
            let pic_size_in_map_units =
                sps.pic_width_in_mbs() * (sps.pic_height_in_map_units_minus1 + 1);
            let rate = pps.slice_group_change_rate_minus1 + 1;
            let n = pic_size_in_map_units.div_ceil(rate) + 1;
            let bits = 32 - (n - 1).leading_zeros(); // Ceil(Log2(n))
            slice_group_change_cycle = r.read_bits(bits)?;
        }

        Ok(SliceHeader {
            nal_unit_type,
            nal_ref_idc,
            first_mb_in_slice,
            slice_type_raw,
            slice_type,
            pic_parameter_set_id,
            colour_plane_id,
            frame_num,
            field_pic_flag,
            bottom_field_flag,
            idr_pic_id,
            pic_order_cnt_lsb,
            delta_pic_order_cnt_bottom,
            delta_pic_order_cnt,
            redundant_pic_cnt,
            direct_spatial_mv_pred_flag,
            num_ref_idx_active_override_flag,
            num_ref_idx_l0_active_minus1: l0,
            num_ref_idx_l1_active_minus1: l1,
            ref_pic_list_modification_flag,
            ref_pic_list_modifications,
            pred_weight_table,
            dec_ref_pic_marking: marking,
            cabac_init_idc,
            slice_qp_delta,
            sp_for_switch_flag,
            slice_qs_delta,
            disable_deblocking_filter_idc,
            slice_alpha_c0_offset_div2,
            slice_beta_offset_div2,
            slice_group_change_cycle,
            header_bit_size: r.position(),
        })
    }
}

/// A NAL unit split into header and RBSP payload.
#[derive(Debug, Clone)]
pub struct ParsedNal<'a> {
    pub header: NalHeader,
    /// The NAL unit as found in the stream (header byte + EBSP).
    pub raw: &'a [u8],
    /// Payload after the header byte with emulation prevention removed.
    pub rbsp: Vec<u8>,
    /// EBSP indices (relative to the payload) of removed `0x03` bytes.
    pub removed_epb: Vec<usize>,
}

impl<'a> ParsedNal<'a> {
    pub fn new(raw: &'a [u8]) -> Result<Self> {
        Self::new_prefix(raw, usize::MAX)
    }

    /// Like [`Self::new`], but unescapes at most the first `max_bytes`
    /// bytes of the NAL unit into `rbsp` (`raw` stays the whole unit).
    /// Enough for a slice header, which then never touches the
    /// macroblock data; a parse that runs out of bits must retry with
    /// [`Self::new`] (see [`Self::is_prefix`]).
    pub fn new_prefix(raw: &'a [u8], max_bytes: usize) -> Result<Self> {
        let header = NalHeader::parse(raw)?;
        let end = raw.len().min(max_bytes.max(1));
        let (rbsp, removed_epb) = super::rbsp_from_ebsp_with_positions(&raw[1..end]);
        Ok(Self {
            header,
            raw,
            rbsp,
            removed_epb,
        })
    }

    /// Whether `rbsp` covers only a prefix of the NAL unit's payload.
    pub fn is_prefix(&self) -> bool {
        self.rbsp.len() + self.removed_epb.len() + 1 < self.raw.len()
    }

    /// Map a bit offset within the RBSP payload to a bit offset within the
    /// raw NAL unit (header byte and emulation-prevention bytes included).
    pub fn raw_bit_offset(&self, rbsp_bits: usize) -> usize {
        let mut raw_byte = rbsp_bits / 8;
        for &p in &self.removed_epb {
            if p <= raw_byte {
                raw_byte += 1;
            } else {
                break;
            }
        }
        8 + raw_byte * 8 + rbsp_bits % 8
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Bit writer to build syntax structures for the tests.
    pub(crate) struct BitWriter {
        pub bytes: Vec<u8>,
        bit: usize,
    }

    impl BitWriter {
        pub fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit: 0,
            }
        }
        pub fn u(&mut self, n: u32, v: u32) -> &mut Self {
            for i in (0..n).rev() {
                if self.bit.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if (v >> i) & 1 == 1 {
                    *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bit % 8);
                }
                self.bit += 1;
            }
            self
        }
        pub fn f(&mut self, b: bool) -> &mut Self {
            self.u(1, b as u32)
        }
        pub fn ue(&mut self, v: u32) -> &mut Self {
            let x = v as u64 + 1;
            let len = 64 - x.leading_zeros();
            self.u(len - 1, 0);
            for i in (0..len).rev() {
                self.u(1, ((x >> i) & 1) as u32);
            }
            self
        }
        pub fn se(&mut self, v: i32) -> &mut Self {
            let k = if v > 0 {
                2 * v as u32 - 1
            } else {
                (-2 * v) as u32
            };
            self.ue(k)
        }
        pub fn bits(&self) -> usize {
            self.bit
        }
        /// rbsp_trailing_bits()
        pub fn trailing(&mut self) -> Vec<u8> {
            self.u(1, 1);
            while !self.bit.is_multiple_of(8) {
                self.u(1, 0);
            }
            self.bytes.clone()
        }
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn x264_says_which_build_it_is() {
        let said =
            |words: &str| x264_build(&[&[6, 5, 90][..], &[7; 16], words.as_bytes()].concat());
        assert_eq!(said("x264 - core 68 r1179 96e2229 - H.264"), Some(68));
        assert_eq!(said("x264 - core 164"), Some(164));
        assert_eq!(said("x264 - core "), None);
        assert_eq!(said("x265 (build 199)"), None);
    }

    #[test]
    fn parses_x264_high_sps_and_pps() {
        // libx264 1280x720 High@3.1 parameter sets (NAL header stripped).
        let sps_rbsp = super::super::rbsp_from_ebsp(&hex(
            "64001facd9405005bb0110000003001000000303c0f1831960",
        ));
        let sps = Sps::parse(&sps_rbsp).unwrap();
        assert_eq!(sps.profile_idc, 100);
        assert_eq!(sps.level_idc, 31);
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.pic_order_cnt_type, 0);
        assert_eq!(sps.coded_width(), 1280);
        assert_eq!(sps.cropped_width(), 1280);
        assert_eq!(sps.cropped_height(), 720);
        assert!(sps.frame_mbs_only_flag);
        assert!(sps.direct_8x8_inference_flag);
        let vui = sps.vui.as_ref().expect("vui");
        assert!(vui.timing_info_present_flag);
        assert_eq!(vui.time_scale / vui.num_units_in_tick, 60); // 30 fps (2 ticks per frame)
        assert!(vui.bitstream_restriction_flag);

        let pps_rbsp = hex("ebe3cb22c0");
        let pps = Pps::parse(&pps_rbsp, &sps).unwrap();
        assert_eq!(pps.pic_parameter_set_id, 0);
        assert!(pps.entropy_coding_mode_flag);
        assert!(pps.transform_8x8_mode_flag);
        assert!(!pps.pic_scaling_matrix_present_flag);
        assert_eq!(pps.chroma_qp_index_offset, -2);
        assert_eq!(pps.second_chroma_qp_index_offset, -2);
        assert_eq!(pps.weighted_bipred_idc, 2);
        assert!(pps.weighted_pred_flag);
        assert_eq!(pps.scaling_lists, ScalingLists::default());
    }

    fn baseline_sps(poc_type: u32) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.u(8, 66).u(8, 0b1100_0000).u(8, 30).ue(0);
        w.ue(0); // log2_max_frame_num_minus4
        w.ue(poc_type);
        if poc_type == 0 {
            w.ue(2);
        }
        w.ue(2).f(false).ue(19).ue(14); // refs, gaps, 320x240
        w.f(true).f(true); // frame_mbs_only, direct_8x8
        w.f(true).ue(0).ue(4).ue(0).ue(2); // cropping: right 8, bottom 4
        w.f(false);
        w.trailing()
    }

    #[test]
    fn vui_sar_full_range_and_transfer() {
        // 720x576 baseline SPS with a VUI: aspect_ratio_idc 255 (64:45),
        // full range, BT.709 primaries, HLG transfer, BT.2020 matrix.
        let write = |idc: u8, full: bool| {
            let mut w = BitWriter::new();
            w.u(8, 66).u(8, 0).u(8, 30).ue(0);
            w.ue(0).ue(2).ue(1).f(false).ue(44).ue(35);
            w.f(true).f(true).f(false);
            w.f(true); // vui_parameters_present_flag
            w.f(true).u(8, idc as u32);
            if idc == 255 {
                w.u(16, 64).u(16, 45);
            }
            w.f(false); // overscan_info_present_flag
            w.f(true).u(3, 5).f(full).f(true).u(8, 1).u(8, 18).u(8, 9);
            w.f(false).f(false).f(false).f(false).f(false).f(false);
            w.trailing()
        };
        let sps = Sps::parse(&write(255, true)).unwrap();
        assert_eq!((sps.cropped_width(), sps.cropped_height()), (720, 576));
        assert_eq!(sps.sar(), Some((64, 45)));
        assert_eq!(sps.color_range(), Some(ColorRange::Full));
        assert_eq!(sps.transfer(), Some(TransferFunction::Hlg));
        assert_eq!(sps.color_space(), ColorSpace::Bt2020);
        let sig = sps.color_signal();
        assert_eq!(sig.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(sig.sar, Some((64, 45)));
        // Matrix 0: green, blue and red, which only planes of one size can be.
        let mut rgb = sps.clone();
        rgb.vui.as_mut().unwrap().matrix_coefficients = 0;
        assert!(!rgb.color_signal().rgb);
        rgb.chroma_format_idc = 3;
        assert!(rgb.color_signal().rgb && !sig.rgb);

        let sps = Sps::parse(&write(2, false)).unwrap();
        assert_eq!(sps.sar(), Some((12, 11)));
        assert_eq!(sps.color_range(), Some(ColorRange::Limited));

        // No VUI: nothing signalled, the SD guess applies.
        let sps = Sps::parse(&baseline_sps(0)).unwrap();
        assert_eq!(sps.color_signal(), ColorSignal::default());
        assert_eq!(sps.guess_color_space(), ColorSpace::Bt601);
    }

    #[test]
    fn what_no_chip_has_is_known_before_one_is_asked() {
        let unit = |head: u8, rbsp: &[u8]| {
            let mut unit = vec![head];
            super::super::ebsp_from_rbsp(rbsp, &mut unit);
            unit
        };
        let pps = |groups: u32| {
            let mut w = BitWriter::new();
            w.ue(0).ue(0).f(false).f(false).ue(groups);
            if groups > 0 {
                w.ue(1);
            }
            w.ue(0).ue(0).f(false).u(2, 0).se(0).se(0).se(0);
            unit(0x68, &w.f(true).f(false).f(false).trailing())
        };
        let mut sps = baseline_sps(0);
        let with = |sps: &[u8], pps: Vec<u8>| any_parameters(&[unit(0x67, sps), pps], beyond_chips);
        assert!(!with(&sps, pps(0)));
        assert!(with(&sps, pps(1)), "slice groups");
        // The Extended profile, and one of its streams that is of the Main one too.
        (sps[0], sps[1]) = (88, 0x20);
        assert!(with(&sps, pps(0)));
        sps[1] |= 0x40;
        assert!(!with(&sps, pps(0)));
        assert!(!any_parameters(&[], beyond_chips));
        // A film without loss.
        let mut sps = Sps::parse(&baseline_sps(0)).unwrap();
        assert!(!beyond_chips(&sps, &Pps::default()));
        sps.qpprime_y_zero_transform_bypass_flag = true;
        assert!(beyond_chips(&sps, &Pps::default()));
        // Pairs of macroblocks, and pictures mixed as near as each is.
        let near = Pps {
            weighted_bipred_idc: 2,
            ..Pps::default()
        };
        assert!(!weighs_fields_by_nearness(&sps, &near));
        (sps.frame_mbs_only_flag, sps.mb_adaptive_frame_field_flag) = (false, true);
        assert!(weighs_fields_by_nearness(&sps, &near));
        assert!(!weighs_fields_by_nearness(&sps, &Pps::default()));
    }

    #[test]
    fn parses_constructed_sps_with_cropping() {
        let sps = Sps::parse(&baseline_sps(2)).unwrap();
        assert_eq!(sps.profile_idc, 66);
        assert!(
            sps.constraint_set_flag(0) && sps.constraint_set_flag(1) && !sps.constraint_set_flag(2)
        );
        assert_eq!(sps.coded_width(), 320);
        assert_eq!(sps.coded_height(), 240);
        assert_eq!(sps.cropped_width(), 312);
        assert_eq!(sps.cropped_height(), 236);
        assert_eq!(sps.max_frame_num(), 16);
        assert_eq!(sps.max_reorder_frames(), 0);
        assert_eq!(sps.color_space(), ColorSpace::Bt601);
        // level 3.0: 8100 / 300 MBs = 27 -> clamped to 16
        assert_eq!(sps.dpb_frames(), 16);
    }

    #[test]
    fn a_crop_that_wraps_round_is_refused() {
        let mut w = BitWriter::new();
        w.u(8, 66).u(8, 0b1100_0000).u(8, 30).ue(0);
        w.ue(0).ue(2).ue(2).f(false).ue(19).ue(14); // 320x240
        w.f(true).f(true);
        // left + right wraps to 0 in 32 bits.
        w.f(true).ue(u32::MAX - 1).ue(2).ue(0).ue(0);
        w.f(false);
        assert!(Sps::parse(&w.trailing()).is_err());
    }

    #[test]
    fn parses_scaling_matrices_with_fallbacks() {
        let mut w = BitWriter::new();
        w.u(8, 100).u(8, 0).u(8, 40).ue(1);
        w.ue(1).ue(0).ue(0).f(false); // chroma 4:2:0, 8-bit, no bypass
        w.f(true); // seq_scaling_matrix_present_flag
                   // list 0: present, all deltas zero after first -> constant 8+delta
        w.f(true).se(8); // first = 16, then delta 0 -> next=16 repeated
        for _ in 1..16 {
            w.se(0);
        }
        w.f(false).f(false); // 1, 2 fall back to previous
        w.f(true).se(-8); // list 3: nextScale 0 at j == 0 -> default inter
        w.f(false).f(false);
        w.f(false); // 8x8 intra Y -> Default_8x8_Intra
        w.f(true).se(-8); // 8x8 inter Y -> useDefault
        w.ue(0)
            .ue(0)
            .ue(1)
            .f(false)
            .ue(3)
            .ue(3)
            .f(true)
            .f(true)
            .f(false)
            .f(false);
        let sps = Sps::parse(&w.trailing()).unwrap();
        let l = &sps.scaling_lists;
        assert_eq!(l.list_4x4[0], [16; 16]);
        assert_eq!(l.list_4x4[2], [16; 16]);
        assert_eq!(l.list_4x4[3], DEFAULT_4X4_INTER);
        assert_eq!(l.list_4x4[5], DEFAULT_4X4_INTER);
        assert_eq!(l.list_8x8[0], DEFAULT_8X8_INTRA);
        assert_eq!(l.list_8x8[1], DEFAULT_8X8_INTER);
        assert_eq!(sps.seq_parameter_set_id, 1);

        // PPS with transform_8x8 and its own matrix: rule B falls back to SPS lists.
        let mut w = BitWriter::new();
        w.ue(3)
            .ue(1)
            .f(true)
            .f(false)
            .ue(0)
            .ue(0)
            .ue(0)
            .f(false)
            .u(2, 0)
            .se(0)
            .se(0)
            .se(0)
            .f(true)
            .f(false)
            .f(false);
        w.f(true).f(true); // transform_8x8_mode_flag, pic_scaling_matrix_present_flag
        w.f(false); // 4x4 list 0 -> SPS list 0
        w.f(true).se(-12); // list 1: 8 - 12 = -4 -> 252 constant
        for _ in 1..16 {
            w.se(0);
        }
        for _ in 2..6 {
            w.f(false);
        }
        w.f(false).f(false); // 8x8 -> SPS lists
        w.se(3);
        let pps = Pps::parse(&w.trailing(), &sps).unwrap();
        assert_eq!(pps.pic_parameter_set_id, 3);
        assert_eq!(pps.scaling_lists.list_4x4[0], [16; 16]);
        assert_eq!(pps.scaling_lists.list_4x4[1], [252; 16]);
        assert_eq!(pps.scaling_lists.list_4x4[2], [252; 16]);
        assert_eq!(pps.scaling_lists.list_4x4[3], DEFAULT_4X4_INTER);
        assert_eq!(pps.scaling_lists.list_8x8[1], DEFAULT_8X8_INTER);
        assert_eq!(pps.second_chroma_qp_index_offset, 3);
        // Raster order: Default_4x4_Inter row 0 is 10 14 20 24.
        assert_eq!(pps.scaling_lists.raster_4x4(3)[..4], [10, 14, 20, 24]);
        assert_eq!(
            pps.scaling_lists.raster_8x8(0)[..8],
            [6, 10, 13, 16, 18, 23, 25, 27]
        );
        assert_eq!(
            pps.scaling_lists.raster_8x8(0)[8..16],
            [10, 11, 16, 18, 23, 25, 27, 29]
        );
        assert_eq!(Pps::peek_ids(&w.bytes).unwrap(), (3, 1));
    }

    /// A baseline SPS, a weighted-prediction PPS and a P slice header
    /// with list modification and adaptive marking, as RBSP.
    fn p_slice_fixture() -> (Sps, Pps, Vec<u8>, usize) {
        let sps = Sps::parse(&baseline_sps(0)).unwrap();
        let mut w = BitWriter::new();
        // pps 0, sps 0, CAVLC, no bottom poc, 1 group, defaults 2/0, weighted P
        w.ue(0)
            .ue(0)
            .f(false)
            .f(false)
            .ue(0)
            .ue(2)
            .ue(0)
            .f(true)
            .u(2, 0)
            .se(-3)
            .se(0)
            .se(1)
            .f(true)
            .f(false)
            .f(false);
        let pps = Pps::parse(&w.trailing(), &sps).unwrap();
        assert!(pps.weighted_pred_flag);
        assert_eq!(pps.pic_init_qp_minus26, -3);

        let mut w = BitWriter::new();
        w.ue(5).ue(5).ue(0); // first_mb 5, P slice (5 -> 0), pps 0
        w.u(4, 9); // frame_num
        w.u(6, 34); // poc lsb (log2 max = 6)
        w.f(true).ue(1); // override: l0 active minus1 = 1
        w.f(true).ue(0).ue(2).ue(2).ue(1).ue(3); // modification: idc0 diff-1 2, idc2 ltpn 1
                                                 // pred weight table: luma denom 5, chroma denom 3
        w.ue(5).ue(3);
        w.f(true).se(40).se(-2).f(false); // ref 0: luma coded
        w.f(false).f(true).se(7).se(1).se(9).se(-1); // ref 1: chroma coded
                                                     // dec_ref_pic_marking: adaptive, mmco 1 (diff 0), mmco 6 (idx 2), end
        w.f(true).ue(1).ue(0).ue(6).ue(2).ue(0);
        w.se(-4); // slice_qp_delta
        w.ue(0).se(2).se(-1); // deblocking idc 0, alpha, beta
        let header_bits = w.bits();
        w.u(7, 0x55); // some slice data
        let rbsp = w.trailing();
        (sps, pps, rbsp, header_bits)
    }

    #[test]
    fn parses_slice_header_with_marking_and_modifications() {
        let (sps, pps, rbsp, header_bits) = p_slice_fixture();
        let sh = SliceHeader::parse(&rbsp, NAL_SLICE, 2, &sps, &pps).unwrap();
        assert_eq!(sh.first_mb_in_slice, 5);
        assert_eq!(sh.slice_type, SliceType::P);
        assert_eq!(sh.slice_type_raw, 5);
        assert_eq!(sh.frame_num, 9);
        assert_eq!(sh.pic_order_cnt_lsb, 34);
        assert_eq!(sh.num_ref_idx_l0_active_minus1, 1);
        assert_eq!(
            sh.ref_pic_list_modifications[0],
            vec![
                RefPicListModification { idc: 0, value: 2 },
                RefPicListModification { idc: 2, value: 1 }
            ]
        );
        let t = sh.pred_weight_table.as_ref().unwrap();
        assert_eq!(t.luma_weight[0], vec![40, 32]);
        assert_eq!(t.luma_offset[0], vec![-2, 0]);
        assert_eq!(t.chroma_weight[0], vec![[8, 8], [7, 9]]);
        assert_eq!(t.chroma_offset[0], vec![[0, 0], [1, -1]]);
        assert!(t.luma_weight_flag[0] && t.chroma_weight_flag[0]);
        let m = &sh.dec_ref_pic_marking;
        assert!(m.adaptive_ref_pic_marking_mode_flag);
        assert_eq!(m.mmcos.len(), 2);
        assert_eq!((m.mmcos[1].op, m.mmcos[1].long_term_frame_idx), (6, 2));
        assert_eq!(sh.slice_qp_delta, -4);
        assert_eq!(
            (sh.slice_alpha_c0_offset_div2, sh.slice_beta_offset_div2),
            (2, -1)
        );
        assert_eq!(sh.header_bit_size, header_bits);
        assert_eq!(SliceHeader::peek_pps_id(&rbsp).unwrap(), (5, 0));
    }

    #[test]
    fn idr_slice_header_and_raw_offset() {
        let sps = Sps::parse(&baseline_sps(2)).unwrap();
        let mut w = BitWriter::new();
        w.ue(0)
            .ue(0)
            .f(false)
            .f(false)
            .ue(0)
            .ue(0)
            .ue(0)
            .f(false)
            .u(2, 0)
            .se(0)
            .se(0)
            .se(0)
            .f(false)
            .f(false)
            .f(false);
        let pps = Pps::parse(&w.trailing(), &sps).unwrap();
        let mut w = BitWriter::new();
        w.ue(0).ue(7).ue(0).u(4, 0).ue(3); // I slice, frame_num 0, idr_pic_id 3
        w.f(false).f(true); // no_output_of_prior_pics, long_term_reference_flag
        w.se(2);
        let bits = w.bits();
        let rbsp = w.trailing();
        let sh = SliceHeader::parse(&rbsp, NAL_SLICE_IDR, 3, &sps, &pps).unwrap();
        assert!(sh.is_idr());
        assert_eq!(sh.idr_pic_id, 3);
        assert!(sh.dec_ref_pic_marking.long_term_reference_flag);
        assert_eq!(sh.header_bit_size, bits);
        // Non-intra IDR is rejected.
        let mut w = BitWriter::new();
        w.ue(0).ue(5).ue(0).u(4, 0).ue(0);
        assert!(SliceHeader::parse(&w.trailing(), NAL_SLICE_IDR, 3, &sps, &pps).is_err());

        // RBSP bit offsets map past emulation prevention bytes.
        let raw = [0x65, 0x00, 0x00, 0x03, 0x01, 0xff];
        let nal = ParsedNal::new(&raw).unwrap();
        assert_eq!(nal.rbsp, [0x00, 0x00, 0x01, 0xff]);
        assert_eq!(nal.raw_bit_offset(0), 8);
        assert_eq!(nal.raw_bit_offset(9), 8 + 9);
        assert_eq!(nal.raw_bit_offset(17), 8 + 25); // rbsp byte 2 sits after the 0x03
        assert_eq!(nal.raw_bit_offset(24), 8 + 32);

        // A prefix parse agrees with the full one over its bytes.
        let mut raw = vec![0x65];
        raw.extend((0..9000u32).map(|i| if i % 7 < 3 { 0 } else { (i % 5) as u8 }));
        let full = ParsedNal::new(&raw).unwrap();
        let short = ParsedNal::new_prefix(&raw, 4096).unwrap();
        assert!(short.is_prefix() && !full.is_prefix());
        assert!(full.rbsp.starts_with(&short.rbsp));
        for bits in [0usize, 9, 17, 8 * 3000] {
            assert_eq!(short.raw_bit_offset(bits), full.raw_bit_offset(bits));
        }
        assert!(!ParsedNal::new_prefix(&raw, raw.len()).unwrap().is_prefix());
    }
    #[test]
    fn damaged_parameter_sets_and_slices_do_not_panic() {
        let x264_sps = super::super::rbsp_from_ebsp(&hex(
            "64001facd9405005bb0110000003001000000303c0f1831960",
        ));
        for (what, sps) in [
            ("x264 sps", x264_sps.clone()),
            ("baseline sps, poc 0", baseline_sps(0)),
            ("baseline sps, poc 2", baseline_sps(2)),
        ] {
            crate::robust::hammer(what, &sps, |b| {
                let Ok(sps) = Sps::parse(&b) else {
                    return false;
                };
                // Everything a caller derives from a parsed SPS.
                let _ = (sps.coded_width(), sps.cropped_height(), sps.dpb_frames());
                let _ = (sps.max_reorder_frames(), sps.color_signal(), sps.sar());
                true
            });
        }
        let sps = Sps::parse(&x264_sps).unwrap();
        crate::robust::hammer("x264 pps", &hex("ebe3cb22c0"), |b| {
            Pps::parse(&b, &sps).is_ok()
        });
        let (sps, pps, slice, _) = p_slice_fixture();
        crate::robust::hammer("p slice header", &slice, |b| {
            let _ = SliceHeader::peek_pps_id(&b);
            SliceHeader::parse(&b, NAL_SLICE, 2, &sps, &pps).is_ok()
        });
        // The prefix reader used for fast header peeks.
        let mut nal = vec![0x41u8];
        nal.extend_from_slice(&slice);
        crate::robust::hammer("nal prefix", &nal, |b| {
            let Ok(n) = ParsedNal::new_prefix(&b, 6) else {
                return false;
            };
            let _ = (
                n.is_prefix(),
                n.raw_bit_offset(40),
                n.raw_bit_offset(usize::MAX / 16),
            );
            true
        });
    }

    #[test]
    fn a_vui_cut_short_keeps_what_it_said() {
        let write = |restriction: &[u32]| {
            let mut w = BitWriter::new();
            w.u(8, 66).u(8, 0).u(8, 30).ue(0);
            w.ue(0).ue(0).ue(0).ue(1).f(false).ue(44).ue(35);
            w.f(true).f(true).f(false);
            w.f(true); // vui_parameters_present_flag
            w.f(true).u(8, 2).f(false); // 12:11
            w.f(true).u(3, 5).f(false).f(true).u(8, 9).u(8, 16).u(8, 9);
            w.f(false); // chroma location
            w.f(true).u(32, 1001).u(32, 48000).f(true);
            w.f(false).f(false).f(false); // no HRD, pic_struct
            w.f(true).f(true);
            for &v in restriction {
                w.ue(v);
            }
            w
        };
        let full = Sps::parse(&write(&[0, 0, 10, 10, 2, 4]).trailing()).unwrap();
        assert_eq!((full.max_reorder_frames(), full.dpb_frames()), (2, 4));
        // The buffer's depth is missing: the level's stands, not half of one.
        let cut = Sps::parse(&write(&[0, 0, 10, 10, 2]).bytes).unwrap();
        assert_eq!(cut.color_signal(), full.color_signal());
        assert_eq!(cut.color_signal().transfer, Some(TransferFunction::Pq));
        assert_eq!(cut.sar(), Some((12, 11)));
        let vui = cut.vui.as_ref().unwrap();
        assert!(vui.timing_info_present_flag && !vui.bitstream_restriction_flag);
        assert!(cut.dpb_frames() > 4);
    }

    #[test]
    fn a_recovery_point_is_found_behind_other_messages() {
        assert_eq!(recovery_frame_cnt(&[6, 1, 0b0010_1000, 0x80]), Some(4));
        assert_eq!(recovery_frame_cnt(&[0, 2, 9, 9, 6, 1, 0x80, 0x80]), Some(0));
        // Emulation prevention does not count into the sizes.
        assert_eq!(recovery_frame_cnt(&[0, 3, 0, 0, 3, 1, 6, 1, 0xc0]), Some(0));
        for other in [
            &[][..],
            &[5],
            &[5, 9, 1],
            &[0xff, 6, 1, 6],
            &[4, 1, 6, 0x80],
        ] {
            assert_eq!(recovery_frame_cnt(other), None, "{other:?}");
        }
    }
}
