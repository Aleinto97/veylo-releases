//! Android: HDR pictures the GPU renderer draws, on the video layer under the interface.
//!
//! The interface's window is SDR, so whatever the GPU presenter draws there is tone-mapped to
//! SDR. When the decoder cannot render a stream straight into the video layer (Dolby Vision
//! Profile 5 without a Dolby Vision decoder and display: the IPT shader has to run; an HDR
//! stream with picture controls, sharpening, debanding or a rotation), the picture still reaches
//! an HDR display as HDR here: the renderer draws it into the video layer's Surface as 10-bit
//! BT.2020 PQ (HLG for HLG on a display that shows it), with its HDR10 metadata
//! ([`EglWindowOutput`]), and the player screen leaves the picture's rectangle transparent as
//! it does for direct output (`video_layer_android::showing`).
//!
//! Pictures arrive on the session's frame thread and are drawn and presented there, so the
//! interface neither repaints for them nor waits for them: making the output takes a few hundred
//! milliseconds, and showing a picture up to a refresh. The layer's window is taken through the same hand-over
//! as a direct decoder's (`DisplaySurface`): a decoder that goes direct later takes it back, and
//! the layer lets go at the next picture or interface frame. Anything that fails hands the
//! pictures back to the interface's renderer (SDR) for the rest of the session, with one log
//! line. `VEYLO_HDR_LAYER=off` / `setprop debug.veylo.hdr_layer off` turns it off.

use crate::video_layer_android as layer;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard};
use veylo_player::engine::EngineFrame;
use veylo_player::hwdec::direct_output::{self as policy, TakenWindow};
use veylo_player::render::dmabuf_egl::{EglWindowOutput, WindowSignal};
use veylo_player::render::{DrawInfo, VideoRenderSettings};

/// What the layer shows now: 0 nothing, 1 PQ, 2 HLG (read by the stats without the lock).
static SIGNAL: AtomicU8 = AtomicU8::new(0);

/// The signal a GPU-drawn picture leaves in on the video layer now (`None`: the GPU picture is
/// on the interface's SDR window, or there is none).
pub fn active_signal() -> Option<WindowSignal> {
    match SIGNAL.load(Ordering::Relaxed) {
        1 => Some(WindowSignal::Pq),
        2 => Some(WindowSignal::Hlg),
        _ => None,
    }
}

fn set_signal(s: Option<WindowSignal>) {
    SIGNAL.store(
        match s {
            None => 0,
            Some(WindowSignal::Pq) => 1,
            Some(WindowSignal::Hlg) => 2,
        },
        Ordering::Relaxed,
    );
}

fn turned_off() -> bool {
    let off = |v: &str| matches!(v.trim(), "0" | "off" | "false" | "no");
    std::env::var("VEYLO_HDR_LAYER").is_ok_and(|v| off(&v))
        || crate::android::property(c"debug.veylo.hdr_layer").is_some_and(|v| off(&v))
}

/// `EglWindowOutput` is not `Send` only because GL contexts belong to one thread at a time;
/// it is only used by whoever has it in hand, and binds its context around every call.
struct Output(EglWindowOutput);
// SAFETY: see the type's documentation.
unsafe impl Send for Output {}

/// The output and the window it draws into: they come and go together.
struct Stage {
    output: Output,
    window: TakenWindow,
}
// SAFETY: `window` is a pointer with its own reference, only handed to the output and back to the
// provider; the output, see `Output`.
unsafe impl Send for Stage {}

impl Stage {
    /// Destroys the output and gives the window back, in this order.
    fn strike(self) {
        drop(self.output);
        if let Some(p) = policy::display_surface() {
            p.give_back(self.window.token, self.window.window);
        }
    }
}

#[derive(Default)]
struct Core {
    /// (Not here while the frame thread draws: see `drawing`.)
    stage: Option<Stage>,
    /// The frame thread has the stage in hand.
    drawing: bool,
    /// The picture on the layer (kept for redraws).
    frame: Option<EngineFrame>,
    settings: VideoRenderSettings,
    /// Settings changed since the last draw.
    dirty: bool,
    /// The layer failed in this session: the interface draws.
    failed: bool,
    /// A picture was presented on this output.
    shown: bool,
    /// Counts sessions: a window that arrives for one that ended meanwhile goes back.
    session: u64,
    info: DrawInfo,
    /// Pictures in a row that took the GPU too long.
    heavy: u32,
}

