//! HEVC software decoding through libde265 (`libde265.so.0`), loaded at
//! run time. Signatures follow `libde265/de265.h` (1.0.x).
//!
//! Packets are fed NAL by NAL with `de265_push_NAL` (parameter sets from
//! the `hvcC` record first), with the packet PTS in microseconds as the
//! `de265_PTS`; pictures come out in display order carrying it back.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

use libloading::Library;

use super::{
    below_seek_floor, decoder_threads, library_error, load_library, make_frame, pack, packet_nals,
    planar_from_raw, pts_to_us, resolve_color, symbol, us_to_pts, Chroma, SignalLog,
};
use crate::bitstream::hevc::{self, HvccConfig};
use crate::bitstream::{self, AuScan, ColorSignal, NalCodec, PreRollGate};
use crate::{HdrMetadata, Packet, PlayerError, Result, VideoDecoder, VideoFrame, VideoTrackInfo};

type Ctx = c_void;
type Image = c_void;

const DE265_OK: c_int = 0;
const DE265_ERROR_IMAGE_BUFFER_FULL: c_int = 9;
const DE265_ERROR_WAITING_FOR_INPUT_DATA: c_int = 13;
/// Codes from here up are warnings; decoding goes on.
const DE265_FIRST_WARNING: c_int = 1000;

const HEVC_NAL_SPS: u8 = 33;
const HEVC_NAL_PREFIX_SEI: u8 = 39;
const HEVC_NAL_SUFFIX_SEI: u8 = 40;

struct Api {
    _lib: Library,
    new_decoder: unsafe extern "C" fn() -> *mut Ctx,
    start_worker_threads: unsafe extern "C" fn(*mut Ctx, c_int) -> c_int,
    free_decoder: unsafe extern "C" fn(*mut Ctx) -> c_int,
    push_nal: unsafe extern "C" fn(*mut Ctx, *const c_void, c_int, i64, *mut c_void) -> c_int,
    flush_data: unsafe extern "C" fn(*mut Ctx) -> c_int,
    decode: unsafe extern "C" fn(*mut Ctx, *mut c_int) -> c_int,
    reset: unsafe extern "C" fn(*mut Ctx),
    peek_next_picture: unsafe extern "C" fn(*mut Ctx) -> *const Image,
    release_next_picture: unsafe extern "C" fn(*mut Ctx),
    get_image_width: unsafe extern "C" fn(*const Image, c_int) -> c_int,
    get_image_height: unsafe extern "C" fn(*const Image, c_int) -> c_int,
    get_chroma_format: unsafe extern "C" fn(*const Image) -> c_int,
    get_bits_per_pixel: unsafe extern "C" fn(*const Image, c_int) -> c_int,
    get_image_plane: unsafe extern "C" fn(*const Image, c_int, *mut c_int) -> *const u8,
    get_image_pts: unsafe extern "C" fn(*const Image) -> i64,
    get_error_text: unsafe extern "C" fn(c_int) -> *const c_char,
}

/// Library file names to try, best first.
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &["libde265.so.0", "libde265.so"];
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &["libde265.0.dylib", "libde265.dylib"];
#[cfg(windows)]
const LIBRARIES: &[&str] = &["libde265.dll", "libde265-0.dll"];

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let lib = load_library(LIBRARIES)?;
        // SAFETY: the types match the prototypes in de265.h.
        unsafe {
            Ok(Self {
                new_decoder: symbol(&lib, "de265_new_decoder")?,
                start_worker_threads: symbol(&lib, "de265_start_worker_threads")?,
                free_decoder: symbol(&lib, "de265_free_decoder")?,
                push_nal: symbol(&lib, "de265_push_NAL")?,
                flush_data: symbol(&lib, "de265_flush_data")?,
                decode: symbol(&lib, "de265_decode")?,
                reset: symbol(&lib, "de265_reset")?,
                peek_next_picture: symbol(&lib, "de265_peek_next_picture")?,
                release_next_picture: symbol(&lib, "de265_release_next_picture")?,
                get_image_width: symbol(&lib, "de265_get_image_width")?,
                get_image_height: symbol(&lib, "de265_get_image_height")?,
                get_chroma_format: symbol(&lib, "de265_get_chroma_format")?,
                get_bits_per_pixel: symbol(&lib, "de265_get_bits_per_pixel")?,
                get_image_plane: symbol(&lib, "de265_get_image_plane")?,
                get_image_pts: symbol(&lib, "de265_get_image_PTS")?,
                get_error_text: symbol(&lib, "de265_get_error_text")?,
                _lib: lib,
            })
        }
    }

    fn error_text(&self, err: c_int) -> String {
        // SAFETY: returns a static string for any code.
        let p = unsafe { (self.get_error_text)(err) };
        if p.is_null() {
            return format!("libde265 error {err}");
        }
        // SAFETY: NUL-terminated static string.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| library_error("libde265", e))
}

