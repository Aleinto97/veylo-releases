//! Direct3D 11, and what brings its pictures into the window: they are laid over whatever else the window shows, as far
//! as they can be seen through. (The player's own layer is under them.)

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};

use veylo_base::com::{check, Failed as Refused, Guid, Object};
use veylo_base::library::Library;
use veylo_base::{log, objects};

use super::system::{Handle, Rect, Waited};
use crate::Failed;

objects! {
    Device 0xdb6f6ddb_ac77_4e88_8253_819df9bbf140 {
        buffer = 3 (how: *const BufferLook, with: *const Bytes, made: *mut *mut c_void) -> i32;
        texture = 5 (how: *const TextureLook, with: *const Bytes, made: *mut *mut c_void) -> i32;
        view = 7 (of: *mut c_void, how: *const c_void, made: *mut *mut c_void) -> i32;
        target = 9 (of: *mut c_void, how: *const c_void, made: *mut *mut c_void) -> i32;
        layout = 11 (parts: *const Part, many: u32, code: *const c_void, long: usize, made: *mut *mut c_void) -> i32;
        vertex_shader = 12 (code: *const c_void, long: usize, links: *mut c_void, made: *mut *mut c_void) -> i32;
        pixel_shader = 15 (code: *const c_void, long: usize, links: *mut c_void, made: *mut *mut c_void) -> i32;
        blend = 20 (how: *const Blend, made: *mut *mut c_void) -> i32;
        raster = 22 (how: *const Raster, made: *mut *mut c_void) -> i32;
        sampler = 23 (how: *const Sampler, made: *mut *mut c_void) -> i32;
        level = 37 () -> u32;
        why_gone = 39 () -> i32;
    }
    Context 0xc0bfa96c_e089_44fb_8eaf_26f8796190da {
        vertex_constants = 7 (from: u32, many: u32, buffers: *const *mut c_void);
        pixel_views = 8 (from: u32, many: u32, views: *const *mut c_void);
        pixel_shader = 9 (shader: *mut c_void, classes: *const c_void, many: u32);
        pixel_samplers = 10 (from: u32, many: u32, samplers: *const *mut c_void);
        vertex_shader = 11 (shader: *mut c_void, classes: *const c_void, many: u32);
        draw = 12 (many: u32, from: u32, vertex: i32);
        map = 14 (what: *mut c_void, part: u32, how: u32, more: u32, there: *mut Mapped) -> i32;
        unmap = 15 (what: *mut c_void, part: u32);
        layout = 17 (layout: *mut c_void);
        vertices = 18 (from: u32, many: u32, buffers: *const *mut c_void, each: *const u32, at: *const u32);
        indices = 19 (buffer: *mut c_void, format: u32, at: u32);
        shapes = 24 (kind: u32);
        targets = 33 (many: u32, views: *const *mut c_void, depth: *mut c_void);
        blend = 35 (how: *mut c_void, factor: *const f32, samples: u32);
        raster = 43 (how: *mut c_void);
        viewports = 44 (many: u32, all: *const Viewport);
        scissors = 45 (many: u32, all: *const Rect);
        copy = 47 (to: *mut c_void, from: *mut c_void);
        update = 48 (what: *mut c_void, part: u32, place: *const Cube, from: *const c_void, line: u32, layer: u32);
        clear = 50 (view: *mut c_void, color: *const f32);
        smaller_ones = 54 (view: *mut c_void);
        forget = 110 ();
        flush = 111 ();
    }
    /// The same, from Windows 8 on.
    Context1 0xbb2c6faa_b5fb_4082_8e6b_388b8cfa90e1 {
        clear_part = 132 (view: *mut c_void, color: *const f32, places: *const Rect, many: u32);
    }
    /// A picture, or a buffer, or a way to look at one: it is only handed around.
    Texture 0x6f15aaf2_d208_4e89_9ab4_489535d34f9c {}
    GraphicsDevice 0x54ec77fa_1377_44e6_8c32_88fd5f44c84c {
        adapter = 7 (found: *mut *mut c_void) -> i32;
    }
    Adapter 0x29038f61_3839_4626_91fd_086879011a05 {
        parent = 6 (id: *const Guid, found: *mut *mut c_void) -> i32;
        about = 10 (what: *mut About) -> i32;
    }
    Factory 0x50c83a1c_e072_4c48_87b0_3630fa36a6d0 {
        no_keys = 8 (window: Handle, how: u32) -> i32;
        chain_for_window = 15 (device: *mut c_void, window: Handle, how: *const ChainLook, full: *const c_void, output: *mut c_void, made: *mut *mut c_void) -> i32;
        chain = 24 (device: *mut c_void, how: *const ChainLook, output: *mut c_void, made: *mut *mut c_void) -> i32;
    }
    Chain 0xa8be2ac4_199f_4946_b331_79599fb98de7 {
        show = 8 (every: u32, how: u32) -> i32;
        picture = 9 (which: u32, id: *const Guid, found: *mut *mut c_void) -> i32;
        resize = 13 (many: u32, wide: u32, high: u32, format: u32, how: u32) -> i32;
        ahead = 31 (most: u32) -> i32;
        bell = 33 () -> Handle;
    }
    Desk 0xc37ea93a_e7aa_450d_b16f_9746cb0407f3 {
        commit = 3 () -> i32;
        tree = 6 (window: Handle, is_topmost: i32, made: *mut *mut c_void) -> i32;
        leaf = 7 (made: *mut *mut c_void) -> i32;
    }
    Tree 0xeacdd04c_117e_4e17_88f4_d1b12b0e3d89 {
        root = 3 (leaf: *mut c_void) -> i32;
    }
    Leaf 0x4d93059d_097b_4651_9a60_f0f25116e2f3 {
        shows = 15 (what: *mut c_void) -> i32;
    }
    /// `ID3DBlob`: some bytes.
    Blob 0x8ba5fb08_5195_40e2_ac58_0d989c3a0102 {
        bytes = 3 () -> *const c_void;
        long = 4 () -> usize;
    }
}

