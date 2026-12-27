//! Video output through a macOS system video layer, the parts that need no
//! FFI: which pictures go to the layer and which the GPU renderer draws,
//! when the output is HDR, what the pixel buffers are tagged with, where
//! the layer sits in the window, and the bookkeeping of the pixel buffers
//! that are alive.
//!
//! On macOS VideoToolbox decodes into IOSurface-backed `CVPixelBuffer`s. In
//! layer mode the decoder hands the engine [`crate::ZeroCopyFrame`]s whose
//! `dmabuf.pixel_buffer` is that buffer, retained, and the host enqueues it
//! on an `AVSampleBufferDisplayLayer` under its (transparent) UI: no
//! `CVPixelBufferLockBaseAddress`, no copy, and the system's own colour
//! management, which shows PQ and HLG pictures as HDR (EDR) on a screen with
//! headroom. Whatever the layer cannot take ([`decide`]) is copied out of
//! the buffer and drawn by the GPU renderer as before, picture by picture,
//! in the same session.
//!
//! Everything here compiles and is tested on every host; the FFI is in
//! `hwdec/pixel_buffer_macos.rs` and `render/video_layer_macos.rs` (macOS).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::hwdec::direct_output::VideoOutputPref;
use crate::{ColorSpace, FitMode, HdrMetadata, TransferFunction};

// ---------------------------------------------------------------------------
// Preferences
// ---------------------------------------------------------------------------

/// Whether HDR pictures may leave as HDR (the "HDR output" setting,
/// `VEYLO_HDR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrPref {
    /// HDR to a screen that shows it, tone-mapped otherwise.
    #[default]
    Auto,
    /// Always tone-mapped to SDR.
    Off,
}

impl HdrPref {
    /// `"auto"` or `"off"` (case and blanks ignored).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "on" | "" => Some(Self::Auto),
            "off" | "sdr" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

/// The video output in force: `VEYLO_VIDEO_OUTPUT` (`gpu` or `direct`) over
/// the app's setting; `auto`, nothing or nonsense leaves the setting.
pub fn effective_output_pref(env: Option<&str>, setting: VideoOutputPref) -> VideoOutputPref {
    env.and_then(VideoOutputPref::parse)
        .filter(|p| *p != VideoOutputPref::Auto)
        .unwrap_or(setting)
}

/// The HDR preference in force: `VEYLO_HDR=off` switches HDR output off
/// whatever the setting says; anything else leaves the setting (`hdr_on`).
pub fn effective_hdr_pref(env: Option<&str>, hdr_on: bool) -> HdrPref {
    match env.and_then(HdrPref::parse) {
        Some(HdrPref::Off) => HdrPref::Off,
        _ if hdr_on => HdrPref::Auto,
        _ => HdrPref::Off,
    }
}

// ---------------------------------------------------------------------------
// The screen
// ---------------------------------------------------------------------------

/// The most headroom taken at face value (an XDR display reports 16).
const MAX_HEADROOM: f32 = 64.0;

/// How far above SDR white the window's screen can go, as multiples of it
/// (`NSScreen`'s extended dynamic range component values; 1 is SDR).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenHeadroom {
    /// The most the screen can reach
    /// (`maximumPotentialExtendedDynamicRangeColorComponentValue`).
    pub potential: f32,
    /// What it gives right now, which follows the brightness setting and
    /// what is on screen (`maximumExtendedDynamicRangeColorComponentValue`).
    pub current: f32,
}

impl Default for ScreenHeadroom {
    fn default() -> Self {
        Self::SDR
    }
}

impl ScreenHeadroom {
    /// A screen without HDR (also: no screen known).
    pub const SDR: Self = Self {
        potential: 1.0,
        current: 1.0,
    };

    /// From the values AppKit reports; nonsense reads as SDR.
    pub fn new(potential: f64, current: f64) -> Self {
        let sane = |v: f64| {
            if v.is_finite() {
                (v as f32).clamp(1.0, MAX_HEADROOM)
            } else {
                1.0
            }
        };
        Self {
            potential: sane(potential),
            current: sane(current),
        }
    }

    /// Whether the screen can show HDR. The potential value decides: the
    /// current one stays at 1 until something HDR is on screen.
    pub fn shows_hdr(self) -> bool {
        self.potential.is_finite() && self.potential > 1.0 + 1e-3
    }
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// What [`decide`] looks at for one picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputInputs {
    pub pref: VideoOutputPref,
    pub hdr_pref: HdrPref,
    /// Why no layer can be had at all (the OpenGL renderer draws the
    /// window, the layer could not be made); `None` when one is attached.
    pub layer_unavailable: Option<&'static str>,
    /// The layer reported a failure in this session.
    pub layer_failed: bool,
    pub screen: ScreenHeadroom,
    pub transfer: TransferFunction,
    pub color_space: ColorSpace,
    /// The picture is rotated (the GPU renderer turns it).
    pub rotated: bool,
    /// The picture settings need the GPU renderer
    /// ([`crate::hwdec::direct_output::needs_gl`]).
    pub gpu_processing: bool,
    /// The picture is a decoder pixel buffer (else a CPU picture, which
    /// costs one copy into a pixel buffer to reach the layer).
    pub hardware_buffer: bool,
}

