//! A decoded picture drawn by Metal, in the midst of what somebody else draws (macOS): the pictures that the system's
//! own video layer cannot show as they are. A decoder's picture is read where it lies, its IOSurface; one from the
//! processor is copied into textures.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;

use veylo_base::msg;
use veylo_base::objc::{class, read, text, Held, Id};

use super::picture::{Meta, ShaderParams, Stages, SHADER};
use super::VideoRenderSettings;
use crate::hwdec::pixel_buffer_macos::PixelBufferImage;
use crate::{
    FitMode, PixelFormat, PlayerError, Result, TransferFunction, VideoFrame, ZeroCopyFrame,
};

/// So many pictures of the window may be on their way at once: what one of them is drawn from stays as it is.
const ON_THE_WAY: usize = 3;
/// `MTLPixelFormat...`: one part of eight or sixteen bits, two of them, four of eight; and the window's own.
const R8: usize = 10;
const R16: usize = 20;
const RG8: usize = 30;
const RG16: usize = 60;
const RGBA8: usize = 70;
const BGRA8: usize = 80;

fn failed(what: &str) -> PlayerError {
    PlayerError::Render(format!("Metal: {what}"))
}
/// What an `NSError` says.
///
/// # Safety
/// It is one, or none.
unsafe fn why(error: Id) -> String {
    // SAFETY: the caller's.
    unsafe { read(msg!(Id, error, c"localizedDescription")) }.unwrap_or_default()
}

/// The two planes of a picture (or its one).
struct Planes {
    luma: Held,
    chroma: Held,
}
/// Where a picture's points are.
enum From {
    /// In textures of our own, one of the sets there are.
    Copied(usize),
    /// In the decoder's own memory, which it does not get back meanwhile.
    Decoder(Planes, #[allow(dead_code)] PixelBufferImage),
}
struct Now {
    meta: Meta,
    from: From,
}

pub struct MetalRenderer {
    device: Held,
    vertex: Held,
    /// What draws, each with the stages it has.
    draws: Vec<(Stages, Held)>,
    sampler: Held,
    /// For pictures that are copied: one after the other is written, and the ones before are still drawn from.
    sets: Vec<Planes>,
    next: usize,
    of_sets: Option<(PixelFormat, u32, u32)>,
    now: Option<Now>,
    /// The decoder's pictures of the frames before, until those are through.
    before: VecDeque<From>,
    settings: VideoRenderSettings,
    /// (Tests look at colours without the noise that hides their steps, and give a source another peak.)
    dithers: bool,
    forced_peak: Option<f32>,
}
// SAFETY: Metal's own things may be used from any thread, one at a time, which `&mut` sees to.
unsafe impl Send for MetalRenderer {}

/// `MTLRegion`
#[repr(C)]
#[derive(Clone, Copy)]
struct Region {
    at: [usize; 3],
    size: [usize; 3],
}

impl MetalRenderer {
    /// For a device, and pictures of a window of eight bits with blue first.
    pub fn new(device: &Held) -> Result<Self> {
        // SAFETY: plain messages; what is made is ours.
        let (vertex, sampler) = unsafe {
            let library = library(device, Stages::ALL)?;
            let vertex = msg!(Id, library.id(), c"newFunctionWithName:", Id: text("vs_main"));
            let look = Held::ours(msg!(Id, class(c"MTLSamplerDescriptor"), c"new"));
            let look = look.ok_or_else(|| failed("no sampler"))?;
            // (Smooth near and far; beyond the edges is what is at them.)
            msg!((), look.id(), c"setMinFilter:", usize: 1);
            msg!((), look.id(), c"setMagFilter:", usize: 1);
            let sampler = msg!(Id, device.id(), c"newSamplerStateWithDescriptor:", Id: look.id());
            (Held::ours(vertex), Held::ours(sampler))
        };
        let mut this = Self {
            device: device.clone(),
            vertex: vertex.ok_or_else(|| failed("the shader has no corners"))?,
            draws: Vec::new(),
            sampler: sampler.ok_or_else(|| failed("no sampler"))?,
            sets: Vec::new(),
            next: 0,
            of_sets: None,
            now: None,
            before: VecDeque::new(),
            settings: VideoRenderSettings::default(),
            dithers: true,
            forced_peak: None,
        };
        // (The one that can do everything: should another one fail, it draws that, too.)
        this.make(Stages::ALL)?;
        Ok(this)
    }
    fn make(&mut self, stages: Stages) -> Result<Held> {
        // SAFETY: plain messages; what is made is ours.
        let made = unsafe {
            let library = library(&self.device, stages)?;
            let fragment = msg!(Id, library.id(), c"newFunctionWithName:", Id: text("ps_main"));
            let fragment =
                Held::ours(fragment).ok_or_else(|| failed("the shader has no points"))?;
            let look = Held::ours(msg!(Id, class(c"MTLRenderPipelineDescriptor"), c"new"));
            let look = look.ok_or_else(|| failed("no pipeline"))?;
            msg!((), look.id(), c"setVertexFunction:", Id: self.vertex.id());
            msg!((), look.id(), c"setFragmentFunction:", Id: fragment.id());
            let parts = msg!(Id, look.id(), c"colorAttachments");
            let part = msg!(Id, parts, c"objectAtIndexedSubscript:", usize: 0);
            msg!((), part, c"setPixelFormat:", usize: BGRA8);
            let mut wrong: Id = null_mut();
            let made = msg!(
                Id, self.device.id(), c"newRenderPipelineStateWithDescriptor:error:",
                Id: look.id(), *mut Id: &mut wrong,
            );
            Held::ours(made).ok_or_else(|| failed(&why(wrong)))?
        };
        self.draws.push((stages, made.clone()));
        Ok(made)
    }
    /// What draws with these stages.
    fn draws_with(&mut self, stages: Stages) -> Option<Held> {
        let known = |draws: &[(Stages, Held)], wanted| {
            let known = draws.iter().find(|(known, _)| *known == wanted);
            known.map(|(_, made)| made.clone())
        };
        known(&self.draws, stages)
            .or_else(|| self.make(stages).ok())
            .or_else(|| known(&self.draws, Stages::ALL))
    }

