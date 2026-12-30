//! AV1 bitstream (AV1 Bitstream & Decoding Process Specification v1.0.0
//! with errata): the ISO-BMFF / Matroska `av1C` record, OBU framing
//! (header, extension, LEB128 sizes), HDR metadata OBUs, the sequence
//! header, the uncompressed frame header and tile group headers, plus the
//! state the frame header carries between frames in the eight reference
//! slots (order hints, sizes, loop filter deltas, segmentation features,
//! global motion and film grain parameters).
//!
//! Symbol decoding (tiles) is left to the hardware: the parser stops at
//! the tile sizes a VA-API driver needs.

use super::{BitReader, ColorSignal};
use crate::{ColorRange, ColorSpace, HdrMetadata, PlayerError, Result};

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

// OBU types (6.2.2).
pub const OBU_SEQUENCE_HEADER: u8 = 1;
pub const OBU_TEMPORAL_DELIMITER: u8 = 2;
pub const OBU_FRAME_HEADER: u8 = 3;
pub const OBU_TILE_GROUP: u8 = 4;
pub const OBU_METADATA: u8 = 5;
pub const OBU_FRAME: u8 = 6;
pub const OBU_REDUNDANT_FRAME_HEADER: u8 = 7;
pub const OBU_TILE_LIST: u8 = 8;
pub const OBU_PADDING: u8 = 15;

// Metadata types (6.7.1).
pub const METADATA_TYPE_HDR_CLL: u64 = 1;
pub const METADATA_TYPE_HDR_MDCV: u64 = 2;
pub const METADATA_TYPE_ITUT_T35: u64 = 4;
pub const METADATA_TYPE_TIMECODE: u64 = 5;

// Frame types (6.8.2).
pub const KEY_FRAME: u8 = 0;
pub const INTER_FRAME: u8 = 1;
pub const INTRA_ONLY_FRAME: u8 = 2;
pub const SWITCH_FRAME: u8 = 3;

/// Reference frame slots.
pub const NUM_REF_FRAMES: usize = 8;
/// References an inter frame names (`LAST_FRAME` ..= `ALTREF_FRAME`).
pub const REFS_PER_FRAME: usize = 7;
pub const PRIMARY_REF_NONE: u8 = 7;
pub const MAX_SEGMENTS: usize = 8;
pub const SEG_LVL_MAX: usize = 8;
pub const SEG_LVL_REF_FRAME: usize = 5;
pub const MAX_TILE_COLS: u32 = 64;
pub const MAX_TILE_ROWS: u32 = 64;
const MAX_TILE_WIDTH: u32 = 4096;
const MAX_TILE_AREA: u32 = 4096 * 2304;
const SUPERRES_NUM: u32 = 8;
const SUPERRES_DENOM_MIN: u32 = 9;
const SUPERRES_DENOM_BITS: u32 = 3;
const SELECT_SCREEN_CONTENT_TOOLS: u8 = 2;
const SELECT_INTEGER_MV: u8 = 2;

// Reference frame names (6.10.24): INTRA_FRAME = 0, LAST_FRAME = 1 ...
pub const INTRA_FRAME: usize = 0;
pub const LAST_FRAME: usize = 1;
pub const LAST2_FRAME: usize = 2;
pub const LAST3_FRAME: usize = 3;
pub const GOLDEN_FRAME: usize = 4;
pub const BWDREF_FRAME: usize = 5;
pub const ALTREF2_FRAME: usize = 6;
pub const ALTREF_FRAME: usize = 7;

// Global motion (7.11.3.1).
pub const GM_IDENTITY: u8 = 0;
pub const GM_TRANSLATION: u8 = 1;
pub const GM_ROTZOOM: u8 = 2;
pub const GM_AFFINE: u8 = 3;
const WARPEDMODEL_PREC_BITS: u32 = 16;
const GM_ABS_TRANS_BITS: u32 = 12;
const GM_ABS_TRANS_ONLY_BITS: u32 = 9;
const GM_ABS_ALPHA_BITS: u32 = 12;
const GM_ALPHA_PREC_BITS: u32 = 15;
const GM_TRANS_PREC_BITS: u32 = 6;
const GM_TRANS_ONLY_PREC_BITS: u32 = 3;

// Loop restoration types after `Remap_Lr_Type`.
pub const RESTORE_NONE: u8 = 0;
pub const RESTORE_WIENER: u8 = 1;
pub const RESTORE_SGRPROJ: u8 = 2;
pub const RESTORE_SWITCHABLE: u8 = 3;

// TxMode.
pub const ONLY_4X4: u8 = 0;
pub const TX_MODE_LARGEST: u8 = 1;
pub const TX_MODE_SELECT: u8 = 2;

/// `interpolation_filter` value meaning per-block switchable filters.
pub const INTERP_SWITCHABLE: u8 = 4;

const SEGMENTATION_FEATURE_BITS: [u32; SEG_LVL_MAX] = [8, 6, 6, 6, 6, 3, 0, 0];
const SEGMENTATION_FEATURE_SIGNED: [bool; SEG_LVL_MAX] =
    [true, true, true, true, true, false, false, false];
const SEGMENTATION_FEATURE_MAX: [i32; SEG_LVL_MAX] = [255, 63, 63, 63, 63, 7, 0, 0];

/// `loop_filter_ref_deltas` after `setup_past_independence()`.
pub const DEFAULT_LOOP_FILTER_REF_DELTAS: [i8; 8] = [1, 0, 0, 0, -1, 0, -1, -1];

/// Identity warp: `(i % 3 == 2) ? 1 << WARPEDMODEL_PREC_BITS : 0`.
pub const IDENTITY_GM: [i32; 6] = [0, 0, 1 << 16, 0, 0, 1 << 16];

// ---------------------------------------------------------------------
// Bit reading helpers beyond `BitReader`.

/// `uvlc()` (4.10.3).
fn read_uvlc(r: &mut BitReader) -> Result<u32> {
    let mut leading = 0u32;
    while !r.read_bit()? {
        leading += 1;
        if leading > 32 {
            return Err(err("AV1 uvlc() longer than 32 bits"));
        }
    }
    if leading >= 32 {
        return Ok(u32::MAX);
    }
    let value = r.read_bits(leading)?;
    Ok(value.wrapping_add((1u32 << leading) - 1))
}

/// `su(n)` (4.10.6): `n`-bit two's complement.
fn read_su(r: &mut BitReader, n: u32) -> Result<i32> {
    let value = r.read_bits(n)? as i64;
    let sign_mask = 1i64 << (n - 1);
    Ok(if value & sign_mask != 0 {
        (value - 2 * sign_mask) as i32
    } else {
        value as i32
    })
}

/// `ns(n)` (4.10.7): non-symmetric unsigned value in `0..n`.
fn read_ns(r: &mut BitReader, n: u32) -> Result<u32> {
    if n <= 1 {
        return Ok(0);
    }
    let w = 32 - n.leading_zeros(); // FloorLog2(n) + 1
    let m = (1u32 << w) - n;
    let v = r.read_bits(w - 1)?;
    if v < m {
        return Ok(v);
    }
    let extra = r.read_bits(1)?;
    Ok((v << 1) - m + extra)
}

/// `le(n)` (4.10.4): `n`-byte little-endian value.
fn read_le(data: &[u8], n: usize) -> Result<u64> {
    let bytes = data
        .get(..n)
        .ok_or_else(|| err("AV1 le() past end of data"))?;
    Ok(bytes
        .iter()
        .rev()
        .fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

/// `leb128()` (4.10.5): the value and the bytes it took.
pub fn read_leb128(data: &[u8]) -> Result<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let b = *data
            .get(i)
            .ok_or_else(|| err("AV1 leb128 value truncated"))?;
        value |= u64::from(b & 0x7f) << (i * 7);
        if b & 0x80 == 0 {
            if value > u64::from(u32::MAX) {
                return Err(err("AV1 leb128 value exceeds 32 bits"));
            }
            return Ok((value, i + 1));
        }
    }
    Err(err("AV1 leb128 value longer than 8 bytes"))
}

/// Encode `value` as `leb128()`.
pub fn write_leb128(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let b = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn byte_alignment(r: &mut BitReader) -> Result<()> {
    let rem = r.position() % 8;
    if rem != 0 {
        r.skip_bits(8 - rem)?;
    }
    Ok(())
}

fn tile_log2(blk_size: u32, target: u32) -> u32 {
    let mut k = 0;
    while (blk_size << k) < target {
        k += 1;
    }
    k
}

// ---------------------------------------------------------------------
// OBU framing.

/// One OBU (`open_bitstream_unit()`, 5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu<'a> {
    pub obu_type: u8,
    pub has_extension: bool,
    pub temporal_id: u8,
    pub spatial_id: u8,
    /// The payload (`obu_size` bytes, or the rest of the data when the OBU
    /// has no size field).
    pub payload: &'a [u8],
    /// Byte offset of `payload` in the data the OBU was split from.
    pub payload_offset: usize,
}

/// Parse the OBU at the start of `data`; returns it and its total size.
pub fn parse_obu(data: &[u8]) -> Result<(Obu<'_>, usize)> {
    let &h = data.first().ok_or_else(|| err("empty AV1 OBU"))?;
    if h & 0x80 != 0 {
        return Err(err("AV1 obu_forbidden_bit is set"));
    }
    let obu_type = (h >> 3) & 0x0f;
    let has_extension = h & 0x04 != 0;
    let has_size = h & 0x02 != 0;
    let mut pos = 1;
    let (mut temporal_id, mut spatial_id) = (0, 0);
    if has_extension {
        let &e = data
            .get(1)
            .ok_or_else(|| err("AV1 OBU extension header truncated"))?;
        temporal_id = e >> 5;
        spatial_id = (e >> 3) & 3;
        pos = 2;
    }
    let size = if has_size {
        let (v, n) = read_leb128(&data[pos..])?;
        pos += n;
        v as usize
    } else {
        data.len() - pos
    };
    if size > data.len() - pos {
        return Err(err(format!(
            "AV1 OBU size {size} exceeds the remaining {} bytes",
            data.len() - pos
        )));
    }
    Ok((
        Obu {
            obu_type,
            has_extension,
            temporal_id,
            spatial_id,
            payload: &data[pos..pos + size],
            payload_offset: pos,
        },
        pos + size,
    ))
}

/// Split a temporal unit / sample (low-overhead bitstream format, 5.2)
/// into its OBUs.
pub fn split_obus(data: &[u8]) -> Result<Vec<Obu<'_>>> {
    let mut obus = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let (mut obu, len) = parse_obu(&data[pos..])?;
        obu.payload_offset += pos;
        obus.push(obu);
        pos += len;
    }
    Ok(obus)
}

/// Serialise one OBU with a size field.
pub fn write_obu(obu_type: u8, extension: Option<(u8, u8)>, payload: &[u8], out: &mut Vec<u8>) {
    out.push((obu_type << 3) | 0x02 | if extension.is_some() { 0x04 } else { 0 });
    if let Some((tid, sid)) = extension {
        out.push((tid << 5) | ((sid & 3) << 3));
    }
    write_leb128(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

// ---------------------------------------------------------------------
// av1C.

/// ISO-BMFF / Matroska `AV1CodecConfigurationRecord` (the `av1C` box
/// payload / Matroska `CodecPrivate`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Av1Config {
    pub version: u8,
    pub seq_profile: u8,
    pub seq_level_idx_0: u8,
    pub seq_tier_0: bool,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub chroma_subsampling_x: bool,
    pub chroma_subsampling_y: bool,
    pub chroma_sample_position: u8,
    pub initial_presentation_delay_minus_one: Option<u8>,
    /// `configOBUs`: sequence header and metadata OBUs, with headers.
    pub config_obus: Vec<u8>,
}

impl Av1Config {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 4 {
            return Err(err("av1C record too short"));
        }
        if data[0] & 0x80 == 0 {
            return Err(err("av1C marker bit is not set"));
        }
        let version = data[0] & 0x7f;
        if version != 1 {
            return Err(err(format!("unsupported av1C version {version}")));
        }
        Ok(Self {
            version,
            seq_profile: data[1] >> 5,
            seq_level_idx_0: data[1] & 0x1f,
            seq_tier_0: data[2] & 0x80 != 0,
            high_bitdepth: data[2] & 0x40 != 0,
            twelve_bit: data[2] & 0x20 != 0,
            monochrome: data[2] & 0x10 != 0,
            chroma_subsampling_x: data[2] & 0x08 != 0,
            chroma_subsampling_y: data[2] & 0x04 != 0,
            chroma_sample_position: data[2] & 0x03,
            initial_presentation_delay_minus_one: (data[3] & 0x10 != 0).then_some(data[3] & 0x0f),
            config_obus: data[4..].to_vec(),
        })
    }

    /// Bit depth the record announces.
    pub fn bit_depth(&self) -> u8 {
        match (self.high_bitdepth, self.twelve_bit) {
            (false, _) => 8,
            (true, false) => 10,
            (true, true) => 12,
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let b = |v: bool, s: u8| u8::from(v) << s;
        let mut out = vec![
            0x80 | 1,
            (self.seq_profile << 5) | (self.seq_level_idx_0 & 0x1f),
            b(self.seq_tier_0, 7)
                | b(self.high_bitdepth, 6)
                | b(self.twelve_bit, 5)
                | b(self.monochrome, 4)
                | b(self.chroma_subsampling_x, 3)
                | b(self.chroma_subsampling_y, 2)
                | (self.chroma_sample_position & 3),
            match self.initial_presentation_delay_minus_one {
                Some(d) => 0x10 | (d & 0x0f),
                None => 0,
            },
        ];
        out.extend_from_slice(&self.config_obus);
        out
    }
}

// ---------------------------------------------------------------------
// Metadata OBUs.

/// Dynamic HDR metadata (HDR10+ / Dolby Vision T.35 marker) of an
/// `OBU_METADATA` payload carrying `METADATA_TYPE_ITUT_T35` (4).
/// `None` for other metadata types, unrecognized T.35 providers, or truncated data.
pub fn parse_metadata_dynamic_hdr(payload: &[u8]) -> Option<super::DynamicHdrMetadata> {
    let (metadata_type, n) = read_leb128(payload).ok()?;
    if metadata_type != METADATA_TYPE_ITUT_T35 {
        return None;
    }
    super::parse_t35_payload(&payload[n..])
}

/// HDR metadata of an `OBU_METADATA` payload (5.8): `metadata_hdr_cll`
/// and `metadata_hdr_mdcv` (luminance as 24.8 / 18.14 fixed point
/// cd/m²). `None` for other metadata types.
pub fn parse_metadata_hdr(payload: &[u8]) -> Result<Option<HdrMetadata>> {
    let (metadata_type, n) = read_leb128(payload)?;
    let mut r = BitReader::new(&payload[n..]);
    match metadata_type {
        // (0 is "unknown" in CTA-861.3.)
        METADATA_TYPE_HDR_CLL => Ok(Some(HdrMetadata {
            max_cll: Some(r.read_bits(16)?).filter(|&v| v > 0),
            max_fall: Some(r.read_bits(16)?).filter(|&v| v > 0),
            ..Default::default()
        })),
        METADATA_TYPE_HDR_MDCV => {
            // Primaries (red, green, blue) and white point, 0.16 fixed point.
            let mut xy = [0f32; 8];
            for v in &mut xy {
                *v = r.read_bits(16)? as f32 / 65536.0;
            }
            let max = r.read_bits(32)?;
            let min = r.read_bits(32)?;
            let (mastering_primaries, mastering_white_point) = super::mastering_chromaticity(
                [[xy[0], xy[1]], [xy[2], xy[3]], [xy[4], xy[5]]],
                [xy[6], xy[7]],
            );
            Ok(Some(HdrMetadata {
                mastering_max_luminance: Some(max as f32 / 256.0),
                mastering_min_luminance: Some(min as f32 / 16384.0),
                mastering_primaries,
                mastering_white_point,
                ..Default::default()
            }))
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------
// Sequence header.

/// `color_config()` (5.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1ColorConfig {
    pub bit_depth: u8,
    pub mono_chrome: bool,
    pub color_description_present_flag: bool,
    pub color_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    /// Full range (`color_range` = 1).
    pub color_range: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub chroma_sample_position: u8,
    pub separate_uv_delta_q: bool,
}

impl Default for Av1ColorConfig {
    fn default() -> Self {
        Self {
            bit_depth: 8,
            mono_chrome: false,
            color_description_present_flag: false,
            color_primaries: 2,
            transfer_characteristics: 2,
            matrix_coefficients: 2,
            color_range: false,
            subsampling_x: true,
            subsampling_y: true,
            chroma_sample_position: 0,
            separate_uv_delta_q: false,
        }
    }
}

impl Av1ColorConfig {
    fn parse(r: &mut BitReader, seq_profile: u8) -> Result<Self> {
        let mut c = Self::default();
        let high_bitdepth = r.read_flag()?;
        c.bit_depth = if seq_profile == 2 && high_bitdepth {
            if r.read_flag()? {
                12
            } else {
                10
            }
        } else if high_bitdepth {
            10
        } else {
            8
        };
        c.mono_chrome = seq_profile != 1 && r.read_flag()?;
        c.color_description_present_flag = r.read_flag()?;
        if c.color_description_present_flag {
            c.color_primaries = r.read_bits(8)? as u8;
            c.transfer_characteristics = r.read_bits(8)? as u8;
            c.matrix_coefficients = r.read_bits(8)? as u8;
        }
        if c.mono_chrome {
            c.color_range = r.read_flag()?;
            c.subsampling_x = true;
            c.subsampling_y = true;
            c.separate_uv_delta_q = false;
            return Ok(c);
        }
        if c.color_primaries == 1 && c.transfer_characteristics == 13 && c.matrix_coefficients == 0
        {
            // sRGB 4:4:4.
            c.color_range = true;
            c.subsampling_x = false;
            c.subsampling_y = false;
        } else {
            c.color_range = r.read_flag()?;
            match seq_profile {
                0 => {
                    c.subsampling_x = true;
                    c.subsampling_y = true;
                }
                1 => {
                    c.subsampling_x = false;
                    c.subsampling_y = false;
                }
                _ => {
                    if c.bit_depth == 12 {
                        c.subsampling_x = r.read_flag()?;
                        c.subsampling_y = c.subsampling_x && r.read_flag()?;
                    } else {
                        c.subsampling_x = true;
                        c.subsampling_y = false;
                    }
                }
            }
            if c.subsampling_x && c.subsampling_y {
                c.chroma_sample_position = r.read_bits(2)? as u8;
            }
        }
        c.separate_uv_delta_q = r.read_flag()?;
        Ok(c)
    }

    pub fn num_planes(&self) -> usize {
        if self.mono_chrome {
            1
        } else {
            3
        }
    }

    pub fn is_420(&self) -> bool {
        self.subsampling_x && self.subsampling_y && !self.mono_chrome
    }

    /// Matrix, transfer and range the sequence signals.
    pub fn color_signal(&self) -> ColorSignal {
        let described = self.color_description_present_flag;
        ColorSignal {
            color_space: described
                .then(|| super::color_space_from_matrix(self.matrix_coefficients))
                .flatten(),
            transfer: described
                .then(|| super::transfer_from_characteristics(self.transfer_characteristics))
                .flatten(),
            color_range: Some(if self.color_range {
                ColorRange::Full
            } else {
                ColorRange::Limited
            }),
            chroma_location: Some(crate::ChromaLocation::from_av1(self.chroma_sample_position)),
            // (Only 4:4:4 may say so.)
            rgb: described && self.matrix_coefficients == 0 && self.num_planes() == 3,
            ..Default::default()
        }
    }

    /// SD/HD matrix convention for streams that do not state one.
    pub fn guess_color_space(height: u32) -> ColorSpace {
        if height <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        }
    }
}

/// One operating point of the sequence header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1OperatingPoint {
    pub idc: u16,
    pub seq_level_idx: u8,
    pub seq_tier: bool,
    pub decoder_model_present: bool,
    pub initial_display_delay_present: bool,
}

/// `sequence_header_obu()` (5.5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Av1SequenceHeader {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub timing_info_present_flag: bool,
    pub equal_picture_interval: bool,
    pub num_units_in_display_tick: u32,
    pub time_scale: u32,
    pub decoder_model_info_present_flag: bool,
    pub buffer_delay_length_minus_1: u8,
    pub buffer_removal_time_length_minus_1: u8,
    pub frame_presentation_time_length_minus_1: u8,
    pub operating_points: Vec<Av1OperatingPoint>,
    pub frame_width_bits_minus_1: u8,
    pub frame_height_bits_minus_1: u8,
    pub max_frame_width_minus_1: u32,
    pub max_frame_height_minus_1: u32,
    pub frame_id_numbers_present_flag: bool,
    pub delta_frame_id_length_minus_2: u8,
    pub additional_frame_id_length_minus_1: u8,
    pub use_128x128_superblock: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_interintra_compound: bool,
    pub enable_masked_compound: bool,
    pub enable_warped_motion: bool,
    pub enable_dual_filter: bool,
    pub enable_order_hint: bool,
    pub enable_jnt_comp: bool,
    pub enable_ref_frame_mvs: bool,
    pub seq_force_screen_content_tools: u8,
    pub seq_force_integer_mv: u8,
    /// `OrderHintBits` (0 without order hints).
    pub order_hint_bits: u32,
    pub enable_superres: bool,
    pub enable_cdef: bool,
    pub enable_restoration: bool,
    pub color: Av1ColorConfig,
    pub film_grain_params_present: bool,
}

