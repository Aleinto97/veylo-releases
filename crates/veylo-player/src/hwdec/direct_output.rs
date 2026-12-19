//! Direct-to-display video output ("direct surface" mode), the parts that
//! need no FFI: when to use it, the bookkeeping of the codec output buffers
//! it lends out, when a lent picture is shown or dropped, and the hand-over
//! of the display's window between the GL presenter and the decoder.
//!
//! In direct mode Android's MediaCodec decodes straight into the
//! SurfaceView's window (the vendor's compressed buffer format, a hardware
//! overlay, no GPU work): the decoder hands the engine [`crate::ZeroCopyFrame`]s
//! whose `dmabuf.direct` lease names an output buffer, and the host's frame
//! pump releases it with `AMediaCodec_releaseOutputBufferAtTime` at its due
//! time on `CLOCK_MONOTONIC` (SurfaceFlinger then shows it on the right
//! refresh), or drops the lease, which releases it unrendered (late,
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
/// What the display shows: bit 0 known, bit 1 HDR10 (PQ), bit 2 HLG.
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

/// The display's HDR formats (Android: `Display.getHdrCapabilities`).
pub fn set_display_hdr(hdr10: bool, hlg: bool) {
    let bits = 1 | u8::from(hdr10) << 1 | u8::from(hlg) << 2;
    DISPLAY_HDR.store(bits, Ordering::Relaxed);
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
    /// The device decodes Dolby Vision itself (not used by MediaCodec's
    /// HEVC path yet: always false there).
    pub dv_native: bool,
    /// The stream's transfer.
    pub transfer: TransferFunction,
    /// The display shows that transfer (`None`: unknown).
    pub display_shows_transfer: Option<bool>,
    /// The system tone-maps HDR for an SDR display.
    pub system_tone_maps: bool,
    /// The picture settings need the GPU ([`needs_gl`]).
    pub gl_processing: bool,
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
/// shader unless the device decodes Dolby Vision). With "Direct" chosen
/// that is all; on "Auto" it is used where the GPU paths fall short:
/// memory-limited devices, and 4K-class streams whose zero-copy output is
/// out of reach (refused before, no GPU import, or a vendor OMX decoder),
/// where the alternative is a CPU copy far too slow for 4K — but not for
/// HDR the display cannot show (the GPU renderer tone-maps) or when the
/// picture settings need the GPU.
pub fn decide(i: &DirectInputs) -> Decision {
    if !i.window_available {
        return Decision::gpu("no display window to hand over");
    }
    if i.pref == VideoOutputPref::Gpu {
        return Decision::gpu("video output set to GPU");
    }
    if i.dolby_vision_ipt && !i.dv_native {
        return Decision::gpu("Dolby Vision Profile 5 needs the IPT shader");
    }
    if i.pref == VideoOutputPref::Direct {
        return Decision::direct("video output set to direct");
    }
    if i.hdr_needs_gl() {
        return Decision::gpu("HDR on a display without it needs tone mapping");
    }
    if i.gl_processing {
        return Decision::gpu("picture settings need the GPU");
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
        }
    }

    #[test]
    fn the_tv_goes_direct_for_4k_hdr() {
        let d = decide(&auto_4k_tv());
        assert!(d.direct, "{d:?}");
    }

    #[test]
    fn auto_reasons_to_go_direct() {
        let big_phone = DirectInputs {
            memory_limited: false,
            omx_decoder: false,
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
        DISPLAY_HDR.store(0, Ordering::Relaxed);
    }
}