    /// `mtl::Texture`s as large as a picture's planes; `of`: in an IOSurface instead of memory of their own.
    fn planes(&self, format: PixelFormat, size: (u32, u32), of: Option<Id>) -> Result<Planes> {
        let (wide, high) = size;
        let half = (wide.div_ceil(2), high.div_ceil(2));
        let (luma, chroma) = match format {
            PixelFormat::Nv12 => ((R8, size), (RG8, half)),
            PixelFormat::P010 => ((R16, size), (RG16, half)),
            // (It has no second one: something has to be there.)
            PixelFormat::Rgba8 => ((RGBA8, size), (RG8, (1, 1))),
        };
        let make = |index: usize, (format, (wide, high)): (usize, (u32, u32))| {
            // SAFETY: plain messages; what is made is ours, and as large as the surface's planes are (Metal looks).
            unsafe {
                let look = msg!(
                    Id, class(c"MTLTextureDescriptor"),
                    c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                    usize: format, usize: wide as usize, usize: high as usize, i8: 0,
                );
                // `MTLTextureUsageShaderRead`, `MTLStorageModeShared`
                msg!((), look, c"setUsage:", usize: 1);
                msg!((), look, c"setStorageMode:", usize: 0);
                let device = self.device.id();
                Held::ours(match of {
                    Some(surface) => msg!(
                        Id, device, c"newTextureWithDescriptor:iosurface:plane:",
                        Id: look, Id: surface, usize: index,
                    ),
                    None => msg!(Id, device, c"newTextureWithDescriptor:", Id: look),
                })
                .ok_or_else(|| failed("no room for a picture"))
            }
        };
        Ok(Planes {
            luma: make(0, luma)?,
            chroma: make(1, chroma)?,
        })
    }
    /// The picture before gives way, once nobody draws from it any more.
    fn take(&mut self, now: Now) {
        if let Some(old) = self.now.replace(now) {
            self.before.push_back(old.from);
        }
        while self.before.len() > ON_THE_WAY {
            self.before.pop_front();
        }
    }

