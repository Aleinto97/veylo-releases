//! Hand-written libva 1.24 FFI declarations (`va/va.h`, `va/va_drm.h`,
//! `va/va_dec_hevc.h`, `va/va_dec_vp9.h`, `va/va_dec_av1.h`,
//! `va/va_drmcommon.h`).
//! Every struct is `#[repr(C)]` and its size and field offsets are checked
//! at compile time against the values `gcc` reports for the installed
//! headers on Linux (LP64, little-endian; aarch64 and x86_64 agree).
//! Bitfield unions are plain `u32`s filled LSB-first, as GCC lays them out.

#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code
)]

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::mem::{align_of, offset_of, size_of};

pub type VADisplay = *mut c_void;
pub type VAStatus = c_int;
pub type VAGenericID = c_uint;
pub type VAConfigID = VAGenericID;
pub type VAContextID = VAGenericID;
pub type VASurfaceID = VAGenericID;
pub type VABufferID = VAGenericID;
pub type VAImageID = VAGenericID;
/// `VAProfile` (C enum, int-sized).
pub type VAProfile = c_int;
/// `VAEntrypoint` (C enum, int-sized).
pub type VAEntrypoint = c_int;
/// `VABufferType` (C enum, int-sized).
pub type VABufferType = c_int;
/// `VAConfigAttribType` (C enum, int-sized).
pub type VAConfigAttribType = c_int;
pub type VAMessageCallback =
    unsafe extern "C" fn(user_context: *mut c_void, message: *const c_char);

pub const VA_STATUS_SUCCESS: VAStatus = 0;
pub const VA_STATUS_ERROR_OPERATION_FAILED: VAStatus = 0x01;
pub const VA_STATUS_ERROR_UNSUPPORTED_PROFILE: VAStatus = 0x0c;
pub const VA_STATUS_ERROR_UNIMPLEMENTED: VAStatus = 0x14;
pub const VA_STATUS_ERROR_DECODING_ERROR: VAStatus = 0x17;

pub const VA_INVALID_ID: c_uint = 0xffff_ffff;
pub const VA_INVALID_SURFACE: VASurfaceID = VA_INVALID_ID;

pub const VAProfileNone: VAProfile = -1;
pub const VAProfileMPEG2Simple: VAProfile = 0;
pub const VAProfileMPEG2Main: VAProfile = 1;
pub const VAProfileMPEG4Simple: VAProfile = 2;
pub const VAProfileMPEG4AdvancedSimple: VAProfile = 3;
pub const VAProfileMPEG4Main: VAProfile = 4;
pub const VAProfileH264Baseline: VAProfile = 5;
pub const VAProfileH264Main: VAProfile = 6;
pub const VAProfileH264High: VAProfile = 7;
pub const VAProfileVC1Simple: VAProfile = 8;
pub const VAProfileVC1Main: VAProfile = 9;
pub const VAProfileVC1Advanced: VAProfile = 10;
pub const VAProfileH263Baseline: VAProfile = 11;
pub const VAProfileJPEGBaseline: VAProfile = 12;
pub const VAProfileH264ConstrainedBaseline: VAProfile = 13;
pub const VAProfileVP8Version0_3: VAProfile = 14;
pub const VAProfileH264MultiviewHigh: VAProfile = 15;
pub const VAProfileH264StereoHigh: VAProfile = 16;
pub const VAProfileHEVCMain: VAProfile = 17;
pub const VAProfileHEVCMain10: VAProfile = 18;
pub const VAProfileVP9Profile0: VAProfile = 19;
pub const VAProfileVP9Profile1: VAProfile = 20;
pub const VAProfileVP9Profile2: VAProfile = 21;
pub const VAProfileVP9Profile3: VAProfile = 22;
pub const VAProfileHEVCMain12: VAProfile = 23;
pub const VAProfileHEVCMain422_10: VAProfile = 24;
pub const VAProfileHEVCMain422_12: VAProfile = 25;
pub const VAProfileHEVCMain444: VAProfile = 26;
pub const VAProfileHEVCMain444_10: VAProfile = 27;
pub const VAProfileHEVCMain444_12: VAProfile = 28;
pub const VAProfileHEVCSccMain: VAProfile = 29;
pub const VAProfileHEVCSccMain10: VAProfile = 30;
pub const VAProfileHEVCSccMain444: VAProfile = 31;
pub const VAProfileAV1Profile0: VAProfile = 32;
pub const VAProfileAV1Profile1: VAProfile = 33;
pub const VAProfileHEVCSccMain444_10: VAProfile = 34;
pub const VAProfileProtected: VAProfile = 35;
pub const VAProfileH264High10: VAProfile = 36;
pub const VAProfileVVCMain10: VAProfile = 37;
pub const VAProfileVVCMultilayerMain10: VAProfile = 38;
pub const VAProfileAV1Profile2: VAProfile = 39;
pub const VAProfileH264High422: VAProfile = 40;

pub fn profile_name(p: VAProfile) -> String {
    let name = match p {
        VAProfileNone => "None",
        VAProfileMPEG2Simple => "MPEG2Simple",
        VAProfileMPEG2Main => "MPEG2Main",
        VAProfileMPEG4Simple => "MPEG4Simple",
        VAProfileMPEG4AdvancedSimple => "MPEG4AdvancedSimple",
        VAProfileMPEG4Main => "MPEG4Main",
        VAProfileH264Baseline => "H264Baseline",
        VAProfileH264Main => "H264Main",
        VAProfileH264High => "H264High",
        VAProfileVC1Simple => "VC1Simple",
        VAProfileVC1Main => "VC1Main",
        VAProfileVC1Advanced => "VC1Advanced",
        VAProfileH263Baseline => "H263Baseline",
        VAProfileJPEGBaseline => "JPEGBaseline",
        VAProfileH264ConstrainedBaseline => "H264ConstrainedBaseline",
        VAProfileVP8Version0_3 => "VP8Version0_3",
        VAProfileH264MultiviewHigh => "H264MultiviewHigh",
        VAProfileH264StereoHigh => "H264StereoHigh",
        VAProfileHEVCMain => "HEVCMain",
        VAProfileHEVCMain10 => "HEVCMain10",
        VAProfileVP9Profile0 => "VP9Profile0",
        VAProfileVP9Profile1 => "VP9Profile1",
        VAProfileVP9Profile2 => "VP9Profile2",
        VAProfileVP9Profile3 => "VP9Profile3",
        VAProfileHEVCMain12 => "HEVCMain12",
        VAProfileHEVCMain422_10 => "HEVCMain422_10",
        VAProfileHEVCMain422_12 => "HEVCMain422_12",
        VAProfileHEVCMain444 => "HEVCMain444",
        VAProfileHEVCMain444_10 => "HEVCMain444_10",
        VAProfileHEVCMain444_12 => "HEVCMain444_12",
        VAProfileHEVCSccMain => "HEVCSccMain",
        VAProfileHEVCSccMain10 => "HEVCSccMain10",
        VAProfileHEVCSccMain444 => "HEVCSccMain444",
        VAProfileAV1Profile0 => "AV1Profile0",
        VAProfileAV1Profile1 => "AV1Profile1",
        VAProfileHEVCSccMain444_10 => "HEVCSccMain444_10",
        VAProfileProtected => "Protected",
        VAProfileH264High10 => "H264High10",
        VAProfileVVCMain10 => "VVCMain10",
        VAProfileVVCMultilayerMain10 => "VVCMultilayerMain10",
        VAProfileAV1Profile2 => "AV1Profile2",
        VAProfileH264High422 => "H264High422",
        other => return format!("VAProfile({other})"),
    };
    format!("VAProfile{name}")
}

pub const VAEntrypointVLD: VAEntrypoint = 1;

pub const VAPictureParameterBufferType: VABufferType = 0;
pub const VAIQMatrixBufferType: VABufferType = 1;
pub const VASliceParameterBufferType: VABufferType = 4;
pub const VASliceDataBufferType: VABufferType = 5;

