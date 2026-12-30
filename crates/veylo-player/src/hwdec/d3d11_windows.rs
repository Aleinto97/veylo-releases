//! Windows: the Direct3D 11 device the hardware decoder and the picture's
//! presenter share, and decoder pictures as textures on it.
//!
//! Media Foundation decodes into NV12 / P010 textures on the device behind
//! its `IMFDXGIDeviceManager` ([`super::mf`]). Showing such a texture
//! without a copy needs the presenter ([`crate::render::d3d11`]) on the
//! same device, so there is one, made on first use and kept while either
//! side holds it. A picture leaves the decoder as a [`D3d11Picture`]: the
//! decoder's own texture slice with the sample that keeps it out of the
//! decoder's pool, or (when the pool cannot spare it, or the driver's
//! decoder textures cannot be sampled) a copy made on the GPU into a
//! texture of ours. Either way no pixel passes through system memory.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use veylo_base::log;

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
    DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Media::MediaFoundation::IMFSample;

use super::windows_rules::DRIVER_COMES_BACK;
use crate::PixelFormat;

/// The device shared by the decoder and the presenter.
pub struct SharedDevice {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    /// The adapter's description (`"Intel(R) UHD Graphics 770"`).
    pub adapter_name: String,
    /// WARP / the Microsoft Basic Render Driver: no GPU behind it.
    pub software: bool,
    /// Made with `D3D11_CREATE_DEVICE_VIDEO_SUPPORT` (needed for hardware
    /// decoding on it).
    pub video: bool,
    /// Distinguishes this device from the one before a loss.
    pub generation: u64,
    lost: AtomicBool,
}

// SAFETY: a D3D11 device is free-threaded, and the immediate context is
// made safe for several threads by `SetMultithreadProtected(true)` below.
unsafe impl Send for SharedDevice {}
unsafe impl Sync for SharedDevice {}

impl std::fmt::Debug for SharedDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedDevice")
            .field("adapter", &self.adapter_name)
            .field("software", &self.software)
            .field("video", &self.video)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl SharedDevice {
    /// The device was removed or reset: nobody should start using it.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
            // SAFETY: plain query; S_OK while the device works.
            || unsafe { self.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Notes the loss, so the next [`shared_device`] makes a new device.
    pub fn mark_lost(&self) {
        if !self.lost.swap(true, Ordering::AcqRel) {
            if !self.software {
                *DRIVER_LEFT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            }
            log::warn!(
                "d3d11: the shared device on {} is lost; the next use makes a new one",
                self.adapter_name
            );
        }
    }
}

static SHARED: Mutex<Weak<SharedDevice>> = Mutex::new(Weak::new());
/// When a device on a graphics chip was lost last.
static DRIVER_LEFT: Mutex<Option<Instant>> = Mutex::new(None);

/// The driver may just be on its way back ([`DRIVER_COMES_BACK`]).
fn driver_is_away() -> bool {
    let left = *DRIVER_LEFT.lock().unwrap_or_else(|e| e.into_inner());
    left.is_some_and(|t| t.elapsed() < DRIVER_COMES_BACK)
}
static GENERATION: AtomicU64 = AtomicU64::new(1);

const LEVELS: [D3D_FEATURE_LEVEL; 4] = [
    D3D_FEATURE_LEVEL_11_1,
    D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_10_0,
];

fn create_on(
    adapter: Option<&IDXGIAdapter>,
    driver: D3D_DRIVER_TYPE,
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    // Windows 7 without the platform update rejects a list with 11_1.
    for levels in [&LEVELS[..], &LEVELS[1..]] {
        let mut device = None;
        let mut context = None;
        // SAFETY: plain device creation with owned out values.
        let made = unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                flags,
                Some(levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if made.is_ok() {
            if let (Some(d), Some(c)) = (device, context) {
                return Some((d, c));
            }
        }
    }
    None
}

fn create() -> std::result::Result<SharedDevice, String> {
    let video = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let plain = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let force_warp = std::env::var("VEYLO_D3D11_WARP").is_ok_and(|v| v == "1");
    // SAFETY: DXGI / D3D11 creation and queries with owned results.
    unsafe {
        let adapter: Option<IDXGIAdapter> = if force_warp {
            None
        } else {
            CreateDXGIFactory1::<IDXGIFactory1>()
                .ok()
                .and_then(|f| f.EnumAdapters1(0).ok())
                .and_then(|a| a.cast().ok())
        };
        // The primary adapter with video support, then without (it can
        // still draw), then WARP.
        let mut made = None;
        if let Some(adapter) = &adapter {
            for (flags, with_video) in [(video, true), (plain, false)] {
                if let Some(pair) = create_on(Some(adapter), D3D_DRIVER_TYPE_UNKNOWN, flags) {
                    made = Some((pair, with_video));
                    break;
                }
            }
        }
        if made.is_none() {
            for (flags, with_video) in [(video, true), (plain, false)] {
                if let Some(pair) = create_on(None, D3D_DRIVER_TYPE_WARP, flags) {
                    made = Some((pair, with_video));
                    break;
                }
            }
        }
        let ((device, context), video) =
            made.ok_or_else(|| "no Direct3D 11 device (hardware or WARP)".to_string())?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
        let on = dxgi.GetAdapter().map_err(|e| format!("GetAdapter: {e}"))?;
        let desc = on.GetDesc().map_err(|e| format!("GetDesc: {e}"))?;
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&desc.Description[..end]);
        let flagged = on
            .cast::<IDXGIAdapter1>()
            .ok()
            .and_then(|a| a.GetDesc1().ok())
            .is_some_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
        // Microsoft Basic Render Driver.
        let software = flagged || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c);
        if software && !force_warp && driver_is_away() {
            return Err("the graphics driver is not back yet".into());
        }
        Ok(SharedDevice {
            device,
            context,
            adapter_name,
            software,
            video,
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            lost: AtomicBool::new(false),
        })
    }
}

