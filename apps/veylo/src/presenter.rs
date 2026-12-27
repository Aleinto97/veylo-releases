//! Zero-copy video presenter for the egui (glow) window.
//!
//! The picture is drawn by [`EglDmaBufRenderer`], the same renderer the
//! Flutter app presents through: VA-API / V4L2 DMA-BUFs (and Android
//! hardware buffers) are imported as EGL images and sampled in place, CPU
//! frames are uploaded into textures. It attaches to eframe's own GL
//! context as a *shared* context, so egui's GL state survives each draw.
//!
//! On eframe's wgpu renderer (Direct3D 12, Vulkan, Metal; see `gpu.rs`) the
//! picture goes through the player's wgpu colour pipeline instead
//! (`presenter_wgpu.rs`): CPU pictures uploaded, the same colour handling.
//!
//! Where neither can draw (GLX without the wgpu renderer, no GPU pipeline at
//! all) the presenter still takes frames and hands CPU pictures out as RGBA8
//! ([`VideoPresenter::take_fallback_rgba`]) for an egui texture, tone-mapped
//! on the CPU, with one log line saying so and why.
//!
//! # One slot: mailbox and on-screen picture
//!
//! egui clears the whole framebuffer every frame, so the picture has to be
//! drawn again on every UI repaint (a HUD mouse move between two video
//! frames) or it flashes black. The presenter therefore keeps exactly one
//! frame: the newest one. A new frame replaces it at once, dropping the old
//! one (and with it its decoder surface lease) on the spot; every repaint
//! draws whatever the slot holds. So at most one decoder surface is ever
//! held by the presenter, out of the `OUTPUT_HOLD` (6) spares the VA-API
//! decoders allocate for exported frames, and the picture never goes black
//! between frames, paused or not.

use egui_glow::glow::{self, HasContext};
use std::sync::{Arc, Mutex, MutexGuard};
use veylo_player::{
    engine::EngineFrame,
    render::{DrawInfo, VideoRenderSettings},
    FitMode, TransferFunction, VideoFrame,
};

#[cfg(not(windows))]
use veylo_player::render::dmabuf_egl::EglDmaBufRenderer;

#[cfg(not(target_os = "android"))]
#[path = "presenter_wgpu.rs"]
mod wgpu_path;

#[path = "presenter_cpu.rs"]
mod cpu_path;
/// A still of the film as an image for the interface, tone-mapped to an ordinary screen.
pub fn still_image(
    frame: &veylo_player::VideoFrame,
    max_width: u32,
    settings: &VideoRenderSettings,
) -> egui::ColorImage {
    match cpu_path::frame_to_rgba(frame, max_width, settings) {
        Some((w, h, rgba)) => egui::ColorImage::from_rgba_premultiplied([w, h], &rgba),
        None => egui::ColorImage::filled([1, 1], egui::Color32::BLACK),
    }
}

/// Android: HDR pictures the GPU draws, on the video layer under the interface (10-bit PQ).
#[cfg(target_os = "android")]
#[path = "presenter_android_hdr.rs"]
pub mod android_hdr;
/// macOS: decoded pixel buffers on a system video layer under the UI (zero-copy, HDR).
#[cfg(target_os = "macos")]
#[path = "presenter_macos.rs"]
mod mac_path;
/// Windows: the picture in a swap chain of its own under the interface (zero-copy, HDR10).
#[cfg(windows)]
#[path = "presenter_windows.rs"]
mod under_path;

/// Frame accounting, so playback logs and the stats HUD can tell decoded,
/// uploaded and drawn pictures apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresenterCounters {
    /// Distinct pictures uploaded (CPU) or imported (DMA-BUF) and drawn.
    /// A redraw of the same picture does not count.
    pub uploaded: u64,
    /// Draws, redraws of the same picture included.
    pub drawn: u64,
    /// Draws of a DMA-BUF / hardware-buffer picture.
    pub dmabuf_draws: u64,
    /// Draws of a CPU picture (the RGBA fallback counts here too).
    pub cpu_draws: u64,
    /// Draws the renderer refused (the picture is dropped).
    pub import_failures: u64,
    /// The part of `import_failures` that were zero-copy (DMA-BUF / hardware-buffer)
    /// pictures: when every refused picture was one, CPU pictures may still draw.
    pub dmabuf_failures: u64,
    /// Pictures replaced by a newer one before any draw showed them.
    pub coalesced: u64,
    /// Zero-copy pictures dropped because nothing here can draw them (no
    /// EGL renderer: the session should not ask for DMA-BUFs).
    pub unsupported: u64,
}

/// A CPU picture converted for an egui texture (no EGL renderer).
#[derive(Clone, Debug, PartialEq)]
pub struct FallbackPicture {
    /// Increases with every picture handed out.
    pub seq: u64,
    pub width: usize,
    pub height: usize,
    /// Tightly packed RGBA8 rows, top to bottom, opaque.
    pub rgba: Vec<u8>,
    /// Display aspect ratio (sample aspect ratio and rotation applied), to
    /// size the texture's rectangle.
    pub display_aspect: f32,
}

impl FallbackPicture {
    pub fn color_image(&self) -> egui::ColorImage {
        egui::ColorImage::from_rgba_unmultiplied([self.width, self.height], &self.rgba)
    }
}

/// Width the RGBA fallback converts to at most (every n-th sample beyond).
pub const FALLBACK_MAX_WIDTH: u32 = 1920;

/// Whether a `GL_RENDERER` string names a software rasteriser.
pub fn is_software_renderer_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "llvmpipe",
        "softpipe",
        "swrast",
        "swiftshader",
        "software rasterizer",
        "apple software renderer",
        "microsoft basic render",
    ]
    .iter()
    .any(|s| name.contains(s))
}

// ---------------------------------------------------------------------------
// The GL renderer, pinned to the thread (and context) it was made on.

#[cfg(not(windows))]
type Renderer = EglDmaBufRenderer;

/// No EGL renderer on Windows: an empty type keeps the code paths uniform.
#[cfg(windows)]
enum Renderer {}

#[cfg(windows)]
#[allow(clippy::unused_self)]
impl Renderer {
    fn render_engine_frame_to_current_fb(
        &mut self,
        _: &EngineFrame,
        _: u32,
        _: u32,
        _: FitMode,
    ) -> Result<(), String> {
        match *self {}
    }
    fn clear_current_fb(&mut self, _: u32, _: u32) {
        match *self {}
    }
    fn draw_info(&self) -> DrawInfo {
        match *self {}
    }
    fn set_settings(&mut self, _: VideoRenderSettings) {
        match *self {}
    }
    fn dynamic_peak_nits(&self) -> Option<f32> {
        match *self {}
    }
    fn dynamic_peak_pending(&self) -> bool {
        match *self {}
    }
    fn reset_dynamic_peak(&mut self) {
        match *self {}
    }
    fn warm_up(&mut self, _: TransferFunction) -> Result<(), String> {
        match *self {}
    }
    fn release_pictures(&mut self) {
        match *self {}
    }
    fn release_textures(&mut self) {
        match *self {}
    }
}