pub const VAConfigAttribRTFormat: VAConfigAttribType = 0;
pub const VAConfigAttribMaxPictureWidth: VAConfigAttribType = 18;
pub const VAConfigAttribMaxPictureHeight: VAConfigAttribType = 19;
/// The value of an attribute the driver does not tell.
pub const VA_ATTRIB_NOT_SUPPORTED: u32 = 0x8000_0000;
pub const VA_RT_FORMAT_YUV420: c_uint = 0x0000_0001;
pub const VA_RT_FORMAT_YUV420_10: c_uint = 0x0000_0100;
pub const VA_PROGRESSIVE: c_int = 0x1;
pub const VA_SLICE_DATA_FLAG_ALL: u32 = 0x00;
pub const VA_FOURCC_NV12: u32 = 0x3231_564E;
pub const VA_FOURCC_P010: u32 = 0x3031_3050;
pub const VA_LSB_FIRST: u32 = 1;

pub const VA_PICTURE_H264_INVALID: u32 = 0x01;
pub const VA_PICTURE_H264_TOP_FIELD: u32 = 0x02;
pub const VA_PICTURE_H264_BOTTOM_FIELD: u32 = 0x04;
pub const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x08;
pub const VA_PICTURE_H264_LONG_TERM_REFERENCE: u32 = 0x10;
pub const VA_PICTURE_H264_NON_EXISTING: u32 = 0x20;

pub const VA_PICTURE_HEVC_INVALID: u32 = 0x01;
pub const VA_PICTURE_HEVC_FIELD_PIC: u32 = 0x02;
pub const VA_PICTURE_HEVC_BOTTOM_FIELD: u32 = 0x04;
pub const VA_PICTURE_HEVC_LONG_TERM_REFERENCE: u32 = 0x08;
pub const VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE: u32 = 0x10;
pub const VA_PICTURE_HEVC_RPS_ST_CURR_AFTER: u32 = 0x20;
pub const VA_PICTURE_HEVC_RPS_LT_CURR: u32 = 0x40;

/// `vaExportSurfaceHandle` memory type (`va_drmcommon.h`).
pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
pub const VA_EXPORT_SURFACE_WRITE_ONLY: u32 = 0x0002;
pub const VA_EXPORT_SURFACE_READ_WRITE: u32 = 0x0003;
pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;
pub const VA_EXPORT_SURFACE_COMPOSED_LAYERS: u32 = 0x0008;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VAPictureHEVC {
    pub picture_id: VASurfaceID,
    pub pic_order_cnt: i32,
    pub flags: u32,
    pub va_reserved: [u32; 4],
}

impl VAPictureHEVC {
    pub const INVALID: Self = Self {
        picture_id: VA_INVALID_SURFACE,
        pic_order_cnt: 0,
        flags: VA_PICTURE_HEVC_INVALID,
        va_reserved: [0; 4],
    };
}

/// `pic_fields.bits` of [`VAPictureParameterBufferHEVC`] (bit positions).
pub mod hevc_pic_bits {
    pub const CHROMA_FORMAT_IDC: u32 = 0; // 2 bits
    pub const SEPARATE_COLOUR_PLANE_FLAG: u32 = 2;
    pub const PCM_ENABLED_FLAG: u32 = 3;
    pub const SCALING_LIST_ENABLED_FLAG: u32 = 4;
    pub const TRANSFORM_SKIP_ENABLED_FLAG: u32 = 5;
    pub const AMP_ENABLED_FLAG: u32 = 6;
    pub const STRONG_INTRA_SMOOTHING_ENABLED_FLAG: u32 = 7;
    pub const SIGN_DATA_HIDING_ENABLED_FLAG: u32 = 8;
    pub const CONSTRAINED_INTRA_PRED_FLAG: u32 = 9;
    pub const CU_QP_DELTA_ENABLED_FLAG: u32 = 10;
    pub const WEIGHTED_PRED_FLAG: u32 = 11;
    pub const WEIGHTED_BIPRED_FLAG: u32 = 12;
    pub const TRANSQUANT_BYPASS_ENABLED_FLAG: u32 = 13;
    pub const TILES_ENABLED_FLAG: u32 = 14;
    pub const ENTROPY_CODING_SYNC_ENABLED_FLAG: u32 = 15;
    pub const PPS_LOOP_FILTER_ACROSS_SLICES_ENABLED_FLAG: u32 = 16;
    pub const LOOP_FILTER_ACROSS_TILES_ENABLED_FLAG: u32 = 17;
    pub const PCM_LOOP_FILTER_DISABLED_FLAG: u32 = 18;
    pub const NO_PIC_REORDERING_FLAG: u32 = 19;
    pub const NO_BI_PRED_FLAG: u32 = 20;
}

/// `slice_parsing_fields.bits` of [`VAPictureParameterBufferHEVC`].
pub mod hevc_slice_parsing_bits {
    pub const LISTS_MODIFICATION_PRESENT_FLAG: u32 = 0;
    pub const LONG_TERM_REF_PICS_PRESENT_FLAG: u32 = 1;
    pub const SPS_TEMPORAL_MVP_ENABLED_FLAG: u32 = 2;
    pub const CABAC_INIT_PRESENT_FLAG: u32 = 3;
    pub const OUTPUT_FLAG_PRESENT_FLAG: u32 = 4;
    pub const DEPENDENT_SLICE_SEGMENTS_ENABLED_FLAG: u32 = 5;
    pub const PPS_SLICE_CHROMA_QP_OFFSETS_PRESENT_FLAG: u32 = 6;
    pub const SAMPLE_ADAPTIVE_OFFSET_ENABLED_FLAG: u32 = 7;
    pub const DEBLOCKING_FILTER_OVERRIDE_ENABLED_FLAG: u32 = 8;
    pub const PPS_DISABLE_DEBLOCKING_FILTER_FLAG: u32 = 9;
    pub const SLICE_SEGMENT_HEADER_EXTENSION_PRESENT_FLAG: u32 = 10;
    pub const RAP_PIC_FLAG: u32 = 11;
    pub const IDR_PIC_FLAG: u32 = 12;
    pub const INTRA_PIC_FLAG: u32 = 13;
}

