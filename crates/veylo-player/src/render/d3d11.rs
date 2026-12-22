//! Direct3D 11 presenter for Windows.
//!
//! Draws decoded [`VideoFrame`]s (NV12 / P010 / RGBA8 planes uploaded to
//! `R8` + `R8G8`, `R16` + `R16G16` or `R8G8B8A8` textures) with an HLSL port
//! of the GLES colour pipeline (`dmabuf_egl`): limited / full range
//! Y'CbCr for BT.601 / BT.709 / BT.2020 and Dolby Vision Profile 5
//! IPT-PQ-c2, PQ / HLG EOTFs with the BT.2390 / Hable / Reinhard / spline
//! tone curves or passthrough, BT.2020 -> BT.709 / Display P3 gamut mapping
//! (Oklab or desaturating clip), picture controls, debanding and CAS,
//! Catmull-Rom scaling when enlarging, rotation / SAR / fit / zoom / pan /
//! aspect override ([`super::uv_transform_view`]) and black letterbox bars.
//! No ANGLE: the presenter owns its D3D11 device (on the adapter Flutter
//! renders on when its LUID is given, WARP when nothing else works).
//!
//! Three targets:
//! * a window ([`D3d11Renderer::new_for_hwnd`]): a flip-model swap chain,
//!   through DirectComposition when `dcomp.dll` works, else
//!   `CreateSwapChainForHwnd`. On an HDR display it switches to an HDR10
//!   (`R10G10B10A2`, ST 2084 / BT.2020) swap chain on request
//!   ([`D3d11Renderer::set_hdr_output`]): PQ goes out untouched, HLG
//!   through the BT.2100 OOTF, SDR at the BT.2408 reference white.
//! * a shared texture ([`D3d11Renderer::new_for_shared_texture`]): the
//!   picture is drawn into an internal BGRA8 target and copied into a
//!   `D3D11_RESOURCE_MISC_SHARED` texture whose handle Flutter samples
//!   (`kFlutterDesktopGpuSurfaceTypeDxgiSharedHandle`).
//! * offscreen ([`D3d11Renderer::new`]): the internal target only, for
//!   tests and probing.
//!
//! `d3dcompiler_47.dll` (`D3DCompile`) and `dcomp.dll`
//! (`DCompositionCreateDevice`) are loaded at run time from System32;
//! only `d3d11.dll` / `dxgi.dll` are imported statically.

use std::ffi::{c_void, CStr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use libloading::os::windows::{Library, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::core::{Interface, BOOL, GUID, HRESULT, PCSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{
    CloseHandle, DXGI_STATUS_OCCLUDED, HANDLE, HMODULE, HWND, LUID, RECT,
};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SHADER_MACRO, D3D_SRV_DIMENSION_TEXTURE2DARRAY,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11Multithread, ID3D11PixelShader, ID3D11Query, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FEATURE_D3D11_OPTIONS2,
    D3D11_FEATURE_DATA_D3D11_OPTIONS2, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_RASTERIZER_DESC, D3D11_RESOURCE_MISC_SHARED, D3D11_SAMPLER_DESC,
    D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
    D3D11_TEX2D_ARRAY_SRV, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_UNSPECIFIED,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIFactory2, IDXGIFactory4,
    IDXGIOutput, IDXGIOutput5_Vtbl, IDXGIOutput6, IDXGIResource, IDXGISwapChain1, IDXGISwapChain2,
    IDXGISwapChain3, IDXGISwapChain4, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_HUNG,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
    DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10, DXGI_MWA_NO_ALT_ENTER,
    DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_PRESENT_TEST, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};

use super::hdr_policy::{self, DisplayHdr, HdrDeclined, HdrOutput, HdrPref};
use super::{
    dcomp_windows, effective_transfer, picture_scissor, source_peak_nits, tone_mapping_metadata,
    unmeasured_peak_nits, DmaBufImportPath, DrawInfo, DrawPath, HdrToneMapMode, OutputGamut,
    RenderParams, UploadIdentity, VideoRenderSettings, PQ_DEFAULT_PEAK_NITS,
    SDR_REFERENCE_WHITE_NITS,
};
use crate::hwdec::d3d11_windows::{self, D3d11Picture, SharedDevice};
use crate::{
    ColorRange, ColorSpace, DoviReshape, FitMode, HdrMetadata, PixelFormat, PlayerError, Result,
    TransferFunction, VideoFrame, ZeroCopyFrame,
};

fn render_err(what: &str, e: windows::core::Error) -> PlayerError {
    PlayerError::Render(format!("D3D11: {what} failed: {e}"))
}

/// How long [`D3d11Renderer::present`] waits for the GPU before handing a
/// shared texture to Flutter.
const SHARED_SYNC_TIMEOUT: Duration = Duration::from_millis(250);

/// Busy polls (with `yield_now`) of the shared-texture event query before
/// [`present`](D3d11Renderer::present) starts sleeping between polls.
const SHARED_SYNC_SPINS: u32 = 8;

/// Sleep between later polls: the copy usually finishes within a few
/// hundred microseconds, and a sleeping raster thread leaves its CPU core
/// alone instead of spinning on it.
const SHARED_SYNC_SLEEP: Duration = Duration::from_micros(250);

/// Longest wait on the swap chain's frame-latency object before drawing a
/// window frame anyway (a stalled compositor must not stall playback).
const LATENCY_WAIT_MS: u32 = 100;
/// While the window is occluded (minimised, under an exclusive full-screen
/// app, a locked session) frames are neither uploaded nor drawn; a
/// `DXGI_PRESENT_TEST` present this often checks whether it shows again.
const OCCLUSION_PROBE_INTERVAL: Duration = Duration::from_millis(50);

/// A `Present` / `ResizeBuffers` / query result meaning the GPU device is
/// gone (driver update or crash, TDR, GPU unplugged): everything made on it
/// must be made again.
fn is_device_lost(hr: HRESULT) -> bool {
    hr == DXGI_ERROR_DEVICE_REMOVED
        || hr == DXGI_ERROR_DEVICE_RESET
        || hr == DXGI_ERROR_DEVICE_HUNG
        || hr == DXGI_ERROR_DRIVER_INTERNAL_ERROR
}

// ---------------------------------------------------------------------------
// Run-time loaded d3dcompiler_47.dll and dcomp.dll
// ---------------------------------------------------------------------------

type D3dCompileFn = unsafe extern "system" fn(
    *const c_void,
    usize,
    PCSTR,
    *const D3D_SHADER_MACRO,
    *mut c_void,
    PCSTR,
    PCSTR,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type DCompositionCreateDeviceFn =
    unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;

/// A System32 DLL kept loaded for the process lifetime plus one entry point.
struct Loaded<T> {
    _lib: Library,
    func: T,
}

fn load_system<T: Copy>(dll: &str, symbol: &[u8]) -> std::result::Result<Loaded<T>, String> {
    // SAFETY: Microsoft system DLLs from System32 only; the caller's `T`
    // matches the documented prototype.
    unsafe {
        let lib = Library::load_with_flags(dll, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .map_err(|e| format!("{dll}: {e}"))?;
        let func = *lib.get::<T>(symbol).map_err(|e| format!("{dll}: {e}"))?;
        Ok(Loaded { _lib: lib, func })
    }
}

static COMPILER: OnceLock<std::result::Result<Loaded<D3dCompileFn>, String>> = OnceLock::new();
static DCOMP: OnceLock<std::result::Result<Loaded<DCompositionCreateDeviceFn>, String>> =
    OnceLock::new();
/// Compiled shader bytecode per target profile (`vs_5_0`, `ps_4_0`, ...)
/// and pixel-shader specialisation ([`PsFeatures`]).
static BYTECODE: Mutex<Vec<(BytecodeKey, Vec<u8>)>> = Mutex::new(Vec::new());

/// Shader profile and pixel-shader stages of a compiled bytecode.
type BytecodeKey = (&'static str, PsFeatures);

/// `D3DCOMPILE_OPTIMIZATION_LEVEL3`.
const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;

/// Optional stages of the pixel shader, as a bit set: a variant built
/// without a stage has it compiled out (`VEYLO_HDR 0`, ...), so SDR
/// playback runs a lean, low-register shader instead of the uber-shader.
/// Mirrors `dmabuf_egl`'s `ShaderFeatures`. A stage is only compiled out
/// where its constants would skip it anyway, so every variant draws
/// exactly what the full shader does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
struct PsFeatures(u8);

impl PsFeatures {
    /// PQ / HLG / Dolby Vision decoding, tone mapping and HDR10 output.
    const HDR: Self = Self(1);
    /// Catmull-Rom bicubic scaling.
    const BICUBIC: Self = Self(2);
    /// Debanding and CAS sharpening.
    const POST: Self = Self(4);
    /// Oklab perceptual gamut mapping.
    const OKLAB: Self = Self(8);
    const NONE: Self = Self(0);
    const ALL: Self = Self(15);
    /// The picture is one slice of a `Texture2DArray` (a decoder's NV12 /
    /// P010 texture) with its visible part somewhere inside, instead of
    /// two plane textures of exactly the picture's size. Not a stage:
    /// [`Self::ALL`] (the shader built without macros) samples planes.
    const ARRAY: Self = Self(16);

    const MACROS: [(Self, &'static CStr); 5] = [
        (Self::HDR, c"VEYLO_HDR"),
        (Self::BICUBIC, c"VEYLO_BICUBIC"),
        (Self::POST, c"VEYLO_POST"),
        (Self::OKLAB, c"VEYLO_OKLAB"),
        (Self::ARRAY, c"VEYLO_ARRAY"),
    ];

    fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn with(self, other: Self, on: bool) -> Self {
        if on {
            Self(self.0 | other.0)
        } else {
            self
        }
    }

    /// The stages a draw with these constants reaches in the full shader.
    fn for_draw(shader: &ShaderParams) -> Self {
        let [format, color_space, transfer, _] = shader.mode0;
        let [_, perceptual, _, _] = shader.mode1;
        let [bicubic, output_pq, array, _] = shader.mode2;
        let output_pq = output_pq == 1;
        let post = shader.enh[0] > 0.001 || shader.enh[1] > 0.001;
        let bicubic = bicubic == 1 && shader.tex[0] >= 4.0 && shader.tex[1] >= 4.0;
        let base = Self::NONE
            .with(Self::BICUBIC, bicubic)
            .with(Self::POST, post)
            .with(Self::ARRAY, array == 1);
        if format == FORMAT_RGBA {
            // RGBA leaves before the colour pipeline; HDR10 output encodes
            // it to PQ.
            return base.with(Self::HDR, output_pq);
        }
        let hdr_content = transfer != 0 || color_space == CS_DV_IPT;
        // map_gamut runs on the SDR-output paths for HDR and BT.2020.
        let oklab = perceptual == 1 && !output_pq && (hdr_content || color_space == CS_BT2020);
        base.with(Self::HDR, hdr_content || output_pq)
            .with(Self::OKLAB, oklab)
    }

    /// `VEYLO_*` macros, 1 for the stages kept and 0 for the rest.
    fn macros(self) -> Vec<(&'static CStr, &'static CStr)> {
        Self::MACROS
            .iter()
            .map(|&(f, name)| (name, if self.has(f) { c"1" } else { c"0" }))
            .collect()
    }
}

/// `u_format` / `u_color_space` codes the specialisation looks at (the
/// HLSL's `FORMAT_RGBA`, `CS_BT2020`, `CS_DV_IPT`).
const FORMAT_RGBA: i32 = 1;
const CS_BT2020: i32 = 2;
const CS_DV_IPT: i32 = 3;

/// Compiles `entry` of the embedded HLSL for `target` with the stages of
/// `features` (pixel shaders; vertex shaders pass [`PsFeatures::ALL`]),
/// once per process.
fn compile(entry: &str, target: &'static str, features: PsFeatures) -> Result<Vec<u8>> {
    if let Some((_, code)) = BYTECODE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == (target, features))
    {
        return Ok(code.clone());
    }
    let compiler = COMPILER
        .get_or_init(|| load_system::<D3dCompileFn>("d3dcompiler_47.dll", b"D3DCompile\0"))
        .as_ref()
        .map_err(|e| PlayerError::Render(format!("HLSL compiler unavailable: {e}")))?;
    let entry_c = format!("{entry}\0");
    let target_c = format!("{target}\0");
    let macros = features.macros();
    let mut defines: Vec<D3D_SHADER_MACRO> = macros
        .iter()
        .map(|(name, value)| D3D_SHADER_MACRO {
            Name: PCSTR(name.as_ptr().cast()),
            Definition: PCSTR(value.as_ptr().cast()),
        })
        .collect();
    // NULL-terminated.
    defines.push(D3D_SHADER_MACRO {
        Name: PCSTR::null(),
        Definition: PCSTR::null(),
    });
    let mut code = std::ptr::null_mut();
    let mut errors = std::ptr::null_mut();
    // SAFETY: D3DCompile reads the source and NUL-terminated names and
    // returns owned blobs.
    let hr = unsafe {
        (compiler.func)(
            HLSL.as_ptr().cast(),
            HLSL.len(),
            PCSTR(c"veylo_video.hlsl".as_ptr().cast()),
            defines.as_ptr(),
            std::ptr::null_mut(),
            PCSTR(entry_c.as_ptr()),
            PCSTR(target_c.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            &mut errors,
        )
    };
    // SAFETY: owned blob pointers (or null).
    let (code, errors) = unsafe {
        (
            (!code.is_null()).then(|| ID3DBlob::from_raw(code)),
            (!errors.is_null()).then(|| ID3DBlob::from_raw(errors)),
        )
    };
    let blob_bytes = |b: &ID3DBlob| -> Vec<u8> {
        // SAFETY: the blob owns `GetBufferSize` bytes at `GetBufferPointer`.
        unsafe {
            std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                .to_vec()
        }
    };
    match (hr.is_ok(), code) {
        (true, Some(code)) => {
            let bytes = blob_bytes(&code);
            BYTECODE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(((target, features), bytes.clone()));
            Ok(bytes)
        }
        _ => {
            let log = errors
                .map(|e| {
                    String::from_utf8_lossy(&blob_bytes(&e))
                        .trim_end_matches('\0')
                        .to_string()
                })
                .unwrap_or_default();
            Err(PlayerError::Render(format!(
                "HLSL {entry} ({target}, {features:?}) failed to compile: {} {log}",
                windows::core::Error::from(hr)
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// Output (monitor) description without the Gdi feature
// ---------------------------------------------------------------------------

/// `DXGI_OUTPUT_DESC1` (dxgi1_6.h), declared here because the `windows`
/// crate only exposes it with the `Win32_Graphics_Gdi` feature.
#[repr(C)]
struct OutputDesc1 {
    device_name: [u16; 32],
    desktop: RECT,
    attached: BOOL,
    rotation: i32,
    monitor: *mut c_void,
    bits_per_color: u32,
    color_space: DXGI_COLOR_SPACE_TYPE,
    red: [f32; 2],
    green: [f32; 2],
    blue: [f32; 2],
    white: [f32; 2],
    min_luminance: f32,
    max_luminance: f32,
    max_full_frame_luminance: f32,
}

type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut OutputDesc1) -> HRESULT;

/// `IDXGIOutput6::GetDesc1` through the vtable (the slot right after
/// `IDXGIOutput5`'s methods).
fn output_desc1(output: &IDXGIOutput) -> Option<OutputDesc1> {
    let output6: IDXGIOutput6 = output.cast().ok()?;
    // SAFETY: COM vtable layout is fixed: IDXGIOutput6's vtable is
    // IDXGIOutput5's followed by GetDesc1; the struct matches the SDK's.
    unsafe {
        let raw = output6.as_raw();
        let vtable = *(raw as *const *const u8);
        let slot = vtable.add(std::mem::size_of::<IDXGIOutput5_Vtbl>()) as *const GetDesc1Fn;
        let mut desc: OutputDesc1 = std::mem::zeroed();
        (*slot)(raw, &mut desc).ok().ok()?;
        Some(desc)
    }
}

/// What the monitor showing `hwnd` (largest overlap) can display.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct DisplayInfo {
    /// Windows "Use HDR" is on: the output's colour space is ST 2084.
    hdr: bool,
    peak_nits: f32,
    wide_gamut: bool,
    bits: u32,
    /// The monitor's handle (an identifier: which display this is).
    monitor: isize,
    /// Where Windows puts SDR white on it in HDR mode, in nits (0 when
    /// it does not say).
    sdr_white_nits: f32,
}

/// `DISPLAYCONFIG_SDR_WHITE_LEVEL` of the display with this GDI device
/// name (`\\.\DISPLAY1`), raw (1000 is 80 nits).
fn sdr_white_level(device_name: &[u16; 32]) -> Option<u32> {
    // SAFETY: the display-config calls fill buffers of the sizes they were
    // just asked for; every request packet carries its own size.
    unsafe {
        let (mut paths_len, mut modes_len) = (0u32, 0u32);
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len)
            .ok()
            .ok()?;
        if paths_len == 0 || paths_len > 256 || modes_len > 1024 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len.max(1) as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths_len,
            paths.as_mut_ptr(),
            &mut modes_len,
            modes.as_mut_ptr(),
            None,
        )
        .ok()
        .ok()?;
        for path in paths.iter().take(paths_len as usize) {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = path.sourceInfo.adapterId;
            source.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0
                || source.viewGdiDeviceName != *device_name
            {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            white.header.size = std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            white.header.adapterId = path.targetInfo.adapterId;
            white.header.id = path.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut white.header) == 0 {
                return Some(white.SDRWhiteLevel);
            }
        }
        None
    }
}

/// What the display showing `hwnd` reports right now (Windows HDR on,
/// peak, SDR white), from a fresh DXGI factory; `None` when it cannot be
/// found. For the app's display summary.
pub fn window_display(hwnd: *mut c_void) -> Option<DisplayHdr> {
    // SAFETY: plain DXGI factory creation with an owned result.
    let factory =
        unsafe { windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory1>() }.ok()?;
    display_for_window(&factory, HWND(hwnd)).map(|d| DisplayHdr {
        hdr: d.hdr,
        peak_nits: d.peak_nits,
        sdr_white_nits: d.sdr_white_nits,
    })
}

fn display_for_window(factory: &IDXGIFactory1, hwnd: HWND) -> Option<DisplayInfo> {
    let mut window = RECT::default();
    // SAFETY: plain user32 query of a window this process owns.
    unsafe { GetWindowRect(hwnd, &mut window) }.ok()?;
    let mut best: Option<(i64, DisplayInfo, [u16; 32])> = None;
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Some(desc) = output_desc1(&output) else {
                    continue;
                };
                let d = desc.desktop;
                let w = i64::from(window.right.min(d.right) - window.left.max(d.left)).max(0);
                let h = i64::from(window.bottom.min(d.bottom) - window.top.max(d.top)).max(0);
                let area = w * h;
                let hdr = desc.color_space == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                let info = DisplayInfo {
                    hdr,
                    peak_nits: if desc.max_luminance.is_finite() {
                        desc.max_luminance
                    } else {
                        0.0
                    },
                    // BT.709 red sits at x = 0.64, Display P3 at 0.68.
                    wide_gamut: hdr || desc.red[0] > 0.66,
                    bits: desc.bits_per_color,
                    monitor: desc.monitor as isize,
                    sdr_white_nits: 0.0,
                };
                if best.as_ref().is_none_or(|(b, _, _)| area > *b) {
                    best = Some((area, info, desc.device_name));
                }
            }
        }
    }
    best.map(|(_, mut info, name)| {
        if info.hdr {
            info.sdr_white_nits = sdr_white_level(&name)
                .and_then(hdr_policy::sdr_white_nits)
                .unwrap_or(0.0);
        }
        info
    })
}

// ---------------------------------------------------------------------------
// Device
// ---------------------------------------------------------------------------

struct DeviceBundle {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    adapter_name: String,
    warp: bool,
    feature_level: D3D_FEATURE_LEVEL,
    /// `D3D11_FEATURE_DATA_D3D11_OPTIONS2::UnifiedMemoryArchitecture`
    /// (`None`: the runtime cannot say).
    uma: Option<bool>,
}

impl DeviceBundle {
    /// Planes as dynamic textures (UMA GPUs and WARP), see
    /// [`D3d11Renderer::dynamic_planes`].
    fn dynamic_planes(&self) -> bool {
        self.warp || self.uma != Some(false)
    }
}

const FEATURE_LEVELS: [D3D_FEATURE_LEVEL; 4] = [
    D3D_FEATURE_LEVEL_11_1,
    D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_10_0,
];

fn luid_of(value: u64) -> LUID {
    LUID {
        LowPart: value as u32,
        HighPart: (value >> 32) as i32,
    }
}

fn luid_value(luid: LUID) -> u64 {
    (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart)
}

/// The adapter with `luid` (Flutter's), or `None` for the default one.
fn find_adapter(factory: &IDXGIFactory1, luid: u64) -> Option<IDXGIAdapter1> {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        if let Ok(f4) = factory.cast::<IDXGIFactory4>() {
            if let Ok(adapter) = f4.EnumAdapterByLuid::<IDXGIAdapter1>(luid_of(luid)) {
                return Some(adapter);
            }
        }
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            if adapter
                .GetDesc1()
                .is_ok_and(|d| luid_value(d.AdapterLuid) == luid)
            {
                return Some(adapter);
            }
        }
    }
    None
}

fn create_device_on(
    adapter: Option<&IDXGIAdapter>,
    driver: D3D_DRIVER_TYPE,
) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    for levels in [&FEATURE_LEVELS[..], &FEATURE_LEVELS[1..]] {
        // SAFETY: plain device creation with owned out values.
        let made = unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if made.is_ok() {
            if let (Some(d), Some(c)) = (device.take(), context.take()) {
                return Some((d, c));
            }
        }
    }
    None
}

fn create_device(adapter_luid: Option<u64>) -> Result<DeviceBundle> {
    // SAFETY: DXGI / D3D11 creation and queries with owned results.
    unsafe {
        let factory: IDXGIFactory1 = windows::Win32::Graphics::Dxgi::CreateDXGIFactory1()
            .map_err(|e| render_err("CreateDXGIFactory1", e))?;
        let adapter = adapter_luid
            .filter(|&l| l != 0)
            .and_then(|l| find_adapter(&factory, l))
            .or_else(|| factory.EnumAdapters1(0).ok());
        let force_warp = std::env::var("VEYLO_D3D11_WARP").is_ok_and(|v| v == "1");
        let mut made = None;
        if !force_warp {
            if let Some(adapter) = &adapter {
                let base: IDXGIAdapter =
                    adapter.cast().map_err(|e| render_err("IDXGIAdapter", e))?;
                made = create_device_on(Some(&base), D3D_DRIVER_TYPE_UNKNOWN);
            }
        }
        // No usable GPU (or a GPU-less server): WARP renders on the CPU.
        let (device, context) = match made {
            Some(pair) => pair,
            None => create_device_on(None, D3D_DRIVER_TYPE_WARP)
                .ok_or_else(|| PlayerError::Render("D3D11: no hardware or WARP device".into()))?,
        };
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let dxgi_device: IDXGIDevice = device.cast().map_err(|e| render_err("IDXGIDevice", e))?;
        let device_adapter = dxgi_device
            .GetAdapter()
            .map_err(|e| render_err("IDXGIDevice::GetAdapter", e))?;
        let desc = device_adapter
            .GetDesc()
            .map_err(|e| render_err("IDXGIAdapter::GetDesc", e))?;
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&desc.Description[..end]);
        let software = device_adapter
            .cast::<IDXGIAdapter1>()
            .ok()
            .and_then(|a| a.GetDesc1().ok())
            .is_some_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
        // Microsoft Basic Render Driver.
        let warp = software || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c);
        // Swap chains must come from the device's own factory.
        let factory: IDXGIFactory2 = device_adapter
            .GetParent()
            .map_err(|e| render_err("IDXGIAdapter::GetParent", e))?;
        let feature_level = device.GetFeatureLevel();
        let uma = unified_memory(&device);
        Ok(DeviceBundle {
            device,
            context,
            factory,
            adapter_name,
            warp,
            feature_level,
            uma,
        })
    }
}

