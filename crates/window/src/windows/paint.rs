//! The interface drawn by Direct3D 11, as OpenGL draws it elsewhere.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{ColorImage, TextureFilter, TextureId, TextureOptions, TextureWrapMode, TexturesDelta};
use veylo_base::com::{check, Failed};
use veylo_base::log;

use super::graphics::{
    self as is, Blend, BlendOne, BufferLook, Bytes, Canvas, Context1, Cube, Mapped, Part, Raster,
    Sampler, Texture, TextureLook, Viewport,
};
use super::system::Rect;
use crate::paint::{cut, Paint};

/// (The noise that hides the steps of a gradient is the same as OpenGL's.)
const SHADERS: &str = "
cbuffer Window : register(b0) { float2 size; float2 nothing; };
Texture2D picture : register(t0);
SamplerState how : register(s0);
struct Corner {
    float4 place : SV_POSITION;
    float4 color : COLOR;
    float2 at : TEXCOORD;
};
Corner lay(float2 place : POSITION, float2 at : TEXCOORD, float4 color : COLOR) {
    Corner corner;
    corner.place = float4(2.0 * place.x / size.x - 1.0, 1.0 - 2.0 * place.y / size.y, 0.0, 1.0);
    corner.color = color;
    corner.at = at;
    return corner;
}
float4 fill(Corner corner) : SV_TARGET {
    float4 color = corner.color * picture.Sample(how, corner.at);
    float noise = frac(52.9829189 * frac(0.06711056 * corner.place.x + 0.00583715 * corner.place.y));
    color.rgb += (noise - 0.5) * 0.95 / 255.0;
    return color;
}
";

/// A picture of the interface's.
struct Picture {
    texture: Texture,
    view: Texture,
    sampler: Texture,
    size: [usize; 2],
    has_smaller: bool,
}
/// Room for the corners of a frame, or for the order in which they are drawn.
struct Room {
    buffer: Option<Texture>,
    bytes: usize,
    bind: u32,
}

