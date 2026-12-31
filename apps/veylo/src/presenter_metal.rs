//! The presenter's Metal path (a child of `presenter.rs`): the pictures that the system's video layer cannot show as
//! they are, drawn in the midst of the interface ([`MetalRenderer`]).
//!
//! The same one-slot mailbox as the GL path: the session's frame thread puts the newest picture in the slot
//! ([`VideoPresenter::submit_frame`]); it is taken over when the interface is drawn next, and drawn again with every
//! repaint (a HUD that fades, a paused picture). A decoder's picture is not copied: its planes are sampled where they
//! lie. The counters read as on GL.

use super::*;
use std::time::Instant;
use veylo_player::render::metal_macos::MetalRenderer;
use veylo_player::render::{DrawPath, HdrToneMapMode, SDR_REFERENCE_WHITE_NITS};
use veylo_player::PixelFormat;
use veylo_window::mac::{Callback, Drawing};

/// What the picture keeps in the graphics' memory.
#[derive(Default)]
pub(super) struct MetalVideo {
    renderer: Option<MetalRenderer>,
    /// The shader was refused: no picture by the graphics (the processor converts them).
    pub(super) failed: bool,
    /// The graphics refused a decoder's own picture: they are copied from then on.
    copies: bool,
    /// The picture was not drawn yet.
    undrawn: bool,
    /// How long it took to take the last picture over, and whether it is the decoder's own.
    took_ms: f32,
    imported: bool,
    ten_bit: bool,
    drew_any: bool,
}
impl MetalVideo {
    pub(super) fn has_picture(&self) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(MetalRenderer::has_picture)
    }
    pub(super) fn set_settings(&mut self, settings: VideoRenderSettings) {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.set_settings(settings);
        }
    }
    /// Forgets the picture (another film).
    pub(super) fn clear(&mut self) {
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.clear();
        }
        (self.undrawn, self.drew_any, self.took_ms) = (false, false, 0.);
    }
    /// The window closes.
    pub(super) fn destroy(&mut self) {
        self.renderer = None;
    }
    /// A decoder's own picture may come here as it is.
    pub(super) fn takes_buffers(&self) -> bool {
        !self.failed && !self.copies
    }
    /// How the last picture was drawn, as the GL renderer reports it.
    pub(super) fn draw_info(&self, settings: &VideoRenderSettings) -> DrawInfo {
        let Some(renderer) = self.renderer.as_ref().filter(|_| self.drew_any) else {
            return DrawInfo::default();
        };
        let is_hdr = renderer.transfer() != TransferFunction::Sdr;
        let (path, upload_ms, import_ms) = match self.imported {
            true => (DrawPath::MetalTexture, 0., self.took_ms),
            false => (DrawPath::CpuUpload, self.took_ms, 0.),
        };
        DrawInfo {
            path,
            upload_ms,
            import_ms,
            gpu_ms: None,
            tone_map: settings.hdr_tone_map,
            passthrough: is_hdr && settings.hdr_tone_map == HdrToneMapMode::Passthrough,
            target_nits: settings.hdr_target_nits,
            source_peak_nits: renderer
                .source_peak_nits()
                .unwrap_or(SDR_REFERENCE_WHITE_NITS),
            output_gamut: settings.output_gamut,
            perceptual_gamut: settings.perceptual_gamut,
            ten_bit_upload: self.ten_bit && !self.imported,
        }
    }
    fn renderer(
        &mut self,
        drawing: &Drawing<'_>,
        settings: VideoRenderSettings,
    ) -> Option<&mut MetalRenderer> {
        if self.renderer.is_none() && !self.failed {
            let started = Instant::now();
            match MetalRenderer::new(drawing.device) {
                Ok(mut renderer) => {
                    renderer.set_settings(settings);
                    self.renderer = Some(renderer);
                    if crate::profile_enabled() {
                        eprintln!(
                            "Veylo profile video pipeline built in {} ms",
                            started.elapsed().as_millis()
                        );
                    }
                }
                Err(e) => {
                    self.failed = true;
                    eprintln!(
                        "veylo: video uses the CPU fallback ({}): pictures are converted on the CPU, at most \
                         {FALLBACK_MAX_WIDTH} pixels wide",
                        crate::backend::redact_diagnostic(&e.to_string())
                    );
                }
            }
        }
        self.renderer.as_mut()
    }
}