/// The device shared with the hardware decoder, as a presenter's bundle.
fn shared_bundle(shared: &SharedDevice) -> Result<DeviceBundle> {
    // SAFETY: DXGI queries on a live device with owned results.
    unsafe {
        let dxgi_device: IDXGIDevice = shared
            .device
            .cast()
            .map_err(|e| render_err("IDXGIDevice", e))?;
        let adapter = dxgi_device
            .GetAdapter()
            .map_err(|e| render_err("IDXGIDevice::GetAdapter", e))?;
        // Swap chains must come from the device's own factory.
        let factory: IDXGIFactory2 = adapter
            .GetParent()
            .map_err(|e| render_err("IDXGIAdapter::GetParent", e))?;
        Ok(DeviceBundle {
            device: shared.device.clone(),
            context: shared.context.clone(),
            factory,
            adapter_name: shared.adapter_name.clone(),
            warp: shared.software,
            feature_level: shared.device.GetFeatureLevel(),
            uma: unified_memory(&shared.device),
        })
    }
}

/// Whether the GPU shares the CPU's memory (integrated GPUs, WARP), from
/// `D3D11_FEATURE_D3D11_OPTIONS2`; `None` where the runtime does not
/// answer (before Windows 10).
fn unified_memory(device: &ID3D11Device) -> Option<bool> {
    let mut options = D3D11_FEATURE_DATA_D3D11_OPTIONS2::default();
    // SAFETY: `options` is a D3D11_FEATURE_DATA_D3D11_OPTIONS2 of exactly
    // the size passed, written by the call.
    unsafe {
        device.CheckFeatureSupport(
            D3D11_FEATURE_D3D11_OPTIONS2,
            (&mut options as *mut D3D11_FEATURE_DATA_D3D11_OPTIONS2).cast(),
            std::mem::size_of::<D3D11_FEATURE_DATA_D3D11_OPTIONS2>() as u32,
        )
    }
    .ok()
    .map(|()| options.UnifiedMemoryArchitecture.as_bool())
}

// ---------------------------------------------------------------------------
// Presenter
// ---------------------------------------------------------------------------

/// The output surface after [`D3d11Renderer::set_hdr_output`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HdrSurfaceState {
    /// The swap chain is HDR10 (ST 2084 / BT.2020, 10 bits).
    pub hdr_active: bool,
    /// Transfer of the surface: [`TransferFunction::Pq`] when HDR is
    /// active (HLG pictures are converted), else SDR.
    pub transfer: TransferFunction,
    /// The display's peak luminance as Windows reports it (0 = unknown).
    pub peak_nits: f32,
    /// The display covers more than BT.709 (P3 or HDR).
    pub wide_gamut: bool,
    /// Bits per colour channel of the surface.
    pub depth: u32,
}

/// Mirror of `cbuffer Params` in the HLSL (176 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ShaderParams {
    transform: [f32; 4],
    luma_bounds: [f32; 4],
    chroma_bounds: [f32; 4],
    bcsg: [f32; 4],
    tone: [f32; 4],
    tex: [f32; 4],
    enh: [f32; 4],
    mode0: [i32; 4],
    mode1: [i32; 4],
    mode2: [i32; 4],
    /// Picture UV to texture UV of a decoder texture: scale.xy, offset.zw.
    src: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<ShaderParams>() == 176);

/// Shader views of one slice of a decoder texture, kept while the slice
/// may be drawn again (decoders cycle through a small pool of them).
struct TextureViews {
    /// Identity of the texture (its COM pointer) and the slice.
    key: (usize, u32),
    luma: ID3D11ShaderResourceView,
    chroma: ID3D11ShaderResourceView,
}

/// Slices kept: a decoder's pool (reference pictures plus the ones the
/// display holds) is rarely larger, and a missing entry only costs two
/// view creations.
const TEXTURE_VIEWS_KEPT: usize = 32;

/// What the picture's metadata says, whichever way its pixels arrive.
#[derive(Clone, Copy)]
struct PictureMeta<'a> {
    width: u32,
    height: u32,
    format: PixelFormat,
    color_space: ColorSpace,
    transfer: TransferFunction,
    color_range: ColorRange,
    hdr_metadata: &'a HdrMetadata,
    sar: (u32, u32),
    rotation_deg: u16,
    /// The frame's Dolby Vision RPU reshaping.
    dovi: Option<&'a Arc<DoviReshape>>,
}

/// Where the picture's pixels are.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// In system memory: uploaded into plane textures.
    Cpu(&'a VideoFrame),
    /// Already a texture on this device.
    Texture(&'a D3d11Picture),
}

/// Uploaded planes of the current picture.
struct Planes {
    format: PixelFormat,
    width: u32,
    height: u32,
    y: (ID3D11Texture2D, ID3D11ShaderResourceView),
    uv: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    /// `D3D11_USAGE_DYNAMIC` textures, written through
    /// `Map(WRITE_DISCARD)`; `false` (a discrete GPU, or the driver
    /// refused dynamic planes): `DEFAULT` textures written with
    /// `UpdateSubresource`.
    dynamic: bool,
}

struct WindowTarget {
    hwnd: HWND,
    swapchain: IDXGISwapChain1,
    /// Keeps the DirectComposition tree alive (when used).
    _composition: Option<(
        IDCompositionDevice,
        IDCompositionTarget,
        IDCompositionVisual,
    )>,
    hdr_allowed: bool,
    format: DXGI_FORMAT,
    /// Last HDR10 metadata handed to DXGI.
    hdr_metadata: Option<DXGI_HDR_METADATA_HDR10>,
    /// `DXGI_SWAP_CHAIN_FLAG`s the swap chain was created with
    /// (`ResizeBuffers` must pass the same).
    flags: u32,
    /// Frame-latency waitable object (`SetMaximumFrameLatency(1)`):
    /// signalled when the swap chain can take a new frame, so the draw
    /// starts one frame from scan-out instead of queuing behind others.
    latency: Option<HANDLE>,
    /// The latency object was waited on since the last present.
    latency_waited: bool,
    /// The last present found the window occluded: frames are skipped
    /// until a probe (or a resize) finds it visible again.
    occluded: bool,
    /// When the occlusion was last probed.
    probed_at: Instant,
    /// The last draw was skipped (occluded): its present shows nothing.
    skipped_draw: bool,
    /// The swap chain is the picture layer under the app's interface
    /// ([`dcomp_windows`]), not a window of its own.
    under_ui: bool,
}

impl Drop for WindowTarget {
    fn drop(&mut self) {
        if self.under_ui {
            let _ = dcomp_windows::set_video(self.hwnd.0 as isize, None);
        }
        if let Some(handle) = self.latency.take() {
            // SAFETY: the handle came from GetFrameLatencyWaitableObject and
            // is closed exactly once.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

struct SharedTarget {
    texture: ID3D11Texture2D,
    handle: HANDLE,
    query: ID3D11Query,
    ready: bool,
}

enum Target {
    Offscreen,
    Window(WindowTarget),
    Shared(Option<SharedTarget>),
}

/// The D3D11 presenter.
pub struct D3d11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    adapter_name: String,
    warp: bool,
    vs: ID3D11VertexShader,
    /// The full pixel shader (every stage): compiled only if a draw needs
    /// it (a variant the driver refused), never ahead of the first frame.
    ps: Option<ID3D11PixelShader>,
    /// Pixel shader profile (`ps_5_0` / `ps_4_0`) for the variants.
    ps_target: &'static str,
    /// Specialised pixel shaders built on first use (`None`: refused, the
    /// full shader draws instead).
    ps_variants: Vec<(PsFeatures, Option<ID3D11PixelShader>)>,
    /// Planes are `D3D11_USAGE_DYNAMIC` textures the shader samples where
    /// they were written: on UMA GPUs (and WARP) that is the GPU's own
    /// memory. On a discrete GPU dynamic textures live in system memory,
    /// so every bilinear / bicubic tap would cross PCIe: planes there are
    /// `DEFAULT` (VRAM) textures, filled by `UpdateSubresource` through
    /// the driver's staging ring, one PCIe copy per frame.
    dynamic_planes: bool,
    params: ID3D11Buffer,
    /// `cbuffer Dovi` and the reshaping it holds (`None`: nothing yet, or
    /// a new device).
    dovi: ID3D11Buffer,
    dovi_held: Option<Arc<DoviReshape>>,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    /// `rasterizer` with the scissor test on (letterboxed pictures).
    rasterizer_scissor: ID3D11RasterizerState,
    target: Target,
    /// Render target: the back buffer (window) or the internal texture.
    rtv: Option<ID3D11RenderTargetView>,
    internal: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    planes: Option<Planes>,
    /// The CPU frame `planes` hold: redrawing it skips the upload.
    last_upload: Option<UploadIdentity>,
    settings: VideoRenderSettings,
    forced_peak: Option<f32>,
    output_pq: bool,
    draw_info: DrawInfo,
    frames_presented: u64,
    /// The adapter asked for, picked again for a recreated device.
    adapter_luid: Option<u64>,
    /// The last [`set_hdr_output`](Self::set_hdr_output) request, applied
    /// again to a recreated swap chain.
    hdr_request: Option<(bool, TransferFunction)>,
    /// A device-lost result seen and not recovered from yet.
    device_lost: Option<HRESULT>,
    /// A window to attach again: its swap chain could not be made on the
    /// recreated device yet.
    reattach: Option<(HWND, bool)>,
    /// The shown picture was lost with the device (see
    /// [`take_redraw_request`](Self::take_redraw_request)).
    redraw_requested: bool,
    /// The device is the one shared with the hardware decoder
    /// ([`d3d11_windows::shared_device`]), so its textures can be drawn.
    shared: Option<Arc<SharedDevice>>,
    /// The window target is the layer under the app's interface.
    under_ui: bool,
    /// Views of decoder texture slices drawn lately.
    texture_views: Vec<TextureViews>,
    /// The decoder texture slice the next draw samples (instead of
    /// `planes`).
    bound_texture: Option<(ID3D11ShaderResourceView, ID3D11ShaderResourceView)>,
    /// `VEYLO_HDR`.
    hdr_pref: HdrPref,
    /// How the picture goes out, and why not as HDR.
    hdr_output: HdrOutput,
    /// The display the last HDR decision was made for, and when it was
    /// last compared with the current one.
    display_seen: Option<DisplayInfo>,
    display_checked: Instant,
    /// Constants of the last draw, to draw the same picture once more
    /// ([`capture`](Self::capture)).
    last_shader: Option<ShaderParams>,
}

// SAFETY: the presenter is owned by one render thread at a time; the
// device is free-threaded and the immediate context is only used by the
// owner. (Raw HWND / HANDLE values are plain identifiers.)
unsafe impl Send for D3d11Renderer {}

impl std::fmt::Debug for D3d11Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3d11Renderer")
            .field("adapter", &self.adapter_name)
            .field("warp", &self.warp)
            .field("size", &(self.width, self.height))
            .field("output_pq", &self.output_pq)
            .finish_non_exhaustive()
    }
}

/// Heavy passes off on WARP (CPU rendering), as on software GL.
fn reduced_settings(settings: VideoRenderSettings) -> VideoRenderSettings {
    VideoRenderSettings {
        high_quality_scaling: false,
        deband: 0.0,
        sharpness: 0.0,
        dynamic_peak: false,
        contrast_recovery: 0.0,
        ..settings
    }
}

fn texture_desc(
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    bind: u32,
    misc: u32,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: misc,
    }
}

