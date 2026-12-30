//! H.265 / HEVC syntax parsers (ITU-T H.265 clause 7): the two-byte NAL
//! unit header, the ISO 14496-15 `hvcC` record, video / sequence / picture
//! parameter sets (with VUI, HRD, short-term reference picture sets and
//! scaling lists) and slice segment headers. All parsers take an RBSP
//! *without* the two-byte NAL header (see [`ParsedNal`]).

use std::borrow::Cow;
use veylo_base::log;

use super::{BitReader, ColorSignal};
use crate::{ColorRange, ColorSpace, HdrMetadata, PlayerError, Result, TransferFunction};

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

// NAL unit types (Table 7-1).
pub const NAL_TRAIL_N: u8 = 0;
pub const NAL_TRAIL_R: u8 = 1;
pub const NAL_TSA_N: u8 = 2;
pub const NAL_TSA_R: u8 = 3;
pub const NAL_STSA_N: u8 = 4;
pub const NAL_STSA_R: u8 = 5;
pub const NAL_RADL_N: u8 = 6;
pub const NAL_RADL_R: u8 = 7;
pub const NAL_RASL_N: u8 = 8;
pub const NAL_RASL_R: u8 = 9;
pub const NAL_BLA_W_LP: u8 = 16;
pub const NAL_BLA_W_RADL: u8 = 17;
pub const NAL_BLA_N_LP: u8 = 18;
pub const NAL_IDR_W_RADL: u8 = 19;
pub const NAL_IDR_N_LP: u8 = 20;
pub const NAL_CRA_NUT: u8 = 21;
pub const NAL_RSV_IRAP_23: u8 = 23;
pub const NAL_VPS: u8 = 32;
pub const NAL_SPS: u8 = 33;
pub const NAL_PPS: u8 = 34;
pub const NAL_AUD: u8 = 35;
pub const NAL_EOS: u8 = 36;
pub const NAL_EOB: u8 = 37;
pub const NAL_FD: u8 = 38;
pub const NAL_PREFIX_SEI: u8 = 39;
pub const NAL_SUFFIX_SEI: u8 = 40;
/// Unspecified NAL type 62 (`UNSPEC62`), used by Dolby Vision RPU.
pub const NAL_UNSPEC62: u8 = 62;

/// Intra random access point picture (BLA, IDR, CRA or reserved IRAP).
pub fn is_irap(nal_unit_type: u8) -> bool {
    (NAL_BLA_W_LP..=NAL_RSV_IRAP_23).contains(&nal_unit_type)
}

pub fn is_idr(nal_unit_type: u8) -> bool {
    matches!(nal_unit_type, NAL_IDR_W_RADL | NAL_IDR_N_LP)
}

pub fn is_bla(nal_unit_type: u8) -> bool {
    (NAL_BLA_W_LP..=NAL_BLA_N_LP).contains(&nal_unit_type)
}

pub fn is_cra(nal_unit_type: u8) -> bool {
    nal_unit_type == NAL_CRA_NUT
}

pub fn is_rasl(nal_unit_type: u8) -> bool {
    matches!(nal_unit_type, NAL_RASL_N | NAL_RASL_R)
}

pub fn is_radl(nal_unit_type: u8) -> bool {
    matches!(nal_unit_type, NAL_RADL_N | NAL_RADL_R)
}

/// A coded slice segment this decoder handles (non-reserved VCL type).
pub fn is_slice(nal_unit_type: u8) -> bool {
    nal_unit_type <= NAL_RASL_R || (NAL_BLA_W_LP..=NAL_CRA_NUT).contains(&nal_unit_type)
}

/// Sub-layer non-reference picture (`*_N` types, 7.4.2.2).
pub fn is_sub_layer_non_ref(nal_unit_type: u8) -> bool {
    nal_unit_type <= 14 && nal_unit_type.is_multiple_of(2)
}

/// HEVC two-byte NAL unit header (7.3.1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcNalHeader {
    pub nal_unit_type: u8,
    pub nuh_layer_id: u8,
    pub nuh_temporal_id_plus1: u8,
}

impl HevcNalHeader {
    pub fn parse(nal: &[u8]) -> Result<Self> {
        if nal.len() < 2 {
            return Err(err("HEVC NAL unit shorter than its 2-byte header"));
        }
        if nal[0] & 0x80 != 0 {
            return Err(err("NAL forbidden_zero_bit is set"));
        }
        let nuh_temporal_id_plus1 = nal[1] & 0x07;
        if nuh_temporal_id_plus1 == 0 {
            return Err(err("nuh_temporal_id_plus1 is 0"));
        }
        Ok(Self {
            nal_unit_type: (nal[0] >> 1) & 0x3f,
            nuh_layer_id: ((nal[0] & 1) << 5) | (nal[1] >> 3),
            nuh_temporal_id_plus1,
        })
    }

    /// `TemporalId`.
    pub fn temporal_id(&self) -> u8 {
        self.nuh_temporal_id_plus1 - 1
    }

    /// Serialise back to the two header bytes.
    pub fn to_bytes(&self) -> [u8; 2] {
        [
            (self.nal_unit_type << 1) | (self.nuh_layer_id >> 5),
            (self.nuh_layer_id << 3) | self.nuh_temporal_id_plus1,
        ]
    }
}

/// Static HDR metadata of a prefix / suffix SEI NAL unit (`raw`: the two
/// header bytes + EBSP): its `mastering_display_colour_volume` (137) and
/// `content_light_level_info` (144) messages. `None` for other NAL types
/// and for SEI units carrying neither message.
pub fn sei_hdr_metadata(raw: &[u8]) -> Option<HdrMetadata> {
    let header = HevcNalHeader::parse(raw).ok()?;
    if !matches!(header.nal_unit_type, NAL_PREFIX_SEI | NAL_SUFFIX_SEI) {
        return None;
    }
    let hdr = super::sei_hdr_metadata_from_ebsp(&raw[2..]);
    (hdr != HdrMetadata::default()).then_some(hdr)
}

/// True when `raw` is a valid HEVC NAL unit of type 62 (`UNSPEC62`, Dolby Vision RPU).
pub fn is_dolby_vision_rpu_nal(raw: &[u8]) -> bool {
    HevcNalHeader::parse(raw).is_ok_and(|header| header.nal_unit_type == NAL_UNSPEC62)
}

/// Dynamic HDR metadata (HDR10+ / Dolby Vision marker) of a prefix/suffix SEI
/// NAL unit or an HEVC `UNSPEC62` Dolby Vision RPU NAL unit (`raw`: 2-byte
/// header + payload).
pub fn sei_dynamic_hdr_metadata(raw: &[u8]) -> Option<super::DynamicHdrMetadata> {
    let header = HevcNalHeader::parse(raw).ok()?;
    match header.nal_unit_type {
        NAL_UNSPEC62 => Some(super::DynamicHdrMetadata::DolbyVision(
            super::DolbyVisionRpuMarker {
                source: super::DolbyVisionRpuSource::HevcUnspec62,
                payload_len: raw.len().saturating_sub(2),
            },
        )),
        NAL_PREFIX_SEI | NAL_SUFFIX_SEI => super::sei_dynamic_hdr_metadata_from_ebsp(&raw[2..]),
        _ => None,
    }
}

/// An SEI NAL unit (`raw`: 2-byte header + EBSP) without its HDR10+ messages:
/// as it is when it has none, `None` when it has nothing else. Every other NAL
/// unit is left alone.
pub fn without_hdr10_plus(raw: &[u8]) -> Option<Cow<'_, [u8]>> {
    let sei = HevcNalHeader::parse(raw)
        .is_ok_and(|h| matches!(h.nal_unit_type, NAL_PREFIX_SEI | NAL_SUFFIX_SEI));
    if !sei || !super::sei_may_carry_dynamic_hdr(&raw[2..]) {
        return Some(Cow::Borrowed(raw));
    }
    match super::sei_without_hdr10_plus(&super::rbsp_from_ebsp(&raw[2..])) {
        super::SeiRest::All => Some(Cow::Borrowed(raw)),
        super::SeiRest::Nothing => None,
        super::SeiRest::Some(rbsp) => {
            let mut nal = raw[..2].to_vec();
            super::ebsp_from_rbsp(&rbsp, &mut nal);
            Some(Cow::Owned(nal))
        }
    }
}

/// An HEVC NAL unit split into header and RBSP payload.
#[derive(Debug, Clone)]
pub struct ParsedNal<'a> {
    pub header: HevcNalHeader,
    /// The NAL unit as found in the stream (2 header bytes + EBSP).
    pub raw: &'a [u8],
    /// Payload after the header with emulation prevention removed.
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
    /// Enough for a slice segment header, which then never touches the
    /// slice data; a parse that runs out of bits must retry with
    /// [`Self::new`] (see [`Self::is_prefix`]).
    pub fn new_prefix(raw: &'a [u8], max_bytes: usize) -> Result<Self> {
        let header = HevcNalHeader::parse(raw)?;
        let end = raw.len().min(max_bytes.max(2));
        let (rbsp, removed_epb) = super::rbsp_from_ebsp_with_positions(&raw[2..end]);
        Ok(Self {
            header,
            raw,
            rbsp,
            removed_epb,
        })
    }

    /// Whether `rbsp` covers only a prefix of the NAL unit's payload.
    pub fn is_prefix(&self) -> bool {
        self.rbsp.len() + self.removed_epb.len() + 2 < self.raw.len()
    }

    /// Emulation-prevention bytes removed from the first `rbsp_bytes`
    /// bytes of the RBSP payload.
    pub fn epb_count_before(&self, rbsp_bytes: usize) -> usize {
        let mut raw_byte = rbsp_bytes;
        let mut count = 0;
        for &p in &self.removed_epb {
            if p < raw_byte {
                raw_byte += 1;
                count += 1;
            } else {
                break;
            }
        }
        count
    }
}

/// One `hvcC` NAL unit array.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HvccArray {
    pub array_completeness: bool,
    pub nal_unit_type: u8,
    /// NAL units including their two header bytes (EBSP form).
    pub nalus: Vec<Vec<u8>>,
}

/// ISO 14496-15 `HEVCDecoderConfigurationRecord` (the `hvcC` box payload).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HvccConfig {
    pub configuration_version: u8,
    pub general_profile_space: u8,
    pub general_tier_flag: bool,
    pub general_profile_idc: u8,
    pub general_profile_compatibility_flags: u32,
    /// 48-bit `general_constraint_indicator_flags`.
    pub general_constraint_indicator_flags: u64,
    pub general_level_idc: u8,
    pub min_spatial_segmentation_idc: u16,
    pub parallelism_type: u8,
    pub chroma_format_idc: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub avg_frame_rate: u16,
    pub constant_frame_rate: u8,
    pub num_temporal_layers: u8,
    pub temporal_id_nested: bool,
    pub nal_length_size: u8,
    /// Every array in record order (VPS/SPS/PPS/SEI ...).
    pub arrays: Vec<HvccArray>,
}

impl HvccConfig {
    pub const HEADER_LEN: usize = 23;

    pub fn parse(extra_data: &[u8]) -> Result<Self> {
        let d = extra_data;
        if d.len() < Self::HEADER_LEN {
            return Err(err("hvcC record too short"));
        }
        // Version 0 appears in files written by early muxers; the layout is the same.
        if d[0] > 1 {
            return Err(err(format!(
                "unsupported hvcC configurationVersion {}",
                d[0]
            )));
        }
        let nal_length_size = (d[21] & 0x03) + 1;
        if nal_length_size == 3 {
            return Err(err("hvcC lengthSizeMinusOne of 2 is not allowed"));
        }
        let num_arrays = d[22] as usize;
        let mut pos = Self::HEADER_LEN;
        let mut arrays = Vec::with_capacity(num_arrays);
        for _ in 0..num_arrays {
            if pos + 3 > d.len() {
                return Err(err("hvcC NAL array header truncated"));
            }
            let mut array = HvccArray {
                array_completeness: d[pos] & 0x80 != 0,
                nal_unit_type: d[pos] & 0x3f,
                nalus: Vec::new(),
            };
            let count = u16::from_be_bytes([d[pos + 1], d[pos + 2]]) as usize;
            pos += 3;
            for _ in 0..count {
                if pos + 2 > d.len() {
                    return Err(err("hvcC NAL unit length truncated"));
                }
                let len = u16::from_be_bytes([d[pos], d[pos + 1]]) as usize;
                pos += 2;
                if pos + len > d.len() {
                    return Err(err("hvcC NAL unit truncated"));
                }
                array.nalus.push(d[pos..pos + len].to_vec());
                pos += len;
            }
            arrays.push(array);
        }
        let constraint = d[6..12].iter().fold(0u64, |acc, &b| (acc << 8) | b as u64);
        Ok(Self {
            configuration_version: d[0],
            general_profile_space: d[1] >> 6,
            general_tier_flag: d[1] & 0x20 != 0,
            general_profile_idc: d[1] & 0x1f,
            general_profile_compatibility_flags: u32::from_be_bytes([d[2], d[3], d[4], d[5]]),
            general_constraint_indicator_flags: constraint,
            general_level_idc: d[12],
            min_spatial_segmentation_idc: u16::from_be_bytes([d[13], d[14]]) & 0x0fff,
            parallelism_type: d[15] & 0x03,
            chroma_format_idc: d[16] & 0x03,
            bit_depth_luma_minus8: d[17] & 0x07,
            bit_depth_chroma_minus8: d[18] & 0x07,
            avg_frame_rate: u16::from_be_bytes([d[19], d[20]]),
            constant_frame_rate: d[21] >> 6,
            num_temporal_layers: (d[21] >> 3) & 0x07,
            temporal_id_nested: d[21] & 0x04 != 0,
            nal_length_size,
            arrays,
        })
    }

    fn nalus_of(&self, nal_unit_type: u8) -> Vec<Vec<u8>> {
        self.arrays
            .iter()
            .filter(|a| a.nal_unit_type == nal_unit_type)
            .flat_map(|a| a.nalus.iter().cloned())
            .collect()
    }

    /// VPS NAL units (with NAL headers).
    pub fn vps(&self) -> Vec<Vec<u8>> {
        self.nalus_of(NAL_VPS)
    }

    /// SPS NAL units (with NAL headers).
    pub fn sps(&self) -> Vec<Vec<u8>> {
        self.nalus_of(NAL_SPS)
    }

    /// PPS NAL units (with NAL headers).
    pub fn pps(&self) -> Vec<Vec<u8>> {
        self.nalus_of(NAL_PPS)
    }

    /// Parameter sets in decoding order: VPS, then SPS, then PPS.
    pub fn parameter_sets(&self) -> Vec<Vec<u8>> {
        let mut v = self.vps();
        v.extend(self.sps());
        v.extend(self.pps());
        v
    }

    /// Build a record around parameter set NAL units; the profile fields
    /// are copied from the first SPS when it parses.
    pub fn from_parameter_sets(nal_length_size: u8, nalus: &[&[u8]]) -> Self {
        let mut cfg = Self {
            configuration_version: 1,
            nal_length_size,
            chroma_format_idc: 1,
            ..Default::default()
        };
        for &nal in nalus {
            let Ok(h) = HevcNalHeader::parse(nal) else {
                continue;
            };
            if h.nal_unit_type == NAL_SPS && !cfg.arrays.iter().any(|a| a.nal_unit_type == NAL_SPS)
            {
                if let Ok(sps) = Sps::parse(&super::rbsp_from_ebsp(&nal[2..])) {
                    let p = &sps.profile_tier_level;
                    cfg.general_profile_space = p.general_profile_space;
                    cfg.general_tier_flag = p.general_tier_flag;
                    cfg.general_profile_idc = p.general_profile_idc;
                    cfg.general_profile_compatibility_flags = p.general_profile_compatibility_flags;
                    cfg.general_level_idc = p.general_level_idc;
                    cfg.chroma_format_idc = sps.chroma_format_idc as u8;
                    cfg.bit_depth_luma_minus8 = sps.bit_depth_luma_minus8 as u8;
                    cfg.bit_depth_chroma_minus8 = sps.bit_depth_chroma_minus8 as u8;
                    cfg.num_temporal_layers = sps.sps_max_sub_layers_minus1 + 1;
                    cfg.temporal_id_nested = sps.sps_temporal_id_nesting_flag;
                }
            }
            match cfg
                .arrays
                .iter_mut()
                .find(|a| a.nal_unit_type == h.nal_unit_type)
            {
                Some(a) => a.nalus.push(nal.to_vec()),
                None => cfg.arrays.push(HvccArray {
                    array_completeness: true,
                    nal_unit_type: h.nal_unit_type,
                    nalus: vec![nal.to_vec()],
                }),
            }
        }
        cfg
    }

