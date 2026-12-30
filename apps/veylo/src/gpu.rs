//! Which GPU API draws the window and the video, and how the wgpu one is set up.
//!
//! Two renderers, each drawing the whole window (egui) and the picture:
//!
//! - **gl**: eframe's glow painter; the picture through `EglDmaBufRenderer` attached to its
//!   context (`presenter.rs`): zero-copy VA-API / V4L2 DMA-BUFs and Android hardware buffers on
//!   EGL, CPU planes uploaded on CGL (macOS).
//! - **wgpu**: eframe's wgpu painter (Direct3D 12, Vulkan or Metal); the picture through the
//!   player's wgpu colour pipeline (`render::EmbeddedRenderer`) in an `egui_wgpu` paint callback
//!   (`presenter_wgpu.rs`): CPU planes uploaded (on Metal the decoder's own memory read in
//!   place), the same Y'CbCr, PQ / HLG tone mapping and gamut code as the window player.
//!
//! The default per platform ([`default_backend`]):
//!
//! - Windows: **wgpu** on Direct3D 12. Windows has no EGL, so the GL presenter cannot attach at
//!   all, and machines without an OpenGL 3 driver (virtual machines, remote desktop, the basic
//!   display driver) get no window from glow; Direct3D 12 is on every Windows 10 / 11, with the
//!   WARP software adapter where there is no GPU.
//!   It presents into the window's topmost DirectComposition target with premultiplied alpha
//!   (`gpu_windows.rs`), over a Direct3D 11 swap chain of the picture's own on a lower target
//!   (`presenter_windows.rs`): decoder textures drawn without a copy, HDR10 when the display is
//!   in HDR. Anything that fails there leaves the copy path drawn by wgpu.
//! - Linux on X11: **wgpu** (Vulkan, else wgpu's own GLES). eframe 0.38 asks glutin for GLX
//!   first (`ApiPreference::FallbackEgl`, fixed in `glow_integration.rs`), and the GL presenter
//!   needs EGL, so on X11 glow only ever shows the CPU-converted fallback picture.
//! - Linux on Wayland and Android: **gl**: EGL, the zero-copy path.
//! - macOS: **wgpu** on Metal. Its window surface is see-through, so a system video layer
//!   under it shows VideoToolbox's pixel buffers as they are (`presenter_macos.rs`): zero-copy,
//!   and HDR (EDR) on a screen with headroom. The UI is not repainted for the picture's sake.
//!   What the layer cannot take is drawn by the wgpu colour pipeline from the decoder's own
//!   memory. gl (CGL, an API macOS deprecated) is the fallback: an opaque surface, every picture
//!   copied and uploaded, HDR always tone-mapped; it keeps four picture features the wgpu shader
//!   lacks (dynamic HDR peak, contrast recovery, CAS sharpening, debanding).
//!
//! `VEYLO_RENDERER=wgpu` or `VEYLO_RENDERER=gl` picks one anywhere but Android (no wgpu in the
//! Android library). Whatever the choice, a renderer that cannot start is followed by the other
//! one, and an automatic choice of gl whose picture path cannot attach (GLX, a broken EGL) moves
//! to wgpu. wgpu's own variables keep working: `WGPU_BACKEND` (`dx12`, `vulkan`, `metal`, `gl`),
//! `WGPU_ADAPTER_NAME` (part of an adapter's name), `WGPU_POWER_PREF` (`low`, `high`).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// A renderer for the window and the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Gl,
    Wgpu,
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
        shader: any && running() != Some(Backend::Wgpu),
    }
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Gl => "gl",
            Backend::Wgpu => "wgpu",
        }
    }

    fn other(self) -> Self {
        match self {
            Backend::Gl => Backend::Wgpu,
            Backend::Wgpu => Backend::Gl,
        }
    }
}

/// Where the app runs, as far as the renderer choice goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    LinuxWayland,
    LinuxX11,
    Android,
}

