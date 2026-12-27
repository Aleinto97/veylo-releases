//! HDR output on a desktop that can show it: the decision, the HDR10
//! metadata units and the SDR white level.
//!
//! Used by the Windows presenter ([`super::d3d11`]); kept free of OS types
//! so the rules are tested on every host.

use crate::{HdrMetadata, TransferFunction};

/// `VEYLO_HDR`: `auto` (HDR when the stream and the display are), or `off`
/// (always tone-map to SDR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrPref {
    #[default]
    Auto,
    Off,
}

impl HdrPref {
    /// `"auto"` or `"off"` (case and blanks ignored; `0`, `no`, `false`,
    /// `sdr` also mean off).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" | "on" | "1" => Some(Self::Auto),
            "off" | "0" | "no" | "false" | "sdr" => Some(Self::Off),
            _ => None,
        }
    }

    /// The app's "HDR output" setting (`on`), unless `VEYLO_HDR=off`
    /// (`env`) turns HDR off anyway.
    pub fn with_setting(env: Self, on: bool) -> Self {
        if on {
            env
        } else {
            Self::Off
        }
    }

    /// From `VEYLO_HDR` (unset or unreadable: `Auto`).
    pub fn from_env() -> Self {
        std::env::var("VEYLO_HDR")
            .ok()
            .and_then(|v| Self::parse(&v))
            .unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

/// What the display under the window reports right now.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DisplayHdr {
    /// The system's HDR mode is on for it (its colour space is ST 2084 /
    /// BT.2020).
    pub hdr: bool,
    /// Its peak luminance in nits (0 when it does not say).
    pub peak_nits: f32,
    /// Where SDR white sits in HDR mode, in nits (0 when unknown).
    pub sdr_white_nits: f32,
}

/// Why an HDR stream is tone-mapped to SDR instead of shown as HDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrDeclined {
    /// Nothing to do: the stream is SDR.
    StreamIsSdr,
    /// The "HDR output" setting is off (or `VEYLO_HDR=off`).
    PreferenceOff,
    /// The picture is drawn inside the interface's own (SDR) surface.
    NoVideoLayer,
    /// The display under the window could not be found.
    DisplayUnknown,
    /// The display is not in HDR mode.
    DisplayNotHdr,
    /// The swap chain refused the HDR10 format or colour space.
    SurfaceRefused,
}

impl HdrDeclined {
    /// Short English reason for the stats and the logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamIsSdr => "SDR stream",
            Self::PreferenceOff => "HDR output off",
            Self::NoVideoLayer => "no video layer under the interface",
            Self::DisplayUnknown => "display not found",
            Self::DisplayNotHdr => "display not in HDR",
            Self::SurfaceRefused => "HDR10 surface refused",
        }
    }
}

/// How a picture goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrOutput {
    /// HDR10: ST 2084 / BT.2020 with the stream's static metadata (HLG is
    /// converted to it).
    Hdr10,
    /// SDR (HDR streams tone-mapped), and why.
    Sdr(HdrDeclined),
}

impl HdrOutput {
    pub fn is_hdr(self) -> bool {
        self == Self::Hdr10
    }

    /// `"HDR10"`, `"SDR"` or `"tone-mapped (reason)"`.
    pub fn describe(self) -> String {
        match self {
            Self::Hdr10 => "HDR10".into(),
            Self::Sdr(HdrDeclined::StreamIsSdr) => "SDR".into(),
            Self::Sdr(why) => format!("tone-mapped ({})", why.as_str()),
        }
    }
}

/// HDR10 output needs all of: an HDR stream (PQ or HLG), the preference,
/// a surface of the picture's own (`video_layer`) and a display in HDR
/// mode. The first missing one is the reason given.
pub fn decide(
    transfer: TransferFunction,
    display: Option<DisplayHdr>,
    pref: HdrPref,
    video_layer: bool,
) -> HdrOutput {
    if transfer == TransferFunction::Sdr {
        return HdrOutput::Sdr(HdrDeclined::StreamIsSdr);
    }
    if pref == HdrPref::Off {
        return HdrOutput::Sdr(HdrDeclined::PreferenceOff);
    }
    if !video_layer {
        return HdrOutput::Sdr(HdrDeclined::NoVideoLayer);
    }
    match display {
        None => HdrOutput::Sdr(HdrDeclined::DisplayUnknown),
        Some(d) if !d.hdr => HdrOutput::Sdr(HdrDeclined::DisplayNotHdr),
        Some(_) => HdrOutput::Hdr10,
    }
}

