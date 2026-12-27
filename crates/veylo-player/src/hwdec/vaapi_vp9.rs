//! VA-API (libva, DRM render node) VP9 decoding: profile 0 (8-bit 4:2:0,
//! read back as NV12) and profile 2 (10-bit 4:2:0, read back as P010).
//! Superframes are split and every uncompressed frame header is parsed in
//! Rust ([`crate::bitstream::vp9`]); the driver gets the picture parameters,
//! per-segment dequantisers / loop filter levels and the whole frame
//! (compressed header and tiles) as slice data. VP9 has no reordering:
//! shown frames come out as soon as they are decoded, hidden ones (e.g.
//! alt-ref) later through `show_existing_frame`.

#![allow(non_upper_case_globals)]

use std::ffi::{c_int, c_uint, c_void};
use std::time::Instant;

use super::ffi::{self, *};
use super::vaapi::{copy_plane, hw_err, Display, Readback, ReadbackTrial};
use super::vaapi_hevc::readback_name;
use super::zerocopy::{self, Decoded, ExportInfo, ExportSupport, ZeroCopy, OUTPUT_HOLD};
use crate::bitstream::vp9::{
    split_vp9_superframe, Vp9FrameHeader, Vp9Parser, Vp9RefPool, Vp9RefSlot, MAX_SEGMENTS,
    NUM_REF_FRAMES, SEG_LVL_REF_FRAME, SEG_LVL_SKIP,
};
use crate::bitstream::{ColorSignal, PictureColor};
use crate::{
    Packet, PixelFormat, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo,
    ZeroCopyFrame,
};

/// VA objects for one profile / bit depth / frame size.
struct Session {
    profile: VAProfile,
    /// `VA_FOURCC_NV12` or `VA_FOURCC_P010`.
    fourcc: u32,
    config: VAConfigID,
    context: VAContextID,
    surfaces: Vec<VASurfaceID>,
    /// Surface (and context) size.
    width: u32,
    height: u32,
    bit_depth: u8,
}

/// A decoded picture to output.
#[derive(Debug, Clone, Copy)]
struct OutPicture {
    surface: VASurfaceID,
    width: u32,
    height: u32,
    bit_depth: u8,
    color: PictureColor,
    pts_secs: f64,
}

impl OutPicture {
    /// The picture in `slot`: its frame header's matrix and range over the
    /// container's values (`track`), which alone carry transfer, HDR
    /// metadata, aspect ratio and rotation.
    fn of_slot(slot: &Vp9RefSlot, pts_secs: f64, track: &ColorSignal) -> Self {
        let cc = slot.color();
        Self {
            surface: slot.surface,
            width: slot.width,
            height: slot.height,
            bit_depth: slot.bit_depth,
            color: cc.color_signal().or(track).resolve(cc.matrix(slot.height)),
            pts_secs,
        }
    }

    fn format(&self) -> PixelFormat {
        if self.bit_depth > 8 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        }
    }

    fn fourcc(&self) -> u32 {
        if self.bit_depth > 8 {
            VA_FOURCC_P010
        } else {
            VA_FOURCC_NV12
        }
    }
}

/// Pictures this far (seconds) before the seek floor are not output.
const EMIT_FLOOR_SLACK: f64 = 0.15;

/// Whether a picture at `pts_secs` falls before the seek target `floor`, so
/// output can skip it: no `vaSyncSurface`, export or CPU copy.
fn below_seek_floor(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| pts_secs + EMIT_FLOOR_SLACK < f)
}

/// Hardware VP9 decoder over VA-API (profiles 0 and 2).
pub struct VaapiVp9Decoder {
    session: Option<Session>,
    image: Option<VAImage>,
    readback: Readback,
    /// Picks between the paths on each session's first frames read back.
    trial: ReadbackTrial,
    /// `vaDeriveImage` read a frame back in this session, so it can take
    /// over if `vaGetImage` fails.
    derive_works: bool,
    /// `vaGetImage` was forced (test hook): kept across sessions.
    forced_copy: bool,
    name: String,
    parser: Vp9Parser,
    pool: Vp9RefPool,
    /// Skip frames until a key frame (start / after a seek or error).
    need_keyframe: bool,
    /// Seek target: pictures well before it are decoded (they may be
    /// references) but never output.
    seek_floor: Option<f64>,
    available_profiles: Vec<VAProfile>,
    /// Container-level colour, HDR metadata, aspect ratio and rotation.
    track_signal: ColorSignal,
    zc: ZeroCopy,
    display: Display,
}