/// The device decoder and presenter share: the live one, or a new one on
/// the primary adapter (WARP when no GPU works, or `VEYLO_D3D11_WARP=1`).
/// Right after a graphics driver went away there is none until it is back or
/// has had its time.
pub fn shared_device() -> std::result::Result<Arc<SharedDevice>, String> {
    let mut slot = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(device) = slot.upgrade() {
        if !device.is_lost() {
            return Ok(device);
        }
        device.mark_lost();
    }
    let device = Arc::new(create()?);
    log::info!(
        "d3d11: shared device on {}{}{}",
        device.adapter_name,
        if device.software { " (software)" } else { "" },
        if device.video {
            ""
        } else {
            ", no video support"
        }
    );
    *slot = Arc::downgrade(&device);
    Ok(device)
}

// ---------------------------------------------------------------------------
// Whether anybody can draw decoder textures, and what the decoder does
// ---------------------------------------------------------------------------

/// A presenter on the shared device is ready to draw decoder textures.
static SINK_READY: AtomicBool = AtomicBool::new(false);

/// The presenter's side: decoder textures can (`true`) or can no longer be
/// drawn. Decoders hand out copied CPU pictures while it is `false`, from
/// the next packet on, in the same session.
pub fn set_texture_sink(ready: bool) {
    SINK_READY.store(ready, Ordering::Release);
}

pub fn texture_sink_ready() -> bool {
    SINK_READY.load(Ordering::Acquire)
}

/// How the open hardware decoder hands its pictures out, for the stats
/// and the logs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecodePath {
    /// The decoder's name (`mediafoundation-hevc (...)`); empty before
    /// any decoder was opened.
    pub decoder: String,
    /// Pictures decode on the GPU (DXVA).
    pub gpu_decode: bool,
    /// Pictures can leave as textures.
    pub textures: bool,
    /// Why not, when they cannot (`"software adapter (...)"`, ...).
    pub declined: String,
}

static PATH: Mutex<Option<DecodePath>> = Mutex::new(None);