impl Inner {
    /// Takes a new picture over, and draws the one there is. The frame to drop outside the lock.
    fn paint_metal(
        &mut self,
        drawing: &Drawing<'_>,
        size: (u32, u32),
        fit: FitMode,
    ) -> Option<EngineFrame> {
        let settings = self.settings;
        let video = &mut self.metal;
        let frame = match std::mem::take(&mut self.fresh) {
            true => self.frame.take(),
            false => None,
        };
        if frame.is_none() && !video.has_picture() || video.failed {
            return frame;
        }
        let started = Instant::now();
        let copies = video.copies;
        let Some(renderer) = video.renderer(drawing, settings) else {
            // Refused just now: this picture is lost, the processor converts the next ones.
            self.counters.import_failures += u64::from(frame.is_some());
            return frame;
        };
        let mut now_copies = copies;
        let taken = frame.as_ref().map(|frame| match frame {
            EngineFrame::Cpu(f) => {
                let taken = renderer.upload(f);
                taken.map(|()| (false, f.format == PixelFormat::P010))
            }
            EngineFrame::ZeroCopy(z) => {
                let taken = renderer.import(z).or_else(|e| {
                    eprintln!(
                        "veylo: the GPU cannot read the decoder's pictures ({}); they are copied",
                        crate::backend::redact_diagnostic(&e.to_string())
                    );
                    now_copies = true;
                    veylo_player::hwdec::pixel_buffer_macos::copy_to_cpu(z)
                        .and_then(|f| renderer.upload(&f))
                });
                taken.map(|()| (!now_copies, z.format == PixelFormat::P010))
            }
        });
        if matches!(taken, Some(Err(_))) {
            renderer.clear();
        }
        // SAFETY: the interface's own encoder, which is open while it is painted.
        let is_drawn = unsafe { renderer.paint(drawing.encoder, size, fit) };
        video.copies = now_copies;
        match taken {
            Some(Ok((imported, ten_bit))) => {
                (video.imported, video.ten_bit, video.undrawn) = (imported, ten_bit, true);
                video.took_ms = started.elapsed().as_secs_f32() * 1000.;
            }
            Some(Err(e)) => {
                if self.counters.import_failures == 0 {
                    eprintln!("veylo: video upload failed: {e}");
                }
                self.counters.import_failures += 1;
                video.undrawn = false;
            }
            None => {}
        }
        if is_drawn {
            video.drew_any = true;
            let c = &mut self.counters;
            c.drawn += 1;
            if video.imported {
                c.dmabuf_draws += 1;
            } else {
                c.cpu_draws += 1;
            }
            if std::mem::take(&mut video.undrawn) {
                c.uploaded += 1;
            }
        }
        frame
    }
}

/// The picture under the interface, for one frame: `rect` is the whole window.
pub(super) fn paint_callback(
    inner: Arc<Mutex<Inner>>,
    rect: egui::Rect,
    fit: FitMode,
) -> egui::PaintCallback {
    let draw = move |info: egui::PaintCallbackInfo, drawing: &Drawing<'_>| {
        let [wide, high] = info.screen_size_px;
        let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
        let done = inner.paint_metal(drawing, (wide, high), fit);
        drop(inner);
        // Outside the lock: what a picture lay in may take a while to go back.
        drop(done);
    };
    egui::PaintCallback {
        rect,
        callback: Arc::new(Callback::new(draw)),
    }
}
