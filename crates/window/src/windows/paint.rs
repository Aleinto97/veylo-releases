//! The interface drawn by Direct3D 11, as OpenGL draws it elsewhere.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use egui::epaint::{Does, Drawing, ImageData, ImageDelta, Vertex};
use egui::{ColorImage, TextureFilter, TextureId, TextureOptions, TextureWrapMode, TexturesDelta};
use veylo_base::com::{check, Failed, Object};
use veylo_base::graphics::{
    self as is, Blend, BlendOne, BufferLook, Context1, Cube, Mapped, Part, Place, Raster, Sampler,
    Texture, TextureLook, Viewport,
};
use veylo_base::log;

use super::graphics::{Canvas, Graphics};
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
float4 smooth(Corner corner, float4 color) {
    float noise = frac(52.9829189 * frac(0.06711056 * corner.place.x + 0.00583715 * corner.place.y));
    color.rgb += (noise - 0.5) * 0.95 / 255.0;
    return color;
}
float4 fill(Corner corner) : SV_TARGET {
    return smooth(corner, corner.color * picture.Sample(how, corner.at));
}
// (Of a picture that only says how much of each point there is.)
float4 fill_cover(Corner corner) : SV_TARGET {
    return smooth(corner, corner.color * picture.Sample(how, corner.at).r);
}
";

/// A picture of the interface's.
struct Picture {
    texture: Texture,
    view: Object,
    sampler: Object,
    size: [usize; 2],
    has_smaller: bool,
    is_cover: bool,
}
/// Room for the corners of a frame, or for the order in which they are drawn.
struct Room {
    buffer: Option<Object>,
    bytes: usize,
    bind: u32,
}