    /// Serialise back to an `hvcC` payload.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![
            self.configuration_version.max(1),
            (self.general_profile_space << 6)
                | ((self.general_tier_flag as u8) << 5)
                | (self.general_profile_idc & 0x1f),
        ];
        out.extend_from_slice(&self.general_profile_compatibility_flags.to_be_bytes());
        out.extend_from_slice(&self.general_constraint_indicator_flags.to_be_bytes()[2..]);
        out.push(self.general_level_idc);
        out.extend_from_slice(
            &(0xf000 | (self.min_spatial_segmentation_idc & 0x0fff)).to_be_bytes(),
        );
        out.push(0xfc | (self.parallelism_type & 3));
        out.push(0xfc | (self.chroma_format_idc & 3));
        out.push(0xf8 | (self.bit_depth_luma_minus8 & 7));
        out.push(0xf8 | (self.bit_depth_chroma_minus8 & 7));
        out.extend_from_slice(&self.avg_frame_rate.to_be_bytes());
        out.push(
            (self.constant_frame_rate << 6)
                | ((self.num_temporal_layers & 7) << 3)
                | ((self.temporal_id_nested as u8) << 2)
                | (self.nal_length_size.clamp(1, 4) - 1),
        );
        out.push(self.arrays.len() as u8);
        for a in &self.arrays {
            out.push(((a.array_completeness as u8) << 7) | (a.nal_unit_type & 0x3f));
            out.extend_from_slice(&(a.nalus.len() as u16).to_be_bytes());
            for n in &a.nalus {
                out.extend_from_slice(&(n.len() as u16).to_be_bytes());
                out.extend_from_slice(n);
            }
        }
        out
    }
}

/// Profile/tier/level of one sub-layer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubLayerPtl {
    pub profile_present_flag: bool,
    pub level_present_flag: bool,
    pub profile_space: u8,
    pub tier_flag: bool,
    pub profile_idc: u8,
    pub profile_compatibility_flags: u32,
    pub level_idc: u8,
}

/// `profile_tier_level()` (7.3.3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfileTierLevel {
    pub general_profile_space: u8,
    pub general_tier_flag: bool,
    pub general_profile_idc: u8,
    pub general_profile_compatibility_flags: u32,
    pub general_progressive_source_flag: bool,
    pub general_interlaced_source_flag: bool,
    pub general_non_packed_constraint_flag: bool,
    pub general_frame_only_constraint_flag: bool,
    pub general_level_idc: u8,
    pub sub_layers: Vec<SubLayerPtl>,
}

impl ProfileTierLevel {
    fn parse(r: &mut BitReader, profile_present: bool, max_sub_layers_minus1: u8) -> Result<Self> {
        let mut p = ProfileTierLevel::default();
        if profile_present {
            p.general_profile_space = r.read_bits(2)? as u8;
            p.general_tier_flag = r.read_flag()?;
            p.general_profile_idc = r.read_bits(5)? as u8;
            p.general_profile_compatibility_flags = r.read_bits(32)?;
            p.general_progressive_source_flag = r.read_flag()?;
            p.general_interlaced_source_flag = r.read_flag()?;
            p.general_non_packed_constraint_flag = r.read_flag()?;
            p.general_frame_only_constraint_flag = r.read_flag()?;
            r.skip_bits(43)?; // constraint / reserved flags
            r.skip_bits(1)?; // general_inbld_flag / reserved
        }
        p.general_level_idc = r.read_bits(8)? as u8;
        let n = max_sub_layers_minus1 as usize;
        p.sub_layers = vec![SubLayerPtl::default(); n];
        for s in p.sub_layers.iter_mut() {
            s.profile_present_flag = r.read_flag()?;
            s.level_present_flag = r.read_flag()?;
        }
        if n > 0 {
            r.skip_bits(2 * (8 - n))?; // reserved_zero_2bits
        }
        for s in p.sub_layers.iter_mut() {
            if s.profile_present_flag {
                s.profile_space = r.read_bits(2)? as u8;
                s.tier_flag = r.read_flag()?;
                s.profile_idc = r.read_bits(5)? as u8;
                s.profile_compatibility_flags = r.read_bits(32)?;
                r.skip_bits(4 + 43 + 1)?;
            }
            if s.level_present_flag {
                s.level_idc = r.read_bits(8)? as u8;
            }
        }
        Ok(p)
    }

    /// Main, Main 10 or Main Still Picture: to the decoders of those, whatever a parameter set has
    /// after its extension flag means nothing.
    fn knows_no_extensions(&self) -> bool {
        matches!(self.general_profile_idc, 1..=3)
    }

    /// True when the general profile (or its compatibility flag) is `idc`.
    pub fn is_profile(&self, idc: u8) -> bool {
        self.general_profile_idc == idc
            || (idc < 32 && self.general_profile_compatibility_flags & (1 << (31 - idc)) != 0)
    }
}

/// Skip `hrd_parameters()` (E.2.2).
fn parse_hrd(r: &mut BitReader, common_inf_present: bool, max_sub_layers_minus1: u8) -> Result<()> {
    let mut nal_hrd = false;
    let mut vcl_hrd = false;
    let mut sub_pic_hrd = false;
    if common_inf_present {
        nal_hrd = r.read_flag()?;
        vcl_hrd = r.read_flag()?;
        if nal_hrd || vcl_hrd {
            sub_pic_hrd = r.read_flag()?;
            if sub_pic_hrd {
                r.skip_bits(8 + 5 + 1 + 5)?;
            }
            r.skip_bits(4 + 4)?; // bit_rate_scale, cpb_size_scale
            if sub_pic_hrd {
                r.skip_bits(4)?; // cpb_size_du_scale
            }
            r.skip_bits(5 + 5 + 5)?;
        }
    }
    for _ in 0..=max_sub_layers_minus1 {
        let fixed_pic_rate_general = r.read_flag()?;
        let fixed_pic_rate_within_cvs = fixed_pic_rate_general || r.read_flag()?;
        let mut low_delay = false;
        if fixed_pic_rate_within_cvs {
            r.read_ue()?; // elemental_duration_in_tc_minus1
        } else {
            low_delay = r.read_flag()?;
        }
        let cpb_cnt = if low_delay { 1 } else { r.read_ue()? + 1 };
        if cpb_cnt > 32 {
            return Err(err("HRD cpb_cnt_minus1 out of range"));
        }
        for present in [nal_hrd, vcl_hrd] {
            if !present {
                continue;
            }
            for _ in 0..cpb_cnt {
                r.read_ue()?; // bit_rate_value_minus1
                r.read_ue()?; // cpb_size_value_minus1
                if sub_pic_hrd {
                    r.read_ue()?; // cpb_size_du_value_minus1
                    r.read_ue()?; // bit_rate_du_value_minus1
                }
                r.read_flag()?; // cbr_flag
            }
        }
    }
    Ok(())
}

/// Video parameter set (7.3.2.1), up to the timing / HRD information.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Vps {
    pub vps_video_parameter_set_id: u8,
    pub vps_base_layer_internal_flag: bool,
    pub vps_base_layer_available_flag: bool,
    pub vps_max_layers_minus1: u8,
    pub vps_max_sub_layers_minus1: u8,
    pub vps_temporal_id_nesting_flag: bool,
    pub profile_tier_level: ProfileTierLevel,
    pub vps_sub_layer_ordering_info_present_flag: bool,
    pub vps_max_dec_pic_buffering_minus1: Vec<u32>,
    pub vps_max_num_reorder_pics: Vec<u32>,
    pub vps_max_latency_increase_plus1: Vec<u32>,
    pub vps_max_layer_id: u8,
    pub vps_num_layer_sets_minus1: u32,
    pub vps_timing_info_present_flag: bool,
    pub vps_num_units_in_tick: u32,
    pub vps_time_scale: u32,
    pub vps_poc_proportional_to_timing_flag: bool,
    pub vps_num_ticks_poc_diff_one_minus1: u32,
    pub vps_num_hrd_parameters: u32,
}

impl Vps {
    pub fn parse(rbsp: &[u8]) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let mut v = Vps {
            vps_video_parameter_set_id: r.read_bits(4)? as u8,
            vps_base_layer_internal_flag: r.read_flag()?,
            vps_base_layer_available_flag: r.read_flag()?,
            vps_max_layers_minus1: r.read_bits(6)? as u8,
            vps_max_sub_layers_minus1: r.read_bits(3)? as u8,
            vps_temporal_id_nesting_flag: r.read_flag()?,
            ..Default::default()
        };
        if v.vps_max_sub_layers_minus1 > 6 {
            return Err(err("vps_max_sub_layers_minus1 out of range"));
        }
        r.skip_bits(16)?; // vps_reserved_0xffff_16bits
        v.profile_tier_level = ProfileTierLevel::parse(&mut r, true, v.vps_max_sub_layers_minus1)?;
        v.vps_sub_layer_ordering_info_present_flag = r.read_flag()?;
        let (dpb, reorder, latency) = parse_sub_layer_ordering(
            &mut r,
            v.vps_sub_layer_ordering_info_present_flag,
            v.vps_max_sub_layers_minus1,
        )?;
        v.vps_max_dec_pic_buffering_minus1 = dpb;
        v.vps_max_num_reorder_pics = reorder;
        v.vps_max_latency_increase_plus1 = latency;
        v.vps_max_layer_id = r.read_bits(6)? as u8;
        v.vps_num_layer_sets_minus1 = r.read_ue()?;
        if v.vps_num_layer_sets_minus1 > 1023 {
            return Err(err("vps_num_layer_sets_minus1 out of range"));
        }
        r.skip_bits(v.vps_num_layer_sets_minus1 as usize * (v.vps_max_layer_id as usize + 1))?; // layer_id_included_flag
        v.vps_timing_info_present_flag = r.read_flag()?;
        if v.vps_timing_info_present_flag {
            v.vps_num_units_in_tick = r.read_bits(32)?;
            v.vps_time_scale = r.read_bits(32)?;
            v.vps_poc_proportional_to_timing_flag = r.read_flag()?;
            if v.vps_poc_proportional_to_timing_flag {
                v.vps_num_ticks_poc_diff_one_minus1 = r.read_ue()?;
            }
            v.vps_num_hrd_parameters = r.read_ue()?;
            if v.vps_num_hrd_parameters > v.vps_num_layer_sets_minus1 + 1 {
                return Err(err("vps_num_hrd_parameters out of range"));
            }
            for i in 0..v.vps_num_hrd_parameters {
                r.read_ue()?; // hrd_layer_set_idx
                let cprms_present = i == 0 || r.read_flag()?;
                parse_hrd(&mut r, cprms_present, v.vps_max_sub_layers_minus1)?;
            }
        }
        // vps_extension() carries multi-layer data this decoder ignores.
        Ok(v)
    }
}

type SubLayerOrdering = (Vec<u32>, Vec<u32>, Vec<u32>);

/// `*_max_dec_pic_buffering_minus1` / `*_max_num_reorder_pics` /
/// `*_max_latency_increase_plus1` for every sub-layer; absent lower layers
/// take the highest layer's values.
fn parse_sub_layer_ordering(
    r: &mut BitReader,
    present: bool,
    max_sub_layers_minus1: u8,
) -> Result<SubLayerOrdering> {
    let n = max_sub_layers_minus1 as usize + 1;
    let (mut dpb, mut reorder, mut latency) = (vec![0; n], vec![0; n], vec![0; n]);
    let first = if present { 0 } else { n - 1 };
    for i in first..n {
        dpb[i] = r.read_ue()?;
        reorder[i] = r.read_ue()?;
        latency[i] = r.read_ue()?;
        if dpb[i] > 15 || reorder[i] > 15 {
            return Err(err("sub-layer ordering info out of range"));
        }
        // Old encoders ask for more reordering than their own buffer holds.
        dpb[i] = dpb[i].max(reorder[i]);
    }
    for i in 0..first {
        dpb[i] = dpb[n - 1];
        reorder[i] = reorder[n - 1];
        latency[i] = latency[n - 1];
    }
    Ok((dpb, reorder, latency))
}

/// Up-right diagonal scan (6.5.3): raster position of each coded index for
/// an `N`x`N` block.
const fn diag_scan<const LEN: usize>(n: usize) -> [u8; LEN] {
    let mut out = [0u8; LEN];
    let mut i = 0;
    let mut x: isize = 0;
    let mut y: isize = 0;
    while i < LEN {
        while y >= 0 {
            if (x as usize) < n && (y as usize) < n {
                out[i] = (y as usize * n + x as usize) as u8;
                i += 1;
            }
            y -= 1;
            x += 1;
        }
        y = x;
        x = 0;
    }
    out
}

/// Raster position of each coded coefficient of a 4x4 scaling list.
pub const DIAG_SCAN_4X4: [u8; 16] = diag_scan::<16>(4);
/// Raster position of each coded coefficient of an 8x8 scaling list.
pub const DIAG_SCAN_8X8: [u8; 64] = diag_scan::<64>(8);

/// Table 7-6 default 8x8 intra list (sizeId 1..3, matrixId 0..2), coded order.
pub const DEFAULT_8X8_INTRA: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18, 17, 18, 18, 17, 18, 21, 19, 20,
    21, 20, 19, 21, 24, 22, 22, 24, 24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31,
    29, 36, 41, 44, 41, 36, 47, 54, 54, 47, 65, 70, 65, 88, 88, 115,
];
/// Table 7-6 default 8x8 inter list (sizeId 1..3, matrixId 3..5), coded order.
pub const DEFAULT_8X8_INTER: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 20, 20, 20,
    20, 20, 20, 20, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28,
    28, 33, 33, 33, 33, 33, 41, 41, 41, 41, 54, 54, 54, 71, 71, 91,
];

/// `ScalingList[sizeId][matrixId][i]` (7.3.4) stored in **raster** order,
/// plus the 16x16 / 32x32 DC coefficients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalingList {
    /// `[sizeId][matrixId]`: sizeId 0 uses the first 16 entries (4x4),
    /// sizeIds 1..3 all 64 (8x8, sub-sampled for 16x16 / 32x32).
    pub lists: [[[u8; 64]; 6]; 4],
    /// `scaling_list_dc_coef_minus8 + 8` for sizeId 2 (`[0]`) and 3 (`[1]`).
    pub dc: [[u8; 6]; 2],
}

impl Default for ScalingList {
    fn default() -> Self {
        Self::default_lists()
    }
}

impl ScalingList {
    /// Flat 16 everywhere (`scaling_list_enabled_flag == 0`).
    pub fn flat() -> Self {
        Self {
            lists: [[[16; 64]; 6]; 4],
            dc: [[16; 6]; 2],
        }
    }

    /// Table 7-5 / 7-6 defaults (`sps_infer_scaling_list` / no data present).
    pub fn default_lists() -> Self {
        let mut s = Self::flat();
        for (size_id, lists) in s.lists.iter_mut().enumerate().skip(1) {
            for (m, list) in lists.iter_mut().enumerate() {
                *list = Self::default_raster(size_id, m);
            }
        }
        s
    }

    fn default_raster(size_id: usize, matrix_id: usize) -> [u8; 64] {
        if size_id == 0 {
            return [16; 64];
        }
        let coded = if matrix_id < 3 {
            &DEFAULT_8X8_INTRA
        } else {
            &DEFAULT_8X8_INTER
        };
        let mut out = [0u8; 64];
        for (i, &v) in coded.iter().enumerate() {
            out[DIAG_SCAN_8X8[i] as usize] = v;
        }
        out
    }

    fn parse(r: &mut BitReader) -> Result<Self> {
        let mut s = Self::flat();
        for size_id in 0..4usize {
            let step = if size_id == 3 { 3 } else { 1 };
            let coef_num = if size_id == 0 { 16 } else { 64 };
            let mut matrix_id = 0usize;
            while matrix_id < 6 {
                let pred_mode = r.read_flag()?;
                if !pred_mode {
                    let delta = r.read_ue()? as usize * step;
                    if delta > matrix_id {
                        return Err(err("scaling_list_pred_matrix_id_delta out of range"));
                    }
                    if delta == 0 {
                        s.lists[size_id][matrix_id] = Self::default_raster(size_id, matrix_id);
                        if size_id > 1 {
                            s.dc[size_id - 2][matrix_id] = 16;
                        }
                    } else {
                        let ref_id = matrix_id - delta;
                        s.lists[size_id][matrix_id] = s.lists[size_id][ref_id];
                        if size_id > 1 {
                            s.dc[size_id - 2][matrix_id] = s.dc[size_id - 2][ref_id];
                        }
                    }
                } else {
                    let mut next: i32 = 8;
                    if size_id > 1 {
                        let dc = r.read_se()?;
                        if !(-7..=247).contains(&dc) {
                            return Err(err("scaling_list_dc_coef_minus8 out of range"));
                        }
                        next = dc + 8;
                        s.dc[size_id - 2][matrix_id] = next as u8;
                    }
                    for i in 0..coef_num {
                        let delta = r.read_se()?;
                        if !(-128..=127).contains(&delta) {
                            return Err(err("scaling_list_delta_coef out of range"));
                        }
                        next = (next + delta + 256).rem_euclid(256);
                        let pos = if size_id == 0 {
                            DIAG_SCAN_4X4[i]
                        } else {
                            DIAG_SCAN_8X8[i]
                        } as usize;
                        s.lists[size_id][matrix_id][pos] = next as u8;
                    }
                }
                matrix_id += step;
            }
        }
        // 32x32 chroma lists (4:4:4 only) follow the 16x16 ones (7.3.4).
        for m in [1, 2, 4, 5] {
            s.lists[3][m] = s.lists[2][m];
            s.dc[1][m] = s.dc[0][m];
        }
        Ok(s)
    }

