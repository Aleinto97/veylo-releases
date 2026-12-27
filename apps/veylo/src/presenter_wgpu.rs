//! The presenter's wgpu path (a child of `presenter.rs`): the picture through the player's
//! wgpu colour pipeline ([`EmbeddedRenderer`]) on eframe's own device, in an `egui_wgpu` paint
//! callback under the UI.
//!
//! The same one-slot mailbox as the GL path: the session's frame thread puts the newest picture
//! in the slot ([`VideoPresenter::submit_frame`]); the callback's `prepare` uploads it only when
//! it is new (one `write_texture` per plane into textures kept while the size and format stay),
//! writes the uniforms only when they changed, and hands the CPU frame back to its pool at once;
//! its `paint` draws the held textures on every repaint (a HUD fade, a paused picture). Uploaded
//! counts a picture at its first draw, drawn every draw, so the counters read as on GL.
//!
//! macOS: a decoder's picture is not uploaded at all: its planes are sampled where they lie
//! ([`EmbeddedRenderer::import`]).
//!
//! The pipeline (one shader for every format and transfer) is built on the render thread the
//! first time it is needed (`warm_up`, or the first picture), inside error scopes: a backend
//! that rejects it (an old shader compiler) leaves the presenter on the CPU fallback with one
//! log line, never a panic.

use super::*;
use eframe::egui_wgpu;
use std::time::Instant;
use veylo_player::render::{
    DrawPath, EmbeddedRenderer, HdrToneMapMode, P010Path, SDR_REFERENCE_WHITE_NITS,
};
use veylo_player::PixelFormat;

/// eframe's device and what the picture keeps on it.
pub(super) struct WgpuVideo {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    pub(super) info: wgpu::AdapterInfo,
    pub(super) p010: P010Path,
    renderer: Option<EmbeddedRenderer>,
    /// Building the pipeline failed: no GPU picture (CPU fallback).
    pub(super) failed: bool,
    /// The pipeline should be built at the next prepare (`warm_up`).
    build_wanted: bool,
    /// macOS: the GPU refused a decoder's own picture; they are copied from then on.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    copies: bool,
    /// The uploaded picture was not drawn yet.
    undrawn: bool,
    /// This frame's prepare left a picture to draw.
    ready: bool,
    /// The last upload, for the stats HUD, and whether it was none: the GPU reads the decoder's
    /// own memory.
    upload_ms: f32,
    imported: bool,
    ten_bit: bool,
    drew_any: bool,
}

