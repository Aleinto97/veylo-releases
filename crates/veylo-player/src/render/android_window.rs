//! Android: the renderer drawing into a window of its own, as HDR.
//!
//! The interface's window is an SDR (sRGB) surface, so a picture the GPU renderer draws there is
//! tone-mapped to SDR whatever the display can show. Some HDR pictures can only be drawn by the
//! GPU renderer: Dolby Vision Profile 5 (IPT-PQ-c2 needs the renderer's IPT shader unless the
//! device has a Dolby Vision decoder *and* a Dolby Vision display), and any HDR stream whose
//! picture settings need the GPU (picture controls, sharpening, debanding, rotation). For those,
//! [`EglWindowOutput`] draws into the video layer's Surface under the interface
//! (`apps/veylo/src/video_layer_android.rs`, the same Surface MediaCodec renders into for direct
//! output) with a 10-bit BT.2020 PQ (or HLG) window surface, the shader in its passthrough mode
//! (PQ / HLG out as it is, Dolby Vision IPT converted to BT.2020 PQ), and the stream's HDR10
//! metadata on the surface. The display then shows it as HDR, exactly like a direct HDR10
//! stream.
//!
//! The output owns its EGL context (on the default display, shared with nobody). Every draw
//! makes it current with the window surface on the calling thread and puts back whatever was
//! current before, so it can draw from the session's frame thread and, for redraws, from the
//! interface's thread (between egui's own draws).

use super::{
    collect_probe, has_word, lib_fn, render_err, EglApi, EglConfig, EglContext, EglDisplay,
    EglDmaBufRenderer, EglInt, EglSurface, HeadlessPlatform, OwnedContext, EGL_DRAW,
    EGL_EXTENSIONS, EGL_FALSE, EGL_HEIGHT, EGL_NONE, EGL_NO_CONTEXT, EGL_NO_DISPLAY,
    EGL_NO_SURFACE, EGL_OPENGL_ES3_BIT, EGL_READ, EGL_RENDERABLE_TYPE, EGL_SURFACE_TYPE, EGL_WIDTH,
};
use crate::engine::EngineFrame;
use crate::render::{DrawInfo, HdrToneMapMode, VideoRenderSettings};
use crate::{ColorSpace, FitMode, HdrMetadata, Result, TransferFunction};
use libloading::Library;
use std::ffi::c_void;
use std::sync::OnceLock;

const EGL_WINDOW_BIT: EglInt = 0x0004;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_ALPHA_SIZE: EglInt = 0x3021;
/// `EGL_EXT_pixel_format_float`: fixed-point configs only (a float one would be scRGB).
const EGL_COLOR_COMPONENT_TYPE_EXT: EglInt = 0x3339;
const EGL_COLOR_COMPONENT_TYPE_FIXED_EXT: EglInt = 0x333A;
/// `EGL_KHR_gl_colorspace` with `EGL_EXT_gl_colorspace_bt2020_pq` / `_hlg`: the surface's
/// buffers are tagged BT.2020 PQ / HLG; GL writes the shader's values as they are (only sRGB
/// is encoded by the hardware).
const EGL_GL_COLORSPACE_KHR: EglInt = 0x309D;
const EGL_GL_COLORSPACE_BT2020_PQ_EXT: EglInt = 0x3340;
const EGL_GL_COLORSPACE_BT2020_HLG_EXT: EglInt = 0x3540;
/// `EGL_EXT_surface_SMPTE2086_metadata` / `EGL_EXT_surface_CTA861_3_metadata`.
const EGL_SMPTE2086_DISPLAY_PRIMARY_RX_EXT: EglInt = 0x3341;
const EGL_SMPTE2086_DISPLAY_PRIMARY_RY_EXT: EglInt = 0x3342;
const EGL_SMPTE2086_DISPLAY_PRIMARY_GX_EXT: EglInt = 0x3343;
const EGL_SMPTE2086_DISPLAY_PRIMARY_GY_EXT: EglInt = 0x3344;
const EGL_SMPTE2086_DISPLAY_PRIMARY_BX_EXT: EglInt = 0x3345;
const EGL_SMPTE2086_DISPLAY_PRIMARY_BY_EXT: EglInt = 0x3346;
const EGL_SMPTE2086_WHITE_POINT_X_EXT: EglInt = 0x3347;
const EGL_SMPTE2086_WHITE_POINT_Y_EXT: EglInt = 0x3348;
const EGL_SMPTE2086_MAX_LUMINANCE_EXT: EglInt = 0x3349;
const EGL_SMPTE2086_MIN_LUMINANCE_EXT: EglInt = 0x334A;
const EGL_CTA861_3_MAX_CONTENT_LIGHT_LEVEL_EXT: EglInt = 0x3360;
const EGL_CTA861_3_MAX_FRAME_AVERAGE_LEVEL_EXT: EglInt = 0x3361;
const EGL_METADATA_SCALING_EXT: f32 = 50_000.0;
/// `ADataSpace`: BT.2020 primaries, full range, ST 2084 (PQ) or HLG transfer.
const ADATASPACE_BT2020_PQ: i32 = 163_971_072;
const ADATASPACE_BT2020_HLG: i32 = 168_165_376;

