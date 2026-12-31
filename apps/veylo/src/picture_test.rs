//! `VEYLO_PICTURE_TEST=<out.png>`: did the renderer put the video on screen, in the right
//! colours? For CI on every desktop runner, without a human or an outside screenshot tool:
//!
//! ```text
//! VEYLO_PICTURE_TEST=bars.png veylo assets/colour-bars.mp4
//! ```
//!
//! The app opens the clip in the player as usual. Once the renderer has drawn pictures for
//! [`SETTLE`] (the controls have faded), it asks the renderer for a screenshot of the window
//! (egui's `ViewportCommand::Screenshot`: the glow or wgpu painter reads back the frame it just
//! drew, video included), writes it to the PNG, finds the six colour bars of
//! `crates/picture-check` on it and measures each bar's colour. It prints one line, writes the
//! same line to `<out.png>.txt` and exits:
//!
//! ```text
//! Veylo picture pass renderer=wgpu "wgpu · Vulkan · llvmpipe (...)" 1280x820 drawn=36 uploaded=6 fallback=0 first_picture_ms=900 bars=[...] max_error=1 at 1280x720+0+50
//! ```
//!
//! exit 0 when the bars are found and every bar is within `VEYLO_PICTURE_TEST_TOLERANCE`
//! (default 12) of its ideal colour on every channel (a BT.601 / BT.709 mix-up is off by 24 or
//! more, a full / limited range mix-up by 17 or more), 1 otherwise (`Veylo picture fail ...`
//! with the reason), also when no picture was drawn within `VEYLO_PICTURE_TEST_TIMEOUT` seconds
//! (default 60).
//!
//! A failure counts once the next pictures, a second apart, show the same: a runner without a
//! graphics card draws two frames a second, and the controls may still be on their way out.
//!
//! macOS: a picture on the system video layer under the UI is not in the renderer's frame, so
//! the screen itself is captured then (`picture_test_macos.rs`), also with
//! `VEYLO_PICTURE_TEST_SCREEN=1` for the GPU path's picture behind the see-through surface, and
//! the bars must be as large as the picture fitted in the window. `zero_copy` counts the
//! pictures that reached the screen in the decoder's own buffers, `under_layer=1` says the
//! system layer showed the picture.
//!
//! Windows: a picture on the Direct3D 11 layer under the interface is read back from that
//! layer's swap chain; `zero_copy` counts the decoder textures drawn there.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use veylo_player::pictures::Picture;

/// How long pictures are drawn before the screenshot: the HUD hides after 3 s idle.
const SETTLE: Duration = Duration::from_millis(4500);

/// Screenshots before a failure counts, one a second: Windows runners showed the bars a tenth
/// too dark under controls that were fading out at two frames a second.
const TRIES: u32 = 4;
/// The same for macOS' screen captures. The window server can show the system video layer dimmed
/// for a while after the first picture (CI saw the bars at a third of their level 4.5 s in, and
/// at full level later in the same build's launch check).
#[cfg(target_os = "macos")]
const SCREEN_TRIES: u32 = 10;

/// The exit status of a finished test (-1: none ran).
static RESULT: AtomicI32 = AtomicI32::new(-1);

