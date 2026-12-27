//! Direct-to-display video output ("direct surface" mode), the parts that
//! need no FFI: when to use it, the bookkeeping of the codec output buffers
//! it lends out, when a lent picture is shown or dropped, and the hand-over
//! of the display's window between the GL presenter and the decoder.
//!
//! In direct mode Android's MediaCodec decodes straight into the
//! SurfaceView's window (the vendor's compressed buffer format, a hardware
//! overlay, no GPU work): the decoder hands the engine [`crate::ZeroCopyFrame`]s
//! whose `dmabuf.direct` lease names an output buffer, and the host's frame
//! pump releases it with `AMediaCodec_releaseOutputBufferAtTime` at a time on
//! `CLOCK_MONOTONIC` that lies safely before the refresh it belongs to
//! ([`Cadence`]), or drops the lease, which releases it unrendered (late,
//! superseded, flushed). The engine's pacing and the master clock stay in
//! charge; only the last step (who draws) changes. The window has a single
//! producer: the host's GL presenter lets go of it while a decoder holds it
//! ([`DisplaySurface`]).
//!
//! Everything here compiles and is tested on every host; the MediaCodec
//! side lives in `hwdec/mediacodec/direct.rs` (Android).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};

use crate::render::VideoRenderSettings;
use crate::{HdrMetadata, TransferFunction};

// ---------------------------------------------------------------------------
// Preference
// ---------------------------------------------------------------------------

/// "Video output" setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoOutputPref {
    /// Direct where the device needs it ([`decide`]), else the GPU.
    #[default]
    Auto,
    /// Always draw with the GPU renderer.
    Gpu,
    /// Direct whenever the stream allows it (no GL-only processing needed).
    Direct,
}

impl VideoOutputPref {
    /// `"auto"`, `"gpu"` or `"direct"` (case and blanks ignored).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(Self::Auto),
            "gpu" | "gl" => Some(Self::Gpu),
            "direct" | "surface" => Some(Self::Direct),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::Direct => "direct",
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Gpu => 1,
            Self::Direct => 2,
        }
    }

    fn from_code(c: u8) -> Self {
        match c {
            1 => Self::Gpu,
            2 => Self::Direct,
            _ => Self::Auto,
        }
    }
}

static PREF: AtomicU8 = AtomicU8::new(0);
/// The GPU renderer's picture settings ask for work only it can do.
static GL_PROCESSING: AtomicBool = AtomicBool::new(false);
static TELEVISION: AtomicBool = AtomicBool::new(false);
/// What the display shows: bit 0 known, bit 1 HDR10 (PQ), bit 2 HLG,
/// bit 3 HDR10+, bit 4 Dolby Vision.
static DISPLAY_HDR: AtomicU8 = AtomicU8::new(0);

/// The app's "Video output" choice, for streams opened from now on.
pub fn set_video_output_pref(pref: VideoOutputPref) {
    PREF.store(pref.code(), Ordering::Relaxed);
}

pub fn video_output_pref() -> VideoOutputPref {
    VideoOutputPref::from_code(PREF.load(Ordering::Relaxed))
}

/// The GPU picture settings need the GPU renderer ([`needs_gl`]).
pub fn set_gl_processing_wanted(on: bool) {
    GL_PROCESSING.store(on, Ordering::Relaxed);
}

pub fn gl_processing_wanted() -> bool {
    GL_PROCESSING.load(Ordering::Relaxed)
}

/// Whether this device is a television (or a box for one): its interface is
/// drawn at 1080p whatever its panel has.
pub fn set_television(on: bool) {
    TELEVISION.store(on, Ordering::Relaxed);
}

pub fn television() -> bool {
    TELEVISION.load(Ordering::Relaxed)
}

/// The display's HDR formats (Android: `Display.getHdrCapabilities`).
pub fn set_display_hdr(hdr10: bool, hlg: bool) {
    set_display_formats(DisplayFormats {
        hdr10,
        hlg,
        ..DisplayFormats::default()
    });
}

/// The HDR formats a display shows by itself (with the app's "HDR output"
/// switch applied: off reports none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DisplayFormats {
    pub hdr10: bool,
    pub hlg: bool,
    pub hdr10_plus: bool,
    pub dolby_vision: bool,
}

/// The display's HDR formats, all of them (Android:
/// `Display.getHdrCapabilities`). HDR10+ is PQ with dynamic metadata: a
/// display that lists it shows PQ.
pub fn set_display_formats(f: DisplayFormats) {
    let bits = 1
        | u8::from(f.hdr10 || f.hdr10_plus) << 1
        | u8::from(f.hlg) << 2
        | u8::from(f.hdr10_plus) << 3
        | u8::from(f.dolby_vision) << 4;
    DISPLAY_HDR.store(bits, Ordering::Relaxed);
}

/// The display's formats as last reported (`None`: not reported); `hdr10`
/// reads as "shows PQ", which a display listing HDR10+ does.
pub fn display_formats() -> Option<DisplayFormats> {
    let bits = DISPLAY_HDR.load(Ordering::Relaxed);
    (bits & 1 != 0).then_some(DisplayFormats {
        hdr10: bits & 2 != 0,
        hlg: bits & 4 != 0,
        hdr10_plus: bits & 8 != 0,
        dolby_vision: bits & 16 != 0,
    })
}

/// Whether the display shows `transfer` itself (`None`: not reported).
pub fn display_shows(transfer: TransferFunction) -> Option<bool> {
    let bits = DISPLAY_HDR.load(Ordering::Relaxed);
    if bits & 1 == 0 {
        return None;
    }
    Some(match transfer {
        TransferFunction::Sdr => true,
        TransferFunction::Pq => bits & 2 != 0,
        TransferFunction::Hlg => bits & 4 != 0,
    })
}

/// Whether `s` asks for something only the GPU renderer does: picture
/// controls off neutral, sharpening, debanding, zoom / pan or a forced
/// aspect ratio. Scaling quality and HDR tone-mapping options do not count
/// (the display scales; tone mapping is [`DirectInputs::hdr_needs_gl`]).
pub fn needs_gl(s: &VideoRenderSettings) -> bool {
    let off = |v: f32, neutral: f32| v.is_finite() && (v - neutral).abs() > 1e-3;
    off(s.brightness, 0.0)
        || off(s.contrast, 1.0)
        || off(s.saturation, 1.0)
        || off(s.gamma, 1.0)
        || off(s.sharpness, 0.0)
        || off(s.deband, 0.0)
        || off(s.zoom, 1.0)
        || off(s.pan_x, 0.0)
        || off(s.pan_y, 0.0)
        || s.aspect_override.is_some()
}

// ---------------------------------------------------------------------------
// Dolby Vision decoders
// ---------------------------------------------------------------------------

/// One `video/dolby-vision` decoder of the device (Android:
/// `MediaCodecList`), with what it decodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DolbyVisionDecoder {
    /// Codec name for `AMediaCodec_createCodecByName`.
    pub name: String,
    /// `(profile, level)` pairs as `MediaCodecInfo.CodecProfileLevel`
    /// constants (`DolbyVisionProfileDvheSt`, `DolbyVisionLevelUhd60`): the
    /// level is the highest it decodes of that profile.
    pub profile_levels: Vec<(i32, i32)>,
}

static DV_DECODERS: RwLock<Vec<DolbyVisionDecoder>> = RwLock::new(Vec::new());

/// The device's Dolby Vision decoders (secure ones left out by the host).
pub fn set_dolby_vision_decoders(decoders: Vec<DolbyVisionDecoder>) {
    *DV_DECODERS.write().unwrap_or_else(|e| e.into_inner()) = decoders;
}

