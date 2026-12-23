//! Android: the player session's use of the video layer under the interface
//! (`video_layer_android.rs`): keeping it up, handing direct pictures to the display at their
//! time, placing it where the picture belongs, and letting a stream choose its output again
//! when what that choice looks at changed.

use crate::presenter::VideoPresenter;
use crate::video_layer::{self, FrameInterval};
use crate::video_layer_android as layer;
use std::sync::Arc;
use std::time::{Duration, Instant};
use veylo_player::engine::{
    EngineCommand as Cmd, EngineFrame, EngineState, PlayerHandle, StateWatch,
};
use veylo_player::hwdec::direct_output::{self as policy, DirectSignal, Release, VideoOutputPref};
use veylo_player::sync::MasterClock;
use veylo_player::{ColorSpace, FitMode, TransferFunction};

/// A stream chooses its output again at most this often.
const RESEEK_EVERY: Duration = Duration::from_millis(1500);

/// While the display shows the pictures, the interface looks at the time this often; what changes
/// sooner (a caption) wakes it at once. Drawing it for every picture would only cost the device.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// The "Video output" setting (`VEYLO_VIDEO_OUTPUT` overrides it; on a device,
/// `setprop debug.veylo.video_output` does, see the player crate).
pub fn apply_preference(saved: &str) {
    let pref = std::env::var("VEYLO_VIDEO_OUTPUT")
        .ok()
        .and_then(|v| VideoOutputPref::parse(&v))
        .or_else(|| VideoOutputPref::parse(saved))
        .unwrap_or_default();
    if policy::video_output_pref() != pref {
        policy::set_video_output_pref(pref);
        policy::policy_changed();
    }
}

/// Whether the decoder should be asked for its own buffers although the GPU presenter cannot
/// import them (a television's GL, an emulator's): direct output needs no import. The decoder
/// is told that the GPU cannot, so a stream that does not go direct decodes to system memory
/// exactly as before.
pub(super) fn direct_only(presenter: &VideoPresenter) -> bool {
    if presenter.supports_dmabuf_import() {
        return false;
    }
    veylo_player::hwdec::android_image::set_gpu_import_supported(false);
    true
}

/// What became of a picture the engine handed over (matched at once: the frame passes through
/// unboxed).
#[allow(clippy::large_enum_variant)]
pub(super) enum Pumped {
    /// Released to the layer (or dropped as late). The interface looks again after this long.
    Layer(Option<Duration>),
    /// Not a direct picture: the GPU presenter draws it.
    Gpu(EngineFrame),
}

/// Direct output's frame pump: a picture still in its MediaCodec output buffer is released to
/// the display at its due time (`releaseOutputBufferAtTime`), or unrendered when it is too
/// late. The engine hands pictures over a little ahead of their time (the present lead), so
/// each one reaches the screen on the refresh it belongs to.
pub(super) struct DirectPump {
    clock: Arc<MasterClock>,
    interval: FrameInterval,
    lead: f64,
    state: StateWatch,
    /// The captions the interface last heard of; `None` while the GPU draws the pictures.
    caption: Option<u64>,
}

impl DirectPump {
    pub(super) fn new(clock: Arc<MasterClock>, state: StateWatch) -> Self {
        Self {
            clock,
            interval: FrameInterval::default(),
            lead: 0.0,
            state,
            caption: None,
        }
    }

    /// When the interface looks again after a picture on the layer: at once (`None`) for the
    /// first one and when the captions changed, else at the next [`LOOK_EVERY`].
    fn next_look(&mut self) -> Option<Duration> {
        let caption = caption_of(&self.state.state_arc());
        (self.caption.replace(caption) == Some(caption)).then_some(LOOK_EVERY)
    }

    fn set_lead(&mut self, lead: f64) {
        if (lead - self.lead).abs() > 0.0005 {
            self.lead = lead;
            self.clock.set_present_lead(lead);
        }
    }

