//! `render` stage: presents decoded [`VideoFrame`]s in a winit window through
//! wgpu (Vulkan or GL on Linux, Wayland or X11).
//!
//! NV12 frames are uploaded as two textures (`R8Unorm` luma, `Rg8Unorm`
//! chroma) and converted to RGB in `shader.wgsl`; RGBA frames go straight to
//! an `Rgba8Unorm` texture. 10-bit P010 frames use `R16Unorm`/`Rg16Unorm`
//! when the adapter offers `TEXTURE_FORMAT_16BIT_NORM` with filtering, and
//! otherwise `R16Uint`/`Rg16Uint` (core WebGPU, so every adapter) filtered in
//! the shader; see [`P010Path`]. HDR10 (PQ) and HLG pictures are tone-mapped
//! to SDR BT.709 with the BT.2390 EETF, BT.2020 primaries gamut-mapped to
//! BT.709. The picture is scaled per [`FitMode`] with black letterbox bars.
//!
//! [`OffscreenRenderer`] runs the same pipeline without a window, for tests
//! and screenshots. [`dmabuf_egl`] presents VA-API DMA-BUFs zero-copy (and
//! CPU frames through texture uploads) with EGL + OpenGL ES 3 instead
//! (headless, inside a GTK `GLArea` or a Wayland EGL subsurface).
//!
//! The wgpu / winit presenters need the `wgpu-window` feature (on by
//! default). Without it only `dmabuf_egl` (EGL / CGL: Linux, Android,
//! macOS) or `d3d11` (Windows), the uniform and geometry helpers and the
//! test-pattern generators are built, so an embedder that brings its own
//! window pulls in neither wgpu nor winit. [`DrawInfo`] / [`DrawPath`]
//! describe the last draw of either presenter.

#[cfg(feature = "wgpu-render")]
use std::borrow::Cow;
#[cfg(feature = "wgpu-window")]
use std::sync::Arc;
#[cfg(feature = "wgpu-window")]
use veylo_base::log;

#[cfg(feature = "wgpu-window")]
use veylo_base::channel::{self, Receiver, Sender, TryRecvError};
#[cfg(feature = "wgpu-window")]
use winit::application::ApplicationHandler;
#[cfg(feature = "wgpu-window")]
use winit::dpi::LogicalSize;
#[cfg(feature = "wgpu-window")]
use winit::event::{ElementState, KeyEvent, WindowEvent};
#[cfg(feature = "wgpu-window")]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
#[cfg(feature = "wgpu-window")]
use winit::keyboard::{KeyCode, PhysicalKey};
#[cfg(feature = "wgpu-window")]
use winit::window::{Window, WindowId};

use crate::{
    ColorRange, ColorSpace, FitMode, HdrMetadata, PixelFormat, TransferFunction, VideoFrame,
};
#[cfg(feature = "wgpu-render")]
use crate::{PlayerError, Result};

#[cfg(windows)]
pub mod d3d11;
#[cfg(windows)]
pub mod dcomp_windows;
pub mod deinterlace;
#[cfg(not(windows))]
pub mod dmabuf_egl;
pub mod hdr_policy;
#[cfg(all(target_os = "macos", feature = "wgpu-render"))]
mod iosurface_macos;
#[cfg(any(windows, test))]
mod texture_views;
/// The system video layer under the UI (`AVSampleBufferDisplayLayer`).
#[cfg(target_os = "macos")]
pub mod video_layer_macos;

/// How the last picture reached the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawPath {
    /// Nothing drawn yet.
    #[default]
    None,
    /// CPU planes uploaded into textures.
    CpuUpload,
    /// A DMA-BUF imported zero-copy through this path.
    DmaBuf(DmaBufImportPath),
    /// macOS: the planes of the decoder's own IOSurface as textures of
    /// wgpu's Metal device ([`EmbeddedRenderer::import`]).
    MetalTexture,
    /// macOS: a pixel buffer shown by the system video layer under the UI
    /// (the window server converts and composites it; nothing is drawn by
    /// the app). `zero_copy`: it is the decoder's own buffer, not a CPU
    /// picture copied into one.
    SystemLayer { zero_copy: bool },
}

/// Diagnostics of the last draw (`EglDmaBufRenderer::draw_info` on
/// EGL / CGL, the D3D11 presenter on Windows).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrawInfo {
    pub path: DrawPath,
    /// CPU time of the texture upload (CPU frames; 0 for DMA-BUFs).
    pub upload_ms: f32,
    /// CPU time of the EGLImage import (DMA-BUFs; 0 for CPU frames).
    pub import_ms: f32,
    /// GPU time of a recent draw, read back without stalling a frame or
    /// two later; `None` without timer queries.
    pub gpu_ms: Option<f32>,
    pub tone_map: HdrToneMapMode,
    /// An HDR picture drawn with tone mapping off.
    pub passthrough: bool,
    /// Output reference white / tone-mapping target, in nits.
    pub target_nits: f32,
    /// Source peak the tone curve used (static or dynamic), in nits.
    pub source_peak_nits: f32,
    pub output_gamut: OutputGamut,
    pub perceptual_gamut: bool,
    /// The picture was sampled at 10 bits (P010 as 16-bit or byte-split
    /// textures, or a P010 DMA-BUF), not shifted down to 8.
    pub ten_bit_upload: bool,
}

/// How a zero-copy picture reaches the shader (a Linux DMA-BUF, or an
/// Android `AHardwareBuffer`, imported through EGL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaBufImportPath {
    /// One `GL_TEXTURE_2D` per plane (`R8`/`GR88` or `R16`/`GR1616`);
    /// Y'CbCr -> R'G'B' runs in the shader.
    TwoPlaneTexture2D,
    /// One `NV12`/`P010` image sampled as `GL_TEXTURE_EXTERNAL_OES`; the
    /// driver converts to R'G'B'.
    ExternalOes,
    /// Android: an `AHardwareBuffer` sampled as raw Y'CbCr
    /// (`GL_EXT_YUV_target`); Y'CbCr -> R'G'B' runs in the shader, as for
    /// two planes.
    HardwareBufferYuv,
    /// Android: an `AHardwareBuffer` sampled through `samplerExternalOES`;
    /// the driver converts to R'G'B' (Y'CbCr buffers without
    /// `GL_EXT_YUV_target`, and R'G'B' buffers always).
    HardwareBufferExternal,
    /// Windows: the hardware decoder's own Direct3D 11 texture (NV12 /
    /// P010), sampled where it was decoded; Y'CbCr -> R'G'B' runs in the
    /// shader.
    #[cfg(windows)]
    D3d11Texture,
    /// Windows: the decoder's picture copied on the GPU into a texture of
    /// the presenter's (the decoder's pool could not spare its own, or
    /// its textures cannot be sampled); still no system-memory copy.
    #[cfg(windows)]
    D3d11GpuCopy,
}

/// What a CPU frame's texture upload depends on, so a redraw of the same
/// picture (a resize, a settings change while paused, a compositor redraw)
/// can skip re-uploading planes that are already on the GPU.
///
/// Plane addresses and lengths, strides, size, format and timestamp are
/// compared together with a hash of sampled plane bytes, so even a pooled
/// buffer reused at the same address with the same timestamp does not
/// match unless its sampled contents match too. Small planes (tests,
/// thumbnails) are hashed whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UploadIdentity {
    y_ptr: usize,
    uv_ptr: usize,
    y_len: usize,
    uv_len: usize,
    strides: (u32, u32),
    size: (u32, u32),
    format: PixelFormat,
    pts_bits: u64,
    sample_hash: u64,
}

impl UploadIdentity {
    /// Planes up to this many bytes are hashed whole.
    const FULL_HASH_BYTES: usize = 64 * 1024;
    /// 8-byte words sampled from a larger plane (8 KiB read per plane, a
    /// few microseconds per draw).
    const SAMPLED_WORDS: usize = 1024;

    pub(crate) fn of(frame: &VideoFrame) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        hash = Self::hash_plane(hash, &frame.y_plane);
        hash = Self::hash_plane(hash, &frame.uv_plane);
        Self {
            y_ptr: frame.y_plane.as_ptr() as usize,
            uv_ptr: frame.uv_plane.as_ptr() as usize,
            y_len: frame.y_plane.len(),
            uv_len: frame.uv_plane.len(),
            strides: (frame.y_stride, frame.uv_stride),
            size: (frame.width, frame.height),
            format: frame.format,
            pts_bits: frame.pts_secs.to_bits(),
            sample_hash: hash,
        }
    }

    fn mix(hash: u64, word: u64) -> u64 {
        // FNV-style xor-multiply with a final avalanche per word.
        let h = (hash ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        h ^ (h >> 29)
    }

    fn word(bytes: &[u8]) -> u64 {
        let mut w = [0u8; 8];
        w[..bytes.len()].copy_from_slice(bytes);
        u64::from_le_bytes(w)
    }

    fn hash_plane(mut hash: u64, plane: &[u8]) -> u64 {
        hash = Self::mix(hash, plane.len() as u64);
        if plane.len() <= Self::FULL_HASH_BYTES {
            for chunk in plane.chunks(8) {
                hash = Self::mix(hash, Self::word(chunk));
            }
            return hash;
        }
        // Evenly spread words, plus the very first and last ones.
        let last = plane.len() - 8;
        let step = last / Self::SAMPLED_WORDS;
        for i in 0..Self::SAMPLED_WORDS {
            let at = i * step;
            hash = Self::mix(hash, Self::word(&plane[at..at + 8]));
        }
        Self::mix(hash, Self::word(&plane[last..]))
    }
}

/// The picture's pixel rectangle `[x, y, width, height]` (top-left origin,
/// `y` counted down from the top) inside a `width` x `height` viewport for
/// a draw whose picture UV is `surface_uv * transform.xy + transform.zw`
/// (picture inside `[0, 1]`), grown by one pixel on each side for rounding
/// and filter footprints and clamped to the viewport. `None` when the
/// picture covers the whole viewport (no letterbox bars to skip) or the
/// transform is degenerate: then the draw needs no scissor.
pub(crate) fn picture_scissor(transform: [f32; 4], width: u32, height: u32) -> Option<[u32; 4]> {
    if width == 0 || height == 0 {
        return None;
    }
    let [sx, sy, ox, oy] = transform;
    // Surface UV span where the picture UV is inside [0, 1] on one axis.
    let span = |scale: f32, offset: f32| -> Option<(f32, f32)> {
        if !scale.is_finite() || !offset.is_finite() || scale.abs() < 1e-12 {
            return None;
        }
        let a = (0.0 - offset) / scale;
        let b = (1.0 - offset) / scale;
        Some((a.min(b).max(0.0), a.max(b).min(1.0)))
    };
    let (x0, x1) = span(sx, ox)?;
    let (y0, y1) = span(sy, oy)?;
    if x1 <= x0 || y1 <= y0 {
        // The picture is off-screen: everything is a bar.
        return Some([0, 0, 0, 0]);
    }
    let (w, h) = (width as f32, height as f32);
    let px0 = ((x0 * w).floor() - 1.0).max(0.0) as u32;
    let px1 = ((x1 * w).ceil() + 1.0).min(w) as u32;
    let py0 = ((y0 * h).floor() - 1.0).max(0.0) as u32;
    let py1 = ((y1 * h).ceil() + 1.0).min(h) as u32;
    if px0 == 0 && py0 == 0 && px1 >= width && py1 >= height {
        return None;
    }
    Some([px0, py0, px1 - px0, py1 - py0])
}

/// The presentation shader source.
pub const SHADER_SOURCE: &str = include_str!("shader.wgsl");

/// Bytes of the wgpu renderer's Dolby Vision reshaping buffer (`dovi` in
/// `shader.wgsl`).
#[cfg(feature = "wgpu-render")]
const DOVI_BUFFER_BYTES: u64 = (crate::bitstream::dovi_rpu::DOVI_GPU_VEC4S * 16) as u64;

/// Uniform slots of a renderer: draws per submission that keep their own
/// uniforms (the ring wraps after that many).
#[cfg(feature = "wgpu-render")]
const PARAMS_SLOTS: u32 = 8;

/// Bytes between uniform slots: [`RenderParams`] rounded up to the
/// device's dynamic-offset alignment.
#[cfg(feature = "wgpu-render")]
fn params_slot_stride(alignment: u32) -> u32 {
    let size = std::mem::size_of::<RenderParams>() as u32;
    size.next_multiple_of(alignment.max(1))
}

/// Wakes the window's event loop: a frame or status line is waiting.
#[cfg(feature = "wgpu-window")]
#[derive(Debug, Clone, Copy)]
struct Wake;

/// Waits here until a future is there.
#[cfg(feature = "wgpu-window")]
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => return value,
            std::task::Poll::Pending => std::thread::park(),
        }
    }
}

/// Frames queued between [`forward_to_window`] and the window; the window
/// keeps only the newest anyway.
#[cfg(feature = "wgpu-window")]
const WINDOW_FRAME_QUEUE: usize = 2;

/// Moves frames and status lines from the host's channels to the window's
/// (`frame_tx`, `status_tx`), waking its event loop for each, so the loop
/// sleeps until something arrives instead of polling. Ends when both
/// inputs are closed or the window is gone (dropping `frame_rx` tells the
/// producer).
#[cfg(feature = "wgpu-window")]
fn forward_to_window(
    frame_rx: Receiver<VideoFrame>,
    status_rx: Option<Receiver<String>>,
    frame_tx: Sender<VideoFrame>,
    status_tx: Sender<String>,
    proxy: winit::event_loop::EventLoopProxy<Wake>,
) {
    let mut frames = Some(frame_rx);
    let mut status = status_rx;
    while frames.is_some() || status.is_some() {
        let open: Vec<&dyn channel::Awaited> = (status.iter().map(|rx| rx as _))
            .chain(frames.iter().map(|rx| rx as _))
            .collect();
        channel::first(&open, None);
        let mut delivered = true;
        match status.as_ref().map(Receiver::try_recv) {
            Some(Ok(line)) => delivered &= status_tx.send(line).is_ok(),
            Some(Err(TryRecvError::Disconnected)) => status = None,
            _ => {}
        }
        match frames.as_ref().map(Receiver::try_recv) {
            Some(Ok(frame)) => delivered &= frame_tx.send(frame).is_ok(),
            Some(Err(TryRecvError::Disconnected)) => frames = None,
            _ => {}
        }
        if !delivered || proxy.send_event(Wake).is_err() {
            return;
        }
    }
    // Both closed: the window sees the disconnects on this last wake.
    drop((frame_tx, status_tx));
    let _ = proxy.send_event(Wake);
}

/// Seconds jumped by the arrow keys.
#[cfg(feature = "wgpu-window")]
const SEEK_STEP_SECS: f64 = 5.0;

/// HDR luminance shown as SDR white (ITU-R BT.2408 reference white).
pub const SDR_REFERENCE_WHITE_NITS: f32 = 203.0;

/// Source peak assumed for PQ pictures: VideoFrame carries no mastering
/// metadata, so the tone curve covers the whole ST 2084 range and nothing
/// clips.
pub const PQ_DEFAULT_PEAK_NITS: f32 = 10000.0;

/// Source peak of a PQ picture without metadata for a renderer that does not
/// measure the scene (wgpu, Direct3D 11): the usual mastering level. Room for
/// 10000 nits would dim every such film, faces and whites included.
pub const PQ_ASSUMED_PEAK_NITS: f32 = 1000.0;

/// HLG nominal display peak used by the BT.2100 OOTF (and as source peak).
pub const HLG_NOMINAL_PEAK_NITS: f32 = 1000.0;

/// Lowest source peak taken from HDR10 metadata: anything dimmer is
/// treated as broken metadata rather than an HDR grade.
pub const HDR_METADATA_MIN_PEAK_NITS: f32 = 200.0;

/// How PQ / HLG pictures are brought to the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HdrToneMapMode {
    /// ITU-R BT.2390 EETF on luminance in the source (BT.2020) primaries.
    #[default]
    Bt2390,
    /// Hable ("Uncharted 2") filmic curve: punchier midtones, gentle
    /// highlight roll-off.
    Hable,
    /// Extended Reinhard luminance compression (white point = source peak).
    Reinhard,
    /// No SDR tone mapping and no BT.2020 -> BT.709 conversion: the PQ /
    /// HLG signal goes out unchanged, for a native 10-bit HDR output.
    Passthrough,
    /// libplacebo-style monotonic Hermite spline in the PQ domain: exactly
    /// 1:1 up to a knee placed as high as monotonicity allows (midtones and
    /// skin tones stay brighter than with BT.2390), then a C1-continuous
    /// roll-off that reaches the target peak with a gentle, non-zero slope.
    Spline,
}

impl HdrToneMapMode {
    /// Shader `u_hdr_mode` value.
    pub fn shader_mode(self) -> i32 {
        match self {
            Self::Bt2390 => 0,
            Self::Hable => 1,
            Self::Reinhard => 2,
            Self::Passthrough => 3,
            Self::Spline => 4,
        }
    }
}

/// Primaries of the output surface (both use the sRGB transfer curve).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputGamut {
    /// sRGB / BT.709 primaries.
    #[default]
    Bt709,
    /// Display P3 (DCI-P3 primaries, D65 white), for wide-gamut panels:
    /// BT.2020 colour keeps its extra saturation, and SDR BT.709 is
    /// converted so it never looks oversaturated on a P3-tagged surface.
    DisplayP3,
}

impl OutputGamut {
    /// Shader `output_gamut` value.
    pub fn shader_mode(self) -> i32 {
        match self {
            Self::Bt709 => 0,
            Self::DisplayP3 => 1,
        }
    }
}

/// Exact CIE 1931 D65 matrices between the linear RGB primaries the
/// renderers use (rows sum to 1: white stays white). The shaders carry the
/// same numbers.
pub mod gamut {
    /// Linear BT.2020 -> linear BT.709 (ITU-R BT.2087).
    pub const BT2020_TO_BT709: [[f64; 3]; 3] = [
        [1.6604910021, -0.5876411388, -0.0728498633],
        [-0.1245504745, 1.1328998971, -0.0083494226],
        [-0.0181507634, -0.1005788980, 1.1187296614],
    ];
    /// Linear BT.2020 -> linear Display P3.
    pub const BT2020_TO_DISPLAY_P3: [[f64; 3]; 3] = [
        [1.3435782526, -0.2821796705, -0.0613985821],
        [-0.0652974528, 1.0757879158, -0.0104904631],
        [0.0028217873, -0.0195984945, 1.0167767073],
    ];
    /// Linear BT.709 -> linear Display P3 (BT.709 sits inside P3: every
    /// coefficient is non-negative, so [0, 1] input stays in [0, 1]).
    pub const BT709_TO_DISPLAY_P3: [[f64; 3]; 3] = [
        [0.8224619687, 0.1775380313, 0.0],
        [0.0331941989, 0.9668058011, 0.0],
        [0.0170826307, 0.0723974407, 0.9105199286],
    ];
    /// Luminance (Y) weights of linear BT.709.
    pub const LUMA_BT709: [f64; 3] = [0.2126, 0.7152, 0.0722];
    /// Luminance (Y) weights of linear Display P3.
    pub const LUMA_DISPLAY_P3: [f64; 3] = [0.2289746, 0.6917385, 0.0792869];
    /// Linear BT.709 -> Oklab LMS (Ottosson's M1 for linear sRGB).
    pub const BT709_TO_LMS: [[f64; 3]; 3] = [
        [0.4122214708, 0.5363325363, 0.0514459929],
        [0.2119034982, 0.6806995451, 0.1073969566],
        [0.0883024619, 0.2817188376, 0.6299787005],
    ];
    /// Linear Display P3 -> Oklab LMS (M1 times P3 -> BT.709).
    pub const DISPLAY_P3_TO_LMS: [[f64; 3]; 3] = [
        [0.4813798544, 0.4621183697, 0.0565017758],
        [0.2288319449, 0.6532168128, 0.1179512422],
        [0.0839457557, 0.2241652689, 0.6918889754],
    ];
    /// Oklab LMS -> linear BT.709.
    pub const LMS_TO_BT709: [[f64; 3]; 3] = [
        [4.0767416613, -3.3077115904, 0.2309699287],
        [-1.2684380041, 2.6097574007, -0.3413193963],
        [-0.0041960865, -0.7034186145, 1.7076147009],
    ];
    /// Oklab LMS -> linear Display P3.
    pub const LMS_TO_DISPLAY_P3: [[f64; 3]; 3] = [
        [3.1277689867, -2.2571357955, 0.1293668086],
        [-1.0910090474, 2.4133317583, -0.3223227107],
        [-0.0260108132, -0.5080413257, 1.5340521389],
    ];
    /// Cube-rooted LMS -> Oklab (L, a, b).
    pub const LMS_TO_OKLAB: [[f64; 3]; 3] = [
        [0.2104542553, 0.7936177850, -0.0040720468],
        [1.9779984951, -2.4285922050, 0.4505937099],
        [0.0259040371, 0.7827717662, -0.8086757660],
    ];
    /// Oklab (L, a, b) -> cube-rooted LMS.
    pub const OKLAB_TO_LMS: [[f64; 3]; 3] = [
        [1.0, 0.3963377774, 0.2158037573],
        [1.0, -0.1055613458, -0.0638541728],
        [1.0, -0.0894841775, -1.2914855480],
    ];

    /// Dolby Vision IPT-PQ-c2 -> PQ-coded L'M'S' (libplacebo
    /// `pl_ipt_ipt2lms`: the inverse of the Ebner & Fairchild LMS -> IPT
    /// matrix). The first column is 1: I with P = T = 0 is a neutral grey.
    pub const DV_IPT_TO_LMS: [[f64; 3]; 3] = [
        [1.0, 0.0975689305, 0.2052264332],
        [1.0, -0.1138764855, 0.1332171584],
        [1.0, 0.0326151099, -0.6768871831],
    ];
    /// Linear Dolby IPT LMS -> linear BT.2020: the inverse of BT.2020 ->
    /// Hunt-Pointer-Estevez LMS with the 2% crosstalk of IPT-PQ-c2 (the
    /// `rgb_to_lms` matrix of every Profile 5 RPU: 17081 and -349 in 16384ths;
    /// ICtCp has 4%), normalised so D65 white is LMS (1, 1, 1).
    pub const DV_LMS_TO_BT2020: [[f64; 3]; 3] = [
        [3.2387314573, -2.3254943749, 0.0867629176],
        [-0.7192911118, 1.8782684789, -0.1589773671],
        [-0.0028079651, -0.0715369729, 1.0743449380],
    ];

    /// `m` times column vector `c`.
    pub fn apply(m: &[[f64; 3]; 3], c: [f64; 3]) -> [f64; 3] {
        m.map(|row| row[0] * c[0] + row[1] * c[1] + row[2] * c[2])
    }
}

/// Size of the luminance-analysis grid of the GLES renderer's dynamic peak
/// detection and contrast recovery (one RGBA8 texel per tile).
pub const LUMA_GRID: (u32, u32) = (32, 18);

/// Brightest tiles ignored when taking a frame's peak (hot pixels, small
/// subtitles, specular glints): the peak is the next tile's maximum.
const PEAK_OUTLIER_TILES: usize = 2;
/// Change of the mean PQ luminance between frames that counts as a cut.
const SCENE_CUT_AVG_PQ: f32 = 0.08;
/// Per-frame smoothing of the detected peak (PQ domain): rising fast so
/// flashes do not clip, falling slowly so the picture does not pump.
const PEAK_RISE_RATE: f32 = 0.20;
const PEAK_FALL_RATE: f32 = 0.06;
/// Floor of a dynamic peak relative to the target white: a dark scene is
/// shown nearly 1:1 instead of being stretched up.
const DYNAMIC_PEAK_HEADROOM: f32 = 1.15;

/// Luminance statistics of one frame, from the analysis grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameLuminance {
    /// Robust peak: PQ signal of the brightest tile after the outliers.
    pub peak_pq: f32,
    /// Mean PQ signal over all tiles.
    pub avg_pq: f32,
}

impl FrameLuminance {
    /// Statistics from tightly packed RGBA8 analysis texels: R + B / 255 is
    /// a tile's mean PQ luminance (16-bit split over two bytes so bilinear
    /// filtering still reads it right), G its maximum PQ luminance. `None`
    /// for an empty or ragged buffer.
    pub fn from_rgba8(texels: &[u8]) -> Option<Self> {
        if texels.is_empty() || !texels.len().is_multiple_of(4) {
            return None;
        }
        let n = texels.len() / 4;
        let mut maxima: Vec<u8> = texels.chunks_exact(4).map(|t| t[1]).collect();
        maxima.sort_unstable_by(|a, b| b.cmp(a));
        let peak = maxima[PEAK_OUTLIER_TILES.min(n - 1)];
        let sum: f32 = texels
            .chunks_exact(4)
            .map(|t| (f32::from(t[0]) + f32::from(t[2]) / 255.0) / 255.0)
            .sum();
        Some(Self {
            peak_pq: f32::from(peak) / 255.0,
            avg_pq: sum / n as f32,
        })
    }
}

/// Temporal smoothing of the detected scene peak with scene-cut snapping.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PeakTracker {
    /// Smoothed peak as a PQ signal; `None` before the first HDR frame.
    smoothed_pq: Option<f32>,
    prev_avg_pq: f32,
}

impl PeakTracker {
    /// Forgets the history: the next frame snaps (stop, seek, new stream,
    /// SDR content).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds one frame; returns the smoothed scene peak in nits. The first
    /// frame, a jump of the mean luminance by more than 0.08 PQ, or a peak
    /// more than twice the smoothed one is a scene cut and snaps to the new
    /// peak; otherwise the peak follows at 20 % per frame upwards and 6 %
    /// downwards (in PQ, so steps look even).
    pub fn update(&mut self, frame: FrameLuminance) -> f32 {
        let peak = frame.peak_pq.clamp(0.0, 1.0);
        let next = match self.smoothed_pq {
            Some(s)
                if (frame.avg_pq - self.prev_avg_pq).abs() <= SCENE_CUT_AVG_PQ
                    && pq_signal_to_nits(peak) <= 2.0 * pq_signal_to_nits(s) =>
            {
                let rate = if peak > s {
                    PEAK_RISE_RATE
                } else {
                    PEAK_FALL_RATE
                };
                s + (peak - s) * rate
            }
            _ => peak,
        };
        self.smoothed_pq = Some(next);
        self.prev_avg_pq = frame.avg_pq;
        pq_signal_to_nits(next)
    }

    /// The smoothed peak in nits, `None` before the first frame.
    pub fn smoothed_nits(&self) -> Option<f32> {
        self.smoothed_pq.map(pq_signal_to_nits)
    }
}

/// Source peak the tone curve uses for a dynamic `scene_peak`: at least
/// 1.15x the target white `ref_white` (dark scenes stay 1:1), at most
/// `max_peak` (metadata, forced or per-transfer peak), never below
/// `ref_white`.
pub fn dynamic_source_peak(scene_peak: f32, ref_white: f32, max_peak: f32) -> f32 {
    scene_peak
        .max(ref_white * DYNAMIC_PEAK_HEADROOM)
        .min(max_peak)
        .max(ref_white)
}

/// ST 2084 EOTF: PQ signal in 0..=1 -> nits.
pub fn pq_signal_to_nits(signal: f32) -> f32 {
    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    let p = f64::from(signal.clamp(0.0, 1.0)).powf(1.0 / M2);
    (((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10000.0) as f32
}

/// GPU picture settings of the EGL / GLES video renderer
/// ([`dmabuf_egl::EglDmaBufRenderer::set_settings`]). The default is
/// neutral: pictures render exactly as without any settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoRenderSettings {
    /// Brightness offset in `-0.5..=0.5` (0.0 = neutral).
    pub brightness: f32,
    /// Contrast multiplier around mid-grey in `0.2..=2.0` (1.0 = neutral).
    pub contrast: f32,
    /// Saturation multiplier in `0.0..=2.0` (1.0 = neutral, 0.0 = grey).
    pub saturation: f32,
    /// Gamma multiplier in `0.5..=2.0` (1.0 = neutral; above 1 lifts the
    /// midtones: output = input^(1 / gamma)).
    pub gamma: f32,
    /// Contrast Adaptive Sharpening strength in `0.0..=1.0` (0.0 = off).
    pub sharpness: f32,
    /// Gradient-aware debanding strength in `0.0..=1.0` (0.0 = off).
    pub deband: f32,
    /// Display peak in nits that HDR is tone-mapped to (output 1.0), in
    /// `80.0..=10000.0`; [`SDR_REFERENCE_WHITE_NITS`] (203) by default.
    pub hdr_target_nits: f32,
    /// HDR tone-mapping curve, or passthrough.
    pub hdr_tone_map: HdrToneMapMode,
    /// Primaries of the output surface. BT.709 by default.
    pub output_gamut: OutputGamut,
    /// GLES renderer: tone-map PQ / HLG to the scene's measured peak
    /// (smoothed over time, snapping on scene cuts) instead of the static
    /// metadata peak, so dim scenes are not shown needlessly dark. On by
    /// default.
    pub dynamic_peak: bool,
    /// GLES renderer: strength in `0.0..=1.0` of the local detail put back
    /// into highlights the tone curve compressed (0.0 = off, 0.3 default).
    pub contrast_recovery: f32,
    /// Map out-of-gamut colour in Oklab (lightness and hue kept, chroma
    /// softly compressed toward the gamut edge) instead of the fast
    /// desaturating clip. On by default.
    pub perceptual_gamut: bool,
    /// Catmull-Rom bicubic luma (and RGBA) scaling instead of bilinear.
    /// Chroma stays bilinear (no chroma ringing). Off by default: bilinear
    /// is cheaper, which suits low-power devices.
    pub high_quality_scaling: bool,
    /// Picture zoom in `0.5..=4.0` (1.0 = the fit mode's size), around the
    /// picture centre moved by `pan_x` / `pan_y`.
    pub zoom: f32,
    /// Horizontal pan in `-1.0..=1.0` across the part of the picture that
    /// overflows the target: `-1` shows its left edge, `1` its right edge,
    /// `0` the centre. No effect on an axis that fits in the target.
    pub pan_x: f32,
    /// Vertical pan in `-1.0..=1.0`: `-1` top edge, `1` bottom edge.
    pub pan_y: f32,
    /// Forced display aspect ratio (width / height, after rotation) in
    /// `0.25..=4.0`, such as `16.0 / 9.0`, `4.0 / 3.0` or `2.39`, replacing
    /// the one from the picture size and SAR. `None` keeps the picture's own.
    pub aspect_override: Option<f32>,
}

impl Default for VideoRenderSettings {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            sharpness: 0.0,
            deband: 0.0,
            hdr_target_nits: SDR_REFERENCE_WHITE_NITS,
            hdr_tone_map: HdrToneMapMode::Bt2390,
            output_gamut: OutputGamut::Bt709,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            perceptual_gamut: true,
            high_quality_scaling: false,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            aspect_override: None,
        }
    }
}

impl VideoRenderSettings {
    /// Every value clamped to its documented range; NaN or infinite values
    /// fall back to the neutral default.
    pub fn clamped(self) -> Self {
        let d = Self::default();
        let fix = |v: f32, lo: f32, hi: f32, neutral: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                neutral
            }
        };
        Self {
            brightness: fix(self.brightness, -0.5, 0.5, d.brightness),
            contrast: fix(self.contrast, 0.2, 2.0, d.contrast),
            saturation: fix(self.saturation, 0.0, 2.0, d.saturation),
            gamma: fix(self.gamma, 0.5, 2.0, d.gamma),
            sharpness: fix(self.sharpness, 0.0, 1.0, d.sharpness),
            deband: fix(self.deband, 0.0, 1.0, d.deband),
            hdr_target_nits: fix(self.hdr_target_nits, 80.0, 10000.0, d.hdr_target_nits),
            hdr_tone_map: self.hdr_tone_map,
            output_gamut: self.output_gamut,
            dynamic_peak: self.dynamic_peak,
            contrast_recovery: fix(self.contrast_recovery, 0.0, 1.0, d.contrast_recovery),
            perceptual_gamut: self.perceptual_gamut,
            high_quality_scaling: self.high_quality_scaling,
            zoom: fix(self.zoom, 0.5, 4.0, d.zoom),
            pan_x: fix(self.pan_x, -1.0, 1.0, d.pan_x),
            pan_y: fix(self.pan_y, -1.0, 1.0, d.pan_y),
            aspect_override: self
                .aspect_override
                .filter(|r| r.is_finite() && *r > 0.0)
                .map(|r| r.clamp(0.25, 4.0)),
        }
    }

    /// These settings without the heavy shader passes, for a renderer without
    /// a graphics chip (llvmpipe, lavapipe, WARP): bilinear scaling, no
    /// debanding or sharpening, no dynamic peak analysis or contrast
    /// recovery, and the desaturating gamut clip instead of the Oklab search.
    pub fn without_heavy_passes(self) -> Self {
        Self {
            high_quality_scaling: false,
            deband: 0.0,
            sharpness: 0.0,
            dynamic_peak: false,
            contrast_recovery: 0.0,
            perceptual_gamut: false,
            ..self
        }
    }

    /// Whether zoom, pan and aspect override leave the geometry alone.
    pub fn view_neutral(&self) -> bool {
        self.zoom == 1.0 && self.pan_x == 0.0 && self.pan_y == 0.0 && self.aspect_override.is_none()
    }

    /// Whether brightness, contrast, saturation and gamma are all neutral.
    pub fn picture_controls_neutral(&self) -> bool {
        self.brightness == 0.0
            && self.contrast == 1.0
            && self.saturation == 1.0
            && self.gamma == 1.0
    }
}

