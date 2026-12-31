//! The interface drawn by OpenGL: triangles of colours and pictures, which lie over what is there by their own
//! transparency.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::Arc;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{
    ColorImage, PaintCallbackInfo, Rect, TextureFilter, TextureId, TextureOptions, TextureWrapMode,
    TexturesDelta,
};

use crate::gl::{is, Gl};

/// Whoever draws the interface, with whatever the system has for it.
pub trait Paint {
    /// The largest side a picture can have.
    fn max_texture_side(&self) -> usize;
    /// Has the whole window in one colour.
    ///
    /// # Safety
    /// What it draws with is there, here and in all the others (OpenGL: its context is current).
    unsafe fn clear(&mut self, size: [u32; 2], color: [f32; 4]);
    /// Draws a frame over what is there: first the pictures that are new, then everything, and then those go that
    /// nobody needs any more.
    ///
    /// # Safety
    /// As above.
    unsafe fn paint(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        all: &[ClippedPrimitive],
        pictures: &mut TexturesDelta,
    );
    /// What was drawn, from the top.
    ///
    /// # Safety
    /// As above.
    unsafe fn read(&self, size: [u32; 2]) -> ColorImage;
    /// Gives back all that it made.
    ///
    /// # Safety
    /// As above, and nothing is asked of it afterwards.
    unsafe fn destroy(&mut self);
}
/// What is drawn in between by somebody else, with OpenGL as they like: the callback of a
/// [`egui::PaintCallback`]. The part of the window that is theirs is set.
pub struct Callback(Box<Draw>);
type Draw = dyn Fn(PaintCallbackInfo, &Painter) + Send + Sync;
impl Callback {
    pub fn new(draw: impl Fn(PaintCallbackInfo, &Painter) + Send + Sync + 'static) -> Self {
        Self(Box::new(draw))
    }
}

const VERTEX: &str = "
uniform vec2 size;
in vec2 place;
in vec2 where_in_it;
in vec4 color;
out vec4 its_color;
out vec2 at;
void main() {
    gl_Position = vec4(2.0 * place.x / size.x - 1.0, 1.0 - 2.0 * place.y / size.y, 0.0, 1.0);
    its_color = color;
    at = where_in_it;
}
";
/// (The noise that hides the steps of a gradient is Jimenez' of 2014, for whoever wants it.)
const FRAGMENT: &str = "
uniform sampler2D picture;
in vec4 its_color;
in vec2 at;
out vec4 drawn;
void main() {
    vec4 color = its_color * texture(picture, at);
#ifdef HIDE_STEPS
    float noise = fract(52.9829189 * fract(0.06711056 * gl_FragCoord.x + 0.00583715 * gl_FragCoord.y));
    color.rgb += (noise - 0.5) * 0.95 / 255.0;
#endif
    drawn = color;
}
";