impl Av1SequenceHeader {
    pub fn parse(payload: &[u8]) -> Result<Self> {
        let mut r = BitReader::new(payload);
        let mut s = Self {
            seq_profile: r.read_bits(3)? as u8,
            ..Default::default()
        };
        if s.seq_profile > 2 {
            return Err(err(format!(
                "AV1 seq_profile {} is reserved",
                s.seq_profile
            )));
        }
        s.still_picture = r.read_flag()?;
        s.reduced_still_picture_header = r.read_flag()?;
        if s.reduced_still_picture_header {
            s.operating_points.push(Av1OperatingPoint {
                seq_level_idx: r.read_bits(5)? as u8,
                ..Default::default()
            });
        } else {
            s.timing_info_present_flag = r.read_flag()?;
            if s.timing_info_present_flag {
                s.num_units_in_display_tick = r.read_bits(32)?;
                s.time_scale = r.read_bits(32)?;
                s.equal_picture_interval = r.read_flag()?;
                if s.equal_picture_interval {
                    read_uvlc(&mut r)?; // num_ticks_per_picture_minus_1
                }
                s.decoder_model_info_present_flag = r.read_flag()?;
                if s.decoder_model_info_present_flag {
                    s.buffer_delay_length_minus_1 = r.read_bits(5)? as u8;
                    r.read_bits(32)?; // num_units_in_decoding_tick
                    s.buffer_removal_time_length_minus_1 = r.read_bits(5)? as u8;
                    s.frame_presentation_time_length_minus_1 = r.read_bits(5)? as u8;
                }
            }
            let initial_display_delay_present_flag = r.read_flag()?;
            let count = r.read_bits(5)? as usize + 1;
            for _ in 0..count {
                let mut op = Av1OperatingPoint {
                    idc: r.read_bits(12)? as u16,
                    seq_level_idx: r.read_bits(5)? as u8,
                    ..Default::default()
                };
                if op.seq_level_idx > 7 {
                    op.seq_tier = r.read_flag()?;
                }
                if s.decoder_model_info_present_flag {
                    op.decoder_model_present = r.read_flag()?;
                    if op.decoder_model_present {
                        let n = u32::from(s.buffer_delay_length_minus_1) + 1;
                        r.read_bits(n)?; // decoder_buffer_delay
                        r.read_bits(n)?; // encoder_buffer_delay
                        r.read_flag()?; // low_delay_mode_flag
                    }
                }
                if initial_display_delay_present_flag {
                    op.initial_display_delay_present = r.read_flag()?;
                    if op.initial_display_delay_present {
                        r.read_bits(4)?; // initial_display_delay_minus_1
                    }
                }
                s.operating_points.push(op);
            }
        }
        s.frame_width_bits_minus_1 = r.read_bits(4)? as u8;
        s.frame_height_bits_minus_1 = r.read_bits(4)? as u8;
        s.max_frame_width_minus_1 = r.read_bits(u32::from(s.frame_width_bits_minus_1) + 1)?;
        s.max_frame_height_minus_1 = r.read_bits(u32::from(s.frame_height_bits_minus_1) + 1)?;
        if !s.reduced_still_picture_header {
            s.frame_id_numbers_present_flag = r.read_flag()?;
        }
        if s.frame_id_numbers_present_flag {
            s.delta_frame_id_length_minus_2 = r.read_bits(4)? as u8;
            s.additional_frame_id_length_minus_1 = r.read_bits(3)? as u8;
        }
        s.use_128x128_superblock = r.read_flag()?;
        s.enable_filter_intra = r.read_flag()?;
        s.enable_intra_edge_filter = r.read_flag()?;
        if s.reduced_still_picture_header {
            s.seq_force_screen_content_tools = SELECT_SCREEN_CONTENT_TOOLS;
            s.seq_force_integer_mv = SELECT_INTEGER_MV;
        } else {
            s.enable_interintra_compound = r.read_flag()?;
            s.enable_masked_compound = r.read_flag()?;
            s.enable_warped_motion = r.read_flag()?;
            s.enable_dual_filter = r.read_flag()?;
            s.enable_order_hint = r.read_flag()?;
            if s.enable_order_hint {
                s.enable_jnt_comp = r.read_flag()?;
                s.enable_ref_frame_mvs = r.read_flag()?;
            }
            s.seq_force_screen_content_tools = if r.read_flag()? {
                SELECT_SCREEN_CONTENT_TOOLS
            } else {
                r.read_bits(1)? as u8
            };
            s.seq_force_integer_mv = if s.seq_force_screen_content_tools > 0 {
                if r.read_flag()? {
                    SELECT_INTEGER_MV
                } else {
                    r.read_bits(1)? as u8
                }
            } else {
                SELECT_INTEGER_MV
            };
            if s.enable_order_hint {
                s.order_hint_bits = r.read_bits(3)? + 1;
            }
        }
        s.enable_superres = r.read_flag()?;
        s.enable_cdef = r.read_flag()?;
        s.enable_restoration = r.read_flag()?;
        s.color = Av1ColorConfig::parse(&mut r, s.seq_profile)?;
        s.film_grain_params_present = r.read_flag()?;
        Ok(s)
    }

    pub fn max_width(&self) -> u32 {
        self.max_frame_width_minus_1 + 1
    }

    pub fn max_height(&self) -> u32 {
        self.max_frame_height_minus_1 + 1
    }

    /// `idLen` of frame ids.
    fn id_len(&self) -> u32 {
        u32::from(self.additional_frame_id_length_minus_1)
            + u32::from(self.delta_frame_id_length_minus_2)
            + 3
    }

    /// Whether an OBU of these layer ids belongs to operating point 0
    /// (the one a player decodes).
    pub fn in_operating_point(&self, temporal_id: u8, spatial_id: u8) -> bool {
        let idc = self.operating_points.first().map_or(0, |op| op.idc);
        idc == 0 || ((idc >> temporal_id) & 1 == 1 && (idc >> (u32::from(spatial_id) + 8)) & 1 == 1)
    }

    /// How many spatial layers that operating point has: each is a picture
    /// of its own in a temporal unit, and only the highest is to be shown.
    pub fn spatial_layers(&self) -> u32 {
        let idc = self.operating_points.first().map_or(0, |op| op.idc);
        (idc >> 8).count_ones().max(1)
    }
}

// ---------------------------------------------------------------------
// Frame header pieces.

/// `tile_info()` (5.9.15) results.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Av1TileInfo {
    pub uniform_tile_spacing_flag: bool,
    pub tile_cols: u32,
    pub tile_rows: u32,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    /// `MiColStarts[0..=TileCols]`.
    pub mi_col_starts: Vec<u32>,
    /// `MiRowStarts[0..=TileRows]`.
    pub mi_row_starts: Vec<u32>,
    pub context_update_tile_id: u32,
    pub tile_size_bytes: usize,
    /// Tile widths in superblocks minus 1, per column.
    pub width_in_sbs_minus_1: Vec<u16>,
    /// Tile heights in superblocks minus 1, per row.
    pub height_in_sbs_minus_1: Vec<u16>,
}

impl Av1TileInfo {
    pub fn num_tiles(&self) -> u32 {
        self.tile_cols * self.tile_rows
    }
}

/// `quantization_params()` (5.9.12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1Quantization {
    pub base_q_idx: u8,
    pub delta_q_y_dc: i8,
    pub diff_uv_delta: bool,
    pub delta_q_u_dc: i8,
    pub delta_q_u_ac: i8,
    pub delta_q_v_dc: i8,
    pub delta_q_v_ac: i8,
    pub using_qmatrix: bool,
    pub qm_y: u8,
    pub qm_u: u8,
    pub qm_v: u8,
}

/// `segmentation_params()` (5.9.14), with features loaded from the
/// primary reference frame when not updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal_update: bool,
    pub update_data: bool,
    pub feature_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    pub feature_data: [[i16; SEG_LVL_MAX]; MAX_SEGMENTS],
}

impl Av1Segmentation {
    /// `FeatureEnabled[segment]` as a bit mask (feature `j` at bit `j`).
    pub fn feature_mask(&self, segment: usize) -> u8 {
        self.feature_enabled[segment]
            .iter()
            .enumerate()
            .fold(0, |m, (j, &on)| m | (u8::from(on) << j))
    }
}

/// `loop_filter_params()` (5.9.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1LoopFilter {
    /// `loop_filter_level[0..4]` (Y vertical, Y horizontal, U, V).
    pub level: [u8; 4],
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub delta_update: bool,
    pub ref_deltas: [i8; 8],
    pub mode_deltas: [i8; 2],
}

impl Default for Av1LoopFilter {
    fn default() -> Self {
        Self {
            level: [0; 4],
            sharpness: 0,
            delta_enabled: false,
            delta_update: false,
            ref_deltas: DEFAULT_LOOP_FILTER_REF_DELTAS,
            mode_deltas: [0; 2],
        }
    }
}

/// `cdef_params()` (5.9.19). Secondary strengths are the coded 2-bit
/// values (3 means 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1Cdef {
    pub damping_minus_3: u8,
    pub bits: u8,
    pub y_pri_strength: [u8; 8],
    pub y_sec_strength: [u8; 8],
    pub uv_pri_strength: [u8; 8],
    pub uv_sec_strength: [u8; 8],
}

/// `lr_params()` (5.9.20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1LoopRestoration {
    /// `FrameRestorationType` per plane (after `Remap_Lr_Type`).
    pub frame_restoration_type: [u8; 3],
    pub uses_lr: bool,
    /// `lr_unit_shift` (with the 128x128 increment applied).
    pub unit_shift: u8,
    pub uv_shift: u8,
}

/// `film_grain_params()` (5.9.30).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Av1FilmGrain {
    pub apply_grain: bool,
    pub grain_seed: u16,
    pub update_grain: bool,
    pub num_y_points: u8,
    pub point_y_value: [u8; 14],
    pub point_y_scaling: [u8; 14],
    pub chroma_scaling_from_luma: bool,
    pub num_cb_points: u8,
    pub point_cb_value: [u8; 10],
    pub point_cb_scaling: [u8; 10],
    pub num_cr_points: u8,
    pub point_cr_value: [u8; 10],
    pub point_cr_scaling: [u8; 10],
    pub grain_scaling_minus_8: u8,
    pub ar_coeff_lag: u8,
    pub ar_coeffs_y_plus_128: [u8; 24],
    pub ar_coeffs_cb_plus_128: [u8; 25],
    pub ar_coeffs_cr_plus_128: [u8; 25],
    pub ar_coeff_shift_minus_6: u8,
    pub grain_scale_shift: u8,
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
    pub overlap_flag: bool,
    pub clip_to_restricted_range: bool,
}

/// What a reference slot remembers about the frame stored in it (the
/// reference frame update process, 7.20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1RefState {
    pub valid: bool,
    pub frame_id: u32,
    pub frame_type: u8,
    pub showable_frame: bool,
    pub upscaled_width: u32,
    pub frame_width: u32,
    pub frame_height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub mi_cols: u32,
    pub mi_rows: u32,
    pub order_hint: u32,
    /// `SavedOrderHints[i][LAST_FRAME..=ALTREF_FRAME]` (index 0 unused).
    pub saved_order_hints: [u32; 8],
    pub gm_params: [[i32; 6]; 8],
    pub loop_filter_ref_deltas: [i8; 8],
    pub loop_filter_mode_deltas: [i8; 2],
    pub feature_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    pub feature_data: [[i16; SEG_LVL_MAX]; MAX_SEGMENTS],
    pub film_grain: Av1FilmGrain,
    pub bit_depth: u8,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
}

impl Default for Av1RefState {
    fn default() -> Self {
        Self {
            valid: false,
            frame_id: 0,
            frame_type: KEY_FRAME,
            showable_frame: false,
            upscaled_width: 0,
            frame_width: 0,
            frame_height: 0,
            render_width: 0,
            render_height: 0,
            mi_cols: 0,
            mi_rows: 0,
            order_hint: 0,
            saved_order_hints: [0; 8],
            gm_params: [IDENTITY_GM; 8],
            loop_filter_ref_deltas: DEFAULT_LOOP_FILTER_REF_DELTAS,
            loop_filter_mode_deltas: [0; 2],
            feature_enabled: Default::default(),
            feature_data: Default::default(),
            film_grain: Av1FilmGrain::default(),
            bit_depth: 8,
            subsampling_x: true,
            subsampling_y: true,
        }
    }
}