// SAFETY: the VA display and all VA objects are only touched through
// `&mut self`, so the decoder moves between threads but is never shared.
unsafe impl Send for VaapiVp9Decoder {}

impl VaapiVp9Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        if track.codec != VideoCodec::Vp9 {
            return Err(PlayerError::UnsupportedCodec(format!(
                "VA-API VP9 decoder got {:?}",
                track.codec
            )));
        }
        let display = Display::open()?;
        let mut available_profiles = Vec::new();
        for p in display.profiles()? {
            if matches!(p, VAProfileVP9Profile0 | VAProfileVP9Profile2)
                && display.entrypoints(p)?.contains(&VAEntrypointVLD)
            {
                available_profiles.push(p);
            }
        }
        if available_profiles.is_empty() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} ({}) offers no VP9 VLD decoding",
                display.device_path,
                display.vendor()
            )));
        }
        let zc = ZeroCopy::on(&display.device_path);
        let name = format!("vaapi-vp9 ({}, {})", display.device_path, display.vendor());
        Ok(Self {
            session: None,
            image: None,
            readback: Readback::Derive,
            trial: ReadbackTrial::default(),
            derive_works: false,
            forced_copy: false,
            name,
            parser: Vp9Parser::new(),
            pool: Vp9RefPool::new(),
            need_keyframe: true,
            seek_floor: None,
            available_profiles,
            track_signal: ColorSignal::from_track(track),
            zc,
            display,
        })
    }

    fn api(&self) -> &VaApi {
        &self.display.api
    }

    fn dpy(&self) -> VADisplay {
        self.display.dpy
    }

    /// VA profile, render-target format and image fourcc for a frame.
    fn choose_profile(&self, hdr: &Vp9FrameHeader) -> Result<(VAProfile, c_uint, u32)> {
        if !hdr.color.is_420() {
            return Err(PlayerError::UnsupportedCodec(format!(
                "VP9 profile {} with 4:4:4 / 4:2:2 / 4:4:0 chroma (only 4:2:0 is supported)",
                hdr.profile
            )));
        }
        let (profile, rt_format, fourcc) = match (hdr.profile, hdr.color.bit_depth) {
            (0, 8) => (VAProfileVP9Profile0, VA_RT_FORMAT_YUV420, VA_FOURCC_NV12),
            (2, 10) => (VAProfileVP9Profile2, VA_RT_FORMAT_YUV420_10, VA_FOURCC_P010),
            (p, d) => {
                let msg = format!("VP9 profile {p} {d}-bit");
                return Err(PlayerError::UnsupportedCodec(format!(
                    "{msg} (only profile 0 8-bit and profile 2 10-bit are supported)"
                )));
            }
        };
        if !self.available_profiles.contains(&profile) {
            return Err(PlayerError::UnsupportedCodec(format!(
                "{} is not offered by {}",
                profile_name(profile),
                self.display.device_path
            )));
        }
        Ok((profile, rt_format, fourcc))
    }

    fn destroy_session(&mut self) {
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            if let Some(img) = self.image.take() {
                (api.vaDestroyImage)(dpy, img.image_id);
            }
            if let Some(mut s) = self.session.take() {
                (api.vaDestroyContext)(dpy, s.context);
                (api.vaDestroySurfaces)(dpy, s.surfaces.as_mut_ptr(), s.surfaces.len() as c_int);
                (api.vaDestroyConfig)(dpy, s.config);
            }
        }
        // The reference slots name surfaces of the session just destroyed;
        // the driver may hand the same ids out again for the new one.
        self.pool.clear();
        // Exported dma-bufs keep their own storage; nothing to hold back.
        self.zc.release_all();
        // A new session (size, bit depth, fourcc) can favour the other
        // path: time both again on its first frames.
        self.derive_works = false;
        if !self.forced_copy {
            self.trial = ReadbackTrial::default();
            self.readback = Readback::Derive;
        }
    }

    /// Make the VA session fit `hdr`. A key frame of another size, or any
    /// frame the surfaces cannot hold, gets a new session; the reference
    /// pool goes with the old surfaces, so an inter frame that needs one
    /// cannot be decoded: [`PlayerError::UnsupportedCodec`] (software
    /// scales references; here only the next key frame would do).
    fn ensure_session(&mut self, hdr: &Vp9FrameHeader) -> Result<()> {
        let (profile, rt_format, fourcc) = self.choose_profile(hdr)?;
        if let Some(s) = &self.session {
            let same_format = s.profile == profile && s.bit_depth == hdr.color.bit_depth;
            let fits = hdr.width <= s.width && hdr.height <= s.height;
            let resize = hdr.is_keyframe() && (hdr.width, hdr.height) != (s.width, s.height);
            if same_format && fits && !resize {
                return Ok(());
            }
        }
        self.destroy_session();
        if !hdr.is_keyframe() {
            log::warn!(
                "VP9 {} frame changes the format to {}x{} {}-bit; dropping references",
                if hdr.intra_only {
                    "intra-only"
                } else {
                    "inter"
                },
                hdr.width,
                hdr.height,
                hdr.color.bit_depth
            );
        }
        let (w, h) = (hdr.width, hdr.height);
        // Reference slots + the current frame + one spare, plus OUTPUT_HOLD
        // for exported frames still alive (their surfaces are leased).
        let count = (NUM_REF_FRAMES + 2 + OUTPUT_HOLD) as c_uint;
        let api = self.display.api.clone();
        let dpy = self.dpy();
        unsafe {
            let mut attrib = VAConfigAttrib {
                type_: VAConfigAttribRTFormat,
                value: rt_format,
            };
            let mut config = VA_INVALID_ID;
            self.display.check(
                (api.vaCreateConfig)(dpy, profile, VAEntrypointVLD, &mut attrib, 1, &mut config),
                "vaCreateConfig",
            )?;
            let mut surfaces = vec![VA_INVALID_SURFACE; count as usize];
            let status = (api.vaCreateSurfaces)(
                dpy,
                rt_format,
                w,
                h,
                surfaces.as_mut_ptr(),
                count,
                std::ptr::null_mut(),
                0,
            );
            if let Err(e) = self.display.check(status, "vaCreateSurfaces") {
                (api.vaDestroyConfig)(dpy, config);
                return Err(e);
            }
            let mut context = VA_INVALID_ID;
            let status = (api.vaCreateContext)(
                dpy,
                config,
                w as c_int,
                h as c_int,
                VA_PROGRESSIVE,
                surfaces.as_mut_ptr(),
                count as c_int,
                &mut context,
            );
            if let Err(e) = self.display.check(status, "vaCreateContext") {
                (api.vaDestroySurfaces)(dpy, surfaces.as_mut_ptr(), count as c_int);
                (api.vaDestroyConfig)(dpy, config);
                return Err(e);
            }
            log::info!(
                "VA-API VP9 session: {} {}-bit {w}x{h}, {count} surfaces on {}",
                profile_name(profile),
                hdr.color.bit_depth,
                self.display.device_path
            );
            self.session = Some(Session {
                profile,
                fourcc,
                config,
                context,
                surfaces,
                width: w,
                height: h,
                bit_depth: hdr.color.bit_depth,
            });
        }
        if !hdr.is_intra() {
            self.need_keyframe = true;
            return Err(PlayerError::UnsupportedCodec(format!(
                "VP9 picture size changes to {w}x{h} between key frames"
            )));
        }
        Ok(())
    }

    fn build_picture_params(&self, hdr: &Vp9FrameHeader) -> VADecPictureParameterBufferVP9 {
        use vp9_pic_bits::*;
        let mut pp: VADecPictureParameterBufferVP9 = ffi::zeroed();
        pp.frame_width = hdr.width as u16;
        pp.frame_height = hdr.height as u16;
        pp.reference_frames = self.pool.surfaces(VA_INVALID_SURFACE);
        let seg = &hdr.segmentation;
        let b = |v: bool| v as u32;
        pp.pic_fields = b(hdr.color.subsampling_x) << SUBSAMPLING_X
            | b(hdr.color.subsampling_y) << SUBSAMPLING_Y
            | b(!hdr.is_keyframe()) << FRAME_TYPE
            | b(hdr.show_frame) << SHOW_FRAME
            | b(hdr.error_resilient_mode) << ERROR_RESILIENT_MODE
            | b(hdr.intra_only) << INTRA_ONLY
            | b(hdr.allow_high_precision_mv && !hdr.is_intra()) << ALLOW_HIGH_PRECISION_MV
            | (hdr.interpolation_filter.libvpx_value() & 7) << MCOMP_FILTER_TYPE
            | b(hdr.frame_parallel_decoding_mode) << FRAME_PARALLEL_DECODING_MODE
            | (u32::from(hdr.reset_frame_context) & 3) << RESET_FRAME_CONTEXT
            | b(hdr.refresh_frame_context) << REFRESH_FRAME_CONTEXT
            | (u32::from(hdr.frame_context_idx) & 3) << FRAME_CONTEXT_IDX
            | b(seg.enabled) << SEGMENTATION_ENABLED
            | b(seg.temporal_update) << SEGMENTATION_TEMPORAL_UPDATE
            | b(seg.update_map) << SEGMENTATION_UPDATE_MAP
            | (u32::from(hdr.ref_frame_idx[0]) & 7) << LAST_REF_FRAME
            | b(hdr.ref_frame_sign_bias[0]) << LAST_REF_FRAME_SIGN_BIAS
            | (u32::from(hdr.ref_frame_idx[1]) & 7) << GOLDEN_REF_FRAME
            | b(hdr.ref_frame_sign_bias[1]) << GOLDEN_REF_FRAME_SIGN_BIAS
            | (u32::from(hdr.ref_frame_idx[2]) & 7) << ALT_REF_FRAME
            | b(hdr.ref_frame_sign_bias[2]) << ALT_REF_FRAME_SIGN_BIAS
            | b(hdr.lossless()) << LOSSLESS_FLAG;
        pp.filter_level = hdr.loop_filter.level;
        pp.sharpness_level = hdr.loop_filter.sharpness;
        pp.log2_tile_rows = hdr.tile_rows_log2;
        pp.log2_tile_columns = hdr.tile_cols_log2;
        pp.frame_header_length_in_bytes = hdr.uncompressed_header_size as u8;
        pp.first_partition_size = hdr.header_size_in_bytes;
        pp.mb_segment_tree_probs = seg.tree_probs;
        pp.segment_pred_probs = if seg.temporal_update {
            seg.pred_probs
        } else {
            [255; 3]
        };
        pp.profile = hdr.profile;
        pp.bit_depth = hdr.color.bit_depth;
        pp
    }

    fn build_slice_params(hdr: &Vp9FrameHeader, size: usize) -> VASliceParameterBufferVP9 {
        use vp9_segment_bits::*;
        let mut sp: VASliceParameterBufferVP9 = ffi::zeroed();
        sp.slice_data_size = size as u32;
        sp.slice_data_offset = 0;
        sp.slice_data_flag = VA_SLICE_DATA_FLAG_ALL;
        let seg = &hdr.segmentation;
        // va_dec_vp9.h: with segmentation off only entry 0 is used.
        let segments = if seg.enabled { MAX_SEGMENTS } else { 1 };
        for (i, p) in sp.seg_param.iter_mut().enumerate().take(segments) {
            let reference = seg.feature_data[i][SEG_LVL_REF_FRAME] as u16 & 3;
            p.segment_flags = (seg.feature_active(i, SEG_LVL_REF_FRAME) as u16)
                << SEGMENT_REFERENCE_ENABLED
                | reference << SEGMENT_REFERENCE
                | (seg.feature_active(i, SEG_LVL_SKIP) as u16) << SEGMENT_REFERENCE_SKIPPED;
            p.filter_level = hdr.segment_filter_levels(i);
            let (y_dc, y_ac, uv_dc, uv_ac) = hdr.segment_dequant(i);
            p.luma_dc_quant_scale = y_dc;
            p.luma_ac_quant_scale = y_ac;
            p.chroma_dc_quant_scale = uv_dc;
            p.chroma_ac_quant_scale = uv_ac;
        }
        sp
    }

    fn create_buffer<T>(
        &self,
        context: VAContextID,
        ty: VABufferType,
        data: &[T],
    ) -> Result<VABufferID> {
        self.display.create_buffer(context, ty, data)
    }

    fn submit(&self, frame: &[u8], hdr: &Vp9FrameHeader, surface: VASurfaceID) -> Result<()> {
        let context = self
            .session
            .as_ref()
            .ok_or_else(|| hw_err("no VA session"))?
            .context;
        let mut buffers = [VA_INVALID_ID; 3];
        let mut count = 0usize;
        let result = (|| -> Result<()> {
            let api = self.api();
            let dpy = self.dpy();
            let pp = [self.build_picture_params(hdr)];
            let sp = [Self::build_slice_params(hdr, frame.len())];
            buffers[count] = self.create_buffer(context, VAPictureParameterBufferType, &pp)?;
            count += 1;
            buffers[count] = self.create_buffer(context, VASliceParameterBufferType, &sp)?;
            count += 1;
            buffers[count] = self.create_buffer(context, VASliceDataBufferType, frame)?;
            count += 1;
            unsafe {
                self.display.check(
                    (api.vaBeginPicture)(dpy, context, surface),
                    "vaBeginPicture",
                )?;
                let status =
                    (api.vaRenderPicture)(dpy, context, buffers.as_mut_ptr(), count as c_int);
                // vaEndPicture must follow vaBeginPicture even after a failed render.
                let end = (api.vaEndPicture)(dpy, context);
                self.display.check(status, "vaRenderPicture")?;
                self.display.check(end, "vaEndPicture")?;
            }
            Ok(())
        })();
        unsafe {
            for &b in &buffers[..count] {
                (self.api().vaDestroyBuffer)(self.dpy(), b);
            }
        }
        result
    }

    /// Decode one (non-superframe) frame whose header parsed as `hdr`.
    fn decode_frame(
        &mut self,
        frame: &[u8],
        hdr: &Vp9FrameHeader,
        pts_secs: f64,
        out: &mut Vec<Decoded>,
    ) -> Result<()> {
        self.ensure_session(hdr)?;
        if !self.pool.has_references(hdr) {
            log::warn!(
                "VP9 frame references missing or incompatible slots {:?}; waiting for a key frame",
                hdr.ref_frame_idx
            );
            self.need_keyframe = true;
            return Ok(());
        }
        let surface = {
            let session = self
                .session
                .as_ref()
                .ok_or_else(|| hw_err("no VA session for picture"))?;
            let pool = &self.pool;
            self.zc
                .pick_free(&session.surfaces, |s| pool.contains_surface(s))
                .ok_or_else(|| hw_err("no free VA surface for the VP9 frame"))?
        };
        self.submit(frame, hdr, surface)?;
        let slot = Vp9RefSlot {
            width: hdr.width,
            height: hdr.height,
            bit_depth: hdr.color.bit_depth,
            subsampling_x: hdr.color.subsampling_x,
            subsampling_y: hdr.color.subsampling_y,
            color_space: hdr.color.color_space,
            color_range: hdr.color.color_range,
            surface,
        };
        self.pool.refresh(hdr.refresh_frame_flags, slot);
        if hdr.is_keyframe() {
            self.need_keyframe = false;
        }
        // Every frame is submitted even before the seek floor: besides the
        // reference slots, the driver keeps the previous frame's motion
        // vectors, segmentation map and probability contexts, so dropping
        // even a `refresh_frame_flags == 0` frame corrupts what follows.
        if hdr.show_frame && !below_seek_floor(self.seek_floor, pts_secs) {
            let pic = OutPicture::of_slot(&slot, pts_secs, &self.track_signal);
            out.push(self.emit(pic)?);
        }
        Ok(())
    }

    fn decode_packet(&mut self, packet: &Packet) -> Result<Vec<Decoded>> {
        let mut out = Vec::new();
        for frame in split_vp9_superframe(&packet.data) {
            let hdr = match self.parser.parse(frame, &self.pool) {
                Ok(h) => h,
                Err(e) => {
                    if self.need_keyframe {
                        log::debug!("skipping VP9 frame before a key frame: {e}");
                    } else {
                        log::warn!("dropping corrupt VP9 frame: {e}");
                    }
                    continue;
                }
            };
            if hdr.show_existing_frame {
                if self.need_keyframe {
                    continue;
                }
                match self.pool.get(hdr.frame_to_show_map_idx as usize).copied() {
                    Some(_) if below_seek_floor(self.seek_floor, packet.pts_secs) => {}
                    Some(slot) => {
                        let pic = OutPicture::of_slot(&slot, packet.pts_secs, &self.track_signal);
                        out.push(self.emit(pic)?)
                    }
                    None => log::warn!(
                        "VP9 show_existing_frame of empty slot {}",
                        hdr.frame_to_show_map_idx
                    ),
                }
                continue;
            }
            if self.need_keyframe && !hdr.is_keyframe() {
                continue;
            }
            self.decode_frame(frame, &hdr, packet.pts_secs, &mut out)?;
        }
        Ok(out)
    }

    /// Output `pic` as a DMA-BUF (during `decode_dmabuf`) or a CPU copy.
    fn emit(&mut self, pic: OutPicture) -> Result<Decoded> {
        if self.zc.active {
            let info = ExportInfo {
                display_width: pic.width,
                display_height: pic.height,
                pts_secs: pic.pts_secs,
                format: pic.format(),
                color: pic.color,
                crop_origin: (0, 0),
                chroma_location: crate::ChromaLocation::default(),
            };
            return Ok(Decoded::DmaBuf(self.zc.export(
                &self.display,
                pic.surface,
                info,
            )?));
        }
        self.read_frame(&pic).map(Decoded::Frame)
    }

    /// Sync `pic`'s surface and copy it out as an NV12 / P010 frame,
    /// timing the readback paths on the session's first frames (see
    /// [`ReadbackTrial`]).
    fn read_frame(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        unsafe {
            let status = (self.api().vaSyncSurface)(self.dpy(), pic.surface);
            self.display.check(status, "vaSyncSurface")?;
        }
        let trial = self.trial.next();
        let path = trial.unwrap_or(self.readback);
        let fourcc = pic.fourcc();
        if path == Readback::GetImage && trial.is_some() {
            // Creating the image is a one-time setup cost, not the path's.
            if let Err(e) = self.ensure_image(fourcc) {
                log::info!("vaCreateImage failed ({e}), keeping vaDeriveImage");
                self.trial.stop();
                self.readback = Readback::Derive;
                return self.read_derived_or_copied(pic);
            }
        }
        let started = Instant::now();
        let frame = match path {
            Readback::Derive => match self.derive_frame(pic) {
                Some(frame) => frame,
                None => {
                    self.trial.stop();
                    self.readback = Readback::GetImage;
                    return self.get_image_frame(pic);
                }
            },
            Readback::GetImage => match self.get_image_frame(pic) {
                Ok(frame) => frame,
                Err(e) if self.derive_works && !self.forced_copy => {
                    log::info!("vaGetImage failed ({e}), keeping vaDeriveImage");
                    self.trial.stop();
                    self.readback = Readback::Derive;
                    return self.read_derived_or_copied(pic);
                }
                Err(e) => return Err(e),
            },
        };
        let took = started.elapsed();
        self.readback = path;
        if let Some(keep) = self.trial.record(path, took) {
            let (derive, get_image) = self.trial.medians();
            log::info!(
                "VA VP9 readback: vaDeriveImage {:.2} ms, vaGetImage {:.2} ms per frame: keeping {}",
                derive.as_secs_f64() * 1e3,
                get_image.as_secs_f64() * 1e3,
                readback_name(keep)
            );
            self.readback = keep;
        }
        Ok(frame)
    }

    fn read_derived_or_copied(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        if let Some(frame) = self.derive_frame(pic) {
            return Ok(frame);
        }
        self.readback = Readback::GetImage;
        self.get_image_frame(pic)
    }

    fn derive_frame(&mut self, pic: &OutPicture) -> Option<VideoFrame> {
        let fourcc = pic.fourcc();
        let dpy = self.dpy();
        let mut image = VAImage::default();
        let status = unsafe { (self.api().vaDeriveImage)(dpy, pic.surface, &mut image) };
        if status != VA_STATUS_SUCCESS {
            log::info!("vaDeriveImage unsupported (VAStatus {status:#x}), using vaGetImage");
            return None;
        }
        let frame = if image.format.fourcc == fourcc {
            match self.copy_image(&image, pic) {
                Ok(frame) => Some(frame),
                Err(e) => {
                    log::info!("vaDeriveImage readback failed ({e}), using vaGetImage");
                    None
                }
            }
        } else {
            log::info!(
                "vaDeriveImage gave fourcc {:#x} (wanted {fourcc:#x}), using vaGetImage",
                image.format.fourcc
            );
            None
        };
        unsafe {
            (self.api().vaDestroyImage)(dpy, image.image_id);
        }
        self.derive_works |= frame.is_some();
        frame
    }

    fn ensure_image(&mut self, fourcc: u32) -> Result<VAImage> {
        if let Some(img) = self.image.filter(|img| img.format.fourcc == fourcc) {
            return Ok(img);
        }
        let (w, h) = self
            .session
            .as_ref()
            .map(|s| (s.width, s.height))
            .ok_or_else(|| hw_err("no VA session"))?;
        let dpy = self.dpy();
        if let Some(old) = self.image.take() {
            unsafe {
                (self.api().vaDestroyImage)(dpy, old.image_id);
            }
        }
        let bpp = if fourcc == VA_FOURCC_P010 { 24 } else { 12 };
        let mut format = self.display.image_format(fourcc, bpp);
        let mut image = VAImage::default();
        unsafe {
            let status =
                (self.api().vaCreateImage)(dpy, &mut format, w as c_int, h as c_int, &mut image);
            self.display.check(status, "vaCreateImage")?;
        }
        self.image = Some(image);
        Ok(image)
    }

    fn get_image_frame(&mut self, pic: &OutPicture) -> Result<VideoFrame> {
        let image = self.ensure_image(pic.fourcc())?;
        if pic.width > u32::from(image.width) || pic.height > u32::from(image.height) {
            return Err(hw_err(format!(
                "VP9 picture {}x{} exceeds the {}x{} readback image",
                pic.width, pic.height, image.width, image.height
            )));
        }
        unsafe {
            let status = (self.api().vaGetImage)(
                self.dpy(),
                pic.surface,
                0,
                0,
                image.width as c_uint,
                image.height as c_uint,
                image.image_id,
            );
            self.display.check(status, "vaGetImage")?;
        }
        self.copy_image(&image, pic)
    }

    fn copy_image(&self, image: &VAImage, pic: &OutPicture) -> Result<VideoFrame> {
        if image.num_planes < 2 {
            return Err(hw_err(format!(
                "{:#x} image has {} planes",
                image.format.fourcc, image.num_planes
            )));
        }
        let bps = if pic.bit_depth > 8 { 2 } else { 1 };
        let (w, h) = (pic.width as usize, pic.height as usize);
        let (yp, uvp) = (image.pitches[0] as usize, image.pitches[1] as usize);
        let (yo, uvo) = (image.offsets[0] as usize, image.offsets[1] as usize);
        let y_row = w * bps;
        let uv_row = w.div_ceil(2) * 2 * bps;
        let uv_h = h.div_ceil(2);
        let size = image.data_size as usize;
        let y_end = yo + (h - 1) * yp + y_row;
        let uv_end = uvo + (uv_h - 1) * uvp + uv_row;
        if y_row > yp || uv_row > uvp || y_end > size || uv_end > size {
            return Err(hw_err(format!(
                "VA image layout too small: pitches {yp}/{uvp}, offsets {yo}/{uvo}, size {size} for {w}x{h}"
            )));
        }
        let api = self.api();
        let dpy = self.dpy();
        let mut ptr: *mut c_void = std::ptr::null_mut();
        unsafe {
            self.display
                .check((api.vaMapBuffer)(dpy, image.buf, &mut ptr), "vaMapBuffer")?;
        }
        if ptr.is_null() {
            unsafe {
                (api.vaUnmapBuffer)(dpy, image.buf);
            }
            return Err(hw_err("vaMapBuffer returned a null pointer"));
        }
        // SAFETY: the driver mapped `data_size` bytes at `ptr` until unmap;
        // every row read below was bounds-checked against data_size.
        let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, size) };
        let y_plane = copy_plane(&data[yo..], yp, h, y_row);
        let uv_plane = copy_plane(&data[uvo..], uvp, uv_h, uv_row);
        unsafe {
            (api.vaUnmapBuffer)(dpy, image.buf);
        }
        Ok(zerocopy::video_frame(
            pic.width,
            pic.height,
            pic.pts_secs,
            pic.format(),
            &pic.color,
            y_plane,
            y_row as u32,
            uv_plane,
            uv_row as u32,
        ))
    }

    /// Whether frames are read back with `vaDeriveImage` (false once the
    /// driver forced the `vaCreateImage` + `vaGetImage` copy path).
    pub fn uses_derive_image(&self) -> bool {
        self.readback == Readback::Derive
    }

    /// Always read back through `vaGetImage`, in this and later sessions
    /// (test hook for the fallback).
    #[cfg(test)]
    pub(crate) fn force_get_image(&mut self) {
        self.forced_copy = true;
        self.trial.stop();
        self.readback = Readback::GetImage;
    }

    /// The VA profile in use, once the first key frame configured a session.
    pub fn active_profile(&self) -> Option<String> {
        self.session.as_ref().map(|s| profile_name(s.profile))
    }

    /// Output pixel format of the active session (NV12 or P010).
    pub fn output_format(&self) -> Option<PixelFormat> {
        self.session.as_ref().map(|s| {
            if s.fourcc == VA_FOURCC_P010 {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            }
        })
    }
}