/// The renderer and the thread its GL context is current on.
///
/// `EglDmaBufRenderer` is not `Send` only because its GL calls need that
/// context. Every GL-touching call goes through [`Pinned::on_gl_thread`],
/// which refuses other threads; the remaining calls (settings, diagnostics,
/// dynamic-peak bookkeeping) only touch plain fields and run under the
/// presenter's mutex. The renderer is never dropped implicitly (that would
/// delete GL objects, maybe without the context): [`VideoPresenter::destroy_gl`]
/// drops it on the GL thread, otherwise it is leaked with the process.
struct Pinned {
    renderer: std::mem::ManuallyDrop<Renderer>,
    thread: std::thread::ThreadId,
}

// SAFETY: see the type's documentation; GL calls are confined to `thread`.
unsafe impl Send for Pinned {}

impl Pinned {
    fn on_gl_thread(&mut self) -> Option<&mut Renderer> {
        (std::thread::current().id() == self.thread).then_some(&mut *self.renderer)
    }
}

// ---------------------------------------------------------------------------

struct Inner {
    renderer: Option<Pinned>,
    /// The wgpu picture path (eframe's wgpu renderer).
    #[cfg(not(target_os = "android"))]
    wgpu: Option<wgpu_path::WgpuVideo>,
    /// Why the CPU fallback draws (logged with the first fallback picture).
    fallback_reason: Option<String>,
    /// The fallback picture size last logged.
    fallback_logged: Option<(u32, u32, usize, usize)>,
    /// The newest picture: waiting to be drawn, or on screen.
    frame: Option<EngineFrame>,
    /// `frame` has not been drawn (or handed out as RGBA) yet.
    fresh: bool,
    counters: PresenterCounters,
    settings: VideoRenderSettings,
    /// Programs to build on the GL thread before the next draw.
    warm_up: Option<TransferFunction>,
    /// The last draw was a paused picture tone-mapped before its dynamic
    /// peak came back: one more draw picks it up.
    redraw_wanted: bool,
    /// The film is over: its textures go on the next frame, on the GL thread.
    resting: bool,
    fallback_seq: u64,
    /// The system video layer and what it shows.
    #[cfg(target_os = "macos")]
    mac: mac_path::MacOutput,
}

impl Inner {
    /// Draws the slot's picture over the whole current framebuffer
    /// (`vp_w` x `vp_h` at the origin), or paints it black without one.
    fn paint(&mut self, vp_w: u32, vp_h: u32, fit: FitMode, paused: bool) {
        let Some(renderer) = self.renderer.as_mut().and_then(Pinned::on_gl_thread) else {
            return;
        };
        if vp_w == 0 || vp_h == 0 {
            return;
        }
        if let Some(transfer) = self.warm_up.take() {
            if let Err(e) = renderer.warm_up(transfer) {
                eprintln!("veylo: video warm-up failed: {e}");
            }
        }
        let Some(frame) = self.frame.as_ref() else {
            // Also lets Android's cached hardware-buffer images go.
            renderer.clear_current_fb(vp_w, vp_h);
            self.redraw_wanted = false;
            return;
        };
        let zero_copy = matches!(frame, EngineFrame::ZeroCopy(_));
        match renderer.render_engine_frame_to_current_fb(frame, vp_w, vp_h, fit) {
            Ok(()) => {
                let c = &mut self.counters;
                c.drawn += 1;
                if zero_copy {
                    c.dmabuf_draws += 1;
                } else {
                    c.cpu_draws += 1;
                }
                if std::mem::take(&mut self.fresh) {
                    c.uploaded += 1;
                }
                self.redraw_wanted = paused && renderer.dynamic_peak_pending();
            }
            Err(e) => {
                if self.counters.import_failures == 0 {
                    eprintln!("veylo: video draw failed: {e}");
                }
                self.counters.import_failures += 1;
                if zero_copy {
                    self.counters.dmabuf_failures += 1;
                }
                // Not retried on every repaint; a zero-copy frame's surface
                // goes back to the decoder now.
                self.frame = None;
                self.fresh = false;
                self.redraw_wanted = false;
                renderer.clear_current_fb(vp_w, vp_h);
            }
        }
    }
}

/// Shared handle to the presenter (`Clone + Send + Sync`): the app, the
/// session's frame thread and egui's paint callbacks each hold one.
#[derive(Clone)]
pub struct VideoPresenter {
    inner: Arc<Mutex<Inner>>,
    /// Which film's pictures are taken: its number, from [`Self::reset_for_new_session`].
    film: Arc<std::sync::atomic::AtomicU64>,
    /// Whether the next open asks for CPU pictures because zero-copy ones could not be drawn
    /// ([`Copies`]).
    copies: Arc<std::sync::atomic::AtomicU8>,
    software_gl: bool,
    dmabuf: bool,
    has_renderer: bool,
    /// The renderer and adapter, for the stats HUD (`"OpenGL · Mali-G52"`).
    label: Arc<str>,
    /// The `VEYLO_PROFILE` start line.
    profile: Arc<str>,
    /// Windows: the picture's own layer under the interface, when there is one.
    #[cfg(windows)]
    under: Option<Arc<under_path::UnderLayer>>,
    /// Windows: why there is none (`""` when there is).
    #[cfg(windows)]
    under_declined: Arc<str>,
    /// Android: HDR pictures the GPU draws go on the video layer (`presenter_android_hdr.rs`).
    #[cfg(target_os = "android")]
    hdr_layer: Arc<android_hdr::HdrLayer>,
}

/// What is known of drawing decoder pictures where they are, once that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Copies {
    No = 0,
    /// The next open asks for CPU pictures.
    NextOpen = 1,
    /// This one did.
    Tried = 2,
    /// Which helped.
    Always = 3,
}

/// The presenter of the open window, for the picture test (`picture_test.rs`).
static CURRENT: Mutex<Option<VideoPresenter>> = Mutex::new(None);

impl std::fmt::Debug for VideoPresenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoPresenter")
            .field("software_gl", &self.software_gl)
            .field("dmabuf", &self.dmabuf)
            .field("has_renderer", &self.has_renderer)
            .finish_non_exhaustive()
    }
}

impl VideoPresenter {
    fn with_renderer(renderer: Option<Renderer>, software_gl: bool) -> Self {
        Self::build(renderer, software_gl, None)
    }

    #[cfg(target_os = "android")]
    fn build(renderer: Option<Renderer>, software_gl: bool, _wgpu: Option<()>) -> Self {
        Self::build_inner(renderer, software_gl, false)
    }

