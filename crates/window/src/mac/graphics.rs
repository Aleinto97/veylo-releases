//! Metal, and the layer that shows what it drew.

use std::cell::{Cell, RefCell};

use veylo_base::msg;
use veylo_base::objc::{class, read, text, Held, Id};

use super::system::Size;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> Id;
}

/// `MTLPixelFormatBGRA8Unorm`, `MTLPixelFormatRGBA8Unorm`, `MTLPixelFormatR8Unorm`
pub const BGRA8: usize = 80;
pub const RGBA8: usize = 70;
pub const R8: usize = 10;
/// `MTLStorageModeShared`: the processor and the graphics both see it.
pub const SHARED: usize = 0;
/// `MTLLoadAction...`
const KEEP: usize = 1;
const CLEAR: usize = 2;

/// `MTLClearColor`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Color {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}
/// `MTLScissorRect`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Cut {
    pub x: usize,
    pub y: usize,
    pub wide: usize,
    pub high: usize,
}
/// `MTLRegion`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Region {
    pub at: [usize; 3],
    pub size: [usize; 3],
}

/// What draws.
pub struct Graphics {
    pub device: Held,
    queue: Held,
    pub name: String,
}
impl Graphics {
    pub fn open() -> Result<Self, String> {
        // SAFETY: the device is ours, and knows its messages.
        unsafe {
            let device = Held::ours(MTLCreateSystemDefaultDevice()).ok_or("there is no Metal")?;
            let queue = Held::ours(msg!(Id, device.id(), c"newCommandQueue"));
            Ok(Self {
                name: read(msg!(Id, device.id(), c"name")).unwrap_or_default(),
                queue: queue.ok_or("Metal takes no commands")?,
                device,
            })
        }
    }
    /// The largest side a picture can have.
    pub fn most(&self) -> usize {
        /// `MTLGPUFamilyApple3` and the Macs' own second one: every Mac that Veylo runs on.
        const LARGE: [isize; 2] = [1003, 2002];
        // SAFETY: a question about a number.
        let is_large = LARGE.iter().any(|family| unsafe {
            msg!(i8, self.device.id(), c"supportsFamily:", isize: *family) != 0
        });
        if is_large {
            16384
        } else {
            8192
        }
    }
    /// What the system's compiler makes of a text.
    pub fn compile(&self, source: &str) -> Result<Held, String> {
        let mut wrong: Id = std::ptr::null_mut();
        // SAFETY: a text, and a place for what is wrong; the library is ours.
        unsafe {
            let made = msg!(
                Id, self.device.id(), c"newLibraryWithSource:options:error:",
                Id: text(source), Id: std::ptr::null_mut(), *mut Id: &mut wrong,
            );
            Held::ours(made).ok_or_else(|| format!("a shader: {}", why(wrong)))
        }
    }
    pub fn commands(&self) -> Option<Held> {
        // SAFETY: a plain message; it is nobody's until it is held.
        unsafe { Held::new(msg!(Id, self.queue.id(), c"commandBuffer")) }
    }
}
/// What an `NSError` says.
///
/// # Safety
/// It is one, or none.
pub unsafe fn why(error: Id) -> String {
    // SAFETY: the caller's.
    unsafe { read(msg!(Id, error, c"localizedDescription")) }
        .unwrap_or_else(|| "nobody says why".into())
}