/// Half-texel bounds of a `width` x `height` plane (min.xy, max.xy).
fn texel_bounds(width: u32, height: u32) -> [f32; 4] {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    [0.5 / w, 0.5 / h, (w - 0.5) / w, (h - 0.5) / h]
}

/// DXGI's HDR10 metadata for a picture with `m` and a source peak of `peak`
/// nits, in the units of the CTA-861.3 infoframe DXGI hands the display
/// (as Chromium and libplacebo fill it): the mastering maximum in whole
/// nits, the minimum in 0.0001 nits, the light levels in nits. Primaries
/// and white point are the mastering display's when the stream carries
/// them, else BT.2020's (the surface's), in 0.00002 steps.
fn hdr10_metadata(m: &HdrMetadata, peak: f32) -> DXGI_HDR_METADATA_HDR10 {
    let u = hdr_policy::hdr10_units(m, peak);
    DXGI_HDR_METADATA_HDR10 {
        RedPrimary: u.red,
        GreenPrimary: u.green,
        BluePrimary: u.blue,
        WhitePoint: u.white,
        MaxMasteringLuminance: u.max_mastering,
        MinMasteringLuminance: u.min_mastering,
        MaxContentLightLevel: u.max_cll,
        MaxFrameAverageLightLevel: u.max_fall,
    }
}

/// Bytes of `cbuffer Dovi`.
const DOVI_BYTES: u32 = (crate::bitstream::dovi_rpu::DOVI_GPU_VEC4S * 16) as u32;

/// Pipeline objects bound to one device (made again on a recreated one).
struct Pipeline {
    vs: ID3D11VertexShader,
    ps_target: &'static str,
    params: ID3D11Buffer,
    /// `cbuffer Dovi` (b1): the Dolby Vision reshaping.
    dovi: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    rasterizer_scissor: ID3D11RasterizerState,
}

/// The vertex shader, constants, sampler and rasterizer states on
/// `bundle`'s device (the pixel shaders follow on first draw).
fn create_pipeline(bundle: &DeviceBundle) -> Result<Pipeline> {
    let modern = bundle.feature_level.0 >= D3D_FEATURE_LEVEL_11_0.0;
    let (vs_target, ps_target) = if modern {
        ("vs_5_0", "ps_5_0")
    } else {
        ("vs_4_0", "ps_4_0")
    };
    // Only the small vertex shader up front (it also proves the HLSL
    // compiler loads): the pixel shader the first frame needs is
    // compiled for exactly its stages when it arrives, and the full
    // uber-shader only if a variant is ever refused.
    let vs_code = compile("vs_main", vs_target, PsFeatures::ALL)?;
    let device = &bundle.device;
    // SAFETY: resource creation on a live device; out values owned.
    let (vs, params, dovi, sampler, rasterizer, rasterizer_scissor) = unsafe {
        let mut vs = None;
        device
            .CreateVertexShader(&vs_code, None, Some(&mut vs))
            .map_err(|e| render_err("CreateVertexShader", e))?;
        let mut params = None;
        device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<ShaderParams>() as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut params),
            )
            .map_err(|e| render_err("CreateBuffer", e))?;
        // Written only when the reshaping changes (per scene), so a
        // DEFAULT buffer filled by UpdateSubresource.
        let mut dovi = None;
        device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: DOVI_BYTES,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut dovi),
            )
            .map_err(|e| render_err("CreateBuffer (Dolby Vision)", e))?;
        let mut sampler = None;
        device
            .CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: 0.0,
                },
                Some(&mut sampler),
            )
            .map_err(|e| render_err("CreateSamplerState", e))?;
        let rasterizer_desc = |scissor: bool| D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            // The full-screen triangle winds counter-clockwise.
            CullMode: D3D11_CULL_NONE,
            FrontCounterClockwise: false.into(),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: true.into(),
            ScissorEnable: scissor.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
        };
        let mut rasterizer = None;
        device
            .CreateRasterizerState(&rasterizer_desc(false), Some(&mut rasterizer))
            .map_err(|e| render_err("CreateRasterizerState", e))?;
        let mut rasterizer_scissor = None;
        device
            .CreateRasterizerState(&rasterizer_desc(true), Some(&mut rasterizer_scissor))
            .map_err(|e| render_err("CreateRasterizerState (scissor)", e))?;
        let missing = || PlayerError::Render("D3D11: resource creation returned nothing".into());
        (
            vs.ok_or_else(missing)?,
            params.ok_or_else(missing)?,
            dovi.ok_or_else(missing)?,
            sampler.ok_or_else(missing)?,
            rasterizer.ok_or_else(missing)?,
            rasterizer_scissor.ok_or_else(missing)?,
        )
    };
    Ok(Pipeline {
        vs,
        ps_target,
        params,
        dovi,
        sampler,
        rasterizer,
        rasterizer_scissor,
    })
}

/// ST 2084 inverse EOTF of `nits`.
fn nits_to_pq(nits: f32) -> f32 {
    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    let l = (f64::from(nits) / 10000.0).clamp(0.0, 1.0);
    let p = l.powf(M1);
    ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2) as f32
}

impl D3d11Renderer {
    /// An offscreen presenter on the default adapter (tests, probing).
    pub fn new() -> Result<Self> {
        Self::with_target(None, Target::Offscreen)
    }

    /// A presenter drawing into `hwnd` through a flip-model swap chain on
    /// the adapter with `adapter_luid` (`HighPart << 32 | LowPart`; WARP
    /// when no GPU works). `hdr_allowed` lets
    /// [`set_hdr_output`](Self::set_hdr_output) switch to HDR10.
    pub fn new_for_hwnd(
        hwnd: *mut c_void,
        adapter_luid: Option<u64>,
        hdr_allowed: bool,
    ) -> Result<Self> {
        if hwnd.is_null() {
            return Err(PlayerError::Render("D3D11: no window".into()));
        }
        let mut renderer = Self::with_target(adapter_luid, Target::Offscreen)?;
        renderer.attach_window(HWND(hwnd), hdr_allowed)?;
        Ok(renderer)
    }

    /// A presenter drawing into a shared BGRA8 texture for Flutter
    /// ([`shared_handle`](Self::shared_handle)), on the adapter Flutter
    /// renders on.
    pub fn new_for_shared_texture(adapter_luid: Option<u64>) -> Result<Self> {
        Self::with_target(adapter_luid, Target::Shared(None))
    }

    /// A presenter for the picture layer under the app's interface in
    /// `hwnd` (the window must be shown through [`dcomp_windows`]), on
    /// the device shared with the hardware decoder, whose textures it
    /// draws without a copy ([`render_texture_frame`](Self::render_texture_frame)).
    /// `hdr_allowed` lets [`set_hdr_output`](Self::set_hdr_output) switch
    /// the layer to HDR10.
    pub fn new_under_ui(hwnd: *mut c_void, hdr_allowed: bool) -> Result<Self> {
        if hwnd.is_null() {
            return Err(PlayerError::Render("D3D11: no window".into()));
        }
        if !dcomp_windows::is_composed(hwnd as isize) {
            return Err(PlayerError::Render(
                "D3D11: the window has no composition tree".into(),
            ));
        }
        let shared = d3d11_windows::shared_device()
            .map_err(|e| PlayerError::Render(format!("D3D11: {e}")))?;
        let bundle = shared_bundle(&shared)?;
        let mut renderer = Self::with_bundle(bundle, None, Target::Offscreen)?;
        renderer.shared = Some(shared);
        renderer.under_ui = true;
        renderer.attach_window(HWND(hwnd), hdr_allowed)?;
        Ok(renderer)
    }

    /// An offscreen presenter on the device shared with the hardware
    /// decoder (tests: draws decoder textures into the internal target).
    pub fn new_shared_offscreen() -> Result<Self> {
        let shared = d3d11_windows::shared_device()
            .map_err(|e| PlayerError::Render(format!("D3D11: {e}")))?;
        let bundle = shared_bundle(&shared)?;
        let mut renderer = Self::with_bundle(bundle, None, Target::Offscreen)?;
        renderer.shared = Some(shared);
        Ok(renderer)
    }

    fn with_target(adapter_luid: Option<u64>, target: Target) -> Result<Self> {
        let bundle = create_device(adapter_luid)?;
        Self::with_bundle(bundle, adapter_luid, target)
    }

    fn with_bundle(
        bundle: DeviceBundle,
        adapter_luid: Option<u64>,
        target: Target,
    ) -> Result<Self> {
        let pipeline = create_pipeline(&bundle)?;
        if bundle.warp {
            log::info!("d3d11: WARP ({}): heavy passes off", bundle.adapter_name);
        }
        let dynamic_planes = bundle.dynamic_planes();
        log::debug!(
            "d3d11: {} (UMA {:?}): {} plane textures",
            bundle.adapter_name,
            bundle.uma,
            if dynamic_planes { "dynamic" } else { "VRAM" }
        );
        let settings = if bundle.warp {
            reduced_settings(VideoRenderSettings::default())
        } else {
            VideoRenderSettings::default()
        };
        Ok(Self {
            device: bundle.device,
            context: bundle.context,
            factory: bundle.factory,
            adapter_name: bundle.adapter_name,
            warp: bundle.warp,
            vs: pipeline.vs,
            ps: None,
            ps_target: pipeline.ps_target,
            ps_variants: Vec::new(),
            dynamic_planes,
            params: pipeline.params,
            dovi: pipeline.dovi,
            dovi_held: None,
            sampler: pipeline.sampler,
            rasterizer: pipeline.rasterizer,
            rasterizer_scissor: pipeline.rasterizer_scissor,
            target,
            rtv: None,
            internal: None,
            width: 0,
            height: 0,
            planes: None,
            last_upload: None,
            settings,
            forced_peak: None,
            output_pq: false,
            draw_info: DrawInfo::default(),
            frames_presented: 0,
            adapter_luid,
            hdr_request: None,
            device_lost: None,
            reattach: None,
            redraw_requested: false,
            shared: None,
            under_ui: false,
            texture_views: Vec::new(),
            bound_texture: None,
            hdr_pref: HdrPref::from_env(),
            hdr_output: HdrOutput::Sdr(HdrDeclined::StreamIsSdr),
            display_seen: None,
            display_checked: Instant::now(),
            last_shader: None,
        })
    }

    /// Creates the swap chain for `hwnd`: DirectComposition first (unless
    /// `VEYLO_D3D11_NO_DCOMP=1`), else a plain HWND flip swap chain.
    fn attach_window(&mut self, hwnd: HWND, hdr_allowed: bool) -> Result<()> {
        let mut client = RECT::default();
        // SAFETY: user32 query of a window this process owns.
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(|e| render_err("GetClientRect", e))?;
        let width = (client.right - client.left).max(1) as u32;
        let height = (client.bottom - client.top).max(1) as u32;
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        let no_dcomp = std::env::var("VEYLO_D3D11_NO_DCOMP").is_ok_and(|v| v == "1");
        let ((swapchain, flags), composition) = if self.under_ui {
            // The layer under the app's interface: a composition swap
            // chain handed to the window's tree. Nothing else will do
            // (a window swap chain would cover the interface).
            let made = self
                .composition_swapchain_only(width, height, format)
                .ok_or_else(|| {
                    PlayerError::Render("D3D11: no composition swap chain for the picture".into())
                })?;
            dcomp_windows::set_video(hwnd.0 as isize, Some(&made.0))
                .map_err(|e| PlayerError::Render(format!("D3D11: picture layer: {e}")))?;
            (made, None)
        } else {
            let composed = if no_dcomp {
                None
            } else {
                self.composition_swapchain(hwnd, width, height, format)
            };
            match composed {
                Some((swapchain, tree)) => (swapchain, Some(tree)),
                None => (self.hwnd_swapchain(hwnd, width, height, format)?, None),
            }
        };
        let latency = Self::latency_object(&swapchain, flags);
        // SAFETY: DXGI calls on live objects.
        unsafe {
            // DXGI must never touch the window (no Alt+Enter, no message
            // hooks): it belongs to the runner's thread.
            let _ = self
                .factory
                .MakeWindowAssociation(hwnd, DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER);
            if let Ok(sc3) = swapchain.cast::<IDXGISwapChain3>() {
                let _ = sc3.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            }
        }
        self.target = Target::Window(WindowTarget {
            hwnd,
            swapchain,
            _composition: composition,
            hdr_allowed,
            format,
            hdr_metadata: None,
            flags,
            latency,
            latency_waited: false,
            occluded: false,
            probed_at: Instant::now(),
            skipped_draw: false,
            under_ui: self.under_ui,
        });
        self.width = width;
        self.height = height;
        self.output_pq = false;
        self.create_back_buffer_view()
    }

    /// A composition swap chain on this device and the flags it was made
    /// with (the caller gives it to a visual).
    fn composition_swapchain_only(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Option<(IDXGISwapChain1, u32)> {
        for effect in [
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        ] {
            for flags in Self::SWAP_FLAGS {
                let desc = Self::swapchain_desc(width, height, format, effect, true, flags);
                // SAFETY: swap chain creation on a live device and factory.
                let made = unsafe {
                    self.factory.CreateSwapChainForComposition(
                        &self.device,
                        &desc,
                        None::<&IDXGIOutput>,
                    )
                };
                if let Ok(sc) = made {
                    return Some((sc, flags));
                }
            }
        }
        None
    }

    /// Swap chain flags to try, best first: a frame-latency waitable object,
    /// else none (adapters / systems that refuse it).
    const SWAP_FLAGS: [u32; 2] = [
        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        0,
    ];

    /// Limits the queue to one frame and returns the swap chain's latency
    /// waitable object, when it was created with one.
    fn latency_object(swapchain: &IDXGISwapChain1, flags: u32) -> Option<HANDLE> {
        if flags & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32 == 0 {
            return None;
        }
        let sc2 = swapchain.cast::<IDXGISwapChain2>().ok()?;
        // SAFETY: plain calls on a swap chain made with the waitable flag.
        unsafe {
            if sc2.SetMaximumFrameLatency(1).is_err() {
                return None;
            }
            let handle = sc2.GetFrameLatencyWaitableObject();
            (!handle.is_invalid()).then_some(handle)
        }
    }

    fn swapchain_desc(
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        effect: DXGI_SWAP_EFFECT,
        composition: bool,
        flags: u32,
    ) -> DXGI_SWAP_CHAIN_DESC1 {
        DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: format,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: effect,
            AlphaMode: if composition {
                DXGI_ALPHA_MODE_IGNORE
            } else {
                DXGI_ALPHA_MODE_UNSPECIFIED
            },
            Flags: flags,
        }
    }

    #[allow(clippy::type_complexity)]
    fn composition_swapchain(
        &self,
        hwnd: HWND,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Option<(
        (IDXGISwapChain1, u32),
        (
            IDCompositionDevice,
            IDCompositionTarget,
            IDCompositionVisual,
        ),
    )> {
        let create = DCOMP
            .get_or_init(|| {
                load_system::<DCompositionCreateDeviceFn>(
                    "dcomp.dll",
                    b"DCompositionCreateDevice\0",
                )
            })
            .as_ref()
            .ok()?;
        // SAFETY: DirectComposition / DXGI calls with owned results.
        unsafe {
            let dxgi_device: IDXGIDevice = self.device.cast().ok()?;
            let mut raw = std::ptr::null_mut();
            (create.func)(dxgi_device.as_raw(), &IDCompositionDevice::IID, &mut raw)
                .ok()
                .ok()?;
            if raw.is_null() {
                return None;
            }
            let dcomp = IDCompositionDevice::from_raw(raw);
            let target = dcomp.CreateTargetForHwnd(hwnd, true).ok()?;
            let visual = dcomp.CreateVisual().ok()?;
            let mut swapchain = None;
            'create: for effect in [
                DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            ] {
                for flags in Self::SWAP_FLAGS {
                    let desc = Self::swapchain_desc(width, height, format, effect, true, flags);
                    if let Ok(sc) = self.factory.CreateSwapChainForComposition(
                        &self.device,
                        &desc,
                        None::<&IDXGIOutput>,
                    ) {
                        swapchain = Some((sc, flags));
                        break 'create;
                    }
                }
            }
            let (swapchain, flags) = swapchain?;
            visual.SetContent(&swapchain).ok()?;
            target.SetRoot(&visual).ok()?;
            dcomp.Commit().ok()?;
            Some(((swapchain, flags), (dcomp, target, visual)))
        }
    }

