//! What this machine decodes, asked before a film is opened: of several files
//! of one title a host can then choose one its hardware takes, and leave those
//! alone that nothing here decodes.
//!
//! It is what [`crate::hwdec::create_video_decoder`] would open, and our own
//! decoders on the processor, which are everywhere. Where a system does not
//! say, it counts as decoded: what is wrongly left out is never seen, what is
//! wrongly tried is noticed.

use std::fmt;
use veylo_base::log;

/// The largest picture a decoder takes, either way round (0: no limit known).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaxPicture {
    pub width: u32,
    pub height: u32,
}

impl MaxPicture {
    pub const ANY: Self = Self {
        width: 0,
        height: 0,
    };
    /// 1080p, with the lines a coded picture has below it.
    pub const FULL_HD: Self = Self {
        width: 1920,
        height: 1088,
    };

    /// With one side unknown the other says nothing.
    pub fn new(width: u32, height: u32) -> Self {
        if width == 0 || height == 0 {
            return Self::ANY;
        }
        Self { width, height }
    }

    /// Whether a `w` x `h` picture fits (one of unknown size does).
    pub fn fits(self, w: u32, h: u32) -> bool {
        if self == Self::ANY || w == 0 || h == 0 {
            return true;
        }
        (w <= self.width && h <= self.height) || (w <= self.height && h <= self.width)
    }

    fn pixels(self) -> u64 {
        if self == Self::ANY {
            return u64::MAX;
        }
        u64::from(self.width) * u64::from(self.height)
    }

    /// The larger of two limits (none beats any).
    pub fn larger(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(if b.pixels() > a.pixels() { b } else { a }),
            (a, b) => a.or(b),
        }
    }

    /// The smaller of two limits.
    pub fn smaller(self, other: Self) -> Self {
        if other.pixels() < self.pixels() {
            other
        } else {
            self
        }
    }
}

/// How one codec is decoded here: by hardware or on the processor, for 8-bit
/// and 10-bit pictures, up to which size. `None`: not at all. A 10-bit decoder
/// takes 8-bit pictures too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodecDecode {
    pub hardware: Option<MaxPicture>,
    pub hardware_10bit: Option<MaxPicture>,
    pub software: Option<MaxPicture>,
    pub software_10bit: Option<MaxPicture>,
}

/// Who decodes a picture; the better one is the lesser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DecodePath {
    Hardware,
    Software,
    Unsupported,
}

impl CodecDecode {
    /// A hardware decoder for every picture.
    pub const HARDWARE: Self = Self {
        hardware: Some(MaxPicture::ANY),
        hardware_10bit: Some(MaxPicture::ANY),
        software: None,
        software_10bit: None,
    };

    /// Who decodes a `w` x `h` picture (0 x 0: of unknown size).
    pub fn path(&self, ten_bit: bool, w: u32, h: u32) -> DecodePath {
        let takes = |eight: Option<MaxPicture>, ten: Option<MaxPicture>| {
            ten.is_some_and(|l| l.fits(w, h)) || (!ten_bit && eight.is_some_and(|l| l.fits(w, h)))
        };
        if takes(self.hardware, self.hardware_10bit) {
            DecodePath::Hardware
        } else if takes(self.software, self.software_10bit) {
            DecodePath::Software
        } else {
            DecodePath::Unsupported
        }
    }
}

/// What this machine decodes, by codec.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeCaps {
    pub h264: CodecDecode,
    pub hevc: CodecDecode,
    pub vp9: CodecDecode,
    pub av1: CodecDecode,
    /// MPEG-2 and VC-1 (discs of the first years), MPEG-4 and VP8. No
    /// hardware path here takes them; ours do, on every processor.
    pub older: CodecDecode,
}

impl DecodeCaps {
    /// Everything in hardware: nothing is preferred to anything else.
    pub const ALL_HARDWARE: Self = Self {
        h264: CodecDecode::HARDWARE,
        hevc: CodecDecode::HARDWARE,
        vp9: CodecDecode::HARDWARE,
        av1: CodecDecode::HARDWARE,
        older: CodecDecode::HARDWARE,
    };