/// User commands sent from the window to the playback controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlayerCommand {
    TogglePause,
    /// Seek by this many seconds (negative = backwards).
    SeekRelative(f64),
    CycleFit,
    Quit,
    /// Switch to the next audio track (`A`).
    NextAudioTrack,
    /// Switch to the next subtitle track (`S`).
    NextSubtitleTrack,
    /// Show or hide subtitles (`V`).
    ToggleSubtitles,
    /// Play faster (`]`).
    SpeedUp,
    /// Play slower (`[`).
    SpeedDown,
}

/// The fit mode after `mode` in the `F` key cycle: Fit -> Fill -> Stretch -> Fit.
pub fn next_fit_mode(mode: FitMode) -> FitMode {
    match mode {
        FitMode::Fit => FitMode::Fill,
        FitMode::Fill => FitMode::Stretch,
        FitMode::Stretch => FitMode::Fit,
    }
}

/// Maps a pressed key to a command. Auto-repeat only repeats seeks.
#[cfg(feature = "wgpu-window")]
pub fn command_for_key(code: KeyCode, repeat: bool) -> Option<PlayerCommand> {
    let command = match code {
        KeyCode::Space => PlayerCommand::TogglePause,
        KeyCode::ArrowRight => PlayerCommand::SeekRelative(SEEK_STEP_SECS),
        KeyCode::ArrowLeft => PlayerCommand::SeekRelative(-SEEK_STEP_SECS),
        KeyCode::KeyF => PlayerCommand::CycleFit,
        KeyCode::KeyQ | KeyCode::Escape => PlayerCommand::Quit,
        KeyCode::KeyA => PlayerCommand::NextAudioTrack,
        KeyCode::KeyS => PlayerCommand::NextSubtitleTrack,
        KeyCode::KeyV => PlayerCommand::ToggleSubtitles,
        KeyCode::BracketRight => PlayerCommand::SpeedUp,
        KeyCode::BracketLeft => PlayerCommand::SpeedDown,
        _ => return None,
    };
    if repeat && !matches!(command, PlayerCommand::SeekRelative(_)) {
        return None;
    }
    Some(command)
}

/// Window title for `base` plus a playback `status` line (position,
/// stream, current subtitle...). Line breaks in `status` (multi-line
/// subtitles) become " / "; an empty status leaves just `base`.
pub fn compose_window_title(base: &str, status: &str) -> String {
    let status = status
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    match (base.is_empty(), status.is_empty()) {
        (_, true) => base.to_string(),
        (true, false) => status,
        (false, false) => format!("{base} — {status}"),
    }
}

// ---------------------------------------------------------------------------
// Uniforms and aspect-ratio math
// ---------------------------------------------------------------------------

/// How P010 planes reach the shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum P010Path {
    /// `R16Unorm` luma / `Rg16Unorm` chroma through the filtering sampler.
    /// Needs `Features::TEXTURE_FORMAT_16BIT_NORM` and filterable formats.
    Unorm16,
    /// `R16Uint` luma / `Rg16Uint` chroma read with `textureLoad` and
    /// filtered bilinearly in the shader. Core WebGPU: works on every adapter.
    Uint16,
}

impl P010Path {
    /// Shader `sample_mode` value.
    pub fn sample_mode(self) -> u32 {
        match self {
            P010Path::Unorm16 => 0,
            P010Path::Uint16 => 1,
        }
    }
}

/// Mirror of `Params` in `shader.wgsl` (112 bytes, std140-compatible).
/// Dynamic peak detection and contrast recovery are GLES-only
/// ([`dmabuf_egl`]); the wgpu presenters tone-map to the static peak.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderParams {
    pub scale_x: f32,
    pub scale_y: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    /// 0 = NV12, 1 = Rgba8, 2 = P010.
    pub format_mode: u32,
    /// 0 = BT.709, 1 = BT.601, 2 = BT.2020.
    pub color_space: u32,
    /// 0 = SDR, 1 = PQ, 2 = HLG; see [`transfer_mode`].
    pub transfer: u32,
    /// P010 sampling, see [`P010Path::sample_mode`].
    pub sample_mode: u32,
    /// HDR nits shown as SDR white.
    pub ref_white_nits: f32,
    /// Brightest HDR nits the tone curve has to fit under SDR white.
    pub peak_nits: f32,
    /// Clockwise display rotation in quarter turns (0..=3); see
    /// [`rotation_mode`].
    pub rotation: u32,
    /// 0 = limited ("TV") range, 1 = full ("PC") range; see
    /// [`color_range_mode`].
    pub color_range: u32,
    /// Brightness offset (0.0 = neutral); see [`VideoRenderSettings`].
    pub brightness: f32,
    /// Contrast multiplier around mid-grey (1.0 = neutral).
    pub contrast: f32,
    /// Saturation multiplier (1.0 = neutral).
    pub saturation: f32,
    /// Gamma multiplier (1.0 = neutral).
    pub gamma: f32,
    /// HDR curve, [`HdrToneMapMode::shader_mode`].
    pub hdr_mode: u32,
    /// 1 = Catmull-Rom bicubic luma / RGBA, 0 = bilinear; see
    /// [`VideoRenderSettings::high_quality_scaling`].
    pub high_quality: u32,
    /// [`OutputGamut::shader_mode`].
    pub output_gamut: u32,
    /// 1 = Oklab soft gamut mapping, 0 = desaturating clip; see
    /// [`VideoRenderSettings::perceptual_gamut`].
    pub perceptual_gamut: u32,
    /// Chroma lookup offset in chroma texels,
    /// [`ChromaLocation::texel_shift`](crate::ChromaLocation::texel_shift)
    /// (`(0.25, 0.0)` for the default left siting).
    pub chroma_shift_x: f32,
    pub chroma_shift_y: f32,
    /// 1 = reshape a Dolby Vision IPT picture with the frame's RPU (the
    /// renderer's reshaping buffer), 0 = take the base layer as it is.
    pub dovi: u32,
    /// Dither amplitude: one step of the target (0: none, a float one).
    pub dither_lsb: f32,
    /// PQ signals of the source peak and of the target white, for the tone
    /// curve; [`with_settings`](Self::with_settings) works them out.
    pub tone_src_pq: f32,
    pub tone_dst_pq: f32,
    /// Keep the struct a multiple of 16 bytes.
    pub reserved: [u32; 2],
}

// (28 fields of four bytes: there are no gaps between them.)
const _: () = assert!(std::mem::size_of::<RenderParams>() == 28 * 4);
#[cfg(feature = "wgpu-render")]
impl RenderParams {
    /// As a shader reads it.
    fn bytes(&self) -> &[u8] {
        // SAFETY: all of a plain `repr(C)` struct, in which no byte belongs to none of its fields.
        unsafe {
            std::slice::from_raw_parts(std::ptr::from_ref(self).cast(), std::mem::size_of::<Self>())
        }
    }
}

impl Default for RenderParams {
    fn default() -> Self {
        Self {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            format_mode: 0,
            color_space: 0,
            transfer: 0,
            sample_mode: 0,
            ref_white_nits: SDR_REFERENCE_WHITE_NITS,
            peak_nits: SDR_REFERENCE_WHITE_NITS,
            rotation: 0,
            color_range: 0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            hdr_mode: 0,
            high_quality: 0,
            output_gamut: 0,
            perceptual_gamut: 0,
            chroma_shift_x: 0.25,
            chroma_shift_y: 0.0,
            dovi: 0,
            dither_lsb: 1.0 / 255.0,
            tone_src_pq: 0.0,
            tone_dst_pq: 0.0,
            reserved: [0; 2],
        }
        .with_tone_signals()
    }
}

impl RenderParams {
    /// Uniforms for an SDR `video` (width, height) picture in a `surface`
    /// (width, height) target; see [`with_transfer`](Self::with_transfer).
    pub fn new(
        format: PixelFormat,
        color_space: ColorSpace,
        video: (u32, u32),
        surface: (u32, u32),
        fit: FitMode,
    ) -> Self {
        let [scale_x, scale_y, offset_x, offset_y] =
            uv_transform(video.0, video.1, surface.0, surface.1, fit);
        Self {
            scale_x,
            scale_y,
            offset_x,
            offset_y,
            format_mode: format_mode(format),
            color_space: color_space_mode(color_space),
            ..Self::default()
        }
    }

    /// Sets the transfer function and its default source peak.
    pub fn with_transfer(mut self, transfer: TransferFunction) -> Self {
        self.transfer = transfer_mode(transfer);
        self.peak_nits = default_peak_nits(transfer);
        self.with_tone_signals()
    }

    /// The PQ signals of the peak and the white as they are now.
    fn with_tone_signals(mut self) -> Self {
        let white = self.ref_white_nits.max(1.0);
        let peak = self.peak_nits.max(white);
        self.tone_src_pq = nits_to_pq_signal(f64::from(peak)) as f32;
        self.tone_dst_pq = nits_to_pq_signal(f64::from(white)) as f32;
        self
    }

    /// For a display with `nits` at most, the brightest the curve gives.
    pub fn with_tone_target(mut self, nits: f32) -> Self {
        self.ref_white_nits = nits.max(1.0);
        self.peak_nits = self.peak_nits.max(self.ref_white_nits);
        self.with_tone_signals()
    }

    /// For a target of `bits` a channel (16 and more: a float one).
    pub fn with_target_depth(mut self, bits: u8) -> Self {
        self.dither_lsb = dither_lsb(bits);
        self
    }

    /// Overrides the HDR source peak (e.g. from MaxCLL / mastering metadata).
    pub fn with_peak_nits(mut self, nits: f32) -> Self {
        self.peak_nits = nits.max(self.ref_white_nits);
        self.with_tone_signals()
    }

    /// Turns the Dolby Vision RPU reshaping on (`true` only for an IPT
    /// picture whose reshaping is in the renderer's buffer).
    pub fn with_dovi(mut self, on: bool) -> Self {
        self.dovi = u32::from(on);
        self
    }

    /// Selects how the shader reads P010 planes.
    pub fn with_p010_path(mut self, path: P010Path) -> Self {
        self.sample_mode = path.sample_mode();
        self
    }

    /// Sets where the chroma samples sit.
    pub fn with_chroma_location(mut self, location: crate::ChromaLocation) -> Self {
        (self.chroma_shift_x, self.chroma_shift_y) = location.texel_shift();
        self
    }

    /// Sets the sample range of the Y'CbCr planes.
    pub fn with_color_range(mut self, range: ColorRange) -> Self {
        self.color_range = color_range_mode(range);
        self
    }

    /// Replaces the aspect-ratio transform with one for a picture of
    /// `video` coded pixels with sample aspect `sar`, rotated clockwise by
    /// `rotation_deg`, and sets the shader rotation to match.
    pub fn with_orientation(
        mut self,
        video: (u32, u32),
        sar: (u32, u32),
        rotation_deg: u16,
        surface: (u32, u32),
        fit: FitMode,
    ) -> Self {
        let [sx, sy, ox, oy] = uv_transform_oriented(
            video.0,
            video.1,
            sar,
            rotation_deg,
            surface.0,
            surface.1,
            fit,
        );
        self.scale_x = sx;
        self.scale_y = sy;
        self.offset_x = ox;
        self.offset_y = oy;
        self.rotation = rotation_mode(rotation_deg);
        self
    }

    /// [`with_orientation`](Self::with_orientation) plus the zoom, pan and
    /// aspect override of `settings` (see [`uv_transform_view`]).
    pub fn with_view(
        mut self,
        video: (u32, u32),
        sar: (u32, u32),
        rotation_deg: u16,
        surface: (u32, u32),
        fit: FitMode,
        settings: &VideoRenderSettings,
    ) -> Self {
        let [sx, sy, ox, oy] = uv_transform_view(
            video.0,
            video.1,
            sar,
            rotation_deg,
            surface.0,
            surface.1,
            fit,
            settings,
        );
        self.scale_x = sx;
        self.scale_y = sy;
        self.offset_x = ox;
        self.offset_y = oy;
        self.rotation = rotation_mode(rotation_deg);
        self
    }

    /// Keeps the Catmull-Rom bicubic ([`Self::high_quality`]) only when
    /// the picture is enlarged on at least one axis, as the GLES shader
    /// does: downscaled or 1:1 pictures stay bilinear (Catmull-Rom only
    /// sharpens between source texels, and its 16 taps over a 4K picture
    /// cost bandwidth for nothing). `texture` is the picture's texture
    /// size, `surface` the target's; call after the view and settings.
    pub fn bicubic_only_when_enlarging(mut self, texture: (u32, u32), surface: (u32, u32)) -> Self {
        if self.high_quality == 0 || surface.0 == 0 || surface.1 == 0 {
            return self;
        }
        // Texels per output pixel along the display axes: odd quarter
        // turns swap the texture's axes.
        let (tw, th) = if self.rotation % 2 == 1 {
            (texture.1, texture.0)
        } else {
            texture
        };
        let fx = self.scale_x.abs() * tw as f32 / surface.0 as f32;
        let fy = self.scale_y.abs() * th as f32 / surface.1 as f32;
        if fx >= 0.99 && fy >= 0.99 {
            self.high_quality = 0;
        }
        self
    }

    /// Applies the picture controls, HDR target white, tone-map curve and
    /// scaling quality of `settings` (clamped). The default settings change
    /// nothing. Zoom, pan and aspect are geometry: see
    /// [`with_view`](Self::with_view).
    pub fn with_settings(mut self, settings: &VideoRenderSettings) -> Self {
        let s = settings.clamped();
        self.high_quality = u32::from(s.high_quality_scaling);
        self.brightness = s.brightness;
        self.contrast = s.contrast;
        self.saturation = s.saturation;
        self.gamma = s.gamma;
        self.hdr_mode = s.hdr_tone_map.shader_mode() as u32;
        self.output_gamut = s.output_gamut.shader_mode() as u32;
        self.perceptual_gamut = u32::from(s.perceptual_gamut);
        self.ref_white_nits = s.hdr_target_nits;
        self.peak_nits = self.peak_nits.max(self.ref_white_nits);
        self.with_tone_signals()
    }
}

/// The dither's amplitude for a `bits`-per-channel target: one step of a
/// fixed-point target of up to 15 bits (8-bit and below: 1/255), none on a
/// float one (16 bits and up).
pub(crate) fn dither_lsb(bits: u8) -> f32 {
    match bits {
        0..=8 => 1.0 / 255.0,
        9..=15 => 1.0 / ((1u32 << bits) - 1) as f32,
        _ => 0.0,
    }
}

/// Shader `format_mode` value for a pixel format.
pub fn format_mode(format: PixelFormat) -> u32 {
    match format {
        PixelFormat::Nv12 => 0,
        PixelFormat::Rgba8 => 1,
        PixelFormat::P010 => 2,
    }
}

/// Shader `color_space` value for a colour space (`CS_DV_IPT` = 3 for
/// Dolby Vision Profile 5 IPT-PQ-c2).
pub fn color_space_mode(color_space: ColorSpace) -> u32 {
    match color_space {
        ColorSpace::Bt709 => 0,
        ColorSpace::Bt601 => 1,
        ColorSpace::Bt2020 => 2,
        ColorSpace::DolbyVisionIpt => 3,
    }
}

/// Transfer the renderers treat a picture as having: Dolby Vision
/// IPT-PQ-c2 is always PQ, whatever the frame says.
pub fn effective_transfer(color_space: ColorSpace, transfer: TransferFunction) -> TransferFunction {
    if color_space == ColorSpace::DolbyVisionIpt {
        TransferFunction::Pq
    } else {
        transfer
    }
}

/// Shader `transfer` value for a transfer function.
pub fn transfer_mode(transfer: TransferFunction) -> u32 {
    match transfer {
        TransferFunction::Sdr => 0,
        TransferFunction::Pq => 1,
        TransferFunction::Hlg => 2,
    }
}

/// Source peak the tone curve assumes for `transfer` without metadata.
pub fn default_peak_nits(transfer: TransferFunction) -> f32 {
    match transfer {
        TransferFunction::Sdr => SDR_REFERENCE_WHITE_NITS,
        TransferFunction::Pq => PQ_DEFAULT_PEAK_NITS,
        TransferFunction::Hlg => HLG_NOMINAL_PEAK_NITS,
    }
}

/// Source peak the tone curve should assume for a picture: the host's
/// `forced` override when set, else for PQ the HDR10 metadata peak
/// (MaxCLL, then mastering display maximum) clamped to
/// [`HDR_METADATA_MIN_PEAK_NITS`]..=[`PQ_DEFAULT_PEAK_NITS`], else
/// [`default_peak_nits`].
pub fn source_peak_nits(
    transfer: TransferFunction,
    metadata: &HdrMetadata,
    forced: Option<f32>,
) -> f32 {
    if let Some(nits) = forced.filter(|n| n.is_finite() && *n > 0.0) {
        return nits;
    }
    match transfer {
        TransferFunction::Pq => metadata
            .peak_nits()
            .map(|n| n.clamp(HDR_METADATA_MIN_PEAK_NITS, PQ_DEFAULT_PEAK_NITS))
            .unwrap_or(PQ_DEFAULT_PEAK_NITS),
        other => default_peak_nits(other),
    }
}

/// [`source_peak_nits`] for a renderer that cannot measure the scene: a PQ
/// picture without metadata counts as [`PQ_ASSUMED_PEAK_NITS`].
pub fn unmeasured_peak_nits(
    transfer: TransferFunction,
    metadata: &HdrMetadata,
    forced: Option<f32>,
) -> f32 {
    let assumed = (transfer == TransferFunction::Pq && metadata.peak_nits().is_none())
        .then_some(PQ_ASSUMED_PEAK_NITS);
    let forced = forced.filter(|n| n.is_finite() && *n > 0.0);
    source_peak_nits(transfer, metadata, forced.or(assumed))
}

/// HDR metadata a renderer takes the tone-mapping peak from: for a Dolby
/// Vision IPT-PQ-c2 picture with an RPU, the scene's maximum from L1 (as
/// MaxCLL, so the curve follows the scene) over the L6 values and the
/// frame's own; any other picture's own metadata as it is.
pub fn tone_mapping_metadata(
    color_space: ColorSpace,
    metadata: &HdrMetadata,
    dovi: Option<&crate::DoviReshape>,
) -> HdrMetadata {
    let Some(dovi) = dovi.filter(|_| color_space == ColorSpace::DolbyVisionIpt) else {
        return *metadata;
    };
    let mut out = metadata.merge_fallback(&dovi.hdr_metadata());
    if let Some(peak) = dovi.peak_nits() {
        out.max_cll = Some(peak.round().max(1.0) as u32);
    }
    out
}

/// Shader `color_range` value: 0 = limited, 1 = full.
pub fn color_range_mode(range: ColorRange) -> u32 {
    match range {
        ColorRange::Limited => 0,
        ColorRange::Full => 1,
    }
}

/// Clockwise rotation in quarter turns (0..=3) for `rotation_deg`, rounded
/// to the nearest multiple of 90 degrees (negative angles wrap).
pub fn rotation_mode(rotation_deg: u16) -> u32 {
    ((u32::from(rotation_deg) + 45) / 90) % 4
}

/// Width / height of the picture as shown: `width * sar.0 / (height *
/// sar.1)`, inverted for 90 and 270 degree rotations. A zero or degenerate
/// SAR counts as square pixels. `None` for an empty picture.
pub fn display_aspect(width: u32, height: u32, sar: (u32, u32), rotation_deg: u16) -> Option<f64> {
    if width == 0 || height == 0 {
        return None;
    }
    let (num, den) = if sar.0 == 0 || sar.1 == 0 {
        (1, 1)
    } else {
        sar
    };
    let aspect = (f64::from(width) * f64::from(num)) / (f64::from(height) * f64::from(den));
    Some(if rotation_mode(rotation_deg) % 2 == 1 {
        1.0 / aspect
    } else {
        aspect
    })
}

/// Display size in pixels of a `width` x `height` picture with sample
/// aspect `sar` rotated by `rotation_deg`: anamorphic pictures are
/// stretched horizontally (or squeezed vertically when the SAR is below
/// 1), and 90 / 270 degree rotations swap the axes.
pub fn display_size(width: u32, height: u32, sar: (u32, u32), rotation_deg: u16) -> (u32, u32) {
    let (num, den) = if sar.0 == 0 || sar.1 == 0 {
        (1, 1)
    } else {
        sar
    };
    let (w, h) = if num >= den {
        let w = (u64::from(width) * u64::from(num)).div_ceil(u64::from(den));
        (u32::try_from(w).unwrap_or(u32::MAX), height)
    } else {
        let h = (u64::from(height) * u64::from(den)).div_ceil(u64::from(num));
        (width, u32::try_from(h).unwrap_or(u32::MAX))
    };
    if rotation_mode(rotation_deg) % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// Maps a display UV (top-left origin, after the fit transform) to the
/// picture UV the shader samples for a clockwise rotation of `rotation`
/// quarter turns. Mirrors `rotate_uv` in `shader.wgsl` and the GLES shader.
pub fn rotate_display_uv(uv: [f32; 2], rotation: u32) -> [f32; 2] {
    let [u, v] = uv;
    match rotation % 4 {
        1 => [v, 1.0 - u],
        2 => [1.0 - u, 1.0 - v],
        3 => [1.0 - v, u],
        _ => [u, v],
    }
}

/// Aspect-ratio transform `[scale_x, scale_y, offset_x, offset_y]` such that
/// `picture_uv = surface_uv * scale + offset`. Picture UVs outside `[0, 1]`
/// are letterbox (Fit); a scale below 1 crops (Fill). Square pixels, no
/// rotation; see [`uv_transform_oriented`].
pub fn uv_transform(
    video_w: u32,
    video_h: u32,
    surface_w: u32,
    surface_h: u32,
    fit: FitMode,
) -> [f32; 4] {
    uv_transform_oriented(video_w, video_h, (1, 1), 0, surface_w, surface_h, fit)
}

/// [`uv_transform`] for a picture of `video_w` x `video_h` coded pixels
/// with sample aspect `sar`, shown rotated clockwise by `rotation_deg`: the
/// transform maps surface UVs to display UVs of the rotated, SAR-corrected
/// picture; [`rotate_display_uv`] then gives the coded picture UV.
pub fn uv_transform_oriented(
    video_w: u32,
    video_h: u32,
    sar: (u32, u32),
    rotation_deg: u16,
    surface_w: u32,
    surface_h: u32,
    fit: FitMode,
) -> [f32; 4] {
    uv_transform_view(
        video_w,
        video_h,
        sar,
        rotation_deg,
        surface_w,
        surface_h,
        fit,
        &VideoRenderSettings::default(),
    )
}

/// [`uv_transform_oriented`] with the zoom, pan and aspect override of
/// `settings` (clamped, see [`VideoRenderSettings::clamped`]): the forced
/// aspect replaces the picture's display aspect before the fit, the zoom
/// then scales the fitted picture around the centre, and the pan moves the
/// view across whatever overflows the surface (`-1` / `1` reach the
/// picture's edges exactly). Neutral settings give exactly
/// [`uv_transform_oriented`].
#[allow(clippy::too_many_arguments)]
pub fn uv_transform_view(
    video_w: u32,
    video_h: u32,
    sar: (u32, u32),
    rotation_deg: u16,
    surface_w: u32,
    surface_h: u32,
    fit: FitMode,
    settings: &VideoRenderSettings,
) -> [f32; 4] {
    const IDENTITY: [f32; 4] = [1.0, 1.0, 0.0, 0.0];
    let view = settings.clamped();
    let Some(picture_aspect) = display_aspect(video_w, video_h, sar, rotation_deg) else {
        return IDENTITY;
    };
    let aspect = view.aspect_override.map_or(picture_aspect, f64::from);
    if surface_w == 0 || surface_h == 0 || !aspect.is_finite() || aspect <= 0.0 {
        return IDENTITY;
    }
    // Ratio of the picture's aspect to the surface's aspect.
    let ratio = aspect * f64::from(surface_h) / f64::from(surface_w);
    // Fraction of the surface covered by the picture on each axis.
    let (cover_x, cover_y) = match fit {
        FitMode::Stretch => (1.0, 1.0),
        FitMode::Fit if ratio > 1.0 => (1.0, 1.0 / ratio),
        FitMode::Fit => (ratio, 1.0),
        FitMode::Fill if ratio > 1.0 => (ratio, 1.0),
        FitMode::Fill => (1.0, 1.0 / ratio),
    };
    let zoom = f64::from(view.zoom);
    let scale_x = 1.0 / (cover_x * zoom);
    let scale_y = 1.0 / (cover_y * zoom);
    // The visible window spans `scale` picture UVs; centred it starts at
    // 0.5 - scale / 2. Where the picture overflows (scale < 1) the pan
    // slides the window by up to the overflow on either side.
    let offset = |scale: f64, pan: f32| {
        let slack = ((1.0 - scale) * 0.5).max(0.0);
        0.5 - 0.5 * scale + f64::from(pan) * slack
    };
    [
        scale_x as f32,
        scale_y as f32,
        offset(scale_x, view.pan_x) as f32,
        offset(scale_y, view.pan_y) as f32,
    ]
}

// ---------------------------------------------------------------------------
// Plane packing
// ---------------------------------------------------------------------------

/// Texel size and visible bytes per row of one plane of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneSize {
    pub width: u32,
    pub height: u32,
    pub row_bytes: u32,
}

/// The planes an upload reads for a `width` x `height` frame: the luma (or
/// RGBA) plane and, for NV12/P010, the half-resolution interleaved chroma
/// plane. NV12 is 1 byte per luma / 2 per chroma texel, P010 2 / 4, RGBA 4.
pub fn frame_planes(
    format: PixelFormat,
    width: u32,
    height: u32,
) -> (PlaneSize, Option<PlaneSize>) {
    let plane = |w: u32, h: u32, bytes: u32| PlaneSize {
        width: w,
        height: h,
        row_bytes: w * bytes,
    };
    let (chroma_w, chroma_h) = (width.div_ceil(2), height.div_ceil(2));
    match format {
        PixelFormat::Nv12 => (plane(width, height, 1), Some(plane(chroma_w, chroma_h, 2))),
        PixelFormat::P010 => (plane(width, height, 2), Some(plane(chroma_w, chroma_h, 4))),
        PixelFormat::Rgba8 => (plane(width, height, 4), None),
    }
}

/// `row_bytes` rounded up to `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` (256).
#[cfg(feature = "wgpu-render")]
pub fn padded_bytes_per_row(row_bytes: u32) -> u32 {
    row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
}

/// Prepares `rows` rows of `row_bytes` visible bytes, `stride` bytes apart in
/// `data`, for a texture upload. Returns the bytes and their `bytes_per_row`,
/// always a multiple of 256: data whose stride is already aligned is borrowed,
/// anything else is repacked with padded rows.
#[cfg(feature = "wgpu-render")]
pub fn pack_plane(
    data: &[u8],
    stride: u32,
    row_bytes: u32,
    rows: u32,
) -> Result<(Cow<'_, [u8]>, u32)> {
    if row_bytes == 0 || rows == 0 {
        return Err(PlayerError::Render("empty plane".into()));
    }
    if stride < row_bytes {
        return Err(PlayerError::Render(format!(
            "plane stride {stride} is smaller than its row size {row_bytes}"
        )));
    }
    let (stride_us, row_us, rows_us) = (stride as usize, row_bytes as usize, rows as usize);
    let needed = stride_us * (rows_us - 1) + row_us;
    if data.len() < needed {
        return Err(PlayerError::Render(format!(
            "plane holds {} bytes, {rows} rows of stride {stride} need {needed}",
            data.len()
        )));
    }
    if stride.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) {
        return Ok((Cow::Borrowed(&data[..needed]), stride));
    }
    let padded = padded_bytes_per_row(row_bytes);
    let padded_us = padded as usize;
    let mut packed = vec![0u8; padded_us * rows_us];
    for (dst, src) in packed
        .chunks_exact_mut(padded_us)
        .zip(data.chunks(stride_us))
    {
        dst[..row_us].copy_from_slice(&src[..row_us]);
    }
    Ok((Cow::Owned(packed), padded))
}

/// Prepares a plane for `Queue::write_texture`, which (unlike buffer to
/// texture copies) takes any `bytes_per_row` that is a whole number of
/// texels: `rows` rows of `row_bytes` visible bytes, `stride` bytes apart,
/// of `texel_bytes`-byte texels. A stride of whole texels is borrowed as
/// is (no copy); only a stride that splits a texel is repacked, tightly.
#[cfg(feature = "wgpu-render")]
pub fn pack_plane_texels(
    data: &[u8],
    stride: u32,
    row_bytes: u32,
    rows: u32,
    texel_bytes: u32,
) -> Result<(Cow<'_, [u8]>, u32)> {
    if texel_bytes == 0 || !row_bytes.is_multiple_of(texel_bytes) {
        return Err(PlayerError::Render(format!(
            "plane row of {row_bytes} bytes is not whole {texel_bytes}-byte texels"
        )));
    }
    if row_bytes == 0 || rows == 0 {
        return Err(PlayerError::Render("empty plane".into()));
    }
    if stride < row_bytes {
        return Err(PlayerError::Render(format!(
            "plane stride {stride} is smaller than its row size {row_bytes}"
        )));
    }
    let needed = stride as usize * (rows as usize - 1) + row_bytes as usize;
    if data.len() < needed {
        return Err(PlayerError::Render(format!(
            "plane holds {} bytes, {rows} rows of stride {stride} need {needed}",
            data.len()
        )));
    }
    if stride.is_multiple_of(texel_bytes) {
        return Ok((Cow::Borrowed(&data[..needed]), stride));
    }
    let row = row_bytes as usize;
    let mut tight = Vec::with_capacity(row * rows as usize);
    for src in data.chunks(stride as usize).take(rows as usize) {
        tight.extend_from_slice(&src[..row]);
    }
    Ok((Cow::Owned(tight), row_bytes))
}

// ---------------------------------------------------------------------------
// Test patterns
// ---------------------------------------------------------------------------

/// 75% SMPTE bars: white, yellow, cyan, green, magenta, red, blue.
const BARS_75: [[f32; 3]; 7] = [
    [0.75, 0.75, 0.75],
    [0.75, 0.75, 0.0],
    [0.0, 0.75, 0.75],
    [0.0, 0.75, 0.0],
    [0.75, 0.0, 0.75],
    [0.75, 0.0, 0.0],
    [0.0, 0.0, 0.75],
];

/// RGB (0..=1, gamma-encoded) of the animated test pattern at pixel (x, y).
///
/// Top two thirds: 75% colour bars scrolling left by 4 px per frame. Next
/// twelfth: a static grey ramp. Bottom quarter: black with a 100% white block
/// moving right by 8 px per frame.
fn test_pattern_rgb(x: u32, y: u32, width: u32, height: u32, frame_idx: u32) -> [f32; 3] {
    let (x, y, w, h, f) = (
        u64::from(x),
        u64::from(y),
        u64::from(width.max(1)),
        u64::from(height.max(1)),
        u64::from(frame_idx),
    );
    if y * 3 < h * 2 {
        let scrolled = (x + f * 4) % w;
        BARS_75[(scrolled * 7 / w) as usize]
    } else if y * 4 < h * 3 {
        let level = x as f32 / (w - 1).max(1) as f32;
        [level; 3]
    } else {
        let block_w = (w / 8).max(1);
        let block_x = (f * 8) % w;
        let inside = (x + w - block_x) % w < block_w;
        if inside {
            [1.0; 3]
        } else {
            [0.0; 3]
        }
    }
}

/// BT.709 limited-range 8-bit (Y, Cb, Cr) for gamma-encoded RGB in 0..=1.
fn rgb_to_ycbcr_709(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    [16.0 + 219.0 * y, 128.0 + 224.0 * cb, 128.0 + 224.0 * cr]
}

fn to_code(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

fn align_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

/// An animated SMPTE-style colour-bar NV12 frame (BT.709, limited range) for
/// exercising the renderer without a video file. Rows are padded to a 64-byte
/// stride, as hardware decoders commonly do, so the upload's repacking path
/// is exercised too. `pts_secs` advances at 30 fps.
pub fn generate_test_nv12_frame(width: u32, height: u32, frame_idx: u32) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let y_stride = align_up(width, 64);
    let uv_stride = align_up(chroma_w * 2, 64);

    let mut y_plane = vec![16u8; y_stride as usize * height as usize];
    for y in 0..height {
        let row = &mut y_plane[(y * y_stride) as usize..][..width as usize];
        for (x, luma) in (0..width).zip(row.iter_mut()) {
            let rgb = test_pattern_rgb(x, y, width, height, frame_idx);
            *luma = to_code(rgb_to_ycbcr_709(rgb)[0]);
        }
    }

    let mut uv_plane = vec![128u8; uv_stride as usize * chroma_h as usize];
    for cy in 0..chroma_h {
        let row = &mut uv_plane[(cy * uv_stride) as usize..][..(chroma_w * 2) as usize];
        for (cx, pair) in (0..chroma_w).zip(row.chunks_exact_mut(2)) {
            // Average the chroma of the (up to) 2x2 luma block.
            let (mut cb, mut cr, mut n) = (0.0f32, 0.0f32, 0.0f32);
            for y in (cy * 2)..(cy * 2 + 2).min(height) {
                for x in (cx * 2)..(cx * 2 + 2).min(width) {
                    let [_, u, v] =
                        rgb_to_ycbcr_709(test_pattern_rgb(x, y, width, height, frame_idx));
                    cb += u;
                    cr += v;
                    n += 1.0;
                }
            }
            pair[0] = to_code(cb / n);
            pair[1] = to_code(cr / n);
        }
    }

    VideoFrame {
        width,
        height,
        pts_secs: f64::from(frame_idx) / 30.0,
        format: PixelFormat::Nv12,
        color_space: ColorSpace::Bt709,
        transfer: crate::TransferFunction::Sdr,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        color_range: crate::ColorRange::Limited,
        hdr_metadata: crate::HdrMetadata::default(),
        sar: (1, 1),
        rotation_deg: 0,
        chroma_location: crate::ChromaLocation::default(),
        dovi: None,
    }
}