    /// A flip-model swap chain for `hwnd` and the flags it was made with.
    fn hwnd_swapchain(
        &self,
        hwnd: HWND,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<(IDXGISwapChain1, u32)> {
        let mut last = None;
        for effect in [
            DXGI_SWAP_EFFECT_FLIP_DISCARD,
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        ] {
            for flags in Self::SWAP_FLAGS {
                let desc = Self::swapchain_desc(width, height, format, effect, false, flags);
                // SAFETY: swap chain creation for a window of this process.
                match unsafe {
                    self.factory.CreateSwapChainForHwnd(
                        &self.device,
                        hwnd,
                        &desc,
                        None,
                        None::<&IDXGIOutput>,
                    )
                } {
                    Ok(sc) => return Ok((sc, flags)),
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(render_err(
            "CreateSwapChainForHwnd",
            last.unwrap_or_else(windows::core::Error::empty),
        ))
    }

    fn create_back_buffer_view(&mut self) -> Result<()> {
        let Target::Window(window) = &self.target else {
            return Ok(());
        };
        // SAFETY: buffer 0 of a flip-model swap chain is the back buffer.
        unsafe {
            let back: ID3D11Texture2D = window
                .swapchain
                .GetBuffer(0)
                .map_err(|e| render_err("IDXGISwapChain::GetBuffer", e))?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&back, None, Some(&mut rtv))
                .map_err(|e| render_err("CreateRenderTargetView", e))?;
            self.rtv = rtv;
        }
        Ok(())
    }

    /// Resizes the swap chain (window) or the internal and shared textures
    /// to `width` x `height` physical pixels. A lost device is recreated.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.resize_inner(width, height, true)
    }

    fn resize_inner(&mut self, width: u32, height: u32, recover: bool) -> Result<()> {
        let (width, height) = (width.max(1), height.max(1));
        if width == self.width && height == self.height && self.rtv.is_some() {
            return Ok(());
        }
        match &mut self.target {
            Target::Window(window) => {
                // A new size (a minimised window restored): draw again
                // without waiting for the next occlusion probe.
                window.occluded = false;
                let format = window.format;
                let flags = DXGI_SWAP_CHAIN_FLAG(window.flags as i32);
                let swapchain = window.swapchain.clone();
                self.release_back_buffer();
                // SAFETY: no view of the back buffers is alive any more.
                let resized = unsafe { swapchain.ResizeBuffers(0, width, height, format, flags) };
                drop(swapchain);
                if let Err(e) = resized {
                    if recover && is_device_lost(e.code()) {
                        self.device_lost = Some(e.code());
                        self.recover_device()?;
                        return self.resize_inner(width, height, false);
                    }
                    return Err(render_err("IDXGISwapChain::ResizeBuffers", e));
                }
                self.width = width;
                self.height = height;
                self.create_back_buffer_view()
            }
            Target::Offscreen | Target::Shared(_) => {
                self.width = width;
                self.height = height;
                self.create_internal_target()
            }
        }
    }

    fn release_back_buffer(&mut self) {
        self.rtv = None;
        // SAFETY: unbinds everything so DXGI can release the buffers.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }

    /// The internal BGRA8 target (and the shared texture in texture mode).
    fn create_internal_target(&mut self) -> Result<()> {
        // SAFETY: resource creation on a live device.
        unsafe {
            let mut internal = None;
            self.device
                .CreateTexture2D(
                    &texture_desc(
                        self.width,
                        self.height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                        0,
                    ),
                    None,
                    Some(&mut internal),
                )
                .map_err(|e| render_err("CreateTexture2D (target)", e))?;
            let internal: ID3D11Texture2D =
                internal.ok_or_else(|| PlayerError::Render("D3D11: no target texture".into()))?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&internal, None, Some(&mut rtv))
                .map_err(|e| render_err("CreateRenderTargetView", e))?;
            self.rtv = rtv;
            self.internal = Some(internal);
            if let Target::Shared(shared) = &mut self.target {
                let mut texture = None;
                self.device
                    .CreateTexture2D(
                        &texture_desc(
                            self.width,
                            self.height,
                            DXGI_FORMAT_B8G8R8A8_UNORM,
                            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                            D3D11_RESOURCE_MISC_SHARED.0 as u32,
                        ),
                        None,
                        Some(&mut texture),
                    )
                    .map_err(|e| render_err("CreateTexture2D (shared)", e))?;
                let texture: ID3D11Texture2D = texture
                    .ok_or_else(|| PlayerError::Render("D3D11: no shared texture".into()))?;
                let handle = texture
                    .cast::<IDXGIResource>()
                    .and_then(|r| r.GetSharedHandle())
                    .map_err(|e| render_err("IDXGIResource::GetSharedHandle", e))?;
                let mut query = None;
                self.device
                    .CreateQuery(
                        &D3D11_QUERY_DESC {
                            Query: D3D11_QUERY_EVENT,
                            MiscFlags: 0,
                        },
                        Some(&mut query),
                    )
                    .map_err(|e| render_err("CreateQuery", e))?;
                let query =
                    query.ok_or_else(|| PlayerError::Render("D3D11: no event query".into()))?;
                *shared = Some(SharedTarget {
                    texture,
                    handle,
                    query,
                    ready: false,
                });
            }
        }
        Ok(())
    }

    /// Picture controls, HDR mapping and scaling from the next draw on
    /// (clamped; heavy passes stay off on WARP).
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.settings = settings.clamped();
        if self.warp {
            self.settings = reduced_settings(self.settings);
        }
    }

    /// The settings in use (already clamped).
    pub fn settings(&self) -> VideoRenderSettings {
        self.settings
    }

    /// Forces the HDR source peak in nits (`None`: from the metadata).
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.forced_peak = nits.filter(|n| n.is_finite() && *n > 0.0);
    }

    /// How the last picture was drawn.
    pub fn draw_info(&self) -> DrawInfo {
        self.draw_info
    }

    /// The presenter renders on the CPU (WARP / Microsoft Basic Render
    /// Driver): heavy shader passes are off.
    pub fn is_warp(&self) -> bool {
        self.warp
    }

    /// Description of the adapter the presenter renders on.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Pictures presented so far.
    pub fn frames_presented(&self) -> u64 {
        self.frames_presented
    }

    /// The app's "HDR output" setting: off keeps the surface SDR (HDR
    /// streams tone-mapped), on lets [`set_hdr_output`](Self::set_hdr_output)
    /// switch to HDR10; `VEYLO_HDR=off` wins over it. Takes effect with the
    /// next `set_hdr_output`.
    pub fn set_hdr_setting(&mut self, on: bool) {
        self.hdr_pref = HdrPref::with_setting(HdrPref::from_env(), on);
    }

    /// Whether the window surface is HDR10 now.
    pub fn output_hdr_pq(&self) -> bool {
        self.output_pq
    }

    /// How the picture goes out after the last
    /// [`set_hdr_output`](Self::set_hdr_output): HDR10, or SDR with the
    /// reason an HDR stream is tone-mapped.
    pub fn hdr_output(&self) -> HdrOutput {
        self.hdr_output
    }

    /// The display's SDR white level in HDR mode, in nits (0: unknown or
    /// not in HDR), and its peak.
    pub fn display_levels(&self) -> (f32, f32) {
        self.display_seen
            .map_or((0.0, 0.0), |d| (d.sdr_white_nits, d.peak_nits))
    }

    /// The decoder's textures can be drawn without a copy: the presenter
    /// is on the shared device.
    pub fn draws_decoder_textures(&self) -> bool {
        self.shared.is_some()
    }

    /// Looks at the display under the window again (at most twice a
    /// second): after the window moved to another display, or the
    /// display's HDR mode or SDR white level changed, the HDR output is
    /// decided anew. Returns whether it changed.
    pub fn refresh_display(&mut self) -> bool {
        const EVERY: Duration = Duration::from_millis(500);
        if !matches!(self.target, Target::Window(_)) || self.display_checked.elapsed() < EVERY {
            return false;
        }
        self.display_checked = Instant::now();
        let now = self.display();
        if now == self.display_seen {
            return false;
        }
        let Some((hdr, transfer)) = self.hdr_request else {
            self.display_seen = now;
            return false;
        };
        let before = (self.output_pq, self.hdr_output);
        self.set_hdr_output(hdr, transfer);
        let changed = before != (self.output_pq, self.hdr_output);
        if changed {
            log::info!(
                "d3d11: display changed: picture output is now {}",
                self.hdr_output.describe()
            );
        }
        changed
    }

    /// The display under the window, as DXGI describes it now. A factory caches its outputs'
    /// state, so the device's own one is only used while it is still current (displays and HDR
    /// modes change under a running player).
    fn display(&self) -> Option<DisplayInfo> {
        match &self.target {
            Target::Window(w) => {
                let own: IDXGIFactory1 = self.factory.cast().ok()?;
                // SAFETY: plain DXGI factory queries with owned results.
                let factory = if unsafe { own.IsCurrent() }.as_bool() {
                    own
                } else {
                    unsafe { windows::Win32::Graphics::Dxgi::CreateDXGIFactory1::<IDXGIFactory1>() }
                        .ok()?
                };
                display_for_window(&factory, w.hwnd)
            }
            _ => None,
        }
    }