pub(crate) fn set_decode_path(path: DecodePath) {
    *PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

/// The path of the decoder opened last.
pub fn decode_path() -> DecodePath {
    PATH.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------

/// Textures of ours that detached pictures are copied into, reused.
#[derive(Debug, Default)]
pub(crate) struct DetachPool {
    free: Mutex<Vec<(DetachKey, ID3D11Texture2D)>>,
}

// SAFETY: textures of a free-threaded device behind a mutex.
unsafe impl Send for DetachPool {}
unsafe impl Sync for DetachPool {}

/// Format, width, height and device generation of a pooled texture.
type DetachKey = (i32, u32, u32, u64);

/// Idle textures kept for reuse (a 4K P010 one is 24 MB).
const DETACH_POOL_IDLE: usize = 4;

impl DetachPool {
    fn take(
        &self,
        device: &SharedDevice,
        key: DetachKey,
    ) -> windows::core::Result<ID3D11Texture2D> {
        {
            let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
            free.retain(|(k, _)| *k == key);
            if let Some((_, texture)) = free.pop() {
                return Ok(texture);
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: key.1,
            Height: key.2,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT(key.0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: resource creation on a live device.
        unsafe {
            device
                .device
                .CreateTexture2D(&desc, None, Some(&mut texture))
        }?;
        texture.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
    }

    fn give_back(&self, key: DetachKey, texture: ID3D11Texture2D) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < DETACH_POOL_IDLE {
            free.push((key, texture));
        }
    }
}

enum Keep {
    /// The decoder's own texture: the sample keeps it out of its pool.
    Sample(#[allow(dead_code)] IMFSample),
    /// A texture of ours, handed back to the pool on drop.
    Detached(Arc<DetachPool>, DetachKey),
}

/// One decoded picture as a texture on the shared device.
pub struct D3d11Picture {
    texture: Option<ID3D11Texture2D>,
    /// Array slice of `texture` holding the picture.
    index: u32,
    /// `texture` is a decoder's pool, and not one picture's alone.
    pooled: bool,
    format: DXGI_FORMAT,
    /// Size of the texture (the coded picture, padded).
    coded: (u32, u32),
    /// Visible part: x, y, width, height.
    crop: (u32, u32, u32, u32),
    device: Arc<SharedDevice>,
    keep: Keep,
}

// SAFETY: D3D11 resources and MF samples are free-threaded COM objects;
// the picture only hands out references to them.
unsafe impl Send for D3d11Picture {}
unsafe impl Sync for D3d11Picture {}

impl std::fmt::Debug for D3d11Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3d11Picture")
            .field("index", &self.index)
            .field("format", &self.format.0)
            .field("coded", &self.coded)
            .field("crop", &self.crop)
            .field("detached", &self.is_detached())
            .finish_non_exhaustive()
    }
}

impl Drop for D3d11Picture {
    fn drop(&mut self) {
        if let (Keep::Detached(pool, key), Some(texture)) = (&self.keep, self.texture.take()) {
            pool.give_back(*key, texture);
        }
    }
}

/// What a decoder texture is, read from its description.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextureInfo {
    pub format: DXGI_FORMAT,
    pub width: u32,
    pub height: u32,
    /// Pictures in it: a decoder's pool is one texture of many slices.
    pub slices: u32,
    /// The texture can be sampled by a shader as it is.
    pub shader_resource: bool,
}

pub(crate) fn texture_info(texture: &ID3D11Texture2D) -> TextureInfo {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: plain query of a live texture.
    unsafe { texture.GetDesc(&mut desc) };
    TextureInfo {
        format: desc.Format,
        width: desc.Width,
        height: desc.Height,
        slices: desc.ArraySize,
        shader_resource: desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0,
    }
}

/// The pixel format of an NV12 / P010 texture (`None`: not one of them).
pub(crate) fn pixel_format_of(format: DXGI_FORMAT) -> Option<PixelFormat> {
    if format == DXGI_FORMAT_NV12 {
        Some(PixelFormat::Nv12)
    } else if format == DXGI_FORMAT_P010 {
        Some(PixelFormat::P010)
    } else {
        None
    }
}

impl D3d11Picture {
    /// The decoder's own texture slice; `sample` keeps it until dropped.
    pub(crate) fn direct(
        device: Arc<SharedDevice>,
        texture: ID3D11Texture2D,
        index: u32,
        info: TextureInfo,
        crop: (u32, u32, u32, u32),
        sample: IMFSample,
    ) -> Self {
        Self {
            texture: Some(texture),
            index,
            pooled: info.slices > 1,
            format: info.format,
            coded: (info.width, info.height),
            crop,
            device,
            keep: Keep::Sample(sample),
        }
    }

    /// A copy of slice `index` of `texture`, made on the GPU into a
    /// texture from `pool`; the decoder's texture is free again when the
    /// caller drops its sample.
    pub(crate) fn detached(
        device: Arc<SharedDevice>,
        pool: &Arc<DetachPool>,
        texture: &ID3D11Texture2D,
        index: u32,
        info: TextureInfo,
        crop: (u32, u32, u32, u32),
    ) -> windows::core::Result<Self> {
        let key = (info.format.0, info.width, info.height, device.generation);
        let own = pool.take(&device, key)?;
        // SAFETY: both textures live on the shared device, same format and
        // size; the immediate context is multithread-protected.
        unsafe {
            device
                .context
                .CopySubresourceRegion(&own, 0, 0, 0, 0, texture, index, None);
        }
        Ok(Self {
            texture: Some(own),
            index: 0,
            pooled: false,
            format: info.format,
            coded: (info.width, info.height),
            crop,
            device,
            keep: Keep::Detached(pool.clone(), key),
        })
    }

    /// A copy on the GPU rather than the decoder's own texture.
    pub fn is_detached(&self) -> bool {
        matches!(self.keep, Keep::Detached(..))
    }

    pub fn pixel_format(&self) -> Option<PixelFormat> {
        pixel_format_of(self.format)
    }

    /// Texture size in pixels.
    pub fn coded_size(&self) -> (u32, u32) {
        self.coded
    }

    /// Visible part: x, y, width, height.
    pub fn crop(&self) -> (u32, u32, u32, u32) {
        self.crop
    }

    pub(crate) fn texture(&self) -> Option<&ID3D11Texture2D> {
        self.texture.as_ref()
    }

    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    pub(crate) fn is_pooled(&self) -> bool {
        self.pooled
    }

    pub(crate) fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    pub(crate) fn device(&self) -> &Arc<SharedDevice> {
        &self.device
    }
}