/// Draws the interface in a context, which is current whenever this is asked for something.
pub struct Painter {
    gl: Arc<Gl>,
    program: u32,
    size: i32,
    array: u32,
    vertices: u32,
    indices: u32,
    pictures: HashMap<TextureId, u32>,
    most: usize,
}
impl Painter {
    /// `hides_steps`: a little noise in the last bit, so that a gradient has no steps.
    ///
    /// # Safety
    /// The context is current, here and in every call; and when this goes, too ([`Self::destroy`]).
    pub unsafe fn new(gl: Arc<Gl>, hides_steps: bool) -> Result<Self, String> {
        let head = match gl.is_es() {
            true => "#version 300 es\nprecision highp float;\n",
            false => "#version 330\n",
        };
        let hides = if hides_steps {
            "#define HIDE_STEPS\n"
        } else {
            ""
        };
        let (vertex, fragment) = (
            format!("{head}{VERTEX}"),
            format!("{head}{hides}{FRAGMENT}"),
        );
        // SAFETY: the context is current; each name is asked for where it was made, and the places of a vertex are
        // those it has here.
        unsafe {
            let program = gl.program(&vertex, &fragment, &[c"place", c"where_in_it", c"color"])?;
            gl.use_program(program);
            let size = gl.get_uniform(program, c"size".as_ptr());
            gl.uniform_1i(gl.get_uniform(program, c"picture".as_ptr()), 0);
            let (mut array, mut buffers) = (0, [0; 2]);
            gl.get_vertex_arrays(1, &mut array);
            gl.get_buffers(2, buffers.as_mut_ptr());
            gl.bind_vertex_array(array);
            gl.bind_buffer(is::ARRAY_BUFFER, buffers[0]);
            let stride = size_of::<Vertex>() as i32;
            let places = [
                (2, is::FLOAT, 0, offset_of!(Vertex, pos)),
                (2, is::FLOAT, 0, offset_of!(Vertex, uv)),
                (4, is::UNSIGNED_BYTE, 1, offset_of!(Vertex, color)),
            ];
            for (at, (many, kind, is_normal, from)) in places.into_iter().enumerate() {
                gl.enable_attribute(at as u32);
                gl.vertex_attribute(
                    at as u32,
                    many,
                    kind,
                    is_normal,
                    stride,
                    from as *const c_void,
                );
            }
            gl.bind_vertex_array(0);
            let most = gl.integer(is::MAX_TEXTURE_SIZE).max(0) as usize;
            Ok(Self {
                gl,
                program,
                size,
                array,
                vertices: buffers[0],
                indices: buffers[1],
                pictures: HashMap::new(),
                most,
            })
        }
    }
    pub fn gl(&self) -> &Arc<Gl> {
        &self.gl
    }
}
impl Paint for Painter {
    fn max_texture_side(&self) -> usize {
        self.most
    }
    unsafe fn clear(&mut self, [wide, high]: [u32; 2], [r, g, b, a]: [f32; 4]) {
        // SAFETY: as above.
        unsafe {
            self.gl.disable(is::SCISSOR_TEST);
            self.gl.viewport(0, 0, wide as i32, high as i32);
            self.gl.color_mask(1, 1, 1, 1);
            self.gl.clear_color(r, g, b, a);
            self.gl.clear(is::COLOR_BUFFER_BIT);
        }
    }
    unsafe fn paint(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        all: &[ClippedPrimitive],
        pictures: &mut TexturesDelta,
    ) {
        // SAFETY: as above.
        unsafe {
            for (id, changes) in pictures.set.drain() {
                for change in changes {
                    self.set(id, &change);
                }
            }
            self.begin(size, pixels_per_point);
            for one in all {
                match &one.primitive {
                    Primitive::Mesh(mesh) => {
                        self.cut(size, pixels_per_point, one.clip_rect);
                        self.mesh(mesh);
                    }
                    Primitive::Callback(callback) => {
                        if !callback.rect.is_positive() {
                            continue;
                        }
                        self.cut(size, pixels_per_point, one.clip_rect);
                        let info = PaintCallbackInfo {
                            viewport: callback.rect,
                            clip_rect: one.clip_rect,
                            pixels_per_point,
                            screen_size_px: size,
                        };
                        let part = info.viewport_in_pixels();
                        self.gl.viewport(
                            part.left_px,
                            part.from_bottom_px,
                            part.width_px,
                            part.height_px,
                        );
                        if let Some(draw) = callback.callback.downcast_ref::<Callback>() {
                            (draw.0)(info, self);
                        }
                        // (Whatever they set.)
                        self.begin(size, pixels_per_point);
                    }
                    Primitive::Clear(rect) => {
                        self.cut(size, pixels_per_point, one.clip_rect.intersect(*rect));
                        self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                        self.gl.clear(is::COLOR_BUFFER_BIT);
                    }
                }
            }
            self.gl.bind_vertex_array(0);
            self.gl.bind_buffer(is::ELEMENT_ARRAY_BUFFER, 0);
            self.gl.disable(is::SCISSOR_TEST);
            for id in pictures.free.drain() {
                if let Some(picture) = self.pictures.remove(&id) {
                    self.gl.delete_textures(1, &picture);
                }
            }
        }
    }
    unsafe fn read(&self, [wide, high]: [u32; 2]) -> ColorImage {
        let line = wide as usize * 4;
        let mut bytes = vec![0_u8; line * high as usize];
        // SAFETY: a place for as many points, four bytes each.
        unsafe {
            let (what, kind) = (is::RGBA, is::UNSIGNED_BYTE);
            self.gl.read_pixels(
                0,
                0,
                wide as i32,
                high as i32,
                what,
                kind,
                bytes.as_mut_ptr().cast(),
            );
        }
        // (It counts from below.)
        let mut lines = Vec::with_capacity(bytes.len());
        for line in bytes.chunks_exact(line.max(1)).rev() {
            lines.extend_from_slice(line);
        }
        ColorImage::from_rgba_premultiplied([wide as usize, high as usize], &lines)
    }
    unsafe fn destroy(&mut self) {
        // SAFETY: the caller's; everything was made here.
        unsafe {
            for (_, picture) in self.pictures.drain() {
                self.gl.delete_textures(1, &picture);
            }
            self.gl.delete_program(self.program);
            self.gl.delete_vertex_arrays(1, &self.array);
            self.gl
                .delete_buffers(2, [self.vertices, self.indices].as_ptr());
        }
    }
}
impl Painter {
    /// # Safety
    /// The context is current.
    unsafe fn begin(&self, [wide, high]: [u32; 2], pixels_per_point: f32) {
        let gl = &self.gl;
        // SAFETY: the caller's, and what is bound was made here.
        unsafe {
            gl.enable(is::SCISSOR_TEST);
            for off in [is::CULL_FACE, is::DEPTH_TEST, is::STENCIL_TEST] {
                gl.disable(off);
            }
            if !gl.is_es() {
                // (What is drawn is as it is to be seen already.)
                gl.disable(is::FRAMEBUFFER_SRGB);
            }
            gl.color_mask(1, 1, 1, 1);
            gl.enable(is::BLEND);
            gl.blend_equation(is::FUNC_ADD, is::FUNC_ADD);
            // Colours have their transparency in them already. What is seen through of the window itself adds up.
            gl.blend_function(
                is::ONE,
                is::ONE_MINUS_SRC_ALPHA,
                is::ONE_MINUS_DST_ALPHA,
                is::ONE,
            );
            gl.viewport(0, 0, wide as i32, high as i32);
            gl.use_program(self.program);
            gl.uniform_2f(
                self.size,
                wide as f32 / pixels_per_point,
                high as f32 / pixels_per_point,
            );
            gl.active_texture(is::TEXTURE0);
            gl.bind_vertex_array(self.array);
            gl.bind_buffer(is::ELEMENT_ARRAY_BUFFER, self.indices);
        }
    }
    /// Nothing is drawn outside of this.
    ///
    /// # Safety
    /// The context is current.
    unsafe fn cut(&self, [wide, high]: [u32; 2], pixels_per_point: f32, to: Rect) {
        let [left, top, right, bottom] = cut([wide, high], pixels_per_point, to);
        // SAFETY: the caller's. (It counts from below.)
        unsafe {
            self.gl.scissor(
                left,
                high as i32 - bottom,
                (right - left).max(0),
                (bottom - top).max(0),
            );
        }
    }
    /// # Safety
    /// The context is current.
    unsafe fn mesh(&self, mesh: &Mesh) {
        debug_assert!(mesh.is_valid());
        let Some(picture) = self.pictures.get(&mesh.texture_id) else {
            return;
        };
        let bytes = |many: usize, each: usize| (many * each) as isize;
        // SAFETY: as many bytes as there are; a vertex lies as it was said to, and every index is one of them (that is
        // what the interface makes a mesh of).
        unsafe {
            self.gl.bind_buffer(is::ARRAY_BUFFER, self.vertices);
            let size = bytes(mesh.vertices.len(), size_of::<Vertex>());
            self.gl.buffer_data(
                is::ARRAY_BUFFER,
                size,
                mesh.vertices.as_ptr().cast(),
                is::STREAM_DRAW,
            );
            self.gl.bind_buffer(is::ELEMENT_ARRAY_BUFFER, self.indices);
            let size = bytes(mesh.indices.len(), size_of::<u32>());
            self.gl.buffer_data(
                is::ELEMENT_ARRAY_BUFFER,
                size,
                mesh.indices.as_ptr().cast(),
                is::STREAM_DRAW,
            );
            self.gl.bind_texture(is::TEXTURE_2D, *picture);
            self.gl.draw_elements(
                is::TRIANGLES,
                mesh.indices.len() as i32,
                is::UNSIGNED_INT,
                std::ptr::null(),
            );
        }
    }
    /// A picture that is new, or a part of one that is there.
    ///
    /// # Safety
    /// The context is current.
    unsafe fn set(&mut self, id: TextureId, change: &ImageDelta) {
        let ImageData::Color(image) = &change.image;
        let [wide, high] = image.resolution();
        if wide.max(high) > self.most || wide * high == 0 {
            veylo_base::log::warn!(
                "a picture of {wide} x {high}: the graphics take none larger than {}",
                self.most
            );
            return;
        }
        let gl = &self.gl;
        // SAFETY: the caller's; as many bytes as the size says, four to a point.
        unsafe {
            let picture = *self.pictures.entry(id).or_insert_with(|| {
                let mut picture = 0;
                gl.get_textures(1, &mut picture);
                picture
            });
            gl.active_texture(is::TEXTURE0);
            gl.bind_texture(is::TEXTURE_2D, picture);
            for (which, how) in ways(&change.options) {
                gl.texture_parameter(is::TEXTURE_2D, which, how);
            }
            gl.pixel_store(is::UNPACK_ALIGNMENT, 1);
            let (wide, high) = (wide as i32, high as i32);
            let from = image.pixels().as_ptr().cast();
            match change.pos {
                Some([x, y]) => {
                    let (what, kind) = (is::RGBA, is::UNSIGNED_BYTE);
                    gl.texture_part(
                        is::TEXTURE_2D,
                        0,
                        x as i32,
                        y as i32,
                        wide,
                        high,
                        what,
                        kind,
                        from,
                    );
                }
                None => {
                    let (what, kind) = (is::RGBA, is::UNSIGNED_BYTE);
                    gl.texture_image(
                        is::TEXTURE_2D,
                        0,
                        is::RGBA8,
                        wide,
                        high,
                        0,
                        what,
                        kind,
                        from,
                    );
                }
            }
            if change.options.mipmap_mode.is_some() {
                gl.generate_mipmap(is::TEXTURE_2D);
            }
        }
    }
}
/// The part of the window that this is, in pixels: from the left, from the top, and up to where.
pub fn cut([wide, high]: [u32; 2], pixels_per_point: f32, to: Rect) -> [i32; 4] {
    let pixel =
        |point: f32, most: u32| (point * pixels_per_point).round().clamp(0.0, most as f32) as i32;
    [
        pixel(to.min.x, wide),
        pixel(to.min.y, high),
        pixel(to.max.x, wide),
        pixel(to.max.y, high),
    ]
}
/// How a picture is looked at between its points, and beyond its edges.
fn ways(options: &TextureOptions) -> [(u32, i32); 4] {
    use TextureFilter::{Linear, Nearest};
    let near = |filter| match filter {
        Linear => is::LINEAR,
        Nearest => is::NEAREST,
    };
    let far = match (options.minification, options.mipmap_mode) {
        (filter, None) => near(filter),
        (Linear, Some(Linear)) => is::LINEAR_MIPMAP_LINEAR,
        (Linear, Some(Nearest)) => is::LINEAR_MIPMAP_NEAREST,
        (Nearest, Some(Linear)) => is::NEAREST_MIPMAP_LINEAR,
        (Nearest, Some(Nearest)) => is::NEAREST_MIPMAP_NEAREST,
    };
    let beyond = match options.wrap_mode {
        TextureWrapMode::ClampToEdge => is::CLAMP_TO_EDGE,
        TextureWrapMode::Repeat => is::REPEAT,
        TextureWrapMode::MirroredRepeat => is::MIRRORED_REPEAT,
    };
    [
        (is::TEXTURE_MAG_FILTER, near(options.magnification)),
        (is::TEXTURE_MIN_FILTER, far),
        (is::TEXTURE_WRAP_S, beyond),
        (is::TEXTURE_WRAP_T, beyond),
    ]
}