    /// Switches a window surface between HDR10 (`R10G10B10A2`, ST 2084 /
    /// BT.2020) and SDR (`B8G8R8A8`, sRGB / BT.709). HDR10 needs `hdr`,
    /// the window's `hdr_allowed`, Windows HDR on for the display and the
    /// swap chain's support; otherwise the surface is SDR. `transfer` is
    /// the content's (HLG is converted to PQ on an HDR10 surface).
    /// Shared and offscreen targets are always SDR.
    pub fn set_hdr_output(&mut self, hdr: bool, transfer: TransferFunction) -> HdrSurfaceState {
        self.hdr_request = Some((hdr, transfer));
        let found = self.display();
        self.display_seen = found;
        self.display_checked = Instant::now();
        let display = found.unwrap_or_default();
        let is_window = matches!(self.target, Target::Window(_));
        let decision = hdr_policy::decide(
            if hdr { transfer } else { TransferFunction::Sdr },
            found.map(|d| DisplayHdr {
                hdr: d.hdr,
                peak_nits: d.peak_nits,
                sdr_white_nits: d.sdr_white_nits,
            }),
            self.hdr_pref,
            is_window,
        );
        self.hdr_output = decision;
        let hdr = decision.is_hdr();
        let Target::Window(window) = &self.target else {
            self.output_pq = false;
            return HdrSurfaceState {
                hdr_active: false,
                transfer: TransferFunction::Sdr,
                peak_nits: 0.0,
                wide_gamut: false,
                depth: 8,
            };
        };
        let swapchain = window.swapchain.clone();
        let sc3 = swapchain.cast::<IDXGISwapChain3>().ok();
        let supports_pq = sc3.as_ref().is_some_and(|sc| {
            // SAFETY: plain capability query.
            unsafe { sc.CheckColorSpaceSupport(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) }
                .is_ok_and(|f| f & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 != 0)
        });
        let want_pq = hdr && window.hdr_allowed && display.hdr && supports_pq;
        let format = if want_pq {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        let mut active = want_pq;
        if format != window.format {
            let flags = DXGI_SWAP_CHAIN_FLAG(window.flags as i32);
            self.release_back_buffer();
            // SAFETY: no view of the back buffers is alive any more.
            let resized = unsafe {
                swapchain.ResizeBuffers(0, self.width.max(1), self.height.max(1), format, flags)
            };
            if let Target::Window(window) = &mut self.target {
                match &resized {
                    Ok(()) => {
                        window.format = format;
                        window.hdr_metadata = None;
                    }
                    Err(e) => {
                        active = false;
                        if is_device_lost(e.code()) {
                            // Recreated before the next draw, which asks
                            // for this mode again.
                            self.device_lost = Some(e.code());
                        }
                    }
                }
            }
            if self.create_back_buffer_view().is_err() {
                active = false;
            }
        }
        if let (Some(sc3), Target::Window(window)) = (&sc3, &self.target) {
            let space = if active && window.format == DXGI_FORMAT_R10G10B10A2_UNORM {
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
            } else {
                active = false;
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            // SAFETY: plain swap chain call.
            if unsafe { sc3.SetColorSpace1(space) }.is_err() {
                active = false;
            }
        }
        self.output_pq = active;
        if hdr && !active {
            self.hdr_output = HdrOutput::Sdr(HdrDeclined::SurfaceRefused);
        }
        HdrSurfaceState {
            hdr_active: active,
            transfer: if active {
                TransferFunction::Pq
            } else {
                TransferFunction::Sdr
            },
            peak_nits: display.peak_nits,
            wide_gamut: display.wide_gamut,
            depth: if active {
                10
            } else if display.bits > 0 {
                display.bits.min(8)
            } else {
                8
            },
        }
    }

    /// Puts `dovi`'s reshaping in `cbuffer Dovi` unless it holds it
    /// already (reshaping changes per scene, not per frame).
    fn upload_dovi(&mut self, dovi: &Arc<DoviReshape>) -> bool {
        let data = dovi.gpu_data();
        if data.len() * 16 != DOVI_BYTES as usize {
            return false;
        }
        let held = self
            .dovi_held
            .as_ref()
            .is_some_and(|h| Arc::ptr_eq(h, dovi) || h.gpu_data() == data);
        if !held {
            // SAFETY: the whole of a live DEFAULT constant buffer, from
            // DOVI_BYTES of data.
            unsafe {
                self.context
                    .UpdateSubresource(&self.dovi, 0, None, data.as_ptr().cast(), 0, 0);
            }
            self.dovi_held = Some(Arc::clone(dovi));
        }
        true
    }

    /// Hands the picture's static HDR metadata to DXGI (HDR10 surface).
    fn update_hdr_metadata(&mut self, hdr_metadata: &HdrMetadata, peak: f32) {
        if !self.output_pq {
            return;
        }
        let Target::Window(window) = &mut self.target else {
            return;
        };
        let metadata = hdr10_metadata(hdr_metadata, peak);
        if window.hdr_metadata == Some(metadata) {
            return;
        }
        if let Ok(sc4) = window.swapchain.cast::<IDXGISwapChain4>() {
            // SAFETY: the bytes of a plain repr(C) struct.
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&metadata as *const DXGI_HDR_METADATA_HDR10).cast::<u8>(),
                    std::mem::size_of::<DXGI_HDR_METADATA_HDR10>(),
                )
            };
            // SAFETY: plain swap chain call.
            if unsafe { sc4.SetHDRMetaData(DXGI_HDR_METADATA_TYPE_HDR10, Some(bytes)) }.is_ok() {
                window.hdr_metadata = Some(metadata);
            }
        }
    }

    /// Uploads `frame`'s planes, (re)creating textures on a format or size
    /// change. Skipped when the textures already hold this very picture
    /// (a resize or a settings change while paused redraws it).
    fn upload(&mut self, frame: &VideoFrame) -> Result<()> {
        let (w, h) = (frame.width, frame.height);
        if w == 0 || h == 0 {
            return Err(PlayerError::Render("D3D11: empty picture".into()));
        }
        let identity = UploadIdentity::of(frame);
        let reuse = self
            .planes
            .as_ref()
            .is_some_and(|p| p.format == frame.format && p.width == w && p.height == h);
        if reuse && self.last_upload == Some(identity) {
            return Ok(());
        }
        self.last_upload = None;
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (y_format, uv_format, y_bpp, uv_bpp) = match frame.format {
            PixelFormat::Nv12 => (DXGI_FORMAT_R8_UNORM, Some(DXGI_FORMAT_R8G8_UNORM), 1, 2),
            PixelFormat::P010 => (DXGI_FORMAT_R16_UNORM, Some(DXGI_FORMAT_R16G16_UNORM), 2, 4),
            PixelFormat::Rgba8 => (DXGI_FORMAT_R8G8B8A8_UNORM, None, 4, 0),
        };
        // Check both planes before touching any texture.
        let row_bytes = (w * y_bpp) as usize;
        let y_stride = if frame.y_stride == 0 {
            row_bytes
        } else {
            frame.y_stride as usize
        };
        check_plane(&frame.y_plane, y_stride, row_bytes, h as usize, "luma")?;
        let uv_layout = if uv_format.is_some() {
            let row_bytes = (cw * uv_bpp) as usize;
            let uv_stride = if frame.uv_stride == 0 {
                row_bytes
            } else {
                frame.uv_stride as usize
            };
            check_plane(&frame.uv_plane, uv_stride, row_bytes, ch as usize, "chroma")?;
            Some((uv_stride, row_bytes))
        } else {
            None
        };
        if !reuse {
            self.planes = None;
            // On UMA GPUs dynamic textures take a CPU write straight into
            // GPU-visible memory (Map WRITE_DISCARD, renamed per frame by
            // the driver) instead of UpdateSubresource's extra staging
            // copy. Discrete GPUs sample VRAM copies (`dynamic_planes`).
            let planes = if self.dynamic_planes {
                match self.make_planes(frame.format, (w, h), y_format, uv_format, true) {
                    Ok(planes) => planes,
                    Err(e) => {
                        log::debug!(
                            "d3d11: dynamic plane textures refused ({e}); using default ones"
                        );
                        self.make_planes(frame.format, (w, h), y_format, uv_format, false)?
                    }
                }
            } else {
                self.make_planes(frame.format, (w, h), y_format, uv_format, false)?
            };
            self.planes = Some(planes);
        }
        let Some(planes) = &self.planes else {
            return Err(PlayerError::Render("D3D11: no planes".into()));
        };
        self.write_plane(
            &planes.y.0,
            planes.dynamic,
            &frame.y_plane,
            y_stride,
            row_bytes,
            h as usize,
        )?;
        if let (Some((texture, _)), Some((uv_stride, uv_row))) = (&planes.uv, uv_layout) {
            self.write_plane(
                texture,
                planes.dynamic,
                &frame.uv_plane,
                uv_stride,
                uv_row,
                ch as usize,
            )?;
        }
        self.last_upload = Some(identity);
        Ok(())
    }

    fn make_planes(
        &self,
        format: PixelFormat,
        (w, h): (u32, u32),
        y_format: DXGI_FORMAT,
        uv_format: Option<DXGI_FORMAT>,
        dynamic: bool,
    ) -> Result<Planes> {
        let y = self.plane_texture(w, h, y_format, dynamic)?;
        let uv = match uv_format {
            Some(f) => Some(self.plane_texture(w.div_ceil(2), h.div_ceil(2), f, dynamic)?),
            None => None,
        };
        Ok(Planes {
            format,
            width: w,
            height: h,
            y,
            uv,
            dynamic,
        })
    }

    /// Writes `rows` rows of `row_bytes` bytes, `stride` apart in `data`
    /// (checked by [`check_plane`]), into a plane texture.
    fn write_plane(
        &self,
        texture: &ID3D11Texture2D,
        dynamic: bool,
        data: &[u8],
        stride: usize,
        row_bytes: usize,
        rows: usize,
    ) -> Result<()> {
        if !dynamic {
            // SAFETY: the source covers `rows` rows of `stride` bytes.
            unsafe {
                self.context.UpdateSubresource(
                    texture,
                    0,
                    None,
                    data.as_ptr().cast(),
                    stride as u32,
                    0,
                );
            }
            return Ok(());
        }
        // SAFETY: WRITE_DISCARD maps the whole subresource: `rows` rows of
        // `RowPitch` (>= row_bytes) bytes; the source holds `rows` rows of
        // `stride` bytes (checked), the last one at least `row_bytes`.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(texture, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| render_err("Map (plane)", e))?;
            let dst = mapped.pData.cast::<u8>();
            let pitch = mapped.RowPitch as usize;
            if pitch == stride {
                std::ptr::copy_nonoverlapping(data.as_ptr(), dst, stride * (rows - 1) + row_bytes);
            } else {
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        data.as_ptr().add(row * stride),
                        dst.add(row * pitch),
                        row_bytes,
                    );
                }
            }
            self.context.Unmap(texture, 0);
        }
        Ok(())
    }

    fn plane_texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        dynamic: bool,
    ) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let mut desc = texture_desc(w, h, format, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0);
        if dynamic {
            desc.Usage = D3D11_USAGE_DYNAMIC;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE.0 as u32;
        }
        // SAFETY: resource creation on a live device.
        unsafe {
            let mut texture = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|e| render_err("CreateTexture2D (plane)", e))?;
            let texture: ID3D11Texture2D =
                texture.ok_or_else(|| PlayerError::Render("D3D11: no plane texture".into()))?;
            let mut srv = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut srv))
                .map_err(|e| render_err("CreateShaderResourceView", e))?;
            let srv = srv.ok_or_else(|| PlayerError::Render("D3D11: no shader view".into()))?;
            Ok((texture, srv))
        }
    }

    /// Makes sure the target is `width` x `height` (0 keeps the current
    /// size) and has a render target view.
    fn ensure_target(&mut self, width: u32, height: u32) -> Result<()> {
        let width = if width == 0 { self.width } else { width };
        let height = if height == 0 { self.height } else { height };
        if width != self.width || height != self.height || self.rtv.is_none() {
            self.resize(width, height)?;
        }
        Ok(())
    }

    /// Draws `frame` into a `width` x `height` target, scaled per `fit`
    /// and the view settings. Call [`present`](Self::present) to show it.
    pub fn render_frame(
        &mut self,
        frame: &VideoFrame,
        width: u32,
        height: u32,
        fit: FitMode,
    ) -> Result<()> {
        let meta = PictureMeta {
            width: frame.width,
            height: frame.height,
            format: frame.format,
            color_space: frame.color_space,
            transfer: frame.transfer,
            color_range: frame.color_range,
            hdr_metadata: &frame.hdr_metadata,
            sar: frame.sar,
            rotation_deg: frame.rotation_deg,
            dovi: frame.dovi.as_ref(),
        };
        self.render_picture(Source::Cpu(frame), meta, width, height, fit)
    }

    /// Draws a hardware decoder's picture straight from its Direct3D 11
    /// texture (no copy to system memory, no upload), like
    /// [`render_frame`](Self::render_frame). Needs a presenter on the
    /// device shared with the decoder
    /// ([`draws_decoder_textures`](Self::draws_decoder_textures)).
    pub fn render_texture_frame(
        &mut self,
        frame: &ZeroCopyFrame,
        width: u32,
        height: u32,
        fit: FitMode,
    ) -> Result<()> {
        let Some(picture) = frame.dmabuf.d3d11.as_ref() else {
            return Err(PlayerError::Render(
                "D3D11: the frame carries no texture".into(),
            ));
        };
        let meta = PictureMeta {
            width: frame.display_width,
            height: frame.display_height,
            format: frame.format,
            color_space: frame.color_space,
            transfer: frame.transfer,
            color_range: frame.color_range,
            hdr_metadata: &frame.hdr_metadata,
            sar: frame.sar,
            rotation_deg: frame.rotation_deg,
            dovi: frame.dovi.as_ref(),
        };
        self.render_picture(Source::Texture(picture), meta, width, height, fit)
    }

    fn render_picture(
        &mut self,
        source: Source<'_>,
        frame: PictureMeta<'_>,
        width: u32,
        height: u32,
        fit: FitMode,
    ) -> Result<()> {
        self.ensure_device()?;
        self.ensure_target(width, height)?;
        if self.skip_occluded() {
            return Ok(());
        }
        self.wait_for_swap_chain();
        let started = Instant::now();
        // Picture UV to texture UV: the whole of uploaded planes, the
        // visible part of a decoder texture.
        let (src, path) = match source {
            Source::Cpu(cpu) => {
                self.bound_texture = None;
                self.upload(cpu)?;
                ([1.0, 1.0, 0.0, 0.0], DrawPath::CpuUpload)
            }
            Source::Texture(picture) => (
                self.bind_texture(picture, frame)?,
                DrawPath::DmaBuf(if picture.is_detached() {
                    DmaBufImportPath::D3d11GpuCopy
                } else {
                    DmaBufImportPath::D3d11Texture
                }),
            ),
        };
        let prepare_ms = started.elapsed().as_secs_f32() * 1000.0;
        let from_texture = matches!(source, Source::Texture(_));

        let settings = self.settings;
        let transfer = effective_transfer(frame.color_space, frame.transfer);
        let hdr_picture = transfer != TransferFunction::Sdr;
        // Dolby Vision: the tone curve follows the RPU's scene peak (L1);
        // the HDR10 surface gets the RPU's static values (L6) where the
        // stream has none, not the per-scene ones.
        let dovi = frame
            .dovi
            .filter(|_| frame.color_space == ColorSpace::DolbyVisionIpt);
        let tone_metadata =
            tone_mapping_metadata(frame.color_space, frame.hdr_metadata, dovi.map(|d| &**d));
        let static_metadata = frame.dovi.map_or(*frame.hdr_metadata, |d| {
            frame.hdr_metadata.merge_fallback(&d.hdr_metadata())
        });
        let peak = if self.output_pq {
            source_peak_nits(transfer, &tone_metadata, self.forced_peak)
        } else {
            unmeasured_peak_nits(transfer, &tone_metadata, self.forced_peak)
        };
        let static_peak = source_peak_nits(transfer, &static_metadata, self.forced_peak);
        let dovi_on = dovi.is_some_and(|d| self.upload_dovi(d));
        let surface = (self.width, self.height);
        let picture = (frame.width, frame.height);
        let params = RenderParams::new(frame.format, frame.color_space, picture, surface, fit)
            .with_transfer(transfer)
            .with_peak_nits(peak)
            .with_color_range(frame.color_range)
            .with_view(
                picture,
                frame.sar,
                frame.rotation_deg,
                surface,
                fit,
                &settings,
            )
            .with_settings(&settings)
            .bicubic_only_when_enlarging(picture, surface);
        let ref_white = params.ref_white_nits.max(1.0);
        let peak_nits = params.peak_nits.max(ref_white);
        let (cw, ch) = (frame.width.div_ceil(2), frame.height.div_ceil(2));
        let dither_lsb = if self.output_pq {
            1.0 / 1023.0
        } else {
            1.0 / 255.0
        };
        // An SDR picture inside the HDR10 surface sits where Windows puts
        // SDR white on this display (the BT.2408 level when it is unknown).
        let sdr_white = hdr_policy::sdr_white_scale(
            self.display_seen.map_or(0.0, |d| d.sdr_white_nits),
            SDR_REFERENCE_WHITE_NITS,
            1.0,
        );
        let shader = ShaderParams {
            transform: [
                params.scale_x,
                params.scale_y,
                params.offset_x,
                params.offset_y,
            ],
            luma_bounds: texel_bounds(frame.width, frame.height),
            chroma_bounds: texel_bounds(cw, ch),
            bcsg: [
                params.brightness,
                params.contrast,
                params.saturation,
                params.gamma,
            ],
            tone: [
                ref_white,
                peak_nits,
                nits_to_pq(peak_nits),
                nits_to_pq(ref_white),
            ],
            tex: [
                frame.width as f32,
                frame.height as f32,
                cw as f32,
                ch as f32,
            ],
            enh: [settings.sharpness, settings.deband, dither_lsb, sdr_white],
            mode0: [
                params.format_mode as i32,
                params.color_space as i32,
                params.transfer as i32,
                params.hdr_mode as i32,
            ],
            mode1: [
                params.output_gamut as i32,
                params.perceptual_gamut as i32,
                params.color_range as i32,
                params.rotation as i32,
            ],
            mode2: [
                params.high_quality as i32,
                i32::from(self.output_pq),
                i32::from(from_texture),
                i32::from(dovi_on),
            ],
            src,
        };
        self.update_hdr_metadata(&static_metadata, static_peak);
        self.draw(&shader)?;
        self.last_shader = Some(shader);
        self.draw_info = DrawInfo {
            path,
            upload_ms: if from_texture { 0.0 } else { prepare_ms },
            import_ms: if from_texture { prepare_ms } else { 0.0 },
            gpu_ms: None,
            tone_map: settings.hdr_tone_map,
            passthrough: hdr_picture
                && (self.output_pq || settings.hdr_tone_map == HdrToneMapMode::Passthrough),
            target_nits: if self.output_pq {
                PQ_DEFAULT_PEAK_NITS.min(peak)
            } else {
                ref_white
            },
            source_peak_nits: if hdr_picture { peak_nits } else { ref_white },
            output_gamut: if self.output_pq {
                OutputGamut::Bt709
            } else {
                settings.output_gamut
            },
            perceptual_gamut: settings.perceptual_gamut,
            ten_bit_upload: frame.format == PixelFormat::P010,
        };
        Ok(())
    }

    /// Points the next draw at `picture`'s texture slice and returns the
    /// mapping from picture UV to its texture UV (scale.xy, offset.zw).
    /// The views of a slice are kept: decoders cycle through a small pool.
    fn bind_texture(&mut self, picture: &D3d11Picture, meta: PictureMeta<'_>) -> Result<[f32; 4]> {
        let on_this_device = self
            .shared
            .as_ref()
            .is_some_and(|shared| Arc::ptr_eq(shared, picture.device()));
        if !on_this_device {
            return Err(PlayerError::Render(
                "D3D11: the picture's texture is on another device".into(),
            ));
        }
        let Some(texture) = picture.texture() else {
            return Err(PlayerError::Render(
                "D3D11: the picture has no texture".into(),
            ));
        };
        let (luma_format, chroma_format) = match picture.pixel_format() {
            Some(PixelFormat::Nv12) => (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM),
            Some(PixelFormat::P010) => (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM),
            _ => {
                return Err(PlayerError::Render(
                    "D3D11: the picture's texture is neither NV12 nor P010".into(),
                ))
            }
        };
        let (coded_w, coded_h) = picture.coded_size();
        let (x, y, w, h) = picture.crop();
        if coded_w == 0 || coded_h == 0 || w != meta.width || h != meta.height {
            return Err(PlayerError::Render(
                "D3D11: the picture's texture does not match its size".into(),
            ));
        }
        let key = (texture.as_raw() as usize, picture.index());
        let views = match self.texture_views.iter().position(|v| v.key == key) {
            Some(at) => {
                // Most recently drawn last.
                let views = self.texture_views.remove(at);
                self.texture_views.push(views);
                self.texture_views.last()
            }
            None => {
                let view = |format: DXGI_FORMAT| -> Result<ID3D11ShaderResourceView> {
                    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                                MostDetailedMip: 0,
                                MipLevels: 1,
                                FirstArraySlice: picture.index(),
                                ArraySize: 1,
                            },
                        },
                    };
                    let mut srv = None;
                    // SAFETY: a view of one plane of a live texture.
                    unsafe {
                        self.device
                            .CreateShaderResourceView(texture, Some(&desc), Some(&mut srv))
                    }
                    .map_err(|e| render_err("CreateShaderResourceView (decoder texture)", e))?;
                    srv.ok_or_else(|| PlayerError::Render("D3D11: no shader view".into()))
                };
                let (luma, chroma) = (view(luma_format)?, view(chroma_format)?);
                if self.texture_views.len() >= TEXTURE_VIEWS_KEPT {
                    self.texture_views.remove(0);
                }
                self.texture_views.push(TextureViews { key, luma, chroma });
                self.texture_views.last()
            }
        };
        let Some(views) = views else {
            return Err(PlayerError::Render("D3D11: no shader view".into()));
        };
        self.bound_texture = Some((views.luma.clone(), views.chroma.clone()));
        Ok([
            w as f32 / coded_w as f32,
            h as f32 / coded_h as f32,
            x as f32 / coded_w as f32,
            y as f32 / coded_h as f32,
        ])
    }

    /// Lets go of every decoder texture (views kept for redraws hold
    /// them): at the end of a session, so the decoder's pool can go.
    pub fn release_textures(&mut self) {
        self.texture_views.clear();
        self.bound_texture = None;
        self.last_shader = None;
        // SAFETY: unbinds the views from the pipeline.
        unsafe {
            self.context.PSSetShaderResources(0, Some(&[None, None]));
        }
    }

    /// The picture as last drawn, drawn once more into a BGRA8 texture
    /// and read back as tightly packed RGBA8 (`width`, `height`, bytes):
    /// for the picture test, which cannot screenshot the layer under the
    /// interface. `None` before the first picture.
    pub fn capture(&mut self) -> Result<Option<(u32, u32, Vec<u8>)>> {
        let Some(shader) = self.last_shader else {
            return Ok(None);
        };
        if self.planes.is_none() && self.bound_texture.is_none() {
            return Ok(None);
        }
        let (w, h) = (self.width.max(1), self.height.max(1));
        // SAFETY: resource creation, a draw and a mapped read on live
        // objects; the mapped rows are read within `RowPitch`.
        unsafe {
            let mut target = None;
            self.device
                .CreateTexture2D(
                    &texture_desc(
                        w,
                        h,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        D3D11_BIND_RENDER_TARGET.0 as u32,
                        0,
                    ),
                    None,
                    Some(&mut target),
                )
                .map_err(|e| render_err("CreateTexture2D (capture)", e))?;
            let target: ID3D11Texture2D =
                target.ok_or_else(|| PlayerError::Render("D3D11: no capture texture".into()))?;
            let mut view = None;
            self.device
                .CreateRenderTargetView(&target, None, Some(&mut view))
                .map_err(|e| render_err("CreateRenderTargetView (capture)", e))?;
            let saved = std::mem::replace(&mut self.rtv, view);
            self.context
                .ClearRenderTargetView(self.rtv.as_ref(), &[0.0, 0.0, 0.0, 1.0]);
            let drawn = self.draw(&shader);
            self.rtv = saved;
            drawn?;
            let mut desc = texture_desc(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0, 0);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.CPUAccessFlags =
                windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(|e| render_err("CreateTexture2D (staging)", e))?;
            let staging: ID3D11Texture2D =
                staging.ok_or_else(|| PlayerError::Render("D3D11: no staging texture".into()))?;
            self.context.CopyResource(&staging, &target);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| render_err("Map (capture)", e))?;
            let pitch = mapped.RowPitch as usize;
            let row_bytes = w as usize * 4;
            let mut rgba = Vec::with_capacity(row_bytes * h as usize);
            if !mapped.pData.is_null() && pitch >= row_bytes {
                for row in 0..h as usize {
                    let line = std::slice::from_raw_parts(
                        mapped.pData.cast::<u8>().add(row * pitch),
                        row_bytes,
                    );
                    for px in line.chunks_exact(4) {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                }
            }
            self.context.Unmap(&staging, 0);
            if rgba.len() != row_bytes * h as usize {
                return Err(PlayerError::Render("D3D11: capture read nothing".into()));
            }
            Ok(Some((w, h, rgba)))
        }
    }

    /// Waits (bounded) until the window's swap chain can take a frame, once
    /// per presented frame, so the picture is drawn as late as possible
    /// and shown on the next refresh instead of queuing behind others.
    fn wait_for_swap_chain(&mut self) {
        let Target::Window(window) = &mut self.target else {
            return;
        };
        let Some(handle) = window.latency else {
            return;
        };
        if window.latency_waited {
            return;
        }
        window.latency_waited = true;
        // SAFETY: a live waitable handle owned by the window target.
        let _ = unsafe { WaitForSingleObjectEx(handle, LATENCY_WAIT_MS, false) };
    }

    /// While the window is occluded, `true`: skip this frame's upload and
    /// draw (and its present). A `DXGI_PRESENT_TEST` present probes at most
    /// every [`OCCLUSION_PROBE_INTERVAL`]; once the window shows again (or
    /// is resized) drawing resumes on that very frame.
    fn skip_occluded(&mut self) -> bool {
        let Target::Window(window) = &mut self.target else {
            return false;
        };
        window.skipped_draw = false;
        if !window.occluded {
            return false;
        }
        let now = Instant::now();
        if now.saturating_duration_since(window.probed_at) >= OCCLUSION_PROBE_INTERVAL {
            window.probed_at = now;
            // SAFETY: a test present shows and queues nothing.
            let hr = unsafe { window.swapchain.Present(0, DXGI_PRESENT_TEST) };
            if hr != DXGI_STATUS_OCCLUDED {
                // Visible again (or failing: the real present reports it).
                window.occluded = false;
                log::debug!("d3d11: window visible again");
                return false;
            }
        }
        window.skipped_draw = true;
        true
    }

    /// Before a draw: notices a device removed since the last frame (also
    /// where nothing presents, like the shared texture), recreates a lost
    /// one, and attaches the window again if that failed before.
    fn ensure_device(&mut self) -> Result<()> {
        if self.device_lost.is_none() {
            // SAFETY: plain query; S_OK while the device works.
            if let Err(e) = unsafe { self.device.GetDeviceRemovedReason() } {
                self.device_lost = Some(e.code());
            } else if self.shared.as_ref().is_some_and(|s| s.is_lost()) {
                // The decoder found the shared device gone first.
                self.device_lost = Some(DXGI_ERROR_DEVICE_REMOVED);
            }
        }
        if self.device_lost.is_some() {
            return self.recover_device();
        }
        if let Some((hwnd, hdr_allowed)) = self.reattach.take() {
            self.attach_after_recovery(hwnd, hdr_allowed)?;
        }
        Ok(())
    }

    /// Recreates the device after a loss (driver update or crash, TDR,
    /// GPU removed), then everything made on it: the pipeline, the
    /// window's swap chain with its HDR mode (or the internal and shared
    /// textures). Shaders and planes follow on the next draw, which
    /// uploads the picture again. If no new device can be made yet, the
    /// loss stays noted and the next draw tries again.
    fn recover_device(&mut self) -> Result<()> {
        let lost = self.device_lost.unwrap_or(DXGI_ERROR_DEVICE_REMOVED);
        // SAFETY: plain query of the old device.
        let reason = unsafe { self.device.GetDeviceRemovedReason() }
            .err()
            .map_or(lost, |e| e.code());
        log::warn!(
            "d3d11: device lost on {} ({:#010x}, removed reason {:#010x}); recreating it",
            self.adapter_name,
            lost.0 as u32,
            reason.0 as u32
        );
        let bundle = match self.shared.take() {
            // The shared device: whoever notices the loss first marks it,
            // and decoder and presenter meet again on the next one.
            Some(old) => {
                old.mark_lost();
                let fresh = d3d11_windows::shared_device()
                    .map_err(|e| PlayerError::Render(format!("D3D11: {e}")));
                match fresh {
                    Ok(fresh) => {
                        let bundle = shared_bundle(&fresh);
                        self.shared = Some(fresh);
                        bundle?
                    }
                    Err(e) => {
                        self.shared = Some(old);
                        return Err(e);
                    }
                }
            }
            None => create_device(self.adapter_luid)?,
        };
        let pipeline = create_pipeline(&bundle)?;
        let window = match &self.target {
            Target::Window(w) => Some((w.hwnd, w.hdr_allowed)),
            _ => self.reattach.take(),
        };
        self.texture_views.clear();
        self.bound_texture = None;
        self.last_shader = None;
        // Release everything on the old device, the swap chain last: a
        // window takes one flip-model swap chain at a time, and D3D11 only
        // lets go of the back buffers once the context is cleared.
        self.rtv = None;
        self.internal = None;
        self.planes = None;
        self.last_upload = None;
        self.ps = None;
        self.ps_variants.clear();
        // SAFETY: unbinds and flushes the old context.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        self.target = match self.target {
            Target::Shared(_) => Target::Shared(None),
            Target::Window(_) | Target::Offscreen => Target::Offscreen,
        };
        self.output_pq = false;
        self.dynamic_planes = bundle.dynamic_planes();
        self.device = bundle.device;
        self.context = bundle.context;
        self.factory = bundle.factory;
        self.adapter_name = bundle.adapter_name;
        self.warp = bundle.warp;
        self.vs = pipeline.vs;
        self.ps_target = pipeline.ps_target;
        self.params = pipeline.params;
        self.dovi = pipeline.dovi;
        self.dovi_held = None;
        self.sampler = pipeline.sampler;
        self.rasterizer = pipeline.rasterizer;
        self.rasterizer_scissor = pipeline.rasterizer_scissor;
        self.device_lost = None;
        self.redraw_requested = true;
        // Heavy passes off if this is WARP now.
        self.set_settings(self.settings);
        log::info!("d3d11: device recreated on {}", self.adapter_name);
        match window {
            Some((hwnd, hdr_allowed)) => self.attach_after_recovery(hwnd, hdr_allowed),
            None if self.width > 0 && self.height > 0 => self.create_internal_target(),
            None => Ok(()),
        }
    }

    /// A new swap chain for `hwnd` on the recreated device, in the HDR
    /// mode asked for last; on failure tried again before the next draw.
    fn attach_after_recovery(&mut self, hwnd: HWND, hdr_allowed: bool) -> Result<()> {
        if let Err(e) = self.attach_window(hwnd, hdr_allowed) {
            self.target = Target::Offscreen;
            self.rtv = None;
            self.reattach = Some((hwnd, hdr_allowed));
            return Err(e);
        }
        if let Some((hdr, transfer)) = self.hdr_request {
            self.set_hdr_output(hdr, transfer);
        }
        self.redraw_requested = true;
        Ok(())
    }

    /// `true` once after the presenter lost what it showed (its device was
    /// recreated after a driver reset, update or TDR): a host that draws
    /// only on new pictures should draw the current one again, or a paused
    /// player keeps a blank window.
    pub fn take_redraw_request(&mut self) -> bool {
        std::mem::take(&mut self.redraw_requested)
    }

    /// The full pixel shader, compiled on first use.
    fn full_pixel_shader(&mut self) -> Result<ID3D11PixelShader> {
        if let Some(ps) = &self.ps {
            return Ok(ps.clone());
        }
        let started = Instant::now();
        let code = compile("ps_main", self.ps_target, PsFeatures::ALL)?;
        let mut ps = None;
        // SAFETY: shader creation on a live device from fresh bytecode.
        unsafe { self.device.CreatePixelShader(&code, None, Some(&mut ps)) }
            .map_err(|e| render_err("CreatePixelShader", e))?;
        let ps = ps.ok_or_else(|| PlayerError::Render("D3D11: no pixel shader".into()))?;
        log::debug!(
            "d3d11: built the full pixel shader in {:.1} ms",
            started.elapsed().as_secs_f32() * 1000.0
        );
        self.ps = Some(ps.clone());
        Ok(ps)
    }

    /// The pixel shader for `shader`'s constants: the specialised variant
    /// (compiled on first use), else the full shader, which draws the same.
    fn pixel_shader(&mut self, shader: &ShaderParams) -> Result<ID3D11PixelShader> {
        let features = PsFeatures::for_draw(shader);
        if features == PsFeatures::ALL {
            return self.full_pixel_shader();
        }
        // What draws when a lean variant is refused: every stage, sampling
        // the same kind of texture (the shader built without macros
        // samples planes, so a decoder texture needs its own full one).
        let array = features.has(PsFeatures::ARRAY);
        let full = PsFeatures::ALL.with(PsFeatures::ARRAY, array);
        match self.variant(features) {
            Some(ps) => Ok(ps),
            None if !array => self.full_pixel_shader(),
            None if features == full => Err(PlayerError::Render(
                "D3D11: no pixel shader for decoder textures".into(),
            )),
            None => self.variant(full).ok_or_else(|| {
                PlayerError::Render("D3D11: no pixel shader for decoder textures".into())
            }),
        }
    }

    /// The pixel shader specialised for `features`, built on first use
    /// (`None`: the compiler or the driver refused it).
    fn variant(&mut self, features: PsFeatures) -> Option<ID3D11PixelShader> {
        if let Some((_, ps)) = self.ps_variants.iter().find(|(f, _)| *f == features) {
            return ps.clone();
        }
        let started = Instant::now();
        let built = compile("ps_main", self.ps_target, features).and_then(|code| {
            let mut ps = None;
            // SAFETY: shader creation on a live device from fresh bytecode.
            unsafe { self.device.CreatePixelShader(&code, None, Some(&mut ps)) }
                .map_err(|e| render_err("CreatePixelShader (variant)", e))?;
            ps.ok_or_else(|| PlayerError::Render("D3D11: no pixel shader".into()))
        });
        let ps = match built {
            Ok(ps) => {
                log::debug!(
                    "d3d11: built pixel shader {features:?} in {:.1} ms",
                    started.elapsed().as_secs_f32() * 1000.0
                );
                Some(ps)
            }
            Err(e) => {
                log::warn!("d3d11: pixel shader {features:?} unavailable ({e})");
                None
            }
        };
        self.ps_variants.push((features, ps.clone()));
        ps
    }

    fn draw(&mut self, shader: &ShaderParams) -> Result<()> {
        let Some(rtv) = self.rtv.clone() else {
            return Err(PlayerError::Render("D3D11: no render target".into()));
        };
        let ps = self.pixel_shader(shader)?;
        let views = match (&self.bound_texture, &self.planes) {
            (Some((luma, chroma)), _) if shader.mode2[2] == 1 => {
                [Some(luma.clone()), Some(chroma.clone())]
            }
            (_, Some(planes)) if shader.mode2[2] != 1 => [
                Some(planes.y.1.clone()),
                planes.uv.as_ref().map(|(_, v)| v.clone()),
            ],
            _ => return Err(PlayerError::Render("D3D11: no picture to draw".into())),
        };
        // Letterboxed: the bars are cleared and the shader runs only over
        // the picture's own rectangle (plus a pixel of margin).
        let scissor = picture_scissor(shader.transform, self.width, self.height);
        // SAFETY: immediate-context calls on live resources; the constant
        // buffer is mapped for exactly one `ShaderParams`.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    &self.params,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|e| render_err("Map (constants)", e))?;
            std::ptr::copy_nonoverlapping(shader as *const ShaderParams, mapped.pData.cast(), 1);
            self.context.Unmap(&self.params, 0);

            let ctx = &self.context;
            if scissor.is_some() {
                ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
            ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None::<&ID3D11DepthStencilView>);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.width as f32,
                Height: self.height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            match scissor {
                Some([x, y, w, h]) => {
                    ctx.RSSetState(&self.rasterizer_scissor);
                    ctx.RSSetScissorRects(Some(&[RECT {
                        left: x as i32,
                        top: y as i32,
                        right: (x + w) as i32,
                        bottom: (y + h) as i32,
                    }]));
                }
                None => ctx.RSSetState(&self.rasterizer),
            }
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None::<&ID3D11InputLayout>);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(&ps, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
            ctx.PSSetConstantBuffers(
                0,
                Some(&[Some(self.params.clone()), Some(self.dovi.clone())]),
            );
            ctx.PSSetShaderResources(0, Some(&views));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
        Ok(())
    }

    /// Fills a `width` x `height` target with black (no picture yet).
    pub fn clear(&mut self, width: u32, height: u32) -> Result<()> {
        self.ensure_device()?;
        self.ensure_target(width, height)?;
        if self.skip_occluded() {
            return Ok(());
        }
        // Like a picture, a clear is presented: wait for the swap chain
        // first, or the latency object counts one frame too many and every
        // later wait returns at once (a frame of extra latency).
        self.wait_for_swap_chain();
        let Some(rtv) = &self.rtv else {
            return Err(PlayerError::Render("D3D11: no render target".into()));
        };
        // SAFETY: plain clear of a live view.
        unsafe {
            self.context
                .ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0])
        };
        Ok(())
    }

    /// Shows what was drawn: `Present(1, 0)` on a window; on a shared
    /// texture copies the picture over and waits (bounded) for the GPU so
    /// Flutter never samples a half-written frame. A lost device is
    /// recreated (the picture is lost: an error, and
    /// [`take_redraw_request`](Self::take_redraw_request) asks for it again).
    pub fn present(&mut self) -> Result<()> {
        if let Target::Window(window) = &mut self.target {
            if std::mem::take(&mut window.skipped_draw) {
                // Occluded: nothing was drawn and nothing would show.
                return Ok(());
            }
        }
        // Every present follows a wait on the latency object (a no-op after
        // `render_frame` / `clear`), keeping the queue at one frame.
        self.wait_for_swap_chain();
        match &mut self.target {
            Target::Window(window) => {
                window.latency_waited = false;
                // SAFETY: plain present of a live swap chain.
                let hr = unsafe { window.swapchain.Present(1, DXGI_PRESENT(0)) };
                if hr == DXGI_STATUS_OCCLUDED {
                    // Nothing shows the window: stop uploading and drawing
                    // until a probe finds it visible again.
                    if !window.occluded {
                        log::debug!("d3d11: window occluded, skipping frames");
                    }
                    window.occluded = true;
                    window.probed_at = Instant::now();
                    return Ok(());
                }
                if hr.is_err() {
                    if is_device_lost(hr) {
                        self.device_lost = Some(hr);
                        if let Err(e) = self.recover_device() {
                            log::warn!("d3d11: device not recreated yet: {e}");
                        }
                    }
                    return Err(render_err("IDXGISwapChain::Present", hr.into()));
                }
            }
            Target::Shared(Some(shared)) => {
                let Some(internal) = &self.internal else {
                    return Err(PlayerError::Render("D3D11: nothing drawn".into()));
                };
                // SAFETY: copy between same-size BGRA8 textures and an
                // event query polled until the GPU passed it.
                let mut lost = None;
                unsafe {
                    self.context.CopyResource(&shared.texture, internal);
                    self.context.End(&shared.query);
                    self.context.Flush();
                    let deadline = Instant::now() + SHARED_SYNC_TIMEOUT;
                    let mut polls = 0u32;
                    loop {
                        let mut done = BOOL(0);
                        let polled = self.context.GetData(
                            &shared.query,
                            Some((&mut done as *mut BOOL).cast()),
                            std::mem::size_of::<BOOL>() as u32,
                            0,
                        );
                        if let Err(e) = &polled {
                            lost = Some(e.code()).filter(|&hr| is_device_lost(hr));
                        }
                        if polled.is_err() || done.as_bool() || Instant::now() >= deadline {
                            break;
                        }
                        // A few quick polls catch an almost finished copy;
                        // then sleep, so the raster thread never spins a
                        // core at 100% while the GPU works.
                        polls += 1;
                        if polls <= SHARED_SYNC_SPINS {
                            std::thread::yield_now();
                        } else {
                            std::thread::sleep(SHARED_SYNC_SLEEP);
                        }
                    }
                }
                if let Some(hr) = lost {
                    // Flutter must not sample the dead texture; the next
                    // draw recreates the device and a new shared texture.
                    shared.ready = false;
                    self.device_lost = Some(hr);
                    return Err(render_err("ID3D11DeviceContext::GetData", hr.into()));
                }
                shared.ready = true;
            }
            Target::Shared(None) => {
                return Err(PlayerError::Render("D3D11: no shared texture yet".into()));
            }
            Target::Offscreen => {
                // SAFETY: plain flush.
                unsafe { self.context.Flush() };
            }
        }
        self.frames_presented += 1;
        Ok(())
    }

    /// The shared texture's DXGI handle and size, once a picture was
    /// presented into it (texture mode only).
    pub fn shared_handle(&self) -> Option<(*mut c_void, u32, u32)> {
        match &self.target {
            Target::Shared(Some(shared)) if shared.ready => {
                Some((shared.handle.0, self.width, self.height))
            }
            _ => None,
        }
    }
}