impl Default for OutputInputs {
    fn default() -> Self {
        Self {
            pref: VideoOutputPref::Auto,
            hdr_pref: HdrPref::Auto,
            layer_unavailable: None,
            layer_failed: false,
            screen: ScreenHeadroom::SDR,
            transfer: TransferFunction::Sdr,
            color_space: ColorSpace::Bt709,
            rotated: false,
            gpu_processing: false,
            hardware_buffer: true,
        }
    }
}

/// What the viewer gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputPicture {
    /// An SDR stream.
    Sdr,
    /// An HDR stream shown as HDR (EDR).
    Hdr,
    /// An HDR stream on the layer of a screen without headroom: the system
    /// tone-maps it.
    SystemToneMapped,
    /// An HDR stream tone-mapped by the GPU renderer.
    GpuToneMapped,
}

/// Where one picture goes, and why not somewhere better.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputDecision {
    /// The system video layer shows it (else the GPU renderer draws it).
    pub layer: bool,
    pub picture: OutputPicture,
    /// Why the better path was declined: the layer, or HDR for an HDR
    /// stream. `None` when nothing better exists.
    pub declined: Option<&'static str>,
}

impl OutputDecision {
    /// The picture reaches the screen without a copy.
    pub fn zero_copy(&self, hardware_buffer: bool) -> bool {
        self.layer && hardware_buffer
    }

    /// The output is HDR.
    pub fn hdr(&self) -> bool {
        self.picture == OutputPicture::Hdr
    }
}

pub const DECLINED_OUTPUT_GPU: &str = "video output set to GPU";
pub const DECLINED_LAYER_FAILED: &str = "the system video layer failed";
pub const DECLINED_DOLBY_VISION: &str = "Dolby Vision Profile 5 needs the IPT shader";
pub const DECLINED_ROTATED: &str = "a rotated picture is drawn by the GPU";
pub const DECLINED_HDR_OFF: &str = "HDR output is switched off";
pub const DECLINED_NO_HEADROOM: &str = "the screen has no HDR headroom";
pub const DECLINED_PICTURE_SETTINGS: &str = "picture settings need the GPU";
pub const DECLINED_SOFTWARE_SDR: &str = "software-decoded SDR pictures are drawn by the GPU";

/// The layer or the GPU renderer for one picture. The layer takes decoder
/// pixel buffers as they are (zero-copy) and HDR pictures for a screen with
/// headroom (HDR output); the GPU renderer keeps what only it does: Dolby
/// Vision Profile 5, rotation, picture settings off neutral, and tone
/// mapping an HDR picture for a screen without headroom or with HDR output
/// switched off. With "Direct" chosen the layer also takes pictures it
/// gains nothing for (software-decoded SDR) and HDR for a screen without
/// headroom, which the system then tone-maps.
pub fn decide(i: &OutputInputs) -> OutputDecision {
    let hdr_stream = i.transfer != TransferFunction::Sdr;
    let gpu = |reason: &'static str| OutputDecision {
        layer: false,
        picture: if hdr_stream {
            OutputPicture::GpuToneMapped
        } else {
            OutputPicture::Sdr
        },
        declined: Some(reason),
    };
    if let Some(why) = i.layer_unavailable {
        return gpu(why);
    }
    if i.pref == VideoOutputPref::Gpu {
        return gpu(DECLINED_OUTPUT_GPU);
    }
    if i.layer_failed {
        return gpu(DECLINED_LAYER_FAILED);
    }
    if i.color_space == ColorSpace::DolbyVisionIpt {
        return gpu(DECLINED_DOLBY_VISION);
    }
    if i.rotated {
        return gpu(DECLINED_ROTATED);
    }
    if hdr_stream && i.hdr_pref == HdrPref::Off {
        // The layer cannot be told to stay SDR on an HDR screen.
        return gpu(DECLINED_HDR_OFF);
    }
    let headroom = i.screen.shows_hdr();
    if i.pref == VideoOutputPref::Direct {
        return OutputDecision {
            layer: true,
            picture: match (hdr_stream, headroom) {
                (false, _) => OutputPicture::Sdr,
                (true, true) => OutputPicture::Hdr,
                (true, false) => OutputPicture::SystemToneMapped,
            },
            declined: (hdr_stream && !headroom).then_some(DECLINED_NO_HEADROOM),
        };
    }
    if i.gpu_processing {
        return gpu(DECLINED_PICTURE_SETTINGS);
    }
    if hdr_stream && !headroom {
        return gpu(DECLINED_NO_HEADROOM);
    }
    if !hdr_stream && !i.hardware_buffer {
        return gpu(DECLINED_SOFTWARE_SDR);
    }
    OutputDecision {
        layer: true,
        picture: if hdr_stream {
            OutputPicture::Hdr
        } else {
            OutputPicture::Sdr
        },
        declined: None,
    }
}

/// `"PQ"`, `"HLG"` or `"SDR"`.
fn transfer_word(t: TransferFunction) -> &'static str {
    match t {
        TransferFunction::Sdr => "SDR",
        TransferFunction::Pq => "PQ",
        TransferFunction::Hlg => "HLG",
    }
}

