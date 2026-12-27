//! VideoToolbox hardware decoding (macOS).
//!
//! A `VTDecompressionSession` decodes H.264, HEVC (Main / Main10, and the
//! Dolby Vision Profile 5 base layer), VP9 and AV1 into IOSurface-backed
//! `CVPixelBuffer`s (`420v` / `420f` NV12, `x420` / `xf20` P010). They leave
//! as they are, retained, in [`crate::ZeroCopyFrame`]s
//! ([`crate::VideoDecoder::decode_dmabuf`], for a system video layer: see
//! `hwdec/pixel_buffer_macos.rs`), or copied into [`VideoFrame`]s for the
//! GPU renderers ([`crate::VideoDecoder::decode`]). Everything goes through
//! hand-written `extern "C"` declarations for the VideoToolbox, CoreMedia,
//! CoreVideo and CoreFoundation frameworks (no extra crates, no bindgen).
//!
//! * Format descriptions come from the container's `avcC` / `hvcC` / `vpcC`
//!   / `av1C` record. Annex B streams (TS / HLS) without one build theirs
//!   from the parameter sets of the first keyframe (VP9 from its keyframe
//!   header, AV1 from its sequence header OBU), and what a keyframe says
//!   anew switches the format (a new session, at a keyframe, when the old
//!   one cannot take it).
//! * A session that fails is made again, at most once a second, and the
//!   engine starts over from where the film is.
//! * Hardware decoding is *enabled*, not required, so VideoToolbox's own
//!   software H.264 / HEVC decoders work where there is no GPU decoder
//!   (virtual machines such as CI's Macs). They can be asked for by
//!   themselves too, for a film the hardware takes and then fails
//!   ([`VideoToolboxDecoder::software`]).
//! * Packets are rewritten to 4-byte big-endian NAL lengths; parameter sets,
//!   access unit delimiters and filler move out of the samples (and the
//!   Dolby Vision RPU / enhancement layer NAL units are dropped: Profile 5
//!   decodes its base layer, tagged IPT-PQ-c2 for the renderer).
//! * VideoToolbox outputs in decode order: a PTS-ordered heap holds frames
//!   back by the stream's reorder depth.
//!
//! The pure helpers (NAL rewriting, `vpcC` / `av1C` synthesis, 10-bit
//! detection, the reorder queue) compile on every OS so their tests run
//! anywhere; the FFI and the decoder are macOS-only.

#![cfg_attr(not(target_os = "macos"), allow(dead_code, unused_imports))]

use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::ffi::CStr;
use std::time::{Duration, Instant};

use crate::bitstream::{self, av1, h264, hevc, vp9, ColorSignal, PictureColor, StreamLight};
use crate::{ColorRange, ColorSpace, PixelFormat, TransferFunction, VideoTrackInfo};

#[cfg(target_os = "macos")]
pub use imp::{create_video_decoder, decodes, probe, VideoToolboxDecoder};

// ---------------------------------------------------------------------------
// Four-character codes
// ---------------------------------------------------------------------------

/// A big-endian four-character code (`'avc1'`), as Apple's APIs spell them.
pub(crate) const fn fourcc(c: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*c)
}

pub(crate) const FOURCC_AVC1: u32 = fourcc(b"avc1");
pub(crate) const FOURCC_HVC1: u32 = fourcc(b"hvc1");
pub(crate) const FOURCC_VP09: u32 = fourcc(b"vp09");
pub(crate) const FOURCC_AV01: u32 = fourcc(b"av01");

/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`.
pub(crate) const PIXEL_420V: u32 = fourcc(b"420v");
/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange`.
pub(crate) const PIXEL_420F: u32 = fourcc(b"420f");
/// `kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange`.
pub(crate) const PIXEL_X420: u32 = fourcc(b"x420");
/// `kCVPixelFormatType_420YpCbCr10BiPlanarFullRange`.
pub(crate) const PIXEL_XF20: u32 = fourcc(b"xf20");

/// Printable form of a four-character code, for errors and logs.
pub(crate) fn fourcc_name(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// The pixel format to ask VideoToolbox for.
pub(crate) fn output_pixel_format(ten_bit: bool, full_range: bool) -> u32 {
    match (ten_bit, full_range) {
        (false, false) => PIXEL_420V,
        (false, true) => PIXEL_420F,
        (true, false) => PIXEL_X420,
        (true, true) => PIXEL_XF20,
    }
}

/// What a decoded buffer's pixel format holds: the frame layout and range.
/// `x420` / `xf20` keep each 10-bit sample in the upper bits of a 16-bit
/// little-endian word, which is exactly [`PixelFormat::P010`].
pub(crate) fn describe_pixel_format(code: u32) -> Option<(PixelFormat, ColorRange)> {
    match code {
        PIXEL_420V => Some((PixelFormat::Nv12, ColorRange::Limited)),
        PIXEL_420F => Some((PixelFormat::Nv12, ColorRange::Full)),
        PIXEL_X420 => Some((PixelFormat::P010, ColorRange::Limited)),
        PIXEL_XF20 => Some((PixelFormat::P010, ColorRange::Full)),
        _ => None,
    }
}

/// Whether the picture needs 10-bit output: a deeper bitstream, an HDR
/// transfer, or Dolby Vision Profile 5 (10-bit IPT-PQ-c2).
pub(crate) fn wants_ten_bit(
    bit_depth: Option<u32>,
    transfer: Option<TransferFunction>,
    dolby_vision_ipt: bool,
) -> bool {
    bit_depth.is_some_and(|d| d > 8)
        || matches!(transfer, Some(TransferFunction::Pq | TransferFunction::Hlg))
        || dolby_vision_ipt
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

/// Sample timestamps use a microsecond timescale.
pub(crate) const TIMESCALE: i32 = 1_000_000;

/// Seconds to whole microseconds (`i64::MIN` for a non-finite time, which
/// sorts first and is never shown late).
pub(crate) fn secs_to_micros(secs: f64) -> i64 {
    if secs.is_finite() {
        (secs * TIMESCALE as f64).round() as i64
    } else {
        i64::MIN
    }
}

/// Frames this far before the seek floor only rebuild references.
pub(crate) fn below_seek_floor(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| pts_secs < f - 0.001)
}

/// CoreMedia `CMTime`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CMTime {
    pub value: i64,
    pub timescale: i32,
    pub flags: u32,
    pub epoch: i64,
}

/// `kCMTimeFlags_Valid`.
pub(crate) const CMTIME_VALID: u32 = 1;

impl CMTime {
    /// `kCMTimeInvalid`.
    pub const INVALID: CMTime = CMTime {
        value: 0,
        timescale: 0,
        flags: 0,
        epoch: 0,
    };

    /// `secs` on the microsecond timescale; invalid when not finite.
    pub fn from_secs(secs: f64) -> CMTime {
        if secs.is_finite() {
            CMTime {
                value: secs_to_micros(secs),
                timescale: TIMESCALE,
                flags: CMTIME_VALID,
                epoch: 0,
            }
        } else {
            CMTime::INVALID
        }
    }

    pub fn secs(&self) -> Option<f64> {
        (self.flags & CMTIME_VALID != 0 && self.timescale > 0)
            .then_some(self.value as f64 / self.timescale as f64)
    }
}

// ---------------------------------------------------------------------------
// NAL units (H.264 / HEVC)
// ---------------------------------------------------------------------------

/// The NAL-based codecs and their unit types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NalCodec {
    H264,
    Hevc,
}

impl NalCodec {
    pub fn nal_type(self, nal: &[u8]) -> Option<u8> {
        let &b = nal.first()?;
        Some(match self {
            NalCodec::H264 => b & 0x1f,
            NalCodec::Hevc => (b >> 1) & 0x3f,
        })
    }

    /// HEVC `nuh_layer_id` (0 for H.264).
    pub fn layer_id(self, nal: &[u8]) -> u8 {
        match (self, nal) {
            (NalCodec::Hevc, [a, b, ..]) => ((a & 1) << 5) | (b >> 3),
            _ => 0,
        }
    }

    /// Units that stay out of samples: parameter sets (they live in the
    /// format description), access unit delimiters, filler data, and the
    /// Dolby Vision RPU (62) / enhancement layer (63) units.
    pub fn is_dropped(self, t: u8) -> bool {
        match self {
            // SPS, PPS, AUD, filler.
            NalCodec::H264 => matches!(t, 7 | 8 | 9 | 12),
            NalCodec::Hevc => {
                matches!(
                    t,
                    hevc::NAL_VPS | hevc::NAL_SPS | hevc::NAL_PPS | hevc::NAL_AUD | hevc::NAL_FD
                ) || t == 62
                    || t == 63
            }
        }
    }

    pub fn is_pps(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => t == 8,
            NalCodec::Hevc => t == hevc::NAL_PPS,
        }
    }

    /// A random access point (H.264 IDR, HEVC IRAP).
    pub fn is_random_access(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => t == 5,
            NalCodec::Hevc => (hevc::NAL_BLA_W_LP..=hevc::NAL_RSV_IRAP_23).contains(&t),
        }
    }

    pub fn is_sei(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => t == 6,
            NalCodec::Hevc => matches!(t, hevc::NAL_PREFIX_SEI | hevc::NAL_SUFFIX_SEI),
        }
    }

    /// A coded slice.
    pub fn is_slice(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => (1..=5).contains(&t),
            NalCodec::Hevc => hevc::is_slice(t),
        }
    }

    /// Bytes of a unit's header.
    fn header_len(self) -> usize {
        match self {
            NalCodec::H264 => 1,
            NalCodec::Hevc => 2,
        }
    }

    /// The payload of `nal` (its first `most` bytes), behind its header.
    fn payload(self, nal: &[u8], most: usize) -> Option<Vec<u8>> {
        let nal = nal.get(self.header_len()..)?;
        Some(bitstream::rbsp_from_ebsp(&nal[..nal.len().min(most)]))
    }

    /// The number a parameter set (a whole unit) goes by, and for a picture
    /// parameter set the one of the sequence parameter set it belongs to.
    fn set_ids(self, nal: &[u8]) -> Option<(u32, Option<u32>)> {
        let payload = self.payload(nal, 256)?;
        let pair = |ids: crate::Result<(u32, u32)>| ids.ok().map(|(id, of)| (id, Some(of)));
        match (self, self.nal_type(nal)?) {
            (NalCodec::H264, 7) => {
                let mut r = bitstream::BitReader::new(payload.get(3..)?);
                Some((r.read_ue().ok()?, None))
            }
            (NalCodec::H264, 8) => pair(h264::Pps::peek_ids(&payload)),
            (NalCodec::Hevc, hevc::NAL_VPS) => Some((u32::from(payload.first()? >> 4), None)),
            (NalCodec::Hevc, hevc::NAL_SPS) => Some((hevc::Sps::peek_id(&payload).ok()?, None)),
            (NalCodec::Hevc, hevc::NAL_PPS) => pair(hevc::Pps::peek_ids(&payload)),
            _ => None,
        }
    }

    /// The number of the picture parameter set a slice goes by.
    fn pps_of_slice(self, nal: &[u8]) -> Option<u32> {
        let t = self.nal_type(nal)?;
        let head = self.payload(nal, 32)?;
        match self {
            NalCodec::H264 => Some(h264::SliceHeader::peek_pps_id(&head).ok()?.1),
            NalCodec::Hevc => Some(hevc::SliceSegmentHeader::peek_pps_id(&head, t).ok()?.1),
        }
    }
}

/// Which access units a seek pre-roll may leave out, primed with the
/// track's parameter sets (in-band ones are seen by [`PreRollGate::scan`]).
///
/// [`PreRollGate::scan`]: bitstream::PreRollGate::scan
pub(crate) fn pre_roll_gate(codec: NalCodec, params: &ParamSets) -> bitstream::PreRollGate {
    let mut gate = bitstream::PreRollGate::new(match codec {
        NalCodec::H264 => bitstream::NalCodec::H264,
        NalCodec::Hevc => bitstream::NalCodec::Hevc,
    });
    gate.observe_config(
        params
            .vps
            .iter()
            .chain(&params.sps)
            .chain(&params.pps)
            .map(Vec::as_slice),
    );
    gate
}

