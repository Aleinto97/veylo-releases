//! LG televisions: the player session's use of the video window under the interface
//! (`webos.rs`): the television decodes and shows the picture itself
//! (`veylo_player::hwdec::starfish`), so here it is only given its place, and the stream is asked
//! for again when the television took its decoder away.

use crate::presenter::VideoPresenter;
use crate::video_layer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use veylo_player::engine::{
    EngineCommand as Cmd, EngineFrame, EngineState, PlayerHandle, StateWatch,
};
use veylo_player::hwdec::direct_output as policy;
use veylo_player::hwdec::starfish;
use veylo_player::FitMode;

/// The picture handed over last is on the television's layer, not one to draw here.
static ON_LAYER: AtomicBool = AtomicBool::new(false);

/// Whether the layer shows the picture now.
pub fn active() -> bool {
    ON_LAYER.load(Ordering::Relaxed)
        && crate::webos::has_video_window()
        && starfish::showing().is_some_and(|s| s.visible)
}

/// The television shows what it was sent, if it is the one to show it: after a jump its layer
/// comes up again a moment after the player stands there.
pub(super) fn settled() -> bool {
    !ON_LAYER.load(Ordering::Relaxed) || active()
}

/// The decoder is asked for pictures of its own even where the GPU cannot import any: the
/// television's never come here.
pub(super) fn direct_only(presenter: &VideoPresenter) -> bool {
    crate::webos::has_video_window() && !presenter.supports_dmabuf_import()
}

pub(super) fn hdr_surface() -> bool {
    active() && policy::direct_signal().is_hdr()
}

/// What became of a picture the engine handed over.
#[allow(clippy::large_enum_variant)]
pub(super) enum Pumped {
    /// The television shows it. The interface looks again after this long.
    Layer(Option<Duration>),
    /// A picture for the GPU presenter.
    Gpu(EngineFrame),
}

/// The interface looks at the time this often while the film runs; what changes sooner (a caption)
/// wakes it at once. Drawing it for every picture would only cost the television.
const LOOK_EVERY: Duration = Duration::from_millis(250);

pub(super) struct DirectPump {
    state: StateWatch,
    /// The captions on the screen, told apart by their place in memory and number.
    caption: u64,
}

impl DirectPump {
    pub(super) fn new(state: StateWatch) -> Self {
        Self { state, caption: 0 }
    }

    pub(super) fn present(&mut self, frame: EngineFrame) -> Pumped {
        let on_layer = matches!(&frame, EngineFrame::ZeroCopy(z) if starfish::on_tv_layer(z));
        let was = ON_LAYER.swap(on_layer, Ordering::Relaxed);
        if !on_layer {
            return Pumped::Gpu(frame);
        }
        let caption = caption_of(&self.state.state_arc());
        let same = was && std::mem::replace(&mut self.caption, caption) == caption;
        Pumped::Layer(same.then_some(LOOK_EVERY))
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
    generation: u64,
    revive: starfish::Revive,
    cleared_gpu_picture: bool,
    pictures: u64,
}

impl LayerLink {
    pub(super) fn new(_: &VideoPresenter, _: &crate::backend::Settings) -> Self {
        Self {
            generation: 0,
            revive: Default::default(),
            cleared_gpu_picture: false,
            pictures: 0,
        }
    }

    /// Which output shows this session's picture, for the stats and the profile line.
    pub(super) fn output(&self, s: &EngineState) -> Option<crate::playback::VideoOutput> {
        let direct = active();
        let signal = policy::direct_signal();
        Some(crate::playback::VideoOutput {
            direct,
            hdr: direct && signal.is_hdr(),
            signal: if direct {
                signal.label()
            } else if s.transfer != veylo_player::TransferFunction::Sdr {
                "SDR tone-mapped"
            } else {
                "SDR"
            },
            reason: if direct {
                "the television's own video pipeline"
            } else {
                "the television does not decode this stream"
            },
            rendered: self.pictures,
            late: 0,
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
        if crate::webos::away() {
            // Another app has the screen: the film waits where it is.
            if !s.paused {
                let _ = handle.send(Cmd::Pause);
            }
            return false;
        }
        let Some(showing) = starfish::showing() else {
            self.cleared_gpu_picture = false;
            return false;
        };
        if showing.lost && s.loaded && !s.ended {
            if let Some(at) = self.revive.at(&showing, s) {
                let _ = handle.send(Cmd::SeekAbsolute(at));
            }
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect();
        let px = |v: f32| (v * ppp).round().max(0.0) as u32;
        let (wide, high) = (px(screen.width()), px(screen.height()));
        let at = video_layer::picture_rect(
            wide,
            high,
            f64::from(showing.width) / f64::from(showing.height.max(1)),
            fit,
            &presenter.settings(),
        );
        if self.generation != showing.generation {
            self.generation = showing.generation;
            crate::webos::forget_place();
        }
        if let Some(at) = at {
            // The part that shows is counted in the stream's own pixels.
            let source = if s.width > 0 && s.height > 0 {
                (s.width, s.height)
            } else {
                (showing.width, showing.height)
            };
            crate::webos::place(source, at, (wide as i32, high as i32));
        }
        if !active() {
            self.cleared_gpu_picture = false;
            // The first picture is on its way: look again when it shows.
            if ON_LAYER.load(Ordering::Relaxed) {
                ctx.request_repaint_after(Duration::from_millis(40));
            }
            return false;
        }
        self.pictures = s.decoded_frames;
        if !std::mem::replace(&mut self.cleared_gpu_picture, true) {
            presenter.drop_held_picture();
        }
        let hole = at.map_or(screen, |[l, t, w, h]| {
            egui::Rect::from_min_size(
                egui::pos2(l as f32 / ppp, t as f32 / ppp),
                egui::vec2(w as f32 / ppp, h as f32 / ppp),
            )
            .intersect(screen)
        });
        if hole.is_positive() {
            ctx.layer_painter(egui::LayerId::background())
                .add(crate::presenter_android::window_onto_layer(hole));
        }
        true
    }
}

impl Drop for LayerLink {
    fn drop(&mut self) {
        ON_LAYER.store(false, Ordering::Relaxed);
    }
}
