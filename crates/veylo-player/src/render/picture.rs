//! What draws a picture with Direct3D and with Metal alike: the text of its shader (`picture.shader`), and the numbers
//! that go with it.

use super::{effective_transfer, tone_mapping_metadata, unmeasured_peak_nits};
use super::{RenderParams, VideoRenderSettings};
#[cfg(target_os = "macos")]
use crate::FitMode;
use crate::{
    ChromaLocation, ColorRange, ColorSpace, DoviReshape, HdrMetadata, PixelFormat,
    TransferFunction, VideoFrame, ZeroCopyFrame,
};
use std::ffi::CStr;
use std::sync::Arc;

/// `cbuffer Dovi`: `DoviReshape::gpu_data`.
pub(super) const DOVI_BYTES: usize = crate::bitstream::dovi_rpu::DOVI_GPU_VEC4S * 16;
/// The shader, for both (`VEYLO_METAL`).
pub(super) const SHADER: &str = include_str!("picture.shader");

/// Mirror of `Params` in the shader.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct ShaderParams {
    pub transform: [f32; 4],
    pub luma_bounds: [f32; 4],
    pub chroma_bounds: [f32; 4],
    pub bcsg: [f32; 4],
    pub tone: [f32; 4],
    pub tex: [f32; 4],
    pub enh: [f32; 4],
    pub mode0: [i32; 4],
    pub mode1: [i32; 4],
    pub mode2: [i32; 4],
    /// Picture UV to texture UV of a decoder texture: scale.xy, offset.zw.
    pub src: [f32; 4],
    /// Chroma lookup offset in chroma texels (xy), and whether an HDR10
    /// surface's picture is brought into the display's range (z).
    pub siting: [f32; 4],
}
const _: () = assert!(size_of::<ShaderParams>() == 192);

/// Half-texel bounds of a `width` x `height` plane (min.xy, max.xy).
pub(super) fn texel_bounds(width: u32, height: u32) -> [f32; 4] {
    let (w, h) = (width.max(1) as f32, height.max(1) as f32);
    [0.5 / w, 0.5 / h, (w - 0.5) / w, (h - 0.5) / h]
}

/// Optional stages of the pixel shader, as a bit set: a variant built
/// without a stage has it compiled out (`VEYLO_HDR 0`, ...), so SDR
/// playback runs a lean, low-register shader instead of the uber-shader.
/// Mirrors `dmabuf_egl`'s `ShaderFeatures`. A stage is only compiled out
/// where its constants would skip it anyway, so every variant draws
/// exactly what the full shader does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(super) struct Stages(u8);

impl Stages {
    /// PQ / HLG / Dolby Vision decoding, tone mapping and HDR10 output.
    pub const HDR: Self = Self(1);
    /// Catmull-Rom bicubic scaling.
    pub const BICUBIC: Self = Self(2);
    /// Debanding and CAS sharpening.
    pub const POST: Self = Self(4);
    /// Oklab perceptual gamut mapping.
    pub const OKLAB: Self = Self(8);
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(15);
    /// The picture is one slice of a `Texture2DArray` (a decoder's NV12 /
    /// P010 texture) with its visible part somewhere inside, instead of
    /// two plane textures of exactly the picture's size. Not a stage:
    /// [`Self::ALL`] (the shader built without macros) samples planes.
    pub const ARRAY: Self = Self(16);