    /// Copies a picture from the processor's memory.
    pub fn upload(&mut self, frame: &VideoFrame) -> Result<()> {
        let (wide, high) = (frame.width, frame.height);
        if wide == 0 || high == 0 || wide.max(high) > 16384 {
            return Err(failed(&format!("no picture of {wide} x {high}")));
        }
        let of = (frame.format, wide, high);
        if self.of_sets != Some(of) {
            self.sets.clear();
            self.next = 0;
            self.of_sets = Some(of);
        }
        if self.sets.len() <= ON_THE_WAY {
            let planes = self.planes(frame.format, (wide, high), None)?;
            self.sets.push(planes);
            self.next = self.sets.len() - 1;
        }
        let set = self.next;
        self.next = (set + 1) % (ON_THE_WAY + 1);
        let (luma, chroma) = super::frame_planes(frame.format, wide, high);
        let write = |texture: &Held,
                     plane: super::PlaneSize,
                     bytes: &[u8],
                     line: u32|
         -> Result<()> {
            let line = if line == 0 { plane.row_bytes } else { line };
            let texel = plane.row_bytes / plane.width.max(1);
            let (bytes, line) =
                super::pack_plane_texels(bytes, line, plane.row_bytes, plane.height, texel)?;
            let place = Region {
                at: [0; 3],
                size: [plane.width as usize, plane.height as usize, 1],
            };
            // SAFETY: as many lines of that length as the plane has (`pack_plane_texels` looks).
            unsafe {
                msg!(
                    (), texture.id(), c"replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
                    Region: place, usize: 0, *const c_void: bytes.as_ptr().cast(), usize: line as usize,
                );
            }
            Ok(())
        };
        let planes = &self.sets[set];
        write(&planes.luma, luma, &frame.y_plane, frame.y_stride)?;
        if let Some(chroma) = chroma {
            write(&planes.chroma, chroma, &frame.uv_plane, frame.uv_stride)?;
        }
        self.take(Now {
            meta: frame.into(),
            from: From::Copied(set),
        });
        Ok(())
    }
    /// Takes a decoder's picture as it is. An error leaves the picture before where it was.
    pub fn import(&mut self, frame: &ZeroCopyFrame) -> Result<()> {
        let image = frame.dmabuf.pixel_buffer.as_ref();
        let image = image.ok_or_else(|| failed("the picture has no pixel buffer"))?;
        let surface = image.iosurface();
        if surface.is_null() {
            return Err(failed("the picture is in no IOSurface"));
        }
        let size = (frame.display_width, frame.display_height);
        let planes = self.planes(frame.format, size, Some(surface.cast()))?;
        self.take(Now {
            meta: frame.into(),
            from: From::Decoder(planes, image.clone()),
        });
        Ok(())
    }

