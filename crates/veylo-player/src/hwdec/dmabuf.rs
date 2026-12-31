//! Zero-copy DMA-BUF export of VA surfaces (`vaExportSurfaceHandle` with
//! `VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`), as a renderer would import
//! decoded pictures without a CPU copy.

use std::ffi::{c_uint, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use veylo_base::log;

use super::ffi::*;
use super::vaapi::{hw_err, Display};
use crate::{DmaBufExport, DmaBufObject, DmaBufPlane, PixelFormat, PlayerError, Result};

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

/// Export `surface` as a dma-buf, or two where its driver keeps chroma in
/// a buffer of its own. Every exported fd is owned at once, so extra objects
/// are closed on success and on every error path.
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
    let fds: Vec<OwnedFd> = desc.objects[..num_objects.min(4)]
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
    let (planes, objects) = planes_in(layers, &same_buffers(&fds))?;
    let mut fds: Vec<Option<OwnedFd>> = fds.into_iter().map(Some).collect();
    let mut buffer = |object: usize| {
        let fd = fds.get_mut(object).and_then(Option::take)?;
        let modifier = desc.objects[object].drm_format_modifier;
        Some(DmaBufObject { fd, modifier })
    };
    let first = buffer(objects[0]).ok_or_else(|| hw_err("an exported surface without a buffer"))?;
    Ok(DmaBufExport {
        width: desc.width,
        height: desc.height,
        fourcc: composed_fourcc(layers),
        modifier: first.modifier,
        fd: first.fd,
        second: objects.get(1).and_then(|&object| buffer(object)),
        planes,
    })
}

/// For each fd, the first one that names the same buffer: Mesa up to 24.0
/// exports one per plane of the one buffer it has.
fn same_buffers(fds: &[OwnedFd]) -> Vec<usize> {
    let buffers: Vec<_> = fds.iter().map(veylo_base::unix::identity).collect();
    let first = |i: usize| {
        buffers[..i]
            .iter()
            .position(|b| b.is_some() && *b == buffers[i])
    };
    (0..fds.len()).map(|i| first(i).unwrap_or(i)).collect()
}

/// The planes of an exported surface and the objects they lie in, one or
/// two, each once. `same`: see [`same_buffers`].
fn planes_in(layers: &[VADRMPRIMELayer], same: &[usize]) -> Result<(Vec<DmaBufPlane>, Vec<usize>)> {
    let (mut planes, mut objects) = (Vec::new(), Vec::new());
    for layer in layers {
        for p in 0..(layer.num_planes as usize).min(4) {
            let named = layer.object_index[p] as usize;
            let object = *same
                .get(named)
                .ok_or_else(|| hw_err(format!("surface plane in unknown DRM object {named}")))?;
            let at = objects
                .iter()
                .position(|&o| o == object)
                .unwrap_or_else(|| {
                    objects.push(object);
                    objects.len() - 1
                });
            planes.push(DmaBufPlane {
                offset: layer.offset[p],
                pitch: layer.pitch[p],
                object: at as u8,
            });
        }
    }
    match objects.len() {
        1 | 2 => Ok((planes, objects)),
        n => Err(hw_err(format!("surface planes in {n} DRM objects"))),
    }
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

/// A picture of the graphics as the tests see it: as bytes, to read and to write.
#[cfg(test)]
pub(crate) mod mapped {
    use std::ffi::{c_int, c_ulong, c_void};
    use std::os::fd::{AsRawFd, RawFd};
    use std::ptr::null_mut;

    use crate::DmaBufExport;

    unsafe extern "C" {
        fn mmap(
            at: *mut c_void,
            long: usize,
            may: c_int,
            how: c_int,
            file: RawFd,
            from: isize,
        ) -> *mut c_void;
        fn munmap(at: *mut c_void, long: usize) -> c_int;
        fn ioctl(file: RawFd, what: c_ulong, ...) -> c_int;
    }
    /// `PROT_READ`, `PROT_WRITE`; `MAP_SHARED`
    const READ: c_int = 1;
    const WRITE: c_int = 2;
    const SHARED: c_int = 1;

    /// (Between a `DMA_BUF_IOCTL_SYNC` that says so and one that says that it is over.)
    pub struct Mapping {
        fd: RawFd,
        ptr: *mut u8,
        len: usize,
    }
    impl Mapping {
        /// None for what cannot be reached so.
        pub fn new(export: &DmaBufExport) -> Option<Self> {
            let fd = export.fd.as_raw_fd();
            let len = usize::try_from(veylo_base::unix::length(&export.fd)?).ok()?;
            let map = |may| {
                // SAFETY: a new place for as much as there is.
                let ptr = unsafe { mmap(null_mut(), len, may, SHARED, fd, 0) };
                (ptr as isize != -1).then_some(ptr.cast())
            };
            if len == 0 {
                return None;
            }
            // (What a decoder gives may be there to be read alone.)
            let ptr = map(READ | WRITE).or_else(|| map(READ))?;
            let its = Self { fd, ptr, len };
            its.sync(3);
            Some(its)
        }
        fn sync(&self, how: u64) {
            /// `_IOW('b', 0, struct dma_buf_sync)`
            const DMA_BUF_IOCTL_SYNC: c_ulong = 0x4008_6200;
            // SAFETY: the one number that it wants.
            unsafe { ioctl(self.fd, DMA_BUF_IOCTL_SYNC, &how) };
        }
        pub fn bytes(&mut self) -> &mut [u8] {
            // SAFETY: as many as are there, until this goes.
            unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }
    impl Drop for Mapping {
        fn drop(&mut self) {
            /// `DMA_BUF_SYNC_END`
            const OVER: u64 = 4;
            self.sync(3 | OVER);
            // SAFETY: what was given, once.
            unsafe { munmap(self.ptr.cast(), self.len) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(format: u32, object: u32, offset: u32) -> VADRMPRIMELayer {
        VADRMPRIMELayer {
            drm_format: format,
            num_planes: 1,
            object_index: [object, 0, 0, 0],
            offset: [offset, 0, 0, 0],
            pitch: [256, 0, 0, 0],
        }
    }

    /// Two fds of one buffer are one; two buffers go out as two.
    #[test]
    fn a_surface_in_one_or_two_buffers() {
        let folder = veylo_base::temp::folder().unwrap();
        let file = |name| OwnedFd::from(std::fs::File::create(folder.path().join(name)).unwrap());
        let (one, other) = (file("one"), file("other"));
        let twice = [one.try_clone().unwrap(), one.try_clone().unwrap()];
        assert_eq!(same_buffers(&twice), [0, 0]);
        assert_eq!(same_buffers(&[one, other]), [0, 1]);

        let layers = [layer(DRM_FORMAT_R8, 0, 0), layer(DRM_FORMAT_GR88, 1, 4096)];
        assert_eq!(composed_fourcc(&layers), DRM_FORMAT_NV12);
        let plane = |offset: u32, object: u8| DmaBufPlane {
            offset,
            pitch: 256,
            object,
        };
        // Mesa up to 24.0.
        let (planes, objects) = planes_in(&layers, &[0, 0]).unwrap();
        assert_eq!(
            (planes, objects),
            (vec![plane(0, 0), plane(4096, 0)], vec![0])
        );
        // NVIDIA's driver.
        let (planes, objects) = planes_in(&layers, &[0, 1]).unwrap();
        assert_eq!(
            (planes, objects),
            (vec![plane(0, 0), plane(4096, 1)], vec![0, 1])
        );
        assert!(planes_in(&layers, &[0]).is_err());
        assert!(planes_in(&[], &[0]).is_err());
    }
}