/// Luminance, in nits, of the neutral bars in the middle band of
/// [`generate_test_p010_hdr10_frame`], left to right.
pub const HDR10_TEST_LUMINANCE_NITS: [f64; 6] = [0.0, 100.0, 203.0, 400.0, 1000.0, 4000.0];

/// Linear BT.2020 light, in nits per channel, of the colour bars in the top
/// band of [`generate_test_p010_hdr10_frame`]: white, yellow, cyan, green,
/// magenta, red, blue at reference white (203 nits).
pub const HDR10_TEST_COLOUR_BARS_NITS: [[f64; 3]; 7] = {
    const W: f64 = 203.0;
    [
        [W, W, W],
        [W, W, 0.0],
        [0.0, W, W],
        [0.0, W, 0.0],
        [W, 0.0, W],
        [W, 0.0, 0.0],
        [0.0, 0.0, W],
    ]
};

/// SMPTE ST 2084 inverse EOTF: nits to PQ signal in 0..=1.
fn nits_to_pq_signal(nits: f64) -> f64 {
    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    let p = (nits / 10000.0).clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
}

/// PQ-encoded BT.2020 R'G'B' (0..=1) of the HDR10 test pattern at (x, y).
///
/// Top half: BT.2020 colour bars at 203 nits scrolling left by 4 px per
/// frame. Next quarter: static neutral bars at
/// [`HDR10_TEST_LUMINANCE_NITS`]. Bottom quarter: a static PQ ramp over the
/// whole signal range (0 to 10000 nits).
fn hdr10_pattern_pq(x: u32, y: u32, width: u32, height: u32, frame_idx: u32) -> [f64; 3] {
    let (x, y, w, h, f) = (
        u64::from(x),
        u64::from(y),
        u64::from(width.max(1)),
        u64::from(height.max(1)),
        u64::from(frame_idx),
    );
    if y * 2 < h {
        let scrolled = (x + f * 4) % w;
        let bars = HDR10_TEST_COLOUR_BARS_NITS.len() as u64;
        HDR10_TEST_COLOUR_BARS_NITS[(scrolled * bars / w) as usize].map(nits_to_pq_signal)
    } else if y * 4 < h * 3 {
        let bars = HDR10_TEST_LUMINANCE_NITS.len() as u64;
        [nits_to_pq_signal(HDR10_TEST_LUMINANCE_NITS[(x * bars / w) as usize]); 3]
    } else {
        [x as f64 / (w - 1).max(1) as f64; 3]
    }
}

/// BT.2020 NCL limited-range 10-bit (Y, Cb, Cr) codes for non-linear RGB.
fn rgb_to_ycbcr_2020_10bit(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let y = 0.2627 * r + 0.6780 * g + 0.0593 * b;
    let cb = (b - y) / 1.8814;
    let cr = (r - y) / 1.4746;
    [64.0 + 876.0 * y, 512.0 + 896.0 * cb, 512.0 + 896.0 * cr]
}

/// A 10-bit code as a P010 sample: little-endian u16, value in bits 6..15.
fn p010_sample(code: f64) -> [u8; 2] {
    let code = code.round().clamp(4.0, 1019.0) as u16;
    (code << 6).to_le_bytes()
}

/// An animated HDR10 test frame: P010, BT.2020, PQ, limited range. Top half
/// BT.2020 colour bars at reference white, then neutral bars at 0, 100, 203,
/// 400, 1000 and 4000 nits ([`HDR10_TEST_LUMINANCE_NITS`]), then a PQ ramp
/// from black to 10000 nits, so tone mapping can be checked by eye and by
/// test. Rows are padded to a 64-byte stride like
/// [`generate_test_nv12_frame`]; `pts_secs` advances at 30 fps.
pub fn generate_test_p010_hdr10_frame(width: u32, height: u32, frame_idx: u32) -> VideoFrame {
    let chroma_w = width.div_ceil(2);
    let chroma_h = height.div_ceil(2);
    let y_stride = align_up(width * 2, 64);
    let uv_stride = align_up(chroma_w * 4, 64);
    let black = p010_sample(64.0);
    let neutral = p010_sample(512.0);

    let mut y_plane = black.repeat(y_stride as usize / 2 * height as usize);
    for y in 0..height {
        let row = &mut y_plane[(y * y_stride) as usize..][..(width * 2) as usize];
        for (x, sample) in (0..width).zip(row.chunks_exact_mut(2)) {
            let rgb = hdr10_pattern_pq(x, y, width, height, frame_idx);
            sample.copy_from_slice(&p010_sample(rgb_to_ycbcr_2020_10bit(rgb)[0]));
        }
    }

    let mut uv_plane = neutral.repeat(uv_stride as usize / 2 * chroma_h as usize);
    for cy in 0..chroma_h {
        let row = &mut uv_plane[(cy * uv_stride) as usize..][..(chroma_w * 4) as usize];
        for (cx, pair) in (0..chroma_w).zip(row.chunks_exact_mut(4)) {
            // Average the chroma of the (up to) 2x2 luma block.
            let (mut cb, mut cr, mut n) = (0.0f64, 0.0f64, 0.0f64);
            for y in (cy * 2)..(cy * 2 + 2).min(height) {
                for x in (cx * 2)..(cx * 2 + 2).min(width) {
                    let [_, u, v] =
                        rgb_to_ycbcr_2020_10bit(hdr10_pattern_pq(x, y, width, height, frame_idx));
                    cb += u;
                    cr += v;
                    n += 1.0;
                }
            }
            pair[..2].copy_from_slice(&p010_sample(cb / n));
            pair[2..].copy_from_slice(&p010_sample(cr / n));
        }
    }

    VideoFrame {
        width,
        height,
        pts_secs: f64::from(frame_idx) / 30.0,
        format: PixelFormat::P010,
        color_space: ColorSpace::Bt2020,
        transfer: TransferFunction::Pq,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        color_range: crate::ColorRange::Limited,
        hdr_metadata: crate::HdrMetadata::default(),
        sar: (1, 1),
        rotation_deg: 0,
        chroma_location: crate::ChromaLocation::default(),
        dovi: None,
    }
}

// ---------------------------------------------------------------------------
// GPU pipeline shared by the window and offscreen renderers
// ---------------------------------------------------------------------------

/// The P010 path `adapter` can run: [`P010Path::Unorm16`] when it offers
/// `TEXTURE_FORMAT_16BIT_NORM` and can sample and filter both formats.
#[cfg(feature = "wgpu-render")]
pub fn p010_path_for_adapter(adapter: &wgpu::Adapter) -> P010Path {
    if !adapter
        .features()
        .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    {
        return P010Path::Uint16;
    }
    let usable = |format: wgpu::TextureFormat| {
        let features = adapter.get_texture_format_features(format);
        features
            .allowed_usages
            .contains(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST)
            && features
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
    };
    if usable(wgpu::TextureFormat::R16Unorm) && usable(wgpu::TextureFormat::Rg16Unorm) {
        P010Path::Unorm16
    } else {
        P010Path::Uint16
    }
}

/// The P010 path a device opened elsewhere can run: [`P010Path::Unorm16`]
/// only when `TEXTURE_FORMAT_16BIT_NORM` was enabled on it, else
/// [`P010Path::Uint16`]. The caller enables that feature only where
/// [`p010_path_for_adapter`] picks `Unorm16`, since wgpu cannot report a
/// device's adapter-specific filtering.
#[cfg(feature = "wgpu-render")]
fn p010_path_for_device_features(features: wgpu::Features) -> P010Path {
    if features.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        P010Path::Unorm16
    } else {
        P010Path::Uint16
    }
}

#[cfg(feature = "wgpu-window")]
fn render_err(what: &str, e: &dyn std::fmt::Display) -> PlayerError {
    PlayerError::Render(format!("{what}: {e}"))
}

/// Opens a device on `adapter`, enabling 16-bit normalized textures when the
/// chosen P010 path needs them. `prefer` forces a path (`Unorm16` fails on
/// adapters without it); `None` picks the best one.
#[cfg(feature = "wgpu-window")]
async fn request_device(
    adapter: &wgpu::Adapter,
    prefer: Option<P010Path>,
) -> Result<(wgpu::Device, wgpu::Queue, P010Path)> {
    let best = p010_path_for_adapter(adapter);
    let path = match prefer {
        Some(P010Path::Unorm16) if best != P010Path::Unorm16 => {
            return Err(PlayerError::Render(
                "adapter cannot sample R16Unorm/Rg16Unorm textures".into(),
            ));
        }
        Some(path) => path,
        None => best,
    };
    let required_features = match path {
        P010Path::Unorm16 => wgpu::Features::TEXTURE_FORMAT_16BIT_NORM,
        P010Path::Uint16 => wgpu::Features::empty(),
    };
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("veylo-player"),
            required_features,
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            ..Default::default()
        })
        .await
        .map_err(|e| render_err("request device", &e))?;
    Ok((device, queue, path))
}

/// Textures for the current frame geometry; unused planes are 1x1 dummies so
/// the bind group layout stays fixed.
#[cfg(feature = "wgpu-render")]
struct FrameTextures {
    format: PixelFormat,
    width: u32,
    height: u32,
    /// NV12 luma, or P010 luma on [`P010Path::Unorm16`].
    y: wgpu::Texture,
    /// NV12 chroma, or P010 chroma on [`P010Path::Unorm16`].
    uv: wgpu::Texture,
    rgba: wgpu::Texture,
    /// P010 luma on [`P010Path::Uint16`].
    y_int: wgpu::Texture,
    /// P010 chroma on [`P010Path::Uint16`].
    uv_int: wgpu::Texture,
    /// The planes are a decoder's own memory: nothing is uploaded into them.
    imported: bool,
    bind_group: wgpu::BindGroup,
}

/// Everything about a picture but its pixels.
#[cfg(feature = "wgpu-render")]
struct Described<'a> {
    color_space: ColorSpace,
    transfer: TransferFunction,
    color_range: ColorRange,
    hdr_metadata: &'a HdrMetadata,
    sar: (u32, u32),
    rotation_deg: u16,
    chroma_location: crate::ChromaLocation,
    dovi: Option<&'a std::sync::Arc<crate::DoviReshape>>,
}

/// Device, pipeline and frame textures; draws into any view of
/// `target_format`.
#[cfg(feature = "wgpu-render")]
struct RenderCore {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// [`PARAMS_SLOTS`] uniform slots `params_stride` bytes apart, bound
    /// with a dynamic offset: each draw writes its own slot, so two draws
    /// in one submission (two views of the picture) keep their own
    /// uniforms instead of both seeing the last write.
    params_buffer: wgpu::Buffer,
    params_stride: u32,
    /// Slot the next [`write_params`](Self::write_params) takes.
    params_next: std::cell::Cell<u32>,
    /// Dynamic offset of the slot written last.
    params_offset: std::cell::Cell<u32>,
    /// The Dolby Vision reshaping of the current frame
    /// ([`DOVI_GPU_VEC4S`](crate::bitstream::dovi_rpu::DOVI_GPU_VEC4S)
    /// `vec4`s, binding 7); written only when the reshaping changes.
    dovi_buffer: wgpu::Buffer,
    /// What `dovi_buffer` holds; `None` when the frame has no RPU (the
    /// buffer then keeps stale data the shader does not read).
    dovi: Option<std::sync::Arc<crate::DoviReshape>>,
    textures: Option<FrameTextures>,
    p010_path: P010Path,
    /// Bits a channel of the target, for the dither.
    target_depth: u8,
    color_space: ColorSpace,
    transfer: TransferFunction,
    color_range: ColorRange,
    hdr_metadata: HdrMetadata,
    sar: (u32, u32),
    rotation_deg: u16,
    chroma_location: crate::ChromaLocation,
    /// Overrides the metadata / default source peak for HDR pictures.
    hdr_peak_nits: Option<f32>,
    /// Picture controls and HDR curve (clamped).
    settings: VideoRenderSettings,
}

#[cfg(feature = "wgpu-render")]
/// Draw video in an existing wgpu render pass. The host owns the swap chain,
/// viewport and overlay controls. Plane textures persist across frame uploads.
///
/// Two ways to draw: [`draw`](Self::draw) writes the uniforms and draws in
/// one call; [`prepare`](Self::prepare) (before the pass, e.g. an
/// `egui_wgpu` callback's `prepare`) plus [`paint`](Self::paint) (inside it)
/// writes the uniforms only when they changed, so redrawing a held picture
/// costs one draw call and no buffer write. Use one way or the other.
pub struct EmbeddedRenderer(RenderCore, Option<(RenderParams, u32)>);

#[cfg(feature = "wgpu-render")]
impl EmbeddedRenderer {
    /// A renderer drawing into `format` views on the host's `device`. P010
    /// takes [`P010Path::Unorm16`] (hardware-filtered `R16Unorm`/`Rg16Unorm`)
    /// when the device was opened with `TEXTURE_FORMAT_16BIT_NORM`, which the
    /// host must request only where [`p010_path_for_adapter`] returns
    /// `Unorm16`; every other device keeps the [`P010Path::Uint16`] path.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let p010_path = p010_path_for_device_features(device.features());
        Self(
            RenderCore::new(device.clone(), queue.clone(), format, p010_path),
            None,
        )
    }

    /// Writes the uniforms for a `size` (width, height) target and `fit`,
    /// only when they differ from the ones written last. Returns whether a
    /// picture has been uploaded (else [`paint`](Self::paint) draws nothing).
    pub fn prepare(&mut self, size: (u32, u32), fit: FitMode) -> bool {
        if self.0.textures.is_none() || size.0 == 0 || size.1 == 0 {
            return false;
        }
        let params = self.0.params(size, fit);
        if self.1.map(|(p, _)| p) != Some(params) {
            let offset = self.0.write_params_value(&params);
            self.1 = Some((params, offset));
        }
        true
    }

    /// Draws the uploaded picture over the pass's viewport (letterbox bars
    /// black) with the uniforms [`prepare`](Self::prepare) wrote.
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let (Some(textures), Some((_, offset))) = (&self.0.textures, self.1) {
            pass.set_pipeline(&self.0.pipeline);
            pass.set_bind_group(0, &textures.bind_group, &[offset]);
            pass.draw(0..3, 0..1);
        }
    }

    /// Whether a picture has been uploaded (and not [`clear`](Self::clear)ed).
    pub fn has_picture(&self) -> bool {
        self.0.textures.is_some()
    }

    /// Drops the plane textures (their GPU memory) until the next upload.
    pub fn clear(&mut self) {
        self.0.textures = None;
        self.1 = None;
    }

    /// Source peak luminance for tone mapping HDR pictures (a measured
    /// scene peak); `None` uses the metadata / [`default_peak_nits`].
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.0.hdr_peak_nits = nits;
    }

    /// The transfer function of the uploaded picture, as drawn.
    pub fn transfer(&self) -> TransferFunction {
        self.0.transfer
    }

    /// The source peak the tone curve uses for the uploaded picture, in
    /// nits; `None` for SDR.
    pub fn source_peak_nits(&self) -> Option<f32> {
        (self.0.transfer != TransferFunction::Sdr).then(|| {
            unmeasured_peak_nits(self.0.transfer, &self.0.hdr_metadata, self.0.hdr_peak_nits)
        })
    }

    /// How this renderer uploads P010 frames.
    pub fn p010_path(&self) -> P010Path {
        self.0.p010_path
    }

    pub fn upload(&mut self, frame: &VideoFrame) -> Result<()> {
        self.0.upload_frame(frame)
    }

    /// Takes a decoder's picture as it is, in its pixel buffer: the GPU
    /// reads that very memory, and it goes back to the decoder when another
    /// picture took its place and is drawn. An error leaves the picture
    /// before in force.
    #[cfg(target_os = "macos")]
    pub fn import(&mut self, frame: &crate::ZeroCopyFrame) -> Result<()> {
        self.0.import_frame(frame)
    }

    /// See [`WgpuRenderer::set_settings`]. Takes effect on the next
    /// [`draw`](Self::draw), including a redraw of a paused frame, without
    /// re-uploading it.
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.0.settings = settings.clamped();
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, size: (u32, u32), fit: FitMode) {
        if let Some(textures) = &self.0.textures {
            // Its own uniform slot: a second draw this frame (another
            // size or fit) does not overwrite this one's.
            let offset = self.0.write_params(size, fit);
            pass.set_pipeline(&self.0.pipeline);
            pass.set_bind_group(0, &textures.bind_group, &[offset]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(feature = "wgpu-render")]
impl RenderCore {
    fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target_format: wgpu::TextureFormat,
        p010_path: P010Path,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("veylo-player shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER_SOURCE)),
        });

        let texture_entry = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let float = wgpu::TextureSampleType::Float { filterable: true };
        let uint = wgpu::TextureSampleType::Uint;
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("veylo-player bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<RenderParams>() as u64,
                        ),
                    },
                    count: None,
                },
                texture_entry(1, float),
                texture_entry(2, float),
                texture_entry(3, float),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(5, uint),
                texture_entry(6, uint),
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(DOVI_BUFFER_BYTES),
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("veylo-player pipeline layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("veylo-player pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("veylo-player sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let params_stride = params_slot_stride(device.limits().min_uniform_buffer_offset_alignment);
        let params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("veylo-player params"),
            size: u64::from(params_stride) * u64::from(PARAMS_SLOTS),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dovi_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("veylo-player Dolby Vision reshaping"),
            size: DOVI_BUFFER_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            device,
            queue,
            pipeline,
            bind_group_layout,
            sampler,
            params_buffer,
            params_stride,
            params_next: std::cell::Cell::new(0),
            params_offset: std::cell::Cell::new(0),
            dovi_buffer,
            dovi: None,
            textures: None,
            p010_path,
            target_depth: match target_format {
                wgpu::TextureFormat::Rgb10a2Unorm => 10,
                wgpu::TextureFormat::Rgba16Float => 16,
                _ => 8,
            },
            color_space: ColorSpace::default(),
            transfer: TransferFunction::default(),
            color_range: ColorRange::default(),
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            hdr_peak_nits: None,
            settings: VideoRenderSettings::default(),
        }
    }

    fn upload_frame(&mut self, frame: &VideoFrame) -> Result<()> {
        let (width, height) = (frame.width, frame.height);
        if width == 0 || height == 0 {
            return Err(PlayerError::Render(format!(
                "frame has no pixels ({width}x{height})"
            )));
        }
        let max = self.device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            return Err(PlayerError::Render(format!(
                "frame {width}x{height} exceeds the GPU texture limit {max}"
            )));
        }
        let stale = self.textures.as_ref().is_none_or(|t| {
            t.imported || t.format != frame.format || t.width != width || t.height != height
        });
        if stale {
            self.textures = Some(self.create_textures(frame.format, width, height));
        }
        let Some(textures) = self.textures.as_ref() else {
            return Err(PlayerError::Render("frame textures missing".into()));
        };

        let (main, chroma) = frame_planes(frame.format, width, height);
        let upload = |texture: &wgpu::Texture, plane: PlaneSize, data: &[u8], stride: u32| {
            let stride = if stride == 0 { plane.row_bytes } else { stride };
            // write_texture takes any whole-texel row pitch: the decoder's
            // own stride is uploaded in place, without a repacking copy.
            let texel_bytes = plane.row_bytes / plane.width.max(1);
            let (data, bpr) =
                pack_plane_texels(data, stride, plane.row_bytes, plane.height, texel_bytes)?;
            write_plane(&self.queue, texture, &data, bpr, plane.width, plane.height);
            Ok::<(), PlayerError>(())
        };
        let (main_tex, chroma_tex) = match (frame.format, self.p010_path) {
            (PixelFormat::Rgba8, _) => (&textures.rgba, None),
            (PixelFormat::P010, P010Path::Uint16) => (&textures.y_int, Some(&textures.uv_int)),
            (PixelFormat::Nv12 | PixelFormat::P010, _) => (&textures.y, Some(&textures.uv)),
        };
        upload(main_tex, main, &frame.y_plane, frame.y_stride)?;
        if let (Some(texture), Some(plane)) = (chroma_tex, chroma) {
            upload(texture, plane, &frame.uv_plane, frame.uv_stride)?;
        }
        self.describe(Described {
            color_space: frame.color_space,
            transfer: frame.transfer,
            color_range: frame.color_range,
            hdr_metadata: &frame.hdr_metadata,
            sar: frame.sar,
            rotation_deg: frame.rotation_deg,
            chroma_location: frame.chroma_location,
            dovi: frame.dovi.as_ref(),
        });
        Ok(())
    }

    /// See [`EmbeddedRenderer::import`].
    #[cfg(target_os = "macos")]
    fn import_frame(&mut self, frame: &crate::ZeroCopyFrame) -> Result<()> {
        let image = (frame.dmabuf.pixel_buffer.as_ref())
            .ok_or_else(|| PlayerError::Render("the picture has no pixel buffer".into()))?;
        let format = frame.format;
        let as_numbers = format == PixelFormat::P010 && self.p010_path == P010Path::Uint16;
        let formats = match format {
            PixelFormat::P010 if as_numbers => {
                [wgpu::TextureFormat::R16Uint, wgpu::TextureFormat::Rg16Uint]
            }
            PixelFormat::P010 => [
                wgpu::TextureFormat::R16Unorm,
                wgpu::TextureFormat::Rg16Unorm,
            ],
            _ => [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm],
        };
        let [luma, chroma] = iosurface_macos::planes(&self.device, image, formats)?;
        // The places this format leaves empty are taken over from the picture
        // before.
        let old = match self.textures.take() {
            Some(t) if t.format == format => t,
            _ => self.create_textures(format, 1, 1),
        };
        let planes = match as_numbers {
            true => [old.y, old.uv, old.rgba, luma, chroma],
            false => [luma, chroma, old.rgba, old.y_int, old.uv_int],
        };
        let size = (frame.display_width, frame.display_height);
        self.textures = Some(self.bind_textures(format, size, planes, true));
        self.describe(Described {
            color_space: frame.color_space,
            transfer: frame.transfer,
            color_range: frame.color_range,
            hdr_metadata: &frame.hdr_metadata,
            sar: frame.sar,
            rotation_deg: frame.rotation_deg,
            chroma_location: frame.chroma_location,
            dovi: frame.dovi.as_ref(),
        });
        Ok(())
    }

    /// Everything about the picture in the textures.
    fn describe(&mut self, frame: Described<'_>) {
        self.color_space = frame.color_space;
        self.transfer = effective_transfer(frame.color_space, frame.transfer);
        self.color_range = frame.color_range;
        let dovi = frame
            .dovi
            .filter(|_| frame.color_space == ColorSpace::DolbyVisionIpt);
        self.hdr_metadata =
            tone_mapping_metadata(frame.color_space, frame.hdr_metadata, dovi.map(|d| &**d));
        match dovi {
            // Reshaping changes per scene, not per frame: most frames
            // share their predecessor's (the same Arc, or equal data).
            Some(d)
                if self.dovi.as_ref().is_some_and(|old| {
                    std::sync::Arc::ptr_eq(old, d) || old.gpu_data() == d.gpu_data()
                }) => {}
            Some(d) => {
                let numbers = d.gpu_data().as_flattened().iter();
                let bytes: Vec<u8> = numbers.flat_map(|v| v.to_ne_bytes()).collect();
                self.queue.write_buffer(&self.dovi_buffer, 0, &bytes);
                self.dovi = Some(std::sync::Arc::clone(d));
            }
            None => self.dovi = None,
        }
        self.sar = frame.sar;
        self.rotation_deg = frame.rotation_deg;
        self.chroma_location = frame.chroma_location;
    }

    fn params(&self, surface: (u32, u32), fit: FitMode) -> RenderParams {
        let Some(t) = &self.textures else {
            return RenderParams::default();
        };
        let params = RenderParams::new(
            t.format,
            self.color_space,
            (t.width, t.height),
            surface,
            fit,
        )
        .with_view(
            (t.width, t.height),
            self.sar,
            self.rotation_deg,
            surface,
            fit,
            &self.settings,
        )
        .with_transfer(self.transfer)
        .with_color_range(self.color_range)
        .with_chroma_location(self.chroma_location)
        .with_target_depth(self.target_depth)
        .with_p010_path(self.p010_path)
        .with_dovi(self.color_space == ColorSpace::DolbyVisionIpt && self.dovi.is_some());
        let params = if self.transfer == TransferFunction::Sdr {
            params
        } else {
            params.with_peak_nits(unmeasured_peak_nits(
                self.transfer,
                &self.hdr_metadata,
                self.hdr_peak_nits,
            ))
        };
        params
            .with_settings(&self.settings)
            .bicubic_only_when_enlarging((t.width, t.height), surface)
    }

    /// Writes the uniforms for a draw into the next slot; returns its
    /// dynamic offset (also kept for [`encode_pass`](Self::encode_pass)).
    fn write_params(&self, surface: (u32, u32), fit: FitMode) -> u32 {
        self.write_params_value(&self.params(surface, fit))
    }

    fn write_params_value(&self, params: &RenderParams) -> u32 {
        let slot = self.params_next.get();
        self.params_next.set((slot + 1) % PARAMS_SLOTS);
        let offset = slot * self.params_stride;
        self.queue
            .write_buffer(&self.params_buffer, u64::from(offset), params.bytes());
        self.params_offset.set(offset);
        offset
    }

    /// Records a pass that clears `view` to black and draws the frame.
    #[cfg(feature = "wgpu-window")]
    fn encode_pass(&self, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("veylo-player present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(textures) = &self.textures {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &textures.bind_group, &[self.params_offset.get()]);
            pass.draw(0..3, 0..1);
        }
    }

    fn create_textures(&self, format: PixelFormat, width: u32, height: u32) -> FrameTextures {
        use wgpu::TextureFormat as Tf;
        let texture = |label: &str, size: (u32, u32), format: Tf| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (main, chroma) = frame_planes(format, width, height);
        let main = (main.width, main.height);
        let chroma = chroma.map_or((1, 1), |p| (p.width, p.height));
        let one = (1, 1);
        // Sizes of: y, uv, rgba, y_int, uv_int.
        let (y_size, uv_size, rgba_size, y_int_size, uv_int_size) = match (format, self.p010_path) {
            (PixelFormat::Rgba8, _) => (one, one, main, one, one),
            (PixelFormat::P010, P010Path::Uint16) => (one, one, one, main, chroma),
            (PixelFormat::Nv12 | PixelFormat::P010, _) => (main, chroma, one, one, one),
        };
        let (y_format, uv_format) = match (format, self.p010_path) {
            (PixelFormat::P010, P010Path::Unorm16) => (Tf::R16Unorm, Tf::Rg16Unorm),
            _ => (Tf::R8Unorm, Tf::Rg8Unorm),
        };
        let y = texture("veylo-player luma", y_size, y_format);
        let uv = texture("veylo-player chroma", uv_size, uv_format);
        let rgba = texture("veylo-player rgba", rgba_size, Tf::Rgba8Unorm);
        let y_int = texture("veylo-player luma u16", y_int_size, Tf::R16Uint);
        let uv_int = texture("veylo-player chroma u16", uv_int_size, Tf::Rg16Uint);
        self.bind_textures(format, (width, height), [y, uv, rgba, y_int, uv_int], false)
    }

    /// The bind group of a picture's planes: y, uv, rgba, y_int, uv_int.
    fn bind_textures(
        &self,
        format: PixelFormat,
        (width, height): (u32, u32),
        planes: [wgpu::Texture; 5],
        imported: bool,
    ) -> FrameTextures {
        let views =
            (planes.each_ref()).map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        let [y, uv, rgba, y_int, uv_int] = planes;
        let [y_view, uv_view, rgba_view, y_int_view, uv_int_view] = &views;
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("veylo-player bind group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.params_buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(std::mem::size_of::<RenderParams>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(rgba_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(y_int_view),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(uv_int_view),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: self.dovi_buffer.as_entire_binding(),
                },
            ],
        });
        FrameTextures {
            format,
            width,
            height,
            y,
            uv,
            rgba,
            y_int,
            uv_int,
            imported,
            bind_group,
        }
    }
}

#[cfg(feature = "wgpu-render")]
fn write_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    bytes_per_row: u32,
    width: u32,
    height: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

// ---------------------------------------------------------------------------
// Window renderer
// ---------------------------------------------------------------------------

/// Presents frames on a window surface.
#[cfg(feature = "wgpu-window")]
pub struct WgpuRenderer {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    core: RenderCore,
    config: wgpu::SurfaceConfiguration,
    /// Non-sRGB view of the surface: the shader writes gamma-encoded values.
    view_format: wgpu::TextureFormat,
    fit: FitMode,
}

#[cfg(feature = "wgpu-window")]
impl WgpuRenderer {
    /// Creates the GPU device and surface for `window`.
    pub fn new(window: Arc<Window>, fit: FitMode) -> Result<Self> {
        block_on(Self::new_async(window, fit))
    }

    async fn new_async(window: Arc<Window>, fit: FitMode) -> Result<Self> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| render_err("create surface", &e))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::from_env()
                    .unwrap_or(wgpu::PowerPreference::LowPower),
                force_fallback_adapter: false,
                compatible_surface: Some(&surface),
                apply_limit_buckets: false,
            })
            .await
            .map_err(|_| PlayerError::Render("no GPU adapter can present to this window".into()))?;
        let info = adapter.get_info();
        let (device, queue, p010_path) = request_device(&adapter, None).await?;
        log::info!(
            "render: {} ({:?}), P010 via {p010_path:?}",
            info.name,
            info.backend
        );

        let caps = surface.get_capabilities(&adapter);
        let surface_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| PlayerError::Render("surface reports no formats".into()))?;
        let view_format = surface_format.remove_srgb_suffix();
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            color_space: wgpu::SurfaceColorSpace::Auto,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: if view_format == surface_format {
                Vec::new()
            } else {
                vec![view_format]
            },
        };
        surface.configure(&device, &config);
        let core = RenderCore::new(device, queue, view_format, p010_path);

        Ok(Self {
            window,
            surface,
            core,
            config,
            view_format,
            fit,
        })
    }

    pub fn window(&self) -> &Window {
        &self.window
    }

    pub fn fit(&self) -> FitMode {
        self.fit
    }

    pub fn set_fit(&mut self, fit: FitMode) {
        self.fit = fit;
        self.write_params();
    }

    /// How this renderer uploads P010 frames.
    pub fn p010_path(&self) -> P010Path {
        self.core.p010_path
    }

    /// Source peak luminance for tone mapping HDR frames (e.g. MaxCLL);
    /// `None` uses [`default_peak_nits`].
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.core.hdr_peak_nits = nits;
        self.write_params();
    }

    /// Sets brightness, contrast, saturation, gamma, the HDR target white
    /// and tone-map curve (clamped); sharpening and debanding are EGL-only.
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.core.settings = settings.clamped();
        self.write_params();
    }

    /// Reconfigures the surface for a new window size; zero sizes (a
    /// minimised window) are ignored until the window is restored.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.core.device, &self.config);
        self.write_params();
    }

    /// Reconfigures the surface at the window's current size, e.g. after
    /// [`SurfaceFault::Reconfigure`].
    pub fn reconfigure(&mut self) {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.core.device, &self.config);
        self.write_params();
    }

    /// Uploads `frame` so the next [`render`](Self::render) shows it.
    pub fn upload_frame(&mut self, frame: &VideoFrame) -> Result<()> {
        self.core.upload_frame(frame)?;
        self.write_params();
        Ok(())
    }

    /// Draws the latest uploaded frame (or black before the first one) and
    /// presents it.
    pub fn render(&mut self) -> std::result::Result<(), SurfaceFault> {
        let (output, suboptimal) = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => (t, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => (t, true),
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                return Err(SurfaceFault::Reconfigure)
            }
            wgpu::CurrentSurfaceTexture::Timeout => return Err(SurfaceFault::Timeout),
            wgpu::CurrentSurfaceTexture::Occluded => return Err(SurfaceFault::Occluded),
            wgpu::CurrentSurfaceTexture::Validation => return Err(SurfaceFault::Validation),
        };
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(self.view_format),
            ..Default::default()
        });
        let mut encoder =
            self.core
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("veylo-player frame"),
                });
        self.core.encode_pass(&mut encoder, &view);
        self.core.queue.submit(Some(encoder.finish()));
        self.window.pre_present_notify();
        self.core.queue.present(output);
        if suboptimal {
            self.reconfigure();
        }
        Ok(())
    }

    fn write_params(&self) {
        self.core
            .write_params((self.config.width, self.config.height), self.fit);
    }
}

/// Why [`WgpuRenderer::render`] showed nothing.
#[cfg(feature = "wgpu-window")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceFault {
    /// The surface was lost or no longer matches the window: reconfigure it.
    Reconfigure,
    /// No frame came in time: try again.
    Timeout,
    /// The window is hidden.
    Occluded,
    /// The surface refused the request.
    Validation,
}

// ---------------------------------------------------------------------------
// Offscreen renderer
// ---------------------------------------------------------------------------

