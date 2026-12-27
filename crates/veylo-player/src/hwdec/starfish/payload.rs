//! The JSON messages of LG's media library (`libplayerAPIs`), built by hand:
//! numbers and fixed words only, so nothing needs a JSON crate. No FFI.

use crate::{HdrMetadata, TransferFunction, VideoCodec};

/// The PCM the pipeline's audio track carries: what [`super::Pipeline::feed_audio`] takes.
pub const PCM_RATE: u32 = 48_000;
pub const PCM_CHANNELS: usize = 2;

/// The sound the pipeline is loaded for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sound {
    /// Veylo's own mix, [`PCM_RATE`] and [`PCM_CHANNELS`].
    #[default]
    Pcm,
    /// Dolby Digital as it is in the file: the television decodes it, or its
    /// soundbar does.
    Ac3,
    /// Dolby Digital Plus, Atmos included.
    Eac3 { channels: u16 },
}

impl Sound {
    /// The library's name of the codec.
    fn name(self) -> &'static str {
        match self {
            Self::Pcm => "PCM",
            Self::Ac3 => "AC3",
            Self::Eac3 { .. } => "AC3 PLUS",
        }
    }

    /// 32 ms of silence (a 5.1 syncframe), for a stream that has none left.
    pub fn silence(self) -> Option<&'static [u8]> {
        match self {
            Self::Pcm => None,
            Self::Ac3 => Some(include_bytes!("../../audio/silence.ac3")),
            Self::Eac3 { .. } => Some(include_bytes!("../../audio/silence.eac3")),
        }
    }
}

/// How long [`Sound::silence`] plays.
pub const SILENCE_SECS: f64 = 0.032;

/// What the pipeline is loaded with.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadParams {
    pub app_id: String,
    /// The exported window the picture shows in.
    pub window_id: String,
    /// The library's name of the codec ([`codec_name`]).
    pub codec: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// The sound that goes along with the picture.
    pub audio: Option<Sound>,
    /// Where decoding starts to be shown, nanoseconds.
    pub start_ns: i64,
    /// The stream goes to the Dolby Vision decoder with this profile.
    pub dolby_vision: Option<u8>,
}

/// The library's name for `codec`; `None` for one the television's decoder does not take.
pub fn codec_name(codec: &VideoCodec) -> Option<&'static str> {
    match codec {
        VideoCodec::H264 => Some("H264"),
        VideoCodec::Hevc => Some("H265"),
        VideoCodec::Vp9 => Some("VP9"),
        VideoCodec::Av1 => Some("AV1"),
        _ => None,
    }
}

/// `text` inside a JSON string.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A frame rate as the fraction the library reads: the NTSC rates over 1001,
/// anything else in thousandths. 0 / 1 when it is not known.
pub fn fps_fraction(fps: f64) -> (u32, u32) {
    if !fps.is_finite() || fps <= 0.0 || fps > 1000.0 {
        return (0, 1);
    }
    let whole = fps.round();
    if (fps - whole).abs() < 0.002 {
        return (whole as u32, 1);
    }
    let up = fps.ceil();
    if (fps - up * 1000.0 / 1001.0).abs() < 0.005 {
        return (up as u32 * 1000, 1001);
    }
    ((fps * 1000.0).round() as u32, 1000)
}

/// The largest picture that a pipeline loaded for pictures of this size takes.
pub fn most((width, height): (u32, u32)) -> (u32, u32) {
    (width.max(1920), height.max(1080))
}