    const MACROS: [(Self, &'static CStr); 5] = [
        (Self::HDR, c"VEYLO_HDR"),
        (Self::BICUBIC, c"VEYLO_BICUBIC"),
        (Self::POST, c"VEYLO_POST"),
        (Self::OKLAB, c"VEYLO_OKLAB"),
        (Self::ARRAY, c"VEYLO_ARRAY"),
    ];

    pub fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn with(self, other: Self, on: bool) -> Self {
        if on {
            Self(self.0 | other.0)
        } else {
            self
        }
    }

    /// The stages a draw with these constants reaches in the full shader.
    pub fn for_draw(shader: &ShaderParams) -> Self {
        let [format, color_space, transfer, _] = shader.mode0;
        let [_, perceptual, _, _] = shader.mode1;
        let [bicubic, output_pq, array, _] = shader.mode2;
        let output_pq = output_pq == 1;
        let post = shader.enh[0] > 0.001 || shader.enh[1] > 0.001;
        let bicubic = bicubic == 1 && shader.tex[0] >= 4.0 && shader.tex[1] >= 4.0;
        let base = Self::NONE
            .with(Self::BICUBIC, bicubic)
            .with(Self::POST, post)
            .with(Self::ARRAY, array == 1);
        if format == FORMAT_RGBA {
            // RGBA leaves before the colour pipeline; HDR10 output encodes
            // it to PQ.
            return base.with(Self::HDR, output_pq);
        }
        let hdr_content = transfer != 0 || color_space == CS_DV_IPT;
        // map_gamut runs on the SDR-output paths for HDR and BT.2020.
        let oklab = perceptual == 1 && !output_pq && (hdr_content || color_space == CS_BT2020);
        base.with(Self::HDR, hdr_content || output_pq)
            .with(Self::OKLAB, oklab)
    }

    /// `VEYLO_*` macros, 1 for the stages kept and 0 for the rest.
    pub fn macros(self) -> Vec<(&'static CStr, &'static CStr)> {
        Self::MACROS
            .iter()
            .map(|&(f, name)| (name, if self.has(f) { c"1" } else { c"0" }))
            .collect()
    }
}

/// `u_format` / `u_color_space` codes the specialisation looks at (the
/// HLSL's `FORMAT_RGBA`, `CS_BT2020`, `CS_DV_IPT`).
const FORMAT_RGBA: i32 = 1;
const CS_BT2020: i32 = 2;
const CS_DV_IPT: i32 = 3;

/// What the picture's metadata says, whichever way its pixels arrive.
#[derive(Clone)]
pub(super) struct Meta {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color_space: ColorSpace,
    pub transfer: TransferFunction,
    pub color_range: ColorRange,
    pub hdr_metadata: HdrMetadata,
    pub sar: (u32, u32),
    pub rotation_deg: u16,
    pub chroma_location: ChromaLocation,
    /// The frame's Dolby Vision RPU reshaping.
    pub dovi: Option<Arc<DoviReshape>>,
}
impl From<&VideoFrame> for Meta {
    fn from(f: &VideoFrame) -> Self {
        Self {
            width: f.width,
            height: f.height,
            format: f.format,
            color_space: f.color_space,
            transfer: f.transfer,
            color_range: f.color_range,
            hdr_metadata: f.hdr_metadata,
            sar: f.sar,
            rotation_deg: f.rotation_deg,
            chroma_location: f.chroma_location,
            dovi: f.dovi.clone(),
        }
    }
}
impl From<&ZeroCopyFrame> for Meta {
    fn from(f: &ZeroCopyFrame) -> Self {
        Self {
            width: f.display_width,
            height: f.display_height,
            format: f.format,
            color_space: f.color_space,
            transfer: f.transfer,
            color_range: f.color_range,
            hdr_metadata: f.hdr_metadata,
            sar: f.sar,
            rotation_deg: f.rotation_deg,
            chroma_location: f.chroma_location,
            dovi: f.dovi.clone(),
        }
    }
}
impl Meta {
    /// As drawn.
    pub fn transfer(&self) -> TransferFunction {
        effective_transfer(self.color_space, self.transfer)
    }
    /// The reshaping, where the picture is one that has it.
    pub fn dovi(&self) -> Option<&Arc<DoviReshape>> {
        let is_one = self.color_space == ColorSpace::DolbyVisionIpt;
        self.dovi.as_ref().filter(|_| is_one)
    }
    /// The brightest its source may be, in nits.
    pub fn peak_nits(&self, forced: Option<f32>) -> f32 {
        let dovi = self.dovi().map(|d| &**d);
        let told = tone_mapping_metadata(self.color_space, &self.hdr_metadata, dovi);
        unmeasured_peak_nits(self.transfer(), &told, forced)
    }
    /// The numbers for a `surface` that shows no HDR, eight bits to a colour. `has_dovi`: the reshaping is where the
    /// shader looks for it.
    #[cfg(target_os = "macos")]
    pub fn on_sdr(
        &self,
        surface: (u32, u32),
        fit: FitMode,
        settings: &VideoRenderSettings,
        has_dovi: bool,
        forced_peak: Option<f32>,
    ) -> ShaderParams {
        let picture = (self.width, self.height);
        let params = RenderParams::new(self.format, self.color_space, picture, surface, fit)
            .with_transfer(self.transfer())
            .with_peak_nits(self.peak_nits(forced_peak))
            .with_color_range(self.color_range)
            .with_chroma_location(self.chroma_location)
            .with_target_depth(8)
            .with_view(picture, self.sar, self.rotation_deg, surface, fit, settings)
            .with_settings(settings)
            .bicubic_only_when_enlarging(picture, surface);
        ShaderParams::new(picture, &params, settings, has_dovi)
    }
}
impl ShaderParams {
    /// What both have alike: where HDR leaves as it is, and where a picture lies in a larger texture, is said after.
    pub fn new(
        (width, height): (u32, u32),
        params: &RenderParams,
        settings: &VideoRenderSettings,
        has_dovi: bool,
    ) -> Self {
        let ref_white = params.ref_white_nits.max(1.0);
        let peak_nits = params.peak_nits.max(ref_white);
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        Self {
            transform: [
                params.scale_x,
                params.scale_y,
                params.offset_x,
                params.offset_y,
            ],
            luma_bounds: texel_bounds(width, height),
            chroma_bounds: texel_bounds(cw, ch),
            bcsg: [
                params.brightness,
                params.contrast,
                params.saturation,
                params.gamma,
            ],
            tone: [ref_white, peak_nits, params.tone_src_pq, params.tone_dst_pq],
            tex: [width, height, cw, ch].map(|side| side as f32),
            enh: [settings.sharpness, settings.deband, params.dither_lsb, 1.0],
            mode0: [
                params.format_mode as i32,
                params.color_space as i32,
                params.transfer as i32,
                params.hdr_mode as i32,
            ],
            mode1: [
                params.output_gamut as i32,
                params.perceptual_gamut as i32,
                params.color_range as i32,
                params.rotation as i32,
            ],
            mode2: [params.high_quality as i32, 0, 0, i32::from(has_dovi)],
            src: [1.0, 1.0, 0.0, 0.0],
            siting: [params.chroma_shift_x, params.chroma_shift_y, 0.0, 0.0],
        }
    }
}