/// The app, wrapped when `VEYLO_PICTURE_TEST` is set.
pub fn wrap(app: crate::app::App) -> Box<dyn crate::shell::App> {
    match std::env::var_os("VEYLO_PICTURE_TEST") {
        Some(path) if !path.is_empty() => Box::new(PictureTest {
            app,
            path: PathBuf::from(path),
            started: Instant::now(),
            first_picture: None,
            requested: false,
            shot: Default::default(),
            tries: 0,
            next_capture: None,
            timeout: Duration::from_secs(env_u64("VEYLO_PICTURE_TEST_TIMEOUT", 60)),
            tolerance: env_u64("VEYLO_PICTURE_TEST_TOLERANCE", 12).min(255) as u8,
        }),
        _ => Box::new(app),
    }
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

/// After the window closed: leave with the test's status, if one ran.
pub fn exit_if_done() {
    let code = RESULT.load(Ordering::Relaxed);
    if code >= 0 {
        std::process::exit(code);
    }
}

#[cfg(target_os = "macos")]
#[path = "picture_test_macos.rs"]
mod screen;

struct PictureTest {
    app: crate::app::App,
    path: PathBuf,
    started: Instant,
    first_picture: Option<Instant>,
    requested: bool,
    /// The window's screenshot, once the renderer has read it back.
    shot: Arc<Mutex<Option<Arc<egui::ColorImage>>>>,
    /// Pictures taken so far, and when the next one is due after one that failed.
    tries: u32,
    next_capture: Option<Instant>,
    timeout: Duration,
    tolerance: u8,
}

impl crate::shell::App for PictureTest {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, raw_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut crate::shell::Frame) {
        self.app.ui(ui, frame);
        let ctx = &ui.ctx().clone();
        let shot = self.shot.lock().unwrap().take();
        if let Some(image) = shot {
            let code = self.finish(&image);
            if self.looks_again(code, TRIES, ctx) {
                self.requested = false;
                return;
            }
            RESULT.store(code, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.requested {
            ctx.request_repaint();
            return;
        }
        let presenter = crate::presenter::VideoPresenter::current();
        let drawn = presenter.as_ref().map_or(0, |p| p.counters().drawn);
        let now = Instant::now();
        if drawn > 0 && self.first_picture.is_none() {
            self.first_picture = Some(now);
        }
        let due = match self.first_picture {
            Some(t) => now.saturating_duration_since(t) >= SETTLE,
            None => now.saturating_duration_since(self.started) >= self.timeout,
        };
        if due {
            if let Some(at) = self.next_capture.filter(|&at| now < at) {
                ctx.request_repaint_after(at - now);
                return;
            }
            #[cfg(target_os = "macos")]
            if presenter.as_ref().is_some_and(|p| p.under_layer_active())
                || std::env::var_os("VEYLO_PICTURE_TEST_SCREEN").is_some_and(|v| v == "1")
            {
                let window = ctx.content_rect().size() * ctx.pixels_per_point();
                let fit = screen::fitted((window.x, window.y));
                let code = self.report(screen::capture(&self.path), Some(fit));
                if self.looks_again(code, SCREEN_TRIES, ctx) {
                    return;
                }
                RESULT.store(code, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            // Windows: the picture on the layer under the interface is read back from its own
            // swap chain (the interface's screenshot has a hole there).
            #[cfg(windows)]
            if let Some((w, h, rgba)) = presenter.as_ref().and_then(|p| p.under_layer_capture()) {
                let code = self.report(Ok((rgba, w as usize, h as usize)), None);
                RESULT.store(code, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            self.requested = true;
            let (slot, wake) = (self.shot.clone(), ctx.clone());
            ctx.request_screenshot(move |image| {
                *slot.lock().unwrap() = Some(image);
                wake.request_repaint();
            });
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn on_exit(&mut self, gl: Option<&crate::shell::Gl>) {
        self.app.on_exit(gl);
    }
}

impl PictureTest {
    /// One more picture is taken in a second, unless this one passed or was the last of `tries`.
    fn looks_again(&mut self, code: i32, tries: u32, ctx: &egui::Context) -> bool {
        self.tries += 1;
        let again = code != 0 && self.tries < tries;
        if again {
            let soon = Duration::from_secs(1);
            self.next_capture = Some(Instant::now() + soon);
            ctx.request_repaint_after(soon);
        }
        again
    }

    /// Saves and checks the screenshot; prints the result line; returns the exit status.
    fn finish(&self, image: &egui::ColorImage) -> i32 {
        let [w, h] = image.resolution();
        let rgba: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_array()).collect();
        self.report(Ok((rgba, w, h)), None)
    }

    /// The same for any picture of the window (`shot`: RGBA, width, height, or why there is
    /// none). `fit`: the size the bars must have on it, where that is known.
    fn report(
        &self,
        shot: Result<(Vec<u8>, usize, usize), String>,
        fit: Option<(f32, f32)>,
    ) -> i32 {
        let (rgba, w, h, capture_error) = match shot {
            Ok((rgba, w, h)) => (rgba, w, h, None),
            Err(e) => (Vec::new(), 0, 0, Some(e)),
        };
        let presenter = crate::presenter::VideoPresenter::current();
        let counters = presenter.as_ref().map(|p| p.counters()).unwrap_or_default();
        let label = presenter
            .as_ref()
            .map_or_else(String::new, |p| p.backend_label().to_owned());
        let renderer = crate::gpu::running().map_or("none", crate::gpu::Backend::name);
        // From the renderer's start (window, GPU, decoder) to the first video picture drawn.
        let first_ms = self.first_picture.map_or(-1, |t| {
            t.saturating_duration_since(crate::gpu::started())
                .as_millis() as i64
        });
        let head = format!(
            "renderer={renderer} \"{label}\" {w}x{h} drawn={} uploaded={} fallback={} first_picture_ms={first_ms} zero_copy={} under_layer={}",
            counters.drawn,
            counters.uploaded,
            u8::from(!presenter.as_ref().is_some_and(|p| p.has_gl_renderer())),
            counters.dmabuf_draws,
            u8::from(presenter.as_ref().is_some_and(|p| p.under_layer_active())),
        );
        let (code, line) = if let Some(e) = capture_error {
            (1, format!("Veylo picture fail {head} {e}"))
        } else if let Err(e) = Picture::new(w, h, 4, rgba.clone())
            .ok_or_else(|| "there is nothing in it".to_owned())
            .and_then(|p| std::fs::write(&self.path, p.as_png()).map_err(|e| e.to_string()))
        {
            (
                1,
                format!("Veylo picture fail {head} could not write the screenshot: {e}"),
            )
        } else if counters.drawn == 0 {
            (
                1,
                format!("Veylo picture fail {head} no video picture was drawn"),
            )
        } else {
            match check(&rgba, w, h, self.tolerance).and_then(|m| fits(m, fit)) {
                Ok(m) => (0, format!("Veylo picture pass {head} {m}")),
                Err(m) => (1, format!("Veylo picture fail {head} {m}")),
            }
        };
        println!("{line}");
        // Also beside the PNG: a GUI-subsystem build on Windows has no console for stdout.
        let mut txt = self.path.clone().into_os_string();
        txt.push(".txt");
        if let Err(e) = std::fs::write(&txt, format!("{line}\n")) {
            println!(
                "Veylo picture fail {head} could not write {}: {e}",
                PathBuf::from(txt).display()
            );
            return 1;
        }
        code
    }
}

/// The bars of a pass line `tail` (`... at WxH+X+Y`) must be as large as the picture fitted in
/// the window (`fit`, in the shot's pixels), within 3 %: a layer placed at the wrong scale, or
/// one that shows only part of the picture, is not a pass.
fn fits(tail: String, fit: Option<(f32, f32)>) -> Result<String, String> {
    let Some((fw, fh)) = fit else {
        return Ok(tail);
    };
    let size = tail.rsplit(" at ").next().and_then(|at| {
        let (w, rest) = at.split_once('x')?;
        let h = rest.split('+').next()?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    });
    match size {
        Some((w, h)) if (w - fw).abs() <= fw * 0.03 && (h - fh).abs() <= fh * 0.03 => Ok(tail),
        _ => Err(format!(
            "{tail}: the picture should be {fw:.0}x{fh:.0} on this window"
        )),
    }
}

/// Finds the bars and measures them: the line's tail, or why it fails.
fn check(rgba: &[u8], w: usize, h: usize, tolerance: u8) -> Result<String, String> {
    use veylo_picture_check::{classify, find_bars, BARS};
    let found = find_bars(rgba, w, h, 4)?;
    let bar_w = (found.right - found.left) as f32 / BARS.len() as f32;
    let mut parts = Vec::with_capacity(BARS.len());
    let mut worst = 0u8;
    for (i, bar) in BARS.iter().enumerate() {
        // The middle half of the bar, on the rows that showed all six: the median of the pixels
        // that read as this bar (a control drawn over a few of them does not count).
        let x0 = found.left + (bar_w * (i as f32 + 0.25)) as usize;
        let x1 = found.left + (bar_w * (i as f32 + 0.75)) as usize;
        let mut ch: [Vec<u8>; 3] = Default::default();
        for y in found.top..=found.bottom {
            for x in x0..x1.max(x0 + 1) {
                let p = &rgba[(y * w + x) * 4..][..3];
                if classify([p[0], p[1], p[2]]) == Some(*bar) {
                    for k in 0..3 {
                        ch[k].push(p[k]);
                    }
                }
            }
        }
        if ch[0].is_empty() {
            return Err(format!(
                "the {} bar has no pixels of its colour",
                bar.name()
            ));
        }
        let median = ch.map(|mut v| {
            v.sort_unstable();
            v[v.len() / 2]
        });
        let ideal = bar.rgb();
        let err = (0..3)
            .map(|k| median[k].abs_diff(ideal[k]))
            .max()
            .unwrap_or(0);
        worst = worst.max(err);
        parts.push(format!(
            "{}=({},{},{})",
            bar.name(),
            median[0],
            median[1],
            median[2]
        ));
    }
    let tail = format!(
        "bars=[{}] max_error={worst} at {}x{}+{}+{}",
        parts.join(" "),
        found.right - found.left,
        found.bottom - found.top + 1,
        found.left,
        found.top
    );
    if worst > tolerance {
        Err(format!(
            "{tail}: a bar is more than {tolerance} off its colour"
        ))
    } else {
        Ok(tail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_picture_check::BARS;

    /// A window: dark, the bars in the middle third, a control strip over their bottom.
    fn shot(w: usize, h: usize, shift: i16) -> Vec<u8> {
        let mut img = vec![12u8; w * h * 4];
        let (l, r, t, b) = (w / 6, w * 5 / 6, h / 3, h * 2 / 3);
        for y in t..b {
            for x in l..r {
                let i = ((x - l) * BARS.len() / (r - l)).min(BARS.len() - 1);
                let c = BARS[i].rgb().map(|v| {
                    (i16::from(v) + if v > 0 { -shift } else { shift }).clamp(0, 255) as u8
                });
                img[(y * w + x) * 4..][..4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        for y in b - 10..b {
            for x in l..r {
                img[(y * w + x) * 4..][..4].copy_from_slice(&[30, 30, 34, 255]);
            }
        }
        img
    }

    #[test]
    fn exact_bars_pass() {
        let (w, h) = (640, 360);
        let m = check(&shot(w, h, 0), w, h, 12).unwrap();
        assert!(
            m.contains("max_error=0") && m.contains("red=(255,0,0)"),
            "{m}"
        );
    }

    #[test]
    fn colours_off_by_more_than_the_tolerance_fail() {
        let (w, h) = (640, 360);
        assert!(check(&shot(w, h, 10), w, h, 12).is_ok());
        let e = check(&shot(w, h, 20), w, h, 12).unwrap_err();
        assert!(e.contains("max_error=20"), "{e}");
    }

    #[test]
    fn bars_of_another_size_than_the_fitted_picture_fail() {
        let (w, h) = (640, 360);
        let tail = check(&shot(w, h, 0), w, h, 12).unwrap();
        // The bars of `shot`: the middle two thirds of the width, a third of the height less
        // the control strip's 10 rows.
        assert!(fits(tail.clone(), None).is_ok());
        assert!(fits(tail.clone(), Some((427.0, 110.0))).is_ok(), "{tail}");
        let e = fits(tail.clone(), Some((640.0, 360.0))).unwrap_err();
        assert!(e.contains("should be 640x360"), "{e}");
        assert!(fits(tail, Some((427.0, 240.0))).is_err());
    }

    #[test]
    fn no_bars_fail() {
        let (w, h) = (320, 200);
        assert!(check(&vec![0u8; w * h * 4], w, h, 12).is_err());
    }
}