/// Longer than this for one picture (ms) the GPU cannot keep up with a film, and so many in a row
/// are no hiccup.
const HEAVY_MS: f32 = 25.0;
const HEAVY_PICTURES: u32 = 12;

/// What became of a picture handed to the layer.
#[allow(clippy::large_enum_variant)] // the picture comes back as it was handed over
pub enum Shown {
    /// On the layer. `first`: the first on this window (the interface looks again, to open
    /// its window onto the layer).
    Drawn { first: bool, zero_copy: bool },
    /// Not for the layer: the interface's renderer draws it.
    Refused(EngineFrame),
}

#[derive(Default)]
pub struct HdrLayer {
    core: Mutex<Core>,
}

impl HdrLayer {
    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The layer's turn with a new picture (the session's frame thread). `current`: whether its
    /// film is still on, asked with the layer in hand.
    pub fn submit(&self, frame: EngineFrame, current: &dyn Fn() -> bool) -> Shown {
        let d = layer::display();
        let wanted = WindowSignal::of_frame(&frame, d.hdr10 || d.hdr10_plus, d.hlg);
        let mut core = self.core();
        if !current() {
            return Shown::Refused(frame);
        }
        let signal = wanted.filter(|_| !core.failed && d.known && !turned_off());
        let provider = policy::display_surface().filter(|p| p.available());
        let (Some(signal), Some(provider)) = (signal, provider) else {
            leave(core);
            return Shown::Refused(frame);
        };
        let session = core.session;
        let mut stage = core.stage.take();
        // The window went back to a decoder or the Surface was replaced; or the stream's signal
        // changed: a new output.
        let stale = stage
            .as_ref()
            .is_some_and(|s| !provider.valid(s.window.token) || s.output.0.signal() != signal);
        if stale {
            core.stage = stage.take();
            leave(core);
            core = self.core();
        }
        core.drawing = stage.is_some();
        let settings = core.settings;
        core.dirty = false;
        drop(core);
        // From here on without the lock, which the interface takes with every frame of its own.
        let stage = match stage {
            Some(stage) => Ok(stage),
            None => {
                let size = display_size(&frame);
                // (Waits for the Surface and for an older decoder to let go of it, seconds at
                // worst.)
                let Some(window) = provider.take(size.0, size.1) else {
                    // No Surface (yet): the interface draws, and the next picture asks again.
                    return Shown::Refused(frame);
                };
                set_up(window, signal, size, d.panel, settings)
            }
        };
        let mut stage = match stage {
            Ok(stage) => stage,
            Err(e) => {
                eprintln!("veylo: the video layer cannot show HDR from the GPU: {e}");
                self.core().failed = true;
                return Shown::Refused(frame);
            }
        };
        let zero_copy = matches!(frame, EngineFrame::ZeroCopy(_));
        let out = &mut stage.output.0;
        let drawn = out.draw(&frame).map(|()| out.draw_info());
        let mut core = self.core();
        core.drawing = false;
        if core.session != session || !current() {
            // Its film ended meanwhile.
            drop(core);
            stage.strike();
            return Shown::Refused(frame);
        }
        match drawn {
            Ok(info) => {
                core.info = info;
                // A television's graphics may be too slow for its own panel's pixels.
                core.heavy = match info.gpu_ms.is_some_and(|ms| ms > HEAVY_MS) {
                    true => core.heavy + 1,
                    false => 0,
                };
                if core.heavy == HEAVY_PICTURES {
                    stage.output.0.halve();
                    eprintln!("veylo: too much for the GPU: HDR is drawn at half the size");
                }
                if core.dirty {
                    // They changed while it was drawn: the interface's next frame draws it again.
                    stage.output.0.set_settings(core.settings);
                }
                core.stage = Some(stage);
                let first = !std::mem::replace(&mut core.shown, true);
                layer::presented(veylo_player::time::host_clock_ns());
                set_signal(Some(signal));
                // The replaced picture (its decoder buffer) goes back outside the lock.
                let replaced = core.frame.replace(frame);
                drop(core);
                drop(replaced);
                Shown::Drawn { first, zero_copy }
            }
            Err(e) => {
                eprintln!("veylo: drawing HDR on the video layer failed: {e}");
                core.failed = true;
                core.stage = Some(stage);
                leave(core);
                Shown::Refused(frame)
            }
        }
    }

    /// Once per interface frame: lets the window go as soon as a decoder or Android wants it
    /// back, and draws the held picture again when the settings changed (paused). Returns whether
    /// a picture went with the window. (Nothing of it while a picture is being drawn: the next
    /// frame's turn, or the picture's own.)
    pub fn tick(&self) -> bool {
        let mut core = self.core();
        let revoked = core
            .stage
            .as_ref()
            .is_some_and(|s| policy::display_surface().is_none_or(|p| !p.valid(s.window.token)));
        if revoked {
            return leave(core);
        }
        if core.dirty && core.stage.is_some() {
            core.dirty = false;
            let core = &mut *core;
            if let (Some(stage), Some(frame)) = (core.stage.as_mut(), core.frame.as_ref()) {
                let out = &mut stage.output.0;
                match out.draw(frame) {
                    Ok(()) => core.info = out.draw_info(),
                    Err(e) => eprintln!("veylo: redrawing HDR on the video layer failed: {e}"),
                }
            }
        }
        false
    }

    pub fn set_settings(&self, settings: VideoRenderSettings) {
        let mut core = self.core();
        core.settings = settings;
        core.dirty = true;
        if let Some(stage) = core.stage.as_mut() {
            stage.output.0.set_settings(settings);
        }
    }

    /// The session ended: the picture, the output and the window go.
    pub fn end_session(&self) {
        let mut core = self.core();
        core.failed = false;
        // (An output in hand on the frame thread goes there, by this.)
        core.session += 1;
        leave(core);
    }

    /// The layer holds a picture of this session.
    pub fn holds_picture(&self) -> bool {
        let core = self.core();
        (core.stage.is_some() || core.drawing) && core.frame.is_some()
    }

    pub fn draw_info(&self) -> Option<DrawInfo> {
        let core = self.core();
        (core.stage.is_some() || core.drawing).then_some(core.info)
    }
}