/// Join NAL units into a sample with 4-byte big-endian lengths, leaving
/// out the units [`NalCodec::is_dropped`] names.
pub(crate) fn length_prefixed_sample(codec: NalCodec, nals: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nals.iter().map(|n| n.len() + 4).sum());
    for nal in nals {
        match codec.nal_type(nal) {
            None => continue,
            Some(t) if codec.is_dropped(t) => continue,
            Some(_) => {}
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// Whether `data` already is the sample [`length_prefixed_sample`] would
/// build from `nals` (its split): 4-byte big-endian lengths, each unit
/// right behind its prefix, nothing dropped and nothing left over. The
/// usual MP4 / MKV packet then goes to VideoToolbox without a copy.
pub(crate) fn is_length_prefixed_sample(codec: NalCodec, data: &[u8], nals: &[&[u8]]) -> bool {
    let mut pos = 0usize;
    for nal in nals {
        match codec.nal_type(nal) {
            Some(t) if !codec.is_dropped(t) => {}
            _ => return false,
        }
        let Some(prefix) = data.get(pos..pos + 4) else {
            return false;
        };
        let Ok(len) = u32::try_from(nal.len()) else {
            return false;
        };
        if prefix != len.to_be_bytes() || !std::ptr::eq(data[pos + 4..].as_ptr(), nal.as_ptr()) {
            return false;
        }
        pos += 4 + nal.len();
    }
    pos == data.len()
}

/// Parameter sets (NAL units with their headers, EBSP form).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParamSets {
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl ParamSets {
    /// The base-layer parameter sets among `nals`.
    pub fn from_nals(codec: NalCodec, nals: &[&[u8]]) -> Self {
        let mut sets = Self::default();
        for &nal in nals {
            if codec.layer_id(nal) != 0 {
                continue;
            }
            let list = match (codec, codec.nal_type(nal)) {
                (NalCodec::H264, Some(7)) | (NalCodec::Hevc, Some(hevc::NAL_SPS)) => &mut sets.sps,
                (NalCodec::H264, Some(8)) | (NalCodec::Hevc, Some(hevc::NAL_PPS)) => &mut sets.pps,
                (NalCodec::Hevc, Some(hevc::NAL_VPS)) => &mut sets.vps,
                _ => continue,
            };
            if !list.iter().any(|n| n.as_slice() == nal) {
                list.push(nal.to_vec());
            }
        }
        sets
    }

    pub fn is_empty(&self) -> bool {
        self.vps.is_empty() && self.sps.is_empty() && self.pps.is_empty()
    }

    /// `self` over `old`: a set replaces the one of its own number, and the
    /// others stay (a packet may repeat one of several).
    pub fn merged_over(&self, codec: NalCodec, old: &ParamSets) -> ParamSets {
        let id = |set: &Vec<u8>| codec.set_ids(set).map(|(id, _)| id);
        let merge = |new: &[Vec<u8>], old: &[Vec<u8>]| {
            let mut all = old.to_vec();
            for set in new {
                let this = id(set);
                match all.iter().position(|s| this.is_some() && id(s) == this) {
                    Some(same) => all[same].clone_from(set),
                    None if all.contains(set) => {}
                    None => all.push(set.clone()),
                }
            }
            all.sort_by_key(|s| id(s).unwrap_or(u32::MAX));
            all
        };
        ParamSets {
            vps: merge(&self.vps, &old.vps),
            sps: merge(&self.sps, &old.sps),
            pps: merge(&self.pps, &old.pps),
        }
    }

    /// Of these sets, those of the picture in `nals`: the sequence parameter
    /// set its first slice leads to, and all that belong to that one. `None`
    /// when it leads nowhere.
    pub fn of_picture(&self, codec: NalCodec, nals: &[&[u8]]) -> Option<ParamSets> {
        let slice = nals.iter().find(|n| {
            codec.layer_id(n) == 0 && codec.nal_type(n).is_some_and(|t| codec.is_slice(t))
        })?;
        let pps = Some(codec.pps_of_slice(slice)?);
        let id = |set: &Vec<u8>| codec.set_ids(set).map(|(id, _)| id);
        let of = |set: &Vec<u8>| codec.set_ids(set).and_then(|(_, of)| of);
        let sps = Some(of(self.pps.iter().find(|p| id(p) == pps)?)?);
        Some(ParamSets {
            vps: self.vps.clone(),
            sps: vec![self.sps.iter().find(|s| id(s) == sps)?.clone()],
            pps: self.pps.iter().filter(|p| of(p) == sps).cloned().collect(),
        })
    }

    /// Whether nothing but picture parameter sets sets these two apart.
    pub fn differ_in_pps_only(&self, other: &ParamSets) -> bool {
        self.vps == other.vps && self.sps == other.sps
    }

    /// Enough to describe the format.
    pub fn complete(&self, codec: NalCodec) -> bool {
        !self.sps.is_empty()
            && !self.pps.is_empty()
            && (codec == NalCodec::H264 || !self.vps.is_empty())
    }

    /// VPS, SPS, PPS in that order.
    pub fn all(&self) -> Vec<&[u8]> {
        self.vps
            .iter()
            .chain(&self.sps)
            .chain(&self.pps)
            .map(Vec::as_slice)
            .collect()
    }
}

/// An `avcC` record rewritten to announce 4-byte NAL lengths (the samples
/// are rewritten to match).
pub(crate) fn avcc_with_four_byte_lengths(extra: &[u8]) -> Option<Vec<u8>> {
    if extra.len() < 7 || extra[0] != 1 {
        return None;
    }
    let mut out = extra.to_vec();
    out[4] = 0xfc | 3;
    Some(out)
}

/// An `hvcC` record rewritten to announce 4-byte NAL lengths.
pub(crate) fn hvcc_with_four_byte_lengths(extra: &[u8]) -> Option<Vec<u8>> {
    if extra.len() < hevc::HvccConfig::HEADER_LEN {
        return None;
    }
    let mut out = extra.to_vec();
    out[21] = (out[21] & 0xfc) | 3;
    Some(out)
}

// ---------------------------------------------------------------------------
// VP9 `vpcC`
// ---------------------------------------------------------------------------

/// ISO/IEC 23001-8 colour codes for a matrix: `(colour_primaries,
/// matrix_coefficients)`, 2 / 2 (unspecified) when unknown.
pub(crate) fn iso_primaries_matrix(space: Option<ColorSpace>) -> (u8, u8) {
    match space {
        Some(ColorSpace::Bt709) => (1, 1),
        Some(ColorSpace::Bt601) => (6, 6),
        Some(ColorSpace::Bt2020) => (9, 9),
        _ => (2, 2),
    }
}

/// ISO/IEC 23001-8 transfer characteristics (2 = unspecified).
pub(crate) fn iso_transfer(transfer: Option<TransferFunction>, space: Option<ColorSpace>) -> u8 {
    match (transfer, space) {
        (Some(TransferFunction::Pq), _) => 16,
        (Some(TransferFunction::Hlg), _) => 18,
        (Some(TransferFunction::Sdr), Some(ColorSpace::Bt601)) => 6,
        (Some(TransferFunction::Sdr), _) => 1,
        (None, _) => 2,
    }
}

/// A VP9 level (`vpcC` numbering) that admits a `width` x `height` picture.
pub(crate) fn vp9_level_for(width: u32, height: u32) -> u8 {
    let samples = u64::from(width) * u64::from(height);
    match samples {
        0 => 41,
        s if s <= 36_864 => 10,
        s if s <= 73_728 => 11,
        s if s <= 122_880 => 20,
        s if s <= 245_760 => 21,
        s if s <= 552_960 => 30,
        s if s <= 983_040 => 31,
        s if s <= 2_228_224 => 41,
        s if s <= 8_912_896 => 51,
        _ => 61,
    }
}

/// One `vpcC` box payload (version 1): profile, level, bit depth, chroma
/// subsampling (0 = 4:2:0 vertical, 1 = 4:2:0 co-located, 2 = 4:2:2,
/// 3 = 4:4:4), range, colour codes, and no initialization data.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_vpcc(
    profile: u8,
    level: u8,
    bit_depth: u8,
    chroma_subsampling: u8,
    full_range: bool,
    primaries: u8,
    transfer: u8,
    matrix: u8,
) -> [u8; 12] {
    [
        1, // version
        0,
        0,
        0, // flags
        profile,
        level,
        ((bit_depth & 0x0f) << 4) | ((chroma_subsampling & 7) << 1) | u8::from(full_range),
        primaries,
        transfer,
        matrix,
        0,
        0, // codecInitializationDataSize
    ]
}

/// Fields of a Matroska `V_VP9` CodecPrivate (ID / length / value
/// features: 1 profile, 2 level, 3 bit depth, 4 chroma subsampling).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Vp9CodecPrivate {
    pub profile: Option<u8>,
    pub level: Option<u8>,
    pub bit_depth: Option<u8>,
    pub chroma_subsampling: Option<u8>,
}

pub(crate) fn parse_vp9_codec_private(data: &[u8]) -> Option<Vp9CodecPrivate> {
    let mut out = Vp9CodecPrivate::default();
    let mut pos = 0;
    while pos < data.len() {
        let (&id, &len) = (data.get(pos)?, data.get(pos + 1)?);
        if len != 1 {
            return None;
        }
        let &value = data.get(pos + 2)?;
        match id {
            1 => out.profile = Some(value),
            2 => out.level = Some(value),
            3 => out.bit_depth = Some(value),
            4 => out.chroma_subsampling = Some(value),
            _ => return None,
        }
        pos += 3;
    }
    Some(out)
}

/// A `vpcC` payload from the track's configuration: the MP4 box as is, or
/// one built from a Matroska CodecPrivate that names the profile and bit
/// depth (colour from the container). `None`: wait for a keyframe.
pub(crate) fn vpcc_from_track(track: &VideoTrackInfo) -> Option<Vec<u8>> {
    let extra = &track.extra_data;
    if extra.len() >= 12 && extra[0] == 1 && extra[1..4] == [0, 0, 0] {
        return Some(extra.clone());
    }
    let private = parse_vp9_codec_private(extra).filter(|_| !extra.is_empty())?;
    let (profile, bit_depth) = (private.profile?, private.bit_depth?);
    let (primaries, matrix) = iso_primaries_matrix(track.color_space);
    Some(
        build_vpcc(
            profile,
            private
                .level
                .unwrap_or_else(|| vp9_level_for(track.width, track.height)),
            bit_depth,
            private.chroma_subsampling.unwrap_or(0),
            track.color_range == Some(ColorRange::Full),
            primaries,
            iso_transfer(track.transfer, track.color_space),
            matrix,
        )
        .to_vec(),
    )
}

/// A `vpcC` payload from a keyframe header, with the container's colour
/// description over the header's.
pub(crate) fn vpcc_from_keyframe(header: &vp9::Vp9FrameHeader, track: &VideoTrackInfo) -> Vec<u8> {
    let c = &header.color;
    let chroma = match (c.subsampling_x, c.subsampling_y) {
        (true, true) => 0,
        (true, false) => 2,
        _ => 3,
    };
    let space = track.color_space.or(c.signalled_matrix());
    let (primaries, matrix) = iso_primaries_matrix(space);
    let (w, h) = if track.width > 0 && track.height > 0 {
        (track.width, track.height)
    } else {
        (header.width, header.height)
    };
    let full = track
        .color_range
        .map_or(c.color_range, |r| r == ColorRange::Full);
    build_vpcc(
        header.profile,
        vp9_level_for(w, h),
        c.bit_depth,
        chroma,
        full,
        primaries,
        iso_transfer(track.transfer, space),
        matrix,
    )
    .to_vec()
}

/// Bit depth and colour signal a `vpcC` payload states.
pub(crate) fn vpcc_info(vpcc: &[u8]) -> (Option<u32>, ColorSignal) {
    if vpcc.len() < 10 {
        return (None, ColorSignal::default());
    }
    let signal = ColorSignal {
        color_space: bitstream::color_space_from_matrix(vpcc[9]),
        transfer: bitstream::transfer_from_characteristics(vpcc[8]),
        color_range: Some(bitstream::color_range_from_flag(vpcc[6] & 1 != 0)),
        // `chromaSubsampling`: 1 is 4:2:0 with the samples together.
        chroma_location: ((vpcc[6] >> 1) & 7 == 1).then_some(crate::ChromaLocation::TopLeft),
        ..Default::default()
    };
    (Some(u32::from(vpcc[6] >> 4)), signal)
}

// ---------------------------------------------------------------------------
// AV1 `av1C`
// ---------------------------------------------------------------------------

/// The payload of the first sequence header OBU in `data`.
pub(crate) fn find_av1_sequence_header(data: &[u8]) -> Option<&[u8]> {
    av1::split_obus(data)
        .ok()?
        .into_iter()
        .find(|o| o.obu_type == av1::OBU_SEQUENCE_HEADER)
        .map(|o| o.payload)
}

/// An `av1C` payload (with the sequence header OBU as its `configOBUs`)
/// built from a sequence header OBU payload.
pub(crate) fn av1c_from_sequence_header(
    payload: &[u8],
) -> crate::Result<(Vec<u8>, av1::Av1SequenceHeader)> {
    let sh = av1::Av1SequenceHeader::parse(payload)?;
    let op = sh.operating_points.first().copied().unwrap_or_default();
    let mut obus = Vec::with_capacity(payload.len() + 4);
    av1::write_obu(av1::OBU_SEQUENCE_HEADER, None, payload, &mut obus);
    let config = av1::Av1Config {
        version: 1,
        seq_profile: sh.seq_profile,
        seq_level_idx_0: op.seq_level_idx,
        seq_tier_0: op.seq_tier,
        high_bitdepth: sh.color.bit_depth > 8,
        twelve_bit: sh.color.bit_depth == 12,
        monochrome: sh.color.mono_chrome,
        chroma_subsampling_x: sh.color.subsampling_x,
        chroma_subsampling_y: sh.color.subsampling_y,
        chroma_sample_position: sh.color.chroma_sample_position,
        initial_presentation_delay_minus_one: None,
        config_obus: obus,
    };
    Ok((config.to_bytes(), sh))
}

/// `data` without its temporal delimiter OBUs (ISO-BMFF / Matroska samples
/// should not carry them); `None` when there are none or the OBUs do not
/// parse (the data is then passed on as is).
pub(crate) fn strip_av1_temporal_delimiters(data: &[u8]) -> Option<Vec<u8>> {
    let mut ranges = Vec::new();
    let mut stripped = false;
    let mut pos = 0;
    while pos < data.len() {
        let (obu, len) = av1::parse_obu(&data[pos..]).ok()?;
        if obu.obu_type == av1::OBU_TEMPORAL_DELIMITER {
            stripped = true;
        } else {
            ranges.push(pos..pos + len);
        }
        pos += len;
    }
    if !stripped {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    for r in ranges {
        out.extend_from_slice(&data[r]);
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Format specification
// ---------------------------------------------------------------------------

/// Where a format description comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigSource {
    /// `CMVideoFormatDescriptionCreate` with a sample description extension
    /// atom (`avcC`, `hvcC`, `vpcC`, `av1C`).
    Atom {
        codec_type: u32,
        key: &'static CStr,
        atom: Vec<u8>,
    },
    /// `CMVideoFormatDescriptionCreateFromH264ParameterSets`.
    H264(ParamSets),
    /// `CMVideoFormatDescriptionCreateFromHEVCParameterSets`.
    Hevc(ParamSets),
}

/// Everything a session needs: the format, the output format to ask for,
/// how far frames are reordered, and what the bitstream says about colour.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FormatSpec {
    pub source: ConfigSource,
    pub width: u32,
    pub height: u32,
    pub ten_bit: bool,
    pub full_range: bool,
    /// Frames held back before the earliest is output.
    pub reorder_depth: usize,
    /// The bitstream's (or codec record's) colour signal, before the
    /// container's fallbacks.
    pub signal: ColorSignal,
}

/// Reorder depth when the SPS does not parse.
pub(crate) const DEFAULT_REORDER_DEPTH: usize = 4;
/// Upper bound of any DPB.
const MAX_REORDER_DEPTH: usize = 16;

impl FormatSpec {
    /// Fill in output decisions from what the stream and the container say.
    fn finish(
        track: &VideoTrackInfo,
        source: ConfigSource,
        dims: Option<(u32, u32)>,
        bit_depth: Option<u32>,
        reorder_depth: usize,
        signal: ColorSignal,
    ) -> FormatSpec {
        let merged = signal.or(&ColorSignal::from_track(track));
        let dolby_vision = track.dolby_vision_ipt();
        let (width, height) = dims
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or((track.width, track.height));
        FormatSpec {
            source,
            width,
            height,
            ten_bit: wants_ten_bit(bit_depth, merged.transfer(), dolby_vision),
            full_range: dolby_vision || merged.color_range == Some(ColorRange::Full),
            reorder_depth: reorder_depth.min(MAX_REORDER_DEPTH),
            signal,
        }
    }

    pub fn h264(track: &VideoTrackInfo, source: ConfigSource, sps: &[Vec<u8>]) -> FormatSpec {
        let parsed = sps
            .first()
            .and_then(|n| h264::Sps::parse(&bitstream::rbsp_from_ebsp(n.get(1..)?)).ok());
        match parsed {
            Some(s) => Self::finish(
                track,
                source,
                Some((s.cropped_width(), s.cropped_height())),
                Some(s.bit_depth_luma_minus8 + 8),
                // Baseline has no B pictures: output order is decode order.
                if s.profile_idc == 66 {
                    0
                } else {
                    s.max_reorder_frames()
                },
                s.color_signal(),
            ),
            None => Self::finish(
                track,
                source,
                None,
                None,
                DEFAULT_REORDER_DEPTH,
                ColorSignal::default(),
            ),
        }
    }

    pub fn hevc(
        track: &VideoTrackInfo,
        source: ConfigSource,
        sps: &[Vec<u8>],
        record_bit_depth: Option<u32>,
    ) -> FormatSpec {
        let parsed = sps
            .first()
            .and_then(|n| hevc::Sps::parse(&bitstream::rbsp_from_ebsp(n.get(2..)?)).ok());
        match parsed {
            Some(s) => Self::finish(
                track,
                source,
                Some((s.cropped_width(), s.cropped_height())),
                Some(s.bit_depth_luma().max(record_bit_depth.unwrap_or(8))),
                s.max_num_reorder_pics(),
                s.color_signal(),
            ),
            None => Self::finish(
                track,
                source,
                None,
                record_bit_depth,
                DEFAULT_REORDER_DEPTH,
                ColorSignal::default(),
            ),
        }
    }

    pub fn vp9(track: &VideoTrackInfo, vpcc: Vec<u8>, dims: Option<(u32, u32)>) -> FormatSpec {
        let (bit_depth, signal) = vpcc_info(&vpcc);
        let source = ConfigSource::Atom {
            codec_type: FOURCC_VP09,
            key: c"vpcC",
            atom: vpcc,
        };
        Self::finish(track, source, dims, bit_depth, 0, signal)
    }

    pub fn av1(
        track: &VideoTrackInfo,
        av1c: Vec<u8>,
        sequence_header: Option<&av1::Av1SequenceHeader>,
    ) -> FormatSpec {
        let record = av1::Av1Config::parse(&av1c).ok();
        let bit_depth = sequence_header
            .map(|s| u32::from(s.color.bit_depth))
            .or(record.map(|r| u32::from(r.bit_depth())));
        let signal = sequence_header
            .map(|s| s.color.color_signal())
            .unwrap_or_default();
        let source = ConfigSource::Atom {
            codec_type: FOURCC_AV01,
            key: c"av1C",
            atom: av1c,
        };
        let dims = sequence_header.map(|s| {
            (
                s.max_frame_width_minus_1 + 1,
                s.max_frame_height_minus_1 + 1,
            )
        });
        Self::finish(track, source, dims, bit_depth, 0, signal)
    }

    pub fn pixel_format(&self) -> u32 {
        output_pixel_format(self.ten_bit, self.full_range)
    }

    /// Whether a VP9 or AV1 keyframe described by `now` needs another
    /// description than this one: its size, its samples or its profile are
    /// others. (The rest of a record is the container's choice of words.)
    pub fn differs_from(&self, now: &FormatSpec) -> bool {
        // `vpcC`: the profile; `av1C`: profile and level of the first point.
        let profile = |s: &FormatSpec| match &s.source {
            ConfigSource::Atom { key, atom, .. } if *key == c"vpcC" => atom.get(4).copied(),
            ConfigSource::Atom { atom, .. } => atom.get(1).map(|b| b >> 5),
            _ => None,
        };
        (self.width, self.height, self.pixel_format(), profile(self))
            != (now.width, now.height, now.pixel_format(), profile(now))
    }
}

// ---------------------------------------------------------------------------
// Sessions that change or fail
// ---------------------------------------------------------------------------

/// What becomes of the session when the stream's format changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewFormat {
    /// It goes on with the new description.
    Take,
    /// It goes on as it is, and finds the new picture parameter sets in the
    /// samples.
    PassPps,
    /// A new one, from this keyframe on.
    Replace,
    /// None can decode this picture: on with the next keyframe.
    Wait,
}