/// The message for `Load`.
pub fn load(p: &LoadParams) -> String {
    let (fps_value, fps_scale) = fps_fraction(p.fps);
    let (max_w, max_h) = most((p.width, p.height));
    let audio_codec = p
        .audio
        .map_or_else(String::new, |a| format!(",\"audio\":\"{}\"", a.name()));
    let sound = match p.audio {
        Some(Sound::Pcm) => format!(
            ",\"pcmInfo\":{{\"bitsPerSample\":16,\"sampleRate\":{},\"channelMode\":\"stereo\",\
             \"format\":\"S16LE\",\"layout\":\"interleaved\"}}",
            // Kilohertz.
            PCM_RATE / 1000
        ),
        Some(Sound::Eac3 { channels }) => format!(
            ",\"ac3PlusInfo\":{{\"channels\":{channels},\"frequency\":{}}}",
            PCM_RATE / 1000
        ),
        Some(Sound::Ac3) | None => String::new(),
    };
    let dolby = p.dolby_vision.map_or_else(String::new, |profile| {
        format!(
            ",\"DolbyHdrInfo\":{{\"encryptionType\":\"clear\",\"profileId\":{profile},\
             \"trackType\":\"single\"}}"
        )
    });
    format!(
        "{{\"args\":[{{\"mediaTransportType\":\"BUFFERSTREAM\",\"option\":{{\
         \"appId\":{app},\"windowId\":{window},\"needAudio\":{audio},\"queryPosition\":false,\
         \"lowDelayMode\":false,\
         \"adaptiveStreaming\":{{\"maxWidth\":{max_w},\"maxHeight\":{max_h},\
         \"maxFrameRate\":{max_fps}}},\
         \"externalStreamingInfo\":{{\
         \"contents\":{{\"codec\":{{\"video\":\"{codec}\"{audio_codec}}},\"format\":\"RAW\",\
         \"esInfo\":{{\"ptsToDecode\":{start},\"pauseAtDecodeTime\":true,\"seperatedPTS\":true,\
         \"videoWidth\":{w},\"videoHeight\":{h},\"videoFpsValue\":{fps_value},\
         \"videoFpsScale\":{fps_scale}}}{sound}{dolby}}},\
         \"bufferingCtrInfo\":{{\"preBufferByte\":0,\"bufferMinLevel\":0,\"bufferMaxLevel\":0,\
         \"qBufferLevelVideo\":{q_video},\"qBufferLevelAudio\":{q_audio},\
         \"srcBufferLevelVideo\":{{\"minimum\":1048576,\"maximum\":{src_video}}},\
         \"srcBufferLevelAudio\":{{\"minimum\":1024,\"maximum\":{src_audio}}}}},\
         \"restartStreaming\":false,\"streamQualityInfo\":false}}}}}}]}}",
        app = quoted(&p.app_id),
        window = quoted(&p.window_id),
        audio = p.audio.is_some(),
        max_fps = p.fps.clamp(30.0, 120.0).ceil() as u32,
        codec = p.codec,
        start = p.start_ns.max(0),
        w = p.width,
        h = p.height,
        q_video = 15 << 20,
        q_audio = 1 << 20,
        src_video = 15 << 20,
        // A second of the PCM.
        src_audio = PCM_RATE as usize * PCM_CHANNELS * 2,
    )
}

/// The message for `Feed`: one access unit or a run of PCM at `pts_ns`.
pub fn feed(data: &[u8], pts_ns: i64, audio: bool) -> String {
    format!(
        "{{\"bufferAddr\":\"{:p}\",\"bufferSize\":{},\"pts\":{},\"esData\":{}}}",
        data.as_ptr(),
        data.len(),
        pts_ns.max(0),
        if audio { 2 } else { 1 }
    )
}