    #[cfg(not(target_os = "android"))]
    fn build(
        renderer: Option<Renderer>,
        software_gl: bool,
        wgpu: Option<wgpu_path::WgpuVideo>,
    ) -> Self {
        let has_wgpu = wgpu.is_some();
        let p = Self::build_inner(renderer, software_gl, has_wgpu);
        p.lock().wgpu = wgpu;
        p
    }

    fn build_inner(renderer: Option<Renderer>, software_gl: bool, has_wgpu: bool) -> Self {
        #[cfg(not(windows))]
        let dmabuf = renderer
            .as_ref()
            .is_some_and(Renderer::supports_dmabuf_import);
        #[cfg(windows)]
        let dmabuf = false;
        let has_renderer = renderer.is_some() || has_wgpu;
        let renderer = renderer.map(|r| Pinned {
            renderer: std::mem::ManuallyDrop::new(r),
            thread: std::thread::current().id(),
        });
        Self {
            copies: Arc::default(),
            film: Arc::default(),
            inner: Arc::new(Mutex::new(Inner {
                renderer,
                #[cfg(not(target_os = "android"))]
                wgpu: None,
                fallback_reason: None,
                fallback_logged: None,
                frame: None,
                fresh: false,
                counters: PresenterCounters::default(),
                settings: VideoRenderSettings::default(),
                warm_up: None,
                redraw_wanted: false,
                resting: false,
                fallback_seq: 0,
                #[cfg(target_os = "macos")]
                mac: mac_path::MacOutput::none(),
            })),
            software_gl,
            dmabuf,
            has_renderer,
            label: Arc::from(""),
            profile: Arc::from(""),
            #[cfg(windows)]
            under: None,
            #[cfg(windows)]
            under_declined: Arc::from("the interface is not drawn by Direct3D 12"),
            #[cfg(target_os = "android")]
            hdr_layer: Arc::default(),
        }
    }