/// HDR10 static metadata in the units of the CTA-861.3 infoframe, as DXGI
/// (`DXGI_HDR_METADATA_HDR10`) hands it to the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hdr10Units {
    /// Chromaticities in 0.00002 steps: red, green, blue, white (x, y).
    pub red: [u16; 2],
    pub green: [u16; 2],
    pub blue: [u16; 2],
    pub white: [u16; 2],
    /// Mastering display maximum, whole nits.
    pub max_mastering: u32,
    /// Mastering display minimum, 0.0001 nits.
    pub min_mastering: u32,
    /// MaxCLL, nits.
    pub max_cll: u16,
    /// MaxFALL, nits.
    pub max_fall: u16,
}

/// The metadata for a picture with `m` and a source peak of `peak` nits
/// (as Chromium and libplacebo fill it). The primaries are BT.2020's with
/// a D65 white: the surface's, which is what the samples are encoded in.
/// Without mastering luminance the source peak and a 0.005-nit black
/// stand in; values out of range clamp and NaN reads as 0.
pub fn hdr10_units(m: &HdrMetadata, peak: f32) -> Hdr10Units {
    let to_u16 = |v: Option<u32>| v.map_or(0, |v| v.min(u32::from(u16::MAX)) as u16);
    let cta = |xy: [f32; 2]| {
        [
            crate::chromaticity_cta861(xy[0]),
            crate::chromaticity_cta861(xy[1]),
        ]
    };
    // BT.2020 primaries and D65 when the stream names no mastering display.
    let [red, green, blue] = m
        .mastering_primaries
        .map_or([[35400, 14600], [8500, 39850], [6550, 2300]], |p| {
            p.map(cta)
        });
    Hdr10Units {
        red,
        green,
        blue,
        white: m.mastering_white_point.map_or([15635, 16450], cta),
        // NaN casts to 0.
        max_mastering: m
            .mastering_max_luminance
            .unwrap_or(peak)
            .clamp(0.0, 10000.0)
            .round() as u32,
        min_mastering: (m.mastering_min_luminance.unwrap_or(0.005).clamp(0.0, 100.0) * 10000.0)
            .round() as u32,
        max_cll: to_u16(m.max_cll),
        max_fall: to_u16(m.max_fall),
    }
}

/// The brightest light an HDR10 surface asks of its display, in nits: the
/// film's own, or the display's where that is less (0 or nonsense: not
/// known, and nothing is held back). Windows advises to bring the picture
/// into the range the display reports: what it says of its metadata may not
/// reach the display, and many just cut off what is too bright.
pub fn hdr_target_nits(source_peak: f32, display_peak: f32) -> f32 {
    if display_peak.is_finite() && (MIN_HDR_PEAK_NITS..source_peak).contains(&display_peak) {
        display_peak
    } else {
        source_peak
    }
}

/// No HDR display has less, whatever it reports.
const MIN_HDR_PEAK_NITS: f32 = 100.0;

/// What a picture says of itself once it has been brought down to `peak`
/// nits.
pub fn brought_down(m: &HdrMetadata, peak: f32) -> HdrMetadata {
    let most = peak.round().max(1.0) as u32;
    HdrMetadata {
        max_cll: m.max_cll.map(|v| v.min(most)),
        max_fall: m.max_fall.map(|v| v.min(most)),
        mastering_max_luminance: m.mastering_max_luminance.map(|v| v.min(peak)),
        ..*m
    }
}

/// scRGB's white: `DISPLAYCONFIG_SDR_WHITE_LEVEL::SDRWhiteLevel` is in
/// thousandths of it.
pub const SCRGB_WHITE_NITS: f32 = 80.0;

/// Lowest and highest SDR white the Windows slider can ask for, with
/// margin: readings outside are not believed.
const SDR_WHITE_RANGE: std::ops::RangeInclusive<f32> = 40.0..=1000.0;

/// Nits of SDR white from Windows' raw `SDRWhiteLevel` (1000 is 80 nits,
/// the slider's lowest; 6000 is 480). `None` for a value no slider
/// position gives (0, garbage): the caller keeps its default.
pub fn sdr_white_nits(raw: u32) -> Option<f32> {
    let nits = raw as f32 / 1000.0 * SCRGB_WHITE_NITS;
    SDR_WHITE_RANGE.contains(&nits).then_some(nits)
}