/// Format of the offscreen target; like the window view it is not sRGB, so
/// readback bytes are exactly what a window would show.
#[cfg(feature = "wgpu-window")]
const OFFSCREEN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Runs the presentation pipeline into a texture and reads the picture back:
/// for tests, screenshots and checking colour handling without a window.
#[cfg(feature = "wgpu-window")]
pub struct OffscreenRenderer {
    core: RenderCore,
    adapter_info: wgpu::AdapterInfo,
    width: u32,
    height: u32,
    target: wgpu::Texture,
    readback: wgpu::Buffer,
    padded_bytes_per_row: u32,
}

#[cfg(feature = "wgpu-window")]
impl OffscreenRenderer {
    /// A `width` x `height` target on the default adapter (falling back to a
    /// software adapter), using the best P010 path it supports.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        Self::with_p010_path(width, height, None)
    }

    /// Like [`new`](Self::new), forcing the P010 path when `path` is set.
    pub fn with_p010_path(width: u32, height: u32, path: Option<P010Path>) -> Result<Self> {
        block_on(Self::new_async(width, height, path))
    }

    async fn new_async(width: u32, height: u32, path: Option<P010Path>) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(PlayerError::Render(format!(
                "offscreen target has no pixels ({width}x{height})"
            )));
        }
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let mut adapter = None;
        for force_fallback_adapter in [false, true] {
            adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::from_env()
                        .unwrap_or(wgpu::PowerPreference::LowPower),
                    force_fallback_adapter,
                    compatible_surface: None,
                    apply_limit_buckets: false,
                })
                .await
                .ok();
            if adapter.is_some() {
                break;
            }
        }
        let adapter = adapter.ok_or_else(|| PlayerError::Render("no GPU adapter".into()))?;
        let adapter_info = adapter.get_info();
        let (device, queue, p010_path) = request_device(&adapter, path).await?;
        let max = device.limits().max_texture_dimension_2d;
        if width > max || height > max {
            return Err(PlayerError::Render(format!(
                "offscreen target {width}x{height} exceeds the GPU texture limit {max}"
            )));
        }

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let core = RenderCore::new(device, queue, OFFSCREEN_FORMAT, p010_path);
        let target = core.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("veylo-player offscreen target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let padded_bytes_per_row = padded_bytes_per_row(width * 4);
        let readback = core.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("veylo-player offscreen readback"),
            size: u64::from(padded_bytes_per_row) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        if let Some(e) = scope.pop().await {
            return Err(render_err("offscreen pipeline", &e));
        }

        Ok(Self {
            core,
            adapter_info,
            width,
            height,
            target,
            readback,
            padded_bytes_per_row,
        })
    }

    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// How this renderer uploads P010 frames.
    pub fn p010_path(&self) -> P010Path {
        self.core.p010_path
    }

    /// See [`WgpuRenderer::set_hdr_peak_nits`].
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.core.hdr_peak_nits = nits;
    }

    /// See [`WgpuRenderer::set_settings`].
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.core.settings = settings.clamped();
    }

    /// Uniforms the next [`render`](Self::render) of the uploaded frame uses.
    pub fn params(&self, fit: FitMode) -> RenderParams {
        self.core.params((self.width, self.height), fit)
    }

    /// Uploads and draws `frame`, returning the target as tightly packed
    /// RGBA8 rows (`width * 4` bytes each), gamma-encoded as a window shows it.
    pub fn render(&mut self, frame: &VideoFrame, fit: FitMode) -> Result<Vec<u8>> {
        self.render_picture(fit, |core| core.upload_frame(frame))
    }

    /// [`Self::render`] of a decoder's picture, read where it lies.
    #[cfg(target_os = "macos")]
    pub fn render_imported(
        &mut self,
        frame: &crate::ZeroCopyFrame,
        fit: FitMode,
    ) -> Result<Vec<u8>> {
        self.render_picture(fit, |core| core.import_frame(frame))
    }

    fn render_picture(
        &mut self,
        fit: FitMode,
        take: impl FnOnce(&mut RenderCore) -> Result<()>,
    ) -> Result<Vec<u8>> {
        // A cheap handle, so the core can be borrowed mutably below.
        let device = self.core.device.clone();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let uploaded = take(&mut self.core);
        self.core.write_params((self.width, self.height), fit);

        let view = self
            .target
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("veylo-player offscreen frame"),
        });
        self.core.encode_pass(&mut encoder, &view);
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.core.queue.submit(Some(encoder.finish()));
        let validation = block_on(scope.pop());
        uploaded?;
        if let Some(e) = validation {
            return Err(render_err("offscreen render", &e));
        }

        let slice = self.readback.slice(..);
        let (tx, rx) = channel::bounded(1);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| render_err("offscreen readback", &e))?
            .map_err(|e| render_err("offscreen readback", &e))?;
        let row_bytes = (self.width * 4) as usize;
        let mut pixels = Vec::with_capacity(row_bytes * self.height as usize);
        {
            let mapped = slice
                .get_mapped_range()
                .map_err(|e| render_err("offscreen readback", &e))?;
            for row in mapped.chunks(self.padded_bytes_per_row as usize) {
                pixels.extend_from_slice(&row[..row_bytes]);
            }
        }
        self.readback.unmap();
        Ok(pixels)
    }
}

// ---------------------------------------------------------------------------
// Window and event loop
// ---------------------------------------------------------------------------

#[cfg(feature = "wgpu-window")]
struct PlayerApp {
    title: String,
    frame_rx: Receiver<VideoFrame>,
    /// Status lines shown after the title; `None` for [`run_window`].
    status_rx: Option<Receiver<String>>,
    cmd_tx: Sender<PlayerCommand>,
    renderer: Option<WgpuRenderer>,
    /// Latest received frame not yet uploaded.
    pending: Option<VideoFrame>,
    frames_closed: bool,
    /// Latest status line.
    status: String,
    status_closed: bool,
    fit: FitMode,
    error: Option<PlayerError>,
}

#[cfg(feature = "wgpu-window")]
impl PlayerApp {
    fn new(
        title: String,
        frame_rx: Receiver<VideoFrame>,
        status_rx: Option<Receiver<String>>,
        cmd_tx: Sender<PlayerCommand>,
    ) -> Self {
        Self {
            title,
            frame_rx,
            status_closed: status_rx.is_none(),
            status_rx,
            cmd_tx,
            renderer: None,
            pending: None,
            frames_closed: false,
            status: String::new(),
            fit: FitMode::default(),
            error: None,
        }
    }

    /// Keeps only the newest queued frame. Returns whether one arrived.
    fn drain_frames(&mut self) -> bool {
        let mut received = false;
        loop {
            match self.frame_rx.try_recv() {
                Ok(frame) => {
                    self.pending = Some(frame);
                    received = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.frames_closed {
                        log::debug!("render: frame channel closed");
                    }
                    self.frames_closed = true;
                    break;
                }
            }
        }
        received
    }

    /// Takes the newest status line and retitles the window if it changed.
    fn drain_status(&mut self) {
        let Some(status_rx) = &self.status_rx else {
            return;
        };
        let mut latest = None;
        loop {
            match status_rx.try_recv() {
                Ok(status) => latest = Some(status),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.status_closed = true;
                    break;
                }
            }
        }
        if let Some(status) = latest.filter(|s| *s != self.status) {
            self.status = status;
            if let Some(renderer) = &self.renderer {
                renderer
                    .window()
                    .set_title(&compose_window_title(&self.title, &self.status));
            }
        }
    }

    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        // The controller may already be gone; quitting goes ahead regardless.
        let _ = self.cmd_tx.send(PlayerCommand::Quit);
        event_loop.exit();
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: PlayerError) {
        log::error!("render: {error}");
        self.error.get_or_insert(error);
        self.quit(event_loop);
    }

    fn on_key(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let PhysicalKey::Code(code) = event.physical_key else {
            return;
        };
        let Some(command) = command_for_key(code, event.repeat) else {
            return;
        };
        match command {
            PlayerCommand::Quit => self.quit(event_loop),
            PlayerCommand::CycleFit => {
                self.fit = next_fit_mode(self.fit);
                if let Some(renderer) = &mut self.renderer {
                    renderer.set_fit(self.fit);
                    renderer.window().request_redraw();
                }
                let _ = self.cmd_tx.send(command);
            }
            _ => {
                let _ = self.cmd_tx.send(command);
            }
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        self.drain_frames();
        let Some(renderer) = &mut self.renderer else {
            return;
        };
        if let Some(frame) = self.pending.take() {
            if let Err(e) = renderer.upload_frame(&frame) {
                log::warn!("render: dropped frame at {:.3}s: {e}", frame.pts_secs);
            }
        }
        match renderer.render() {
            Ok(()) => {}
            Err(SurfaceFault::Reconfigure) => {
                renderer.reconfigure();
                renderer.window().request_redraw();
            }
            Err(SurfaceFault::Timeout) => {
                log::warn!("render: surface timeout, retrying");
                renderer.window().request_redraw();
            }
            // Hidden: the next redraw comes when it shows again.
            Err(SurfaceFault::Occluded) => {}
            Err(SurfaceFault::Validation) => {
                self.fail(
                    event_loop,
                    PlayerError::Render("the surface's frame was refused".into()),
                );
            }
        }
    }
}

#[cfg(feature = "wgpu-window")]
impl ApplicationHandler<Wake> for PlayerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title(compose_window_title(&self.title, &self.status))
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                self.fail(
                    event_loop,
                    PlayerError::Render(format!("create window: {e}")),
                );
                return;
            }
        };
        match WgpuRenderer::new(window, self.fit) {
            Ok(renderer) => {
                // Wayland maps the window on its first presented buffer.
                renderer.window().request_redraw();
                self.renderer = Some(renderer);
            }
            Err(e) => self.fail(event_loop, e),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => self.quit(event_loop),
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(size.width, size.height);
                    renderer.window().request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event_loop, &event),
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            _ => {}
        }
    }

    /// A frame or status line arrived (see [`forward_to_window`]).
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _wake: Wake) {
        if self.drain_frames() {
            if let Some(renderer) = &self.renderer {
                renderer.window().request_redraw();
            }
        }
        self.drain_status();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Woken by window events and by `user_event` when a frame or a
        // status line comes in: nothing to poll, paused or not.
        event_loop.set_control_flow(ControlFlow::Wait);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Release the surface before the window and display connection go.
        self.renderer = None;
    }
}

#[cfg(feature = "wgpu-window")]
fn run_app(
    title: String,
    frame_rx: Receiver<VideoFrame>,
    status_rx: Option<Receiver<String>>,
    cmd_tx: Sender<PlayerCommand>,
) -> Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event()
        .build()
        .map_err(|e| PlayerError::Render(format!("event loop: {e}")))?;
    let proxy = event_loop.create_proxy();
    let (frame_tx, window_frames) = channel::bounded(WINDOW_FRAME_QUEUE);
    let (status_tx, window_status) = channel::unbounded();
    let window_status = status_rx.is_some().then_some(window_status);
    std::thread::Builder::new()
        .name("veylo-window-feed".into())
        .spawn(move || forward_to_window(frame_rx, status_rx, frame_tx, status_tx, proxy))
        .map_err(|e| PlayerError::Render(format!("window feed thread: {e}")))?;
    let mut app = PlayerApp::new(title, window_frames, window_status, cmd_tx);
    event_loop
        .run_app(&mut app)
        .map_err(|e| PlayerError::Render(format!("event loop: {e}")))?;
    match app.error.take() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Opens a window titled `title` and shows the newest frame from `frame_rx`
/// until the user quits (Q, Escape or the close button), which also sends
/// [`PlayerCommand::Quit`] on `cmd_tx`. Must run on the main thread.
///
/// Keys: Space pause, Left/Right seek 5 s, F cycle fit mode, A next audio
/// track, S next subtitle track, V toggle subtitles, `[` / `]` speed.
#[cfg(feature = "wgpu-window")]
pub fn run_window(
    title: String,
    frame_rx: Receiver<VideoFrame>,
    cmd_tx: Sender<PlayerCommand>,
) -> Result<()> {
    run_app(title, frame_rx, None, cmd_tx)
}

/// [`run_window`] whose title also shows the newest line from `status_rx`
/// (e.g. `00:12 / 01:45 [HEVC Main10 HDR10] | "Subtitle line"`), composed by
/// [`compose_window_title`]. An empty line shows just `title`.
#[cfg(feature = "wgpu-window")]
pub fn run_window_with_status(
    title: String,
    frame_rx: Receiver<VideoFrame>,
    status_rx: Receiver<String>,
    cmd_tx: Sender<PlayerCommand>,
) -> Result<()> {
    run_app(title, frame_rx, Some(status_rx), cmd_tx)
}

/// f64 reference of the HDR colour science both shaders implement (tone
/// curves, gamut matrices, Oklab mapping), shared by the wgpu and EGL tests
/// (the EGL ones run on Linux only, so some helpers idle elsewhere without
/// `wgpu-window`).
#[cfg(test)]
#[cfg_attr(
    all(not(target_os = "linux"), not(feature = "wgpu-window")),
    allow(dead_code)
)]
pub(crate) mod hdr_reference {
    use super::gamut::{self, apply};

    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    /// Shader constants (both shaders).
    pub const SPLINE_KNEE_ALPHA: f64 = 3.6;
    pub const SPLINE_END_BETA: f64 = 1.2;
    pub const GAMUT_KNEE: f64 = 0.82;

    pub fn pq_to_nits(signal: f64) -> f64 {
        let p = signal.clamp(0.0, 1.0).powf(1.0 / M2);
        ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10000.0
    }

    pub fn nits_to_pq(nits: f64) -> f64 {
        let p = (nits / 10000.0).clamp(0.0, 1.0).powf(M1);
        ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
    }

    /// BT.2390 EETF in absolute PQ (`x`, `src`, `dst` are PQ signals).
    pub fn bt2390_pq(x: f64, src: f64, dst: f64) -> f64 {
        let e1 = (x / src).min(1.0);
        let max_lum = dst / src;
        let ks = (1.5 * max_lum - 0.5).max(0.0);
        if e1 <= ks || ks >= 1.0 {
            return e1 * src;
        }
        let t = (e1 - ks) / (1.0 - ks);
        let (t2, t3) = (t * t, t * t * t);
        ((2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum)
            * src
    }

    /// Knee of the spline (PQ) for a source peak `src` and target `dst`.
    pub fn spline_knee(src: f64, dst: f64) -> f64 {
        ((SPLINE_KNEE_ALPHA * dst - src) / (SPLINE_KNEE_ALPHA - 1.0)).max(0.0)
    }

    /// Mirror of `spline_pq` in the shaders.
    pub fn spline_pq(x: f64, src: f64, dst: f64) -> f64 {
        if src <= dst {
            return x;
        }
        let k = spline_knee(src, dst);
        if x <= k {
            return x;
        }
        let w = src - k;
        let t = ((x - k) / w).clamp(0.0, 1.0);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * k
            + (t3 - 2.0 * t2 + t) * w
            + (-2.0 * t3 + 3.0 * t2) * dst
            + (t3 - t2) * SPLINE_END_BETA * (dst - k)
    }

    /// Output luminance relative to `ref_white` (0..=1) of `y_in` nits for
    /// a source `peak`, through the spline or BT.2390.
    pub fn tone_luma(y_in: f64, peak: f64, ref_white: f64, spline: bool) -> f64 {
        let src = nits_to_pq(peak);
        let dst = nits_to_pq(ref_white);
        let x = nits_to_pq(y_in).min(src);
        let y = if spline {
            spline_pq(x, src, dst)
        } else {
            bt2390_pq(x, src, dst)
        };
        (pq_to_nits(y) / ref_white).min(1.0)
    }

    pub fn srgb_eotf(c: f64) -> f64 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    pub fn srgb_oetf(c: f64) -> f64 {
        if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    }

    fn lms_matrices(p3: bool) -> (&'static [[f64; 3]; 3], &'static [[f64; 3]; 3]) {
        if p3 {
            (&gamut::DISPLAY_P3_TO_LMS, &gamut::LMS_TO_DISPLAY_P3)
        } else {
            (&gamut::BT709_TO_LMS, &gamut::LMS_TO_BT709)
        }
    }

    /// Linear BT.709 (or Display P3 with `p3`) -> Oklab.
    pub fn oklab(rgb: [f64; 3], p3: bool) -> [f64; 3] {
        let lms = apply(lms_matrices(p3).0, rgb).map(f64::cbrt);
        apply(&gamut::LMS_TO_OKLAB, lms)
    }

    /// Oklab -> linear BT.709 (or Display P3 with `p3`).
    pub fn from_oklab(lab: [f64; 3], p3: bool) -> [f64; 3] {
        let l = apply(&gamut::OKLAB_TO_LMS, lab).map(|c| c * c * c);
        apply(lms_matrices(p3).1, l)
    }

    /// Oklab hue angle in degrees.
    pub fn hue_deg(lab: [f64; 3]) -> f64 {
        lab[2].atan2(lab[1]).to_degrees()
    }

    /// Smallest difference between two hue angles, in degrees.
    pub fn hue_diff(a: f64, b: f64) -> f64 {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d)
    }

    pub fn in_gamut(c: [f64; 3]) -> bool {
        c.iter().all(|v| (-1e-4..=1.0 + 1e-4).contains(v))
    }

    /// How far linear RGB is outside the [0, 1] cube (<= 0 inside).
    pub fn gamut_excess(c: [f64; 3]) -> f64 {
        let hi = c.iter().copied().fold(f64::MIN, f64::max);
        let lo = c.iter().copied().fold(f64::MAX, f64::min);
        (hi - 1.0).max(-lo)
    }

    /// Shader constants of the gamut-mapping fast path.
    pub const GAMUT_FAST_RATIO: f64 = 6.0;
    pub const GAMUT_FAST_SPREAD: f64 = 0.3;
    pub const GAMUT_FAST_MAX: f64 = 0.98;

    /// The shader's fast-path test: `rgb` certainly keeps its knee point
    /// inside the cube.
    pub fn gamut_fast_path(rgb: [f64; 3]) -> bool {
        let hi = rgb.iter().copied().fold(f64::MIN, f64::max);
        let lo = rgb.iter().copied().fold(f64::MAX, f64::min);
        hi + GAMUT_FAST_SPREAD * (hi - lo) <= GAMUT_FAST_MAX && hi <= GAMUT_FAST_RATIO * lo
    }
    const GAMUT_EPS: f64 = 1e-4;

    /// The colour of `rgb`'s Oklab lightness and hue at `s` times its
    /// chroma, through cube-root LMS (`l + s * (q - l)`).
    pub fn chroma_scaled(rgb: [f64; 3], s: f64, p3: bool) -> [f64; 3] {
        let q = apply(lms_matrices(p3).0, rgb).map(f64::cbrt);
        let l = apply(&gamut::LMS_TO_OKLAB, q)[0];
        apply(lms_matrices(p3).1, q.map(|v| (l + s * (v - l)).powi(3)))
    }

    /// Mirror of `gamut_map_oklab` in the shaders.
    pub fn gamut_map_oklab(rgb: [f64; 3], p3: bool) -> [f64; 3] {
        let clamp = |c: [f64; 3]| c.map(|v| v.clamp(0.0, 1.0));
        if gamut_fast_path(rgb) {
            return rgb;
        }
        let [l, a, b] = oklab(rgb, p3);
        if l <= 0.0 {
            return [0.0; 3];
        }
        let c = a.hypot(b);
        if c < 1e-6 {
            return clamp(rgb);
        }
        let e_knee = gamut_excess(chroma_scaled(rgb, 1.0 / GAMUT_KNEE, p3));
        if e_knee <= GAMUT_EPS {
            return clamp(rgb);
        }
        let s_max = gamut_scale_limit(rgb, p3).max(1e-6 / c);
        let mut d = 1.0 / s_max;
        if d > GAMUT_KNEE {
            d = GAMUT_KNEE + (1.0 - GAMUT_KNEE) * ((d - GAMUT_KNEE) / (1.0 - GAMUT_KNEE)).tanh();
        }
        clamp(chroma_scaled(rgb, d * s_max, p3))
    }

    /// The shader's chroma-limit search for a colour past the knee: the
    /// largest chroma scale (C_max / C) that stays in the cube, from 6
    /// bisection steps and one regula falsi step on the gamut excess.
    pub fn gamut_scale_limit(rgb: [f64; 3], p3: bool) -> f64 {
        let l = oklab(rgb, p3)[0];
        let e_knee = gamut_excess(chroma_scaled(rgb, 1.0 / GAMUT_KNEE, p3));
        let e_rgb = gamut_excess(rgb);
        let g = l * l * l;
        let (mut lo, mut hi, mut e_lo, mut e_hi) = if e_rgb <= GAMUT_EPS {
            (1.0, 1.0 / GAMUT_KNEE, e_rgb, e_knee)
        } else {
            (0.0, 1.0, (g - 1.0).max(-g), e_rgb)
        };
        for _ in 0..6 {
            let mid = 0.5 * (lo + hi);
            let e = gamut_excess(chroma_scaled(rgb, mid, p3));
            if e <= GAMUT_EPS {
                (lo, e_lo) = (mid, e);
            } else {
                (hi, e_hi) = (mid, e);
            }
        }
        let t = ((GAMUT_EPS - e_lo) / (e_hi - e_lo).max(1e-9)).clamp(0.0, 1.0);
        lo + (hi - lo) * t
    }

