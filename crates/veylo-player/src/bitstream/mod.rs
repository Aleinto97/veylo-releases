//! Pure-Rust bitstream helpers: an MSB-first bit reader with Exp-Golomb
//! codes, emulation-prevention removal, NAL unit splitting (AVCC length
//! prefixed and Annex B start codes), the ISO 14496-15 `avcC` record, and
//! the H.264 parameter-set / slice-header parsers plus the decoded picture
//! buffer in [`h264`] and [`h264_dpb`], and their HEVC counterparts (with
//! the `hvcC` record) in [`hevc`] and [`hevc_dpb`]. VP9 superframes, frame
//! headers and the reference slot pool live in [`vp9`]; AV1 OBUs, sequence
//! and frame headers and the reference state in [`av1`]. How the units of a
//! track and its packets are told apart is in [`units`]. Colour signalling
//! shared by the codecs (VUI tables, HDR SEI, track fallbacks) is here, and
//! what holds of it as a stream goes on in [`light`].

pub mod av1;
pub(crate) mod cabac;
pub mod dovi_rpu;
pub mod h264;
pub mod h264_dpb;
pub mod hevc;
pub mod hevc_dpb;
pub mod light;
pub mod units;
pub mod vp9;

pub use light::StreamLight;
pub use units::{packet_nals, AnnexB, TrackUnits};

use crate::{
    ChromaLocation, ColorRange, ColorSpace, HdrMetadata, PlayerError, Result, TransferFunction,
    VideoCodec, VideoTrackInfo,
};

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

/// Sample aspect ratio of `aspect_ratio_idc` (H.264 Table E-1, HEVC Table
/// E.1): 1..=16 are fixed ratios, 255 (`EXTENDED_SAR`) takes the explicit
/// `sar_width:sar_height`. 0 (unspecified), reserved values and a zero
/// explicit term give `None`.
pub fn sar_from_aspect_ratio_idc(idc: u8, sar_width: u16, sar_height: u16) -> Option<(u32, u32)> {
    const TABLE: [(u32, u32); 17] = [
        (0, 0),
        (1, 1),
        (12, 11),
        (10, 11),
        (16, 11),
        (40, 33),
        (24, 11),
        (20, 11),
        (32, 11),
        (80, 33),
        (18, 11),
        (15, 11),
        (64, 33),
        (160, 99),
        (4, 3),
        (3, 2),
        (2, 1),
    ];
    match idc {
        1..=16 => Some(TABLE[idc as usize]),
        255 if sar_width > 0 && sar_height > 0 => {
            Some((u32::from(sar_width), u32::from(sar_height)))
        }
        _ => None,
    }
}

/// Transfer function of an ITU-T H.273 `transfer_characteristics` code
/// (shared by H.264/HEVC VUI and the AV1 colour config). 2 (unspecified)
/// and reserved codes give `None`.
pub fn transfer_from_characteristics(tc: u8) -> Option<TransferFunction> {
    match tc {
        16 => Some(TransferFunction::Pq),
        18 => Some(TransferFunction::Hlg),
        1 | 4..=15 | 17 => Some(TransferFunction::Sdr),
        _ => None,
    }
}

/// YUV matrix of an ITU-T H.273 `matrix_coefficients` code. Unspecified,
/// identity (RGB) and matrices the renderer has no shader for give `None`.
pub fn color_space_from_matrix(mc: u8) -> Option<ColorSpace> {
    match mc {
        1 => Some(ColorSpace::Bt709),
        5 | 6 => Some(ColorSpace::Bt601),
        9 | 10 => Some(ColorSpace::Bt2020),
        _ => None,
    }
}

/// `video_full_range_flag` / AV1 `color_range` as a [`ColorRange`].
pub fn color_range_from_flag(full: bool) -> ColorRange {
    if full {
        ColorRange::Full
    } else {
        ColorRange::Limited
    }
}

/// Picture description as one source signals it (the bitstream or the
/// container); `None` / empty fields are not signalled there.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ColorSignal {
    pub color_space: Option<ColorSpace>,
    pub transfer: Option<TransferFunction>,
    pub color_range: Option<ColorRange>,
    pub sar: Option<(u32, u32)>,
    pub hdr_metadata: HdrMetadata,
    pub rotation_deg: Option<u16>,
    /// Where the 4:2:0 chroma samples sit.
    pub chroma_location: Option<ChromaLocation>,
    /// Its three planes are green, blue and red (H.273's matrix 0), as screens are recorded without loss.
    /// Our decoders make of them what the rest here says; no chip decodes such a stream.
    pub rgb: bool,
}

impl ColorSignal {
    /// What is known of `track`'s pictures before one is decoded: what its
    /// configuration record says of them, then what the container says. (A
    /// shape other than square pixels counts wherever it is stated.)
    pub fn of_track(track: &VideoTrackInfo) -> Self {
        let container = Self::from_track(track);
        let stated = container.sar.filter(|(n, d)| n != d);
        let said = Self::of_config(track).or(&container);
        Self {
            sar: stated.or(said.sar),
            ..said
        }
    }

    /// What the parameter sets or the sequence header in `track`'s
    /// configuration record say.
    fn of_config(track: &VideoTrackInfo) -> Self {
        let sequence = || match track.codec {
            VideoCodec::H264 => TrackUnits::of(track).ok()?.nals.iter().find_map(|nal| {
                let nal = h264::ParsedNal::new(nal).ok()?;
                let sps = (nal.header.nal_unit_type == h264::NAL_SPS).then_some(&nal.rbsp)?;
                Some(h264::Sps::parse(sps).ok()?.color_signal())
            }),
            VideoCodec::Hevc => TrackUnits::of(track).ok()?.nals.iter().find_map(|nal| {
                let nal = hevc::ParsedNal::new(nal).ok()?;
                let sps = (nal.header.nal_unit_type == hevc::NAL_SPS).then_some(&nal.rbsp)?;
                Some(hevc::Sps::parse(sps).ok()?.color_signal())
            }),
            VideoCodec::Av1 => {
                let record = av1::Av1Config::parse(&track.extra_data).ok()?;
                let units = av1::split_obus(&record.config_obus).ok()?;
                let header = units
                    .iter()
                    .find(|o| o.obu_type == av1::OBU_SEQUENCE_HEADER)?;
                Some(
                    av1::Av1SequenceHeader::parse(header.payload)
                        .ok()?
                        .color
                        .color_signal(),
                )
            }
            _ => None,
        };
        sequence().unwrap_or_default()
    }

    /// What the container signalled for `track`.
    pub fn from_track(track: &VideoTrackInfo) -> Self {
        let (n, d) = track.sar;
        Self {
            color_space: track.color_space,
            transfer: track.transfer,
            color_range: track.color_range,
            sar: (n > 0 && d > 0).then_some((n, d)),
            hdr_metadata: track.hdr_metadata,
            rotation_deg: Some(track.rotation_deg % 360),
            chroma_location: None,
            rgb: false,
        }
    }

    /// Fields of `self`, each missing one taken from `fallback` (bitstream
    /// over container).
    pub fn or(&self, fallback: &ColorSignal) -> ColorSignal {
        ColorSignal {
            color_space: self.color_space.or(fallback.color_space),
            transfer: self.transfer.or(fallback.transfer),
            color_range: self.color_range.or(fallback.color_range),
            sar: self.sar.or(fallback.sar),
            hdr_metadata: self.hdr_metadata.merge_fallback(&fallback.hdr_metadata),
            rotation_deg: self.rotation_deg.or(fallback.rotation_deg),
            chroma_location: self.chroma_location.or(fallback.chroma_location),
            rgb: self.rgb,
        }
    }

    /// The transfer meant: the stream may prefer another to the one it
    /// names for old sets ([`HdrMetadata::preferred_transfer`]).
    pub fn transfer(&self) -> Option<TransferFunction> {
        self.hdr_metadata.preferred_transfer.or(self.transfer)
    }

    /// Final values for a picture: unsignalled fields get `guess_space`
    /// (the SD/HD convention on the picture size), SDR, limited range,
    /// square pixels, no rotation and chroma beside the left luma column.
    pub fn resolve(&self, guess_space: ColorSpace) -> PictureColor {
        PictureColor {
            color_space: self.color_space.unwrap_or(guess_space),
            transfer: self.transfer().unwrap_or_default(),
            color_range: self.color_range.unwrap_or_default(),
            hdr_metadata: self.hdr_metadata,
            sar: self.sar.unwrap_or((1, 1)),
            rotation_deg: self.rotation_deg.unwrap_or(0),
            chroma_location: self.chroma_location.unwrap_or_default(),
            rgb: self.rgb,
        }
    }
}

/// Resolved colour and geometry description carried by every decoded
/// picture ([`crate::VideoFrame`] / [`crate::ZeroCopyFrame`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureColor {
    pub color_space: ColorSpace,
    pub transfer: TransferFunction,
    pub color_range: ColorRange,
    pub hdr_metadata: HdrMetadata,
    pub sar: (u32, u32),
    pub rotation_deg: u16,
    pub chroma_location: ChromaLocation,
    /// As it is made, and no more when it is shown ([`ColorSignal::rgb`]).
    pub rgb: bool,
}

impl Default for PictureColor {
    fn default() -> Self {
        ColorSignal::default().resolve(ColorSpace::Bt709)
    }
}

impl PictureColor {
    /// What `track`'s pictures will be like, before one is decoded.
    pub fn of_track(track: &VideoTrackInfo) -> Self {
        let guess = match track.height {
            0..=576 => ColorSpace::Bt601,
            _ => ColorSpace::Bt709,
        };
        let color = ColorSignal::of_track(track).resolve(guess);
        if track.dolby_vision_ipt() {
            color.dolby_vision_ipt()
        } else {
            color
        }
    }

    /// The colours of a picture in Dolby Vision's own
    /// ([`VideoTrackInfo::dolby_vision_ipt`]): full-range IPT-PQ-c2,
    /// whatever the VUI says (Profile 5 streams usually signal "unspecified"
    /// or a BT.2020 matrix that does not describe the samples).
    pub fn dolby_vision_ipt(self) -> Self {
        Self {
            color_space: ColorSpace::DolbyVisionIpt,
            transfer: TransferFunction::Pq,
            color_range: ColorRange::Full,
            ..self
        }
    }
}

/// SEI `payloadType` of `user_data_registered_itu_t_t35` (ITU-T T.35).
pub const SEI_USER_DATA_REGISTERED_ITU_T_T35: u32 = 4;
/// SEI `payloadType` of `mastering_display_colour_volume` (SMPTE ST 2086).
pub const SEI_MASTERING_DISPLAY_COLOUR_VOLUME: u32 = 137;
/// SEI `payloadType` of `content_light_level_info` (CTA-861.3).
pub const SEI_CONTENT_LIGHT_LEVEL_INFO: u32 = 144;
/// SEI `payloadType` of `alternative_transfer_characteristics`: HLG in DVB
/// broadcasts, whose parameter sets name an SDR transfer for old sets.
pub const SEI_ALTERNATIVE_TRANSFER_CHARACTERISTICS: u32 = 147;
/// SEI `payloadType` of `ambient_viewing_environment`.
pub const SEI_AMBIENT_VIEWING_ENVIRONMENT: u32 = 148;

/// ITU-T T.35 country code for the United States (used by HDR10+ and Dolby Vision).
pub const ITU_T_T35_COUNTRY_CODE_US: u8 = 0xB5;
/// ITU-T T.35 terminal provider code for Dolby Laboratories.
pub const ITU_T_T35_PROVIDER_CODE_DOLBY: u16 = 0x003B;
/// ITU-T T.35 terminal provider code for Samsung (SMPTE ST 2094-40 / HDR10+).
pub const ITU_T_T35_PROVIDER_CODE_SAMSUNG: u16 = 0x003C;
/// ITU-T T.35 provider-oriented code for SMPTE ST 2094-40 (HDR10+).
pub const HDR10_PLUS_PROVIDER_ORIENTED_CODE: u16 = 0x0001;
/// SMPTE ST 2094-40 `application_identifier` value.
pub const HDR10_PLUS_APPLICATION_IDENTIFIER: u8 = 4;