impl Platform {
    /// This process: on Linux and the BSDs, Wayland exactly when winit 0.30 picks it
    /// (`WAYLAND_DISPLAY` or `WAYLAND_SOCKET` set and not empty).
    pub fn current() -> Self {
        if cfg!(target_os = "android") {
            Platform::Android
        } else if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
            if set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET") {
                Platform::LinuxWayland
            } else {
                Platform::LinuxX11
            }
        }
    }

    /// Whether this build has the wgpu renderer (every platform but Android).
    fn has_wgpu(self) -> bool {
        self != Platform::Android
    }
}

/// The renderer a platform starts with when `VEYLO_RENDERER` names none (see the module).
pub fn default_backend(platform: Platform) -> Backend {
    match platform {
        Platform::Windows | Platform::LinuxX11 | Platform::MacOs => Backend::Wgpu,
        Platform::LinuxWayland | Platform::Android => Backend::Gl,
    }
}

/// `VEYLO_RENDERER`: the renderer it names, `Ok(None)` for unset, empty or `auto`, and the value
/// back as an error when it names none.
pub fn parse_request(value: Option<&str>) -> Result<Option<Backend>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match v.to_ascii_lowercase().as_str() {
        "auto" | "default" => Ok(None),
        "wgpu" | "webgpu" | "d3d12" | "dx12" | "vulkan" | "metal" => Ok(Some(Backend::Wgpu)),
        "gl" | "glow" | "opengl" | "egl" | "gles" => Ok(Some(Backend::Gl)),
        _ => Err(v.to_owned()),
    }
}

/// The renderers to try, in order: the requested (or default) one, then the other one.
pub fn plan(platform: Platform, requested: Option<Backend>) -> Vec<Backend> {
    let first = requested.unwrap_or_else(|| default_backend(platform));
    if !platform.has_wgpu() {
        return vec![Backend::Gl];
    }
    vec![first, first.other()]
}

// ---------------------------------------------------------------------------
// The renderer running now, for the presenter, the stats HUD and the profile lines.

const NONE: u8 = 0;
static RUNNING: AtomicU8 = AtomicU8::new(NONE);
/// The running renderer's window surface is see-through (macOS on wgpu): a layer under it
/// can show the picture.
static SURFACE_CLEAR: AtomicBool = AtomicBool::new(false);

/// Whether a platform layer under the UI's surface would be seen (see [`clear_surface`]).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn surface_is_clear() -> bool {
    SURFACE_CLEAR.load(Ordering::Relaxed)
}

/// Whether `backend`'s window surface is made see-through on `platform`: wgpu on macOS, whose
/// Metal layer composites over the system video layer under it. Nowhere else: no other
/// platform puts a layer under the UI, and a see-through window costs the compositor work.
pub fn clear_surface(platform: Platform, backend: Backend) -> bool {
    platform == Platform::MacOs && backend == Backend::Wgpu
}
/// `VEYLO_RENDERER` named the running renderer: no switching by itself.
static FORCED: AtomicBool = AtomicBool::new(false);
/// The gl run found it cannot draw the picture on the GPU: wgpu next.
static SWITCH_TO_WGPU: AtomicBool = AtomicBool::new(false);
/// wgpu was tried in this process (and failed or ran).
static WGPU_TRIED: AtomicBool = AtomicBool::new(false);
/// The graphics device of the wgpu window is gone.
#[cfg(not(target_os = "android"))]
static DEVICE_LOST: AtomicBool = AtomicBool::new(false);
/// The window's egui context, for repaints after a surface error.
static CONTEXT: Mutex<Option<egui::Context>> = Mutex::new(None);

fn code(b: Backend) -> u8 {
    match b {
        Backend::Gl => 1,
        Backend::Wgpu => 2,
    }
}

/// When the renderer was first asked for (the first call; [`run_native`] makes it): the start of
/// the window, GPU and video set-up that start-up timings count from.
pub fn started() -> std::time::Instant {
    static STARTED: OnceLock<std::time::Instant> = OnceLock::new();
    *STARTED.get_or_init(std::time::Instant::now)
}

/// The renderer this window runs on (`None` before the window, or in tests).
pub fn running() -> Option<Backend> {
    match RUNNING.load(Ordering::Relaxed) {
        1 => Some(Backend::Gl),
        2 => Some(Backend::Wgpu),
        _ => None,
    }
}