/// `D3D11_BUFFER_DESC`
#[repr(C)]
pub struct BufferLook {
    pub long: u32,
    pub usage: u32,
    pub bind: u32,
    pub reach: u32,
    pub more: u32,
    pub each: u32,
}
/// `D3D11_SUBRESOURCE_DATA`
#[repr(C)]
pub struct Bytes {
    pub from: *const c_void,
    pub line: u32,
    pub layer: u32,
}
/// `D3D11_TEXTURE2D_DESC`
#[repr(C)]
pub struct TextureLook {
    pub wide: u32,
    pub high: u32,
    /// How many smaller ones there are of it, itself among them (0: down to a single point).
    pub levels: u32,
    pub layers: u32,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub usage: u32,
    pub bind: u32,
    pub reach: u32,
    pub more: u32,
}
/// `D3D11_INPUT_ELEMENT_DESC`
#[repr(C)]
pub struct Part {
    pub name: *const c_char,
    pub index: u32,
    pub format: u32,
    pub slot: u32,
    pub at: u32,
    pub class: u32,
    pub step: u32,
}
/// `D3D11_BLEND_DESC`, with the first of its eight targets.
#[repr(C)]
pub struct Blend {
    pub alpha_covers: i32,
    pub is_each: i32,
    pub target: [BlendOne; 8],
}
/// `D3D11_RENDER_TARGET_BLEND_DESC`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BlendOne {
    pub is_on: i32,
    pub new: u32,
    pub old: u32,
    pub how: u32,
    pub new_alpha: u32,
    pub old_alpha: u32,
    pub how_alpha: u32,
    pub mask: u8,
}
/// `D3D11_RASTERIZER_DESC`
#[repr(C)]
pub struct Raster {
    pub fill: u32,
    pub cull: u32,
    pub is_turned: i32,
    pub bias: i32,
    pub most_bias: f32,
    pub slope: f32,
    pub clips_depth: i32,
    pub clips: i32,
    pub samples: i32,
    pub smooth_lines: i32,
}
/// `D3D11_SAMPLER_DESC`
#[repr(C)]
pub struct Sampler {
    pub filter: u32,
    pub beyond: [u32; 3],
    pub bias: f32,
    pub slanted: u32,
    pub compare: u32,
    pub edge: [f32; 4],
    pub least: f32,
    pub most: f32,
}
/// `D3D11_VIEWPORT`
#[repr(C)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub wide: f32,
    pub high: f32,
    pub near: f32,
    pub far: f32,
}
/// `D3D11_BOX`
#[repr(C)]
pub struct Cube {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}
/// `D3D11_MAPPED_SUBRESOURCE`
#[repr(C)]
pub struct Mapped {
    pub there: *mut c_void,
    pub line: u32,
    pub layer: u32,
}
/// `DXGI_ADAPTER_DESC1`
#[repr(C)]
pub struct About {
    pub name: [u16; 128],
    pub maker: u32,
    pub kind: u32,
    pub sub: u32,
    pub revision: u32,
    pub memory: [usize; 3],
    pub id: [u32; 2],
    pub how: u32,
}
/// `DXGI_SWAP_CHAIN_DESC1`
#[repr(C)]
pub struct ChainLook {
    pub wide: u32,
    pub high: u32,
    pub format: u32,
    pub is_stereo: i32,
    pub samples: u32,
    pub quality: u32,
    pub usage: u32,
    pub many: u32,
    pub scaling: u32,
    pub effect: u32,
    pub alpha: u32,
    pub how: u32,
}
/// `DXGI_FORMAT`: four bytes, two numbers, whole numbers.
pub const RGBA8: u32 = 28;
pub const TWO_FLOATS: u32 = 16;
pub const NUMBERS: u32 = 42;
/// `D3D11_BIND_...`
pub const FOR_VERTICES: u32 = 1;
pub const FOR_INDICES: u32 = 2;
pub const FOR_CONSTANTS: u32 = 4;
pub const FOR_LOOKING: u32 = 8;
pub const FOR_DRAWING: u32 = 0x20;
/// `D3D11_USAGE_...`: written by us in each frame, or read by us.
pub const DYNAMIC: u32 = 2;
pub const STAGING: u32 = 3;
/// `D3D11_CPU_ACCESS_...`
pub const WE_WRITE: u32 = 0x1_0000;
pub const WE_READ: u32 = 0x2_0000;