/// Dynamic HDR10+ metadata parsed from a SMPTE ST 2094-40 ITU-T T.35 payload
/// (window 0 / full-frame summary).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hdr10PlusMetadata {
    pub application_version: u8,
    /// `targeted_system_display_maximum_luminance` as coded (27-bit): of the
    /// display the scene was graded for, not of the scene.
    pub targeted_system_display_max_luminance: u32,
    /// Scene peak R/G/B (`maxscl[0..3]`) in units of 0.1 cd/m² (17-bit, nominal 0..=100000).
    pub maxscl: [u32; 3],
    /// Scene average of max(R, G, B) in units of 0.1 cd/m² (17-bit, nominal 0..=100000).
    pub average_maxrgb: u32,
    /// Optional tone-mapping Bézier knee point `(knee_point_x, knee_point_y)` (12-bit each).
    pub knee_point: Option<(u16, u16)>,
    /// Optional tone-mapping Bézier curve anchors (up to 15, 10-bit each).
    pub bezier_anchors: Vec<u16>,
}

impl Hdr10PlusMetadata {
    /// The scene's brightest point from `maxscl` in cd/m² (nits), if present and non-zero.
    /// Values are clamped to the ST 2094-40 nominal ceiling (10,000 cd/m²).
    pub fn peak_nits(&self) -> Option<f32> {
        let raw = self.maxscl.iter().copied().max()?;
        if raw == 0 {
            return None;
        }
        Some((raw.min(100_000) as f32) / 10.0)
    }
}

/// Where a Dolby Vision RPU marker was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DolbyVisionRpuSource {
    /// ITU-T T.35 registered user data (`country_code=0xB5`, `provider_code=0x003B`).
    T35,
    /// HEVC NAL unit type 62 (`UNSPEC62`).
    HevcUnspec62,
}

/// Lightweight marker for a detected Dolby Vision RPU without decoding or altering it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DolbyVisionRpuMarker {
    pub source: DolbyVisionRpuSource,
    /// Payload length in bytes (excluding codec NAL/OBU header).
    pub payload_len: usize,
}

/// Dynamic HDR metadata detected from ITU-T T.35 user data or codec-specific markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicHdrMetadata {
    Hdr10Plus(Hdr10PlusMetadata),
    DolbyVision(DolbyVisionRpuMarker),
}

/// Parse an ITU-T T.35 `user_data_registered_itu_t_t35` payload (starting at
/// `itu_t_t35_country_code`) for SMPTE ST 2094-40 (HDR10+) or Dolby Vision markers.
/// Returns `None` for unrecognized providers or truncated/malformed payloads.
pub fn parse_t35_payload(payload: &[u8]) -> Option<DynamicHdrMetadata> {
    let mut pos = 0usize;
    let country_code = *payload.get(pos)?;
    pos += 1;
    if country_code == 0xFF {
        // itu_t_t35_country_code_extension_byte
        payload.get(pos)?;
        pos += 1;
    }
    if country_code != ITU_T_T35_COUNTRY_CODE_US {
        return None;
    }
    let provider_bytes = payload.get(pos..pos + 2)?;
    let provider_code = u16::from_be_bytes([provider_bytes[0], provider_bytes[1]]);
    pos += 2;
    match provider_code {
        ITU_T_T35_PROVIDER_CODE_DOLBY => {
            Some(DynamicHdrMetadata::DolbyVision(DolbyVisionRpuMarker {
                source: DolbyVisionRpuSource::T35,
                payload_len: payload.len(),
            }))
        }
        ITU_T_T35_PROVIDER_CODE_SAMSUNG => {
            let poc_bytes = payload.get(pos..pos + 2)?;
            let provider_oriented_code = u16::from_be_bytes([poc_bytes[0], poc_bytes[1]]);
            pos += 2;
            if provider_oriented_code != HDR10_PLUS_PROVIDER_ORIENTED_CODE {
                return None;
            }
            parse_hdr10_plus_app_data(&payload[pos..]).map(DynamicHdrMetadata::Hdr10Plus)
        }
        _ => None,
    }
}

/// Parse an ITU-T T.35 payload specifically for SMPTE ST 2094-40 (HDR10+).
pub fn parse_hdr10_plus_t35(payload: &[u8]) -> Option<Hdr10PlusMetadata> {
    match parse_t35_payload(payload) {
        Some(DynamicHdrMetadata::Hdr10Plus(m)) => Some(m),
        _ => None,
    }
}

/// Parse SMPTE ST 2094-40 application data starting at `application_identifier`.
fn parse_hdr10_plus_app_data(data: &[u8]) -> Option<Hdr10PlusMetadata> {
    let mut r = BitReader::new(data);
    let application_identifier = r.read_bits(8).ok()? as u8;
    if application_identifier != HDR10_PLUS_APPLICATION_IDENTIFIER {
        return None;
    }
    let application_version = r.read_bits(8).ok()? as u8;
    let num_windows = r.read_bits(2).ok()? as usize;
    if num_windows == 0 {
        return None;
    }
    // Skip processing window definitions for windows 1..num_windows.
    for _ in 1..num_windows {
        r.skip_bits(16 * 4 + 16 * 2 + 8 + 16 * 3 + 1).ok()?;
    }
    let targeted_system_display_max_luminance = r.read_bits(27).ok()?;
    let targeted_peak_flag = r.read_flag().ok()?;
    if targeted_peak_flag {
        let rows = r.read_bits(5).ok()? as usize;
        let cols = r.read_bits(5).ok()? as usize;
        let bits = rows.checked_mul(cols)?.checked_mul(4)?;
        r.skip_bits(bits).ok()?;
    }

    let mut maxscl = [0u32; 3];
    let mut average_maxrgb = 0u32;
    for w in 0..num_windows {
        let s0 = r.read_bits(17).ok()?;
        let s1 = r.read_bits(17).ok()?;
        let s2 = r.read_bits(17).ok()?;
        let avg = r.read_bits(17).ok()?;
        if w == 0 {
            maxscl = [s0, s1, s2];
            average_maxrgb = avg;
        }
        let num_dist = r.read_bits(4).ok()? as usize;
        // Each distribution entry: 7-bit index + 17-bit percentile.
        r.skip_bits(num_dist.checked_mul(24)?).ok()?;
        // fraction_bright_pixels: 10 bits.
        r.skip_bits(10).ok()?;
    }

    // Optional Bézier tone-mapping curve (ST 2094-40 allows truncation before
    // the mastering_display_actual_peak_luminance_flag or tone-mapping block;
    // keep the scene luminance fields already parsed).
    let mut knee_point = None;
    let mut bezier_anchors = Vec::new();
    let parse_tail = |r: &mut BitReader,
                      knee_point: &mut Option<(u16, u16)>,
                      bezier_anchors: &mut Vec<u16>|
     -> Option<()> {
        let md_peak_flag = r.read_flag().ok()?;
        if md_peak_flag {
            let rows = r.read_bits(5).ok()? as usize;
            let cols = r.read_bits(5).ok()? as usize;
            let bits = rows.checked_mul(cols)?.checked_mul(4)?;
            r.skip_bits(bits).ok()?;
        }
        for w in 0..num_windows {
            let tone_mapping_flag = r.read_flag().ok()?;
            if tone_mapping_flag {
                let kx = r.read_bits(12).ok()? as u16;
                let ky = r.read_bits(12).ok()? as u16;
                let num_anchors = r.read_bits(4).ok()? as usize;
                if w == 0 {
                    let mut anchors = Vec::with_capacity(num_anchors);
                    for _ in 0..num_anchors {
                        anchors.push(r.read_bits(10).ok()? as u16);
                    }
                    *knee_point = Some((kx, ky));
                    *bezier_anchors = anchors;
                } else {
                    r.skip_bits(num_anchors.checked_mul(10)?).ok()?;
                }
            }
            let color_sat_flag = r.read_flag().ok()?;
            if color_sat_flag {
                r.skip_bits(6).ok()?;
            }
        }
        Some(())
    };
    let _ = parse_tail(&mut r, &mut knee_point, &mut bezier_anchors);

    Some(Hdr10PlusMetadata {
        application_version,
        targeted_system_display_max_luminance,
        maxscl,
        average_maxrgb,
        knee_point,
        bezier_anchors,
    })
}

/// The messages of one SEI RBSP (`sei_rbsp()`, H.264 7.3.2.3 / HEVC 7.3.5,
/// without the NAL header): the `payloadType` of each and its payload. One
/// that is cut off ends them.
pub(crate) fn sei_messages(rbsp: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut rest = rbsp;
    std::iter::from_fn(move || {
        // (A message has two bytes at least; the trailing `0x80` ends them.)
        if rest.len() < 2 || rest[0] == 0x80 && rest[1..].iter().all(|&b| b == 0) {
            return None;
        }
        let mut coded = || {
            let more = rest.iter().take_while(|&&b| b == 0xff).count();
            let last = u32::from(*rest.get(more)?);
            rest = &rest[more + 1..];
            u32::try_from(more)
                .ok()?
                .checked_mul(255)?
                .checked_add(last)
        };
        let (kind, size) = (coded()?, coded()? as usize);
        let payload = rest.get(..size)?;
        rest = &rest[size..];
        Some((kind, payload))
    })
}

/// Dynamic HDR metadata from one SEI RBSP ([`sei_messages`]): returns the
/// first recognized ITU-T T.35 (`payloadType == 4`) message carrying HDR10+
/// or a Dolby Vision marker.
pub fn parse_sei_dynamic_hdr_metadata(rbsp: &[u8]) -> Option<DynamicHdrMetadata> {
    sei_messages(rbsp)
        .filter(|(kind, _)| *kind == SEI_USER_DATA_REGISTERED_ITU_T_T35)
        .find_map(|(_, payload)| parse_t35_payload(payload))
}

/// What [`sei_without_hdr10_plus`] left of an SEI RBSP.
pub(crate) enum SeiRest {
    All,
    Some(Vec<u8>),
    Nothing,
}

/// An SEI RBSP without its HDR10+ messages. One that cannot be read to its
/// end is left whole.
pub(crate) fn sei_without_hdr10_plus(rbsp: &[u8]) -> SeiRest {
    const HDR10_PLUS: [u8; 6] = [0xb5, 0, 0x3c, 0, 1, HDR10_PLUS_APPLICATION_IDENTIFIER];
    let ff_coded = |pos: &mut usize| -> Option<u32> {
        let mut value = 0u32;
        loop {
            let b = *rbsp.get(*pos)?;
            *pos += 1;
            value = value.checked_add(u32::from(b))?;
            if b != 0xff {
                return Some(value);
            }
        }
    };
    let (mut kept, mut left_out, mut pos) = (Vec::new(), false, 0);
    while pos + 2 <= rbsp.len() && !(rbsp[pos] == 0x80 && rbsp[pos + 1..].iter().all(|&b| b == 0)) {
        let start = pos;
        let message = (|| {
            let kind = ff_coded(&mut pos)?;
            let size = ff_coded(&mut pos)? as usize;
            let payload = rbsp.get(pos..pos.checked_add(size)?)?;
            pos += size;
            Some(kind == SEI_USER_DATA_REGISTERED_ITU_T_T35 && payload.starts_with(&HDR10_PLUS))
        })();
        match message {
            Some(true) => left_out = true,
            Some(false) => kept.extend_from_slice(&rbsp[start..pos]),
            None => return SeiRest::All,
        }
    }
    match (left_out, kept.is_empty()) {
        (false, _) => SeiRest::All,
        (true, true) => SeiRest::Nothing,
        (true, false) => {
            kept.push(0x80);
            SeiRest::Some(kept)
        }
    }
}