/// Called by the presenter when the gl window's picture path could not attach (GLX, no EGL):
/// unless gl was asked for, or wgpu already failed, the window closes before its first frame
/// and opens again on wgpu. Returns whether that happens.
pub fn gl_presenter_unavailable(ctx: &egui::Context) -> bool {
    if FORCED.load(Ordering::Relaxed)
        || WGPU_TRIED.load(Ordering::Relaxed)
        || !Platform::current().has_wgpu()
        || running() != Some(Backend::Gl)
    {
        return false;
    }
    SWITCH_TO_WGPU.store(true, Ordering::Relaxed);
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    true
}

/// This window closes at once, to be opened again on wgpu.
pub fn reopens() -> bool {
    SWITCH_TO_WGPU.load(Ordering::Relaxed)
}

/// What such a window holds until then: nothing of Veylo is started for it.
pub struct Nothing;
impl eframe::App for Nothing {
    fn ui(&mut self, _: &mut egui::Ui, _: &mut eframe::Frame) {}
}

/// The driver was replaced or fell over: nothing can be drawn with the device any more, and the
/// next frame that tried would take the app down. (`App::logic` looks before each.)
#[cfg(not(target_os = "android"))]
pub fn note_device_lost() {
    DEVICE_LOST.store(true, Ordering::Relaxed);
    if let Some(ctx) = CONTEXT.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        ctx.request_repaint();
    }
}
#[cfg(not(target_os = "android"))]
pub fn device_lost() -> bool {
    DEVICE_LOST.load(Ordering::Relaxed)
}

/// The window is not eframe's (`webos.rs`): it draws with OpenGL ES, and nothing else can.
#[cfg(feature = "webos")]
pub fn on_gl(ctx: &egui::Context) {
    started();
    FORCED.store(true, Ordering::Relaxed);
    RUNNING.store(code(Backend::Gl), Ordering::Relaxed);
    *CONTEXT.lock().unwrap_or_else(|p| p.into_inner()) = Some(ctx.clone());
    profile::install(ctx);
}

/// Whether a failed `run_native` is the renderer's own failure (worth trying the other one),
/// not the app's or the windowing system's.
fn renderer_failed(e: &eframe::Error) -> bool {
    match e {
        eframe::Error::Glutin(_)
        | eframe::Error::NoGlutinConfigs(..)
        | eframe::Error::OpenGL(_) => true,
        #[cfg(not(target_os = "android"))]
        eframe::Error::Wgpu(_) => true,
        _ => false,
    }
}

/// The app's constructor; called again when the window reopens on the other renderer.
pub type Creator = Box<
    dyn Fn(
        &eframe::CreationContext<'_>,
    ) -> Result<Box<dyn eframe::App>, Box<dyn std::error::Error + Send + Sync>>,
>;

/// The OpenGL window cannot draw video on the GPU: wgpu comes next in `queue` (from `i` on), and
/// should that not start either, OpenGL once more, with the pictures converted on the CPU.
fn leave_gl(queue: &mut Vec<Backend>, i: usize) {
    for next in [Backend::Wgpu, Backend::Gl] {
        if !queue[i..].contains(&next) {
            queue.push(next);
        }
    }
}