/// The message for `setHdrInfo`: what the television is told of an HDR10 or
/// HLG stream (`None` for SDR).
pub fn hdr_info(transfer: TransferFunction, meta: &HdrMetadata) -> Option<String> {
    let (kind, code) = match transfer {
        TransferFunction::Pq => ("HDR10", 16),
        TransferFunction::Hlg => ("HLG", 18),
        TransferFunction::Sdr => return None,
    };
    let mut sei = String::new();
    if transfer == TransferFunction::Pq {
        // The usual mastering display (P3 primaries in BT.2020, D65, 1000
        // nits) where the stream names none.
        let primaries =
            meta.mastering_primaries
                .unwrap_or([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]]);
        let white = meta.mastering_white_point.unwrap_or([0.3127, 0.329]);
        let c = crate::chromaticity_cta861;
        // The SEI's own order: green, blue, red.
        for (i, p) in [primaries[1], primaries[2], primaries[0]]
            .iter()
            .enumerate()
        {
            sei.push_str(&format!(
                "\"displayPrimariesX{i}\":{},\"displayPrimariesY{i}\":{},",
                c(p[0]),
                c(p[1])
            ));
        }
        let nits = |v: Option<f32>, or: f32| v.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(or);
        sei.push_str(&format!(
            "\"whitePointX\":{},\"whitePointY\":{},\"maxDisplayMasteringLuminance\":{},\
             \"minDisplayMasteringLuminance\":{},\"maxContentLightLevel\":{},\
             \"maxPicAverageLightLevel\":{}",
            c(white[0]),
            c(white[1]),
            // Steps of 0.0001 nits.
            (nits(meta.mastering_max_luminance, 1000.0) * 10_000.0) as u32,
            (nits(meta.mastering_min_luminance, 0.005) * 10_000.0) as u32,
            meta.max_cll.unwrap_or(0),
            meta.max_fall.unwrap_or(0),
        ));
    }
    Some(format!(
        "{{\"hdrType\":\"{kind}\",\"sei\":{{{sei}}},\"vui\":{{\"transferCharacteristics\":{code},\
         \"colorPrimaries\":9,\"matrixCoeffs\":9,\"videoFullRangeFlag\":false}}}}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> LoadParams {
        LoadParams {
            app_id: "dev.veylo.tv".into(),
            window_id: "_Window_Id_1".into(),
            codec: "H265",
            width: 3840,
            height: 2160,
            fps: 23.976,
            audio: Some(Sound::Pcm),
            start_ns: 1_500_000_000,
            dolby_vision: Some(8),
        }
    }

    /// Braces and quotes balance, and every key has a value.
    fn well_formed(json: &str) {
        let (mut depth, mut text, mut last) = (0i32, false, ' ');
        for c in json.chars() {
            match c {
                '"' if last != '\\' => text = !text,
                '{' | '[' if !text => depth += 1,
                '}' | ']' if !text => {
                    assert_ne!(last, ',', "{json}");
                    assert_ne!(last, ':', "{json}");
                    depth -= 1;
                }
                ',' if !text => assert!(!matches!(last, ',' | '{' | ':'), "{json}"),
                _ => {}
            }
            last = c;
        }
        assert_eq!((depth, text), (0, false), "{json}");
    }

    #[test]
    fn a_load_message_names_the_stream() {
        let json = load(&params());
        well_formed(&json);
        for part in [
            "\"video\":\"H265\",\"audio\":\"PCM\"",
            "\"windowId\":\"_Window_Id_1\"",
            "\"ptsToDecode\":1500000000",
            "\"videoFpsValue\":24000,\"videoFpsScale\":1001",
            "\"profileId\":8",
            "\"needAudio\":true",
            "\"sampleRate\":48,",
        ] {
            assert!(json.contains(part), "{part} in {json}");
        }
        let silent = load(&LoadParams {
            audio: None,
            dolby_vision: None,
            fps: 0.0,
            ..params()
        });
        well_formed(&silent);
        assert!(!silent.contains("PCM") && !silent.contains("Dolby"));
        assert!(silent.contains("\"needAudio\":false"));
        for (sound, name) in [
            (Sound::Ac3, "\"audio\":\"AC3\"}"),
            (Sound::Eac3 { channels: 6 }, "\"audio\":\"AC3 PLUS\"}"),
        ] {
            let json = load(&LoadParams {
                audio: Some(sound),
                ..params()
            });
            well_formed(&json);
            assert!(json.contains(name) && !json.contains("PCM"), "{json}");
        }
    }

    #[test]
    fn names_cannot_break_out_of_the_message() {
        let json = load(&LoadParams {
            app_id: "a\"b\\c\n".into(),
            ..params()
        });
        well_formed(&json);
        assert!(json.contains(r#""appId":"a\"b\\c\u000a""#), "{json}");
    }

    #[test]
    fn frame_rates_become_fractions() {
        assert_eq!(fps_fraction(23.976), (24000, 1001));
        assert_eq!(fps_fraction(24000.0 / 1001.0), (24000, 1001));
        assert_eq!(fps_fraction(59.94), (60000, 1001));
        assert_eq!(fps_fraction(24.0), (24, 1));
        assert_eq!(fps_fraction(25.0), (25, 1));
        assert_eq!(fps_fraction(12.5), (12500, 1000));
        assert_eq!(fps_fraction(0.0), (0, 1));
        assert_eq!(fps_fraction(f64::NAN), (0, 1));
    }

    #[test]
    fn hdr_messages_carry_the_mastering_data() {
        assert_eq!(
            hdr_info(TransferFunction::Sdr, &HdrMetadata::default()),
            None
        );
        let meta = HdrMetadata {
            max_cll: Some(812),
            max_fall: Some(120),
            mastering_max_luminance: Some(4000.0),
            mastering_min_luminance: Some(0.005),
            ..HdrMetadata::default()
        };
        let json = hdr_info(TransferFunction::Pq, &meta).unwrap();
        well_formed(&json);
        for part in [
            "\"hdrType\":\"HDR10\"",
            "\"displayPrimariesX0\":13250",
            "\"displayPrimariesX2\":34000",
            "\"maxDisplayMasteringLuminance\":40000000",
            "\"minDisplayMasteringLuminance\":50",
            "\"maxContentLightLevel\":812",
            "\"transferCharacteristics\":16",
        ] {
            assert!(json.contains(part), "{part} in {json}");
        }
        let hlg = hdr_info(TransferFunction::Hlg, &meta).unwrap();
        well_formed(&hlg);
        assert!(hlg.contains("\"HLG\"") && hlg.contains(":18,"));
    }

    #[test]
    fn a_feed_message_points_at_the_bytes() {
        let data = [1u8, 2, 3];
        let json = feed(&data, 42, true);
        well_formed(&json);
        assert!(json.contains(&format!("\"bufferAddr\":\"{:p}\"", data.as_ptr())));
        assert!(json.contains("\"bufferSize\":3,\"pts\":42,\"esData\":2"));
        assert!(feed(&data, -5, false).contains("\"pts\":0,\"esData\":1"));
    }
}
