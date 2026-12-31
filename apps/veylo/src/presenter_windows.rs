//! Windows: the picture in a swap chain of its own, under the interface.
//!
//! The interface is drawn by Direct3D 11 into the window's topmost layer (`crates/window`, with
//! premultiplied alpha). The picture goes into a layer below it
//! (`veylo_player::render::dcomp_windows`), drawn by
//! the player's Direct3D 11 presenter on the device the hardware decoder decodes on:
//!
//! - a decoded NV12 / P010 texture is sampled where it was decoded (no `Lock`, no upload);
//! - the layer switches to HDR10 with the stream's metadata when the stream is HDR and the display
//!   under the window is in HDR, and the compositor shows the interface over it at the Windows SDR
//!   white level;
//! - a new picture is drawn and presented on the session's frame thread, so the interface does not
//!   repaint for it.
//!
//! While a picture of the open session is on the layer the player screen leaves its rectangle
//! transparent ([`UnderLayer::showing`]). Anything that fails hands the pictures back to the
//! interface's own renderer in the same session, with one log line.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use veylo_player::engine::EngineFrame;
use veylo_player::hwdec::d3d11_windows;
use veylo_player::hwdec::direct_output::VideoOutputPref;
use veylo_player::render::d3d11::D3d11Renderer;
use veylo_player::render::hdr_policy::{DisplayHdr, HdrDeclined, HdrOutput};
use veylo_player::render::{dcomp_windows, effective_transfer, DrawInfo, VideoRenderSettings};
use veylo_player::{FitMode, TransferFunction};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// The layer is let go this long after a session closed without another one opening (its swap
/// chain is two window-sized buffers, and the device goes with it once the decoder is gone too).
const PARK_AFTER: Duration = Duration::from_secs(5);
/// Copied pictures that fail to draw in a row before the layer gives up for the session.
const MAX_DRAW_FAILURES: u32 = 3;
/// Sessions the layer may fail in before it stays off until the app restarts.
const MAX_STRIKES: u32 = 2;

/// What became of a picture handed to the layer. `Refused` hands the frame back by value once
/// per picture; boxing it would add an allocation on every frame for nothing.
#[allow(clippy::large_enum_variant)]
pub enum Shown {
    /// On screen. `first`: the first of this session (the interface repaints once, to let the
    /// layer show through).
    Drawn { first: bool, zero_copy: bool },
    /// Kept for later, nothing to draw into (a minimised window).
    Kept,
    /// Not drawn, and the layer carries on (a picture of a device that was lost meanwhile).
    Skipped { zero_copy: bool },
    /// The layer is off: the interface draws this picture itself.
    Refused(EngineFrame),
}

/// What the layer is doing, for the stats and the logs.
#[derive(Clone, Debug)]
pub struct LayerStatus {
    /// `"HDR10"`, `"SDR"` or `"tone-mapped (reason)"`.
    pub output: String,
    pub hdr: bool,
    /// The adapter the picture is decoded and drawn on.
    pub adapter: String,
}

struct Core {
    hwnd: isize,
    renderer: Option<D3d11Renderer>,
    /// The picture on the layer (kept for redraws; a decoder texture stays out of its pool).
    frame: Option<EngineFrame>,
    /// The window size and fit the layer was last drawn for.
    drawn_view: Option<((u32, u32), FitMode)>,
    /// The transfer the layer's HDR mode was last decided for.
    hdr_asked: Option<TransferFunction>,
    settings: VideoRenderSettings,
    /// Settings changed since the last draw.
    dirty: bool,
    failures: u32,
    texture_failures: u32,
    strikes: u32,
    /// Counts sessions, so a parked layer is not let go under a newer one.
    session: u64,
    status: Option<LayerStatus>,
    draw: DrawInfo,
}

pub struct UnderLayer {
    /// The window (also in `core`, readable without its lock).
    hwnd: isize,
    /// It is given the decoder's own textures.
    textures: bool,
    core: Mutex<Core>,
    fit: Mutex<FitMode>,
    /// A picture of the open session is on the layer.
    showing: AtomicBool,
    /// The layer is off (for this session, or for good after [`MAX_STRIKES`]).
    failed: AtomicBool,
}