pub fn dolby_vision_decoders() -> Vec<DolbyVisionDecoder> {
    DV_DECODERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// `MediaCodecInfo.CodecProfileLevel`'s constant for Dolby Vision profile
/// `p` (0..=10: `DolbyVisionProfileDvavPer` = 1 .. `Dvav110` = 0x400).
pub fn dv_profile_code(profile: u8) -> Option<i32> {
    (profile <= 10).then(|| 1 << profile)
}

/// The Dolby Vision level (1..=13) a `width` x `height` stream at `fps`
/// needs: the smallest whose largest width and pixel rate it fits (a frame
/// rate that is not known counts as 30; 23.976 fits a 24 level).
pub fn dv_level_for(width: u32, height: u32, fps: f64) -> u8 {
    // (largest width, pixels per second) of levels 1..=13.
    const LEVELS: [(u32, u64); 13] = [
        (1280, 22_118_400),
        (1280, 27_648_000),
        (1920, 49_766_400),
        (1920, 62_208_000),
        (1920, 124_416_000),
        (3840, 199_065_600),
        (3840, 248_832_000),
        (3840, 398_131_200),
        (3840, 497_664_000),
        (3840, 995_328_000),
        (7680, 995_328_000),
        (7680, 1_990_656_000),
        (7680, 3_981_312_000),
    ];
    let fps = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        30.0
    };
    let side = width.max(height);
    let rate = (f64::from(width) * f64::from(height) * fps * 0.99) as u64;
    LEVELS
        .iter()
        .position(|&(w, r)| side <= w && rate <= r)
        .map_or(13, |i| i as u8 + 1)
}

/// `MediaCodecInfo.CodecProfileLevel`'s constant for Dolby Vision level
/// `l` (`DolbyVisionLevelHd24` = 1 .. `Uhd120` = 0x200; 8K levels count as
/// `DolbyVisionLevel8k60` = 0x400, 8K at 120 above anything listed).
pub fn dv_level_code(level: u8) -> i32 {
    match level {
        0..=1 => 1,
        2..=10 => 1 << (level - 1),
        11 | 12 => 0x400,
        _ => 0x800,
    }
}

/// The Dolby Vision decoder that takes a stream of Dolby Vision `profile`
/// (from its `dvcC` / `dvvC` record) at `level`, and the profile and level
/// it is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DvTarget {
    pub name: String,
    pub profile_code: i32,
    pub level_code: i32,
    /// The stream's two layers are to be made the single one of profile 8.1
    /// ([`SingleLayer`](crate::bitstream::dovi_rpu::SingleLayer)).
    pub single_layer: bool,
}

/// The first of `decoders` that lists `profile` at `level` or above. Only
/// the HEVC-based profiles (4, 5, 7, 8) are offered: the stream's own
/// decoder is HEVC, and its parameter sets are the Dolby Vision decoder's
/// configuration. Profile 7's enhancement layer goes along only to a
/// decoder that lists profile 7; one that lists profile 8 gets the stream
/// as that.
pub fn dv_target(decoders: &[DolbyVisionDecoder], profile: u8, level: u8) -> Option<DvTarget> {
    if !matches!(profile, 4 | 5 | 7 | 8) {
        return None;
    }
    let profile_code = dv_profile_code(profile)?;
    let level_code = dv_level_code(level);
    decoders
        .iter()
        .find(|d| {
            d.profile_levels
                .iter()
                .any(|&(p, l)| p == profile_code && l >= level_code)
        })
        .map(|d| DvTarget {
            name: d.name.clone(),
            profile_code,
            level_code,
            single_layer: false,
        })
        .or_else(|| {
            let single = (profile == 7).then(|| dv_target(decoders, 8, level))?;
            single.map(|t| DvTarget {
                single_layer: true,
                ..t
            })
        })
}

/// What the display gets from a direct codec ([`set_direct_signal`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DirectSignal {
    #[default]
    Sdr,
    Hdr10,
    /// HDR10 whose decoder passes the stream's HDR10+ metadata on.
    Hdr10Plus,
    Hlg,
    DolbyVision,
}

impl DirectSignal {
    fn code(self) -> u8 {
        match self {
            Self::Sdr => 0,
            Self::Hdr10 => 1,
            Self::Hdr10Plus => 2,
            Self::Hlg => 3,
            Self::DolbyVision => 4,
        }
    }

    fn from_code(c: u8) -> Self {
        match c {
            1 => Self::Hdr10,
            2 => Self::Hdr10Plus,
            3 => Self::Hlg,
            4 => Self::DolbyVision,
            _ => Self::Sdr,
        }
    }

    /// The signal of a direct stream of `transfer` on a display showing
    /// `formats` (Dolby Vision is set by the decoder that opened as such).
    pub fn for_transfer(
        transfer: TransferFunction,
        hdr10_plus: bool,
        formats: Option<DisplayFormats>,
    ) -> Self {
        let f = formats.unwrap_or_default();
        match transfer {
            TransferFunction::Pq if hdr10_plus && f.hdr10_plus => Self::Hdr10Plus,
            TransferFunction::Pq if f.hdr10 || f.hdr10_plus => Self::Hdr10,
            TransferFunction::Hlg if f.hlg => Self::Hlg,
            _ => Self::Sdr,
        }
    }

    pub fn is_hdr(self) -> bool {
        self != Self::Sdr
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sdr => "SDR",
            Self::Hdr10 => "HDR10",
            Self::Hdr10Plus => "HDR10+",
            Self::Hlg => "HLG",
            Self::DolbyVision => "Dolby Vision",
        }
    }
}

static DIRECT_SIGNAL: AtomicU8 = AtomicU8::new(0);

/// A direct codec opened: what it sends to the display.
pub fn set_direct_signal(signal: DirectSignal) {
    DIRECT_SIGNAL.store(signal.code(), Ordering::Relaxed);
}

/// What the newest direct codec sends to the display.
pub fn direct_signal() -> DirectSignal {
    DirectSignal::from_code(DIRECT_SIGNAL.load(Ordering::Relaxed))
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// What [`decide`] looks at for one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectInputs {
    pub pref: VideoOutputPref,
    /// A display window can be had ([`display_surface`] is set and attached).
    pub window_available: bool,
    /// Pictures above 2560x1440.
    pub uhd: bool,
    /// A television or a box for one ([`television`]).
    pub television: bool,
    /// Little RAM ([`memory_limited`]).
    pub memory_limited: bool,
    /// Zero-copy (image reader) output failed for this decoder at this size,
    /// in this stream or earlier in the process.
    pub zero_copy_refused: bool,
    /// The GPU renderer can sample the decoder's hardware buffers.
    pub gpu_import: bool,
    /// The decoder is a vendor OMX one (ACodec): such decoders want many
    /// output buffers, more 4K GPU-sampleable ones than a TV has.
    pub omx_decoder: bool,
    /// Dolby Vision Profile 5 (IPT-PQ-c2, needs the renderer's IPT shader).
    pub dolby_vision_ipt: bool,
    /// The stream is Dolby Vision, the display shows Dolby Vision and a
    /// `video/dolby-vision` decoder takes its profile and level
    /// ([`dv_target`]): the device decodes and shows it itself.
    pub dv_native: bool,
    /// The stream's transfer.
    pub transfer: TransferFunction,
    /// The display shows that transfer (`None`: unknown).
    pub display_shows_transfer: Option<bool>,
    /// The system tone-maps HDR for an SDR display.
    pub system_tone_maps: bool,
    /// The picture settings need the GPU ([`needs_gl`]).
    pub gl_processing: bool,
    /// The stream is shown rotated (the GPU renderer turns it; the display
    /// window gets the codec's buffers as they are).
    pub rotated: bool,
}

impl DirectInputs {
    /// An HDR picture the display cannot show and nobody else tone-maps.
    pub fn hdr_needs_gl(&self) -> bool {
        self.transfer != TransferFunction::Sdr
            && self.display_shows_transfer != Some(true)
            && !self.system_tone_maps
    }
}

/// Which output a stream gets, and why (for the log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub direct: bool,
    pub reason: &'static str,
}

impl Decision {
    /// There was no window to give to a decoder: the stream may choose again
    /// once there is one.
    pub const NO_WINDOW: Self = Self::gpu("no display window to hand over");