    /// The 4x4 list `matrix_id` (raster order).
    pub fn list_4x4(&self, matrix_id: usize) -> [u8; 16] {
        let mut out = [0u8; 16];
        out.copy_from_slice(&self.lists[0][matrix_id][..16]);
        out
    }
}

/// `st_ref_pic_set()` (7.3.7) with the derived delta POC lists (7-61..7-62).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StRefPicSet {
    pub inter_ref_pic_set_prediction_flag: bool,
    /// Only for the set coded in a slice header (`stRpsIdx == num_short_term_ref_pic_sets`).
    pub delta_idx_minus1: u32,
    /// `DeltaPocS0`: negative deltas, closest first.
    pub delta_poc_s0: Vec<i32>,
    pub used_by_curr_pic_s0: Vec<bool>,
    /// `DeltaPocS1`: positive deltas, closest first.
    pub delta_poc_s1: Vec<i32>,
    pub used_by_curr_pic_s1: Vec<bool>,
    /// `NumDeltaPocs[RefRpsIdx]` of the set this one was predicted from.
    pub ref_num_delta_pocs: u32,
}

impl StRefPicSet {
    pub fn num_negative_pics(&self) -> usize {
        self.delta_poc_s0.len()
    }

    pub fn num_positive_pics(&self) -> usize {
        self.delta_poc_s1.len()
    }

    pub fn num_delta_pocs(&self) -> usize {
        self.delta_poc_s0.len() + self.delta_poc_s1.len()
    }

    /// Entries used by the current picture.
    pub fn num_used(&self) -> u32 {
        self.used_by_curr_pic_s0
            .iter()
            .chain(self.used_by_curr_pic_s1.iter())
            .filter(|&&u| u)
            .count() as u32
    }

    /// Parse set `idx`; `sets` holds the SPS sets parsed so far (all of
    /// them when parsing the slice-header set `idx == num_sets`).
    pub fn parse(
        r: &mut BitReader,
        idx: usize,
        num_sets: usize,
        sets: &[StRefPicSet],
    ) -> Result<Self> {
        let mut s = StRefPicSet::default();
        if idx != 0 {
            s.inter_ref_pic_set_prediction_flag = r.read_flag()?;
        }
        if s.inter_ref_pic_set_prediction_flag {
            if idx == num_sets {
                s.delta_idx_minus1 = r.read_ue()?;
            }
            let delta_idx = s.delta_idx_minus1 as usize + 1;
            if delta_idx > idx {
                return Err(err("st_ref_pic_set delta_idx_minus1 out of range"));
            }
            let ref_rps = sets
                .get(idx - delta_idx)
                .ok_or_else(|| err("st_ref_pic_set references a missing set"))?;
            let delta_rps_sign = r.read_flag()?;
            let abs_delta_rps_minus1 = r.read_ue()?;
            if abs_delta_rps_minus1 > 0x7fff {
                return Err(err("abs_delta_rps_minus1 out of range"));
            }
            let delta_rps = (1 - 2 * delta_rps_sign as i32) * (abs_delta_rps_minus1 as i32 + 1);
            let n = ref_rps.num_delta_pocs();
            s.ref_num_delta_pocs = n as u32;
            let mut used = vec![false; n + 1];
            let mut use_delta = vec![true; n + 1];
            for j in 0..=n {
                used[j] = r.read_flag()?;
                if !used[j] {
                    use_delta[j] = r.read_flag()?;
                }
            }
            let neg = ref_rps.num_negative_pics();
            let pos = ref_rps.num_positive_pics();
            // (7-61)
            for j in (0..pos).rev() {
                let d = ref_rps.delta_poc_s1[j] + delta_rps;
                if d < 0 && use_delta[neg + j] {
                    s.delta_poc_s0.push(d);
                    s.used_by_curr_pic_s0.push(used[neg + j]);
                }
            }
            if delta_rps < 0 && use_delta[n] {
                s.delta_poc_s0.push(delta_rps);
                s.used_by_curr_pic_s0.push(used[n]);
            }
            for j in 0..neg {
                let d = ref_rps.delta_poc_s0[j] + delta_rps;
                if d < 0 && use_delta[j] {
                    s.delta_poc_s0.push(d);
                    s.used_by_curr_pic_s0.push(used[j]);
                }
            }
            // (7-62)
            for j in (0..neg).rev() {
                let d = ref_rps.delta_poc_s0[j] + delta_rps;
                if d > 0 && use_delta[j] {
                    s.delta_poc_s1.push(d);
                    s.used_by_curr_pic_s1.push(used[j]);
                }
            }
            if delta_rps > 0 && use_delta[n] {
                s.delta_poc_s1.push(delta_rps);
                s.used_by_curr_pic_s1.push(used[n]);
            }
            for j in 0..pos {
                let d = ref_rps.delta_poc_s1[j] + delta_rps;
                if d > 0 && use_delta[neg + j] {
                    s.delta_poc_s1.push(d);
                    s.used_by_curr_pic_s1.push(used[neg + j]);
                }
            }
        } else {
            let num_negative = r.read_ue()? as usize;
            let num_positive = r.read_ue()? as usize;
            if num_negative > 16 || num_positive > 16 || num_negative + num_positive > 16 {
                return Err(err("st_ref_pic_set has more than 16 pictures"));
            }
            let mut poc = 0i32;
            for _ in 0..num_negative {
                let d = r.read_ue()?;
                if d > 0x7fff {
                    return Err(err("delta_poc_s0_minus1 out of range"));
                }
                poc -= d as i32 + 1;
                s.delta_poc_s0.push(poc);
                s.used_by_curr_pic_s0.push(r.read_flag()?);
            }
            poc = 0;
            for _ in 0..num_positive {
                let d = r.read_ue()?;
                if d > 0x7fff {
                    return Err(err("delta_poc_s1_minus1 out of range"));
                }
                poc += d as i32 + 1;
                s.delta_poc_s1.push(poc);
                s.used_by_curr_pic_s1.push(r.read_flag()?);
            }
        }
        if s.num_delta_pocs() > 16 {
            return Err(err("st_ref_pic_set has more than 16 pictures"));
        }
        Ok(s)
    }
}

/// Video usability information (E.2.1), the parts a player needs.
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
    pub matrix_coeffs: u8,
    /// `chroma_sample_loc_type_top_field`, where it is stated.
    pub chroma_sample_loc_type: Option<u32>,
    pub field_seq_flag: bool,
    pub frame_field_info_present_flag: bool,
    pub default_display_window_flag: bool,
    pub def_disp_win_left_offset: u32,
    pub def_disp_win_right_offset: u32,
    pub def_disp_win_top_offset: u32,
    pub def_disp_win_bottom_offset: u32,
    pub timing_info_present_flag: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub bitstream_restriction_flag: bool,
    pub max_bytes_per_pic_denom: u32,
    pub max_bits_per_min_cu_denom: u32,
}

impl Vui {
    /// What the VUI says as far as it can be read, and whether that is all
    /// of it: shape and colours come first, and hold without its end.
    fn parse(r: &mut BitReader, max_sub_layers_minus1: u8) -> (Self, Result<()>) {
        let mut v = Vui {
            colour_primaries: 2,
            transfer_characteristics: 2,
            matrix_coeffs: 2,
            ..Default::default()
        };
        let read = v.read(r, max_sub_layers_minus1);
        (v, read)
    }

    fn read(&mut self, r: &mut BitReader, max_sub_layers_minus1: u8) -> Result<()> {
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
                v.matrix_coeffs = r.read_bits(8)? as u8;
            }
        }
        if r.read_flag()? {
            v.chroma_sample_loc_type = Some(r.read_ue()?);
            r.read_ue()?; // chroma_sample_loc_type_bottom_field
        }
        r.read_flag()?; // neutral_chroma_indication_flag
        v.field_seq_flag = r.read_flag()?;
        v.frame_field_info_present_flag = r.read_flag()?;
        if r.read_flag()? {
            v.def_disp_win_left_offset = r.read_ue()?;
            v.def_disp_win_right_offset = r.read_ue()?;
            v.def_disp_win_top_offset = r.read_ue()?;
            v.def_disp_win_bottom_offset = r.read_ue()?;
            v.default_display_window_flag = true;
        }
        if r.read_flag()? {
            v.num_units_in_tick = r.read_bits(32)?;
            v.time_scale = r.read_bits(32)?;
            v.timing_info_present_flag = true;
            if r.read_flag()? {
                r.read_ue()?; // vui_num_ticks_poc_diff_one_minus1
            }
            if r.read_flag()? {
                parse_hrd(r, true, max_sub_layers_minus1)?;
            }
        }
        if r.read_flag()? {
            r.read_flag()?; // tiles_fixed_structure_flag
            r.read_flag()?; // motion_vectors_over_pic_boundaries_flag
            r.read_flag()?; // restricted_ref_pic_lists_flag
            r.read_ue()?; // min_spatial_segmentation_idc
            v.max_bytes_per_pic_denom = r.read_ue()?;
            v.max_bits_per_min_cu_denom = r.read_ue()?;
            r.read_ue()?; // log2_max_mv_length_horizontal
            r.read_ue()?; // log2_max_mv_length_vertical
            v.bitstream_restriction_flag = true;
        }
        Ok(())
    }
}

/// Sequence parameter set (7.3.2.2), with the range extension flags.
#[derive(Debug, Clone, PartialEq)]
pub struct Sps {
    pub sps_video_parameter_set_id: u8,
    pub sps_max_sub_layers_minus1: u8,
    pub sps_temporal_id_nesting_flag: bool,
    pub profile_tier_level: ProfileTierLevel,
    pub sps_seq_parameter_set_id: u32,
    pub chroma_format_idc: u32,
    pub separate_colour_plane_flag: bool,
    pub pic_width_in_luma_samples: u32,
    pub pic_height_in_luma_samples: u32,
    pub conformance_window_flag: bool,
    pub conf_win_left_offset: u32,
    pub conf_win_right_offset: u32,
    pub conf_win_top_offset: u32,
    pub conf_win_bottom_offset: u32,
    pub bit_depth_luma_minus8: u32,
    pub bit_depth_chroma_minus8: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    pub sps_sub_layer_ordering_info_present_flag: bool,
    /// Per sub-layer (index = HighestTid).
    pub sps_max_dec_pic_buffering_minus1: Vec<u32>,
    pub sps_max_num_reorder_pics: Vec<u32>,
    pub sps_max_latency_increase_plus1: Vec<u32>,
    pub log2_min_luma_coding_block_size_minus3: u32,
    pub log2_diff_max_min_luma_coding_block_size: u32,
    pub log2_min_luma_transform_block_size_minus2: u32,
    pub log2_diff_max_min_luma_transform_block_size: u32,
    pub max_transform_hierarchy_depth_inter: u32,
    pub max_transform_hierarchy_depth_intra: u32,
    pub scaling_list_enabled_flag: bool,
    pub sps_scaling_list_data_present_flag: bool,
    /// Lists in effect at SPS level: coded data, else the Table 7-5/7-6
    /// defaults when enabled, else flat.
    pub scaling_list: ScalingList,
    pub amp_enabled_flag: bool,
    pub sample_adaptive_offset_enabled_flag: bool,
    pub pcm_enabled_flag: bool,
    pub pcm_sample_bit_depth_luma_minus1: u32,
    pub pcm_sample_bit_depth_chroma_minus1: u32,
    pub log2_min_pcm_luma_coding_block_size_minus3: u32,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u32,
    pub pcm_loop_filter_disabled_flag: bool,
    pub short_term_ref_pic_sets: Vec<StRefPicSet>,
    pub long_term_ref_pics_present_flag: bool,
    pub lt_ref_pic_poc_lsb_sps: Vec<u32>,
    pub used_by_curr_pic_lt_sps_flag: Vec<bool>,
    pub sps_temporal_mvp_enabled_flag: bool,
    pub strong_intra_smoothing_enabled_flag: bool,
    pub vui: Option<Vui>,
    pub sps_range_extension_flag: bool,
    pub transform_skip_rotation_enabled_flag: bool,
    pub transform_skip_context_enabled_flag: bool,
    pub implicit_rdpcm_enabled_flag: bool,
    pub explicit_rdpcm_enabled_flag: bool,
    pub extended_precision_processing_flag: bool,
    pub intra_smoothing_disabled_flag: bool,
    pub high_precision_offsets_enabled_flag: bool,
    pub persistent_rice_adaptation_enabled_flag: bool,
    pub cabac_bypass_alignment_enabled_flag: bool,
}

impl Sps {
    /// Peek `sps_seq_parameter_set_id` without a full parse.
    pub fn peek_id(rbsp: &[u8]) -> Result<u32> {
        let mut r = BitReader::new(rbsp);
        r.skip_bits(4)?;
        let max_sub_layers_minus1 = r.read_bits(3)? as u8;
        r.skip_bits(1)?;
        ProfileTierLevel::parse(&mut r, true, max_sub_layers_minus1)?;
        r.read_ue()
    }