/// `uncompressed_header()` (5.9.2) of one frame, with the derived values a
/// hardware decoder needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Av1FrameHeader {
    pub temporal_id: u8,
    pub spatial_id: u8,
    pub show_existing_frame: bool,
    pub frame_to_show_map_idx: u8,
    pub frame_type: u8,
    pub show_frame: bool,
    pub showable_frame: bool,
    pub error_resilient_mode: bool,
    pub disable_cdf_update: bool,
    pub allow_screen_content_tools: bool,
    pub force_integer_mv: bool,
    pub current_frame_id: u32,
    pub frame_size_override_flag: bool,
    pub order_hint: u32,
    pub primary_ref_frame: u8,
    pub refresh_frame_flags: u8,
    pub frame_width: u32,
    pub frame_height: u32,
    pub upscaled_width: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub use_superres: bool,
    /// `SuperresDenom` (8 without superres).
    pub superres_denom: u32,
    pub mi_cols: u32,
    pub mi_rows: u32,
    pub allow_intrabc: bool,
    pub frame_refs_short_signaling: bool,
    /// Slot of each reference `LAST_FRAME + i`.
    pub ref_frame_idx: [u8; REFS_PER_FRAME],
    pub allow_high_precision_mv: bool,
    pub interpolation_filter: u8,
    pub is_motion_mode_switchable: bool,
    pub use_ref_frame_mvs: bool,
    /// `OrderHints[LAST_FRAME..=ALTREF_FRAME]` (index 0 unused).
    pub order_hints: [u32; 8],
    pub disable_frame_end_update_cdf: bool,
    pub tile_info: Av1TileInfo,
    pub quant: Av1Quantization,
    pub segmentation: Av1Segmentation,
    pub delta_q_present: bool,
    pub delta_q_res: u8,
    pub delta_lf_present: bool,
    pub delta_lf_res: u8,
    pub delta_lf_multi: bool,
    pub coded_lossless: bool,
    pub all_lossless: bool,
    pub loop_filter: Av1LoopFilter,
    pub cdef: Av1Cdef,
    pub lr: Av1LoopRestoration,
    pub tx_mode: u8,
    pub reference_select: bool,
    pub skip_mode_present: bool,
    pub allow_warped_motion: bool,
    pub reduced_tx_set: bool,
    /// `GmType[LAST_FRAME..=ALTREF_FRAME]` (index 0 unused).
    pub gm_type: [u8; 8],
    pub gm_params: [[i32; 6]; 8],
    /// Global motion whose shear parameters are invalid (7.11.3.6).
    pub gm_invalid: [bool; 8],
    pub film_grain: Av1FilmGrain,
    /// Bytes of the frame header OBU payload up to and including the
    /// trailing `byte_alignment()` (where an `OBU_FRAME`'s tile group
    /// starts).
    pub header_bytes: usize,
}

impl Av1FrameHeader {
    pub fn is_intra(&self) -> bool {
        matches!(self.frame_type, KEY_FRAME | INTRA_ONLY_FRAME)
    }

    pub fn is_keyframe(&self) -> bool {
        self.frame_type == KEY_FRAME
    }
}

/// One tile of a tile group: where its data lies in the tile group OBU
/// payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1Tile {
    pub tile_row: u32,
    pub tile_col: u32,
    pub offset: usize,
    pub size: usize,
}

/// `tile_group_obu()` (5.11.1) header and tile layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1TileGroup {
    pub tg_start: u32,
    pub tg_end: u32,
    pub tiles: Vec<Av1Tile>,
}

impl Av1TileGroup {
    /// Whether this group ends the frame (its last tile is the frame's).
    pub fn is_last(&self, hdr: &Av1FrameHeader) -> bool {
        self.tg_end + 1 == hdr.tile_info.num_tiles()
    }

    /// Parse a tile group (`data`: the tile group OBU payload, or an
    /// `OBU_FRAME` payload after the frame header).
    pub fn parse(data: &[u8], hdr: &Av1FrameHeader) -> Result<Self> {
        let ti = &hdr.tile_info;
        let num_tiles = ti.num_tiles();
        if num_tiles == 0 {
            // (The header of a picture shown again has none.)
            return Err(err("AV1 tile group for a frame without tiles"));
        }
        let mut r = BitReader::new(data);
        let mut flag = false;
        if num_tiles > 1 {
            flag = r.read_flag()?;
        }
        let (tg_start, tg_end) = if num_tiles == 1 || !flag {
            (0, num_tiles - 1)
        } else {
            let bits = ti.tile_cols_log2 + ti.tile_rows_log2;
            (r.read_bits(bits)?, r.read_bits(bits)?)
        };
        if tg_start > tg_end || tg_end >= num_tiles {
            return Err(err(format!(
                "AV1 tile group {tg_start}..={tg_end} outside {num_tiles} tiles"
            )));
        }
        byte_alignment(&mut r)?;
        let mut pos = r.position() / 8;
        let mut tiles = Vec::with_capacity((tg_end - tg_start + 1) as usize);
        for tile_num in tg_start..=tg_end {
            let size = if tile_num == tg_end {
                data.len()
                    .checked_sub(pos)
                    .ok_or_else(|| err("AV1 tile group truncated"))?
            } else {
                let n = ti.tile_size_bytes;
                let v = read_le(&data[pos.min(data.len())..], n)? as usize + 1;
                pos += n;
                if v > data.len() - pos {
                    return Err(err(format!("AV1 tile {tile_num} size {v} past the data")));
                }
                v
            };
            tiles.push(Av1Tile {
                tile_row: tile_num / ti.tile_cols,
                tile_col: tile_num % ti.tile_cols,
                offset: pos,
                size,
            });
            pos += size;
        }
        if tiles.last().is_some_and(|t| t.size == 0) {
            return Err(err("AV1 tile group without tile data"));
        }
        Ok(Self {
            tg_start,
            tg_end,
            tiles,
        })
    }
}

// ---------------------------------------------------------------------
// Disposable temporal units (seek pre-roll).

/// `refresh_frame_flags` of a frame header OBU payload, read from the
/// header's first fields only (no reference state is needed or changed).
///
/// `None` for anything that may touch decoder state beyond the reference
/// slots, or that needs reference state to interpret: a
/// `show_existing_frame` header (showing a key frame reloads every slot)
/// and an error-resilient frame (its `ref_order_hint[]` can invalidate
/// slots). Also `None` when the header is truncated.
pub fn frame_header_refresh_flags(
    seq: &Av1SequenceHeader,
    payload: &[u8],
    temporal_id: u8,
    spatial_id: u8,
) -> Option<u8> {
    if seq.reduced_still_picture_header {
        // A shown key frame.
        return Some(0xff);
    }
    let mut r = BitReader::new(payload);
    if r.read_flag().ok()? {
        return None; // show_existing_frame
    }
    let frame_type = r.read_bits(2).ok()? as u8;
    let frame_is_intra = matches!(frame_type, KEY_FRAME | INTRA_ONLY_FRAME);
    let show_frame = r.read_flag().ok()?;
    if show_frame && seq.decoder_model_info_present_flag && !seq.equal_picture_interval {
        r.read_bits(u32::from(seq.frame_presentation_time_length_minus_1) + 1)
            .ok()?;
    }
    if !show_frame {
        r.read_flag().ok()?; // showable_frame
    }
    if frame_type == SWITCH_FRAME || (frame_type == KEY_FRAME && show_frame) {
        // Error resilient, and refreshes every slot.
        return None;
    }
    if r.read_flag().ok()? {
        return None; // error_resilient_mode
    }
    r.read_flag().ok()?; // disable_cdf_update
    let allow_screen_content_tools =
        if seq.seq_force_screen_content_tools == SELECT_SCREEN_CONTENT_TOOLS {
            r.read_flag().ok()?
        } else {
            seq.seq_force_screen_content_tools == 1
        };
    if allow_screen_content_tools && seq.seq_force_integer_mv == SELECT_INTEGER_MV {
        r.read_flag().ok()?; // force_integer_mv
    }
    if seq.frame_id_numbers_present_flag {
        r.read_bits(seq.id_len()).ok()?; // current_frame_id
    }
    r.read_flag().ok()?; // frame_size_override_flag
    r.read_bits(seq.order_hint_bits).ok()?; // order_hint
    if !frame_is_intra {
        r.read_bits(3).ok()?; // primary_ref_frame
    }
    if seq.decoder_model_info_present_flag && r.read_flag().ok()? {
        for op in &seq.operating_points {
            if op.decoder_model_present {
                let in_t = (op.idc >> temporal_id) & 1 == 1;
                let in_s = (op.idc >> (u32::from(spatial_id) + 8)) & 1 == 1;
                if op.idc == 0 || (in_t && in_s) {
                    r.read_bits(u32::from(seq.buffer_removal_time_length_minus_1) + 1)
                        .ok()?;
                }
            }
        }
    }
    Some(r.read_bits(8).ok()? as u8)
}

/// True when decoding the temporal unit `data` cannot change what any
/// later frame decodes to, so a seek pre-roll may drop it undecoded: it
/// holds at least one frame, every frame header refreshes no reference
/// slot (see [`frame_header_refresh_flags`]), and besides frame headers,
/// frames and tile groups it carries only temporal delimiters, redundant
/// frame headers, padding, and metadata of its own picture (HDR10+, Dolby
/// Vision, a time code). A sequence header, a tile list or metadata that
/// holds on (light levels, scalability) keeps it.
pub fn temporal_unit_is_disposable(seq: &Av1SequenceHeader, data: &[u8]) -> bool {
    let Ok(obus) = split_obus(data) else {
        return false;
    };
    let mut frames = 0usize;
    for obu in &obus {
        match obu.obu_type {
            OBU_FRAME_HEADER | OBU_FRAME => {
                let flags =
                    frame_header_refresh_flags(seq, obu.payload, obu.temporal_id, obu.spatial_id);
                if flags != Some(0) {
                    return false;
                }
                frames += 1;
            }
            OBU_TEMPORAL_DELIMITER | OBU_TILE_GROUP | OBU_REDUNDANT_FRAME_HEADER | OBU_PADDING => {}
            OBU_METADATA
                if read_leb128(obu.payload).is_ok_and(|(kind, _)| {
                    matches!(kind, METADATA_TYPE_ITUT_T35 | METADATA_TYPE_TIMECODE)
                }) => {}
            _ => return false,
        }
    }
    frames > 0
}

// ---------------------------------------------------------------------
// The parser.

/// Frame header parser with the reference state it reads (`RefValid`,
/// `RefOrderHint`, saved loop filter / segmentation / global motion /
/// film grain parameters, reference sizes).
#[derive(Debug, Clone, Default)]
pub struct Av1Parser {
    pub seq: Option<Av1SequenceHeader>,
    pub refs: [Av1RefState; NUM_REF_FRAMES],
}

/// State `setup_past_independence()` / `load_previous()` provide.
struct PrevState {
    gm_params: [[i32; 6]; 8],
    ref_deltas: [i8; 8],
    mode_deltas: [i8; 2],
    feature_enabled: [[bool; SEG_LVL_MAX]; MAX_SEGMENTS],
    feature_data: [[i16; SEG_LVL_MAX]; MAX_SEGMENTS],
}

