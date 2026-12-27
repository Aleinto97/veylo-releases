//! The presenter's macOS output (a child of `presenter.rs`): decoded pictures on a system video
//! layer under the UI.
//!
//! On eframe's wgpu (Metal) renderer the window carries an `AVSampleBufferDisplayLayer` below
//! the UI's own layer ([`VideoLayer`]). The session asks the engine for zero-copy pictures
//! (`prefer_dmabuf`), VideoToolbox hands its IOSurface-backed pixel buffers on as they are, and
//! [`MacOutput::offer`] decides for each one (`video_output_macos::decide`):
//!
//! - the layer shows it: the buffer is tagged with the stream's colour and HDR metadata and
//!   enqueued, nothing is locked, copied or drawn, and the window server shows PQ and HLG as
//!   HDR (EDR) on a screen with headroom. The UI leaves the picture's rectangle transparent
//!   ([`VideoPresenter::under_layer_active`]) and is not repainted for the picture's sake;
//! - or the GPU renderer draws it: the buffer goes through the presenter's slot as it is, and
//!   the renderer samples its planes where they lie (`EmbeddedRenderer::import`; a GPU that
//!   refuses gets copies). This is the path of picture settings off neutral, Dolby Vision
//!   Profile 5, rotated pictures and HDR on a screen without headroom (tone-mapped by the
//!   shader), in the same session, picture by picture.
//!
//! A software decoder's HDR pictures are copied into pixel buffers (one copy, like a texture
//! upload) so they reach the layer and leave as HDR too.
//!
//! The decision is taken again on the UI thread every frame ([`MacOutput::sync`]) for the
//! picture on screen, so a picture setting changed while paused, or the window moved to a screen
//! without headroom, moves that very picture to the GPU path. One log line says what the output
//! is and why the better path was declined, at the start of playback and whenever it changes.

use super::*;
use std::time::Instant;
use veylo_player::hwdec::direct_output::video_output_pref;
use veylo_player::hwdec::pixel_buffer_macos::{copy_to_cpu, PixelBufferPool};
use veylo_player::hwdec::video_output_macos::{
    self as policy, BufferLedger, HdrPref, OnScreen, OutputDecision, OutputInputs, ScreenHeadroom,
};
use veylo_player::hwdec::{DRM_FORMAT_NV12, DRM_FORMAT_P010};
use veylo_player::render::video_layer_macos::VideoLayer;
use veylo_player::render::{display_size, DrawPath, HdrToneMapMode, SDR_REFERENCE_WHITE_NITS};
use veylo_player::{ColorSpace, DmaBufExport, PixelFormat, ZeroCopyFrame};

/// Why the OpenGL renderer has no layer: its window surface cannot be seen through.
const ON_OPENGL: &str = word!("the OpenGL renderer draws the picture itself");
const SURFACE_OPAQUE: &str = word!("the window's surface is not see-through");
const NO_LAYER: &str = word!("the system video layer could not be made");

/// What the last picture's output was, for the log, the stats HUD and the profile lines.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Status {
    decision: OutputDecision,
    /// The picture is a decoder pixel buffer (else a CPU picture).
    hardware: bool,
    transfer: TransferFunction,
    ten_bit: bool,
    peak_nits: Option<f32>,
}

/// A picture's part in the decision, kept with the picture on screen.
#[derive(Clone, Copy, Debug)]
struct Traits {
    transfer: TransferFunction,
    color_space: ColorSpace,
    rotated: bool,
    hardware: bool,
    ten_bit: bool,
    peak_nits: Option<f32>,
}

impl Traits {
    fn of(frame: &EngineFrame) -> Self {
        match frame {
            EngineFrame::Cpu(f) => Self {
                transfer: f.transfer,
                color_space: f.color_space,
                rotated: !f.rotation_deg.is_multiple_of(360),
                hardware: false,
                ten_bit: f.format == PixelFormat::P010,
                peak_nits: f.hdr_metadata.peak_nits(),
            },
            EngineFrame::ZeroCopy(z) => Self::of_zero_copy(z),
        }
    }