/// What the window's buffers carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSignal {
    /// BT.2020 PQ (HDR10; Dolby Vision IPT is converted to it).
    Pq,
    /// BT.2020 HLG.
    Hlg,
}

impl WindowSignal {
    /// The signal a frame of `color_space` / `transfer` leaves in, given what the display
    /// shows (`pq`, `hlg`); `None`: it is SDR, or the display shows neither form of it.
    pub fn for_stream(
        color_space: ColorSpace,
        transfer: TransferFunction,
        display_pq: bool,
        display_hlg: bool,
    ) -> Option<Self> {
        if color_space == ColorSpace::DolbyVisionIpt {
            return display_pq.then_some(Self::Pq);
        }
        match transfer {
            TransferFunction::Pq if display_pq => Some(Self::Pq),
            TransferFunction::Hlg if display_hlg => Some(Self::Hlg),
            _ => None,
        }
    }

    pub fn of_frame(frame: &EngineFrame, display_pq: bool, display_hlg: bool) -> Option<Self> {
        let (cs, tf) = match frame {
            EngineFrame::Cpu(f) => (f.color_space, f.transfer),
            EngineFrame::ZeroCopy(f) => (f.color_space, f.transfer),
        };
        Self::for_stream(cs, tf, display_pq, display_hlg)
    }

    fn colorspace(self) -> EglInt {
        match self {
            Self::Pq => EGL_GL_COLORSPACE_BT2020_PQ_EXT,
            Self::Hlg => EGL_GL_COLORSPACE_BT2020_HLG_EXT,
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Pq => "EGL_EXT_gl_colorspace_bt2020_pq",
            Self::Hlg => "EGL_EXT_gl_colorspace_bt2020_hlg",
        }
    }

    fn dataspace(self) -> i32 {
        match self {
            Self::Pq => ADATASPACE_BT2020_PQ,
            Self::Hlg => ADATASPACE_BT2020_HLG,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pq => "HDR10",
            Self::Hlg => "HLG",
        }
    }
}

type PfnGetConfigAttrib = unsafe extern "C" fn(EglDisplay, EglConfig, EglInt, *mut EglInt) -> u32;
type PfnCreateWindowSurface =
    unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const EglInt) -> EglSurface;