impl Av1Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget every reference (a seek or a decoder reset); the sequence
    /// header stays.
    pub fn reset(&mut self) {
        self.refs = Default::default();
    }

    /// Parse and adopt a sequence header. Returns `true` when it differs
    /// from the active one.
    pub fn set_sequence_header(&mut self, payload: &[u8]) -> Result<bool> {
        let seq = Av1SequenceHeader::parse(payload)?;
        let changed = self.seq.as_ref() != Some(&seq);
        self.seq = Some(seq);
        Ok(changed)
    }

    fn relative_dist(seq: &Av1SequenceHeader, a: u32, b: u32) -> i32 {
        if !seq.enable_order_hint {
            return 0;
        }
        let bits = seq.order_hint_bits;
        let diff = a as i32 - b as i32;
        let m = 1i32 << (bits - 1);
        (diff & (m - 1)) - (diff & m)
    }

    /// Parse a frame header OBU payload. `temporal_id` / `spatial_id` come
    /// from the OBU extension. Reference state is read, not updated:
    /// call [`Self::finish_frame`] once the frame is decoded.
    pub fn parse_frame_header(
        &mut self,
        payload: &[u8],
        temporal_id: u8,
        spatial_id: u8,
    ) -> Result<Av1FrameHeader> {
        let seq = self
            .seq
            .clone()
            .ok_or_else(|| err("AV1 frame header before a sequence header"))?;
        let mut r = BitReader::new(payload);
        let mut h = Av1FrameHeader {
            temporal_id,
            spatial_id,
            superres_denom: SUPERRES_NUM,
            ..Default::default()
        };
        let all_frames = 0xffu8;
        let id_len = seq.id_len();
        let frame_is_intra;
        if seq.reduced_still_picture_header {
            h.frame_type = KEY_FRAME;
            h.show_frame = true;
            // A shown key frame: no state from earlier frames is used.
            h.error_resilient_mode = true;
            frame_is_intra = true;
        } else {
            h.show_existing_frame = r.read_flag()?;
            if h.show_existing_frame {
                h.frame_to_show_map_idx = r.read_bits(3)? as u8;
                if seq.decoder_model_info_present_flag && !seq.equal_picture_interval {
                    r.read_bits(u32::from(seq.frame_presentation_time_length_minus_1) + 1)?;
                }
                if seq.frame_id_numbers_present_flag {
                    r.read_bits(id_len)?; // display_frame_id
                }
                let slot = &self.refs[h.frame_to_show_map_idx as usize];
                if !slot.valid {
                    return Err(err(format!(
                        "AV1 show_existing_frame of empty slot {}",
                        h.frame_to_show_map_idx
                    )));
                }
                h.frame_type = slot.frame_type;
                h.show_frame = true;
                h.refresh_frame_flags = if h.frame_type == KEY_FRAME {
                    all_frames
                } else {
                    0
                };
                if seq.film_grain_params_present {
                    h.film_grain = slot.film_grain;
                }
                h.upscaled_width = slot.upscaled_width;
                h.frame_width = slot.frame_width;
                h.frame_height = slot.frame_height;
                h.render_width = slot.render_width;
                h.render_height = slot.render_height;
                h.order_hint = slot.order_hint;
                byte_alignment(&mut r)?;
                h.header_bytes = r.position() / 8;
                return Ok(h);
            }
            h.frame_type = r.read_bits(2)? as u8;
            frame_is_intra = matches!(h.frame_type, KEY_FRAME | INTRA_ONLY_FRAME);
            h.show_frame = r.read_flag()?;
            if h.show_frame && seq.decoder_model_info_present_flag && !seq.equal_picture_interval {
                r.read_bits(u32::from(seq.frame_presentation_time_length_minus_1) + 1)?;
            }
            h.showable_frame = if h.show_frame {
                h.frame_type != KEY_FRAME
            } else {
                r.read_flag()?
            };
            h.error_resilient_mode =
                if h.frame_type == SWITCH_FRAME || (h.frame_type == KEY_FRAME && h.show_frame) {
                    true
                } else {
                    r.read_flag()?
                };
        }
        if h.frame_type == KEY_FRAME && h.show_frame {
            for slot in &mut self.refs {
                slot.valid = false;
                slot.order_hint = 0;
            }
        }
        h.disable_cdf_update = r.read_flag()?;
        h.allow_screen_content_tools =
            if seq.seq_force_screen_content_tools == SELECT_SCREEN_CONTENT_TOOLS {
                r.read_flag()?
            } else {
                seq.seq_force_screen_content_tools == 1
            };
        if h.allow_screen_content_tools {
            h.force_integer_mv = if seq.seq_force_integer_mv == SELECT_INTEGER_MV {
                r.read_flag()?
            } else {
                seq.seq_force_integer_mv == 1
            };
        }
        if frame_is_intra {
            h.force_integer_mv = true;
        }
        if seq.frame_id_numbers_present_flag {
            h.current_frame_id = r.read_bits(id_len)?;
        }
        h.frame_size_override_flag = if h.frame_type == SWITCH_FRAME {
            true
        } else if seq.reduced_still_picture_header {
            false
        } else {
            r.read_flag()?
        };
        h.order_hint = r.read_bits(seq.order_hint_bits)?;
        h.primary_ref_frame = if frame_is_intra || h.error_resilient_mode {
            PRIMARY_REF_NONE
        } else {
            r.read_bits(3)? as u8
        };
        if seq.decoder_model_info_present_flag {
            let buffer_removal_time_present = r.read_flag()?;
            if buffer_removal_time_present {
                for op in &seq.operating_points {
                    if op.decoder_model_present {
                        let in_t = (op.idc >> temporal_id) & 1 == 1;
                        let in_s = (op.idc >> (u32::from(spatial_id) + 8)) & 1 == 1;
                        if op.idc == 0 || (in_t && in_s) {
                            r.read_bits(u32::from(seq.buffer_removal_time_length_minus_1) + 1)?;
                        }
                    }
                }
            }
        }
        h.refresh_frame_flags =
            if h.frame_type == SWITCH_FRAME || (h.frame_type == KEY_FRAME && h.show_frame) {
                all_frames
            } else {
                r.read_bits(8)? as u8
            };
        if h.frame_type == INTRA_ONLY_FRAME && h.refresh_frame_flags == all_frames {
            return Err(err("AV1 intra-only frame refreshes every slot"));
        }
        if (!frame_is_intra || h.refresh_frame_flags != all_frames)
            && h.error_resilient_mode
            && seq.enable_order_hint
        {
            for slot in &mut self.refs {
                let ref_order_hint = r.read_bits(seq.order_hint_bits)?;
                if ref_order_hint != slot.order_hint || !slot.valid {
                    // The frame was lost: a gray stand-in is implied.
                    slot.order_hint = ref_order_hint;
                    slot.valid = false;
                }
            }
        }
        if frame_is_intra {
            self.frame_size(&mut r, &seq, &mut h)?;
            self.render_size(&mut r, &mut h)?;
            if h.allow_screen_content_tools && h.upscaled_width == h.frame_width {
                h.allow_intrabc = r.read_flag()?;
            }
        } else {
            if seq.enable_order_hint {
                h.frame_refs_short_signaling = r.read_flag()?;
            }
            if h.frame_refs_short_signaling {
                let last = r.read_bits(3)? as u8;
                let gold = r.read_bits(3)? as u8;
                h.ref_frame_idx = self.set_frame_refs(&seq, &h, last, gold)?;
            }
            for i in 0..REFS_PER_FRAME {
                if !h.frame_refs_short_signaling {
                    h.ref_frame_idx[i] = r.read_bits(3)? as u8;
                }
                if seq.frame_id_numbers_present_flag {
                    r.read_bits(u32::from(seq.delta_frame_id_length_minus_2) + 2)?;
                }
            }
            for (i, &idx) in h.ref_frame_idx.iter().enumerate() {
                if !self.refs[idx as usize].valid {
                    return Err(err(format!(
                        "AV1 reference {} uses empty slot {idx}",
                        LAST_FRAME + i
                    )));
                }
            }
            if h.frame_size_override_flag && !h.error_resilient_mode {
                self.frame_size_with_refs(&mut r, &seq, &mut h)?;
            } else {
                self.frame_size(&mut r, &seq, &mut h)?;
                self.render_size(&mut r, &mut h)?;
            }
            h.allow_high_precision_mv = !h.force_integer_mv && r.read_flag()?;
            h.interpolation_filter = if r.read_flag()? {
                INTERP_SWITCHABLE
            } else {
                r.read_bits(2)? as u8
            };
            h.is_motion_mode_switchable = r.read_flag()?;
            h.use_ref_frame_mvs = if h.error_resilient_mode || !seq.enable_ref_frame_mvs {
                false
            } else {
                r.read_flag()?
            };
            for i in 0..REFS_PER_FRAME {
                h.order_hints[LAST_FRAME + i] = self.refs[h.ref_frame_idx[i] as usize].order_hint;
            }
        }
        h.disable_frame_end_update_cdf = if seq.reduced_still_picture_header || h.disable_cdf_update
        {
            true
        } else {
            r.read_flag()?
        };
        let prev = if h.primary_ref_frame == PRIMARY_REF_NONE {
            PrevState {
                gm_params: [IDENTITY_GM; 8],
                ref_deltas: DEFAULT_LOOP_FILTER_REF_DELTAS,
                mode_deltas: [0; 2],
                feature_enabled: Default::default(),
                feature_data: Default::default(),
            }
        } else {
            let slot = &self.refs[h.ref_frame_idx[h.primary_ref_frame as usize] as usize];
            PrevState {
                gm_params: slot.gm_params,
                ref_deltas: slot.loop_filter_ref_deltas,
                mode_deltas: slot.loop_filter_mode_deltas,
                feature_enabled: slot.feature_enabled,
                feature_data: slot.feature_data,
            }
        };
        h.tile_info = Self::tile_info(&mut r, &seq, &h)?;
        h.quant = Self::quantization_params(&mut r, &seq)?;
        h.segmentation = Self::segmentation_params(&mut r, &h, &prev)?;
        if h.quant.base_q_idx > 0 {
            h.delta_q_present = r.read_flag()?;
        }
        if h.delta_q_present {
            h.delta_q_res = r.read_bits(2)? as u8;
            if !h.allow_intrabc {
                h.delta_lf_present = r.read_flag()?;
            }
            if h.delta_lf_present {
                h.delta_lf_res = r.read_bits(2)? as u8;
                h.delta_lf_multi = r.read_flag()?;
            }
        }
        h.coded_lossless = (0..MAX_SEGMENTS).all(|s| {
            let q = &h.quant;
            Self::qindex(&h, s) == 0
                && q.delta_q_y_dc == 0
                && q.delta_q_u_ac == 0
                && q.delta_q_u_dc == 0
                && q.delta_q_v_ac == 0
                && q.delta_q_v_dc == 0
        });
        h.all_lossless = h.coded_lossless && h.frame_width == h.upscaled_width;
        h.loop_filter = Self::loop_filter_params(&mut r, &seq, &h, &prev)?;
        h.cdef = Self::cdef_params(&mut r, &seq, &h)?;
        h.lr = Self::lr_params(&mut r, &seq, &h)?;
        h.tx_mode = if h.coded_lossless {
            ONLY_4X4
        } else if r.read_flag()? {
            TX_MODE_SELECT
        } else {
            TX_MODE_LARGEST
        };
        h.reference_select = !frame_is_intra && r.read_flag()?;
        if self.skip_mode_allowed(&seq, &h) {
            h.skip_mode_present = r.read_flag()?;
        }
        h.allow_warped_motion =
            if frame_is_intra || h.error_resilient_mode || !seq.enable_warped_motion {
                false
            } else {
                r.read_flag()?
            };
        h.reduced_tx_set = r.read_flag()?;
        Self::global_motion_params(&mut r, &mut h, frame_is_intra, &prev)?;
        h.film_grain = self.film_grain_params(&mut r, &seq, &h)?;
        byte_alignment(&mut r)?;
        h.header_bytes = r.position() / 8;
        Ok(h)
    }

    /// The reference frame update process (7.20) after `hdr` was decoded:
    /// slots in `refresh_frame_flags` take its state. A shown existing key
    /// frame is loaded and copied to every slot (7.21).
    pub fn finish_frame(&mut self, h: &Av1FrameHeader) {
        let Some(seq) = self.seq.as_ref() else {
            return;
        };
        if h.show_existing_frame {
            if h.frame_type == KEY_FRAME {
                let slot = self.refs[h.frame_to_show_map_idx as usize];
                self.refs = [slot; NUM_REF_FRAMES];
            }
            return;
        }
        let mut saved_order_hints = [0u32; 8];
        saved_order_hints[LAST_FRAME..=ALTREF_FRAME]
            .copy_from_slice(&h.order_hints[LAST_FRAME..=ALTREF_FRAME]);
        let state = Av1RefState {
            valid: true,
            frame_id: h.current_frame_id,
            frame_type: h.frame_type,
            showable_frame: h.showable_frame,
            upscaled_width: h.upscaled_width,
            frame_width: h.frame_width,
            frame_height: h.frame_height,
            render_width: h.render_width,
            render_height: h.render_height,
            mi_cols: h.mi_cols,
            mi_rows: h.mi_rows,
            order_hint: h.order_hint,
            saved_order_hints,
            gm_params: h.gm_params,
            loop_filter_ref_deltas: h.loop_filter.ref_deltas,
            loop_filter_mode_deltas: h.loop_filter.mode_deltas,
            feature_enabled: h.segmentation.feature_enabled,
            feature_data: h.segmentation.feature_data,
            film_grain: h.film_grain,
            bit_depth: seq.color.bit_depth,
            subsampling_x: seq.color.subsampling_x,
            subsampling_y: seq.color.subsampling_y,
        };
        for (i, slot) in self.refs.iter_mut().enumerate() {
            if h.refresh_frame_flags & (1 << i) != 0 {
                *slot = state;
            }
        }
    }

    // --- 5.9.5 .. 5.9.7: frame size, superres, render size ---

    fn superres_params(
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &mut Av1FrameHeader,
    ) -> Result<()> {
        h.use_superres = seq.enable_superres && r.read_flag()?;
        h.superres_denom = if h.use_superres {
            r.read_bits(SUPERRES_DENOM_BITS)? + SUPERRES_DENOM_MIN
        } else {
            SUPERRES_NUM
        };
        h.upscaled_width = h.frame_width;
        h.frame_width = (h.upscaled_width * SUPERRES_NUM + h.superres_denom / 2) / h.superres_denom;
        Ok(())
    }

    fn compute_image_size(h: &mut Av1FrameHeader) {
        h.mi_cols = 2 * ((h.frame_width + 7) >> 3);
        h.mi_rows = 2 * ((h.frame_height + 7) >> 3);
    }

    fn frame_size(
        &self,
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &mut Av1FrameHeader,
    ) -> Result<()> {
        if h.frame_size_override_flag {
            h.frame_width = r.read_bits(u32::from(seq.frame_width_bits_minus_1) + 1)? + 1;
            h.frame_height = r.read_bits(u32::from(seq.frame_height_bits_minus_1) + 1)? + 1;
        } else {
            h.frame_width = seq.max_width();
            h.frame_height = seq.max_height();
        }
        Self::superres_params(r, seq, h)?;
        Self::compute_image_size(h);
        Ok(())
    }

    fn render_size(&self, r: &mut BitReader, h: &mut Av1FrameHeader) -> Result<()> {
        if r.read_flag()? {
            h.render_width = r.read_bits(16)? + 1;
            h.render_height = r.read_bits(16)? + 1;
        } else {
            h.render_width = h.upscaled_width;
            h.render_height = h.frame_height;
        }
        Ok(())
    }

    fn frame_size_with_refs(
        &self,
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &mut Av1FrameHeader,
    ) -> Result<()> {
        for i in 0..REFS_PER_FRAME {
            if r.read_flag()? {
                let slot = &self.refs[h.ref_frame_idx[i] as usize];
                h.upscaled_width = slot.upscaled_width;
                h.frame_width = h.upscaled_width;
                h.frame_height = slot.frame_height;
                h.render_width = slot.render_width;
                h.render_height = slot.render_height;
                Self::superres_params(r, seq, h)?;
                Self::compute_image_size(h);
                return Ok(());
            }
        }
        self.frame_size(r, seq, h)?;
        self.render_size(r, h)
    }

    // --- 7.8: set_frame_refs ---

    fn set_frame_refs(
        &self,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
        last_frame_idx: u8,
        gold_frame_idx: u8,
    ) -> Result<[u8; REFS_PER_FRAME]> {
        let mut idx = [-1i32; REFS_PER_FRAME];
        idx[0] = i32::from(last_frame_idx); // LAST_FRAME
        idx[GOLDEN_FRAME - LAST_FRAME] = i32::from(gold_frame_idx);
        let mut used = [false; NUM_REF_FRAMES];
        used[last_frame_idx as usize] = true;
        used[gold_frame_idx as usize] = true;
        let cur_frame_hint = 1i32 << (seq.order_hint_bits - 1);
        let shifted: Vec<i32> = self
            .refs
            .iter()
            .map(|s| cur_frame_hint + Self::relative_dist(seq, s.order_hint, h.order_hint))
            .collect();
        if shifted[last_frame_idx as usize] >= cur_frame_hint
            || shifted[gold_frame_idx as usize] >= cur_frame_hint
        {
            return Err(err(
                "AV1 short reference signaling: LAST/GOLDEN not in the past",
            ));
        }
        let find = |used: &[bool; NUM_REF_FRAMES], backward: bool, latest: bool| -> Option<usize> {
            let mut best: Option<(usize, i32)> = None;
            for (i, &hint) in shifted.iter().enumerate() {
                if used[i] || (hint >= cur_frame_hint) != backward {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((_, b)) if latest => hint >= b,
                    Some((_, b)) => hint < b,
                };
                if better {
                    best = Some((i, hint));
                }
            }
            best.map(|(i, _)| i)
        };
        // ALTREF: the latest backward; BWDREF and ALTREF2: the earliest.
        for (frame, latest) in [
            (ALTREF_FRAME, true),
            (BWDREF_FRAME, false),
            (ALTREF2_FRAME, false),
        ] {
            if let Some(i) = find(&used, true, latest) {
                idx[frame - LAST_FRAME] = i as i32;
                used[i] = true;
            }
        }
        for frame in [
            LAST2_FRAME,
            LAST3_FRAME,
            BWDREF_FRAME,
            ALTREF2_FRAME,
            ALTREF_FRAME,
        ] {
            if idx[frame - LAST_FRAME] < 0 {
                if let Some(i) = find(&used, false, true) {
                    idx[frame - LAST_FRAME] = i as i32;
                    used[i] = true;
                }
            }
        }
        let mut earliest: Option<(usize, i32)> = None;
        for (i, &hint) in shifted.iter().enumerate() {
            if earliest.is_none_or(|(_, e)| hint < e) {
                earliest = Some((i, hint));
            }
        }
        let fallback = earliest.map_or(0, |(i, _)| i as u8);
        let mut out = [0u8; REFS_PER_FRAME];
        for (o, &v) in out.iter_mut().zip(&idx) {
            *o = if v < 0 { fallback } else { v as u8 };
        }
        Ok(out)
    }

    // --- 5.9.15: tile_info ---

    fn tile_info(
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
    ) -> Result<Av1TileInfo> {
        let (sb_cols, sb_rows, sb_shift) = if seq.use_128x128_superblock {
            ((h.mi_cols + 31) >> 5, (h.mi_rows + 31) >> 5, 5)
        } else {
            ((h.mi_cols + 15) >> 4, (h.mi_rows + 15) >> 4, 4)
        };
        let sb_size = sb_shift + 2;
        let max_tile_width_sb = MAX_TILE_WIDTH >> sb_size;
        let mut max_tile_area_sb = MAX_TILE_AREA >> (2 * sb_size);
        let min_log2_tile_cols = tile_log2(max_tile_width_sb, sb_cols);
        let max_log2_tile_cols = tile_log2(1, sb_cols.min(MAX_TILE_COLS));
        let max_log2_tile_rows = tile_log2(1, sb_rows.min(MAX_TILE_ROWS));
        let min_log2_tiles = min_log2_tile_cols.max(tile_log2(max_tile_area_sb, sb_rows * sb_cols));
        let mut t = Av1TileInfo {
            uniform_tile_spacing_flag: r.read_flag()?,
            ..Default::default()
        };
        if t.uniform_tile_spacing_flag {
            t.tile_cols_log2 = min_log2_tile_cols;
            while t.tile_cols_log2 < max_log2_tile_cols && r.read_flag()? {
                t.tile_cols_log2 += 1;
            }
            let tile_width_sb = (sb_cols + (1 << t.tile_cols_log2) - 1) >> t.tile_cols_log2;
            let mut start = 0;
            while start < sb_cols {
                t.mi_col_starts.push(start << sb_shift);
                start += tile_width_sb;
            }
            t.mi_col_starts.push(h.mi_cols);
            let min_log2_tile_rows = min_log2_tiles.saturating_sub(t.tile_cols_log2);
            t.tile_rows_log2 = min_log2_tile_rows;
            while t.tile_rows_log2 < max_log2_tile_rows && r.read_flag()? {
                t.tile_rows_log2 += 1;
            }
            let tile_height_sb = (sb_rows + (1 << t.tile_rows_log2) - 1) >> t.tile_rows_log2;
            let mut start = 0;
            while start < sb_rows {
                t.mi_row_starts.push(start << sb_shift);
                start += tile_height_sb;
            }
            t.mi_row_starts.push(h.mi_rows);
            t.tile_cols = t.mi_col_starts.len() as u32 - 1;
            t.tile_rows = t.mi_row_starts.len() as u32 - 1;
            let n_cols = t.tile_cols as usize;
            let n_rows = t.tile_rows as usize;
            t.width_in_sbs_minus_1 = (0..n_cols)
                .map(|i| {
                    let w = if i + 1 < n_cols {
                        tile_width_sb - 1
                    } else {
                        sb_cols - (n_cols as u32 - 1) * tile_width_sb - 1
                    };
                    w as u16
                })
                .collect();
            t.height_in_sbs_minus_1 = (0..n_rows)
                .map(|i| {
                    let h = if i + 1 < n_rows {
                        tile_height_sb - 1
                    } else {
                        sb_rows - (n_rows as u32 - 1) * tile_height_sb - 1
                    };
                    h as u16
                })
                .collect();
        } else {
            let mut widest_tile_sb = 0;
            let mut start = 0;
            while start < sb_cols {
                if t.mi_col_starts.len() as u32 >= MAX_TILE_COLS {
                    return Err(err("AV1 tile columns exceed 64"));
                }
                t.mi_col_starts.push(start << sb_shift);
                let max_width = (sb_cols - start).min(max_tile_width_sb);
                let size = read_ns(r, max_width)? + 1;
                t.width_in_sbs_minus_1.push((size - 1) as u16);
                widest_tile_sb = widest_tile_sb.max(size);
                start += size;
            }
            t.mi_col_starts.push(h.mi_cols);
            t.tile_cols = t.mi_col_starts.len() as u32 - 1;
            t.tile_cols_log2 = tile_log2(1, t.tile_cols);
            max_tile_area_sb = if min_log2_tiles > 0 {
                (sb_rows * sb_cols) >> (min_log2_tiles + 1)
            } else {
                sb_rows * sb_cols
            };
            let max_tile_height_sb = (max_tile_area_sb / widest_tile_sb.max(1)).max(1);
            let mut start = 0;
            while start < sb_rows {
                if t.mi_row_starts.len() as u32 >= MAX_TILE_ROWS {
                    return Err(err("AV1 tile rows exceed 64"));
                }
                t.mi_row_starts.push(start << sb_shift);
                let max_height = (sb_rows - start).min(max_tile_height_sb);
                let size = read_ns(r, max_height)? + 1;
                t.height_in_sbs_minus_1.push((size - 1) as u16);
                start += size;
            }
            t.mi_row_starts.push(h.mi_rows);
            t.tile_rows = t.mi_row_starts.len() as u32 - 1;
            t.tile_rows_log2 = tile_log2(1, t.tile_rows);
        }
        if t.tile_cols > MAX_TILE_COLS
            || t.tile_rows > MAX_TILE_ROWS
            || t.tile_cols == 0
            || t.tile_rows == 0
        {
            return Err(err(format!(
                "AV1 tile layout {}x{} out of range",
                t.tile_cols, t.tile_rows
            )));
        }
        if t.tile_cols_log2 > 0 || t.tile_rows_log2 > 0 {
            t.context_update_tile_id = r.read_bits(t.tile_rows_log2 + t.tile_cols_log2)?;
            t.tile_size_bytes = r.read_bits(2)? as usize + 1;
            if t.context_update_tile_id >= t.num_tiles() {
                return Err(err("AV1 context_update_tile_id out of range"));
            }
        } else {
            t.tile_size_bytes = 4;
        }
        Ok(t)
    }

    // --- 5.9.12, 5.9.13: quantization ---

    fn read_delta_q(r: &mut BitReader) -> Result<i8> {
        Ok(if r.read_flag()? {
            read_su(r, 7)? as i8
        } else {
            0
        })
    }

    fn quantization_params(r: &mut BitReader, seq: &Av1SequenceHeader) -> Result<Av1Quantization> {
        let mut q = Av1Quantization {
            base_q_idx: r.read_bits(8)? as u8,
            ..Default::default()
        };
        q.delta_q_y_dc = Self::read_delta_q(r)?;
        if seq.color.num_planes() > 1 {
            q.diff_uv_delta = seq.color.separate_uv_delta_q && r.read_flag()?;
            q.delta_q_u_dc = Self::read_delta_q(r)?;
            q.delta_q_u_ac = Self::read_delta_q(r)?;
            if q.diff_uv_delta {
                q.delta_q_v_dc = Self::read_delta_q(r)?;
                q.delta_q_v_ac = Self::read_delta_q(r)?;
            } else {
                q.delta_q_v_dc = q.delta_q_u_dc;
                q.delta_q_v_ac = q.delta_q_u_ac;
            }
        }
        q.using_qmatrix = r.read_flag()?;
        if q.using_qmatrix {
            q.qm_y = r.read_bits(4)? as u8;
            q.qm_u = r.read_bits(4)? as u8;
            q.qm_v = if seq.color.separate_uv_delta_q {
                r.read_bits(4)? as u8
            } else {
                q.qm_u
            };
        }
        Ok(q)
    }

    /// `get_qindex(1, segmentId)` (7.12.2), ignoring block-level deltas.
    fn qindex(h: &Av1FrameHeader, segment: usize) -> i32 {
        let base = i32::from(h.quant.base_q_idx);
        let seg = &h.segmentation;
        if seg.enabled && seg.feature_enabled[segment][0] {
            (base + i32::from(seg.feature_data[segment][0])).clamp(0, 255)
        } else {
            base
        }
    }

    // --- 5.9.14: segmentation ---

    fn segmentation_params(
        r: &mut BitReader,
        h: &Av1FrameHeader,
        prev: &PrevState,
    ) -> Result<Av1Segmentation> {
        let mut s = Av1Segmentation {
            enabled: r.read_flag()?,
            ..Default::default()
        };
        if !s.enabled {
            return Ok(s);
        }
        if h.primary_ref_frame == PRIMARY_REF_NONE {
            s.update_map = true;
            s.temporal_update = false;
            s.update_data = true;
        } else {
            s.update_map = r.read_flag()?;
            if s.update_map {
                s.temporal_update = r.read_flag()?;
            }
            s.update_data = r.read_flag()?;
        }
        if s.update_data {
            for i in 0..MAX_SEGMENTS {
                for j in 0..SEG_LVL_MAX {
                    let enabled = r.read_flag()?;
                    s.feature_enabled[i][j] = enabled;
                    let mut clipped = 0;
                    if enabled {
                        let bits = SEGMENTATION_FEATURE_BITS[j];
                        let limit = SEGMENTATION_FEATURE_MAX[j];
                        clipped = if SEGMENTATION_FEATURE_SIGNED[j] {
                            read_su(r, 1 + bits)?.clamp(-limit, limit)
                        } else {
                            (r.read_bits(bits)? as i32).clamp(0, limit)
                        };
                    }
                    s.feature_data[i][j] = clipped as i16;
                }
            }
        } else {
            s.feature_enabled = prev.feature_enabled;
            s.feature_data = prev.feature_data;
        }
        Ok(s)
    }

    // --- 5.9.11: loop filter ---

    fn loop_filter_params(
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
        prev: &PrevState,
    ) -> Result<Av1LoopFilter> {
        let mut lf = Av1LoopFilter {
            ref_deltas: prev.ref_deltas,
            mode_deltas: prev.mode_deltas,
            ..Default::default()
        };
        if h.coded_lossless || h.allow_intrabc {
            lf.ref_deltas = DEFAULT_LOOP_FILTER_REF_DELTAS;
            lf.mode_deltas = [0; 2];
            return Ok(lf);
        }
        lf.level[0] = r.read_bits(6)? as u8;
        lf.level[1] = r.read_bits(6)? as u8;
        if seq.color.num_planes() > 1 && (lf.level[0] != 0 || lf.level[1] != 0) {
            lf.level[2] = r.read_bits(6)? as u8;
            lf.level[3] = r.read_bits(6)? as u8;
        }
        lf.sharpness = r.read_bits(3)? as u8;
        lf.delta_enabled = r.read_flag()?;
        if lf.delta_enabled {
            lf.delta_update = r.read_flag()?;
            if lf.delta_update {
                for d in lf.ref_deltas.iter_mut() {
                    if r.read_flag()? {
                        *d = read_su(r, 7)? as i8;
                    }
                }
                for d in lf.mode_deltas.iter_mut() {
                    if r.read_flag()? {
                        *d = read_su(r, 7)? as i8;
                    }
                }
            }
        }
        Ok(lf)
    }

    // --- 5.9.19: CDEF ---

    fn cdef_params(
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
    ) -> Result<Av1Cdef> {
        let mut c = Av1Cdef::default();
        if h.coded_lossless || h.allow_intrabc || !seq.enable_cdef {
            return Ok(c);
        }
        c.damping_minus_3 = r.read_bits(2)? as u8;
        c.bits = r.read_bits(2)? as u8;
        for i in 0..(1usize << c.bits) {
            c.y_pri_strength[i] = r.read_bits(4)? as u8;
            c.y_sec_strength[i] = r.read_bits(2)? as u8;
            if seq.color.num_planes() > 1 {
                c.uv_pri_strength[i] = r.read_bits(4)? as u8;
                c.uv_sec_strength[i] = r.read_bits(2)? as u8;
            }
        }
        Ok(c)
    }

    // --- 5.9.20: loop restoration ---

    fn lr_params(
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
    ) -> Result<Av1LoopRestoration> {
        const REMAP_LR_TYPE: [u8; 4] = [
            RESTORE_NONE,
            RESTORE_SWITCHABLE,
            RESTORE_WIENER,
            RESTORE_SGRPROJ,
        ];
        let mut lr = Av1LoopRestoration::default();
        if h.all_lossless || h.allow_intrabc || !seq.enable_restoration {
            return Ok(lr);
        }
        let mut uses_chroma_lr = false;
        for i in 0..seq.color.num_planes() {
            let t = REMAP_LR_TYPE[r.read_bits(2)? as usize];
            lr.frame_restoration_type[i] = t;
            if t != RESTORE_NONE {
                lr.uses_lr = true;
                if i > 0 {
                    uses_chroma_lr = true;
                }
            }
        }
        if lr.uses_lr {
            if seq.use_128x128_superblock {
                lr.unit_shift = r.read_bits(1)? as u8 + 1;
            } else {
                lr.unit_shift = r.read_bits(1)? as u8;
                if lr.unit_shift != 0 {
                    lr.unit_shift += r.read_bits(1)? as u8;
                }
            }
            if seq.color.subsampling_x && seq.color.subsampling_y && uses_chroma_lr {
                lr.uv_shift = r.read_bits(1)? as u8;
            }
        }
        Ok(lr)
    }

    // --- 5.9.22: skip mode ---

    fn skip_mode_allowed(&self, seq: &Av1SequenceHeader, h: &Av1FrameHeader) -> bool {
        if h.is_intra() || !h.reference_select || !seq.enable_order_hint {
            return false;
        }
        let dist = |a, b| Self::relative_dist(seq, a, b);
        let mut forward: Option<u32> = None;
        let mut backward: Option<u32> = None;
        for &idx in &h.ref_frame_idx {
            let ref_hint = self.refs[idx as usize].order_hint;
            if dist(ref_hint, h.order_hint) < 0 {
                if forward.is_none_or(|f| dist(ref_hint, f) > 0) {
                    forward = Some(ref_hint);
                }
            } else if dist(ref_hint, h.order_hint) > 0
                && backward.is_none_or(|b| dist(ref_hint, b) < 0)
            {
                backward = Some(ref_hint);
            }
        }
        let Some(forward_hint) = forward else {
            return false;
        };
        if backward.is_some() {
            return true;
        }
        h.ref_frame_idx
            .iter()
            .any(|&idx| dist(self.refs[idx as usize].order_hint, forward_hint) < 0)
    }

    // --- 5.9.24 .. 5.9.28: global motion ---

    fn global_motion_params(
        r: &mut BitReader,
        h: &mut Av1FrameHeader,
        frame_is_intra: bool,
        prev: &PrevState,
    ) -> Result<()> {
        h.gm_type = [GM_IDENTITY; 8];
        h.gm_params = [IDENTITY_GM; 8];
        h.gm_invalid = [false; 8];
        if frame_is_intra {
            return Ok(());
        }
        for rf in LAST_FRAME..=ALTREF_FRAME {
            let ty = if r.read_flag()? {
                if r.read_flag()? {
                    GM_ROTZOOM
                } else if r.read_flag()? {
                    GM_TRANSLATION
                } else {
                    GM_AFFINE
                }
            } else {
                GM_IDENTITY
            };
            h.gm_type[rf] = ty;
            if ty >= GM_ROTZOOM {
                Self::read_global_param(r, h, prev, ty, rf, 2)?;
                Self::read_global_param(r, h, prev, ty, rf, 3)?;
                if ty == GM_AFFINE {
                    Self::read_global_param(r, h, prev, ty, rf, 4)?;
                    Self::read_global_param(r, h, prev, ty, rf, 5)?;
                } else {
                    h.gm_params[rf][4] = -h.gm_params[rf][3];
                    h.gm_params[rf][5] = h.gm_params[rf][2];
                }
            }
            if ty >= GM_TRANSLATION {
                Self::read_global_param(r, h, prev, ty, rf, 0)?;
                Self::read_global_param(r, h, prev, ty, rf, 1)?;
            }
            h.gm_invalid[rf] = ty > GM_TRANSLATION && !shear_params_valid(&h.gm_params[rf]);
        }
        Ok(())
    }

    fn read_global_param(
        r: &mut BitReader,
        h: &mut Av1FrameHeader,
        prev: &PrevState,
        ty: u8,
        rf: usize,
        idx: usize,
    ) -> Result<()> {
        let mut abs_bits = GM_ABS_ALPHA_BITS;
        let mut prec_bits = GM_ALPHA_PREC_BITS;
        if idx < 2 {
            if ty == GM_TRANSLATION {
                let hp = u32::from(!h.allow_high_precision_mv);
                abs_bits = GM_ABS_TRANS_ONLY_BITS - hp;
                prec_bits = GM_TRANS_ONLY_PREC_BITS - hp;
            } else {
                abs_bits = GM_ABS_TRANS_BITS;
                prec_bits = GM_TRANS_PREC_BITS;
            }
        }
        let prec_diff = WARPEDMODEL_PREC_BITS - prec_bits;
        let (round, sub) = if idx % 3 == 2 {
            (1i32 << WARPEDMODEL_PREC_BITS, 1i32 << prec_bits)
        } else {
            (0, 0)
        };
        let mx = 1i32 << abs_bits;
        let rr = (prev.gm_params[rf][idx] >> prec_diff) - sub;
        let v = decode_signed_subexp_with_ref(r, -mx, mx + 1, rr)?;
        h.gm_params[rf][idx] = v * (1 << prec_diff) + round;
        Ok(())
    }

    // --- 5.9.30: film grain ---

    fn film_grain_params(
        &self,
        r: &mut BitReader,
        seq: &Av1SequenceHeader,
        h: &Av1FrameHeader,
    ) -> Result<Av1FilmGrain> {
        let mut g = Av1FilmGrain::default();
        if !seq.film_grain_params_present || (!h.show_frame && !h.showable_frame) {
            return Ok(g);
        }
        g.apply_grain = r.read_flag()?;
        if !g.apply_grain {
            return Ok(Av1FilmGrain::default());
        }
        g.grain_seed = r.read_bits(16)? as u16;
        g.update_grain = if h.frame_type == INTER_FRAME {
            r.read_flag()?
        } else {
            true
        };
        if !g.update_grain {
            let ref_idx = r.read_bits(3)? as usize;
            if !h.ref_frame_idx.iter().any(|&i| i as usize == ref_idx) {
                return Err(err("AV1 film_grain_params_ref_idx is not a reference"));
            }
            let mut loaded = self.refs[ref_idx].film_grain;
            loaded.grain_seed = g.grain_seed;
            loaded.apply_grain = true;
            loaded.update_grain = false;
            return Ok(loaded);
        }
        g.num_y_points = r.read_bits(4)? as u8;
        if g.num_y_points > 14 {
            return Err(err("AV1 num_y_points out of range"));
        }
        for i in 0..g.num_y_points as usize {
            g.point_y_value[i] = r.read_bits(8)? as u8;
            g.point_y_scaling[i] = r.read_bits(8)? as u8;
        }
        let c = &seq.color;
        g.chroma_scaling_from_luma = !c.mono_chrome && r.read_flag()?;
        if c.mono_chrome
            || g.chroma_scaling_from_luma
            || (c.subsampling_x && c.subsampling_y && g.num_y_points == 0)
        {
            g.num_cb_points = 0;
            g.num_cr_points = 0;
        } else {
            g.num_cb_points = r.read_bits(4)? as u8;
            if g.num_cb_points > 10 {
                return Err(err("AV1 num_cb_points out of range"));
            }
            for i in 0..g.num_cb_points as usize {
                g.point_cb_value[i] = r.read_bits(8)? as u8;
                g.point_cb_scaling[i] = r.read_bits(8)? as u8;
            }
            g.num_cr_points = r.read_bits(4)? as u8;
            if g.num_cr_points > 10 {
                return Err(err("AV1 num_cr_points out of range"));
            }
            for i in 0..g.num_cr_points as usize {
                g.point_cr_value[i] = r.read_bits(8)? as u8;
                g.point_cr_scaling[i] = r.read_bits(8)? as u8;
            }
        }
        g.grain_scaling_minus_8 = r.read_bits(2)? as u8;
        g.ar_coeff_lag = r.read_bits(2)? as u8;
        let lag = usize::from(g.ar_coeff_lag);
        let num_pos_luma = 2 * lag * (lag + 1);
        let num_pos_chroma = if g.num_y_points > 0 {
            for c in &mut g.ar_coeffs_y_plus_128[..num_pos_luma] {
                *c = r.read_bits(8)? as u8;
            }
            num_pos_luma + 1
        } else {
            num_pos_luma
        };
        if g.chroma_scaling_from_luma || g.num_cb_points > 0 {
            for c in &mut g.ar_coeffs_cb_plus_128[..num_pos_chroma] {
                *c = r.read_bits(8)? as u8;
            }
        }
        if g.chroma_scaling_from_luma || g.num_cr_points > 0 {
            for c in &mut g.ar_coeffs_cr_plus_128[..num_pos_chroma] {
                *c = r.read_bits(8)? as u8;
            }
        }
        g.ar_coeff_shift_minus_6 = r.read_bits(2)? as u8;
        g.grain_scale_shift = r.read_bits(2)? as u8;
        if g.num_cb_points > 0 {
            g.cb_mult = r.read_bits(8)? as u8;
            g.cb_luma_mult = r.read_bits(8)? as u8;
            g.cb_offset = r.read_bits(9)? as u16;
        }
        if g.num_cr_points > 0 {
            g.cr_mult = r.read_bits(8)? as u8;
            g.cr_luma_mult = r.read_bits(8)? as u8;
            g.cr_offset = r.read_bits(9)? as u16;
        }
        g.overlap_flag = r.read_flag()?;
        g.clip_to_restricted_range = r.read_flag()?;
        Ok(g)
    }
}