/// `eframe::run_native` on the chosen renderer, then on the other one if the first cannot start
/// (or, chosen automatically, cannot put the picture on the GPU). The same contract otherwise:
/// an error means no renderer could open the window.
pub fn run_native(
    app_name: &str,
    mut options: eframe::NativeOptions,
    create: Creator,
) -> eframe::Result {
    started();
    let platform = Platform::current();
    let env = std::env::var("VEYLO_RENDERER").ok();
    let requested = match parse_request(env.as_deref()) {
        Ok(r) => r,
        Err(v) => {
            eprintln!(
                "veylo: VEYLO_RENDERER={v} is not a renderer (wgpu, gl or auto); using the default"
            );
            None
        }
    };
    FORCED.store(requested.is_some(), Ordering::Relaxed);
    #[cfg(not(target_os = "android"))]
    {
        options.wgpu_options = wgpu_setup::configuration(platform, false);
    }
    #[cfg(windows)]
    crate::gpu_windows::install();
    let create = std::rc::Rc::new(create);
    let mut last = None;
    let mut queue = plan(platform, requested);
    let mut i = 0;
    #[cfg(not(target_os = "android"))]
    let mut gl_ran = false;
    while i < queue.len() {
        let backend = queue[i];
        i += 1;
        if backend == Backend::Wgpu {
            WGPU_TRIED.store(true, Ordering::Relaxed);
            // After an OpenGL window, never wgpu's own GL backend: OpenGL already failed here,
            // and an EGL context on a thread that had GLX current fails (EGL_BAD_ACCESS), which
            // wgpu-hal has turned into a panic.
            #[cfg(not(target_os = "android"))]
            if gl_ran {
                options.wgpu_options = wgpu_setup::configuration(platform, true);
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            gl_ran |= backend == Backend::Gl;
        }
        RUNNING.store(code(backend), Ordering::Relaxed);
        let clear = clear_surface(platform, backend);
        SURFACE_CLEAR.store(clear, Ordering::Relaxed);
        if platform == Platform::MacOs {
            // The window itself is made opaque again by the video layer's black backing.
            options.viewport.transparent = Some(clear);
        }
        options.renderer = match backend {
            Backend::Gl => eframe::Renderer::Glow,
            #[cfg(not(target_os = "android"))]
            Backend::Wgpu => eframe::Renderer::Wgpu,
            #[cfg(target_os = "android")]
            Backend::Wgpu => continue,
        };
        let create = create.clone();
        let result = eframe::run_native(
            app_name,
            options.clone(),
            Box::new(move |cc| {
                *CONTEXT.lock().unwrap_or_else(|p| p.into_inner()) = Some(cc.egui_ctx.clone());
                profile::install(&cc.egui_ctx);
                #[cfg(windows)]
                if backend == Backend::Wgpu {
                    crate::gpu_windows::adopt(cc);
                }
                (*create)(cc)
            }),
        );
        RUNNING.store(NONE, Ordering::Relaxed);
        match result {
            Ok(()) if SWITCH_TO_WGPU.swap(false, Ordering::Relaxed) => {
                eprintln!(
                    "veylo: the OpenGL window cannot draw video on the GPU here; reopening on wgpu"
                );
                leave_gl(&mut queue, i);
            }
            Ok(()) => {
                crate::picture_test::exit_if_done();
                return Ok(());
            }
            Err(e) if renderer_failed(&e) && i < queue.len() => {
                eprintln!(
                    "veylo: the {} renderer could not start ({}); trying {}",
                    backend.name(),
                    crate::backend::redact_diagnostic(&e.to_string()),
                    queue[i].name()
                );
                last = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    match last {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) mod wgpu_setup {
    //! eframe's wgpu configuration: backends, adapter, device, present mode, surface errors.

    use super::*;
    use eframe::egui_wgpu::{self, SurfaceErrorAction, WgpuSetup, WgpuSetupCreateNew};
    use std::time::Instant;

    // Surface errors: repaint after a lost or outdated surface, without spinning.

    /// Surface errors in the last second, and when the first of them came.
    static SURFACE_ERRORS: Mutex<(u32, Option<Instant>)> = Mutex::new((0, None));
    /// Repaints asked for in a row after surface errors before giving up until the next event
    /// (a minimised window on some systems reports `Outdated` on every frame).
    pub(super) const SURFACE_RETRIES: u32 = 6;

    /// Asks for a repaint in `after` unless surface errors keep coming (then the next input or
    /// resize repaints). Returns whether it asked.
    pub(super) fn repaint_after_surface_error(after: Duration) -> bool {
        let mut e = SURFACE_ERRORS.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        if e.1
            .is_none_or(|t| now.saturating_duration_since(t) > Duration::from_secs(1))
        {
            *e = (0, Some(now));
        }
        e.0 += 1;
        if e.0 > SURFACE_RETRIES {
            return false;
        }
        drop(e);
        if let Some(ctx) = CONTEXT.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            ctx.request_repaint_after(after);
        }
        true
    }

    static SURFACE_ERRORS_TOTAL: AtomicU64 = AtomicU64::new(0);

    /// Backends tried when `WGPU_BACKEND` is not set: Direct3D 12 alone on Windows (Vulkan
    /// loaders run third-party layers at start, and wgpu's GL needs the OpenGL driver this
    /// renderer exists to avoid), Metal on macOS, Vulkan then GLES elsewhere.
    /// `WGPU_BACKEND`'s choice or the platform's, without GL once an OpenGL window has run in
    /// this process (unless GL is all that was asked for).
    pub fn backends(
        env: Option<wgpu::Backends>,
        platform: Platform,
        after_gl: bool,
    ) -> wgpu::Backends {
        let chosen = env.unwrap_or_else(|| default_backends(platform));
        let without_gl = chosen - wgpu::Backends::GL;
        if after_gl && !without_gl.is_empty() {
            without_gl
        } else {
            chosen
        }
    }

    pub fn default_backends(platform: Platform) -> wgpu::Backends {
        match platform {
            Platform::Windows => wgpu::Backends::DX12,
            Platform::MacOs => wgpu::Backends::METAL,
            _ => wgpu::Backends::VULKAN | wgpu::Backends::GL,
        }
    }

    pub fn configuration(platform: Platform, after_gl: bool) -> egui_wgpu::WgpuConfiguration {
        let backends = backends(wgpu::Backends::from_env(), platform, after_gl);
        egui_wgpu::WgpuConfiguration {
            surface: egui_wgpu::SurfaceConfig {
                // FIFO: no tearing, and a frame waits for the display instead of spinning.
                // (`AutoVsync` is its relaxed kind where there is one, which tears when a frame
                // is late: every picture of a film at 24 a second.)
                present_mode: wgpu::PresentMode::Fifo,
                // Two frames in flight: smooth 60 Hz video with one frame of input latency to
                // spare.
                desired_maximum_frame_latency: Some(2),
            },
            wgpu_setup: WgpuSetup::CreateNew(WgpuSetupCreateNew {
                instance_descriptor: wgpu::InstanceDescriptor {
                    backends,
                    flags: wgpu::InstanceFlags::from_build_config().with_env(),
                    memory_budget_thresholds: Default::default(),
                    backend_options: wgpu::BackendOptions::from_env_or_default(),
                    display: None,
                },
                display_handle: None,
                power_preference: wgpu::PowerPreference::from_env()
                    .unwrap_or(wgpu::PowerPreference::None),
                native_adapter_selector: Some(Arc::new(select_adapter)),
                device_descriptor: Arc::new(device_descriptor),
            }),
            // Windows: egui presents into a DirectComposition visual above the window's
            // content, and the picture's own swap chain sits on a visual beneath it (see
            // `gpu_windows`), so the interface draws over the video with alpha.
            #[cfg(windows)]
            present_above_child_windows: crate::gpu_windows::layered(),
            on_surface_status: Arc::new(on_surface_status),
        }
    }

    fn on_surface_status(status: &wgpu::CurrentSurfaceTexture) -> SurfaceErrorAction {
        use wgpu::CurrentSurfaceTexture as S;
        let n = SURFACE_ERRORS_TOTAL.fetch_add(1, Ordering::Relaxed);
        match status {
            S::Outdated => {
                repaint_after_surface_error(Duration::ZERO);
                SurfaceErrorAction::Reconfigure
            }
            S::Lost => {
                repaint_after_surface_error(Duration::ZERO);
                SurfaceErrorAction::RecreateSurface
            }
            // A hidden window draws nothing until it shows again.
            S::Occluded => SurfaceErrorAction::SkipFrame,
            S::Timeout => {
                repaint_after_surface_error(Duration::from_millis(100));
                SurfaceErrorAction::SkipFrame
            }
            other => {
                if n < 3 {
                    eprintln!("veylo: frame dropped: {other:?}");
                }
                repaint_after_surface_error(Duration::from_millis(100));
                SurfaceErrorAction::SkipFrame
            }
        }
    }

    /// What adapter choice looks at, so it can be tested without a GPU.
    #[derive(Clone, Debug, PartialEq)]
    pub struct Candidate {
        pub name: String,
        pub device_type: wgpu::DeviceType,
        pub backend: wgpu::Backend,
        /// Can present to the window (always true without a surface).
        pub presents: bool,
    }

    fn backend_rank(b: wgpu::Backend) -> u8 {
        match b {
            wgpu::Backend::Dx12 | wgpu::Backend::Metal => 0,
            wgpu::Backend::Vulkan => 1,
            wgpu::Backend::Gl => 2,
            _ => 3,
        }
    }

    fn type_rank(t: wgpu::DeviceType, power: wgpu::PowerPreference) -> u8 {
        use wgpu::DeviceType as D;
        let hardware = |t| match t {
            D::Cpu => 4,
            D::Other => 3,
            _ => 0,
        };
        match power {
            wgpu::PowerPreference::LowPower => match t {
                D::IntegratedGpu => 0,
                D::DiscreteGpu => 1,
                D::VirtualGpu => 2,
                t => hardware(t),
            },
            wgpu::PowerPreference::HighPerformance => match t {
                D::DiscreteGpu => 0,
                D::IntegratedGpu => 1,
                D::VirtualGpu => 2,
                t => hardware(t),
            },
            wgpu::PowerPreference::None => hardware(t),
        }
    }

    /// The adapter to draw with, as an index into `adapters` (in the system's own order):
    /// one that can present; `name` (`WGPU_ADAPTER_NAME`) first when one matches; then a GPU
    /// before a software rasteriser, ranked by `power` (`WGPU_POWER_PREF`) when set, else in
    /// the system's order (the adapter driving the main display comes first on Windows and,
    /// with Mesa's device selection, on Linux: the integrated GPU of a dual-GPU laptop); then
    /// the platform's own API before Vulkan before GLES.
    pub fn pick(
        adapters: &[Candidate],
        name: Option<&str>,
        power: wgpu::PowerPreference,
    ) -> Option<usize> {
        let usable: Vec<usize> = (0..adapters.len())
            .filter(|&i| adapters[i].presents)
            .collect();
        if let Some(want) = name.map(str::to_lowercase).filter(|n| !n.is_empty()) {
            if let Some(&i) = usable
                .iter()
                .find(|&&i| adapters[i].name.to_lowercase().contains(&want))
            {
                return Some(i);
            }
        }
        usable.into_iter().min_by_key(|&i| {
            let a = &adapters[i];
            (type_rank(a.device_type, power), backend_rank(a.backend), i)
        })
    }

    fn select_adapter(
        adapters: &[wgpu::Adapter],
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<wgpu::Adapter, String> {
        let candidates: Vec<Candidate> = adapters
            .iter()
            .map(|a| {
                let info = a.get_info();
                Candidate {
                    name: info.name,
                    device_type: info.device_type,
                    backend: info.backend,
                    presents: surface.is_none_or(|s| a.is_surface_supported(s)),
                }
            })
            .collect();
        let name = std::env::var("WGPU_ADAPTER_NAME").ok();
        let power = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::None);
        let chosen = pick(&candidates, name.as_deref(), power);
        if std::env::var_os("VEYLO_PROFILE").is_some() {
            let list: Vec<String> = candidates
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mark = if chosen == Some(i) { "*" } else { "" };
                    format!(
                        "{mark}\"{}\" {:?} {:?} presents={}",
                        c.name,
                        c.device_type,
                        c.backend,
                        u8::from(c.presents)
                    )
                })
                .collect();
            eprintln!("Veylo profile adapters {}", list.join(" | "));
        }
        match chosen {
            Some(i) => Ok(adapters[i].clone()),
            None if adapters.is_empty() => Err("no GPU adapter (wgpu found none)".into()),
            None => Err(format!(
                "none of the {} GPU adapters can draw to this window",
                adapters.len()
            )),
        }
    }

    /// The device: 16-bit normalized textures only where the adapter samples and filters them
    /// (10-bit P010 pictures then upload as `R16Unorm` / `Rg16Unorm`; elsewhere as `R16Uint`
    /// filtered in the shader, no slow path either way); the lowest limits egui and the picture
    /// need, with the adapter's own texture size (8K pictures, large screens); memory blocks
    /// sized for a low footprint (a few large textures, not thousands of small buffers).
    fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
        let p010 = veylo_player::render::p010_path_for_adapter(adapter);
        wgpu::DeviceDescriptor {
            label: Some("veylo"),
            required_features: match p010 {
                veylo_player::render::P010Path::Unorm16 => {
                    wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
                }
                veylo_player::render::P010Path::Uint16 => wgpu::Features::empty(),
            },
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits())
                .using_alignment(adapter.limits()),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------
// `VEYLO_PROFILE`: how many UI passes ran (an idle screen must not repaint).

pub(crate) mod profile {
    use super::*;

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
                        running().map_or("none", Backend::name)
                    );
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_per_platform() {
        assert_eq!(default_backend(Platform::Windows), Backend::Wgpu);
        assert_eq!(default_backend(Platform::LinuxX11), Backend::Wgpu);
        assert_eq!(default_backend(Platform::LinuxWayland), Backend::Gl);
        assert_eq!(default_backend(Platform::Android), Backend::Gl);
        assert_eq!(default_backend(Platform::MacOs), Backend::Wgpu);
    }

    #[test]
    fn only_metal_on_macos_gets_a_see_through_surface() {
        for platform in [
            Platform::Windows,
            Platform::LinuxX11,
            Platform::LinuxWayland,
            Platform::Android,
            Platform::MacOs,
        ] {
            assert!(!clear_surface(platform, Backend::Gl));
            assert_eq!(
                clear_surface(platform, Backend::Wgpu),
                platform == Platform::MacOs
            );
        }
        // macOS starts on the renderer that can show the layer, with OpenGL behind it.
        assert_eq!(
            plan(Platform::MacOs, None),
            vec![Backend::Wgpu, Backend::Gl]
        );
    }

    /// Regression: where neither OpenGL nor Vulkan could draw the video, the window that worked
    /// was closed for one that did not open, and Veylo did not start.
    #[test]
    fn a_window_left_for_wgpu_is_come_back_to() {
        let mut queue = plan(Platform::LinuxWayland, None);
        assert_eq!(queue, [Backend::Gl, Backend::Wgpu]);
        leave_gl(&mut queue, 1);
        assert_eq!(queue, [Backend::Gl, Backend::Wgpu, Backend::Gl]);
        // Also where wgpu was the first to fail.
        let mut queue = vec![Backend::Wgpu, Backend::Gl];
        leave_gl(&mut queue, 2);
        assert_eq!(queue[2..], [Backend::Wgpu, Backend::Gl]);
    }

    #[test]
    fn requests_parse() {
        assert_eq!(parse_request(None), Ok(None));
        assert_eq!(parse_request(Some("")), Ok(None));
        assert_eq!(parse_request(Some(" auto ")), Ok(None));
        assert_eq!(parse_request(Some("WGPU")), Ok(Some(Backend::Wgpu)));
        assert_eq!(parse_request(Some("dx12")), Ok(Some(Backend::Wgpu)));
        assert_eq!(parse_request(Some("gl")), Ok(Some(Backend::Gl)));
        assert_eq!(parse_request(Some("glow")), Ok(Some(Backend::Gl)));
        assert_eq!(parse_request(Some("vulkan")), Ok(Some(Backend::Wgpu)));
        assert_eq!(parse_request(Some("d3d11")), Err("d3d11".into()));
    }

    #[test]
    fn the_other_renderer_follows() {
        assert_eq!(plan(Platform::Windows, None), [Backend::Wgpu, Backend::Gl]);
        assert_eq!(
            plan(Platform::LinuxWayland, None),
            [Backend::Gl, Backend::Wgpu]
        );
        assert_eq!(
            plan(Platform::LinuxWayland, Some(Backend::Wgpu)),
            [Backend::Wgpu, Backend::Gl]
        );
        assert_eq!(
            plan(Platform::Windows, Some(Backend::Gl)),
            [Backend::Gl, Backend::Wgpu]
        );
        // No wgpu in the Android library, whatever is asked.
        assert_eq!(plan(Platform::Android, Some(Backend::Wgpu)), [Backend::Gl]);
    }

    #[test]
    fn a_settled_run_never_switches() {
        // Not running: the presenter's report does nothing.
        let ctx = egui::Context::default();
        assert!(!gl_presenter_unavailable(&ctx));
        assert!(!SWITCH_TO_WGPU.load(Ordering::Relaxed));
    }

    #[cfg(not(target_os = "android"))]
    mod adapters {
        use super::super::wgpu_setup::{pick, Candidate};
        use wgpu::{Backend as B, DeviceType as D, PowerPreference as P};

        fn c(name: &str, device_type: D, backend: B) -> Candidate {
            Candidate {
                name: name.into(),
                device_type,
                backend,
                presents: true,
            }
        }

        #[test]
        fn system_order_without_a_preference() {
            // A dual-GPU laptop on Windows: the display adapter (integrated) comes first.
            let a = [
                c("Intel(R) UHD Graphics", D::IntegratedGpu, B::Dx12),
                c(
                    "NVIDIA GeForce RTX 4060 Laptop GPU",
                    D::DiscreteGpu,
                    B::Dx12,
                ),
                c("Microsoft Basic Render Driver", D::Cpu, B::Dx12),
            ];
            assert_eq!(pick(&a, None, P::None), Some(0));
            assert_eq!(pick(&a, None, P::HighPerformance), Some(1));
            assert_eq!(pick(&a, None, P::LowPower), Some(0));
            assert_eq!(pick(&a, Some("geforce"), P::None), Some(1));
            // A name that matches nothing is ignored.
            assert_eq!(pick(&a, Some("radeon"), P::None), Some(0));
        }

        #[test]
        fn a_gpu_before_software_and_the_native_api_first() {
            let a = [
                c("llvmpipe (LLVM 19.1.7, 128 bits)", D::Cpu, B::Vulkan),
                c("Apple M2 (G14G B1)", D::IntegratedGpu, B::Gl),
                c("Apple M2 (G14G B1)", D::IntegratedGpu, B::Vulkan),
            ];
            assert_eq!(pick(&a, None, P::None), Some(2));
            assert_eq!(pick(&a, Some("llvmpipe"), P::None), Some(0));
        }

        #[test]
        fn surface_error_repaints_are_bounded() {
            use super::super::wgpu_setup::{repaint_after_surface_error, SURFACE_RETRIES};
            let asked = (0..20)
                .filter(|_| repaint_after_surface_error(std::time::Duration::ZERO))
                .count();
            assert!(asked <= SURFACE_RETRIES as usize, "{asked}");
        }

        #[test]
        fn wgpu_after_opengl_leaves_out_its_gl_backend() {
            use crate::gpu::{wgpu_setup::backends, Platform};
            use wgpu::Backends as B;
            let x11 = Platform::LinuxX11;
            assert_eq!(backends(None, x11, false), B::VULKAN | B::GL);
            assert_eq!(backends(None, x11, true), B::VULKAN);
            assert_eq!(backends(Some(B::GL), x11, true), B::GL);
            assert_eq!(backends(None, Platform::Windows, true), B::DX12);
            assert_eq!(backends(None, Platform::MacOs, false), B::METAL);
        }

        #[test]
        fn software_alone_still_draws() {
            // GitHub's Windows runner: WARP only.
            let a = [c("Microsoft Basic Render Driver", D::Cpu, B::Dx12)];
            assert_eq!(pick(&a, None, P::None), Some(0));
            assert_eq!(pick(&a, None, P::HighPerformance), Some(0));
        }

        #[test]
        fn adapters_that_cannot_present_are_skipped() {
            let mut a = [
                c("Discrete", D::DiscreteGpu, B::Vulkan),
                c("Integrated", D::IntegratedGpu, B::Vulkan),
            ];
            a[0].presents = false;
            assert_eq!(pick(&a, Some("discrete"), P::HighPerformance), Some(1));
            a[1].presents = false;
            assert_eq!(pick(&a, None, P::None), None);
        }
    }
}
