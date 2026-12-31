//! The interface drawn by Metal, as OpenGL draws it elsewhere.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{
    ColorImage, PaintCallbackInfo, TextureFilter, TextureId, TextureOptions, TextureWrapMode,
    TexturesDelta,
};
use veylo_base::objc::{class, text, Held, Id};
use veylo_base::{log, msg};

use super::graphics::{why, Canvas, Cut, Region, BGRA8, RGBA8, SHARED};
use crate::paint::{cut, Paint};

/// (The noise that hides the steps of a gradient is the same as OpenGL's.)
const SHADERS: &str = "
#include <metal_stdlib>
using namespace metal;
struct Vertex { packed_float2 place; packed_float2 at; packed_uchar4 color; };
struct Corner { float4 place [[position]]; float4 color; float2 at; };
vertex Corner lay(uint which [[vertex_id]], const device Vertex* all [[buffer(0)]],
                  constant float2& size [[buffer(1)]]) {
    const device Vertex& one = all[which];
    Corner corner;
    float2 place = float2(one.place);
    corner.place = float4(2.0 * place.x / size.x - 1.0, 1.0 - 2.0 * place.y / size.y, 0.0, 1.0);
    corner.color = float4(uchar4(one.color)) / 255.0;
    corner.at = float2(one.at);
    return corner;
}
fragment float4 fill(Corner corner [[stage_in]], texture2d<float> picture [[texture(0)]],
                     sampler how [[sampler(0)]]) {
    float4 color = corner.color * picture.sample(how, corner.at);
    float noise = fract(52.9829189 * fract(0.06711056 * corner.place.x + 0.00583715 * corner.place.y));
    color.rgb += (noise - 0.5) * 0.95 / 255.0;
    return color;
}
// A part of the window is emptied.
vertex float4 whole(uint which [[vertex_id]]) {
    return float4(float2(which == 1 ? 3.0 : -1.0, which == 2 ? 3.0 : -1.0), 0.0, 1.0);
}
fragment float4 nothing() { return float4(0.0); }
";