impl VideoDecoder for VaapiVp9Decoder {
    fn name(&self) -> &str {
        &self.name
    }

    /// Decode one packet: a VP9 frame or a superframe of several.
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.zc.active = false;
        self.decode_packet(packet).map(zerocopy::into_frames)
    }

    /// VP9 outputs every shown frame at once: nothing is held back.
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.need_keyframe = true;
        Ok(Vec::new())
    }

    fn reset(&mut self) -> Result<()> {
        self.parser.reset();
        self.pool.clear();
        self.need_keyframe = true;
        self.seek_floor = None;
        Ok(())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs;
    }

    fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.zc.support == ExportSupport::Unsupported {
            return Ok(None);
        }
        self.zc.active = true;
        let out = self.decode_packet(packet);
        self.zc.active = false;
        out.map(|o| Some(zerocopy::into_dmabufs(o)))
    }

    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if self.zc.support == ExportSupport::Unsupported {
            return Ok(None);
        }
        self.flush()?;
        Ok(Some(Vec::new()))
    }
}

impl Drop for VaapiVp9Decoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

#[cfg(test)]
mod tests {
    use super::below_seek_floor;

    #[test]
    fn seek_floor_skips_only_pictures_well_before_it() {
        assert!(!below_seek_floor(None, 0.0));
        assert!(below_seek_floor(Some(10.0), 5.0));
        assert!(below_seek_floor(Some(10.0), 9.8));
        // Within the slack the picture is still shown.
        assert!(!below_seek_floor(Some(10.0), 9.9));
        assert!(!below_seek_floor(Some(10.0), 10.0));
        assert!(!below_seek_floor(Some(10.0), 12.0));
    }
}