/// One that waits for its next picture says so.
const TELLS: u32 = 0x40;
/// As many pictures may wait to be shown. (Two: a frame that takes a little too long is no skipped one.)
const AHEAD: u32 = 2;
/// `DXGI_ERROR_DEVICE_REMOVED`, `_HUNG`, `_RESET`, `_DRIVER_INTERNAL_ERROR`.
const GONE: [u32; 4] = [0x887a_0005, 0x887a_0006, 0x887a_0007, 0x887a_0020];

fn refused(what: &str) -> impl FnOnce(Refused) -> String + '_ {
    move |why| format!("{what}: {why}")
}

/// What draws.
pub struct Graphics {
    pub device: Device,
    pub context: Context,
    pub name: String,
    /// There are no graphics here, and the processor does it.
    pub is_software: bool,
}
impl Graphics {
    /// The one that the main screen hangs on; where there is none, the system's own, on the processor.
    pub fn open() -> Result<Self, String> {
        type Make = unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut c_void,
            u32,
            *const u32,
            u32,
            u32,
            *mut *mut c_void,
            *mut u32,
            *mut *mut c_void,
        ) -> i32;
        /// `D3D_DRIVER_TYPE_HARDWARE`, `D3D_DRIVER_TYPE_WARP`
        const KINDS: [(u32, &str); 2] = [(1, "the graphics"), (5, "the system's own graphics")];
        /// `D3D_FEATURE_LEVEL_11_1` and the ones before it, down to 10.0.
        const LEVELS: [u32; 4] = [0xb100, 0xb000, 0xa100, 0xa000];
        /// `D3D11_SDK_VERSION`; and a desktop may use it, too.
        const VERSION: u32 = 7;
        const FOR_A_DESKTOP: u32 = 0x20;
        // SAFETY: the system's own, with the signature of `<d3d11.h>`.
        let make: Make = unsafe { Library::open("d3d11.dll")?.get("D3D11CreateDevice")? };
        let mut why = String::new();
        for (kind, name) in KINDS {
            let (mut device, mut context) = (null_mut(), null_mut());
            // SAFETY: places for what is made, which is ours then.
            let made = unsafe {
                let said = make(
                    null_mut(),
                    kind,
                    null_mut(),
                    FOR_A_DESKTOP,
                    LEVELS.as_ptr(),
                    LEVELS.len() as u32,
                    VERSION,
                    &mut device,
                    null_mut(),
                    &mut context,
                );
                Device::made(said, device)
                    .and_then(|device| Ok((device, Context::made(0, context)?)))
            };
            match made {
                Ok((device, context)) => {
                    let (name, is_software) =
                        about(&device).unwrap_or_else(|_| ("graphics".into(), kind != 1));
                    return Ok(Self {
                        device,
                        context,
                        name,
                        is_software,
                    });
                }
                Err(e) => {
                    why += &format!("{}{name}: {e}", if why.is_empty() { "" } else { "; " });
                }
            }
        }
        Err(format!("Direct3D 11 does not start ({why})"))
    }
    fn factory(&self) -> Result<Factory, Refused> {
        let adapter = adapter(&self.device)?;
        let mut found = null_mut();
        // SAFETY: a place for what is found, which is ours then.
        unsafe {
            let said = adapter.parent(&Factory::ID, &mut found);
            Factory::made(said, found)
        }
    }
    /// The largest side a picture can have.
    pub fn most(&self) -> usize {
        // SAFETY: a plain call. (`D3D_FEATURE_LEVEL_11_0`)
        match unsafe { self.device.level() } >= 0xb000 {
            true => 16384,
            false => 8192,
        }
    }
    /// Has the system's own compiler make a shader.
    pub fn compile(&self, text: &str, name: &CStr, kind: &CStr) -> Result<Blob, String> {
        type Compile = unsafe extern "system" fn(
            *const c_void,
            usize,
            *const c_char,
            *const c_void,
            *mut c_void,
            *const c_char,
            *const c_char,
            u32,
            u32,
            *mut *mut c_void,
            *mut *mut c_void,
        ) -> i32;
        // SAFETY: the system's own, with the signature of `<d3dcompiler.h>`; what is made is ours.
        unsafe {
            let compile: Compile = Library::open("d3dcompiler_47.dll")?.get("D3DCompile")?;
            let (mut code, mut wrong) = (null_mut(), null_mut());
            let said = compile(
                text.as_ptr().cast(),
                text.len(),
                null(),
                null(),
                null_mut(),
                name.as_ptr(),
                kind.as_ptr(),
                0,
                0,
                &mut code,
                &mut wrong,
            );
            let wrong = Blob::made(0, wrong).ok().map(|text| {
                let text = std::slice::from_raw_parts(text.bytes().cast::<u8>(), text.long());
                String::from_utf8_lossy(text).into_owned()
            });
            Blob::made(said, code)
                .map_err(|e| format!("a shader: {e} {}", wrong.unwrap_or_default().trim_end()))
        }
    }
    /// Why nothing can be drawn any more, if that is so.
    pub fn gone(&self) -> Option<Failed> {
        // SAFETY: a plain call.
        let why = check(unsafe { self.device.why_gone() });
        why.err()
            .map(|why| Failed::Lost(format!("the graphics are gone: {why}")))
    }
}
fn adapter(device: &Device) -> Result<Adapter, Refused> {
    let device = GraphicsDevice::from(device.object())?;
    let mut found = null_mut();
    // SAFETY: a place for what is found, which is ours then.
    let adapter = unsafe {
        let said = device.adapter(&mut found);
        Object::made(said, found)?
    };
    Adapter::from(&adapter)
}
/// What it is called, and whether the processor does it.
fn about(device: &Device) -> Result<(String, bool), Refused> {
    let adapter = adapter(device)?;
    // SAFETY: numbers only.
    let mut about: About = unsafe { std::mem::zeroed() };
    // SAFETY: a place for them.
    check(unsafe { adapter.about(&mut about) })?;
    let name = about.name.split(|c| *c == 0).next().unwrap_or_default();
    // (`DXGI_ADAPTER_FLAG_SOFTWARE`; and Microsoft's own driver, which says it only sometimes.)
    let is_software = about.how & 2 != 0 || (about.maker, about.kind) == (0x1414, 0x8c);
    Ok((
        String::from_utf16_lossy(name).trim().to_owned(),
        is_software,
    ))
}

