//! Zero-copy DMA-BUF export of VA surfaces (`vaExportSurfaceHandle` with
//! `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`), as a renderer would import
//! decoded pictures without a CPU copy.

use std::ffi::{c_uint, c_void};
use std::os::fd::{FromRawFd, OwnedFd};

use super::ffi::*;
use super::vaapi::{hw_err, Display};
use crate::{DmaBufExport, DmaBufPlane, PixelFormat, PlayerError, Result};

use super::{
    DRM_FORMAT_GR1616, DRM_FORMAT_GR88, DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_R16,
    DRM_FORMAT_R8,
};

/// The composed DRM format of a separate-layer export (`R8` + `GR88` is
/// NV12, `R16` + `GR1616` is P010); single layers keep their own format.
fn composed_fourcc(layers: &[VADRMPRIMELayer]) -> u32 {
    match layers {
        [one] => one.drm_format,
        [y, uv] => match (y.drm_format, uv.drm_format) {
            (DRM_FORMAT_R8, DRM_FORMAT_GR88) => DRM_FORMAT_NV12,
            (DRM_FORMAT_R16, DRM_FORMAT_GR1616) => DRM_FORMAT_P010,
            (y, _) => y,
        },
        _ => layers.first().map_or(0, |l| l.drm_format),
    }
}

/// Export `surface` as one dma-buf. Every exported fd is owned at once, so
/// extra objects are closed on success and on every error path.
pub(super) fn export_surface(display: &Display, surface: VASurfaceID) -> Result<DmaBufExport> {
    let api = &display.api;
    let mut desc = VADRMPRIMESurfaceDescriptor::default();
    let mut last = None;
    for flags in [
        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS,
    ] {
        desc = VADRMPRIMESurfaceDescriptor::default();
        let status = unsafe {
            (api.vaExportSurfaceHandle)(
                display.dpy,
                surface,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                flags,
                &mut desc as *mut VADRMPRIMESurfaceDescriptor as *mut c_void,
            )
        };
        match display.check(status, "vaExportSurfaceHandle") {
            Ok(()) => {
                log::debug!(
                    "vaExportSurfaceHandle(flags {flags:#x}): {} objects, layers {:?}",
                    desc.num_objects,
                    desc.layers[..(desc.num_layers as usize).min(4)]
                        .iter()
                        .map(|l| (l.drm_format.to_le_bytes(), l.num_planes))
                        .collect::<Vec<_>>()
                );
                last = None;
                break;
            }
            Err(e) => last = Some(e),
        }
    }
    if let Some(e) = last {
        return Err(e);
    }
    let num_objects = desc.num_objects as usize;
    // SAFETY: the driver handed us ownership of each object's fd.
    let mut fds: Vec<OwnedFd> = desc.objects[..num_objects.min(4)]
        .iter()
        .filter(|o| o.fd >= 0)
        .map(|o| unsafe { OwnedFd::from_raw_fd(o.fd) })
        .collect();
    if num_objects == 0 || num_objects > 4 || fds.len() != num_objects {
        return Err(hw_err(format!(
            "vaExportSurfaceHandle returned {num_objects} objects"
        )));
    }
    let num_layers = desc.num_layers as usize;
    if num_layers == 0 || num_layers > 4 {
        return Err(hw_err(format!(
            "vaExportSurfaceHandle returned {num_layers} layers"
        )));
    }
    let layers = &desc.layers[..num_layers];
    let mut planes = Vec::new();
    for layer in layers {
        for p in 0..(layer.num_planes as usize).min(4) {
            if layer.object_index[p] != 0 {
                return Err(PlayerError::HwDec(format!(
                    "surface plane lives in DRM object {} (multi-object exports are not supported)",
                    layer.object_index[p]
                )));
            }
            planes.push(DmaBufPlane {
                offset: layer.offset[p],
                pitch: layer.pitch[p],
            });
        }
    }
    let fd = fds.swap_remove(0);
    drop(fds);
    Ok(DmaBufExport {
        width: desc.width,
        height: desc.height,
        fourcc: composed_fourcc(layers),
        modifier: desc.objects[0].drm_format_modifier,
        fd,
        planes,
    })
}

/// Create a bare `format` surface on the first usable render node and
/// export it (see [`super::probe_vaapi_dmabuf`]).
pub(super) fn probe(format: PixelFormat, width: u32, height: u32) -> Result<DmaBufExport> {
    let rt_format: c_uint = match format {
        PixelFormat::Nv12 => VA_RT_FORMAT_YUV420,
        PixelFormat::P010 => VA_RT_FORMAT_YUV420_10,
        PixelFormat::Rgba8 => {
            return Err(PlayerError::UnsupportedCodec(
                "DMA-BUF probe supports NV12 and P010 surfaces".into(),
            ))
        }
    };
    let display = Display::open()?;
    let api = display.api.clone();
    let mut surface = VA_INVALID_SURFACE;
    unsafe {
        display.check(
            (api.vaCreateSurfaces)(
                display.dpy,
                rt_format,
                width,
                height,
                &mut surface,
                1,
                std::ptr::null_mut(),
                0,
            ),
            "vaCreateSurfaces",
        )?;
    }
    let result = export_surface(&display, surface);
    // The exported dma-buf keeps its storage alive after the surface goes.
    unsafe {
        (api.vaDestroySurfaces)(display.dpy, &mut surface, 1);
    }
    result
}