    /// The presenter for the window eframe just made: on its wgpu device, or attached to its
    /// GL context (then call from `App::new`, on the main thread, while that context is
    /// current), or the RGBA fallback alone. Prints one line naming the renderer.
    pub fn init(cc: &eframe::CreationContext<'_>) -> Self {
        #[cfg(not(target_os = "android"))]
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            let video = wgpu_path::WgpuVideo::new(rs);
            let software = video.is_software();
            let label = video.label();
            let profile = video.profile_line();
            let mut p = Self::build(None, software, Some(video));
            #[cfg(target_os = "macos")]
            {
                p.lock().mac = mac_path::MacOutput::on_wgpu(cc);
            }
            p.label = Arc::from(label.as_str());
            p.profile = Arc::from(profile.as_str());
            eprintln!("veylo: drawing with {label}");
            #[cfg(windows)]
            {
                let adapter = rs.adapter.get_info().name;
                match under_path::UnderLayer::new(software.then_some(adapter.as_str())) {
                    Ok(layer) => {
                        p.under = Some(layer);
                        p.under_declined = Arc::from("");
                        p.profile = Arc::from(format!("{profile} video_layer=1").as_str());
                        eprintln!("veylo: video layer under the interface (Direct3D 11, zero-copy, HDR10 when the display is)");
                    }
                    Err(why) => {
                        p.profile = Arc::from(
                            format!("{profile} video_layer=0 declined=\"{why}\"").as_str(),
                        );
                        eprintln!("veylo: no video layer under the interface: {why}");
                        p.under_declined = Arc::from(why.as_str());
                    }
                }
            }
            return p.registered();
        }
        let Some(gl) = cc.gl.as_ref() else {
            let p = Self::new_unavailable();
            p.lock().fallback_reason = Some("the window has no GPU renderer".into());
            return p.registered();
        };
        let p = Self::init_in_current_gl(gl);
        if !p.has_renderer {
            let reason = p.lock().fallback_reason.clone().unwrap_or_default();
            if crate::gpu::gl_presenter_unavailable(&cc.egui_ctx) {
                // The window closes before its first frame and opens again on wgpu.
                return p.registered();
            }
            eprintln!(
                "veylo: video uses the CPU fallback ({reason}): pictures are converted on the \
                 CPU, at most {FALLBACK_MAX_WIDTH} pixels wide, HDR tone-mapped"
            );
        }
        eprintln!("veylo: drawing with {}", p.label);
        p.registered()
    }

    fn registered(self) -> Self {
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.clone());
        self
    }

    /// The presenter of the open window, if any.
    pub fn current() -> Option<Self> {
        CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The renderer and adapter (`"wgpu · Direct3D 12 · Intel(R) UHD Graphics"`).
    pub fn backend_label(&self) -> &str {
        &self.label
    }

    /// The `VEYLO_PROFILE` start line: `Veylo profile GL <vendor> <renderer> ...` on OpenGL,
    /// `Veylo profile WGPU <API> <adapter> ...` on wgpu.
    pub fn profile_line(&self) -> &str {
        &self.profile
    }

    /// Attaches to eframe's GL context. Call from `App::new` with
    /// `cc.gl`, on the main thread, while that context is current; all
    /// later draws must happen on this thread (egui_glow paint callbacks
    /// do). Without EGL (GLX, Windows) the presenter falls back to RGBA.
    pub fn init_in_current_gl(gl: &glow::Context) -> Self {
        // SAFETY: plain glGetString calls on the current context.
        let (vendor, name) = unsafe {
            (
                gl.get_parameter_string(glow::VENDOR),
                gl.get_parameter_string(glow::RENDERER),
            )
        };
        let software_gl = is_software_renderer_name(&name);
        let (renderer, reason) = match attach_current() {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(e)),
        };
        let mut p = Self::with_renderer(renderer, software_gl);
        p.lock().fallback_reason = reason;
        p.label = Arc::from(format!("OpenGL · {}", name.trim()).as_str());
        p.profile = Arc::from(
            format!(
                "Veylo profile GL {vendor} {name} egl_renderer={} dmabuf={} software={}",
                u8::from(p.has_renderer),
                u8::from(p.dmabuf),
                u8::from(p.software_gl),
            )
            .as_str(),
        );
        p
    }

    /// No GL at all (headless, tests): only the RGBA fallback works.
    pub fn new_unavailable() -> Self {
        Self::with_renderer(None, false)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a GPU renderer draws the picture: the EGL / CGL renderer on GL, the wgpu
    /// pipeline on wgpu (else the RGBA fallback does).
    pub fn has_gl_renderer(&self) -> bool {
        self.has_renderer && !self.wgpu_failed()
    }

    /// The wgpu pipeline was refused at its first use (the RGBA fallback draws instead).
    fn wgpu_failed(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        return self.lock().wgpu.as_ref().is_some_and(|w| w.failed);
        #[cfg(target_os = "android")]
        false
    }

    /// Whether zero-copy frames can be drawn: `EngineConfig::prefer_dmabuf`.
    pub fn supports_dmabuf_import(&self) -> bool {
        // Windows: decoder textures are drawn by the layer under the interface.
        #[cfg(windows)]
        if self.under.as_ref().is_some_and(|u| u.usable()) {
            return true;
        }
        #[cfg(target_os = "macos")]
        if self.lock().mac.wants_buffers() {
            return true;
        }
        self.dmabuf
    }

    /// The picture is shown by a layer of its own under the interface (Windows: a Direct3D 11
    /// swap chain below the interface's; macOS: the system video layer; Android: the decoder
    /// renders straight into a SurfaceView behind the window, `video_layer_android.rs`). The player screen
    /// then leaves the picture's rectangle fully transparent instead of drawing the picture,
    /// and the window is cleared with alpha 0.
    pub fn under_layer_active(&self) -> bool {
        #[cfg(windows)]
        return self.under.as_ref().is_some_and(|u| u.showing());
        #[cfg(target_os = "macos")]
        return self.lock().mac.under();
        #[cfg(target_os = "android")]
        return crate::video_layer_android::showing();
        #[cfg(feature = "webos")]
        return crate::player::webos_layer_active();
        #[cfg(not(any(windows, target_os = "macos", target_os = "android", feature = "webos")))]
        false
    }

    /// With [`Self::under_layer_active`], once per interface frame: the fit the layer draws
    /// with; a resized window, a new fit or new settings draw the held picture again. Returns
    /// whether to ask again on the next frame (the frame thread was drawing just then).
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    pub fn under_layer_view(&self, fit: FitMode) -> bool {
        #[cfg(windows)]
        {
            self.under.as_ref().is_some_and(|u| u.view(fit))
        }
        #[cfg(not(windows))]
        {
            let _ = fit;
            false
        }
    }

    /// Windows: how the open stream's pictures reach the screen, in words, for the stats and
    /// the logs: `(picture path, output)`. `transfer` is the stream's.
    #[cfg(windows)]
    pub fn video_path(&self, transfer: TransferFunction) -> (String, String) {
        use veylo_player::render::hdr_policy::{HdrDeclined, HdrOutput};
        use veylo_player::render::{DmaBufImportPath, DrawPath};
        let decode = veylo_player::hwdec::d3d11_windows::decode_path();
        let layer = self.under.as_ref().filter(|u| u.showing());
        let path = match layer.map(|u| u.draw_info().path) {
            Some(DrawPath::DmaBuf(DmaBufImportPath::D3d11Texture)) => {
                "zero-copy (decoder texture)".to_owned()
            }
            Some(DrawPath::DmaBuf(DmaBufImportPath::D3d11GpuCopy)) => {
                "zero-copy (GPU copy of the decoder texture)".to_owned()
            }
            // Copied: the layer's reason first (without it no texture can be drawn at all),
            // then the decoder's.
            _ => {
                let why = if !self.under_declined.is_empty() {
                    self.under_declined.to_string()
                } else if !decode.declined.is_empty() {
                    decode.declined
                } else if decode.decoder.is_empty() || !decode.gpu_decode {
                    "no hardware decoder".to_owned()
                } else {
                    "the video layer is off".to_owned()
                };
                format!("copied ({why})")
            }
        };
        let output = match layer.and_then(|u| u.status()) {
            Some(status) => status.output,
            None => {
                let declined = if transfer == TransferFunction::Sdr {
                    HdrDeclined::StreamIsSdr
                } else {
                    HdrDeclined::NoVideoLayer
                };
                HdrOutput::Sdr(declined).describe()
            }
        };
        (path, output)
    }

    /// Windows: one line saying how this stream is shown, printed once at the start of
    /// playback.
    #[cfg(windows)]
    pub fn video_path_line(&self, transfer: TransferFunction) -> String {
        let (path, output) = self.video_path(transfer);
        let decode = veylo_player::hwdec::d3d11_windows::decode_path();
        let layer = match self
            .under
            .as_ref()
            .filter(|u| u.showing())
            .and_then(|u| u.status())
        {
            Some(s) => format!("under-interface Direct3D 11 on {}", s.adapter),
            None => "interface".to_owned(),
        };
        format!(
            "Veylo video path={path:?} output={output:?} layer={layer:?} decoder={:?}",
            decode.decoder
        )
    }

    /// Windows: the picture layer's own picture as RGBA8, for the picture test.
    #[cfg(windows)]
    pub fn under_layer_capture(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.under
            .as_ref()
            .filter(|u| u.showing())
            .and_then(|u| u.capture())
    }

    /// Windows: the picture layer's turn. `Ok(wake)`: it took the picture; `Err`: it did not
    /// (there is none, or it failed), and the interface's renderer draws it.
    #[cfg(windows)]
    #[allow(clippy::result_large_err)] // the picture comes back as it was handed over
    fn submit_under(
        &self,
        frame: EngineFrame,
        current: &dyn Fn() -> bool,
    ) -> Result<bool, EngineFrame> {
        let Some(layer) = self.under.as_ref() else {
            return Err(frame);
        };
        match layer.submit(frame, current) {
            under_path::Shown::Drawn { first, zero_copy } => {
                let mut inner = self.lock();
                let c = &mut inner.counters;
                c.uploaded += 1;
                c.drawn += 1;
                if zero_copy {
                    c.dmabuf_draws += 1;
                } else {
                    c.cpu_draws += 1;
                }
                Ok(first)
            }
            under_path::Shown::Kept => Ok(false),
            under_path::Shown::Skipped { zero_copy } => {
                let mut inner = self.lock();
                inner.counters.import_failures += 1;
                if zero_copy {
                    inner.counters.dmabuf_failures += 1;
                }
                Ok(false)
            }
            under_path::Shown::Refused(frame) => Err(frame),
        }
    }

    /// Once per UI frame, before anything is painted (main thread): follows the window's
    /// screen, places or hides the video layer for a window of `ctx`'s size, and moves the
    /// picture on screen to the GPU path when it no longer belongs on the layer.
    #[cfg(target_os = "macos")]
    pub fn sync_under_layer(&self, ctx: &egui::Context) {
        let size = ctx.content_rect().size() * ctx.pixels_per_point();
        let synced = {
            let mut inner = self.lock();
            let inner = &mut *inner;
            let takes_buffers = inner.wgpu.as_ref().is_some_and(|w| w.takes_buffers());
            inner.mac.sync(
                (size.x, size.y),
                &inner.settings,
                &mut inner.frame,
                &mut inner.fresh,
                takes_buffers,
                &mut inner.counters,
            )
        };
        if synced.repaint {
            ctx.request_repaint();
        }
        // Outside the lock: the pixel buffer goes back to the decoder.
        drop(synced);
    }

    /// How the player screen wants the layer's picture: its fit mode. Returns whether that
    /// changed (one more frame places the layer).
    #[cfg(target_os = "macos")]
    pub fn set_under_layer_view(&self, fit: FitMode) -> bool {
        self.lock().mac.set_view(fit)
    }

    /// What the video output is, in words: the path, zero-copy or copied, HDR or tone-mapped,
    /// and why the better path was declined (macOS; `None` elsewhere and before a picture).
    pub fn output_note(&self) -> Option<String> {
        #[cfg(target_os = "macos")]
        return self.lock().mac.note_text();
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// The Settings screen's display line (name, about) where the picture has a layer of its
    /// own that can leave as HDR: Windows (HDR10 swap chain) and macOS (EDR). `None` before the
    /// window exists.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn display_summary() -> Option<(String, String)> {
        let presenter = Self::current()?;
        #[cfg(windows)]
        return Some(match presenter.under.as_ref() {
            Some(layer) => layer.display_summary(),
            None => under_path::summary_words(None),
        });
        #[cfg(target_os = "macos")]
        return Some(presenter.lock().mac.display_summary());
    }

    /// Whether the display under the window shows HDR now, and the picture would go there as it is.
    /// `None` before the window exists.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn shows_hdr() -> Option<bool> {
        let presenter = Self::current()?;
        #[cfg(windows)]
        return Some(presenter.under.as_ref().is_some_and(|l| l.shows_hdr()));
        #[cfg(target_os = "macos")]
        return Some(presenter.lock().mac.shows_hdr());
    }

    /// Whether the picture leaves as HDR right now (never where the output is always SDR).
    pub fn hdr_output_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.lock().mac.hdr_out();
        #[cfg(windows)]
        return self
            .under
            .as_ref()
            .filter(|u| u.showing())
            .and_then(|u| u.status())
            .is_some_and(|s| s.hdr);
        #[cfg(not(any(windows, target_os = "macos")))]
        false
    }

    /// The `VEYLO_PROFILE` line of the decoder pixel buffers alive (macOS).
    pub fn buffers_line(&self) -> Option<String> {
        #[cfg(target_os = "macos")]
        return Some(mac_path::buffers_line());
        #[cfg(not(target_os = "macos"))]
        None
    }

    /// Zero-copy pictures of this source could not be drawn: the next open (a retry) asks the
    /// engine for CPU pictures instead, once.
    pub fn skip_dmabuf_once(&self) {
        self.set_copies(Copies::NextOpen);
    }

    /// Whether this open should leave zero-copy out ([`Self::skip_dmabuf_once`]).
    pub fn take_dmabuf_skip(&self) -> bool {
        let now = self.copies();
        self.set_copies(match now {
            Copies::NextOpen => Copies::Tried,
            Copies::Tried => Copies::No,
            other => other,
        });
        matches!(now, Copies::NextOpen | Copies::Always)
    }

    /// A film opened with CPU pictures is on the screen. Where that was tried because zero-copy
    /// ones could not be drawn, no film needs to fail first any more.
    pub fn copies_drew(&self) {
        if self.copies() == Copies::Tried {
            eprintln!("veylo: decoder pictures cannot be drawn here: they are copied from now on");
            self.set_copies(Copies::Always);
        }
    }

    fn copies(&self) -> Copies {
        match self.copies.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Copies::NextOpen,
            2 => Copies::Tried,
            3 => Copies::Always,
            _ => Copies::No,
        }
    }
    fn set_copies(&self, to: Copies) {
        (self.copies).store(to as u8, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether eframe's GL is a software rasteriser (llvmpipe, ...).
    pub fn is_software_gl(&self) -> bool {
        self.software_gl
    }

    /// How the last picture was drawn (default before any draw, or without
    /// the EGL renderer).
    pub fn draw_info(&self) -> DrawInfo {
        #[cfg(windows)]
        if let Some(layer) = self.under.as_ref().filter(|u| u.showing()) {
            return layer.draw_info();
        }
        #[cfg(target_os = "android")]
        if let Some(info) = self.hdr_layer.draw_info() {
            return info;
        }
        let inner = self.lock();
        #[cfg(target_os = "macos")]
        if let Some(info) = inner.mac.draw_info(&inner.settings) {
            return info;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(w) = inner.wgpu.as_ref() {
            return w.draw_info(&inner.settings);
        }
        inner
            .renderer
            .as_ref()
            .map(|p| p.renderer.draw_info())
            .unwrap_or_default()
    }

    /// The measured scene peak of the last HDR picture (dynamic peak on).
    pub fn dynamic_peak_nits(&self) -> Option<f32> {
        let inner = self.lock();
        inner
            .renderer
            .as_ref()
            .and_then(|p| p.renderer.dynamic_peak_nits())
    }

    /// Picture controls for the next draws (any thread; no GL is touched).
    pub fn set_settings(&self, settings: VideoRenderSettings) {
        #[cfg(windows)]
        if let Some(layer) = self.under.as_ref() {
            layer.set_settings(settings);
        }
        #[cfg(target_os = "android")]
        self.hdr_layer.set_settings(settings);
        let mut inner = self.lock();
        inner.settings = settings;
        if let Some(p) = inner.renderer.as_mut() {
            p.renderer.set_settings(settings);
        }
        #[cfg(not(target_os = "android"))]
        if let Some(w) = inner.wgpu.as_mut() {
            w.set_settings(settings);
        }
    }

    pub fn settings(&self) -> VideoRenderSettings {
        self.lock().settings
    }

    /// Builds the shader programs a `transfer` stream will draw with before
    /// its first picture (on the next paint, on the GL thread).
    pub fn warm_up(&self, transfer: TransferFunction) {
        #[cfg(windows)]
        if let Some(layer) = self.under.as_ref() {
            layer.warm_up(transfer);
        }
        let mut inner = self.lock();
        if inner.renderer.is_some() {
            inner.warm_up = Some(transfer);
        }
        // One pipeline serves every transfer: build it before the first picture, on the interface's
        // own thread. Not where a layer under the interface takes the pictures: should it refuse
        // one, the pipeline is built then.
        #[cfg(windows)]
        let layered = self.under.as_ref().is_some_and(|layer| layer.usable());
        #[cfg(target_os = "macos")]
        let layered = inner.mac.prefers_layer();
        #[cfg(not(any(windows, target_os = "macos", target_os = "android")))]
        let layered = false;
        #[cfg(not(target_os = "android"))]
        if let Some(w) = inner.wgpu.as_mut().filter(|_| !layered) {
            w.want_build();
        }
    }

    /// Drops the held picture (its decoder surface returns at once), forgets
    /// the dynamic peak history and zeroes the counters. Returns the new
    /// film's number: pictures of any other are refused from here on.
    pub fn reset_for_new_session(&self) -> u64 {
        // First of all: whoever looks at it does so with the lock below, so what the film before
        // still hands over is refused, or goes with the rest.
        let film = 1 + (self.film).fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        #[cfg(windows)]
        if let Some(layer) = self.under.as_ref() {
            layer.end_session();
        }
        #[cfg(target_os = "android")]
        self.hdr_layer.end_session();
        let old = {
            let mut inner = self.lock();
            inner.fresh = false;
            inner.redraw_wanted = false;
            inner.counters = PresenterCounters::default();
            if let Some(p) = inner.renderer.as_mut() {
                p.renderer.reset_dynamic_peak();
                // The decoder's memory now (any thread may do that), the rest with the next frame.
                p.renderer.release_pictures();
                inner.resting = true;
            }
            #[cfg(not(target_os = "android"))]
            if let Some(w) = inner.wgpu.as_mut() {
                w.clear();
            }
            // The layer's picture goes too (its pixel buffer returns to the decoder).
            #[cfg(target_os = "macos")]
            let old = (inner.mac.reset(), inner.frame.take());
            #[cfg(not(target_os = "macos"))]
            let old = inner.frame.take();
            old
        };
        drop(old);
        film
    }

    pub fn counters(&self) -> PresenterCounters {
        self.lock().counters
    }

    /// Android, once per interface frame: the HDR video layer lets its window go when a
    /// decoder or Android wants it back, and draws its picture again after a settings change.
    /// Returns whether a picture went with the window.
    #[cfg(target_os = "android")]
    pub fn hdr_layer_tick(&self) -> bool {
        self.hdr_layer.tick()
    }

    /// Android: the HDR video layer holds a picture of this session.
    #[cfg(target_os = "android")]
    pub fn hdr_layer_holds_picture(&self) -> bool {
        self.hdr_layer.holds_picture()
    }

    /// Drops the held picture and nothing else (the counters stay): the stream moved to the
    /// layer under the interface, so its last GPU picture goes back to the decoder.
    #[cfg(any(target_os = "android", feature = "webos"))]
    pub fn drop_held_picture(&self) {
        let old = {
            let mut inner = self.lock();
            inner.fresh = false;
            inner.redraw_wanted = false;
            inner.frame.take()
        };
        drop(old);
    }

    /// Once after a film: what lets its textures go, as something to paint. Only a frame that is
    /// being painted has the GL context.
    pub fn rest(&self, rect: egui::Rect) -> Option<egui::PaintCallback> {
        if !std::mem::take(&mut self.lock().resting) {
            return None;
        }
        let inner = self.inner.clone();
        let release = egui_glow::CallbackFn::new(move |_, _| {
            let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
            // (Another film may have begun meanwhile.)
            if inner.frame.is_none() {
                if let Some(renderer) = inner.renderer.as_mut().and_then(Pinned::on_gl_thread) {
                    renderer.release_textures();
                }
            }
        });
        Some(egui::PaintCallback {
            rect,
            callback: Arc::new(release),
        })
    }

    /// Whether a picture of this film has been on the screen. (One that is only held may yet be
    /// refused by the renderer: then the film opens again another way.)
    pub fn has_shown(&self) -> bool {
        self.under_layer_active() || self.counters().uploaded > 0
    }

    /// Whether a picture is held (drawn on every repaint).
    pub fn has_frame(&self) -> bool {
        if self.under_layer_active() {
            return true;
        }
        let inner = self.lock();
        #[cfg(not(target_os = "android"))]
        if inner
            .wgpu
            .as_ref()
            .is_some_and(wgpu_path::WgpuVideo::has_picture)
        {
            return true;
        }
        inner.frame.is_some()
    }

    /// A paused picture was drawn before its dynamic peak was measured:
    /// request one more repaint to show it tone-mapped to that peak.
    pub fn wants_repaint(&self) -> bool {
        self.lock().redraw_wanted
    }

    /// Hands the newest decoded picture over (any thread: the session's
    /// frame thread). The picture held so far is dropped now, so a
    /// zero-copy one gives its surface back to the decoder at once. Returns
    /// whether the slot was empty or held an already drawn picture (i.e.
    /// a repaint should be requested). `film`: whose it is; one of a film
    /// that is over is not taken.
    pub fn submit_frame(&self, frame: EngineFrame, film: u64) -> bool {
        let current = || self.film.load(std::sync::atomic::Ordering::Acquire) == film;
        #[cfg(windows)]
        let frame = match self.submit_under(frame, &current) {
            Ok(wake) => return wake,
            Err(frame) => frame,
        };
        // Android: an HDR picture goes on the video layer as HDR when the display shows it.
        #[cfg(target_os = "android")]
        let frame = match self.hdr_layer.submit(frame, &current) {
            android_hdr::Shown::Drawn { first, zero_copy } => {
                let stale = {
                    let mut inner = self.lock();
                    let c = &mut inner.counters;
                    c.uploaded += 1;
                    c.drawn += 1;
                    if zero_copy {
                        c.dmabuf_draws += 1;
                    } else {
                        c.cpu_draws += 1;
                    }
                    // The interface's own picture is no longer the newest.
                    inner.fresh = false;
                    inner.frame.take()
                };
                drop(stale);
                return first;
            }
            android_hdr::Shown::Refused(frame) => frame,
        };
        // macOS: the system video layer takes the pictures it can show as they are. The rest comes
        // back for the GPU path, which reads a decoder's picture where it lies: nothing is done for
        // one that is never drawn.
        #[cfg(target_os = "macos")]
        let frame = {
            let (offer, stale, copies) = {
                let mut inner = self.lock();
                if !current() {
                    return false;
                }
                let inner = &mut *inner;
                let offer = inner.mac.offer(frame, &inner.settings, &mut inner.counters);
                let stale = match offer {
                    // The GPU path's picture is no longer the newest.
                    mac_path::Offer::Shown { .. } => {
                        inner.fresh = false;
                        inner.frame.take()
                    }
                    mac_path::Offer::Gpu(_) => None,
                };
                let takes_buffers = inner.wgpu.as_ref().is_some_and(|w| w.takes_buffers());
                (offer, stale, !takes_buffers)
            };
            drop(stale);
            match offer {
                mac_path::Offer::Shown { wake, replaced } => {
                    // Outside the lock: the replaced pixel buffer goes back to the decoder.
                    drop(replaced);
                    return wake;
                }
                mac_path::Offer::Gpu(frame) if copies => match mac_path::to_cpu(frame) {
                    Ok(frame) => frame,
                    Err(e) => {
                        let mut inner = self.lock();
                        if inner.counters.import_failures == 0 {
                            eprintln!("veylo: a decoded picture could not be copied: {e}");
                        }
                        inner.counters.import_failures += 1;
                        inner.counters.dmabuf_failures += 1;
                        return false;
                    }
                },
                mac_path::Offer::Gpu(frame) => frame,
            }
        };
        let (old, wake) = {
            let mut inner = self.lock();
            if !current() {
                (Some(frame), false)
            } else if !self.has_renderer && matches!(frame, EngineFrame::ZeroCopy(_)) {
                inner.counters.unsupported += 1;
                (Some(frame), false)
            } else {
                // (Together with the picture: the layer's stays until this one covers it.)
                #[cfg(target_os = "macos")]
                inner.mac.leave_layer();
                let was_fresh = std::mem::replace(&mut inner.fresh, true);
                if was_fresh && inner.frame.is_some() {
                    inner.counters.coalesced += 1;
                }
                (inner.frame.replace(frame), !was_fresh)
            }
        };
        // Outside the lock: plane recycling / lease release may take a while.
        drop(old);
        wake
    }

    /// The paint callback that draws the held picture. egui_glow runs it
    /// on the GL thread; the renderer draws over the **whole framebuffer**
    /// (it sets its own viewport at the origin and paints letterbox bars
    /// black), so `rect` should be the full screen rect and the callback
    /// the first thing painted, with the HUD on top. `None` without the EGL
    /// renderer: use [`Self::take_fallback_rgba`] then.
    pub fn paint_callback(
        &self,
        rect: egui::Rect,
        fit: FitMode,
        paused: bool,
    ) -> Option<egui::PaintCallback> {
        if !self.has_renderer || self.wgpu_failed() {
            return None;
        }
        #[cfg(not(target_os = "android"))]
        if self.lock().wgpu.is_some() {
            return Some(wgpu_path::paint_callback(self.inner.clone(), rect, fit));
        }
        let inner = self.inner.clone();
        let callback = egui_glow::CallbackFn::new(move |info, _painter| {
            let [w, h] = info.screen_size_px;
            inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .paint(w, h, fit, paused);
        });
        Some(egui::PaintCallback {
            rect,
            callback: Arc::new(callback),
        })
    }

    /// Without the EGL renderer: the newest CPU picture as RGBA8, once
    /// (`None` when nothing new arrived since the last call). Wider
    /// pictures are subsampled to at most `max_width` columns. The CPU
    /// frame is released after conversion.
    pub fn take_fallback_rgba(&self, max_width: u32) -> Option<FallbackPicture> {
        let frame = {
            let mut inner = self.lock();
            #[cfg(not(target_os = "android"))]
            let wgpu_draws = inner.wgpu.as_ref().is_some_and(|w| !w.failed);
            #[cfg(target_os = "android")]
            let wgpu_draws = false;
            if inner.renderer.is_some() || wgpu_draws || !inner.fresh {
                return None;
            }
            inner.fresh = false;
            let settings = inner.settings;
            (inner.frame.take()?, settings)
        };
        let (frame, settings) = frame;
        let EngineFrame::Cpu(frame) = frame else {
            return None;
        };
        let aspect = display_aspect(&frame);
        let converted = cpu_path::frame_to_rgba(&frame, max_width, &settings);
        let source = (frame.width, frame.height);
        drop(frame);
        let mut inner = self.lock();
        let Some((width, height, rgba)) = converted else {
            inner.counters.import_failures += 1;
            return None;
        };
        // Say so once per picture size: which path, why, and any subsampling.
        let shape = (source.0, source.1, width, height);
        if inner.fallback_logged != Some(shape) {
            inner.fallback_logged = Some(shape);
            let reason = inner
                .fallback_reason
                .as_deref()
                .unwrap_or("no GPU video pipeline");
            let scaled = if (width, height) == (source.0 as usize, source.1 as usize) {
                String::new()
            } else {
                format!(", shown at {width}x{height}")
            };
            eprintln!(
                "veylo: CPU fallback picture ({reason}): {}x{} converted on the CPU{scaled}",
                source.0, source.1
            );
        }
        inner.fallback_seq += 1;
        let c = &mut inner.counters;
        c.uploaded += 1;
        c.drawn += 1;
        c.cpu_draws += 1;
        Some(FallbackPicture {
            seq: inner.fallback_seq,
            width,
            height,
            rgba,
            display_aspect: aspect,
        })
    }

    /// [`Self::take_fallback_rgba`] at [`FALLBACK_MAX_WIDTH`], as
    /// `(width, height, rgba)`.
    // No caller: the player takes `FallbackPicture`s directly. Kept as the plain-tuple form.
    #[allow(dead_code)]
    pub fn fallback_cpu_rgba(&self) -> Option<(usize, usize, Vec<u8>)> {
        self.take_fallback_rgba(FALLBACK_MAX_WIDTH)
            .map(|p| (p.width, p.height, p.rgba))
    }

    /// Drops the GL renderer on the GL thread while its context is current
    /// (eframe's `App::on_exit`). Elsewhere, or never called, the renderer
    /// is leaked rather than freed without its context.
    pub fn destroy_gl(&self) {
        #[cfg(windows)]
        if let Some(layer) = self.under.as_ref() {
            layer.destroy();
        }
        let mut inner = self.lock();
        inner.frame = None;
        // The video layer leaves the window's layer tree on the main thread.
        #[cfg(target_os = "macos")]
        {
            inner.mac = mac_path::MacOutput::none();
        }
        #[cfg(not(target_os = "android"))]
        if let Some(w) = inner.wgpu.as_mut() {
            w.destroy();
        }
        let on_thread = inner
            .renderer
            .as_ref()
            .is_some_and(|p| p.thread == std::thread::current().id());
        if on_thread {
            if let Some(mut p) = inner.renderer.take() {
                // SAFETY: on the context's thread; `p` is not used again.
                unsafe { std::mem::ManuallyDrop::drop(&mut p.renderer) };
            }
        }
    }
}

/// Attaches the EGL renderer to the GL context current on this thread, or says why not.
#[cfg(not(windows))]
fn attach_current() -> Result<Renderer, String> {
    // SAFETY: eframe's context is current on this thread now; every later
    // GL call is confined to this thread (`Pinned`), and the renderer is
    // only dropped here with the context current (`destroy_gl`) or leaked.
    let attached = unsafe { EglDmaBufRenderer::new_in_current_gl_context(std::ptr::null_mut()) };
    #[cfg(target_os = "macos")]
    let attached = attached.or_else(|_| unsafe { EglDmaBufRenderer::new_in_current_cgl_context() });
    match attached {
        Ok(mut renderer) => {
            // Shared: egui_glow's own GL state is saved and restored around
            // every draw.
            renderer.set_exclusive_context(false);
            Ok(renderer)
        }
        Err(e) => Err(format!("the GL video presenter cannot attach: {e}")),
    }
}

#[cfg(windows)]
fn attach_current() -> Result<Renderer, String> {
    Err("OpenGL on Windows has no EGL for the GL video presenter".into())
}

/// Width / height of the picture as shown: sample aspect ratio and a
/// quarter-turn rotation applied.
fn display_aspect(frame: &VideoFrame) -> f32 {
    let (num, den) = frame.sar;
    let sar = if num == 0 || den == 0 {
        1.0
    } else {
        num as f32 / den as f32
    };
    let aspect = frame.width.max(1) as f32 * sar / frame.height.max(1) as f32;
    if frame.rotation_deg % 180 == 90 {
        1.0 / aspect
    } else {
        aspect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_player::{ColorRange, ColorSpace, HdrMetadata, PixelFormat};

    fn nv12(w: u32, h: u32, y: u8, cb: u8, cr: u8) -> VideoFrame {
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        VideoFrame {
            width: w,
            height: h,
            pts_secs: 0.0,
            format: PixelFormat::Nv12,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            color_range: ColorRange::Limited,
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            y_plane: vec![y; (w * h) as usize],
            y_stride: w,
            uv_plane: [cb, cr].repeat(cw * ch),
            uv_stride: (cw * 2) as u32,
            chroma_location: veylo_player::ChromaLocation::default(),
            dovi: None,
        }
    }

    #[test]
    fn software_renderer_names() {
        assert!(is_software_renderer_name(
            "llvmpipe (LLVM 19.1.7, 256 bits)"
        ));
        assert!(is_software_renderer_name("Mesa softpipe"));
        assert!(is_software_renderer_name("Software Rasterizer (swrast)"));
        assert!(is_software_renderer_name("Google SwiftShader"));
        assert!(is_software_renderer_name("LLVMPIPE"));
        assert!(!is_software_renderer_name("Apple M2 Pro (G14S B1)"));
        assert!(!is_software_renderer_name(
            "AMD Radeon Graphics (radeonsi, renoir)"
        ));
        assert!(!is_software_renderer_name("Mali-G52"));
        assert!(!is_software_renderer_name(""));
    }

    #[test]
    fn unavailable_presenter_reports_no_gpu_paths() {
        let p = VideoPresenter::new_unavailable();
        assert!(!p.has_gl_renderer());
        assert!(!p.supports_dmabuf_import());
        assert!(!p.is_software_gl());
        assert_eq!(p.draw_info(), DrawInfo::default());
        assert_eq!(p.dynamic_peak_nits(), None);
        assert!(p
            .paint_callback(egui::Rect::EVERYTHING, FitMode::Fit, false)
            .is_none());
        assert!(p.take_fallback_rgba(64).is_none());
    }

    #[test]
    fn fallback_counts_uploads_and_coalescing() {
        let p = VideoPresenter::new_unavailable();
        assert!(p.submit_frame(EngineFrame::Cpu(nv12(4, 4, 16, 128, 128)), 0));
        // A second picture before the UI took the first: coalesced, no wake.
        assert!(!p.submit_frame(EngineFrame::Cpu(nv12(4, 4, 235, 128, 128)), 0));
        assert_eq!(p.counters().coalesced, 1);
        let pic = p.take_fallback_rgba(64).expect("new picture");
        assert_eq!((pic.width, pic.height), (4, 4));
        assert_eq!(pic.seq, 1);
        assert_eq!(&pic.rgba[..4], &[255, 255, 255, 255], "newest frame wins");
        // Nothing new: no second hand-out, counters unchanged.
        assert!(p.take_fallback_rgba(64).is_none());
        let c = p.counters();
        assert_eq!(
            (c.uploaded, c.drawn, c.cpu_draws, c.dmabuf_draws),
            (1, 1, 1, 0)
        );
        // The slot was drained: the next picture wakes the UI again.
        assert!(p.submit_frame(EngineFrame::Cpu(nv12(4, 4, 16, 128, 128)), 0));
        let pic = p.take_fallback_rgba(64).unwrap();
        assert_eq!(pic.seq, 2);
        assert_eq!(&pic.rgba[..4], &[0, 0, 0, 255]);
        p.reset_for_new_session();
        assert_eq!(p.counters(), PresenterCounters::default());
        assert!(!p.has_frame());
    }

    #[test]
    fn fallback_subsamples_and_keeps_aspect() {
        let p = VideoPresenter::new_unavailable();
        let mut f = nv12(8, 4, 126, 128, 128);
        f.sar = (2, 1);
        p.submit_frame(EngineFrame::Cpu(f), 0);
        let pic = p.take_fallback_rgba(4).unwrap();
        assert_eq!((pic.width, pic.height), (4, 2));
        assert_eq!(pic.rgba.len(), 4 * 2 * 4);
        assert!((pic.display_aspect - 4.0).abs() < 1e-6);
    }

    #[test]
    fn rgba_frames_pass_through() {
        let mut f = nv12(2, 1, 0, 0, 0);
        f.format = PixelFormat::Rgba8;
        f.y_plane = vec![10, 20, 30, 0, 40, 50, 60, 7];
        f.y_stride = 8;
        f.uv_plane.clear();
        let (w, h, rgba) =
            cpu_path::frame_to_rgba(&f, 16, &VideoRenderSettings::default()).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn short_planes_are_refused() {
        let mut f = nv12(4, 4, 16, 128, 128);
        f.y_plane.truncate(3);
        assert!(cpu_path::frame_to_rgba(&f, 16, &VideoRenderSettings::default()).is_none());
        let p = VideoPresenter::new_unavailable();
        p.submit_frame(EngineFrame::Cpu(f), 0);
        assert!(p.take_fallback_rgba(16).is_none());
        assert_eq!(p.counters().import_failures, 1);
    }

    #[test]
    fn limited_range_colours() {
        let f = nv12(2, 2, 0, 0, 0);
        let m = cpu_path::Converter::new(&f, 8, &VideoRenderSettings::default());
        assert_eq!(m.pixel(16, 128, 128), [0, 0, 0]);
        assert_eq!(m.pixel(235, 128, 128), [255, 255, 255]);
        let red = m.pixel(63, 102, 240);
        assert!(red[0] > 240 && red[1] < 10 && red[2] < 10, "{red:?}");
    }

    #[test]
    fn a_dmabuf_skip_is_taken_once_and_shared_by_clones() {
        let p = VideoPresenter::new_unavailable();
        assert!(!p.take_dmabuf_skip());
        p.clone().skip_dmabuf_once();
        assert!(p.take_dmabuf_skip());
        assert!(!p.take_dmabuf_skip());
    }

    /// Regression: a film whose pictures could not be drawn counted as shown, so it was never
    /// opened again another way; and one that needed that needed it for every film.
    #[test]
    fn copies_that_draw_are_asked_for_from_then_on() {
        let p = VideoPresenter::new_unavailable();
        assert!(!p.has_shown());
        assert!(!p.take_dmabuf_skip());
        // Tried, and it did not help: the next film has its chance.
        p.skip_dmabuf_once();
        assert!(p.take_dmabuf_skip());
        assert!(!p.take_dmabuf_skip());
        // A film that never needed it says nothing.
        p.copies_drew();
        assert!(!p.take_dmabuf_skip());
        p.skip_dmabuf_once();
        assert!(p.take_dmabuf_skip());
        p.copies_drew();
        for _ in 0..3 {
            assert!(p.take_dmabuf_skip());
        }
    }
}