/// True when libde265 loads with every function this backend uses.
pub(super) fn available() -> bool {
    api().is_ok()
}

/// HEVC decoder on libde265.
pub struct De265Decoder {
    api: &'static Api,
    ctx: *mut Ctx,
    track: VideoTrackInfo,
    nal_length_size: u8,
    /// VPS / SPS / PPS (and SEI) units of the `hvcC` record, pushed before
    /// the first packet and again after every reset.
    config_nals: Vec<Vec<u8>>,
    config_pending: bool,
    /// Colour description of the latest SPS.
    signal: ColorSignal,
    /// Static HDR metadata of the latest SEI messages.
    sei_hdr: HdrMetadata,
    /// [`Self::signal`] and [`Self::sei_hdr`] at each packet pushed.
    signals: SignalLog,
    /// True once static CTA-861.3 `content_light_level_info` provided `max_cll`.
    has_static_max_cll: bool,
    seek_floor: Option<f64>,
    /// `de265_flush_data` was called: the next reset recreates the context.
    flushed: bool,
    /// Which access units a seek pre-roll may leave undecoded.
    pre_roll: PreRollGate,
    /// A key frame went in since open / the last reset.
    keyframe_seen: bool,
    /// Access units dropped undecoded before the current seek floor.
    pub(super) skipped_decodes: u32,
}

// SAFETY: the context is only touched through `&mut self`; libde265's own
// worker threads synchronise internally.
unsafe impl Send for De265Decoder {}