impl NewFormat {
    /// `accepted`: the session says that it takes the new description.
    pub fn of(accepted: bool, pps_only: bool, keyframe: bool) -> Self {
        match (accepted, pps_only, keyframe) {
            (true, ..) => Self::Take,
            (false, true, _) => Self::PassPps,
            (false, false, true) => Self::Replace,
            (false, false, false) => Self::Wait,
        }
    }
}

/// What an answer of VideoToolbox's (an `OSStatus`) says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Fine,
    /// This picture came to nothing: it is damaged, or one it refers to is
    /// not there.
    BadPicture,
    /// The session does not work (any more): the system's decoder went away
    /// or broke, whatever the number.
    Lost,
}

impl Answer {
    pub fn of(status: i32) -> Self {
        match status {
            0 => Self::Fine,
            // kVTVideoDecoderBadDataErr, kVTVideoDecoderReferenceMissingErr
            // and the older codecBadDataErr.
            -12909 | -17694 | -8969 => Self::BadPicture,
            _ => Self::Lost,
        }
    }
}

/// Pictures in a row that came to nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct BadRun {
    pub pictures: u32,
    /// A keyframe was among them.
    pub keyframe: bool,
}

impl BadRun {
    pub fn add(&mut self, keyframe: bool) {
        self.pictures = self.pictures.saturating_add(1);
        self.keyframe |= keyframe;
    }

    /// So many that another session is worth a try, in case it is not the
    /// film that is damaged here.
    pub fn suspicious(self) -> bool {
        self.pictures >= 12 && self.keyframe
    }

    /// So many that the engine should know, which has other decoders.
    pub fn too_long(self) -> bool {
        self.pictures >= 48
    }
}

/// What to do about a session that is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cure {
    /// A new one.
    Again,
    /// A new one, but not yet.
    Later,
    /// The decoder is no good for this film.
    GiveUp,
}

/// How a decoder's sessions fare.
#[derive(Debug, Default)]
pub(crate) struct Fortune {
    /// Sessions made again since a picture came out, and when the last was.
    again: u32,
    last: Option<Instant>,
    /// A picture came out at some time.
    works: bool,
}

impl Fortune {
    /// Sessions are made again so often at most.
    const APART: Duration = Duration::from_secs(1);
    /// So many in a row without a picture, and none that ever gave one.
    const TRIES: u32 = 4;
    const TRIES_AT_FIRST: u32 = 1;

    pub fn lost(&mut self, now: Instant) -> Cure {
        let tries = match self.works {
            true => Self::TRIES,
            false => Self::TRIES_AT_FIRST,
        };
        if self.again >= tries {
            Cure::GiveUp
        } else if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < Self::APART)
        {
            Cure::Later
        } else {
            self.again += 1;
            self.last = Some(now);
            Cure::Again
        }
    }

    pub fn picture(&mut self) {
        self.again = 0;
        self.works = true;
    }

    /// Somebody jumps to another place: a new start.
    pub fn jump(&mut self) {
        self.again = 0;
        self.last = None;
    }
}

/// Packets that may be on their way through the decoder at once: one that
/// takes them all and says nothing would hold a picture of 25 MB for each.
pub(crate) const MOST_AT_ONCE: usize = 8;

// ---------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------

/// SD/HD matrix convention for streams that do not state one.
pub(crate) fn guess_color_space(height: u32) -> ColorSpace {
    if height <= 576 {
        ColorSpace::Bt601
    } else {
        ColorSpace::Bt709
    }
}

// ---------------------------------------------------------------------------
// Reorder queue
// ---------------------------------------------------------------------------

struct Entry<T> {
    pts_us: i64,
    seq: u64,
    item: T,
}

impl<T> PartialEq for Entry<T> {
    fn eq(&self, other: &Self) -> bool {
        (self.pts_us, self.seq) == (other.pts_us, other.seq)
    }
}

impl<T> Eq for Entry<T> {}

impl<T> PartialOrd for Entry<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> Ord for Entry<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.pts_us, self.seq).cmp(&(other.pts_us, other.seq))
    }
}

/// Decoded pictures in presentation order: decode order goes in, the
/// earliest PTS comes out once more than `depth` pictures wait (equal
/// times leave in decode order).
pub(crate) struct ReorderQueue<T> {
    heap: BinaryHeap<Reverse<Entry<T>>>,
}

impl<T> Default for ReorderQueue<T> {
    fn default() -> Self {
        Self {
            heap: BinaryHeap::new(),
        }
    }
}

impl<T> ReorderQueue<T> {
    pub fn push(&mut self, pts_us: i64, seq: u64, item: T) {
        self.heap.push(Reverse(Entry { pts_us, seq, item }));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.heap.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// The earliest pictures beyond the `depth` held back.
    pub fn pop_ready(&mut self, depth: usize) -> Vec<T> {
        let mut out = Vec::new();
        while self.heap.len() > depth {
            match self.heap.pop() {
                Some(Reverse(e)) => out.push(e.item),
                None => break,
            }
        }
        out
    }

    /// Every picture, in presentation order.
    pub fn drain(&mut self) -> Vec<T> {
        self.pop_ready(0)
    }

    pub fn clear(&mut self) {
        self.heap.clear();
    }
}

// ---------------------------------------------------------------------------
// Plane copies
// ---------------------------------------------------------------------------

/// `rows` rows of `row_bytes` from `src` (rows `stride` bytes apart),
/// tightly packed. `None` when `src` is too short or a row is wider than
/// the stride.
pub(crate) fn pack_rows(
    src: &[u8],
    stride: usize,
    row_bytes: usize,
    rows: usize,
) -> Option<Vec<u8>> {
    if rows == 0 || row_bytes == 0 {
        return Some(Vec::new());
    }
    if row_bytes > stride || src.len() < stride.checked_mul(rows - 1)?.checked_add(row_bytes)? {
        return None;
    }
    // Pooled: the `VideoFrame` hands the plane back on drop.
    let mut out = crate::pool::take_plane_empty(row_bytes * rows);
    if stride == row_bytes {
        out.extend_from_slice(&src[..row_bytes * rows]);
        return Some(out);
    }
    for row in src.chunks(stride).take(rows) {
        out.extend_from_slice(&row[..row_bytes]);
    }
    Some(out)
}

/// Bytes the visible picture needs per plane: `(luma row, chroma row,
/// chroma rows)` for a 4:2:0 semi-planar picture of `width` x `height`
/// with `bytes_per_sample` (1 for NV12, 2 for P010).
pub(crate) fn plane_geometry(
    width: usize,
    height: usize,
    bytes_per_sample: usize,
) -> (usize, usize, usize) {
    let chroma_w = width.div_ceil(2);
    (
        width * bytes_per_sample,
        chroma_w * 2 * bytes_per_sample,
        height.div_ceil(2),
    )
}

// ---------------------------------------------------------------------------
// macOS frameworks
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[allow(non_upper_case_globals, non_snake_case, dead_code)]
pub(crate) mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    use super::CMTime;

    pub type OSStatus = i32;
    pub type Boolean = u8;
    pub type CFIndex = isize;
    pub type CFTypeRef = *const c_void;
    pub type CFAllocatorRef = *const c_void;
    pub type CFStringRef = *const c_void;
    pub type CFDictionaryRef = *const c_void;
    pub type CFMutableDictionaryRef = *mut c_void;
    pub type CFNumberRef = *const c_void;
    pub type CFDataRef = *const c_void;
    pub type CFBooleanRef = *const c_void;
    pub type CMFormatDescriptionRef = *const c_void;
    pub type CMBlockBufferRef = *mut c_void;
    pub type CMSampleBufferRef = *mut c_void;
    pub type CVImageBufferRef = *mut c_void;
    pub type VTDecompressionSessionRef = *mut c_void;

    pub const NO_ERR: OSStatus = 0;

    /// `kCFNumberSInt32Type`.
    pub const CF_NUMBER_SINT32: CFIndex = 3;
    /// `kCFStringEncodingUTF8`.
    pub const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    /// `kCMBlockBufferAssureMemoryNowFlag`.
    pub const BLOCK_BUFFER_ASSURE_MEMORY_NOW: u32 = 1 << 0;
    /// `kVTDecodeFrame_EnableAsynchronousDecompression`.
    pub const DECODE_ASYNC: u32 = 1 << 0;
    /// `kVTDecodeFrame_DoNotOutputFrame`.
    pub const DECODE_DO_NOT_OUTPUT: u32 = 1 << 1;
    /// `kVTDecodeInfo_FrameDropped`.
    pub const DECODE_INFO_FRAME_DROPPED: u32 = 1 << 1;
    /// `kCVPixelBufferLock_ReadOnly`.
    pub const PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;

    #[repr(C)]
    pub struct CFDictionaryKeyCallBacks {
        _opaque: [usize; 6],
    }

    #[repr(C)]
    pub struct CFDictionaryValueCallBacks {
        _opaque: [usize; 5],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CMSampleTimingInfo {
        pub duration: CMTime,
        pub presentation_time_stamp: CMTime,
        pub decode_time_stamp: CMTime,
    }

    pub type VTDecompressionOutputCallback = extern "C" fn(
        decompression_output_ref_con: *mut c_void,
        source_frame_ref_con: *mut c_void,
        status: OSStatus,
        info_flags: u32,
        image_buffer: CVImageBufferRef,
        presentation_time_stamp: CMTime,
        presentation_duration: CMTime,
    );

    #[repr(C)]
    pub struct VTDecompressionOutputCallbackRecord {
        pub decompression_output_callback: Option<VTDecompressionOutputCallback>,
        pub decompression_output_ref_con: *mut c_void,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub static kCFBooleanTrue: CFBooleanRef;
        pub static kCFBooleanFalse: CFBooleanRef;
        pub static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
        pub static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;

        pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
        pub fn CFRelease(cf: CFTypeRef);
        pub fn CFDictionaryCreateMutable(
            allocator: CFAllocatorRef,
            capacity: CFIndex,
            key_call_backs: *const CFDictionaryKeyCallBacks,
            value_call_backs: *const CFDictionaryValueCallBacks,
        ) -> CFMutableDictionaryRef;
        pub fn CFDictionarySetValue(
            dict: CFMutableDictionaryRef,
            key: *const c_void,
            value: *const c_void,
        );
        pub fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: CFIndex,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        pub fn CFDataCreate(
            allocator: CFAllocatorRef,
            bytes: *const u8,
            length: CFIndex,
        ) -> CFDataRef;
        pub fn CFStringCreateWithCString(
            allocator: CFAllocatorRef,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
    }

    #[link(name = "CoreMedia", kind = "framework")]
    extern "C" {
        pub static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFStringRef;

        pub fn CMVideoFormatDescriptionCreate(
            allocator: CFAllocatorRef,
            codec_type: u32,
            width: i32,
            height: i32,
            extensions: CFDictionaryRef,
            format_description_out: *mut CMFormatDescriptionRef,
        ) -> OSStatus;
        pub fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
            allocator: CFAllocatorRef,
            parameter_set_count: usize,
            parameter_set_pointers: *const *const u8,
            parameter_set_sizes: *const usize,
            nal_unit_header_length: c_int,
            format_description_out: *mut CMFormatDescriptionRef,
        ) -> OSStatus;
        pub fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            allocator: CFAllocatorRef,
            parameter_set_count: usize,
            parameter_set_pointers: *const *const u8,
            parameter_set_sizes: *const usize,
            nal_unit_header_length: c_int,
            extensions: CFDictionaryRef,
            format_description_out: *mut CMFormatDescriptionRef,
        ) -> OSStatus;
        pub fn CMBlockBufferCreateWithMemoryBlock(
            structure_allocator: CFAllocatorRef,
            memory_block: *mut c_void,
            block_length: usize,
            block_allocator: CFAllocatorRef,
            custom_block_source: *const c_void,
            offset_to_data: usize,
            data_length: usize,
            flags: u32,
            block_buffer_out: *mut CMBlockBufferRef,
        ) -> OSStatus;
        pub fn CMBlockBufferReplaceDataBytes(
            source_bytes: *const c_void,
            destination_buffer: CMBlockBufferRef,
            offset_into_destination: usize,
            data_length: usize,
        ) -> OSStatus;
        pub fn CMSampleBufferCreateReady(
            allocator: CFAllocatorRef,
            data_buffer: CMBlockBufferRef,
            format_description: CMFormatDescriptionRef,
            num_samples: CFIndex,
            num_sample_timing_entries: CFIndex,
            sample_timing_array: *const CMSampleTimingInfo,
            num_sample_size_entries: CFIndex,
            sample_size_array: *const usize,
            sample_buffer_out: *mut CMSampleBufferRef,
        ) -> OSStatus;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        pub static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
        pub static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
        pub static kCVPixelBufferMetalCompatibilityKey: CFStringRef;