    fn of_zero_copy(z: &ZeroCopyFrame) -> Self {
        Self {
            transfer: z.transfer,
            color_space: z.color_space,
            rotated: !z.rotation_deg.is_multiple_of(360),
            // Zero-copy means the window server shows the decoder's own IOSurface.
            hardware: z
                .dmabuf
                .pixel_buffer
                .as_ref()
                .is_some_and(|p| p.has_iosurface()),
            ten_bit: z.format == PixelFormat::P010,
            peak_nits: z.hdr_metadata.peak_nits(),
        }
    }
}

/// The picture on screen and whether it came from the decoder as it is.
struct Shown {
    frame: ZeroCopyFrame,
    hardware: bool,
}

/// What [`MacOutput::offer`] did with a picture.
pub(super) enum Offer {
    /// The layer shows it. `wake`: the UI should repaint (the output changed, or pictures wake
    /// it for its subtitles). `replaced` is the picture it took the place of, to drop outside
    /// the presenter's lock.
    Shown {
        wake: bool,
        replaced: Option<ZeroCopyFrame>,
    },
    /// The GPU path draws it.
    Gpu(EngineFrame),
}

/// What [`MacOutput::sync`] asks of its caller.
#[derive(Default)]
pub(super) struct Synced {
    /// The output changed: one more frame.
    pub repaint: bool,
    /// A picture that left the screen, to drop outside the presenter's lock.
    pub dropped: Option<ZeroCopyFrame>,
}

pub(super) struct MacOutput {
    layer: Option<VideoLayer>,
    /// Why there is no layer at all.
    unavailable: Option<&'static str>,
    /// Pixel buffers for CPU pictures.
    pool: PixelBufferPool,
    on_screen: OnScreen<Shown>,
    /// The newest picture went to the layer.
    active: bool,
    /// The layer's last picture waits for the GPU's first one to cover it.
    leaving: bool,
    /// The window is drawn by wgpu on Metal, which reads pixel buffers itself.
    metal: bool,
    /// The layer shows the picture and the UI leaves its rectangle clear (as of the last
    /// [`Self::sync`]).
    under: bool,
    /// The layer refused a picture in this session.
    failed: bool,
    /// The window's Metal layer was checked to be see-through.
    clear_checked: bool,
    screen: ScreenHeadroom,
    status: Option<Status>,
    logged: Option<(OutputDecision, bool, TransferFunction, bool)>,
    /// Display size of the picture on the layer.
    picture: (u32, u32),
    fit: FitMode,
    /// The last enqueue and the last copy of a CPU picture into a pixel buffer.
    enqueue_ms: f32,
    copy_ms: f32,
}

/// `VEYLO_VIDEO_OUTPUT` and `VEYLO_HDR`, read once.
fn env_prefs() -> &'static (Option<String>, Option<String>) {
    static ENV: std::sync::OnceLock<(Option<String>, Option<String>)> = std::sync::OnceLock::new();
    ENV.get_or_init(|| {
        let read = |key: &str, values: &str, parses: fn(&str) -> bool| {
            let v = std::env::var(key).ok()?;
            if !parses(&v) {
                eprintln!("veylo: {key} is not one of {values}; using the setting");
            }
            Some(v)
        };
        (
            read("VEYLO_VIDEO_OUTPUT", "auto, gpu, direct", |v| {
                veylo_player::hwdec::direct_output::VideoOutputPref::parse(v).is_some()
            }),
            read("VEYLO_HDR", "auto, off", |v| HdrPref::parse(v).is_some()),
        )
    })
}

/// What only the GPU renderer does on this path: picture controls off neutral, zoom, pan and a
/// forced aspect ratio. (Sharpening and debanding are the OpenGL renderer's alone.)
fn needs_gpu(s: &VideoRenderSettings) -> bool {
    !s.picture_controls_neutral() || !s.view_neutral()
}

/// The display line's words: `unavailable` is why there is no video layer (the picture is then
/// always SDR), `screen` the screen's EDR headroom.
fn summary_words(unavailable: Option<&'static str>, screen: ScreenHeadroom) -> (String, String) {
    if let Some(why) = unavailable.map(crate::lang::say) {
        return (
            "SDR".into(),
            tr!("HDR videos are tone-mapped to SDR: {why}."),
        );
    }
    if !screen.shows_hdr() {
        return (
            "SDR".into(),
            tr!("HDR is tone-mapped for this surface.").into(),
        );
    }
    (
        "HDR (EDR)".into(),
        tr!(
            "HDR videos play in HDR, up to {:.1}x SDR white on this screen.",
            screen.potential
        ),
    )
}

