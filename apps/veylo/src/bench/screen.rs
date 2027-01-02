//! A screen nobody sees: OpenGL of this machine's own graphics, drawing into a picture as large as the window would be.
//! Where there is none (a television asked over ssh) everything is made and nothing is drawn.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use super::count::{asked, Instructions};
use egui::epaint::{Does, Drawing, Vertex};
use egui::{ColorImage, Pos2, Rect, TextureId, TexturesDelta};
use veylo_base::library::Library;
use veylo_window::gl::{is, Gl};
use veylo_window::paint::{Paint, Painter};

/// What a frame was made of, and what it cost.
#[derive(Clone, Copy, Default, Debug)]
pub struct Made {
    /// The screens are made; they are triangles; the graphics have been told. In microseconds, each alone.
    pub ui: f64,
    pub triangles: f64,
    pub told: f64,
    /// Until the graphics were done with it, from when they were told first.
    pub drawn: f64,
    /// Of the processor, by this thread in its own code: thousands.
    pub instructions: f64,
    /// Times something was asked of the allocator, and how many bytes.
    pub allocations: f64,
    pub allocated: f64,
    pub calls: f64,
    pub corners: f64,
    /// Bytes of triangles, and of pictures.
    pub sent: f64,
    pub pictures: f64,
    /// How many times the whole screen was painted.
    pub layers: f64,
}
pub struct Tally {
    pub triangles_done: std::cell::Cell<Option<Instant>>,
    /// What the looking itself took, which is nobody's: microseconds, instructions, and what it asked for.
    pub looking: std::cell::Cell<f64>,
    pub counter: Instructions,
    pub counted: std::cell::Cell<[u64; 3]>,
    pub made: std::cell::Cell<Made>,
    /// A picture of more than letters came.
    pub has_art: std::cell::Cell<bool>,
    /// What covers much of the screen in the last frame, if somebody wants to know.
    /// The frame before, and how many were the same as the one before them.
    pub last: std::cell::RefCell<Drawing>,
    pub same: std::cell::Cell<usize>,
    pub wants_large: std::cell::Cell<bool>,
    pub large: std::cell::RefCell<String>,
}
impl Tally {
    pub fn new() -> Self {
        Self {
            triangles_done: Default::default(),
            looking: Default::default(),
            counter: Instructions::open(),
            counted: Default::default(),
            made: Default::default(),
            has_art: Default::default(),
            last: Default::default(),
            same: Default::default(),
            wants_large: Default::default(),
            large: Default::default(),
        }
    }
    /// What this thread did until now: instructions, and how often it asked for memory, and for how much.
    pub fn count(&self) -> [u64; 3] {
        let [times, bytes] = asked();
        [self.counter.now(), times, bytes]
    }
}
/// Draws as the app's own does, and looks at what it is given.
pub struct Watched {
    pub inner: Option<Painter>,
    pub tally: Rc<Tally>,
}
fn micros(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1e6
}
impl Paint for Watched {
    fn max_texture_side(&self) -> usize {
        self.inner.as_ref().map_or(4096, Paint::max_texture_side)
    }
    unsafe fn clear(&mut self, size: [u32; 2], color: [f32; 4]) {
        self.tally.triangles_done.set(Some(Instant::now()));
        if let Some(inner) = &mut self.inner {
            // SAFETY: the caller's.
            unsafe { inner.clear(size, color) };
        }
    }
    unsafe fn paint(
        &mut self,
        size: [u32; 2],
        pixels_per_point: f32,
        all: &Drawing,
        pictures: &mut TexturesDelta,
    ) {
        let (looking, before) = (Instant::now(), self.tally.count());
        let mut made = self.tally.made.get();
        let screen = f64::from(size[0]) * f64::from(size[1]);
        self.tally.large.borrow_mut().clear();
        made.corners = all.vertices.len() as f64;
        made.sent = (size_of_val(&all.vertices[..]) + size_of_val(&all.indices[..])) as f64;
        {
            let mut last = self.tally.last.borrow_mut();
            let call = |call: &egui::epaint::Call| match &call.does {
                Does::Triangles(id, range) => Some((*id, range.clone(), call.clip_rect)),
                _ => None,
            };
            let calls = |all: &Drawing| all.calls.iter().map(call).collect::<Option<Vec<_>>>();
            let is_same = pictures.is_empty()
                && last.vertices == all.vertices
                && last.indices == all.indices
                && calls(all).is_some_and(|its| Some(its) == calls(&last));
            self.tally
                .same
                .set(self.tally.same.get() + usize::from(is_same));
            last.clone_from(all);
        }
        for its in &all.calls {
            let Does::Triangles(texture, range) = &its.does else {
                continue;
            };
            made.calls += 1.;
            let clip = its.clip_rect.intersect(Rect::from_min_size(
                Pos2::ZERO,
                egui::vec2(size[0] as f32, size[1] as f32) / pixels_per_point,
            ));
            let area: f64 = all.indices[range.clone()]
                .chunks_exact(3)
                .map(|three| covered(three, &all.vertices, clip))
                .sum();
            let layers = area * f64::from(pixels_per_point).powi(2) / screen;
            made.layers += layers;
            if layers > 0.02 && self.tally.wants_large.get() {
                let first = all.vertices[all.indices[range.start] as usize];
                self.tally.large.borrow_mut().push_str(&format!(
                    "{layers:.3} {:?} {} triangles, {clip:?}, {:?} {:?}\n",
                    texture,
                    range.len() / 3,
                    first.pos,
                    first.color
                ));
            }
        }
        for (id, change) in pictures
            .set
            .iter()
            .flat_map(|(id, all)| all.iter().map(move |its| (id, its)))
        {
            made.pictures += change.bytes().len() as f64;
            if *id != TextureId::default() {
                self.tally.has_art.set(true);
            }
        }
        let now = self.tally.count();
        self.tally
            .counted
            .set(std::array::from_fn(|i| now[i] - before[i]));
        self.tally.looking.set(micros(looking));
        let telling = Instant::now();
        if let Some(inner) = &mut self.inner {
            // SAFETY: the caller's.
            unsafe { inner.paint(size, pixels_per_point, all, pictures) };
        } else {
            pictures.clear();
        }
        made.told = micros(telling);
        self.tally.made.set(made);
    }
    unsafe fn read(&self, size: [u32; 2]) -> ColorImage {
        // SAFETY: the caller's.
        unsafe {
            self.inner
                .as_ref()
                .map_or_else(ColorImage::default, |inner| inner.read(size))
        }
    }
    unsafe fn destroy(&mut self) {
        if let Some(inner) = &mut self.inner {
            // SAFETY: the caller's.
            unsafe { inner.destroy() };
        }
    }
}
/// How large a triangle is, as far as it lies in a rectangle.
fn covered(three: &[u32], all: &[Vertex], clip: Rect) -> f64 {
    let corners = [0, 1, 2].map(|i| all[three[i] as usize].pos);
    let bounds = Rect::from_points(&corners);
    if !bounds.intersects(clip) {
        return 0.;
    }
    // (Each side of the rectangle adds one corner at most.)
    let (mut shape, mut many) = ([Pos2::ZERO; 8], 3);
    shape[..3].copy_from_slice(&corners);
    if !clip.contains_rect(bounds) {
        for side in 0..4 {
            let inside = |p: Pos2| match side {
                0 => p.x - clip.min.x,
                1 => clip.max.x - p.x,
                2 => p.y - clip.min.y,
                _ => clip.max.y - p.y,
            };
            let (mut cut, mut left) = ([Pos2::ZERO; 8], 0);
            let mut keep = |p: Pos2| {
                if left < cut.len() {
                    cut[left] = p;
                    left += 1;
                }
            };
            for i in 0..many {
                let (p, next) = (shape[i], shape[(i + 1) % many]);
                let (here, there) = (inside(p), inside(next));
                if here >= 0. {
                    keep(p);
                }
                if (here >= 0.) != (there >= 0.) {
                    keep(p + (next - p) * (here / (here - there)));
                }
            }
            (shape, many) = (cut, left);
            if many == 0 {
                return 0.;
            }
        }
    }
    let twice: f64 = (0..many)
        .map(|i| {
            let (p, q) = (shape[i], shape[(i + 1) % many]);
            f64::from(p.x) * f64::from(q.y) - f64::from(q.x) * f64::from(p.y)
        })
        .sum();
    twice.abs() / 2.
}