        pub fn CVPixelBufferLockBaseAddress(pixel_buffer: CVImageBufferRef, lock_flags: u64)
            -> i32;
        pub fn CVPixelBufferUnlockBaseAddress(
            pixel_buffer: CVImageBufferRef,
            unlock_flags: u64,
        ) -> i32;
        pub fn CVPixelBufferGetPixelFormatType(pixel_buffer: CVImageBufferRef) -> u32;
        pub fn CVPixelBufferGetWidth(pixel_buffer: CVImageBufferRef) -> usize;
        pub fn CVPixelBufferGetHeight(pixel_buffer: CVImageBufferRef) -> usize;
        pub fn CVPixelBufferIsPlanar(pixel_buffer: CVImageBufferRef) -> Boolean;
        pub fn CVPixelBufferGetPlaneCount(pixel_buffer: CVImageBufferRef) -> usize;
        pub fn CVPixelBufferGetBaseAddressOfPlane(
            pixel_buffer: CVImageBufferRef,
            plane_index: usize,
        ) -> *mut c_void;
        pub fn CVPixelBufferGetBytesPerRowOfPlane(
            pixel_buffer: CVImageBufferRef,
            plane_index: usize,
        ) -> usize;
        pub fn CVPixelBufferGetHeightOfPlane(
            pixel_buffer: CVImageBufferRef,
            plane_index: usize,
        ) -> usize;
    }

    #[link(name = "VideoToolbox", kind = "framework")]
    extern "C" {
        pub static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFStringRef;

        pub fn VTDecompressionSessionCreate(
            allocator: CFAllocatorRef,
            video_format_description: CMFormatDescriptionRef,
            video_decoder_specification: CFDictionaryRef,
            destination_image_buffer_attributes: CFDictionaryRef,
            output_callback: *const VTDecompressionOutputCallbackRecord,
            decompression_session_out: *mut VTDecompressionSessionRef,
        ) -> OSStatus;
        pub fn VTDecompressionSessionDecodeFrame(
            session: VTDecompressionSessionRef,
            sample_buffer: CMSampleBufferRef,
            decode_flags: u32,
            source_frame_ref_con: *mut c_void,
            info_flags_out: *mut u32,
        ) -> OSStatus;
        pub fn VTDecompressionSessionFinishDelayedFrames(
            session: VTDecompressionSessionRef,
        ) -> OSStatus;
        pub fn VTDecompressionSessionWaitForAsynchronousFrames(
            session: VTDecompressionSessionRef,
        ) -> OSStatus;
        pub fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
        pub fn VTDecompressionSessionCanAcceptFormatDescription(
            session: VTDecompressionSessionRef,
            new_format_desc: CMFormatDescriptionRef,
        ) -> Boolean;
        pub fn VTIsHardwareDecodeSupported(codec_type: u32) -> Boolean;
        pub fn VTRegisterSupplementalVideoDecoderIfAvailable(codec_type: u32);
    }
}