impl MacOutput {
    fn without_layer(why: &'static str) -> Self {
        Self {
            layer: None,
            unavailable: Some(why),
            pool: PixelBufferPool::default(),
            on_screen: OnScreen::default(),
            active: false,
            leaving: false,
            metal: false,
            under: false,
            failed: false,
            clear_checked: false,
            screen: ScreenHeadroom::SDR,
            status: None,
            logged: None,
            picture: (0, 0),
            fit: FitMode::Fit,
            enqueue_ms: 0.,
            copy_ms: 0.,
        }
    }

    /// No window (tests, the RGBA fallback alone) or the OpenGL renderer.
    pub(super) fn none() -> Self {
        Self::without_layer(ON_OPENGL)
    }

    /// The output of the window eframe just made on its wgpu renderer: a video layer under its
    /// Metal layer when the surface was made see-through (`gpu.rs`). Main thread.
    pub(super) fn on_wgpu(cc: &eframe::CreationContext<'_>) -> Self {
        Self {
            metal: true,
            ..Self::with_layer(cc)
        }
    }

    fn with_layer(cc: &eframe::CreationContext<'_>) -> Self {
        use wgpu::rwh::{HasWindowHandle, RawWindowHandle};
        if !crate::gpu::surface_is_clear() {
            return Self::without_layer(SURFACE_OPAQUE);
        }
        let view = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::AppKit(h)) => h.ns_view.as_ptr(),
            _ => std::ptr::null_mut(),
        };
        // SAFETY: eframe's window is alive and this is the main thread (`App::new`).
        match unsafe { VideoLayer::attach(view) } {
            Ok(layer) => {
                let mut out = Self::without_layer(NO_LAYER);
                out.screen = layer.screen_headroom();
                out.layer = Some(layer);
                out.unavailable = None;
                out
            }
            Err(e) => {
                eprintln!("veylo: no system video layer ({e}): pictures are drawn by the GPU");
                Self::without_layer(NO_LAYER)
            }
        }
    }

    /// Whether sessions should ask the engine for zero-copy pictures: the layer takes them, and
    /// so does the GPU renderer beside it.
    pub(super) fn wants_buffers(&self) -> bool {
        self.metal
    }

    /// Whether the layer is the first choice for a picture.
    pub(super) fn prefers_layer(&self) -> bool {
        let gpu = veylo_player::hwdec::direct_output::VideoOutputPref::Gpu;
        self.layer.is_some() && self.prefs().0 != gpu
    }

    /// A picture for the GPU path is in the presenter's slot: the layer's gives way to it.
    pub(super) fn leave_layer(&mut self) {
        self.active = false;
    }

    fn prefs(&self) -> (veylo_player::hwdec::direct_output::VideoOutputPref, HdrPref) {
        let (output, hdr) = env_prefs();
        (
            policy::effective_output_pref(output.as_deref(), video_output_pref()),
            policy::effective_hdr_pref(hdr.as_deref(), true),
        )
    }

    fn decide(&self, t: Traits, settings: &VideoRenderSettings, failed: bool) -> OutputDecision {
        let (pref, hdr_pref) = self.prefs();
        policy::decide(&OutputInputs {
            pref,
            hdr_pref,
            layer_unavailable: self.unavailable,
            layer_failed: failed,
            screen: self.screen,
            transfer: t.transfer,
            color_space: t.color_space,
            rotated: t.rotated,
            gpu_processing: needs_gpu(settings),
            hardware_buffer: t.hardware,
        })
    }

    /// Remember the output of the newest picture and say so when it changed.
    fn note(&mut self, decision: OutputDecision, t: Traits) {
        self.status = Some(Status {
            decision,
            hardware: t.hardware,
            transfer: t.transfer,
            ten_bit: t.ten_bit,
            peak_nits: t.peak_nits,
        });
        let key = (decision, t.hardware, t.transfer, self.screen.shows_hdr());
        if self.logged != Some(key) {
            self.logged = Some(key);
            eprintln!(
                "veylo: video output: {}",
                policy::describe(&decision, t.hardware, t.transfer, self.screen)
            );
        }
    }

    /// A new picture from the session's frame thread: onto the layer, or back for the GPU
    /// path.
    pub(super) fn offer(
        &mut self,
        frame: EngineFrame,
        settings: &VideoRenderSettings,
        counters: &mut PresenterCounters,
    ) -> Offer {
        let traits = Traits::of(&frame);
        let mut decision = self.decide(traits, settings, self.failed);
        let mut frame = frame;
        if decision.layer {
            match self.show(frame, decision.hdr(), traits.hardware) {
                Ok(replaced) => {
                    counters.uploaded += 1;
                    counters.drawn += 1;
                    if traits.hardware {
                        counters.dmabuf_draws += 1;
                    } else {
                        counters.cpu_draws += 1;
                    }
                    let changed = !std::mem::replace(&mut self.active, true)
                        || self.status.map(|s| s.decision) != Some(decision);
                    self.note(decision, traits);
                    return Offer::Shown {
                        wake: changed,
                        replaced: replaced.map(|s| s.frame),
                    };
                }
                Err(refused) => {
                    let (back, why) = *refused;
                    // Once per session: the GPU path takes every picture from here on.
                    self.failed = true;
                    eprintln!(
                        "veylo: the system video layer cannot show this stream ({}); \
                         its pictures are drawn by the GPU",
                        crate::backend::redact_diagnostic(&why)
                    );
                    decision = self.decide(traits, settings, true);
                    frame = back;
                }
            }
        }
        // (The caller gives the layer up once the picture is where the UI finds it.)
        self.note(decision, traits);
        Offer::Gpu(frame)
    }

    /// Enqueue `frame` on the layer. The picture it replaced, or the frame back with the
    /// reason.
    fn show(
        &mut self,
        frame: EngineFrame,
        hdr: bool,
        hardware: bool,
    ) -> Result<Option<Shown>, Box<(EngineFrame, String)>> {
        let mut frame = match frame {
            EngineFrame::ZeroCopy(z) => z,
            EngineFrame::Cpu(f) => {
                let started = Instant::now();
                match self.pool.upload(&f) {
                    Ok(image) => {
                        self.copy_ms = started.elapsed().as_secs_f32() * 1000.;
                        ZeroCopyFrame {
                            dmabuf: DmaBufExport {
                                width: f.width,
                                height: f.height,
                                fourcc: if f.format == PixelFormat::P010 {
                                    DRM_FORMAT_P010
                                } else {
                                    DRM_FORMAT_NV12
                                },
                                modifier: 0,
                                planes: Vec::new(),
                                pixel_buffer: Some(image),
                            },
                            display_width: f.width,
                            display_height: f.height,
                            pts_secs: f.pts_secs,
                            format: f.format,
                            color_space: f.color_space,
                            transfer: f.transfer,
                            color_range: f.color_range,
                            hdr_metadata: f.hdr_metadata,
                            sar: f.sar,
                            rotation_deg: f.rotation_deg,
                            crop_origin: (0, 0),
                            chroma_location: f.chroma_location,
                            deinterlace: None,
                            surface_lease: None,
                            dovi: f.dovi.clone(),
                        }
                    }
                    Err(e) => return Err(Box::new((EngineFrame::Cpu(f), e.to_string()))),
                }
            }
        };
        if hardware {
            self.copy_ms = 0.;
        }
        let Some(tags) = policy::color_tags(frame.color_space, frame.transfer) else {
            return Err(Box::new((
                EngineFrame::ZeroCopy(frame),
                "no colour tags for it".into(),
            )));
        };
        let (transfer, hdr_metadata) = (frame.transfer, frame.hdr_metadata);
        let (Some(layer), Some(image)) = (self.layer.as_mut(), frame.dmabuf.pixel_buffer.as_mut())
        else {
            return Err(Box::new((
                EngineFrame::ZeroCopy(frame),
                "no pixel buffer".into(),
            )));
        };
        image.tag(tags, transfer, &hdr_metadata);
        let started = Instant::now();
        if let Err(e) = layer.enqueue(image, hdr) {
            return Err(Box::new((EngineFrame::ZeroCopy(frame), e)));
        }
        self.enqueue_ms = started.elapsed().as_secs_f32() * 1000.;
        self.picture = display_size(
            frame.display_width,
            frame.display_height,
            frame.sar,
            frame.rotation_deg,
        );
        Ok(self.on_screen.show(Shown { frame, hardware }))
    }

    /// The UI thread's turn, once per frame before anything is painted: follow the screen,
    /// move the picture on screen to the GPU path when it no longer belongs on the layer, and
    /// place or hide the layer. `view_px` is the window's size in pixels.
    pub(super) fn sync(
        &mut self,
        view_px: (f32, f32),
        settings: &VideoRenderSettings,
        slot: &mut Option<EngineFrame>,
        fresh: &mut bool,
        takes_buffers: bool,
        counters: &mut PresenterCounters,
    ) -> Synced {
        let mut out = Synced::default();
        let Some(screen) = self.layer.as_ref().map(VideoLayer::screen_headroom) else {
            return out;
        };
        self.screen = screen;
        if self.active && !self.clear_checked {
            self.clear_checked = true;
            if !self.layer.as_ref().is_some_and(VideoLayer::ui_is_clear) {
                // Nothing under an opaque UI layer would ever be seen.
                eprintln!("veylo: the window's Metal layer is opaque: no system video layer");
                self.unavailable = Some(SURFACE_OPAQUE);
            }
        }
        if self.active {
            if let Some(shown) = self.on_screen.get() {
                let mut traits = Traits::of_zero_copy(&shown.frame);
                traits.hardware = shown.hardware;
                let decision = self.decide(traits, settings, self.failed);
                if !decision.layer {
                    // The very picture on screen goes to the GPU path (also while paused).
                    let picture = match takes_buffers {
                        true => Ok(EngineFrame::ZeroCopy(same_picture(&shown.frame))),
                        false => copy_to_cpu(&shown.frame).map(EngineFrame::Cpu),
                    };
                    match picture {
                        Ok(picture) => {
                            *slot = Some(picture);
                            *fresh = true;
                        }
                        Err(_) => counters.import_failures += 1,
                    }
                    self.active = false;
                    self.note(decision, traits);
                } else if self.status.map(|s| s.decision) != Some(decision) {
                    // Still on the layer, differently (the screen's headroom came or went).
                    self.note(decision, traits);
                }
            }
        }
        let was_under = self.under;
        let Some(layer) = self.layer.as_mut() else {
            return out;
        };
        if self.active {
            let scale = layer.scale();
            let rect = policy::layer_rect(
                (f64::from(view_px.0), f64::from(view_px.1)),
                self.picture,
                self.fit,
            )
            .map(|r| r.scaled(1.0 / scale));
            layer.place(rect);
            self.under = rect.is_some();
            self.leaving = false;
        } else {
            // This pass draws over the layer's picture, which can be seen until that is on the
            // screen: it goes with the next pass.
            let covered = layer.placed().is_none() || std::mem::take(&mut self.leaving);
            if covered {
                if layer.placed().is_some() {
                    layer.place(None);
                    layer.flush();
                }
                out.dropped = self.on_screen.clear().map(|s| s.frame);
            } else {
                self.leaving = true;
                out.repaint = true;
            }
            self.under = false;
        }
        out.repaint |= was_under != self.under;
        out
    }

    pub(super) fn under(&self) -> bool {
        self.under
    }

    pub(super) fn set_view(&mut self, fit: FitMode) -> bool {
        std::mem::replace(&mut self.fit, fit) != fit
    }

    /// A new session (or the end of one): the layer is emptied and may be tried again. The
    /// picture that was on screen, to drop outside the presenter's lock.
    pub(super) fn reset(&mut self) -> Option<ZeroCopyFrame> {
        self.active = false;
        self.leaving = false;
        self.under = false;
        self.failed = false;
        self.status = None;
        self.logged = None;
        self.enqueue_ms = 0.;
        self.copy_ms = 0.;
        if let Some(layer) = self.layer.as_mut() {
            layer.flush();
        }
        self.on_screen.clear().map(|s| s.frame)
    }

    /// The output in words, for the stats HUD and the diagnostics report.
    pub(super) fn note_text(&self) -> Option<String> {
        let s = self.status?;
        Some(policy::describe(
            &s.decision,
            s.hardware,
            s.transfer,
            self.screen,
        ))
    }

    /// The Settings screen's display line (name, about): what the screen under the window does
    /// with HDR now.
    pub(super) fn display_summary(&self) -> (String, String) {
        summary_words(self.unavailable, self.screen)
    }
    pub(super) fn shows_hdr(&self) -> bool {
        self.unavailable.is_none() && self.screen.shows_hdr()
    }

    /// Whether the newest picture left as HDR.
    pub(super) fn hdr_out(&self) -> bool {
        self.active && self.status.is_some_and(|s| s.decision.hdr())
    }

    /// How the last picture reached the screen while the layer shows it (`None` on the GPU
    /// path, which reports its own).
    pub(super) fn draw_info(&self, settings: &VideoRenderSettings) -> Option<DrawInfo> {
        let s = self.status.filter(|_| self.active)?;
        let zero_copy = s.decision.zero_copy(s.hardware);
        Some(DrawInfo {
            path: DrawPath::SystemLayer { zero_copy },
            upload_ms: if zero_copy { 0. } else { self.copy_ms },
            import_ms: self.enqueue_ms,
            gpu_ms: None,
            tone_map: if s.decision.hdr() {
                HdrToneMapMode::Passthrough
            } else {
                settings.hdr_tone_map
            },
            passthrough: s.decision.hdr(),
            target_nits: settings.hdr_target_nits,
            source_peak_nits: s.peak_nits.unwrap_or(SDR_REFERENCE_WHITE_NITS),
            output_gamut: settings.output_gamut,
            perceptual_gamut: settings.perceptual_gamut,
            ten_bit_upload: s.ten_bit && !zero_copy,
        })
    }
}