/// Checks that a plane of `rows` rows, `stride` bytes apart, holds
/// `row_bytes` visible bytes each.
fn check_plane(
    data: &[u8],
    stride: usize,
    row_bytes: usize,
    rows: usize,
    what: &str,
) -> Result<()> {
    let needed = stride
        .saturating_mul(rows.saturating_sub(1))
        .saturating_add(row_bytes);
    if stride < row_bytes || data.len() < needed {
        return Err(PlayerError::Render(format!(
            "D3D11: {what} plane too small ({} bytes, stride {stride}, need {needed})",
            data.len()
        )));
    }
    Ok(())
}

/// The presentation shader: a full-screen triangle (`vs_main`) and the
/// colour pipeline (`ps_main`).
const HLSL: &str = r#"
// Veylo D3D11 video presenter: HLSL port of the GLES colour pipeline
// (render/dmabuf_egl.rs FRAGMENT_BODY, itself a port of shader.wgsl).

// Specialisation (PsFeatures): a stage defined to 0 is compiled out where
// its constants would skip it anyway. Undefined = the full uber-shader.
#ifndef VEYLO_HDR
#define VEYLO_HDR 1
#endif
#ifndef VEYLO_BICUBIC
#define VEYLO_BICUBIC 1
#endif
#ifndef VEYLO_POST
#define VEYLO_POST 1
#endif
#ifndef VEYLO_OKLAB
#define VEYLO_OKLAB 1
#endif
// 1: the picture is slice 0 of two Texture2DArray views of a hardware
// decoder's NV12 / P010 texture, its visible part inside a larger surface.
#ifndef VEYLO_ARRAY
#define VEYLO_ARRAY 0
#endif

cbuffer Params : register(b0) {
    float4 u_transform;      // picture_uv = surface_uv * xy + zw
    float4 u_luma_bounds;    // min.xy, max.xy texel centres
    float4 u_chroma_bounds;
    float4 u_bcsg;           // brightness, contrast, saturation, gamma
    float4 u_tone;           // ref white, peak (nits), PQ of peak, PQ of white
    float4 u_tex;            // luma size.xy, chroma size.zw (texels)
    float4 u_enh;            // sharpness, deband, dither LSB, SDR white in HDR10 output
    int4 u_mode0;            // format, colour space, transfer, HDR curve
    int4 u_mode1;            // output gamut, perceptual gamut, range, rotation
    int4 u_mode2;            // bicubic, HDR10 output, decoder texture, Dolby Vision RPU
    float4 u_src;            // texture_uv = picture_uv * xy + zw (decoder texture)
};