type PfnDestroySurface = unsafe extern "C" fn(EglDisplay, EglSurface) -> u32;
type PfnSwapBuffers = unsafe extern "C" fn(EglDisplay, EglSurface) -> u32;
type PfnQuerySurface = unsafe extern "C" fn(EglDisplay, EglSurface, EglInt, *mut EglInt) -> u32;
type PfnSurfaceAttrib = unsafe extern "C" fn(EglDisplay, EglSurface, EglInt, EglInt) -> u32;
type PfnSetBuffersDataSpace = unsafe extern "C" fn(*mut c_void, i32) -> i32;
type PfnWindowRef = unsafe extern "C" fn(*mut c_void);
type PfnSetBuffersGeometry = unsafe extern "C" fn(*mut c_void, i32, i32, i32) -> i32;

/// The EGL window-surface calls and the `ANativeWindow` ones, loaded once.
struct WindowApi {
    get_config_attrib: PfnGetConfigAttrib,
    create_window_surface: PfnCreateWindowSurface,
    destroy_surface: PfnDestroySurface,
    swap_buffers: PfnSwapBuffers,
    query_surface: PfnQuerySurface,
    surface_attrib: PfnSurfaceAttrib,
    /// `ANativeWindow_setBuffersDataSpace` (API 28).
    set_data_space: Option<PfnSetBuffersDataSpace>,
    set_geometry: PfnSetBuffersGeometry,
    window_acquire: PfnWindowRef,
    window_release: PfnWindowRef,
    _egl: Library,
    _nativewindow: Library,
}

impl WindowApi {
    fn load() -> std::result::Result<Self, String> {
        // SAFETY: libEGL and libnativewindow are plain C system libraries.
        unsafe {
            let egl = Library::new("libEGL.so").map_err(|e| format!("libEGL.so: {e}"))?;
            let nw = Library::new("libnativewindow.so")
                .or_else(|_| Library::new("libandroid.so"))
                .map_err(|e| format!("libnativewindow.so: {e}"))?;
            macro_rules! need {
                ($lib:expr, $name:literal) => {
                    lib_fn(&$lib, $name).ok_or_else(|| format!("no {}", $name))?
                };
            }
            Ok(Self {
                get_config_attrib: need!(egl, "eglGetConfigAttrib"),
                create_window_surface: need!(egl, "eglCreateWindowSurface"),
                destroy_surface: need!(egl, "eglDestroySurface"),
                swap_buffers: need!(egl, "eglSwapBuffers"),
                query_surface: need!(egl, "eglQuerySurface"),
                surface_attrib: need!(egl, "eglSurfaceAttrib"),
                set_data_space: lib_fn(&nw, "ANativeWindow_setBuffersDataSpace"),
                set_geometry: need!(nw, "ANativeWindow_setBuffersGeometry"),
                window_acquire: need!(nw, "ANativeWindow_acquire"),
                window_release: need!(nw, "ANativeWindow_release"),
                _egl: egl,
                _nativewindow: nw,
            })
        }
    }
}

fn window_api() -> Result<&'static WindowApi> {
    static API: OnceLock<std::result::Result<WindowApi, String>> = OnceLock::new();
    API.get_or_init(WindowApi::load)
        .as_ref()
        .map_err(|e| render_err(e.clone()))
}

/// What was current on this thread before a draw, put back after it.
struct Rebind {
    egl: &'static EglApi,
    previous: Option<(EglDisplay, EglSurface, EglSurface, EglContext)>,
    display: EglDisplay,
}

impl Rebind {
    fn bind(
        egl: &'static EglApi,
        display: EglDisplay,
        surface: EglSurface,
        context: EglContext,
    ) -> Result<Self> {
        // SAFETY: plain EGL state calls; `surface` and `context` are alive (owned by the
        // output that calls this).
        unsafe {
            let current = (egl.get_current_context)();
            let previous = (!current.is_null()).then(|| {
                (
                    (egl.get_current_display)(),
                    (egl.get_current_surface)(EGL_DRAW),
                    (egl.get_current_surface)(EGL_READ),
                    current,
                )
            });
            if (egl.make_current)(display, surface, surface, context) == EGL_FALSE {
                return Err(egl.error("eglMakeCurrent (video layer)"));
            }
            Ok(Self {
                egl,
                previous,
                display,
            })
        }
    }
}