/// Draws the interface into the window's picture.
pub struct Painter {
    canvas: Rc<Canvas>,
    vertex_shader: Texture,
    pixel_shader: Texture,
    layout: Texture,
    blend: Texture,
    raster: Texture,
    constants: Texture,
    vertices: Room,
    indices: Room,
    pictures: HashMap<TextureId, Picture>,
    samplers: HashMap<TextureOptions, Texture>,
    parts: Option<Context1>,
    has_failed: bool,
}
impl Painter {
    pub fn new(canvas: Rc<Canvas>) -> Result<Self, String> {
        let graphics = &canvas.graphics;
        let device = &graphics.device;
        let vertex = graphics.compile(SHADERS, c"lay", c"vs_4_0")?;
        let pixel = graphics.compile(SHADERS, c"fill", c"ps_4_0")?;
        let part = |name: &'static std::ffi::CStr, format, at: usize| Part {
            name: name.as_ptr(),
            index: 0,
            format,
            slot: 0,
            at: at as u32,
            class: 0,
            step: 0,
        };
        let parts = [
            part(c"POSITION", is::TWO_FLOATS, offset_of!(Vertex, pos)),
            part(c"TEXCOORD", is::TWO_FLOATS, offset_of!(Vertex, uv)),
            part(c"COLOR", is::RGBA8, offset_of!(Vertex, color)),
        ];
        // Colours have their transparency in them already. What is seen through of the window itself adds up.
        // (`D3D11_BLEND_ONE`, `_INV_SRC_ALPHA`, `_INV_DEST_ALPHA`, and that they are added up.)
        let one = BlendOne {
            is_on: 1,
            new: 2,
            old: 6,
            how: 1,
            new_alpha: 8,
            old_alpha: 2,
            how_alpha: 1,
            mask: 15,
        };
        let blend = Blend {
            alpha_covers: 0,
            is_each: 0,
            target: [one; 8],
        };
        // (Filled, whichever way it is turned.)
        let raster = Raster {
            fill: 3,
            cull: 1,
            is_turned: 0,
            bias: 0,
            most_bias: 0.0,
            slope: 0.0,
            clips_depth: 1,
            clips: 1,
            samples: 0,
            smooth_lines: 0,
        };
        let constants = BufferLook {
            long: 16,
            usage: 0,
            bind: is::FOR_CONSTANTS,
            reach: 0,
            more: 0,
            each: 0,
        };
        let failed = |why: Failed| format!("what draws the interface: {why}");
        // SAFETY: each structure is read while it is there, and what is made is ours.
        unsafe {
            let make = |said: &dyn Fn(*mut *mut c_void) -> i32| {
                let mut made = null_mut();
                let said = said(&mut made);
                Texture::made(said, made).map_err(failed)
            };
            let (at, long) = (vertex.bytes(), vertex.long());
            let vertex_shader = make(&|made| device.vertex_shader(at, long, null_mut(), made))?;
            let layout = make(&|made| device.layout(parts.as_ptr(), 3, at, long, made))?;
            let (at, long) = (pixel.bytes(), pixel.long());
            let pixel_shader = make(&|made| device.pixel_shader(at, long, null_mut(), made))?;
            let blend = make(&|made| device.blend(&blend, made))?;
            let raster = make(&|made| device.raster(&raster, made))?;
            let constants = make(&|made| device.buffer(&constants, null(), made))?;
            let room = |bind| Room {
                buffer: None,
                bytes: 0,
                bind,
            };
            Ok(Self {
                vertex_shader,
                pixel_shader,
                layout,
                blend,
                raster,
                constants,
                vertices: room(is::FOR_VERTICES),
                indices: room(is::FOR_INDICES),
                pictures: HashMap::new(),
                samplers: HashMap::new(),
                parts: Context1::from(graphics.context.object()).ok(),
                has_failed: false,
                canvas,
            })
        }
    }
    /// Says once what is wrong.
    fn failed(&mut self, what: &str, why: &Failed) {
        if !std::mem::replace(&mut self.has_failed, true) {
            log::warn!("the interface: {what}: {why}");
        }
    }
    fn begin(&self, view: &Texture, [wide, high]: [u32; 2], points: [f32; 2]) {
        let context = &self.canvas.graphics.context;
        let viewport = Viewport {
            x: 0.0,
            y: 0.0,
            wide: wide as f32,
            high: high as f32,
            near: 0.0,
            far: 1.0,
        };
        let each = size_of::<Vertex>() as u32;
        let constants = [points[0], points[1], 0.0, 0.0];
        let raw = |room: &Room| room.buffer.as_ref().map_or(null_mut(), Texture::raw);
        // SAFETY: everything was made by this device and is held here; the numbers are copied.
        unsafe {
            let from = constants.as_ptr().cast();
            context.update(self.constants.raw(), 0, null(), from, 16, 16);
            context.targets(1, &view.raw(), null_mut());
            context.viewports(1, &viewport);
            context.blend(self.blend.raw(), null(), u32::MAX);
            context.raster(self.raster.raw());
            context.layout(self.layout.raw());
            context.vertices(0, 1, &raw(&self.vertices), &each, &0);
            context.indices(raw(&self.indices), is::NUMBERS, 0);
            // (Three corners each.)
            context.shapes(4);
            context.vertex_shader(self.vertex_shader.raw(), null(), 0);
            context.vertex_constants(0, 1, &self.constants.raw());
            context.pixel_shader(self.pixel_shader.raw(), null(), 0);
        }
    }
    /// All corners of a frame go there at once.
    fn fill(&mut self, all: &[ClippedPrimitive]) -> Result<(), Failed> {
        fn meshes(all: &[ClippedPrimitive]) -> impl Iterator<Item = &Mesh> {
            all.iter().filter_map(|one| match &one.primitive {
                Primitive::Mesh(mesh) => Some(mesh),
                _ => None,
            })
        }
        let graphics = &self.canvas.graphics;
        let vertices: usize = meshes(all).map(|mesh| mesh.vertices.len()).sum();
        let indices: usize = meshes(all).map(|mesh| mesh.indices.len()).sum();
        // SAFETY: both are plain numbers, which are copied as they are.
        unsafe {
            let parts = meshes(all).map(|mesh| bytes(&mesh.vertices));
            (self.vertices).fill(graphics, vertices * size_of::<Vertex>(), parts)?;
            let parts = meshes(all).map(|mesh| bytes(&mesh.indices));
            (self.indices).fill(graphics, indices * size_of::<u32>(), parts)
        }
    }
    /// A picture that is new, or a part of one that is there.
    fn set(&mut self, id: TextureId, change: &ImageDelta) -> Result<(), Failed> {
        let ImageData::Color(image) = &change.image;
        let size @ [wide, high] = image.resolution();
        let most = self.canvas.graphics.most();
        if wide.max(high) > most || wide * high == 0 {
            log::warn!("a picture of {wide} x {high}: the graphics take none larger than {most}");
            return Ok(());
        }
        let has_smaller = change.options.mipmap_mode.is_some();
        let sampler = self.sampler(&change.options)?;
        let graphics = &self.canvas.graphics;
        let from = image.pixels().as_ptr().cast::<c_void>();
        let line = wide as u32 * 4;
        let known = self.pictures.get_mut(&id);
        let known = known.filter(|known| {
            change.pos.is_some() || known.size == size && known.has_smaller == has_smaller
        });
        // SAFETY: as many bytes as the size says, four to a point; a part lies within its picture (looked at first).
        unsafe {
            let picture = match known {
                Some(known) => {
                    let [x, y] = change.pos.unwrap_or([0, 0]);
                    if x + wide > known.size[0] || y + high > known.size[1] {
                        return Ok(());
                    }
                    let place = Cube {
                        left: x as u32,
                        top: y as u32,
                        front: 0,
                        right: (x + wide) as u32,
                        bottom: (y + high) as u32,
                        back: 1,
                    };
                    let raw = known.texture.raw();
                    graphics.context.update(raw, 0, &place, from, line, 0);
                    known.sampler = sampler;
                    known
                }
                None if change.pos.is_some() => return Ok(()),
                None => {
                    let (levels, bind, more) = match has_smaller {
                        // (Drawn smaller and smaller by the graphics: `D3D11_RESOURCE_MISC_GENERATE_MIPS`.)
                        true => (0, is::FOR_LOOKING | is::FOR_DRAWING, 1),
                        false => (1, is::FOR_LOOKING, 0),
                    };
                    let look = TextureLook {
                        wide: wide as u32,
                        high: high as u32,
                        levels,
                        layers: 1,
                        format: is::RGBA8,
                        samples: 1,
                        quality: 0,
                        usage: 0,
                        bind,
                        reach: 0,
                        more,
                    };
                    let with = Bytes {
                        from,
                        line,
                        layer: 0,
                    };
                    let first = if has_smaller { null() } else { &raw const with };
                    let (mut texture, mut view) = (null_mut(), null_mut());
                    let said = graphics.device.texture(&look, first, &mut texture);
                    let texture = Texture::made(said, texture)?;
                    let said = graphics.device.view(texture.raw(), null(), &mut view);
                    let view = Texture::made(said, view)?;
                    if has_smaller {
                        let raw = texture.raw();
                        graphics.context.update(raw, 0, null(), from, line, 0);
                    }
                    let picture = Picture {
                        texture,
                        view,
                        sampler,
                        size,
                        has_smaller,
                    };
                    self.pictures.insert(id, picture);
                    let Some(picture) = self.pictures.get_mut(&id) else {
                        return Ok(());
                    };
                    picture
                }
            };
            if picture.has_smaller {
                graphics.context.smaller_ones(picture.view.raw());
            }
        }
        Ok(())
    }
    fn sampler(&mut self, options: &TextureOptions) -> Result<Texture, Failed> {
        if let Some(known) = self.samplers.get(options) {
            return Ok(known.clone());
        }
        let mut made = null_mut();
        // SAFETY: a structure that is read while it is there, and what is made is ours.
        let sampler = unsafe {
            let said = (self.canvas.graphics.device).sampler(&how(options), &mut made);
            Texture::made(said, made)?
        };
        self.samplers.insert(*options, sampler.clone());
        Ok(sampler)
    }
    fn draw(&mut self, size: [u32; 2], scale: f32, all: &[ClippedPrimitive]) -> Result<(), Failed> {
        self.fill(all)?;
        let (_, view) = self.canvas.target()?;
        self.begin(&view, size, size.map(|side| side as f32 / scale));
        let context = &self.canvas.graphics.context;
        let part = |clip| {
            let [left, top, right, bottom] = cut(size, scale, clip);
            Rect {
                left,
                top,
                right: right.max(left),
                bottom: bottom.max(top),
            }
        };
        let (mut index, mut vertex) = (0_usize, 0_usize);
        for one in all {
            match &one.primitive {
                Primitive::Mesh(mesh) => {
                    debug_assert!(mesh.is_valid());
                    let (first, corner) = (index, vertex);
                    index += mesh.indices.len();
                    vertex += mesh.vertices.len();
                    let Some(picture) = self.pictures.get(&mesh.texture_id) else {
                        continue;
                    };
                    let place = part(one.clip_rect);
                    if place.size().contains(&0) {
                        continue;
                    }
                    // SAFETY: these corners were put there, and every index is one of them (that is what the
                    // interface makes a mesh of).
                    unsafe {
                        context.scissors(1, &place);
                        context.pixel_views(0, 1, &picture.view.raw());
                        context.pixel_samplers(0, 1, &picture.sampler.raw());
                        context.draw(mesh.indices.len() as u32, first as u32, corner as i32);
                    }
                }
                Primitive::Clear(rect) => {
                    let place = part(one.clip_rect.intersect(*rect));
                    if let (Some(parts), false) = (&self.parts, place.size().contains(&0)) {
                        // SAFETY: four numbers and one place.
                        unsafe { parts.clear_part(view.raw(), [0.0; 4].as_ptr(), &place, 1) };
                    }
                }
                // (Nobody draws in between here: a film has a layer of its own.)
                Primitive::Callback(_) => {}
            }
        }
        Ok(())
    }
    fn copy(&self, [wide, high]: [u32; 2]) -> Result<ColorImage, Failed> {
        let graphics = &self.canvas.graphics;
        let (picture, _) = self.canvas.target()?;
        let look = TextureLook {
            wide,
            high,
            levels: 1,
            layers: 1,
            format: is::RGBA8,
            samples: 1,
            quality: 0,
            usage: is::STAGING,
            bind: 0,
            reach: is::WE_READ,
            more: 0,
        };
        let mut points = Vec::with_capacity(wide as usize * high as usize * 4);
        let mut made = null_mut();
        let mut there = Mapped {
            there: null_mut(),
            line: 0,
            layer: 0,
        };
        // SAFETY: as large as the window's picture; each line has as many points as it says, and is as long as told.
        unsafe {
            let said = graphics.device.texture(&look, null(), &mut made);
            let copy = Texture::made(said, made)?;
            graphics.context.copy(copy.raw(), picture.raw());
            // (`D3D11_MAP_READ`)
            check(graphics.context.map(copy.raw(), 0, 1, 0, &mut there))?;
            for y in 0..high as usize {
                let line = there.there.cast::<u8>().add(y * there.line as usize);
                points.extend_from_slice(std::slice::from_raw_parts(line, wide as usize * 4));
            }
            graphics.context.unmap(copy.raw(), 0);
        }
        let size = [wide as usize, high as usize];
        Ok(ColorImage::from_rgba_premultiplied(size, &points))
    }
}
impl Paint for Painter {
    fn max_texture_side(&self) -> usize {
        self.canvas.graphics.most()
    }
    unsafe fn clear(&mut self, _: [u32; 2], color: [f32; 4]) {
        match self.canvas.target() {
            // SAFETY: four numbers.
            Ok((_, view)) => unsafe {
                (self.canvas.graphics.context).clear(view.raw(), color.as_ptr());
            },
            Err(why) => self.failed("the window's picture", &why),
        }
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
                if let Err(why) = self.set(id, &change) {
                    self.failed("a picture", &why);
                }
            }
        }
        if let Err(why) = self.draw(size, pixels_per_point, all) {
            self.failed("a frame", &why);
        }
        for id in pictures.free.drain() {
            self.pictures.remove(&id);
        }
    }
    unsafe fn read(&self, size: [u32; 2]) -> ColorImage {
        self.copy(size).unwrap_or_else(|why| {
            log::warn!("the window's picture cannot be read: {why}");
            ColorImage::filled([1, 1], egui::Color32::BLACK)
        })
    }
    /// (Each thing is given back when it goes.)
    unsafe fn destroy(&mut self) {
        self.pictures.clear();
        // SAFETY: a plain call.
        unsafe { self.canvas.graphics.context.forget() };
    }
}
impl Room {
    /// # Safety
    /// The parts are together as long as `long`.
    unsafe fn fill<'a>(
        &mut self,
        graphics: &is::Graphics,
        long: usize,
        parts: impl Iterator<Item = &'a [u8]>,
    ) -> Result<(), Failed> {
        if long == 0 {
            return Ok(());
        }
        if self.bytes < long {
            self.buffer = None;
            // (A little more than now, or each frame that has a word more would make another one.)
            let bytes = (long + long / 2).next_multiple_of(64 * 1024);
            let look = BufferLook {
                long: u32::try_from(bytes).map_err(|_| Failed(POINTLESS))?,
                usage: is::DYNAMIC,
                bind: self.bind,
                reach: is::WE_WRITE,
                more: 0,
                each: 0,
            };
            let mut made = null_mut();
            // SAFETY: a structure that is read while it is there, and what is made is ours.
            self.buffer = Some(unsafe {
                let said = graphics.device.buffer(&look, null(), &mut made);
                Texture::made(said, made)?
            });
            self.bytes = bytes;
        }
        let Some(buffer) = &self.buffer else {
            return Ok(());
        };
        let mut there = Mapped {
            there: null_mut(),
            line: 0,
            layer: 0,
        };
        // SAFETY: there is room for all of them, says the caller, and nobody else looks at it meanwhile. (What was in
        // it is not kept, `D3D11_MAP_WRITE_DISCARD`: the graphics may still draw with that.)
        unsafe {
            let context = &graphics.context;
            check(context.map(buffer.raw(), 0, 4, 0, &mut there))?;
            let mut at = 0;
            for part in parts {
                let to = there.there.cast::<u8>().add(at);
                std::ptr::copy_nonoverlapping(part.as_ptr(), to, part.len());
                at += part.len();
            }
            debug_assert_eq!(at, long);
            context.unmap(buffer.raw(), 0);
        }
        Ok(())
    }
}
/// `E_OUTOFMEMORY`
const POINTLESS: i32 = 0x8007_000e_u32.cast_signed();