impl WgpuVideo {
    pub(super) fn new(rs: &egui_wgpu::RenderState) -> Self {
        let info = rs.adapter.get_info();
        if rs.target_format.is_srgb() {
            eprintln!(
                "veylo: the window's surface format {:?} is sRGB; video colours may be too light",
                rs.target_format
            );
        }
        // A wgpu validation error must not take the app down (wgpu's default handler panics):
        // log the first few and carry on.
        rs.device
            .on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| {
                static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                    eprintln!(
                        "veylo: GPU error: {}",
                        crate::backend::redact_diagnostic(&e.to_string())
                    );
                }
            }));
        rs.device.set_device_lost_callback(|reason, why| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                let why = crate::backend::redact_diagnostic(&why);
                eprintln!("veylo: the graphics device was lost: {why}");
                crate::gpu::note_device_lost();
            }
        });
        let p010 = if rs
            .device
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
        {
            P010Path::Unorm16
        } else {
            P010Path::Uint16
        };
        Self {
            device: rs.device.clone(),
            queue: rs.queue.clone(),
            format: rs.target_format,
            info,
            p010,
            renderer: None,
            failed: false,
            build_wanted: false,
            copies: false,
            undrawn: false,
            ready: false,
            upload_ms: 0.,
            imported: false,
            ten_bit: false,
            drew_any: false,
        }
    }

    /// Whether the adapter is a software rasteriser (WARP, llvmpipe / lavapipe, SwiftShader).
    pub(super) fn is_software(&self) -> bool {
        self.info.device_type == wgpu::DeviceType::Cpu
            || is_software_renderer_name(&self.info.name)
            || is_software_renderer_name(&self.info.driver)
    }

    /// `"wgpu · Vulkan · Apple M2 (G14G B1)"`, for the stats HUD.
    pub(super) fn label(&self) -> String {
        format!(
            "wgpu · {} · {}",
            api_name(self.info.backend),
            self.info.name.trim()
        )
    }

    /// The `VEYLO_PROFILE` start line (CI reads the API and the adapter from it).
    pub(super) fn profile_line(&self) -> String {
        format!(
            "Veylo profile WGPU {} {} driver=\"{} {}\" device_type={:?} video_renderer={} p010={:?} software={}",
            api_name(self.info.backend),
            self.info.name.trim(),
            self.info.driver.trim(),
            self.info.driver_info.trim(),
            self.info.device_type,
            u8::from(!self.failed),
            self.p010,
            u8::from(self.is_software()),
        )
    }

    pub(super) fn has_picture(&self) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(EmbeddedRenderer::has_picture)
    }

    pub(super) fn want_build(&mut self) {
        self.build_wanted = !self.failed && self.renderer.is_none();
    }

    pub(super) fn set_settings(&mut self, settings: VideoRenderSettings) {
        let settings = self.within_reach(settings);
        if let Some(r) = self.renderer.as_mut() {
            r.set_settings(settings);
        }
    }

    /// `settings` without the heavy passes where the processor draws, as the other renderers do.
    fn within_reach(&self, settings: VideoRenderSettings) -> VideoRenderSettings {
        if self.is_software() {
            settings.without_heavy_passes()
        } else {
            settings
        }
    }

    /// Forgets the held picture (a new session) and frees its textures.
    pub(super) fn clear(&mut self) {
        if let Some(r) = self.renderer.as_mut() {
            r.clear();
        }
        self.undrawn = false;
        self.ready = false;
        self.drew_any = false;
        self.upload_ms = 0.;
    }

    /// Drops the pipeline and its textures (the window is closing).
    pub(super) fn destroy(&mut self) {
        self.renderer = None;
        self.ready = false;
    }

    /// How the last picture was drawn, as the GL renderer reports it.
    pub(super) fn draw_info(&self, settings: &VideoRenderSettings) -> DrawInfo {
        let settings = self.within_reach(*settings);
        let Some(r) = self.renderer.as_ref().filter(|_| self.drew_any) else {
            return DrawInfo::default();
        };
        let hdr = r.transfer() != TransferFunction::Sdr;
        let (path, upload_ms, import_ms) = match self.imported {
            true => (DrawPath::MetalTexture, 0., self.upload_ms),
            false => (DrawPath::CpuUpload, self.upload_ms, 0.),
        };
        DrawInfo {
            path,
            upload_ms,
            import_ms,
            gpu_ms: None,
            tone_map: settings.hdr_tone_map,
            passthrough: hdr && settings.hdr_tone_map == HdrToneMapMode::Passthrough,
            target_nits: settings.hdr_target_nits,
            source_peak_nits: r.source_peak_nits().unwrap_or(SDR_REFERENCE_WHITE_NITS),
            output_gamut: settings.output_gamut,
            perceptual_gamut: settings.perceptual_gamut,
            ten_bit_upload: self.ten_bit && !self.imported,
        }
    }

    /// macOS: whether a decoder's own picture may come here as it is.
    #[cfg(target_os = "macos")]
    pub(super) fn takes_buffers(&self) -> bool {
        !self.failed && !self.copies
    }

    /// Builds the pipeline if it is not yet (on the render thread, inside error scopes).
    /// Returns whether there is one.
    fn ensure(&mut self, settings: VideoRenderSettings) -> bool {
        self.build_wanted = false;
        if self.renderer.is_some() || self.failed {
            return self.renderer.is_some();
        }
        let started = Instant::now();
        let scopes = [
            wgpu::ErrorFilter::Internal,
            wgpu::ErrorFilter::OutOfMemory,
            wgpu::ErrorFilter::Validation,
        ]
        .map(|filter| self.device.push_error_scope(filter));
        let mut renderer = EmbeddedRenderer::new(&self.device, &self.queue, self.format);
        let mut error = None;
        // Innermost first, as they were pushed.
        for scope in scopes.into_iter().rev() {
            if let Some(e) = resolve(scope.pop()) {
                error.get_or_insert(e);
            }
        }
        match error {
            None => {
                renderer.set_settings(self.within_reach(settings));
                self.renderer = Some(renderer);
                if std::env::var_os("VEYLO_PROFILE").is_some() {
                    eprintln!(
                        "Veylo profile video pipeline built in {} ms",
                        started.elapsed().as_millis()
                    );
                }
                true
            }
            Some(e) => {
                self.failed = true;
                eprintln!(
                    "veylo: video uses the CPU fallback: the GPU ({}) refused the video \
                     pipeline ({}); pictures are converted on the CPU, at most {} pixels wide",
                    self.label(),
                    crate::backend::redact_diagnostic(&e.to_string()),
                    FALLBACK_MAX_WIDTH
                );
                false
            }
        }
    }
}

/// The name people know a wgpu backend by.
fn api_name(b: wgpu::Backend) -> &'static str {
    match b {
        wgpu::Backend::Dx12 => "Direct3D 12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Gl => "OpenGL ES",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "none",
    }
}