/// What a picture is shown by, over whatever else is in the window.
struct Over {
    _desk: Desk,
    _tree: Tree,
    _leaf: Leaf,
}
impl Over {
    /// Lays it on top of all of this window.
    fn new(window: Handle, chain: &Chain) -> Result<Self, String> {
        type Make = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
        // SAFETY: the system's own, with the signature of `<dcomp.h>`; what is made is ours; the window is there.
        unsafe {
            let library = Library::open("dcomp.dll")?;
            let make: Make = library
                .get("DCompositionCreateDevice2")
                .or_else(|_| library.get("DCompositionCreateDevice"))?;
            let mut made = null_mut();
            let said = make(null_mut(), &Desk::ID, &mut made);
            let desk = Desk::made(said, made).map_err(refused("no composition"))?;
            let said = desk.tree(window, 1, &mut made);
            let tree = Tree::made(said, made).map_err(refused("no composition of this window"))?;
            let said = desk.leaf(&mut made);
            let leaf = Leaf::made(said, made).map_err(refused("no layer"))?;
            check(leaf.shows(chain.raw())).map_err(refused("the layer's picture"))?;
            check(tree.root(leaf.raw())).map_err(refused("the layer"))?;
            check(desk.commit()).map_err(refused("the composition"))?;
            Ok(Self {
                _desk: desk,
                _tree: tree,
                _leaf: leaf,
            })
        }
    }
}