    pub(super) fn present(&mut self, mut frame: EngineFrame) -> Pumped {
        let lease = match &mut frame {
            EngineFrame::ZeroCopy(zc) => zc.dmabuf.direct.take(),
            EngineFrame::Cpu(_) => None,
        };
        let Some(lease) = lease else {
            // The GPU presenter shows a picture when it gets it.
            self.set_lead(0.0);
            self.caption = None;
            return Pumped::Gpu(frame);
        };
        drop(frame);
        let pts = lease.pts_secs();
        let (now_media, speed, paused) = self.clock.snapshot();
        let speed = speed.max(0.01);
        // The interval is in media seconds; the lead is wall time.
        let interval = self.interval.note(pts) / speed;
        let hz = f64::from(layer::display().refresh_hz);
        // At least a 60 Hz refresh: many devices (Honor's tablets among them) drop the panel to
        // 60 Hz while HDR video plays and still report their 120 Hz mode, and a lead sized for
        // 120 Hz then misses the compositor's latch on every other 60 fps picture. Handing a
        // picture over earlier costs nothing: it still shows at its own timestamp.
        let refresh_ms = if hz > 0.0 {
            (1000.0 / hz).max(1000.0 / 60.0)
        } else {
            0.0
        };
        self.set_lead(video_layer::present_lead_secs(refresh_ms, interval));
        let now = veylo_player::time::host_clock_ns();
        let due = now.saturating_add((self.clock.due_in(pts) * 1e9) as i64);
        let late = if paused || !pts.is_finite() || !now_media.is_finite() {
            0
        } else {
            ((now_media - pts) / speed * 1e9) as i64
        };
        match policy::release_for(due, late, now) {
            // Dropping the lease releases the buffer unrendered.
            Release::Drop => {
                policy::note_late();
                Pumped::Layer(self.next_look())
            }
            Release::At(at) => {
                let opens = lease.present_at(at).then(|| layer::presented(at)).flatten();
                // Asked either way: it keeps track of the captions.
                let look = self.next_look();
                Pumped::Layer(opens.or(look))
            }
        }
    }
}

/// A number for the captions shown now.
fn caption_of(s: &EngineState) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.subtitle_bitmap_id.hash(&mut h);
    s.subtitle_text.hash(&mut h);
    for region in &s.subtitle_regions {
        region.text.hash(&mut h);
    }
    h.finish()
}

/// One player session's link to the layer.
pub(super) struct LayerLink {
    _hold: layer::Hold,
    generation: u64,
    display_epoch: u64,
    gpu_wanted: bool,
    /// The stream should choose its output again (or bring its picture back): a seek to where
    /// it is does both.
    reseek: bool,
    last_reseek: Option<Instant>,
    /// The output last logged (`direct`, reason, signal).
    logged: Option<(bool, &'static str, DirectSignal, TransferFunction)>,
    cleared_gpu_picture: bool,
    /// Direct output's process-wide counters when this session began.
    base: policy::DirectStats,
    /// The HDR picture the GPU drew went with the layer's Surface.
    lost_picture: video_layer::LostPicture,
    /// [`hdr_surface`] as the presenter's settings last had it.
    hdr_surface: bool,
}

impl LayerLink {
    /// Before the stream opens: the preference and the picture settings its choice looks at,
    /// and the layer itself.
    pub(super) fn new(presenter: &VideoPresenter, settings: &crate::backend::Settings) -> Self {
        apply_preference(&settings.video_output);
        let gpu_wanted = video_layer::needs_gpu(&crate::playback::config::render_settings(
            presenter.settings(),
            settings,
            false,
            false,
        ));
        policy::set_gl_processing_wanted(gpu_wanted);
        let hold = layer::Hold::new();
        Self {
            _hold: hold,
            generation: layer::generation(),
            display_epoch: layer::display_epoch(),
            gpu_wanted,
            reseek: false,
            last_reseek: None,
            logged: None,
            cleared_gpu_picture: false,
            base: policy::direct_stats(),
            lost_picture: Default::default(),
            hdr_surface: false,
        }
    }