    pub fn parse(rbsp: &[u8]) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let sps_video_parameter_set_id = r.read_bits(4)? as u8;
        let sps_max_sub_layers_minus1 = r.read_bits(3)? as u8;
        if sps_max_sub_layers_minus1 > 6 {
            return Err(err("sps_max_sub_layers_minus1 out of range"));
        }
        let sps_temporal_id_nesting_flag = r.read_flag()?;
        let profile_tier_level = ProfileTierLevel::parse(&mut r, true, sps_max_sub_layers_minus1)?;
        let sps_seq_parameter_set_id = r.read_ue()?;
        if sps_seq_parameter_set_id > 15 {
            return Err(err("sps_seq_parameter_set_id out of range"));
        }
        let chroma_format_idc = r.read_ue()?;
        if chroma_format_idc > 3 {
            return Err(err("chroma_format_idc out of range"));
        }
        let separate_colour_plane_flag = chroma_format_idc == 3 && r.read_flag()?;
        let pic_width_in_luma_samples = r.read_ue()?;
        let pic_height_in_luma_samples = r.read_ue()?;
        if pic_width_in_luma_samples == 0
            || pic_height_in_luma_samples == 0
            || pic_width_in_luma_samples > 16888
            || pic_height_in_luma_samples > 16888
        {
            return Err(err(format!(
                "unsupported picture size {pic_width_in_luma_samples}x{pic_height_in_luma_samples}"
            )));
        }
        let conformance_window_flag = r.read_flag()?;
        let (mut cl, mut cr, mut ct, mut cb) = (0, 0, 0, 0);
        if conformance_window_flag {
            cl = r.read_ue()?;
            cr = r.read_ue()?;
            ct = r.read_ue()?;
            cb = r.read_ue()?;
        }
        let bit_depth_luma_minus8 = r.read_ue()?;
        let bit_depth_chroma_minus8 = r.read_ue()?;
        if bit_depth_luma_minus8 > 8 || bit_depth_chroma_minus8 > 8 {
            return Err(err("bit depth out of range"));
        }
        let log2_max_pic_order_cnt_lsb_minus4 = r.read_ue()?;
        if log2_max_pic_order_cnt_lsb_minus4 > 12 {
            return Err(err("log2_max_pic_order_cnt_lsb_minus4 out of range"));
        }
        let sps_sub_layer_ordering_info_present_flag = r.read_flag()?;
        let (dpb, reorder, latency) = parse_sub_layer_ordering(
            &mut r,
            sps_sub_layer_ordering_info_present_flag,
            sps_max_sub_layers_minus1,
        )?;
        let log2_min_luma_coding_block_size_minus3 = r.read_ue()?;
        let log2_diff_max_min_luma_coding_block_size = r.read_ue()?;
        let log2_min_luma_transform_block_size_minus2 = r.read_ue()?;
        let log2_diff_max_min_luma_transform_block_size = r.read_ue()?;
        let min_cb = log2_min_luma_coding_block_size_minus3 as u64 + 3;
        let ctb = min_cb + log2_diff_max_min_luma_coding_block_size as u64;
        if !(4..=6).contains(&ctb) && !(ctb == 3 && min_cb == 3) {
            return Err(err(format!("unsupported CTB size 2^{ctb}")));
        }
        let min_tb = log2_min_luma_transform_block_size_minus2 as u64 + 2;
        if min_tb >= min_cb
            || min_tb + log2_diff_max_min_luma_transform_block_size as u64 > 5.min(ctb)
        {
            return Err(err("transform block sizes out of range"));
        }
        let max_transform_hierarchy_depth_inter = r.read_ue()?;
        let max_transform_hierarchy_depth_intra = r.read_ue()?;
        if max_transform_hierarchy_depth_inter > 4 || max_transform_hierarchy_depth_intra > 4 {
            return Err(err("max_transform_hierarchy_depth out of range"));
        }
        let scaling_list_enabled_flag = r.read_flag()?;
        let mut sps_scaling_list_data_present_flag = false;
        let mut scaling_list = ScalingList::flat();
        if scaling_list_enabled_flag {
            sps_scaling_list_data_present_flag = r.read_flag()?;
            scaling_list = if sps_scaling_list_data_present_flag {
                ScalingList::parse(&mut r)?
            } else {
                ScalingList::default_lists()
            };
        }
        let amp_enabled_flag = r.read_flag()?;
        let sample_adaptive_offset_enabled_flag = r.read_flag()?;
        let pcm_enabled_flag = r.read_flag()?;
        let (mut pcm_l, mut pcm_c, mut pcm_min, mut pcm_diff, mut pcm_lf) = (0, 0, 0, 0, false);
        if pcm_enabled_flag {
            pcm_l = r.read_bits(4)?;
            pcm_c = r.read_bits(4)?;
            pcm_min = r.read_ue()?;
            pcm_diff = r.read_ue()?;
            pcm_lf = r.read_flag()?;
            if pcm_min > 2 || pcm_diff > 2 {
                return Err(err("PCM block sizes out of range"));
            }
        }
        let num_short_term_ref_pic_sets = r.read_ue()? as usize;
        if num_short_term_ref_pic_sets > 64 {
            return Err(err("num_short_term_ref_pic_sets out of range"));
        }
        let mut short_term_ref_pic_sets = Vec::with_capacity(num_short_term_ref_pic_sets);
        for i in 0..num_short_term_ref_pic_sets {
            let set = StRefPicSet::parse(
                &mut r,
                i,
                num_short_term_ref_pic_sets,
                &short_term_ref_pic_sets,
            )?;
            short_term_ref_pic_sets.push(set);
        }
        let long_term_ref_pics_present_flag = r.read_flag()?;
        let mut lt_ref_pic_poc_lsb_sps = Vec::new();
        let mut used_by_curr_pic_lt_sps_flag = Vec::new();
        if long_term_ref_pics_present_flag {
            let n = r.read_ue()?;
            if n > 32 {
                return Err(err("num_long_term_ref_pics_sps out of range"));
            }
            for _ in 0..n {
                lt_ref_pic_poc_lsb_sps.push(r.read_bits(log2_max_pic_order_cnt_lsb_minus4 + 4)?);
                used_by_curr_pic_lt_sps_flag.push(r.read_flag()?);
            }
        }
        let sps_temporal_mvp_enabled_flag = r.read_flag()?;
        let strong_intra_smoothing_enabled_flag = r.read_flag()?;
        let mut sps = Sps {
            sps_video_parameter_set_id,
            sps_max_sub_layers_minus1,
            sps_temporal_id_nesting_flag,
            profile_tier_level,
            sps_seq_parameter_set_id,
            chroma_format_idc,
            separate_colour_plane_flag,
            pic_width_in_luma_samples,
            pic_height_in_luma_samples,
            conformance_window_flag,
            conf_win_left_offset: cl,
            conf_win_right_offset: cr,
            conf_win_top_offset: ct,
            conf_win_bottom_offset: cb,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            log2_max_pic_order_cnt_lsb_minus4,
            sps_sub_layer_ordering_info_present_flag,
            sps_max_dec_pic_buffering_minus1: dpb,
            sps_max_num_reorder_pics: reorder,
            sps_max_latency_increase_plus1: latency,
            log2_min_luma_coding_block_size_minus3,
            log2_diff_max_min_luma_coding_block_size,
            log2_min_luma_transform_block_size_minus2,
            log2_diff_max_min_luma_transform_block_size,
            max_transform_hierarchy_depth_inter,
            max_transform_hierarchy_depth_intra,
            scaling_list_enabled_flag,
            sps_scaling_list_data_present_flag,
            scaling_list,
            amp_enabled_flag,
            sample_adaptive_offset_enabled_flag,
            pcm_enabled_flag,
            pcm_sample_bit_depth_luma_minus1: pcm_l,
            pcm_sample_bit_depth_chroma_minus1: pcm_c,
            log2_min_pcm_luma_coding_block_size_minus3: pcm_min,
            log2_diff_max_min_pcm_luma_coding_block_size: pcm_diff,
            pcm_loop_filter_disabled_flag: pcm_lf,
            short_term_ref_pic_sets,
            long_term_ref_pics_present_flag,
            lt_ref_pic_poc_lsb_sps,
            used_by_curr_pic_lt_sps_flag,
            sps_temporal_mvp_enabled_flag,
            strong_intra_smoothing_enabled_flag,
            vui: None,
            sps_range_extension_flag: false,
            transform_skip_rotation_enabled_flag: false,
            transform_skip_context_enabled_flag: false,
            implicit_rdpcm_enabled_flag: false,
            explicit_rdpcm_enabled_flag: false,
            extended_precision_processing_flag: false,
            intra_smoothing_disabled_flag: false,
            high_precision_offsets_enabled_flag: false,
            persistent_rice_adaptation_enabled_flag: false,
            cabac_bypass_alignment_enabled_flag: false,
        };
        if sps.cropped_width() == 0 || sps.cropped_height() == 0 {
            return Err(err("conformance window crops the whole picture"));
        }
        if r.read_flag()? {
            let (vui, read) = Vui::parse(&mut r, sps_max_sub_layers_minus1);
            sps.vui = Some(vui);
            if let Err(e) = read {
                // Whatever follows cannot be found.
                log::debug!("HEVC VUI read in part: {e}");
                return Ok(sps);
            }
        }
        // Extensions are optional; a truncated tail keeps the defaults.
        let _ = sps.parse_extensions(&mut r);
        Ok(sps)
    }

    fn parse_extensions(&mut self, r: &mut BitReader) -> Result<()> {
        if !r.read_flag()? || self.profile_tier_level.knows_no_extensions() {
            return Ok(());
        }
        self.sps_range_extension_flag = r.read_flag()?;
        r.skip_bits(3 + 4)?; // multilayer, 3d, scc, 4bits
        if self.sps_range_extension_flag {
            self.transform_skip_rotation_enabled_flag = r.read_flag()?;
            self.transform_skip_context_enabled_flag = r.read_flag()?;
            self.implicit_rdpcm_enabled_flag = r.read_flag()?;
            self.explicit_rdpcm_enabled_flag = r.read_flag()?;
            self.extended_precision_processing_flag = r.read_flag()?;
            self.intra_smoothing_disabled_flag = r.read_flag()?;
            self.high_precision_offsets_enabled_flag = r.read_flag()?;
            self.persistent_rice_adaptation_enabled_flag = r.read_flag()?;
            self.cabac_bypass_alignment_enabled_flag = r.read_flag()?;
        }
        Ok(())
    }

    /// `HighestTid` when every temporal sub-layer is decoded.
    pub fn highest_tid(&self) -> usize {
        self.sps_max_sub_layers_minus1 as usize
    }

    /// `sps_max_dec_pic_buffering_minus1[HighestTid] + 1`.
    pub fn max_dec_pic_buffering(&self) -> usize {
        self.sps_max_dec_pic_buffering_minus1[self.highest_tid()] as usize + 1
    }

    /// `sps_max_num_reorder_pics[HighestTid]`.
    pub fn max_num_reorder_pics(&self) -> usize {
        self.sps_max_num_reorder_pics[self.highest_tid()] as usize
    }

    /// `SpsMaxLatencyPictures[HighestTid]`, if limited.
    pub fn max_latency_pictures(&self) -> Option<u32> {
        let plus1 = self.sps_max_latency_increase_plus1[self.highest_tid()];
        (plus1 != 0).then(|| (self.max_num_reorder_pics() as u32).saturating_add(plus1 - 1))
    }

    pub fn bit_depth_luma(&self) -> u32 {
        self.bit_depth_luma_minus8 + 8
    }

    pub fn bit_depth_chroma(&self) -> u32 {
        self.bit_depth_chroma_minus8 + 8
    }

    /// `ChromaArrayType`.
    pub fn chroma_array_type(&self) -> u32 {
        if self.separate_colour_plane_flag {
            0
        } else {
            self.chroma_format_idc
        }
    }

    pub fn max_pic_order_cnt_lsb(&self) -> u32 {
        1 << (self.log2_max_pic_order_cnt_lsb_minus4 + 4)
    }

    pub fn min_cb_log2_size_y(&self) -> u32 {
        self.log2_min_luma_coding_block_size_minus3 + 3
    }

    pub fn ctb_log2_size_y(&self) -> u32 {
        self.min_cb_log2_size_y() + self.log2_diff_max_min_luma_coding_block_size
    }

    pub fn pic_width_in_ctbs_y(&self) -> u32 {
        self.pic_width_in_luma_samples
            .div_ceil(1 << self.ctb_log2_size_y())
    }

    pub fn pic_height_in_ctbs_y(&self) -> u32 {
        self.pic_height_in_luma_samples
            .div_ceil(1 << self.ctb_log2_size_y())
    }

    pub fn pic_size_in_ctbs_y(&self) -> u32 {
        self.pic_width_in_ctbs_y() * self.pic_height_in_ctbs_y()
    }

    fn sub_width_c(&self) -> u32 {
        match self.chroma_array_type() {
            1 | 2 => 2,
            _ => 1,
        }
    }

    fn sub_height_c(&self) -> u32 {
        match self.chroma_array_type() {
            1 => 2,
            _ => 1,
        }
    }

    pub fn coded_width(&self) -> u32 {
        self.pic_width_in_luma_samples
    }

    pub fn coded_height(&self) -> u32 {
        self.pic_height_in_luma_samples
    }

    pub fn crop_left(&self) -> u32 {
        self.sub_width_c() * self.conf_win_left_offset
    }

    pub fn crop_top(&self) -> u32 {
        self.sub_height_c() * self.conf_win_top_offset
    }

    /// Width after the conformance window.
    pub fn cropped_width(&self) -> u32 {
        let crop = self.sub_width_c().saturating_mul(
            self.conf_win_left_offset
                .saturating_add(self.conf_win_right_offset),
        );
        self.pic_width_in_luma_samples.saturating_sub(crop)
    }

    /// Height after the conformance window.
    pub fn cropped_height(&self) -> u32 {
        let crop = self.sub_height_c().saturating_mul(
            self.conf_win_top_offset
                .saturating_add(self.conf_win_bottom_offset),
        );
        self.pic_height_in_luma_samples.saturating_sub(crop)
    }

    fn colour_description(&self) -> Option<&Vui> {
        self.vui
            .as_ref()
            .filter(|v| v.colour_description_present_flag)
    }

    /// Colour matrix from the VUI; unspecified streams guess by size
    /// (SD -> BT.601, HD -> BT.709).
    pub fn color_space(&self) -> ColorSpace {
        self.signalled_color_space()
            .unwrap_or_else(|| self.guess_color_space())
    }

    /// Colour matrix only when the VUI states one.
    pub fn signalled_color_space(&self) -> Option<ColorSpace> {
        self.colour_description()
            .and_then(|v| super::color_space_from_matrix(v.matrix_coeffs))
    }

    /// SD/HD matrix convention for streams that do not state one.
    pub fn guess_color_space(&self) -> ColorSpace {
        if self.cropped_height() <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        }
    }

    /// Transfer function from the VUI (`transfer_characteristics`).
    pub fn transfer(&self) -> TransferFunction {
        self.signalled_transfer().unwrap_or_default()
    }

    /// Transfer function, when the VUI states one.
    pub fn signalled_transfer(&self) -> Option<TransferFunction> {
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
            transfer: self.signalled_transfer(),
            color_range: self.color_range(),
            sar: self.sar(),
            chroma_location: (self.vui.as_ref())
                .and_then(|v| v.chroma_sample_loc_type)
                .map(crate::ChromaLocation::from_h273),
            rgb: self.chroma_format_idc == 3
                && (self.colour_description()).is_some_and(|v| v.matrix_coeffs == 0),
            ..Default::default()
        }
    }
}

/// Picture parameter set (7.3.2.3), with the range extension.
#[derive(Debug, Clone, PartialEq)]
pub struct Pps {
    pub pps_pic_parameter_set_id: u32,
    pub pps_seq_parameter_set_id: u32,
    pub dependent_slice_segments_enabled_flag: bool,
    pub output_flag_present_flag: bool,
    pub num_extra_slice_header_bits: u32,
    pub sign_data_hiding_enabled_flag: bool,
    pub cabac_init_present_flag: bool,
    pub num_ref_idx_l0_default_active_minus1: u32,
    pub num_ref_idx_l1_default_active_minus1: u32,
    pub init_qp_minus26: i32,
    pub constrained_intra_pred_flag: bool,
    pub transform_skip_enabled_flag: bool,
    pub cu_qp_delta_enabled_flag: bool,
    pub diff_cu_qp_delta_depth: u32,
    pub pps_cb_qp_offset: i32,
    pub pps_cr_qp_offset: i32,
    pub pps_slice_chroma_qp_offsets_present_flag: bool,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_flag: bool,
    pub transquant_bypass_enabled_flag: bool,
    pub tiles_enabled_flag: bool,
    pub entropy_coding_sync_enabled_flag: bool,
    pub num_tile_columns_minus1: u32,
    pub num_tile_rows_minus1: u32,
    pub uniform_spacing_flag: bool,
    /// Column widths in CTBs minus 1 (derived for uniform spacing).
    pub column_width_minus1: Vec<u32>,
    /// Row heights in CTBs minus 1 (derived for uniform spacing).
    pub row_height_minus1: Vec<u32>,
    pub loop_filter_across_tiles_enabled_flag: bool,
    pub pps_loop_filter_across_slices_enabled_flag: bool,
    pub deblocking_filter_control_present_flag: bool,
    pub deblocking_filter_override_enabled_flag: bool,
    pub pps_deblocking_filter_disabled_flag: bool,
    pub pps_beta_offset_div2: i32,
    pub pps_tc_offset_div2: i32,
    pub pps_scaling_list_data_present_flag: bool,
    /// Lists in effect for pictures using this PPS (PPS data, else the SPS's).
    pub scaling_list: ScalingList,
    pub lists_modification_present_flag: bool,
    pub log2_parallel_merge_level_minus2: u32,
    pub slice_segment_header_extension_present_flag: bool,
    pub pps_range_extension_flag: bool,
    pub log2_max_transform_skip_block_size_minus2: u32,
    pub cross_component_prediction_enabled_flag: bool,
    pub chroma_qp_offset_list_enabled_flag: bool,
    pub diff_cu_chroma_qp_offset_depth: u32,
    pub chroma_qp_offset_list_len_minus1: u32,
    pub cb_qp_offset_list: Vec<i32>,
    pub cr_qp_offset_list: Vec<i32>,
    pub log2_sao_offset_scale_luma: u32,
    pub log2_sao_offset_scale_chroma: u32,
}

impl Pps {
    /// Peek `(pps_pic_parameter_set_id, pps_seq_parameter_set_id)`.
    pub fn peek_ids(rbsp: &[u8]) -> Result<(u32, u32)> {
        let mut r = BitReader::new(rbsp);
        Ok((r.read_ue()?, r.read_ue()?))
    }