    /// Draws the picture over the whole of what is drawn into, black beside it. Whether there was one.
    ///
    /// # Safety
    /// The encoder is one of this device's, and is open.
    pub unsafe fn paint(&mut self, encoder: &Held, size: (u32, u32), fit: FitMode) -> bool {
        let Some(now) = &self.now else {
            return false;
        };
        let dovi = now.meta.dovi();
        let dovi = dovi.map(|dovi| dovi.gpu_data().as_flattened().to_vec());
        let shader = self.numbers(now, size, fit);
        let planes = match &now.from {
            From::Copied(set) => &self.sets[*set],
            From::Decoder(planes, _) => planes,
        };
        let (luma, chroma) = (planes.luma.clone(), planes.chroma.clone());
        let Some(draws) = self.draws_with(Stages::for_draw(&shader)) else {
            return false;
        };
        // SAFETY: the caller's; the numbers are copied, the textures held for as long as they are drawn from.
        unsafe {
            let it = encoder.id();
            msg!((), it, c"setRenderPipelineState:", Id: draws.id());
            let numbers = (&raw const shader).cast::<c_void>();
            let long = size_of::<ShaderParams>();
            msg!((), it, c"setVertexBytes:length:atIndex:", *const c_void: numbers, usize: long, usize: 0);
            msg!((), it, c"setFragmentBytes:length:atIndex:", *const c_void: numbers, usize: long, usize: 0);
            // (One that is not reshaped is asked for none of it. It has to be there all the same.)
            let dovi = dovi.unwrap_or_else(|| vec![0.0; super::picture::DOVI_BYTES / 4]);
            msg!(
                (), it, c"setFragmentBytes:length:atIndex:",
                *const c_void: dovi.as_ptr().cast(), usize: size_of_val(&dovi[..]), usize: 1,
            );
            msg!((), it, c"setFragmentTexture:atIndex:", Id: luma.id(), usize: 0);
            msg!((), it, c"setFragmentTexture:atIndex:", Id: chroma.id(), usize: 1);
            msg!((), it, c"setFragmentSamplerState:atIndex:", Id: self.sampler.id(), usize: 0);
            msg!((), it, c"drawPrimitives:vertexStart:vertexCount:", usize: 3, usize: 0, usize: 3);
        }
        true
    }

    fn numbers(&self, now: &Now, size: (u32, u32), fit: FitMode) -> ShaderParams {
        let has_dovi = now.meta.dovi().is_some();
        let peak = self.forced_peak;
        let mut numbers = now.meta.on_sdr(size, fit, &self.settings, has_dovi, peak);
        if !self.dithers {
            numbers.enh[2] = 0.0;
        }
        numbers
    }
    pub fn has_picture(&self) -> bool {
        self.now.is_some()
    }
    /// The picture goes, and with it all memory for pictures.
    pub fn clear(&mut self) {
        self.now = None;
        self.before.clear();
        self.sets.clear();
        self.of_sets = None;
    }
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.settings = settings.clamped();
    }
    /// The transfer function of the picture, as drawn.
    pub fn transfer(&self) -> TransferFunction {
        self.now
            .as_ref()
            .map_or_else(TransferFunction::default, |now| now.meta.transfer())
    }
    /// The brightest the picture's source may be, in nits; none for one that is not HDR.
    pub fn source_peak_nits(&self) -> Option<f32> {
        let now = self.now.as_ref()?;
        (now.meta.transfer() != TransferFunction::Sdr).then(|| now.meta.peak_nits(None))
    }
}
/// The shader, with these stages.
///
/// # Safety
/// It is a device of Metal's.
unsafe fn library(device: &Held, stages: Stages) -> Result<Held> {
    let mut source = String::from("#define VEYLO_METAL 1\n");
    for (name, is_on) in stages.macros() {
        for part in [
            "#define ",
            &name.to_string_lossy(),
            " ",
            &is_on.to_string_lossy(),
            "\n",
        ] {
            source.push_str(part);
        }
    }
    source.push_str(SHADER);
    let mut wrong: Id = null_mut();
    // SAFETY: the caller's; a text, and a place for what is wrong; the library is ours.
    unsafe {
        let made = msg!(
            Id, device.id(), c"newLibraryWithSource:options:error:",
            Id: text(&source), Id: null_mut(), *mut Id: &mut wrong,
        );
        Held::ours(made).ok_or_else(|| failed(&why(wrong)))
    }
}

