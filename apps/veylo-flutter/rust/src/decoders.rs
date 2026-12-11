//! What Veylo's native player decodes on this device, handed to Play's choice
//! (`backend::set_decode_caps`, ranked in sources.rs) the way `set_screen` hands it the HDR
//! screen: Dart asks once at start (`decoders_probe`), Android again once Kotlin has registered
//! its MediaCodec catalog. Until then Play ranks as if every codec decoded in hardware.
use crate::backend::{self, CodecDecode, DecodeCaps, MaxPicture};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Software decoding on Android (MediaCodec's `c2.android.*`, or a bundled library) keeps up
/// with 1080p at most on a phone or TV chip: a larger picture counts as undecodable.
const ANDROID_SOFTWARE_MAX: MaxPicture = MaxPicture { width: 1920, height: 1088 };

/// The two halves of a probe: what the OS decoder path decodes (VA-API, VideoToolbox, Media
/// Foundation, MediaCodec with its own software codecs), and the engine's software libraries,
/// which alone remain when the player's hwdec setting is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Probed { os: DecodeCaps, engine_software: DecodeCaps }

static PROBED: Mutex<Option<Probed>> = Mutex::new(None);
/// The player's hwdec setting allows hardware decoding (set from the settings, never read here:
/// Android's JNI calls `refresh` before the backend may have started).
static HARDWARE: AtomicBool = AtomicBool::new(true);

/// Probes the decoders and hands Play what they decode. Blocking (VA-API, COM, VideoToolbox):
/// call it off the async threads. A probe that can't tell yet (Android before its catalog)
/// never replaces one that could.
pub fn refresh() {
    if let Some(probed) = probe() {
        *PROBED.lock().unwrap_or_else(|e| e.into_inner()) = Some(probed);
    }
    publish();
}

/// The player's hwdec setting: `no` leaves Play only the software decoders to rank by.
pub fn set_hwdec_mode(mode: &str) {
    HARDWARE.store(mode != "no", Ordering::Relaxed);
    publish();
}

/// Hands Play the probed capabilities under the hwdec setting.
fn publish() {
    let probed = *PROBED.lock().unwrap_or_else(|e| e.into_inner());
    let hardware = HARDWARE.load(Ordering::Relaxed);
    backend::set_decode_caps(probed.map(|p| effective(p, hardware)));
}

fn effective(p: Probed, hardware: bool) -> DecodeCaps {
    if hardware { merge(p.os, p.engine_software) } else { p.engine_software }
}

/// What the op answers: the codecs and what decodes them (no device names).
pub fn summary() -> serde_json::Value {
    let caps = backend::decode_caps();
    let one = |c: CodecDecode| serde_json::json!({
        "hardware": c.hardware.is_some(), "hardware_10bit": c.hardware_10bit.is_some(),
        "software": c.software.is_some(), "software_10bit": c.software_10bit.is_some(),
    });
    match caps {
        Some(c) => serde_json::json!({"known": true, "h264": one(c.h264), "hevc": one(c.hevc), "av1": one(c.av1)}),
        None => serde_json::json!({"known": false}),
    }
}

fn merge(a: DecodeCaps, b: DecodeCaps) -> DecodeCaps {
    let one = |a: CodecDecode, b: CodecDecode| CodecDecode {
        hardware: MaxPicture::larger(a.hardware, b.hardware),
        hardware_10bit: MaxPicture::larger(a.hardware_10bit, b.hardware_10bit),
        software: MaxPicture::larger(a.software, b.software),
        software_10bit: MaxPicture::larger(a.software_10bit, b.software_10bit),
    };
    DecodeCaps { h264: one(a.h264, b.h264), hevc: one(a.hevc, b.hevc), av1: one(a.av1, b.av1) }
}

/// The engine's software libraries (`swdec`), any size unless `max` says otherwise.
fn engine_software(sw: &[&str], sw_10bit: &[&str], max: MaxPicture) -> DecodeCaps {
    let one = |codec: &str| CodecDecode {
        software: sw.contains(&codec).then_some(max),
        software_10bit: sw_10bit.contains(&codec).then_some(max),
        ..CodecDecode::default()
    };
    DecodeCaps { h264: one("h264"), hevc: one("hevc"), av1: one("av1") }
}

/// Linux, macOS, Windows: the hardware backend's codecs. No hardware path decodes H.264 High 10;
/// VA-API names HEVC Main10 apart (its AV1 profile 0 covers 10-bit), while Media Foundation and
/// VideoToolbox decode Main10 / AV1 Main 10 wherever they decode the codec.
#[cfg_attr(target_os = "android", allow(dead_code))]
fn from_hw_probe(backend: &str, codecs: &[&str], profiles: &[String]) -> DecodeCaps {
    let one = |codec: &str| {
        let hw = codecs.contains(&codec);
        let ten_bit = hw && match codec {
            "h264" => false,
            "hevc" if backend == "vaapi" => profiles.iter().any(|p| p.starts_with("VAProfileHEVCMain10")),
            _ => true,
        };
        CodecDecode {
            hardware: hw.then_some(MaxPicture::ANY),
            hardware_10bit: ten_bit.then_some(MaxPicture::ANY),
            ..CodecDecode::default()
        }
    };
    DecodeCaps { h264: one("h264"), hevc: one("hevc"), av1: one("av1") }
}

/// One MediaCodec video decoder, as Kotlin registered it.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
struct CatalogEntry<'a> { name: &'a str, mime: &'a str, hardware: bool, ten_bit: bool, max_width: u32, max_height: u32 }

/// Android: MediaCodec's hardware decoders (10-bit ones for Main10 / AV1 Main 10, each up to its
/// largest picture); its software ones count as software, up to [`ANDROID_SOFTWARE_MAX`].
/// Secure and emulator (goldfish) decoders never decode Veylo's streams; on an emulator nothing
/// counts as hardware.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn from_android(entries: &[CatalogEntry<'_>], emulator: bool) -> DecodeCaps {
    let one = |mime: &str| {
        let mut c = CodecDecode::default();
        for e in entries.iter().filter(|e| e.mime.eq_ignore_ascii_case(mime)) {
            let name = e.name.to_ascii_lowercase();
            if name.ends_with(".secure") || name.contains("goldfish") { continue; }
            let size = if e.max_width == 0 || e.max_height == 0 { MaxPicture::ANY } else { MaxPicture::new(e.max_width, e.max_height) };
            if e.hardware && !emulator {
                c.hardware = MaxPicture::larger(c.hardware, Some(size));
                if e.ten_bit { c.hardware_10bit = MaxPicture::larger(c.hardware_10bit, Some(size)); }
            } else {
                let size = capped(size, ANDROID_SOFTWARE_MAX);
                c.software = MaxPicture::larger(c.software, Some(size));
                if e.ten_bit { c.software_10bit = MaxPicture::larger(c.software_10bit, Some(size)); }
            }
        }
        c
    };
    DecodeCaps { h264: one("video/avc"), hevc: one("video/hevc"), av1: one("video/av01") }
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn capped(size: MaxPicture, max: MaxPicture) -> MaxPicture {
    if size == MaxPicture::ANY { return max; }
    // Compare the long and short sides, so a portrait limit caps a landscape one.
    let (long, short) = (size.width.max(size.height), size.width.min(size.height));
    MaxPicture::new(long.min(max.width.max(max.height)), short.min(max.width.min(max.height)))
}

#[cfg(target_os = "android")]
fn probe() -> Option<Probed> {
    // Kotlin registers the catalog shortly after start (VeyloVideo): until then, unknown.
    let (codecs, emulator) = veylo_player::hwdec::mediacodec::registered_codecs()?;
    let entries: Vec<CatalogEntry<'_>> = codecs.iter().map(|c| CatalogEntry {
        name: &c.name, mime: &c.mime, hardware: c.hardware, ten_bit: c.supports_10bit, max_width: c.max_width, max_height: c.max_height,
    }).collect();
    let sw = veylo_player::swdec::probe_software();
    let sw_10bit = veylo_player::swdec::probe_software_10bit();
    Some(Probed { os: from_android(&entries, emulator), engine_software: engine_software(&sw, &sw_10bit, ANDROID_SOFTWARE_MAX) })
}