    pub fn parse(rbsp: &[u8], sps: &Sps) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let pps_pic_parameter_set_id = r.read_ue()?;
        let pps_seq_parameter_set_id = r.read_ue()?;
        if pps_pic_parameter_set_id > 63 || pps_seq_parameter_set_id > 15 {
            return Err(err("PPS ids out of range"));
        }
        if pps_seq_parameter_set_id != sps.sps_seq_parameter_set_id {
            return Err(err("PPS parsed against the wrong SPS"));
        }
        let dependent_slice_segments_enabled_flag = r.read_flag()?;
        let output_flag_present_flag = r.read_flag()?;
        let num_extra_slice_header_bits = r.read_bits(3)?;
        let sign_data_hiding_enabled_flag = r.read_flag()?;
        let cabac_init_present_flag = r.read_flag()?;
        let num_ref_idx_l0_default_active_minus1 = r.read_ue()?;
        let num_ref_idx_l1_default_active_minus1 = r.read_ue()?;
        if num_ref_idx_l0_default_active_minus1 > 14 || num_ref_idx_l1_default_active_minus1 > 14 {
            return Err(err("num_ref_idx_default_active_minus1 out of range"));
        }
        let init_qp_minus26 = r.read_se()?;
        let qp_bd_offset = 6 * sps.bit_depth_luma_minus8 as i32;
        if !(-(26 + qp_bd_offset)..=25).contains(&init_qp_minus26) {
            return Err(err("init_qp_minus26 out of range"));
        }
        let constrained_intra_pred_flag = r.read_flag()?;
        let transform_skip_enabled_flag = r.read_flag()?;
        let cu_qp_delta_enabled_flag = r.read_flag()?;
        let diff_cu_qp_delta_depth = if cu_qp_delta_enabled_flag {
            r.read_ue()?
        } else {
            0
        };
        if diff_cu_qp_delta_depth > sps.log2_diff_max_min_luma_coding_block_size {
            return Err(err("diff_cu_qp_delta_depth out of range"));
        }
        let pps_cb_qp_offset = r.read_se()?;
        let pps_cr_qp_offset = r.read_se()?;
        if !(-12..=12).contains(&pps_cb_qp_offset) || !(-12..=12).contains(&pps_cr_qp_offset) {
            return Err(err("PPS chroma QP offset out of range"));
        }
        let pps_slice_chroma_qp_offsets_present_flag = r.read_flag()?;
        let weighted_pred_flag = r.read_flag()?;
        let weighted_bipred_flag = r.read_flag()?;
        let transquant_bypass_enabled_flag = r.read_flag()?;
        let tiles_enabled_flag = r.read_flag()?;
        let entropy_coding_sync_enabled_flag = r.read_flag()?;
        let mut num_tile_columns_minus1 = 0;
        let mut num_tile_rows_minus1 = 0;
        let mut uniform_spacing_flag = true;
        let mut column_width_minus1 = Vec::new();
        let mut row_height_minus1 = Vec::new();
        let mut loop_filter_across_tiles_enabled_flag = true;
        if tiles_enabled_flag {
            num_tile_columns_minus1 = r.read_ue()?;
            num_tile_rows_minus1 = r.read_ue()?;
            if num_tile_columns_minus1 >= sps.pic_width_in_ctbs_y()
                || num_tile_rows_minus1 >= sps.pic_height_in_ctbs_y()
                || num_tile_columns_minus1 > 19
                || num_tile_rows_minus1 > 21
            {
                return Err(err("tile grid out of range"));
            }
            uniform_spacing_flag = r.read_flag()?;
            if !uniform_spacing_flag {
                for _ in 0..num_tile_columns_minus1 {
                    column_width_minus1.push(r.read_ue()?);
                }
                for _ in 0..num_tile_rows_minus1 {
                    row_height_minus1.push(r.read_ue()?);
                }
            }
            loop_filter_across_tiles_enabled_flag = r.read_flag()?;
        }
        // (6-3) / (6-4): the full column / row lists, last entry included.
        let fill =
            |explicit: &mut Vec<u32>, n_minus1: u32, size: u32, uniform: bool| -> Result<()> {
                let n = n_minus1 + 1;
                if uniform {
                    explicit.clear();
                    for i in 0..n {
                        explicit.push(((i + 1) * size) / n - (i * size) / n - 1);
                    }
                } else {
                    let used: u32 = explicit.iter().map(|w| w + 1).sum();
                    if used >= size {
                        return Err(err("explicit tile sizes exceed the picture"));
                    }
                    explicit.push(size - used - 1);
                }
                Ok(())
            };
        fill(
            &mut column_width_minus1,
            num_tile_columns_minus1,
            sps.pic_width_in_ctbs_y(),
            uniform_spacing_flag,
        )?;
        fill(
            &mut row_height_minus1,
            num_tile_rows_minus1,
            sps.pic_height_in_ctbs_y(),
            uniform_spacing_flag,
        )?;
        let pps_loop_filter_across_slices_enabled_flag = r.read_flag()?;
        let deblocking_filter_control_present_flag = r.read_flag()?;
        let mut deblocking_filter_override_enabled_flag = false;
        let mut pps_deblocking_filter_disabled_flag = false;
        let mut pps_beta_offset_div2 = 0;
        let mut pps_tc_offset_div2 = 0;
        if deblocking_filter_control_present_flag {
            deblocking_filter_override_enabled_flag = r.read_flag()?;
            pps_deblocking_filter_disabled_flag = r.read_flag()?;
            if !pps_deblocking_filter_disabled_flag {
                pps_beta_offset_div2 = r.read_se()?;
                pps_tc_offset_div2 = r.read_se()?;
                if !(-6..=6).contains(&pps_beta_offset_div2)
                    || !(-6..=6).contains(&pps_tc_offset_div2)
                {
                    return Err(err("PPS deblocking offsets out of range"));
                }
            }
        }
        let pps_scaling_list_data_present_flag = r.read_flag()?;
        let scaling_list = if pps_scaling_list_data_present_flag {
            ScalingList::parse(&mut r)?
        } else {
            sps.scaling_list.clone()
        };
        let lists_modification_present_flag = r.read_flag()?;
        let log2_parallel_merge_level_minus2 = r.read_ue()?;
        if log2_parallel_merge_level_minus2 + 2 > sps.ctb_log2_size_y() {
            return Err(err("log2_parallel_merge_level out of range"));
        }
        let slice_segment_header_extension_present_flag = r.read_flag()?;
        let mut pps = Pps {
            pps_pic_parameter_set_id,
            pps_seq_parameter_set_id,
            dependent_slice_segments_enabled_flag,
            output_flag_present_flag,
            num_extra_slice_header_bits,
            sign_data_hiding_enabled_flag,
            cabac_init_present_flag,
            num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_default_active_minus1,
            init_qp_minus26,
            constrained_intra_pred_flag,
            transform_skip_enabled_flag,
            cu_qp_delta_enabled_flag,
            diff_cu_qp_delta_depth,
            pps_cb_qp_offset,
            pps_cr_qp_offset,
            pps_slice_chroma_qp_offsets_present_flag,
            weighted_pred_flag,
            weighted_bipred_flag,
            transquant_bypass_enabled_flag,
            tiles_enabled_flag,
            entropy_coding_sync_enabled_flag,
            num_tile_columns_minus1,
            num_tile_rows_minus1,
            uniform_spacing_flag,
            column_width_minus1,
            row_height_minus1,
            loop_filter_across_tiles_enabled_flag,
            pps_loop_filter_across_slices_enabled_flag,
            deblocking_filter_control_present_flag,
            deblocking_filter_override_enabled_flag,
            pps_deblocking_filter_disabled_flag,
            pps_beta_offset_div2,
            pps_tc_offset_div2,
            pps_scaling_list_data_present_flag,
            scaling_list,
            lists_modification_present_flag,
            log2_parallel_merge_level_minus2,
            slice_segment_header_extension_present_flag,
            pps_range_extension_flag: false,
            log2_max_transform_skip_block_size_minus2: 0,
            cross_component_prediction_enabled_flag: false,
            chroma_qp_offset_list_enabled_flag: false,
            diff_cu_chroma_qp_offset_depth: 0,
            chroma_qp_offset_list_len_minus1: 0,
            cb_qp_offset_list: Vec::new(),
            cr_qp_offset_list: Vec::new(),
            log2_sao_offset_scale_luma: 0,
            log2_sao_offset_scale_chroma: 0,
        };
        // Extensions are optional; a truncated tail keeps the defaults.
        if !sps.profile_tier_level.knows_no_extensions() {
            let _ = pps.parse_extensions(&mut r);
        }
        Ok(pps)
    }

    fn parse_extensions(&mut self, r: &mut BitReader) -> Result<()> {
        if !r.read_flag()? {
            return Ok(());
        }
        self.pps_range_extension_flag = r.read_flag()?;
        r.skip_bits(3 + 4)?;
        if self.pps_range_extension_flag {
            if self.transform_skip_enabled_flag {
                self.log2_max_transform_skip_block_size_minus2 = r.read_ue()?;
            }
            self.cross_component_prediction_enabled_flag = r.read_flag()?;
            self.chroma_qp_offset_list_enabled_flag = r.read_flag()?;
            if self.chroma_qp_offset_list_enabled_flag {
                self.diff_cu_chroma_qp_offset_depth = r.read_ue()?;
                self.chroma_qp_offset_list_len_minus1 = r.read_ue()?;
                if self.chroma_qp_offset_list_len_minus1 > 5 {
                    return Err(err("chroma_qp_offset_list_len_minus1 out of range"));
                }
                for _ in 0..=self.chroma_qp_offset_list_len_minus1 {
                    self.cb_qp_offset_list.push(r.read_se()?);
                    self.cr_qp_offset_list.push(r.read_se()?);
                }
            }
            self.log2_sao_offset_scale_luma = r.read_ue()?;
            self.log2_sao_offset_scale_chroma = r.read_ue()?;
        }
        Ok(())
    }
}

/// HEVC `slice_type` (Table 7-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SliceType {
    B,
    P,
    #[default]
    I,
}

impl SliceType {
    pub fn from_raw(raw: u32) -> Result<Self> {
        match raw {
            0 => Ok(Self::B),
            1 => Ok(Self::P),
            2 => Ok(Self::I),
            _ => Err(err(format!("invalid HEVC slice_type {raw}"))),
        }
    }

    pub fn raw(self) -> u8 {
        match self {
            Self::B => 0,
            Self::P => 1,
            Self::I => 2,
        }
    }

    pub fn is_intra(self) -> bool {
        self == Self::I
    }

    pub fn is_b(self) -> bool {
        self == Self::B
    }
}

/// `pred_weight_table()` (7.3.6.3); index `[0]` is list 0, `[1]` list 1.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PredWeightTable {
    pub luma_log2_weight_denom: u32,
    pub delta_chroma_log2_weight_denom: i32,
    pub luma_weight_flag: [Vec<bool>; 2],
    pub chroma_weight_flag: [Vec<bool>; 2],
    /// `delta_luma_weight_lX` (0 when the flag is off).
    pub delta_luma_weight: [Vec<i16>; 2],
    /// `luma_offset_lX` (0 when the flag is off).
    pub luma_offset: [Vec<i16>; 2],
    /// `delta_chroma_weight_lX` (0 when the flag is off).
    pub delta_chroma_weight: [Vec<[i16; 2]>; 2],
    /// `delta_chroma_offset_lX` as coded.
    pub delta_chroma_offset: [Vec<[i16; 2]>; 2],
    /// Derived `ChromaOffsetLX` (7-56).
    pub chroma_offset: [Vec<[i16; 2]>; 2],
}

impl PredWeightTable {
    pub fn chroma_log2_weight_denom(&self) -> i32 {
        self.luma_log2_weight_denom as i32 + self.delta_chroma_log2_weight_denom
    }

    fn parse(r: &mut BitReader, sps: &Sps, num_active: [usize; 2], lists: usize) -> Result<Self> {
        let mut t = PredWeightTable {
            luma_log2_weight_denom: r.read_ue()?,
            ..Default::default()
        };
        if t.luma_log2_weight_denom > 7 {
            return Err(err("luma_log2_weight_denom out of range"));
        }
        let chroma = sps.chroma_array_type() != 0;
        if chroma {
            t.delta_chroma_log2_weight_denom = r.read_se()?;
            if !(0..=7).contains(&t.chroma_log2_weight_denom()) {
                return Err(err("ChromaLog2WeightDenom out of range"));
            }
        }
        let high_precision = sps.high_precision_offsets_enabled_flag;
        let wp_offset_half_range_c: i32 = 1
            << if high_precision {
                sps.bit_depth_chroma() - 1
            } else {
                7
            };
        let chroma_denom = t.chroma_log2_weight_denom();
        for l in 0..lists {
            let n = num_active[l];
            // Single-layer streams never reference a picture with the
            // current POC, so every flag is present.
            for _ in 0..n {
                t.luma_weight_flag[l].push(r.read_flag()?);
            }
            for _ in 0..n {
                t.chroma_weight_flag[l].push(chroma && r.read_flag()?);
            }
            for i in 0..n {
                let (mut dw, mut off) = (0, 0);
                if t.luma_weight_flag[l][i] {
                    dw = r.read_se()?;
                    off = r.read_se()?;
                    if !(-128..=127).contains(&dw) {
                        return Err(err("delta_luma_weight out of range"));
                    }
                }
                t.delta_luma_weight[l].push(dw as i16);
                t.luma_offset[l].push(off.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
                let (mut dcw, mut dco, mut co) = ([0i16; 2], [0i16; 2], [0i16; 2]);
                if t.chroma_weight_flag[l][i] {
                    for j in 0..2 {
                        let w = r.read_se()?;
                        let o = r.read_se()?;
                        if !(-128..=127).contains(&w) {
                            return Err(err("delta_chroma_weight out of range"));
                        }
                        let weight = (1 << chroma_denom) + w;
                        let off = (wp_offset_half_range_c
                            - ((wp_offset_half_range_c * weight) >> chroma_denom)
                            + o)
                            .clamp(-wp_offset_half_range_c, wp_offset_half_range_c - 1);
                        dcw[j] = w as i16;
                        dco[j] = o.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        co[j] = off as i16;
                    }
                }
                t.delta_chroma_weight[l].push(dcw);
                t.delta_chroma_offset[l].push(dco);
                t.chroma_offset[l].push(co);
            }
        }
        Ok(t)
    }
}

/// One long-term reference entry of a slice header, with derived values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LongTermRef {
    /// `PocLsbLt[i]`.
    pub poc_lsb_lt: u32,
    /// `UsedByCurrPicLt[i]`.
    pub used_by_curr_pic_lt: bool,
    pub delta_poc_msb_present_flag: bool,
    /// `DeltaPocMsbCycleLt[i]` (accumulated, 7-52).
    pub delta_poc_msb_cycle_lt: u32,
}

/// Slice segment header (7.3.6.1). Dependent slice segments carry the
/// fields of their independent slice segment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SliceSegmentHeader {
    pub nal_unit_type: u8,
    pub temporal_id: u8,
    pub first_slice_segment_in_pic_flag: bool,
    pub no_output_of_prior_pics_flag: bool,
    pub slice_pic_parameter_set_id: u32,
    pub dependent_slice_segment_flag: bool,
    pub slice_segment_address: u32,
    pub slice_type: SliceType,
    pub pic_output_flag: bool,
    pub colour_plane_id: u8,
    pub slice_pic_order_cnt_lsb: u32,
    pub short_term_ref_pic_set_sps_flag: bool,
    pub short_term_ref_pic_set_idx: u32,
    /// The short-term RPS in effect (from the SPS or coded in the header).
    pub st_rps: StRefPicSet,
    /// Bits of the `st_ref_pic_set()` coded in this header (0 if from the SPS).
    pub st_rps_bits: u32,
    pub num_long_term_sps: u32,
    pub num_long_term_pics: u32,
    pub long_term_refs: Vec<LongTermRef>,
    pub slice_temporal_mvp_enabled_flag: bool,
    pub slice_sao_luma_flag: bool,
    pub slice_sao_chroma_flag: bool,
    pub num_ref_idx_active_override_flag: bool,
    pub num_ref_idx_l0_active_minus1: u32,
    pub num_ref_idx_l1_active_minus1: u32,
    pub ref_pic_list_modification_flag: [bool; 2],
    pub list_entry: [Vec<u32>; 2],
    pub mvd_l1_zero_flag: bool,
    pub cabac_init_flag: bool,
    pub collocated_from_l0_flag: bool,
    pub collocated_ref_idx: u32,
    pub pred_weight_table: Option<PredWeightTable>,
    pub five_minus_max_num_merge_cand: u32,
    pub slice_qp_delta: i32,
    pub slice_cb_qp_offset: i32,
    pub slice_cr_qp_offset: i32,
    pub cu_chroma_qp_offset_enabled_flag: bool,
    pub deblocking_filter_override_flag: bool,
    pub slice_deblocking_filter_disabled_flag: bool,
    pub slice_beta_offset_div2: i32,
    pub slice_tc_offset_div2: i32,
    pub slice_loop_filter_across_slices_enabled_flag: bool,
    pub num_entry_point_offsets: u32,
    pub offset_len_minus1: u32,
    pub entry_point_offset_minus1: Vec<u32>,
    pub slice_segment_header_extension_length: u32,
    /// RBSP bits (after the 2-byte NAL header) up to and including
    /// `byte_alignment()`: `slice_data()` starts at byte `header_bit_size / 8`.
    pub header_bit_size: usize,
}

/// `Ceil(Log2(n))`.
fn ceil_log2(n: u32) -> u32 {
    if n <= 1 {
        0
    } else {
        32 - (n - 1).leading_zeros()
    }
}

impl SliceSegmentHeader {
    pub fn is_irap(&self) -> bool {
        is_irap(self.nal_unit_type)
    }

    pub fn is_idr(&self) -> bool {
        is_idr(self.nal_unit_type)
    }

    /// Peek `(first_slice_segment_in_pic_flag, slice_pic_parameter_set_id)`.
    pub fn peek_pps_id(rbsp: &[u8], nal_unit_type: u8) -> Result<(bool, u32)> {
        let mut r = BitReader::new(rbsp);
        let first = r.read_flag()?;
        if is_irap(nal_unit_type) {
            r.read_flag()?;
        }
        Ok((first, r.read_ue()?))
    }

    /// `NumPicTotalCurr` (7-55).
    pub fn num_pic_total_curr(&self) -> u32 {
        self.st_rps.num_used()
            + self
                .long_term_refs
                .iter()
                .filter(|l| l.used_by_curr_pic_lt)
                .count() as u32
    }

    /// Byte offset of `slice_data()` from the start of the NAL unit
    /// (2-byte header included), counted without emulation prevention.
    pub fn slice_data_byte_offset(&self) -> usize {
        2 + self.header_bit_size / 8
    }