/// Validated mastering display chromaticities: `primaries` as red, green,
/// blue CIE 1931 xy pairs and the white point. Each is `None` when it is
/// absent in practice (all zero, or outside the 0..=1 chromaticity range).
pub fn mastering_chromaticity(
    primaries: [[f32; 2]; 3],
    white_point: [f32; 2],
) -> (Option<[[f32; 2]; 3]>, Option<[f32; 2]>) {
    let ok = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
    let primaries_ok =
        primaries.iter().flatten().all(|&v| ok(v)) && primaries.iter().flatten().any(|&v| v > 0.0);
    let white_ok = white_point.iter().all(|&v| ok(v)) && white_point.iter().all(|&v| v > 0.0);
    (
        primaries_ok.then_some(primaries),
        white_ok.then_some(white_point),
    )
}

/// Mastering display chromaticities of the 16 leading bytes of a
/// `mastering_display_colour_volume` SEI or `mdcv` box: `x, y` pairs of
/// the three primaries (green, blue, red order) and the white point, in
/// units of 0.00002.
pub fn mastering_chromaticity_gbr(b: &[u8]) -> (Option<[[f32; 2]; 3]>, Option<[f32; 2]>) {
    if b.len() < 16 {
        return (None, None);
    }
    let v = |i: usize| f32::from(u16::from_be_bytes([b[2 * i], b[2 * i + 1]])) * 0.00002;
    let gbr = [[v(0), v(1)], [v(2), v(3)], [v(4), v(5)]];
    mastering_chromaticity([gbr[2], gbr[0], gbr[1]], [v(6), v(7)])
}

/// Static HDR metadata from one SEI RBSP ([`sei_messages`]): every
/// `mastering_display_colour_volume` (137), `content_light_level_info` (144),
/// `alternative_transfer_characteristics` (147) and
/// `ambient_viewing_environment` (148) message. Other payloads are skipped; a
/// truncated message ends the walk keeping what was read before it.
pub fn parse_sei_hdr_metadata(rbsp: &[u8]) -> HdrMetadata {
    let mut hdr = HdrMetadata::default();
    for (payload_type, payload) in sei_messages(rbsp) {
        let size = payload.len();
        let be16 = |o: usize| u16::from_be_bytes([payload[o], payload[o + 1]]);
        let be32 = |o: usize| {
            u32::from_be_bytes([payload[o], payload[o + 1], payload[o + 2], payload[o + 3]])
        };
        match payload_type {
            SEI_MASTERING_DISPLAY_COLOUR_VOLUME if size >= 24 => {
                // display_primaries_x/y[3] and white_point_x/y (16 bits
                // each) come first; luminances are in 0.0001 cd/m².
                let max = be32(16);
                let min = be32(20);
                (hdr.mastering_primaries, hdr.mastering_white_point) =
                    mastering_chromaticity_gbr(payload);
                if max > 0 {
                    hdr.mastering_max_luminance = Some(max as f32 / 10000.0);
                    hdr.mastering_min_luminance = Some(min as f32 / 10000.0);
                }
            }
            // (0 is "unknown" in CTA-861.3.)
            SEI_CONTENT_LIGHT_LEVEL_INFO if size >= 4 => {
                hdr.max_cll = Some(u32::from(be16(0))).filter(|&v| v > 0);
                hdr.max_fall = Some(u32::from(be16(2))).filter(|&v| v > 0);
            }
            SEI_ALTERNATIVE_TRANSFER_CHARACTERISTICS if size >= 1 => {
                hdr.preferred_transfer = transfer_from_characteristics(payload[0]);
            }
            SEI_AMBIENT_VIEWING_ENVIRONMENT => {
                hdr.ambient_viewing = payload.first_chunk().copied();
            }
            _ => {}
        }
    }
    hdr
}

/// MSB-first bit reader over an RBSP (emulation prevention already removed).
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    /// Position in bits from the start of `data`.
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Bits consumed so far.
    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn bits_left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.pos)
    }

    pub fn is_byte_aligned(&self) -> bool {
        self.pos.is_multiple_of(8)
    }

    pub fn skip_bits(&mut self, n: usize) -> Result<()> {
        if n > self.bits_left() {
            return Err(err("bit reader: skip past end of data"));
        }
        self.pos += n;
        Ok(())
    }

    /// The next 64 bits from the current position, MSB first, with zeros
    /// past the end of the data. At least `min(57, bits_left())` of them
    /// are real data (one unaligned 8-byte load away from the end).
    #[inline(always)]
    fn peek64(&self) -> u64 {
        let byte = self.pos >> 3;
        let word = match self.data.get(byte..byte + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => {
                let mut b = [0u8; 8];
                if let Some(tail) = self.data.get(byte..) {
                    b[..tail.len()].copy_from_slice(tail);
                }
                u64::from_be_bytes(b)
            }
        };
        word << (self.pos & 7)
    }

    #[inline]
    pub fn read_bit(&mut self) -> Result<bool> {
        let Some(&byte) = self.data.get(self.pos >> 3) else {
            return Err(err("bit reader: read past end of data"));
        };
        let bit = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(bit == 1)
    }

    /// Read `n` (0..=32) bits as an unsigned big-endian value.
    #[inline]
    pub fn read_bits(&mut self, n: u32) -> Result<u32> {
        if n > 32 {
            return Err(err(format!("bit reader: cannot read {n} bits at once")));
        }
        if n as usize > self.bits_left() {
            return Err(err("bit reader: read past end of data"));
        }
        if n == 0 {
            return Ok(0);
        }
        // `peek64` holds at least 57 valid bits (>= 32 = max n).
        let value = (self.peek64() >> (64 - n)) as u32;
        self.pos += n as usize;
        Ok(value)
    }

    pub fn read_flag(&mut self) -> Result<bool> {
        self.read_bit()
    }

    /// Unsigned Exp-Golomb `ue(v)`.
    ///
    /// Same results and the same position afterwards as reading the
    /// prefix bit by bit, errors included: 32 zero bits consume 32 bits,
    /// zeros up to the end of the data consume them all, and a suffix
    /// that does not fit leaves the reader just after the prefix's 1.
    #[inline]
    pub fn read_ue(&mut self) -> Result<u32> {
        let left = self.bits_left();
        if left == 0 {
            return Err(err("bit reader: read past end of data"));
        }
        let window = self.peek64();
        // Zeros before the first 1 among the real (available) bits; the
        // window holds >= min(57, left) real bits, so <= 32 is exact.
        let lz = window.leading_zeros() as usize;
        if lz >= 32 && left >= 32 {
            self.pos += 32;
            return Err(err("bit reader: Exp-Golomb code longer than 32 bits"));
        }
        if lz >= left {
            // Only zeros remain (fewer than 32 of them).
            self.pos += left;
            return Err(err("bit reader: read past end of data"));
        }
        // `lz` < 32 and a 1 follows it within the data.
        self.pos += lz + 1;
        if lz == 0 {
            return Ok(0);
        }
        let n = lz as u32;
        let suffix = if 2 * lz < 57 {
            if lz > self.bits_left() {
                return Err(err("bit reader: read past end of data"));
            }
            self.pos += lz;
            (window << (lz + 1)) >> (64 - n)
        } else {
            u64::from(self.read_bits(n)?)
        };
        let value = (1u64 << n) - 1 + suffix;
        u32::try_from(value).map_err(|_| err("bit reader: Exp-Golomb value overflows u32"))
    }

    /// Signed Exp-Golomb `se(v)`.
    pub fn read_se(&mut self) -> Result<i32> {
        let k = self.read_ue()? as i64;
        let value = if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) };
        Ok(value as i32)
    }

    /// `more_rbsp_data()`: true while unread bits remain before the
    /// `rbsp_stop_one_bit` (the last set bit of the RBSP).
    pub fn more_rbsp_data(&self) -> bool {
        let Some(last) = self.data.iter().rposition(|&b| b != 0) else {
            return false;
        };
        let trailing = self.data[last].trailing_zeros() as usize;
        let stop_bit_pos = last * 8 + (7 - trailing);
        self.pos < stop_bit_pos
    }
}

/// MSB-first bit writer for an RBSP (emulation prevention goes on after:
/// [`ebsp_from_rbsp`]).
#[derive(Debug, Clone, Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    pub fn bit(&mut self, b: bool) {
        if self.bits.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if let (true, Some(last)) = (b, self.bytes.last_mut()) {
            *last |= 0x80 >> (self.bits % 8);
        }
        self.bits += 1;
    }

    /// The low `n` (0..=64) bits of `v`.
    pub fn put(&mut self, v: u64, n: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1 == 1);
        }
    }

    /// Unsigned Exp-Golomb `ue(v)`.
    pub fn ue(&mut self, v: u32) {
        let x = u64::from(v) + 1;
        let n = 64 - x.leading_zeros();
        self.put(0, n - 1);
        self.put(x, n);
    }

    /// Signed Exp-Golomb `se(v)`.
    pub fn se(&mut self, v: i32) {
        let k = v.unsigned_abs() * 2;
        self.ue(if v > 0 { k - 1 } else { k });
    }

    /// Zero bits up to the next whole byte.
    pub fn align(&mut self) {
        self.bits = self.bytes.len() * 8;
    }

    /// The next `n` bits of `r`, as they are.
    pub fn copy(&mut self, r: &mut BitReader, mut n: usize) -> Result<()> {
        while n > 0 {
            let part = n.min(32) as u32;
            self.put(u64::from(r.read_bits(part)?), part);
            n -= part as usize;
        }
        Ok(())
    }

    /// The bytes, the last one filled up with zero bits.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Appends `rbsp` to `out` with its `emulation_prevention_three_byte`s: no
/// `00 00 00..=03` is left to be taken for a start code.
pub fn ebsp_from_rbsp(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros == 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
}

/// Remove `emulation_prevention_three_byte`s (`00 00 03` -> `00 00`),
/// turning an encapsulated byte sequence payload into an RBSP.
pub fn rbsp_from_ebsp(ebsp: &[u8]) -> Vec<u8> {
    rbsp_from_ebsp_with_positions(ebsp).0
}

/// Like [`rbsp_from_ebsp`], also returning the EBSP byte index of every
/// removed `0x03`, so RBSP offsets can be mapped back to the raw stream.
///
/// A `0x03` is removed when the two bytes before it in the EBSP are
/// zero: zeros are never removed themselves, so that is exactly "two
/// zero RBSP bytes since the last removal". The scan jumps between
/// `0x03` candidates eight bytes at a time and copies the clean spans in
/// between in bulk.
pub fn rbsp_from_ebsp_with_positions(ebsp: &[u8]) -> (Vec<u8>, Vec<usize>) {
    let mut out = Vec::with_capacity(ebsp.len());
    let mut removed = Vec::new();
    let mut copied = 0usize;
    let mut i = 2usize;
    while let Some(j) = find_byte_from(ebsp, 0x03, i) {
        if ebsp[j - 1] == 0 && ebsp[j - 2] == 0 {
            out.extend_from_slice(&ebsp[copied..j]);
            removed.push(j);
            copied = j + 1;
        }
        i = j + 1;
    }
    out.extend_from_slice(&ebsp[copied..]);
    (out, removed)
}

/// Index of the first `needle` in `data[from..]`, testing eight bytes at
/// a time (SWAR) so long runs without it cost one load per word.
#[inline]
fn find_byte_from(data: &[u8], needle: u8, from: usize) -> Option<usize> {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let pattern = LO * u64::from(needle);
    let mut i = from;
    while i + 8 <= data.len() {
        let word = u64::from_le_bytes(data[i..i + 8].try_into().unwrap()) ^ pattern;
        // Exact "has a zero byte" test: the lowest flagged byte is the
        // first match (borrows only propagate upwards).
        let found = word.wrapping_sub(LO) & !word & HI;
        if found != 0 {
            return Some(i + (found.trailing_zeros() / 8) as usize);
        }
        i += 8;
    }
    data.get(i..)?
        .iter()
        .position(|&b| b == needle)
        .map(|k| i + k)
}