/// Makes the output for a window just taken, which goes back when that fails.
fn set_up(
    window: TakenWindow,
    signal: WindowSignal,
    size: (u32, u32),
    panel: (u32, u32),
    settings: VideoRenderSettings,
) -> Result<Stage, String> {
    let buffers = crate::video_layer::buffers_for(size, panel);
    // SAFETY: the window was acquired for us; nothing else renders into it until it is given back
    // (the provider's hand-over).
    match unsafe { EglWindowOutput::new(window.window, signal, buffers) } {
        Ok(mut out) => {
            out.set_settings(settings);
            eprintln!(
                "veylo: HDR picture drawn on the video layer ({}, {}-bit, {}x{})",
                signal.label(),
                out.bits(),
                buffers.0,
                buffers.1
            );
            Ok(Stage {
                output: Output(out),
                window,
            })
        }
        Err(e) => {
            if let Some(p) = policy::display_surface() {
                p.give_back(window.token, window.window);
            }
            Err(e.to_string())
        }
    }
}

/// Leaves the layer: the output, its window and the picture go, without the lock. Returns whether
/// there was a picture.
fn leave(mut core: MutexGuard<'_, Core>) -> bool {
    let (stage, frame) = (core.stage.take(), core.frame.take());
    core.shown = false;
    core.heavy = 0;
    set_signal(None);
    drop(core);
    if let Some(stage) = stage {
        stage.strike();
    }
    frame.is_some()
}

/// The picture's display size in square pixels, turned as it is shown (for the layer's
/// placement).
fn display_size(frame: &EngineFrame) -> (u32, u32) {
    let (w, h, sar, rotation) = match frame {
        EngineFrame::Cpu(f) => (f.width, f.height, f.sar, f.rotation_deg),
        EngineFrame::ZeroCopy(f) => (f.display_width, f.display_height, f.sar, f.rotation_deg),
    };
    let (w, h) = policy::display_size(w, h, sar);
    if rotation % 180 == 90 {
        (h, w)
    } else {
        (w, h)
    }
}