    /// Parse a slice segment header. `prev` is the previous independent
    /// slice segment header of the same picture, required for dependent
    /// slice segments.
    pub fn parse(
        rbsp: &[u8],
        nal: &HevcNalHeader,
        sps: &Sps,
        pps: &Pps,
        prev: Option<&SliceSegmentHeader>,
    ) -> Result<Self> {
        let mut r = BitReader::new(rbsp);
        let nal_unit_type = nal.nal_unit_type;
        let first_slice_segment_in_pic_flag = r.read_flag()?;
        let no_output_of_prior_pics_flag = is_irap(nal_unit_type) && r.read_flag()?;
        let slice_pic_parameter_set_id = r.read_ue()?;
        if slice_pic_parameter_set_id != pps.pps_pic_parameter_set_id {
            return Err(err("slice parsed against the wrong PPS"));
        }
        let mut dependent_slice_segment_flag = false;
        let mut slice_segment_address = 0;
        if !first_slice_segment_in_pic_flag {
            if pps.dependent_slice_segments_enabled_flag {
                dependent_slice_segment_flag = r.read_flag()?;
            }
            let size = sps.pic_size_in_ctbs_y();
            slice_segment_address = r.read_bits(ceil_log2(size))?;
            if slice_segment_address >= size {
                return Err(err("slice_segment_address out of range"));
            }
        }
        let mut sh = if dependent_slice_segment_flag {
            let prev = prev.ok_or_else(|| err("dependent slice segment without a slice"))?;
            SliceSegmentHeader {
                num_entry_point_offsets: 0,
                offset_len_minus1: 0,
                entry_point_offset_minus1: Vec::new(),
                slice_segment_header_extension_length: 0,
                ..prev.clone()
            }
        } else {
            SliceSegmentHeader::default()
        };
        sh.nal_unit_type = nal_unit_type;
        sh.temporal_id = nal.temporal_id();
        sh.first_slice_segment_in_pic_flag = first_slice_segment_in_pic_flag;
        sh.no_output_of_prior_pics_flag = no_output_of_prior_pics_flag;
        sh.slice_pic_parameter_set_id = slice_pic_parameter_set_id;
        sh.dependent_slice_segment_flag = dependent_slice_segment_flag;
        sh.slice_segment_address = slice_segment_address;
        if !dependent_slice_segment_flag {
            sh.parse_independent(&mut r, sps, pps)?;
        }
        if pps.tiles_enabled_flag || pps.entropy_coding_sync_enabled_flag {
            sh.num_entry_point_offsets = r.read_ue()?;
            let max = if pps.tiles_enabled_flag && pps.entropy_coding_sync_enabled_flag {
                (pps.num_tile_columns_minus1 + 1) * sps.pic_height_in_ctbs_y()
            } else if pps.tiles_enabled_flag {
                (pps.num_tile_columns_minus1 + 1) * (pps.num_tile_rows_minus1 + 1)
            } else {
                sps.pic_height_in_ctbs_y()
            };
            if sh.num_entry_point_offsets > max {
                return Err(err("num_entry_point_offsets out of range"));
            }
            if sh.num_entry_point_offsets > 0 {
                sh.offset_len_minus1 = r.read_ue()?;
                if sh.offset_len_minus1 > 31 {
                    return Err(err("offset_len_minus1 out of range"));
                }
                for _ in 0..sh.num_entry_point_offsets {
                    sh.entry_point_offset_minus1
                        .push(r.read_bits(sh.offset_len_minus1 + 1)?);
                }
            }
        }
        if pps.slice_segment_header_extension_present_flag {
            sh.slice_segment_header_extension_length = r.read_ue()?;
            if sh.slice_segment_header_extension_length > 256 {
                return Err(err("slice_segment_header_extension_length out of range"));
            }
            r.skip_bits(8 * sh.slice_segment_header_extension_length as usize)?;
        }
        // byte_alignment(): one bit equal to 1, then zeros.
        if !r.read_flag()? {
            return Err(err("slice header byte_alignment() bit is 0"));
        }
        while !r.is_byte_aligned() {
            r.read_flag()?;
        }
        sh.header_bit_size = r.position();
        Ok(sh)
    }

    fn parse_independent(&mut self, r: &mut BitReader, sps: &Sps, pps: &Pps) -> Result<()> {
        r.skip_bits(pps.num_extra_slice_header_bits as usize)?; // slice_reserved_flag
        self.slice_type = SliceType::from_raw(r.read_ue()?)?;
        if is_irap(self.nal_unit_type) && !self.slice_type.is_intra() {
            return Err(err("IRAP picture with a non-I slice"));
        }
        self.pic_output_flag = !pps.output_flag_present_flag || r.read_flag()?;
        if sps.separate_colour_plane_flag {
            self.colour_plane_id = r.read_bits(2)? as u8;
        }
        if !is_idr(self.nal_unit_type) {
            self.slice_pic_order_cnt_lsb =
                r.read_bits(sps.log2_max_pic_order_cnt_lsb_minus4 + 4)?;
            self.short_term_ref_pic_set_sps_flag = r.read_flag()?;
            let num_sets = sps.short_term_ref_pic_sets.len();
            if !self.short_term_ref_pic_set_sps_flag {
                let start = r.position();
                self.st_rps =
                    StRefPicSet::parse(r, num_sets, num_sets, &sps.short_term_ref_pic_sets)?;
                self.st_rps_bits = (r.position() - start) as u32;
            } else {
                if num_sets == 0 {
                    return Err(err("slice selects an SPS RPS but the SPS has none"));
                }
                if num_sets > 1 {
                    self.short_term_ref_pic_set_idx = r.read_bits(ceil_log2(num_sets as u32))?;
                }
                self.st_rps = sps
                    .short_term_ref_pic_sets
                    .get(self.short_term_ref_pic_set_idx as usize)
                    .cloned()
                    .ok_or_else(|| err("short_term_ref_pic_set_idx out of range"))?;
            }
            if sps.long_term_ref_pics_present_flag {
                let num_lt_sps = sps.lt_ref_pic_poc_lsb_sps.len() as u32;
                if num_lt_sps > 0 {
                    self.num_long_term_sps = r.read_ue()?;
                    if self.num_long_term_sps > num_lt_sps {
                        return Err(err("num_long_term_sps out of range"));
                    }
                }
                self.num_long_term_pics = r.read_ue()?;
                if self.num_long_term_sps + self.num_long_term_pics > 32 {
                    return Err(err("too many long-term pictures"));
                }
                let total = self.num_long_term_sps + self.num_long_term_pics;
                for i in 0..total {
                    let mut lt = LongTermRef::default();
                    if i < self.num_long_term_sps {
                        let idx = if num_lt_sps > 1 {
                            r.read_bits(ceil_log2(num_lt_sps))? as usize
                        } else {
                            0
                        };
                        if idx >= num_lt_sps as usize {
                            return Err(err("lt_idx_sps out of range"));
                        }
                        lt.poc_lsb_lt = sps.lt_ref_pic_poc_lsb_sps[idx];
                        lt.used_by_curr_pic_lt = sps.used_by_curr_pic_lt_sps_flag[idx];
                    } else {
                        lt.poc_lsb_lt = r.read_bits(sps.log2_max_pic_order_cnt_lsb_minus4 + 4)?;
                        lt.used_by_curr_pic_lt = r.read_flag()?;
                    }
                    lt.delta_poc_msb_present_flag = r.read_flag()?;
                    let mut cycle = if lt.delta_poc_msb_present_flag {
                        r.read_ue()?
                    } else {
                        0
                    };
                    // (7-52)
                    if i != 0 && i != self.num_long_term_sps {
                        cycle = cycle.saturating_add(
                            self.long_term_refs[i as usize - 1].delta_poc_msb_cycle_lt,
                        );
                    }
                    lt.delta_poc_msb_cycle_lt = cycle;
                    self.long_term_refs.push(lt);
                }
            }
            if sps.sps_temporal_mvp_enabled_flag {
                self.slice_temporal_mvp_enabled_flag = r.read_flag()?;
            }
        }
        if sps.sample_adaptive_offset_enabled_flag {
            self.slice_sao_luma_flag = r.read_flag()?;
            if sps.chroma_array_type() != 0 {
                self.slice_sao_chroma_flag = r.read_flag()?;
            }
        }
        self.collocated_from_l0_flag = true;
        if !self.slice_type.is_intra() {
            self.num_ref_idx_l0_active_minus1 = pps.num_ref_idx_l0_default_active_minus1;
            self.num_ref_idx_l1_active_minus1 = pps.num_ref_idx_l1_default_active_minus1;
            self.num_ref_idx_active_override_flag = r.read_flag()?;
            if self.num_ref_idx_active_override_flag {
                self.num_ref_idx_l0_active_minus1 = r.read_ue()?;
                if self.slice_type.is_b() {
                    self.num_ref_idx_l1_active_minus1 = r.read_ue()?;
                }
            }
            if self.num_ref_idx_l0_active_minus1 > 14 || self.num_ref_idx_l1_active_minus1 > 14 {
                return Err(err("num_ref_idx_active_minus1 out of range"));
            }
            if !self.slice_type.is_b() {
                self.num_ref_idx_l1_active_minus1 = 0;
            }
            let total = self.num_pic_total_curr();
            if total == 0 {
                return Err(err("P/B slice with an empty current reference set"));
            }
            if pps.lists_modification_present_flag && total > 1 {
                let bits = ceil_log2(total);
                let lists = if self.slice_type.is_b() { 2 } else { 1 };
                let counts = [
                    self.num_ref_idx_l0_active_minus1,
                    self.num_ref_idx_l1_active_minus1,
                ];
                for l in 0..lists {
                    self.ref_pic_list_modification_flag[l] = r.read_flag()?;
                    if self.ref_pic_list_modification_flag[l] {
                        for _ in 0..=counts[l] {
                            let e = r.read_bits(bits)?;
                            if e >= total {
                                return Err(err("list_entry out of range"));
                            }
                            self.list_entry[l].push(e);
                        }
                    }
                }
            }
            if self.slice_type.is_b() {
                self.mvd_l1_zero_flag = r.read_flag()?;
            }
            if pps.cabac_init_present_flag {
                self.cabac_init_flag = r.read_flag()?;
            }
            if self.slice_temporal_mvp_enabled_flag {
                if self.slice_type.is_b() {
                    self.collocated_from_l0_flag = r.read_flag()?;
                }
                let active = if self.collocated_from_l0_flag {
                    self.num_ref_idx_l0_active_minus1
                } else {
                    self.num_ref_idx_l1_active_minus1
                };
                if active > 0 {
                    self.collocated_ref_idx = r.read_ue()?;
                    if self.collocated_ref_idx > active {
                        return Err(err("collocated_ref_idx out of range"));
                    }
                }
            }
            if (pps.weighted_pred_flag && self.slice_type == SliceType::P)
                || (pps.weighted_bipred_flag && self.slice_type.is_b())
            {
                let lists = if self.slice_type.is_b() { 2 } else { 1 };
                self.pred_weight_table = Some(PredWeightTable::parse(
                    r,
                    sps,
                    [
                        self.num_ref_idx_l0_active_minus1 as usize + 1,
                        self.num_ref_idx_l1_active_minus1 as usize + 1,
                    ],
                    lists,
                )?);
            }
            self.five_minus_max_num_merge_cand = r.read_ue()?;
            if self.five_minus_max_num_merge_cand > 4 {
                return Err(err("five_minus_max_num_merge_cand out of range"));
            }
        }
        self.slice_qp_delta = r.read_se()?;
        if pps.pps_slice_chroma_qp_offsets_present_flag {
            self.slice_cb_qp_offset = r.read_se()?;
            self.slice_cr_qp_offset = r.read_se()?;
            if !(-12..=12).contains(&self.slice_cb_qp_offset)
                || !(-12..=12).contains(&self.slice_cr_qp_offset)
            {
                return Err(err("slice chroma QP offset out of range"));
            }
        }
        if pps.chroma_qp_offset_list_enabled_flag {
            self.cu_chroma_qp_offset_enabled_flag = r.read_flag()?;
        }
        if pps.deblocking_filter_override_enabled_flag {
            self.deblocking_filter_override_flag = r.read_flag()?;
        }
        self.slice_deblocking_filter_disabled_flag = pps.pps_deblocking_filter_disabled_flag;
        self.slice_beta_offset_div2 = pps.pps_beta_offset_div2;
        self.slice_tc_offset_div2 = pps.pps_tc_offset_div2;
        if self.deblocking_filter_override_flag {
            self.slice_deblocking_filter_disabled_flag = r.read_flag()?;
            if !self.slice_deblocking_filter_disabled_flag {
                self.slice_beta_offset_div2 = r.read_se()?;
                self.slice_tc_offset_div2 = r.read_se()?;
                if !(-6..=6).contains(&self.slice_beta_offset_div2)
                    || !(-6..=6).contains(&self.slice_tc_offset_div2)
                {
                    return Err(err("slice deblocking offsets out of range"));
                }
            }
        }
        self.slice_loop_filter_across_slices_enabled_flag =
            pps.pps_loop_filter_across_slices_enabled_flag;
        if pps.pps_loop_filter_across_slices_enabled_flag
            && (self.slice_sao_luma_flag
                || self.slice_sao_chroma_flag
                || !self.slice_deblocking_filter_disabled_flag)
        {
            self.slice_loop_filter_across_slices_enabled_flag = r.read_flag()?;
        }
        Ok(())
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
        pub fn u(&mut self, n: u32, v: u64) -> &mut Self {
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
            self.u(1, b as u64)
        }
        pub fn ue(&mut self, v: u32) -> &mut Self {
            let x = v as u64 + 1;
            let len = 64 - x.leading_zeros();
            self.u(len - 1, 0);
            self.u(len, x)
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
        /// rbsp_trailing_bits() / byte_alignment()
        pub fn trailing(&mut self) -> Vec<u8> {
            self.u(1, 1);
            while !self.bit.is_multiple_of(8) {
                self.u(1, 0);
            }
            self.bytes.clone()
        }
    }

    pub(crate) fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    // x265 4.3, 330x250 yuv420p, `scaling-list=default`.
    const X265_VPS: &str = "40010c01ffff01600000030090000003000003003c959409";
    const X265_SPS: &str =
        "42010101600000030090000003000003003ca00a88040724996565924e5780b4040000030004000003007820";
    const X265_PPS: &str = "4401c172b46240";

    fn rbsp(nal_hex: &str) -> Vec<u8> {
        crate::bitstream::rbsp_from_ebsp(&hex(nal_hex)[2..])
    }

    pub(crate) fn sample_sps_8bit() -> Sps {
        Sps::parse(&rbsp(X265_SPS)).unwrap()
    }

    #[test]
    fn nal_header_fields() {
        let h = HevcNalHeader::parse(&[0x42, 0x01, 0xaa]).unwrap();
        assert_eq!(
            (h.nal_unit_type, h.nuh_layer_id, h.temporal_id()),
            (NAL_SPS, 0, 0)
        );
        let h = HevcNalHeader::parse(&[0x27, 0x0b]).unwrap();
        assert_eq!(
            (h.nal_unit_type, h.nuh_layer_id, h.nuh_temporal_id_plus1),
            (19, 33, 3)
        );
        assert_eq!(h.to_bytes(), [0x27, 0x0b]);
        assert!(HevcNalHeader::parse(&[0x40, 0x00]).is_err()); // temporal_id_plus1 == 0
        assert!(HevcNalHeader::parse(&[0xc0, 0x01]).is_err()); // forbidden bit
        assert!(HevcNalHeader::parse(&[0x40]).is_err());
        assert!(is_irap(NAL_CRA_NUT) && !is_irap(NAL_RASL_R) && is_slice(NAL_RADL_N));
        assert!(is_sub_layer_non_ref(NAL_TRAIL_N) && !is_sub_layer_non_ref(NAL_TRAIL_R));
    }

    #[test]
    fn parses_x265_parameter_sets() {
        let vps = Vps::parse(&rbsp(X265_VPS)).unwrap();
        assert_eq!(vps.vps_max_sub_layers_minus1, 0);
        assert_eq!(vps.profile_tier_level.general_profile_idc, 1);
        assert_eq!(vps.profile_tier_level.general_level_idc, 60);
        let sps = sample_sps_8bit();
        assert_eq!(sps.profile_tier_level.general_profile_idc, 1);
        assert!(sps.profile_tier_level.is_profile(1));
        assert_eq!((sps.coded_width(), sps.coded_height()), (336, 256));
        assert_eq!((sps.cropped_width(), sps.cropped_height()), (330, 250));
        assert_eq!((sps.crop_left(), sps.crop_top()), (0, 0));
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.bit_depth_luma(), 8);
        assert!(sps.scaling_list_enabled_flag && !sps.sps_scaling_list_data_present_flag);
        assert_eq!(sps.scaling_list, ScalingList::default_lists());
        assert_eq!(sps.transfer(), TransferFunction::Sdr);
        let pps = Pps::parse(&rbsp(X265_PPS), &sps).unwrap();
        assert_eq!(pps.pps_pic_parameter_set_id, 0);
        assert_eq!(pps.scaling_list, ScalingList::default_lists());
        assert_eq!(pps.column_width_minus1, [sps.pic_width_in_ctbs_y() - 1]);
        assert_eq!(Pps::peek_ids(&rbsp(X265_PPS)).unwrap(), (0, 0));
        assert_eq!(Sps::peek_id(&rbsp(X265_SPS)).unwrap(), 0);
    }