    const fn gpu(reason: &'static str) -> Self {
        Self {
            direct: false,
            reason,
        }
    }
    const fn direct(reason: &'static str) -> Self {
        Self {
            direct: true,
            reason,
        }
    }
}

/// Direct or GPU output for one stream. Direct needs a display window and
/// no GL-only processing (Dolby Vision Profile 5 always needs the IPT
/// shader unless the device decodes Dolby Vision; a rotated picture needs
/// the renderer's turn). With "Direct" chosen that is all; on "Auto" it is
/// used for Dolby Vision the device decodes and shows itself
/// ([`DirectInputs::dv_native`], unless the picture settings need the
/// GPU), for HDR the display shows itself (PQ or HLG reaches the panel as it
/// is, with the stream's metadata, instead of being tone-mapped to SDR by
/// the GPU renderer), on every television (the GPU draws into the
/// interface's window, which is 1080p there and set to the interface's own
/// refresh rate) and where the GPU paths fall short: memory-limited
/// devices, and 4K-class streams whose zero-copy output is out of reach
/// (refused before, no GPU import, or a vendor OMX decoder), where the
/// alternative is a CPU copy far too slow for 4K — but not for HDR the
/// display cannot show (the GPU renderer tone-maps) or when the picture
/// settings need the GPU.
pub fn decide(i: &DirectInputs) -> Decision {
    if !i.window_available {
        return Decision::NO_WINDOW;
    }
    if i.pref == VideoOutputPref::Gpu {
        return Decision::gpu("video output set to GPU");
    }
    if i.dolby_vision_ipt && !i.dv_native {
        return Decision::gpu("Dolby Vision Profile 5 needs the IPT shader");
    }
    if i.rotated {
        return Decision::gpu("a rotated picture needs the GPU");
    }
    if i.pref == VideoOutputPref::Direct {
        return Decision::direct("video output set to direct");
    }
    if i.dv_native && !i.gl_processing {
        return Decision::direct("Dolby Vision on a Dolby Vision display");
    }
    if i.hdr_needs_gl() {
        return Decision::gpu("HDR on a display without it needs tone mapping");
    }
    if i.gl_processing {
        return Decision::gpu("picture settings need the GPU");
    }
    if i.transfer != TransferFunction::Sdr && i.display_shows_transfer == Some(true) {
        return Decision::direct("HDR picture on an HDR display");
    }
    if i.television {
        return Decision::direct("a television shows it at its own size and rate");
    }
    if i.memory_limited {
        return Decision::direct("memory-limited device");
    }
    if i.uhd && i.zero_copy_refused {
        return Decision::direct("4K zero-copy output refused");
    }
    if i.uhd && !i.gpu_import {
        return Decision::direct("4K without GPU import");
    }
    if i.uhd && i.omx_decoder {
        return Decision::direct("4K on a vendor OMX decoder");
    }
    Decision::gpu("the GPU paths suffice")
}

// ---------------------------------------------------------------------------
// What was decided, and when to decide again
// ---------------------------------------------------------------------------

static POLICY_EPOCH: AtomicU64 = AtomicU64::new(0);
static LAST_DECISION: RwLock<Option<Decision>> = RwLock::new(None);

/// Something [`decide`] looks at changed while streams play (the display's
/// HDR formats, the picture settings, the preference): a stream chooses its
/// output again at its next seek. The host then seeks to where it is, so
/// the switch happens now, without reopening the stream.
pub fn policy_changed() {
    POLICY_EPOCH.fetch_add(1, Ordering::AcqRel);
}

pub fn policy_epoch() -> u64 {
    POLICY_EPOCH.load(Ordering::Acquire)
}

/// The newest choice a stream made (for the host's diagnostics: which
/// output draws, and why direct output was declined when it was).
pub fn last_decision() -> Option<Decision> {
    *LAST_DECISION.read().unwrap_or_else(|e| e.into_inner())
}

/// A stream chose its output (or lost direct output for `reason`).
pub fn note_decision(decision: Decision) {
    *LAST_DECISION.write().unwrap_or_else(|e| e.into_inner()) = Some(decision);
}

/// Direct output was chosen and then could not be had.
pub fn note_direct_lost(reason: &'static str) {
    note_decision(Decision::gpu(reason));
}

/// Below this much RAM a device counts as memory-limited.
pub const MEMORY_LIMITED_BELOW_KB: u64 = 3 * 1024 * 1024;

/// Whether a device with `total_kb` of RAM (`None`: unknown) is
/// memory-limited; `low_ram` is the system's own verdict
/// (`ActivityManager.isLowRamDevice`, `ro.config.low_ram`).
pub fn memory_limited(total_kb: Option<u64>, low_ram: bool) -> bool {
    low_ram || total_kb.is_some_and(|kb| kb > 0 && kb < MEMORY_LIMITED_BELOW_KB)
}

/// `MemTotal` of `/proc/meminfo` text, in kB.
pub fn parse_mem_total_kb(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix("MemTotal:")?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

/// [`memory_limited`] for this machine (`/proc/meminfo`; `low_ram` from
/// the system), read once.
pub fn this_device_memory_limited(low_ram: bool) -> bool {
    static TOTAL_KB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let total = *TOTAL_KB.get_or_init(|| {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|t| parse_mem_total_kb(&t))
    });
    memory_limited(total, low_ram)
}

// ---------------------------------------------------------------------------
// Lent output buffers
// ---------------------------------------------------------------------------

/// Most output buffers a direct decoder lends out at once. A codec
/// rendering into a window gets only a few buffers beyond what it needs
/// itself (ACodec: its minimum, the window's undequeued ones and up to 3
/// extra); holding more stalls it until one comes back.
pub const MAX_DIRECT_LEASES: usize = 3;

/// Whether one more output buffer may be taken from the codec with
/// `outstanding` lent out. `blocking` drains (waiting for input room or
/// for the end of stream, while the caller cannot hand pictures on) take
/// what is ready regardless, so they never wait on themselves.
pub fn may_take_output(outstanding: usize, blocking: bool) -> bool {
    blocking || outstanding < MAX_DIRECT_LEASES
}

/// What follows once a stream's codec counts as failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecFailure {
    /// It is opened again as it was, and goes on where the film is.
    Reopen,
    /// This stream leaves this kind of output; later ones may still use it.
    LeaveStream,
    /// The decoder cannot do it: not asked again for a while.
    RefuseDecoder,
}

/// A codec that failed in mid-film is opened again this often within
/// [`REOPEN_WINDOW`]; past that the stream leaves this kind of output.
pub const MAX_REOPENS: usize = 2;
pub const REOPEN_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a failed codec is worth another try, and whom to blame. One that
/// showed pictures (`pictures_shown`) can do it: a damaged stretch, a
/// restarted media server or a codec the system took back says nothing about
/// the decoder. `recent_reopens`: how often it was opened again within
/// [`REOPEN_WINDOW`].
pub fn after_failure(pictures_shown: bool, recent_reopens: usize) -> CodecFailure {
    if !pictures_shown {
        CodecFailure::RefuseDecoder
    } else if recent_reopens < MAX_REOPENS {
        CodecFailure::Reopen
    } else {
        CodecFailure::LeaveStream
    }
}

/// Generation bookkeeping of lent output buffers. A flush (or closing the
/// codec) takes every lent buffer back implicitly and output indices are
/// reused afterwards, so leases from before it must never release
/// anything: each lease remembers the generation it was issued in and only
/// a lease of the current one may touch the codec.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LeaseBook {
    generation: u64,
    outstanding: usize,
    closed: bool,
    /// Released with render / without / skipped as stale.
    pub rendered: u64,
    pub discarded: u64,
    pub stale: u64,
}