    /// Which output shows this session's picture, for the stats and the profile line. `None`
    /// before the stream chose.
    pub(super) fn output(&self, s: &EngineState) -> Option<crate::playback::VideoOutput> {
        let d = policy::last_decision()?;
        let direct = d.direct && layer::held();
        let now = policy::direct_stats();
        let signal = signal_out(direct);
        Some(crate::playback::VideoOutput {
            direct,
            hdr: signal.is_hdr(),
            signal: signal_words(direct, signal, s),
            reason: d.reason,
            rendered: now.rendered.saturating_sub(self.base.rendered),
            late: now.late.saturating_sub(self.base.late),
        })
    }

    /// Once per interface frame, where the picture is painted. Returns whether the layer shows
    /// the picture: then its rectangle was cleared to transparent and nothing else is drawn.
    pub(super) fn frame(
        &mut self,
        ctx: &egui::Context,
        presenter: &VideoPresenter,
        handle: &PlayerHandle,
        s: &EngineState,
        fit: FitMode,
    ) -> bool {
        let view = presenter.settings();
        // Picture controls the layer cannot do: the stream moves to the GPU renderer, and back.
        let gpu_wanted = video_layer::needs_gpu(&view);
        if gpu_wanted != self.gpu_wanted {
            self.gpu_wanted = gpu_wanted;
            policy::set_gl_processing_wanted(gpu_wanted);
            policy::policy_changed();
            self.reseek = true;
        }
        // The display's HDR formats changed (another screen, the system's HDR switch).
        let epoch = layer::display_epoch();
        if epoch != self.display_epoch {
            self.display_epoch = epoch;
            self.reseek = true;
        }
        // The layer's Surface was replaced (back from the background, screen on again): a
        // direct stream gets its picture back, a stream that found no window chooses again.
        let generation = layer::generation();
        if generation != self.generation {
            self.generation = generation;
            if layer::has_surface() {
                match policy::last_decision() {
                    Some(d) if d.direct => self.reseek = true,
                    Some(d) if d.reason == "no display window to hand over" => {
                        policy::policy_changed();
                        self.reseek = true;
                    }
                    _ => {}
                }
            }
        }
        if self.reseek
            && s.loaded
            && !s.ended
            && self.last_reseek.is_none_or(|t| t.elapsed() >= RESEEK_EVERY)
        {
            self.reseek = false;
            self.last_reseek = Some(Instant::now());
            let _ = handle.send(Cmd::SeekAbsolute(s.position_secs.max(0.0)));
        } else if self.reseek {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        self.log_output(s);
        // The presenter's settings say whether the picture reaches an HDR surface (Settings'
        // passthrough curve applies only then); the GPU renderer's own surface is SDR.
        let hdr = hdr_surface();
        if hdr != self.hdr_surface {
            self.hdr_surface = hdr;
            presenter.set_settings(crate::playback::config::render_settings(
                presenter.settings(),
                &crate::backend::load_settings(),
                hdr,
                false,
            ));
        }
        // The HDR picture the GPU drew on the old Surface comes back on the new one. (A window
        // that went to a direct decoder is no loss: that decoder shows the picture.)
        let direct = policy::last_decision().is_some_and(|d| d.direct);
        let lost = presenter.hdr_layer_tick() && !direct;
        if self
            .lost_picture
            .ask_again(lost, layer::has_surface(), s.paused)
        {
            self.reseek = true;
            ctx.request_repaint();
        }
        if !layer::held() {
            self.cleared_gpu_picture = false;
            return false;
        }
        // The layer's rectangle is the picture's, in window pixels.
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect();
        let window_px = (
            (screen.width() * ppp).round().max(0.0) as u32,
            (screen.height() * ppp).round().max(0.0) as u32,
        );
        let rect_px = layer::picture().and_then(|(w, h)| {
            video_layer::picture_rect(
                window_px.0,
                window_px.1,
                f64::from(w) / f64::from(h),
                fit,
                &view,
            )
        });
        layer::place(rect_px);
        layer::set_frame_rate(s.video_fps as f32);
        if !presenter.under_layer_active() {
            // The GPU's first HDR picture is on the layer: look again when it shows.
            if presenter.hdr_layer_holds_picture() {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
            return false;
        }
        if !std::mem::replace(&mut self.cleared_gpu_picture, true) {
            // A picture the GPU presenter still held (the stream switched output) goes back
            // to its decoder.
            presenter.drop_held_picture();
        }
        let hole = match rect_px {
            Some([l, t, w, h]) => egui::Rect::from_min_size(
                egui::pos2(l as f32 / ppp, t as f32 / ppp),
                egui::vec2(w as f32 / ppp, h as f32 / ppp),
            )
            .intersect(screen),
            None => screen,
        };
        if hole.is_positive() {
            ctx.layer_painter(egui::LayerId::background())
                .add(crate::presenter_android::window_onto_layer(hole));
        }
        true
    }

    /// One line whenever the output of this session's stream changes: which path draws, whether
    /// the picture leaves as HDR, and why (fixed words only).
    fn log_output(&mut self, s: &EngineState) {
        if !s.loaded || s.width == 0 {
            return;
        }
        let Some(decision) = policy::last_decision() else {
            return;
        };
        let direct = decision.direct && layer::held();
        let signal = signal_out(direct);
        let now = (decision.direct, decision.reason, signal, s.transfer);
        if self.logged == Some(now) {
            return;
        }
        self.logged = Some(now);
        let d = layer::display();
        eprintln!(
            "Veylo profile video output={} hdr_out={} signal={} transfer={} \
             display_hdr10={} display_hlg={} display_dv={} reason=\"{}\"",
            if decision.direct { "direct" } else { "gpu" },
            u8::from(signal.is_hdr()),
            signal_word(signal),
            transfer_word(s.transfer),
            u8::from(d.hdr10 || d.hdr10_plus),
            u8::from(d.hlg),
            u8::from(d.dolby_vision),
            decision.reason,
        );
    }
}

/// What a direct codec sends to the display (`Sdr` for the GPU renderer, whose surface is SDR
/// on Android).
fn signal_out(direct: bool) -> DirectSignal {
    use veylo_player::render::dmabuf_egl::WindowSignal;
    if direct {
        return policy::direct_signal();
    }
    // The GPU's HDR picture on the video layer (`presenter_android_hdr.rs`).
    match crate::presenter::android_hdr::active_signal() {
        Some(WindowSignal::Pq) => DirectSignal::Hdr10,
        Some(WindowSignal::Hlg) => DirectSignal::Hlg,
        None => DirectSignal::Sdr,
    }
}

/// Whether the picture reaches an HDR surface now: a direct codec renders HDR into the video
/// layer (HDR10, HDR10+, HLG or Dolby Vision on a display that shows it).
pub(super) fn hdr_surface() -> bool {
    policy::last_decision().is_some_and(|d| d.direct)
        && layer::held()
        && policy::direct_signal().is_hdr()
}

/// The words for what reaches the display (see `VideoOutput::signal`).
fn signal_words(direct: bool, signal: DirectSignal, s: &EngineState) -> &'static str {
    let hdr_stream =
        s.transfer != TransferFunction::Sdr || s.color_space == ColorSpace::DolbyVisionIpt;
    match signal {
        DirectSignal::Sdr if !direct && hdr_stream => "SDR tone-mapped",
        other => other.label(),
    }
}

fn signal_word(signal: DirectSignal) -> &'static str {
    match signal {
        DirectSignal::Sdr => "sdr",
        DirectSignal::Hdr10 => "hdr10",
        DirectSignal::Hdr10Plus => "hdr10plus",
        DirectSignal::Hlg => "hlg",
        DirectSignal::DolbyVision => "dolby_vision",
    }
}

fn transfer_word(transfer: TransferFunction) -> &'static str {
    match transfer {
        TransferFunction::Sdr => "sdr",
        TransferFunction::Pq => "pq",
        TransferFunction::Hlg => "hlg",
    }
}