/// Streaming emulation-prevention removal over an EBSP, for walking
/// structures without building the whole RBSP.
struct EbspCursor<'a> {
    data: &'a [u8],
    pos: usize,
    zeros: usize,
}

impl EbspCursor<'_> {
    fn next_byte(&mut self) -> Option<u8> {
        let mut b = *self.data.get(self.pos)?;
        if self.zeros >= 2 && b == 0x03 {
            self.pos += 1;
            self.zeros = 0;
            b = *self.data.get(self.pos)?;
        }
        self.pos += 1;
        self.zeros = if b == 0 { self.zeros + 1 } else { 0 };
        Some(b)
    }

    fn read_ff_coded(&mut self) -> Option<u32> {
        let mut value = 0u32;
        loop {
            let b = self.next_byte()?;
            value = value.checked_add(u32::from(b))?;
            if b != 0xff {
                return Some(value);
            }
        }
    }
}

/// Whether an SEI payload (EBSP, without the NAL header) may carry a
/// message [`parse_sei_hdr_metadata`] reads: walks the message headers in
/// place, without unescaping or allocating. It visits every message that
/// one would (and possibly more), so `false` is exact.
pub fn sei_may_carry_hdr(ebsp: &[u8]) -> bool {
    let mut c = EbspCursor {
        data: ebsp,
        pos: 0,
        zeros: 0,
    };
    loop {
        let Some(payload_type) = c.read_ff_coded() else {
            return false;
        };
        if matches!(
            payload_type,
            SEI_MASTERING_DISPLAY_COLOUR_VOLUME
                | SEI_CONTENT_LIGHT_LEVEL_INFO
                | SEI_ALTERNATIVE_TRANSFER_CHARACTERISTICS
                | SEI_AMBIENT_VIEWING_ENVIRONMENT
        ) {
            return true;
        }
        let Some(size) = c.read_ff_coded() else {
            return false;
        };
        for _ in 0..size {
            if c.next_byte().is_none() {
                return false;
            }
        }
    }
}

/// Static HDR metadata of an SEI payload in EBSP form (the NAL unit
/// without its header): [`parse_sei_hdr_metadata`] of its RBSP, skipping
/// the unescape entirely for SEI units without an HDR message.
pub fn sei_hdr_metadata_from_ebsp(ebsp: &[u8]) -> HdrMetadata {
    if !sei_may_carry_hdr(ebsp) {
        return HdrMetadata::default();
    }
    parse_sei_hdr_metadata(&rbsp_from_ebsp(ebsp))
}

/// Whether an SEI payload (EBSP, without the NAL header) may carry an
/// ITU-T T.35 (`payloadType == 4`) dynamic HDR message: walks the message
/// headers in place, without unescaping or allocating.
pub fn sei_may_carry_dynamic_hdr(ebsp: &[u8]) -> bool {
    let mut c = EbspCursor {
        data: ebsp,
        pos: 0,
        zeros: 0,
    };
    loop {
        let Some(payload_type) = c.read_ff_coded() else {
            return false;
        };
        if payload_type == SEI_USER_DATA_REGISTERED_ITU_T_T35 {
            return true;
        }
        let Some(size) = c.read_ff_coded() else {
            return false;
        };
        for _ in 0..size {
            if c.next_byte().is_none() {
                return false;
            }
        }
    }
}

/// Dynamic HDR metadata (HDR10+ / Dolby Vision T.35 marker) of an SEI
/// payload in EBSP form (the NAL unit without its header), skipping the
/// unescape entirely when no T.35 message is present.
pub fn sei_dynamic_hdr_metadata_from_ebsp(ebsp: &[u8]) -> Option<DynamicHdrMetadata> {
    if !sei_may_carry_dynamic_hdr(ebsp) {
        return None;
    }
    parse_sei_dynamic_hdr_metadata(&rbsp_from_ebsp(ebsp))
}

/// The payload of the last message of one kind in an SEI payload (EBSP,
/// without the NAL header), which is not unescaped if there is none.
pub(crate) fn sei_payload(ebsp: &[u8], wanted: u32) -> Option<Vec<u8>> {
    let mut there = false;
    for_each_sei_payload_type(ebsp, |kind| there |= kind == wanted);
    let rbsp = there.then(|| rbsp_from_ebsp(ebsp))?;
    let of_kind = sei_messages(&rbsp).filter(|(kind, _)| *kind == wanted);
    of_kind.last().map(|(_, payload)| payload.to_vec())
}

/// Calls `f` with the `payloadType` of every message of an SEI payload
/// (EBSP, without the NAL header), in order, walking the headers in place
/// like [`sei_may_carry_hdr`]. Returns `false` when the walk hits a
/// truncated message before the RBSP trailing bits.
fn for_each_sei_payload_type(ebsp: &[u8], mut f: impl FnMut(u32)) -> bool {
    let mut c = EbspCursor {
        data: ebsp,
        pos: 0,
        zeros: 0,
    };
    loop {
        // more_rbsp_data(): the trailing `0x80` (and any zero bytes after
        // it, as cabac_zero_words or padding) ends the messages.
        let rest = &ebsp[c.pos.min(ebsp.len())..];
        if rest.first().is_none_or(|&b| b == 0x80) && rest.iter().skip(1).all(|&b| b == 0) {
            return true;
        }
        let Some(payload_type) = c.read_ff_coded() else {
            return false;
        };
        f(payload_type);
        let Some(size) = c.read_ff_coded() else {
            return false;
        };
        for _ in 0..size {
            if c.next_byte().is_none() {
                return false;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Seek pre-roll: access units nothing later depends on
// ---------------------------------------------------------------------------

/// Pictures presented more than this (seconds) before a seek floor
/// ([`crate::VideoDecoder::set_seek_floor`]) that no later picture can
/// depend on may be left undecoded.
pub const SEEK_SKIP_MARGIN_SECS: f64 = 0.05;

/// Whether a picture presented at `pts_secs` is far enough before `floor`
/// to be left undecoded when nothing depends on it.
#[inline]
pub fn seek_skips_decode(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| f.is_finite() && pts_secs + SEEK_SKIP_MARGIN_SECS < f)
}

/// SEI messages that carry nothing a later picture's decoding (or which
/// pictures a decoder outputs) depends on: buffering period, picture
/// timing, pan-scan, filler, ITU-T T.35 and unregistered user data,
/// decoded picture hash, mastering display, content light level and
/// alternative transfer. A recovery point, film grain (persistent) or
/// anything unknown keeps its access unit.
const SEI_PAYLOADS_SAFE_TO_DROP: &[u32] = &[0, 1, 2, 3, 4, 5, 132, 137, 144, 147, 148];

fn sei_safe_to_drop(ebsp: &[u8]) -> bool {
    let mut safe = true;
    let complete =
        for_each_sei_payload_type(ebsp, |t| safe &= SEI_PAYLOADS_SAFE_TO_DROP.contains(&t));
    complete && safe
}

/// NAL unit syntax a [`PreRollGate`] classifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalCodec {
    H264,
    Hevc,
}

/// Decides which access units a seek pre-roll may drop before they reach
/// a decoder, with exactly the rules the VA-API decoders use:
///
/// * H.264: every slice has `nal_ref_idc == 0` (7.4.1: never a reference,
///   and it leaves POC / frame_num history alone).
/// * HEVC: every slice is a sub-layer non-reference picture (`TRAIL_N`,
///   `TSA_N`, `STSA_N`, `RADL_N`, `RASL_N`) in the highest sub-layer
///   (`TemporalId >= sps_max_sub_layers_minus1`), base layer only.
///
/// On top of that, for decoders whose internals are not ours, an access
/// unit is only dropped when it carries nothing else that could matter:
/// besides such slices only access unit delimiters, filler data,
/// unspecified NAL types and SEI messages from a fixed list. Parameter
/// sets, end-of-sequence units, data partitions, extensions, recovery
/// points or film grain keep it. H.264 drops only once every SPS seen
/// is progressive (`frame_mbs_only_flag`): a reference first field with
/// a non-reference second field in the next packet would otherwise be
/// left unpaired. HEVC drops only once an SPS was seen, and uses the
/// highest `sps_max_sub_layers_minus1` of all of them.
///
/// Dropped access units therefore change neither the reference pictures
/// nor any state later pictures are decoded with: every picture that is
/// decoded comes out bit-identical.
#[derive(Debug, Clone)]
pub struct PreRollGate {
    codec: NalCodec,
    /// H.264: `Some(true)` while every SPS seen is frame-only.
    h264_progressive: Option<bool>,
    /// HEVC: highest `sps_max_sub_layers_minus1` seen.
    hevc_max_sub_layers_minus1: Option<u8>,
}

/// One access unit being classified by [`PreRollGate::scan`].
#[derive(Debug, Clone, Copy, Default)]
pub struct AuScan {
    slices: u32,
    keep: bool,
}

impl AuScan {
    /// Every NAL unit was scanned and the access unit may be dropped.
    pub fn disposable(&self) -> bool {
        !self.keep && self.slices > 0
    }
}

impl PreRollGate {
    pub fn new(codec: NalCodec) -> Self {
        Self {
            codec,
            h264_progressive: None,
            hevc_max_sub_layers_minus1: None,
        }
    }

    /// Note the parameter sets among `nals` (configuration record units)
    /// without classifying them.
    pub fn observe_config<'a>(&mut self, nals: impl IntoIterator<Item = &'a [u8]>) {
        let mut scratch = AuScan::default();
        for nal in nals {
            self.scan(&mut scratch, nal);
        }
    }

    /// Classify one NAL unit (without start code or length prefix) of an
    /// access unit into `au`; parameter sets are noted on the way.
    pub fn scan(&mut self, au: &mut AuScan, nal: &[u8]) {
        let Some(&first) = nal.first() else {
            return;
        };
        match self.codec {
            NalCodec::H264 => match first & 0x1f {
                1 => {
                    if (first >> 5) & 3 == 0 {
                        au.slices += 1;
                    } else {
                        au.keep = true;
                    }
                }
                6 => au.keep |= !sei_safe_to_drop(&nal[1..]),
                9 | 12 | 24..=31 => {}
                7 => {
                    let progressive = h264::ParsedNal::new(nal)
                        .ok()
                        .and_then(|p| h264::Sps::parse(&p.rbsp).ok())
                        .is_some_and(|sps| sps.frame_mbs_only_flag);
                    self.h264_progressive =
                        Some(self.h264_progressive.unwrap_or(true) && progressive);
                    au.keep = true;
                }
                _ => au.keep = true,
            },
            NalCodec::Hevc => {
                let Some(&second) = nal.get(1) else {
                    au.keep = true;
                    return;
                };
                let nal_type = (first >> 1) & 0x3f;
                let layer_id = ((first & 1) << 5) | (second >> 3);
                let temporal_id = (second & 7).saturating_sub(1);
                if layer_id != 0 {
                    au.keep = true;
                    return;
                }
                match nal_type {
                    0 | 2 | 4 | 6 | 8 => {
                        let top = self
                            .hevc_max_sub_layers_minus1
                            .is_some_and(|m| temporal_id >= m);
                        if top {
                            au.slices += 1;
                        } else {
                            au.keep = true;
                        }
                    }
                    33 => {
                        if let Some(&b) = nal.get(2) {
                            let m = (b >> 1) & 7;
                            self.hevc_max_sub_layers_minus1 =
                                Some(self.hevc_max_sub_layers_minus1.map_or(m, |o| o.max(m)));
                        }
                        au.keep = true;
                    }
                    35 | 38 | 48..=63 => {}
                    39 | 40 => au.keep |= !sei_safe_to_drop(&nal[2..]),
                    _ => au.keep = true,
                }
            }
        }
    }

    /// A finished scan, with the stream-level conditions applied.
    pub fn disposable(&self, au: &AuScan) -> bool {
        au.disposable()
            && match self.codec {
                NalCodec::H264 => self.h264_progressive == Some(true),
                NalCodec::Hevc => self.hevc_max_sub_layers_minus1.is_some(),
            }
    }
}

/// Header fields of one NAL unit (`forbidden_zero_bit`, `nal_ref_idc`,
/// `nal_unit_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalHeader {
    pub nal_ref_idc: u8,
    pub nal_unit_type: u8,
}

