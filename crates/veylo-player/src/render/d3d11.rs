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
//! No ANGLE: the presenter draws on the device it shares with the hardware
//! decoder ([`d3d11_windows::shared_device`]).
//!
//! The target ([`D3d11Renderer::new_under_ui`]) is a flip-model swap chain
//! in the picture layer under the app's interface ([`dcomp_windows`]). On an
//! HDR display it switches to an HDR10 (`R10G10B10A2`, ST 2084 / BT.2020)
//! swap chain on request ([`D3d11Renderer::set_hdr_output`]): PQ goes out
//! untouched, HLG through the BT.2100 OOTF, SDR at the BT.2408 reference
//! white; what is brighter than the display can be is brought into its range
//! ([`hdr_policy::hdr_target_nits`]).
//!
//! `d3dcompiler_47.dll` (`D3DCompile`) is loaded at run time from System32;
//! only `d3d11.dll` / `dxgi.dll` are imported statically.

use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use veylo_base::{library::Library, log};

use windows::core::{Interface, BOOL, HRESULT, PCSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    D3D_SHADER_MACRO, D3D_SRV_DIMENSION_TEXTURE2DARRAY,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE, D3D11_FEATURE_D3D11_OPTIONS2,
    D3D11_FEATURE_DATA_D3D11_OPTIONS2, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_RASTERIZER_DESC,
    D3D11_SAMPLER_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
    D3D11_TEX2D_ARRAY_SRV, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_UNORM,
    DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIFactory2, IDXGIOutput, IDXGIOutput5_Vtbl,
    IDXGIOutput6, IDXGISwapChain1, IDXGISwapChain2, IDXGISwapChain3, IDXGISwapChain4,
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_HDR_METADATA_HDR10, DXGI_HDR_METADATA_TYPE_HDR10,
    DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};

use super::hdr_policy::{self, DisplayHdr, HdrDeclined, HdrOutput, HdrPref};
use super::picture::{Meta, ShaderParams, Stages, DOVI_BYTES, SHADER};
use super::texture_views::{Place, TextureViews};
use super::{
    dcomp_windows, picture_scissor, unmeasured_peak_nits, DmaBufImportPath, DrawInfo, DrawPath,
    HdrToneMapMode, OutputGamut, RenderParams, UploadIdentity, VideoRenderSettings,
    SDR_REFERENCE_WHITE_NITS,
};
use crate::hwdec::d3d11_windows::{self, D3d11Picture, SharedDevice};
use crate::{
    DoviReshape, FitMode, HdrMetadata, PixelFormat, PlayerError, Result, TransferFunction,
    VideoFrame, ZeroCopyFrame,
};

fn render_err(what: &str, e: windows::core::Error) -> PlayerError {
    PlayerError::Render(format!("D3D11: {what} failed: {e}"))
}

/// Longest wait on the swap chain's frame-latency object before drawing a
/// window frame anyway (a stalled compositor must not stall playback).
const LATENCY_WAIT_MS: u32 = 100;
/// How often it is asked whether the window is on another virtual desktop:
/// frames are neither uploaded nor drawn there.
const HIDDEN_LOOK: Duration = Duration::from_millis(250);

/// Whether the system keeps `hwnd` from being seen (another virtual desktop).
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: a query of a window this process owns, into four bytes.
    let asked = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    asked.is_ok() && cloaked != 0
}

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
// Run-time loaded d3dcompiler_47.dll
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

static COMPILER: OnceLock<std::result::Result<D3dCompileFn, String>> = OnceLock::new();
/// Compiled shader bytecode per target profile (`vs_5_0`, `ps_4_0`, ...)
/// and pixel-shader specialisation ([`Stages`]).
static BYTECODE: Mutex<Vec<(BytecodeKey, Vec<u8>)>> = Mutex::new(Vec::new());

