//! Direct3D 11, DXGI and DirectComposition: what draws on Windows, and what brings its pictures into a window. The
//! window's own picture (`crates/window`) and the film's (`crates/veylo-player`) are made with it.

use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};

use crate::com::{check, Failed, Guid, Object};
use crate::library::Library;
use crate::objects;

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
        feature = 33 (which: u32, answer: *mut c_void, long: u32) -> i32;
        level = 37 () -> u32;
        why_gone = 39 () -> i32;
    }
    /// The same, as somebody that films are decoded on.
    VideoDevice 0x10ec4d5b_975a_4689_b9e4_d0aac30fe333 {
        decodes_into = 13 (profile: *const Guid, format: u32, answer: *mut i32) -> i32;
        ways = 14 (what: *const DecoderLook, many: *mut u32) -> i32;
    }
    /// The same, as something that several threads have in hand.
    Threads 0x9b7e4e00_342c_4106_a19f_4f2704f689f0 {
        take_turns = 5 (they: i32) -> i32;
    }
    Context 0xc0bfa96c_e089_44fb_8eaf_26f8796190da {
        vertex_constants = 7 (from: u32, many: u32, buffers: *const *mut c_void);
        pixel_views = 8 (from: u32, many: u32, views: *const *mut c_void);
        pixel_shader = 9 (shader: *mut c_void, classes: *const c_void, many: u32);
        pixel_samplers = 10 (from: u32, many: u32, samplers: *const *mut c_void);
        vertex_shader = 11 (shader: *mut c_void, classes: *const c_void, many: u32);
        draw = 12 (many: u32, from: u32, vertex: i32);
        draw_plain = 13 (many: u32, from: u32);
        map = 14 (what: *mut c_void, part: u32, how: u32, more: u32, there: *mut Mapped) -> i32;
        unmap = 15 (what: *mut c_void, part: u32);
        pixel_constants = 16 (from: u32, many: u32, buffers: *const *mut c_void);
        layout = 17 (layout: *mut c_void);
        vertices = 18 (from: u32, many: u32, buffers: *const *mut c_void, each: *const u32, at: *const u32);
        indices = 19 (buffer: *mut c_void, format: u32, at: u32);
        shapes = 24 (kind: u32);
        targets = 33 (many: u32, views: *const *mut c_void, depth: *mut c_void);
        blend = 35 (how: *mut c_void, factor: *const f32, samples: u32);
        raster = 43 (how: *mut c_void);
        viewports = 44 (many: u32, all: *const Viewport);
        scissors = 45 (many: u32, all: *const Place);
        copy_part = 46 (to: *mut c_void, part: u32, x: u32, y: u32, z: u32, from: *mut c_void, its: u32, place: *const Cube);
        copy = 47 (to: *mut c_void, from: *mut c_void);
        update = 48 (what: *mut c_void, part: u32, place: *const Cube, from: *const c_void, line: u32, layer: u32);
        clear = 50 (view: *mut c_void, color: *const f32);
        smaller_ones = 54 (view: *mut c_void);
        forget = 110 ();
        flush = 111 ();
    }
    /// The same, from Windows 8 on.
    Context1 0xbb2c6faa_b5fb_4082_8e6b_388b8cfa90e1 {
        clear_part = 132 (view: *mut c_void, color: *const f32, places: *const Place, many: u32);
    }
    /// A picture, or a buffer, or a way to look at one: it is mostly handed around.
    Texture 0x6f15aaf2_d208_4e89_9ab4_489535d34f9c {
        about = 10 (what: *mut TextureLook);
    }
    GraphicsDevice 0x54ec77fa_1377_44e6_8c32_88fd5f44c84c {
        adapter = 7 (found: *mut *mut c_void) -> i32;
    }
    Adapter 0x29038f61_3839_4626_91fd_086879011a05 {
        parent = 6 (id: *const Guid, found: *mut *mut c_void) -> i32;
        output = 7 (which: u32, found: *mut *mut c_void) -> i32;
        about = 10 (what: *mut About) -> i32;
    }
    /// A screen.
    Output 0x068346e8_aaec_4b84_add7_137f513f77a1 {
        about = 27 (what: *mut Screen) -> i32;
    }
    Factory 0x50c83a1c_e072_4c48_87b0_3630fa36a6d0 {
        no_keys = 8 (window: *mut c_void, how: u32) -> i32;
        adapter = 12 (which: u32, found: *mut *mut c_void) -> i32;
        is_current = 13 () -> i32;
        chain_for_window = 15 (device: *mut c_void, window: *mut c_void, how: *const ChainLook, full: *const c_void, output: *mut c_void, made: *mut *mut c_void) -> i32;
        chain = 24 (device: *mut c_void, how: *const ChainLook, output: *mut c_void, made: *mut *mut c_void) -> i32;
    }
    Chain 0xa8be2ac4_199f_4946_b331_79599fb98de7 {
        show = 8 (every: u32, how: u32) -> i32;
        picture = 9 (which: u32, id: *const Guid, found: *mut *mut c_void) -> i32;
        resize = 13 (many: u32, wide: u32, high: u32, format: u32, how: u32) -> i32;
        ahead = 31 (most: u32) -> i32;
        bell = 33 () -> *mut c_void;
    }
    /// The same, from Windows 10 on: it says which colours it takes.
    ChainColours 0x94d99bdb_f1f8_4ab0_b236_7da0170edab1 {
        takes = 37 (space: u32, answer: *mut u32) -> i32;
        be = 38 (space: u32) -> i32;
    }
    /// And how much light is in them.
    ChainLight 0x3d585d5a_bd4a_489e_b1f4_3dbcb6452ffb {
        light = 40 (kind: u32, long: u32, what: *const c_void) -> i32;
    }
    Desk 0xc37ea93a_e7aa_450d_b16f_9746cb0407f3 {
        commit = 3 () -> i32;
        tree = 6 (window: *mut c_void, is_topmost: i32, made: *mut *mut c_void) -> i32;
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
pub struct Bytes {
    pub from: *const c_void,
    pub line: u32,
    pub layer: u32,
}
/// `D3D11_TEXTURE2D_DESC`
#[repr(C)]
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
pub struct Mapped {
    pub there: *mut c_void,
    pub line: u32,
    pub layer: u32,
}
/// `DXGI_ADAPTER_DESC1`
#[repr(C)]
#[derive(Clone, Copy)]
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
#[derive(Clone, Copy)]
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
/// `D3D11_VIDEO_DECODER_DESC`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DecoderLook {
    pub profile: Guid,
    pub wide: u32,
    pub high: u32,
    pub format: u32,
}
/// `D3D11_SHADER_RESOURCE_VIEW_DESC` of one picture in a row of them.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ViewLook {
    pub format: u32,
    pub kind: u32,
    pub first_level: u32,
    pub levels: u32,
    pub first: u32,
    pub many: u32,
}
/// `RECT`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl Place {
    pub fn size(&self) -> [i32; 2] {
        [self.right - self.left, self.bottom - self.top]
    }
}
/// `DXGI_OUTPUT_DESC1`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Screen {
    pub name: [u16; 32],
    pub place: Place,
    pub is_on: i32,
    pub turned: u32,
    pub handle: *mut c_void,
    pub bits: u32,
    pub colours: u32,
    pub red: [f32; 2],
    pub green: [f32; 2],
    pub blue: [f32; 2],
    pub white: [f32; 2],
    pub least_light: f32,
    pub most_light: f32,
    pub most_light_all_over: f32,
}
/// `DXGI_HDR_METADATA_HDR10`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Light {
    pub red: [u16; 2],
    pub green: [u16; 2],
    pub blue: [u16; 2],
    pub white: [u16; 2],
    /// Of the screen it was made on: in nits, and in ten thousandths of one.
    pub most: u32,
    pub least: u32,
    /// Of the film: the brightest point, and the brightest picture.
    pub brightest: u16,
    pub brightest_all_over: u16,
}
/// `DXGI_FORMAT`: four bytes, two numbers, whole numbers.
pub const RGBA8: u32 = 28;
pub const BGRA8: u32 = 87;
pub const RGB10: u32 = 24;
/// One or two numbers of eight or sixteen bits; and pictures of such, as films have them.
pub const R8: u32 = 61;
pub const RG8: u32 = 49;
pub const R16: u32 = 56;
pub const RG16: u32 = 35;
pub const NV12: u32 = 103;
pub const P010: u32 = 104;
pub const TWO_FLOATS: u32 = 16;
pub const NUMBERS: u32 = 42;
/// `D3D11_BIND_...`
pub const FOR_VERTICES: u32 = 1;
pub const FOR_INDICES: u32 = 2;
pub const FOR_CONSTANTS: u32 = 4;
pub const FOR_LOOKING: u32 = 8;
pub const FOR_DRAWING: u32 = 0x20;
pub const FOR_DECODING: u32 = 0x200;
/// `D3D11_USAGE_...`: written by us in each frame, or read by us.
pub const DYNAMIC: u32 = 2;
pub const STAGING: u32 = 3;
/// `D3D11_CPU_ACCESS_...`
pub const WE_WRITE: u32 = 0x1_0000;
pub const WE_READ: u32 = 0x2_0000;
/// `D3D11_MAP_READ`, `D3D11_MAP_WRITE_DISCARD`
pub const TO_READ: u32 = 1;
pub const TO_WRITE_ANEW: u32 = 4;
/// `DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709`, and the one of HDR10.
pub const PLAIN: u32 = 0;
pub const HDR10: u32 = 12;
/// `D3D_FEATURE_LEVEL_11_0`
pub const LEVEL_11: u32 = 0xb000;
/// `DXGI_ERROR_DEVICE_REMOVED`, `_HUNG`, `_RESET`, `_DRIVER_INTERNAL_ERROR`: a graphics chip that is not there any
/// more, and nothing that was made on it.
pub const REMOVED: Failed = Failed(0x887a_0005_u32 as i32);
pub const GONE: [Failed; 4] = [
    REMOVED,
    Failed(0x887a_0006_u32 as i32),
    Failed(0x887a_0007_u32 as i32),
    Failed(0x887a_0020_u32 as i32),
];
/// A place for what is made, which is ours then.
fn made<T>(
    make: impl FnOnce(&mut *mut c_void) -> i32,
    take: unsafe fn(i32, *mut c_void) -> Result<T, Failed>,
) -> Result<T, Failed> {
    let mut there = null_mut();
    let said = make(&mut there);
    // SAFETY: each caller asks for the kind that it takes.
    unsafe { take(said, there) }
}