/// `LongSliceFlags.fields` of [`VASliceParameterBufferHEVC`].
pub mod hevc_long_slice_bits {
    pub const LAST_SLICE_OF_PIC: u32 = 0;
    pub const DEPENDENT_SLICE_SEGMENT_FLAG: u32 = 1;
    pub const SLICE_TYPE: u32 = 2; // 2 bits
    pub const COLOR_PLANE_ID: u32 = 4; // 2 bits
    pub const SLICE_SAO_LUMA_FLAG: u32 = 6;
    pub const SLICE_SAO_CHROMA_FLAG: u32 = 7;
    pub const MVD_L1_ZERO_FLAG: u32 = 8;
    pub const CABAC_INIT_FLAG: u32 = 9;
    pub const SLICE_TEMPORAL_MVP_ENABLED_FLAG: u32 = 10;
    pub const SLICE_DEBLOCKING_FILTER_DISABLED_FLAG: u32 = 11;
    pub const COLLOCATED_FROM_L0_FLAG: u32 = 12;
    pub const SLICE_LOOP_FILTER_ACROSS_SLICES_ENABLED_FLAG: u32 = 13;
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAPictureParameterBufferHEVC {
    pub CurrPic: VAPictureHEVC,
    pub ReferenceFrames: [VAPictureHEVC; 15],
    pub pic_width_in_luma_samples: u16,
    pub pic_height_in_luma_samples: u16,
    /// Union `pic_fields { bits; value }`, see [`hevc_pic_bits`].
    pub pic_fields: u32,
    pub sps_max_dec_pic_buffering_minus1: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_transform_block_size_minus2: u8,
    pub log2_diff_max_min_transform_block_size: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub init_qp_minus26: i8,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub log2_parallel_merge_level_minus2: u8,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub column_width_minus1: [u16; 19],
    pub row_height_minus1: [u16; 21],
    /// Union `slice_parsing_fields { bits; value }`, see [`hevc_slice_parsing_bits`].
    pub slice_parsing_fields: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub num_short_term_ref_pic_sets: u8,
    pub num_long_term_ref_pic_sps: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub pps_beta_offset_div2: i8,
    pub pps_tc_offset_div2: i8,
    pub num_extra_slice_header_bits: u8,
    pub st_rps_bits: u32,
    pub va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAIQMatrixBufferHEVC {
    pub ScalingList4x4: [[u8; 16]; 6],
    pub ScalingList8x8: [[u8; 64]; 6],
    pub ScalingList16x16: [[u8; 64]; 6],
    pub ScalingList32x32: [[u8; 64]; 2],
    pub ScalingListDC16x16: [u8; 6],
    pub ScalingListDC32x32: [u8; 2],
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VASliceParameterBufferHEVC {
    pub slice_data_size: u32,
    pub slice_data_offset: u32,
    pub slice_data_flag: u32,
    pub slice_data_byte_offset: u32,
    pub slice_segment_address: u32,
    /// Indices into `ReferenceFrames`, `0xff` = invalid.
    pub RefPicList: [[u8; 15]; 2],
    /// Union `LongSliceFlags { value; fields }`, see [`hevc_long_slice_bits`].
    pub LongSliceFlags: u32,
    pub collocated_ref_idx: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    pub delta_luma_weight_l0: [i8; 15],
    pub luma_offset_l0: [i8; 15],
    pub delta_chroma_weight_l0: [[i8; 2]; 15],
    pub ChromaOffsetL0: [[i8; 2]; 15],
    pub delta_luma_weight_l1: [i8; 15],
    pub luma_offset_l1: [i8; 15],
    pub delta_chroma_weight_l1: [[i8; 2]; 15],
    pub ChromaOffsetL1: [[i8; 2]; 15],
    pub five_minus_max_num_merge_cand: u8,
    pub num_entry_point_offsets: u16,
    pub entry_offset_to_subset_array: u16,
    pub slice_data_num_emu_prevn_bytes: u16,
    pub va_reserved: [u32; 2],
}

/// `pic_fields.bits` of [`VADecPictureParameterBufferVP9`] (bit positions).
pub mod vp9_pic_bits {
    pub const SUBSAMPLING_X: u32 = 0;
    pub const SUBSAMPLING_Y: u32 = 1;
    pub const FRAME_TYPE: u32 = 2;
    pub const SHOW_FRAME: u32 = 3;
    pub const ERROR_RESILIENT_MODE: u32 = 4;
    pub const INTRA_ONLY: u32 = 5;
    pub const ALLOW_HIGH_PRECISION_MV: u32 = 6;
    pub const MCOMP_FILTER_TYPE: u32 = 7; // 3 bits
    pub const FRAME_PARALLEL_DECODING_MODE: u32 = 10;
    pub const RESET_FRAME_CONTEXT: u32 = 11; // 2 bits
    pub const REFRESH_FRAME_CONTEXT: u32 = 13;
    pub const FRAME_CONTEXT_IDX: u32 = 14; // 2 bits
    pub const SEGMENTATION_ENABLED: u32 = 16;
    pub const SEGMENTATION_TEMPORAL_UPDATE: u32 = 17;
    pub const SEGMENTATION_UPDATE_MAP: u32 = 18;
    pub const LAST_REF_FRAME: u32 = 19; // 3 bits
    pub const LAST_REF_FRAME_SIGN_BIAS: u32 = 22;
    pub const GOLDEN_REF_FRAME: u32 = 23; // 3 bits
    pub const GOLDEN_REF_FRAME_SIGN_BIAS: u32 = 26;
    pub const ALT_REF_FRAME: u32 = 27; // 3 bits
    pub const ALT_REF_FRAME_SIGN_BIAS: u32 = 30;
    pub const LOSSLESS_FLAG: u32 = 31;
}

/// `segment_flags.fields` of [`VASegmentParameterVP9`] (bit positions).
pub mod vp9_segment_bits {
    pub const SEGMENT_REFERENCE_ENABLED: u16 = 0;
    pub const SEGMENT_REFERENCE: u16 = 1; // 2 bits
    pub const SEGMENT_REFERENCE_SKIPPED: u16 = 3;
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VADecPictureParameterBufferVP9 {
    pub frame_width: u16,
    pub frame_height: u16,
    pub reference_frames: [VASurfaceID; 8],
    /// Union `pic_fields { bits; value }`, see [`vp9_pic_bits`].
    pub pic_fields: u32,
    pub filter_level: u8,
    pub sharpness_level: u8,
    pub log2_tile_rows: u8,
    pub log2_tile_columns: u8,
    pub frame_header_length_in_bytes: u8,
    pub first_partition_size: u16,
    pub mb_segment_tree_probs: [u8; 7],
    pub segment_pred_probs: [u8; 3],
    pub profile: u8,
    pub bit_depth: u8,
    pub va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VASegmentParameterVP9 {
    /// Union `segment_flags { fields; value }`, see [`vp9_segment_bits`].
    pub segment_flags: u16,
    /// `[ref_frame][mode]` loop filter levels.
    pub filter_level: [[u8; 2]; 4],
    pub luma_ac_quant_scale: i16,
    pub luma_dc_quant_scale: i16,
    pub chroma_ac_quant_scale: i16,
    pub chroma_dc_quant_scale: i16,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VASliceParameterBufferVP9 {
    pub slice_data_size: u32,
    pub slice_data_offset: u32,
    pub slice_data_flag: u32,
    pub seg_param: [VASegmentParameterVP9; 8],
    pub va_reserved: [u32; 4],
}

/// `seq_info_fields.fields` of [`VADecPictureParameterBufferAV1`].
pub mod av1_seq_bits {
    pub const STILL_PICTURE: u32 = 0;
    pub const USE_128X128_SUPERBLOCK: u32 = 1;
    pub const ENABLE_FILTER_INTRA: u32 = 2;
    pub const ENABLE_INTRA_EDGE_FILTER: u32 = 3;
    pub const ENABLE_INTERINTRA_COMPOUND: u32 = 4;
    pub const ENABLE_MASKED_COMPOUND: u32 = 5;
    pub const ENABLE_DUAL_FILTER: u32 = 6;
    pub const ENABLE_ORDER_HINT: u32 = 7;
    pub const ENABLE_JNT_COMP: u32 = 8;
    pub const ENABLE_CDEF: u32 = 9;
    pub const MONO_CHROME: u32 = 10;
    pub const COLOR_RANGE: u32 = 11;
    pub const SUBSAMPLING_X: u32 = 12;
    pub const SUBSAMPLING_Y: u32 = 13;
    pub const CHROMA_SAMPLE_POSITION: u32 = 14;
    pub const FILM_GRAIN_PARAMS_PRESENT: u32 = 15;
}

/// `pic_info_fields.bits` of [`VADecPictureParameterBufferAV1`].
pub mod av1_pic_bits {
    pub const FRAME_TYPE: u32 = 0; // 2 bits
    pub const SHOW_FRAME: u32 = 2;
    pub const SHOWABLE_FRAME: u32 = 3;
    pub const ERROR_RESILIENT_MODE: u32 = 4;
    pub const DISABLE_CDF_UPDATE: u32 = 5;
    pub const ALLOW_SCREEN_CONTENT_TOOLS: u32 = 6;
    pub const FORCE_INTEGER_MV: u32 = 7;
    pub const ALLOW_INTRABC: u32 = 8;
    pub const USE_SUPERRES: u32 = 9;
    pub const ALLOW_HIGH_PRECISION_MV: u32 = 10;
    pub const IS_MOTION_MODE_SWITCHABLE: u32 = 11;
    pub const USE_REF_FRAME_MVS: u32 = 12;
    pub const DISABLE_FRAME_END_UPDATE_CDF: u32 = 13;
    pub const UNIFORM_TILE_SPACING_FLAG: u32 = 14;
    pub const ALLOW_WARPED_MOTION: u32 = 15;
    pub const LARGE_SCALE_TILE: u32 = 16;
}

/// `segment_info_fields.bits` of [`VASegmentationStructAV1`].
pub mod av1_seg_bits {
    pub const ENABLED: u32 = 0;
    pub const UPDATE_MAP: u32 = 1;
    pub const TEMPORAL_UPDATE: u32 = 2;
    pub const UPDATE_DATA: u32 = 3;
}

/// `film_grain_info_fields.bits` of [`VAFilmGrainStructAV1`].
pub mod av1_grain_bits {
    pub const APPLY_GRAIN: u32 = 0;
    pub const CHROMA_SCALING_FROM_LUMA: u32 = 1;
    pub const GRAIN_SCALING_MINUS_8: u32 = 2; // 2 bits
    pub const AR_COEFF_LAG: u32 = 4; // 2 bits
    pub const AR_COEFF_SHIFT_MINUS_6: u32 = 6; // 2 bits
    pub const GRAIN_SCALE_SHIFT: u32 = 8; // 2 bits
    pub const OVERLAP_FLAG: u32 = 10;
    pub const CLIP_TO_RESTRICTED_RANGE: u32 = 11;
}

/// `loop_filter_info_fields.bits` (u8) of [`VADecPictureParameterBufferAV1`].
pub mod av1_lf_bits {
    pub const SHARPNESS_LEVEL: u8 = 0; // 3 bits
    pub const MODE_REF_DELTA_ENABLED: u8 = 3;
    pub const MODE_REF_DELTA_UPDATE: u8 = 4;
}

/// `qmatrix_fields.bits` (u16) of [`VADecPictureParameterBufferAV1`].
pub mod av1_qm_bits {
    pub const USING_QMATRIX: u16 = 0;
    pub const QM_Y: u16 = 1; // 4 bits
    pub const QM_U: u16 = 5; // 4 bits
    pub const QM_V: u16 = 9; // 4 bits
}

/// `mode_control_fields.bits` of [`VADecPictureParameterBufferAV1`].
pub mod av1_mode_bits {
    pub const DELTA_Q_PRESENT_FLAG: u32 = 0;
    pub const LOG2_DELTA_Q_RES: u32 = 1; // 2 bits
    pub const DELTA_LF_PRESENT_FLAG: u32 = 3;
    pub const LOG2_DELTA_LF_RES: u32 = 4; // 2 bits
    pub const DELTA_LF_MULTI: u32 = 6;
    pub const TX_MODE: u32 = 7; // 2 bits
    pub const REFERENCE_SELECT: u32 = 9;
    pub const REDUCED_TX_SET_USED: u32 = 10;
    pub const SKIP_MODE_PRESENT: u32 = 11;
}

/// `loop_restoration_fields.bits` (u16) of [`VADecPictureParameterBufferAV1`].
pub mod av1_lr_bits {
    pub const YFRAME_RESTORATION_TYPE: u16 = 0; // 2 bits
    pub const CBFRAME_RESTORATION_TYPE: u16 = 2; // 2 bits
    pub const CRFRAME_RESTORATION_TYPE: u16 = 4; // 2 bits
    pub const LR_UNIT_SHIFT: u16 = 6; // 2 bits
    pub const LR_UV_SHIFT: u16 = 8;
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VASegmentationStructAV1 {
    /// Union `segment_info_fields { bits; value }`, see [`av1_seg_bits`].
    pub segment_info_fields: u32,
    pub feature_data: [[i16; 8]; 8],
    pub feature_mask: [u8; 8],
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAFilmGrainStructAV1 {
    /// Union `film_grain_info_fields { bits; value }`, see [`av1_grain_bits`].
    pub film_grain_info_fields: u32,
    pub grain_seed: u16,
    pub num_y_points: u8,
    pub point_y_value: [u8; 14],
    pub point_y_scaling: [u8; 14],
    pub num_cb_points: u8,
    pub point_cb_value: [u8; 10],
    pub point_cb_scaling: [u8; 10],
    pub num_cr_points: u8,
    pub point_cr_value: [u8; 10],
    pub point_cr_scaling: [u8; 10],
    pub ar_coeffs_y: [i8; 24],
    pub ar_coeffs_cb: [i8; 25],
    pub ar_coeffs_cr: [i8; 25],
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
    pub va_reserved: [u32; 4],
}

/// `VAAV1TransformationType`.
pub const VAAV1TransformationIdentity: c_int = 0;
pub const VAAV1TransformationTranslation: c_int = 1;
pub const VAAV1TransformationRotzoom: c_int = 2;
pub const VAAV1TransformationAffine: c_int = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAWarpedMotionParamsAV1 {
    /// `VAAV1TransformationType` (C enum, int-sized).
    pub wmtype: c_int,
    pub wmmat: [i32; 8],
    pub invalid: u8,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VADecPictureParameterBufferAV1 {
    pub profile: u8,
    pub order_hint_bits_minus_1: u8,
    pub bit_depth_idx: u8,
    pub matrix_coefficients: u8,
    /// Union `seq_info_fields { fields; value }`, see [`av1_seq_bits`].
    pub seq_info_fields: u32,
    pub current_frame: VASurfaceID,
    pub current_display_picture: VASurfaceID,
    pub anchor_frames_num: u8,
    pub anchor_frames_list: *mut VASurfaceID,
    pub frame_width_minus1: u16,
    pub frame_height_minus1: u16,
    pub output_frame_width_in_tiles_minus_1: u16,
    pub output_frame_height_in_tiles_minus_1: u16,
    pub ref_frame_map: [VASurfaceID; 8],
    pub ref_frame_idx: [u8; 7],
    pub primary_ref_frame: u8,
    pub order_hint: u8,
    pub seg_info: VASegmentationStructAV1,
    pub film_grain_info: VAFilmGrainStructAV1,
    pub tile_cols: u8,
    pub tile_rows: u8,
    pub width_in_sbs_minus_1: [u16; 63],
    pub height_in_sbs_minus_1: [u16; 63],
    pub tile_count_minus_1: u16,
    pub context_update_tile_id: u16,
    /// Union `pic_info_fields { bits; value }`, see [`av1_pic_bits`].
    pub pic_info_fields: u32,
    pub superres_scale_denominator: u8,
    pub interp_filter: u8,
    pub filter_level: [u8; 2],
    pub filter_level_u: u8,
    pub filter_level_v: u8,
    /// Union `loop_filter_info_fields { bits; value }`, see [`av1_lf_bits`].
    pub loop_filter_info_fields: u8,
    pub ref_deltas: [i8; 8],
    pub mode_deltas: [i8; 2],
    pub base_qindex: u8,
    pub y_dc_delta_q: i8,
    pub u_dc_delta_q: i8,
    pub u_ac_delta_q: i8,
    pub v_dc_delta_q: i8,
    pub v_ac_delta_q: i8,
    /// Union `qmatrix_fields { bits; value }`, see [`av1_qm_bits`].
    pub qmatrix_fields: u16,
    /// Union `mode_control_fields { bits; value }`, see [`av1_mode_bits`].
    pub mode_control_fields: u32,
    pub cdef_damping_minus_3: u8,
    pub cdef_bits: u8,
    pub cdef_y_strengths: [u8; 8],
    pub cdef_uv_strengths: [u8; 8],
    /// Union `loop_restoration_fields { bits; value }`, see [`av1_lr_bits`].
    pub loop_restoration_fields: u16,
    pub wm: [VAWarpedMotionParamsAV1; 7],
    pub va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VASliceParameterBufferAV1 {
    pub slice_data_size: u32,
    pub slice_data_offset: u32,
    pub slice_data_flag: u32,
    pub tile_row: u16,
    pub tile_column: u16,
    pub tg_start: u16,
    pub tg_end: u16,
    pub anchor_frame_idx: u8,
    pub tile_idx_in_tile_list: u16,
    pub va_reserved: [u32; 4],
}

/// One DRM object (dma-buf) of a [`VADRMPRIMESurfaceDescriptor`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VADRMPRIMEObject {
    pub fd: c_int,
    pub size: u32,
    pub drm_format_modifier: u64,
}

/// One layer (DRM format) of a [`VADRMPRIMESurfaceDescriptor`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VADRMPRIMELayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

/// `VADRMPRIMESurfaceDescriptor` filled by `vaExportSurfaceHandle` with
/// [`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VADRMPRIMESurfaceDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [VADRMPRIMEObject; 4],
    pub num_layers: u32,
    pub layers: [VADRMPRIMELayer; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VAConfigAttrib {
    pub type_: VAConfigAttribType,
    pub value: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VAImageFormat {
    pub fourcc: u32,
    pub byte_order: u32,
    pub bits_per_pixel: u32,
    pub depth: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub alpha_mask: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct VAImage {
    pub image_id: VAImageID,
    pub format: VAImageFormat,
    pub buf: VABufferID,
    pub width: u16,
    pub height: u16,
    pub data_size: u32,
    pub num_planes: u32,
    pub pitches: [u32; 3],
    pub offsets: [u32; 3],
    pub num_palette_entries: i32,
    pub entry_bytes: i32,
    pub component_order: [i8; 4],
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VAPictureH264 {
    pub picture_id: VASurfaceID,
    pub frame_idx: u32,
    pub flags: u32,
    pub TopFieldOrderCnt: i32,
    pub BottomFieldOrderCnt: i32,
    pub va_reserved: [u32; 4],
}

impl VAPictureH264 {
    pub const INVALID: Self = Self {
        picture_id: VA_INVALID_SURFACE,
        frame_idx: 0,
        flags: VA_PICTURE_H264_INVALID,
        TopFieldOrderCnt: 0,
        BottomFieldOrderCnt: 0,
        va_reserved: [0; 4],
    };
}

/// `seq_fields.bits` of [`VAPictureParameterBufferH264`] (bit positions).
pub mod seq_bits {
    pub const CHROMA_FORMAT_IDC: u32 = 0; // 2 bits
    pub const RESIDUAL_COLOUR_TRANSFORM_FLAG: u32 = 2;
    pub const GAPS_IN_FRAME_NUM_VALUE_ALLOWED_FLAG: u32 = 3;
    pub const FRAME_MBS_ONLY_FLAG: u32 = 4;
    pub const MB_ADAPTIVE_FRAME_FIELD_FLAG: u32 = 5;
    pub const DIRECT_8X8_INFERENCE_FLAG: u32 = 6;
    pub const MIN_LUMA_BI_PRED_SIZE8X8: u32 = 7;
    pub const LOG2_MAX_FRAME_NUM_MINUS4: u32 = 8; // 4 bits
    pub const PIC_ORDER_CNT_TYPE: u32 = 12; // 2 bits
    pub const LOG2_MAX_PIC_ORDER_CNT_LSB_MINUS4: u32 = 14; // 4 bits
    pub const DELTA_PIC_ORDER_ALWAYS_ZERO_FLAG: u32 = 18;
}

/// `pic_fields.bits` of [`VAPictureParameterBufferH264`] (bit positions).
pub mod pic_bits {
    pub const ENTROPY_CODING_MODE_FLAG: u32 = 0;
    pub const WEIGHTED_PRED_FLAG: u32 = 1;
    pub const WEIGHTED_BIPRED_IDC: u32 = 2; // 2 bits
    pub const TRANSFORM_8X8_MODE_FLAG: u32 = 4;
    pub const FIELD_PIC_FLAG: u32 = 5;
    pub const CONSTRAINED_INTRA_PRED_FLAG: u32 = 6;
    pub const PIC_ORDER_PRESENT_FLAG: u32 = 7;
    pub const DEBLOCKING_FILTER_CONTROL_PRESENT_FLAG: u32 = 8;
    pub const REDUNDANT_PIC_CNT_PRESENT_FLAG: u32 = 9;
    pub const REFERENCE_PIC_FLAG: u32 = 10;
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAPictureParameterBufferH264 {
    pub CurrPic: VAPictureH264,
    pub ReferenceFrames: [VAPictureH264; 16],
    pub picture_width_in_mbs_minus1: u16,
    pub picture_height_in_mbs_minus1: u16,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub num_ref_frames: u8,
    /// Union `seq_fields { bits; value }`, see [`seq_bits`].
    pub seq_fields: u32,
    pub num_slice_groups_minus1: u8,
    pub slice_group_map_type: u8,
    pub slice_group_change_rate_minus1: u16,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    /// Union `pic_fields { bits; value }`, see [`pic_bits`].
    pub pic_fields: u32,
    pub frame_num: u16,
    pub va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VAIQMatrixBufferH264 {
    pub ScalingList4x4: [[u8; 16]; 6],
    pub ScalingList8x8: [[u8; 64]; 2],
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VASliceParameterBufferH264 {
    pub slice_data_size: u32,
    pub slice_data_offset: u32,
    pub slice_data_flag: u32,
    pub slice_data_bit_offset: u16,
    pub first_mb_in_slice: u16,
    pub slice_type: u8,
    pub direct_spatial_mv_pred_flag: u8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub cabac_init_idc: u8,
    pub slice_qp_delta: i8,
    pub disable_deblocking_filter_idc: u8,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub RefPicList0: [VAPictureH264; 32],
    pub RefPicList1: [VAPictureH264; 32],
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i16; 32],
    pub chroma_weight_l0_flag: u8,
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i16; 2]; 32],
    pub luma_weight_l1_flag: u8,
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1_flag: u8,
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i16; 2]; 32],
    pub va_reserved: [u32; 4],
}

/// Zero-initialise a plain-old-data FFI struct.
pub fn zeroed<T: Copy>() -> T {
    // SAFETY: only used for the #[repr(C)] integer-only structs above, for
    // which all-zero bytes are a valid value.
    unsafe { std::mem::zeroed() }
}

/// How much earlier the fields after `anchor_frames_list` sit in
/// [`VADecPictureParameterBufferAV1`] when pointers are 4 bytes.
const AV1_PTR_SHIFT: usize = if size_of::<usize>() == 8 { 0 } else { 8 };

// ABI checks: values printed by gcc for libva 1.24 headers on aarch64,
// with the pointer-dependent ones derived for 32-bit targets.
const _: () = {
    assert!(size_of::<VAConfigAttrib>() == 8);
    assert!(size_of::<VAImageFormat>() == 48);
    assert!(size_of::<VAImage>() == 120);
    assert!(offset_of!(VAImage, buf) == 52);
    assert!(offset_of!(VAImage, width) == 56);
    assert!(offset_of!(VAImage, pitches) == 68);
    assert!(offset_of!(VAImage, offsets) == 80);
    assert!(offset_of!(VAImage, num_palette_entries) == 92);
    assert!(offset_of!(VAImage, va_reserved) == 104);
    assert!(size_of::<VAPictureH264>() == 36);
    assert!(size_of::<VAPictureParameterBufferH264>() == 672);
    assert!(offset_of!(VAPictureParameterBufferH264, picture_width_in_mbs_minus1) == 612);
    assert!(offset_of!(VAPictureParameterBufferH264, seq_fields) == 620);
    assert!(offset_of!(VAPictureParameterBufferH264, num_slice_groups_minus1) == 624);
    assert!(offset_of!(VAPictureParameterBufferH264, pic_init_qp_minus26) == 628);
    assert!(offset_of!(VAPictureParameterBufferH264, pic_fields) == 632);
    assert!(offset_of!(VAPictureParameterBufferH264, frame_num) == 636);
    assert!(offset_of!(VAPictureParameterBufferH264, va_reserved) == 640);
    assert!(size_of::<VAIQMatrixBufferH264>() == 240);
    assert!(size_of::<VASliceParameterBufferH264>() == 3128);
    assert!(offset_of!(VASliceParameterBufferH264, slice_data_bit_offset) == 12);
    assert!(offset_of!(VASliceParameterBufferH264, RefPicList0) == 28);
    assert!(offset_of!(VASliceParameterBufferH264, luma_log2_weight_denom) == 2332);
    assert!(offset_of!(VASliceParameterBufferH264, luma_weight_l0) == 2336);
    assert!(offset_of!(VASliceParameterBufferH264, chroma_weight_l0_flag) == 2464);
    assert!(offset_of!(VASliceParameterBufferH264, chroma_weight_l0) == 2466);
    assert!(offset_of!(VASliceParameterBufferH264, luma_weight_l1_flag) == 2722);
    assert!(offset_of!(VASliceParameterBufferH264, chroma_weight_l1) == 2854);
    assert!(offset_of!(VASliceParameterBufferH264, chroma_offset_l1) == 2982);
    assert!(offset_of!(VASliceParameterBufferH264, va_reserved) == 3112);
    // HEVC (va_dec_hevc.h) and DRM PRIME export (va_drmcommon.h).
    assert!(size_of::<VAPictureHEVC>() == 28);
    assert!(offset_of!(VAPictureHEVC, pic_order_cnt) == 4);
    assert!(offset_of!(VAPictureHEVC, flags) == 8);
    assert!(offset_of!(VAPictureHEVC, va_reserved) == 12);
    assert!(size_of::<VAPictureParameterBufferHEVC>() == 604);
    assert!(offset_of!(VAPictureParameterBufferHEVC, ReferenceFrames) == 28);
    assert!(offset_of!(VAPictureParameterBufferHEVC, pic_width_in_luma_samples) == 448);
    assert!(offset_of!(VAPictureParameterBufferHEVC, pic_fields) == 452);
    assert!(
        offset_of!(
            VAPictureParameterBufferHEVC,
            sps_max_dec_pic_buffering_minus1
        ) == 456
    );
    assert!(offset_of!(VAPictureParameterBufferHEVC, init_qp_minus26) == 469);
    assert!(offset_of!(VAPictureParameterBufferHEVC, num_tile_columns_minus1) == 474);
    assert!(offset_of!(VAPictureParameterBufferHEVC, column_width_minus1) == 476);
    assert!(offset_of!(VAPictureParameterBufferHEVC, row_height_minus1) == 514);
    assert!(offset_of!(VAPictureParameterBufferHEVC, slice_parsing_fields) == 556);
    assert!(
        offset_of!(
            VAPictureParameterBufferHEVC,
            log2_max_pic_order_cnt_lsb_minus4
        ) == 560
    );
    assert!(offset_of!(VAPictureParameterBufferHEVC, num_extra_slice_header_bits) == 567);
    assert!(offset_of!(VAPictureParameterBufferHEVC, st_rps_bits) == 568);
    assert!(offset_of!(VAPictureParameterBufferHEVC, va_reserved) == 572);
    assert!(size_of::<VAIQMatrixBufferHEVC>() == 1016);
    assert!(offset_of!(VAIQMatrixBufferHEVC, ScalingList8x8) == 96);
    assert!(offset_of!(VAIQMatrixBufferHEVC, ScalingList16x16) == 480);
    assert!(offset_of!(VAIQMatrixBufferHEVC, ScalingList32x32) == 864);
    assert!(offset_of!(VAIQMatrixBufferHEVC, ScalingListDC16x16) == 992);
    assert!(offset_of!(VAIQMatrixBufferHEVC, ScalingListDC32x32) == 998);
    assert!(offset_of!(VAIQMatrixBufferHEVC, va_reserved) == 1000);
    assert!(size_of::<VASliceParameterBufferHEVC>() == 264);
    assert!(offset_of!(VASliceParameterBufferHEVC, slice_data_byte_offset) == 12);
    assert!(offset_of!(VASliceParameterBufferHEVC, slice_segment_address) == 16);
    assert!(offset_of!(VASliceParameterBufferHEVC, RefPicList) == 20);
    assert!(offset_of!(VASliceParameterBufferHEVC, LongSliceFlags) == 52);
    assert!(offset_of!(VASliceParameterBufferHEVC, collocated_ref_idx) == 56);
    assert!(offset_of!(VASliceParameterBufferHEVC, slice_tc_offset_div2) == 63);
    assert!(offset_of!(VASliceParameterBufferHEVC, luma_log2_weight_denom) == 64);
    assert!(offset_of!(VASliceParameterBufferHEVC, delta_luma_weight_l0) == 66);
    assert!(offset_of!(VASliceParameterBufferHEVC, luma_offset_l0) == 81);
    assert!(offset_of!(VASliceParameterBufferHEVC, delta_chroma_weight_l0) == 96);
    assert!(offset_of!(VASliceParameterBufferHEVC, ChromaOffsetL0) == 126);
    assert!(offset_of!(VASliceParameterBufferHEVC, delta_luma_weight_l1) == 156);
    assert!(offset_of!(VASliceParameterBufferHEVC, ChromaOffsetL1) == 216);
    assert!(offset_of!(VASliceParameterBufferHEVC, five_minus_max_num_merge_cand) == 246);
    assert!(offset_of!(VASliceParameterBufferHEVC, num_entry_point_offsets) == 248);
    assert!(offset_of!(VASliceParameterBufferHEVC, entry_offset_to_subset_array) == 250);
    assert!(offset_of!(VASliceParameterBufferHEVC, slice_data_num_emu_prevn_bytes) == 252);
    assert!(offset_of!(VASliceParameterBufferHEVC, va_reserved) == 256);
    // VP9 (va_dec_vp9.h).
    assert!(size_of::<VADecPictureParameterBufferVP9>() == 92);
    assert!(offset_of!(VADecPictureParameterBufferVP9, frame_width) == 0);
    assert!(offset_of!(VADecPictureParameterBufferVP9, frame_height) == 2);
    assert!(offset_of!(VADecPictureParameterBufferVP9, reference_frames) == 4);
    assert!(offset_of!(VADecPictureParameterBufferVP9, pic_fields) == 36);
    assert!(offset_of!(VADecPictureParameterBufferVP9, filter_level) == 40);
    assert!(offset_of!(VADecPictureParameterBufferVP9, sharpness_level) == 41);
    assert!(offset_of!(VADecPictureParameterBufferVP9, log2_tile_rows) == 42);
    assert!(offset_of!(VADecPictureParameterBufferVP9, log2_tile_columns) == 43);
    assert!(offset_of!(VADecPictureParameterBufferVP9, frame_header_length_in_bytes) == 44);
    assert!(offset_of!(VADecPictureParameterBufferVP9, first_partition_size) == 46);
    assert!(offset_of!(VADecPictureParameterBufferVP9, mb_segment_tree_probs) == 48);
    assert!(offset_of!(VADecPictureParameterBufferVP9, segment_pred_probs) == 55);
    assert!(offset_of!(VADecPictureParameterBufferVP9, profile) == 58);
    assert!(offset_of!(VADecPictureParameterBufferVP9, bit_depth) == 59);
    assert!(offset_of!(VADecPictureParameterBufferVP9, va_reserved) == 60);
    assert!(size_of::<VASegmentParameterVP9>() == 36);
    assert!(offset_of!(VASegmentParameterVP9, segment_flags) == 0);
    assert!(offset_of!(VASegmentParameterVP9, filter_level) == 2);
    assert!(offset_of!(VASegmentParameterVP9, luma_ac_quant_scale) == 10);
    assert!(offset_of!(VASegmentParameterVP9, luma_dc_quant_scale) == 12);
    assert!(offset_of!(VASegmentParameterVP9, chroma_ac_quant_scale) == 14);
    assert!(offset_of!(VASegmentParameterVP9, chroma_dc_quant_scale) == 16);
    assert!(offset_of!(VASegmentParameterVP9, va_reserved) == 20);
    assert!(size_of::<VASliceParameterBufferVP9>() == 316);
    assert!(offset_of!(VASliceParameterBufferVP9, slice_data_size) == 0);
    assert!(offset_of!(VASliceParameterBufferVP9, slice_data_offset) == 4);
    assert!(offset_of!(VASliceParameterBufferVP9, slice_data_flag) == 8);
    assert!(offset_of!(VASliceParameterBufferVP9, seg_param) == 12);
    assert!(offset_of!(VASliceParameterBufferVP9, va_reserved) == 300);
    // Bitfield masks gcc reports for pic_fields / segment_flags.
    assert!(0b111 << vp9_pic_bits::MCOMP_FILTER_TYPE == 0x0000_0380);
    assert!(0b11 << vp9_pic_bits::RESET_FRAME_CONTEXT == 0x0000_1800);
    assert!(0b11 << vp9_pic_bits::FRAME_CONTEXT_IDX == 0x0000_c000);
    assert!(0b111 << vp9_pic_bits::LAST_REF_FRAME == 0x0038_0000);
    assert!(0b111 << vp9_pic_bits::GOLDEN_REF_FRAME == 0x0380_0000);
    assert!(0b111 << vp9_pic_bits::ALT_REF_FRAME == 0x3800_0000);
    assert!(1 << vp9_pic_bits::LOSSLESS_FLAG == 0x8000_0000u32);
    assert!(0b11 << vp9_segment_bits::SEGMENT_REFERENCE == 0x0006);
    assert!(1 << vp9_segment_bits::SEGMENT_REFERENCE_SKIPPED == 0x0008);
    // AV1 (va_dec_av1.h).
    // `anchor_frames_list` is the only pointer: on 32-bit targets it is 4
    // bytes at offset 20 and every later field sits 8 bytes earlier; the
    // tail (no 8-byte members left) then needs no padding.
    assert!(
        size_of::<VADecPictureParameterBufferAV1>()
            == (1156 - AV1_PTR_SHIFT).next_multiple_of(align_of::<usize>())
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, seq_info_fields) == 4);
    assert!(offset_of!(VADecPictureParameterBufferAV1, current_frame) == 8);
    assert!(offset_of!(VADecPictureParameterBufferAV1, anchor_frames_num) == 16);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, anchor_frames_list) == 24 - AV1_PTR_SHIFT / 2
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, frame_width_minus1) == 32 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, ref_frame_map) == 40 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, ref_frame_idx) == 72 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, primary_ref_frame) == 79 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, order_hint) == 80 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, seg_info) == 84 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, film_grain_info) == 240 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, tile_cols) == 416 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, width_in_sbs_minus_1) == 418 - AV1_PTR_SHIFT
    );
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, height_in_sbs_minus_1) == 544 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, tile_count_minus_1) == 670 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, context_update_tile_id) == 672 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, pic_info_fields) == 676 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, superres_scale_denominator)
            == 680 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, filter_level) == 682 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, loop_filter_info_fields) == 686 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, ref_deltas) == 687 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, mode_deltas) == 695 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, base_qindex) == 697 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, qmatrix_fields) == 704 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, mode_control_fields) == 708 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, cdef_damping_minus_3) == 712 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, cdef_y_strengths) == 714 - AV1_PTR_SHIFT);
    assert!(
        offset_of!(VADecPictureParameterBufferAV1, loop_restoration_fields) == 730 - AV1_PTR_SHIFT
    );
    assert!(offset_of!(VADecPictureParameterBufferAV1, wm) == 732 - AV1_PTR_SHIFT);
    assert!(offset_of!(VADecPictureParameterBufferAV1, va_reserved) == 1124 - AV1_PTR_SHIFT);
    assert!(size_of::<VASegmentationStructAV1>() == 156);
    assert!(offset_of!(VASegmentationStructAV1, feature_data) == 4);
    assert!(offset_of!(VASegmentationStructAV1, feature_mask) == 132);
    assert!(offset_of!(VASegmentationStructAV1, va_reserved) == 140);
    assert!(size_of::<VAFilmGrainStructAV1>() == 176);
    assert!(offset_of!(VAFilmGrainStructAV1, grain_seed) == 4);
    assert!(offset_of!(VAFilmGrainStructAV1, num_y_points) == 6);
    assert!(offset_of!(VAFilmGrainStructAV1, ar_coeffs_y) == 77);
    assert!(offset_of!(VAFilmGrainStructAV1, cb_mult) == 151);
    assert!(offset_of!(VAFilmGrainStructAV1, cb_offset) == 154);
    assert!(offset_of!(VAFilmGrainStructAV1, cr_offset) == 158);
    assert!(offset_of!(VAFilmGrainStructAV1, va_reserved) == 160);
    assert!(size_of::<VAWarpedMotionParamsAV1>() == 56);
    assert!(offset_of!(VAWarpedMotionParamsAV1, wmmat) == 4);
    assert!(offset_of!(VAWarpedMotionParamsAV1, invalid) == 36);
    assert!(offset_of!(VAWarpedMotionParamsAV1, va_reserved) == 40);
    assert!(size_of::<VASliceParameterBufferAV1>() == 40);
    assert!(offset_of!(VASliceParameterBufferAV1, tile_row) == 12);
    assert!(offset_of!(VASliceParameterBufferAV1, anchor_frame_idx) == 20);
    assert!(offset_of!(VASliceParameterBufferAV1, tile_idx_in_tile_list) == 22);
    assert!(offset_of!(VASliceParameterBufferAV1, va_reserved) == 24);
    // 84 + 4 layers of 56 = 308 bytes, padded to the u64 alignment of the
    // objects' `drm_format_modifier` (8 on 64-bit and armv7, 4 on i686).
    assert!(
        size_of::<VADRMPRIMESurfaceDescriptor>() == 308usize.next_multiple_of(align_of::<u64>())
    );
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, num_objects) == 12);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, objects) == 16);
    assert!(offset_of!(VADRMPRIMEObject, size) == 4);
    assert!(offset_of!(VADRMPRIMEObject, drm_format_modifier) == 8);
    assert!(size_of::<VADRMPRIMEObject>() == 16);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, num_layers) == 80);
    assert!(offset_of!(VADRMPRIMESurfaceDescriptor, layers) == 84);
    assert!(offset_of!(VADRMPRIMELayer, object_index) == 8);
    assert!(offset_of!(VADRMPRIMELayer, offset) == 24);
    assert!(offset_of!(VADRMPRIMELayer, pitch) == 40);
    assert!(size_of::<VADRMPRIMELayer>() == 56);
};