/// Polls a future that native wgpu resolves at once (`pop_error_scope`).
fn resolve<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

impl Inner {
    /// The callback's `prepare`: builds the pipeline if needed, uploads a new picture, writes
    /// the uniforms for a `size` viewport. Returns the CPU frame to drop outside the lock.
    fn prepare_wgpu(&mut self, size: (u32, u32), fit: FitMode) -> Option<EngineFrame> {
        let settings = self.settings;
        let w = self.wgpu.as_mut()?;
        w.ready = false;
        if w.failed {
            // The CPU fallback takes the pictures (`take_fallback_rgba`).
            return None;
        }
        let frame = if std::mem::take(&mut self.fresh) {
            self.frame.take()
        } else {
            None
        };
        if frame.is_none() && w.renderer.is_none() && !w.build_wanted {
            return None;
        }
        if !w.ensure(settings) {
            // Refused just now: this picture goes back, the fallback converts the next ones.
            self.counters.import_failures += u64::from(frame.is_some());
            return frame;
        }
        let Some(renderer) = w.renderer.as_mut() else {
            return frame;
        };
        let upload = match &frame {
            Some(EngineFrame::Cpu(f)) => {
                let started = Instant::now();
                w.imported = false;
                Some(renderer.upload(f).map(|()| {
                    (
                        started.elapsed().as_secs_f32() * 1000.,
                        f.format == PixelFormat::P010,
                    )
                }))
            }
            #[cfg(target_os = "macos")]
            Some(EngineFrame::ZeroCopy(z)) => {
                let started = Instant::now();
                let taken = renderer.import(z).or_else(|e| {
                    eprintln!(
                        "veylo: the GPU cannot read the decoder's pictures ({}); they are copied",
                        crate::backend::redact_diagnostic(&e.to_string())
                    );
                    w.copies = true;
                    veylo_player::hwdec::pixel_buffer_macos::copy_to_cpu(z)
                        .and_then(|f| renderer.upload(&f))
                });
                w.imported = !w.copies;
                Some(taken.map(|()| {
                    (
                        started.elapsed().as_secs_f32() * 1000.,
                        z.format == PixelFormat::P010,
                    )
                }))
            }
            #[cfg(not(target_os = "macos"))]
            Some(EngineFrame::ZeroCopy(_)) => {
                // Nothing on this path imports DMA-BUFs (the session asks for CPU pictures).
                self.counters.unsupported += 1;
                None
            }
            None => None,
        };
        if matches!(upload, Some(Err(_))) {
            renderer.clear();
        }
        let ready = renderer.prepare(size, fit);
        match upload {
            Some(Ok((ms, ten_bit))) => {
                w.upload_ms = ms;
                w.ten_bit = ten_bit;
                w.undrawn = true;
            }
            Some(Err(e)) => {
                if self.counters.import_failures == 0 {
                    eprintln!("veylo: video upload failed: {e}");
                }
                self.counters.import_failures += 1;
                w.undrawn = false;
            }
            None => {}
        }
        w.ready = ready;
        frame
    }

    /// The callback's `paint`: draws the held picture into egui's pass.
    fn paint_wgpu(&mut self, pass: &mut wgpu::RenderPass<'static>) {
        let Some(w) = self.wgpu.as_mut().filter(|w| w.ready) else {
            return;
        };
        let Some(renderer) = w.renderer.as_ref() else {
            return;
        };
        renderer.paint(pass);
        w.drew_any = true;
        let c = &mut self.counters;
        c.drawn += 1;
        if w.imported {
            c.dmabuf_draws += 1;
        } else {
            c.cpu_draws += 1;
        }
        if std::mem::take(&mut w.undrawn) {
            c.uploaded += 1;
        }
    }
}

/// The picture under the UI, for one frame: `rect` is the whole screen.
struct VideoCallback {
    inner: Arc<Mutex<Inner>>,
    rect: egui::Rect,
    fit: FitMode,
}

impl egui_wgpu::CallbackTrait for VideoCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        _resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let vp = egui::epaint::ViewportInPixels::from_points(
            &self.rect,
            screen.pixels_per_point,
            screen.size_in_pixels,
        );
        let size = (vp.width_px.max(0) as u32, vp.height_px.max(0) as u32);
        let done = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare_wgpu(size, self.fit);
        // Outside the lock: plane recycling may take a while.
        drop(done);
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .paint_wgpu(pass);
    }
}

pub(super) fn paint_callback(
    inner: Arc<Mutex<Inner>>,
    rect: egui::Rect,
    fit: FitMode,
) -> egui::PaintCallback {
    egui_wgpu::Callback::new_paint_callback(rect, VideoCallback { inner, rect, fit })
}