impl Drop for Rebind {
    fn drop(&mut self) {
        // SAFETY: plain EGL state calls; the previous binding was valid when it was read.
        unsafe {
            match self.previous {
                Some((display, draw, read, context)) if display != EGL_NO_DISPLAY => {
                    (self.egl.make_current)(display, draw, read, context);
                }
                // Nothing was current: let go of ours, so another thread may bind it next.
                _ => {
                    (self.egl.make_current)(
                        self.display,
                        EGL_NO_SURFACE,
                        EGL_NO_SURFACE,
                        EGL_NO_CONTEXT,
                    );
                }
            }
        }
    }
}

/// The GPU renderer drawing into an `ANativeWindow` of its own as BT.2020 PQ or HLG.
///
/// Not `Send` by itself (GL); the owner keeps it behind a lock and only ever uses it on one
/// thread at a time, which the per-draw binding makes sound.
pub struct EglWindowOutput {
    /// Dropped by hand before the surface (its GL objects need the context).
    renderer: Option<EglDmaBufRenderer>,
    api: &'static WindowApi,
    egl: &'static EglApi,
    display: EglDisplay,
    context: EglContext,
    surface: EglSurface,
    window: *mut c_void,
    signal: WindowSignal,
    /// Bits per channel of the window's buffers (10, or 8 where no 10-bit config exists).
    bits: u8,
    /// The surface carries HDR metadata (`EGL_EXT_surface_SMPTE2086_metadata`).
    metadata_ext: bool,
    /// The HDR10 metadata last put on the surface.
    metadata: Option<HdrMetadata>,
    /// How the colour tag was put on (for the log): the EGL colour space, else the dataspace.
    tagged_by_egl: bool,
    settings: VideoRenderSettings,
}

impl std::fmt::Debug for EglWindowOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EglWindowOutput")
            .field("signal", &self.signal)
            .field("bits", &self.bits)
            .field("tagged_by_egl", &self.tagged_by_egl)
            .finish_non_exhaustive()
    }
}