// A frame's Dolby Vision RPU reshaping, DoviReshape::gpu_data (178 =
// DOVI_GPU_VEC4S): the offsets, then per component its bounds, interior
// pivots, one float4 of coefficients per piece and six of MMR weights per
// piece. Read only when u_dovi is 1.
cbuffer Dovi : register(b1) {
    float4 u_dovi_data[178];
};

#define u_ref_white u_tone.x
#define u_peak u_tone.y
#define u_tone_pq u_tone.zw
#define u_sharpness u_enh.x
#define u_deband u_enh.y
#define u_dither_lsb u_enh.z
#define u_sdr_white u_enh.w
#define u_format u_mode0.x
#define u_color_space u_mode0.y
#define u_transfer u_mode0.z
#define u_hdr_mode u_mode0.w
#define u_output_gamut u_mode1.x
#define u_perceptual_gamut u_mode1.y
#define u_range u_mode1.z
#define u_rotation u_mode1.w
#define u_hq u_mode2.x
#define u_output_pq u_mode2.y
#define u_dovi u_mode2.w

SamplerState samp : register(s0);
// Every tap goes through these: the colour pipeline works in picture UV
// (0..1 over the visible picture, with its own texel bounds), whichever
// texture the picture lives in.
#if VEYLO_ARRAY
Texture2DArray<float4> y_tex : register(t0);
Texture2DArray<float4> uv_tex : register(t1);
#define Y_TAP(p) y_tex.SampleLevel(samp, float3((p) * u_src.xy + u_src.zw, 0.0), 0.0)
#define C_TAP(p) uv_tex.SampleLevel(samp, float3((p) * u_src.xy + u_src.zw, 0.0), 0.0)
#else
Texture2D<float4> y_tex : register(t0);
Texture2D<float4> uv_tex : register(t1);
#define Y_TAP(p) y_tex.SampleLevel(samp, (p), 0.0)
#define C_TAP(p) uv_tex.SampleLevel(samp, (p), 0.0)
#endif

struct VsOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VsOut vs_main(uint id : SV_VertexID) {
    VsOut o;
    // (-1,-1), (3,-1), (-1,3): one triangle that covers the whole target.
    float x = float((id << 1) & 2) * 2.0 - 1.0;
    float y = float(id & 2) * 2.0 - 1.0;
    // Surface UV with the origin at the picture's top-left corner.
    float2 surface_uv = float2(x * 0.5 + 0.5, 0.5 - y * 0.5);
    o.pos = float4(x, y, 0.0, 1.0);
    o.uv = surface_uv * u_transform.xy + u_transform.zw;
    return o;
}

static const int FORMAT_RGBA = 1;
static const int FORMAT_P010 = 2;
static const int CS_BT601 = 1;
static const int CS_BT2020 = 2;
static const int CS_DV_IPT = 3;
static const int TRANSFER_PQ = 1;
static const int TRANSFER_HLG = 2;
static const int HDR_HABLE = 1;
static const int HDR_REINHARD = 2;
static const int HDR_PASSTHROUGH = 3;
static const int HDR_SPLINE = 4;
static const int GAMUT_P3 = 1;
static const int RANGE_FULL = 1;

static const float3 LUMA_709 = float3(0.2126, 0.7152, 0.0722);
static const float3 LUMA_601 = float3(0.299, 0.587, 0.114);
static const float3 LUMA_2020 = float3(0.2627, 0.6780, 0.0593);
static const float3 LUMA_P3 = float3(0.2289746, 0.6917385, 0.0792869);

static const float SPLINE_KNEE_ALPHA = 3.6;
static const float SPLINE_END_BETA = 1.2;
static const float GAMUT_KNEE = 0.82;

static const float PQ_M1 = 0.1593017578125;
static const float PQ_M2 = 78.84375;
static const float PQ_C1 = 0.8359375;
static const float PQ_C2 = 18.8515625;
static const float PQ_C3 = 18.6875;
static const float PQ_MAX_NITS = 10000.0;

static const float HLG_A = 0.17883277;
static const float HLG_B = 0.28466892;
static const float HLG_C = 0.55991073;
static const float HLG_GAMMA = 1.2;
static const float HLG_NOMINAL_PEAK_NITS = 1000.0;

static const float HIGHLIGHT_DESAT = 0.4;
static const float TINY = 1e-20;
static const float DEBAND_THRESHOLD = 0.035;
static const float HABLE_EXPOSURE = 2.0;

float3 dv_ipt_to_lms_pq(float i, float p, float t) {
    float3 c = float3(i, p, t);
    return float3(
        dot(float3(1.0, 0.0975689305, 0.2052264332), c),
        dot(float3(1.0, -0.1138764855, 0.1332171584), c),
        dot(float3(1.0, 0.0326151099, -0.6768871831), c));
}

float3 dv_lms_to_bt2020(float3 c) {
    return float3(
        dot(float3(3.4368261031, -2.5067776995, 0.0699515963), c),
        dot(float3(-0.7910608328, 1.9836047542, -0.1925439214), c),
        dot(float3(-0.0257268905, -0.0991419206, 1.1248688111), c));
}

// Dolby Vision RPU reshaping (libplacebo pl_shader_dovi_reshape):
// component c of the reshaped signal, from the clamped base layer sample
// sig (fractions of full scale).
static const int DOVI_COMP_VEC4S = 59;
static const int DOVI_MAX_PIECES = 8;

float dovi_component(int c, float s, float3 sig) {
    int base = 1 + c * DOVI_COMP_VEC4S;
    float4 bounds = u_dovi_data[base];
    // The piece: one past each interior pivot s reaches (unused pivot
    // slots hold 1e9).
    int piece = int(dot(step(u_dovi_data[base + 1], s.xxxx), (float4)1.0)
        + dot(step(u_dovi_data[base + 2], s.xxxx), (float4)1.0));
    float4 k = u_dovi_data[base + 3 + piece];
    float v;
    if (k.w == 0.0) {
        // Polynomial of the component itself.
        v = (k.z * s + k.y) * s + k.x;
    } else {
        // MMR (k.w = order) of all three components and their products.
        int m = base + 3 + DOVI_MAX_PIECES + 6 * piece;
        float4 x = float4(sig.x * sig.y, sig.x * sig.z, sig.y * sig.z, sig.x * sig.y * sig.z);
        v = k.x + dot(u_dovi_data[m].xyz, sig) + dot(u_dovi_data[m + 1], x);
        if (k.w >= 2.0) {
            v += dot(u_dovi_data[m + 2].xyz, sig * sig) + dot(u_dovi_data[m + 3], x * x);
            if (k.w >= 3.0) {
                v += dot(u_dovi_data[m + 4].xyz, sig * sig * sig)
                    + dot(u_dovi_data[m + 5], x * x * x);
            }
        }
    }
    return clamp(v, bounds.x, bounds.y);
}

// A Dolby Vision base layer sample (fractions of full scale) -> reshaped
// I'P'T' less the RPU's offsets -> PQ-coded L'M'S'.
float3 dovi_to_lms_pq(float3 sig) {
    sig = saturate(sig);
    float3 ipt = float3(
        dovi_component(0, sig.x, sig),
        dovi_component(1, sig.y, sig),
        dovi_component(2, sig.z, sig)) - u_dovi_data[0].xyz;
    return saturate(dv_ipt_to_lms_pq(ipt.x, ipt.y, ipt.z));
}

// Y' in [0, 1], Cb/Cr in [-0.5, 0.5]; non-linear RGB in [0, 1] out
// (for CS_DV_IPT: I, P, T in -> PQ-coded L'M'S' out).
float3 ycbcr_norm_to_rgb(float y, float cb, float cr, int cs) {
    float3 rgb;
    if (cs == CS_DV_IPT) {
        rgb = dv_ipt_to_lms_pq(y, cb, cr);
    } else if (cs == CS_BT601) {
        rgb = float3(y + 1.402 * cr, y - 0.344136 * cb - 0.714136 * cr, y + 1.772 * cb);
    } else if (cs == CS_BT2020) {
        rgb = float3(y + 1.4746 * cr, y - 0.164553 * cb - 0.571353 * cr, y + 1.8814 * cb);
    } else {
        rgb = float3(y + 1.5748 * cr, y - 0.187324 * cb - 0.468124 * cr, y + 1.8556 * cb);
    }
    return saturate(rgb);
}

float3 ycbcr8_to_rgb(float3 s, int cs) {
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(s);
    }
    if (u_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(s.x, s.y - 128.0 / 255.0, s.z - 128.0 / 255.0, cs);
    }
    return ycbcr_norm_to_rgb(
        (s.x * 255.0 - 16.0) / 219.0,
        (s.y * 255.0 - 128.0) / 224.0,
        (s.z * 255.0 - 128.0) / 224.0,
        cs);
}

float3 p010_to_rgb(float3 codes, int cs) {
    if (cs == CS_DV_IPT && u_dovi == 1) {
        return dovi_to_lms_pq(codes / 1023.0);
    }
    if (u_range == RANGE_FULL) {
        return ycbcr_norm_to_rgb(
            codes.x / 1023.0,
            (codes.y - 512.0) / 1023.0,
            (codes.z - 512.0) / 1023.0,
            cs);
    }
    return ycbcr_norm_to_rgb(
        (codes.x - 64.0) / 876.0,
        (codes.y - 512.0) / 896.0,
        (codes.z - 512.0) / 896.0,
        cs);
}

float3 luma_weights(int cs) {
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return LUMA_2020;
    }
    if (cs == CS_BT601) {
        return LUMA_601;
    }
    return LUMA_709;
}

float pq_eotf(float e) {
    float p = pow(max(saturate(e), TINY), 1.0 / PQ_M2);
    float num = max(p - PQ_C1, 0.0);
    float den = PQ_C2 - PQ_C3 * p;
    return pow(max(num / den, TINY), 1.0 / PQ_M1);
}

float pq_inverse_eotf(float l) {
    float p = pow(max(saturate(l), TINY), PQ_M1);
    return pow((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p), PQ_M2);
}

float3 pq_to_nits(float3 rgb) {
    return float3(pq_eotf(rgb.r), pq_eotf(rgb.g), pq_eotf(rgb.b)) * PQ_MAX_NITS;
}

float3 nits_to_pq(float3 nits) {
    float3 l = saturate(nits / PQ_MAX_NITS);
    return float3(pq_inverse_eotf(l.r), pq_inverse_eotf(l.g), pq_inverse_eotf(l.b));
}

float hlg_inverse_oetf(float e) {
    float x = saturate(e);
    if (x <= 0.5) {
        return x * x / 3.0;
    }
    return (exp((x - HLG_C) / HLG_A) + HLG_B) / 12.0;
}

float3 hlg_to_nits(float3 rgb, int cs) {
    float3 scene = float3(hlg_inverse_oetf(rgb.r), hlg_inverse_oetf(rgb.g), hlg_inverse_oetf(rgb.b));
    float ys = max(dot(luma_weights(cs), scene), TINY);
    return HLG_NOMINAL_PEAK_NITS * pow(ys, HLG_GAMMA - 1.0) * scene;
}

float3 signal_to_nits(float3 rgb, int cs) {
    if (cs == CS_DV_IPT) {
        return dv_lms_to_bt2020(pq_to_nits(rgb));
    }
    if (u_transfer == TRANSFER_HLG) {
        return hlg_to_nits(rgb, cs);
    }
    return pq_to_nits(rgb);
}

float3 bt2020_to_bt709(float3 c) {
    return float3(
        dot(float3(1.6604910, -0.5876411, -0.0728499), c),
        dot(float3(-0.1245505, 1.1328999, -0.0083494), c),
        dot(float3(-0.0181508, -0.1005789, 1.1187297), c));
}

float3 bt2020_to_display_p3(float3 c) {
    return float3(
        dot(float3(1.3435782526, -0.2821796705, -0.0613985821), c),
        dot(float3(-0.0652974528, 1.0757879158, -0.0104904631), c),
        dot(float3(0.0028217873, -0.0195984945, 1.0167767073), c));
}

float3 bt709_to_display_p3(float3 c) {
    return float3(
        dot(float3(0.8224619687, 0.1775380313, 0.0), c),
        dot(float3(0.0331941989, 0.9668058011, 0.0), c),
        dot(float3(0.0170826307, 0.0723974407, 0.9105199286), c));
}

// Linear BT.709 -> linear BT.2020 (ITU-R BT.2087), for HDR10 output.
float3 bt709_to_bt2020(float3 c) {
    return float3(
        dot(float3(0.6274039, 0.3292830, 0.0433131), c),
        dot(float3(0.0690973, 0.9195404, 0.0113623), c),
        dot(float3(0.0163914, 0.0880133, 0.8955953), c));
}

float3 target_luma() {
    return u_output_gamut == GAMUT_P3 ? LUMA_P3 : LUMA_709;
}

float3 to_target_primaries(float3 c, int cs) {
    if (cs == CS_BT2020 || cs == CS_DV_IPT) {
        return u_output_gamut == GAMUT_P3 ? bt2020_to_display_p3(c) : bt2020_to_bt709(c);
    }
    return u_output_gamut == GAMUT_P3 ? bt709_to_display_p3(c) : c;
}

float3 target_to_lms(float3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return float3(
            dot(float3(0.4813798544, 0.4621183697, 0.0565017758), c),
            dot(float3(0.2288319449, 0.6532168128, 0.1179512422), c),
            dot(float3(0.0839457557, 0.2241652689, 0.6918889754), c));
    }
    return float3(
        dot(float3(0.4122214708, 0.5363325363, 0.0514459929), c),
        dot(float3(0.2119034982, 0.6806995451, 0.1073969566), c),
        dot(float3(0.0883024619, 0.2817188376, 0.6299787005), c));
}

float3 lms_to_target(float3 c) {
    if (u_output_gamut == GAMUT_P3) {
        return float3(
            dot(float3(3.1277689867, -2.2571357955, 0.1293668086), c),
            dot(float3(-1.0910090474, 2.4133317583, -0.3223227107), c),
            dot(float3(-0.0260108132, -0.5080413257, 1.5340521389), c));
    }
    return float3(
        dot(float3(4.0767416613, -3.3077115904, 0.2309699287), c),
        dot(float3(-1.2684380041, 2.6097574007, -0.3413193963), c),
        dot(float3(-0.0041960865, -0.7034186145, 1.7076147009), c));
}

float3 cbrt3(float3 v) {
    return sign(v) * pow(max(abs(v), TINY), 1.0 / 3.0);
}

static const float3 OKLAB_L = float3(0.2104542553, 0.7936177850, -0.0040720468);
static const float3 OKLAB_A = float3(1.9779984951, -2.4285922050, 0.4505937099);
static const float3 OKLAB_B = float3(0.0259040371, 0.7827717662, -0.8086757660);

float gamut_excess(float3 c) {
    return max(max(c.r, max(c.g, c.b)) - 1.0, -min(c.r, min(c.g, c.b)));
}

static const float GAMUT_EPS = 1e-4;

float3 chroma_scaled(float l, float3 dq, float s) {
    float3 q = (float3)l + s * dq;
    return lms_to_target(q * q * q);
}

static const float GAMUT_FAST_RATIO = 6.0;
static const float GAMUT_FAST_SPREAD = 0.3;
static const float GAMUT_FAST_MAX = 0.98;

// Perceptual gamut mapping in Oklab (see the GLES shader for the details).
float3 gamut_map_oklab(float3 rgb) {
    float hi_c = max(rgb.r, max(rgb.g, rgb.b));
    float lo_c = min(rgb.r, min(rgb.g, rgb.b));
    if (hi_c + GAMUT_FAST_SPREAD * (hi_c - lo_c) <= GAMUT_FAST_MAX
            && hi_c <= GAMUT_FAST_RATIO * lo_c) {
        return rgb;
    }
    float3 q = cbrt3(target_to_lms(rgb));
    float l = dot(OKLAB_L, q);
    if (l <= 0.0) {
        return float3(0.0, 0.0, 0.0);
    }
    float c = length(float2(dot(OKLAB_A, q), dot(OKLAB_B, q)));
    if (c < 1e-6) {
        return saturate(rgb);
    }
    float3 dq = q - (float3)l;
    float e_knee = gamut_excess(chroma_scaled(l, dq, 1.0 / GAMUT_KNEE));
    if (e_knee <= GAMUT_EPS) {
        return saturate(rgb);
    }
    float e_rgb = gamut_excess(rgb);
    float lo = 0.0;
    float hi = 1.0;
    float g = l * l * l;
    float e_lo = max(g - 1.0, -g);
    float e_hi = e_rgb;
    if (e_rgb <= GAMUT_EPS) {
        lo = 1.0;
        hi = 1.0 / GAMUT_KNEE;
        e_lo = e_rgb;
        e_hi = e_knee;
    }
    [loop]
    for (int i = 0; i < 6; i++) {
        float mid = 0.5 * (lo + hi);
        float e = gamut_excess(chroma_scaled(l, dq, mid));
        if (e <= GAMUT_EPS) {
            lo = mid;
            e_lo = e;
        } else {
            hi = mid;
            e_hi = e;
        }
    }
    float t = saturate((GAMUT_EPS - e_lo) / max(e_hi - e_lo, 1e-9));
    float s_max = max(lo + (hi - lo) * t, 1e-6 / c);
    float d = 1.0 / s_max;
    if (d > GAMUT_KNEE) {
        d = GAMUT_KNEE + (1.0 - GAMUT_KNEE) * tanh((d - GAMUT_KNEE) / (1.0 - GAMUT_KNEE));
    }
    return saturate(chroma_scaled(l, dq, d * s_max));
}