/// `z` once more: the same pixel buffer, held twice.
fn same_picture(z: &ZeroCopyFrame) -> ZeroCopyFrame {
    ZeroCopyFrame {
        dmabuf: DmaBufExport {
            width: z.dmabuf.width,
            height: z.dmabuf.height,
            fourcc: z.dmabuf.fourcc,
            modifier: z.dmabuf.modifier,
            planes: Vec::new(),
            pixel_buffer: z.dmabuf.pixel_buffer.clone(),
        },
        display_width: z.display_width,
        display_height: z.display_height,
        pts_secs: z.pts_secs,
        format: z.format,
        color_space: z.color_space,
        transfer: z.transfer,
        color_range: z.color_range,
        hdr_metadata: z.hdr_metadata,
        sar: z.sar,
        rotation_deg: z.rotation_deg,
        crop_origin: z.crop_origin,
        chroma_location: z.chroma_location,
        deinterlace: z.deinterlace,
        surface_lease: None,
        dovi: z.dovi.clone(),
    }
}

/// The `VEYLO_PROFILE` line of the pixel buffers alive: `live` stays small (the decoder's
/// reorder queue, the engine's queue, the picture on screen) and returns to 0 when a session
/// ends; a number that only grows is a leak.
pub(super) fn buffers_line() -> String {
    let c = BufferLedger::shared().counts();
    format!(
        "Veylo playback buffers live={} peak={} total={}",
        c.live, c.peak, c.total
    )
}

/// A zero-copy picture for the GPU path: its pixels copied out of the pixel buffer.
pub(super) fn to_cpu(frame: EngineFrame) -> Result<EngineFrame, String> {
    match frame {
        EngineFrame::ZeroCopy(z) => copy_to_cpu(&z)
            .map(EngineFrame::Cpu)
            .map_err(|e| e.to_string()),
        cpu => Ok(cpu),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_line_says_what_happens_to_hdr() {
        let edr = ScreenHeadroom::new(4.0, 1.0);
        assert_eq!(summary_words(Some(ON_OPENGL), edr).0, "SDR");
        assert_eq!(summary_words(None, ScreenHeadroom::SDR).0, "SDR");
        let (name, about) = summary_words(None, edr);
        assert_eq!(name, "HDR (EDR)");
        assert!(about.contains("4.0x"), "{about}");
    }
}