impl EglWindowOutput {
    /// Takes `window` (one reference is taken here and released on drop) and makes a GLES 3
    /// context and a `signal` window surface for it, with buffers of `size`: the display
    /// scales them to the window, whatever size that has or gets.
    ///
    /// # Safety
    /// `window` must be a live `ANativeWindow*` that nothing else renders into while the
    /// output exists (a decoder, another surface).
    pub unsafe fn new(
        window: *mut c_void,
        signal: WindowSignal,
        size: (u32, u32),
    ) -> Result<Self> {
        if window.is_null() {
            return Err(render_err("no window"));
        }
        let egl = super::egl_api()?;
        let gl = super::gl_api()?;
        let api = window_api()?;
        let client_exts = egl.string(EGL_NO_DISPLAY, EGL_EXTENSIONS);
        let owned_display = HeadlessPlatform::Default.open(egl, &client_exts)?;
        let display = owned_display.raw;
        let platform = owned_display.platform;
        let exts = egl.string(display, EGL_EXTENSIONS);
        let (config, bits) = choose_window_config(egl, api, display)?;
        let owned = OwnedContext::create_with(egl, owned_display, Some(config))?;
        let context = owned.context;
        // SAFETY: the caller's live window; the reference is released in `drop`.
        unsafe { (api.window_acquire)(window) };
        let mut out = Self {
            renderer: None,
            api,
            egl,
            display,
            context,
            surface: EGL_NO_SURFACE,
            window,
            signal,
            bits,
            metadata_ext: has_word(&exts, "EGL_EXT_surface_SMPTE2086_metadata"),
            metadata: None,
            tagged_by_egl: false,
            settings: VideoRenderSettings::default(),
        };
        out.set_buffers(size);
        // `owned` must outlive the surface: it goes into the renderer below, which is dropped
        // before the surface is destroyed. Until then keep it here.
        let mut owned = Some(owned);
        let with_colorspace = has_word(&exts, signal.extension());
        let surface = if with_colorspace {
            let attribs = [EGL_GL_COLORSPACE_KHR, signal.colorspace(), EGL_NONE];
            // SAFETY: live display, a config of it and the acquired window.
            unsafe { (api.create_window_surface)(display, config, window, attribs.as_ptr()) }
        } else {
            EGL_NO_SURFACE
        };
        let surface = if surface.is_null() {
            let attribs = [EGL_NONE];
            // SAFETY: as above.
            let s =
                unsafe { (api.create_window_surface)(display, config, window, attribs.as_ptr()) };
            if s.is_null() {
                return Err(egl.error("eglCreateWindowSurface (video layer)"));
            }
            // The EGL colour space is not offered: tag the buffers through the window.
            let tagged = api
                .set_data_space
                // SAFETY: the acquired window; a plain enum value.
                .map(|f| unsafe { f(window, signal.dataspace()) } == 0)
                .unwrap_or(false);
            if !tagged {
                // SAFETY: the surface just made, not current anywhere.
                unsafe { (api.destroy_surface)(display, s) };
                return Err(render_err(format!(
                    "the window cannot be tagged {} (no {} and no ANativeWindow_setBuffersDataSpace)",
                    signal.label(),
                    signal.extension()
                )));
            }
            s
        } else {
            out.tagged_by_egl = true;
            surface
        };
        out.surface = surface;
        let renderer = {
            let _bound = Rebind::bind(egl, display, surface, context)?;
            let (info, flavor) = collect_probe(Some(egl), gl, display, platform);
            EglDmaBufRenderer::build(Some(egl), gl, display, info, flavor, owned.take())?
        };
        let mut renderer = renderer;
        // Only the renderer draws with this context.
        renderer.exclusive_context = true;
        renderer.set_output_depth(bits);
        out.renderer = Some(renderer);
        log::info!(
            "video layer: GPU output {} {}-bit ({})",
            signal.label(),
            bits,
            if out.tagged_by_egl {
                "EGL colour space"
            } else {
                "window dataspace"
            }
        );
        Ok(out)
    }

    /// The size of the next buffers.
    fn set_buffers(&self, (w, h): (u32, u32)) {
        // SAFETY: the window acquired above; format 0 leaves that as it is.
        unsafe { (self.api.set_geometry)(self.window, w as i32, h as i32, 0) };
    }

    /// Pictures are drawn at half the size from the next one on.
    pub fn halve(&mut self) {
        let (mut w, mut h) = (0, 0);
        // SAFETY: live display and surface.
        unsafe {
            (self.api.query_surface)(self.display, self.surface, EGL_WIDTH, &mut w);
            (self.api.query_surface)(self.display, self.surface, EGL_HEIGHT, &mut h);
        }
        if w > 2 && h > 2 {
            self.set_buffers(((w / 2) as u32, (h / 2) as u32));
        }
    }

    pub fn signal(&self) -> WindowSignal {
        self.signal
    }

    pub fn bits(&self) -> u8 {
        self.bits
    }