/// Shader profile and pixel-shader stages of a compiled bytecode.
type BytecodeKey = (&'static str, Stages);

/// `D3DCOMPILE_OPTIMIZATION_LEVEL3`.
const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;

/// Compiles `entry` of the embedded HLSL for `target` with the stages of
/// `features` (pixel shaders; vertex shaders pass [`Stages::ALL`]),
/// once per process.
fn compile(entry: &str, target: &'static str, features: Stages) -> Result<Vec<u8>> {
    if let Some((_, code)) = BYTECODE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == (target, features))
    {
        return Ok(code.clone());
    }
    let compiler = COMPILER
        // SAFETY: Microsoft's own library, from System32 only, and the function's documented prototype.
        .get_or_init(|| unsafe { Library::open("d3dcompiler_47.dll")?.get("D3DCompile") })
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
        compiler(
            SHADER.as_ptr().cast(),
            SHADER.len(),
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

/// Views of a picture's luma and chroma.
type PlaneViews = (ID3D11ShaderResourceView, ID3D11ShaderResourceView);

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
    /// The window is on another virtual desktop: frames are skipped.
    hidden: bool,
    /// When that was last looked at.
    looked_at: Instant,
    /// The last draw was skipped: its present shows nothing.
    skipped_draw: bool,
}

impl Drop for WindowTarget {
    fn drop(&mut self) {
        let _ = dcomp_windows::set_video(self.hwnd.0 as isize, None);
        if let Some(handle) = self.latency.take() {
            // SAFETY: the handle came from GetFrameLatencyWaitableObject and
            // is closed exactly once.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

enum Target {
    /// No swap chain: not attached yet, or lost with the device.
    Detached,
    Window(WindowTarget),
}

/// The D3D11 presenter.
pub struct D3d11Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    /// What is asked about the displays: a factory knows them as they were
    /// when it was made, and the device's own cannot be replaced.
    displays: Option<IDXGIFactory1>,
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
    ps_variants: Vec<(Stages, Option<ID3D11PixelShader>)>,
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
    /// Render target: the swap chain's back buffer.
    rtv: Option<ID3D11RenderTargetView>,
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
    shared: Arc<SharedDevice>,
    /// Views of decoder texture slices drawn lately.
    texture_views: TextureViews<PlaneViews>,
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
    /// (Tests look at colours without the noise that hides their steps.)
    #[cfg(test)]
    dithers: bool,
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
    let vs_code = compile("vs_main", vs_target, Stages::ALL)?;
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
                    ByteWidth: DOVI_BYTES as u32,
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

impl D3d11Renderer {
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
        let mut renderer = Self::on_device(shared)?;
        renderer.attach_window(HWND(hwnd), hdr_allowed)?;
        Ok(renderer)
    }

    fn on_device(shared: Arc<SharedDevice>) -> Result<Self> {
        let bundle = shared_bundle(&shared)?;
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
            VideoRenderSettings::default().without_heavy_passes()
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
            target: Target::Detached,
            rtv: None,
            width: 0,
            height: 0,
            planes: None,
            last_upload: None,
            settings,
            forced_peak: None,
            output_pq: false,
            draw_info: DrawInfo::default(),
            frames_presented: 0,
            hdr_request: None,
            device_lost: None,
            reattach: None,
            redraw_requested: false,
            shared,
            texture_views: TextureViews::default(),
            bound_texture: None,
            hdr_pref: HdrPref::from_env(),
            hdr_output: HdrOutput::Sdr(HdrDeclined::StreamIsSdr),
            displays: None,
            display_seen: None,
            display_checked: Instant::now(),
            last_shader: None,
            #[cfg(test)]
            dithers: true,
        })
    }

    /// Creates the swap chain for the picture layer of `hwnd` and hands it to
    /// the window's composition tree.
    fn attach_window(&mut self, hwnd: HWND, hdr_allowed: bool) -> Result<()> {
        let mut client = RECT::default();
        // SAFETY: user32 query of a window this process owns.
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(|e| render_err("GetClientRect", e))?;
        let width = (client.right - client.left).max(1) as u32;
        let height = (client.bottom - client.top).max(1) as u32;
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        // A composition swap chain: a window swap chain would cover the
        // interface.
        let (swapchain, flags) = self
            .composition_swapchain(width, height, format)
            .ok_or_else(|| {
                PlayerError::Render("D3D11: no composition swap chain for the picture".into())
            })?;
        dcomp_windows::set_video(hwnd.0 as isize, Some(&swapchain))
            .map_err(|e| PlayerError::Render(format!("D3D11: picture layer: {e}")))?;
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
            hdr_allowed,
            format,
            hdr_metadata: None,
            flags,
            latency,
            latency_waited: false,
            hidden: false,
            looked_at: Instant::now(),
            skipped_draw: false,
        });
        self.width = width;
        self.height = height;
        self.output_pq = false;
        self.create_back_buffer_view()
    }

    /// A composition swap chain on this device and the flags it was made
    /// with (the caller gives it to a visual).
    fn composition_swapchain(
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
                let desc = Self::swapchain_desc(width, height, format, effect, flags);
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
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags,
        }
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

    /// Resizes the swap chain to `width` x `height` physical pixels. A lost
    /// device is recreated.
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
                // A new size: it can be seen.
                window.hidden = false;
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
            Target::Detached => Err(PlayerError::Render("D3D11: no swap chain".into())),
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

    /// Picture controls, HDR mapping and scaling from the next draw on
    /// (clamped; heavy passes stay off on WARP).
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.settings = settings.clamped();
        if self.warp {
            self.settings = self.settings.without_heavy_passes();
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
    /// state, so another one is made when they changed (a screen plugged in, HDR switched).
    fn display(&mut self) -> Option<DisplayInfo> {
        let Target::Window(window) = &self.target else {
            return None;
        };
        // SAFETY: plain DXGI factory calls with owned results.
        let current = |f: &IDXGIFactory1| unsafe { f.IsCurrent() }.as_bool();
        if !self.displays.as_ref().is_some_and(current) {
            self.displays = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok();
        }
        display_for_window(self.displays.as_ref()?, window.hwnd)
    }

    /// Switches the surface between HDR10 (`R10G10B10A2`, ST 2084 /
    /// BT.2020) and SDR (`B8G8R8A8`, sRGB / BT.709). HDR10 needs `hdr`,
    /// the window's `hdr_allowed`, Windows HDR on for the display and the
    /// swap chain's support; otherwise the surface is SDR. `transfer` is
    /// the content's (HLG is converted to PQ on an HDR10 surface).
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
        if data.len() * 16 != DOVI_BYTES {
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
        let meta = Meta::from(frame);
        self.render_picture(Source::Cpu(frame), meta, width, height, fit)
    }

    /// Draws a hardware decoder's picture straight from its Direct3D 11
    /// texture (no copy to system memory, no upload), like
    /// [`render_frame`](Self::render_frame).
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
        let meta = Meta::from(frame);
        self.render_picture(Source::Texture(picture), meta, width, height, fit)
    }

    fn render_picture(
        &mut self,
        source: Source<'_>,
        frame: Meta,
        width: u32,
        height: u32,
        fit: FitMode,
    ) -> Result<()> {
        self.ensure_device()?;
        self.ensure_target(width, height)?;
        if self.skip_hidden() {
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
                self.bind_texture(picture, &frame)?,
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
        let transfer = frame.transfer();
        let hdr_picture = transfer != TransferFunction::Sdr;
        // Dolby Vision: the tone curve follows the RPU's scene peak (L1);
        // the HDR10 surface gets the RPU's static values (L6) where the
        // stream has none, not the per-scene ones.
        let dovi = frame.dovi();
        let static_metadata = frame.dovi.as_ref().map_or(frame.hdr_metadata, |d| {
            frame.hdr_metadata.merge_fallback(&d.hdr_metadata())
        });
        let peak = frame.peak_nits(self.forced_peak);
        // An HDR10 surface: what the display does not have the light for is
        // brought into its range here, not cut off there.
        let display_peak = self.display_levels().1;
        let hdr_target = hdr_policy::hdr_target_nits(peak, display_peak);
        let brought_down = self.output_pq
            && hdr_picture
            && settings.hdr_tone_map != HdrToneMapMode::Passthrough
            && hdr_target < peak;
        let dovi_on = dovi.is_some_and(|d| self.upload_dovi(d));
        let surface = (self.width, self.height);
        let picture = (frame.width, frame.height);
        let params = RenderParams::new(frame.format, frame.color_space, picture, surface, fit)
            .with_transfer(transfer)
            .with_peak_nits(peak)
            .with_color_range(frame.color_range)
            .with_chroma_location(frame.chroma_location)
            .with_target_depth(if self.output_pq { 10 } else { 8 })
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
        let params = match brought_down {
            true => params.with_tone_target(hdr_target),
            false => params,
        };
        let ref_white = params.ref_white_nits.max(1.0);
        let peak_nits = params.peak_nits.max(ref_white);
        // An SDR picture inside the HDR10 surface sits where Windows puts
        // SDR white on this display (the BT.2408 level when it is unknown).
        let sdr_white = hdr_policy::sdr_white_scale(
            self.display_seen.map_or(0.0, |d| d.sdr_white_nits),
            SDR_REFERENCE_WHITE_NITS,
            1.0,
        );
        let mut shader = ShaderParams::new(picture, &params, &settings, dovi_on);
        shader.enh[3] = sdr_white;
        shader.mode2[1] = i32::from(self.output_pq);
        shader.mode2[2] = i32::from(from_texture);
        shader.src = src;
        shader.siting[2] = f32::from(u8::from(brought_down));
        #[cfg(test)]
        if !self.dithers {
            shader.enh[2] = 0.0;
        }
        let static_peak = unmeasured_peak_nits(transfer, &static_metadata, self.forced_peak);
        let told_peak = match brought_down {
            true => hdr_policy::hdr_target_nits(static_peak, display_peak),
            false => static_peak,
        };
        let told = hdr_policy::brought_down(&static_metadata, told_peak);
        self.update_hdr_metadata(&told, told_peak);
        self.draw(&shader)?;
        self.last_shader = Some(shader);
        self.draw_info = DrawInfo {
            path,
            upload_ms: if from_texture { 0.0 } else { prepare_ms },
            import_ms: if from_texture { prepare_ms } else { 0.0 },
            gpu_ms: None,
            tone_map: settings.hdr_tone_map,
            passthrough: hdr_picture
                && (self.output_pq && !brought_down
                    || settings.hdr_tone_map == HdrToneMapMode::Passthrough),
            target_nits: match self.output_pq && !brought_down {
                true => peak,
                false => ref_white,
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
    fn bind_texture(&mut self, picture: &D3d11Picture, meta: &Meta) -> Result<[f32; 4]> {
        if !Arc::ptr_eq(&self.shared, picture.device()) {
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
        let place = Place {
            texture: texture.as_raw() as usize,
            slice: picture.index(),
            shape: (coded_w, coded_h, picture.format().0),
            pooled: picture.is_pooled(),
        };
        let (luma, chroma) = match self.texture_views.get(place) {
            Some(views) => views.clone(),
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
                let views = (view(luma_format)?, view(chroma_format)?);
                self.texture_views.keep(place, views).clone()
            }
        };
        self.bound_texture = Some((luma, chroma));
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

    /// The last draw was skipped because the window is on another virtual
    /// desktop.
    pub fn is_hidden(&self) -> bool {
        matches!(&self.target, Target::Window(window) if window.hidden)
    }

    /// `true` on another virtual desktop: this frame is not uploaded, drawn
    /// or presented. (A swap chain of this kind is not told when other
    /// windows cover it, and a minimised window has no size to draw for.)
    fn skip_hidden(&mut self) -> bool {
        let Target::Window(window) = &mut self.target else {
            return false;
        };
        if window.looked_at.elapsed() >= HIDDEN_LOOK {
            window.looked_at = Instant::now();
            window.hidden = is_cloaked(window.hwnd);
        }
        window.skipped_draw = window.hidden;
        window.hidden
    }

    /// Whether `frame`'s texture is on the device this presenter draws with,
    /// and that works: a picture from before a loss says nothing about what
    /// the driver can draw.
    pub fn shares_device_with(&self, frame: &ZeroCopyFrame) -> bool {
        let picture = frame.dmabuf.d3d11.as_ref();
        self.device_lost.is_none()
            && !self.shared.is_lost()
            && picture.is_some_and(|p| Arc::ptr_eq(&self.shared, p.device()))
    }

    /// The device is gone and no other could be made yet: the driver may be
    /// on its way back.
    pub fn waits_for_driver(&self) -> bool {
        self.device_lost.is_some()
    }

    /// Before a draw: notices a device removed since the last frame, recreates
    /// a lost one, and attaches the window again if that failed before.
    fn ensure_device(&mut self) -> Result<()> {
        if self.device_lost.is_none() {
            // SAFETY: plain query; S_OK while the device works.
            if let Err(e) = unsafe { self.device.GetDeviceRemovedReason() } {
                self.device_lost = Some(e.code());
            } else if self.shared.is_lost() {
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
    /// GPU removed), then everything made on it: the pipeline and the swap
    /// chain with its HDR mode. Shaders and planes follow on the next draw,
    /// which uploads the picture again. If no new device can be made yet, the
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
        // The shared device: whoever notices the loss first marks it, and
        // decoder and presenter meet again on the next one.
        self.shared.mark_lost();
        self.shared = d3d11_windows::shared_device()
            .map_err(|e| PlayerError::Render(format!("D3D11: {e}")))?;
        let bundle = shared_bundle(&self.shared)?;
        let pipeline = create_pipeline(&bundle)?;
        let window = match &self.target {
            Target::Window(w) => Some((w.hwnd, w.hdr_allowed)),
            Target::Detached => self.reattach.take(),
        };
        self.texture_views.clear();
        self.bound_texture = None;
        self.last_shader = None;
        // Release everything on the old device, the swap chain last: a
        // window takes one flip-model swap chain at a time, and D3D11 only
        // lets go of the back buffers once the context is cleared.
        self.rtv = None;
        self.planes = None;
        self.last_upload = None;
        self.ps = None;
        self.ps_variants.clear();
        // SAFETY: unbinds and flushes the old context.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        self.target = Target::Detached;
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
            None => Ok(()),
        }
    }

    /// A new swap chain for `hwnd` on the recreated device, in the HDR
    /// mode asked for last; on failure tried again before the next draw.
    fn attach_after_recovery(&mut self, hwnd: HWND, hdr_allowed: bool) -> Result<()> {
        if let Err(e) = self.attach_window(hwnd, hdr_allowed) {
            self.target = Target::Detached;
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
        let code = compile("ps_main", self.ps_target, Stages::ALL)?;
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
        let features = Stages::for_draw(shader);
        if features == Stages::ALL {
            return self.full_pixel_shader();
        }
        // What draws when a lean variant is refused: every stage, sampling
        // the same kind of texture (the shader built without macros
        // samples planes, so a decoder texture needs its own full one).
        let array = features.has(Stages::ARRAY);
        let full = Stages::ALL.with(Stages::ARRAY, array);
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
    fn variant(&mut self, features: Stages) -> Option<ID3D11PixelShader> {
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
        if self.skip_hidden() {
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

    /// Shows what was drawn: `Present(1, 0)`. A lost device is recreated (the
    /// picture is lost: an error, and
    /// [`take_redraw_request`](Self::take_redraw_request) asks for it again).
    pub fn present(&mut self) -> Result<()> {
        if let Target::Window(window) = &mut self.target {
            if std::mem::take(&mut window.skipped_draw) {
                // Nothing was drawn, and nobody would see it.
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
            Target::Detached => {
                return Err(PlayerError::Render("D3D11: no swap chain".into()));
            }
        }
        self.frames_presented += 1;
        Ok(())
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

/// Draws without a window, and reads the picture back.
#[cfg(test)]
pub(super) struct Offscreen {
    pub core: D3d11Renderer,
    size: (u32, u32),
    shown: Option<VideoFrame>,
}
#[cfg(test)]
impl Offscreen {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let shared = d3d11_windows::shared_device().map_err(PlayerError::Render)?;
        let mut core = D3d11Renderer::on_device(shared)?;
        // (Each of its passes, also where the processor draws.)
        core.warp = false;
        let desc = texture_desc(
            width,
            height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        );
        let (mut target, mut view) = (None, None);
        // SAFETY: resource creation on a live device.
        unsafe {
            core.device
                .CreateTexture2D(&desc, None, Some(&mut target))
                .map_err(|e| render_err("CreateTexture2D", e))?;
            let target: ID3D11Texture2D =
                target.ok_or_else(|| PlayerError::Render("D3D11: no texture".into()))?;
            core.device
                .CreateRenderTargetView(&target, None, Some(&mut view))
                .map_err(|e| render_err("CreateRenderTargetView", e))?;
        }
        (core.rtv, core.width, core.height) = (view, width, height);
        Ok(Self {
            core,
            size: (width, height),
            shown: None,
        })
    }
    pub fn set_dithers(&mut self, is_so: bool) {
        self.core.dithers = is_so;
    }
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.core.set_hdr_peak_nits(nits);
    }
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.core.set_settings(settings);
    }
    /// What the shader is told of the picture that is there.
    pub fn params(&mut self, fit: FitMode) -> ShaderParams {
        let frame = self.shown.clone().expect("a picture");
        self.render(&frame, fit).expect("it is drawn again");
        self.core.last_shader.expect("it was drawn")
    }
    /// The picture as a window shows it, four bytes a point, red first.
    pub fn render(&mut self, frame: &VideoFrame, fit: FitMode) -> Result<Vec<u8>> {
        // (All tests have one device, and what is set for a picture is set for all: one after the other.)
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let (width, height) = self.size;
        self.shown = Some(frame.clone());
        self.core.render_frame(frame, width, height, fit)?;
        let (_, _, pixels) = self.core.capture()?.expect("a picture");
        Ok(pixels)
    }
}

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
        assert!(!is_device_lost(HRESULT(0)));
        assert!(!is_device_lost(HRESULT(0)));
        assert!(!is_device_lost(windows::Win32::Foundation::E_INVALIDARG));
    }
}