/// Function table resolved from `libva.so.2` / `libva-drm.so.2`.
pub struct VaApi {
    _libva: libloading::Library,
    _libva_drm: libloading::Library,
    pub vaGetDisplayDRM: unsafe extern "C" fn(fd: c_int) -> VADisplay,
    pub vaInitialize: unsafe extern "C" fn(VADisplay, *mut c_int, *mut c_int) -> VAStatus,
    pub vaTerminate: unsafe extern "C" fn(VADisplay) -> VAStatus,
    pub vaQueryVendorString: unsafe extern "C" fn(VADisplay) -> *const c_char,
    pub vaErrorStr: unsafe extern "C" fn(VAStatus) -> *const c_char,
    pub vaSetErrorCallback: unsafe extern "C" fn(
        VADisplay,
        Option<VAMessageCallback>,
        *mut c_void,
    ) -> Option<VAMessageCallback>,
    pub vaSetInfoCallback: unsafe extern "C" fn(
        VADisplay,
        Option<VAMessageCallback>,
        *mut c_void,
    ) -> Option<VAMessageCallback>,
    pub vaMaxNumProfiles: unsafe extern "C" fn(VADisplay) -> c_int,
    pub vaMaxNumEntrypoints: unsafe extern "C" fn(VADisplay) -> c_int,
    pub vaQueryConfigProfiles:
        unsafe extern "C" fn(VADisplay, *mut VAProfile, *mut c_int) -> VAStatus,
    pub vaQueryConfigEntrypoints:
        unsafe extern "C" fn(VADisplay, VAProfile, *mut VAEntrypoint, *mut c_int) -> VAStatus,
    pub vaGetConfigAttributes: unsafe extern "C" fn(
        VADisplay,
        VAProfile,
        VAEntrypoint,
        *mut VAConfigAttrib,
        c_int,
    ) -> VAStatus,
    pub vaCreateConfig: unsafe extern "C" fn(
        VADisplay,
        VAProfile,
        VAEntrypoint,
        *mut VAConfigAttrib,
        c_int,
        *mut VAConfigID,
    ) -> VAStatus,
    pub vaDestroyConfig: unsafe extern "C" fn(VADisplay, VAConfigID) -> VAStatus,
    pub vaCreateSurfaces: unsafe extern "C" fn(
        VADisplay,
        c_uint,
        c_uint,
        c_uint,
        *mut VASurfaceID,
        c_uint,
        *mut c_void,
        c_uint,
    ) -> VAStatus,
    pub vaDestroySurfaces: unsafe extern "C" fn(VADisplay, *mut VASurfaceID, c_int) -> VAStatus,
    pub vaCreateContext: unsafe extern "C" fn(
        VADisplay,
        VAConfigID,
        c_int,
        c_int,
        c_int,
        *mut VASurfaceID,
        c_int,
        *mut VAContextID,
    ) -> VAStatus,
    pub vaDestroyContext: unsafe extern "C" fn(VADisplay, VAContextID) -> VAStatus,
    pub vaCreateBuffer: unsafe extern "C" fn(
        VADisplay,
        VAContextID,
        VABufferType,
        c_uint,
        c_uint,
        *mut c_void,
        *mut VABufferID,
    ) -> VAStatus,
    pub vaDestroyBuffer: unsafe extern "C" fn(VADisplay, VABufferID) -> VAStatus,
    pub vaBeginPicture: unsafe extern "C" fn(VADisplay, VAContextID, VASurfaceID) -> VAStatus,
    pub vaRenderPicture:
        unsafe extern "C" fn(VADisplay, VAContextID, *mut VABufferID, c_int) -> VAStatus,
    pub vaEndPicture: unsafe extern "C" fn(VADisplay, VAContextID) -> VAStatus,
    pub vaSyncSurface: unsafe extern "C" fn(VADisplay, VASurfaceID) -> VAStatus,
    pub vaDeriveImage: unsafe extern "C" fn(VADisplay, VASurfaceID, *mut VAImage) -> VAStatus,
    pub vaCreateImage:
        unsafe extern "C" fn(VADisplay, *mut VAImageFormat, c_int, c_int, *mut VAImage) -> VAStatus,
    pub vaGetImage: unsafe extern "C" fn(
        VADisplay,
        VASurfaceID,
        c_int,
        c_int,
        c_uint,
        c_uint,
        VAImageID,
    ) -> VAStatus,
    pub vaDestroyImage: unsafe extern "C" fn(VADisplay, VAImageID) -> VAStatus,
    pub vaMapBuffer: unsafe extern "C" fn(VADisplay, VABufferID, *mut *mut c_void) -> VAStatus,
    pub vaUnmapBuffer: unsafe extern "C" fn(VADisplay, VABufferID) -> VAStatus,
    pub vaMaxNumImageFormats: unsafe extern "C" fn(VADisplay) -> c_int,
    pub vaQueryImageFormats:
        unsafe extern "C" fn(VADisplay, *mut VAImageFormat, *mut c_int) -> VAStatus,
    /// `vaExportSurfaceHandle(dpy, surface, mem_type, flags, descriptor)`.
    pub vaExportSurfaceHandle:
        unsafe extern "C" fn(VADisplay, VASurfaceID, u32, u32, *mut c_void) -> VAStatus,
}