    /// Picture settings for the next draws. The display tone-maps an HDR signal itself, so the
    /// curve is always passthrough here; zoom and pan are the layer's placement (the window is
    /// the picture's rectangle), so they are left out of the draw.
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        let mut s = settings;
        s.hdr_tone_map = HdrToneMapMode::Passthrough;
        s.zoom = 1.0;
        s.pan_x = 0.0;
        s.pan_y = 0.0;
        s.aspect_override = None;
        self.settings = s;
        if let Some(r) = self.renderer.as_mut() {
            r.set_settings(s);
        }
    }

    /// Draws `frame` over the whole window and presents it.
    pub fn draw(&mut self, frame: &EngineFrame) -> Result<()> {
        let renderer = self
            .renderer
            .as_mut()
            .ok_or_else(|| render_err("video layer output is gone"))?;
        let _bound = Rebind::bind(self.egl, self.display, self.surface, self.context)?;
        let (mut w, mut h) = (0, 0);
        // SAFETY: live display and surface.
        unsafe {
            (self.api.query_surface)(self.display, self.surface, EGL_WIDTH, &mut w);
            (self.api.query_surface)(self.display, self.surface, EGL_HEIGHT, &mut h);
        }
        if w <= 0 || h <= 0 {
            return Err(render_err("the video layer has no size"));
        }
        // The window is the picture's rectangle (the layer is placed where the picture goes):
        // the picture fills it.
        renderer.render_engine_frame_to_current_fb(frame, w as u32, h as u32, FitMode::Stretch)?;
        let (meta, dovi) = match frame {
            EngineFrame::Cpu(f) => (f.hdr_metadata, f.dovi.as_deref()),
            EngineFrame::ZeroCopy(f) => (f.hdr_metadata, f.dovi.as_deref()),
        };
        // Dolby Vision carries its static metadata (mastering luminance, MaxCLL, MaxFALL) in
        // the RPU's level 6, not in HEVC SEI: it fills what the stream left out. Only static
        // values: the scene peaks of level 1 would change the surface's metadata every scene.
        let meta = dovi.map_or(meta, |d| meta.merge_fallback(&d.hdr_metadata()));
        if self.signal == WindowSignal::Pq && self.metadata_ext && self.metadata != Some(meta) {
            self.put_metadata(&meta);
            self.metadata = Some(meta);
        }
        // SAFETY: live display and the surface current on this thread.
        if unsafe { (self.api.swap_buffers)(self.display, self.surface) } == EGL_FALSE {
            return Err(self.egl.error("eglSwapBuffers (video layer)"));
        }
        Ok(())
    }

    /// How the last picture was drawn.
    pub fn draw_info(&self) -> DrawInfo {
        self.renderer
            .as_ref()
            .map(EglDmaBufRenderer::draw_info)
            .unwrap_or_default()
    }

    /// HDR10 static metadata on the surface (SMPTE ST 2086 mastering display, CTA-861.3 light
    /// levels): what the display tone-maps with. Values it does not carry are left alone.
    fn put_metadata(&self, m: &HdrMetadata) {
        let mut attribs: Vec<(EglInt, EglInt)> = Vec::new();
        let scaled = |v: f32| (v * EGL_METADATA_SCALING_EXT).round() as EglInt;
        if let Some([r, g, b]) = m.mastering_primaries {
            attribs.extend([
                (EGL_SMPTE2086_DISPLAY_PRIMARY_RX_EXT, scaled(r[0])),
                (EGL_SMPTE2086_DISPLAY_PRIMARY_RY_EXT, scaled(r[1])),
                (EGL_SMPTE2086_DISPLAY_PRIMARY_GX_EXT, scaled(g[0])),
                (EGL_SMPTE2086_DISPLAY_PRIMARY_GY_EXT, scaled(g[1])),
                (EGL_SMPTE2086_DISPLAY_PRIMARY_BX_EXT, scaled(b[0])),
                (EGL_SMPTE2086_DISPLAY_PRIMARY_BY_EXT, scaled(b[1])),
            ]);
        }
        if let Some([x, y]) = m.mastering_white_point {
            attribs.extend([
                (EGL_SMPTE2086_WHITE_POINT_X_EXT, scaled(x)),
                (EGL_SMPTE2086_WHITE_POINT_Y_EXT, scaled(y)),
            ]);
        }
        if let Some(v) = m
            .mastering_max_luminance
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            attribs.push((EGL_SMPTE2086_MAX_LUMINANCE_EXT, scaled(v)));
        }
        if let Some(v) = m
            .mastering_min_luminance
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            attribs.push((EGL_SMPTE2086_MIN_LUMINANCE_EXT, scaled(v)));
        }
        if let Some(v) = m.max_cll.filter(|v| *v > 0) {
            attribs.push((EGL_CTA861_3_MAX_CONTENT_LIGHT_LEVEL_EXT, scaled(v as f32)));
        }
        if let Some(v) = m.max_fall.filter(|v| *v > 0) {
            attribs.push((EGL_CTA861_3_MAX_FRAME_AVERAGE_LEVEL_EXT, scaled(v as f32)));
        }
        for (name, value) in attribs {
            // SAFETY: live display and surface; a refused value only leaves an EGL error,
            // cleared at once.
            unsafe {
                if (self.api.surface_attrib)(self.display, self.surface, name, value) == EGL_FALSE {
                    (self.egl.get_error)();
                }
            }
        }
    }
}