// ---------------------------------------------------------------------------
// The decoder (macOS)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub(super) mod imp {
    use std::collections::HashMap;
    use std::ffi::{c_void, CStr};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::ptr;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};

    use super::ffi::*;
    use super::*;
    use crate::decoders::{CodecDecode, DecodeCaps};
    use crate::hwdec::pixel_buffer_macos::{CopiedPicture, PixelBufferImage};
    use crate::hwdec::{HwProbe, DRM_FORMAT_NV12, DRM_FORMAT_P010};
    use crate::{
        DmaBufExport, Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame,
        ZeroCopyFrame,
    };

    fn hw_err(msg: impl Into<String>) -> PlayerError {
        PlayerError::HwDec(msg.into())
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The supplemental VP9 and AV1 decoders (macOS 11+; AV1 where the Mac
    /// has one) register once per process.
    fn register_supplemental_decoders() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            // SAFETY: plain calls; no-ops where no supplemental decoder exists.
            unsafe {
                VTRegisterSupplementalVideoDecoderIfAvailable(FOURCC_VP09);
                VTRegisterSupplementalVideoDecoderIfAvailable(FOURCC_AV01);
            }
        });
    }

    fn hardware_decode_supported(codec_type: u32) -> bool {
        register_supplemental_decoders();
        // SAFETY: plain query.
        unsafe { VTIsHardwareDecodeSupported(codec_type) != 0 }
    }

    /// What VideoToolbox on this machine offers. H.264 and HEVC always
    /// decode (VideoToolbox falls back to its own software decoders, e.g. in
    /// virtual machines); VP9 and AV1 only with a hardware decoder.
    pub fn probe() -> Result<HwProbe> {
        let mut codecs = vec!["h264", "hevc"];
        let mut profiles = Vec::new();
        for (name, code) in [
            ("h264", FOURCC_AVC1),
            ("hevc", FOURCC_HVC1),
            ("vp9", FOURCC_VP09),
            ("av1", FOURCC_AV01),
        ] {
            let hw = hardware_decode_supported(code);
            if hw && matches!(name, "vp9" | "av1") {
                codecs.push(name);
            }
            if hw || matches!(name, "h264" | "hevc") {
                profiles.push(format!(
                    "{} ({})",
                    fourcc_name(code),
                    if hw { "hardware" } else { "software" }
                ));
            }
        }
        Ok(HwProbe {
            backend: "videotoolbox",
            device: "Apple VideoToolbox".into(),
            vendor: "Apple".into(),
            profiles,
            codecs,
            // Decoded pixel buffers leave as they are (`decode_dmabuf`).
            zero_copy: true,
        })
    }

    /// What [`create_video_decoder`] takes on this Mac. H.264 and HEVC always
    /// decode, by VideoToolbox's own software where the Mac is too old. (It is
    /// not known which Macs take 10-bit H.264: it counts as decoded.)
    pub fn decodes() -> DecodeCaps {
        let where_supported = |code: u32| {
            if hardware_decode_supported(code) {
                CodecDecode::HARDWARE
            } else {
                CodecDecode::default()
            }
        };
        DecodeCaps {
            h264: CodecDecode::HARDWARE,
            hevc: CodecDecode::HARDWARE,
            vp9: where_supported(FOURCC_VP09),
            av1: where_supported(FOURCC_AV01),
            older: CodecDecode::default(),
            vc1: CodecDecode::default(),
        }
    }

    /// A VideoToolbox decoder for `track`.
    pub fn create_video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
        crate::hwdec::check_dolby_vision(track)?;
        Ok(Box::new(VideoToolboxDecoder::new(track)?))
    }

    // -- CoreFoundation ownership ------------------------------------------

    /// An owned CoreFoundation reference, released on drop.
    pub(in crate::hwdec) struct Cf(pub(in crate::hwdec) CFTypeRef);

    // SAFETY: the CF objects held here (dictionaries, numbers, data,
    // strings, format descriptions, block and sample buffers) are
    // immutable once built and CoreFoundation reference counting is
    // thread-safe.
    unsafe impl Send for Cf {}

    impl Cf {
        fn new(raw: CFTypeRef, what: &str) -> Result<Cf> {
            if raw.is_null() {
                Err(hw_err(format!("could not create {what}")))
            } else {
                Ok(Cf(raw))
            }
        }
    }

    impl Drop for Cf {
        fn drop(&mut self) {
            // SAFETY: we own one reference.
            unsafe { CFRelease(self.0) };
        }
    }

    pub(in crate::hwdec) fn cf_dictionary() -> Result<Cf> {
        // SAFETY: the type callbacks are CoreFoundation's statics.
        let raw = unsafe {
            CFDictionaryCreateMutable(
                ptr::null(),
                0,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        Cf::new(raw as CFTypeRef, "a dictionary")
    }

    pub(in crate::hwdec) fn cf_set(dict: &Cf, key: CFStringRef, value: CFTypeRef) {
        // SAFETY: `dict` is a mutable dictionary we created; the dictionary
        // retains key and value.
        unsafe { CFDictionarySetValue(dict.0 as CFMutableDictionaryRef, key, value) };
    }

    pub(in crate::hwdec) fn cf_i32(v: i32) -> Result<Cf> {
        // SAFETY: `v` outlives the call, which copies it.
        let raw = unsafe {
            CFNumberCreate(
                ptr::null(),
                CF_NUMBER_SINT32,
                &v as *const i32 as *const c_void,
            )
        };
        Cf::new(raw, "a number")
    }

    pub(in crate::hwdec) fn cf_data(bytes: &[u8]) -> Result<Cf> {
        // SAFETY: CFDataCreate copies the bytes.
        let raw = unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) };
        Cf::new(raw, "a data object")
    }

    fn cf_string(s: &CStr) -> Result<Cf> {
        // SAFETY: NUL-terminated input, copied.
        let raw =
            unsafe { CFStringCreateWithCString(ptr::null(), s.as_ptr(), CF_STRING_ENCODING_UTF8) };
        Cf::new(raw, "a string")
    }

    /// A `CMVideoFormatDescription` for `spec`.
    fn format_description(spec: &FormatSpec) -> Result<Cf> {
        let mut out: CMFormatDescriptionRef = ptr::null();
        let status = match &spec.source {
            ConfigSource::Atom {
                codec_type,
                key,
                atom,
            } => {
                let atoms = cf_dictionary()?;
                let key = cf_string(key)?;
                let data = cf_data(atom)?;
                cf_set(&atoms, key.0, data.0);
                let extensions = cf_dictionary()?;
                // SAFETY: CoreMedia's constant key.
                cf_set(
                    &extensions,
                    unsafe { kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms },
                    atoms.0,
                );
                let (w, h) = if spec.width > 0 && spec.height > 0 {
                    (spec.width, spec.height)
                } else {
                    (1920, 1080)
                };
                // SAFETY: valid dictionary and out pointer.
                unsafe {
                    CMVideoFormatDescriptionCreate(
                        ptr::null(),
                        *codec_type,
                        w.min(i32::MAX as u32) as i32,
                        h.min(i32::MAX as u32) as i32,
                        extensions.0,
                        &mut out,
                    )
                }
            }
            ConfigSource::H264(sets) | ConfigSource::Hevc(sets) => {
                let nals = sets.all();
                let pointers: Vec<*const u8> = nals.iter().map(|n| n.as_ptr()).collect();
                let sizes: Vec<usize> = nals.iter().map(|n| n.len()).collect();
                // SAFETY: the pointer / size arrays describe `nals`, alive
                // for the call (CoreMedia copies them).
                unsafe {
                    if matches!(spec.source, ConfigSource::H264(_)) {
                        CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            ptr::null(),
                            nals.len(),
                            pointers.as_ptr(),
                            sizes.as_ptr(),
                            4,
                            &mut out,
                        )
                    } else {
                        CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            ptr::null(),
                            nals.len(),
                            pointers.as_ptr(),
                            sizes.as_ptr(),
                            4,
                            ptr::null(),
                            &mut out,
                        )
                    }
                }
            }
        };
        if status != NO_ERR || out.is_null() {
            return Err(hw_err(format!(
                "VideoToolbox rejected the format description (OSStatus {status})"
            )));
        }
        Ok(Cf(out))
    }

    // -- Decoded pictures --------------------------------------------------

    /// A retained `CVPixelBuffer` (`hwdec/pixel_buffer_macos.rs`).
    type PixelBuffer = PixelBufferImage;

    // -- Shared state and the output callback ------------------------------

    /// What is known of a packet that went into the session.
    #[derive(Clone, Copy)]
    struct Submitted {
        /// Its exact time (the microsecond `CMTime` would round it).
        pts_secs: f64,
        keyframe: bool,
        /// What the stream said of its pictures' colours by then: a picture
        /// comes out when the stream may be past a change of them.
        signal: ColorSignal,
    }

    /// A picture that came out, and the packet it was.
    struct Decoded {
        packet: Submitted,
        buffer: PixelBuffer,
    }

    /// What the output callback (on VideoToolbox's threads) shares with the
    /// decoder.
    #[derive(Default)]
    struct Shared {
        queue: ReorderQueue<Decoded>,
        /// The packets on their way, by `sourceFrameRefCon`.
        sent: HashMap<u64, Submitted>,
        seek_floor: Option<f64>,
        /// The session died: another one is needed.
        session_lost: Option<OSStatus>,
        /// What VideoToolbox took and then reported as undecodable.
        bad: BadRun,
    }

    /// [`Shared`], and the bell the callback rings when a packet is through.
    #[derive(Default)]
    struct Port {
        shared: Mutex<Shared>,
        through: Condvar,
    }

    extern "C" fn output_callback(
        refcon: *mut c_void,
        source: *mut c_void,
        status: OSStatus,
        info_flags: u32,
        image: CVImageBufferRef,
        pts: CMTime,
        _duration: CMTime,
    ) {
        if refcon.is_null() {
            return;
        }
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `refcon` is `Arc::as_ptr` of the decoder's port, which
            // outlives the session: the decoder invalidates and releases its
            // session (after which VideoToolbox makes no more calls) before
            // the `Arc` is dropped.
            let port = unsafe { &*(refcon as *const Port) };
            let mut s = lock(&port.shared);
            let seq = source as usize as u64;
            let sent = s.sent.remove(&seq);
            port.through.notify_one();
            match Answer::of(status) {
                Answer::Fine => s.bad = BadRun::default(),
                Answer::BadPicture => {
                    s.bad.add(sent.is_some_and(|p| p.keyframe));
                    return;
                }
                Answer::Lost => {
                    s.session_lost.get_or_insert(status);
                    return;
                }
            }
            if image.is_null() || info_flags & DECODE_INFO_FRAME_DROPPED != 0 {
                return;
            }
            let packet = sent.unwrap_or(Submitted {
                pts_secs: pts.secs().unwrap_or(0.0),
                keyframe: false,
                signal: ColorSignal::default(),
            });
            if below_seek_floor(s.seek_floor, packet.pts_secs) {
                return;
            }
            // SAFETY: `image` is valid for the callback; retained here.
            let buffer = unsafe { PixelBuffer::retain(image) };
            let at = secs_to_micros(packet.pts_secs);
            s.queue.push(at, seq, Decoded { packet, buffer });
        }));
    }

    // -- Sessions ------------------------------------------------------------

    struct Session {
        raw: VTDecompressionSessionRef,
        /// The description samples are tagged with.
        format: Cf,
        pixel_format: u32,
    }

    // SAFETY: a decompression session may be driven from any thread; the
    // decoder uses it from one thread at a time (`&mut self`).
    unsafe impl Send for Session {}

    impl Session {
        /// On the Mac's graphics chip where that can, unless not `hardware`.
        fn new(
            spec: &FormatSpec,
            format: Cf,
            hardware: bool,
            refcon: *const Port,
        ) -> Result<Session> {
            let pixel_format = spec.pixel_format();
            let decoder_spec = cf_dictionary()?;
            // SAFETY: VideoToolbox / CoreFoundation constants.
            unsafe {
                cf_set(
                    &decoder_spec,
                    kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
                    if hardware {
                        kCFBooleanTrue
                    } else {
                        kCFBooleanFalse
                    },
                );
            }
            let attributes = cf_dictionary()?;
            let pixel_format_number = cf_i32(pixel_format as i32)?;
            let iosurface = cf_dictionary()?;
            // SAFETY: CoreVideo constants.
            unsafe {
                cf_set(
                    &attributes,
                    kCVPixelBufferPixelFormatTypeKey,
                    pixel_format_number.0,
                );
                cf_set(
                    &attributes,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    iosurface.0,
                );
                // What a system video layer (and Metal) shows without a copy.
                cf_set(
                    &attributes,
                    kCVPixelBufferMetalCompatibilityKey,
                    kCFBooleanTrue,
                );
            }
            let callback = VTDecompressionOutputCallbackRecord {
                decompression_output_callback: Some(output_callback),
                decompression_output_ref_con: refcon as *mut c_void,
            };
            let mut raw: VTDecompressionSessionRef = ptr::null_mut();
            // SAFETY: every argument is valid for the call; VideoToolbox
            // copies the callback record and retains the dictionaries.
            let status = unsafe {
                VTDecompressionSessionCreate(
                    ptr::null(),
                    format.0,
                    decoder_spec.0,
                    attributes.0,
                    &callback,
                    &mut raw,
                )
            };
            if status != NO_ERR || raw.is_null() {
                return Err(hw_err(format!(
                    "VideoToolbox could not create a decoder session (OSStatus {status})"
                )));
            }
            log::debug!(
                "VideoToolbox session: {}x{}, output '{}', reorder depth {}",
                spec.width,
                spec.height,
                fourcc_name(pixel_format),
                spec.reorder_depth
            );
            Ok(Session {
                raw,
                format,
                pixel_format,
            })
        }

        /// Emit the frames VideoToolbox holds back.
        fn finish_delayed(&self) {
            // SAFETY: valid session.
            unsafe { VTDecompressionSessionFinishDelayedFrames(self.raw) };
        }

        /// Block until every submitted frame went through the callback.
        fn wait(&self) {
            // SAFETY: valid session.
            unsafe { VTDecompressionSessionWaitForAsynchronousFrames(self.raw) };
        }

        fn can_accept(&self, format: &Cf) -> bool {
            // SAFETY: valid session and description.
            unsafe { VTDecompressionSessionCanAcceptFormatDescription(self.raw, format.0) != 0 }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            // SAFETY: valid session, released exactly once. After Invalidate
            // VideoToolbox makes no more output callbacks.
            unsafe {
                VTDecompressionSessionWaitForAsynchronousFrames(self.raw);
                VTDecompressionSessionInvalidate(self.raw);
                CFRelease(self.raw as CFTypeRef);
            }
        }
    }

    /// One packet made ready for VideoToolbox.
    struct Prepared<'a> {
        sample: Cow<'a, [u8]>,
        keyframe: bool,
        /// HEVC: the keyframe is a CRA / BLA (its RASL pictures follow).
        open_gop: bool,
        /// HEVC: every slice is a RASL picture.
        rasl: bool,
        /// Nothing later depends on it ([`bitstream::PreRollGate`]).
        disposable: bool,
        /// The picture parameter sets it brought, as they stand in a sample
        /// (for [`NewFormat::PassPps`]).
        pps: Vec<u8>,
    }

    /// VideoToolbox decoding into NV12 / P010 pixel buffers, handed on as
    /// they are or copied into system-memory frames.
    pub struct VideoToolboxDecoder {
        // Field order matters: the session goes (waited for, invalidated,
        // released) before `port`, the callback's refcon. `Drop` makes that
        // explicit as well.
        session: Option<Session>,
        port: Arc<Port>,
        name: &'static str,
        /// Whether the graphics chip may decode.
        hardware: bool,
        track: VideoTrackInfo,
        nal_codec: Option<NalCodec>,
        nal_length_size: u8,
        /// Every parameter set the stream has given, and those of them that
        /// `spec` is made of.
        params: ParamSets,
        in_use: ParamSets,
        spec: Option<FormatSpec>,
        /// `spec` changed since the session was set up, and whether only by
        /// picture parameter sets.
        format_dirty: bool,
        pps_only: bool,
        /// The session finds new picture parameter sets in the samples.
        pass_pps: bool,
        reorder_depth: usize,
        track_signal: ColorSignal,
        light: StreamLight,
        dolby_vision_ipt: bool,
        need_keyframe: bool,
        skip_rasl: bool,
        seek_floor: Option<f64>,
        next_seq: u64,
        fortune: Fortune,
        /// The session is lost, and why; no other was made yet.
        lost: Option<OSStatus>,
        /// This run of bad pictures had its new session.
        renewed: bool,
        /// See [`VideoDecoder::restarted`], and whether the jump that follows
        /// is the one it asks for.
        start_over: bool,
        own_jump: bool,
        /// H.264 / HEVC: which access units a seek pre-roll may leave out.
        pre_roll: Option<bitstream::PreRollGate>,
        /// Access units not submitted before the current seek floor.
        skipped_decodes: u32,
    }

    impl VideoToolboxDecoder {
        pub fn new(track: &VideoTrackInfo) -> Result<Self> {
            Self::open(track, true)
        }

        /// The system's own H.264 or HEVC decoder on the processor.
        pub fn software(track: &VideoTrackInfo) -> Result<Self> {
            if !matches!(track.codec, VideoCodec::H264 | VideoCodec::Hevc) {
                return Err(PlayerError::UnsupportedCodec(format!(
                    "VideoToolbox has no software decoder for {:?}",
                    track.codec
                )));
            }
            Self::open(track, false)
        }

        fn open(track: &VideoTrackInfo, hardware: bool) -> Result<Self> {
            register_supplemental_decoders();
            let (name, nal_codec) = match track.codec {
                VideoCodec::H264 if !hardware => {
                    ("VideoToolbox H.264 (software)", Some(NalCodec::H264))
                }
                VideoCodec::Hevc if !hardware => {
                    ("VideoToolbox HEVC (software)", Some(NalCodec::Hevc))
                }
                VideoCodec::H264 => ("VideoToolbox H.264", Some(NalCodec::H264)),
                VideoCodec::Hevc => ("VideoToolbox HEVC", Some(NalCodec::Hevc)),
                VideoCodec::Vp9 => {
                    if !hardware_decode_supported(FOURCC_VP09) {
                        return Err(hw_err("no VideoToolbox VP9 hardware decoder on this Mac"));
                    }
                    ("VideoToolbox VP9", None)
                }
                VideoCodec::Av1 => {
                    if !hardware_decode_supported(FOURCC_AV01) {
                        return Err(hw_err("no VideoToolbox AV1 hardware decoder on this Mac"));
                    }
                    ("VideoToolbox AV1", None)
                }
                ref other => {
                    return Err(PlayerError::UnsupportedCodec(format!(
                        "VideoToolbox does not decode {other:?}"
                    )))
                }
            };
            let mut dec = Self {
                session: None,
                port: Arc::default(),
                name,
                hardware,
                track: track.clone(),
                nal_codec,
                nal_length_size: 0,
                params: ParamSets::default(),
                in_use: ParamSets::default(),
                spec: None,
                format_dirty: false,
                pps_only: false,
                pass_pps: false,
                reorder_depth: 0,
                track_signal: ColorSignal::from_track(track),
                light: StreamLight::default(),
                dolby_vision_ipt: track.dolby_vision_ipt() && track.codec == VideoCodec::Hevc,
                need_keyframe: true,
                skip_rasl: false,
                seek_floor: None,
                next_seq: 1,
                fortune: Fortune::default(),
                lost: None,
                renewed: false,
                start_over: false,
                own_jump: false,
                pre_roll: None,
                skipped_decodes: 0,
            };
            dec.spec = dec.initial_spec()?;
            dec.in_use = dec.params.clone();
            dec.pre_roll = nal_codec.map(|codec| pre_roll_gate(codec, &dec.params));
            if dec.spec.is_some() {
                // Fail now (so the engine picks a software decoder) when
                // VideoToolbox cannot take this stream.
                dec.make_session()?;
            }
            Ok(dec)
        }

        fn refcon(&self) -> *const Port {
            Arc::as_ptr(&self.port)
        }

        /// The format the track's codec record describes, if it has one.
        fn initial_spec(&mut self) -> Result<Option<FormatSpec>> {
            let track = self.track.clone();
            let extra = &track.extra_data;
            if let Some(codec) = self.nal_codec {
                let units = bitstream::TrackUnits::of(&track)?;
                self.nal_length_size = units.nal_length_size;
                self.params = ParamSets::from_nals(codec, &units.units());
                for nal in &units.nals {
                    self.take_sei(codec, nal);
                }
                if extra.is_empty() || bitstream::looks_like_annexb(extra) {
                    // No record to hand on: the parameter sets make one.
                    return Ok(self.spec_from_params(codec, &self.params));
                }
            }
            match track.codec {
                VideoCodec::H264 => {
                    if !self.params.complete(NalCodec::H264) {
                        // `avc3`-style: parameter sets arrive in band.
                        return Ok(None);
                    }
                    let atom = avcc_with_four_byte_lengths(extra)
                        .ok_or_else(|| hw_err("invalid avcC record"))?;
                    let source = ConfigSource::Atom {
                        codec_type: FOURCC_AVC1,
                        key: c"avcC",
                        atom,
                    };
                    Ok(Some(FormatSpec::h264(&track, source, &self.params.sps)))
                }
                VideoCodec::Hevc => {
                    let cfg = hevc::HvccConfig::parse(extra)?;
                    if !self.params.complete(NalCodec::Hevc) {
                        return Ok(None);
                    }
                    // Only `hvcC`: a Dolby Vision `dvcC` / `dvvC` would make
                    // VideoToolbox treat Profile 5 as Dolby Vision instead of
                    // handing out its IPT-PQ-c2 base layer as P010.
                    let atom = hvcc_with_four_byte_lengths(extra)
                        .ok_or_else(|| hw_err("invalid hvcC record"))?;
                    let source = ConfigSource::Atom {
                        codec_type: FOURCC_HVC1,
                        key: c"hvcC",
                        atom,
                    };
                    let bit_depth = Some(u32::from(cfg.bit_depth_luma_minus8) + 8);
                    Ok(Some(FormatSpec::hevc(
                        &track,
                        source,
                        &self.params.sps,
                        bit_depth,
                    )))
                }
                VideoCodec::Vp9 => {
                    Ok(vpcc_from_track(&track).map(|vpcc| FormatSpec::vp9(&track, vpcc, None)))
                }
                VideoCodec::Av1 => {
                    let Ok(record) = av1::Av1Config::parse(extra) else {
                        return Ok(None);
                    };
                    // Without the sequence header in configOBUs, build the
                    // record from the first keyframe's.
                    let Some(seq) = find_av1_sequence_header(&record.config_obus) else {
                        return Ok(None);
                    };
                    let header = av1::Av1SequenceHeader::parse(seq).ok();
                    Ok(Some(FormatSpec::av1(
                        &track,
                        extra.clone(),
                        header.as_ref(),
                    )))
                }
                _ => Ok(None),
            }
        }

        fn take_sei(&mut self, codec: NalCodec, nal: &[u8]) {
            if codec.nal_type(nal).is_some_and(|t| codec.is_sei(t)) {
                if let Some(ebsp) = nal.get(codec.header_len()..) {
                    self.light.take_sei(ebsp);
                }
            }
        }

        fn spec_from_params(&self, codec: NalCodec, sets: &ParamSets) -> Option<FormatSpec> {
            if !sets.complete(codec) {
                return None;
            }
            Some(match codec {
                NalCodec::H264 => {
                    let source = ConfigSource::H264(sets.clone());
                    FormatSpec::h264(&self.track, source, &sets.sps)
                }
                NalCodec::Hevc => {
                    let source = ConfigSource::Hevc(sets.clone());
                    FormatSpec::hevc(&self.track, source, &sets.sps, None)
                }
            })
        }

        fn set_spec(&mut self, spec: FormatSpec, pps_only: bool) {
            if self.spec.as_ref() != Some(&spec) {
                self.spec = Some(spec);
                self.pps_only = pps_only && (self.pps_only || !self.format_dirty);
                self.format_dirty = true;
            }
        }

        /// The parameter sets of a packet, and of its picture: the format to
        /// decode with changes when these are others than the last.
        fn follow_params(&mut self, codec: NalCodec, nals: &[&[u8]], keyframe: bool) {
            let found = ParamSets::from_nals(codec, nals);
            if !found.sps.is_empty() {
                // (The message comes again behind them, if it still holds.)
                self.light.new_sequence();
            }
            if !found.is_empty() {
                self.params = found.merged_over(codec, &self.params);
            } else if !keyframe {
                return;
            }
            let wanted = self.params.of_picture(codec, nals);
            let wanted = wanted.unwrap_or_else(|| self.params.clone());
            if wanted == self.in_use {
                return;
            }
            if let Some(spec) = self.spec_from_params(codec, &wanted) {
                self.set_spec(spec, wanted.differ_in_pps_only(&self.in_use));
                self.in_use = wanted;
            }
        }

        // -- Packet preparation -------------------------------------------

        fn prepare_nal<'a>(&mut self, codec: NalCodec, packet: &'a Packet) -> Option<Prepared<'a>> {
            let nals = match bitstream::packet_nals(&packet.data, self.nal_length_size) {
                Ok(nals) => nals,
                Err(e) => {
                    log::warn!("{}: skipping a malformed packet ({e})", self.name);
                    return None;
                }
            };
            let mut scan = bitstream::AuScan::default();
            if let Some(gate) = self.pre_roll.as_mut() {
                for nal in &nals {
                    gate.scan(&mut scan, nal);
                }
            }
            let disposable = self.pre_roll.as_ref().is_some_and(|g| g.disposable(&scan));
            let mut irap = None;
            let mut slices = 0;
            let mut rasl_slices = 0;
            let mut pps = Vec::new();
            for nal in &nals {
                let Some(t) = codec.nal_type(nal) else {
                    continue;
                };
                if codec.layer_id(nal) != 0 {
                    continue;
                }
                if codec.is_pps(t) {
                    pps.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    pps.extend_from_slice(nal);
                }
                if !codec.is_slice(t) {
                    continue;
                }
                slices += 1;
                if codec == NalCodec::Hevc && hevc::is_rasl(t) {
                    rasl_slices += 1;
                }
                if irap.is_none() && codec.is_random_access(t) {
                    irap = Some(t);
                }
            }
            // The container's flag also admits recovery-point I pictures
            // (open-GOP H.264 in TS); IDR / IRAP units count regardless.
            let keyframe = irap.is_some() || packet.is_keyframe;
            self.follow_params(codec, &nals, keyframe);
            for nal in &nals {
                self.take_sei(codec, nal);
            }
            let sample = if is_length_prefixed_sample(codec, &packet.data, &nals) {
                Cow::Borrowed(packet.data.as_slice())
            } else {
                Cow::Owned(length_prefixed_sample(codec, &nals))
            };
            Some(Prepared {
                sample,
                keyframe,
                open_gop: irap.is_some_and(|t| codec == NalCodec::Hevc && !hevc::is_idr(t)),
                rasl: slices > 0 && rasl_slices == slices,
                disposable,
                pps,
            })
        }

        /// The format a VP9 or AV1 keyframe says it has.
        fn follow_keyframe(&mut self, now: FormatSpec) {
            if self
                .spec
                .as_ref()
                .is_none_or(|spec| spec.differs_from(&now))
            {
                self.set_spec(now, false);
            }
        }

        fn prepare_vp9<'a>(&mut self, packet: &'a Packet) -> Prepared<'a> {
            let frames = vp9::split_vp9_superframe(&packet.data);
            let header = frames
                .first()
                .and_then(|f| vp9::Vp9FrameHeader::parse(f).ok());
            let keyframe = header
                .as_ref()
                .map_or(packet.is_keyframe, |h| h.is_keyframe());
            if let Some(h) = header.as_ref().filter(|h| h.is_keyframe()) {
                let vpcc = vpcc_from_keyframe(h, &self.track);
                self.follow_keyframe(FormatSpec::vp9(
                    &self.track,
                    vpcc,
                    Some((h.width, h.height)),
                ));
            }
            Prepared {
                sample: Cow::Borrowed(&packet.data),
                keyframe,
                open_gop: false,
                rasl: false,
                // VP9 is never skipped: its "non-reference" frames still
                // update the probability contexts.
                disposable: false,
                pps: Vec::new(),
            }
        }

        fn prepare_av1<'a>(&mut self, packet: &'a Packet) -> Prepared<'a> {
            let sample = match strip_av1_temporal_delimiters(&packet.data) {
                Some(stripped) => Cow::Owned(stripped),
                None => Cow::Borrowed(packet.data.as_slice()),
            };
            let mut sequence_header = None;
            if let Ok(obus) = av1::split_obus(&sample) {
                for obu in obus {
                    match obu.obu_type {
                        av1::OBU_SEQUENCE_HEADER if sequence_header.is_none() => {
                            sequence_header = Some(obu.payload.to_vec());
                        }
                        av1::OBU_METADATA => {
                            let _ = self.light.take_av1(obu.payload);
                        }
                        _ => {}
                    }
                }
            }
            let keyframe = sequence_header.is_some() || packet.is_keyframe;
            if let Some(seq) = &sequence_header {
                match av1c_from_sequence_header(seq) {
                    Ok((av1c, header)) => {
                        self.follow_keyframe(FormatSpec::av1(&self.track, av1c, Some(&header)));
                    }
                    Err(e) => log::warn!("{}: sequence header ignored ({e})", self.name),
                }
            }
            Prepared {
                sample,
                keyframe,
                open_gop: false,
                rasl: false,
                disposable: false,
                pps: Vec::new(),
            }
        }

        // -- Sessions -------------------------------------------------------

        /// A session for the format in force, in the place of any other.
        fn make_session(&mut self) -> Result<()> {
            let spec = self
                .spec
                .clone()
                .ok_or_else(|| hw_err("no format to make a VideoToolbox session with"))?;
            self.session = None;
            let format = format_description(&spec)?;
            self.session = Some(Session::new(&spec, format, self.hardware, self.refcon())?);
            self.format_dirty = false;
            self.pps_only = false;
            self.pass_pps = false;
            self.reorder_depth = spec.reorder_depth;
            Ok(())
        }

        /// The session does not work any more. The pictures that came out of
        /// it stay.
        fn lose_session(&mut self, status: OSStatus) {
            log::warn!("{}: session lost (OSStatus {status})", self.name);
            self.session = None;
            self.need_keyframe = true;
            self.lost.get_or_insert(status);
            let mut s = lock(&self.port.shared);
            s.session_lost = None;
            s.sent.clear();
        }

        /// Whether a session is there to go on with, or may be made again now.
        fn mend(&mut self) -> Result<bool> {
            let (lost, bad) = {
                let mut s = lock(&self.port.shared);
                (s.session_lost.take(), s.bad)
            };
            if let Some(status) = lost {
                self.lose_session(status);
            } else if bad.suspicious() && !std::mem::replace(&mut self.renewed, true) {
                log::warn!(
                    "{}: {} bad pictures in a row; a new session",
                    self.name,
                    bad.pictures
                );
                self.session = None;
                self.need_keyframe = true;
            }
            let Some(status) = self.lost else {
                return Ok(true);
            };
            match self.fortune.lost(Instant::now()) {
                Cure::Again => {
                    self.lost = None;
                    self.start_over = true;
                    Ok(true)
                }
                Cure::Later => Ok(false),
                Cure::GiveUp => Err(hw_err(format!(
                    "VideoToolbox does not get on with this film: its sessions fail one after \
                     the other (OSStatus {status})"
                ))),
            }
        }

        /// A session for the current format: made, kept, or replaced after
        /// draining the old one. `false`: this picture is not for any.
        fn ensure_session(&mut self, prepared: &Prepared<'_>) -> Result<bool> {
            if self.session.is_none() {
                self.make_session()?;
                return Ok(true);
            }
            let Some(spec) = self.spec.clone().filter(|_| self.format_dirty) else {
                return Ok(true);
            };
            let format = format_description(&spec)?;
            let session = self.session.as_mut().expect("checked above");
            let accepted =
                session.pixel_format == spec.pixel_format() && session.can_accept(&format);
            match NewFormat::of(accepted, self.pps_only, prepared.keyframe) {
                NewFormat::Take => {
                    session.format = format;
                    self.pass_pps = false;
                }
                NewFormat::PassPps => self.pass_pps = true,
                NewFormat::Replace => {
                    log::debug!("{}: new format; starting a new session", self.name);
                    session.finish_delayed();
                    session.wait();
                    // The drained pictures stay queued and come out in order.
                    self.make_session()?;
                    // It has not seen the pictures before this keyframe.
                    self.skip_rasl = prepared.open_gop;
                }
                NewFormat::Wait => {
                    self.need_keyframe = true;
                    return Ok(false);
                }
            }
            self.format_dirty = false;
            self.pps_only = false;
            self.reorder_depth = spec.reorder_depth;
            Ok(true)
        }

        /// Waits until the session has room for another packet.
        fn make_room(&self) -> MutexGuard<'_, Shared> {
            let mut s = lock(&self.port.shared);
            let until = Instant::now() + Duration::from_millis(500);
            while s.sent.len() >= MOST_AT_ONCE {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    // (It never answers for them: they count as gone.)
                    log::warn!("{}: {} packets without an answer", self.name, s.sent.len());
                    s.sent.clear();
                    break;
                }
                let waited = self.port.through.wait_timeout(s, left);
                s = waited.unwrap_or_else(|e| e.into_inner()).0;
            }
            s
        }

        /// Hand one sample to VideoToolbox; its status.
        fn submit(
            &mut self,
            sample: &[u8],
            packet: &Packet,
            keyframe: bool,
            hide: bool,
        ) -> Result<OSStatus> {
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| hw_err("no VideoToolbox session"))?;
            let mut block: CMBlockBufferRef = ptr::null_mut();
            // SAFETY: CoreMedia allocates `sample.len()` bytes now
            // (AssureMemoryNow) and copies the sample in, so the buffer does
            // not borrow `sample` past this call.
            let status = unsafe {
                CMBlockBufferCreateWithMemoryBlock(
                    ptr::null(),
                    ptr::null_mut(),
                    sample.len(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    sample.len(),
                    BLOCK_BUFFER_ASSURE_MEMORY_NOW,
                    &mut block,
                )
            };
            if status != NO_ERR || block.is_null() {
                return Err(hw_err(format!(
                    "could not allocate a sample buffer (OSStatus {status})"
                )));
            }
            let block = Cf(block as CFTypeRef);
            // SAFETY: `block` holds `sample.len()` bytes.
            let status = unsafe {
                CMBlockBufferReplaceDataBytes(
                    sample.as_ptr() as *const c_void,
                    block.0 as CMBlockBufferRef,
                    0,
                    sample.len(),
                )
            };
            if status != NO_ERR {
                return Err(hw_err(format!(
                    "could not fill a sample buffer (OSStatus {status})"
                )));
            }
            let timing = CMSampleTimingInfo {
                duration: if packet.duration_secs > 0.0 {
                    CMTime::from_secs(packet.duration_secs)
                } else {
                    CMTime::INVALID
                },
                presentation_time_stamp: CMTime::from_secs(packet.pts_secs),
                decode_time_stamp: CMTime::from_secs(packet.dts_secs),
            };
            let size = sample.len();
            let mut sample_buffer: CMSampleBufferRef = ptr::null_mut();
            // SAFETY: valid block buffer, format, timing and size for one
            // sample.
            let status = unsafe {
                CMSampleBufferCreateReady(
                    ptr::null(),
                    block.0 as CMBlockBufferRef,
                    session.format.0,
                    1,
                    1,
                    &timing,
                    1,
                    &size,
                    &mut sample_buffer,
                )
            };
            if status != NO_ERR || sample_buffer.is_null() {
                return Err(hw_err(format!(
                    "could not create a sample (OSStatus {status})"
                )));
            }
            let sample_buffer = Cf(sample_buffer as CFTypeRef);
            let seq = self.next_seq;
            let signal = self.spec.as_ref().map(|s| s.signal).unwrap_or_default();
            let sent = Submitted {
                pts_secs: packet.pts_secs,
                keyframe,
                signal: ColorSignal {
                    hdr_metadata: self.light.metadata,
                    ..signal
                },
            };
            self.make_room().sent.insert(seq, sent);
            let flags = DECODE_ASYNC | if hide { DECODE_DO_NOT_OUTPUT } else { 0 };
            let mut info = 0u32;
            // SAFETY: valid session and sample; the refcon is a plain
            // number the callback hands back.
            let status = unsafe {
                VTDecompressionSessionDecodeFrame(
                    session.raw,
                    sample_buffer.0 as CMSampleBufferRef,
                    flags,
                    seq as usize as *mut c_void,
                    &mut info,
                )
            };
            self.next_seq = self.next_seq.wrapping_add(1).max(1);
            if status != NO_ERR {
                lock(&self.port.shared).sent.remove(&seq);
            }
            Ok(status)
        }

        // -- Output -----------------------------------------------------------

        fn picture_color(
            &self,
            signal: &ColorSignal,
            height: u32,
            range: ColorRange,
        ) -> PictureColor {
            let guess = guess_color_space(height);
            let mut color = signal.or(&self.track_signal).resolve(guess);
            // The buffer's pixel format says which range its samples use.
            color.color_range = range;
            if self.dolby_vision_ipt {
                color.dolby_vision_ipt()
            } else {
                color
            }
        }

        fn to_frame(&self, picture: &Decoded) -> Result<VideoFrame> {
            let CopiedPicture {
                format,
                range,
                width,
                height,
                y_plane,
                uv_plane,
            } = picture.buffer.copy_out()?;
            let bps = if format == PixelFormat::P010 { 2 } else { 1 };
            let (y_row, uv_row, _) = plane_geometry(width as usize, height as usize, bps);
            let color = self.picture_color(&picture.packet.signal, height, range);
            Ok(VideoFrame {
                width,
                height,
                pts_secs: picture.packet.pts_secs,
                format,
                color_space: color.color_space,
                transfer: color.transfer,
                color_range: color.color_range,
                hdr_metadata: color.hdr_metadata,
                sar: color.sar,
                rotation_deg: color.rotation_deg,
                y_plane,
                y_stride: y_row as u32,
                uv_plane,
                uv_stride: uv_row as u32,
                chroma_location: color.chroma_location,
                dovi: None,
            })
        }

        /// The picture still in its pixel buffer: nothing is locked or
        /// copied, the buffer is kept alive by the frame.
        fn to_zero_copy(&self, picture: Decoded) -> Result<ZeroCopyFrame> {
            let Decoded {
                packet,
                buffer: buf,
            } = picture;
            let code = buf.pixel_format();
            let (format, range) = buf.layout().ok_or_else(|| {
                hw_err(format!(
                    "VideoToolbox returned an unexpected pixel format '{}'",
                    fourcc_name(code)
                ))
            })?;
            let (width, height) = buf.size();
            let color = self.picture_color(&packet.signal, height, range);
            Ok(ZeroCopyFrame {
                dmabuf: DmaBufExport {
                    width,
                    height,
                    fourcc: if format == PixelFormat::P010 {
                        DRM_FORMAT_P010
                    } else {
                        DRM_FORMAT_NV12
                    },
                    modifier: 0,
                    planes: Vec::new(),
                    pixel_buffer: Some(buf),
                },
                display_width: width,
                display_height: height,
                pts_secs: packet.pts_secs,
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
                surface_lease: None,
                dovi: None,
            })
        }

        /// Pictures ready in presentation order (all of them with `drain`),
        /// still in their pixel buffers.
        fn collect(&mut self, drain: bool) -> Vec<Decoded> {
            let mut ready = {
                let mut s = lock(&self.port.shared);
                if drain {
                    s.queue.drain()
                } else {
                    s.queue.pop_ready(self.reorder_depth)
                }
            };
            ready.retain(|p| !below_seek_floor(self.seek_floor, p.packet.pts_secs));
            if !ready.is_empty() {
                self.fortune.picture();
                self.renewed = false;
            }
            ready
        }

        /// [`Self::collect`] copied into system memory.
        fn frames(&self, ready: Vec<Decoded>) -> Result<Vec<VideoFrame>> {
            ready.iter().map(|picture| self.to_frame(picture)).collect()
        }

        /// [`Self::collect`] handed on as it is.
        fn zero_copy_frames(&self, ready: Vec<Decoded>) -> Result<Vec<ZeroCopyFrame>> {
            ready
                .into_iter()
                .map(|picture| self.to_zero_copy(picture))
                .collect()
        }

        /// Decode one packet; the pictures that are ready, in their pixel
        /// buffers.
        fn decode_buffers(&mut self, packet: &Packet) -> Result<Vec<Decoded>> {
            let goes_on = self.mend()?;
            if packet.data.is_empty() {
                return Ok(self.collect(false));
            }
            let prepared = match self.nal_codec {
                Some(codec) => match self.prepare_nal(codec, packet) {
                    Some(p) => p,
                    None => return Ok(self.collect(false)),
                },
                None if self.track.codec == VideoCodec::Vp9 => self.prepare_vp9(packet),
                None => self.prepare_av1(packet),
            };
            if prepared.sample.is_empty() || self.spec.is_none() || !goes_on {
                return Ok(self.collect(false));
            }
            if self.need_keyframe {
                if !prepared.keyframe {
                    return Ok(self.collect(false));
                }
                self.skip_rasl = prepared.open_gop;
            } else if prepared.keyframe {
                // Decoding runs on: RASL pictures of a later CRA decode.
                self.skip_rasl = false;
            }
            if self.skip_rasl && prepared.rasl {
                // Their references precede the CRA the decode started at.
                return Ok(self.collect(false));
            }
            if !prepared.keyframe
                && prepared.disposable
                && bitstream::seek_skips_decode(self.seek_floor, packet.pts_secs)
            {
                // Seek pre-roll: hidden anyway, and no later picture
                // references it.
                self.skipped_decodes += 1;
                return Ok(self.collect(false));
            }
            if !self.ensure_session(&prepared)? {
                return Ok(self.collect(false));
            }
            let sample = match self.pass_pps && !prepared.pps.is_empty() {
                true => Cow::Owned([&prepared.pps[..], &prepared.sample[..]].concat()),
                false => prepared.sample,
            };
            let hide = below_seek_floor(self.seek_floor, packet.pts_secs);
            let status = self.submit(&sample, packet, prepared.keyframe, hide)?;
            // (Most errors only show up later, in the callback.)
            match Answer::of(status) {
                Answer::Fine => {
                    self.need_keyframe = false;
                    // No need to go back: the film goes on from here.
                    self.start_over &= !prepared.keyframe;
                }
                Answer::BadPicture => {
                    lock(&self.port.shared).bad.add(prepared.keyframe);
                }
                Answer::Lost => self.lose_session(status),
            }
            let ready = self.collect(false);
            let bad = lock(&self.port.shared).bad;
            if ready.is_empty() && bad.too_long() {
                return Err(hw_err(format!(
                    "VideoToolbox could not decode {} pictures in a row",
                    bad.pictures
                )));
            }
            Ok(ready)
        }

        /// Drain the session; every picture left, in its pixel buffer.
        fn flush_buffers(&mut self) -> Vec<Decoded> {
            if let Some(session) = &self.session {
                session.finish_delayed();
                session.wait();
            }
            self.collect(true)
        }
    }

    impl VideoDecoder for VideoToolboxDecoder {
        fn name(&self) -> &str {
            self.name
        }

        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            let ready = self.decode_buffers(packet)?;
            self.frames(ready)
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            let ready = self.flush_buffers();
            self.frames(ready)
        }

        fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
            let ready = self.decode_buffers(packet)?;
            self.zero_copy_frames(ready).map(Some)
        }

        fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
            let ready = self.flush_buffers();
            self.zero_copy_frames(ready).map(Some)
        }

        fn reset(&mut self) -> Result<()> {
            if let Some(session) = &self.session {
                session.wait();
            }
            let in_trouble = {
                let mut s = lock(&self.port.shared);
                s.queue.clear();
                s.sent.clear();
                let bad = std::mem::take(&mut s.bad) != BadRun::default();
                s.session_lost.take().is_some() || bad
            };
            // The next place gets a session that works, whatever became of
            // this one; a jump of the decoder's own is one of its tries.
            if in_trouble {
                self.session = None;
            }
            self.lost = None;
            self.renewed = false;
            self.start_over = false;
            if !std::mem::take(&mut self.own_jump) {
                self.fortune.jump();
            }
            self.need_keyframe = true;
            self.skip_rasl = false;
            Ok(())
        }

        fn restarted(&mut self) -> bool {
            self.own_jump = std::mem::take(&mut self.start_over);
            self.own_jump
        }

        /// Its pictures are shown like any other.
        fn previews_seeks(&self) -> bool {
            true
        }

        fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
            self.seek_floor = floor_secs.filter(|f| f.is_finite());
            lock(&self.port.shared).seek_floor = self.seek_floor;
            if self.skipped_decodes > 0 {
                log::debug!(
                    "{}: {} access units before the seek floor not decoded",
                    self.name,
                    self.skipped_decodes
                );
            }
            self.skipped_decodes = 0;
        }
    }

    impl Drop for VideoToolboxDecoder {
        fn drop(&mut self) {
            // Wait for, invalidate and release the session while the
            // callback's refcon (`port`) is still alive.
            self.session = None;
            lock(&self.port.shared).queue.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (portable helpers)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_roll_gate_is_primed_with_the_track_parameter_sets() {
        // HEVC SPS header with sps_max_sub_layers_minus1 = 0.
        let params = ParamSets {
            vps: Vec::new(),
            sps: vec![vec![0x42, 0x01, 0x01, 0x60]],
            pps: Vec::new(),
        };
        let gate = pre_roll_gate(NalCodec::Hevc, &params);
        let scan = |nals: &[&[u8]]| {
            let mut gate = gate.clone();
            let mut au = bitstream::AuScan::default();
            for nal in nals {
                gate.scan(&mut au, nal);
            }
            gate.disposable(&au)
        };
        // TRAIL_N, TemporalId 0: nothing refers to it.
        assert!(scan(&[&[0x00, 0x01, 0xaa]]));
        // TRAIL_R is a reference picture.
        assert!(!scan(&[&[0x02, 0x01, 0xaa]]));
        // Without an SPS the sub-layer count is unknown: keep everything.
        let unprimed = pre_roll_gate(NalCodec::Hevc, &ParamSets::default());
        let mut au = bitstream::AuScan::default();
        unprimed.clone().scan(&mut au, &[0x00, 0x01, 0xaa]);
        assert!(!unprimed.disposable(&au));
    }

    fn track(codec: crate::VideoCodec) -> VideoTrackInfo {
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
            dolby_vision_profile: None,
            dolby_vision_base: None,
        }
    }

    #[test]
    fn fourccs_are_big_endian() {
        assert_eq!(FOURCC_AVC1, 0x6176_6331);
        assert_eq!(FOURCC_HVC1, 0x6876_6331);
        assert_eq!(FOURCC_VP09, 0x7670_3039);
        assert_eq!(FOURCC_AV01, 0x6176_3031);
        assert_eq!(PIXEL_420V, 0x3432_3076);
        assert_eq!(PIXEL_420F, 0x3432_3066);
        assert_eq!(PIXEL_X420, 0x7834_3230);
        assert_eq!(PIXEL_XF20, 0x7866_3230);
        assert_eq!(fourcc_name(PIXEL_XF20), "xf20");
        assert_eq!(fourcc_name(0x0102_0304), "????");
    }

    #[test]
    fn pixel_formats_round_trip() {
        for ten in [false, true] {
            for full in [false, true] {
                let code = output_pixel_format(ten, full);
                let (format, range) = describe_pixel_format(code).unwrap();
                assert_eq!(
                    format,
                    if ten {
                        PixelFormat::P010
                    } else {
                        PixelFormat::Nv12
                    }
                );
                assert_eq!(
                    range,
                    if full {
                        ColorRange::Full
                    } else {
                        ColorRange::Limited
                    }
                );
            }
        }
        assert_eq!(describe_pixel_format(fourcc(b"BGRA")), None);
    }

    #[test]
    fn ten_bit_detection() {
        assert!(!wants_ten_bit(None, None, false));
        assert!(!wants_ten_bit(Some(8), Some(TransferFunction::Sdr), false));
        assert!(wants_ten_bit(Some(10), None, false));
        assert!(wants_ten_bit(Some(8), Some(TransferFunction::Pq), false));
        assert!(wants_ten_bit(None, Some(TransferFunction::Hlg), false));
        assert!(wants_ten_bit(Some(8), None, true));
    }

    #[test]
    fn times_and_seek_floor() {
        assert_eq!(secs_to_micros(1.5), 1_500_000);
        assert_eq!(secs_to_micros(0.0000004), 0);
        assert_eq!(secs_to_micros(f64::NAN), i64::MIN);
        let t = CMTime::from_secs(2.25);
        assert_eq!(
            (t.value, t.timescale, t.flags),
            (2_250_000, TIMESCALE, CMTIME_VALID)
        );
        assert_eq!(t.secs(), Some(2.25));
        assert_eq!(CMTime::from_secs(f64::INFINITY), CMTime::INVALID);
        assert_eq!(CMTime::INVALID.secs(), None);
        assert_eq!(std::mem::size_of::<CMTime>(), 24);
        assert!(below_seek_floor(Some(10.0), 9.99));
        assert!(!below_seek_floor(Some(10.0), 9.9995));
        assert!(!below_seek_floor(None, 0.0));
    }

    #[test]
    fn nal_types_and_dropping() {
        let h = NalCodec::H264;
        assert_eq!(h.nal_type(&[0x67]), Some(7));
        assert!(h.is_dropped(7) && h.is_dropped(8) && h.is_dropped(9) && h.is_dropped(12));
        assert!(!h.is_dropped(5) && !h.is_dropped(6) && !h.is_dropped(1));
        assert!(h.is_random_access(5) && !h.is_random_access(1));
        let v = NalCodec::Hevc;
        // VPS: type 32 -> 0x40 0x01.
        assert_eq!(v.nal_type(&[0x40, 0x01]), Some(32));
        assert_eq!(v.layer_id(&[0x40, 0x01]), 0);
        assert_eq!(v.layer_id(&[0x40, 0x09]), 1);
        for t in [32, 33, 34, 35, 38, 62, 63] {
            assert!(v.is_dropped(t), "{t}");
        }
        for t in [0, 1, 19, 21, 39, 40] {
            assert!(!v.is_dropped(t), "{t}");
        }
        assert!(v.is_random_access(19) && v.is_random_access(21) && !v.is_random_access(1));
        assert!(v.is_sei(39) && v.is_sei(40));
    }

    #[test]
    fn annexb_packets_become_length_prefixed() {
        // AUD, SPS, PPS, IDR slice, SEI.
        let data = [
            0, 0, 0, 1, 0x09, 0xf0, //
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, //
            0, 0, 1, 0x68, 0xee, 0x3c, 0x80, //
            0, 0, 1, 0x65, 0x88, 0x84, 0x00, //
            0, 0, 1, 0x06, 0x05, 0x01, 0x80,
        ];
        let nals = bitstream::packet_nals(&data, 0).unwrap();
        assert_eq!(nals.len(), 5);
        let sample = length_prefixed_sample(NalCodec::H264, &nals);
        assert!(!is_length_prefixed_sample(NalCodec::H264, &data, &nals));
        // The rebuilt sample is its own identity; dropping SPS/PPS or a
        // short length size is not.
        let again = bitstream::packet_nals(&sample, 4).unwrap();
        assert!(is_length_prefixed_sample(NalCodec::H264, &sample, &again));
        let mut with_sps = vec![0, 0, 0, 4, 0x67, 0x64, 0x00, 0x1f];
        with_sps.extend_from_slice(&sample);
        let with_sps_nals = bitstream::packet_nals(&with_sps, 4).unwrap();
        assert!(!is_length_prefixed_sample(
            NalCodec::H264,
            &with_sps,
            &with_sps_nals
        ));
        // The trailing zero of the IDR is `trailing_zero_8bits`, dropped by the splitter.
        assert_eq!(
            sample,
            [0, 0, 0, 3, 0x65, 0x88, 0x84, 0, 0, 0, 4, 0x06, 0x05, 0x01, 0x80]
        );
        let sets = ParamSets::from_nals(NalCodec::H264, &nals);
        assert_eq!(sets.sps, vec![vec![0x67, 0x64, 0x00, 0x1f]]);
        assert_eq!(sets.pps, vec![vec![0x68, 0xee, 0x3c, 0x80]]);
        assert!(sets.complete(NalCodec::H264));
        assert!(!sets.complete(NalCodec::Hevc));
    }

    #[test]
    fn short_length_prefixes_are_widened() {
        // Two NAL units with 2-byte lengths.
        let data = [0, 3, 0x65, 0xaa, 0xbb, 0, 2, 0x41, 0xcc];
        let nals = bitstream::packet_nals(&data, 2).unwrap();
        assert_eq!(nals, vec![&[0x65, 0xaa, 0xbb][..], &[0x41, 0xcc][..]]);
        assert_eq!(
            length_prefixed_sample(NalCodec::H264, &nals),
            [0, 0, 0, 3, 0x65, 0xaa, 0xbb, 0, 0, 0, 2, 0x41, 0xcc]
        );
    }

    #[test]
    fn hevc_parameter_sets_and_dolby_vision_units() {
        let vps = [0x40, 0x01, 0x0c];
        let sps = [0x42, 0x01, 0x01];
        let pps = [0x44, 0x01, 0xc1];
        let idr = [0x26, 0x01, 0xaf];
        let rpu = [0x7c, 0x01, 0x19]; // type 62
        let el = [0x7e, 0x01, 0x00]; // type 63
        let nals: Vec<&[u8]> = vec![&vps, &sps, &pps, &idr, &rpu, &el];
        let sets = ParamSets::from_nals(NalCodec::Hevc, &nals);
        assert!(sets.complete(NalCodec::Hevc));
        assert_eq!(sets.all(), vec![&vps[..], &sps[..], &pps[..]]);
        assert_eq!(
            length_prefixed_sample(NalCodec::Hevc, &nals),
            [0, 0, 0, 3, 0x26, 0x01, 0xaf]
        );
        let only_pps = ParamSets {
            pps: vec![vec![0x44, 0x01, 0xc2]],
            ..Default::default()
        };
        let merged = only_pps.merged_over(NalCodec::Hevc, &sets);
        assert_eq!(merged.vps, sets.vps);
        assert_eq!(merged.sps, sets.sps);
        assert_eq!(merged.pps, vec![vec![0x44, 0x01, 0xc2]]);
        assert!(merged.differ_in_pps_only(&sets));
    }

    /// `ue(v)` codes, one behind the other, behind `head`.
    fn unit(head: &[u8], codes: &[u32]) -> Vec<u8> {
        let mut bits = Bits::new();
        for &code in codes {
            let code = u64::from(code) + 1;
            let len = 64 - code.leading_zeros() as usize;
            bits.put(code, 2 * len - 1);
        }
        let mut out = head.to_vec();
        out.extend(bits.finish());
        out
    }

    /// Regression: a packet with one picture parameter set made the decoder
    /// forget the others, and the pictures that go by those failed.
    #[test]
    fn a_parameter_set_replaces_only_its_own_number() {
        let h = NalCodec::H264;
        let sps = |id| unit(&[0x67, 100, 0, 40], &[id]);
        let pps = |id, of, more: u32| unit(&[0x68], &[id, of, more]);
        let of = |sps: &[Vec<u8>], pps: &[Vec<u8>]| ParamSets {
            vps: Vec::new(),
            sps: sps.to_vec(),
            pps: pps.to_vec(),
        };
        let old = of(&[sps(0)], &[pps(0, 0, 1), pps(1, 0, 1)]);
        let merged = of(&[], &[pps(1, 0, 9)]).merged_over(h, &old);
        assert_eq!(merged, of(&[sps(0)], &[pps(0, 0, 1), pps(1, 0, 9)]));
        // Another stream's comes beside them, in the order of the numbers.
        let two = of(&[sps(1)], &[pps(2, 1, 1)]).merged_over(h, &merged);
        assert_eq!(two.sps, [sps(0), sps(1)]);
        assert_eq!(two.pps.len(), 3);
        // The same again changes nothing.
        assert_eq!(of(&[], &[pps(0, 0, 1)]).merged_over(h, &two), two);

        // A picture leads to its own sequence, and to all that goes with it.
        let slice = |pps| unit(&[0x65], &[0, 7, pps]);
        let sei = [0x06, 5, 1, 0];
        let first = two.of_picture(h, &[&sei, &slice(1)]).unwrap();
        assert_eq!(first, merged);
        let second = two.of_picture(h, &[&slice(2)]).unwrap();
        assert_eq!(second, of(&[sps(1)], &[pps(2, 1, 1)]));
        assert!(!second.differ_in_pps_only(&first));
        assert_eq!(two.of_picture(h, &[&slice(5)]), None);
        assert_eq!(two.of_picture(h, &[&sei]), None);

        // HEVC, whose slices begin with one flag, or two at a keyframe.
        let v = NalCodec::Hevc;
        assert_eq!(v.set_ids(&[0x40, 0x01, 0x1c]), Some((1, None)));
        assert_eq!(v.set_ids(&unit(&[0x44, 0x01], &[3, 1])), Some((3, Some(1))));
        // first_slice_segment_in_pic 1, no_output_of_prior_pics 0, ue(1).
        assert_eq!(v.pps_of_slice(&[0x26, 0x01, 0b1001_0100, 0]), Some(1));
        assert_eq!(v.pps_of_slice(&[0x02, 0x01, 0b1010_1000, 0]), Some(1));
    }

    #[test]
    fn a_new_format_takes_a_new_session_only_where_one_can_begin() {
        use NewFormat as N;
        assert_eq!(N::of(true, false, false), N::Take);
        // A picture parameter set alone never ends a session.
        assert_eq!(N::of(false, true, true), N::PassPps);
        assert_eq!(N::of(false, true, false), N::PassPps);
        assert_eq!(N::of(false, false, true), N::Replace);
        assert_eq!(N::of(false, false, false), N::Wait);
    }

    /// Regression: only two of the codes a dead session answers with were
    /// known, one restart was all there was, and a jump did not help either.
    #[test]
    fn a_lost_session_is_made_again() {
        for status in [-12903, -12911, -12913, -17690, -17691, -17695, -17696, -1] {
            assert_eq!(Answer::of(status), Answer::Lost, "{status}");
        }
        assert_eq!(Answer::of(-12909), Answer::BadPicture);
        assert_eq!(Answer::of(-17694), Answer::BadPicture);
        assert_eq!(Answer::of(0), Answer::Fine);

        let start = Instant::now();
        let at = |secs: f64| start + Duration::from_secs_f64(secs);
        let mut f = Fortune::default();
        f.picture();
        assert_eq!(f.lost(at(0.0)), Cure::Again);
        // Not one after the other without a pause.
        assert_eq!(f.lost(at(0.5)), Cure::Later);
        assert_eq!(f.lost(at(1.1)), Cure::Again);
        f.picture();
        assert_eq!(f.lost(at(1.5)), Cure::Later);
        for n in 0..Fortune::TRIES {
            assert_eq!(f.lost(at(3.0 + f64::from(n) * 2.0)), Cure::Again);
        }
        assert_eq!(f.lost(at(30.0)), Cure::GiveUp);
        // Somebody jumps: from the beginning.
        f.jump();
        assert_eq!(f.lost(at(30.1)), Cure::Again);
        // One that never showed anything has one more chance only.
        let mut f = Fortune::default();
        assert_eq!(f.lost(at(0.0)), Cure::Again);
        assert_eq!(f.lost(at(2.0)), Cure::GiveUp);
    }

    /// A damaged stretch of a film is not the session's fault; a long one,
    /// over a keyframe, may be.
    #[test]
    fn bad_pictures_in_a_row_are_counted() {
        let mut bad = BadRun::default();
        (0..30).for_each(|_| bad.add(false));
        assert!(!bad.suspicious() && !bad.too_long());
        bad.add(true);
        assert!(bad.suspicious() && !bad.too_long());
        (0..20).for_each(|_| bad.add(false));
        assert!(bad.too_long());
    }

    #[test]
    fn a_keyframe_of_another_size_needs_another_description() {
        let t = track(crate::VideoCodec::Vp9);
        let vp9 = |profile, depth, level, size| {
            FormatSpec::vp9(
                &t,
                build_vpcc(profile, level, depth, 0, false, 2, 2, 2).to_vec(),
                Some(size),
            )
        };
        let now = vp9(0, 8, 41, (1920, 1080));
        assert!(
            !now.differs_from(&vp9(0, 8, 31, (1920, 1080))),
            "only the level"
        );
        assert!(now.differs_from(&vp9(0, 8, 31, (1280, 720))));
        assert!(now.differs_from(&vp9(2, 10, 41, (1920, 1080))));

        let (av1c, header) = av1c_from_sequence_header(&av1_sequence_header()).unwrap();
        let t = track(crate::VideoCodec::Av1);
        let hd = FormatSpec::av1(&t, av1c.clone(), Some(&header));
        assert_eq!((hd.width, hd.height), (1920, 1080));
        assert!(!hd.differs_from(&hd.clone()));
        let mut small = header.clone();
        (
            small.max_frame_width_minus_1,
            small.max_frame_height_minus_1,
        ) = (1279, 719);
        assert!(hd.differs_from(&FormatSpec::av1(&t, av1c, Some(&small))));
    }

    #[test]
    fn codec_records_get_four_byte_lengths() {
        let avcc = [1, 0x64, 0, 0x1f, 0xfd, 0xe0, 0];
        assert_eq!(avcc_with_four_byte_lengths(&avcc).unwrap()[4], 0xff);
        assert_eq!(avcc_with_four_byte_lengths(&[1, 2, 3]), None);
        assert_eq!(avcc_with_four_byte_lengths(&[0, 0, 0, 0, 0, 0, 0]), None);
        let mut hvcc = vec![0u8; 23];
        hvcc[0] = 1;
        hvcc[21] = 0x0d; // temporalIdNested + lengthSizeMinusOne 1
        let out = hvcc_with_four_byte_lengths(&hvcc).unwrap();
        assert_eq!(out[21], 0x0f);
        assert_eq!(hvcc_with_four_byte_lengths(&hvcc[..10]), None);
    }

    #[test]
    fn vpcc_layout() {
        let v = build_vpcc(2, 41, 10, 0, true, 9, 16, 9);
        assert_eq!(v, [1, 0, 0, 0, 2, 41, 0xa1, 9, 16, 9, 0, 0]);
        let (depth, signal) = vpcc_info(&v);
        assert_eq!(depth, Some(10));
        assert_eq!(signal.transfer, Some(TransferFunction::Pq));
        assert_eq!(signal.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(signal.color_range, Some(ColorRange::Full));
        assert_eq!(vp9_level_for(1920, 1080), 41);
        assert_eq!(vp9_level_for(3840, 2160), 51);
        assert_eq!(vp9_level_for(640, 360), 21);
        assert_eq!(vp9_level_for(1280, 720), 31);
        assert_eq!(vp9_level_for(7680, 4320), 61);
    }

    #[test]
    fn vpcc_from_mp4_and_matroska() {
        let mut t = track(crate::VideoCodec::Vp9);
        let mp4 = build_vpcc(0, 31, 8, 1, false, 1, 1, 1).to_vec();
        t.extra_data = mp4.clone();
        assert_eq!(vpcc_from_track(&t), Some(mp4));
        // Matroska CodecPrivate: profile 2, level 51, 10-bit, 4:2:0 co-located.
        t.extra_data = vec![1, 1, 2, 2, 1, 51, 3, 1, 10, 4, 1, 1];
        t.transfer = Some(TransferFunction::Pq);
        t.color_space = Some(ColorSpace::Bt2020);
        assert_eq!(
            vpcc_from_track(&t),
            Some(build_vpcc(2, 51, 10, 1, false, 9, 16, 9).to_vec())
        );
        // Without the bit depth, wait for a keyframe.
        t.extra_data = vec![1, 1, 0];
        assert_eq!(vpcc_from_track(&t), None);
        t.extra_data = Vec::new();
        assert_eq!(vpcc_from_track(&t), None);
        assert_eq!(parse_vp9_codec_private(&[1, 2, 0, 0]), None);
    }

    #[test]
    fn iso_codes() {
        assert_eq!(iso_primaries_matrix(Some(ColorSpace::Bt709)), (1, 1));
        assert_eq!(iso_primaries_matrix(Some(ColorSpace::Bt2020)), (9, 9));
        assert_eq!(iso_primaries_matrix(None), (2, 2));
        assert_eq!(iso_transfer(Some(TransferFunction::Hlg), None), 18);
        assert_eq!(
            iso_transfer(Some(TransferFunction::Sdr), Some(ColorSpace::Bt601)),
            6
        );
        assert_eq!(iso_transfer(None, Some(ColorSpace::Bt709)), 2);
    }

    /// MSB-first bit writer for test bitstreams.
    struct Bits {
        out: Vec<u8>,
        n: usize,
    }

    impl Bits {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                n: 0,
            }
        }

        fn put(&mut self, value: u64, bits: usize) -> &mut Self {
            for i in (0..bits).rev() {
                if self.n.is_multiple_of(8) {
                    self.out.push(0);
                }
                if (value >> i) & 1 != 0 {
                    *self.out.last_mut().unwrap() |= 0x80 >> (self.n % 8);
                }
                self.n += 1;
            }
            self
        }

        fn finish(&mut self) -> Vec<u8> {
            // trailing_bits(): a one, then zeros to the byte boundary.
            self.put(1, 1);
            while !self.n.is_multiple_of(8) {
                self.put(0, 1);
            }
            self.out.clone()
        }
    }

    /// A reduced still-picture AV1 sequence header: profile 0, level 8,
    /// 1920x1080, 10-bit BT.2020 PQ.
    fn av1_sequence_header() -> Vec<u8> {
        Bits::new()
            .put(0, 3) // seq_profile
            .put(1, 1) // still_picture
            .put(1, 1) // reduced_still_picture_header
            .put(8, 5) // seq_level_idx[0]
            .put(10, 4) // frame_width_bits_minus_1
            .put(10, 4) // frame_height_bits_minus_1
            .put(1919, 11) // max_frame_width_minus_1
            .put(1079, 11) // max_frame_height_minus_1
            .put(0, 1) // use_128x128_superblock
            .put(0, 1) // enable_filter_intra
            .put(0, 1) // enable_intra_edge_filter
            .put(0, 1) // enable_superres
            .put(0, 1) // enable_cdef
            .put(0, 1) // enable_restoration
            .put(1, 1) // high_bitdepth
            .put(0, 1) // mono_chrome
            .put(1, 1) // color_description_present_flag
            .put(9, 8) // color_primaries
            .put(16, 8) // transfer_characteristics
            .put(9, 8) // matrix_coefficients
            .put(0, 1) // color_range
            .put(0, 2) // chroma_sample_position
            .put(0, 1) // separate_uv_delta_q
            .put(0, 1) // film_grain_params_present
            .finish()
    }

    #[test]
    fn av1c_from_a_sequence_header() {
        let seq = av1_sequence_header();
        let mut data = Vec::new();
        av1::write_obu(av1::OBU_TEMPORAL_DELIMITER, None, &[], &mut data);
        av1::write_obu(av1::OBU_SEQUENCE_HEADER, None, &seq, &mut data);
        av1::write_obu(av1::OBU_FRAME, None, &[1, 2, 3], &mut data);
        assert_eq!(find_av1_sequence_header(&data), Some(seq.as_slice()));

        let (av1c, header) = av1c_from_sequence_header(&seq).unwrap();
        assert_eq!(header.color.bit_depth, 10);
        let record = av1::Av1Config::parse(&av1c).unwrap();
        assert_eq!(record.seq_profile, 0);
        assert_eq!(record.seq_level_idx_0, 8);
        assert!(record.high_bitdepth && !record.twelve_bit && !record.monochrome);
        assert!(record.chroma_subsampling_x && record.chroma_subsampling_y);
        assert_eq!(
            find_av1_sequence_header(&record.config_obus),
            Some(seq.as_slice())
        );

        let t = track(crate::VideoCodec::Av1);
        let spec = FormatSpec::av1(&t, av1c, Some(&header));
        assert!(spec.ten_bit);
        assert!(!spec.full_range);
        assert_eq!(spec.reorder_depth, 0);
        assert_eq!(spec.signal.transfer, Some(TransferFunction::Pq));
        assert_eq!(spec.pixel_format(), PIXEL_X420);
    }

    #[test]
    fn av1_temporal_delimiters_are_stripped() {
        let mut frame = Vec::new();
        av1::write_obu(av1::OBU_FRAME, None, &[1, 2, 3], &mut frame);
        let mut data = Vec::new();
        av1::write_obu(av1::OBU_TEMPORAL_DELIMITER, None, &[], &mut data);
        data.extend_from_slice(&frame);
        assert_eq!(strip_av1_temporal_delimiters(&data), Some(frame.clone()));
        assert_eq!(strip_av1_temporal_delimiters(&frame), None);
        assert_eq!(strip_av1_temporal_delimiters(&[0x80]), None);
    }

    #[test]
    fn dolby_vision_profile_5_is_full_range_ten_bit_ipt() {
        let mut t = track(crate::VideoCodec::Hevc);
        t.dolby_vision_profile = Some(5);
        let source = ConfigSource::Atom {
            codec_type: FOURCC_HVC1,
            key: c"hvcC",
            atom: vec![],
        };
        let spec = FormatSpec::hevc(&t, source, &[], Some(8));
        assert!(spec.ten_bit && spec.full_range);
        assert_eq!(spec.pixel_format(), PIXEL_XF20);
        assert_eq!(spec.reorder_depth, DEFAULT_REORDER_DEPTH);
        assert_eq!((spec.width, spec.height), (1920, 1080));
        let color = PictureColor::default().dolby_vision_ipt();
        assert_eq!(color.color_space, ColorSpace::DolbyVisionIpt);
        assert_eq!(color.transfer, TransferFunction::Pq);
        assert_eq!(color.color_range, ColorRange::Full);
    }

    #[test]
    fn container_colour_picks_the_output_format() {
        let mut t = track(crate::VideoCodec::H264);
        let source = ConfigSource::H264(ParamSets::default());
        let spec = FormatSpec::h264(&t, source.clone(), &[]);
        assert_eq!(spec.pixel_format(), PIXEL_420V);
        t.color_range = Some(ColorRange::Full);
        assert_eq!(
            FormatSpec::h264(&t, source.clone(), &[]).pixel_format(),
            PIXEL_420F
        );
        t.transfer = Some(TransferFunction::Hlg);
        assert_eq!(FormatSpec::h264(&t, source, &[]).pixel_format(), PIXEL_XF20);
        assert_eq!(guess_color_space(576), ColorSpace::Bt601);
        assert_eq!(guess_color_space(720), ColorSpace::Bt709);
    }

    #[test]
    fn reorder_queue_outputs_in_presentation_order() {
        let mut q = ReorderQueue::default();
        // Decode order I0 P3 B1 B2 P6 B4 B5 with depth 2.
        let mut out = Vec::new();
        for (seq, pts) in [0i64, 3, 1, 2, 6, 4, 5].into_iter().enumerate() {
            q.push(pts, seq as u64, pts);
            out.extend(q.pop_ready(2));
        }
        assert_eq!(q.len(), 2);
        out.extend(q.drain());
        assert_eq!(out, vec![0, 1, 2, 3, 4, 5, 6]);
        assert!(q.is_empty());

        // Equal times leave in decode order; depth 0 passes straight through.
        q.push(7, 2, 70);
        q.push(7, 1, 71);
        assert_eq!(q.pop_ready(0), vec![71, 70]);
        q.push(1, 1, 1);
        q.clear();
        assert!(q.drain().is_empty());
    }

    #[test]
    fn rows_are_packed() {
        // 3 rows of 4 visible bytes in a 6-byte stride (last row short).
        let src = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0, 9, 10, 11, 12];
        assert_eq!(
            pack_rows(&src, 6, 4, 3).unwrap(),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );
        assert_eq!(pack_rows(&src, 6, 7, 3), None);
        assert_eq!(pack_rows(&src[..15], 6, 4, 3), None);
        assert_eq!(pack_rows(&src, 6, 4, 0), Some(Vec::new()));
        assert_eq!(plane_geometry(1919, 1081, 1), (1919, 1920, 541));
        assert_eq!(plane_geometry(1920, 1080, 2), (3840, 3840, 540));
    }
}