    /// The same machine with its hardware decoders switched off.
    pub fn software_only(self) -> Self {
        let sw = |c: CodecDecode| CodecDecode {
            hardware: None,
            hardware_10bit: None,
            ..c
        };
        Self {
            h264: sw(self.h264),
            hevc: sw(self.hevc),
            vp9: sw(self.vp9),
            av1: sw(self.av1),
            older: sw(self.older),
        }
    }

    fn by_name(&self) -> [(&'static str, CodecDecode); 5] {
        [
            ("H.264", self.h264),
            ("HEVC", self.hevc),
            ("VP9", self.vp9),
            ("AV1", self.av1),
            ("older ones", self.older),
        ]
    }
}

/// One line for a log: "H.264 hardware 4096x2304, 10-bit software; HEVC ...".
impl fmt::Display for DecodeCaps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (name, codec)) in self.by_name().into_iter().enumerate() {
            write!(f, "{}{name} ", if i == 0 { "" } else { "; " })?;
            let said = |hardware: Option<MaxPicture>, software: Option<MaxPicture>| match (
                hardware, software,
            ) {
                (Some(l), _) => ("hardware", Some(l)),
                (_, Some(l)) => ("software", Some(l)),
                _ => ("none", None),
            };
            let eight = said(
                MaxPicture::larger(codec.hardware, codec.hardware_10bit),
                MaxPicture::larger(codec.software, codec.software_10bit),
            );
            let ten = said(codec.hardware_10bit, codec.software_10bit);
            let mut tell = |(who, limit): (&str, Option<MaxPicture>)| match limit {
                Some(l) if l != MaxPicture::ANY => write!(f, "{who} {}x{}", l.width, l.height),
                _ => write!(f, "{who}"),
            };
            tell(eight)?;
            if ten != eight {
                write!(f, ", 10-bit ")?;
                let mut tell = |(who, limit): (&str, Option<MaxPicture>)| match limit {
                    Some(l) if l != MaxPicture::ANY => {
                        write!(f, "{who} {}x{}", l.width, l.height)
                    }
                    _ => write!(f, "{who}"),
                };
                tell(ten)?;
            }
        }
        Ok(())
    }
}

/// This is a phone or a television, whose processor makes no 4K pictures.
pub const WEAK_PROCESSOR: bool = cfg!(any(target_os = "android", target_abi = "eabi"));

/// As large as is worth decoding on the processor, at the 24 pictures a second
/// of a film: 1080p on a phone's or a television's, 4K on six cores and more.
pub(crate) fn on_the_processor() -> MaxPicture {
    if WEAK_PROCESSOR {
        return MaxPicture::FULL_HD;
    }
    match std::thread::available_parallelism() {
        Ok(cores) if cores.get() < 6 => MaxPicture::new(2560, 1440),
        _ => MaxPicture::ANY,
    }
}

/// Asks this system's decoders. The driver is opened for it, which takes a
/// moment: once, and not on the interface's thread. Android tells its decoders
/// to the host instead: [`from_android`].
pub fn probe() -> DecodeCaps {
    let mut caps = crate::hwdec::decodes().unwrap_or_else(|e| {
        log::info!("no hardware decoder: {e}");
        DecodeCaps::default()
    });
    let limit = on_the_processor();
    for codec in [&mut caps.h264, &mut caps.hevc, &mut caps.vp9, &mut caps.av1] {
        // (Windows' own decoders work on the processor too.)
        codec.software = MaxPicture::larger(codec.software, Some(limit));
        codec.software_10bit = MaxPicture::larger(codec.software_10bit, Some(limit));
    }
    // These have no 10-bit pictures.
    caps.older.software = Some(limit);
    caps
}

/// One video decoder of an Android device's `MediaCodecList`, as the app
/// asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidDecoder {
    /// Codec name (`c2.qti.hevc.decoder`).
    pub name: String,
    /// MIME type it decodes (`video/hevc`).
    pub mime: String,
    /// Hardware accelerated (vendor) rather than a software codec.
    pub hardware: bool,
    /// Advertises a 10-bit profile for this MIME type (HEVC Main10,
    /// VP9 profile 2, AV1 Main 10).
    pub supports_10bit: bool,
    /// Largest picture it says it decodes (0: it does not say).
    pub max_width: u32,
    pub max_height: u32,
}