#[cfg(not(target_os = "android"))]
fn probe() -> Option<Probed> {
    let hw = veylo_player::hwdec::probe();
    let sw = veylo_player::swdec::probe_software();
    let sw_10bit = veylo_player::swdec::probe_software_10bit();
    let os = hw.as_ref().map(|p| from_hw_probe(p.backend, &p.codecs, &p.profiles)).unwrap_or_default();
    Some(Probed { os, engine_software: engine_software(&sw, &sw_10bit, MaxPicture::ANY) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry<'a>(name: &'a str, mime: &'a str, hardware: bool, ten_bit: bool, w: u32, h: u32) -> CatalogEntry<'a> {
        CatalogEntry { name, mime, hardware, ten_bit, max_width: w, max_height: h }
    }

    #[test]
    fn android_catalog_maps_hardware_10bit_and_sizes() {
        let tv = [
            entry("c2.amlogic.avc.decoder", "video/avc", true, false, 4096, 2304),
            entry("c2.amlogic.hevc.decoder", "video/hevc", true, true, 4096, 2304),
            entry("c2.amlogic.hevc.decoder.secure", "video/hevc", true, true, 8192, 4320),
            entry("c2.android.av1.decoder", "video/av01", false, true, 4096, 2304),
            entry("c2.android.hevc.decoder", "video/hevc", false, false, 4096, 4096),
        ];
        let caps = from_android(&tv, false);
        assert_eq!(caps.hevc.hardware, Some(MaxPicture::new(4096, 2304)), "secure decoders don't count");
        assert_eq!(caps.hevc.hardware_10bit, Some(MaxPicture::new(4096, 2304)));
        assert_eq!(caps.hevc.software, Some(ANDROID_SOFTWARE_MAX));
        assert_eq!(caps.h264.hardware_10bit, None);
        assert_eq!(caps.av1.hardware, None);
        assert_eq!(caps.av1.software_10bit, Some(ANDROID_SOFTWARE_MAX));
        // No AV1 hardware: a 4K AV1 picture is too big for software here, a 1080p one fits.
        let sw = caps.av1.software.unwrap();
        assert!(!sw.fits(3840, 2160) && sw.fits(1920, 1080));
        // On an emulator nothing is hardware.
        assert_eq!(from_android(&tv, true).hevc.hardware, None);
        // A decoder with no size (0) takes any.
        assert_eq!(from_android(&[entry("c2.x.hevc.decoder", "video/hevc", true, false, 0, 0)], false).hevc.hardware, Some(MaxPicture::ANY));
    }

    #[test]
    fn os_probe_maps_codecs_and_10bit() {
        let profiles: Vec<String> = ["VAProfileH264High", "VAProfileHEVCMain"].iter().map(|s| s.to_string()).collect();
        let vaapi = from_hw_probe("vaapi", &["h264", "hevc"], &profiles);
        assert!(vaapi.hevc.hardware.is_some() && vaapi.hevc.hardware_10bit.is_none());
        assert!(vaapi.av1.hardware.is_none() && vaapi.h264.hardware_10bit.is_none());
        let mut main10 = profiles.clone();
        main10.push("VAProfileHEVCMain10".into());
        assert!(from_hw_probe("vaapi", &["h264", "hevc"], &main10).hevc.hardware_10bit.is_some());
        let mf = from_hw_probe("mediafoundation", &["h264", "hevc", "av1"], &[]);
        assert!(mf.av1.hardware_10bit.is_some() && mf.hevc.hardware_10bit.is_some());

        let sw = engine_software(&["h264", "hevc", "av1"], &["hevc", "av1"], MaxPicture::ANY);
        let p = Probed { os: vaapi, engine_software: sw };
        let on = effective(p, true);
        assert!(on.hevc.hardware.is_some() && on.av1.software_10bit.is_some() && on.h264.software_10bit.is_none());
        let off = effective(p, false);
        assert!(off.hevc.hardware.is_none() && off.hevc.software.is_some());
    }

    #[test]
    fn capped_limits_software_sizes() {
        assert_eq!(capped(MaxPicture::ANY, ANDROID_SOFTWARE_MAX), ANDROID_SOFTWARE_MAX);
        assert_eq!(capped(MaxPicture::new(4096, 2304), ANDROID_SOFTWARE_MAX), MaxPicture::new(1920, 1088));
        assert_eq!(capped(MaxPicture::new(1280, 720), ANDROID_SOFTWARE_MAX), MaxPicture::new(1280, 720));
    }
}