/// One line saying what a picture's output is: the path, zero-copy or
/// copied, HDR or tone-mapped, and why the better path was declined. Fixed
/// words and numbers only (it is logged at the start of playback and shown
/// in the stats HUD).
pub fn describe(
    d: &OutputDecision,
    hardware_buffer: bool,
    transfer: TransferFunction,
    screen: ScreenHeadroom,
) -> String {
    let path = if d.layer {
        "system video layer"
    } else {
        "GPU renderer"
    };
    let copy = if d.zero_copy(hardware_buffer) {
        "zero-copy"
    } else {
        "copied"
    };
    let word = transfer_word(transfer);
    let picture = match d.picture {
        OutputPicture::Sdr => "SDR".to_owned(),
        OutputPicture::Hdr => format!(
            "HDR ({word}, screen headroom {:.1}x, now {:.1}x)",
            screen.potential, screen.current
        ),
        OutputPicture::SystemToneMapped => format!("HDR ({word}) tone-mapped by the system"),
        OutputPicture::GpuToneMapped => format!("HDR ({word}) tone-mapped by the GPU"),
    };
    match d.declined {
        Some(why) => format!("{path}, {copy}, {picture}; declined: {why}"),
        None => format!("{path}, {copy}, {picture}"),
    }
}

// ---------------------------------------------------------------------------
// What a pixel buffer is tagged with
// ---------------------------------------------------------------------------

/// `kCVImageBufferColorPrimaries_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimariesTag {
    /// `ITU_R_709_2`.
    Bt709,
    /// `ITU_R_2020`.
    Bt2020,
}

/// `kCVImageBufferTransferFunction_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTag {
    /// `sRGB`, for all SDR: the picture's numbers shown as the interface's
    /// are. `ITU_R_709_2` is shown with a gamma near 1.96, lighter than any
    /// television, and lighter than the same picture drawn by the GPU.
    Srgb,
    /// `SMPTE_ST_2084_PQ`.
    Pq,
    /// `ITU_R_2100_HLG`.
    Hlg,
}

/// `kCVImageBufferYCbCrMatrix_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixTag {
    /// `ITU_R_709_2`.
    Bt709,
    /// `ITU_R_601_4`.
    Bt601,
    /// `ITU_R_2020`.
    Bt2020,
}

/// The colour attachments of one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorTags {
    pub primaries: PrimariesTag,
    pub transfer: TransferTag,
    pub matrix: MatrixTag,
}

/// The attachments that say what a picture's samples mean, so the system
/// converts them for the screen (it guesses for untagged buffers). BT.601
/// is its matrix with BT.709 primaries: that is how the GPU renderers draw
/// standard definition (and what browsers do), and the player often only
/// guesses BT.601 from the picture's size. `None` for Dolby Vision Profile
/// 5, whose IPT-PQ-c2 samples no attachment describes.
pub fn color_tags(space: ColorSpace, transfer: TransferFunction) -> Option<ColorTags> {
    let (primaries, matrix) = match space {
        ColorSpace::Bt709 => (PrimariesTag::Bt709, MatrixTag::Bt709),
        ColorSpace::Bt601 => (PrimariesTag::Bt709, MatrixTag::Bt601),
        ColorSpace::Bt2020 => (PrimariesTag::Bt2020, MatrixTag::Bt2020),
        ColorSpace::DolbyVisionIpt => return None,
    };
    let transfer = match transfer {
        TransferFunction::Sdr => TransferTag::Srgb,
        TransferFunction::Pq => TransferTag::Pq,
        TransferFunction::Hlg => TransferTag::Hlg,
    };
    Some(ColorTags {
        primaries,
        transfer,
        matrix,
    })
}

/// Bytes of `kCVImageBufferMasteringDisplayColorVolumeKey`'s data.
pub const MASTERING_DISPLAY_BYTES: usize = 24;
/// Bytes of `kCVImageBufferContentLightLevelInfoKey`'s data.
pub const CONTENT_LIGHT_LEVEL_BYTES: usize = 4;

/// The brightest mastering display the payload can name, cd/m² (PQ's top).
const MAX_MASTERING_NITS: f32 = 10_000.0;
/// The black level used when a stream names its mastering peak but not its
/// black level, cd/m² (the usual value of HDR10 masters).
const DEFAULT_MASTERING_MIN_NITS: f32 = 0.005;

/// BT.2020 primaries and D65 white in the SEI's units of 0.00002, in its
/// order: green, blue, red, white point (x then y each).
const BT2020_D65_CHROMATICITIES: [u16; 8] = [8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450];

/// The mastering display colour volume as CoreVideo wants it: the payload
/// of the HEVC SEI message (D.2.28), big-endian: three primaries and the
/// white point as `u16` pairs in units of 0.00002, then the maximum and
/// minimum luminance as `u32` in units of 0.0001 cd/m².
///
/// The chromaticities are the stream's own (most films are mastered on a P3
/// display); BT.2020 and D65, the container's, where it names none. `None`
/// without a usable peak: no attachment is better than an invented one.
pub fn mastering_display_payload(meta: &HdrMetadata) -> Option<[u8; MASTERING_DISPLAY_BYTES]> {
    let max = meta
        .mastering_max_luminance
        .filter(|v| v.is_finite() && *v > 0.0)?
        .min(MAX_MASTERING_NITS);
    let min = meta
        .mastering_min_luminance
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(DEFAULT_MASTERING_MIN_NITS);
    let max_units = ((f64::from(max) * 10_000.0).round() as u32).max(1);
    // Below the peak whatever the stream says.
    let min_units = ((f64::from(min) * 10_000.0).round() as u32).min(max_units - 1);
    let mut chromaticities = BT2020_D65_CHROMATICITIES;
    let named = meta
        .mastering_primaries
        .map(|[red, green, blue]| [green, blue, red]);
    let points = named
        .into_iter()
        .flatten()
        .chain(meta.mastering_white_point);
    let at = if named.is_some() { 0 } else { 6 };
    for (i, v) in points.flatten().enumerate() {
        chromaticities[at + i] = crate::chromaticity_cta861(v);
    }
    let mut out = [0u8; MASTERING_DISPLAY_BYTES];
    for (i, v) in chromaticities.iter().enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&v.to_be_bytes());
    }
    out[16..20].copy_from_slice(&max_units.to_be_bytes());
    out[20..24].copy_from_slice(&min_units.to_be_bytes());
    Some(out)
}