/// Whether a decoder of Android's is hardware, by its name: before Android 10 nothing else tells it.
pub fn is_hardware_by_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let begins = |with: &[&str]| with.iter().any(|with| name.starts_with(with));
    let is_software = begins(&["omx.google.", "omx.ffmpeg.", "c2.android.", "c2.google."])
        || name.starts_with("omx.sec.") && name.contains(".sw.")
        || name == "omx.qcom.video.decoder.hevcswvdec"
        || !begins(&["omx.", "c2.", "arc."]);
    !is_software
}
/// Whether one of the profiles an Android decoder lists for a kind of video has 10 bits
/// (`MediaCodecInfo.CodecProfileLevel`'s own numbers). One that lists none is taken at its best.
pub fn takes_ten_bits(mime: &str, profiles: &[i32]) -> bool {
    let ten: &[i32] = match mime.to_ascii_lowercase().as_str() {
        // Main10, with HDR10, with HDR10+.
        "video/hevc" | "video/av01" => &[0x2, 0x1000, 0x2000],
        // Profiles 2 and 3, the same with HDR, with HDR10+.
        "video/x-vnd.on2.vp9" => &[0x4, 0x8, 0x1000, 0x2000, 0x4000, 0x8000],
        // High10. (Hardly any chip has it: one that says nothing has not.)
        "video/avc" => return profiles.contains(&0x10),
        _ => return false,
    };
    profiles.is_empty() || profiles.iter().any(|one| ten.contains(one))
}

/// A display that shows HDR has a decoder for it, should the device's own
/// list forget to say so: hardware decoders of the codecs HDR comes in, where
/// none says that it takes 10 bits, do.
pub fn hdr_display_decodes_10bit(decoders: &mut [AndroidDecoder]) {
    for mime in ["video/hevc", "video/av01"] {
        let ours = |d: &AndroidDecoder| d.hardware && d.mime.eq_ignore_ascii_case(mime);
        if !decoders.iter().any(|d| ours(d) && d.supports_10bit) {
            for d in decoders.iter_mut().filter(|d| ours(d)) {
                d.supports_10bit = true;
            }
        }
    }
}