/// What is drawn in between by somebody else, with Metal as they like: the callback of a [`egui::PaintCallback`].
pub struct Callback(Box<Draw>);
type Draw = dyn Fn(PaintCallbackInfo, &Drawing<'_>) + Send + Sync;
impl Callback {
    pub fn new(draw: impl Fn(PaintCallbackInfo, &Drawing<'_>) + Send + Sync + 'static) -> Self {
        Self(Box::new(draw))
    }
}
/// What they draw with.
pub struct Drawing<'a> {
    pub device: &'a Held,
    pub encoder: &'a Held,
}

struct Picture {
    texture: Held,
    sampler: Held,
    size: [usize; 2],
    has_smaller: bool,
}
pub struct Painter {
    canvas: Rc<Canvas>,
    fills: Held,
    empties: Held,
    pictures: HashMap<TextureId, Picture>,
    samplers: HashMap<TextureOptions, Held>,
    has_failed: bool,
}
impl Painter {
    pub fn new(canvas: Rc<Canvas>) -> Result<Self, String> {
        let library = canvas.graphics.compile(SHADERS)?;
        let make = |vertex: &str, fragment: &str, blends: bool| {
            // SAFETY: plain messages; what is made is ours, and each knows its messages.
            unsafe {
                let function = |name| {
                    Held::ours(msg!(Id, library.id(), c"newFunctionWithName:", Id: text(name)))
                };
                let (Some(vertex), Some(fragment)) = (function(vertex), function(fragment)) else {
                    return Err("a shader without its function".to_owned());
                };
                let look = Held::ours(msg!(Id, class(c"MTLRenderPipelineDescriptor"), c"new"));
                let look = look.ok_or("no Metal")?;
                msg!((), look.id(), c"setVertexFunction:", Id: vertex.id());
                msg!((), look.id(), c"setFragmentFunction:", Id: fragment.id());
                let parts = msg!(Id, look.id(), c"colorAttachments");
                let part = msg!(Id, parts, c"objectAtIndexedSubscript:", usize: 0);
                msg!((), part, c"setPixelFormat:", usize: BGRA8);
                if blends {
                    // Colours have their transparency in them already. What is seen through of the window itself adds
                    // up. (`MTLBlendFactorOne`, `...OneMinusSourceAlpha`, `...OneMinusDestinationAlpha`)
                    msg!((), part, c"setBlendingEnabled:", i8: 1);
                    msg!((), part, c"setSourceRGBBlendFactor:", usize: 1);
                    msg!((), part, c"setDestinationRGBBlendFactor:", usize: 5);
                    msg!((), part, c"setSourceAlphaBlendFactor:", usize: 9);
                    msg!((), part, c"setDestinationAlphaBlendFactor:", usize: 1);
                }
                let mut wrong: Id = null_mut();
                let made = msg!(
                    Id, canvas.graphics.device.id(), c"newRenderPipelineStateWithDescriptor:error:",
                    Id: look.id(), *mut Id: &mut wrong,
                );
                Held::ours(made).ok_or_else(|| format!("what draws the interface: {}", why(wrong)))
            }
        };
        Ok(Self {
            fills: make("lay", "fill", true)?,
            empties: make("whole", "nothing", false)?,
            pictures: HashMap::new(),
            samplers: HashMap::new(),
            has_failed: false,
            canvas,
        })
    }
    /// All corners of a frame, or the order they are drawn in, side by side.
    fn bytes<'a, T: 'a>(&self, parts: impl Iterator<Item = &'a [T]> + Clone) -> Option<Held> {
        let long: usize = parts.clone().map(size_of_val).sum();
        let device = self.canvas.graphics.device.id();
        // SAFETY: a buffer as long as all of them, which nobody else knows of yet. The commands that use it hold it.
        unsafe {
            let made = msg!(Id, device, c"newBufferWithLength:options:", usize: long.max(4), usize: SHARED);
            let buffer = Held::ours(made)?;
            let mut to = msg!(*mut u8, buffer.id(), c"contents");
            for part in parts {
                let long = size_of_val(part);
                std::ptr::copy_nonoverlapping(part.as_ptr().cast(), to, long);
                to = to.add(long);
            }
            Some(buffer)
        }
    }
    fn begin(&self, encoder: &Held, points: [f32; 2], vertices: &Held) {
        // SAFETY: plain messages; the numbers are copied.
        unsafe {
            let encoder = encoder.id();
            msg!((), encoder, c"setRenderPipelineState:", Id: self.fills.id());
            msg!((), encoder, c"setVertexBuffer:offset:atIndex:", Id: vertices.id(), usize: 0, usize: 0);
            msg!(
                (), encoder, c"setVertexBytes:length:atIndex:",
                *const c_void: points.as_ptr().cast(), usize: 8, usize: 1,
            );
        }
    }
    fn draw(&self, size: [u32; 2], scale: f32, all: &[ClippedPrimitive]) -> Option<()> {
        let meshes = all.iter().filter_map(|one| match &one.primitive {
            Primitive::Mesh(mesh) => Some(mesh),
            _ => None,
        });
        let vertices =
            self.bytes::<Vertex>(meshes.clone().map(|mesh: &Mesh| &mesh.vertices[..]))?;
        let indices = self.bytes::<u32>(meshes.map(|mesh: &Mesh| &mesh.indices[..]))?;
        let points = size.map(|side| side as f32 / scale);
        let encoder = self.canvas.encoder()?;
        self.begin(&encoder, points, &vertices);
        let (mut index, mut vertex) = (0_usize, 0_usize);
        for one in all {
            let part = match &one.primitive {
                Primitive::Clear(rect) => one.clip_rect.intersect(*rect),
                _ => one.clip_rect,
            };
            let [left, top, right, bottom] = cut(size, scale, part).map(|side| side as usize);
            let place = Cut {
                x: left,
                y: top,
                wide: right.saturating_sub(left),
                high: bottom.saturating_sub(top),
            };
            let is_seen = place.wide > 0 && place.high > 0;
            let encoder = &encoder;
            // SAFETY: the corners were put there, every index is one of them (that is what the interface makes a mesh
            // of), and the part lies inside of the picture.
            unsafe {
                if is_seen {
                    msg!((), encoder.id(), c"setScissorRect:", Cut: place);
                }
                match &one.primitive {
                    Primitive::Mesh(mesh) => {
                        let (first, corner) = (index, vertex);
                        index += mesh.indices.len();
                        vertex += mesh.vertices.len();
                        let Some(picture) = self.pictures.get(&mesh.texture_id).filter(|_| is_seen)
                        else {
                            continue;
                        };
                        if mesh.indices.is_empty() {
                            continue;
                        }
                        let (texture, sampler) = (picture.texture.id(), picture.sampler.id());
                        msg!((), encoder.id(), c"setFragmentTexture:atIndex:", Id: texture, usize: 0);
                        msg!((), encoder.id(), c"setFragmentSamplerState:atIndex:", Id: sampler, usize: 0);
                        // (Where its corners begin, and not a number added to each: older graphics know no such thing.)
                        msg!(
                            (), encoder.id(), c"setVertexBufferOffset:atIndex:",
                            usize: corner * size_of::<Vertex>(), usize: 0,
                        );
                        // `MTLPrimitiveTypeTriangle`, `MTLIndexTypeUInt32`
                        msg!(
                            (), encoder.id(),
                            c"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
                            usize: 3, usize: mesh.indices.len(), usize: 1, Id: indices.id(), usize: first * 4,
                        );
                    }
                    Primitive::Clear(_) if is_seen => {
                        msg!((), encoder.id(), c"setRenderPipelineState:", Id: self.empties.id());
                        msg!(
                            (), encoder.id(), c"drawPrimitives:vertexStart:vertexCount:",
                            usize: 3, usize: 0, usize: 3,
                        );
                        self.begin(encoder, points, &vertices);
                    }
                    Primitive::Callback(callback) if is_seen && callback.rect.is_positive() => {
                        let info = PaintCallbackInfo {
                            viewport: callback.rect,
                            clip_rect: one.clip_rect,
                            pixels_per_point: scale,
                            screen_size_px: size,
                        };
                        if let Some(draw) = callback.callback.downcast_ref::<Callback>() {
                            let drawing = Drawing {
                                device: &self.canvas.graphics.device,
                                encoder,
                            };
                            (draw.0)(info, &drawing);
                        }
                        // (Whatever they set.)
                        self.begin(encoder, points, &vertices);
                    }
                    _ => {}
                }
            }
        }
        // SAFETY: a plain message.
        unsafe { msg!((), encoder.id(), c"endEncoding") };
        Some(())
    }
    /// A picture that is new, or a part of one that is there.
    fn set(&mut self, id: TextureId, change: &ImageDelta) -> Option<()> {
        let ImageData::Color(image) = &change.image;
        let size @ [wide, high] = image.resolution();
        let most = self.canvas.graphics.most();
        if wide.max(high) > most || wide * high == 0 {
            log::warn!("a picture of {wide} x {high}: the graphics take none larger than {most}");
            return Some(());
        }
        let sampler = self.sampler(&change.options)?;
        let has_smaller = change.options.mipmap_mode.is_some();
        // (One that is replaced as a whole is another one: the graphics may still draw with it.)
        if change.pos.is_none() {
            let texture = self.texture(size, has_smaller)?;
            let picture = Picture {
                texture,
                sampler,
                size,
                has_smaller,
            };
            self.pictures.insert(id, picture);
        }
        let picture = self.pictures.get(&id)?;
        let [x, y] = change.pos.unwrap_or([0, 0]);
        if x + wide > picture.size[0] || y + high > picture.size[1] {
            return Some(());
        }
        let place = Region {
            at: [x, y, 0],
            size: [wide, high, 1],
        };
        // SAFETY: as many bytes as the size says, four to a point; the part lies within its picture.
        unsafe {
            msg!(
                (), picture.texture.id(), c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
                Region: place, usize: 0, *const c_void: image.pixels().as_ptr().cast(), usize: wide * 4,
            );
            if picture.has_smaller {
                let commands = self.canvas.graphics.commands()?;
                let copies = msg!(Id, commands.id(), c"blitCommandEncoder");
                msg!((), copies, c"generateMipmapsForTexture:", Id: picture.texture.id());
                msg!((), copies, c"endEncoding");
                msg!((), commands.id(), c"commit");
            }
        }
        Some(())
    }
    fn texture(&self, [wide, high]: [usize; 2], has_smaller: bool) -> Option<Held> {
        // SAFETY: plain messages; what is made is ours.
        unsafe {
            let look = msg!(
                Id, class(c"MTLTextureDescriptor"),
                c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                usize: RGBA8, usize: wide, usize: high, i8: has_smaller.into(),
            );
            msg!((), look, c"setStorageMode:", usize: SHARED);
            let device = self.canvas.graphics.device.id();
            Held::ours(msg!(Id, device, c"newTextureWithDescriptor:", Id: look))
        }
    }
    fn sampler(&mut self, options: &TextureOptions) -> Option<Held> {
        if let Some(known) = self.samplers.get(options) {
            return Some(known.clone());
        }
        let [near, far, between, beyond] = how(options);
        // SAFETY: plain messages; what is made is ours.
        let sampler = unsafe {
            let look = Held::ours(msg!(Id, class(c"MTLSamplerDescriptor"), c"new"))?;
            msg!((), look.id(), c"setMagFilter:", usize: near);
            msg!((), look.id(), c"setMinFilter:", usize: far);
            msg!((), look.id(), c"setMipFilter:", usize: between);
            msg!((), look.id(), c"setSAddressMode:", usize: beyond);
            msg!((), look.id(), c"setTAddressMode:", usize: beyond);
            let device = self.canvas.graphics.device.id();
            Held::ours(msg!(Id, device, c"newSamplerStateWithDescriptor:", Id: look.id()))?
        };
        self.samplers.insert(*options, sampler.clone());
        Some(sampler)
    }
}
impl Paint for Painter {
    fn max_texture_side(&self) -> usize {
        self.canvas.graphics.most()
    }
    unsafe fn clear(&mut self, _: [u32; 2], color: [f32; 4]) {
        self.canvas.begin(color);
    }
    unsafe fn paint(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        all: &[ClippedPrimitive],
        pictures: &mut TexturesDelta,
    ) {
        for (id, changes) in pictures.set.drain() {
            for change in changes {
                if self.set(id, &change).is_none() && !std::mem::replace(&mut self.has_failed, true)
                {
                    log::warn!("the graphics have no room for a picture of the interface");
                }
            }
        }
        // (Without a picture of the window's there is nothing to draw into; the next frame has one.)
        self.draw(size, pixels_per_point, all);
        for id in pictures.free.drain() {
            self.pictures.remove(&id);
        }
    }
    unsafe fn read(&self, _: [u32; 2]) -> ColorImage {
        let Some((size, mut bytes)) = self.canvas.read() else {
            return ColorImage::filled([1, 1], egui::Color32::BLACK);
        };
        // (Blue comes first there.)
        for point in bytes.as_chunks_mut::<4>().0 {
            point.swap(0, 2);
        }
        ColorImage::from_rgba_premultiplied(size, &bytes)
    }
    unsafe fn destroy(&mut self) {
        self.pictures.clear();
    }
}
/// How a picture is looked at between its points, near and from far, between it and its smaller ones, and beyond its
/// edges.
fn how(options: &TextureOptions) -> [usize; 4] {
    let smooth = |filter| usize::from(filter == TextureFilter::Linear);
    // `MTLSamplerAddressMode...`
    let beyond = match options.wrap_mode {
        TextureWrapMode::ClampToEdge => 0,
        TextureWrapMode::Repeat => 2,
        TextureWrapMode::MirroredRepeat => 3,
    };
    [
        smooth(options.magnification),
        smooth(options.minification),
        // (`MTLSamplerMipFilterNotMipmapped`, or one more than for the others.)
        options.mipmap_mode.map_or(0, |mode| 1 + smooth(mode)),
        beyond,
    ]
}