    /// The previous search, 9 plain bisection steps (for comparison).
    pub fn gamut_scale_limit_bisect9(rgb: [f64; 3], p3: bool) -> f64 {
        let (mut lo, mut hi) = if in_gamut(rgb) {
            (1.0, 1.0 / GAMUT_KNEE)
        } else {
            (0.0, 1.0)
        };
        for _ in 0..9 {
            let mid = 0.5 * (lo + hi);
            if in_gamut(chroma_scaled(rgb, mid, p3)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The chroma limit (as a scale of the colour's chroma) by bisection
    /// to machine precision: the reference the shader's search is
    /// measured against.
    pub fn gamut_scale_limit_reference(rgb: [f64; 3], p3: bool) -> f64 {
        let (mut lo, mut hi) = if in_gamut(rgb) {
            (1.0, 1.0 / GAMUT_KNEE)
        } else {
            (0.0, 1.0)
        };
        for _ in 0..60 {
            let mid = 0.5 * (lo + hi);
            if in_gamut(chroma_scaled(rgb, mid, p3)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The legacy desaturating clip toward luminance `y`.
    pub fn gamut_clip(rgb: [f64; 3], y: f64) -> [f64; 3] {
        let y = y.clamp(0.0, 1.0);
        let hi = rgb.iter().copied().fold(f64::MIN, f64::max);
        let lo = rgb.iter().copied().fold(f64::MAX, f64::min);
        let mut s: f64 = 1.0;
        if hi > 1.0 {
            s = s.min((1.0 - y) / (hi - y).max(1e-6));
        }
        if lo < 0.0 {
            s = s.min(y / (y - lo).max(1e-6));
        }
        let s = s.clamp(0.0, 1.0);
        rgb.map(|c| (y + (c - y) * s).clamp(0.0, 1.0))
    }

    /// Oklab hue (degrees) of sRGB-encoded output (0..=255 per channel),
    /// decoded to linear BT.709 or Display P3.
    pub fn output_hue(px: [f64; 3], p3: bool) -> f64 {
        hue_deg(oklab(px.map(|v| srgb_eotf(v / 255.0)), p3))
    }

    /// RGB -> XYZ matrix of primaries `xy` with D65 white, from the CIE
    /// 1931 chromaticities.
    pub fn rgb_to_xyz(xy: [(f64, f64); 3]) -> [[f64; 3]; 3] {
        let col = |(x, y): (f64, f64)| [x / y, 1.0, (1.0 - x - y) / y];
        let cols = xy.map(col);
        let p = [0, 1, 2].map(|r| [cols[0][r], cols[1][r], cols[2][r]]);
        let s = apply(&invert(&p), col((0.3127, 0.3290)));
        [0, 1, 2].map(|r| [0, 1, 2].map(|c| p[r][c] * s[c]))
    }

    pub fn invert(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
        let [[a, b, c], [d, e, f], [g, h, i]] = *m;
        let co = [e * i - f * h, -(d * i - f * g), d * h - e * g];
        let det = a * co[0] + b * co[1] + c * co[2];
        [
            [co[0], -(b * i - c * h), b * f - c * e],
            [co[1], a * i - c * g, -(a * f - c * d)],
            [co[2], -(a * h - b * g), a * e - b * d],
        ]
        .map(|row| row.map(|v| v / det))
    }

    pub fn multiply(a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
        [0, 1, 2].map(|r| [0, 1, 2].map(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
    }

    /// Dolby Vision Profile 5 IPT-PQ-c2 (normalised I, P, T: I in [0, 1],
    /// P and T centred on 0) -> linear BT.2020 nits.
    pub fn dv_ipt_to_bt2020_nits(ipt: [f64; 3]) -> [f64; 3] {
        let lms_pq = gamut::apply(&gamut::DV_IPT_TO_LMS, ipt).map(|v| v.clamp(0.0, 1.0));
        gamut::apply(&gamut::DV_LMS_TO_BT2020, lms_pq.map(pq_to_nits))
    }

    pub const PRIMARIES_BT709: [(f64, f64); 3] = [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)];
    pub const PRIMARIES_BT2020: [(f64, f64); 3] = [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046)];
    pub const PRIMARIES_P3: [(f64, f64); 3] = [(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)];
}

/// Pure tests of the HDR colour science (no GPU).
#[cfg(test)]
mod hdr_math_tests {
    use super::gamut::{self, apply};
    use super::hdr_reference as r;
    use super::*;

    #[test]
    fn spline_is_monotonic_c1_and_bounded() {
        for peak in [400.0, 1000.0, 4000.0, 10000.0] {
            for target in [80.0, 203.0, 400.0] {
                let (src, dst) = (r::nits_to_pq(peak), r::nits_to_pq(target));
                let n = 4000;
                let ys: Vec<f64> = (0..=n)
                    .map(|i| r::spline_pq(src * f64::from(i) / f64::from(n), src, dst))
                    .collect();
                assert!(
                    ys.windows(2).all(|w| w[1] > w[0] - 1e-12),
                    "{peak}/{target}: monotonic"
                );
                if src > dst {
                    // Strictly increasing: the Hermite stays inside the
                    // Fritsch-Carlson region.
                    assert!(
                        ys.windows(2).all(|w| w[1] > w[0]),
                        "{peak}/{target}: strict"
                    );
                    assert!(
                        (ys[n as usize] - dst).abs() < 1e-9,
                        "the peak lands on the target"
                    );
                    // C1 at the knee: slope 1 on both sides.
                    let k = r::spline_knee(src, dst);
                    let h = 1e-6;
                    let right = (r::spline_pq(k + h, src, dst) - r::spline_pq(k, src, dst)) / h;
                    assert!(
                        (right - 1.0).abs() < 1e-3,
                        "{peak}/{target}: slope {right} at knee"
                    );
                    // Gentle, non-zero slope at the peak.
                    let end = (dst - r::spline_pq(src - h, src, dst)) / h;
                    let secant = (dst - k) / (src - k);
                    assert!(
                        (end - r::SPLINE_END_BETA * secant).abs() < 1e-3 && end > 0.0,
                        "{peak}/{target}: end slope {end}"
                    );
                }
                assert!(ys.iter().all(|&y| y <= dst.max(src) + 1e-12));
                // Relative output never passes 1.0, even above the peak.
                for nits in [0.0, 1.0, 50.0, target, peak, peak * 2.0, 10000.0] {
                    let out = r::tone_luma(nits, peak, target, true);
                    assert!((0.0..=1.0).contains(&out), "{nits} nits -> {out}");
                }
            }
        }
    }

    #[test]
    fn spline_keeps_midtones_brighter_than_bt2390() {
        let (peak, white) = (4000.0, f64::from(SDR_REFERENCE_WHITE_NITS));
        // Midtones up to reference white: at least as bright everywhere.
        for nits in [10.0, 50.0, 100.0, 150.0, 203.0] {
            let spline = r::tone_luma(nits, peak, white, true);
            let eetf = r::tone_luma(nits, peak, white, false);
            eprintln!("{nits} nits: spline {spline:.4}, BT.2390 {eetf:.4}");
            assert!(spline >= eetf - 1e-9, "{nits} nits: {spline} vs {eetf}");
        }
        for nits in [100.0, 150.0, 203.0] {
            assert!(
                r::tone_luma(nits, peak, white, true)
                    > r::tone_luma(nits, peak, white, false) + 0.01,
                "{nits} nits is visibly brighter"
            );
        }
        // Highlights pay for it with a longer roll-off, still separated
        // and under white.
        let highs: Vec<f64> = [400.0, 1000.0, 2000.0, 3000.0]
            .iter()
            .map(|&n| r::tone_luma(n, peak, white, true))
            .collect();
        assert!(highs.windows(2).all(|w| w[1] > w[0] + 0.01), "{highs:?}");
        assert!(highs.iter().all(|&h| h < 1.0), "{highs:?}");
        // Shadows below the knee are passed 1:1.
        let dark = r::tone_luma(20.0, peak, white, true) * white;
        assert!((dark - 20.0).abs() < 1e-6, "20 nits -> {dark}");
        // The highlight roll-off reaches white at the peak, not before.
        assert!((r::tone_luma(peak, peak, white, true) - 1.0).abs() < 1e-9);
        assert!(r::tone_luma(2000.0, peak, white, true) < 1.0);
        assert_eq!(HdrToneMapMode::Spline.shader_mode(), 4);
        assert_eq!(HdrToneMapMode::default(), HdrToneMapMode::Bt2390);
    }

    #[test]
    fn gamut_matrices_are_exact_d65() {
        let xyz709 = r::rgb_to_xyz(r::PRIMARIES_BT709);
        let xyz2020 = r::rgb_to_xyz(r::PRIMARIES_BT2020);
        let xyz_p3 = r::rgb_to_xyz(r::PRIMARIES_P3);
        let derived = [
            (
                gamut::BT2020_TO_BT709,
                r::multiply(&r::invert(&xyz709), &xyz2020),
            ),
            (
                gamut::BT2020_TO_DISPLAY_P3,
                r::multiply(&r::invert(&xyz_p3), &xyz2020),
            ),
            (
                gamut::BT709_TO_DISPLAY_P3,
                r::multiply(&r::invert(&xyz_p3), &xyz709),
            ),
        ];
        for (i, (constant, exact)) in derived.iter().enumerate() {
            for row in 0..3 {
                for col in 0..3 {
                    assert!(
                        (constant[row][col] - exact[row][col]).abs() < 1e-9,
                        "matrix {i} [{row}][{col}]: {} vs {}",
                        constant[row][col],
                        exact[row][col]
                    );
                }
                let sum: f64 = constant[row].iter().sum();
                assert!(
                    (sum - 1.0).abs() < 1e-9,
                    "matrix {i} row {row} sums to {sum}"
                );
            }
            // D65 white stays (1, 1, 1).
            for c in apply(constant, [1.0; 3]) {
                assert!((c - 1.0).abs() < 1e-4, "matrix {i}: white -> {c}");
            }
        }
        for (i, w) in [xyz709[1], xyz_p3[1]].iter().enumerate() {
            let want = [gamut::LUMA_BT709, gamut::LUMA_DISPLAY_P3][i];
            for c in 0..3 {
                assert!((w[c] - want[c]).abs() < 1e-3, "luma {i}: {w:?}");
            }
        }
        // Oklab LMS matrices: white -> L = 1, a = b = 0 for both gamuts, and
        // the P3 pair is the BT.709 one through P3 -> BT.709.
        for p3 in [false, true] {
            let lab = r::oklab([1.0; 3], p3);
            assert!((lab[0] - 1.0).abs() < 1e-4 && lab[1].abs() < 1e-4 && lab[2].abs() < 1e-4);
            let back = r::from_oklab(lab, p3);
            assert!(back.iter().all(|c| (c - 1.0).abs() < 1e-6), "{back:?}");
        }
        let p3_to_709 = r::multiply(&r::invert(&xyz709), &xyz_p3);
        let close = |a: &[[f64; 3]; 3], b: &[[f64; 3]; 3]| {
            a.iter()
                .flatten()
                .zip(b.iter().flatten())
                .all(|(x, y)| (x - y).abs() < 1e-6)
        };
        let lms = r::multiply(&gamut::BT709_TO_LMS, &p3_to_709);
        assert!(close(&lms, &gamut::DISPLAY_P3_TO_LMS), "{lms:?}");
        let inv = r::invert(&gamut::DISPLAY_P3_TO_LMS);
        assert!(close(&inv, &gamut::LMS_TO_DISPLAY_P3), "{inv:?}");
        let inv = r::invert(&gamut::BT709_TO_LMS);
        assert!(close(&inv, &gamut::LMS_TO_BT709), "{inv:?}");
    }

    #[test]
    fn display_p3_keeps_colour_bt709_has_to_give_up() {
        // The P3 primaries, as BT.2020 light: exactly representable on a P3
        // surface, out of gamut for BT.709.
        let p3_to_2020 = r::invert(&gamut::BT2020_TO_DISPLAY_P3);
        for (name, p3) in [("red", [1.0, 0.0, 0.0]), ("green", [0.0, 1.0, 0.0])] {
            let src = apply(&p3_to_2020, p3);
            let on_p3 = apply(&gamut::BT2020_TO_DISPLAY_P3, src);
            assert!(
                on_p3.iter().zip(p3).all(|(a, b)| (a - b).abs() < 1e-6),
                "{name}: {on_p3:?}"
            );
            let on_709 = apply(&gamut::BT2020_TO_BT709, src);
            assert!(!r::in_gamut(on_709), "{name} leaves BT.709: {on_709:?}");
            let mapped_709 = r::gamut_map_oklab(on_709, false);
            let mapped_p3 = r::gamut_map_oklab(on_p3, true);
            // Compare chroma in one space (Oklab of the XYZ-equal colour):
            // P3 output keeps far more of it.
            let c = |lab: [f64; 3]| lab[1].hypot(lab[2]);
            let c709 = c(r::oklab(mapped_709, false));
            let cp3 = c(r::oklab(mapped_p3, true));
            eprintln!("{name}: chroma BT.709 {c709:.3}, P3 {cp3:.3}");
            assert!(cp3 > c709 * 1.1, "{name}: P3 {cp3} vs BT.709 {c709}");
        }
        // BT.709 colour sits inside P3: never out of gamut, never stretched.
        for c in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0],
        ] {
            let p3 = apply(&gamut::BT709_TO_DISPLAY_P3, c);
            assert!(r::in_gamut(p3), "{c:?} -> {p3:?}");
            let same = r::hue_diff(
                r::hue_deg(r::oklab(c, false)),
                r::hue_deg(r::oklab(p3, true)),
            );
            assert!(same < 0.01, "{c:?}: same colour, hue moved {same}");
        }
        assert_eq!(OutputGamut::default(), OutputGamut::Bt709);
        assert_eq!(OutputGamut::DisplayP3.shader_mode(), 1);
    }

    #[test]
    fn oklab_gamut_mapping_keeps_hue_and_lightness() {
        let colours = [
            ("red", [1.0, 0.0, 0.0]),
            ("green", [0.0, 1.0, 0.0]),
            ("blue", [0.0, 0.0, 1.0]),
            ("orange", [1.0, 0.5, 0.0]),
            ("cyan", [0.0, 1.0, 1.0]),
            ("magenta", [1.0, 0.0, 1.0]),
        ];
        for p3 in [false, true] {
            let to_target = if p3 {
                gamut::BT2020_TO_DISPLAY_P3
            } else {
                gamut::BT2020_TO_BT709
            };
            for (name, c2020) in colours {
                for scale in [0.1, 0.4, 0.8] {
                    let lin = apply(&to_target, c2020.map(|c| c * scale));
                    let want = r::oklab(lin, p3);
                    let mapped = r::gamut_map_oklab(lin, p3);
                    assert!(r::in_gamut(mapped), "{name} {scale}: {mapped:?}");
                    let got = r::oklab(mapped, p3);
                    let dh = r::hue_diff(r::hue_deg(got), r::hue_deg(want));
                    let w = if p3 {
                        gamut::LUMA_DISPLAY_P3
                    } else {
                        gamut::LUMA_BT709
                    };
                    let clip = r::gamut_clip(lin, w[0] * lin[0] + w[1] * lin[1] + w[2] * lin[2]);
                    let clip_dh = r::hue_diff(r::hue_deg(r::oklab(clip, p3)), r::hue_deg(want));
                    eprintln!(
                        "{} {name} x{scale}: hue error {dh:.3} deg (clip {clip_dh:.2}), L {:.4} -> {:.4}",
                        if p3 { "P3" } else { "709" },
                        want[0],
                        got[0]
                    );
                    assert!(dh < 3.0, "{name} x{scale}: hue moved {dh} deg");
                    if want[0] < 1.0 {
                        assert!((got[0] - want[0]).abs() < 0.01, "{name}: lightness kept");
                    }
                }
            }
        }
        // In-gamut colour well inside the knee is untouched; the edge of
        // the gamut is pulled in smoothly (monotonic chroma).
        let soft = [0.4, 0.3, 0.2];
        assert_eq!(r::gamut_map_oklab(soft, false), soft);
        for (l, hue) in [(0.6, 30.0f64), (0.45, 265.0), (0.8, 140.0)] {
            let (sin, cos) = hue.to_radians().sin_cos();
            let mut last = 0.0;
            for i in 1..=60 {
                let c = f64::from(i) * 0.008;
                let lin = r::from_oklab([l, c * cos, c * sin], false);
                let got = r::oklab(r::gamut_map_oklab(lin, false), false);
                let chroma = got[1].hypot(got[2]);
                assert!(
                    chroma >= last - 2e-3 && chroma <= c + 1e-3,
                    "L {l} h {hue}: chroma {c} -> {chroma} after {last}"
                );
                assert!((got[0] - l).abs() < 5e-3, "L {l} kept: {}", got[0]);
                last = chroma;
            }
        }
    }

    /// Deterministic uniform samples in [0, 1) (xorshift).
    fn unit_samples(seed: u64) -> impl FnMut() -> f64 {
        let mut x = seed;
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn gamut_fast_path_only_skips_colour_the_mapping_keeps() {
        // Every colour of the fast-path region keeps its knee point (chroma
        // / GAMUT_KNEE) inside the cube with margin, so the full mapping
        // would return it unchanged too.
        let mut next = unit_samples(0x9E37_79B9_7F4A_7C15);
        let mut worst = (f64::MAX, f64::MIN);
        for p3 in [false, true] {
            let mut check = |rgb: [f64; 3]| {
                let knee = r::chroma_scaled(rgb, 1.0 / r::GAMUT_KNEE, p3);
                let hi = rgb.iter().copied().fold(0.0, f64::max);
                let lo = knee.iter().copied().fold(f64::MAX, f64::min) / hi.max(1e-12);
                let top = knee.iter().copied().fold(f64::MIN, f64::max);
                worst = (worst.0.min(lo), worst.1.max(top));
                assert!(r::in_gamut(knee), "{rgb:?} (P3 {p3}): knee {knee:?}");
            };
            // The brightest colour of the region for a smallest / largest
            // ratio `u` (the colour scales linearly with the bound).
            let brightest = |u: f64| r::GAMUT_FAST_MAX / (1.0 + r::GAMUT_FAST_SPREAD * (1.0 - u));
            // Edges of the region at its brightest...
            let u_min = 1.0 / r::GAMUT_FAST_RATIO + 1e-12;
            for i in 0..=64 {
                for j in 0..=64 {
                    let a = u_min + (1.0 - u_min) * f64::from(i) / 64.0;
                    let b = u_min + (1.0 - u_min) * f64::from(j) / 64.0;
                    let hi = brightest(a.min(b));
                    for rgb in [[1.0, a, b], [a, 1.0, b], [a, b, 1.0]] {
                        let rgb = rgb.map(|v| v * hi);
                        assert!(r::gamut_fast_path(rgb.map(|v| v * (1.0 - 1e-9))), "{rgb:?}");
                        check(rgb);
                    }
                }
            }
            // ...and inside it.
            for _ in 0..200_000 {
                let (a, b) = (
                    u_min + (1.0 - u_min) * next(),
                    u_min + (1.0 - u_min) * next(),
                );
                let hi = brightest(a.min(b)) * next();
                let mut rgb = [hi, a * hi, b * hi];
                rgb.rotate_left((next() * 3.0) as usize);
                assert!(r::gamut_fast_path(rgb), "{rgb:?}");
                check(rgb);
                assert_eq!(r::gamut_map_oklab(rgb, p3), rgb);
            }
        }
        eprintln!(
            "fast path: knee channels within [{:.4} * max, {:.4}]",
            worst.0, worst.1
        );
        assert!(worst.0 > 0.03 && worst.1 < 0.99, "{worst:?}");
        // Out of the region: saturated, too bright, or negative.
        for rgb in [[0.5, 0.05, 0.05], [0.99, 0.98, 0.97], [0.5, 0.4, -0.01]] {
            assert!(!r::gamut_fast_path(rgb), "{rgb:?}");
        }
    }

    #[test]
    fn gamut_search_is_more_accurate_than_nine_bisection_steps() {
        let mut next = unit_samples(0xD1B5_4A32_D192_ED03);
        let (mut n, mut err_new, mut err_old, mut max_new) = (0, 0.0, 0.0, 0.0f64);
        let (mut out_new, mut out_old) = (0.0, 0.0);
        let enc = |c: [f64; 3]| c.map(|v| r::srgb_oetf(v) * 255.0);
        for p3 in [false, true] {
            let to_target = if p3 {
                gamut::BT2020_TO_DISPLAY_P3
            } else {
                gamut::BT2020_TO_BT709
            };
            for _ in 0..20_000 {
                let scale = [0.2, 0.5, 1.0, 1.3][(next() * 4.0) as usize];
                let src = [next(), next(), next()].map(|v| v * v * scale);
                let rgb = apply(&to_target, src);
                let lab = r::oklab(rgb, p3);
                if lab[0] <= 0.0 || lab[0] >= 1.0 || lab[1].hypot(lab[2]) < 1e-6 {
                    continue;
                }
                if r::in_gamut(r::chroma_scaled(rgb, 1.0 / r::GAMUT_KNEE, p3)) {
                    continue;
                }
                let want = r::gamut_scale_limit_reference(rgb, p3);
                let new = r::gamut_scale_limit(rgb, p3);
                let old = r::gamut_scale_limit_bisect9(rgb, p3);
                let e = (new - want).abs() / want;
                err_new += e;
                max_new = max_new.max(e);
                err_old += (old - want).abs() / want;
                // Output difference in sRGB codes against the exact limit.
                let shown = |s_max: f64| {
                    let s_max = s_max.max(1e-9);
                    let mut d = 1.0 / s_max;
                    if d > r::GAMUT_KNEE {
                        d = r::GAMUT_KNEE
                            + (1.0 - r::GAMUT_KNEE)
                                * ((d - r::GAMUT_KNEE) / (1.0 - r::GAMUT_KNEE)).tanh();
                    }
                    enc(r::chroma_scaled(rgb, d * s_max, p3).map(|v| v.clamp(0.0, 1.0)))
                };
                let exact = shown(want);
                let diff = |got: [f64; 3]| {
                    (0..3)
                        .map(|i| (got[i] - exact[i]).abs())
                        .fold(0.0, f64::max)
                };
                out_new += diff(shown(new));
                out_old += diff(shown(old));
                n += 1;
            }
        }
        let n_f = f64::from(n);
        eprintln!(
            "{n} colours past the knee: C_max error 6 steps + regula falsi {:.2e} (max {max_new:.2e}), 9 bisection steps {:.2e}; mean output error {:.4} vs {:.4} sRGB codes",
            err_new / n_f,
            err_old / n_f,
            out_new / n_f,
            out_old / n_f
        );
        assert!(n > 5_000, "{n}");
        assert!(err_new * 10.0 < err_old, "{err_new} vs {err_old}");
        assert!(out_new / n_f < 0.05, "{}", out_new / n_f);
        assert!(out_new < out_old);
    }

    #[test]
    fn peak_tracker_snaps_on_cuts_and_smooths_otherwise() {
        let frame = |peak_nits: f64, avg_nits: f64| FrameLuminance {
            peak_pq: r::nits_to_pq(peak_nits) as f32,
            avg_pq: r::nits_to_pq(avg_nits) as f32,
        };
        let mut t = PeakTracker::default();
        assert_eq!(t.smoothed_nits(), None);
        // The first frame snaps.
        let p = t.update(frame(1000.0, 100.0));
        assert!((p - 1000.0).abs() < 1.0, "{p}");
        // A similar frame: rises 20 % of the way (in PQ).
        let p1 = t.update(frame(1300.0, 105.0));
        assert!(p1 > 1000.0 && p1 < 1100.0, "{p1}");
        let p2 = t.update(frame(1300.0, 105.0));
        assert!(p2 > p1 && p2 < 1300.0, "{p2}");
        // Falling is slower than rising.
        let mut down = PeakTracker::default();
        down.update(frame(1300.0, 100.0));
        let fall = 1300.0 - down.update(frame(1000.0, 100.0));
        let mut up = PeakTracker::default();
        up.update(frame(1000.0, 100.0));
        let rise = up.update(frame(1300.0, 100.0)) - 1000.0;
        assert!(fall > 0.0 && fall < rise, "fall {fall} vs rise {rise}");
        // A peak more than twice as bright snaps.
        let p = t.update(frame(4000.0, 110.0));
        assert!((p - 4000.0).abs() < 4.0, "{p}");
        // A jump of the mean brightness snaps down too.
        let p = t.update(frame(250.0, 20.0));
        assert!((p - 250.0).abs() < 1.0, "{p}");
        t.reset();
        assert_eq!(t.smoothed_nits(), None);
        // Effective source peak: headroom floor, metadata ceiling.
        assert_eq!(dynamic_source_peak(50.0, 203.0, 10000.0), 203.0 * 1.15);
        assert_eq!(dynamic_source_peak(4000.0, 203.0, 1000.0), 1000.0);
        assert_eq!(dynamic_source_peak(800.0, 203.0, 10000.0), 800.0);
        assert_eq!(dynamic_source_peak(800.0, 203.0, 150.0), 203.0);
    }

    #[test]
    fn frame_luminance_reads_the_grid() {
        assert_eq!(FrameLuminance::from_rgba8(&[]), None);
        assert_eq!(FrameLuminance::from_rgba8(&[1, 2, 3]), None);
        // 10 tiles: maxima 10..=100, means 0.5 exactly (R = 127, B = 127.5).
        let mut texels = Vec::new();
        for i in 1..=10u8 {
            texels.extend([127, i * 10, 128, 255]);
        }
        let f = FrameLuminance::from_rgba8(&texels).unwrap();
        // The two brightest tiles are outliers: the third is the peak.
        assert!((f.peak_pq - 80.0 / 255.0).abs() < 1e-6, "{f:?}");
        let mean = (127.0 + 128.0 / 255.0) / 255.0;
        assert!((f.avg_pq - mean).abs() < 1e-6, "{f:?}");
        // A single tile is its own peak.
        let one = FrameLuminance::from_rgba8(&[0, 200, 0, 255]).unwrap();
        assert!((one.peak_pq - 200.0 / 255.0).abs() < 1e-6);
        assert!((pq_signal_to_nits(1.0) - 10000.0).abs() < 0.5);
        assert!((pq_signal_to_nits(r::nits_to_pq(1000.0) as f32) - 1000.0).abs() < 0.5);
    }

    #[test]
    fn new_settings_default_and_clamp() {
        let d = VideoRenderSettings::default();
        assert_eq!(d.output_gamut, OutputGamut::Bt709);
        assert!(d.dynamic_peak && d.perceptual_gamut);
        assert_eq!(d.contrast_recovery, 0.3);
        assert_eq!(d.clamped(), d);
        let s = VideoRenderSettings {
            contrast_recovery: f32::INFINITY,
            ..d
        };
        assert_eq!(s.clamped().contrast_recovery, 0.3);
        let s = VideoRenderSettings {
            contrast_recovery: 2.0,
            output_gamut: OutputGamut::DisplayP3,
            perceptual_gamut: false,
            ..d
        }
        .clamped();
        assert_eq!(s.contrast_recovery, 1.0);
        assert_eq!(s.output_gamut, OutputGamut::DisplayP3);
        assert!(!s.perceptual_gamut);
        let p = RenderParams::default().with_settings(&s);
        assert_eq!((p.output_gamut, p.perceptual_gamut), (1, 0));
        let p = RenderParams::default().with_settings(&d);
        assert_eq!((p.output_gamut, p.perceptual_gamut), (0, 1));
        assert_eq!(std::mem::size_of::<RenderParams>(), 112);
    }

    /// The two PQ signals of the tone curve follow the peak and the white
    /// whatever sets them, and a renderer without a graphics chip gets none
    /// of the heavy passes.
    #[test]
    fn tone_signals_and_light_settings() {
        let pq = |nits: f64| r::nits_to_pq(nits) as f32;
        let s = VideoRenderSettings {
            hdr_target_nits: 250.0,
            sharpness: 0.4,
            deband: 0.2,
            ..VideoRenderSettings::default()
        };
        let p = RenderParams::default()
            .with_transfer(TransferFunction::Pq)
            .with_peak_nits(1000.0)
            .with_settings(&s);
        assert!((p.tone_src_pq - pq(1000.0)).abs() < 1e-6);
        assert!((p.tone_dst_pq - pq(250.0)).abs() < 1e-6);
        // An HDR display of 600 nits instead of the SDR white.
        let hdr = p.with_tone_target(600.0);
        assert_eq!((hdr.ref_white_nits, hdr.peak_nits), (600.0, 1000.0));
        assert!((hdr.tone_dst_pq - pq(600.0)).abs() < 1e-6);
        assert_eq!(hdr.tone_src_pq, p.tone_src_pq);
        // A peak under the white counts as the white.
        let p = p.with_peak_nits(120.0);
        assert_eq!(p.tone_src_pq, p.tone_dst_pq);
        let p = RenderParams::default().with_settings(&s.without_heavy_passes());
        assert_eq!((p.perceptual_gamut, p.high_quality), (0, 0));
        assert_eq!(s.without_heavy_passes().hdr_target_nits, 250.0);
        // One step of 8 and 10 bits; none on a float target.
        assert_eq!(RenderParams::default().dither_lsb, 1.0 / 255.0);
        assert_eq!(p.with_target_depth(10).dither_lsb, 1.0 / 1023.0);
        assert_eq!(p.with_target_depth(16).dither_lsb, 0.0);
    }

    /// The dither the shaders draw with: a level between two steps comes out
    /// as itself on average, and never more than a step away.
    #[test]
    fn dither_keeps_the_average_level() {
        let ign = |x: f32, y: f32| {
            let f = (x * 0.067_110_56 + y * 0.005_837_15).fract();
            (52.982_918 * f).fract()
        };
        for (first_x, first_y) in [(0, 0), (1920, 1080), (3584, 1904)] {
            for level in [0.0f32, 0.1, 0.25, 0.4, 0.5, 0.7, 0.93] {
                let mut sum = 0.0;
                for y in 0..256 {
                    for x in 0..256 {
                        let at = |v: i32, first: i32| (v + first) as f32 + 0.5;
                        let u = 2.0 * ign(at(x, first_x), at(y, first_y)) - 1.0;
                        let d = u.signum() * (1.0 - (1.0 - u.abs()).max(0.0).sqrt());
                        assert!(d.abs() <= 1.0);
                        sum += f64::from((100.0 + level + d).round());
                    }
                }
                let mean = sum / 65536.0 - 100.0;
                assert!(
                    (mean - f64::from(level)).abs() < 0.03,
                    "{level} comes out as {mean} at {first_x}, {first_y}"
                );
            }
        }
    }

    /// `tanh` of a large number is infinity over infinity for the compilers
    /// of Metal and Direct3D: only the guarded helper may call it, and every
    /// colour is scrubbed of NaN.
    #[test]
    fn every_shader_guards_tanh_and_scrubs_nan() {
        for (name, src) in [
            ("shader.wgsl", include_str!("shader.wgsl")),
            ("d3d11.rs", include_str!("d3d11.rs")),
        ] {
            let bare = src
                .lines()
                .map(|l| l.split("//").next().unwrap_or(""))
                .filter(|l| l.contains("tanh(") && !l.contains("stanh("))
                .collect::<Vec<_>>();
            assert_eq!(bare.len(), 1, "{name}: {bare:?}");
            assert!(bare[0].contains("clamp(x, -10.0, 10.0)"), "{name}");
            assert!(src.contains("finite01(picture_adjust(to_display(rgb)))"));
            assert!(src.contains("& 0x7fffffffu) > 0x7f800000u"));
        }
    }

    #[test]
    fn dolby_vision_ipt_matrices_keep_grey_and_white() {
        // I with P = T = 0 is the neutral L'M'S' (I, I, I).
        for row in gamut::DV_IPT_TO_LMS {
            assert_eq!(row[0], 1.0);
        }
        // LMS (x, x, x) -> BT.2020 (x, x, x): every row sums to 1.
        for row in gamut::DV_LMS_TO_BT2020 {
            assert!((row.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{row:?}");
        }
        // It is the inverse of BT.2020 -> HPE LMS with 2% crosstalk,
        // normalised to D65: what the RPUs of Profile 5 state (their
        // `rgb_to_lms` is the inverse of the crosstalk, in 16384ths).
        let hpe = [
            [0.40024, 0.70760, -0.08081],
            [-0.22630, 1.16532, 0.04570],
            [0.0, 0.0, 0.91822],
        ];
        let crosstalk = [[0.96, 0.02, 0.02], [0.02, 0.96, 0.02], [0.02, 0.02, 0.96]];
        let rpu = [
            [17081.0, -349.0, -349.0],
            [-349.0, 17081.0, -349.0],
            [-349.0, -349.0, 17081.0],
        ]
        .map(|row| row.map(|v: f64| v / 16384.0));
        for (i, row) in r::multiply(&crosstalk, &rpu).iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-4);
            }
        }
        let raw = r::multiply(
            &r::multiply(&crosstalk, &hpe),
            &r::rgb_to_xyz(r::PRIMARIES_BT2020),
        );
        let rgb2lms = raw.map(|row| {
            let sum: f64 = row.iter().sum();
            row.map(|v| v / sum)
        });
        let back = r::multiply(&gamut::DV_LMS_TO_BT2020, &rgb2lms);
        for (i, row) in back.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((v - want).abs() < 1e-8, "{back:?}");
            }
        }
        // And the IPT matrix is the inverse of Ebner & Fairchild's.
        let lms2ipt = [
            [0.4, 0.4, 0.2],
            [4.455, -4.851, 0.396],
            [0.8056, 0.3572, -1.1628],
        ];
        let id = r::multiply(&lms2ipt, &gamut::DV_IPT_TO_LMS);
        for (i, row) in id.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-9, "{id:?}");
            }
        }
    }

    #[test]
    fn dolby_vision_ipt_greys_are_neutral_and_hues_hold() {
        // Neutral I decodes to the BT.2020 grey of the same PQ signal: the
        // same light an HDR10 grey of that code carries.
        for k in 1..=9 {
            let i = f64::from(k) / 10.0;
            let rgb = r::dv_ipt_to_bt2020_nits([i, 0.0, 0.0]);
            let want = r::pq_to_nits(i);
            for c in rgb {
                assert!(
                    (c - want).abs() <= want * 1e-9,
                    "I = {i}: {rgb:?} vs {want}"
                );
            }
        }
        // Chroma: +P is red (L over M), -P green-cyan, +T yellow (S down),
        // -T blue (S up). Hue angles in Oklab of the linear BT.709 colour.
        let hue = |p: f64, t: f64| {
            let nits = r::dv_ipt_to_bt2020_nits([0.5, p, t]);
            let lin = apply(&gamut::BT2020_TO_BT709, nits).map(|v| v / 100.0);
            (lin, r::hue_deg(r::oklab(lin, false)))
        };
        let (red, h_red) = hue(0.1, 0.0);
        assert!(red[0] > red[1] && red[0] > red[2], "+P is red: {red:?}");
        let (cyan, h_cyan) = hue(-0.1, 0.0);
        assert!(
            cyan[0] < cyan[1] && cyan[0] < cyan[2],
            "-P has no red: {cyan:?}"
        );
        let (yellow, h_yellow) = hue(0.0, 0.1);
        assert!(
            yellow[2] < yellow[0] && yellow[2] < yellow[1],
            "+T is yellow: {yellow:?}"
        );
        let (blue, h_blue) = hue(0.0, -0.1);
        assert!(
            blue[2] > blue[0] && blue[2] > blue[1],
            "-T is blue: {blue:?}"
        );
        eprintln!("DV hues: +P {h_red:.0}, -P {h_cyan:.0}, +T {h_yellow:.0}, -T {h_blue:.0}");
        // Opposite chroma lands on (roughly) opposite hues, not on a
        // purple / green axis.
        assert!(r::hue_diff(h_red, h_cyan) > 150.0);
        assert!(r::hue_diff(h_yellow, h_blue) > 150.0);
    }

    #[cfg(not(windows))]
    #[test]
    fn chroma_locations_shift_the_lookup_from_the_centred_position() {
        use crate::ChromaLocation as C;
        // Picture position -> chroma texel: type 0 (left) a quarter texel
        // right, top-left also a quarter down, centre none.
        assert_eq!(C::Left.texel_shift(), (0.25, 0.0));
        assert_eq!(C::Center.texel_shift(), (0.0, 0.0));
        assert_eq!(C::TopLeft.texel_shift(), (0.25, 0.25));
        assert_eq!(C::Top.texel_shift(), (0.0, 0.25));
        assert_eq!(C::BottomLeft.texel_shift(), (0.25, -0.25));
        assert_eq!(C::Bottom.texel_shift(), (0.0, -0.25));
        for code in 0..6 {
            assert_eq!(C::from_h273(code).h273(), code);
        }
        assert_eq!(C::from_h273(9), C::Left);
        assert_eq!(
            (C::from_av1(0), C::from_av1(1), C::from_av1(2)),
            (C::Left, C::Left, C::TopLeft)
        );
        let p = RenderParams::default();
        assert_eq!((p.chroma_shift_x, p.chroma_shift_y), (0.25, 0.0));
        let p = p.with_chroma_location(C::TopLeft);
        assert_eq!((p.chroma_shift_x, p.chroma_shift_y), (0.25, 0.25));
    }

    /// The three shaders read the Dolby Vision reshaping in the layout
    /// [`crate::DoviReshape::gpu_data`] packs it in.
    #[cfg(not(windows))]
    #[test]
    fn shaders_carry_the_dolby_vision_reshaping_layout() {
        use crate::bitstream::dovi_rpu::{DOVI_COMP_VEC4S, DOVI_GPU_VEC4S, MAX_PIECES};
        let d3d11 = include_str!("d3d11.rs");
        let start = d3d11.find("const HLSL: &str = r#\"").expect("HLSL source");
        let hlsl = &d3d11[start..];
        let hlsl = &hlsl[..hlsl.find("\"#;").expect("end of the HLSL source")];
        assert_eq!(DOVI_GPU_VEC4S, 1 + 3 * DOVI_COMP_VEC4S);
        for (name, src, needles) in [
            (
                "WGSL",
                SHADER_SOURCE,
                [
                    format!("data: array<vec4<f32>, {DOVI_GPU_VEC4S}>"),
                    format!("const DOVI_COMP_VEC4S: u32 = {DOVI_COMP_VEC4S}u;"),
                    format!("const DOVI_MAX_PIECES: u32 = {MAX_PIECES}u;"),
                ],
            ),
            (
                "GLSL",
                dmabuf_egl::FRAGMENT_BODY,
                [
                    format!("const int DOVI_VEC4S = {DOVI_GPU_VEC4S};"),
                    format!("const int DOVI_COMP_VEC4S = {DOVI_COMP_VEC4S};"),
                    format!("const int DOVI_MAX_PIECES = {MAX_PIECES};"),
                ],
            ),
            (
                "HLSL",
                hlsl,
                [
                    format!("float4 u_dovi_data[{DOVI_GPU_VEC4S}];"),
                    format!("static const int DOVI_COMP_VEC4S = {DOVI_COMP_VEC4S};"),
                    format!("static const int DOVI_MAX_PIECES = {MAX_PIECES};"),
                ],
            ),
        ] {
            for needle in needles {
                assert!(src.contains(&needle), "{name} lacks `{needle}`");
            }
        }
    }

    // The GLSL lives in dmabuf_egl.rs, which Windows does not build; Linux CI
    // checks all three sources.
    #[cfg(not(windows))]
    #[test]
    fn shaders_carry_the_reference_constants() {
        // The HLSL lives in the Windows-only d3d11.rs: read it from source
        // so every platform checks it.
        let d3d11 = include_str!("d3d11.rs");
        let start = d3d11.find("const HLSL: &str = r#\"").expect("HLSL source");
        let hlsl = &d3d11[start..];
        let hlsl = &hlsl[..hlsl.find("\"#;").expect("end of the HLSL source")];
        for (name, src) in [
            ("WGSL", SHADER_SOURCE),
            ("GLSL", dmabuf_egl::FRAGMENT_BODY),
            ("HLSL", hlsl),
        ] {
            for m in [
                gamut::BT2020_TO_BT709,
                gamut::BT2020_TO_DISPLAY_P3,
                gamut::BT709_TO_DISPLAY_P3,
                gamut::BT709_TO_LMS,
                gamut::DISPLAY_P3_TO_LMS,
                gamut::LMS_TO_BT709,
                gamut::LMS_TO_DISPLAY_P3,
                gamut::LMS_TO_OKLAB,
                gamut::DV_IPT_TO_LMS,
                gamut::DV_LMS_TO_BT2020,
            ] {
                for v in m.iter().flatten().filter(|v| **v != 0.0 && **v != 1.0) {
                    // Ten decimals, or seven (the BT.2087 matrix).
                    let found = [format!("{v:.10}"), format!("{v:.7}")]
                        .iter()
                        .any(|t| src.contains(t.trim_end_matches('0')));
                    assert!(found, "{name} lacks {v}");
                }
            }
            for c in [
                "SPLINE_KNEE_ALPHA",
                "SPLINE_END_BETA",
                "GAMUT_KNEE",
                "CS_DV_IPT",
            ] {
                assert!(src.contains(c), "{name} lacks {c}");
            }
            assert!(src.contains(&format!("{:.1}", r::SPLINE_KNEE_ALPHA)));
            assert!(src.contains(&format!("{:.1}", r::SPLINE_END_BETA)));
            assert!(src.contains(&format!("{:.2}", r::GAMUT_KNEE)));
        }
    }
}

#[cfg(all(test, feature = "wgpu-window"))]
mod tests {
    use super::*;

    const EPS: f32 = 1e-5;

