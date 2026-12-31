//! What draws the window and the picture: the system's own graphics, of which each has one. The window is our own
//! (`crates/window`).
//!
//! - Linux, LG's televisions and Android: OpenGL on EGL, the zero-copy path (`presenter.rs`).
//! - Windows: Direct3D 11, on the processor where there are no graphics (virtual machines, remote desktop). The
//!   interface is laid over a swap chain of the picture's own (`presenter_windows.rs`): decoder textures drawn without
//!   a copy, HDR10 when the display is in HDR.
//! - macOS: Metal. A system video layer under the interface shows VideoToolbox's pixel buffers as they are
//!   (`presenter_macos.rs`): zero-copy, and HDR (EDR) on a screen with headroom. What it cannot take is drawn by Metal
//!   from the decoder's own memory (`presenter_metal.rs`).

/// What draws here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Backend {
    Gl,
    Direct3d,
    Metal,
}
pub const BACKEND: Backend = if cfg!(windows) {
    Backend::Direct3d
} else if cfg!(target_os = "macos") {
    Backend::Metal
} else {
    Backend::Gl
};
impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Gl => "gl",
            Backend::Direct3d => "direct3d",
            Backend::Metal => "metal",
        }
    }
}

/// Which picture settings do something here; the player's sheet and Settings show only those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    /// The picture is drawn by us at all: an LG shows it itself, with settings of its own.
    pub any: bool,
    /// Sharpening, debanding, measured peaks and contrast recovery, which only the GLES shader has.
    pub shader: bool,
}
pub fn picture() -> Picture {
    let any = !cfg!(feature = "webos");
    Picture {
        any,
        shader: any && BACKEND == Backend::Gl,
    }
}

/// When the window was first asked for (the first call): the start of the window, GPU and video set-up that start-up
/// timings count from.
pub fn started() -> std::time::Instant {
    static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *STARTED.get_or_init(std::time::Instant::now)
}

// ---------------------------------------------------------------------------
// `VEYLO_PROFILE`: how many UI passes ran (an idle screen must not repaint).

pub(crate) mod profile {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use super::BACKEND;

    static PASSES: AtomicU64 = AtomicU64::new(0);
    /// egui's image of all letters it has written: its width, its height, and how many lines of it are taken.
    static LETTERS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    /// Counts every egui pass; with `VEYLO_PROFILE` set, a thread prints the count every five
    /// seconds as `Veylo profile passes total=<n>` (printing never wakes the UI).
    pub fn install(ctx: &egui::Context) {
        if !crate::profile_enabled() {
            return;
        }
        ctx.on_end_pass(
            "veylo-pass-count",
            Arc::new(|ctx| {
                PASSES.fetch_add(1, Ordering::Relaxed);
                let ([wide, high], used) =
                    ctx.fonts(|f| (f.font_image_resolution(), f.font_atlas_fill_ratio()));
                let used = used * wide.max(high) as f32;
                for (to, v) in LETTERS.iter().zip([wide, high, used as usize]) {
                    to.store(v as u64, Ordering::Relaxed);
                }
            }),
        );
        static THREAD: OnceLock<()> = OnceLock::new();
        THREAD.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("veylo-profile".into())
                .spawn(|| loop {
                    std::thread::sleep(Duration::from_secs(5));
                    let [wide, high, used] = LETTERS.each_ref().map(|v| v.load(Ordering::Relaxed));
                    eprintln!(
                        "Veylo profile passes total={} renderer={} letters={wide}x{high} used={used}",
                        PASSES.load(Ordering::Relaxed),
                        BACKEND.name()
                    );
                });
        });
    }
}
