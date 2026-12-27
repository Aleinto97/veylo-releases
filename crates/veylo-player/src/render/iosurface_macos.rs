//! A decoded picture as textures of the GPU that draws it, without a copy (macOS).
//!
//! VideoToolbox decodes into IOSurfaces, which Metal samples where they lie. [`planes`] makes the two
//! planes of one textures of wgpu's own device; they keep the picture's buffer from going back to the
//! decoder until the GPU is through with them.

use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};
use wgpu::hal::api::Metal;
use wgpu::TextureFormat as Tf;

use crate::hwdec::pixel_buffer_macos::PixelBufferImage;
use crate::{PlayerError, Result};

/// A picture's buffer, kept for as long as a texture of it lives.
struct Held(#[allow(dead_code)] PixelBufferImage);

// SAFETY: nothing can be reached through a shared reference to it.
unsafe impl Sync for Held {}

fn err(what: &str) -> PlayerError {
    PlayerError::Render(format!("a decoder's picture as a texture: {what}"))
}

fn metal_format(format: Tf) -> Option<MTLPixelFormat> {
    Some(match format {
        Tf::R8Unorm => MTLPixelFormat::R8Unorm,
        Tf::Rg8Unorm => MTLPixelFormat::RG8Unorm,
        Tf::R16Unorm => MTLPixelFormat::R16Unorm,
        Tf::Rg16Unorm => MTLPixelFormat::RG16Unorm,
        Tf::R16Uint => MTLPixelFormat::R16Uint,
        Tf::Rg16Uint => MTLPixelFormat::RG16Uint,
        _ => return None,
    })
}

/// The luma and chroma planes of `image` as textures of `device` in `formats`.
pub(super) fn planes(
    device: &wgpu::Device,
    image: &PixelBufferImage,
    formats: [Tf; 2],
) -> Result<[wgpu::Texture; 2]> {
    let surface = image.iosurface().cast::<IOSurfaceRef>();
    if surface.is_null() {
        return Err(err("it is in no IOSurface"));
    }
    // SAFETY: valid while `image` lives.
    let surface = unsafe { &*surface };
    let raw = {
        // SAFETY: only its `MTLDevice` is taken, to make textures with.
        let hal = unsafe { device.as_hal::<Metal>() };
        hal.ok_or_else(|| err("the device is not Metal's"))?
            .raw_device()
            .clone()
    };
    let (width, height) = image.size();
    let sizes = [(width, height), (width.div_ceil(2), height.div_ceil(2))];
    let plane = |index: usize| -> Result<wgpu::Texture> {
        let ((width, height), format) = (sizes[index], formats[index]);
        let metal = metal_format(format).ok_or_else(|| err("no such format"))?;
        let (w, h) = (width as usize, height as usize);
        if w == 0
            || h == 0
            || index >= surface.plane_count()
            || surface.width_of_plane(index) < w
            || surface.height_of_plane(index) < h
        {
            return Err(err("its planes have another shape"));
        }
        // SAFETY: a description, of a size the surface has.
        let wanted = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                metal, w, h, false,
            )
        };
        wanted.setUsage(MTLTextureUsage::ShaderRead);
        let texture = raw
            .newTextureWithDescriptor_iosurface_plane(&wanted, surface, index)
            .ok_or_else(|| err("Metal refused it"))?;
        let held = Held(image.clone());
        // SAFETY: a texture of this very device, as described below.
        let texture = unsafe {
            wgpu::hal::metal::Device::texture_from_raw(
                texture,
                format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent {
                    width,
                    height,
                    depth: 1,
                },
                Some(Box::new(move || drop(held))),
            )
        };
        let described = wgpu::TextureDescriptor {
            label: Some("veylo-player decoder plane"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        // SAFETY: as above, and it holds the decoded picture.
        Ok(unsafe {
            device.create_texture_from_hal::<Metal>(
                texture,
                &described,
                wgpu::TextureUses::RESOURCE,
            )
        })
    };
    Ok([plane(0)?, plane(1)?])
}