type Handle = *mut c_void;
type Find = unsafe extern "C" fn(*const c_char) -> *const c_void;
/// A context that draws into a picture of its own.
pub struct Hidden {
    pub gl: Arc<Gl>,
    pub name: String,
    finish: unsafe extern "system" fn(),
}
impl Hidden {
    pub fn open([wide, high]: [u32; 2]) -> Result<Self, String> {
        const SURFACELESS: c_uint = 0x31dd;
        const NONE: c_int = 0x3038;
        // SAFETY: functions of `<EGL/egl.h>` and of OpenGL by their names and signatures; lists that end as they should.
        unsafe {
            let library = Library::open("libEGL.so.1")?;
            let find: Find = library.get("eglGetProcAddress")?;
            let get = |name: &CStr| {
                let found = find(name.as_ptr());
                if found.is_null() {
                    Err(format!("no {name:?}"))
                } else {
                    Ok(found)
                }
            };
            type OfPlatform = unsafe extern "C" fn(c_uint, Handle, *const c_void) -> Handle;
            let of_platform: OfPlatform = std::mem::transmute(get(c"eglGetPlatformDisplay")?);
            let begin: unsafe extern "C" fn(Handle, *mut c_int, *mut c_int) -> c_uint =
                library.get("eglInitialize")?;
            let bind: unsafe extern "C" fn(c_uint) -> c_uint = library.get("eglBindAPI")?;
            type Choose = unsafe extern "C" fn(
                Handle,
                *const c_int,
                *mut Handle,
                c_int,
                *mut c_int,
            ) -> c_uint;
            let choose: Choose = library.get("eglChooseConfig")?;
            type New = unsafe extern "C" fn(Handle, Handle, Handle, *const c_int) -> Handle;
            let new: New = library.get("eglCreateContext")?;
            type Current = unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> c_uint;
            let current: Current = library.get("eglMakeCurrent")?;
            let display = of_platform(SURFACELESS, null_mut(), null());
            let (mut major, mut minor) = (0, 0);
            if display.is_null() || begin(display, &mut major, &mut minor) == 0 {
                return Err("no display without a window".into());
            }
            // (OpenGL of computers, as in a window here; VEYLO_BENCH_ES: of small devices.)
            let es = std::env::var_os("VEYLO_BENCH_ES").is_some();
            let (api, can, version) = if es {
                (0x30a0, 0x40, [3, 0])
            } else {
                (0x30a2, 8, [3, 3])
            };
            if bind(api) == 0 {
                return Err("no such OpenGL".into());
            }
            let (mut config, mut many) = (null_mut(), 0);
            let wishes = [0x3033, 1, 0x3040, can, 0x3024, 8, 0x3021, 8, NONE];
            choose(display, wishes.as_ptr(), &mut config, 1, &mut many);
            let wishes = [0x3098, version[0], 0x30fb, version[1], NONE];
            let context = new(display, config, null_mut(), wishes.as_ptr());
            if context.is_null() || current(display, null_mut(), null_mut(), context) == 0 {
                return Err("no context without a window".into());
            }
            let gl = Arc::new(Gl::find(&|name| find(name.as_ptr()))?);
            let framebuffers: unsafe extern "system" fn(i32, *mut u32) =
                std::mem::transmute(get(c"glGenFramebuffers")?);
            type Attach = unsafe extern "system" fn(u32, u32, u32, u32, i32);
            let attach: Attach = std::mem::transmute(get(c"glFramebufferTexture2D")?);
            let (mut picture, mut frame) = (0, 0);
            gl.get_textures(1, &mut picture);
            gl.bind_texture(is::TEXTURE_2D, picture);
            let (wide, high) = (wide as i32, high as i32);
            gl.texture_image(
                is::TEXTURE_2D,
                0,
                is::RGBA8,
                wide,
                high,
                0,
                is::RGBA,
                is::UNSIGNED_BYTE,
                null(),
            );
            framebuffers(1, &mut frame);
            gl.bind_framebuffer(is::FRAMEBUFFER, frame);
            attach(is::FRAMEBUFFER, 0x8ce0, is::TEXTURE_2D, picture, 0);
            let name = gl.text(is::RENDERER);
            let finish = std::mem::transmute::<*const c_void, unsafe extern "system" fn()>(get(
                c"glFinish",
            )?);
            Ok(Self { gl, name, finish })
        }
    }
    /// Waits until everything is drawn.
    pub fn finish(&self) {
        // SAFETY: the context is this thread's.
        unsafe { (self.finish)() };
    }
}