impl Device {
    /// Which kind of graphics: `D3D_DRIVER_TYPE_HARDWARE`, `D3D_DRIVER_TYPE_WARP`.
    pub const CHIP: u32 = 1;
    pub const PROCESSOR: u32 = 5;
    /// `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`: films can be decoded on it.
    pub const FOR_FILMS: u32 = 0x800;

    /// On this adapter, or on the first one of a kind.
    pub fn open(adapter: Option<&Adapter>, kind: u32, how: u32) -> Result<(Self, Context), String> {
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
        /// `D3D_FEATURE_LEVEL_11_1` and the ones before it, down to 10.0.
        const LEVELS: [u32; 4] = [0xb100, LEVEL_11, 0xa100, 0xa000];
        /// `D3D11_SDK_VERSION`; and a desktop may use it, too.
        const VERSION: u32 = 7;
        const FOR_A_DESKTOP: u32 = 0x20;
        // SAFETY: the system's own, with the signature of `<d3d11.h>`.
        let make: Make = unsafe { Library::open("d3d11.dll")?.get("D3D11CreateDevice")? };
        let mut why = Failed(0);
        // (An older Windows does not know the first level, and then refuses them all.)
        for levels in [&LEVELS[..], &LEVELS[1..]] {
            let (mut device, mut context) = (null_mut(), null_mut());
            // SAFETY: places for what is made, which is ours then.
            let both = unsafe {
                let said = make(
                    adapter.map_or(null_mut(), Adapter::raw),
                    // (An adapter is of its own kind.)
                    if adapter.is_some() { 0 } else { kind },
                    null_mut(),
                    how | FOR_A_DESKTOP,
                    levels.as_ptr(),
                    levels.len() as u32,
                    VERSION,
                    &mut device,
                    null_mut(),
                    &mut context,
                );
                Self::made(said, device).and_then(|device| Ok((device, Context::made(0, context)?)))
            };
            match both {
                Ok(both) => return Ok(both),
                Err(e) => why = e,
            }
        }
        Err(why.to_string())
    }
    pub fn new_texture(&self, how: &TextureLook) -> Result<Texture, Failed> {
        // SAFETY: a description that stays, and nothing to put in it.
        made(
            |there| unsafe { self.texture(how, null(), there) },
            Texture::made,
        )
    }
    pub fn new_buffer(&self, how: &BufferLook) -> Result<Object, Failed> {
        // SAFETY: as above.
        made(
            |there| unsafe { self.buffer(how, null(), there) },
            Object::made,
        )
    }
    /// How a shader looks at a picture; at all of it if nothing is said.
    pub fn new_view(&self, of: &Texture, how: Option<&ViewLook>) -> Result<Object, Failed> {
        let how = how.map_or(null(), |how| std::ptr::from_ref(how).cast());
        // SAFETY: a picture of this device, and a description that stays.
        made(
            |there| unsafe { self.view(of.raw(), how, there) },
            Object::made,
        )
    }
    /// How one draws into a picture.
    pub fn new_target(&self, of: &Texture) -> Result<Object, Failed> {
        // SAFETY: as above.
        made(
            |there| unsafe { self.target(of.raw(), null(), there) },
            Object::made,
        )
    }
    pub fn new_vertex_shader(&self, code: &[u8]) -> Result<Object, Failed> {
        let (from, long) = (code.as_ptr().cast(), code.len());
        // SAFETY: code that stays while it is read; the driver looks whether it is some.
        made(
            |there| unsafe { self.vertex_shader(from, long, null_mut(), there) },
            Object::made,
        )
    }
    pub fn new_pixel_shader(&self, code: &[u8]) -> Result<Object, Failed> {
        let (from, long) = (code.as_ptr().cast(), code.len());
        // SAFETY: as above.
        made(
            |there| unsafe { self.pixel_shader(from, long, null_mut(), there) },
            Object::made,
        )
    }
    pub fn new_sampler(&self, how: &Sampler) -> Result<Object, Failed> {
        // SAFETY: a description that stays.
        made(|there| unsafe { self.sampler(how, there) }, Object::made)
    }
    pub fn new_raster(&self, how: &Raster) -> Result<Object, Failed> {
        // SAFETY: as above.
        made(|there| unsafe { self.raster(how, there) }, Object::made)
    }
    /// Whether it still works, and why it does not.
    pub fn works(&self) -> Result<(), Failed> {
        // SAFETY: a plain call.
        check(unsafe { self.why_gone() })
    }
    /// What it draws on.
    pub fn on(&self) -> Result<Adapter, Failed> {
        let device = GraphicsDevice::from(self.object())?;
        // SAFETY: a place for what is found.
        let found = made(|there| unsafe { device.adapter(there) }, Object::made)?;
        Adapter::from(&found)
    }
}
impl Adapter {
    /// What it is called, and whether the processor does its work.
    pub fn told(&self) -> Result<(String, bool), Failed> {
        // SAFETY: numbers only, and a place for them.
        let about = unsafe {
            let mut about: About = std::mem::zeroed();
            check(self.about(&mut about))?;
            about
        };
        let name = about.name.split(|c| *c == 0).next().unwrap_or_default();
        // (`DXGI_ADAPTER_FLAG_SOFTWARE`; and Microsoft's own driver, which says it only sometimes.)
        let is_software = about.how & 2 != 0 || (about.maker, about.kind) == (0x1414, 0x8c);
        Ok((
            String::from_utf16_lossy(name).trim().to_owned(),
            is_software,
        ))
    }
    /// The factory that it came from.
    pub fn factory(&self) -> Result<Factory, Failed> {
        // SAFETY: a place for what is found.
        made(
            |there| unsafe { self.parent(&Factory::ID, there) },
            Factory::made,
        )
    }
    /// Its screens, as far as they say of what they are made of.
    pub fn screens(&self) -> impl Iterator<Item = Screen> + '_ {
        // SAFETY: a place for what is found.
        let output = |i| made(|there| unsafe { self.output(i, there) }, Object::made).ok();
        (0..64).map_while(output).filter_map(|output| {
            let output = Output::from(&output).ok()?;
            // SAFETY: numbers only, and a place for them.
            unsafe {
                let mut screen: Screen = std::mem::zeroed();
                check(output.about(&mut screen)).ok()?;
                Some(screen)
            }
        })
    }
}
impl Factory {
    /// A new one. It knows the screens as they are now.
    pub fn open() -> Result<Self, String> {
        type Make = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
        // SAFETY: the system's own, with the signature of `<dxgi.h>`.
        let make: Make = unsafe { Library::open("dxgi.dll")?.get("CreateDXGIFactory1")? };
        // SAFETY: a place for what is made.
        let its = made(|there| unsafe { make(&Self::ID, there) }, Self::made);
        its.map_err(|why| format!("no graphics: {why}"))
    }
    pub fn adapters(&self) -> impl Iterator<Item = Adapter> + '_ {
        // SAFETY: a place for what is found.
        (0..64).map_while(|i| made(|there| unsafe { self.adapter(i, there) }, Adapter::made).ok())
    }
}
impl Chain {
    /// The picture that is made now.
    pub fn now(&self) -> Result<Texture, Failed> {
        // SAFETY: a place for what is found.
        made(
            |there| unsafe { self.picture(0, &Texture::ID, there) },
            Texture::made,
        )
    }
}
impl Desk {
    /// Lays pictures of windows on each other.
    pub fn open() -> Result<Self, String> {
        type Make = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
        // SAFETY: the system's own, with the signature of `<dcomp.h>`.
        let ways: [Result<Make, String>; 2] = unsafe {
            let library = Library::open("dcomp.dll")?;
            [
                library.get("DCompositionCreateDevice2"),
                library.get("DCompositionCreateDevice"),
            ]
        };
        let mut why = "no composition".to_owned();
        for make in ways.into_iter().flatten() {
            // SAFETY: a place for what is made; without a device it is there for pictures of others.
            match made(
                |there| unsafe { make(null_mut(), &Self::ID, there) },
                Self::made,
            ) {
                Ok(desk) => return Ok(desk),
                Err(e) => why = format!("no composition: {e}"),
            }
        }
        Err(why)
    }
    /// What hangs on a window: over all of it, or under what it shows itself.
    ///
    /// # Safety
    /// The window is one of ours.
    pub unsafe fn hang(&self, window: *mut c_void, is_topmost: bool) -> Result<Tree, Failed> {
        // SAFETY: the caller's.
        made(
            |there| unsafe { self.tree(window, is_topmost.into(), there) },
            Tree::made,
        )
    }
    pub fn new_leaf(&self) -> Result<Leaf, Failed> {
        // SAFETY: a place for what is made.
        made(|there| unsafe { self.leaf(there) }, Leaf::made)
    }
}