/// # Safety
/// Any bytes will do for one, and none of them is only there to fill a gap.
unsafe fn bytes<T>(all: &[T]) -> &[u8] {
    // SAFETY: the same place, as long as it is.
    unsafe { std::slice::from_raw_parts(all.as_ptr().cast(), size_of_val(all)) }
}
/// How a picture is looked at between its points, and beyond its edges.
fn how(options: &TextureOptions) -> Sampler {
    use TextureFilter::Linear;
    // `D3D11_FILTER`: one bit for each that is smooth.
    let smooth = |filter, bit| if filter == Linear { bit } else { 0 };
    let filter = smooth(options.minification, 0x10)
        | smooth(options.magnification, 4)
        | options.mipmap_mode.map_or(0, |mode| smooth(mode, 1));
    // `D3D11_TEXTURE_ADDRESS_...`
    let beyond = match options.wrap_mode {
        TextureWrapMode::Repeat => 1,
        TextureWrapMode::MirroredRepeat => 2,
        TextureWrapMode::ClampToEdge => 3,
    };
    Sampler {
        filter,
        beyond: [beyond; 3],
        bias: 0.0,
        slanted: 1,
        // `D3D11_COMPARISON_NEVER`
        compare: 1,
        edge: [0.0; 4],
        least: 0.0,
        most: if options.mipmap_mode.is_some() {
            f32::MAX
        } else {
            0.0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_looked_at_as_it_is_asked_for() {
        let plain = how(&TextureOptions::LINEAR);
        assert_eq!(
            (plain.filter, plain.beyond, plain.most),
            (0x14, [3; 3], 0.0)
        );
        assert_eq!(how(&TextureOptions::NEAREST).filter, 0);
        let smaller = how(&TextureOptions {
            mipmap_mode: Some(Linear),
            ..TextureOptions::LINEAR_REPEAT
        });
        assert_eq!((smaller.filter, smaller.beyond), (0x15, [1; 3]));
        assert!(smaller.most > 100.0);
    }
    use TextureFilter::Linear;
}