    fn approx(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < EPS)
    }

    /// Mirror of `ycbcr_to_rgb` in `shader.wgsl`, for 8-bit codes.
    fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8, color_space: ColorSpace) -> [f32; 3] {
        let y = (f32::from(y) - 16.0) / 219.0;
        let cb = (f32::from(cb) - 128.0) / 224.0;
        let cr = (f32::from(cr) - 128.0) / 224.0;
        let rgb = match color_space {
            ColorSpace::Bt601 => [
                y + 1.402 * cr,
                y - 0.344136 * cb - 0.714136 * cr,
                y + 1.772 * cb,
            ],
            ColorSpace::Bt2020 => [
                y + 1.4746 * cr,
                y - 0.164553 * cb - 0.571353 * cr,
                y + 1.8814 * cb,
            ],
            ColorSpace::Bt709 => [
                y + 1.5748 * cr,
                y - 0.187324 * cb - 0.468124 * cr,
                y + 1.8556 * cb,
            ],
            ColorSpace::DolbyVisionIpt => unreachable!("IPT-PQ-c2 is not Y'CbCr"),
        };
        rgb.map(|c| c.clamp(0.0, 1.0))
    }

    fn plane_px(frame: &VideoFrame, x: u32, y: u32) -> [f32; 3] {
        let luma = frame.y_plane[(y * frame.y_stride + x) as usize];
        let ci = ((y / 2) * frame.uv_stride + (x / 2) * 2) as usize;
        ycbcr_to_rgb(
            luma,
            frame.uv_plane[ci],
            frame.uv_plane[ci + 1],
            frame.color_space,
        )
    }

    #[test]
    fn test_frame_geometry() {
        for (w, h) in [(1920, 1080), (1280, 720), (641, 361), (2, 2), (1, 1)] {
            let frame = generate_test_nv12_frame(w, h, 7);
            assert_eq!((frame.width, frame.height), (w, h));
            assert_eq!(frame.format, PixelFormat::Nv12);
            assert_eq!(frame.color_space, ColorSpace::Bt709);
            assert!(frame.y_stride >= w);
            assert_eq!(frame.y_stride % 64, 0);
            assert!(frame.uv_stride >= w.div_ceil(2) * 2);
            assert_eq!(frame.uv_stride % 64, 0);
            assert_eq!(frame.y_plane.len(), (frame.y_stride * h) as usize);
            assert_eq!(
                frame.uv_plane.len(),
                (frame.uv_stride * h.div_ceil(2)) as usize
            );
            assert!((frame.pts_secs - 7.0 / 30.0).abs() < 1e-9);
            // Every code stays in limited range.
            assert!(frame.y_plane.iter().all(|&v| (16..=235).contains(&v)));
            assert!(frame.uv_plane.iter().all(|&v| (16..=240).contains(&v)));
        }
    }

    #[test]
    fn test_frame_bars_round_trip_through_bt709() {
        let (w, h) = (700, 300);
        let frame = generate_test_nv12_frame(w, h, 0);
        // Sample the middle of each bar (away from chroma blending at edges).
        for (i, expected) in BARS_75.iter().enumerate() {
            let x = (w * (2 * i as u32 + 1)) / 14;
            let got = plane_px(&frame, x & !1, 50);
            for (g, e) in got.iter().zip(expected) {
                assert!(
                    (g - e).abs() < 0.02,
                    "bar {i}: got {got:?}, expected {expected:?}"
                );
            }
        }
        // Black and white in the bottom band.
        let black = plane_px(&frame, w / 2, h - 2);
        assert!(black.iter().all(|&c| c < 0.01), "{black:?}");
        let white = plane_px(&frame, 2, h - 2);
        assert!(white.iter().all(|&c| c > 0.99), "{white:?}");
    }

    #[test]
    fn test_frame_animates() {
        let a = generate_test_nv12_frame(320, 180, 0);
        let b = generate_test_nv12_frame(320, 180, 10);
        assert_ne!(a.y_plane, b.y_plane);
        assert_eq!(a, generate_test_nv12_frame(320, 180, 0));
    }

    #[test]
    fn colour_matrices_map_grey_and_primaries() {
        for cs in [ColorSpace::Bt709, ColorSpace::Bt601, ColorSpace::Bt2020] {
            assert_eq!(ycbcr_to_rgb(16, 128, 128, cs), [0.0; 3]);
            let white = ycbcr_to_rgb(235, 128, 128, cs);
            assert!(white.iter().all(|&c| (c - 1.0).abs() < EPS));
        }
        // BT.709 100% red: Y 63, Cb 102, Cr 240.
        let red = ycbcr_to_rgb(63, 102, 240, ColorSpace::Bt709);
        assert!(red[0] > 0.99 && red[1] < 0.01 && red[2] < 0.01, "{red:?}");
        // BT.601 100% red: Y 81, Cb 90, Cr 240.
        let red = ycbcr_to_rgb(81, 90, 240, ColorSpace::Bt601);
        assert!(red[0] > 0.99 && red[1] < 0.01 && red[2] < 0.01, "{red:?}");
    }

    #[test]
    fn stretch_is_identity() {
        assert!(approx(
            uv_transform(1920, 1080, 800, 800, FitMode::Stretch),
            [1.0, 1.0, 0.0, 0.0]
        ));
    }

    #[test]
    fn same_aspect_is_identity_for_all_modes() {
        for fit in [FitMode::Fit, FitMode::Fill, FitMode::Stretch] {
            assert!(approx(
                uv_transform(1920, 1080, 1280, 720, fit),
                [1.0, 1.0, 0.0, 0.0]
            ));
        }
    }

    #[test]
    fn fit_letterboxes_wide_video() {
        // 16:9 in a square window: picture covers 9/16 of the height.
        let t = uv_transform(1920, 1080, 1000, 1000, FitMode::Fit);
        let sy = 16.0 / 9.0;
        assert!(approx(t, [1.0, sy, 0.0, 0.5 - 0.5 * sy]));
        // Picture edges land at the letterbox boundaries.
        let top = (1.0 - 9.0 / 16.0) / 2.0;
        assert!((top * t[1] + t[3]).abs() < EPS);
        assert!(((1.0 - top) * t[1] + t[3] - 1.0).abs() < EPS);
    }

    #[test]
    fn fit_pillarboxes_tall_video() {
        // 4:3 in a 16:9 window: picture covers 3/4 of the width.
        let t = uv_transform(640, 480, 1920, 1080, FitMode::Fit);
        let sx = 4.0 / 3.0;
        assert!(approx(t, [sx, 1.0, 0.5 - 0.5 * sx, 0.0]));
    }

    #[test]
    fn fill_crops_instead_of_bars() {
        // 16:9 in a square window: crop the sides to 9/16 of the width.
        let t = uv_transform(1920, 1080, 1000, 1000, FitMode::Fill);
        let sx = 9.0 / 16.0;
        assert!(approx(t, [sx, 1.0, 0.5 - 0.5 * sx, 0.0]));
        // Whole surface maps inside the picture, centred.
        assert!(t[2] >= 0.0 && t[0] + t[2] <= 1.0 + EPS);
        // 4:3 in 16:9: crop top and bottom.
        let t = uv_transform(640, 480, 1920, 1080, FitMode::Fill);
        assert!(approx(t, [1.0, 0.75, 0.0, 0.125]));
    }

    #[test]
    fn degenerate_sizes_are_identity() {
        assert!(approx(
            uv_transform(0, 1080, 800, 600, FitMode::Fit),
            [1.0, 1.0, 0.0, 0.0]
        ));
        assert!(approx(
            uv_transform(1920, 1080, 0, 0, FitMode::Fill),
            [1.0, 1.0, 0.0, 0.0]
        ));
    }

    #[test]
    fn render_params_encode_modes() {
        let p = RenderParams::new(
            PixelFormat::Rgba8,
            ColorSpace::Bt2020,
            (100, 100),
            (100, 100),
            FitMode::Fit,
        );
        assert_eq!((p.format_mode, p.color_space), (1, 2));
        assert_eq!(color_space_mode(ColorSpace::Bt601), 1);
        assert_eq!(format_mode(PixelFormat::Nv12), 0);
        assert_eq!(std::mem::size_of::<RenderParams>(), 112);
    }

    #[test]
    fn rotation_modes_round_to_quarter_turns() {
        assert_eq!(rotation_mode(0), 0);
        assert_eq!(rotation_mode(90), 1);
        assert_eq!(rotation_mode(180), 2);
        assert_eq!(rotation_mode(270), 3);
        assert_eq!(rotation_mode(360), 0);
        assert_eq!(rotation_mode(89), 1);
        assert_eq!(rotation_mode(450), 1);
    }

    #[test]
    fn sar_widens_the_display_aspect() {
        // DVD PAL 16:9: 720x576 with SAR 64:45 shows as 1024x576.
        let aspect = display_aspect(720, 576, (64, 45), 0).unwrap();
        assert!((aspect - 16.0 / 9.0).abs() < 1e-9);
        assert_eq!(display_size(720, 576, (64, 45), 0), (1024, 576));
        // SAR below 1 grows the height instead of shrinking the width.
        assert_eq!(display_size(1000, 500, (1, 2), 0), (1000, 1000));
        // Degenerate SAR means square pixels.
        assert_eq!(display_size(640, 480, (0, 0), 0), (640, 480));
        assert_eq!(display_aspect(0, 480, (1, 1), 0), None);

        // A 16:9 anamorphic picture fills a 16:9 surface exactly.
        let t = uv_transform_oriented(720, 576, (64, 45), 0, 1920, 1080, FitMode::Fit);
        assert!(approx(t, [1.0, 1.0, 0.0, 0.0]), "{t:?}");
        // Without the SAR the same picture would be pillarboxed.
        let square = uv_transform(720, 576, 1920, 1080, FitMode::Fit);
        assert!(square[0] > 1.0, "{square:?}");
    }

    #[test]
    fn rotation_swaps_the_display_axes() {
        for rot in [90u16, 270] {
            assert_eq!(display_size(1920, 1080, (1, 1), rot), (1080, 1920));
            let aspect = display_aspect(1920, 1080, (1, 1), rot).unwrap();
            assert!((aspect - 1080.0 / 1920.0).abs() < 1e-9);
            // A portrait (rotated) picture in a 1080x1920 surface fills it.
            let t = uv_transform_oriented(1920, 1080, (1, 1), rot, 1080, 1920, FitMode::Fit);
            assert!(approx(t, [1.0, 1.0, 0.0, 0.0]), "{rot}: {t:?}");
            // ... and is pillarboxed in a landscape surface.
            let t = uv_transform_oriented(1920, 1080, (1, 1), rot, 1920, 1080, FitMode::Fit);
            let cover_x = 1.0 / t[0];
            assert!(
                (cover_x - (1080.0 / 1920.0) / (1920.0 / 1080.0)).abs() < 1e-5,
                "{t:?}"
            );
            assert_eq!(t[1], 1.0);
        }
        assert_eq!(display_size(1920, 1080, (1, 1), 180), (1920, 1080));
        let t = uv_transform_oriented(1920, 1080, (1, 1), 180, 1920, 1080, FitMode::Fit);
        assert!(approx(t, [1.0, 1.0, 0.0, 0.0]));
        // SAR applies before the rotation: 720x576 @ 64:45 turned 90 is 576x1024.
        assert_eq!(display_size(720, 576, (64, 45), 90), (576, 1024));
    }

    #[test]
    fn rotated_uvs_land_on_the_right_corners() {
        // Display corners: top-left, top-right, bottom-right, bottom-left.
        let corners = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let map = |rot: u32| corners.map(|c| rotate_display_uv(c, rot));
        assert_eq!(map(0), corners);
        // 90 clockwise: the picture's top-left shows at the top-right, so
        // the display top-left shows the picture's bottom-left.
        assert_eq!(map(1), [[0.0, 1.0], [0.0, 0.0], [1.0, 0.0], [1.0, 1.0]]);
        assert_eq!(map(2), [[1.0, 1.0], [0.0, 1.0], [0.0, 0.0], [1.0, 0.0]]);
        assert_eq!(map(3), [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]);
        // Every rotation keeps the unit square, so letterbox tests hold.
        for rot in 0..4 {
            for c in map(rot) {
                assert!(c.iter().all(|v| (0.0..=1.0).contains(v)));
            }
        }
        // Four quarter turns are the identity.
        let p = [0.3, 0.8];
        let mut q = p;
        for _ in 0..4 {
            q = rotate_display_uv(q, 1);
        }
        assert!((q[0] - p[0]).abs() < 1e-6 && (q[1] - p[1]).abs() < 1e-6);
    }

    #[test]
    fn hdr10_peak_comes_from_metadata_unless_forced() {
        let none = crate::HdrMetadata::default();
        assert_eq!(
            source_peak_nits(TransferFunction::Pq, &none, None),
            PQ_DEFAULT_PEAK_NITS
        );
        let cll = crate::HdrMetadata {
            max_cll: Some(1000),
            mastering_max_luminance: Some(4000.0),
            ..Default::default()
        };
        assert_eq!(source_peak_nits(TransferFunction::Pq, &cll, None), 1000.0);
        let mastering = crate::HdrMetadata {
            mastering_max_luminance: Some(4000.0),
            ..Default::default()
        };
        assert_eq!(
            source_peak_nits(TransferFunction::Pq, &mastering, None),
            4000.0
        );
        // Clamped to a sensible range.
        let dim = crate::HdrMetadata {
            max_cll: Some(50),
            ..Default::default()
        };
        assert_eq!(
            source_peak_nits(TransferFunction::Pq, &dim, None),
            HDR_METADATA_MIN_PEAK_NITS
        );
        let wild = crate::HdrMetadata {
            max_cll: Some(40_000),
            ..Default::default()
        };
        assert_eq!(
            source_peak_nits(TransferFunction::Pq, &wild, None),
            PQ_DEFAULT_PEAK_NITS
        );
        // A renderer that measures nothing assumes the usual master, not the whole PQ range.
        assert_eq!(
            unmeasured_peak_nits(TransferFunction::Pq, &none, None),
            PQ_ASSUMED_PEAK_NITS
        );
        assert_eq!(
            unmeasured_peak_nits(TransferFunction::Pq, &mastering, None),
            4000.0
        );
        assert_eq!(
            unmeasured_peak_nits(TransferFunction::Pq, &none, Some(600.0)),
            600.0
        );
        // The host override wins.
        assert_eq!(
            source_peak_nits(TransferFunction::Pq, &cll, Some(600.0)),
            600.0
        );
        // HLG keeps its nominal peak; metadata is a PQ thing.
        assert_eq!(
            source_peak_nits(TransferFunction::Hlg, &cll, None),
            HLG_NOMINAL_PEAK_NITS
        );
    }

    #[test]
    fn render_params_carry_range_rotation_and_settings() {
        let p = RenderParams::new(
            PixelFormat::Nv12,
            ColorSpace::Bt709,
            (1920, 1080),
            (1080, 1920),
            FitMode::Fit,
        )
        .with_orientation((1920, 1080), (1, 1), 90, (1080, 1920), FitMode::Fit)
        .with_color_range(crate::ColorRange::Full);
        assert_eq!((p.rotation, p.color_range), (1, 1));
        assert!(approx(
            [p.scale_x, p.scale_y, p.offset_x, p.offset_y],
            [1.0, 1.0, 0.0, 0.0]
        ));
        // Default settings are neutral.
        let neutral = p.with_settings(&VideoRenderSettings::default());
        assert_eq!(
            (
                neutral.brightness,
                neutral.contrast,
                neutral.saturation,
                neutral.gamma,
                neutral.hdr_mode
            ),
            (0.0, 1.0, 1.0, 1.0, 0)
        );
        assert_eq!(neutral.ref_white_nits, SDR_REFERENCE_WHITE_NITS);
        let tuned = p.with_settings(&VideoRenderSettings {
            brightness: 0.1,
            contrast: 5.0,
            hdr_tone_map: HdrToneMapMode::Hable,
            hdr_target_nits: 400.0,
            ..Default::default()
        });
        assert_eq!(
            (tuned.brightness, tuned.contrast, tuned.hdr_mode),
            (0.1, 2.0, 1)
        );
        assert_eq!(tuned.ref_white_nits, 400.0);
        assert!(tuned.peak_nits >= tuned.ref_white_nits);
    }

    /// f64 mirror of the shader's Y'CbCr -> R'G'B' for either range.
    fn ycbcr8_ranged(y: u8, cb: u8, cr: u8, range: crate::ColorRange) -> [f64; 3] {
        let (y, cb, cr) = (f64::from(y), f64::from(cb), f64::from(cr));
        let (yn, cbn, crn) = match range {
            crate::ColorRange::Limited => (
                (y - 16.0) / 219.0,
                (cb - 128.0) / 224.0,
                (cr - 128.0) / 224.0,
            ),
            crate::ColorRange::Full => (y / 255.0, (cb - 128.0) / 255.0, (cr - 128.0) / 255.0),
        };
        [
            (yn + 1.5748 * crn).clamp(0.0, 1.0),
            (yn - 0.187324 * cbn - 0.468124 * crn).clamp(0.0, 1.0),
            (yn + 1.8556 * cbn).clamp(0.0, 1.0),
        ]
    }

    #[test]
    fn full_range_uses_every_code() {
        use crate::ColorRange::{Full, Limited};
        // Full-range black and white are 0 and 255; limited would crush 0..16
        // and clip 235..255.
        assert_eq!(ycbcr8_ranged(0, 128, 128, Full), [0.0, 0.0, 0.0]);
        assert_eq!(ycbcr8_ranged(255, 128, 128, Full), [1.0, 1.0, 1.0]);
        assert_eq!(ycbcr8_ranged(16, 128, 128, Limited), [0.0, 0.0, 0.0]);
        assert_eq!(ycbcr8_ranged(235, 128, 128, Limited), [1.0, 1.0, 1.0]);
        // Full-range code 16 is dark grey, not black: limited-range decoding
        // of full-range video is what made it look washed out / crushed.
        let g = ycbcr8_ranged(16, 128, 128, Full)[0];
        assert!((g - 16.0 / 255.0).abs() < 1e-9);
        let mid_full = ycbcr8_ranged(128, 128, 128, Full)[0];
        let mid_limited = ycbcr8_ranged(128, 128, 128, Limited)[0];
        assert!((mid_full - 128.0 / 255.0).abs() < 1e-9);
        assert!((mid_limited - 112.0 / 219.0).abs() < 1e-9);
        assert_eq!(color_range_mode(Limited), 0);
        assert_eq!(color_range_mode(Full), 1);
    }

    #[test]
    fn fit_cycle_and_keys() {
        assert_eq!(next_fit_mode(FitMode::Fit), FitMode::Fill);
        assert_eq!(next_fit_mode(FitMode::Fill), FitMode::Stretch);
        assert_eq!(next_fit_mode(FitMode::Stretch), FitMode::Fit);

        assert_eq!(
            command_for_key(KeyCode::Space, false),
            Some(PlayerCommand::TogglePause)
        );
        assert_eq!(
            command_for_key(KeyCode::ArrowRight, false),
            Some(PlayerCommand::SeekRelative(5.0))
        );
        assert_eq!(
            command_for_key(KeyCode::ArrowLeft, true),
            Some(PlayerCommand::SeekRelative(-5.0))
        );
        assert_eq!(
            command_for_key(KeyCode::KeyF, false),
            Some(PlayerCommand::CycleFit)
        );
        assert_eq!(
            command_for_key(KeyCode::KeyQ, false),
            Some(PlayerCommand::Quit)
        );
        assert_eq!(
            command_for_key(KeyCode::Escape, false),
            Some(PlayerCommand::Quit)
        );
        assert_eq!(command_for_key(KeyCode::Space, true), None);
        assert_eq!(command_for_key(KeyCode::KeyZ, false), None);
    }

    #[test]
    fn padded_rows_align_to_256() {
        assert_eq!(padded_bytes_per_row(1), 256);
        assert_eq!(padded_bytes_per_row(256), 256);
        assert_eq!(padded_bytes_per_row(257), 512);
        assert_eq!(padded_bytes_per_row(1920), 2048);
        assert_eq!(padded_bytes_per_row(3840 * 4), 3840 * 4);
    }

    #[test]
    fn pack_plane_borrows_aligned_strides() {
        let data = vec![7u8; 512 * 3];
        let (packed, bpr) = pack_plane(&data, 512, 300, 3).unwrap();
        assert_eq!(bpr, 512);
        assert!(matches!(packed, Cow::Borrowed(_)));
        assert_eq!(packed.len(), 512 * 2 + 300);
    }

    #[test]
    fn pack_plane_repacks_unaligned_strides() {
        // 3 rows of 5 visible bytes, stride 7; last row is short (no padding).
        let mut data = Vec::new();
        for row in 0..3u8 {
            data.extend((0..5).map(|i| row * 10 + i));
            if row < 2 {
                data.extend([0xEE, 0xEE]);
            }
        }
        let (packed, bpr) = pack_plane(&data, 7, 5, 3).unwrap();
        assert_eq!(bpr, 256);
        assert_eq!(packed.len(), 256 * 3);
        for row in 0..3usize {
            let expected: Vec<u8> = (0..5).map(|i| row as u8 * 10 + i).collect();
            assert_eq!(&packed[row * 256..row * 256 + 5], &expected[..]);
            assert!(packed[row * 256 + 5..(row + 1) * 256]
                .iter()
                .all(|&b| b == 0));
        }
    }

    #[test]
    fn pack_plane_rejects_bad_input() {
        assert!(pack_plane(&[0u8; 100], 4, 5, 2).is_err()); // stride < row
        assert!(pack_plane(&[0u8; 10], 8, 8, 2).is_err()); // too short
        assert!(pack_plane(&[], 8, 0, 2).is_err()); // empty
    }

    #[test]
    fn pack_plane_texels_borrows_whole_texel_strides() {
        // A decoder stride (not 256-aligned) is uploaded in place.
        let frame = generate_test_p010_hdr10_frame(641, 361, 3);
        let (luma, chroma) = frame_planes(PixelFormat::P010, 641, 361);
        let (y, bpr) =
            pack_plane_texels(&frame.y_plane, frame.y_stride, luma.row_bytes, 361, 2).unwrap();
        assert!(matches!(y, Cow::Borrowed(_)));
        assert_eq!(bpr, frame.y_stride);
        assert_eq!(y.len(), (frame.y_stride * 360 + luma.row_bytes) as usize);
        let chroma = chroma.unwrap();
        let (uv, bpr) =
            pack_plane_texels(&frame.uv_plane, frame.uv_stride, chroma.row_bytes, 181, 4).unwrap();
        assert!(matches!(uv, Cow::Borrowed(_)));
        assert_eq!(bpr, frame.uv_stride);
        // A stride that splits a texel is repacked tightly.
        let data: Vec<u8> = (0..32).collect();
        let (odd, bpr) = pack_plane_texels(&data, 9, 4, 3, 2).unwrap();
        assert!(matches!(odd, Cow::Owned(_)));
        assert_eq!(bpr, 4);
        assert_eq!(&odd[..], &[0, 1, 2, 3, 9, 10, 11, 12, 18, 19, 20, 21]);
        // Bad input.
        assert!(pack_plane_texels(&data, 2, 4, 2, 2).is_err()); // stride < row
        assert!(pack_plane_texels(&data, 16, 16, 3, 4).is_err()); // too short
        assert!(pack_plane_texels(&data, 8, 6, 2, 4).is_err()); // ragged row
        assert!(pack_plane_texels(&data, 8, 0, 2, 1).is_err()); // empty
    }

    #[test]
    fn picture_scissor_bounds_the_letterboxed_picture() {
        // Full coverage: no scissor.
        assert_eq!(picture_scissor([1.0, 1.0, 0.0, 0.0], 1920, 1080), None);
        // 2.39:1 in 16:9: picture rows 138..942 of 1080 (top-left origin).
        let sy = 1080.0 / 803.5;
        let oy = -(1080.0 - 803.5) / 2.0 / 803.5;
        let [x, y, w, h] = picture_scissor([1.0, sy, 0.0, oy], 1920, 1080).unwrap();
        assert_eq!((x, w), (0, 1920));
        assert!((136..=138).contains(&y), "top {y}");
        assert!((941..=944).contains(&(y + h)), "bottom {}", y + h);
        // Pillarbox, mirrored scale (rotation keeps the unit square).
        let [x, _, w, _] = picture_scissor([-2.0, 1.0, 1.5, 0.0], 1000, 500).unwrap();
        assert!(
            (249..=250).contains(&x) && (750..=751).contains(&(x + w)),
            "{x} {w}"
        );
        // Degenerate transforms draw everything.
        assert_eq!(picture_scissor([0.0, 1.0, 0.0, 0.0], 10, 10), None);
        assert_eq!(picture_scissor([f32::NAN, 1.0, 0.0, 0.0], 10, 10), None);
        assert_eq!(picture_scissor([1.0, 1.0, 0.0, 0.0], 0, 10), None);
    }

    #[test]
    fn upload_identity_tracks_content_and_layout() {
        let frame = generate_test_nv12_frame(64, 36, 0);
        let id = UploadIdentity::of(&frame);
        assert_eq!(id, UploadIdentity::of(&frame));
        let mut changed = frame.clone();
        changed.y_plane[100] ^= 1;
        assert_ne!(UploadIdentity::of(&changed), UploadIdentity::of(&frame));
        let mut later = frame.clone();
        later.pts_secs += 0.04;
        assert_ne!(UploadIdentity::of(&later).pts_bits, id.pts_bits);
        // A large pooled plane rewritten in place (same address, same pts)
        // differs in its sampled bytes.
        let mut big = generate_test_nv12_frame(1920, 1080, 0);
        let before = UploadIdentity::of(&big);
        for b in big.y_plane.iter_mut() {
            *b = b.wrapping_add(1);
        }
        let after = UploadIdentity::of(&big);
        assert_eq!(before.y_ptr, after.y_ptr);
        assert_ne!(before, after);
    }

    #[test]
    fn test_frame_planes_pack_for_upload() {
        let frame = generate_test_nv12_frame(641, 361, 3);
        let (y, bpr) = pack_plane(&frame.y_plane, frame.y_stride, 641, 361).unwrap();
        assert_eq!(bpr % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
        assert_eq!(y.len(), (bpr * 361) as usize);
        assert_eq!(&y[..641], &frame.y_plane[..641]);
        let (uv, bpr) = pack_plane(&frame.uv_plane, frame.uv_stride, 642, 181).unwrap();
        assert_eq!(bpr % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
        assert_eq!(
            &uv[bpr as usize..bpr as usize + 642],
            &frame.uv_plane[frame.uv_stride as usize..][..642]
        );
    }

    #[test]
    fn shader_compiles_and_matches_uniform_layout() {
        use wgpu::naga;
        let module = naga::front::wgsl::parse_str(SHADER_SOURCE).expect("WGSL parses");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("WGSL validates");

        let entry_points: Vec<_> = module
            .entry_points
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert!(entry_points.contains(&"vs_main"));
        assert!(entry_points.contains(&"fs_main"));

        let (_, params) = module
            .global_variables
            .iter()
            .find(|(_, g)| g.name.as_deref() == Some("params"))
            .expect("params uniform");
        let size = module.types[params.ty].inner.size(module.to_ctx());
        assert_eq!(size as usize, std::mem::size_of::<RenderParams>());
    }

    // -----------------------------------------------------------------------
    // P010, HDR and controls
    // -----------------------------------------------------------------------

    /// f64 mirror of the shader's colour pipeline, the yardstick for GPU output.
    mod reference {
        use super::*;

        const M1: f64 = 0.1593017578125;
        const M2: f64 = 78.84375;
        const C1: f64 = 0.8359375;
        const C2: f64 = 18.8515625;
        const C3: f64 = 18.6875;
        pub const LUMA_709: [f64; 3] = [0.2126, 0.7152, 0.0722];

        fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
            a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
        }

        pub fn pq_to_nits(signal: f64) -> f64 {
            let p = signal.clamp(0.0, 1.0).powf(1.0 / M2);
            ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10000.0
        }

        pub fn nits_to_pq(nits: f64) -> f64 {
            let p = (nits / 10000.0).clamp(0.0, 1.0).powf(M1);
            ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
        }

        /// Limited-range 10-bit codes -> non-linear RGB in [0, 1].
        pub fn ycbcr10_to_rgb(codes: [f64; 3], color_space: ColorSpace) -> [f64; 3] {
            let y = (codes[0] - 64.0) / 876.0;
            let cb = (codes[1] - 512.0) / 896.0;
            let cr = (codes[2] - 512.0) / 896.0;
            let (kr, kb) = match color_space {
                ColorSpace::Bt709 => (0.2126, 0.0722),
                ColorSpace::Bt601 => (0.299, 0.114),
                ColorSpace::Bt2020 => (0.2627, 0.0593),
                ColorSpace::DolbyVisionIpt => unreachable!("IPT-PQ-c2 is not Y'CbCr"),
            };
            let kg = 1.0 - kr - kb;
            let r = y + 2.0 * (1.0 - kr) * cr;
            let b = y + 2.0 * (1.0 - kb) * cb;
            let g = (y - kr * r - kb * b) / kg;
            [r, g, b].map(|c| c.clamp(0.0, 1.0))
        }

        fn luma(color_space: ColorSpace) -> [f64; 3] {
            match color_space {
                ColorSpace::Bt709 => LUMA_709,
                ColorSpace::Bt601 => [0.299, 0.587, 0.114],
                ColorSpace::Bt2020 | ColorSpace::DolbyVisionIpt => [0.2627, 0.6780, 0.0593],
            }
        }

        pub fn bt2020_to_bt709(c: [f64; 3]) -> [f64; 3] {
            [
                dot([1.6604910, -0.5876411, -0.0728499], c),
                dot([-0.1245505, 1.1328999, -0.0083494], c),
                dot([-0.0181508, -0.1005789, 1.1187297], c),
            ]
        }

        fn gamut_clip(rgb: [f64; 3], y: f64) -> [f64; 3] {
            let y = y.clamp(0.0, 1.0);
            let hi = rgb.iter().copied().fold(f64::MIN, f64::max);
            let lo = rgb.iter().copied().fold(f64::MAX, f64::min);
            let mut s: f64 = 1.0;
            if hi > 1.0 {
                s = s.min((1.0 - y) / (hi - y).max(1e-6));
            }
            if lo < 0.0 {
                s = s.min(y / (y - lo).max(1e-6));
            }
            let s = s.clamp(0.0, 1.0);
            rgb.map(|c| (y + (c - y) * s).clamp(0.0, 1.0))
        }

        fn eetf(e1: f64, max_lum: f64) -> f64 {
            let ks = (1.5 * max_lum - 0.5).max(0.0);
            if e1 <= ks || ks >= 1.0 {
                return e1;
            }
            let t = (e1 - ks) / (1.0 - ks);
            let (t2, t3) = (t * t, t * t * t);
            (2.0 * t3 - 3.0 * t2 + 1.0) * ks
                + (t3 - 2.0 * t2 + t) * (1.0 - ks)
                + (-2.0 * t3 + 3.0 * t2) * max_lum
        }

        pub fn tone_map(nits: [f64; 3], peak: f64, ref_white: f64) -> [f64; 3] {
            let y_in = dot(LUMA_709, nits);
            if y_in <= 1e-6 {
                return [0.0; 3];
            }
            let src = nits_to_pq(peak);
            let e1 = (nits_to_pq(y_in) / src).min(1.0);
            let max_lum = nits_to_pq(ref_white) / src;
            let y_out = (pq_to_nits(eetf(e1, max_lum) * src) / ref_white).min(1.0);
            let desat = 0.4 * (1.0 - ref_white / y_in).clamp(0.0, 1.0);
            let rgb = nits.map(|c| {
                let scaled = c * y_out / y_in;
                scaled + (y_out - scaled) * desat
            });
            gamut_clip(rgb, y_out)
        }

        fn srgb_oetf(c: f64) -> f64 {
            if c <= 0.0031308 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            }
        }

        fn hlg_inverse_oetf(e: f64) -> f64 {
            let x = e.clamp(0.0, 1.0);
            if x <= 0.5 {
                x * x / 3.0
            } else {
                (((x - 0.55991073) / 0.17883277).exp() + 0.28466892) / 12.0
            }
        }

        /// Mirror of `to_display` in the shader; `peak` is the HDR source peak.
        pub fn display(
            rgb: [f64; 3],
            color_space: ColorSpace,
            transfer: TransferFunction,
            peak: f64,
        ) -> [f64; 3] {
            let ref_white = f64::from(SDR_REFERENCE_WHITE_NITS);
            let mut nits = match transfer {
                TransferFunction::Sdr => {
                    if color_space != ColorSpace::Bt2020 {
                        return rgb;
                    }
                    let lin = bt2020_to_bt709(rgb.map(|c| c.powf(2.4)));
                    return gamut_clip(lin, dot(LUMA_709, lin)).map(|c| c.powf(1.0 / 2.4));
                }
                TransferFunction::Pq => rgb.map(pq_to_nits),
                TransferFunction::Hlg => {
                    let scene = rgb.map(hlg_inverse_oetf);
                    let ys = dot(luma(color_space), scene).max(1e-20);
                    scene.map(|c| 1000.0 * ys.powf(0.2) * c)
                }
            };
            if color_space == ColorSpace::Bt2020 {
                nits = bt2020_to_bt709(nits);
            }
            tone_map(nits, peak, ref_white).map(srgb_oetf)
        }
    }

    /// Reads one little-endian P010 sample as its 10-bit code.
    fn p010_code(plane: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes([plane[offset], plane[offset + 1]]) >> 6
    }

    /// 10-bit (Y, Cb, Cr) codes of a P010 frame at pixel (x, y).
    fn p010_px(frame: &VideoFrame, x: u32, y: u32) -> [f64; 3] {
        let yi = (y * frame.y_stride + x * 2) as usize;
        let ci = ((y / 2) * frame.uv_stride + (x / 2) * 4) as usize;
        [
            f64::from(p010_code(&frame.y_plane, yi)),
            f64::from(p010_code(&frame.uv_plane, ci)),
            f64::from(p010_code(&frame.uv_plane, ci + 2)),
        ]
    }

    /// Expected 0..=255 output for the frame's pixel (x, y), from `reference`.
    fn expected_px(frame: &VideoFrame, x: u32, y: u32, peak: f64) -> [f64; 3] {
        let rgb = reference::ycbcr10_to_rgb(p010_px(frame, x, y), frame.color_space);
        reference::display(rgb, frame.color_space, frame.transfer, peak).map(|c| c * 255.0)
    }

    /// A P010 frame of vertical bars, one per (Y, Cb, Cr) code triple.
    fn p010_bars_frame(
        width: u32,
        height: u32,
        bars: &[[u16; 3]],
        color_space: ColorSpace,
        transfer: TransferFunction,
    ) -> VideoFrame {
        let (chroma_w, chroma_h) = (width.div_ceil(2), height.div_ceil(2));
        let (y_stride, uv_stride) = (width * 2, chroma_w * 4);
        let bar = |x: u32, w: u32| bars[(x as usize * bars.len()) / w as usize];
        let mut y_plane = Vec::new();
        for _ in 0..height {
            for x in 0..width {
                y_plane.extend((bar(x, width)[0] << 6).to_le_bytes());
            }
        }
        let mut uv_plane = Vec::new();
        for _ in 0..chroma_h {
            for cx in 0..chroma_w {
                let [_, cb, cr] = bar(cx, chroma_w);
                uv_plane.extend((cb << 6).to_le_bytes());
                uv_plane.extend((cr << 6).to_le_bytes());
            }
        }
        VideoFrame {
            width,
            height,
            pts_secs: 0.0,
            format: PixelFormat::P010,
            color_space,
            transfer,
            y_plane,
            y_stride,
            uv_plane,
            uv_stride,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        }
    }

    #[test]
    fn p010_hdr10_frame_geometry_and_codes() {
        for (w, h) in [(1920, 1080), (641, 361), (2, 2), (1, 1)] {
            let frame = generate_test_p010_hdr10_frame(w, h, 5);
            assert_eq!((frame.width, frame.height), (w, h));
            assert_eq!(frame.format, PixelFormat::P010);
            assert_eq!(frame.color_space, ColorSpace::Bt2020);
            assert_eq!(frame.transfer, TransferFunction::Pq);
            assert!(frame.y_stride >= w * 2 && frame.y_stride.is_multiple_of(64));
            assert!(frame.uv_stride >= w.div_ceil(2) * 4 && frame.uv_stride.is_multiple_of(64));
            assert_eq!(frame.y_plane.len(), (frame.y_stride * h) as usize);
            assert_eq!(
                frame.uv_plane.len(),
                (frame.uv_stride * h.div_ceil(2)) as usize
            );
            assert!((frame.pts_secs - 5.0 / 30.0).abs() < 1e-9);
            // P010: the 10-bit value sits in the top bits, the low 6 are zero.
            for plane in [&frame.y_plane, &frame.uv_plane] {
                assert!(plane
                    .chunks_exact(2)
                    .all(|s| u16::from_le_bytes([s[0], s[1]]) & 0x3F == 0));
            }
            assert!(frame
                .y_plane
                .chunks_exact(2)
                .all(|s| (64..=940).contains(&(u16::from_le_bytes([s[0], s[1]]) >> 6))));
            assert!(frame
                .uv_plane
                .chunks_exact(2)
                .all(|s| (64..=960).contains(&(u16::from_le_bytes([s[0], s[1]]) >> 6))));
        }
    }

    #[test]
    fn p010_hdr10_frame_encodes_pq_luminance() {
        let (w, h) = (420, 240);
        let frame = generate_test_p010_hdr10_frame(w, h, 0);
        // Neutral bars: Y' = PQ(nits), no chroma. Anchors from ST 2084 tables.
        let anchors = [64.0, 509.0, 573.0, 636.0, 723.0, 855.0];
        for (i, (&nits, anchor)) in HDR10_TEST_LUMINANCE_NITS.iter().zip(anchors).enumerate() {
            let x = 35 + 70 * i as u32;
            let [y, cb, cr] = p010_px(&frame, x, 150);
            assert!((y - anchor).abs() <= 1.0, "{nits} nits: Y code {y}");
            assert_eq!((cb, cr), (512.0, 512.0), "{nits} nits is neutral");
            let decoded = reference::pq_to_nits((y - 64.0) / 876.0);
            assert!(
                (decoded - nits).abs() <= nits * 0.02 + 0.01,
                "{nits} nits decodes to {decoded}"
            );
        }
        // The ramp covers black to 10000 nits without stepping back.
        let ramp: Vec<f64> = (0..w).map(|x| p010_px(&frame, x, 220)[0]).collect();
        assert_eq!(ramp[0], 64.0);
        assert_eq!(ramp[w as usize - 1], 940.0);
        assert!(ramp.windows(2).all(|p| p[1] >= p[0]));
        // Colour bars (203 nits, PQ 0.58): red Cr = 772, blue Cb = 772,
        // green has both below neutral.
        let bar = |i: u32| p010_px(&frame, 30 + 60 * i, 60);
        let [_, cb, cr] = bar(5);
        assert!((cr - 772.0).abs() <= 1.0 && cb < 512.0, "red {cb} {cr}");
        let [_, cb, cr] = bar(6);
        assert!((cb - 772.0).abs() <= 1.0 && cr < 512.0, "blue {cb} {cr}");
        let [_, cb, cr] = bar(3);
        assert!(cb < 400.0 && cr < 400.0, "green {cb} {cr}");
    }

    #[test]
    fn p010_hdr10_frame_animates() {
        let a = generate_test_p010_hdr10_frame(320, 180, 0);
        let b = generate_test_p010_hdr10_frame(320, 180, 10);
        assert_ne!(a.y_plane, b.y_plane);
        assert_eq!(a, generate_test_p010_hdr10_frame(320, 180, 0));
    }

    #[test]
    fn frame_planes_report_bytes_per_texel() {
        let (y, uv) = frame_planes(PixelFormat::P010, 641, 361);
        assert_eq!(
            (y, uv),
            (
                PlaneSize {
                    width: 641,
                    height: 361,
                    row_bytes: 1282
                },
                Some(PlaneSize {
                    width: 321,
                    height: 181,
                    row_bytes: 1284
                })
            )
        );
        let (y, uv) = frame_planes(PixelFormat::Nv12, 641, 361);
        assert_eq!((y.row_bytes, uv.map(|p| p.row_bytes)), (641, Some(642)));
        let (y, uv) = frame_planes(PixelFormat::Rgba8, 641, 361);
        assert_eq!((y.row_bytes, uv), (2564, None));
    }

    #[test]
    fn p010_planes_pack_to_256_byte_rows() {
        let frame = generate_test_p010_hdr10_frame(641, 361, 3);
        let (luma, chroma) = frame_planes(PixelFormat::P010, 641, 361);
        let chroma = chroma.unwrap();

        // Y: 2 bytes per pixel, stride 1344 -> repacked to 1536-byte rows.
        let (y, bpr) = pack_plane(&frame.y_plane, frame.y_stride, luma.row_bytes, 361).unwrap();
        assert_eq!(bpr, 1536);
        assert_eq!(y.len(), 1536 * 361);
        for row in [0usize, 200, 360] {
            assert_eq!(
                &y[row * 1536..][..1282],
                &frame.y_plane[row * frame.y_stride as usize..][..1282]
            );
        }
        // UV: 4 bytes per chroma pair, 1284 visible bytes per row.
        let (uv, bpr) =
            pack_plane(&frame.uv_plane, frame.uv_stride, chroma.row_bytes, 181).unwrap();
        assert_eq!(bpr, 1536);
        assert_eq!(
            &uv[180 * 1536..][..1284],
            &frame.uv_plane[180 * frame.uv_stride as usize..][..1284]
        );
        // A 256-aligned stride is borrowed: 1920 px * 2 bytes = 3840 = 15 * 256.
        let frame = generate_test_p010_hdr10_frame(1920, 4, 0);
        assert_eq!(frame.y_stride, 3840);
        let (y, bpr) = pack_plane(&frame.y_plane, frame.y_stride, 3840, 4).unwrap();
        assert!(matches!(y, Cow::Borrowed(_)));
        assert_eq!(bpr, 3840);
    }

    #[test]
    fn transfer_uniforms_encode_pq_and_hlg() {
        assert_eq!(transfer_mode(TransferFunction::Sdr), 0);
        assert_eq!(transfer_mode(TransferFunction::Pq), 1);
        assert_eq!(transfer_mode(TransferFunction::Hlg), 2);
        assert_eq!(format_mode(PixelFormat::P010), 2);

        let base = RenderParams::new(
            PixelFormat::P010,
            ColorSpace::Bt2020,
            (3840, 2160),
            (1920, 1080),
            FitMode::Fit,
        );
        assert_eq!((base.transfer, base.sample_mode), (0, 0));
        assert_eq!(base.ref_white_nits, SDR_REFERENCE_WHITE_NITS);

        let pq = base.with_transfer(TransferFunction::Pq);
        assert_eq!((pq.format_mode, pq.color_space, pq.transfer), (2, 2, 1));
        assert_eq!(pq.peak_nits, PQ_DEFAULT_PEAK_NITS);
        let hlg = base.with_transfer(TransferFunction::Hlg);
        assert_eq!((hlg.transfer, hlg.peak_nits), (2, HLG_NOMINAL_PEAK_NITS));
        assert_eq!(pq.with_peak_nits(1000.0).peak_nits, 1000.0);
        // A peak below reference white would invert the tone curve.
        assert_eq!(pq.with_peak_nits(50.0).peak_nits, SDR_REFERENCE_WHITE_NITS);
        assert_eq!(pq.with_p010_path(P010Path::Uint16).sample_mode, 1);
        assert_eq!(pq.with_p010_path(P010Path::Unorm16).sample_mode, 0);

        // Byte layout seen by the GPU.
        let uniform = pq.with_p010_path(P010Path::Uint16);
        let bytes = uniform.bytes();
        assert_eq!(bytes.len(), 112);
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!([word(4), word(5), word(6), word(7)], [2, 2, 1, 1]);
        assert_eq!(f32::from_bits(word(8)), 203.0);
        assert_eq!(f32::from_bits(word(9)), 10000.0);
    }

    #[test]
    fn shader_params_offsets_match_rust() {
        use wgpu::naga;
        let module = naga::front::wgsl::parse_str(SHADER_SOURCE).expect("WGSL parses");
        let (_, params) = module
            .global_variables
            .iter()
            .find(|(_, g)| g.name.as_deref() == Some("params"))
            .expect("params uniform");
        let naga::TypeInner::Struct { members, span } = &module.types[params.ty].inner else {
            panic!("params is a struct");
        };
        assert_eq!(*span as usize, std::mem::size_of::<RenderParams>());
        assert_eq!(span % 16, 0, "uniform size keeps 16-byte alignment");
        let offset = |name: &str| {
            members
                .iter()
                .find(|m| m.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("member {name}"))
                .offset as usize
        };
        assert_eq!(
            offset("format_mode"),
            std::mem::offset_of!(RenderParams, format_mode)
        );
        assert_eq!(
            offset("color_space"),
            std::mem::offset_of!(RenderParams, color_space)
        );
        assert_eq!(
            offset("transfer"),
            std::mem::offset_of!(RenderParams, transfer)
        );
        assert_eq!(
            offset("sample_mode"),
            std::mem::offset_of!(RenderParams, sample_mode)
        );
        assert_eq!(
            offset("ref_white_nits"),
            std::mem::offset_of!(RenderParams, ref_white_nits)
        );
        assert_eq!(
            offset("peak_nits"),
            std::mem::offset_of!(RenderParams, peak_nits)
        );
        for (name, rust) in [
            (
                "chroma_shift_x",
                std::mem::offset_of!(RenderParams, chroma_shift_x),
            ),
            (
                "chroma_shift_y",
                std::mem::offset_of!(RenderParams, chroma_shift_y),
            ),
            ("rotation", std::mem::offset_of!(RenderParams, rotation)),
            (
                "color_range",
                std::mem::offset_of!(RenderParams, color_range),
            ),
            ("brightness", std::mem::offset_of!(RenderParams, brightness)),
            ("contrast", std::mem::offset_of!(RenderParams, contrast)),
            ("saturation", std::mem::offset_of!(RenderParams, saturation)),
            ("gamma", std::mem::offset_of!(RenderParams, gamma)),
            ("hdr_mode", std::mem::offset_of!(RenderParams, hdr_mode)),
            ("dither_lsb", std::mem::offset_of!(RenderParams, dither_lsb)),
            (
                "tone_src_pq",
                std::mem::offset_of!(RenderParams, tone_src_pq),
            ),
            (
                "tone_dst_pq",
                std::mem::offset_of!(RenderParams, tone_dst_pq),
            ),
        ] {
            assert_eq!(offset(name), rust, "{name}");
        }
    }

    #[test]
    fn track_subtitle_and_speed_keys() {
        let cases = [
            (KeyCode::KeyA, PlayerCommand::NextAudioTrack),
            (KeyCode::KeyS, PlayerCommand::NextSubtitleTrack),
            (KeyCode::KeyV, PlayerCommand::ToggleSubtitles),
            (KeyCode::BracketRight, PlayerCommand::SpeedUp),
            (KeyCode::BracketLeft, PlayerCommand::SpeedDown),
        ];
        for (key, command) in cases {
            assert_eq!(command_for_key(key, false), Some(command), "{key:?}");
            // Holding a key does not cycle tracks or speeds repeatedly.
            assert_eq!(command_for_key(key, true), None, "{key:?} repeat");
        }
        // Existing bindings are unchanged.
        assert_eq!(
            command_for_key(KeyCode::Space, false),
            Some(PlayerCommand::TogglePause)
        );
        assert_eq!(command_for_key(KeyCode::KeyX, false), None);
    }

    #[test]
    fn window_title_carries_status() {
        assert_eq!(compose_window_title("Veylo", ""), "Veylo");
        assert_eq!(compose_window_title("Veylo", "  \n "), "Veylo");
        assert_eq!(
            compose_window_title("Veylo", "00:12 / 01:45 [HEVC Main10 HDR10] | \"Hi\""),
            "Veylo — 00:12 / 01:45 [HEVC Main10 HDR10] | \"Hi\""
        );
        // Multi-line subtitles stay on one title line.
        assert_eq!(
            compose_window_title("Veylo", "00:01 | \"One\nTwo\""),
            "Veylo — 00:01 | \"One / Two\""
        );
        assert_eq!(compose_window_title("", "00:01"), "00:01");
    }

    #[test]
    fn reference_tone_curve_is_monotonic_and_finite() {
        let peak = f64::from(PQ_DEFAULT_PEAK_NITS);
        let mut last = -1.0;
        for i in 0..=1023 {
            let e = f64::from(i) / 1023.0;
            let out = reference::display([e; 3], ColorSpace::Bt2020, TransferFunction::Pq, peak);
            assert!(out.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
            assert!(out[0] >= last - 1e-12, "signal {e}: {} < {last}", out[0]);
            last = out[0];
        }
        // Saturated BT.2020 colours at every level stay finite and in range.
        for transfer in [
            TransferFunction::Pq,
            TransferFunction::Hlg,
            TransferFunction::Sdr,
        ] {
            for level in [0.0, 0.1, 0.5, 0.75, 0.9, 1.0] {
                for rgb in [[level, 0.0, 0.0], [0.0, level, 0.0], [0.0, 0.0, level]] {
                    let out = reference::display(rgb, ColorSpace::Bt2020, transfer, peak);
                    assert!(
                        out.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)),
                        "{transfer:?} {rgb:?} -> {out:?}"
                    );
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Offscreen GPU rendering
    // -----------------------------------------------------------------------

    /// An offscreen renderer, or `None` (test skipped) without any adapter.
    fn offscreen(width: u32, height: u32, path: Option<P010Path>) -> Option<OffscreenRenderer> {
        match OffscreenRenderer::with_p010_path(width, height, path) {
            Ok(renderer) => {
                let info = renderer.adapter_info();
                eprintln!(
                    "offscreen: {} ({:?}, {}), P010 via {:?}",
                    info.name,
                    info.backend,
                    info.driver,
                    renderer.p010_path()
                );
                Some(renderer)
            }
            Err(e) => {
                eprintln!("offscreen GPU test skipped: {e}");
                None
            }
        }
    }

    fn rgb_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [f64; 3] {
        let i = ((y * width + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2]].map(f64::from)
    }

    fn assert_close(got: [f64; 3], want: [f64; 3], tolerance: f64, what: &str) {
        assert!(
            got.iter()
                .zip(want)
                .all(|(g, w)| (g - w).abs() <= tolerance),
            "{what}: GPU {got:?}, reference {want:?}"
        );
    }

    /// Regression: a PQ film without HDR10 metadata was toned down as if it reached 10000 nits,
    /// so 100 and 203 nits came out as 76 and 111 on Windows, macOS and X11.
    #[test]
    fn pq_without_metadata_is_not_dimmed() {
        let (w, h) = (420, 240);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let mut frame = generate_test_p010_hdr10_frame(w, h, 0);
        let mut greys = |frame: &VideoFrame| -> Vec<f64> {
            let pixels = renderer.render(frame, FitMode::Stretch).expect("render");
            (0..HDR10_TEST_LUMINANCE_NITS.len() as u32)
                .map(|i| rgb_at(&pixels, w, 35 + 70 * i, 150)[1])
                .collect()
        };
        let bare = greys(&frame);
        frame.hdr_metadata.max_cll = Some(1000);
        assert_eq!(bare, greys(&frame), "as a 1000-nit master");
        // 100 nits of 203 is 0.725 in sRGB: under the curve's knee it keeps its level.
        assert!((bare[1] - 0.725 * 255.0).abs() <= 3.0, "{bare:?}");
    }

    /// Renders the HDR10 pattern and checks tone mapping on `path`.
    fn check_hdr10_render(path: Option<P010Path>) -> Option<Vec<u8>> {
        let (w, h) = (420, 240);
        let mut renderer = offscreen(w, h, path)?;
        // The pattern reaches 4000 nits and more: leave it room.
        renderer.set_hdr_peak_nits(Some(PQ_DEFAULT_PEAK_NITS));
        // Golden values of the legacy desaturating clip: the reference
        // mirrors it (Oklab mapping: `gpu_oklab_gamut_mapping_keeps_hue`).
        renderer.set_settings(VideoRenderSettings {
            perceptual_gamut: false,
            ..VideoRenderSettings::default()
        });
        let frame = generate_test_p010_hdr10_frame(w, h, 0);
        let pixels = renderer.render(&frame, FitMode::Stretch).expect("render");
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        let params = renderer.params(FitMode::Stretch);
        assert_eq!((params.format_mode, params.transfer), (2, 1));
        let peak = f64::from(PQ_DEFAULT_PEAK_NITS);

        // Neutral luminance bars.
        let greys: Vec<[f64; 3]> = (0..HDR10_TEST_LUMINANCE_NITS.len() as u32)
            .map(|i| {
                let x = 35 + 70 * i;
                let got = rgb_at(&pixels, w, x, 150);
                let nits = HDR10_TEST_LUMINANCE_NITS[i as usize];
                assert_close(
                    got,
                    expected_px(&frame, x, 150, peak),
                    3.0,
                    &format!("{nits} nits"),
                );
                assert!(
                    got[0].max(got[1]).max(got[2]) - got[0].min(got[1]).min(got[2]) <= 2.0,
                    "{nits} nits stays neutral: {got:?}"
                );
                got
            })
            .collect();
        let level = |i: usize| greys[i][1];
        assert!(level(0) <= 2.0, "black stays black: {:?}", greys[0]);
        assert!(
            (0.45 * 255.0..=0.8 * 255.0).contains(&level(1)),
            "100 nits lands mid-SDR: {:?}",
            greys[1]
        );
        // The curve leaves room up to 10000 nits, so reference white
        // sits a little under SDR white.
        assert!(
            level(2) > 0.75 * 255.0,
            "reference white is bright: {:?}",
            greys[2]
        );
        for i in 1..greys.len() {
            assert!(
                level(i) > level(i - 1),
                "{} nits ({}) must be brighter than {} nits ({})",
                HDR10_TEST_LUMINANCE_NITS[i],
                level(i),
                HDR10_TEST_LUMINANCE_NITS[i - 1],
                level(i - 1)
            );
        }
        assert!(level(5) < 255.0, "4000 nits is compressed, not clipped");

        // The full-range ramp never inverts and ends just under white.
        let ramp: Vec<f64> = (0..w).map(|x| rgb_at(&pixels, w, x, 220)[1]).collect();
        assert!(ramp[0] <= 2.0);
        assert!(ramp.windows(2).all(|p| p[1] >= p[0] - 1.0), "{ramp:?}");
        assert!(ramp[w as usize - 1] >= 250.0);

        // BT.2020 colour bars: finite, hue-correct, matching the reference.
        let dominant = [None, None, None, Some(1), None, Some(0), Some(2)];
        for (i, channel) in dominant.into_iter().enumerate() {
            let x = 30 + 60 * i as u32;
            let got = rgb_at(&pixels, w, x, 60);
            assert_close(
                got,
                expected_px(&frame, x, 60, peak),
                3.0,
                &format!("bar {i}"),
            );
            assert!(got.iter().any(|&c| c > 100.0), "bar {i} is lit: {got:?}");
            if let Some(c) = channel {
                let others = (0..3).filter(|&o| o != c).map(|o| got[o]);
                assert!(
                    others.into_iter().all(|o| got[c] > o + 60.0),
                    "bar {i} keeps its hue: {got:?}"
                );
            }
        }
        Some(pixels)
    }

    #[test]
    fn gpu_tone_maps_p010_hdr10() {
        check_hdr10_render(None);
    }

    #[test]
    fn gpu_tone_maps_p010_hdr10_on_uint16_path() {
        check_hdr10_render(Some(P010Path::Uint16));
    }

    #[test]
    fn gpu_hdr_peak_metadata_brightens_midtones() {
        let (w, h) = (420, 240);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let frame = generate_test_p010_hdr10_frame(w, h, 0);
        let grey = |pixels: &[u8], i: u32| rgb_at(pixels, w, 35 + 70 * i, 150)[1];
        renderer.set_hdr_peak_nits(Some(PQ_DEFAULT_PEAK_NITS));
        let default = renderer.render(&frame, FitMode::Stretch).unwrap();
        // MaxCLL 1000: the curve only has to fit 1000 nits under SDR white.
        renderer.set_hdr_peak_nits(Some(1000.0));
        assert_eq!(renderer.params(FitMode::Stretch).peak_nits, 1000.0);
        let mastered = renderer.render(&frame, FitMode::Stretch).unwrap();
        for i in 1..=3 {
            assert!(grey(&mastered, i) > grey(&default, i), "bar {i} brightens");
        }
        assert!(
            grey(&mastered, 2) > 0.88 * 255.0,
            "reference white near white"
        );
        assert!(grey(&mastered, 3) < grey(&mastered, 4), "400 < 1000 nits");
        assert!(grey(&mastered, 4) >= 254.0, "the stated peak reaches white");
        for i in [0, 2, 4] {
            let x = 35 + 70 * i;
            let want = expected_px(&frame, x, 150, 1000.0);
            assert_close(rgb_at(&mastered, w, x, 150), want, 3.0, &format!("bar {i}"));
        }
    }

    #[test]
    fn gpu_p010_paths_agree() {
        let Some(mut auto) = offscreen(64, 48, None) else {
            return;
        };
        if auto.p010_path() != P010Path::Unorm16 {
            eprintln!("adapter lacks 16-bit norm textures; Uint16 path covered elsewhere");
            return;
        }
        let mut uint = offscreen(64, 48, Some(P010Path::Uint16)).expect("uint16 path");
        // Scaled 2x and letterboxed, so the bilinear filters are compared too.
        let frame = generate_test_p010_hdr10_frame(37, 23, 4);
        let a = auto.render(&frame, FitMode::Fit).expect("unorm16 render");
        let b = uint.render(&frame, FitMode::Fit).expect("uint16 render");
        let worst = a.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        assert!(worst <= 2, "Unorm16 and Uint16 differ by {worst}");
    }

    #[test]
    fn embedded_p010_path_follows_device_features() {
        let norm16 = wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        assert_eq!(p010_path_for_device_features(norm16), P010Path::Unorm16);
        assert_eq!(
            p010_path_for_device_features(norm16 | wgpu::Features::DEPTH_CLIP_CONTROL),
            P010Path::Unorm16
        );
        assert_eq!(
            p010_path_for_device_features(wgpu::Features::empty()),
            P010Path::Uint16
        );
        assert_eq!(
            p010_path_for_device_features(wgpu::Features::DEPTH_CLIP_CONTROL),
            P010Path::Uint16
        );
    }

    /// An [`EmbeddedRenderer`] on each P010 path's device picks that path
    /// and uploads and draws a P010 frame without validation errors.
    #[test]
    fn gpu_embedded_renderer_uses_device_p010_path() {
        let Some(auto) = offscreen(64, 48, None) else {
            return;
        };
        let uint = offscreen(64, 48, Some(P010Path::Uint16)).expect("uint16 path");
        let frame = generate_test_p010_hdr10_frame(37, 23, 4);
        for host in [&auto, &uint] {
            let (device, queue) = (&host.core.device, &host.core.queue);
            let mut embedded = EmbeddedRenderer::new(device, queue, OFFSCREEN_FORMAT);
            assert_eq!(embedded.p010_path(), host.p010_path());
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            embedded.upload(&frame).expect("embedded upload");
            let view = host
                .target
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("embedded test"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations::default(),
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                embedded.draw(&mut pass, (64, 48), FitMode::Fit);
            }
            queue.submit(Some(encoder.finish()));
            let error = block_on(scope.pop());
            assert!(error.is_none(), "{:?}: {error:?}", host.p010_path());
        }
    }

    #[test]
    fn gpu_decodes_p010_sdr_and_hlg() {
        let (w, h) = (80, 8);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        // 10-bit SDR BT.709 greys: black, 50%, white; and 100% red.
        let bars = [
            [64, 512, 512],
            [502, 512, 512],
            [940, 512, 512],
            [250, 409, 960],
        ];
        let frame = p010_bars_frame(w, h, &bars, ColorSpace::Bt709, TransferFunction::Sdr);
        let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
        let at = |i: u32| rgb_at(&pixels, w, 10 + 20 * i, 4);
        assert_close(at(0), [0.0; 3], 1.0, "black");
        assert_close(at(1), [127.5; 3], 1.0, "50% grey");
        assert_close(at(2), [255.0; 3], 1.0, "white");
        assert_close(at(3), [255.0, 0.0, 0.0], 3.0, "red");

        // HLG greys: black, 25%, 50%, 75% (reference white), 100% signal.
        let codes = [0.0, 0.25, 0.5, 0.75, 1.0].map(|s: f64| (64.0 + 876.0 * s).round() as u16);
        let bars: Vec<[u16; 3]> = codes.iter().map(|&y| [y, 512, 512]).collect();
        let frame = p010_bars_frame(w, h, &bars, ColorSpace::Bt2020, TransferFunction::Hlg);
        let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
        let peak = f64::from(HLG_NOMINAL_PEAK_NITS);
        let mut last = -1.0;
        for i in 0..5u32 {
            let x = 8 + 16 * i;
            let got = rgb_at(&pixels, w, x, 4);
            assert_close(
                got,
                expected_px(&frame, x, 4, peak),
                3.0,
                &format!("HLG {i}"),
            );
            assert!(got[1] > last, "HLG bar {i} brighter than the last: {got:?}");
            last = got[1];
        }
        assert!(rgb_at(&pixels, w, 8, 4)[1] <= 1.0, "HLG black");
        assert!(
            rgb_at(&pixels, w, 56, 4)[1] > 0.85 * 255.0,
            "HLG reference white"
        );
    }

    /// NV12 frame whose left half has luma `left` and right half `right`,
    /// neutral chroma.
    fn nv12_halves(w: u32, h: u32, left: u8, right: u8, range: crate::ColorRange) -> VideoFrame {
        let mut frame = generate_test_nv12_frame(w, h, 0);
        let stride = frame.y_stride as usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                frame.y_plane[y * stride + x] = if (x as u32) < w / 2 { left } else { right };
            }
        }
        frame.uv_plane.iter_mut().for_each(|b| *b = 128);
        frame.color_range = range;
        frame
    }

    #[test]
    fn gpu_full_range_is_not_crushed() {
        let (w, h) = (64, 32);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let full = nv12_halves(w, h, 16, 235, crate::ColorRange::Full);
        let px = renderer.render(&full, FitMode::Stretch).unwrap();
        assert_close(
            rgb_at(&px, w, 8, 16),
            [16.0; 3],
            2.0,
            "full-range 16 stays dark grey",
        );
        assert_close(
            rgb_at(&px, w, 56, 16),
            [235.0; 3],
            2.0,
            "full-range 235 stays below white",
        );
        let limited = nv12_halves(w, h, 16, 235, crate::ColorRange::Limited);
        let px = renderer.render(&limited, FitMode::Stretch).unwrap();
        assert_close(rgb_at(&px, w, 8, 16), [0.0; 3], 2.0, "limited 16 is black");
        assert_close(
            rgb_at(&px, w, 56, 16),
            [255.0; 3],
            2.0,
            "limited 235 is white",
        );
    }

    #[test]
    fn gpu_rotation_and_settings() {
        // A 64x32 picture (dark left, bright right) turned 90 degrees fills
        // a 32x64 target with the dark half on top.
        let (w, h) = (32, 64);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let mut frame = nv12_halves(64, 32, 16, 235, crate::ColorRange::Limited);
        frame.rotation_deg = 90;
        let px = renderer.render(&frame, FitMode::Fit).unwrap();
        assert_close(
            rgb_at(&px, w, 16, 8),
            [0.0; 3],
            2.0,
            "90: top is the left half",
        );
        assert_close(
            rgb_at(&px, w, 16, 56),
            [255.0; 3],
            2.0,
            "90: bottom is the right half",
        );
        frame.rotation_deg = 270;
        let px = renderer.render(&frame, FitMode::Fit).unwrap();
        assert_close(
            rgb_at(&px, w, 16, 8),
            [255.0; 3],
            2.0,
            "270: top is the right half",
        );
        assert_close(
            rgb_at(&px, w, 16, 56),
            [0.0; 3],
            2.0,
            "270: bottom is the left half",
        );

        // Brightness lifts mid-grey; neutral settings change nothing.
        let grey = nv12_halves(64, 32, 126, 126, crate::ColorRange::Limited);
        let (gw, gh) = (64, 32);
        let Some(mut renderer) = offscreen(gw, gh, None) else {
            return;
        };
        let base = rgb_at(
            &renderer.render(&grey, FitMode::Stretch).unwrap(),
            gw,
            32,
            16,
        );
        renderer.set_settings(VideoRenderSettings::default());
        let same = rgb_at(
            &renderer.render(&grey, FitMode::Stretch).unwrap(),
            gw,
            32,
            16,
        );
        assert_close(same, base, 0.5, "default settings are neutral");
        renderer.set_settings(VideoRenderSettings {
            brightness: 0.2,
            ..Default::default()
        });
        let lifted = rgb_at(
            &renderer.render(&grey, FitMode::Stretch).unwrap(),
            gw,
            32,
            16,
        );
        assert_close(
            lifted,
            base.map(|c| c + 0.2 * 255.0),
            2.0,
            "brightness +0.2",
        );
    }

    #[test]
    fn gpu_nv12_sdr_fast_path_unchanged() {
        let (w, h) = (700, 300);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let frame = generate_test_nv12_frame(w, h, 0);
        let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
        for (i, bar) in BARS_75.iter().enumerate() {
            let x = (w * (2 * i as u32 + 1)) / 14;
            let want = bar.map(|c| f64::from(c) * 255.0);
            assert_close(rgb_at(&pixels, w, x, 50), want, 4.0, &format!("bar {i}"));
        }
    }

    // -----------------------------------------------------------------------
    // Zoom, pan, aspect override and bicubic scaling
    // -----------------------------------------------------------------------

    fn view(settings: VideoRenderSettings) -> VideoRenderSettings {
        settings
    }

    #[test]
    fn neutral_view_matches_the_oriented_transform() {
        let cases = [
            (1920, 1080, (1, 1), 0, (1920, 1080), FitMode::Fit),
            (720, 576, (64, 45), 0, (1000, 1000), FitMode::Fill),
            (1920, 1080, (1, 1), 90, (1080, 1920), FitMode::Fit),
            (640, 480, (1, 1), 270, (1920, 1080), FitMode::Stretch),
            (0, 0, (1, 1), 0, (1920, 1080), FitMode::Fit),
        ];
        for (w, h, sar, rot, (sw, sh), fit) in cases {
            assert_eq!(
                uv_transform_view(w, h, sar, rot, sw, sh, fit, &VideoRenderSettings::default()),
                uv_transform_oriented(w, h, sar, rot, sw, sh, fit),
                "{w}x{h} rot {rot} into {sw}x{sh} {fit:?}"
            );
        }
        assert!(VideoRenderSettings::default().view_neutral());
    }

    #[test]
    fn zoom_pan_and_aspect_override_shape_the_transform() {
        let t = |s: VideoRenderSettings, fit| {
            uv_transform_view(1920, 1080, (1, 1), 0, 1920, 1080, fit, &s)
        };
        let zoom2 = view(VideoRenderSettings {
            zoom: 2.0,
            ..Default::default()
        });
        // Zoom 2 centred: the middle half of the picture on each axis.
        assert!(approx(t(zoom2, FitMode::Fit), [0.5, 0.5, 0.25, 0.25]));
        // Stretch zooms the same way.
        assert!(approx(t(zoom2, FitMode::Stretch), [0.5, 0.5, 0.25, 0.25]));
        // Pan +-1 reaches the picture's edges exactly; 0.5 goes halfway.
        let panned = |x, y| VideoRenderSettings {
            pan_x: x,
            pan_y: y,
            ..zoom2
        };
        assert!(approx(
            t(panned(1.0, 1.0), FitMode::Fit),
            [0.5, 0.5, 0.5, 0.5]
        ));
        assert!(approx(
            t(panned(-1.0, -1.0), FitMode::Fit),
            [0.5, 0.5, 0.0, 0.0]
        ));
        assert!(approx(
            t(panned(0.5, 0.0), FitMode::Fit),
            [0.5, 0.5, 0.375, 0.25]
        ));
        // Zoomed out the picture fits on both axes: pan has nothing to move.
        let out = VideoRenderSettings {
            zoom: 0.5,
            pan_x: 1.0,
            pan_y: -1.0,
            ..Default::default()
        };
        assert!(approx(t(out, FitMode::Fit), [2.0, 2.0, -0.5, -0.5]));

        // 4:3 forced on 16:9 in a 16:9 surface: pillarbox, 3/4 of the width.
        let four_three = VideoRenderSettings {
            aspect_override: Some(4.0 / 3.0),
            ..Default::default()
        };
        assert!(approx(
            t(four_three, FitMode::Fit),
            [4.0 / 3.0, 1.0, 0.5 - 2.0 / 3.0, 0.0]
        ));
        // Fill with 4:3 crops top and bottom instead.
        assert!(approx(
            t(four_three, FitMode::Fill),
            [1.0, 0.75, 0.0, 0.125]
        ));
        // 2.39 scope: letterbox.
        let scope = VideoRenderSettings {
            aspect_override: Some(2.39),
            ..Default::default()
        };
        let ratio = 2.39 * 1080.0 / 1920.0;
        assert!(approx(
            t(scope, FitMode::Fit),
            [1.0, ratio, 0.0, 0.5 - 0.5 * ratio]
        ));
        // Stretch ignores the aspect.
        assert!(approx(t(scope, FitMode::Stretch), [1.0, 1.0, 0.0, 0.0]));
        // Out-of-range overrides clamp to 4:1; NaN means none.
        let wide = VideoRenderSettings {
            aspect_override: Some(40.0),
            ..Default::default()
        };
        assert!(approx(t(wide, FitMode::Fit), [1.0, 2.25, 0.0, -0.625]));
        let nan = VideoRenderSettings {
            aspect_override: Some(f32::NAN),
            ..Default::default()
        };
        assert_eq!(nan.clamped().aspect_override, None);
        assert!(approx(t(nan, FitMode::Fit), [1.0, 1.0, 0.0, 0.0]));
        // The override is the shown aspect, after rotation: 16:9 forced on a
        // portrait-rotated picture in a portrait surface letterboxes.
        let rotated = uv_transform_view(
            1920,
            1080,
            (1, 1),
            90,
            1080,
            1920,
            FitMode::Fit,
            &VideoRenderSettings {
                aspect_override: Some(16.0 / 9.0),
                ..Default::default()
            },
        );
        let r = 16.0 / 9.0 * 1920.0 / 1080.0;
        assert!(approx(rotated, [1.0, r, 0.0, 0.5 - 0.5 * r]));
    }

    #[test]
    fn view_settings_clamp() {
        let s = VideoRenderSettings {
            zoom: 0.01,
            pan_x: 2.0,
            pan_y: f32::NEG_INFINITY,
            aspect_override: Some(0.01),
            high_quality_scaling: true,
            ..Default::default()
        }
        .clamped();
        assert_eq!((s.zoom, s.pan_x, s.pan_y), (0.5, 1.0, 0.0));
        assert_eq!(s.aspect_override, Some(0.25));
        assert!(s.high_quality_scaling && !s.view_neutral());
        let s = VideoRenderSettings {
            zoom: f32::NAN,
            aspect_override: Some(-2.0),
            ..Default::default()
        }
        .clamped();
        assert_eq!((s.zoom, s.aspect_override), (1.0, None));
        assert!(!VideoRenderSettings::default().high_quality_scaling);
    }

    #[test]
    fn render_params_carry_quality_and_view() {
        assert_eq!(
            std::mem::size_of::<RenderParams>(),
            112,
            "matches shader.wgsl"
        );
        let hq = VideoRenderSettings {
            high_quality_scaling: true,
            ..Default::default()
        };
        assert_eq!(RenderParams::default().with_settings(&hq).high_quality, 1);
        // Bicubic only when enlarging: 4K on a 2560x1600 window or 1:1 stays
        // bilinear; 1280x720 there, or a zoomed 4K picture, is enlarged.
        let shown = |video: (u32, u32), rotation: u16, zoom: f32| {
            let settings = VideoRenderSettings { zoom, ..hq };
            RenderParams::default()
                .with_view(
                    video,
                    (1, 1),
                    rotation,
                    (2560, 1600),
                    FitMode::Fit,
                    &settings,
                )
                .with_settings(&settings)
                .bicubic_only_when_enlarging(video, (2560, 1600))
                .high_quality
        };
        assert_eq!(shown((3840, 2160), 0, 1.0), 0, "4K downscaled");
        assert_eq!(shown((2560, 1440), 0, 1.0), 0, "1:1");
        assert_eq!(shown((1280, 720), 0, 1.0), 1, "720p enlarged");
        assert_eq!(shown((3840, 2160), 0, 2.0), 1, "4K zoomed 2x");
        assert_eq!(shown((2160, 3840), 90, 1.0), 0, "rotated 4K downscaled");
        assert_eq!(shown((720, 1280), 90, 1.0), 1, "rotated 720p enlarged");
        assert_eq!(
            RenderParams::default()
                .with_settings(&VideoRenderSettings::default())
                .high_quality,
            0
        );
        let p = RenderParams::default().with_view(
            (1920, 1080),
            (1, 1),
            90,
            (1080, 1920),
            FitMode::Fit,
            &VideoRenderSettings::default(),
        );
        let o = RenderParams::default().with_orientation(
            (1920, 1080),
            (1, 1),
            90,
            (1080, 1920),
            FitMode::Fit,
        );
        assert_eq!(p, o, "neutral view == orientation only");
        let z = RenderParams::default().with_view(
            (1920, 1080),
            (1, 1),
            0,
            (1920, 1080),
            FitMode::Fit,
            &VideoRenderSettings {
                zoom: 2.0,
                pan_x: -1.0,
                ..Default::default()
            },
        );
        assert!(approx(
            [z.scale_x, z.scale_y, z.offset_x, z.offset_y],
            [0.5, 0.5, 0.0, 0.25]
        ));
    }

    /// An NV12 frame with grey chroma and luma from `luma`.
    fn nv12_luma(w: u32, h: u32, luma: impl Fn(u32, u32) -> u8) -> VideoFrame {
        let mut frame = generate_test_nv12_frame(w, h, 0);
        let stride = frame.y_stride;
        for y in 0..h {
            for x in 0..w {
                frame.y_plane[(y * stride + x) as usize] = luma(x, y);
            }
        }
        frame.uv_plane.iter_mut().for_each(|b| *b = 128);
        frame.color_range = crate::ColorRange::Limited;
        frame
    }

    const HQ: VideoRenderSettings = VideoRenderSettings {
        brightness: 0.0,
        contrast: 1.0,
        saturation: 1.0,
        gamma: 1.0,
        sharpness: 0.0,
        deband: 0.0,
        hdr_target_nits: SDR_REFERENCE_WHITE_NITS,
        hdr_tone_map: HdrToneMapMode::Bt2390,
        output_gamut: OutputGamut::Bt709,
        dynamic_peak: true,
        contrast_recovery: 0.3,
        perceptual_gamut: true,
        high_quality_scaling: true,
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
        aspect_override: None,
    };

    fn row(pixels: &[u8], width: u32, y: u32) -> Vec<f64> {
        (0..width).map(|x| rgb_at(pixels, width, x, y)[0]).collect()
    }

    #[test]
    fn gpu_bicubic_keeps_flat_fields_ramps_and_edges() {
        let (w, h) = (128, 64);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        renderer.set_settings(HQ);
        // The shapes alone, without the noise of the dither.
        renderer.core.target_depth = 16;

        // A flat field stays exactly flat (the weights sum to 1).
        let flat = nv12_luma(32, 16, |_, _| 126);
        let px = renderer.render(&flat, FitMode::Stretch).unwrap();
        assert_eq!(renderer.params(FitMode::Stretch).high_quality, 1);
        let want = rgb_at(&px, w, 64, 32);
        for y in (0..h).step_by(3) {
            for x in 0..w {
                assert_close(rgb_at(&px, w, x, y), want, 0.5, "flat field");
            }
        }

        // A linear ramp: bicubic reproduces it (like bilinear), monotonic.
        let ramp = nv12_luma(32, 16, |x, _| (16 + x * 7) as u8);
        let hq = row(&renderer.render(&ramp, FitMode::Stretch).unwrap(), w, 32);
        renderer.set_settings(VideoRenderSettings::default());
        let bl = row(&renderer.render(&ramp, FitMode::Stretch).unwrap(), w, 32);
        for x in 1..w as usize {
            assert!(hq[x] >= hq[x - 1], "ramp monotonic at {x}: {hq:?}");
        }
        for x in 8..(w as usize - 8) {
            assert!(
                (hq[x] - bl[x]).abs() <= 1.5,
                "ramp at {x}: {} vs {}",
                hq[x],
                bl[x]
            );
        }

        // A hard step: bicubic is visibly sharper than bilinear, and the
        // picture's outer columns keep their own level (no edge bleed).
        let step = nv12_luma(16, 16, |x, _| if x < 8 { 16 } else { 235 });
        let bl = row(&renderer.render(&step, FitMode::Stretch).unwrap(), w, 32);
        renderer.set_settings(HQ);
        let hq = row(&renderer.render(&step, FitMode::Stretch).unwrap(), w, 32);
        let max_diff = hq
            .iter()
            .zip(&bl)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f64::max);
        assert!(max_diff > 3.0, "bicubic differs at the edge: {max_diff}");
        assert!(hq[0] <= 1.0 && hq[w as usize - 1] >= 254.0, "edges: {hq:?}");
        assert!(hq[56] < bl[56] + 0.5 && hq[71] > bl[71] - 0.5, "steeper");
    }

    #[test]
    fn gpu_bicubic_stays_inside_the_picture_and_covers_rgba_and_p010() {
        let (w, h) = (128, 64);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        renderer.set_settings(HQ);
        renderer.core.target_depth = 16;
        // Letterboxed grey: the picture's first and last columns are grey,
        // not darkened by the black bars or the texture edge.
        let grey = nv12_luma(32, 32, |_, _| 126);
        let px = renderer.render(&grey, FitMode::Fit).unwrap();
        let level = rgb_at(&px, w, 64, 32);
        assert!(level[0] > 100.0, "grey {level:?}");
        assert_close(rgb_at(&px, w, 31, 32), [0.0; 3], 0.5, "bar");
        for x in [32, 33, 94, 95] {
            for y in [0, 31, 63] {
                assert_close(rgb_at(&px, w, x, y), level, 0.5, "picture edge");
            }
        }
        assert_close(rgb_at(&px, w, 96, 32), [0.0; 3], 0.5, "bar");

        // RGBA: a flat colour comes back exactly.
        let mut rgba = generate_test_nv12_frame(16, 8, 0);
        rgba.format = PixelFormat::Rgba8;
        rgba.y_plane = [200u8, 100, 50, 255].repeat(16 * 8);
        rgba.y_stride = 16 * 4;
        rgba.uv_plane = Vec::new();
        rgba.uv_stride = 0;
        let px = renderer.render(&rgba, FitMode::Stretch).unwrap();
        for (x, y) in [(0, 0), (5, 9), (64, 32), (127, 63)] {
            assert_close(rgb_at(&px, w, x, y), [200.0, 100.0, 50.0], 0.5, "flat RGBA");
        }

        // P010 (the adapter's path): flat stays flat, same as bilinear.
        let mut p010 = generate_test_p010_hdr10_frame(32, 16, 0);
        p010.transfer = TransferFunction::Sdr;
        p010.color_space = ColorSpace::Bt709;
        let (ys, uvs) = (p010.y_stride as usize, p010.uv_stride as usize);
        for y in 0..16 {
            for x in 0..32 {
                p010.y_plane[y * ys + x * 2..y * ys + x * 2 + 2]
                    .copy_from_slice(&(500u16 << 6).to_le_bytes());
            }
        }
        for y in 0..8 {
            for x in 0..32 {
                p010.uv_plane[y * uvs + x * 2..y * uvs + x * 2 + 2]
                    .copy_from_slice(&(512u16 << 6).to_le_bytes());
            }
        }
        let hq = renderer.render(&p010, FitMode::Stretch).unwrap();
        renderer.set_settings(VideoRenderSettings::default());
        let bl = renderer.render(&p010, FitMode::Stretch).unwrap();
        for (x, y) in [(0, 0), (17, 40), (64, 32), (127, 63)] {
            assert_close(rgb_at(&hq, w, x, y), rgb_at(&bl, w, x, y), 0.5, "flat P010");
        }
    }

    /// A decoder's picture drawn from its own memory looks as its copy does,
    /// and its buffer is free again when others have taken its place.
    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_reads_a_pixel_buffer_where_it_lies() {
        use crate::hwdec::pixel_buffer_macos::PixelBufferPool;
        use crate::hwdec::video_output_macos::BufferLedger;
        let (w, h) = (128, 72);
        for path in [None, Some(P010Path::Uint16)] {
            let Some(mut renderer) = offscreen(w, h, path) else {
                return;
            };
            let mut pool = PixelBufferPool::default();
            let ledger = BufferLedger::shared();
            let before = ledger.counts().live;
            for n in 0..6 {
                let frame = match n % 2 {
                    0 => generate_test_nv12_frame(98, 54, n),
                    _ => generate_test_p010_hdr10_frame(98, 54, n),
                };
                let copied = renderer.render(&frame, FitMode::Fit).expect("the copy");
                let zero_copy = crate::ZeroCopyFrame {
                    dmabuf: crate::DmaBufExport {
                        width: frame.width,
                        height: frame.height,
                        fourcc: 0,
                        modifier: 0,
                        planes: Vec::new(),
                        pixel_buffer: Some(pool.upload(&frame).expect("a pixel buffer")),
                    },
                    display_width: frame.width,
                    display_height: frame.height,
                    pts_secs: frame.pts_secs,
                    format: frame.format,
                    color_space: frame.color_space,
                    transfer: frame.transfer,
                    color_range: frame.color_range,
                    hdr_metadata: frame.hdr_metadata,
                    sar: frame.sar,
                    rotation_deg: frame.rotation_deg,
                    crop_origin: (0, 0),
                    chroma_location: frame.chroma_location,
                    deinterlace: None,
                    surface_lease: None,
                    dovi: None,
                };
                let imported = renderer
                    .render_imported(&zero_copy, FitMode::Fit)
                    .expect("the buffer itself");
                drop(zero_copy);
                let differing = copied.iter().zip(&imported).filter(|(a, b)| a != b).count();
                assert_eq!(differing, 0, "picture {n} via {:?}", renderer.p010_path());
            }
            drop(renderer);
            assert_eq!(ledger.counts().live, before, "buffers left behind");
        }
    }

    /// A level between two steps of the target comes out as itself on
    /// average, with neighbouring steps only.
    #[test]
    fn gpu_dither_keeps_levels_between_two_steps() {
        let (w, h) = (128, 64);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        for code in [400u16, 401, 402, 403] {
            let mut frame = generate_test_p010_hdr10_frame(32, 16, 0);
            frame.transfer = TransferFunction::Sdr;
            frame.color_space = ColorSpace::Bt709;
            frame.color_range = crate::ColorRange::Limited;
            for px in frame.y_plane.chunks_exact_mut(2) {
                px.copy_from_slice(&(code << 6).to_le_bytes());
            }
            for px in frame.uv_plane.chunks_exact_mut(2) {
                px.copy_from_slice(&(512u16 << 6).to_le_bytes());
            }
            let px = renderer.render(&frame, FitMode::Stretch).unwrap();
            let greens: Vec<f64> = px.chunks_exact(4).map(|p| f64::from(p[1])).collect();
            let mean = greens.iter().sum::<f64>() / greens.len() as f64;
            let want = (f64::from(code) - 64.0) / 876.0 * 255.0;
            assert!((mean - want).abs() < 0.08, "{code}: {mean}, not {want}");
            assert!(greens.iter().all(|g| (g - want).abs() < 1.6), "{code}");
        }
    }

    /// Drawn at a third or a quarter of its size, a picture keeps the light
    /// of its fine lines, wherever they fall.
    #[test]
    fn gpu_small_pictures_read_every_line() {
        let (w, h) = (64, 32);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        renderer.core.target_depth = 16;
        for at in 0..4 {
            let lines = nv12_luma(w * 4, h * 4, |x, _| if x % 4 == at { 235 } else { 16 });
            let px = renderer.render(&lines, FitMode::Stretch).unwrap();
            for x in 1..w - 1 {
                assert_close(rgb_at(&px, w, x, 16), [63.75; 3], 2.0, "one line in four");
            }
        }
    }

    #[test]
    fn gpu_zoom_pan_and_aspect_override() {
        let (w, h) = (64, 32);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let halves = nv12_halves(w, h, 16, 235, crate::ColorRange::Limited);
        let zoomed = |pan_x| VideoRenderSettings {
            zoom: 2.0,
            pan_x,
            ..Default::default()
        };
        renderer.set_settings(zoomed(1.0));
        let px = renderer.render(&halves, FitMode::Stretch).unwrap();
        for x in [1, 32, 62] {
            assert_close(
                rgb_at(&px, w, x, 16),
                [255.0; 3],
                1.0,
                "panned right: white",
            );
        }
        renderer.set_settings(zoomed(-1.0));
        let px = renderer.render(&halves, FitMode::Stretch).unwrap();
        for x in [1, 32, 62] {
            assert_close(rgb_at(&px, w, x, 16), [0.0; 3], 1.0, "panned left: black");
        }
        // Square aspect forced on a 2:1 picture: pillarboxed to 32 px wide.
        let grey = nv12_halves(w, h, 126, 126, crate::ColorRange::Limited);
        renderer.set_settings(VideoRenderSettings {
            aspect_override: Some(1.0),
            ..Default::default()
        });
        let px = renderer.render(&grey, FitMode::Fit).unwrap();
        assert_close(rgb_at(&px, w, 4, 16), [0.0; 3], 0.5, "left bar");
        assert_close(rgb_at(&px, w, 60, 16), [0.0; 3], 0.5, "right bar");
        assert!(rgb_at(&px, w, 32, 16)[0] > 100.0, "picture in the middle");
    }

    // -----------------------------------------------------------------------
    // Spline, Display P3 and Oklab gamut mapping (wgpu)
    // -----------------------------------------------------------------------

    /// BT.2020 PQ limited-range 10-bit codes of linear BT.2020 `nits`.
    fn bt2020_pq_codes(nits: [f64; 3]) -> [u16; 3] {
        rgb_to_ycbcr_2020_10bit(nits.map(nits_to_pq_signal)).map(|c| c.round() as u16)
    }

    /// Linear BT.2020 nits the shader decodes from `codes`.
    fn decoded_bt2020_nits(codes: [u16; 3]) -> [f64; 3] {
        reference::ycbcr10_to_rgb(codes.map(f64::from), ColorSpace::Bt2020)
            .map(reference::pq_to_nits)
    }

    /// Saturated BT.2020 colours (nits per channel) outside BT.709 (and,
    /// but orange, outside P3), all below reference white luminance.
    const WIDE_COLOURS: [(&str, [f64; 3]); 4] = [
        ("red", [150.0, 0.0, 0.0]),
        ("green", [0.0, 150.0, 0.0]),
        ("blue", [0.0, 0.0, 200.0]),
        ("orange", [150.0, 60.0, 0.0]),
    ];

    #[test]
    fn gpu_oklab_gamut_mapping_keeps_hue() {
        use hdr_reference as hr;
        let (w, h) = (80, 8);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let bars: Vec<[u16; 3]> = WIDE_COLOURS
            .iter()
            .map(|(_, n)| bt2020_pq_codes(*n))
            .collect();
        let frame = p010_bars_frame(w, h, &bars, ColorSpace::Bt2020, TransferFunction::Pq);
        for (output_gamut, p3) in [(OutputGamut::Bt709, false), (OutputGamut::DisplayP3, true)] {
            let to_target = if p3 {
                gamut::BT2020_TO_DISPLAY_P3
            } else {
                gamut::BT2020_TO_BT709
            };
            for perceptual in [true, false] {
                renderer.set_settings(VideoRenderSettings {
                    output_gamut,
                    perceptual_gamut: perceptual,
                    ..VideoRenderSettings::default()
                });
                let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
                for (i, (name, _)) in WIDE_COLOURS.iter().enumerate() {
                    let got = rgb_at(&pixels, w, 10 + 20 * i as u32, 4);
                    let lin = gamut::apply(&to_target, decoded_bt2020_nits(bars[i]));
                    let want = hr::hue_deg(hr::oklab(lin, p3));
                    let dh = hr::hue_diff(hr::output_hue(got, p3), want);
                    eprintln!(
                        "{output_gamut:?} perceptual={perceptual} {name}: {got:?}, hue error {dh:.2} deg"
                    );
                    if perceptual {
                        assert!(
                            dh < 3.0,
                            "{output_gamut:?} {name}: hue moved {dh} deg ({got:?})"
                        );
                    } else if *name == "blue" {
                        assert!(dh > 6.0, "the legacy clip shifts blue toward purple: {dh}");
                    }
                }
            }
        }
    }

    #[test]
    fn gpu_spline_brightens_midtones() {
        use hdr_reference as hr;
        let (w, h) = (420, 240);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let frame = generate_test_p010_hdr10_frame(w, h, 0);
        renderer.set_hdr_peak_nits(Some(PQ_DEFAULT_PEAK_NITS));
        let mut by_mode = Vec::new();
        for mode in [HdrToneMapMode::Bt2390, HdrToneMapMode::Spline] {
            renderer.set_settings(VideoRenderSettings {
                hdr_tone_map: mode,
                ..VideoRenderSettings::default()
            });
            assert_eq!(
                renderer.params(FitMode::Stretch).hdr_mode,
                mode.shader_mode() as u32
            );
            let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
            let levels: Vec<f64> = (0..HDR10_TEST_LUMINANCE_NITS.len() as u32)
                .map(|i| rgb_at(&pixels, w, 35 + 70 * i, 150)[1])
                .collect();
            eprintln!("{mode:?}: {levels:?}");
            by_mode.push(levels);
        }
        let (eetf, spline) = (&by_mode[0], &by_mode[1]);
        assert!(spline[0] <= 2.0, "black stays black");
        assert!(
            spline.windows(2).all(|p| p[1] > p[0]),
            "ordered: {spline:?}"
        );
        assert!(spline[5] < 255.0, "4000 nits is compressed, not clipped");
        for i in [1, 2] {
            assert!(
                spline[i] > eetf[i] + 2.0,
                "{} nits brighter: {spline:?} vs {eetf:?}",
                HDR10_TEST_LUMINANCE_NITS[i]
            );
        }
        // Matches the f64 spline.
        for i in 1..HDR10_TEST_LUMINANCE_NITS.len() as u32 {
            let x = 35 + 70 * i;
            let nits = decoded_bt2020_nits(p010_px(&frame, x, 150).map(|c| c as u16))[1];
            let want = hr::srgb_oetf(hr::tone_luma(
                nits,
                f64::from(PQ_DEFAULT_PEAK_NITS),
                f64::from(SDR_REFERENCE_WHITE_NITS),
                true,
            )) * 255.0;
            let got = spline[i as usize];
            assert!(
                (got - want).abs() <= 3.0,
                "bar {i}: GPU {got}, reference {want:.1}"
            );
        }
    }

    #[test]
    fn gpu_display_p3_keeps_white_and_sdr_colour() {
        use hdr_reference as hr;
        let (w, h) = (80, 8);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let p3 = VideoRenderSettings {
            output_gamut: OutputGamut::DisplayP3,
            ..VideoRenderSettings::default()
        };
        // SDR BT.709: black, 50 % grey, white, red.
        let bars = [
            [64, 512, 512],
            [502, 512, 512],
            [940, 512, 512],
            [250, 409, 960],
        ];
        let frame = p010_bars_frame(w, h, &bars, ColorSpace::Bt709, TransferFunction::Sdr);
        renderer.set_settings(p3);
        let pixels = renderer.render(&frame, FitMode::Stretch).unwrap();
        let at = |p: &[u8], i: u32| rgb_at(p, w, 10 + 20 * i, 4);
        assert_close(at(&pixels, 0), [0.0; 3], 1.0, "black");
        assert_close(at(&pixels, 1), [127.5; 3], 1.0, "grey keeps its level");
        assert_close(at(&pixels, 2), [255.0; 3], 1.0, "D65 white stays white");
        let red = reference::ycbcr10_to_rgb([250.0, 409.0, 960.0], ColorSpace::Bt709);
        let want = gamut::apply(&gamut::BT709_TO_DISPLAY_P3, red.map(|c| c.powf(2.4)))
            .map(|c| c.clamp(0.0, 1.0).powf(1.0 / 2.4) * 255.0);
        assert_close(at(&pixels, 3), want, 3.0, "BT.709 red re-expressed in P3");
        assert!(at(&pixels, 3)[1] > 40.0, "not stretched to the P3 primary");

        // HDR: neutral greys stay neutral and match the BT.709 output; the
        // P3 primaries survive on a P3 surface.
        let hdr = generate_test_p010_hdr10_frame(420, 240, 0);
        let mut big = offscreen(420, 240, None).expect("second renderer");
        big.set_settings(p3);
        let on_p3 = big.render(&hdr, FitMode::Stretch).unwrap();
        big.set_settings(VideoRenderSettings::default());
        let on_709 = big.render(&hdr, FitMode::Stretch).unwrap();
        for i in 0..HDR10_TEST_LUMINANCE_NITS.len() as u32 {
            let a = rgb_at(&on_p3, 420, 35 + 70 * i, 150);
            let b = rgb_at(&on_709, 420, 35 + 70 * i, 150);
            assert_close(a, b, 2.0, &format!("grey {i} on P3"));
            assert!(
                a[0].max(a[1]).max(a[2]) - a[0].min(a[1]).min(a[2]) <= 2.0,
                "neutral {a:?}"
            );
        }
        let p3_red_in_2020 =
            gamut::apply(&hr::invert(&gamut::BT2020_TO_DISPLAY_P3), [100.0, 0.0, 0.0]);
        let codes = bt2020_pq_codes(p3_red_in_2020);
        let frame = p010_bars_frame(w, h, &[codes], ColorSpace::Bt2020, TransferFunction::Pq);
        let mut red = |settings: VideoRenderSettings| {
            renderer.set_settings(settings);
            let px = rgb_at(
                &renderer.render(&frame, FitMode::Stretch).unwrap(),
                w,
                40,
                4,
            );
            px.map(|c| c as u8)
        };
        let clipped_p3 = red(VideoRenderSettings {
            perceptual_gamut: false,
            ..p3
        });
        let red_p3 = red(p3);
        let red_709 = red(VideoRenderSettings::default());
        eprintln!("P3 red primary: on P3 {red_p3:?} (clip {clipped_p3:?}), on BT.709 {red_709:?}");
        // It is the P3 primary itself: the plain clip leaves it pure.
        assert!(clipped_p3[1] <= 6 && clipped_p3[2] <= 6, "{clipped_p3:?}");
        // Chroma (Oklab of the shown light): P3 keeps clearly more, same hue.
        let lab =
            |px: [u8; 3], p3: bool| hr::oklab(px.map(|v| hr::srgb_eotf(f64::from(v) / 255.0)), p3);
        let (a, b) = (lab(red_p3, true), lab(red_709, false));
        let (ca, cb) = (a[1].hypot(a[2]), b[1].hypot(b[2]));
        assert!(ca > cb * 1.05, "P3 chroma {ca:.3} vs BT.709 {cb:.3}");
        assert!(
            hr::hue_diff(hr::hue_deg(a), hr::hue_deg(b)) < 3.0,
            "{a:?} vs {b:?}"
        );
    }

    /// Full-range 10-bit codes of normalised Dolby Vision (I, P, T).
    fn dv_ipt_codes([i, p, t]: [f64; 3]) -> [u16; 3] {
        let chroma = |v: f64| (512.0 + (v * 1023.0).round()).clamp(0.0, 1023.0) as u16;
        [
            (i * 1023.0).round().clamp(0.0, 1023.0) as u16,
            chroma(p),
            chroma(t),
        ]
    }

    fn dv_ipt_bars_frame(width: u32, height: u32, bars: &[[f64; 3]]) -> VideoFrame {
        let codes: Vec<[u16; 3]> = bars.iter().copied().map(dv_ipt_codes).collect();
        let mut frame = p010_bars_frame(
            width,
            height,
            &codes,
            ColorSpace::DolbyVisionIpt,
            TransferFunction::Pq,
        );
        frame.color_range = crate::ColorRange::Full;
        frame
    }

    /// wgpu: a Dolby Vision frame with an RPU looks like the same picture
    /// reshaped on the CPU ([`crate::DoviReshape::apply`]) and drawn
    /// without one, and differs from the base layer drawn as it is.
    #[test]
    fn gpu_dolby_vision_rpu_reshaping_matches_the_cpu_reshaping() {
        let patches: [[u16; 3]; 6] = [
            [250, 512, 512],
            // Off the test RPU's luma pivots (400, 800): a sample right on one
            // takes either piece, as the GPU's division rounds.
            [410, 560, 480],
            [520, 450, 600],
            [450, 530, 500],
            [600, 512, 430],
            [350, 470, 540],
        ];
        let (w, h) = (240, 8);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        let reshape = std::sync::Arc::new(
            crate::bitstream::dovi_rpu::RpuParser::new()
                .parse(&crate::bitstream::dovi_rpu::tests::p5_reshaping_nal())
                .expect("RPU")
                .reshape(),
        );
        let dv = |codes: &[[u16; 3]]| {
            let mut frame = p010_bars_frame(
                w,
                h,
                codes,
                ColorSpace::DolbyVisionIpt,
                TransferFunction::Pq,
            );
            frame.color_range = crate::ColorRange::Full;
            // Every frame gets the tone curve of the RPU's L1 peak.
            frame.hdr_metadata = tone_mapping_metadata(
                ColorSpace::DolbyVisionIpt,
                &HdrMetadata::default(),
                Some(&reshape),
            );
            frame
        };
        let plain = dv(&patches);
        let mut with_rpu = plain.clone();
        with_rpu.hdr_metadata = HdrMetadata::default();
        with_rpu.dovi = Some(std::sync::Arc::clone(&reshape));
        let o = reshape.nonlinear_offset;
        let code = |v: f32, zero: f32| (v * 1023.0 + zero).round().clamp(0.0, 1023.0) as u16;
        let reshaped_codes: Vec<[u16; 3]> = patches
            .iter()
            .map(|p| {
                let [i, pp, t] = reshape.apply(p.map(|c| f32::from(c) / 1023.0));
                [
                    code(i - o[0], 0.0),
                    code(pp - o[1], 512.0),
                    code(t - o[2], 512.0),
                ]
            })
            .collect();
        let reshaped = dv(&reshaped_codes);
        let got = renderer
            .render(&with_rpu, FitMode::Stretch)
            .expect("DV render");
        assert_eq!(renderer.params(FitMode::Stretch).dovi, 1);
        let want = renderer
            .render(&reshaped, FitMode::Stretch)
            .expect("CPU-reshaped render");
        let base = renderer
            .render(&plain, FitMode::Stretch)
            .expect("plain render");
        assert_eq!(renderer.params(FitMode::Stretch).dovi, 0);
        let mut moved = 0.0f64;
        for k in 0..patches.len() as u32 {
            // Centre of the patch, away from the chroma blend at its edges.
            let x = k * 40 + 20;
            let (g, r, b) = (
                rgb_at(&got, w, x, 4),
                rgb_at(&want, w, x, 4),
                rgb_at(&base, w, x, 4),
            );
            eprintln!("wgpu DV patch {k}: RPU {g:?}, CPU-reshaped {r:?}, no RPU {b:?}");
            assert_close(g, r, 2.0, &format!("patch {k}"));
            moved = (0..3).map(|c| (g[c] - b[c]).abs()).fold(moved, f64::max);
        }
        assert!(moved >= 4.0, "the RPU changes the picture ({moved})");
        // Back to the RPU frame: the buffer still holds its reshaping.
        let again = renderer
            .render(&with_rpu, FitMode::Stretch)
            .expect("DV render");
        assert_eq!(again, got);
    }

    /// wgpu: neutral IPT greys come out neutral and as bright as the HDR10
    /// grey of the same PQ signal; P / T chroma keeps its hue.
    #[test]
    fn gpu_dolby_vision_ipt_greys_and_hues() {
        use hdr_reference as hr;
        let (w, h) = (180, 8);
        let Some(mut renderer) = offscreen(w, h, None) else {
            return;
        };
        // The greys reach 5900 nits.
        renderer.set_hdr_peak_nits(Some(PQ_DEFAULT_PEAK_NITS));
        let greys: Vec<[f64; 3]> = (1..=9).map(|k| [f64::from(k) / 10.0, 0.0, 0.0]).collect();
        let dv = dv_ipt_bars_frame(w, h, &greys);
        let hdr10_codes: Vec<[u16; 3]> = greys
            .iter()
            .map(|g| [(64.0 + 876.0 * g[0]).round() as u16, 512, 512])
            .collect();
        let hdr10 = p010_bars_frame(w, h, &hdr10_codes, ColorSpace::Bt2020, TransferFunction::Pq);
        for perceptual in [true, false] {
            renderer.set_settings(VideoRenderSettings {
                perceptual_gamut: perceptual,
                ..VideoRenderSettings::default()
            });
            let got = renderer.render(&dv, FitMode::Stretch).expect("DV render");
            let params = renderer.params(FitMode::Stretch);
            assert_eq!((params.color_space, params.transfer), (3, 1));
            let want = renderer
                .render(&hdr10, FitMode::Stretch)
                .expect("HDR10 render");
            let mut last = -1.0;
            for (k, g) in greys.iter().enumerate() {
                let x = 10 + 20 * k as u32;
                let p = rgb_at(&got, w, x, 4);
                eprintln!("wgpu DV I = {:.1}: {p:?}", g[0]);
                assert!(
                    (p[0] - p[1]).abs() <= 1.0 && (p[1] - p[2]).abs() <= 1.0,
                    "I = {:.1} is tinted: {p:?}",
                    g[0]
                );
                assert_close(p, rgb_at(&want, w, x, 4), 2.0, &format!("I = {:.1}", g[0]));
                assert!(p[1] > last);
                last = p[1];
            }
        }
        renderer.set_settings(VideoRenderSettings::default());
        let chroma = [
            [0.5, 0.08, 0.0],
            [0.5, -0.08, 0.0],
            [0.5, 0.0, 0.08],
            [0.5, 0.0, -0.08],
        ];
        let (cw, ch) = (80, 8);
        let Some(mut renderer) = offscreen(cw, ch, None) else {
            return;
        };
        let frame = dv_ipt_bars_frame(cw, ch, &chroma);
        let pixels = renderer
            .render(&frame, FitMode::Stretch)
            .expect("DV chroma render");
        for (k, ipt) in chroma.iter().enumerate() {
            let p = rgb_at(&pixels, cw, 10 + 20 * k as u32, 4);
            let lin = gamut::apply(&gamut::BT2020_TO_BT709, hr::dv_ipt_to_bt2020_nits(*ipt));
            let want = hr::hue_deg(hr::oklab(lin.map(|v| v / 100.0), false));
            let got = hr::output_hue(p, false);
            eprintln!("wgpu DV {ipt:?}: {p:?} hue {got:.0} (reference {want:.0})");
            let max = |c: [f64; 3]| (0..3).max_by(|&a, &b| c[a].total_cmp(&c[b])).unwrap();
            let min = |c: [f64; 3]| (0..3).min_by(|&a, &b| c[a].total_cmp(&c[b])).unwrap();
            match k {
                0 => assert_eq!(max(p), 0, "+P is red: {p:?}"),
                1 => assert_eq!(min(p), 0, "-P has no red: {p:?}"),
                2 => assert_eq!(min(p), 2, "+T is yellow: {p:?}"),
                _ => assert_eq!(max(p), 2, "-T is blue: {p:?}"),
            }
            assert!(
                hr::hue_diff(got, want) < 12.0,
                "{ipt:?}: hue {got} vs {want}"
            );
        }
    }
}