/// Draws into a picture of its own, which is read back.
#[cfg(test)]
pub(super) struct Offscreen {
    core: MetalRenderer,
    queue: Held,
    target: Held,
    size: (u32, u32),
}
#[cfg(test)]
impl Offscreen {
    pub fn new(wide: u32, high: u32) -> Result<Self> {
        #[link(name = "Metal", kind = "framework")]
        unsafe extern "C" {
            fn MTLCreateSystemDefaultDevice() -> Id;
        }
        let _pool = veylo_base::objc::Pool::new();
        // SAFETY: plain messages; what is made is ours.
        unsafe {
            let device = Held::ours(MTLCreateSystemDefaultDevice());
            let device = device.ok_or_else(|| failed("there is none"))?;
            let look = msg!(
                Id, class(c"MTLTextureDescriptor"),
                c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
                usize: BGRA8, usize: wide as usize, usize: high as usize, i8: 0,
            );
            // `MTLTextureUsageRenderTarget`
            msg!((), look, c"setUsage:", usize: 4);
            msg!((), look, c"setStorageMode:", usize: 0);
            let target = Held::ours(msg!(Id, device.id(), c"newTextureWithDescriptor:", Id: look));
            let queue = Held::ours(msg!(Id, device.id(), c"newCommandQueue"));
            Ok(Self {
                core: MetalRenderer::new(&device)?,
                queue: queue.ok_or_else(|| failed("no commands"))?,
                target: target.ok_or_else(|| failed("no room for a picture"))?,
                size: (wide, high),
            })
        }
    }
    pub fn set_dithers(&mut self, is_so: bool) {
        self.core.dithers = is_so;
    }
    pub fn set_hdr_peak_nits(&mut self, nits: Option<f32>) {
        self.core.forced_peak = nits;
    }
    pub fn set_settings(&mut self, settings: VideoRenderSettings) {
        self.core.set_settings(settings);
    }
    /// What the shader is told of the picture that is there.
    pub fn params(&mut self, fit: FitMode) -> ShaderParams {
        let now = self.core.now.as_ref().expect("a picture");
        self.core.numbers(now, self.size, fit)
    }
    /// The picture as a window shows it, four bytes a point, red first.
    pub fn render(&mut self, frame: &VideoFrame, fit: FitMode) -> Result<Vec<u8>> {
        self.core.upload(frame)?;
        Ok(self.draw(fit))
    }
    pub fn render_imported(&mut self, frame: &ZeroCopyFrame, fit: FitMode) -> Result<Vec<u8>> {
        self.core.import(frame)?;
        Ok(self.draw(fit))
    }
    fn draw(&mut self, fit: FitMode) -> Vec<u8> {
        let _pool = veylo_base::objc::Pool::new();
        let (wide, high) = (self.size.0 as usize, self.size.1 as usize);
        let mut points = vec![0_u8; wide * high * 4];
        // SAFETY: plain messages; as many bytes as the picture has, once the graphics are done with it.
        unsafe {
            let commands = msg!(Id, self.queue.id(), c"commandBuffer");
            let pass = msg!(
                Id,
                class(c"MTLRenderPassDescriptor"),
                c"renderPassDescriptor"
            );
            let parts = msg!(Id, pass, c"colorAttachments");
            let part = msg!(Id, parts, c"objectAtIndexedSubscript:", usize: 0);
            msg!((), part, c"setTexture:", Id: self.target.id());
            msg!((), part, c"setLoadAction:", usize: 2);
            msg!((), part, c"setStoreAction:", usize: 1);
            let encoder =
                Held::new(msg!(Id, commands, c"renderCommandEncoderWithDescriptor:", Id: pass));
            let encoder = encoder.expect("Metal draws");
            assert!(
                self.core.paint(&encoder, self.size, fit),
                "nothing was drawn"
            );
            msg!((), encoder.id(), c"endEncoding");
            msg!((), commands, c"commit");
            msg!((), commands, c"waitUntilCompleted");
            let place = Region {
                at: [0; 3],
                size: [wide, high, 1],
            };
            msg!(
                (), self.target.id(), c"getBytes:bytesPerRow:fromRegion:mipmapLevel:",
                *mut c_void: points.as_mut_ptr().cast(), usize: wide * 4, Region: place, usize: 0,
            );
        }
        for point in points.as_chunks_mut::<4>().0 {
            point.swap(0, 2);
        }
        points
    }
}