/// The content light level as CoreVideo wants it: the payload of the HEVC
/// SEI message (D.2.35), MaxCLL then MaxFALL as big-endian `u16` cd/m²
/// (0: not given). `None` when the stream gives neither.
pub fn content_light_level_payload(meta: &HdrMetadata) -> Option<[u8; CONTENT_LIGHT_LEVEL_BYTES]> {
    let level = |v: Option<u32>| v.unwrap_or(0).min(u32::from(u16::MAX)) as u16;
    let (cll, fall) = (level(meta.max_cll), level(meta.max_fall));
    if cll == 0 && fall == 0 {
        return None;
    }
    let mut out = [0u8; CONTENT_LIGHT_LEVEL_BYTES];
    out[..2].copy_from_slice(&cll.to_be_bytes());
    out[2..].copy_from_slice(&fall.to_be_bytes());
    Some(out)
}

// ---------------------------------------------------------------------------
// Where the layer sits
// ---------------------------------------------------------------------------

/// A rectangle in a view, origin at the top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LayerRect {
    /// The same rectangle measured from the bottom left of a view
    /// `view_height` high (AppKit's layer coordinates).
    pub fn from_bottom(self, view_height: f64) -> LayerRect {
        LayerRect {
            y: view_height - self.y - self.height,
            ..self
        }
    }

    /// Every unit scaled by `factor` (pixels to points).
    pub fn scaled(self, factor: f64) -> LayerRect {
        LayerRect {
            x: self.x * factor,
            y: self.y * factor,
            width: self.width * factor,
            height: self.height * factor,
        }
    }
}

/// Where a picture of display size `picture` (sample aspect ratio applied)
/// sits in a view of size `view`, for the layer's frame (the layer scales
/// its picture to it): centred, letterboxed for [`FitMode::Fit`], overflowing
/// the view for [`FitMode::Fill`] (the window clips it), the whole view for
/// [`FitMode::Stretch`]. `None` for an empty view or picture.
pub fn layer_rect(view: (f64, f64), picture: (u32, u32), fit: FitMode) -> Option<LayerRect> {
    let (vw, vh) = view;
    if !(vw.is_finite() && vh.is_finite() && vw >= 1.0 && vh >= 1.0) {
        return None;
    }
    if picture.0 == 0 || picture.1 == 0 {
        return None;
    }
    let aspect = f64::from(picture.0) / f64::from(picture.1);
    let wider = vw / vh > aspect;
    let (w, h) = match fit {
        FitMode::Stretch => (vw, vh),
        FitMode::Fit if wider => (vh * aspect, vh),
        FitMode::Fit => (vw, vw / aspect),
        FitMode::Fill if wider => (vw, vw / aspect),
        FitMode::Fill => (vh * aspect, vh),
    };
    Some(LayerRect {
        x: (vw - w) / 2.0,
        y: (vh - h) / 2.0,
        width: w,
        height: h,
    })
}

// ---------------------------------------------------------------------------
// Pixel buffers alive
// ---------------------------------------------------------------------------

/// Counts the retained pixel buffers the player holds outside the decoder:
/// every `PixelBufferImage` carries a [`BufferLease`], so a leak (a seek,
/// flush or format change that forgets one) shows as a count that never
/// comes back down.
#[derive(Debug, Default)]
pub struct BufferLedger {
    live: AtomicUsize,
    peak: AtomicUsize,
    total: AtomicU64,
}

/// A [`BufferLedger`]'s figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LedgerCounts {
    /// Buffers retained right now.
    pub live: usize,
    /// The most that were at once.
    pub peak: usize,
    /// Every buffer ever handed out.
    pub total: u64,
}

impl BufferLedger {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The process's ledger (the decoders' and the presenter's buffers).
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<BufferLedger>> = OnceLock::new();
        SHARED.get_or_init(BufferLedger::new).clone()
    }

    /// One more retained buffer, until the lease is dropped.
    pub fn lease(self: &Arc<Self>) -> BufferLease {
        let live = self.live.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak.fetch_max(live, Ordering::AcqRel);
        self.total.fetch_add(1, Ordering::Relaxed);
        BufferLease(Arc::clone(self))
    }

    pub fn counts(&self) -> LedgerCounts {
        LedgerCounts {
            live: self.live.load(Ordering::Acquire),
            peak: self.peak.load(Ordering::Acquire),
            total: self.total.load(Ordering::Relaxed),
        }
    }
}

/// One retained pixel buffer in a [`BufferLedger`].
#[derive(Debug)]
pub struct BufferLease(Arc<BufferLedger>);

impl Clone for BufferLease {
    /// Another reference to the same buffer is another retain.
    fn clone(&self) -> Self {
        self.0.lease()
    }
}