/// Draws the interface into the window's picture.
pub struct Painter {
    canvas: Rc<Canvas>,
    vertex_shader: Object,
    /// For pictures with colours, and for those without.
    pixel_shaders: [Object; 2],
    layout: Object,
    blend: Object,
    raster: Object,
    constants: Object,
    vertices: Room,
    indices: Room,
    pictures: HashMap<TextureId, Picture>,
    samplers: HashMap<TextureOptions, Object>,
    parts: Option<Context1>,
    has_failed: bool,
}
impl Painter {
    pub fn new(canvas: Rc<Canvas>) -> Result<Self, String> {
        let graphics = &canvas.graphics;
        let device = &graphics.device;
        let shader = |name, kind| {
            let code = is::compile(SHADERS, &[], name, kind, 0);
            code.map_err(|why| format!("a shader: {why}"))
        };
        let vertex = shader(c"lay", c"vs_4_0")?;
        let pixels = [
            shader(c"fill", c"ps_4_0")?,
            shader(c"fill_cover", c"ps_4_0")?,
        ];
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
                Object::made(said, made).map_err(failed)
            };
            let (at, long) = (vertex.as_ptr().cast(), vertex.len());
            let layout = make(&|made| device.layout(parts.as_ptr(), 3, at, long, made))?;
            let vertex_shader = device.new_vertex_shader(&vertex).map_err(failed)?;
            let pixel_shader = |code| device.new_pixel_shader(code).map_err(failed);
            let pixel_shaders = [pixel_shader(&pixels[0])?, pixel_shader(&pixels[1])?];
            let blend = make(&|made| device.blend(&blend, made))?;
            let raster = device.new_raster(&raster).map_err(failed)?;
            let constants = device.new_buffer(&constants).map_err(failed)?;
            let room = |bind| Room {
                buffer: None,
                bytes: 0,
                bind,
            };
            Ok(Self {
                vertex_shader,
                pixel_shaders,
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
    fn begin(&self, view: &Object, [wide, high]: [u32; 2], points: [f32; 2]) {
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
        let raw = |room: &Room| room.buffer.as_ref().map_or(null_mut(), Object::raw);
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
        }
    }
    /// All corners of a frame go there at once.
    fn fill(&mut self, all: &Drawing) -> Result<(), Failed> {
        let graphics = &self.canvas.graphics;
        let (corners, order) = (&all.vertices[..], &all.indices[..]);
        // SAFETY: both are plain numbers, which are copied as they are.
        unsafe {
            self.vertices.fill(graphics, bytes(corners))?;
            self.indices.fill(graphics, bytes(order))
        }
    }
    /// A picture that is new, or a part of one that is there.
    fn set(&mut self, id: TextureId, change: &ImageDelta) -> Result<(), Failed> {
        let is_cover = matches!(change.image, ImageData::Cover(_));
        let whole @ [wide, high] = change.whole;
        let most = self.canvas.graphics.most();
        if wide.max(high) > most || wide * high == 0 {
            log::warn!("a picture of {wide} x {high}: the graphics take none larger than {most}");
            return Ok(());
        }
        let has_smaller = change.options.mipmap_mode.is_some();
        let sampler = self.sampler(&change.options)?;
        let graphics = &self.canvas.graphics;
        let from = change.bytes().as_ptr().cast::<c_void>();
        let size = change.size();
        let line = (size[0] * change.image.each()) as u32;
        let known = self.pictures.get_mut(&id);
        let known = known.filter(|known| {
            change.pos.is_some()
                || known.size == whole
                    && known.has_smaller == has_smaller
                    && known.is_cover == is_cover
        });
        // SAFETY: as many bytes as the size says; a part lies within its picture (looked at first).
        unsafe {
            let picture = match known {
                Some(known) => known,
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
                        format: if is_cover { is::R8 } else { is::RGBA8 },
                        samples: 1,
                        quality: 0,
                        usage: 0,
                        bind,
                        reach: 0,
                        more,
                    };
                    let texture = graphics.device.new_texture(&look)?;
                    let view = graphics.device.new_view(&texture, None)?;
                    let picture = Picture {
                        texture,
                        view,
                        sampler: sampler.clone(),
                        size: whole,
                        has_smaller,
                        is_cover,
                    };
                    self.pictures.insert(id, picture);
                    let Some(picture) = self.pictures.get_mut(&id) else {
                        return Ok(());
                    };
                    picture
                }
            };
            let [x, y] = change.pos.unwrap_or([0, 0]);
            let [right, bottom] = [x + size[0], y + size[1]];
            if right > picture.size[0] || bottom > picture.size[1] {
                return Ok(());
            }
            let place = Cube {
                left: x as u32,
                top: y as u32,
                front: 0,
                right: right as u32,
                bottom: bottom as u32,
                back: 1,
            };
            (graphics.context).update(picture.texture.raw(), 0, &place, from, line, 0);
            picture.sampler = sampler;
            if picture.has_smaller {
                graphics.context.smaller_ones(picture.view.raw());
            }
        }
        Ok(())
    }
    fn sampler(&mut self, options: &TextureOptions) -> Result<Object, Failed> {
        if let Some(known) = self.samplers.get(options) {
            return Ok(known.clone());
        }
        let sampler = self.canvas.graphics.device.new_sampler(&how(options))?;
        self.samplers.insert(*options, sampler.clone());
        Ok(sampler)
    }
    fn draw(&mut self, size: [u32; 2], scale: f32, all: &Drawing) -> Result<(), Failed> {
        self.fill(all)?;
        let (_, view) = self.canvas.target()?;
        self.begin(&view, size, size.map(|side| side as f32 / scale));
        let context = &self.canvas.graphics.context;
        let part = |clip| {
            let [left, top, right, bottom] = cut(size, scale, clip);
            Place {
                left,
                top,
                right: right.max(left),
                bottom: bottom.max(top),
            }
        };
        let mut shader = None;
        for one in &all.calls {
            match &one.does {
                Does::Triangles(id, its) => {
                    let Some(picture) = self.pictures.get(id) else {
                        continue;
                    };
                    let place = part(one.clip_rect);
                    if place.size().contains(&0) {
                        continue;
                    }
                    // SAFETY: these corners were put there, and every index is one of them (that is what the
                    // interface makes triangles of).
                    unsafe {
                        context.scissors(1, &place);
                        if shader.replace(picture.is_cover) != Some(picture.is_cover) {
                            let its = &self.pixel_shaders[usize::from(picture.is_cover)];
                            context.pixel_shader(its.raw(), null(), 0);
                        }
                        context.pixel_views(0, 1, &picture.view.raw());
                        context.pixel_samplers(0, 1, &picture.sampler.raw());
                        context.draw(its.len() as u32, its.start as u32, 0);
                    }
                }
                Does::Clear(rect) => {
                    let place = part(one.clip_rect.intersect(*rect));
                    if let (Some(parts), false) = (&self.parts, place.size().contains(&0)) {
                        // SAFETY: four numbers and one place.
                        unsafe { parts.clear_part(view.raw(), [0.0; 4].as_ptr(), &place, 1) };
                    }
                }
                // (Nobody draws in between here: a film has a layer of its own.)
                Does::Callback(_) => {}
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
        let copy = graphics.device.new_texture(&look)?;
        let mut there = Mapped {
            there: null_mut(),
            line: 0,
            layer: 0,
        };
        // SAFETY: as large as the window's picture; each line has as many points as it says, and is as long as told.
        unsafe {
            graphics.context.copy(copy.raw(), picture.raw());
            check(
                graphics
                    .context
                    .map(copy.raw(), 0, is::TO_READ, 0, &mut there),
            )?;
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
        all: &Drawing,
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
    fn fill(&mut self, graphics: &Graphics, all: &[u8]) -> Result<(), Failed> {
        let long = all.len();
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
            self.buffer = Some(graphics.device.new_buffer(&look)?);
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
        // SAFETY: there is room for all of it, and nobody else looks at it meanwhile. (What was in
        // it is not kept: the graphics may still draw with that.)
        unsafe {
            let context = &graphics.context;
            check(context.map(buffer.raw(), 0, is::TO_WRITE_ANEW, 0, &mut there))?;
            std::ptr::copy_nonoverlapping(all.as_ptr(), there.there.cast(), long);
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