/// What the video decoders of an Android device take, and our own on its
/// processor. `None` for a list without a decoder the player knows, which
/// says nothing.
pub fn from_android(decoders: &[AndroidDecoder], emulator: bool) -> Option<DecodeCaps> {
    let mut caps = DecodeCaps::default();
    for d in decoders {
        let name = d.name.to_ascii_lowercase();
        // (An emulator's hardware decoders are no use to anybody.)
        let hardware = d.hardware;
        if name.ends_with(".secure") || name.contains("goldfish") || hardware && emulator {
            continue;
        }
        let codec = match d.mime.to_ascii_lowercase().as_str() {
            "video/avc" => &mut caps.h264,
            "video/hevc" => &mut caps.hevc,
            "video/x-vnd.on2.vp9" => &mut caps.vp9,
            "video/av01" => &mut caps.av1,
            _ => continue,
        };
        let limit = MaxPicture::new(d.max_width, d.max_height);
        let (eight, ten, limit) = if hardware {
            (&mut codec.hardware, &mut codec.hardware_10bit, limit)
        } else {
            let limit = limit.smaller(MaxPicture::FULL_HD);
            (&mut codec.software, &mut codec.software_10bit, limit)
        };
        *eight = MaxPicture::larger(*eight, Some(limit));
        if d.supports_10bit {
            *ten = MaxPicture::larger(*ten, Some(limit));
        }
    }
    if caps == DecodeCaps::default() {
        return None;
    }
    for codec in [&mut caps.h264, &mut caps.hevc, &mut caps.vp9, &mut caps.av1] {
        for software in [&mut codec.software, &mut codec.software_10bit] {
            *software = MaxPicture::larger(*software, Some(MaxPicture::FULL_HD));
        }
    }
    caps.older.software = Some(MaxPicture::FULL_HD);
    Some(caps)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: (u32, u32) = (3840, 2160);
    const HD: (u32, u32) = (1920, 1080);

    #[test]
    fn a_limit_holds_either_way_round() {
        let l = MaxPicture::new(1920, 1088);
        assert!(l.fits(1920, 1080) && l.fits(1080, 1920) && l.fits(0, 0));
        assert!(!l.fits(3840, 1600) && !l.fits(1920, 1200));
        assert!(MaxPicture::ANY.fits(7680, 4320));
        assert_eq!(MaxPicture::new(4096, 0), MaxPicture::ANY);
        let (small, large) = (Some(l), Some(MaxPicture::new(4096, 2304)));
        assert_eq!(MaxPicture::larger(small, large), large);
        assert_eq!(MaxPicture::larger(large, small), large);
        let any = Some(MaxPicture::ANY);
        assert_eq!(MaxPicture::larger(small, any), any);
        assert_eq!(MaxPicture::larger(None, small), small);
        assert_eq!(MaxPicture::ANY.smaller(l), l);
        assert_eq!(l.smaller(MaxPicture::ANY), l);
    }

    #[test]
    fn who_decodes_a_picture() {
        let codec = CodecDecode {
            hardware: Some(MaxPicture::FULL_HD),
            software: Some(MaxPicture::ANY),
            software_10bit: Some(MaxPicture::FULL_HD),
            ..Default::default()
        };
        assert_eq!(codec.path(false, HD.0, HD.1), DecodePath::Hardware);
        assert_eq!(codec.path(false, UHD.0, UHD.1), DecodePath::Software);
        assert_eq!(codec.path(true, HD.0, HD.1), DecodePath::Software);
        assert_eq!(codec.path(true, UHD.0, UHD.1), DecodePath::Unsupported);
        // One that takes 10 bits takes 8 as well.
        let ten = CodecDecode {
            hardware_10bit: Some(MaxPicture::ANY),
            ..Default::default()
        };
        assert_eq!(ten.path(false, UHD.0, UHD.1), DecodePath::Hardware);
        let off = DecodeCaps::ALL_HARDWARE.software_only();
        assert_eq!(off.hevc.path(false, 0, 0), DecodePath::Unsupported);
    }

    /// The decoders in `list`: one per line, `<name> <type> <hardware: 0|1>
    /// <10-bit: 0|1> <width> <height>`.
    fn android_decoders(list: &str) -> Vec<AndroidDecoder> {
        let one = |line: &str| {
            let words: Vec<&str> = line.split_ascii_whitespace().collect();
            let [name, mime, hardware, ten_bit, width, height] = words[..] else {
                return None;
            };
            Some(AndroidDecoder {
                name: name.to_owned(),
                mime: mime.to_owned(),
                hardware: hardware == "1",
                supports_10bit: ten_bit == "1",
                max_width: width.parse().unwrap_or(0),
                max_height: height.parse().unwrap_or(0),
            })
        };
        list.lines().filter_map(one).collect()
    }

    #[test]
    fn before_android_10_a_name_tells_hardware() {
        for name in [
            "OMX.google.h264.decoder",
            "OMX.SEC.avc.sw.dec",
            "OMX.qcom.video.decoder.hevcswvdec",
            "c2.android.avc.decoder",
            "ffmpeg.something",
        ] {
            assert!(!is_hardware_by_name(name), "{name}");
        }
        for name in [
            "OMX.MTK.VIDEO.DECODER.AVC",
            "c2.qti.hevc.decoder",
            "ARC.x",
            "OMX.SEC.avc.dec",
        ] {
            assert!(is_hardware_by_name(name), "{name}");
        }
    }

    #[test]
    fn profiles_tell_ten_bits() {
        assert!(takes_ten_bits("video/hevc", &[1, 2]) && !takes_ten_bits("Video/HEVC", &[1]));
        assert!(takes_ten_bits("video/av01", &[]) && takes_ten_bits("video/av01", &[1, 0x1000]));
        assert!(takes_ten_bits("video/x-vnd.on2.vp9", &[0x8000]));
        assert!(!takes_ten_bits("video/x-vnd.on2.vp9", &[1, 2]));
        assert!(!takes_ten_bits("video/avc", &[]) && takes_ten_bits("video/avc", &[8, 0x10]));
        assert!(!takes_ten_bits("video/mpeg2", &[]));
    }

    #[test]
    fn a_television_tells_its_decoders() {
        // As Android lists them: a 2021 set without AV1 in hardware.
        let list = "\
OMX.realtek.video.decoder video/avc 1 0 4096 2304
OMX.realtek.video.decoder video/hevc 1 1 4096 2304
OMX.realtek.video.decoder.secure video/av01 1 1 4096 2304
c2.android.avc.decoder video/avc 0 0 4096 4096
c2.android.av1.decoder video/av01 0 1 2048 2048
OMX.realtek.video.decoder video/mpeg2 1 0 1920 1088
a line of something else";
        let list = android_decoders(list);
        let caps = from_android(&list, false).unwrap();
        assert_eq!(caps.hevc.path(true, UHD.0, UHD.1), DecodePath::Hardware);
        assert_eq!(caps.h264.path(false, UHD.0, UHD.1), DecodePath::Hardware);
        // Ours has the 10 bits its chip does not.
        assert_eq!(caps.h264.path(true, HD.0, HD.1), DecodePath::Software);
        assert_eq!(caps.h264.path(true, UHD.0, UHD.1), DecodePath::Unsupported);
        // Its processor is good for 1080p, whatever the decoder says.
        assert_eq!(caps.av1.path(true, HD.0, HD.1), DecodePath::Software);
        assert_eq!(caps.av1.path(true, UHD.0, UHD.1), DecodePath::Unsupported);
        // It says nothing of VP9, which ours makes.
        assert_eq!(caps.vp9.path(true, HD.0, HD.1), DecodePath::Software);
        assert_eq!(caps.vp9.path(false, UHD.0, UHD.1), DecodePath::Unsupported);
        // Nor do those from before there was AV1 say anything of that.
        let old = android_decoders("OMX.google.h264.decoder video/avc 0 0 1920 1088");
        let old = from_android(&old, false).unwrap();
        assert_eq!(old.av1.path(true, HD.0, HD.1), DecodePath::Software);
        // The player has no path to its MPEG-2 decoder, and one of its own.
        assert_eq!(caps.older.path(false, HD.0, HD.1), DecodePath::Software);
        // An emulator plays with the software ones alone.
        let caps = from_android(&list, true).unwrap();
        assert_eq!(caps.hevc.path(false, HD.0, HD.1), DecodePath::Software);
        assert_eq!(caps.hevc.path(true, UHD.0, UHD.1), DecodePath::Unsupported);
        assert_eq!(caps.h264.path(false, HD.0, HD.1), DecodePath::Software);
        assert_eq!(from_android(&[], false), None);
        let other = android_decoders("x video/mpeg2 1 0 1920 1088\nnot a decoder");
        assert_eq!(other.len(), 1);
        assert_eq!(from_android(&other, false), None);
    }

    #[test]
    fn a_log_says_it_in_one_line() {
        let caps = DecodeCaps {
            h264: CodecDecode {
                hardware: Some(MaxPicture::new(4096, 2304)),
                software_10bit: Some(MaxPicture::ANY),
                ..Default::default()
            },
            hevc: CodecDecode::HARDWARE,
            ..Default::default()
        };
        assert_eq!(
            caps.to_string(),
            "H.264 hardware 4096x2304, 10-bit software; HEVC hardware; VP9 none; AV1 none; \
             older ones none"
        );
    }

    /// Whatever this machine is: what the probe says and what opens agree.
    #[test]
    fn this_machine_answers() {
        let caps = probe();
        println!("{caps}");
        for (name, codec) in caps.by_name() {
            let hw = codec.hardware.or(codec.hardware_10bit);
            assert!(name != "older ones" || hw.is_none(), "{caps}");
        }
    }
}