impl std::fmt::Debug for UnderLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnderLayer")
            .field("showing", &self.showing())
            .field("failed", &self.failed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// `VEYLO_VIDEO_OUTPUT`: with `gpu` the decoder hands out copies, and no textures of its own.
fn output_pref() -> VideoOutputPref {
    std::env::var("VEYLO_VIDEO_OUTPUT")
        .ok()
        .and_then(|v| VideoOutputPref::parse(&v))
        .unwrap_or_default()
}

/// The display line's words: `layer` is `None` when the picture has no layer of its own (it is
/// then always SDR), `Some(None)` when the display under the window was not found.
pub fn summary_words(layer: Option<Option<DisplayHdr>>) -> (String, String) {
    match layer {
        None => ("SDR".into(), tr!("HDR is tone-mapped for this surface.").into()),
        Some(None) => (
            "SDR".into(),
            tr!("HDR videos are tone-mapped to SDR: the display was not found.").into(),
        ),
        Some(Some(d)) if !d.hdr => (
            "SDR".into(),
            tr!("HDR videos are tone-mapped to SDR. Turn on Use HDR in the Windows display settings to play them in HDR10.").into(),
        ),
        Some(Some(d)) if d.peak_nits > 0.0 => (
            "HDR10".into(),
            tr!("HDR videos play in HDR10 (display peak {:.0} nits).", d.peak_nits),
        ),
        Some(Some(_)) => ("HDR10".into(), tr!("HDR videos play in HDR10.").into()),
    }
}

fn client_size(hwnd: isize) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: a user32 query of this process's own window.
    unsafe { GetClientRect(HWND(hwnd as *mut c_void), &mut rect) }.ok()?;
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

fn transfer_of(frame: &EngineFrame) -> TransferFunction {
    match frame {
        EngineFrame::Cpu(f) => effective_transfer(f.color_space, f.transfer),
        EngineFrame::ZeroCopy(f) => effective_transfer(f.color_space, f.transfer),
    }
}

impl UnderLayer {
    /// The layer for the window, or why there can be none (the exact words that the stats, the
    /// profile lines and the start-of-playback line show). Nothing is created yet: the swap chain
    /// and the device come with the first picture.
    pub fn new(graphics: &veylo_window::Graphics) -> Result<Arc<Self>, String> {
        let pref = output_pref();
        // The decoder reads the same choice (`direct` lets a software adapter hand out textures).
        veylo_player::hwdec::direct_output::set_video_output_pref(pref);
        if !graphics.is_clear {
            return Err("nothing lies under the interface here".into());
        }
        // SAFETY: the app's own window, which is there for longer than the app.
        if !unsafe { dcomp_windows::adopt(graphics.window) } {
            let why = dcomp_windows::refusal().unwrap_or_default();
            return Err(format!("no composition layer ({why})"));
        }
        let hwnd = graphics.window as isize;
        let textures = pref != VideoOutputPref::Gpu;
        // Decoders may hand out textures from now on.
        d3d11_windows::set_texture_sink(textures);
        Ok(Arc::new(Self {
            hwnd,
            textures,
            core: Mutex::new(Core {
                hwnd,
                renderer: None,
                frame: None,
                drawn_view: None,
                hdr_asked: None,
                settings: VideoRenderSettings::default(),
                dirty: false,
                failures: 0,
                texture_failures: 0,
                strikes: 0,
                session: 0,
                status: None,
                draw: DrawInfo::default(),
            }),
            fit: Mutex::new(FitMode::default()),
            showing: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }))
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A picture of the open session is on the layer: the player screen leaves its rectangle
    /// transparent.
    pub fn showing(&self) -> bool {
        self.showing.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }

    /// The decoder's own textures, too.
    pub fn takes_textures(&self) -> bool {
        self.textures && self.usable()
    }
    /// The layer takes pictures (it has not failed).
    pub fn usable(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
    }

    fn make_renderer(core: &mut Core) -> Result<(), String> {
        if core.renderer.is_some() {
            return Ok(());
        }
        let mut renderer = D3d11Renderer::new_under_ui(core.hwnd as *mut c_void, true)
            .map_err(|e| e.to_string())?;
        renderer.set_settings(core.settings);
        core.renderer = Some(renderer);
        core.drawn_view = None;
        core.hdr_asked = None;
        Ok(())
    }

    /// Makes the layer's swap chain and decides its HDR mode before the first picture of a
    /// `transfer` stream.
    pub fn warm_up(&self, transfer: TransferFunction) {
        if !self.usable() {
            return;
        }
        let mut core = self.core();
        match Self::make_renderer(&mut core) {
            Ok(()) => Self::ask_hdr(&mut core, transfer),
            Err(e) => {
                drop(core);
                self.fail(&e);
            }
        }
    }

    /// HDR10 for an HDR stream when the display is in HDR; SDR (tone-mapped) otherwise.
    fn ask_hdr(core: &mut Core, transfer: TransferFunction) {
        if core.hdr_asked == Some(transfer) {
            return;
        }
        let Some(renderer) = core.renderer.as_mut() else {
            return;
        };
        renderer.set_hdr_setting(true);
        renderer.set_hdr_output(transfer != TransferFunction::Sdr, transfer);
        core.hdr_asked = Some(transfer);
        Self::note_status(core);
    }

    fn note_status(core: &mut Core) {
        let Some(renderer) = core.renderer.as_ref() else {
            return;
        };
        let output = renderer.hdr_output();
        let (sdr_white_nits, peak_nits) = renderer.display_levels();
        let status = LayerStatus {
            output: output.describe(),
            hdr: output.is_hdr(),
            adapter: renderer.adapter_name().to_owned(),
        };
        if core.status.as_ref().map(|s| &s.output) != Some(&status.output) {
            match output {
                HdrOutput::Hdr10 => eprintln!(
                    "veylo: video output HDR10 on {} (display peak {:.0} nits, SDR white {:.0} nits)",
                    status.adapter, peak_nits, sdr_white_nits
                ),
                HdrOutput::Sdr(HdrDeclined::StreamIsSdr) => {}
                HdrOutput::Sdr(why) => {
                    eprintln!("veylo: HDR stream tone-mapped to SDR: {}", why.as_str());
                }
            }
        }
        core.status = Some(status);
    }

    /// Draws `frame` for a `size` window and presents it.
    fn draw(
        core: &mut Core,
        frame: &EngineFrame,
        size: (u32, u32),
        fit: FitMode,
    ) -> Result<(), String> {
        Self::ask_hdr(core, transfer_of(frame));
        let settings = core.settings;
        let dirty = std::mem::take(&mut core.dirty);
        let Some(renderer) = core.renderer.as_mut() else {
            return Err("no presenter".into());
        };
        if dirty {
            renderer.set_settings(settings);
        }
        let drawn = match frame {
            EngineFrame::Cpu(f) => renderer.render_frame(f, size.0, size.1, fit),
            EngineFrame::ZeroCopy(f) => renderer.render_texture_frame(f, size.0, size.1, fit),
        }
        .and_then(|()| renderer.present());
        match drawn {
            Ok(()) => {
                core.draw = renderer.draw_info();
                // (On another virtual desktop nothing was drawn.)
                let hidden = core.renderer.as_ref().is_some_and(D3d11Renderer::is_hidden);
                core.drawn_view = (!hidden).then_some((size, fit));
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// The newest decoded picture (the session's frame thread): drawn and presented here.
    /// `current`: whether its film is still on, asked with the layer in hand.
    pub fn submit(&self, frame: EngineFrame, current: &dyn Fn() -> bool) -> Shown {
        if !self.usable() {
            return Shown::Refused(frame);
        }
        let fit = *self.fit.lock().unwrap_or_else(|e| e.into_inner());
        let zero_copy = matches!(frame, EngineFrame::ZeroCopy(_));
        let mut core = self.core();
        if !current() {
            drop(core);
            drop(frame);
            return Shown::Kept;
        }
        if let Err(e) = Self::make_renderer(&mut core) {
            drop(core);
            self.fail(&e);
            return Shown::Refused(frame);
        }
        let Some(size) = client_size(core.hwnd) else {
            // Minimised: kept for the redraw when the window is back, which has the size and the
            // fit it had.
            core.drawn_view = None;
            let old = core.frame.replace(frame);
            drop(core);
            drop(old);
            return Shown::Kept;
        };
        // The display under the window may have changed (moved, HDR switched).
        if core
            .renderer
            .as_mut()
            .is_some_and(D3d11Renderer::refresh_display)
        {
            Self::note_status(&mut core);
        }
        match Self::draw(&mut core, &frame, size, fit) {
            Ok(()) => {
                core.failures = 0;
                core.texture_failures = 0;
                let old = core.frame.replace(frame);
                // (With the lock: a film that ends now takes it back.)
                let first = !self.showing.swap(true, Ordering::AcqRel);
                drop(core);
                // Outside the lock: a decoder texture goes back to its pool here.
                drop(old);
                Shown::Drawn { first, zero_copy }
            }
            Err(e) if zero_copy => {
                // Pictures of a device that was lost meanwhile are still on their way (the decoder
                // is rebuilding); textures of this one that never draw are a driver's refusal.
                let ours = core.renderer.as_ref().is_some_and(|r| match &frame {
                    EngineFrame::ZeroCopy(f) => r.shares_device_with(f),
                    EngineFrame::Cpu(_) => false,
                });
                if ours {
                    core.texture_failures += 1;
                    if core.texture_failures == 2 {
                        eprintln!(
                            "veylo: decoder textures cannot be drawn ({e}); the decoder hands out \
                             copied pictures from now on"
                        );
                        d3d11_windows::set_texture_sink(false);
                    }
                }
                drop(core);
                drop(frame);
                Shown::Skipped { zero_copy }
            }
            Err(_)
                if core
                    .renderer
                    .as_ref()
                    .is_some_and(D3d11Renderer::waits_for_driver) =>
            {
                // It is back in a few seconds, or another device takes its place then.
                drop(core);
                Shown::Skipped { zero_copy }
            }
            Err(e) => {
                core.failures += 1;
                if core.failures >= MAX_DRAW_FAILURES {
                    drop(core);
                    self.fail(&e);
                    return Shown::Refused(frame);
                }
                drop(core);
                Shown::Skipped { zero_copy }
            }
        }
    }

    /// The interface's side, once per interface frame while the layer shows: the fit to draw
    /// with. The held picture is drawn again when the window size, the fit, the settings or
    /// the display changed. Returns `true` when the frame thread had the layer at that moment
    /// (ask again on the next interface frame).
    pub fn view(&self, fit: FitMode) -> bool {
        *self.fit.lock().unwrap_or_else(|e| e.into_inner()) = fit;
        let mut core = match self.core.try_lock() {
            Ok(core) => core,
            Err(TryLockError::WouldBlock) => return true,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let Some(size) = client_size(core.hwnd) else {
            return false;
        };
        // The display changed (moved, HDR switched).
        let display_changed = core
            .renderer
            .as_mut()
            .is_some_and(D3d11Renderer::refresh_display);
        if display_changed {
            core.hdr_asked = None;
        }
        let lost = core
            .renderer
            .as_mut()
            .is_some_and(D3d11Renderer::take_redraw_request);
        if core.drawn_view == Some((size, fit)) && !core.dirty && !display_changed && !lost {
            return false;
        }
        let Some(frame) = core.frame.take() else {
            return false;
        };
        if let Err(e) = Self::draw(&mut core, &frame, size, fit) {
            // The next picture (or the next resize) tries again.
            if core.failures == 0 {
                eprintln!("veylo: video redraw failed: {e}");
            }
            core.failures += 1;
        }
        core.frame = Some(frame);
        false
    }

    pub fn set_settings(&self, settings: VideoRenderSettings) {
        let mut core = self.core();
        if core.settings != settings {
            core.settings = settings;
            core.dirty = true;
        }
    }

    /// How the last picture was drawn.
    pub fn draw_info(&self) -> DrawInfo {
        self.core().draw
    }

    pub fn status(&self) -> Option<LayerStatus> {
        self.core().status.clone()
    }

    /// The Settings screen's display line (name, about): what the display under the window
    /// does with HDR now.
    pub fn display_summary(&self) -> (String, String) {
        summary_words(self.display())
    }
    /// The display under the window, if the layer can be used at all.
    fn display(&self) -> Option<Option<DisplayHdr>> {
        self.usable()
            .then(|| veylo_player::render::d3d11::window_display(self.hwnd as *mut c_void))
    }
    pub fn shows_hdr(&self) -> bool {
        self.display().flatten().is_some_and(|d| d.hdr)
    }

    /// The layer's picture as RGBA8 (the picture test: a screenshot of the interface does not
    /// include the layer under it).
    pub fn capture(&self) -> Option<(u32, u32, Vec<u8>)> {
        let mut core = self.core();
        core.renderer.as_mut()?.capture().ok().flatten()
    }

    /// Hands the pictures back to the interface's renderer: for this session, and for good
    /// after [`MAX_STRIKES`] sessions.
    fn fail(&self, why: &str) {
        if self.failed.swap(true, Ordering::AcqRel) {
            return;
        }
        eprintln!("veylo: the video layer under the interface failed ({why}); the interface draws the picture");
        d3d11_windows::set_texture_sink(false);
        self.showing.store(false, Ordering::Release);
        let (renderer, frame) = {
            let mut core = self.core();
            core.strikes += 1;
            core.status = None;
            (core.renderer.take(), core.frame.take())
        };
        drop(frame);
        drop(renderer);
    }

    /// A session closed, or a new one is starting: the held picture goes (and with it its
    /// decoder texture), and the layer itself a little later unless pictures come again.
    pub fn end_session(self: &Arc<Self>) {
        let (old, session) = {
            let mut core = self.core();
            self.showing.store(false, Ordering::Release);
            core.session += 1;
            core.hdr_asked = None;
            core.drawn_view = None;
            core.failures = 0;
            core.draw = DrawInfo::default();
            if let Some(renderer) = core.renderer.as_mut() {
                renderer.release_textures();
            }
            // A layer that failed in one session gets another chance in the next, and so do the
            // decoder's own textures.
            if self.failed.load(Ordering::Acquire) && core.strikes < MAX_STRIKES {
                self.failed.store(false, Ordering::Release);
            }
            if self.usable() {
                core.texture_failures = 0;
                d3d11_windows::set_texture_sink(self.textures);
            }
            (core.frame.take(), core.session)
        };
        drop(old);
        let this = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("veylo-video-layer".into())
            .spawn(move || {
                std::thread::sleep(PARK_AFTER);
                let parked = {
                    let mut core = this.core();
                    if core.session == session && core.frame.is_none() {
                        core.status = None;
                        core.renderer.take()
                    } else {
                        None
                    }
                };
                drop(parked);
            });
    }

    /// The window is closing: everything on the device goes now.
    pub fn destroy(&self) {
        self.showing.store(false, Ordering::Release);
        d3d11_windows::set_texture_sink(false);
        let (renderer, frame) = {
            let mut core = self.core();
            core.session += 1;
            (core.renderer.take(), core.frame.take())
        };
        drop(frame);
        drop(renderer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_line_says_what_happens_to_hdr() {
        let hdr = DisplayHdr {
            hdr: true,
            peak_nits: 1000.0,
            sdr_white_nits: 240.0,
        };
        let sdr = DisplayHdr { hdr: false, ..hdr };
        assert_eq!(summary_words(None).0, "SDR");
        assert_eq!(summary_words(Some(None)).0, "SDR");
        let (name, about) = summary_words(Some(Some(sdr)));
        assert_eq!(name, "SDR");
        assert!(about.contains("Use HDR"), "{about}");
        let (name, about) = summary_words(Some(Some(hdr)));
        assert_eq!(name, "HDR10");
        assert!(about.contains("1000 nits"), "{about}");
    }
}