/// The window's picture.
pub struct Canvas {
    pub graphics: Graphics,
    chain: Chain,
    /// Rung whenever another picture can wait.
    bell: Option<Waited>,
    over: Option<Over>,
    size: Cell<[u32; 2]>,
    target: RefCell<Option<(Texture, Texture)>>,
    /// Pictures in a row that could not be shown.
    failures: Cell<u32>,
}
impl Canvas {
    /// # Safety
    /// The window is there for as long as this.
    pub unsafe fn new(graphics: Graphics, window: Handle, size: [u32; 2]) -> Result<Self, String> {
        let size = size.map(|side| side.max(1));
        let factory = graphics.factory().map_err(refused("no factory"))?;
        let look = |alpha| ChainLook {
            wide: size[0],
            high: size[1],
            format: RGBA8,
            is_stereo: 0,
            samples: 1,
            quality: 0,
            usage: FOR_DRAWING,
            many: AHEAD + 1,
            // (It is as large as the window; where it is not yet, its corner is where the window's is.)
            scaling: 0,
            // `DXGI_SWAP_EFFECT_FLIP_DISCARD`
            effect: 4,
            alpha,
            how: TELLS,
        };
        /// `DXGI_ALPHA_MODE_PREMULTIPLIED`, `DXGI_ALPHA_MODE_IGNORE`
        const SEEN_THROUGH: u32 = 1;
        const SOLID: u32 = 3;
        let device = graphics.device.raw();
        let mut made = null_mut();
        // SAFETY: a place for what is made, which is ours then.
        let chain = unsafe {
            let said = factory.chain(device, &look(SEEN_THROUGH), null_mut(), &mut made);
            Chain::made(said, made)
        };
        let over = chain
            .map_err(refused("no picture for a layer"))
            .and_then(|chain| Ok((Over::new(window, &chain)?, chain)));
        let (over, chain) = match over {
            Ok((over, chain)) => (Some(over), chain),
            Err(why) => {
                // Nothing can lie under it then, but it is there.
                log::warn!("the interface is the window's only picture: {why}");
                // SAFETY: as above.
                let chain = unsafe {
                    let look = look(SOLID);
                    let said = factory.chain_for_window(
                        device,
                        window,
                        &look,
                        null(),
                        null_mut(),
                        &mut made,
                    );
                    // (Alt and Enter are the app's, and so is all else.)
                    let _ = factory.no_keys(window, 1 | 2);
                    Chain::made(said, made).map_err(refused("no picture for the window"))?
                };
                (None, chain)
            }
        };
        // SAFETY: plain calls; the bell is ours to close.
        let bell = unsafe {
            let _ = chain.ahead(AHEAD);
            Waited::new(chain.bell())
        };
        Ok(Self {
            graphics,
            chain,
            bell,
            over,
            size: Cell::new(size),
            target: RefCell::new(None),
            failures: Cell::new(0),
        })
    }
    /// Something may lie under it.
    pub fn is_clear(&self) -> bool {
        self.over.is_some()
    }
    /// Waits until another picture can be made (or until it is clear that nobody will tell).
    pub fn wait(&self) {
        if let Some(bell) = &self.bell {
            bell.comes(100);
        }
    }
    pub fn resize(&self, size: [u32; 2]) -> Result<(), Failed> {
        let size = size.map(|side| side.max(1));
        if self.size.get() == size {
            return Ok(());
        }
        // (Nothing may hold a picture of the old size.)
        self.target.borrow_mut().take();
        // SAFETY: plain calls.
        let said = unsafe {
            self.graphics.context.forget();
            self.graphics.context.flush();
            self.chain.resize(0, size[0], size[1], 0, TELLS)
        };
        match check(said) {
            Ok(()) => {
                self.size.set(size);
                Ok(())
            }
            Err(why) => self.failed("another size of the picture", &why),
        }
    }
    /// The picture that is made now, and how one draws into it.
    pub fn target(&self) -> Result<(Texture, Texture), Refused> {
        let mut target = self.target.borrow_mut();
        if let Some(target) = &*target {
            return Ok(target.clone());
        }
        let (mut picture, mut view) = (null_mut(), null_mut());
        // SAFETY: places for what is found and made, which is ours then.
        let both = unsafe {
            let said = self.chain.picture(0, &Texture::ID, &mut picture);
            let picture = Texture::made(said, picture)?;
            let said = (self.graphics.device).target(picture.raw(), null(), &mut view);
            (picture, Texture::made(said, view)?)
        };
        *target = Some(both.clone());
        Ok(both)
    }
    /// Shows what was drawn, with the screen's next picture.
    pub fn show(&self) -> Result<(), Failed> {
        // SAFETY: a plain call.
        match check(unsafe { self.chain.show(1, 0) }) {
            Ok(()) => {
                self.failures.set(0);
                Ok(())
            }
            Err(why) => self.failed("the picture", &why),
        }
    }
    /// Once is no matter, and the next one may go. Without a device, or time and again, there is no going on.
    fn failed(&self, what: &str, why: &Refused) -> Result<(), Failed> {
        let times = self.failures.get() + 1;
        self.failures.set(times);
        if times == 1 {
            log::warn!("{what}: {why}");
        }
        if GONE.contains(&why.0.cast_unsigned()) || times >= 30 {
            let gone = self.graphics.gone();
            return Err(gone.unwrap_or_else(|| Failed::Lost(format!("{what}: {why}"))));
        }
        Ok(())
    }
}