    #[test]
    fn hvcc_round_trip() {
        let nals = [hex(X265_VPS), hex(X265_SPS), hex(X265_PPS)];
        let refs: Vec<&[u8]> = nals.iter().map(|n| n.as_slice()).collect();
        let cfg = HvccConfig::from_parameter_sets(4, &refs);
        assert_eq!(cfg.general_profile_idc, 1);
        assert_eq!(cfg.general_level_idc, 60);
        let bytes = cfg.to_bytes();
        assert_eq!(
            bytes.len(),
            23 + 3 * 5 + nals.iter().map(|n| n.len()).sum::<usize>()
        );
        let parsed = HvccConfig::parse(&bytes).unwrap();
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.nal_length_size, 4);
        assert_eq!(parsed.vps(), vec![nals[0].clone()]);
        assert_eq!(parsed.sps(), vec![nals[1].clone()]);
        assert_eq!(parsed.pps(), vec![nals[2].clone()]);
        assert_eq!(parsed.parameter_sets(), nals.to_vec());
        assert!(HvccConfig::parse(&bytes[..bytes.len() - 1]).is_err());
        assert!(HvccConfig::parse(&bytes[..10]).is_err());
        let mut bad = bytes.clone();
        bad[21] = (bad[21] & !3) | 2;
        assert!(HvccConfig::parse(&bad).is_err());
    }

    #[test]
    fn diagonal_scan_and_default_lists_match_spec_raster() {
        assert_eq!(
            DIAG_SCAN_4X4,
            [0, 4, 1, 8, 5, 2, 12, 9, 6, 3, 13, 10, 7, 14, 11, 15]
        );
        assert_eq!(&DIAG_SCAN_8X8[..10], &[0, 8, 1, 16, 9, 2, 24, 17, 10, 3]);
        // Table 7-6 intra default in raster order (as FFmpeg stores it).
        let intra_raster: [u8; 64] = [
            16, 16, 16, 16, 17, 18, 21, 24, 16, 16, 16, 16, 17, 19, 22, 25, 16, 16, 17, 18, 20, 22,
            25, 29, 16, 16, 18, 21, 24, 27, 31, 36, 17, 17, 20, 24, 30, 35, 41, 47, 18, 19, 22, 27,
            35, 44, 54, 65, 21, 22, 25, 31, 41, 54, 70, 88, 24, 25, 29, 36, 47, 65, 88, 115,
        ];
        let d = ScalingList::default_lists();
        assert_eq!(d.lists[1][0], intra_raster);
        assert_eq!(d.lists[3][0], intra_raster);
        assert_eq!(d.lists[2][4][63], 91);
        assert_eq!(d.list_4x4(5), [16; 16]);
        assert_eq!(d.dc, [[16; 6]; 2]);
    }

    /// Write `profile_tier_level(1, n)` for `profile`.
    fn write_ptl(w: &mut BitWriter, profile: u8, n: u8) {
        w.u(2, 0).f(false).u(5, profile as u64);
        w.u(32, 1u64 << (31 - profile));
        w.f(true).f(false).f(false).f(true).u(43, 0).u(1, 0);
        w.u(8, 120);
        for _ in 0..n {
            w.f(false).f(true);
        }
        if n > 0 {
            w.u(2 * (8 - n as u32), 0);
        }
        for _ in 0..n {
            w.u(8, 90); // sub_layer_level_idc
        }
    }

    /// Main10 HDR10 1920x1080 SPS: conformance crop, two temporal layers,
    /// custom scaling lists, inter-predicted RPS, long-term pictures, VUI
    /// with BT.2020 / PQ and an HRD.
    /// [`write_main10_sps`] as a unit of a stream.
    pub(crate) fn main10_sps_nal() -> Vec<u8> {
        let mut nal = vec![NAL_SPS << 1, 1];
        crate::bitstream::ebsp_from_rbsp(&write_main10_sps(), &mut nal);
        nal
    }

    fn write_main10_sps() -> Vec<u8> {
        write_sps_of(2)
    }
    /// With a range extension, which only profiles from 4 on have.
    fn write_sps_of(profile: u8) -> Vec<u8> {
        let mut w = BitWriter::new();
        let n = 1; // sps_max_sub_layers_minus1
        w.u(4, 0).u(3, n as u64).f(true);
        write_ptl(&mut w, profile, n);
        w.ue(0).ue(1).ue(1920).ue(1088);
        w.f(true).ue(0).ue(0).ue(0).ue(4); // conf window: bottom 8 rows
        w.ue(2).ue(2).ue(4); // 10-bit, MaxPicOrderCntLsb 256
        w.f(true);
        for (dpb, reorder) in [(3, 1), (4, 2)] {
            w.ue(dpb).ue(reorder).ue(0);
        }
        w.ue(0).ue(3).ue(0).ue(3).ue(1).ue(1); // CTB 64, TB 4..32
        w.f(true).f(true); // scaling lists, coded
        for size_id in 0..4 {
            let step = if size_id == 3 { 3 } else { 1 };
            let coefs = if size_id == 0 { 16 } else { 64 };
            for matrix_id in (0..6).step_by(step) {
                if matrix_id == 0 {
                    w.f(true);
                    if size_id > 1 {
                        w.se(12); // dc = 20
                    }
                    // nextCoef starts at 8 (or the DC) and rises by 1.
                    let start = if size_id > 1 { 20 } else { 8 };
                    for i in 0..coefs {
                        let target = 9 + i;
                        let prev = if i == 0 { start } else { 8 + i };
                        w.se(target - prev);
                    }
                } else if matrix_id == 3 && size_id == 1 {
                    w.f(false).ue(0); // default inter list
                } else {
                    w.f(false).ue(1); // copy the previous matrix
                }
            }
        }
        w.f(true).f(true).f(false); // amp, sao, no pcm
        w.ue(2);
        w.ue(2).ue(0).ue(0).f(true).ue(1).f(true); // set 0: S0 = [-1, -3]
        w.f(true).f(false).ue(1).f(true).f(true).f(true); // set 1: predicted, deltaRps = +2
        w.f(true).ue(1).u(8, 5).f(true); // one SPS long-term picture
        w.f(true).f(true);
        w.f(true); // VUI
        w.f(false).f(false);
        w.f(true).u(3, 5).f(false).f(true).u(8, 9).u(8, 16).u(8, 9);
        w.f(true).ue(2).ue(2); // chroma samples beside the top left luma one
        w.f(false).f(false).f(false).f(false);
        w.f(true).u(32, 1001).u(32, 60000).f(false).f(true);
        // hrd_parameters(1, 1): NAL HRD only.
        w.f(true)
            .f(false)
            .f(false)
            .u(4, 1)
            .u(4, 2)
            .u(5, 23)
            .u(5, 23)
            .u(5, 23);
        for _ in 0..=n {
            w.f(true).ue(0).ue(0).ue(1000).ue(2000).f(false);
        }
        w.f(false); // bitstream_restriction_flag
        w.f(true).f(true).u(7, 0); // sps_range_extension
        w.u(9, 0b0_0000_0100); // only high_precision_offsets_enabled_flag
        w.trailing()
    }

    /// Insert emulation-prevention bytes (`00 00 0x` -> `00 00 03 0x`).
    fn ebsp(rbsp: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut zeros = 0;
        for &b in rbsp {
            if zeros >= 2 && b <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        out
    }

    #[test]
    fn prefix_and_suffix_sei_hdr10() {
        // min luminance 0.0050 cd/m² = 50: `00 00 00 32` needs an EPB.
        let rbsp = super::super::tests::hdr10_sei_rbsp(1000, 50, 1000, 400);
        let payload = ebsp(&rbsp);
        assert!(payload.len() > rbsp.len());
        for nal_type in [NAL_PREFIX_SEI, NAL_SUFFIX_SEI] {
            let mut nal = HevcNalHeader {
                nal_unit_type: nal_type,
                nuh_layer_id: 0,
                nuh_temporal_id_plus1: 1,
            }
            .to_bytes()
            .to_vec();
            nal.extend_from_slice(&payload);
            let hdr = sei_hdr_metadata(&nal).expect("HDR10 SEI");
            assert_eq!(hdr.max_cll, Some(1000));
            assert_eq!(hdr.max_fall, Some(400));
            assert_eq!(hdr.mastering_max_luminance, Some(1000.0));
            assert_eq!(hdr.mastering_min_luminance, Some(0.005));
        }
        // Not an SEI unit / an SEI without HDR messages.
        assert_eq!(sei_hdr_metadata(&[NAL_SPS << 1, 1, 0x80]), None);
        assert_eq!(
            sei_hdr_metadata(&[NAL_PREFIX_SEI << 1, 1, 1, 1, 0, 0x80]),
            None
        );
    }

    #[test]
    fn dynamic_hdr_sei_and_dovi_unspec62() {
        let t35 = super::super::tests::hdr10_plus_t35_payload(
            1,
            4_000_000,
            [10_000, 9_000, 8_000],
            3_000,
            &[],
            Some((128, 256, &[512])),
        );
        let mut rbsp = vec![
            super::super::SEI_USER_DATA_REGISTERED_ITU_T_T35 as u8,
            t35.len() as u8,
        ];
        rbsp.extend_from_slice(&t35);
        rbsp.push(0x80);
        let payload = ebsp(&rbsp);
        for nal_type in [NAL_PREFIX_SEI, NAL_SUFFIX_SEI] {
            let mut nal = HevcNalHeader {
                nal_unit_type: nal_type,
                nuh_layer_id: 0,
                nuh_temporal_id_plus1: 1,
            }
            .to_bytes()
            .to_vec();
            nal.extend_from_slice(&payload);
            let meta = sei_dynamic_hdr_metadata(&nal).expect("HDR10+ SEI");
            match meta {
                super::super::DynamicHdrMetadata::Hdr10Plus(h) => {
                    assert_eq!(h.maxscl, [10_000, 9_000, 8_000]);
                    assert_eq!(h.knee_point, Some((128, 256)));
                    assert_eq!(h.bezier_anchors, [512]);
                }
                other => panic!("expected HDR10+, got {other:?}"),
            }
            assert!(!is_dolby_vision_rpu_nal(&nal));
        }

        // Dolby Vision RPU NAL type 62 (UNSPEC62), below. First: what is left
        // of an SEI unit without its HDR10+.
        let unit = |rbsp: &[u8]| [&[NAL_PREFIX_SEI << 1, 1][..], &ebsp(rbsp)].concat();
        let t35 = &rbsp[..rbsp.len() - 1];
        let light = [144, 4, 0, 0, 1, 0];
        assert_eq!(without_hdr10_plus(&unit(&rbsp)), None, "nothing else in it");
        let both = [&light[..], t35, &light, &[0x80]].concat();
        let left = [&light[..], &light, &[0x80]].concat();
        assert_eq!(without_hdr10_plus(&unit(&both)).unwrap(), unit(&left));
        // Another T.35 message, a cut one and a picture stay as they are.
        for kept in [
            unit(&[4, 3, 0xb5, 0, 0x31, 0x80]),
            unit(&[4, 90, 0xb5, 0, 0x3c, 0, 1, 4]),
            unit(&[&light[..], &[0x80]].concat()),
            vec![NAL_TRAIL_R << 1, 1, 4, 6, 0xb5, 0, 0x3c, 0, 1, 4],
        ] {
            let same = without_hdr10_plus(&kept);
            assert!(matches!(same, Some(Cow::Borrowed(n)) if n == kept));
        }

        let mut dv_nal = HevcNalHeader {
            nal_unit_type: NAL_UNSPEC62,
            nuh_layer_id: 0,
            nuh_temporal_id_plus1: 1,
        }
        .to_bytes()
        .to_vec();
        dv_nal.extend_from_slice(&[0x7C, 0x01, 0x19, 0x08]);
        assert!(is_dolby_vision_rpu_nal(&dv_nal));
        assert_eq!(
            sei_dynamic_hdr_metadata(&dv_nal),
            Some(super::super::DynamicHdrMetadata::DolbyVision(
                super::super::DolbyVisionRpuMarker {
                    source: super::super::DolbyVisionRpuSource::HevcUnspec62,
                    payload_len: 4,
                }
            ))
        );
        // Existing static HDR metadata helper stays None for UNSPEC62.
        assert_eq!(sei_hdr_metadata(&dv_nal), None);
        assert_eq!(sei_dynamic_hdr_metadata(&[NAL_SPS << 1, 1, 0x80]), None);
    }

    #[test]
    fn vui_sar_and_full_range() {
        let sps = Sps::parse(&write_main10_sps()).unwrap();
        // write_main10_sps: no aspect_ratio_info, limited range, BT.2020/PQ.
        assert_eq!(sps.sar(), None);
        assert_eq!(sps.color_range(), Some(ColorRange::Limited));
        assert_eq!(sps.signalled_transfer(), Some(TransferFunction::Pq));
        assert_eq!(sps.signalled_color_space(), Some(ColorSpace::Bt2020));

        // A minimal Main SPS with a VUI: aspect_ratio_idc, full range.
        let write = |idc: u8| {
            let mut w = BitWriter::new();
            w.u(4, 0).u(3, 0).f(true);
            write_ptl(&mut w, 1, 0);
            w.ue(0).ue(1).ue(1920).ue(1080).f(false);
            w.ue(0).ue(0).ue(4);
            w.f(false).ue(4).ue(2).ue(0);
            w.ue(0).ue(3).ue(0).ue(3).ue(1).ue(1);
            w.f(false).f(false).f(false).f(false);
            w.ue(0).f(false).f(false).f(false);
            w.f(true); // vui_parameters_present_flag
            w.f(true).u(8, idc as u64);
            if idc == 255 {
                w.u(16, 4).u(16, 3);
            }
            w.f(false);
            w.f(true).u(3, 5).f(true).f(false); // full range, no colour description
            w.f(false)
                .f(false)
                .f(false)
                .f(false)
                .f(false)
                .f(false)
                .f(false);
            w.f(false); // sps_extension_present_flag
            w.trailing()
        };
        let sps = Sps::parse(&write(255)).unwrap();
        assert!(sps.vui.is_some());
        assert_eq!(sps.sar(), Some((4, 3)));
        assert_eq!(sps.color_range(), Some(ColorRange::Full));
        assert_eq!(sps.signalled_transfer(), None);
        assert_eq!(sps.color_space(), ColorSpace::Bt709);
        let sig = sps.color_signal();
        assert_eq!(
            (sig.color_space, sig.transfer, sig.color_range, sig.sar),
            (None, None, Some(ColorRange::Full), Some((4, 3)))
        );
        assert_eq!(Sps::parse(&write(14)).unwrap().sar(), Some((4, 3)));
        assert_eq!(Sps::parse(&write(3)).unwrap().sar(), Some((10, 11)));
    }

    #[test]
    fn parses_main10_hdr10_sps() {
        let sps = Sps::parse(&write_main10_sps()).unwrap();
        assert!(sps.profile_tier_level.is_profile(2));
        assert_eq!(sps.profile_tier_level.sub_layers.len(), 1);
        assert_eq!(sps.profile_tier_level.sub_layers[0].level_idc, 90);
        assert_eq!((sps.bit_depth_luma(), sps.bit_depth_chroma()), (10, 10));
        assert_eq!((sps.cropped_width(), sps.cropped_height()), (1920, 1080));
        assert_eq!(sps.max_pic_order_cnt_lsb(), 256);
        assert_eq!(sps.highest_tid(), 1);
        assert_eq!(sps.max_dec_pic_buffering(), 5);
        assert_eq!(sps.max_num_reorder_pics(), 2);
        assert_eq!(sps.max_latency_pictures(), None);
        assert_eq!(sps.ctb_log2_size_y(), 6);
        assert_eq!(sps.pic_size_in_ctbs_y(), 30 * 17);
        // Custom 4x4 list 0: coded values 9..=24 in diagonal order.
        let l = &sps.scaling_list;
        for i in 0..16 {
            assert_eq!(l.lists[0][0][DIAG_SCAN_4X4[i] as usize], 9 + i as u8);
        }
        assert_eq!(l.lists[0][1], l.lists[0][0]);
        assert_eq!(l.lists[1][3], ScalingList::default_raster(1, 3));
        assert_eq!(l.lists[1][4], l.lists[1][3]);
        assert_eq!(l.lists[2][0][DIAG_SCAN_8X8[63] as usize], 72);
        assert_eq!(l.dc[0][0], 20);
        assert_eq!(l.dc[0][5], 20);
        assert_eq!(l.lists[3][3], l.lists[3][0]);
        assert_eq!(l.dc[1][3], 20);
        let rps = &sps.short_term_ref_pic_sets;
        assert_eq!(rps[0].delta_poc_s0, [-1, -3]);
        assert_eq!(rps[1].delta_poc_s0, [-1]);
        assert_eq!(rps[1].delta_poc_s1, [1, 2]);
        assert_eq!(rps[1].num_used(), 3);
        assert_eq!(rps[1].ref_num_delta_pocs, 2);
        assert_eq!(sps.lt_ref_pic_poc_lsb_sps, [5]);
        let vui = sps.vui.as_ref().unwrap();
        assert_eq!(
            (
                vui.colour_primaries,
                vui.transfer_characteristics,
                vui.matrix_coeffs
            ),
            (9, 16, 9)
        );
        assert_eq!((vui.num_units_in_tick, vui.time_scale), (1001, 60000));
        let color = sps.color_signal().resolve(ColorSpace::Bt709);
        assert_eq!(color.chroma_location, crate::ChromaLocation::TopLeft);
        assert_eq!(sps.color_space(), ColorSpace::Bt2020);
        assert_eq!(sps.transfer(), TransferFunction::Pq);
        // What comes after the extension flag is not for a Main 10 decoder.
        assert!(!sps.sps_range_extension_flag && !sps.high_precision_offsets_enabled_flag);
        let sps = Sps::parse(&write_sps_of(4)).unwrap();
        assert!(sps.sps_range_extension_flag && sps.high_precision_offsets_enabled_flag);
        assert!(!sps.implicit_rdpcm_enabled_flag);
    }

    #[test]
    fn color_mapping_from_vui() {
        let mut sps = sample_sps_8bit();
        let mut vui = Vui {
            colour_description_present_flag: true,
            colour_primaries: 9,
            transfer_characteristics: 18,
            matrix_coeffs: 10,
            ..Default::default()
        };
        sps.vui = Some(vui.clone());
        assert_eq!(
            (sps.color_space(), sps.transfer()),
            (ColorSpace::Bt2020, TransferFunction::Hlg)
        );
        vui.matrix_coeffs = 1;
        vui.transfer_characteristics = 1;
        sps.vui = Some(vui.clone());
        assert_eq!(
            (sps.color_space(), sps.transfer()),
            (ColorSpace::Bt709, TransferFunction::Sdr)
        );
        vui.matrix_coeffs = 6;
        sps.vui = Some(vui);
        assert_eq!(sps.color_space(), ColorSpace::Bt601);
        sps.vui = None;
        assert_eq!(sps.color_space(), ColorSpace::Bt601); // 250 lines: SD guess
    }

    fn write_tiled_pps() -> Vec<u8> {
        let mut w = BitWriter::new();
        w.ue(3).ue(0).f(true).f(false).u(3, 1).f(false).f(true);
        w.ue(1).ue(0).se(-3).f(false).f(false).f(true).ue(1);
        w.se(1).se(-1).f(true).f(true).f(false).f(false);
        w.f(true).f(false); // tiles, no WPP
        w.ue(2).ue(1).f(false).ue(9).ue(9).ue(7).f(true);
        w.f(true); // pps_loop_filter_across_slices_enabled_flag
        w.f(true).f(true).f(false).se(2).se(-2);
        w.f(false).f(true).ue(0).f(false).f(false);
        w.trailing()
    }

    #[test]
    fn parses_tiled_pps() {
        let sps = Sps::parse(&write_main10_sps()).unwrap();
        let pps = Pps::parse(&write_tiled_pps(), &sps).unwrap();
        assert_eq!(pps.pps_pic_parameter_set_id, 3);
        assert!(pps.dependent_slice_segments_enabled_flag);
        assert_eq!(pps.num_extra_slice_header_bits, 1);
        assert_eq!(pps.init_qp_minus26, -3);
        assert_eq!(pps.diff_cu_qp_delta_depth, 1);
        assert_eq!((pps.pps_cb_qp_offset, pps.pps_cr_qp_offset), (1, -1));
        assert!(pps.weighted_pred_flag && !pps.weighted_bipred_flag);
        assert_eq!(pps.column_width_minus1, [9, 9, 9]);
        assert_eq!(pps.row_height_minus1, [7, 8]);
        assert_eq!((pps.pps_beta_offset_div2, pps.pps_tc_offset_div2), (2, -2));
        assert!(pps.lists_modification_present_flag);
        // Inherits the SPS scaling lists.
        assert_eq!(pps.scaling_list, sps.scaling_list);

        // Uniform spacing (6-3): 30 CTBs over 4 columns -> 7, 8, 7, 8.
        let mut w = BitWriter::new();
        w.ue(0).ue(0).f(false).f(false).u(3, 0).f(false).f(false);
        w.ue(0).ue(0).se(0).f(false).f(false).f(false);
        w.se(0).se(0).f(false).f(false).f(false).f(false);
        w.f(true).f(true).ue(3).ue(0).f(true).f(false);
        w.f(false)
            .f(false)
            .f(false)
            .f(false)
            .ue(0)
            .f(false)
            .f(false);
        let pps = Pps::parse(&w.trailing(), &sps).unwrap();
        assert_eq!(pps.column_width_minus1, [6, 7, 6, 7]);
        assert_eq!(pps.row_height_minus1, [16]);
        assert!(!pps.loop_filter_across_tiles_enabled_flag);
    }

    /// A Main10 SPS, a tiled PPS and a P slice segment header with
    /// long-term references, list modification, weights and entry points.
    fn lt_refs_slice_fixture() -> (Sps, Pps, HevcNalHeader, Vec<u8>, usize) {
        let sps = Sps::parse(&write_sps_of(4)).unwrap();
        let pps = Pps::parse(&write_tiled_pps(), &sps).unwrap();
        let nal = HevcNalHeader {
            nal_unit_type: NAL_TRAIL_R,
            nuh_layer_id: 0,
            nuh_temporal_id_plus1: 1,
        };
        let mut w = BitWriter::new();
        w.f(true).ue(3).u(1, 0).ue(1).u(8, 20); // P, POC lsb 20
        w.f(true).u(1, 1); // SPS RPS #1
        w.ue(1).ue(1).f(false); // LT: one from the SPS, one coded
        w.u(8, 7).f(true).f(true).ue(2);
        w.f(true); // slice_temporal_mvp_enabled_flag
        w.f(true).f(false); // SAO luma only
        w.f(true).ue(2); // 3 active refs
        w.f(true).u(3, 4).u(3, 0).u(3, 1); // list modification
        w.f(true); // cabac_init_flag
        w.ue(1); // collocated_ref_idx
        w.ue(6).se(-1); // weight denominators
        w.f(true).f(false).f(true).f(false).f(true).f(false);
        w.se(3).se(-5);
        w.se(2).se(10).se(-1).se(-3);
        w.se(0).se(1);
        w.ue(2).se(-4).se(2).se(-2);
        w.f(true).f(false).se(1).se(0); // deblocking override
        w.f(false); // slice_loop_filter_across_slices_enabled_flag
        w.ue(2).ue(9).u(10, 100).u(10, 200); // entry points
        let header_bits = {
            w.u(1, 1);
            while !w.bits().is_multiple_of(8) {
                w.u(1, 0);
            }
            w.bits()
        };
        w.u(8, 0xab); // slice data
        let rbsp = w.bytes.clone();
        (sps, pps, nal, rbsp, header_bits)
    }

    #[test]
    fn parses_slice_headers_with_lt_refs_weights_and_dependent_segments() {
        let (sps, pps, nal, rbsp, header_bits) = lt_refs_slice_fixture();
        assert_eq!(
            SliceSegmentHeader::peek_pps_id(&rbsp, NAL_TRAIL_R).unwrap(),
            (true, 3)
        );
        let sh = SliceSegmentHeader::parse(&rbsp, &nal, &sps, &pps, None).unwrap();
        assert_eq!(sh.header_bit_size, header_bits);
        assert_eq!(sh.slice_data_byte_offset(), 2 + header_bits / 8);
        assert_eq!(sh.slice_type, SliceType::P);
        assert_eq!(sh.slice_pic_order_cnt_lsb, 20);
        assert_eq!(sh.st_rps.delta_poc_s1, [1, 2]);
        assert_eq!(sh.st_rps_bits, 0);
        assert_eq!(
            sh.long_term_refs,
            [
                LongTermRef {
                    poc_lsb_lt: 5,
                    used_by_curr_pic_lt: true,
                    delta_poc_msb_present_flag: false,
                    delta_poc_msb_cycle_lt: 0
                },
                LongTermRef {
                    poc_lsb_lt: 7,
                    used_by_curr_pic_lt: true,
                    delta_poc_msb_present_flag: true,
                    delta_poc_msb_cycle_lt: 2
                }
            ]
        );
        assert_eq!(sh.num_pic_total_curr(), 5);
        assert_eq!(sh.list_entry[0], [4, 0, 1]);
        assert_eq!(sh.collocated_ref_idx, 1);
        let t = sh.pred_weight_table.as_ref().unwrap();
        assert_eq!(t.chroma_log2_weight_denom(), 5);
        assert_eq!(t.delta_luma_weight[0], [3, 0, 0]);
        assert_eq!(t.luma_offset[0], [-5, 0, 1]);
        assert_eq!(t.delta_chroma_weight[0][1], [2, -1]);
        // High-precision offsets, 10-bit: wpOffsetHalfRangeC = 512.
        assert_eq!(
            t.chroma_offset[0][1],
            [512 - ((512 * 34) >> 5) + 10, 512 - ((512 * 31) >> 5) - 3]
        );
        assert_eq!(sh.five_minus_max_num_merge_cand, 2);
        assert_eq!(
            (
                sh.slice_qp_delta,
                sh.slice_cb_qp_offset,
                sh.slice_cr_qp_offset
            ),
            (-4, 2, -2)
        );
        assert_eq!((sh.slice_beta_offset_div2, sh.slice_tc_offset_div2), (1, 0));
        assert!(!sh.slice_loop_filter_across_slices_enabled_flag);
        assert_eq!(sh.entry_point_offset_minus1, [100, 200]);

        // Dependent slice segment at CTB 100 inherits the slice fields.
        let mut w = BitWriter::new();
        w.f(false).ue(3).f(true).u(9, 100).ue(0);
        let dep_rbsp = w.trailing();
        let dep = SliceSegmentHeader::parse(&dep_rbsp, &nal, &sps, &pps, Some(&sh)).unwrap();
        assert!(dep.dependent_slice_segment_flag);
        assert_eq!(dep.slice_segment_address, 100);
        assert_eq!(dep.slice_type, SliceType::P);
        assert_eq!(dep.list_entry, sh.list_entry);
        assert_eq!(dep.num_entry_point_offsets, 0);
        assert_eq!(dep.header_bit_size, dep_rbsp.len() * 8);
        assert!(SliceSegmentHeader::parse(&dep_rbsp, &nal, &sps, &pps, None).is_err());

        // A slice header coding its own RPS reports its size.
        let mut w = BitWriter::new();
        w.f(true).ue(3).u(1, 0).ue(2).u(8, 9).f(false);
        let start = w.bits();
        // Predicted from set 1 with deltaRps = -1; flags per j = 0..=3.
        w.f(true).ue(0).f(true).ue(0);
        w.f(true)
            .f(false)
            .f(false)
            .f(false)
            .f(true)
            .f(false)
            .f(false);
        let rps_bits = w.bits() - start;
        w.ue(0).ue(0); // no long-term pictures
        w.f(false).f(false); // tmvp, SAO luma
        w.f(false); // SAO chroma
        w.se(0).se(0).se(0).f(false).f(true);
        w.ue(0);
        let rbsp = w.trailing();
        let sh = SliceSegmentHeader::parse(&rbsp, &nal, &sps, &pps, None).unwrap();
        assert_eq!(sh.slice_type, SliceType::I);
        assert_eq!(sh.st_rps_bits as usize, rps_bits);
        // deltaRps = -1 from {-1 | +1, +2}: S0 = [-2], S1 = [1] (not used).
        assert_eq!(sh.st_rps.delta_poc_s0, [-2]);
        assert_eq!(sh.st_rps.delta_poc_s1, [1]);
        assert_eq!(sh.st_rps.used_by_curr_pic_s1, [false]);
    }

    #[test]
    fn prefix_parse_is_a_prefix_of_the_full_parse() {
        let mut raw = vec![0x02, 0x01];
        raw.extend((0..9000u32).map(|i| if i % 7 < 3 { 0 } else { (i % 5) as u8 }));
        let full = ParsedNal::new(&raw).unwrap();
        assert!(!full.is_prefix());
        let short = ParsedNal::new_prefix(&raw, 4096).unwrap();
        assert!(short.is_prefix());
        assert!(full.rbsp.starts_with(&short.rbsp));
        assert!(full.removed_epb.starts_with(&short.removed_epb));
        for b in [0usize, 1, 100, short.rbsp.len()] {
            assert_eq!(short.epb_count_before(b), full.epb_count_before(b));
        }
        let all = ParsedNal::new_prefix(&raw, raw.len()).unwrap();
        assert!(!all.is_prefix());
        assert_eq!(all.rbsp, full.rbsp);
    }

    #[test]
    fn epb_count_maps_header_bytes() {
        // 2-byte header, then 00 00 03 01: one EPB before RBSP byte 2.
        let raw = [0x02, 0x01, 0x00, 0x00, 0x03, 0x01, 0x55];
        let nal = ParsedNal::new(&raw).unwrap();
        assert_eq!(nal.rbsp, [0x00, 0x00, 0x01, 0x55]);
        assert_eq!(nal.epb_count_before(2), 0);
        assert_eq!(nal.epb_count_before(3), 1);
    }

    #[test]
    fn rejects_out_of_range_values() {
        let sps = sample_sps_8bit();
        // PPS id 64.
        let mut w = BitWriter::new();
        w.ue(64).ue(0);
        assert!(Pps::parse(&w.trailing(), &sps).is_err());
        // Truncated SPS.
        let raw = rbsp(X265_SPS);
        assert!(Sps::parse(&raw[..10]).is_err());
    }
    #[test]
    fn damaged_parameter_sets_and_slices_do_not_panic() {
        crate::robust::hammer("hevc vps", &rbsp(X265_VPS), |b| Vps::parse(&b).is_ok());
        for (what, sps) in [
            ("x265 sps", rbsp(X265_SPS)),
            ("main10 sps", write_main10_sps()),
        ] {
            crate::robust::hammer(what, &sps, |b| {
                let _ = Sps::peek_id(&b);
                let Ok(sps) = Sps::parse(&b) else {
                    return false;
                };
                let _ = (sps.coded_width(), sps.cropped_height(), sps.transfer());
                let _ = (sps.highest_tid(), sps.max_dec_pic_buffering());
                let _ = sps.max_num_reorder_pics();
                true
            });
        }
        let sps = sample_sps_8bit();
        crate::robust::hammer("x265 pps", &rbsp(X265_PPS), |b| {
            let _ = Pps::peek_ids(&b);
            Pps::parse(&b, &sps).is_ok()
        });
        let main10 = Sps::parse(&write_main10_sps()).unwrap();
        crate::robust::hammer("tiled pps", &write_tiled_pps(), |b| {
            Pps::parse(&b, &main10).is_ok()
        });
        let nals = [hex(X265_VPS), hex(X265_SPS), hex(X265_PPS)];
        let refs: Vec<&[u8]> = nals.iter().map(|n| n.as_slice()).collect();
        let record = HvccConfig::from_parameter_sets(4, &refs).to_bytes();
        crate::robust::hammer("hvcc record", &record, |b| {
            let Ok(cfg) = HvccConfig::parse(&b) else {
                return false;
            };
            let _ = (cfg.vps(), cfg.sps(), cfg.pps(), cfg.parameter_sets());
            true
        });
        let (sps, pps, nal, slice, _) = lt_refs_slice_fixture();
        crate::robust::hammer("p slice segment header", &slice, |b| {
            let _ = SliceSegmentHeader::peek_pps_id(&b, NAL_TRAIL_R);
            SliceSegmentHeader::parse(&b, &nal, &sps, &pps, None).is_ok()
        });
        let sei = super::super::tests::hdr10_sei_rbsp(1000, 50, 1000, 400);
        let mut nal = vec![NAL_PREFIX_SEI << 1, 1];
        nal.extend_from_slice(&sei);
        crate::robust::hammer("hevc hdr sei", &nal, |b| {
            let _ = sei_dynamic_hdr_metadata(&b);
            sei_hdr_metadata(&b).is_some()
        });
    }

    /// The end of the VUI is missing or makes no sense: shape and colours,
    /// which come first, still hold.
    #[test]
    fn a_vui_cut_short_keeps_what_it_said() {
        let whole = write_main10_sps();
        let full = Sps::parse(&whole).unwrap();
        // Cut inside the HRD, which follows the frame rate.
        let kept = (1..whole.len())
            .rev()
            .filter_map(|n| Sps::parse(&whole[..n]).ok())
            .find(|s| {
                s.vui
                    .as_ref()
                    .is_some_and(|v| !v.bitstream_restriction_flag)
            })
            .unwrap();
        let mut told = 0;
        for n in 1..whole.len() {
            let Ok(sps) = Sps::parse(&whole[..n]) else {
                continue;
            };
            assert_eq!((sps.cropped_width(), sps.cropped_height()), (1920, 1080));
            // (The matrix comes behind the transfer.)
            if sps.color_signal().color_space.is_some() {
                assert_eq!(sps.color_signal(), full.color_signal());
                told += 1;
            }
            if let Some(v) = sps.vui.filter(|v| v.timing_info_present_flag) {
                assert_eq!((v.num_units_in_tick, v.time_scale), (1001, 60000));
            }
        }
        assert!(told > 10, "{told}");
        assert_eq!(kept.color_signal(), full.color_signal());
    }

    #[test]
    fn more_reordering_than_the_buffer_holds_makes_it_bigger() {
        let mut w = BitWriter::new();
        w.ue(2).ue(3).ue(0);
        w.ue(4).ue(2).ue(0);
        let bytes = w.trailing();
        let (dpb, reorder, _) =
            parse_sub_layer_ordering(&mut BitReader::new(&bytes), true, 1).unwrap();
        assert_eq!((dpb, reorder), (vec![3, 4], vec![3, 2]));
        for (dpb, reorder) in [(16, 0), (2, 16)] {
            let mut w = BitWriter::new();
            w.ue(dpb).ue(reorder).ue(0);
            let bytes = w.trailing();
            assert!(parse_sub_layer_ordering(&mut BitReader::new(&bytes), true, 0).is_err());
        }
    }
}