/// The linear factor that puts an SDR picture (1.0 = SDR white) at
/// `sdr_white` nits in a light-linear HDR signal whose 1.0 is `unit_nits`
/// (80 for scRGB, 10 000 for the ST 2084 curve's input). Unknown or
/// unbelievable white levels fall back to `default_nits`.
pub fn sdr_white_scale(sdr_white: f32, default_nits: f32, unit_nits: f32) -> f32 {
    let white = if sdr_white.is_finite() && SDR_WHITE_RANGE.contains(&sdr_white) {
        sdr_white
    } else {
        default_nits
    };
    white / unit_nits.max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR_DISPLAY: DisplayHdr = DisplayHdr {
        hdr: true,
        peak_nits: 1000.0,
        sdr_white_nits: 240.0,
    };
    const SDR_DISPLAY: DisplayHdr = DisplayHdr {
        hdr: false,
        peak_nits: 270.0,
        sdr_white_nits: 0.0,
    };

    #[test]
    fn hdr10_needs_stream_display_preference_and_a_layer() {
        use HdrDeclined::*;
        use TransferFunction::{Hlg, Pq, Sdr};
        // Every combination of display state x stream transfer x
        // preference x layer, with the one expected answer.
        for transfer in [Sdr, Pq, Hlg] {
            for display in [None, Some(SDR_DISPLAY), Some(HDR_DISPLAY)] {
                for pref in [HdrPref::Auto, HdrPref::Off] {
                    for layer in [false, true] {
                        let expect = if transfer == Sdr {
                            HdrOutput::Sdr(StreamIsSdr)
                        } else if pref == HdrPref::Off {
                            HdrOutput::Sdr(PreferenceOff)
                        } else if !layer {
                            HdrOutput::Sdr(NoVideoLayer)
                        } else if display.is_none() {
                            HdrOutput::Sdr(DisplayUnknown)
                        } else if display == Some(SDR_DISPLAY) {
                            HdrOutput::Sdr(DisplayNotHdr)
                        } else {
                            HdrOutput::Hdr10
                        };
                        assert_eq!(
                            decide(transfer, display, pref, layer),
                            expect,
                            "{transfer:?} {display:?} {pref:?} layer={layer}"
                        );
                    }
                }
            }
        }
        // PQ and HLG both go out as HDR10 on an HDR display.
        assert!(decide(Pq, Some(HDR_DISPLAY), HdrPref::Auto, true).is_hdr());
        assert!(decide(Hlg, Some(HDR_DISPLAY), HdrPref::Auto, true).is_hdr());
        // An SDR stream never switches the display's surface to HDR.
        assert!(!decide(Sdr, Some(HDR_DISPLAY), HdrPref::Auto, true).is_hdr());
    }

    #[test]
    fn the_reason_reads_well() {
        assert_eq!(HdrOutput::Hdr10.describe(), "HDR10");
        assert_eq!(HdrOutput::Sdr(HdrDeclined::StreamIsSdr).describe(), "SDR");
        assert_eq!(
            HdrOutput::Sdr(HdrDeclined::DisplayNotHdr).describe(),
            "tone-mapped (display not in HDR)"
        );
        assert_eq!(
            HdrOutput::Sdr(HdrDeclined::PreferenceOff).describe(),
            "tone-mapped (HDR output off)"
        );
    }

    #[test]
    fn the_setting_and_the_variable_both_turn_hdr_off() {
        assert_eq!(HdrPref::with_setting(HdrPref::Auto, true), HdrPref::Auto);
        assert_eq!(HdrPref::with_setting(HdrPref::Auto, false), HdrPref::Off);
        assert_eq!(HdrPref::with_setting(HdrPref::Off, true), HdrPref::Off);
        assert_eq!(HdrPref::with_setting(HdrPref::Off, false), HdrPref::Off);
    }

    #[test]
    fn preference_parses() {
        assert_eq!(HdrPref::parse(" Auto "), Some(HdrPref::Auto));
        assert_eq!(HdrPref::parse("off"), Some(HdrPref::Off));
        assert_eq!(HdrPref::parse("0"), Some(HdrPref::Off));
        assert_eq!(HdrPref::parse("sideways"), None);
        for p in [HdrPref::Auto, HdrPref::Off] {
            assert_eq!(HdrPref::parse(p.as_str()), Some(p));
        }
    }

    #[test]
    fn a_film_is_brought_into_the_range_of_the_display() {
        assert_eq!(hdr_target_nits(1000.0, 400.0), 400.0);
        // Bright enough for all of it: nothing to do.
        assert_eq!(hdr_target_nits(1000.0, 1500.0), 1000.0);
        assert_eq!(hdr_target_nits(1000.0, 1000.0), 1000.0);
        // Not known, or no display's.
        for bad in [0.0, 3.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(hdr_target_nits(1000.0, bad), 1000.0, "{bad}");
        }
        let film = HdrMetadata {
            max_cll: Some(3200),
            max_fall: Some(180),
            mastering_max_luminance: Some(4000.0),
            mastering_min_luminance: Some(0.005),
            ..HdrMetadata::default()
        };
        let told = hdr10_units(&brought_down(&film, 600.0), 600.0);
        assert_eq!(
            (told.max_mastering, told.max_cll, told.max_fall),
            (600, 600, 180)
        );
        assert_eq!(told.min_mastering, 50);
        // A film that says nothing is not announced as one of 10,000 nits.
        let bare = HdrMetadata::default();
        let peak = crate::render::unmeasured_peak_nits(TransferFunction::Pq, &bare, None);
        assert_eq!(
            hdr10_units(&brought_down(&bare, peak), peak).max_mastering,
            1000
        );
    }

    #[test]
    fn metadata_uses_the_infoframe_units() {
        let m = HdrMetadata {
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_max_luminance: Some(1000.0),
            mastering_min_luminance: Some(0.005),
            ..HdrMetadata::default()
        };
        let md = hdr10_units(&m, 1000.0);
        // Whole nits: 1000, not 10,000,000 (which read as a 10,000-nit
        // master and made displays tone-map everything far too dark).
        assert_eq!(md.max_mastering, 1000);
        // 0.0001 nits.
        assert_eq!(md.min_mastering, 50);
        assert_eq!((md.max_cll, md.max_fall), (1000, 400));
        // BT.2020 primaries and D65 in 0.00002 steps.
        assert_eq!(md.red, [35400, 14600]); // 0.708, 0.292
        assert_eq!(md.green, [8500, 39850]); // 0.170, 0.797
        assert_eq!(md.blue, [6550, 2300]); // 0.131, 0.046
        assert_eq!(md.white, [15635, 16450]); // 0.3127, 0.3290
                                              // Rounded, not truncated: 0.0045 * 10000 is 44.999996 in f32.
        let m45 = HdrMetadata {
            mastering_min_luminance: Some(0.0045),
            ..m
        };
        assert_eq!(hdr10_units(&m45, 1000.0).min_mastering, 45);

        // No mastering metadata (HLG, bare PQ): the source peak and a
        // 0.005-nit black; unknown light levels stay 0 ("not given").
        let md = hdr10_units(&HdrMetadata::default(), 4000.4);
        assert_eq!((md.max_mastering, md.min_mastering), (4000, 50));
        assert_eq!((md.max_cll, md.max_fall), (0, 0));

        // Out of range and garbage clamp.
        let m = HdrMetadata {
            max_cll: Some(70_000),
            max_fall: None,
            mastering_max_luminance: Some(20_000.0),
            mastering_min_luminance: Some(0.0001),
            ..HdrMetadata::default()
        };
        let md = hdr10_units(&m, 1000.0);
        assert_eq!((md.max_mastering, md.min_mastering), (10_000, 1));
        assert_eq!(md.max_cll, u16::MAX);
        // Unknown mastering display: BT.2020 primaries and D65.
        assert_eq!((md.red, md.white), ([35400, 14600], [15635, 16450]));
        // A P3-D65 master keeps its own primaries (0.00002 units).
        let p3 = HdrMetadata {
            mastering_primaries: Some([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]]),
            mastering_white_point: Some([0.3127, 0.329]),
            ..HdrMetadata::default()
        };
        let md = hdr10_units(&p3, 1000.0);
        assert_eq!(
            (md.red, md.green, md.blue),
            ([34000, 16000], [13250, 34500], [7500, 3000])
        );
        assert_eq!(md.white, [15635, 16450]);
        let m = HdrMetadata {
            mastering_max_luminance: Some(f32::NAN),
            mastering_min_luminance: Some(-1.0),
            ..HdrMetadata::default()
        };
        let md = hdr10_units(&m, 1000.0);
        assert_eq!((md.max_mastering, md.min_mastering), (0, 0));
    }

    #[test]
    fn sdr_white_follows_the_windows_slider() {
        // The slider's ends and the default of a fresh HDR desktop.
        assert_eq!(sdr_white_nits(1000), Some(80.0));
        assert_eq!(sdr_white_nits(3000), Some(240.0));
        assert_eq!(sdr_white_nits(6000), Some(480.0));
        // Not slider positions.
        assert_eq!(sdr_white_nits(0), None);
        assert_eq!(sdr_white_nits(u32::MAX), None);

        // scRGB: 240-nit white is 3.0; ST 2084 input: 240 / 10000.
        assert!((sdr_white_scale(240.0, 203.0, 80.0) - 3.0).abs() < 1e-6);
        assert!((sdr_white_scale(240.0, 203.0, 10_000.0) - 0.024).abs() < 1e-7);
        // Unknown, garbage: the default.
        for bad in [0.0, -5.0, f32::NAN, f32::INFINITY, 5000.0] {
            assert!((sdr_white_scale(bad, 203.0, 80.0) - 203.0 / 80.0).abs() < 1e-6);
        }
        // A zero unit cannot divide.
        assert!(sdr_white_scale(240.0, 203.0, 0.0).is_finite());
    }
}