impl De265Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let api = api()?;
        let (nal_length_size, config_nals) = if track.extra_data.is_empty() {
            let n = track.nal_length_size;
            (
                if (1..=4).contains(&n) && n != 3 { n } else { 0 },
                Vec::new(),
            )
        } else {
            let cfg = HvccConfig::parse(&track.extra_data)?;
            let mut nals = cfg.parameter_sets();
            nals.extend(
                cfg.arrays
                    .iter()
                    .filter(|a| {
                        matches!(a.nal_unit_type, HEVC_NAL_PREFIX_SEI | HEVC_NAL_SUFFIX_SEI)
                    })
                    .flat_map(|a| a.nalus.iter().cloned()),
            );
            (cfg.nal_length_size, nals)
        };
        let mut dec = Self {
            api,
            ctx: std::ptr::null_mut(),
            track: track.clone(),
            nal_length_size,
            config_nals,
            config_pending: true,
            signal: ColorSignal::default(),
            sei_hdr: HdrMetadata::default(),
            signals: SignalLog::default(),
            has_static_max_cll: false,
            seek_floor: None,
            flushed: false,
            pre_roll: PreRollGate::new(NalCodec::Hevc),
            keyframe_seen: false,
            skipped_decodes: 0,
        };
        dec.pre_roll
            .observe_config(dec.config_nals.iter().map(Vec::as_slice));
        dec.ctx = dec.create_context()?;
        Ok(dec)
    }

    fn create_context(&self) -> Result<*mut Ctx> {
        // SAFETY: plain constructor.
        let ctx = unsafe { (self.api.new_decoder)() };
        if ctx.is_null() {
            return Err(PlayerError::HwDec("de265_new_decoder failed".into()));
        }
        // SAFETY: valid context.
        let err = unsafe { (self.api.start_worker_threads)(ctx, decoder_threads() as c_int) };
        if err != DE265_OK && err < DE265_FIRST_WARNING {
            log::warn!(
                "libde265: no worker threads ({}), decoding single-threaded",
                self.api.error_text(err)
            );
        }
        Ok(ctx)
    }

    /// Track colour and HDR state from parameter sets and SEI.
    fn inspect_nal(&mut self, nal: &[u8]) {
        let Some(&first) = nal.first() else { return };
        match (first >> 1) & 0x3f {
            HEVC_NAL_SPS => {
                if let Ok(parsed) = hevc::ParsedNal::new(nal) {
                    if let Ok(sps) = hevc::Sps::parse(&parsed.rbsp) {
                        self.signal = sps.color_signal();
                    }
                }
            }
            HEVC_NAL_PREFIX_SEI | HEVC_NAL_SUFFIX_SEI => {
                if let Some(hdr) = hevc::sei_hdr_metadata(nal) {
                    if hdr.max_cll.is_some() {
                        self.has_static_max_cll = true;
                    }
                    self.sei_hdr = hdr.merge_fallback(&self.sei_hdr);
                }
                if !self.has_static_max_cll {
                    if let Some(crate::bitstream::DynamicHdrMetadata::Hdr10Plus(hdr10p)) =
                        hevc::sei_dynamic_hdr_metadata(nal)
                    {
                        if let Some(peak) = hdr10p.peak_nits() {
                            self.sei_hdr.max_cll = Some(peak.round().clamp(1.0, 10_000.0) as u32);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn current_signal(&self) -> ColorSignal {
        ColorSignal {
            hdr_metadata: self.sei_hdr,
            ..self.signal
        }
    }

    fn push(&mut self, nal: &[u8], pts_us: i64) -> Result<()> {
        if nal.len() < 2 {
            return Ok(());
        }
        self.inspect_nal(nal);
        // SAFETY: `nal` outlives the call; libde265 copies it.
        let err = unsafe {
            (self.api.push_nal)(
                self.ctx,
                nal.as_ptr().cast(),
                nal.len() as c_int,
                pts_us,
                std::ptr::null_mut(),
            )
        };
        if err != DE265_OK && err < DE265_FIRST_WARNING {
            return Err(PlayerError::Bitstream(format!(
                "de265_push_NAL: {}",
                self.api.error_text(err)
            )));
        }
        Ok(())
    }

    fn push_config(&mut self, pts_us: i64) -> Result<()> {
        if !self.config_pending {
            return Ok(());
        }
        self.config_pending = false;
        let nals = self.config_nals.clone();
        for nal in &nals {
            self.push(nal, pts_us)?;
        }
        Ok(())
    }

    /// Run the decoder until it wants more input, collecting pictures.
    fn run(&mut self, out: &mut Vec<VideoFrame>) -> Result<()> {
        loop {
            let mut more: c_int = 0;
            // SAFETY: valid context and out-pointer.
            let err = unsafe { (self.api.decode)(self.ctx, &mut more) };
            let drained = self.drain(out)?;
            match err {
                DE265_ERROR_WAITING_FOR_INPUT_DATA => return Ok(()),
                DE265_ERROR_IMAGE_BUFFER_FULL if drained == 0 => {
                    return Err(PlayerError::Bitstream(
                        "libde265 picture buffer full with nothing to output".into(),
                    ))
                }
                DE265_ERROR_IMAGE_BUFFER_FULL => continue,
                DE265_OK => {}
                e if e >= DE265_FIRST_WARNING => {
                    log::debug!("libde265 warning: {}", self.api.error_text(e));
                }
                e => {
                    log::warn!("libde265: {}", self.api.error_text(e));
                }
            }
            if more == 0 {
                return Ok(());
            }
        }
    }

    /// Take every picture in the output queue; returns how many were taken.
    fn drain(&mut self, out: &mut Vec<VideoFrame>) -> Result<usize> {
        let mut n = 0;
        loop {
            // SAFETY: valid context.
            let img = unsafe { (self.api.peek_next_picture)(self.ctx) };
            if img.is_null() {
                return Ok(n);
            }
            n += 1;
            let frame = self.convert(img);
            // SAFETY: the picture is not used after this.
            unsafe { (self.api.release_next_picture)(self.ctx) };
            if let Some(frame) = frame? {
                out.push(frame);
            }
        }
    }

    fn convert(&mut self, img: *const Image) -> Result<Option<VideoFrame>> {
        let api = self.api;
        // SAFETY: `img` is the live head of the output queue.
        unsafe {
            let pts_us = (api.get_image_pts)(img);
            let pts = us_to_pts(pts_us);
            if below_seek_floor(self.seek_floor, pts) {
                return Ok(None);
            }
            let width = (api.get_image_width)(img, 0).max(0) as usize;
            let height = (api.get_image_height)(img, 0).max(0) as usize;
            let bit_depth = (api.get_bits_per_pixel)(img, 0).clamp(8, 16) as u32;
            let chroma = match (api.get_chroma_format)(img) {
                0 => Chroma::Mono,
                1 => Chroma::I420,
                2 => Chroma::I422,
                _ => Chroma::I444,
            };
            let mut ptrs = [std::ptr::null(); 3];
            let mut strides = [0isize; 3];
            let planes = if chroma == Chroma::Mono { 1 } else { 3 };
            for c in 0..planes {
                let mut stride: c_int = 0;
                ptrs[c] = (api.get_image_plane)(img, c as c_int, &mut stride);
                strides[c] = stride as isize;
            }
            // Chroma deeper than luma is not expected; pack at luma depth.
            let planar = planar_from_raw(width, height, bit_depth, chroma, ptrs, strides)?;
            let packed = pack(&planar);
            let signal = self.signals.take(pts_us).unwrap_or(self.current_signal());
            let color = resolve_color(&signal, &self.track, height as u32);
            Ok(Some(make_frame(
                packed,
                width as u32,
                height as u32,
                pts,
                color,
            )))
        }
    }

    fn destroy(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: valid context, freed once.
            unsafe { (self.api.free_decoder)(self.ctx) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

impl Drop for De265Decoder {
    fn drop(&mut self) {
        self.destroy();
    }
}

impl VideoDecoder for De265Decoder {
    fn name(&self) -> &str {
        "sw-hevc (libde265)"
    }

    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        if self.flushed {
            self.reset()?;
        }
        let pts_us = pts_to_us(packet.pts_secs);
        let nals = match packet_nals(&packet.data, self.nal_length_size) {
            Ok(nals) => nals,
            Err(e) => {
                self.push_config(pts_us)?;
                return Err(e);
            }
        };
        // `push` ignores units shorter than two bytes.
        let mut scan = AuScan::default();
        for nal in nals.iter().filter(|n| n.len() >= 2) {
            self.pre_roll.scan(&mut scan, nal);
        }
        if self.keyframe_seen
            && !self.config_pending
            && bitstream::seek_skips_decode(self.seek_floor, packet.pts_secs)
            && self.pre_roll.disposable(&scan)
        {
            self.skipped_decodes += 1;
            // Not decoded, but its SEI still updates the HDR metadata.
            for nal in nals.iter().filter(|n| n.len() >= 2) {
                self.inspect_nal(nal);
            }
            return Ok(Vec::new());
        }
        self.keyframe_seen |= packet.is_keyframe;
        self.push_config(pts_us)?;
        for nal in nals {
            self.push(nal, pts_us)?;
        }
        self.signals.note(pts_us, self.current_signal());
        // No de265_push_end_of_frame: it flushes the reorder buffer, which
        // would hand out B-pictures in decode order. A picture completes
        // when the next one starts (or at flush).
        let mut out = Vec::new();
        self.run(&mut out)?;
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        let mut out = Vec::new();
        if self.flushed {
            return Ok(out);
        }
        // SAFETY: valid context.
        let err = unsafe { (self.api.flush_data)(self.ctx) };
        if err != DE265_OK && err < DE265_FIRST_WARNING {
            log::warn!("de265_flush_data: {}", self.api.error_text(err));
        }
        self.flushed = true;
        self.run(&mut out)?;
        self.drain(&mut out)?;
        Ok(out)
    }

    fn reset(&mut self) -> Result<()> {
        if self.flushed {
            // End of stream was signalled; start over with a fresh context.
            self.destroy();
            self.ctx = self.create_context()?;
            self.flushed = false;
        } else {
            // SAFETY: valid context.
            unsafe { (self.api.reset)(self.ctx) };
        }
        self.config_pending = true;
        self.signals.clear();
        self.seek_floor = None;
        self.keyframe_seen = false;
        Ok(())
    }

    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
        if self.skipped_decodes > 0 {
            log::debug!(
                "libde265: {} access units before the seek floor not decoded",
                self.skipped_decodes
            );
        }
        self.skipped_decodes = 0;
    }
}