impl VaApi {
    /// Load libva at runtime.
    ///
    /// # Safety
    /// Loading a shared library runs its initialisers; libva's are benign.
    pub unsafe fn load() -> Result<Self, String> {
        let libva = libloading::Library::new("libva.so.2")
            .map_err(|e| format!("cannot load libva.so.2: {e}"))?;
        let libva_drm = libloading::Library::new("libva-drm.so.2")
            .map_err(|e| format!("cannot load libva-drm.so.2: {e}"))?;
        macro_rules! sym {
            ($lib:expr, $name:literal) => {{
                *$lib
                    .get(concat!($name, "\0").as_bytes())
                    .map_err(|e| format!("libva symbol {} missing: {e}", $name))?
            }};
        }
        Ok(Self {
            vaGetDisplayDRM: sym!(libva_drm, "vaGetDisplayDRM"),
            vaInitialize: sym!(libva, "vaInitialize"),
            vaTerminate: sym!(libva, "vaTerminate"),
            vaQueryVendorString: sym!(libva, "vaQueryVendorString"),
            vaErrorStr: sym!(libva, "vaErrorStr"),
            vaSetErrorCallback: sym!(libva, "vaSetErrorCallback"),
            vaSetInfoCallback: sym!(libva, "vaSetInfoCallback"),
            vaMaxNumProfiles: sym!(libva, "vaMaxNumProfiles"),
            vaMaxNumEntrypoints: sym!(libva, "vaMaxNumEntrypoints"),
            vaQueryConfigProfiles: sym!(libva, "vaQueryConfigProfiles"),
            vaQueryConfigEntrypoints: sym!(libva, "vaQueryConfigEntrypoints"),
            vaGetConfigAttributes: sym!(libva, "vaGetConfigAttributes"),
            vaCreateConfig: sym!(libva, "vaCreateConfig"),
            vaDestroyConfig: sym!(libva, "vaDestroyConfig"),
            vaCreateSurfaces: sym!(libva, "vaCreateSurfaces"),
            vaDestroySurfaces: sym!(libva, "vaDestroySurfaces"),
            vaCreateContext: sym!(libva, "vaCreateContext"),
            vaDestroyContext: sym!(libva, "vaDestroyContext"),
            vaCreateBuffer: sym!(libva, "vaCreateBuffer"),
            vaDestroyBuffer: sym!(libva, "vaDestroyBuffer"),
            vaBeginPicture: sym!(libva, "vaBeginPicture"),
            vaRenderPicture: sym!(libva, "vaRenderPicture"),
            vaEndPicture: sym!(libva, "vaEndPicture"),
            vaSyncSurface: sym!(libva, "vaSyncSurface"),
            vaDeriveImage: sym!(libva, "vaDeriveImage"),
            vaCreateImage: sym!(libva, "vaCreateImage"),
            vaGetImage: sym!(libva, "vaGetImage"),
            vaDestroyImage: sym!(libva, "vaDestroyImage"),
            vaMapBuffer: sym!(libva, "vaMapBuffer"),
            vaUnmapBuffer: sym!(libva, "vaUnmapBuffer"),
            vaMaxNumImageFormats: sym!(libva, "vaMaxNumImageFormats"),
            vaQueryImageFormats: sym!(libva, "vaQueryImageFormats"),
            vaExportSurfaceHandle: sym!(libva, "vaExportSurfaceHandle"),
            _libva: libva,
            _libva_drm: libva_drm,
        })
    }
}