impl Drop for BufferLease {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The picture a layer shows, kept (and with it its pixel buffer) for as
/// long as it is on screen: until the next one replaces it or the layer is
/// emptied. Replaced pictures are handed back so their release happens
/// outside the caller's locks.
#[derive(Debug)]
pub struct OnScreen<T> {
    shown: Option<T>,
    presented: u64,
}

impl<T> Default for OnScreen<T> {
    fn default() -> Self {
        Self {
            shown: None,
            presented: 0,
        }
    }
}

impl<T> OnScreen<T> {
    /// `picture` is on screen now; the one it replaced.
    #[must_use = "drop the replaced picture outside the lock"]
    pub fn show(&mut self, picture: T) -> Option<T> {
        self.presented += 1;
        self.shown.replace(picture)
    }

    /// The layer was emptied (flush, a new session, another output path).
    #[must_use = "drop the picture outside the lock"]
    pub fn clear(&mut self) -> Option<T> {
        self.shown.take()
    }

    pub fn get(&self) -> Option<&T> {
        self.shown.as_ref()
    }

    /// Pictures shown since the start.
    pub fn presented(&self) -> u64 {
        self.presented
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XDR: ScreenHeadroom = ScreenHeadroom {
        potential: 16.0,
        current: 1.0,
    };

    fn inputs() -> OutputInputs {
        OutputInputs::default()
    }

    #[test]
    fn preferences_parse_and_the_environment_wins() {
        assert_eq!(HdrPref::parse(" Off "), Some(HdrPref::Off));
        assert_eq!(HdrPref::parse("auto"), Some(HdrPref::Auto));
        assert_eq!(HdrPref::parse("sideways"), None);
        for p in [HdrPref::Auto, HdrPref::Off] {
            assert_eq!(HdrPref::parse(p.as_str()), Some(p));
        }
        use VideoOutputPref::{Auto, Direct, Gpu};
        assert_eq!(effective_output_pref(None, Direct), Direct);
        assert_eq!(effective_output_pref(Some("gpu"), Direct), Gpu);
        assert_eq!(effective_output_pref(Some("direct"), Auto), Direct);
        // `auto` and nonsense leave the setting alone.
        assert_eq!(effective_output_pref(Some("auto"), Gpu), Gpu);
        assert_eq!(effective_output_pref(Some("sideways"), Gpu), Gpu);
        assert_eq!(effective_hdr_pref(None, true), HdrPref::Auto);
        assert_eq!(effective_hdr_pref(None, false), HdrPref::Off);
        assert_eq!(effective_hdr_pref(Some("off"), true), HdrPref::Off);
        // The environment can switch HDR off, not on against the setting.
        assert_eq!(effective_hdr_pref(Some("auto"), false), HdrPref::Off);
        assert_eq!(effective_hdr_pref(Some("nonsense"), true), HdrPref::Auto);
    }

    #[test]
    fn screen_headroom_is_sanitised() {
        assert!(!ScreenHeadroom::SDR.shows_hdr());
        assert!(XDR.shows_hdr());
        assert!(ScreenHeadroom::new(2.0, 1.0).shows_hdr());
        assert_eq!(
            ScreenHeadroom::new(f64::NAN, f64::INFINITY),
            ScreenHeadroom::SDR
        );
        assert_eq!(ScreenHeadroom::new(-3.0, 0.0), ScreenHeadroom::SDR);
        assert_eq!(ScreenHeadroom::new(1e9, 1e9).potential, MAX_HEADROOM);
        // The current value alone (1 until HDR is on screen) does not decide.
        assert!(!ScreenHeadroom::new(1.0, 4.0).shows_hdr());
    }

    /// The HDR decision: screen headroom x stream transfer x preference.
    #[test]
    fn hdr_goes_out_only_for_an_hdr_stream_on_a_screen_with_headroom() {
        use OutputPicture::{GpuToneMapped, Hdr, Sdr};
        let cases = [
            // (transfer, screen, hdr pref, picture, layer, declined)
            (
                TransferFunction::Sdr,
                ScreenHeadroom::SDR,
                HdrPref::Auto,
                Sdr,
                true,
                None,
            ),
            (TransferFunction::Sdr, XDR, HdrPref::Auto, Sdr, true, None),
            (TransferFunction::Sdr, XDR, HdrPref::Off, Sdr, true, None),
            (TransferFunction::Pq, XDR, HdrPref::Auto, Hdr, true, None),
            (TransferFunction::Hlg, XDR, HdrPref::Auto, Hdr, true, None),
            (
                TransferFunction::Pq,
                ScreenHeadroom::SDR,
                HdrPref::Auto,
                GpuToneMapped,
                false,
                Some(DECLINED_NO_HEADROOM),
            ),
            (
                TransferFunction::Hlg,
                ScreenHeadroom::SDR,
                HdrPref::Auto,
                GpuToneMapped,
                false,
                Some(DECLINED_NO_HEADROOM),
            ),
            (
                TransferFunction::Pq,
                XDR,
                HdrPref::Off,
                GpuToneMapped,
                false,
                Some(DECLINED_HDR_OFF),
            ),
            (
                TransferFunction::Hlg,
                ScreenHeadroom::SDR,
                HdrPref::Off,
                GpuToneMapped,
                false,
                Some(DECLINED_HDR_OFF),
            ),
        ];
        for (transfer, screen, hdr_pref, picture, layer, declined) in cases {
            let d = decide(&OutputInputs {
                transfer,
                screen,
                hdr_pref,
                color_space: if transfer == TransferFunction::Sdr {
                    ColorSpace::Bt709
                } else {
                    ColorSpace::Bt2020
                },
                ..inputs()
            });
            let what = format!("{transfer:?} {screen:?} {hdr_pref:?}");
            assert_eq!(d.picture, picture, "{what}");
            assert_eq!(d.layer, layer, "{what}");
            assert_eq!(d.declined, declined, "{what}");
            assert_eq!(d.hdr(), picture == Hdr, "{what}");
        }
    }

    #[test]
    fn the_gpu_keeps_what_only_it_does() {
        let hdr = OutputInputs {
            transfer: TransferFunction::Pq,
            color_space: ColorSpace::Bt2020,
            screen: XDR,
            ..inputs()
        };
        let declined = |i: OutputInputs| {
            let d = decide(&i);
            assert!(!d.layer);
            assert!(!d.zero_copy(i.hardware_buffer));
            d.declined.expect("a reason")
        };
        assert_eq!(
            declined(OutputInputs {
                layer_unavailable: Some("the OpenGL renderer draws the picture itself"),
                ..hdr
            }),
            "the OpenGL renderer draws the picture itself"
        );
        assert_eq!(
            declined(OutputInputs {
                pref: VideoOutputPref::Gpu,
                ..hdr
            }),
            DECLINED_OUTPUT_GPU
        );
        assert_eq!(
            declined(OutputInputs {
                layer_failed: true,
                pref: VideoOutputPref::Direct,
                ..hdr
            }),
            DECLINED_LAYER_FAILED
        );
        assert_eq!(
            declined(OutputInputs {
                color_space: ColorSpace::DolbyVisionIpt,
                pref: VideoOutputPref::Direct,
                ..hdr
            }),
            DECLINED_DOLBY_VISION
        );
        assert_eq!(
            declined(OutputInputs {
                rotated: true,
                ..inputs()
            }),
            DECLINED_ROTATED
        );
        assert_eq!(
            declined(OutputInputs {
                gpu_processing: true,
                ..hdr
            }),
            DECLINED_PICTURE_SETTINGS
        );
        assert_eq!(
            declined(OutputInputs {
                hardware_buffer: false,
                ..inputs()
            }),
            DECLINED_SOFTWARE_SDR
        );
        // An HDR picture off the layer is tone-mapped by the GPU.
        assert_eq!(
            decide(&OutputInputs {
                gpu_processing: true,
                ..hdr
            })
            .picture,
            OutputPicture::GpuToneMapped
        );
    }

    #[test]
    fn the_layer_takes_the_rest() {
        // A decoder buffer: zero-copy.
        let d = decide(&inputs());
        assert!(d.layer && d.zero_copy(true) && d.declined.is_none());
        // A software-decoded HDR picture still goes out as HDR, copied once.
        let sw_hdr = OutputInputs {
            transfer: TransferFunction::Hlg,
            color_space: ColorSpace::Bt2020,
            screen: XDR,
            hardware_buffer: false,
            ..inputs()
        };
        let d = decide(&sw_hdr);
        assert!(d.layer && d.hdr() && !d.zero_copy(false));
        // "Direct": picture settings are given up, software SDR goes to the
        // layer, and HDR without headroom is left to the system.
        let d = decide(&OutputInputs {
            pref: VideoOutputPref::Direct,
            gpu_processing: true,
            hardware_buffer: false,
            ..inputs()
        });
        assert!(d.layer && d.picture == OutputPicture::Sdr && d.declined.is_none());
        let d = decide(&OutputInputs {
            pref: VideoOutputPref::Direct,
            screen: ScreenHeadroom::SDR,
            ..sw_hdr
        });
        assert!(d.layer && !d.hdr());
        assert_eq!(d.picture, OutputPicture::SystemToneMapped);
        assert_eq!(d.declined, Some(DECLINED_NO_HEADROOM));
        // HDR switched off wins over "Direct".
        let d = decide(&OutputInputs {
            pref: VideoOutputPref::Direct,
            hdr_pref: HdrPref::Off,
            ..sw_hdr
        });
        assert!(!d.layer);
        assert_eq!(d.declined, Some(DECLINED_HDR_OFF));
    }

    #[test]
    fn descriptions_are_fixed_words() {
        let hdr = OutputInputs {
            transfer: TransferFunction::Pq,
            color_space: ColorSpace::Bt2020,
            screen: XDR,
            ..inputs()
        };
        assert_eq!(
            describe(
                &decide(&inputs()),
                true,
                TransferFunction::Sdr,
                ScreenHeadroom::SDR
            ),
            "system video layer, zero-copy, SDR"
        );
        assert_eq!(
            describe(&decide(&hdr), true, TransferFunction::Pq, XDR),
            "system video layer, zero-copy, HDR (PQ, screen headroom 16.0x, now 1.0x)"
        );
        assert_eq!(
            describe(&decide(&hdr), false, TransferFunction::Pq, XDR),
            "system video layer, copied, HDR (PQ, screen headroom 16.0x, now 1.0x)"
        );
        let sdr_screen = OutputInputs {
            screen: ScreenHeadroom::SDR,
            transfer: TransferFunction::Hlg,
            ..hdr
        };
        assert_eq!(
            describe(
                &decide(&sdr_screen),
                true,
                TransferFunction::Hlg,
                ScreenHeadroom::SDR
            ),
            "GPU renderer, copied, HDR (HLG) tone-mapped by the GPU; \
             declined: the screen has no HDR headroom"
        );
        assert_eq!(
            describe(
                &decide(&OutputInputs {
                    pref: VideoOutputPref::Direct,
                    ..sdr_screen
                }),
                true,
                TransferFunction::Hlg,
                ScreenHeadroom::SDR
            ),
            "system video layer, zero-copy, HDR (HLG) tone-mapped by the system; \
             declined: the screen has no HDR headroom"
        );
    }

    #[test]
    fn colour_tags_follow_the_stream() {
        let tags = |s, t| color_tags(s, t).unwrap();
        assert_eq!(
            tags(ColorSpace::Bt709, TransferFunction::Sdr),
            ColorTags {
                primaries: PrimariesTag::Bt709,
                transfer: TransferTag::Srgb,
                matrix: MatrixTag::Bt709,
            }
        );
        assert_eq!(
            tags(ColorSpace::Bt2020, TransferFunction::Pq),
            ColorTags {
                primaries: PrimariesTag::Bt2020,
                transfer: TransferTag::Pq,
                matrix: MatrixTag::Bt2020,
            }
        );
        assert_eq!(
            tags(ColorSpace::Bt2020, TransferFunction::Hlg).transfer,
            TransferTag::Hlg
        );
        // All SDR has the one curve.
        assert_eq!(
            tags(ColorSpace::Bt2020, TransferFunction::Sdr).transfer,
            TransferTag::Srgb
        );
        // BT.601 is a matrix here, as in the GPU renderers.
        let sd = tags(ColorSpace::Bt601, TransferFunction::Sdr);
        assert_eq!(
            (sd.primaries, sd.matrix),
            (PrimariesTag::Bt709, MatrixTag::Bt601)
        );
        assert_eq!(
            color_tags(ColorSpace::DolbyVisionIpt, TransferFunction::Pq),
            None
        );
    }

    #[test]
    fn mastering_display_becomes_the_sei_payload() {
        // x265's `G(8500,39850)B(6550,2300)R(35400,14600)WP(15635,16450)
        // L(10000000,50)`: BT.2020 primaries, 1000 nits, 0.005 nits.
        let meta = HdrMetadata {
            mastering_max_luminance: Some(1000.0),
            mastering_min_luminance: Some(0.005),
            ..HdrMetadata::default()
        };
        let p = mastering_display_payload(&meta).unwrap();
        let be16 = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
        let be32 = |i: usize| u32::from_be_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
        assert_eq!(
            [
                be16(0),
                be16(2),
                be16(4),
                be16(6),
                be16(8),
                be16(10),
                be16(12),
                be16(14)
            ],
            [8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450]
        );
        assert_eq!((be32(16), be32(20)), (10_000_000, 50));
        // The film's own display, as nearly every one names it: P3.
        let named = mastering_display_payload(&HdrMetadata {
            mastering_primaries: Some([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]]),
            ..meta
        })
        .unwrap();
        let be16 = |i: usize| u16::from_be_bytes([named[2 * i], named[2 * i + 1]]);
        assert_eq!(
            [0, 1, 2, 3, 4, 5, 6, 7].map(be16),
            [13250, 34500, 7500, 3000, 34000, 16000, 15635, 16450]
        );
        assert_eq!(named[16..], p[16..]);
        // No black level given: the usual one.
        let p = mastering_display_payload(&HdrMetadata {
            mastering_max_luminance: Some(4000.0),
            ..HdrMetadata::default()
        })
        .unwrap();
        assert_eq!(&p[16..20], &40_000_000u32.to_be_bytes());
        assert_eq!(&p[20..24], &50u32.to_be_bytes());
        // No peak, or nonsense: no attachment.
        assert_eq!(mastering_display_payload(&HdrMetadata::default()), None);
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                mastering_display_payload(&HdrMetadata {
                    mastering_max_luminance: Some(bad),
                    ..HdrMetadata::default()
                }),
                None,
                "{bad}"
            );
        }
        // Hostile values stay inside the fields: the peak at PQ's top, the
        // black level below the peak.
        let p = mastering_display_payload(&HdrMetadata {
            mastering_max_luminance: Some(1e30),
            mastering_min_luminance: Some(1e30),
            ..HdrMetadata::default()
        })
        .unwrap();
        assert_eq!(&p[16..20], &100_000_000u32.to_be_bytes());
        assert_eq!(&p[20..24], &99_999_999u32.to_be_bytes());
        let p = mastering_display_payload(&HdrMetadata {
            mastering_max_luminance: Some(1e-9),
            mastering_min_luminance: Some(f32::NAN),
            ..HdrMetadata::default()
        })
        .unwrap();
        assert_eq!(&p[16..20], &1u32.to_be_bytes());
        assert_eq!(&p[20..24], &0u32.to_be_bytes());
    }

    #[test]
    fn content_light_level_becomes_the_sei_payload() {
        let p = content_light_level_payload(&HdrMetadata {
            max_cll: Some(1000),
            max_fall: Some(400),
            ..HdrMetadata::default()
        });
        assert_eq!(p, Some([0x03, 0xE8, 0x01, 0x90]));
        // One of the two is enough; the other reads "not given".
        let p = content_light_level_payload(&HdrMetadata {
            max_fall: Some(180),
            ..HdrMetadata::default()
        });
        assert_eq!(p, Some([0, 0, 0, 180]));
        assert_eq!(content_light_level_payload(&HdrMetadata::default()), None);
        assert_eq!(
            content_light_level_payload(&HdrMetadata {
                max_cll: Some(0),
                max_fall: Some(0),
                ..HdrMetadata::default()
            }),
            None
        );
        // Out-of-range levels saturate.
        let p = content_light_level_payload(&HdrMetadata {
            max_cll: Some(u32::MAX),
            max_fall: Some(70_000),
            ..HdrMetadata::default()
        });
        assert_eq!(p, Some([0xFF, 0xFF, 0xFF, 0xFF]));
    }

    #[test]
    fn the_layer_is_placed_like_the_renderer_places_the_picture() {
        let r = |view, picture, fit| layer_rect(view, picture, fit).unwrap();
        // 2.39:1 in a 16:9 view: letterboxed, centred.
        let fit = r((1920.0, 1080.0), (3840, 1608), FitMode::Fit);
        assert_eq!((fit.x, fit.width), (0.0, 1920.0));
        assert!((fit.height - 804.0).abs() < 1e-9 && (fit.y - 138.0).abs() < 1e-9);
        // 4:3 in a 16:9 view: pillarboxed.
        let fit = r((1920.0, 1080.0), (1440, 1080), FitMode::Fit);
        assert_eq!(
            (fit.x, fit.y, fit.width, fit.height),
            (240.0, 0.0, 1440.0, 1080.0)
        );
        // Fill overflows the view on the other axis.
        let fill = r((1920.0, 1080.0), (1440, 1080), FitMode::Fill);
        assert_eq!((fill.x, fill.width, fill.height), (0.0, 1920.0, 1440.0));
        assert_eq!(fill.y, -180.0);
        assert_eq!(
            r((1000.0, 500.0), (1440, 1080), FitMode::Stretch),
            LayerRect {
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 500.0
            }
        );
        // AppKit measures from the bottom; points are pixels over the scale.
        let top = LayerRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        assert_eq!(top.from_bottom(200.0).y, 130.0);
        assert_eq!(top.scaled(0.5).width, 50.0);
        // Nothing to place.
        assert_eq!(layer_rect((0.0, 1080.0), (16, 9), FitMode::Fit), None);
        assert_eq!(layer_rect((f64::NAN, 1080.0), (16, 9), FitMode::Fit), None);
        assert_eq!(layer_rect((1920.0, 1080.0), (0, 9), FitMode::Fill), None);
    }

    /// A stand-in for a retained pixel buffer.
    #[derive(Debug, Clone)]
    struct Buffer(#[allow(dead_code)] BufferLease);

    #[test]
    fn leases_count_retained_buffers() {
        let ledger = BufferLedger::new();
        assert_eq!(ledger.counts(), LedgerCounts::default());
        let a = Buffer(ledger.lease());
        let b = Buffer(ledger.lease());
        // A second reference to a buffer is a second retain.
        let a2 = a.clone();
        assert_eq!(
            ledger.counts(),
            LedgerCounts {
                live: 3,
                peak: 3,
                total: 3
            }
        );
        drop((a, a2));
        assert_eq!(ledger.counts().live, 1);
        drop(b);
        assert_eq!(
            ledger.counts(),
            LedgerCounts {
                live: 0,
                peak: 3,
                total: 3
            }
        );
    }

    /// Playback, a seek, a format change and the end of the session leave
    /// no buffer behind, and only the picture on screen is kept meanwhile.
    #[test]
    fn nothing_outlives_the_screen() {
        let ledger = BufferLedger::new();
        let mut queue: Vec<Buffer> = Vec::new();
        let mut screen: OnScreen<Buffer> = OnScreen::default();
        // Decode three, show them one by one: each replaces the last.
        queue.extend((0..3).map(|_| Buffer(ledger.lease())));
        for picture in queue.drain(..) {
            drop(screen.show(picture));
        }
        assert_eq!(ledger.counts().live, 1, "only the picture on screen");
        assert_eq!(screen.presented(), 3);
        assert!(screen.get().is_some());
        // A seek: the queued pictures go, the one on screen stays until the
        // first picture after the seek replaces it.
        queue.extend((0..4).map(|_| Buffer(ledger.lease())));
        assert_eq!(ledger.counts().live, 5);
        queue.clear();
        assert_eq!(ledger.counts().live, 1);
        drop(screen.show(Buffer(ledger.lease())));
        assert_eq!(ledger.counts().live, 1);
        // A format change mid-stream: the old session's pictures drain
        // through the same queue and screen.
        queue.extend((0..2).map(|_| Buffer(ledger.lease())));
        for picture in queue.drain(..) {
            drop(screen.show(picture));
        }
        assert_eq!(ledger.counts().live, 1);
        // The session ends (or the picture moves to the GPU path): the
        // layer is emptied and nothing is left.
        drop(screen.clear());
        assert!(screen.get().is_none());
        let counts = ledger.counts();
        assert_eq!(counts.live, 0);
        assert_eq!(counts.total, 10);
        assert!(counts.peak <= 5, "{counts:?}");
        // Emptying an empty screen is nothing.
        assert!(screen.clear().is_none());
    }

    #[test]
    fn the_shared_ledger_is_one() {
        let a = BufferLedger::shared();
        let b = BufferLedger::shared();
        assert!(Arc::ptr_eq(&a, &b));
    }
}