impl NalHeader {
    pub fn parse(nal: &[u8]) -> Result<Self> {
        let &first = nal.first().ok_or_else(|| err("empty NAL unit"))?;
        if first & 0x80 != 0 {
            return Err(err("NAL forbidden_zero_bit is set"));
        }
        Ok(Self {
            nal_ref_idc: (first >> 5) & 3,
            nal_unit_type: first & 0x1f,
        })
    }
}

/// Split length-prefixed (AVCC / MP4 sample) data into NAL units.
pub fn split_avcc_nals(data: &[u8], nal_length_size: u8) -> Result<Vec<&[u8]>> {
    if !(1..=4).contains(&nal_length_size) {
        return Err(err(format!("invalid NAL length size {nal_length_size}")));
    }
    let n = nal_length_size as usize;
    let mut nals = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        if pos + n > data.len() {
            return Err(err("truncated NAL length prefix"));
        }
        let len = data[pos..pos + n]
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | b as usize);
        pos += n;
        if len > data.len() - pos {
            return Err(err(format!(
                "NAL length {len} exceeds remaining {} bytes",
                data.len() - pos
            )));
        }
        if len > 0 {
            nals.push(&data[pos..pos + len]);
        }
        pos += len;
    }
    Ok(nals)
}

/// Split an Annex B byte stream (`00 00 01` / `00 00 00 01` start codes)
/// into NAL units without their start codes. Trailing zero bytes of each
/// unit (`trailing_zero_8bits`) are dropped.
pub fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    for_each_annexb_nal(data, |nal| nals.push(nal));
    nals
}

/// [`split_annexb_nals`] without the `Vec`: calls `f` with each NAL unit
/// in order.
///
/// One pass: the scan jumps between `0x01` bytes eight at a time (SWAR)
/// and checks the two bytes before each for zero, so a start code is
/// found exactly where a byte-by-byte `00 00 01` scan would find it
/// (the scan resumes right after each start code, as that one does).
pub fn for_each_annexb_nal<'a>(data: &'a [u8], mut f: impl FnMut(&'a [u8])) {
    let mut emit = |start: usize, mut end: usize| {
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            f(&data[start..end]);
        }
    };
    // Start of the current NAL unit (just past its start code).
    let mut current: Option<usize> = None;
    // Index of the next possible start code's `0x01`: two bytes in, and
    // after a start code two bytes past it (start codes never overlap).
    let mut i = 2usize;
    while let Some(j) = find_byte_from(data, 0x01, i) {
        if data[j - 1] == 0 && data[j - 2] == 0 {
            if let Some(start) = current {
                emit(start, j - 2);
            }
            current = Some(j + 1);
            i = j + 3;
        } else {
            i = j + 1;
        }
    }
    if let Some(start) = current {
        emit(start, data.len());
    }
}

/// True when `data` begins with an Annex B start code.
pub fn looks_like_annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// Convert length-prefixed NAL units to an Annex B byte stream.
pub fn avcc_to_annexb(data: &[u8], nal_length_size: u8) -> Result<Vec<u8>> {
    let nals = split_avcc_nals(data, nal_length_size)?;
    let mut out = Vec::with_capacity(data.len() + nals.len());
    for nal in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    Ok(out)
}

/// Walk a packet of 4-byte length-prefixed NAL units, calling `f` with
/// each unit. Returns `false` (possibly after some calls) unless every
/// length is non-zero and the units exactly fill `data`: the packets
/// whose in-place start-code rewrite ([`avcc4_to_annexb_in_place`]) gives
/// the same bytes as [`avcc_to_annexb`].
pub fn walk_avcc4<'a>(data: &'a [u8], mut f: impl FnMut(&'a [u8])) -> bool {
    if data.is_empty() {
        return false;
    }
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(prefix) = data.get(pos..pos + 4) else {
            return false;
        };
        let len = u32::from_be_bytes(prefix.try_into().unwrap()) as usize;
        pos += 4;
        if len == 0 || len > data.len() - pos {
            return false;
        }
        f(&data[pos..pos + len]);
        pos += len;
    }
    true
}

/// Rewrite 4-byte length-prefixed NAL units as Annex B in place, each
/// length becoming a `00 00 00 01` start code: the same bytes as
/// [`avcc_to_annexb`]`(buf, 4)` without a second buffer. Returns `false`
/// and leaves `buf` untouched when [`walk_avcc4`] refuses it.
pub fn avcc4_to_annexb_in_place(buf: &mut [u8]) -> bool {
    if !walk_avcc4(buf, |_| {}) {
        return false;
    }
    let mut pos = 0usize;
    while pos < buf.len() {
        let len = u32::from_be_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
        buf[pos..pos + 4].copy_from_slice(&[0, 0, 0, 1]);
        pos += 4 + len;
    }
    true
}

/// Join NAL units (without start codes) into an Annex B byte stream.
pub fn avcc_to_annexb_from(nals: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nals.iter().map(|n| n.len() + 4).sum());
    for nal in nals {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// ISO 14496-15 `AVCDecoderConfigurationRecord` (the `avcC` box payload).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AvccConfig {
    pub configuration_version: u8,
    pub profile_indication: u8,
    pub profile_compatibility: u8,
    pub level_indication: u8,
    pub nal_length_size: u8,
    /// SPS NAL units, including their NAL header byte (EBSP form).
    pub sps: Vec<Vec<u8>>,
    /// PPS NAL units, including their NAL header byte (EBSP form).
    pub pps: Vec<Vec<u8>>,
}

impl AvccConfig {
    pub fn parse(extra_data: &[u8]) -> Result<Self> {
        let d = extra_data;
        if d.len() < 7 {
            return Err(err("avcC record too short"));
        }
        if d[0] != 1 {
            return Err(err(format!(
                "unsupported avcC configurationVersion {}",
                d[0]
            )));
        }
        let nal_length_size = (d[4] & 0x03) + 1;
        if nal_length_size == 3 {
            return Err(err("avcC lengthSizeMinusOne of 2 is not allowed"));
        }
        let mut pos = 5usize;
        let read_sets = |pos: &mut usize, count: usize| -> Result<Vec<Vec<u8>>> {
            let mut sets = Vec::with_capacity(count);
            for _ in 0..count {
                if *pos + 2 > d.len() {
                    return Err(err("avcC parameter set length truncated"));
                }
                let len = u16::from_be_bytes([d[*pos], d[*pos + 1]]) as usize;
                *pos += 2;
                if *pos + len > d.len() {
                    return Err(err("avcC parameter set truncated"));
                }
                sets.push(d[*pos..*pos + len].to_vec());
                *pos += len;
            }
            Ok(sets)
        };
        let num_sps = (d[pos] & 0x1f) as usize;
        pos += 1;
        let sps = read_sets(&mut pos, num_sps)?;
        if pos >= d.len() {
            return Err(err("avcC record missing PPS count"));
        }
        let num_pps = d[pos] as usize;
        pos += 1;
        let pps = read_sets(&mut pos, num_pps)?;
        // High-profile trailing fields (chroma_format etc.) are optional and
        // duplicated in the SPS, so they are not needed here.
        Ok(Self {
            configuration_version: d[0],
            profile_indication: d[1],
            profile_compatibility: d[2],
            level_indication: d[3],
            nal_length_size,
            sps,
            pps,
        })
    }