// --- 5.9.26 .. 5.9.28: sub-exponential coding ---

fn decode_signed_subexp_with_ref(r: &mut BitReader, low: i32, high: i32, rr: i32) -> Result<i32> {
    let x = decode_unsigned_subexp_with_ref(r, (high - low) as u32, rr - low)?;
    Ok(x + low)
}

fn decode_unsigned_subexp_with_ref(r: &mut BitReader, mx: u32, rr: i32) -> Result<i32> {
    let v = decode_subexp(r, mx)? as i32;
    let mx = mx as i32;
    Ok(if (rr << 1) <= mx {
        inverse_recenter(rr, v)
    } else {
        mx - 1 - inverse_recenter(mx - 1 - rr, v)
    })
}

fn decode_subexp(r: &mut BitReader, num_syms: u32) -> Result<u32> {
    let mut i = 0u32;
    let mut mk = 0u32;
    let k = 3u32;
    loop {
        let b2 = if i > 0 { k + i - 1 } else { k };
        let a = 1u32 << b2;
        if num_syms <= mk + 3 * a {
            return Ok(read_ns(r, num_syms - mk)? + mk);
        }
        if r.read_flag()? {
            i += 1;
            mk += a;
        } else {
            return Ok(r.read_bits(b2)? + mk);
        }
    }
}

fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 == 1 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

// --- 7.11.3.6 / 7.11.3.7: shear parameter validity ---

fn div_lut(i: usize) -> i64 {
    // Div_Lut[i] = round(2^14 * 256 / (256 + i)).
    let den = 256 + i as i64;
    ((1i64 << 14) * 256 + den / 2) / den
}

fn round2signed(x: i64, n: u32) -> i64 {
    if n == 0 {
        return x;
    }
    if x >= 0 {
        (x + (1 << (n - 1))) >> n
    } else {
        -((-x + (1 << (n - 1))) >> n)
    }
}

fn resolve_divisor(d: i64) -> (u32, i64) {
    let a = d.unsigned_abs();
    let n = 63 - a.leading_zeros();
    let e = a - (1u64 << n);
    let f = if n > 8 {
        ((e + (1u64 << (n - 9))) >> (n - 8)) as usize
    } else {
        (e << (8 - n)) as usize
    };
    let div_shift = n + 14;
    let factor = div_lut(f);
    (div_shift, if d < 0 { -factor } else { factor })
}

/// `setup_shear()` validity for a warp matrix (7.11.3.6).
pub fn shear_params_valid(mat: &[i32; 6]) -> bool {
    if mat[2] <= 0 {
        return false;
    }
    let clip = |v: i64| v.clamp(-32768, 32767);
    let alpha0 = clip(i64::from(mat[2]) - (1 << 16));
    let beta0 = clip(i64::from(mat[3]));
    let (div_shift, div_factor) = resolve_divisor(i64::from(mat[2]));
    let v = i64::from(mat[4]) << 16;
    let gamma0 = clip(round2signed(v * div_factor, div_shift));
    let w = i64::from(mat[3]) * i64::from(mat[4]);
    let delta0 = clip(i64::from(mat[5]) - round2signed(w * div_factor, div_shift) - (1 << 16));
    let reduce = |x: i64| round2signed(x, 6) << 6;
    let (alpha, beta, gamma, delta) = (
        reduce(alpha0),
        reduce(beta0),
        reduce(gamma0),
        reduce(delta0),
    );
    4 * alpha.abs() + 7 * beta.abs() < (1 << 16) && 4 * gamma.abs() + 4 * delta.abs() < (1 << 16)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bitstream::hevc::tests::BitWriter;
    use crate::TransferFunction;
    use std::collections::HashMap;
    use std::process::Command;

    #[test]
    fn leb128_round_trip_and_limits() {
        for v in [0u64, 1, 127, 128, 300, 16383, 16384, 0xffff_ffff] {
            let mut out = Vec::new();
            write_leb128(v, &mut out);
            assert_eq!(read_leb128(&out).unwrap(), (v, out.len()), "{v}");
        }
        // Non-minimal encodings are legal.
        assert_eq!(read_leb128(&[0x80, 0x80, 0x00]).unwrap(), (0, 3));
        assert!(read_leb128(&[0x80]).is_err());
        assert!(read_leb128(&[0xff; 9]).is_err());
        assert!(read_leb128(&[0x80, 0x80, 0x80, 0x80, 0x10]).is_err()); // 2^32
    }

    #[test]
    fn splits_obus_with_extension_and_without_size() {
        let mut data = Vec::new();
        write_obu(OBU_TEMPORAL_DELIMITER, None, &[], &mut data);
        write_obu(OBU_PADDING, Some((2, 1)), &[9; 200], &mut data);
        // Last OBU without obu_size: it runs to the end of the data.
        data.push(OBU_TILE_GROUP << 3);
        data.extend_from_slice(&[1, 2, 3]);
        let obus = split_obus(&data).unwrap();
        assert_eq!(obus.len(), 3);
        assert_eq!(obus[0].obu_type, OBU_TEMPORAL_DELIMITER);
        assert!(obus[0].payload.is_empty());
        assert_eq!(obus[1].obu_type, OBU_PADDING);
        assert!(obus[1].has_extension);
        assert_eq!((obus[1].temporal_id, obus[1].spatial_id), (2, 1));
        assert_eq!(obus[1].payload.len(), 200);
        assert_eq!(obus[1].payload_offset, 2 + 2 + 2); // TD, header + ext + 2-byte size
        assert_eq!(obus[2].payload, &[1, 2, 3]);
        assert_eq!(&data[obus[2].payload_offset..], &[1, 2, 3]);
        // Truncated / forbidden bit.
        let mut bad = Vec::new();
        write_obu(OBU_PADDING, None, &[0; 10], &mut bad);
        assert!(split_obus(&bad[..bad.len() - 1]).is_err());
        assert!(parse_obu(&[0x80]).is_err());
    }

    #[test]
    fn av1c_record_round_trip() {
        let cfg = Av1Config {
            version: 1,
            seq_profile: 0,
            seq_level_idx_0: 8,
            seq_tier_0: false,
            high_bitdepth: true,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 0,
            initial_presentation_delay_minus_one: Some(3),
            config_obus: vec![0x0a, 0x01, 0x00],
        };
        let bytes = cfg.to_bytes();
        assert_eq!(&bytes[..4], &[0x81, 0x08, 0x4c, 0x13]);
        let parsed = Av1Config::parse(&bytes).unwrap();
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.bit_depth(), 10);
        assert!(Av1Config::parse(&[0x01, 0, 0, 0]).is_err()); // no marker
        assert!(Av1Config::parse(&[0x82, 0, 0, 0]).is_err()); // version 2
        assert!(Av1Config::parse(&[0x81, 0]).is_err());
    }

    #[test]
    fn hdr_metadata_obus() {
        let mut cll = Vec::new();
        write_leb128(METADATA_TYPE_HDR_CLL, &mut cll);
        cll.extend_from_slice(&1000u16.to_be_bytes());
        cll.extend_from_slice(&400u16.to_be_bytes());
        cll.push(0x80);
        let h = parse_metadata_hdr(&cll).unwrap().unwrap();
        assert_eq!((h.max_cll, h.max_fall), (Some(1000), Some(400)));
        assert_eq!(h.mastering_max_luminance, None);

        let mut mdcv = Vec::new();
        write_leb128(METADATA_TYPE_HDR_MDCV, &mut mdcv);
        // 0.16 fixed point: DCI-P3 primaries (R, G, B) and D65.
        for v in [44564u16, 20972, 17367, 45220, 9830, 3932, 20494, 21561] {
            mdcv.extend_from_slice(&v.to_be_bytes());
        }
        mdcv.extend_from_slice(&(1000u32 << 8).to_be_bytes()); // 24.8
        mdcv.extend_from_slice(&(16384u32 / 200).to_be_bytes()); // 18.14: ~0.005
        mdcv.push(0x80);
        let h = parse_metadata_hdr(&mdcv).unwrap().unwrap();
        assert_eq!(h.mastering_max_luminance, Some(1000.0));
        let [r, g, b] = h.mastering_primaries.expect("primaries");
        assert!((r[0] - 0.68).abs() < 1e-4 && (r[1] - 0.32).abs() < 1e-4);
        assert!((g[0] - 0.265).abs() < 1e-4 && (b[1] - 0.06).abs() < 1e-4);
        assert!((h.mastering_white_point.unwrap()[0] - 0.3127).abs() < 1e-4);
        let min = h.mastering_min_luminance.unwrap();
        assert!((min - 0.005).abs() < 0.0001, "{min}");
        assert_eq!(h.max_cll, None);

        let mut other = Vec::new();
        write_leb128(4, &mut other); // ITU-T T.35
        other.extend_from_slice(&[0xb5, 0, 0x3c]);
        assert_eq!(parse_metadata_hdr(&other).unwrap(), None);
        assert!(parse_metadata_hdr(&cll[..3]).is_err());
    }

    #[test]
    fn dynamic_hdr_metadata_obu_t35() {
        let t35 = super::super::tests::hdr10_plus_t35_payload(
            1,
            4_000_000,
            [11_000, 9_500, 8_200],
            2_900,
            &[(50, 4_000)],
            Some((150, 300, &[400, 600])),
        );
        let mut obu_payload = Vec::new();
        write_leb128(METADATA_TYPE_ITUT_T35, &mut obu_payload);
        obu_payload.extend_from_slice(&t35);

        // Existing static parser keeps returning Ok(None) for T.35.
        assert_eq!(parse_metadata_hdr(&obu_payload).unwrap(), None);

        let meta = parse_metadata_dynamic_hdr(&obu_payload).expect("HDR10+ AV1 OBU");
        match meta {
            super::super::DynamicHdrMetadata::Hdr10Plus(h) => {
                assert_eq!(h.application_version, 1);
                assert_eq!(h.maxscl, [11_000, 9_500, 8_200]);
                assert_eq!(h.average_maxrgb, 2_900);
                assert_eq!(h.knee_point, Some((150, 300)));
                assert_eq!(h.bezier_anchors, [400, 600]);
                assert_eq!(h.peak_nits(), Some(1100.0));
            }
            other => panic!("expected HDR10+, got {other:?}"),
        }

        // Dolby Vision T.35 in AV1 metadata OBU.
        let mut dv_obu = Vec::new();
        write_leb128(METADATA_TYPE_ITUT_T35, &mut dv_obu);
        dv_obu.extend_from_slice(&[super::super::ITU_T_T35_COUNTRY_CODE_US, 0x00, 0x3B, 0x42]);
        assert_eq!(
            parse_metadata_dynamic_hdr(&dv_obu),
            Some(super::super::DynamicHdrMetadata::DolbyVision(
                super::super::DolbyVisionRpuMarker {
                    source: super::super::DolbyVisionRpuSource::T35,
                    payload_len: 4,
                }
            ))
        );

        // Non-T.35 metadata OBU and truncated T.35 return None.
        let mut cll = Vec::new();
        write_leb128(METADATA_TYPE_HDR_CLL, &mut cll);
        cll.extend_from_slice(&1000u16.to_be_bytes());
        cll.extend_from_slice(&400u16.to_be_bytes());
        assert_eq!(parse_metadata_dynamic_hdr(&cll), None);
        assert_eq!(parse_metadata_dynamic_hdr(&obu_payload[..3]), None);
    }

    /// Sequence header: 128x96 profile 0, 8-bit, BT.2020 / PQ, full range.
    /// `reduced` writes a reduced still-picture header; otherwise timing
    /// and decoder model info with two operating points and order hints.
    pub(crate) fn write_sequence_header(reduced: bool, film_grain: bool) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.u(3, 0).f(reduced).f(reduced);
        if reduced {
            w.u(5, 4);
        } else {
            w.f(true).u(32, 1001).u(32, 30000).f(true); // timing, equal interval
            w.f(true); // uvlc(0): num_ticks_per_picture_minus_1
            w.f(true).u(5, 9).u(32, 1).u(5, 15).u(5, 7); // decoder model info
            w.f(true); // initial_display_delay_present_flag
            w.u(5, 1); // two operating points
            for (idc, level) in [(0x103u64, 9u64), (0x101, 4)] {
                w.u(12, idc).u(5, level);
                if level > 7 {
                    w.f(true); // seq_tier
                }
                w.f(true).u(10, 5).u(10, 6).f(false); // decoder model, low delay
                w.f(true).u(4, 3); // initial display delay
            }
        }
        w.u(4, 7).u(4, 7).u(8, 127).u(8, 95);
        if !reduced {
            w.f(false); // frame_id_numbers_present_flag
        }
        w.f(false).f(true).f(true); // 64x64 SB, filter intra, intra edge
        if !reduced {
            w.f(true).f(true).f(true).f(false).f(true); // interintra, masked, warped, !dual, order hint
            w.f(true).f(true); // jnt comp, ref frame mvs
            w.f(true); // seq_choose_screen_content_tools
            w.f(true); // seq_choose_integer_mv
            w.u(3, 6); // order_hint_bits_minus_1
        }
        w.f(false).f(true).f(true); // superres, cdef, restoration
        w.f(false).f(false).f(true).u(8, 9).u(8, 16).u(8, 9); // 8-bit, colour description
        w.f(true).u(2, 0).f(false); // full range, csp, separate_uv_delta_q
        w.f(film_grain);
        w.trailing()
    }

    #[test]
    fn parses_sequence_headers() {
        let s = Av1SequenceHeader::parse(&write_sequence_header(false, true)).unwrap();
        assert_eq!(s.seq_profile, 0);
        assert!(s.timing_info_present_flag && s.equal_picture_interval);
        assert_eq!((s.num_units_in_display_tick, s.time_scale), (1001, 30000));
        assert!(s.decoder_model_info_present_flag);
        assert_eq!(s.buffer_removal_time_length_minus_1, 15);
        assert_eq!(s.frame_presentation_time_length_minus_1, 7);
        assert_eq!(s.operating_points.len(), 2);
        assert_eq!(s.operating_points[0].idc, 0x103);
        assert!(s.operating_points[0].seq_tier && s.operating_points[0].decoder_model_present);
        assert_eq!(s.operating_points[1].seq_level_idx, 4);
        assert_eq!((s.max_width(), s.max_height()), (128, 96));
        assert!(s.enable_order_hint && s.enable_jnt_comp && s.enable_ref_frame_mvs);
        assert_eq!(s.order_hint_bits, 7);
        assert_eq!(
            s.seq_force_screen_content_tools,
            SELECT_SCREEN_CONTENT_TOOLS
        );
        assert_eq!(s.seq_force_integer_mv, SELECT_INTEGER_MV);
        assert!(s.enable_cdef && s.enable_restoration && !s.enable_superres);
        assert!(s.film_grain_params_present);
        let c = s.color;
        assert_eq!(c.bit_depth, 8);
        assert!(c.color_range && c.is_420() && c.color_description_present_flag);
        let sig = c.color_signal();
        assert_eq!(sig.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(sig.transfer, Some(TransferFunction::Pq));
        assert_eq!(sig.color_range, Some(ColorRange::Full));
        // Operating point 0 (idc 0x103): temporal layers 0-1, spatial 0.
        assert!(s.in_operating_point(0, 0) && s.in_operating_point(1, 0));
        assert!(!s.in_operating_point(2, 0) && !s.in_operating_point(0, 1));

        let r = Av1SequenceHeader::parse(&write_sequence_header(true, false)).unwrap();
        assert!(r.still_picture && r.reduced_still_picture_header);
        assert_eq!(r.operating_points[0].seq_level_idx, 4);
        assert_eq!(r.order_hint_bits, 0);
        assert!(!r.enable_order_hint && !r.film_grain_params_present);
        assert!(r.in_operating_point(3, 2));
        assert!(Av1SequenceHeader::parse(&[0xe0]).is_err()); // profile 7
        let bytes = write_sequence_header(false, false);
        assert!(Av1SequenceHeader::parse(&bytes[..bytes.len() - 4]).is_err());
    }

    /// The key frame header of a reduced still picture (see the field
    /// comments), followed by `byte_alignment()`.
    fn write_still_key_frame_header() -> Vec<u8> {
        let mut w = BitWriter::new();
        w.f(false); // disable_cdf_update
        w.f(true).f(false); // allow_screen_content_tools, force_integer_mv
        w.f(false).f(false); // render size, allow_intrabc
        w.f(true).f(true).f(false); // uniform tiles: 2 columns, 1 row
        w.u(1, 1).u(2, 1); // context_update_tile_id 1, 2-byte tile sizes
        w.u(8, 100); // base_q_idx
        w.f(true).u(7, (-3i64 as u64) & 0x7f); // DeltaQYDc -3
        w.f(false).f(true).u(7, 5); // U dc 0, U ac +5
        w.f(true).u(4, 5).u(4, 6); // qmatrix
        w.f(false); // segmentation off
        w.f(true).u(2, 2).f(true).u(2, 1).f(false); // delta q / lf
        w.u(6, 10).u(6, 12).u(6, 3).u(6, 4).u(3, 2); // loop filter
        w.f(true).f(true); // delta enabled + update
        for i in 0..8 {
            if i == 1 {
                w.f(true).u(7, (-2i64 as u64) & 0x7f);
            } else {
                w.f(false);
            }
        }
        w.f(false).f(true).u(7, 1); // mode deltas: [0, 1]
        w.u(2, 1).u(2, 1); // cdef damping 4, 2 strengths
        w.u(4, 3).u(2, 3).u(4, 1).u(2, 0);
        w.u(4, 0).u(2, 1).u(4, 2).u(2, 2);
        w.u(2, 2).u(2, 0).u(2, 3); // lr types: Wiener, none, Sgrproj
        w.f(true).f(true).f(true); // lr_unit_shift 1 + 1, lr_uv_shift
        w.f(true); // tx_mode_select
        w.f(true); // reduced_tx_set
        while !w.bits().is_multiple_of(8) {
            w.f(false);
        }
        w.bytes.clone()
    }

    fn still_parser() -> Av1Parser {
        let mut p = Av1Parser::new();
        assert!(p
            .set_sequence_header(&write_sequence_header(true, false))
            .unwrap());
        assert!(!p
            .set_sequence_header(&write_sequence_header(true, false))
            .unwrap());
        p
    }

    #[test]
    fn parses_key_frame_header_and_tile_group() {
        let mut p = still_parser();
        let header = write_still_key_frame_header();
        let h = p.parse_frame_header(&header, 0, 0).unwrap();
        assert!(h.is_keyframe() && h.show_frame && !h.show_existing_frame);
        assert!(h.error_resilient_mode && h.allow_screen_content_tools && h.force_integer_mv);
        assert_eq!(h.refresh_frame_flags, 0xff);
        assert_eq!(h.primary_ref_frame, PRIMARY_REF_NONE);
        assert!(h.disable_frame_end_update_cdf);
        assert_eq!(
            (h.frame_width, h.frame_height, h.upscaled_width),
            (128, 96, 128)
        );
        assert_eq!((h.render_width, h.render_height), (128, 96));
        assert_eq!((h.mi_cols, h.mi_rows), (32, 24));
        let t = &h.tile_info;
        assert!(t.uniform_tile_spacing_flag);
        assert_eq!((t.tile_cols, t.tile_rows), (2, 1));
        assert_eq!((t.tile_cols_log2, t.tile_rows_log2), (1, 0));
        assert_eq!(t.mi_col_starts, [0, 16, 32]);
        assert_eq!(t.mi_row_starts, [0, 24]);
        assert_eq!(t.width_in_sbs_minus_1, [0, 0]);
        assert_eq!(t.height_in_sbs_minus_1, [1]);
        assert_eq!((t.context_update_tile_id, t.tile_size_bytes), (1, 2));
        let q = h.quant;
        assert_eq!(q.base_q_idx, 100);
        assert_eq!((q.delta_q_y_dc, q.delta_q_u_dc, q.delta_q_u_ac), (-3, 0, 5));
        assert_eq!((q.delta_q_v_dc, q.delta_q_v_ac), (0, 5));
        assert!(q.using_qmatrix);
        assert_eq!((q.qm_y, q.qm_u, q.qm_v), (5, 6, 6));
        assert!(!h.segmentation.enabled);
        assert!(h.delta_q_present && h.delta_lf_present && !h.delta_lf_multi);
        assert_eq!((h.delta_q_res, h.delta_lf_res), (2, 1));
        assert!(!h.coded_lossless && !h.all_lossless);
        let lf = h.loop_filter;
        assert_eq!(lf.level, [10, 12, 3, 4]);
        assert_eq!(lf.sharpness, 2);
        assert!(lf.delta_enabled && lf.delta_update);
        assert_eq!(lf.ref_deltas, [1, -2, 0, 0, -1, 0, -1, -1]);
        assert_eq!(lf.mode_deltas, [0, 1]);
        let c = h.cdef;
        assert_eq!((c.damping_minus_3, c.bits), (1, 1));
        assert_eq!(&c.y_pri_strength[..2], &[3, 0]);
        assert_eq!(&c.y_sec_strength[..2], &[3, 1]);
        assert_eq!(&c.uv_pri_strength[..2], &[1, 2]);
        assert_eq!(&c.uv_sec_strength[..2], &[0, 2]);
        assert_eq!(
            h.lr.frame_restoration_type,
            [RESTORE_WIENER, RESTORE_NONE, RESTORE_SGRPROJ]
        );
        assert_eq!((h.lr.unit_shift, h.lr.uv_shift), (2, 1));
        assert_eq!(h.tx_mode, TX_MODE_SELECT);
        assert!(h.reduced_tx_set && !h.reference_select && !h.skip_mode_present);
        assert_eq!(h.gm_type, [GM_IDENTITY; 8]);
        assert_eq!(h.header_bytes, header.len());

        // Tile group: start/end flag off, tile 0 has 5 bytes, tile 1 the rest.
        let mut tg = vec![0x00, 4, 0];
        tg.extend_from_slice(&[0xa0; 5]);
        tg.extend_from_slice(&[0xb0; 7]);
        let group = Av1TileGroup::parse(&tg, &h).unwrap();
        assert_eq!((group.tg_start, group.tg_end), (0, 1));
        assert!(group.is_last(&h));
        assert_eq!(
            group.tiles,
            vec![
                Av1Tile {
                    tile_row: 0,
                    tile_col: 0,
                    offset: 3,
                    size: 5
                },
                Av1Tile {
                    tile_row: 0,
                    tile_col: 1,
                    offset: 8,
                    size: 7
                },
            ]
        );
        // tile_start_and_end_present_flag: only tile 1 in this group.
        let mut tg1 = vec![0b1110_0000];
        tg1.extend_from_slice(&[0xc0; 4]);
        let group = Av1TileGroup::parse(&tg1, &h).unwrap();
        assert_eq!((group.tg_start, group.tg_end), (1, 1));
        assert_eq!(
            group.tiles,
            vec![Av1Tile {
                tile_row: 0,
                tile_col: 1,
                offset: 1,
                size: 4
            }]
        );
        // Tile sizes past the data.
        assert!(Av1TileGroup::parse(&[0x00, 50, 0, 1, 2], &h).is_err());

        // The reference update copies the frame into every slot.
        p.finish_frame(&h);
        assert!(p.refs.iter().all(|r| r.valid && r.frame_type == KEY_FRAME));
        assert_eq!(
            p.refs[3].loop_filter_ref_deltas,
            [1, -2, 0, 0, -1, 0, -1, -1]
        );
        assert_eq!(
            (p.refs[7].upscaled_width, p.refs[7].frame_height),
            (128, 96)
        );
        // A truncated header fails cleanly.
        assert!(p.parse_frame_header(&header[..4], 0, 0).is_err());
        let mut fresh = Av1Parser::new();
        assert!(fresh.parse_frame_header(&header, 0, 0).is_err());
    }

    #[test]
    fn show_existing_key_frame_refreshes_every_slot() {
        let mut p = still_parser();
        p.seq.as_mut().unwrap().reduced_still_picture_header = false;
        p.refs[2] = Av1RefState {
            valid: true,
            frame_type: KEY_FRAME,
            order_hint: 9,
            upscaled_width: 64,
            frame_width: 64,
            frame_height: 48,
            ..Default::default()
        };
        p.refs[5] = Av1RefState {
            valid: true,
            frame_type: INTER_FRAME,
            order_hint: 4,
            ..Default::default()
        };
        // show_existing_frame = 1, frame_to_show_map_idx = 5 (inter): no refresh.
        let h = p.parse_frame_header(&[0b1101_0000], 0, 0).unwrap();
        assert!(h.show_existing_frame && h.show_frame);
        assert_eq!((h.frame_to_show_map_idx, h.frame_type), (5, INTER_FRAME));
        assert_eq!(h.refresh_frame_flags, 0);
        p.finish_frame(&h);
        assert_eq!(p.refs[0], Av1RefState::default());
        // ... of slot 2 (a key frame): loaded into all eight slots.
        let h = p.parse_frame_header(&[0b1010_0000], 0, 0).unwrap();
        assert_eq!((h.frame_type, h.refresh_frame_flags), (KEY_FRAME, 0xff));
        assert_eq!((h.frame_width, h.frame_height), (64, 48));
        p.finish_frame(&h);
        assert!(p
            .refs
            .iter()
            .all(|r| r.order_hint == 9 && r.frame_height == 48));
        // An empty slot cannot be shown.
        p.reset();
        assert!(p.parse_frame_header(&[0b1010_0000], 0, 0).is_err());
    }

    #[test]
    fn short_reference_signaling_picks_slots_by_order_hint() {
        let mut p = Av1Parser::new();
        p.set_sequence_header(&write_sequence_header(false, false))
            .unwrap();
        let hints = [10u32, 12, 14, 16, 20, 22, 9, 18];
        for (slot, &hint) in p.refs.iter_mut().zip(&hints) {
            slot.valid = true;
            slot.order_hint = hint;
        }
        let seq = p.seq.clone().unwrap();
        let h = Av1FrameHeader {
            order_hint: 17,
            ..Default::default()
        };
        // LAST = slot 3 (16), GOLDEN = slot 0 (10).
        let idx = p.set_frame_refs(&seq, &h, 3, 0).unwrap();
        // ALTREF: latest backward (22, slot 5); BWDREF: earliest backward
        // (18, slot 7); ALTREF2: next earliest backward (20, slot 4);
        // LAST2 / LAST3: latest remaining forward (14 slot 2, 12 slot 1).
        assert_eq!(idx, [3, 2, 1, 0, 7, 4, 5]);
        // LAST in the future is an error.
        assert!(p.set_frame_refs(&seq, &h, 5, 0).is_err());
        assert_eq!(Av1Parser::relative_dist(&seq, 1, 127), 2);
        assert_eq!(Av1Parser::relative_dist(&seq, 127, 1), -2);
    }

    #[test]
    fn non_symmetric_and_subexp_codes() {
        // ns(5): w = 3, m = 3; values 0..3 use 2 bits, 3 and 4 use 3.
        let mut w = BitWriter::new();
        w.u(2, 0).u(2, 2).u(3, 0b110).u(3, 0b111);
        let bytes = w.trailing();
        let mut r = BitReader::new(&bytes);
        let got: Vec<u32> = (0..4).map(|_| read_ns(&mut r, 5).unwrap()).collect();
        assert_eq!(got, [0, 2, 3, 4]);
        assert_eq!(read_ns(&mut BitReader::new(&[]), 1).unwrap(), 0);
        let mut r = BitReader::new(&[0b1111_1110, 0b0000_0001]);
        assert_eq!(read_su(&mut r, 7).unwrap(), -1);
        assert_eq!(read_su(&mut r, 9).unwrap(), 1);
        assert_eq!(inverse_recenter(5, 12), 12);
        assert_eq!(inverse_recenter(5, 3), 3);
        assert_eq!(inverse_recenter(5, 4), 7);
        // decode_subexp(numSyms = 4096): subexp_more_bits = 0, 3 bits.
        let mut w = BitWriter::new();
        w.f(false).u(3, 5);
        let bytes = w.trailing();
        assert_eq!(decode_subexp(&mut BitReader::new(&bytes), 4096).unwrap(), 5);
        // One "more" bit then b2 = 3 bits: mk = 8.
        let mut w = BitWriter::new();
        w.f(true).f(false).u(3, 2);
        let bytes = w.trailing();
        assert_eq!(
            decode_subexp(&mut BitReader::new(&bytes), 4096).unwrap(),
            10
        );
        assert_eq!(read_uvlc(&mut BitReader::new(&[0b0010_1000])).unwrap(), 4);
    }

    #[test]
    fn global_motion_parameter_from_libaom() {
        // Bits FFmpeg traced for a libaom rot-zoom model (LAST_FRAME, from
        // identity): translation gm_params[1][0] coded as 6 "more" bits and
        // 8 bits 156 (symbol 412), rot-zoom gm_params[1][2] as 10 "more" bits
        // and ns(4097) = 3129 (symbol 7225).
        let mut w = BitWriter::new();
        w.u(7, 0b1111110).u(8, 156);
        let bytes = w.trailing();
        let mut r = BitReader::new(&bytes);
        assert_eq!(
            decode_signed_subexp_with_ref(&mut r, -4096, 4097, 0).unwrap(),
            206
        );
        let mut w = BitWriter::new();
        w.u(10, 0b11_1111_1111).u(12, 3129);
        let bytes = w.trailing();
        let mut r = BitReader::new(&bytes);
        assert_eq!(
            decode_subexp(&mut BitReader::new(&bytes), 8193).unwrap(),
            7225
        );
        let v = decode_signed_subexp_with_ref(&mut r, -4096, 4097, 0).unwrap();
        // 7225 recentered around 4096 is odd: 4096 - 3613 = 483, minus 4096.
        assert_eq!(v, 483 - 4096);
    }

    #[test]
    fn shear_validity() {
        assert!(shear_params_valid(&IDENTITY_GM));
        assert_eq!(div_lut(0), 16384);
        assert_eq!(div_lut(1), 16320);
        assert_eq!(div_lut(256), 8192);
        // A mild rotation-zoom is valid, an extreme shear is not.
        assert!(shear_params_valid(&[0, 0, 66000, 1000, -1000, 66000]));
        assert!(!shear_params_valid(&[0, 0, 65536, 30000, 0, 65536]));
        assert!(!shear_params_valid(&[0, 0, 0, 0, 0, 65536]));
    }

    // ---- Cross-check with FFmpeg's AV1 header parser on libaom streams.

    fn have_libaom() -> bool {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-h", "encoder=libaom-av1"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libaom-av1"))
    }

    /// One frame header as FFmpeg's `trace_headers` prints it.
    struct TracedHeader {
        fields: HashMap<String, i64>,
        /// Bit position of the first field (= OBU header length * 8).
        start_bits: usize,
        /// Bit position after the last field (including byte alignment).
        end_bits: usize,
    }

    fn trace_frame_headers(path: &std::path::Path) -> Vec<TracedHeader> {
        let out = Command::new("ffmpeg")
            .args(["-hide_banner", "-i"])
            .arg(path)
            .args(["-c", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"])
            .output()
            .expect("run ffmpeg");
        let text = String::from_utf8_lossy(&out.stderr);
        let mut headers = Vec::new();
        let mut current: Option<TracedHeader> = None;
        for line in text.lines() {
            let Some(rest) = line.split_once("] ").map(|(_, r)| r) else {
                continue;
            };
            let tokens: Vec<&str> = rest.split_whitespace().collect();
            if tokens.len() == 5 && tokens[3] == "=" {
                if let (Some(h), Ok(pos), Ok(value)) = (
                    current.as_mut(),
                    tokens[0].parse::<usize>(),
                    tokens[4].parse::<i64>(),
                ) {
                    if h.fields.is_empty() {
                        h.start_bits = pos;
                    }
                    h.end_bits = pos + tokens[2].len();
                    h.fields.entry(tokens[1].to_string()).or_insert(value);
                }
                continue;
            }
            if tokens.len() == 4 && tokens[2] == "=" {
                // A derived value (`gm_params[r][i] = v`): no bits of its own.
                if let (Some(h), Ok(value)) = (current.as_mut(), tokens[3].parse::<i64>()) {
                    h.fields.entry(tokens[1].to_string()).or_insert(value);
                }
                continue;
            }
            if let Some(h) = current.take() {
                headers.push(h);
            }
            if rest.trim() == "Frame Header" {
                current = Some(TracedHeader {
                    fields: HashMap::new(),
                    start_bits: 0,
                    end_bits: 0,
                });
            }
        }
        headers.extend(current);
        headers
    }

    /// The fields of `h` under FFmpeg's names, where the syntax element was
    /// coded.
    fn named_fields(h: &Av1FrameHeader) -> Vec<(String, i64)> {
        let mut v: Vec<(String, i64)> = Vec::new();
        let mut put = |n: &str, x: i64| v.push((n.to_string(), x));
        put("show_existing_frame", h.show_existing_frame as i64);
        if h.show_existing_frame {
            put("frame_to_show_map_idx", h.frame_to_show_map_idx.into());
            return v;
        }
        put("frame_type", h.frame_type.into());
        put("show_frame", h.show_frame as i64);
        if !h.show_frame {
            put("showable_frame", h.showable_frame as i64);
        }
        put("error_resilient_mode", h.error_resilient_mode as i64);
        put("disable_cdf_update", h.disable_cdf_update as i64);
        put(
            "allow_screen_content_tools",
            h.allow_screen_content_tools as i64,
        );
        if !h.is_intra() {
            put("force_integer_mv", h.force_integer_mv as i64);
        }
        put(
            "frame_size_override_flag",
            h.frame_size_override_flag as i64,
        );
        put("order_hint", h.order_hint.into());
        if !h.is_intra() && !h.error_resilient_mode {
            put("primary_ref_frame", h.primary_ref_frame.into());
        }
        put("refresh_frame_flags", h.refresh_frame_flags.into());
        if !h.is_intra() {
            put(
                "frame_refs_short_signaling",
                h.frame_refs_short_signaling as i64,
            );
            for (i, &r) in h.ref_frame_idx.iter().enumerate() {
                put(&format!("ref_frame_idx[{i}]"), r.into());
            }
            if !h.force_integer_mv {
                put("allow_high_precision_mv", h.allow_high_precision_mv as i64);
            }
            put(
                "is_filter_switchable",
                (h.interpolation_filter == INTERP_SWITCHABLE) as i64,
            );
            if h.interpolation_filter != INTERP_SWITCHABLE {
                put("interpolation_filter", h.interpolation_filter.into());
            }
            put(
                "is_motion_mode_switchable",
                h.is_motion_mode_switchable as i64,
            );
            put("reference_select", h.reference_select as i64);
            // FFmpeg's `gm_params` lines print the raw decode_subexp()
            // symbol, not the parameter: only the header length checks
            // their bits.
            for (rf, &ty) in h
                .gm_type
                .iter()
                .enumerate()
                .take(ALTREF_FRAME + 1)
                .skip(LAST_FRAME)
            {
                put(&format!("is_global[{rf}]"), (ty != GM_IDENTITY) as i64);
            }
        }
        put(
            "disable_frame_end_update_cdf",
            h.disable_frame_end_update_cdf as i64,
        );
        let t = &h.tile_info;
        put(
            "uniform_tile_spacing_flag",
            t.uniform_tile_spacing_flag as i64,
        );
        if t.uniform_tile_spacing_flag {
            put("tile_cols_log2", t.tile_cols_log2.into());
            put("tile_rows_log2", t.tile_rows_log2.into());
        }
        if t.tile_cols_log2 + t.tile_rows_log2 > 0 {
            put("context_update_tile_id", t.context_update_tile_id.into());
            put("tile_size_bytes_minus1", t.tile_size_bytes as i64 - 1);
        }
        put("base_q_idx", h.quant.base_q_idx.into());
        put("using_qmatrix", h.quant.using_qmatrix as i64);
        let s = &h.segmentation;
        put("segmentation_enabled", s.enabled as i64);
        if s.enabled && h.primary_ref_frame != PRIMARY_REF_NONE {
            put("segmentation_update_map", s.update_map as i64);
            put("segmentation_update_data", s.update_data as i64);
        }
        if s.enabled && s.update_data {
            for i in 0..MAX_SEGMENTS {
                for j in 0..SEG_LVL_MAX {
                    put(
                        &format!("feature_enabled[{i}][{j}]"),
                        s.feature_enabled[i][j] as i64,
                    );
                    if s.feature_enabled[i][j] && SEGMENTATION_FEATURE_BITS[j] > 0 {
                        put(
                            &format!("feature_value[{i}][{j}]"),
                            s.feature_data[i][j].into(),
                        );
                    }
                }
            }
        }
        if h.quant.base_q_idx > 0 {
            put("delta_q_present", h.delta_q_present as i64);
        }
        if h.delta_q_present {
            put("delta_q_res", h.delta_q_res.into());
            put("delta_lf_present", h.delta_lf_present as i64);
        }
        if !h.coded_lossless && !h.allow_intrabc {
            let lf = &h.loop_filter;
            put("loop_filter_level[0]", lf.level[0].into());
            put("loop_filter_level[1]", lf.level[1].into());
            if lf.level[0] != 0 || lf.level[1] != 0 {
                put("loop_filter_level[2]", lf.level[2].into());
                put("loop_filter_level[3]", lf.level[3].into());
            }
            put("loop_filter_sharpness", lf.sharpness.into());
            put("loop_filter_delta_enabled", lf.delta_enabled as i64);
            if lf.delta_enabled {
                put("loop_filter_delta_update", lf.delta_update as i64);
            }
            let c = &h.cdef;
            put("cdef_bits", c.bits.into());
            for i in 0..(1usize << c.bits) {
                put(
                    &format!("cdef_y_pri_strength[{i}]"),
                    c.y_pri_strength[i].into(),
                );
                put(
                    &format!("cdef_y_sec_strength[{i}]"),
                    c.y_sec_strength[i].into(),
                );
                put(
                    &format!("cdef_uv_pri_strength[{i}]"),
                    c.uv_pri_strength[i].into(),
                );
                put(
                    &format!("cdef_uv_sec_strength[{i}]"),
                    c.uv_sec_strength[i].into(),
                );
            }
        }
        put("tx_mode", h.tx_mode.into());
        if h.skip_mode_present {
            put("skip_mode_present", 1);
        }
        put("reduced_tx_set", h.reduced_tx_set as i64);
        let g = &h.film_grain;
        if g.apply_grain {
            put("grain_seed", g.grain_seed.into());
            if g.update_grain {
                put("num_y_points", g.num_y_points.into());
                put("num_cb_points", g.num_cb_points.into());
                put("num_cr_points", g.num_cr_points.into());
                put("ar_coeff_lag", g.ar_coeff_lag.into());
                put("cb_offset", g.cb_offset.into());
                put("cr_offset", g.cr_offset.into());
                put("overlap_flag", g.overlap_flag as i64);
                put(
                    "clip_to_restricted_range",
                    g.clip_to_restricted_range as i64,
                );
                for (i, &v) in g.point_y_value[..g.num_y_points as usize]
                    .iter()
                    .enumerate()
                {
                    put(&format!("point_y_value[{i}]"), v.into());
                }
                put(
                    "ar_coeffs_cr_plus_128[0]",
                    g.ar_coeffs_cr_plus_128[0].into(),
                );
            }
        }
        v
    }

    /// Encode with libaom, parse every frame header and compare with
    /// FFmpeg's parse: the header length (bit-exact end of the uncompressed
    /// header) and every field both sides name.
    fn check_against_ffmpeg(label: &str, size: &str, pix_fmt: &str, args: &[&str]) {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("veylo-av1-{}-{label}.obu", std::process::id()));
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("testsrc2=size={size}:rate=30"))
            .args(["-t", "0.8", "-pix_fmt", pix_fmt, "-c:v", "libaom-av1"])
            .args(["-cpu-used", "8", "-b:v", "250k", "-g", "12"])
            .args(args)
            .args(["-f", "obu"])
            .arg(&path)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "{label}: libaom encode failed");
        let data = std::fs::read(&path).unwrap();
        let traced = trace_frame_headers(&path);
        let _ = std::fs::remove_file(&path);

        let mut parser = Av1Parser::new();
        let mut checked = 0;
        let mut total_compared = 0;
        let mut global = 0;
        let mut tiles = 0;
        let mut pending: Option<Av1FrameHeader> = None;
        let mut disposable_frames = 0usize;
        for obu in split_obus(&data).unwrap() {
            match obu.obu_type {
                OBU_SEQUENCE_HEADER => {
                    parser.set_sequence_header(obu.payload).unwrap();
                }
                OBU_FRAME_HEADER | OBU_FRAME => {
                    let h = parser
                        .parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id)
                        .unwrap_or_else(|e| panic!("{label}: frame header {checked}: {e}"));
                    // The state-free prefix reader agrees with the full
                    // parser wherever it answers.
                    let seq = parser.seq.as_ref().unwrap();
                    let quick = frame_header_refresh_flags(
                        seq,
                        obu.payload,
                        obu.temporal_id,
                        obu.spatial_id,
                    );
                    let expect = if seq.reduced_still_picture_header {
                        Some(0xff)
                    } else {
                        (!h.show_existing_frame && !h.error_resilient_mode)
                            .then_some(h.refresh_frame_flags)
                    };
                    assert_eq!(
                        quick, expect,
                        "{label}: frame header {checked}: refresh flags"
                    );
                    if quick == Some(0) {
                        disposable_frames += 1;
                    }
                    let t = traced
                        .get(checked)
                        .unwrap_or_else(|| panic!("{label}: FFmpeg saw fewer frame headers"));
                    // Inferred elements are not printed: compare what was coded.
                    let mut compared = 0;
                    for (name, value) in named_fields(&h) {
                        if let Some(&want) = t.fields.get(&name) {
                            assert_eq!(value, want, "{label}: frame header {checked}: {name}");
                            compared += 1;
                        }
                    }
                    let required: &[&str] = if h.show_existing_frame {
                        &["show_existing_frame", "frame_to_show_map_idx"]
                    } else {
                        &[
                            "frame_type",
                            "show_frame",
                            "base_q_idx",
                            "tx_mode",
                            "reduced_tx_set",
                        ]
                    };
                    for name in required {
                        assert!(
                            t.fields.contains_key(*name),
                            "{label}: frame header {checked}: FFmpeg has no {name}"
                        );
                    }
                    assert!(compared >= required.len());
                    total_compared += compared;
                    global += h.gm_type.iter().filter(|&&t| t != GM_IDENTITY).count();
                    if obu.obu_type == OBU_FRAME {
                        let obu_header_bytes = t.start_bits / 8;
                        assert_eq!(
                            h.header_bytes,
                            t.end_bits.div_ceil(8) - obu_header_bytes,
                            "{label}: frame header {checked} length"
                        );
                        let group = Av1TileGroup::parse(&obu.payload[h.header_bytes..], &h)
                            .unwrap_or_else(|e| panic!("{label}: tile group: {e}"));
                        assert!(group.is_last(&h));
                        let end = group.tiles.last().map(|t| t.offset + t.size);
                        assert_eq!(end, Some(obu.payload.len() - h.header_bytes));
                        tiles += group.tiles.len();
                        parser.finish_frame(&h);
                    } else if h.show_existing_frame {
                        parser.finish_frame(&h);
                    } else {
                        pending = Some(h);
                    }
                    checked += 1;
                }
                OBU_TILE_GROUP => {
                    let h = pending.as_ref().expect("tile group without header");
                    let group = Av1TileGroup::parse(obu.payload, h).unwrap();
                    tiles += group.tiles.len();
                    if group.is_last(h) {
                        parser.finish_frame(h);
                        pending = None;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(checked, traced.len(), "{label}: frame header count");
        eprintln!(
            "{label}: {checked} frame headers ({total_compared} fields, {global} global motion \
             models), {tiles} tiles match FFmpeg; {disposable_frames} refresh no slot"
        );
        if label == "global-motion" && global == 0 {
            // Older libaom (FFmpeg 6.1 on Ubuntu 24.04) codes no global motion
            // for this clip: the header fields still matched FFmpeg above.
            eprintln!("{label}: the encoder coded no global motion; models not checked");
        }
        assert!(checked > 10);
    }

    #[test]
    fn frame_headers_match_ffmpeg_on_libaom_streams() {
        if !have_libaom() {
            eprintln!("skipping AV1 cross-check: ffmpeg with libaom-av1 not found");
            return;
        }
        // Alt-ref (hidden frames, show_existing_frame), 2x2 tiles, 10-bit,
        // film grain with reused parameters.
        check_against_ffmpeg(
            "tiles-grain-10bit",
            "352x288",
            "yuv420p10le",
            &["-tiles", "2x2", "-denoise-noise-level", "20"],
        );
        // 128x128 superblocks, restoration, segmentation with delta q,
        // global motion and the film grain test vectors.
        check_against_ffmpeg(
            "sb128-seg-gm",
            "640x360",
            "yuv420p",
            &[
                "-aom-params",
                "sb-size=128:enable-restoration=1:aq-mode=1:deltaq-mode=1:\
                 enable-global-motion=1:film-grain-test=1",
            ],
        );
        // A zooming picture: global motion (rot-zoom / affine parameters
        // coded against the primary reference's) and warped motion.
        check_against_ffmpeg(
            "global-motion",
            "640x360",
            "yuv420p",
            &[
                "-vf",
                "zoompan=z='1+0.01*on':d=1:s=640x360:fps=30",
                "-aom-params",
                "enable-global-motion=1:enable-warped-motion=1",
            ],
        );
        // Error resilience without lag, 4x2 tiles, restoration.
        check_against_ffmpeg(
            "error-resilient",
            "1280x720",
            "yuv420p",
            &[
                "-lag-in-frames",
                "0",
                "-tiles",
                "4x2",
                "-aom-params",
                "error-resilient=1:enable-restoration=1",
            ],
        );
        // No order hints, cyclic refresh segmentation, no CDEF, screen
        // content tools with intra block copy.
        check_against_ffmpeg(
            "no-order-hint-screen",
            "352x288",
            "yuv420p",
            &[
                "-aom-params",
                "enable-order-hint=0:aq-mode=3:enable-cdef=0:reduced-tx-type-set=1:\
                 tune-content=screen:enable-intrabc=1",
            ],
        );
    }
    /// A temporal unit: delimiter, a full-featured sequence header, a
    /// metadata OBU and a key frame header.
    fn sample_temporal_unit() -> Vec<u8> {
        let mut tu = Vec::new();
        write_obu(OBU_TEMPORAL_DELIMITER, None, &[], &mut tu);
        write_obu(
            OBU_SEQUENCE_HEADER,
            None,
            &write_sequence_header(false, true),
            &mut tu,
        );
        let mut mdcv = Vec::new();
        write_leb128(METADATA_TYPE_HDR_MDCV, &mut mdcv);
        mdcv.extend_from_slice(&[0x40; 24]);
        write_obu(OBU_METADATA, None, &mdcv, &mut tu);
        write_obu(
            OBU_FRAME_HEADER,
            Some((1, 0)),
            &write_still_key_frame_header(),
            &mut tu,
        );
        tu
    }

    #[test]
    fn damaged_headers_and_obus_do_not_panic() {
        // Whole temporal units, as a demuxer hands them over.
        crate::robust::hammer("av1 temporal unit", &sample_temporal_unit(), |b| {
            let Ok(obus) = split_obus(&b) else {
                return false;
            };
            let _ = temporal_unit_is_disposable(
                &Av1SequenceHeader::parse(&write_sequence_header(false, true)).unwrap(),
                &b,
            );
            let mut parser = Av1Parser::new();
            for obu in obus {
                match obu.obu_type {
                    OBU_SEQUENCE_HEADER => {
                        let _ = parser.set_sequence_header(obu.payload);
                    }
                    OBU_FRAME_HEADER | OBU_FRAME => {
                        if let Ok(h) =
                            parser.parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id)
                        {
                            let _ = Av1TileGroup::parse(obu.payload, &h);
                            parser.finish_frame(&h);
                        }
                    }
                    OBU_METADATA => {
                        let _ = parse_metadata_hdr(obu.payload);
                        let _ = parse_metadata_dynamic_hdr(obu.payload);
                    }
                    _ => {}
                }
            }
            true
        });
        for (what, reduced, grain) in [
            ("av1 reduced sequence header", true, false),
            ("av1 full sequence header", false, true),
        ] {
            crate::robust::hammer(what, &write_sequence_header(reduced, grain), |b| {
                let Ok(seq) = Av1SequenceHeader::parse(&b) else {
                    return false;
                };
                let _ = (seq.max_width(), seq.max_height(), seq.color.color_signal());
                true
            });
        }
        crate::robust::hammer(
            "av1 key frame header",
            &write_still_key_frame_header(),
            |b| {
                let mut p = still_parser();
                let Ok(h) = p.parse_frame_header(&b, 0, 0) else {
                    return false;
                };
                let _ = Av1TileGroup::parse(&b, &h);
                p.finish_frame(&h);
                // A second frame header against the state the first left.
                let _ = p.parse_frame_header(&b, 0, 0);
                true
            },
        );
        let mut dynamic = Vec::new();
        write_leb128(METADATA_TYPE_ITUT_T35, &mut dynamic);
        dynamic.extend_from_slice(&[0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04, 0x01]);
        dynamic.extend_from_slice(&[0x20; 40]);
        crate::robust::hammer("av1 metadata", &dynamic, |b| {
            let _ = parse_metadata_hdr(&b);
            let _ = parse_metadata_dynamic_hdr(&b);
            true
        });
    }

    /// What a message says of the picture it comes with goes with it.
    #[test]
    fn metadata_of_one_picture_lets_a_seek_skip_it() {
        let seq = Av1SequenceHeader::parse(&write_sequence_header(false, true)).unwrap();
        let unit = |refresh: u64, metadata: Option<&[u8]>| {
            let mut w = BitWriter::new();
            // An inter frame that is shown, not error resilient.
            w.f(false)
                .u(2, 1)
                .f(true)
                .f(false)
                .f(false)
                .f(false)
                .f(false);
            w.u(7, 3).u(3, 0).f(false).u(8, refresh);
            let mut unit = Vec::new();
            write_obu(OBU_TEMPORAL_DELIMITER, None, &[], &mut unit);
            if let Some(metadata) = metadata {
                write_obu(OBU_METADATA, None, metadata, &mut unit);
            }
            write_obu(OBU_FRAME, None, &w.trailing(), &mut unit);
            unit
        };
        let t35 = [4, 0xb5, 0, 0x3c, 0, 1, 4, 0, 0x80];
        assert!(temporal_unit_is_disposable(&seq, &unit(0, None)));
        assert!(temporal_unit_is_disposable(&seq, &unit(0, Some(&t35))));
        assert!(temporal_unit_is_disposable(
            &seq,
            &unit(0, Some(&[5, 0, 0x80]))
        ));
        // What holds on, and a picture others are made from.
        for lasting in [&[1, 3, 0x20, 0, 100][..], &[2, 0], &[3, 0], &[]] {
            assert!(!temporal_unit_is_disposable(&seq, &unit(0, Some(lasting))));
        }
        assert!(!temporal_unit_is_disposable(&seq, &unit(1, Some(&t35))));
    }

    #[test]
    fn spatial_layers_of_the_operating_point() {
        let mut seq = Av1SequenceHeader::parse(&write_sequence_header(false, true)).unwrap();
        for (idc, layers) in [(0x103, 1), (0x301, 2), (0x703, 3), (0, 1)] {
            seq.operating_points[0].idc = idc;
            assert_eq!(seq.spatial_layers(), layers, "{idc:#x}");
        }
        seq.operating_points.clear();
        assert_eq!(seq.spatial_layers(), 1);
    }
}