impl LeaseBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lends one buffer out: the lease's generation.
    pub fn issue(&mut self) -> u64 {
        self.outstanding += 1;
        self.generation
    }

    /// A lease of `generation` comes back (shown when `render`). `true`
    /// when it may release its buffer to the codec; a stale lease (from
    /// before a flush, or after the codec closed) must not.
    pub fn give_back(&mut self, generation: u64, render: bool) -> bool {
        if self.closed || generation != self.generation {
            self.stale += 1;
            return false;
        }
        self.outstanding = self.outstanding.saturating_sub(1);
        if render {
            self.rendered += 1;
        } else {
            self.discarded += 1;
        }
        true
    }

    /// The codec was flushed: every lent buffer is its own again.
    pub fn flushed(&mut self) {
        self.generation += 1;
        self.outstanding = 0;
    }

    /// The codec is gone: no lease may touch it again.
    pub fn closed(&mut self) {
        self.flushed();
        self.closed = true;
    }

    pub fn outstanding(&self) -> usize {
        self.outstanding
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

// ---------------------------------------------------------------------------
// When a lent picture is shown
// ---------------------------------------------------------------------------

/// A picture later than this is released without rendering.
pub const LATE_DROP_NS: i64 = 50_000_000;
/// The farthest ahead of now a release time is set (SurfaceFlinger holds
/// a buffer with a future time; a bad due time must not stall the queue).
pub const MAX_RELEASE_AHEAD_NS: i64 = 100_000_000;

/// The display's refreshes on `CLOCK_MONOTONIC`: when one of them was, and the
/// time from one to the next (ns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refreshes {
    pub one_ns: i64,
    pub period_ns: i64,
}

/// Gives every picture the refresh it belongs to.
///
/// SurfaceFlinger shows a buffer at the first refresh after its time. A film's
/// due times follow the sound card, and tremble with every block it plays;
/// the refreshes follow the panel. Taken as they are, the due times come
/// close to a refresh sooner or later, and for as long as they are, pictures
/// fall now before it, now after: one stays twice as long and the next is
/// never seen. So the times are smoothed over the pictures, put on the nearest
/// refresh, and handed over well before that one.
#[derive(Debug, Default, Clone, Copy)]
pub struct Cadence {
    /// The last picture: its time in the film (s), and when it was due.
    last: Option<(f64, i64)>,
    /// What lay halfway between two refreshes went to the later one, last.
    later: bool,
}

impl Cadence {
    /// A picture so far off from what the ones before it lead to starts anew:
    /// a jump, a pause, another speed.
    const ANEW_NS: i64 = 20_000_000;
    /// The clock is followed by one part in so many with every picture.
    const FOLLOW: i64 = 16;
    /// Times in the film may be rounded to a millisecond.
    const ROUNDED: f64 = 0.0015;
    /// How far before its refresh a picture is handed over, in refreshes:
    /// after the one before it, and with time to spare.
    const EARLY: f64 = 0.8;
    /// So near to halfway between two refreshes (in refreshes) a picture goes
    /// the way the last one there went, up to so far past halfway.
    const NEAR: f64 = 0.1;
    const HOLD: f64 = 0.05;

    /// When to hand over the picture at `pts` of the film (s), due at `due_ns`
    /// by its clock, which runs at `speed`. `frame`: the film's time from one
    /// picture to the next (0: not known).
    pub fn hand_over_at(
        &mut self,
        pts: f64,
        due_ns: i64,
        speed: f64,
        frame: f64,
        refreshes: Option<Refreshes>,
    ) -> i64 {
        let due = self.steady(pts, due_ns, speed, frame);
        let Some(r) = refreshes.filter(|r| r.period_ns > 0) else {
            return due;
        };
        let period = r.period_ns as f64;
        let place = due.saturating_sub(r.one_ns) as f64 / period;
        let before = place.floor();
        let part = place - before;
        let half = 0.5 + if self.later { -Self::HOLD } else { Self::HOLD };
        let later = part >= half;
        if (part - 0.5).abs() < Self::NEAR {
            self.later = later;
        }
        let refresh = before + f64::from(u8::from(later));
        r.one_ns
            .saturating_add(((refresh - Self::EARLY) * period) as i64)
    }

    /// The due time without its trembling.
    fn steady(&mut self, pts: f64, due_ns: i64, speed: f64, frame: f64) -> i64 {
        if !pts.is_finite() {
            self.last = None;
            return due_ns;
        }
        let expected = self.last.filter(|(from, _)| pts > *from).map(|(from, at)| {
            let mut step = pts - from;
            if frame > 0.0 {
                let whole = (step / frame).round().max(1.0) * frame;
                if (step - whole).abs() < Self::ROUNDED {
                    step = whole;
                }
            }
            at.saturating_add((step / speed.max(0.01) * 1e9) as i64)
        });
        let due = match expected {
            Some(e) if (due_ns - e).abs() <= Self::ANEW_NS => e + (due_ns - e) / Self::FOLLOW,
            _ => due_ns,
        };
        self.last = Some((pts, due));
        due
    }
}

/// What becomes of a lent picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// `releaseOutputBufferAtTime` with this `CLOCK_MONOTONIC` time (ns).
    At(i64),
    /// Release without rendering.
    Drop,
}

/// The release for a picture due at `due_ns` (`CLOCK_MONOTONIC`; 0 or less
/// for unknown) that is `late_ns` behind the clock (0 or less when on
/// time), at `now_ns`: dropped when more than [`LATE_DROP_NS`] late, else
/// shown at its due time, no earlier than now and at most
/// [`MAX_RELEASE_AHEAD_NS`] ahead.
pub fn release_for(due_ns: i64, late_ns: i64, now_ns: i64) -> Release {
    if late_ns > LATE_DROP_NS {
        return Release::Drop;
    }
    let due = if due_ns > 0 { due_ns } else { now_ns };
    Release::At(due.clamp(now_ns, now_ns.saturating_add(MAX_RELEASE_AHEAD_NS)))
}

// ---------------------------------------------------------------------------
// Activity and counters (for the host's diagnostics)
// ---------------------------------------------------------------------------

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RENDERED: AtomicU64 = AtomicU64::new(0);
static DISCARDED: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);

/// A decoder renders straight into the display window now.
pub fn direct_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub fn set_direct_active(on: bool) {
    ACTIVE.store(on, Ordering::Release);
}

/// Direct output counters since the process started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectStats {
    /// Released with render.
    pub rendered: u64,
    /// Released without render (superseded, flushed with a live lease,
    /// stream end).
    pub discarded: u64,
    /// Of those, dropped by the presenter as late.
    pub late: u64,
}

pub fn direct_stats() -> DirectStats {
    DirectStats {
        rendered: RENDERED.load(Ordering::Relaxed),
        discarded: DISCARDED.load(Ordering::Relaxed),
        late: LATE.load(Ordering::Relaxed),
    }
}