impl Drop for EglWindowOutput {
    fn drop(&mut self) {
        // The renderer's GL objects go first, with its context bound surfaceless, and its owned
        // context after them; then nothing holds the surface.
        drop(self.renderer.take());
        // SAFETY: the surface made in `new` (current nowhere now) and the window reference
        // acquired there.
        unsafe {
            if !self.surface.is_null() {
                (self.api.destroy_surface)(self.display, self.surface);
            }
            // Whoever has the window next chooses for itself.
            (self.api.set_geometry)(self.window, 0, 0, 0);
            (self.api.window_release)(self.window);
        }
    }
}

/// A window config for GLES 3: 10-bit RGBA (`RGBA_1010102`) where there is one, else
/// 8-bit RGBA. Returns it with its bits per colour channel.
fn choose_window_config(
    egl: &'static EglApi,
    api: &WindowApi,
    display: EglDisplay,
) -> Result<(EglConfig, u8)> {
    for (bits, alpha) in [(10, 2), (8, 8)] {
        let attribs = [
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_ES3_BIT,
            EGL_SURFACE_TYPE,
            EGL_WINDOW_BIT,
            EGL_RED_SIZE,
            bits,
            EGL_GREEN_SIZE,
            bits,
            EGL_BLUE_SIZE,
            bits,
            EGL_ALPHA_SIZE,
            alpha,
            EGL_NONE,
        ];
        let mut configs = [std::ptr::null_mut(); 64];
        let mut count = 0;
        // SAFETY: live display; the array holds 64 configs.
        let ok = unsafe {
            (egl.choose_config)(
                display,
                attribs.as_ptr(),
                configs.as_mut_ptr(),
                64,
                &mut count,
            )
        };
        if ok == EGL_FALSE {
            // SAFETY: plain EGL call.
            unsafe { (egl.get_error)() };
            continue;
        }
        let get = |c: EglConfig, a: EglInt| {
            let mut v = 0;
            // SAFETY: a config of this display.
            let ok = unsafe { (api.get_config_attrib)(display, c, a, &mut v) };
            if ok == EGL_FALSE {
                // SAFETY: plain EGL call.
                unsafe { (egl.get_error)() };
                None
            } else {
                Some(v)
            }
        };
        // eglChooseConfig sorts larger colour buffers first: take the exact size, fixed point.
        let exact = configs[..count.clamp(0, 64) as usize]
            .iter()
            .copied()
            .find(|&c| {
                get(c, EGL_RED_SIZE) == Some(bits)
                    && get(c, EGL_GREEN_SIZE) == Some(bits)
                    && get(c, EGL_BLUE_SIZE) == Some(bits)
                    && get(c, EGL_ALPHA_SIZE) == Some(alpha)
                    && get(c, EGL_COLOR_COMPONENT_TYPE_EXT)
                        .is_none_or(|t| t == EGL_COLOR_COMPONENT_TYPE_FIXED_EXT)
            });
        if let Some(c) = exact {
            return Ok((c, bits as u8));
        }
    }
    Err(render_err("no GLES 3 window config for the video layer"))
}