    /// Serialise back to an `avcC` payload (no trailing high-profile fields).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![
            1,
            self.profile_indication,
            self.profile_compatibility,
            self.level_indication,
            0xfc | (self.nal_length_size.clamp(1, 4) - 1),
            0xe0 | (self.sps.len() as u8 & 0x1f),
        ];
        for s in &self.sps {
            out.extend_from_slice(&(s.len() as u16).to_be_bytes());
            out.extend_from_slice(s);
        }
        out.push(self.pps.len() as u8);
        for p in &self.pps {
            out.extend_from_slice(&(p.len() as u16).to_be_bytes());
            out.extend_from_slice(p);
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A `sei_message()` with ff-coded type and size.
    pub(crate) fn sei_message(ty: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for mut v in [ty, payload.len() as u32] {
            while v >= 255 {
                out.push(0xff);
                v -= 255;
            }
            out.push(v as u8);
        }
        out.extend_from_slice(payload);
        out
    }

    pub(crate) fn hdr10_sei_rbsp(max_nits: u32, min_e4: u32, cll: u16, fall: u16) -> Vec<u8> {
        let mut mdcv = Vec::new();
        // BT.2020 primaries (G, B, R) and D65 in 0.00002 units.
        for v in [8500u16, 39850, 6550, 2300, 35400, 14600, 15635, 16450] {
            mdcv.extend_from_slice(&v.to_be_bytes());
        }
        mdcv.extend_from_slice(&(max_nits * 10000).to_be_bytes());
        mdcv.extend_from_slice(&min_e4.to_be_bytes());
        let mut cll_payload = cll.to_be_bytes().to_vec();
        cll_payload.extend_from_slice(&fall.to_be_bytes());
        let mut rbsp = sei_message(5, &[0xaa; 300]); // user_data_unregistered, ff-coded size
        rbsp.extend(sei_message(SEI_MASTERING_DISPLAY_COLOUR_VOLUME, &mdcv));
        rbsp.extend(sei_message(SEI_CONTENT_LIGHT_LEVEL_INFO, &cll_payload));
        rbsp.push(0x80);
        rbsp
    }

    /// The plain byte-at-a-time unescape the fast one must equal.
    fn reference_unescape(ebsp: &[u8]) -> (Vec<u8>, Vec<usize>) {
        let mut out = Vec::new();
        let mut removed = Vec::new();
        let mut zeros = 0usize;
        for (i, &b) in ebsp.iter().enumerate() {
            if zeros >= 2 && b == 0x03 {
                removed.push(i);
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            out.push(b);
        }
        (out, removed)
    }

    /// RBSP to EBSP: an `0x03` after two zeros when the next byte is
    /// 0..=3 (and at the end after two zeros).
    fn escape(rbsp: &[u8]) -> Vec<u8> {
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
    fn fast_unescape_matches_reference() {
        let mut seed = 0x9e37_79b9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        // Zero-heavy byte soup so 00 00 03, 00 00 00 03, 00 00 03 03 and
        // runs at every word offset all occur.
        for len in (0..64).chain([255, 256, 257, 1000, 4097]) {
            for _ in 0..40 {
                let data: Vec<u8> = (0..len)
                    .map(|_| match next() % 8 {
                        0..=3 => 0,
                        4 | 5 => 3,
                        _ => next() as u8,
                    })
                    .collect();
                assert_eq!(
                    rbsp_from_ebsp_with_positions(&data),
                    reference_unescape(&data),
                    "{data:02x?}"
                );
            }
        }
        for case in [
            &[][..],
            &[3],
            &[0, 0, 3],
            &[0, 0, 3, 3],
            &[0, 0, 0, 3, 0, 0, 3, 1],
            &[0, 0, 3, 0, 3],
            &[1, 0, 0, 3, 0, 0, 3, 0, 0, 3],
        ] {
            assert_eq!(
                rbsp_from_ebsp_with_positions(case),
                reference_unescape(case)
            );
        }
        assert_eq!(find_byte_from(&[0; 20], 3, 0), None);
        assert_eq!(find_byte_from(&[3; 20], 3, 19), Some(19));
        assert_eq!(find_byte_from(&[3; 4], 3, 9), None);
    }

    #[test]
    fn sei_prescan_skips_only_sei_without_hdr() {
        let hdr = hdr10_sei_rbsp(1000, 50, 1000, 400);
        let ebsp = escape(&hdr);
        assert!(sei_may_carry_hdr(&ebsp));
        assert_eq!(
            sei_hdr_metadata_from_ebsp(&ebsp),
            parse_sei_hdr_metadata(&hdr)
        );
        assert!(sei_hdr_metadata_from_ebsp(&ebsp).max_cll.is_some());
        // Picture timing + user data with escaped zero runs: no HDR.
        let mut rbsp = sei_message(1, &[0, 0, 0, 1, 0, 0, 2]);
        rbsp.extend(sei_message(5, &[0; 600]));
        rbsp.push(0x80);
        let ebsp = escape(&rbsp);
        assert!(ebsp.len() > rbsp.len());
        assert!(!sei_may_carry_hdr(&ebsp));
        assert_eq!(sei_hdr_metadata_from_ebsp(&ebsp), HdrMetadata::default());
        // An HDR message after an escaped one is still found.
        let mut rbsp = sei_message(5, &[0, 0, 1, 0, 0, 0]);
        rbsp.extend(sei_message(SEI_CONTENT_LIGHT_LEVEL_INFO, &[0, 0, 0, 0x10]));
        rbsp.push(0x80);
        let ebsp = escape(&rbsp);
        assert!(sei_may_carry_hdr(&ebsp));
        assert_eq!(
            sei_hdr_metadata_from_ebsp(&ebsp),
            parse_sei_hdr_metadata(&rbsp_from_ebsp(&ebsp))
        );
        assert_eq!(sei_hdr_metadata_from_ebsp(&ebsp).max_fall, Some(0x10));
        // Truncated and empty payloads.
        assert!(!sei_may_carry_hdr(&[]));
        assert!(!sei_may_carry_hdr(&[0xff, 0xff]));
    }

    #[test]
    fn sei_hdr10_mastering_display_and_light_level() {
        let hdr = parse_sei_hdr_metadata(&hdr10_sei_rbsp(1000, 50, 1203, 402));
        assert_eq!(hdr.max_cll, Some(1203));
        assert_eq!(hdr.max_fall, Some(402));
        assert_eq!(hdr.mastering_max_luminance, Some(1000.0));
        assert_eq!(hdr.mastering_min_luminance, Some(0.005));
        assert_eq!(hdr.peak_nits(), Some(1203.0));
        // BT.2020, reordered from the SEI's G, B, R to R, G, B.
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        let [r, g, b] = hdr.mastering_primaries.expect("primaries");
        assert!(near(r[0], 0.708) && near(r[1], 0.292));
        assert!(near(g[0], 0.170) && near(g[1], 0.797));
        assert!(near(b[0], 0.131) && near(b[1], 0.046));
        let w = hdr.mastering_white_point.expect("white point");
        assert!(near(w[0], 0.3127) && near(w[1], 0.329));
        // All-zero chromaticities mean "not signalled".
        assert_eq!(mastering_chromaticity_gbr(&[0u8; 16]), (None, None));
        assert_eq!(mastering_chromaticity_gbr(&[0u8; 8]), (None, None));

        // Truncated: the CLL message is cut, the MDCV one is kept.
        let full = hdr10_sei_rbsp(4000, 1, 0, 0);
        let hdr = parse_sei_hdr_metadata(&full[..full.len() - 4]);
        assert_eq!(hdr.mastering_max_luminance, Some(4000.0));
        assert_eq!(hdr.max_cll, None);
        assert_eq!(parse_sei_hdr_metadata(&[]), HdrMetadata::default());
        assert_eq!(parse_sei_hdr_metadata(&[0x80]), HdrMetadata::default());
        // Short payloads are ignored, not misread.
        let mut short = sei_message(SEI_CONTENT_LIGHT_LEVEL_INFO, &[1, 2]);
        short.push(0x80);
        assert_eq!(parse_sei_hdr_metadata(&short), HdrMetadata::default());
    }

    pub(crate) fn hdr10_plus_t35_payload(
        app_version: u8,
        target_max_lum_e4: u32,
        maxscl: [u32; 3],
        avg_maxrgb: u32,
        percentiles: &[(u8, u32)],
        bezier: Option<(u16, u16, &[u16])>,
    ) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let push = |bits: &mut Vec<bool>, val: u32, count: u32| {
            for i in (0..count).rev() {
                bits.push((val >> i) & 1 == 1);
            }
        };
        push(&mut bits, u32::from(HDR10_PLUS_APPLICATION_IDENTIFIER), 8);
        push(&mut bits, u32::from(app_version), 8);
        push(&mut bits, 1, 2); // num_windows = 1
        push(&mut bits, target_max_lum_e4, 27);
        push(&mut bits, 0, 1); // targeted_system_display_actual_peak_luminance_flag
        for v in maxscl {
            push(&mut bits, v, 17);
        }
        push(&mut bits, avg_maxrgb, 17);
        push(&mut bits, percentiles.len() as u32, 4);
        for &(idx, val) in percentiles {
            push(&mut bits, u32::from(idx), 7);
            push(&mut bits, val, 17);
        }
        push(&mut bits, 0, 10); // fraction_bright_pixels
        push(&mut bits, 0, 1); // mastering_display_actual_peak_luminance_flag
        if let Some((kx, ky, anchors)) = bezier {
            push(&mut bits, 1, 1); // tone_mapping_flag
            push(&mut bits, u32::from(kx), 12);
            push(&mut bits, u32::from(ky), 12);
            push(&mut bits, anchors.len() as u32, 4);
            for &a in anchors {
                push(&mut bits, u32::from(a), 10);
            }
        } else {
            push(&mut bits, 0, 1);
        }
        push(&mut bits, 0, 1); // color_saturation_mapping_flag

        let mut out = vec![ITU_T_T35_COUNTRY_CODE_US];
        out.extend_from_slice(&ITU_T_T35_PROVIDER_CODE_SAMSUNG.to_be_bytes());
        out.extend_from_slice(&HDR10_PLUS_PROVIDER_ORIENTED_CODE.to_be_bytes());
        let mut byte = 0u8;
        for (i, &bit) in bits.iter().enumerate() {
            byte = (byte << 1) | u8::from(bit);
            if i % 8 == 7 {
                out.push(byte);
                byte = 0;
            }
        }
        let rem = bits.len() % 8;
        if rem != 0 {
            out.push(byte << (8 - rem));
        }
        out
    }

    #[test]
    fn hdr10_plus_t35_and_sei_parsing() {
        let anchors = [100u16, 250, 500, 750];
        let payload = hdr10_plus_t35_payload(
            1,
            4_000_000, // 400 nits
            [12_000, 10_500, 8_000],
            3_200,
            &[(1, 500), (50, 3_000), (99, 11_500)],
            Some((120, 240, &anchors)),
        );
        let parsed = parse_hdr10_plus_t35(&payload).expect("valid HDR10+ T.35");
        assert_eq!(parsed.application_version, 1);
        assert_eq!(parsed.targeted_system_display_max_luminance, 4_000_000);
        assert_eq!(parsed.maxscl, [12_000, 10_500, 8_000]);
        assert_eq!(parsed.average_maxrgb, 3_200);
        assert_eq!(parsed.knee_point, Some((120, 240)));
        assert_eq!(parsed.bezier_anchors, anchors);
        assert_eq!(parsed.peak_nits(), Some(1200.0));

        // No maxscl: the display the scene was graded for is not its peak.
        let zero_scl = hdr10_plus_t35_payload(0, 10_000_000, [0, 0, 0], 0, &[], None);
        let parsed_zero = parse_hdr10_plus_t35(&zero_scl).expect("valid HDR10+ no bezier");
        assert_eq!(parsed_zero.knee_point, None);
        assert!(parsed_zero.bezier_anchors.is_empty());
        assert_eq!(parsed_zero.peak_nits(), None);

        // Clamping oversized maxscl (> 100_000).
        let clamped = Hdr10PlusMetadata {
            maxscl: [131_071, 0, 0],
            ..Default::default()
        };
        assert_eq!(clamped.peak_nits(), Some(10_000.0));

        // SEI RBSP & EBSP roundtrip (with emulation prevention bytes).
        let mut rbsp = sei_message(SEI_USER_DATA_REGISTERED_ITU_T_T35, &payload);
        rbsp.push(0x80);
        let ebsp = escape(&rbsp);
        assert!(sei_may_carry_dynamic_hdr(&ebsp));
        assert_eq!(
            sei_dynamic_hdr_metadata_from_ebsp(&ebsp),
            Some(DynamicHdrMetadata::Hdr10Plus(parsed.clone()))
        );
        assert_eq!(
            parse_sei_dynamic_hdr_metadata(&rbsp),
            Some(DynamicHdrMetadata::Hdr10Plus(parsed))
        );

        // No T.35 message skips dynamic HDR parsing.
        let mut no_t35 = sei_message(SEI_CONTENT_LIGHT_LEVEL_INFO, &[0, 100, 0, 50]);
        no_t35.push(0x80);
        let no_t35_ebsp = escape(&no_t35);
        assert!(!sei_may_carry_dynamic_hdr(&no_t35_ebsp));
        assert_eq!(sei_dynamic_hdr_metadata_from_ebsp(&no_t35_ebsp), None);
    }

    #[test]
    fn t35_edge_cases_and_dolby_vision_marker() {
        // Empty and truncated headers.
        assert_eq!(parse_t35_payload(&[]), None);
        assert_eq!(parse_t35_payload(&[ITU_T_T35_COUNTRY_CODE_US]), None);
        assert_eq!(parse_t35_payload(&[ITU_T_T35_COUNTRY_CODE_US, 0x00]), None);
        assert_eq!(
            parse_t35_payload(&[ITU_T_T35_COUNTRY_CODE_US, 0x00, 0x3C, 0x00]),
            None
        );

        // Wrong country code, provider code, provider-oriented code, app_id.
        let valid = hdr10_plus_t35_payload(1, 4_000_000, [5000, 4000, 3000], 1000, &[], None);
        let mut bad = valid.clone();
        bad[0] = 0xB4;
        assert_eq!(parse_t35_payload(&bad), None);

        let mut bad = valid.clone();
        bad[2] = 0x3D;
        assert_eq!(parse_t35_payload(&bad), None);

        let mut bad = valid.clone();
        bad[4] = 0x02;
        assert_eq!(parse_t35_payload(&bad), None);

        let mut bad = valid.clone();
        bad[5] = 0x05; // application_identifier != 4
        assert_eq!(parse_t35_payload(&bad), None);

        // num_windows == 0.
        let mut bad = valid.clone();
        bad[7] &= 0x3F;
        assert_eq!(parse_t35_payload(&bad), None);

        // Truncated inside required scene luminance bytes returns None without panicking.
        for len in 0..14 {
            let _ = parse_t35_payload(&valid[..len.min(valid.len())]);
        }
        assert_eq!(parse_t35_payload(&valid[..10]), None);

        // Truncated after scene luminance (before tone-mapping tail) keeps maxscl.
        let with_bezier = hdr10_plus_t35_payload(
            1,
            4_000_000,
            [9_000, 8_000, 7_000],
            2_500,
            &[],
            Some((100, 200, &[300, 400])),
        );
        let partial = parse_hdr10_plus_t35(&with_bezier[..with_bezier.len() - 2])
            .expect("partial HDR10+ keeps luminance");
        assert_eq!(partial.maxscl, [9_000, 8_000, 7_000]);
        assert_eq!(partial.average_maxrgb, 2_500);
        assert_eq!(partial.knee_point, None);

        // Dolby Vision T.35 marker.
        let dv_t35 = [
            ITU_T_T35_COUNTRY_CODE_US,
            0x00,
            0x3B,
            0x00,
            0x00,
            0x11,
            0x22,
        ];
        assert_eq!(
            parse_t35_payload(&dv_t35),
            Some(DynamicHdrMetadata::DolbyVision(DolbyVisionRpuMarker {
                source: DolbyVisionRpuSource::T35,
                payload_len: dv_t35.len(),
            }))
        );
        assert_eq!(parse_hdr10_plus_t35(&dv_t35), None);
    }

    #[test]
    fn aspect_ratio_table_and_colour_codes() {
        assert_eq!(sar_from_aspect_ratio_idc(0, 0, 0), None);
        assert_eq!(sar_from_aspect_ratio_idc(1, 0, 0), Some((1, 1)));
        assert_eq!(sar_from_aspect_ratio_idc(2, 0, 0), Some((12, 11)));
        assert_eq!(sar_from_aspect_ratio_idc(5, 0, 0), Some((40, 33)));
        assert_eq!(sar_from_aspect_ratio_idc(13, 0, 0), Some((160, 99)));
        assert_eq!(sar_from_aspect_ratio_idc(16, 0, 0), Some((2, 1)));
        assert_eq!(sar_from_aspect_ratio_idc(17, 0, 0), None);
        assert_eq!(sar_from_aspect_ratio_idc(255, 64, 45), Some((64, 45)));
        assert_eq!(sar_from_aspect_ratio_idc(255, 0, 45), None);
        assert_eq!(
            transfer_from_characteristics(16),
            Some(TransferFunction::Pq)
        );
        assert_eq!(
            transfer_from_characteristics(18),
            Some(TransferFunction::Hlg)
        );
        assert_eq!(
            transfer_from_characteristics(1),
            Some(TransferFunction::Sdr)
        );
        assert_eq!(transfer_from_characteristics(2), None);
        assert_eq!(color_space_from_matrix(9), Some(ColorSpace::Bt2020));
        assert_eq!(color_space_from_matrix(2), None);
    }

    #[test]
    fn the_light_of_the_room_is_read_from_the_stream() {
        // 314 lux of D65, as an iPhone writes it.
        let room = [0, 0x2f, 0xe9, 0xa0, 0x3d, 0x13, 0x40, 0x42];
        let mut rbsp = sei_message(SEI_AMBIENT_VIEWING_ENVIRONMENT, &room);
        rbsp.push(0x80);
        let mut ebsp = Vec::new();
        ebsp_from_rbsp(&rbsp, &mut ebsp);
        assert_eq!(
            sei_hdr_metadata_from_ebsp(&ebsp).ambient_viewing,
            Some(room)
        );
        // Cut short, it says nothing.
        let mut short = sei_message(SEI_AMBIENT_VIEWING_ENVIRONMENT, &room[..6]);
        short.push(0x80);
        assert_eq!(parse_sei_hdr_metadata(&short).ambient_viewing, None);
    }

    #[test]
    fn color_signal_prefers_bitstream_over_track() {
        let track = ColorSignal {
            rgb: false,
            color_space: Some(ColorSpace::Bt2020),
            transfer: Some(TransferFunction::Pq),
            color_range: Some(ColorRange::Full),
            sar: Some((4, 3)),
            hdr_metadata: HdrMetadata {
                max_cll: Some(1000),
                max_fall: Some(400),
                ..Default::default()
            },
            rotation_deg: Some(90),
            chroma_location: Some(ChromaLocation::TopLeft),
        };
        let bitstream = ColorSignal {
            color_range: Some(ColorRange::Limited),
            sar: Some((1, 1)),
            hdr_metadata: HdrMetadata {
                max_cll: Some(600),
                mastering_max_luminance: Some(1000.0),
                ..Default::default()
            },
            ..Default::default()
        };
        let c = bitstream.or(&track).resolve(ColorSpace::Bt709);
        assert_eq!(c.color_space, ColorSpace::Bt2020);
        assert_eq!(c.transfer, TransferFunction::Pq);
        assert_eq!(c.color_range, ColorRange::Limited);
        assert_eq!(c.sar, (1, 1));
        assert_eq!(c.rotation_deg, 90);
        assert_eq!(c.chroma_location, ChromaLocation::TopLeft);
        assert_eq!(c.hdr_metadata.max_cll, Some(600));
        assert_eq!(c.hdr_metadata.max_fall, Some(400));
        assert_eq!(c.hdr_metadata.mastering_max_luminance, Some(1000.0));
        let d = ColorSignal::default().resolve(ColorSpace::Bt601);
        assert_eq!(
            (
                d.color_space,
                d.transfer,
                d.color_range,
                d.sar,
                d.rotation_deg
            ),
            (
                ColorSpace::Bt601,
                TransferFunction::Sdr,
                ColorRange::Limited,
                (1, 1),
                0
            )
        );
    }

    #[test]
    fn bit_reader_reads_fields() {
        let data = [0b1011_0011, 0b0101_1111, 0xff, 0x00];
        let mut r = BitReader::new(&data);
        assert!(r.read_bit().unwrap());
        assert_eq!(r.read_bits(3).unwrap(), 0b011);
        assert_eq!(r.read_bits(8).unwrap(), 0b0011_0101);
        assert_eq!(r.read_bits(20).unwrap(), 0b1111_1111_1111_0000_0000);
        assert_eq!(r.bits_left(), 0);
        assert!(r.read_bit().is_err());
        assert_eq!(
            BitReader::new(&[1, 2, 3, 4]).read_bits(32).unwrap(),
            0x0102_0304
        );
    }

    #[test]
    fn exp_golomb_codes() {
        // ue: 1 -> 0, 010 -> 1, 011 -> 2, 00100 -> 3, 00111 -> 6, 0001000 -> 7
        // bits: 1 010 011 00100 00111 0001000 (+ padding)
        let bits = "1010011001000011100010000";
        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, c) in bits.chars().enumerate() {
            if c == '1' {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }
        let mut r = BitReader::new(&bytes);
        let got: Vec<u32> = (0..6).map(|_| r.read_ue().unwrap()).collect();
        assert_eq!(got, [0, 1, 2, 3, 6, 7]);
        let mut r = BitReader::new(&bytes);
        let got: Vec<i32> = (0..6).map(|_| r.read_se().unwrap()).collect();
        assert_eq!(got, [0, 1, -1, 2, -3, 4]);
    }

    #[test]
    fn large_exp_golomb() {
        // 31 leading zeros, then 1, then 31 bits of ones -> 2^32 - 2.
        let mut bytes = vec![0u8; 8];
        let mut pos = 31;
        bytes[pos / 8] |= 0x80 >> (pos % 8);
        pos += 1;
        for _ in 0..31 {
            bytes[pos / 8] |= 0x80 >> (pos % 8);
            pos += 1;
        }
        assert_eq!(BitReader::new(&bytes).read_ue().unwrap(), u32::MAX - 1);
        assert!(BitReader::new(&[0, 0, 0, 0, 0, 0]).read_ue().is_err());
    }

    #[test]
    fn more_rbsp_data_honours_stop_bit() {
        let data = [0b1100_0000];
        let mut r = BitReader::new(&data);
        assert!(r.more_rbsp_data());
        r.read_bit().unwrap();
        assert!(!r.more_rbsp_data());
        let data = [0b1010_0000, 0x00];
        let mut r = BitReader::new(&data);
        r.read_bits(2).unwrap();
        assert!(!r.more_rbsp_data());
    }

    #[test]
    fn emulation_prevention_removed() {
        let ebsp = [0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03];
        let (rbsp, removed) = rbsp_from_ebsp_with_positions(&ebsp);
        assert_eq!(rbsp, [0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(removed, [2, 6, 9]);
        // A 0x03 not preceded by two zeros stays.
        assert_eq!(
            rbsp_from_ebsp(&[0x00, 0x03, 0x00, 0x00, 0x03, 0x03]),
            [0x00, 0x03, 0x00, 0x00, 0x03]
        );
    }

    #[test]
    fn splits_avcc_and_annexb() {
        let avcc = [
            0, 0, 0, 2, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0, 0, 0, 3, 0x65, 1, 2,
        ];
        let nals = split_avcc_nals(&avcc, 4).unwrap();
        assert_eq!(
            nals,
            vec![&[0x67, 0xaa][..], &[0x68][..], &[0x65, 1, 2][..]]
        );
        assert!(split_avcc_nals(&avcc[..avcc.len() - 1], 4).is_err());
        let two = [0, 2, 0x09, 0xf0, 0, 1, 0x41];
        assert_eq!(
            split_avcc_nals(&two, 2).unwrap(),
            vec![&[0x09, 0xf0][..], &[0x41][..]]
        );

        let annexb = avcc_to_annexb(&avcc, 4).unwrap();
        assert!(looks_like_annexb(&annexb));
        assert_eq!(split_annexb_nals(&annexb), nals);
        let mixed = [
            0, 0, 1, 0x09, 0x10, 0, 0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0x00,
        ];
        assert_eq!(
            split_annexb_nals(&mixed),
            vec![&[0x09, 0x10][..], &[0x67, 0x42][..], &[0x68, 0xce][..]]
        );
    }

    /// The byte-at-a-time Annex B splitter the single-pass one replaced.
    fn reference_split_annexb(data: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0usize;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        let mut nals = Vec::new();
        for (k, &start) in starts.iter().enumerate() {
            let mut end = starts.get(k + 1).map_or(data.len(), |&s| s - 3);
            while end > start && data[end - 1] == 0 {
                end -= 1;
            }
            if end > start {
                nals.push(&data[start..end]);
            }
        }
        nals
    }

    #[test]
    fn single_pass_annexb_split_matches_reference() {
        let mut seed = 0x1234_5678u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        // Zero / one heavy soup: 00 00 01, 00 00 00 01, 00 00 01 01,
        // 00 00 00 00 01, start codes at every word offset, trailing
        // zeros, empty NALs and truncated start codes at the end.
        for len in (0..80).chain([255, 256, 257, 1000, 4099]) {
            for _ in 0..60 {
                let data: Vec<u8> = (0..len)
                    .map(|_| match next() % 8 {
                        0..=3 => 0,
                        4 | 5 => 1,
                        _ => next() as u8,
                    })
                    .collect();
                assert_eq!(
                    split_annexb_nals(&data),
                    reference_split_annexb(&data),
                    "{data:02x?}"
                );
            }
        }
        for case in [
            &[][..],
            &[0, 0, 1],
            &[0, 0, 0, 1],
            &[0, 0, 1, 0, 0, 1],
            &[0, 0, 1, 1, 0, 0, 1, 0x65, 0, 0],
            &[0, 0, 0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68, 0, 0, 0],
            &[0, 0, 1, 0x41, 0, 0],
            &[0, 1, 0x41, 0, 0, 1],
            &[0x41, 0, 0, 1, 0x42],
            &[0, 0, 1, 0, 0, 1, 1],
        ] {
            assert_eq!(
                split_annexb_nals(case),
                reference_split_annexb(case),
                "{case:02x?}"
            );
        }
        let mut count = 0;
        for_each_annexb_nal(&[0, 0, 1, 0x09, 0, 0, 0, 1, 0x41, 0x80], |n| {
            count += 1;
            assert!(n == [0x09] || n == [0x41, 0x80]);
        });
        assert_eq!(count, 2);
    }

    /// The bit-at-a-time reader the 64-bit peek one replaced: same
    /// values, same errors, same position after every call.
    struct RefReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl RefReader<'_> {
        fn bits_left(&self) -> usize {
            (self.data.len() * 8).saturating_sub(self.pos)
        }
        fn read_bit(&mut self) -> Option<bool> {
            if self.pos >= self.data.len() * 8 {
                return None;
            }
            let bit = (self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1;
            self.pos += 1;
            Some(bit == 1)
        }
        fn read_bits(&mut self, n: u32) -> Option<u32> {
            if n > 32 || n as usize > self.bits_left() {
                return None;
            }
            let mut v = 0u64;
            for _ in 0..n {
                v = (v << 1) | u64::from(self.read_bit()?);
            }
            Some(v as u32)
        }
        fn read_ue(&mut self) -> Option<u32> {
            let mut lz = 0u32;
            while !self.read_bit()? {
                lz += 1;
                if lz > 31 {
                    return None;
                }
            }
            if lz == 0 {
                return Some(0);
            }
            let suffix = u64::from(self.read_bits(lz)?);
            u32::try_from((1u64 << lz) - 1 + suffix).ok()
        }
        fn read_se(&mut self) -> Option<i32> {
            let k = i64::from(self.read_ue()?);
            Some((if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) }) as i32)
        }
        fn skip_bits(&mut self, n: usize) -> Option<()> {
            (n <= self.bits_left()).then(|| self.pos += n)
        }
    }

    #[test]
    fn peek_bit_reader_matches_bitwise_reference() {
        let mut seed = 0xdead_beefu32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for len in (0..24).chain([31, 32, 33, 64, 100]) {
            for round in 0..300 {
                // Mostly-zero data gives long Exp-Golomb prefixes, 32+
                // zero runs and suffixes running off the end.
                let data: Vec<u8> = (0..len)
                    .map(|_| match (next() % 16, round % 3) {
                        (0..=11, 0) => 0,
                        (0..=3, 1) => 0,
                        (_, 1) => 0xff,
                        _ => next() as u8,
                    })
                    .collect();
                let mut fast = BitReader::new(&data);
                let mut slow = RefReader {
                    data: &data,
                    pos: 0,
                };
                for _ in 0..200 {
                    match next() % 5 {
                        0 => assert_eq!(fast.read_ue().ok(), slow.read_ue(), "{data:02x?}"),
                        1 => assert_eq!(fast.read_se().ok(), slow.read_se(), "{data:02x?}"),
                        2 => {
                            let n = next() % 34;
                            assert_eq!(fast.read_bits(n).ok(), slow.read_bits(n), "{data:02x?}");
                        }
                        3 => assert_eq!(fast.read_bit().ok(), slow.read_bit()),
                        _ => {
                            let n = (next() % 12) as usize;
                            assert_eq!(fast.skip_bits(n).ok(), slow.skip_bits(n));
                        }
                    }
                    assert_eq!(fast.position(), slow.pos, "{data:02x?}");
                    assert_eq!(fast.bits_left(), slow.bits_left());
                }
            }
        }
        // Exact error positions of the edge cases.
        let mut r = BitReader::new(&[0, 0, 0, 0, 0xff]);
        assert!(r.read_ue().is_err());
        assert_eq!(r.position(), 32, "32 zero bits are consumed");
        let mut r = BitReader::new(&[0, 0]);
        assert!(r.read_ue().is_err());
        assert_eq!(r.position(), 16, "zeros to the end are consumed");
        let mut r = BitReader::new(&[0b0000_0010]);
        assert!(r.read_ue().is_err());
        assert_eq!(
            r.position(),
            7,
            "a cut suffix leaves the reader after the 1"
        );
        let mut r = BitReader::new(&[]);
        assert!(r.read_ue().is_err() && r.position() == 0);
        assert!(BitReader::new(&[0xff; 8]).read_bits(33).is_err());
        assert_eq!(BitReader::new(&[0xab]).read_bits(0).unwrap(), 0);
    }

    #[test]
    fn in_place_len4_rewrite_matches_copying_conversion() {
        let avcc = [
            0, 0, 0, 2, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0, 0, 0, 3, 0x65, 1, 2,
        ];
        let mut buf = avcc.to_vec();
        assert!(avcc4_to_annexb_in_place(&mut buf));
        assert_eq!(buf, avcc_to_annexb(&avcc, 4).unwrap());
        // Zero-length units (dropped by the copying path), bad lengths and
        // truncated prefixes are refused and leave the buffer untouched.
        for bad in [
            &[0, 0, 0, 0, 0, 0, 0, 1, 0x41][..],
            &[0, 0, 0, 5, 0x41],
            &[0, 0, 0, 1, 0x41, 0, 0],
            &[],
        ] {
            let mut b = bad.to_vec();
            assert!(!avcc4_to_annexb_in_place(&mut b), "{bad:02x?}");
            assert_eq!(b, bad);
        }
        let mut walked = Vec::new();
        assert!(walk_avcc4(&avcc, |n| walked.push(n.to_vec())));
        assert_eq!(walked, vec![vec![0x67, 0xaa], vec![0x68], vec![0x65, 1, 2]]);
    }

    #[test]
    fn pre_roll_gate_follows_the_vaapi_rules() {
        use crate::bitstream::hevc::tests::BitWriter;
        let h264_sps = |frame_only: bool| {
            let mut w = BitWriter::new();
            w.u(8, 66).u(8, 0b1100_0000).u(8, 30).ue(0);
            w.ue(0).ue(0).ue(2); // frame_num bits, poc type 0, poc lsb bits
            w.ue(2).f(false).ue(19).ue(14);
            w.f(frame_only);
            if !frame_only {
                w.f(false); // mb_adaptive_frame_field_flag
            }
            w.f(true).f(false).f(false);
            let mut nal = vec![0x67];
            nal.extend(escape(&w.trailing()));
            nal
        };
        let sei = |ty: u32| {
            let mut n = vec![0x06];
            n.extend(sei_message(ty, &[0x11, 0x22]));
            n.push(0x80);
            n
        };
        let au = |g: &mut PreRollGate, nals: &[&[u8]]| {
            let mut scan = AuScan::default();
            for n in nals {
                g.scan(&mut scan, n);
            }
            g.disposable(&scan)
        };
        let b_slice: &[u8] = &[0x01, 0x9e, 0x12];
        let mut g = PreRollGate::new(NalCodec::H264);
        assert!(!au(&mut g, &[b_slice]), "no SPS seen yet");
        g.observe_config([h264_sps(true).as_slice(), &[0x68, 0xce, 0x38, 0x80]]);
        assert!(au(&mut g, &[b_slice]));
        assert!(au(
            &mut g,
            &[&[0x09, 0xf0], b_slice, b_slice, &sei(5), &sei(1)]
        ));
        assert!(!au(&mut g, &[&[0x21, 0x9a]]), "nal_ref_idc 1");
        assert!(
            !au(&mut g, &[b_slice, &[0x41, 0x9a]]),
            "one reference slice"
        );
        assert!(!au(&mut g, &[&[0x65, 0x88]]), "IDR");
        assert!(!au(&mut g, &[b_slice, &sei(6)]), "recovery point SEI");
        assert!(!au(&mut g, &[b_slice, &sei(19)]), "film grain SEI");
        assert!(!au(&mut g, &[b_slice, &[0x68, 0xce, 0x38, 0x80]]), "PPS");
        assert!(!au(&mut g, &[b_slice, &[0x0a]]), "end of sequence");
        assert!(!au(&mut g, &[b_slice, &[0x02, 0x80]]), "data partition");
        assert!(!au(&mut g, &[&[0x09, 0xf0]]), "no slice");
        assert!(!au(&mut g, &[]));
        // Once a field-capable SPS shows up, nothing is dropped any more.
        g.observe_config([h264_sps(false).as_slice()]);
        assert!(!au(&mut g, &[b_slice]));
        g.observe_config([h264_sps(true).as_slice()]);
        assert!(!au(&mut g, &[b_slice]));

        // HEVC: sps_max_sub_layers_minus1 = 2.
        let hevc_sps: &[u8] = &[0x42, 0x01, (2 << 1) | 1, 0x01, 0x60];
        let trail_n = |tid: u8| vec![0x00, tid + 1, 0xaf];
        let mut g = PreRollGate::new(NalCodec::Hevc);
        assert!(!au(&mut g, &[&trail_n(2)]), "no SPS seen yet");
        g.observe_config([&[0x40, 0x01, 0x0c][..], hevc_sps, &[0x44, 0x01, 0xc1]]);
        assert!(au(&mut g, &[&trail_n(2)]));
        assert!(au(
            &mut g,
            &[
                &[0x46, 0x01, 0x50],
                &trail_n(2),
                &[0x50, 0x01, 132, 2, 1, 2, 0x80]
            ]
        ));
        assert!(!au(&mut g, &[&trail_n(1)]), "lower sub-layer");
        for t in [1u8, 3, 5, 7, 9, 10, 19, 21] {
            assert!(!au(&mut g, &[&[t << 1, 0x03, 0xaf]]), "type {t}");
        }
        for t in [2u8, 4, 6, 8] {
            assert!(au(&mut g, &[&[t << 1, 0x03, 0xaf]]), "type {t}");
        }
        assert!(
            au(&mut g, &[&trail_n(2), &[62 << 1, 0x01, 0x10]]),
            "unspecified type"
        );
        assert!(
            !au(&mut g, &[&[0x00, (1 << 3) | 3, 0xaf]]),
            "nuh_layer_id 1"
        );
        assert!(
            !au(&mut g, &[&trail_n(2), &[0x4e, 0x01, 19, 1, 0, 0x80]]),
            "film grain"
        );
        assert!(
            !au(&mut g, &[&trail_n(2), &[36 << 1, 0x01]]),
            "end of sequence"
        );
        assert!(!au(&mut g, &[&trail_n(2), hevc_sps]), "SPS");
        // A later SPS with fewer sub-layers never lowers the bar.
        g.observe_config([&[0x42, 0x01, 1][..]]);
        assert!(!au(&mut g, &[&trail_n(1)]));
        assert!(au(&mut g, &[&trail_n(2)]));

        assert!(seek_skips_decode(Some(10.0), 9.94));
        assert!(!seek_skips_decode(Some(10.0), 9.96));
        assert!(!seek_skips_decode(None, 0.0));
        assert!(!seek_skips_decode(Some(f64::NAN), 0.0));
    }

    #[test]
    fn parses_avcc_record() {
        let cfg = AvccConfig {
            configuration_version: 1,
            profile_indication: 100,
            profile_compatibility: 0,
            level_indication: 30,
            nal_length_size: 4,
            sps: vec![vec![0x67, 0x64, 0x00, 0x1e]],
            pps: vec![vec![0x68, 0xeb, 0xe3], vec![0x68, 0x01]],
        };
        let bytes = cfg.to_bytes();
        assert_eq!(AvccConfig::parse(&bytes).unwrap(), cfg);
        assert!(AvccConfig::parse(&bytes[..bytes.len() - 1]).is_err());
        assert!(AvccConfig::parse(&[0, 1, 2]).is_err());
    }
    #[test]
    fn damaged_sei_and_nal_framing_do_not_panic() {
        let sei = hdr10_sei_rbsp(1000, 50, 1000, 400);
        crate::robust::hammer("hdr10 sei", &sei, |b| {
            let _ = parse_sei_dynamic_hdr_metadata(&b);
            parse_sei_hdr_metadata(&b).max_cll.is_some()
        });
        crate::robust::hammer("hdr10 sei, escaped", &escape(&sei), |b| {
            let _ = (sei_may_carry_hdr(&b), sei_may_carry_dynamic_hdr(&b));
            let _ = sei_dynamic_hdr_metadata_from_ebsp(&b);
            sei_hdr_metadata_from_ebsp(&b).max_cll.is_some()
        });
        let anchors = [100u16, 250, 500, 750];
        let t35 = hdr10_plus_t35_payload(
            1,
            4_000_000,
            [12_000, 10_500, 8_000],
            3_200,
            &[(1, 500), (50, 3_000), (99, 11_500)],
            Some((120, 240, &anchors)),
        );
        crate::robust::hammer("hdr10+ t35", &t35, |b| parse_hdr10_plus_t35(&b).is_some());

        let mut annexb = Vec::new();
        for nal in [
            &[0x67u8, 1, 2, 3][..],
            &[0x68, 0, 0, 3, 1],
            &[0x65, 9, 9, 9, 9, 9],
        ] {
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(nal);
        }
        crate::robust::hammer("annex b", &annexb, |b| {
            let _ = rbsp_from_ebsp_with_positions(&b);
            !split_annexb_nals(&b).is_empty()
        });
        let mut avcc = Vec::new();
        for nal in [
            &[0x67u8, 1, 2, 3][..],
            &[0x68, 4, 5],
            &[0x65, 9, 9, 9, 9, 9],
        ] {
            avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            avcc.extend_from_slice(nal);
        }
        crate::robust::hammer("avcc", &avcc, |b| {
            for size in 1..=4 {
                let _ = split_avcc_nals(&b, size);
            }
            split_avcc_nals(&b, 4).is_ok()
        });
    }
}