/// Has the system's own compiler make a shader of one kind (`ps_5_0`) that begins with `name`. `with`: words, and what
/// stands for each.
pub fn compile(
    text: &str,
    with: &[(&CStr, &CStr)],
    name: &CStr,
    kind: &CStr,
    how: u32,
) -> Result<Vec<u8>, String> {
    type Compile = unsafe extern "system" fn(
        *const c_void,
        usize,
        *const c_char,
        *const [*const c_char; 2],
        *mut c_void,
        *const c_char,
        *const c_char,
        u32,
        u32,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> i32;
    let mut words: Vec<_> = with.iter().map(|(a, b)| [a.as_ptr(), b.as_ptr()]).collect();
    words.push([null(); 2]);
    // SAFETY: a blob has as many bytes as it says, for as long as it is held.
    let bytes = |blob: &Blob| unsafe {
        std::slice::from_raw_parts(blob.bytes().cast::<u8>(), blob.long()).to_vec()
    };
    // SAFETY: the system's own, with the signature of `<d3dcompiler.h>`; texts that end; what is made is ours.
    unsafe {
        let compile: Compile = Library::open("d3dcompiler_47.dll")?.get("D3DCompile")?;
        let (mut code, mut wrong) = (null_mut(), null_mut());
        let said = compile(
            text.as_ptr().cast(),
            text.len(),
            c"veylo.hlsl".as_ptr(),
            words.as_ptr(),
            null_mut(),
            name.as_ptr(),
            kind.as_ptr(),
            how,
            0,
            &mut code,
            &mut wrong,
        );
        let wrong = Blob::made(0, wrong).ok().map(|text| bytes(&text));
        let wrong = String::from_utf8_lossy(&wrong.unwrap_or_default())
            .trim_end_matches(['\0', '\n'])
            .to_owned();
        match Blob::made(said, code) {
            Ok(code) => Ok(bytes(&code)),
            Err(e) => Err(format!("{e} {wrong}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the processor, as every Windows can.
    #[test]
    fn a_picture_goes_to_the_graphics_and_comes_back() {
        let (device, context) = Device::open(None, Device::PROCESSOR, 0).unwrap();
        assert_eq!(device.works(), Ok(()));
        // SAFETY: a plain call.
        assert!(unsafe { device.level() } >= 0xa000);
        let (name, is_software) = device.on().unwrap().told().unwrap();
        assert!(is_software && !name.is_empty(), "{name:?}");
        let look = |usage, bind, reach| TextureLook {
            wide: 3,
            high: 2,
            levels: 1,
            layers: 1,
            format: RGBA8,
            samples: 1,
            quality: 0,
            usage,
            bind,
            reach,
            more: 0,
        };
        let there = device.new_texture(&look(0, FOR_LOOKING, 0)).unwrap();
        let back = device.new_texture(&look(STAGING, 0, WE_READ)).unwrap();
        let points: Vec<u8> = (1..=24).collect();
        // SAFETY: six points of four bytes; what is mapped is read as far as it goes.
        let read = unsafe {
            context.update(there.raw(), 0, null(), points.as_ptr().cast(), 12, 0);
            context.copy(back.raw(), there.raw());
            let mut mapped = Mapped {
                there: null_mut(),
                line: 0,
                layer: 0,
            };
            check(context.map(back.raw(), 0, TO_READ, 0, &mut mapped)).unwrap();
            let line = |y: usize| {
                let from = mapped.there.cast::<u8>().add(y * mapped.line as usize);
                std::slice::from_raw_parts(from, 12).to_vec()
            };
            let read = [line(0), line(1)].concat();
            context.unmap(back.raw(), 0);
            read
        };
        assert_eq!(read, points);
        let mut asked = look(0, 0, 0);
        // SAFETY: a place for the answer.
        unsafe { there.about(&mut asked) };
        assert_eq!((asked.wide, asked.high, asked.bind), (3, 2, FOR_LOOKING));
        // What cannot be is said.
        let none = device.new_texture(&TextureLook {
            wide: 0,
            ..look(0, 0, 0)
        });
        assert_eq!(none.err(), Some(Failed(0x8007_0057_u32 as i32)));
    }
    #[test]
    fn a_shader_is_made_or_it_is_said_what_is_wrong() {
        let text = "float4 main() : SV_TARGET { return WHAT; }";
        let words = [(c"WHAT", c"1.0")];
        let code = compile(text, &words, c"main", c"ps_4_0", 0).unwrap();
        assert!(code.starts_with(b"DXBC"));
        let wrong = compile(text, &[], c"main", c"ps_4_0", 0).unwrap_err();
        assert!(wrong.contains("WHAT"), "{wrong}");
        let (device, _) = Device::open(None, Device::PROCESSOR, 0).unwrap();
        assert!(device.new_pixel_shader(&code).is_ok());
        assert!(device.new_pixel_shader(b"nonsense").is_err());
    }
    #[test]
    fn everything_is_as_long_as_the_system_has_it() {
        assert_eq!(size_of::<TextureLook>(), 44);
        assert_eq!(size_of::<ViewLook>(), 24);
        assert_eq!(size_of::<DecoderLook>(), 28);
        assert_eq!(size_of::<Light>(), 28);
        assert_eq!(size_of::<ChainLook>(), 48);
        assert_eq!(size_of::<Sampler>(), 52);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(size_of::<Screen>(), 152);
            assert_eq!(size_of::<About>(), 312);
        }
    }
}