/// Counts one released picture.
pub fn note_release(render: bool) {
    if render {
        RENDERED.fetch_add(1, Ordering::Relaxed);
    } else {
        DISCARDED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Counts one picture the presenter dropped as late.
pub fn note_late() {
    LATE.fetch_add(1, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// The display window
// ---------------------------------------------------------------------------

/// The display window handed to a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakenWindow {
    /// `ANativeWindow*` with one reference acquired for the taker, released
    /// by [`DisplaySurface::give_back`].
    pub window: *mut std::ffi::c_void,
    /// Names this hand-over in [`DisplaySurface::valid`] / `give_back`.
    pub token: u64,
}

/// The host's side of the hand-over: its presenter stops drawing into the
/// window and disconnects from it before [`Self::take`] returns, and
/// connects again after [`Self::give_back`].
pub trait DisplaySurface: Send + Sync {
    /// Whether a window is attached now (cheap; no hand-over).
    fn available(&self) -> bool;
    /// Takes the window for a decoder whose pictures are `display_w` x
    /// `display_h` (square pixels, for the host's layout); blocks while the
    /// presenter lets go of it (bounded). `None` when there is no window or
    /// the presenter did not let go in time.
    fn take(&self, display_w: u32, display_h: u32) -> Option<TakenWindow>;
    /// Whether the window taken as `token` is still there (false once the
    /// host detached it: the decoder must stop using it at once).
    fn valid(&self, token: u64) -> bool;
    /// The decoder is done with the window taken as `token` (its codec is
    /// gone); releases the reference `take` acquired.
    fn give_back(&self, token: u64, window: *mut std::ffi::c_void);
}

static PROVIDER: RwLock<Option<Arc<dyn DisplaySurface>>> = RwLock::new(None);

/// Installs (or clears) the host's display window provider.
pub fn set_display_surface(provider: Option<Arc<dyn DisplaySurface>>) {
    *PROVIDER.write().unwrap_or_else(|e| e.into_inner()) = provider;
}

pub fn display_surface() -> Option<Arc<dyn DisplaySurface>> {
    PROVIDER.read().unwrap_or_else(|e| e.into_inner()).clone()
}

// ---------------------------------------------------------------------------
// Picture description for the display
// ---------------------------------------------------------------------------

/// `width` x `height` with sample aspect `sar` as square pixels (the wider
/// side grows), for the host's layout; `(0, 0)` when unknown.
pub fn display_size(width: u32, height: u32, sar: (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let (n, d) = sar;
    if n == 0 || d == 0 || n == d {
        return (width, height);
    }
    if n > d {
        let w = (u64::from(width) * u64::from(n) / u64::from(d)).min(u64::from(u32::MAX));
        (w as u32, height)
    } else {
        let h = (u64::from(height) * u64::from(d) / u64::from(n)).min(u64::from(u32::MAX));
        (width, h as u32)
    }
}

/// `MediaFormat.KEY_HDR_STATIC_INFO` (CTA-861.3 static metadata descriptor
/// type 1, little-endian `u16`s after the type byte): the red, green and
/// blue primaries and the white point in 0.00002 steps (0 when unknown),
/// mastering luminance max in cd/m² and min in 0.0001 cd/m², MaxCLL,
/// MaxFALL. `None` without any luminance figure.
pub fn hdr_static_info(m: &HdrMetadata) -> Option<[u8; 25]> {
    let max = m
        .mastering_max_luminance
        .filter(|v| v.is_finite() && *v > 0.0);
    let min = m
        .mastering_min_luminance
        .filter(|v| v.is_finite() && *v >= 0.0);
    let cll = m.max_cll.filter(|&v| v > 0);
    let fall = m.max_fall.filter(|&v| v > 0);
    if max.is_none() && cll.is_none() && fall.is_none() {
        return None;
    }
    let u16_of = |v: f64| v.round().clamp(0.0, f64::from(u16::MAX)) as u16;
    let values = [
        max.map_or(0, |v| u16_of(f64::from(v))),
        min.map_or(0, |v| u16_of(f64::from(v) * 10_000.0)),
        cll.map_or(0, |v| v.min(u32::from(u16::MAX)) as u16),
        fall.map_or(0, |v| v.min(u32::from(u16::MAX)) as u16),
    ];
    let mut out = [0u8; 25];
    // out[0] = 0: descriptor type 1; out[1..17]: primaries and white point.
    let cta = crate::chromaticity_cta861;
    if let Some(p) = m.mastering_primaries {
        for (i, xy) in p.iter().flatten().enumerate() {
            out[1 + i * 2..3 + i * 2].copy_from_slice(&cta(*xy).to_le_bytes());
        }
    }
    if let Some(w) = m.mastering_white_point {
        for (i, v) in w.iter().enumerate() {
            out[13 + i * 2..15 + i * 2].copy_from_slice(&cta(*v).to_le_bytes());
        }
    }
    for (i, v) in values.iter().enumerate() {
        out[17 + i * 2..19 + i * 2].copy_from_slice(&v.to_le_bytes());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto_4k_tv() -> DirectInputs {
        DirectInputs {
            pref: VideoOutputPref::Auto,
            window_available: true,
            uhd: true,
            television: false,
            memory_limited: true,
            zero_copy_refused: false,
            gpu_import: true,
            omx_decoder: true,
            dolby_vision_ipt: false,
            dv_native: false,
            transfer: TransferFunction::Pq,
            display_shows_transfer: Some(true),
            system_tone_maps: false,
            gl_processing: false,
            rotated: false,
        }
    }

    #[test]
    fn the_tv_goes_direct_for_4k_hdr() {
        let d = decide(&auto_4k_tv());
        assert!(d.direct, "{d:?}");
    }

    #[test]
    fn auto_reasons_to_go_direct() {
        // SDR on a device with memory to spare and a Codec2 decoder: the GPU.
        let big_phone = DirectInputs {
            memory_limited: false,
            omx_decoder: false,
            transfer: TransferFunction::Sdr,
            display_shows_transfer: Some(true),
            ..auto_4k_tv()
        };
        assert!(!decide(&big_phone).direct);
        assert!(
            decide(&DirectInputs {
                zero_copy_refused: true,
                ..big_phone
            })
            .direct
        );
        assert!(
            decide(&DirectInputs {
                gpu_import: false,
                ..big_phone
            })
            .direct
        );
        assert!(
            decide(&DirectInputs {
                omx_decoder: true,
                ..big_phone
            })
            .direct
        );
        // At 1080p only a memory-limited device goes direct on its own.
        let hd = DirectInputs {
            uhd: false,
            ..big_phone
        };
        assert!(
            !decide(&DirectInputs {
                zero_copy_refused: true,
                gpu_import: false,
                omx_decoder: true,
                ..hd
            })
            .direct
        );
        assert!(
            decide(&DirectInputs {
                memory_limited: true,
                ..hd
            })
            .direct
        );
    }

    #[test]
    fn gl_only_processing_keeps_the_gpu() {
        let tv = auto_4k_tv();
        assert!(
            !decide(&DirectInputs {
                window_available: false,
                ..tv
            })
            .direct
        );
        assert!(
            !decide(&DirectInputs {
                pref: VideoOutputPref::Gpu,
                ..tv
            })
            .direct
        );
        assert!(
            !decide(&DirectInputs {
                gl_processing: true,
                ..tv
            })
            .direct
        );
        // Dolby Vision Profile 5 needs the IPT shader, even when forced.
        let dv = DirectInputs {
            dolby_vision_ipt: true,
            ..tv
        };
        assert!(!decide(&dv).direct);
        assert!(
            !decide(&DirectInputs {
                pref: VideoOutputPref::Direct,
                ..dv
            })
            .direct
        );
        assert!(
            decide(&DirectInputs {
                dv_native: true,
                ..dv
            })
            .direct
        );
        // HDR on an SDR (or unknown) display is tone-mapped by the GPU...
        for shows in [Some(false), None] {
            let sdr_panel = DirectInputs {
                display_shows_transfer: shows,
                ..tv
            };
            assert!(!decide(&sdr_panel).direct);
            // ...unless the system does it, or the viewer insists.
            assert!(
                decide(&DirectInputs {
                    system_tone_maps: true,
                    ..sdr_panel
                })
                .direct
            );
            assert!(
                decide(&DirectInputs {
                    pref: VideoOutputPref::Direct,
                    ..sdr_panel
                })
                .direct
            );
        }
        // SDR needs no tone mapping whatever the display.
        let sdr = DirectInputs {
            transfer: TransferFunction::Sdr,
            display_shows_transfer: None,
            ..tv
        };
        assert!(decide(&sdr).direct);
        // Forced direct ignores the picture settings.
        assert!(
            decide(&DirectInputs {
                pref: VideoOutputPref::Direct,
                gl_processing: true,
                ..tv
            })
            .direct
        );
    }

    #[test]
    fn hdr_goes_direct_only_to_a_display_that_shows_it() {
        // A tablet with an HDR10 / HLG panel, plenty of memory, GPU import.
        let tablet = DirectInputs {
            memory_limited: false,
            omx_decoder: false,
            uhd: false,
            ..auto_4k_tv()
        };
        for transfer in [TransferFunction::Pq, TransferFunction::Hlg] {
            let hdr = DirectInputs { transfer, ..tablet };
            let d = decide(&hdr);
            assert!(d.direct, "{transfer:?}: {d:?}");
            assert_eq!(d.reason, "HDR picture on an HDR display");
            // The display does not show it (or did not say): tone-mapped.
            for shows in [Some(false), None] {
                let d = decide(&DirectInputs {
                    display_shows_transfer: shows,
                    ..hdr
                });
                assert!(!d.direct, "{transfer:?} {shows:?}: {d:?}");
            }
            // Picture controls, the preference, Profile 5 and a rotated
            // picture keep the GPU renderer.
            assert!(
                !decide(&DirectInputs {
                    gl_processing: true,
                    ..hdr
                })
                .direct
            );
            assert!(
                !decide(&DirectInputs {
                    pref: VideoOutputPref::Gpu,
                    ..hdr
                })
                .direct
            );
            assert!(
                !decide(&DirectInputs {
                    dolby_vision_ipt: true,
                    ..hdr
                })
                .direct
            );
            for pref in [VideoOutputPref::Auto, VideoOutputPref::Direct] {
                assert!(
                    !decide(&DirectInputs {
                        rotated: true,
                        pref,
                        ..hdr
                    })
                    .direct
                );
            }
        }
        // The same tablet keeps SDR on the GPU.
        assert!(
            !decide(&DirectInputs {
                transfer: TransferFunction::Sdr,
                ..tablet
            })
            .direct
        );
    }

    #[test]
    fn decisions_are_kept_for_the_host() {
        // Process-wide state: only this test touches it.
        let before = policy_epoch();
        policy_changed();
        assert_eq!(policy_epoch(), before + 1);
        note_decision(decide(&auto_4k_tv()));
        assert!(last_decision().is_some_and(|d| d.direct));
        note_direct_lost("the display window was not handed over");
        let d = last_decision().expect("decision");
        assert!(!d.direct);
        assert_eq!(d.reason, "the display window was not handed over");
    }

    #[test]
    fn preference_parses() {
        assert_eq!(
            VideoOutputPref::parse(" Direct "),
            Some(VideoOutputPref::Direct)
        );
        assert_eq!(VideoOutputPref::parse("gpu"), Some(VideoOutputPref::Gpu));
        assert_eq!(VideoOutputPref::parse("auto"), Some(VideoOutputPref::Auto));
        assert_eq!(VideoOutputPref::parse("sideways"), None);
        for p in [
            VideoOutputPref::Auto,
            VideoOutputPref::Gpu,
            VideoOutputPref::Direct,
        ] {
            assert_eq!(VideoOutputPref::parse(p.as_str()), Some(p));
            assert_eq!(VideoOutputPref::from_code(p.code()), p);
        }
    }

    #[test]
    fn memory_limits() {
        let meminfo = "MemTotal:        1843200 kB\nMemFree:          102400 kB\n";
        assert_eq!(parse_mem_total_kb(meminfo), Some(1_843_200));
        assert_eq!(parse_mem_total_kb("MemFree: 1 kB"), None);
        assert!(memory_limited(Some(1_843_200), false));
        assert!(!memory_limited(Some(8 << 20), false));
        assert!(memory_limited(Some(8 << 20), true));
        assert!(!memory_limited(None, false));
        assert!(!memory_limited(Some(0), false));
    }

    #[test]
    fn picture_settings_that_need_the_gpu() {
        let neutral = VideoRenderSettings::default();
        assert!(!needs_gl(&neutral));
        // Scaling and tone-mapping choices are not GL-only processing.
        assert!(!needs_gl(&VideoRenderSettings {
            high_quality_scaling: true,
            contrast_recovery: 0.0,
            ..neutral
        }));
        assert!(needs_gl(&VideoRenderSettings {
            sharpness: 0.3,
            ..neutral
        }));
        assert!(needs_gl(&VideoRenderSettings {
            deband: 0.5,
            ..neutral
        }));
        assert!(needs_gl(&VideoRenderSettings {
            brightness: 0.1,
            ..neutral
        }));
        assert!(needs_gl(&VideoRenderSettings {
            zoom: 1.5,
            ..neutral
        }));
        assert!(needs_gl(&VideoRenderSettings {
            aspect_override: Some(2.39),
            ..neutral
        }));
    }

    #[test]
    fn stale_leases_never_release_after_a_flush() {
        let mut book = LeaseBook::new();
        let a = book.issue();
        let b = book.issue();
        assert_eq!(book.outstanding(), 2);
        assert!(may_take_output(book.outstanding(), false));
        assert!(book.give_back(a, true));
        assert_eq!(book.outstanding(), 1);
        book.flushed();
        assert_eq!(book.outstanding(), 0);
        // `b`'s index may belong to a new picture now: hands off.
        assert!(!book.give_back(b, false));
        let c = book.issue();
        assert_ne!(b, c);
        assert!(book.give_back(c, false));
        assert_eq!((book.rendered, book.discarded, book.stale), (1, 1, 1));
        // Once closed nothing touches the codec, current generation or not.
        let d = book.issue();
        book.closed();
        assert!(book.is_closed());
        assert!(!book.give_back(d, true));
        assert_eq!(book.outstanding(), 0);
    }

    #[test]
    fn a_codec_that_worked_is_reopened_and_never_blamed() {
        // It never showed a picture: this decoder cannot do it.
        assert_eq!(after_failure(false, 0), CodecFailure::RefuseDecoder);
        assert_eq!(after_failure(false, 5), CodecFailure::RefuseDecoder);
        // In mid-film it gets its chances, then only this film goes on
        // with another output.
        for reopens in 0..MAX_REOPENS {
            assert_eq!(after_failure(true, reopens), CodecFailure::Reopen);
        }
        assert_eq!(after_failure(true, MAX_REOPENS), CodecFailure::LeaveStream);
    }

    #[test]
    fn a_television_shows_every_film_itself() {
        // 4 GB, a decoder with buffers to spare, SDR: the interface's window
        // is 1080p and stays at 60 Hz.
        let tv = DirectInputs {
            television: true,
            memory_limited: false,
            omx_decoder: false,
            transfer: TransferFunction::Sdr,
            ..auto_4k_tv()
        };
        assert!(decide(&tv).direct);
        assert!(decide(&DirectInputs { uhd: false, ..tv }).direct);
        // Not what it cannot do itself.
        for gpu in [
            DirectInputs {
                gl_processing: true,
                ..tv
            },
            DirectInputs {
                rotated: true,
                ..tv
            },
            DirectInputs {
                window_available: false,
                ..tv
            },
            DirectInputs {
                transfer: TransferFunction::Pq,
                display_shows_transfer: Some(false),
                ..tv
            },
        ] {
            assert!(!decide(&gpu).direct, "{gpu:?}");
        }
    }

    /// The refresh (counted from 0) SurfaceFlinger shows a buffer with this
    /// time on: the first one after it.
    fn shown_on(at: i64, r: Refreshes) -> i64 {
        (at - r.one_ns).div_euclid(r.period_ns) + 1
    }

    /// How many refreshes each picture of a film stays, its due times
    /// trembling by up to `noise` ns, begun `phase` ns after a refresh.
    fn stays(fps: f64, hz: f64, phase: i64, noise: i64, rounded: bool, drift: f64) -> Vec<i64> {
        let r = Refreshes {
            one_ns: 5_000_000_000,
            period_ns: (1e9 / hz) as i64,
        };
        let mut cadence = Cadence::default();
        let mut seed = 0x9E37_79B9_u32;
        let shown: Vec<i64> = (0..2000)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let tremble = i64::from(seed) % (2 * noise + 1) - noise;
                let pts = f64::from(i) / fps;
                let due = r.one_ns + phase + (pts * (1.0 + drift) * 1e9) as i64 + tremble;
                let pts = if rounded {
                    (pts * 1e3).round() / 1e3
                } else {
                    pts
                };
                shown_on(cadence.hand_over_at(pts, due, 1.0, 1.0 / fps, Some(r)), r)
            })
            .collect();
        // (The clock is still being followed at first.)
        shown[100..].windows(2).map(|w| w[1] - w[0]).collect()
    }

    #[test]
    fn a_trembling_clock_does_not_cost_a_picture_its_refresh() {
        const FILM: f64 = 24000.0 / 1001.0;
        // 24p on 60 Hz: 3 refreshes, 2, 3, 2, whatever the phase; the odd
        // times add up to one change of step in some seconds.
        for step in 0..40 {
            let phase = step * 16_666_667 / 40;
            for rounded in [false, true] {
                let stays = stays(FILM, 60.0, phase, 800_000, rounded, 0.0);
                assert!(stays.iter().all(|s| (2..=3).contains(s)), "{phase}");
                let same = stays.windows(2).filter(|w| w[0] == w[1]).count();
                // (23.976 to 60 is 2.5025: once in 200 pictures.)
                assert!(same <= 10, "{same} changes of step at {phase}");
            }
        }
        // A display in the film's own rate: one refresh each, but for the
        // one that the two clocks drift apart by in the whole time.
        for step in 0..40 {
            let phase = step * 41_708_333 / 40;
            let stays = stays(FILM, FILM, phase, 800_000, true, 50e-6);
            let odd = stays.iter().filter(|s| **s != 1).count();
            assert!(odd <= 1, "{odd} at {phase}");
        }
        // 25p on 60 Hz (2.4), 30p on 50 Hz (1.67), 60p on 60 Hz.
        for (fps, hz, most) in [(25.0, 60.0, 3), (30.0, 50.0, 2), (60.0, 60.0, 1)] {
            for step in 0..40 {
                let phase = step * (1e9 / hz) as i64 / 40;
                let stays = stays(fps, hz, phase, 400_000, false, 0.0);
                let wrong = stays
                    .iter()
                    .filter(|s| **s > most || **s < most - 1)
                    .count();
                assert!(wrong <= 1, "{fps} on {hz}: {wrong} at {phase}");
                let odd = stays.iter().filter(|s| **s < 1).count();
                assert_eq!(odd, 0, "a picture is never seen: {fps} on {hz} at {phase}");
            }
        }
    }

    #[test]
    fn a_jump_or_another_speed_starts_the_cadence_anew() {
        let mut c = Cadence::default();
        assert_eq!(
            c.hand_over_at(1.0, 1_000_000_000, 1.0, 0.04, None),
            1_000_000_000
        );
        // On time, a little off: mostly where the last one leads to.
        assert_eq!(
            c.hand_over_at(1.04, 1_041_600_000, 1.0, 0.04, None),
            1_040_100_000
        );
        // Twice as fast: half as long.
        let at = c.hand_over_at(1.08, 1_060_100_000, 2.0, 0.04, None);
        assert_eq!(at, 1_060_100_000);
        // Elsewhere in the film, and back.
        assert_eq!(
            c.hand_over_at(90.0, 2_000_000_000, 1.0, 0.04, None),
            2_000_000_000
        );
        assert_eq!(
            c.hand_over_at(5.0, 2_100_000_000, 1.0, 0.04, None),
            2_100_000_000
        );
        assert_eq!(c.hand_over_at(f64::NAN, 7, 1.0, 0.04, None), 7);
    }

    #[test]
    fn lending_is_capped_except_for_blocking_drains() {
        assert!(may_take_output(MAX_DIRECT_LEASES - 1, false));
        assert!(!may_take_output(MAX_DIRECT_LEASES, false));
        assert!(may_take_output(MAX_DIRECT_LEASES + 5, true));
    }

    #[test]
    fn release_times() {
        let now = 10_000_000_000;
        // On time: at its due time.
        assert_eq!(
            release_for(now + 16_000_000, 0, now),
            Release::At(now + 16_000_000)
        );
        // Due already (the clock clamps): now.
        assert_eq!(
            release_for(now - 5_000_000, 5_000_000, now),
            Release::At(now)
        );
        // Unknown due time: now.
        assert_eq!(release_for(0, 0, now), Release::At(now));
        // Far ahead: capped.
        assert_eq!(
            release_for(now + 5_000_000_000, 0, now),
            Release::At(now + MAX_RELEASE_AHEAD_NS)
        );
        // Late beyond the limit: dropped.
        assert_eq!(release_for(now, LATE_DROP_NS + 1, now), Release::Drop);
        assert_eq!(release_for(now, LATE_DROP_NS, now), Release::At(now));
    }

    #[test]
    fn display_sizes() {
        assert_eq!(display_size(3840, 2160, (1, 1)), (3840, 2160));
        assert_eq!(display_size(1440, 1080, (4, 3)), (1920, 1080));
        assert_eq!(display_size(720, 576, (16, 15)), (768, 576));
        assert_eq!(display_size(720, 480, (8, 9)), (720, 540));
        assert_eq!(display_size(0, 1080, (1, 1)), (0, 0));
        assert_eq!(display_size(1920, 1080, (0, 1)), (1920, 1080));
    }

    #[test]
    fn hdr_static_info_layout() {
        assert_eq!(hdr_static_info(&HdrMetadata::default()), None);
        let m = HdrMetadata {
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_max_luminance: Some(4000.0),
            mastering_min_luminance: Some(0.005),
            ..Default::default()
        };
        let info = hdr_static_info(&m).expect("info");
        assert_eq!(info[0], 0);
        assert!(info[1..17].iter().all(|&b| b == 0));
        let at = |i: usize| u16::from_le_bytes([info[i], info[i + 1]]);
        assert_eq!((at(17), at(19), at(21), at(23)), (4000, 50, 1000, 400));
        // Known primaries and white point are written, 0.00002 steps.
        let p3 = HdrMetadata {
            mastering_primaries: Some([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]]),
            mastering_white_point: Some([0.3127, 0.329]),
            ..m
        };
        let info = hdr_static_info(&p3).expect("info");
        let at = |i: usize| u16::from_le_bytes([info[i], info[i + 1]]);
        assert_eq!(
            (at(1), at(3), at(5), at(7), at(9), at(11)),
            (34000, 16000, 13250, 34500, 7500, 3000)
        );
        assert_eq!((at(13), at(15)), (15635, 16450));
        assert_eq!(at(17), 4000);
        let cll_only = hdr_static_info(&HdrMetadata {
            max_cll: Some(70_000),
            ..Default::default()
        })
        .expect("cll");
        assert_eq!(u16::from_le_bytes([cll_only[21], cll_only[22]]), u16::MAX);
    }

    #[test]
    fn display_hdr_report() {
        // Process-wide state: only this test touches it.
        assert_eq!(display_shows(TransferFunction::Pq), None);
        set_display_hdr(true, false);
        assert_eq!(display_shows(TransferFunction::Pq), Some(true));
        assert_eq!(display_shows(TransferFunction::Hlg), Some(false));
        assert_eq!(display_shows(TransferFunction::Sdr), Some(true));
        set_display_formats(DisplayFormats {
            hdr10_plus: true,
            dolby_vision: true,
            ..DisplayFormats::default()
        });
        // HDR10+ implies PQ.
        assert_eq!(display_shows(TransferFunction::Pq), Some(true));
        assert_eq!(display_shows(TransferFunction::Hlg), Some(false));
        let f = display_formats().expect("reported");
        // Read back, `hdr10` means PQ (which HDR10+ is).
        assert!(f.hdr10_plus && f.dolby_vision && f.hdr10 && !f.hlg);
        DISPLAY_HDR.store(0, Ordering::Relaxed);
        assert_eq!(display_formats(), None);
    }

    /// A Dolby Vision stream on a display that shows Dolby Vision, decoded
    /// by a `video/dolby-vision` decoder.
    fn dv_tablet(dolby_vision_ipt: bool) -> DirectInputs {
        DirectInputs {
            memory_limited: false,
            omx_decoder: false,
            uhd: false,
            dolby_vision_ipt,
            dv_native: true,
            ..auto_4k_tv()
        }
    }

    #[test]
    fn dolby_vision_decision_matrix() {
        for p5 in [true, false] {
            let dv = dv_tablet(p5);
            let d = decide(&dv);
            assert!(d.direct, "p5 {p5}: {d:?}");
            assert_eq!(d.reason, "Dolby Vision on a Dolby Vision display");
            // A display that lists Dolby Vision but not HDR10: still direct.
            let d = decide(&DirectInputs {
                display_shows_transfer: Some(false),
                ..dv
            });
            assert!(d.direct, "p5 {p5}, DV-only display: {d:?}");
            // An SDR-signalled Profile 5 track: still direct.
            assert!(
                decide(&DirectInputs {
                    transfer: TransferFunction::Sdr,
                    ..dv
                })
                .direct
            );
            // No window, the GPU preference, a rotated picture and picture
            // settings keep the GPU renderer.
            for gpu in [
                DirectInputs {
                    window_available: false,
                    ..dv
                },
                DirectInputs {
                    pref: VideoOutputPref::Gpu,
                    ..dv
                },
                DirectInputs {
                    rotated: true,
                    ..dv
                },
                DirectInputs {
                    gl_processing: true,
                    ..dv
                },
            ] {
                assert!(!decide(&gpu).direct, "p5 {p5}: {gpu:?}");
            }
            // Forced direct goes direct (as Dolby Vision, see dv_target).
            assert!(
                decide(&DirectInputs {
                    pref: VideoOutputPref::Direct,
                    ..dv
                })
                .direct
            );
        }
        // Profile 5 without a Dolby Vision display or decoder: the IPT
        // shader, also on an HDR10 display and when forced.
        let p5 = DirectInputs {
            dv_native: false,
            ..dv_tablet(true)
        };
        for pref in [VideoOutputPref::Auto, VideoOutputPref::Direct] {
            let d = decide(&DirectInputs { pref, ..p5 });
            assert!(!d.direct, "{pref:?}: {d:?}");
            assert_eq!(d.reason, "Dolby Vision Profile 5 needs the IPT shader");
        }
        // Profile 8 without Dolby Vision: its HDR10 base layer, direct on an
        // HDR10 display, tone-mapped elsewhere.
        let p8 = DirectInputs {
            dv_native: false,
            ..dv_tablet(false)
        };
        assert_eq!(decide(&p8).reason, "HDR picture on an HDR display");
        assert!(
            !decide(&DirectInputs {
                display_shows_transfer: Some(false),
                ..p8
            })
            .direct
        );
    }

    #[test]
    fn dolby_vision_levels() {
        assert_eq!(dv_level_for(1280, 720, 24.0), 1);
        assert_eq!(dv_level_for(1920, 1080, 23.976), 3);
        assert_eq!(dv_level_for(1920, 1080, 24.0), 3);
        assert_eq!(dv_level_for(1920, 1080, 0.0), 4);
        assert_eq!(dv_level_for(1920, 1080, 60.0), 5);
        assert_eq!(dv_level_for(3840, 2160, 23.976), 6);
        assert_eq!(dv_level_for(3840, 1600, 24.0), 6);
        assert_eq!(dv_level_for(3840, 2160, f64::NAN), 7);
        assert_eq!(dv_level_for(3840, 2160, 59.94), 9);
        assert_eq!(dv_level_for(3840, 2160, 120.0), 10);
        assert_eq!(dv_level_for(7680, 4320, 24.0), 11);
        assert_eq!(dv_level_for(7680, 4320, 240.0), 13);
        assert_eq!(dv_level_code(1), 0x1);
        assert_eq!(dv_level_code(6), 0x20);
        assert_eq!(dv_level_code(9), 0x100);
        assert_eq!(dv_level_code(10), 0x200);
        assert_eq!(dv_level_code(11), 0x400);
        assert_eq!(dv_profile_code(5), Some(0x20));
        assert_eq!(dv_profile_code(8), Some(0x100));
        assert_eq!(dv_profile_code(11), None);
    }

    #[test]
    fn dolby_vision_decoder_choice() {
        let decoders = [
            DolbyVisionDecoder {
                name: "c2.vendor.dolby.hd".into(),
                profile_levels: vec![(0x20, 0x10), (0x100, 0x10)],
            },
            DolbyVisionDecoder {
                name: "c2.vendor.dolby.uhd".into(),
                profile_levels: vec![(0x10, 0x100), (0x20, 0x100), (0x100, 0x100)],
            },
        ];
        // 1080p Profile 8: the first that takes it.
        let t = dv_target(&decoders, 8, dv_level_for(1920, 1080, 24.0)).unwrap();
        assert_eq!(
            t,
            DvTarget {
                name: "c2.vendor.dolby.hd".into(),
                profile_code: 0x100,
                level_code: 0x4,
                single_layer: false,
            }
        );
        // 4K Profile 5: only the UHD one.
        let t = dv_target(&decoders, 5, dv_level_for(3840, 2160, 24.0)).unwrap();
        assert_eq!(t.name, "c2.vendor.dolby.uhd");
        assert_eq!((t.profile_code, t.level_code), (0x20, 0x20));
        // A Blu-ray's two layers go as one where profile 7 is not listed.
        let t = dv_target(&decoders, 7, 6).unwrap();
        assert_eq!(
            (t.name.as_str(), t.profile_code),
            ("c2.vendor.dolby.uhd", 0x100)
        );
        assert!(t.single_layer);
        assert_eq!(dv_target(&decoders[..1], 7, 6), None);
        // Above every listed level, profiles that are not HEVC-based, and no
        // decoders: none.
        assert_eq!(
            dv_target(&decoders, 8, dv_level_for(3840, 2160, 120.0)),
            None
        );
        assert_eq!(dv_target(&decoders, 9, 3), None);
        assert_eq!(dv_target(&decoders, 10, 3), None);
        assert_eq!(dv_target(&[], 8, 3), None);
        // A decoder that lists profile 7 takes it, enhancement layer and all.
        let p7 = [DolbyVisionDecoder {
            name: "OMX.vendor.dvhe.dtb".into(),
            profile_levels: vec![(0x80, 0x100)],
        }];
        let t = dv_target(&p7, 7, 6).unwrap();
        assert_eq!((t.profile_code, t.single_layer), (0x80, false));
    }

    #[test]
    fn direct_signals() {
        let all = Some(DisplayFormats {
            hdr10: true,
            hlg: true,
            hdr10_plus: true,
            dolby_vision: true,
        });
        let hdr10_only = Some(DisplayFormats {
            hdr10: true,
            ..DisplayFormats::default()
        });
        use DirectSignal as S;
        assert_eq!(
            S::for_transfer(TransferFunction::Pq, true, all),
            S::Hdr10Plus
        );
        assert_eq!(S::for_transfer(TransferFunction::Pq, false, all), S::Hdr10);
        assert_eq!(
            S::for_transfer(TransferFunction::Pq, true, hdr10_only),
            S::Hdr10
        );
        assert_eq!(S::for_transfer(TransferFunction::Hlg, false, all), S::Hlg);
        assert_eq!(
            S::for_transfer(TransferFunction::Hlg, false, hdr10_only),
            S::Sdr
        );
        assert_eq!(S::for_transfer(TransferFunction::Pq, false, None), S::Sdr);
        assert_eq!(S::for_transfer(TransferFunction::Sdr, false, all), S::Sdr);
        for s in [S::Sdr, S::Hdr10, S::Hdr10Plus, S::Hlg, S::DolbyVision] {
            assert_eq!(S::from_code(s.code()), s);
            assert_eq!(s.is_hdr(), s != S::Sdr);
        }
    }
}