/// One picture of the window's, while it is made.
struct Now {
    drawable: Held,
    texture: Held,
    commands: Held,
    /// It is empty yet: this is to be its ground.
    ground: Option<Color>,
}
/// The window's picture.
pub struct Canvas {
    pub graphics: Graphics,
    layer: Held,
    size: Cell<[u32; 2]>,
    now: RefCell<Option<Now>>,
}
impl Canvas {
    /// Lays it over whatever else is in a view.
    ///
    /// # Safety
    /// On the main thread, with a view that has a layer.
    pub unsafe fn new(
        graphics: Graphics,
        view: Id,
        size: [u32; 2],
        scale: f64,
    ) -> Result<Self, String> {
        /// As wide and as high as what it lies in.
        const FOLLOWS: u32 = 1 << 1 | 1 << 4;
        // SAFETY: the caller's; the layer is held here and by the one it lies in.
        let layer = unsafe {
            let layer = Held::new(msg!(Id, class(c"CAMetalLayer"), c"layer"));
            let layer = layer.ok_or("there is no layer for Metal")?;
            let it = layer.id();
            msg!((), it, c"setDevice:", Id: graphics.device.id());
            msg!((), it, c"setPixelFormat:", usize: BGRA8);
            // (What lies under the interface is seen where that is clear; and it is read back for a picture of it.)
            msg!((), it, c"setOpaque:", i8: 0);
            msg!((), it, c"setFramebufferOnly:", i8: 0);
            msg!((), it, c"setMaximumDrawableCount:", usize: 3);
            msg!((), it, c"setAutoresizingMask:", u32: FOLLOWS);
            // (Where it is another size than the window for a moment, its corner stays where it is.)
            msg!((), it, c"setContentsGravity:", Id: text("topLeft"));
            let root = msg!(Id, view, c"layer");
            let bounds = msg!(super::system::Rect, view, c"bounds");
            msg!((), it, c"setFrame:", super::system::Rect: bounds);
            msg!((), root, c"addSublayer:", Id: it);
            layer
        };
        let this = Self {
            graphics,
            layer,
            size: Cell::new([0; 2]),
            now: RefCell::new(None),
        };
        this.resize(size, scale);
        Ok(this)
    }
    pub fn resize(&self, size: [u32; 2], scale: f64) {
        let size = size.map(|side| side.max(1));
        if self.size.replace(size) != size {
            let [wide, high] = size.map(f64::from);
            // SAFETY: a layer of ours, on the main thread.
            unsafe {
                msg!((), self.layer.id(), c"setContentsScale:", f64: scale);
                msg!((), self.layer.id(), c"setDrawableSize:", Size: Size { wide, high });
            }
        }
    }
    /// While somebody drags the window's edge, the picture and the edge go together.
    pub fn go_with_the_edge(&self, is_so: bool) {
        // SAFETY: as above.
        unsafe { msg!((), self.layer.id(), c"setPresentsWithTransaction:", i8: is_so.into()) };
    }
    /// Takes the next picture, waiting until there is one. It is empty.
    pub fn begin(&self, ground: [f32; 4]) -> bool {
        // SAFETY: plain messages; what they answer is held.
        let next = unsafe {
            Held::new(msg!(Id, self.layer.id(), c"nextDrawable")).and_then(|drawable| {
                Some(Now {
                    texture: Held::new(msg!(Id, drawable.id(), c"texture"))?,
                    commands: self.graphics.commands()?,
                    drawable,
                    ground: Some({
                        let [red, green, blue, alpha] = ground.map(f64::from);
                        Color {
                            red,
                            green,
                            blue,
                            alpha,
                        }
                    }),
                })
            })
        };
        let is_there = next.is_some();
        *self.now.borrow_mut() = next;
        is_there
    }
    /// Whoever draws into it, from here on until they say that it is enough. (None: there is no picture.)
    pub fn encoder(&self) -> Option<Held> {
        let mut now = self.now.borrow_mut();
        let now = now.as_mut()?;
        // SAFETY: plain messages to what is held here.
        unsafe {
            let pass = msg!(
                Id,
                class(c"MTLRenderPassDescriptor"),
                c"renderPassDescriptor"
            );
            let part = msg!(Id, msg!(Id, pass, c"colorAttachments"), c"objectAtIndexedSubscript:", usize: 0);
            msg!((), part, c"setTexture:", Id: now.texture.id());
            msg!((), part, c"setStoreAction:", usize: 1);
            match now.ground.take() {
                Some(ground) => {
                    msg!((), part, c"setLoadAction:", usize: CLEAR);
                    msg!((), part, c"setClearColor:", Color: ground);
                }
                None => msg!((), part, c"setLoadAction:", usize: KEEP),
            }
            let encoder =
                msg!(Id, now.commands.id(), c"renderCommandEncoderWithDescriptor:", Id: pass);
            Held::new(encoder)
        }
    }
    /// What was drawn, four bytes a point, blue first; or nothing.
    pub fn read(&self) -> Option<([usize; 2], Vec<u8>)> {
        let mut now = self.now.borrow_mut();
        let now = now.as_mut()?;
        let device = self.graphics.device.id();
        // SAFETY: a buffer as long as the picture needs, which is read once the graphics say that they are done.
        unsafe {
            let side = |name| {
                if name {
                    msg!(usize, now.texture.id(), c"width")
                } else {
                    msg!(usize, now.texture.id(), c"height")
                }
            };
            let (wide, high) = (side(true), side(false));
            let long = wide * high * 4;
            let buffer =
                msg!(Id, device, c"newBufferWithLength:options:", usize: long, usize: SHARED);
            let buffer = Held::ours(buffer)?;
            let copies = msg!(Id, now.commands.id(), c"blitCommandEncoder");
            msg!(
                (), copies,
                c"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toBuffer:destinationOffset:destinationBytesPerRow:destinationBytesPerImage:",
                Id: now.texture.id(), usize: 0, usize: 0, [usize; 3]: [0; 3], [usize; 3]: [wide, high, 1],
                Id: buffer.id(), usize: 0, usize: wide * 4, usize: long,
            );
            msg!((), copies, c"endEncoding");
            msg!((), now.commands.id(), c"commit");
            msg!((), now.commands.id(), c"waitUntilCompleted");
            now.commands = self.graphics.commands()?;
            let there = msg!(*const u8, buffer.id(), c"contents");
            let bytes = std::slice::from_raw_parts(there, long).to_vec();
            Some(([wide, high], bytes))
        }
    }
    /// Shows it with the screen's next one. `at_once`: together with the window's edge.
    pub fn show(&self, at_once: bool) {
        let Some(now) = self.now.borrow_mut().take() else {
            return;
        };
        // SAFETY: plain messages to what is held here.
        unsafe {
            let (commands, drawable) = (now.commands.id(), now.drawable.id());
            if at_once {
                msg!((), commands, c"commit");
                msg!((), commands, c"waitUntilScheduled");
                msg!((), drawable, c"present");
            } else {
                msg!((), commands, c"presentDrawable:", Id: drawable);
                msg!((), commands, c"commit");
            }
        }
    }
}