float3 gamut_clip(float3 rgb, float y_in) {
    float y = saturate(y_in);
    float hi = max(rgb.r, max(rgb.g, rgb.b));
    float lo = min(rgb.r, min(rgb.g, rgb.b));
    float s = 1.0;
    if (hi > 1.0) {
        s = min(s, (1.0 - y) / max(hi - y, 1e-6));
    }
    if (lo < 0.0) {
        s = min(s, y / max(y - lo, 1e-6));
    }
    float3 mapped = (float3)y + (rgb - (float3)y) * saturate(s);
    return saturate(mapped);
}

float3 map_gamut(float3 rgb) {
#if VEYLO_OKLAB
    if (u_perceptual_gamut == 1) {
        return gamut_map_oklab(rgb);
    }
#endif
    return gamut_clip(rgb, dot(target_luma(), rgb));
}

float bt2390_eetf(float e1, float max_lum) {
    float ks = max(1.5 * max_lum - 0.5, 0.0);
    if (e1 <= ks || ks >= 1.0) {
        return e1;
    }
    float t = (e1 - ks) / (1.0 - ks);
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * ks
        + (t3 - 2.0 * t2 + t) * (1.0 - ks)
        + (-2.0 * t3 + 3.0 * t2) * max_lum;
}

float spline_pq(float x, float src, float dst) {
    if (src <= dst) {
        return x;
    }
    float k = max((SPLINE_KNEE_ALPHA * dst - src) / (SPLINE_KNEE_ALPHA - 1.0), 0.0);
    if (x <= k) {
        return x;
    }
    float w = src - k;
    float t = saturate((x - k) / w);
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * k
        + (t3 - 2.0 * t2 + t) * w
        + (-2.0 * t3 + 3.0 * t2) * dst
        + (t3 - t2) * SPLINE_END_BETA * (dst - k);
}

float hable(float x) {
    const float A = 0.15;
    const float B = 0.50;
    const float C = 0.10;
    const float D = 0.20;
    const float E = 0.02;
    const float F = 0.30;
    return (x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F) - E / F;
}

float tone_pq(float x) {
    float src_pq = u_tone_pq.x;
    float dst_pq = u_tone_pq.y;
    if (u_hdr_mode == HDR_SPLINE) {
        return min(spline_pq(min(x, src_pq), src_pq, dst_pq), dst_pq);
    }
    float e1 = min(x / src_pq, 1.0);
    return min(bt2390_eetf(e1, dst_pq / src_pq) * src_pq, dst_pq);
}

float tone_curve(float y_in, float ref_white, float peak) {
    if (u_hdr_mode == HDR_HABLE) {
        float white = hable(peak / ref_white * HABLE_EXPOSURE);
        return min(hable(y_in / ref_white * HABLE_EXPOSURE) / max(white, 1e-6), 1.0);
    }
    if (u_hdr_mode == HDR_REINHARD) {
        float l = y_in / ref_white;
        float lw = peak / ref_white;
        return min(l * (1.0 + l / (lw * lw)) / (1.0 + l), 1.0);
    }
    float x = pq_inverse_eotf(y_in / PQ_MAX_NITS);
    return min(pq_eotf(tone_pq(x)) * PQ_MAX_NITS / ref_white, 1.0);
}

// Tone curve on luminance in the source primaries; linear light relative
// to the target white out, not yet gamut-mapped.
float3 tone_map(float3 nits, float3 weights) {
    float ref_white = max(u_ref_white, 1.0);
    float peak = max(u_peak, ref_white);
    float y_in = dot(weights, nits);
    if (y_in <= 1e-6) {
        return float3(0.0, 0.0, 0.0);
    }
    float y_out = saturate(tone_curve(y_in, ref_white, peak));
    float3 rgb = nits * (y_out / y_in);
    float desat = HIGHLIGHT_DESAT * saturate(1.0 - ref_white / y_in);
    return lerp(rgb, (float3)y_out, desat);
}

float3 srgb_oetf(float3 c) {
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, 0.0031308), 1.0 / 2.4) - 0.055;
    return lerp(hi, lo, step(c, 0.0031308));
}

float3 srgb_eotf(float3 c) {
    float3 lo = c / 12.92;
    float3 hi = pow((max(c, 0.04045) + 0.055) / 1.055, 2.4);
    return lerp(hi, lo, step(c, 0.04045));
}

// Decoded R'G'B' (or DV L'M'S') -> ST 2084 PQ BT.2020 for an HDR10
// swapchain: PQ as is, HLG through the BT.2100 OOTF, SDR at the SDR white.
float3 to_hdr10(float3 rgb) {
    if (u_color_space == CS_DV_IPT) {
        return nits_to_pq(signal_to_nits(rgb, CS_DV_IPT));
    }
    if (u_transfer == TRANSFER_PQ) {
        return rgb;
    }
    float3 nits;
    if (u_transfer == TRANSFER_HLG) {
        nits = hlg_to_nits(rgb, u_color_space);
    } else {
        nits = pow(max(rgb, TINY), 2.4) * u_sdr_white;
    }
    if (u_color_space != CS_BT2020) {
        nits = max(bt709_to_bt2020(nits), 0.0);
    }
    return nits_to_pq(nits);
}

float3 to_display(float3 rgb) {
#if VEYLO_HDR
    if (u_output_pq == 1) {
        return to_hdr10(rgb);
    }
    if (u_transfer == TRANSFER_PQ || u_transfer == TRANSFER_HLG || u_color_space == CS_DV_IPT) {
        if (u_hdr_mode == HDR_PASSTHROUGH) {
            if (u_color_space == CS_DV_IPT) {
                return nits_to_pq(signal_to_nits(rgb, CS_DV_IPT));
            }
            return rgb;
        }
        float3 nits = signal_to_nits(rgb, u_color_space);
        float3 lin = tone_map(nits, luma_weights(u_color_space));
        return srgb_oetf(map_gamut(to_target_primaries(lin, u_color_space)));
    }
#endif
    if (u_color_space == CS_BT2020) {
        float3 lin = to_target_primaries(pow(max(rgb, TINY), 2.4), CS_BT2020);
        return pow(max(map_gamut(lin), TINY), 1.0 / 2.4);
    }
    if (u_output_gamut == GAMUT_P3) {
        float3 lin = bt709_to_display_p3(pow(max(rgb, TINY), 2.4));
        return pow(clamp(lin, TINY, 1.0), 1.0 / 2.4);
    }
    return rgb;
}

float ign(float2 p) {
    return frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715))));
}

// Triangular-PDF dither of +-1 output LSB; exact 0 and 1 stay exact.
float3 dither(float3 c, float2 frag) {
    if (u_dither_lsb <= 0.0) {
        return c;
    }
    float d = (ign(frag) - ign(frag + float2(17.0, 31.0))) * u_dither_lsb;
    float3 inside = (float3)(c > 0.0) * (float3)(c < 1.0);
    return saturate(c + d * inside);
}

bool picture_neutral() {
    return all(u_bcsg == float4(0.0, 1.0, 1.0, 1.0));
}

float3 picture_adjust(float3 rgb) {
    if (picture_neutral()) {
        return rgb;
    }
    float3 c = (rgb - 0.5) * u_bcsg.y + 0.5 + u_bcsg.x;
    c = lerp((float3)dot(c, LUMA_709), c, u_bcsg.z);
    c = pow(max(c, 0.0), 1.0 / max(u_bcsg.w, 1e-3));
    return saturate(c);
}

float luma_at(float2 p) {
    float4 t = Y_TAP(clamp(p, u_luma_bounds.xy, u_luma_bounds.zw));
    return u_format == FORMAT_RGBA ? dot(t.rgb, LUMA_709) : t.r;
}

// Debanding, then Contrast Adaptive Sharpening, on the source luma.
float luma_delta(float y, float2 p, float2 frag) {
    float2 texel = 2.0 * u_luma_bounds.xy;
    float delta = 0.0;
    if (u_deband > 0.001) {
        float angle = ign(frag) * 6.2831853;
        float2 dir = float2(cos(angle), sin(angle)) * lerp(2.0, 14.0, u_deband);
        float2 perp = float2(-dir.y, dir.x);
        float4 n = float4(
            luma_at(p + dir * texel),
            luma_at(p - dir * texel),
            luma_at(p + perp * texel),
            luma_at(p - perp * texel));
        float4 diff = abs(n - (float4)y);
        float m = max(max(diff.x, diff.y), max(diff.z, diff.w));
        float w = u_deband * (1.0 - smoothstep(0.5 * DEBAND_THRESHOLD, DEBAND_THRESHOLD, m));
        delta += (dot(n, float4(0.25, 0.25, 0.25, 0.25)) - y) * w;
    }
    if (u_sharpness > 0.001) {
        float n = luma_at(p - float2(0.0, texel.y));
        float s = luma_at(p + float2(0.0, texel.y));
        float e = luma_at(p + float2(texel.x, 0.0));
        float w = luma_at(p - float2(texel.x, 0.0));
        float mn = min(y, min(min(n, s), min(e, w)));
        float mx = max(y, max(max(n, s), max(e, w)));
        float amp = sqrt(saturate(min(mn, 1.0 - mx) / max(mx, 1e-4)));
        float weight = -amp / lerp(8.0, 5.0, u_sharpness);
        float sharp = (y + weight * (n + s + e + w)) / (1.0 + 4.0 * weight);
        delta += sharp - y;
    }
    return delta;
}

// Catmull-Rom bicubic of y_tex from 9 bilinear taps, clamped to the
// visible texel centres.
float4 catmull_rom9(float2 uv, float2 size) {
    float2 sample_pos = uv * size;
    float2 tex_pos1 = floor(sample_pos - 0.5) + 0.5;
    float2 f = sample_pos - tex_pos1;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 inv = 1.0 / size;
    float2 lo = u_luma_bounds.xy;
    float2 hi = u_luma_bounds.zw;
    float2 t0 = clamp((tex_pos1 - 1.0) * inv, lo, hi);
    float2 t3 = clamp((tex_pos1 + 2.0) * inv, lo, hi);
    float2 t12 = clamp((tex_pos1 + w2 / w12) * inv, lo, hi);
    float4 sum =
        (Y_TAP(float2(t0.x, t0.y)) * w0.x
            + Y_TAP(float2(t12.x, t0.y)) * w12.x
            + Y_TAP(float2(t3.x, t0.y)) * w3.x) * w0.y
        + (Y_TAP(float2(t0.x, t12.y)) * w0.x
            + Y_TAP(float2(t12.x, t12.y)) * w12.x
            + Y_TAP(float2(t3.x, t12.y)) * w3.x) * w12.y
        + (Y_TAP(float2(t0.x, t3.y)) * w0.x
            + Y_TAP(float2(t12.x, t3.y)) * w12.x
            + Y_TAP(float2(t3.x, t3.y)) * w3.x) * w3.y;
    return saturate(sum);
}

float2 rotate_uv(float2 uv, int rot) {
    if (rot == 1) {
        return float2(uv.y, 1.0 - uv.x);
    }
    if (rot == 2) {
        return float2(1.0 - uv.x, 1.0 - uv.y);
    }
    if (rot == 3) {
        return float2(1.0 - uv.y, uv.x);
    }
    return uv;
}

float4 ps_main(VsOut input) : SV_Target {
    float2 frag = input.pos.xy;
    float2 uv = rotate_uv(input.uv, u_rotation);
    // Crisp letterbox: nothing outside the picture is sampled.
    if (any(uv < 0.0) || any(uv > 1.0)) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    // The planes hold exactly the visible picture (no coded padding).
    float2 tex_uv = uv;
    float2 luma_size = u_tex.xy;
#if VEYLO_POST
    bool enhance = u_sharpness > 0.001 || u_deband > 0.001;
#else
    bool enhance = false;
#endif
    float3 rgb;
    float4 base;
#if VEYLO_BICUBIC
    // HLSL's ?: evaluates both sides: a real branch keeps the 9 bicubic
    // taps off bilinear pixels.
    [branch]
    if (u_hq == 1 && all(luma_size >= 4.0)) {
        base = catmull_rom9(tex_uv, luma_size);
    } else {
        base = Y_TAP(clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw));
    }
#else
    base = Y_TAP(clamp(tex_uv, u_luma_bounds.xy, u_luma_bounds.zw));
#endif
    if (u_format == FORMAT_RGBA) {
        rgb = base.rgb;
        if (enhance) {
            rgb = saturate(rgb + luma_delta(dot(rgb, LUMA_709), tex_uv, frag));
        }
#if VEYLO_HDR
        if (u_output_pq == 1) {
            float3 nits = max(bt709_to_bt2020(srgb_eotf(rgb) * u_sdr_white), 0.0);
            return float4(picture_adjust(nits_to_pq(nits)), 1.0);
        }
#endif
        if (u_output_gamut == GAMUT_P3) {
            rgb = srgb_oetf(saturate(bt709_to_display_p3(srgb_eotf(rgb))));
        }
        if (!picture_neutral()) {
            rgb = dither(picture_adjust(rgb), frag);
        }
        return float4(rgb, 1.0);
    }
    float y = base.r;
    if (enhance) {
        y = saturate(y + luma_delta(y, tex_uv, frag));
    }
    // 4:2:0 chroma is co-sited with the left luma column: a quarter chroma
    // texel to the right of the centred position.
    float2 chroma_uv = tex_uv + float2(0.25 / max(u_tex.z, 1.0), 0.0);
    float2 c = C_TAP(clamp(chroma_uv, u_chroma_bounds.xy, u_chroma_bounds.zw)).rg;
    if (u_format == FORMAT_P010) {
        // R16_UNORM returns v / 65535; P010 keeps the 10-bit code in bits 6..15.
        rgb = p010_to_rgb(float3(y, c) * (65535.0 / 64.0), u_color_space);
    } else {
        rgb = ycbcr8_to_rgb(float3(y, c), u_color_space);
    }
    return float4(dither(picture_adjust(to_display(rgb)), frag), 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr10_metadata_uses_the_infoframe_units() {
        let m = HdrMetadata {
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_max_luminance: Some(1000.0),
            mastering_min_luminance: Some(0.005),
            ..Default::default()
        };
        let md = hdr10_metadata(&m, 1000.0);
        // Whole nits: 1000, not 10,000,000 (which read as a 10,000-nit
        // master and made displays tone-map everything far too dark).
        assert_eq!(md.MaxMasteringLuminance, 1000);
        // 0.0001 nits.
        assert_eq!(md.MinMasteringLuminance, 50);
        // Rounded, not truncated: 0.0045 * 10000 is 44.999996 in f32.
        let m45 = HdrMetadata {
            mastering_min_luminance: Some(0.0045),
            ..m
        };
        assert_eq!(hdr10_metadata(&m45, 1000.0).MinMasteringLuminance, 45);
        assert_eq!(md.MaxContentLightLevel, 1000);
        assert_eq!(md.MaxFrameAverageLightLevel, 400);
        assert_eq!(md.RedPrimary, [35400, 14600]);
        assert_eq!(md.WhitePoint, [15635, 16450]);
        // DCI-P3 D65 mastering primaries from the stream win over BT.2020.
        let p3 = HdrMetadata {
            mastering_primaries: Some([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]]),
            mastering_white_point: Some([0.3127, 0.329]),
            ..m
        };
        let md = hdr10_metadata(&p3, 1000.0);
        assert_eq!(md.RedPrimary, [34000, 16000]);
        assert_eq!(md.GreenPrimary, [13250, 34500]);
        assert_eq!(md.BluePrimary, [7500, 3000]);
        assert_eq!(md.WhitePoint, [15635, 16450]);

        // No mastering metadata: the source peak and a 0.005-nit black.
        let md = hdr10_metadata(&HdrMetadata::default(), 4000.4);
        assert_eq!(md.MaxMasteringLuminance, 4000);
        assert_eq!(md.MinMasteringLuminance, 50);
        assert_eq!(
            (md.MaxContentLightLevel, md.MaxFrameAverageLightLevel),
            (0, 0)
        );

        // Out of range and garbage clamp.
        let m = HdrMetadata {
            max_cll: Some(70_000),
            max_fall: None,
            mastering_max_luminance: Some(20_000.0),
            mastering_min_luminance: Some(0.0001),
            ..Default::default()
        };
        let md = hdr10_metadata(&m, 1000.0);
        assert_eq!(md.MaxMasteringLuminance, 10_000);
        assert_eq!(md.MinMasteringLuminance, 1);
        assert_eq!(md.MaxContentLightLevel, u16::MAX);
        let m = HdrMetadata {
            mastering_max_luminance: Some(f32::NAN),
            mastering_min_luminance: Some(-1.0),
            ..HdrMetadata::default()
        };
        let md = hdr10_metadata(&m, 1000.0);
        assert_eq!((md.MaxMasteringLuminance, md.MinMasteringLuminance), (0, 0));
    }

    #[test]
    fn device_lost_results() {
        for hr in [
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        ] {
            assert!(is_device_lost(hr));
        }
        // Occlusion is a success status, not a loss.
        assert!(!is_device_lost(DXGI_STATUS_OCCLUDED));
        assert!(!is_device_lost(HRESULT(0)));
        assert!(!is_device_lost(windows::Win32::Foundation::E_INVALIDARG));
    }
}
