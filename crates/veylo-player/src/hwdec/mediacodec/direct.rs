//! Direct-to-display output of the MediaCodec decoder: the codec is
//! configured with the display's window (handed over by the host's
//! [`DisplaySurface`]) and decodes into the vendor's own buffers, which the
//! display composes as a hardware overlay. Nothing is copied or drawn here:
//! every picture leaves as a [`ZeroCopyFrame`] whose `dmabuf.direct` holds a
//! [`DirectLease`] on its output buffer. The host's frame pump presents it
//! with [`DirectLease::present_at`] (`AMediaCodec_releaseOutputBufferAtTime`
//! at its due time); dropping a lease releases the buffer unrendered.
//!
//! Policy, lease generations and release times are in
//! [`crate::hwdec::direct_output`] (host-tested); this file is the FFI and
//! the decoder's side. At most [`direct_output::MAX_DIRECT_LEASES`] buffers
//! are lent out by ordinary decodes (a codec rendering into a window has
//! only a few spare ones). A flush or a closed codec moves the lease
//! generation on first, so a stale lease never releases an index the codec
//! reuses; [`Codec`]'s drop closes the leases before the codec goes and
//! hands the window back after it.

use std::ffi::{c_void, CString};
use std::sync::{Arc, Mutex, OnceLock};

use super::{
    candidate_names, guess_color_space, hwdec, operating_rate, surface_out, surface_refused_for,
    system_property, visible_rect, AMediaCodec, AMediaCodecBufferInfo, Api, Codec,
    MediaCodecDecoder, OperatingRateRefused, Out, AMEDIA_OK, API_ALLOW_FRAME_DROP,
    BUFFER_FLAG_CODEC_CONFIG, BUFFER_FLAG_END_OF_STREAM, CATALOG, COLOR_FORMAT_SURFACE,
};
use crate::hwdec::direct_output::{
    self as policy, Decision, DirectInputs, DisplaySurface, LeaseBook, TakenWindow, VideoOutputPref,
};
use crate::{
    ColorRange, ColorSpace, DmaBufExport, PixelFormat, PlayerError, Result, TransferFunction,
    ZeroCopyFrame,
};

/// `AMediaCodec_releaseOutputBufferAtTime` (API 21).
type ReleaseAtFn = unsafe extern "C" fn(*mut AMediaCodec, usize, i64) -> i32;

fn release_at_fn() -> Option<ReleaseAtFn> {
    static F: OnceLock<Option<ReleaseAtFn>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: the system library MediaCodec already loaded; the symbol
        // is cast to its `<media/NdkMediaCodec.h>` signature. The library
        // stays loaded for the process (the decoder's own handle keeps it).
        unsafe {
            let lib = libloading::Library::new("libmediandk.so").ok()?;
            let f = *lib
                .get::<ReleaseAtFn>(b"AMediaCodec_releaseOutputBufferAtTime\0")
                .ok()?;
            std::mem::forget(lib);
            Some(f)
        }
    })
}

/// Codecs (per picture-size class) whose direct output failed: they are
/// not asked again in this process.
static DIRECT_REFUSALS: Mutex<surface_out::Refusals> = Mutex::new(surface_out::Refusals::new());

fn direct_refused_for(codec: &str, uhd: bool) -> bool {
    DIRECT_REFUSALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refused(codec, uhd)
}

fn refuse_direct(codec: &str, uhd: bool) {
    let news = DIRECT_REFUSALS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .refuse(codec, uhd);
    if news {
        log::info!("mediacodec: {codec} gets no direct output from now on");
    }
}

// ---------------------------------------------------------------------------
// Leases
// ---------------------------------------------------------------------------

struct Inner {
    book: LeaseBook,
    /// Null once the codec closed.
    codec: *mut AMediaCodec,
}

/// What a direct codec and its leases share.
pub(super) struct DirectShared {
    inner: Mutex<Inner>,
    api: &'static Api,
    release_at: ReleaseAtFn,
}

// SAFETY: the codec pointer is only used under `inner`'s lock, while the
// book says the codec is open (closed under the same lock before the codec
// is deleted); AMediaCodec's release calls are safe from any thread.
unsafe impl Send for DirectShared {}
unsafe impl Sync for DirectShared {}

impl DirectShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn issue(&self) -> u64 {
        self.lock().book.issue()
    }

    fn outstanding(&self) -> usize {
        self.lock().book.outstanding()
    }

    /// Hands back the buffer `index` of a lease of `generation`: rendered
    /// at `at_ns`, or not at all. `false` for a stale lease or a refusal.
    fn give_back(&self, generation: u64, index: usize, at_ns: Option<i64>) -> bool {
        let mut inner = self.lock();
        if !inner.book.give_back(generation, at_ns.is_some()) {
            return false;
        }
        let codec = inner.codec;
        // SAFETY: the book said the codec is open (it closes under this
        // lock before the codec is deleted) and the index was lent out in
        // the current generation, so it is dequeued and not released yet.
        let status = unsafe {
            match at_ns {
                Some(t) => (self.release_at)(codec, index, t),
                None => (self.api.release_output)(codec, index, false),
            }
        };
        drop(inner);
        policy::note_release(at_ns.is_some() && status == AMEDIA_OK);
        status == AMEDIA_OK
    }

    /// Before `AMediaCodec_flush`: every lent buffer is the codec's again.
    pub(super) fn flushed(&self) {
        self.lock().book.flushed();
    }

    /// Before the codec is stopped and deleted.
    pub(super) fn closed(&self) {
        let mut inner = self.lock();
        inner.book.closed();
        inner.codec = std::ptr::null_mut();
    }
}

/// One decoded picture still in the codec's output buffer, to be shown on
/// the display (via [`Self::present_at`]) or dropped (released unrendered).
pub struct DirectLease {
    shared: Arc<DirectShared>,
    generation: u64,
    index: usize,
    pts_secs: f64,
    done: bool,
}

impl DirectLease {
    pub fn pts_secs(&self) -> f64 {
        self.pts_secs
    }

    /// Releases the picture to the display, to be shown at `at_ns` on
    /// `CLOCK_MONOTONIC`. `false` when it is stale (flushed, codec gone)
    /// or the codec refused.
    pub fn present_at(mut self, at_ns: i64) -> bool {
        self.done = true;
        self.shared
            .give_back(self.generation, self.index, Some(at_ns))
    }
}

impl Drop for DirectLease {
    fn drop(&mut self) {
        if !self.done {
            self.shared.give_back(self.generation, self.index, None);
        }
    }
}

impl std::fmt::Debug for DirectLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectLease")
            .field("generation", &self.generation)
            .field("index", &self.index)
            .field("pts_secs", &self.pts_secs)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

/// The display window while a codec renders into it; handed back on drop.
struct WindowGrant {
    provider: Arc<dyn DisplaySurface>,
    taken: TakenWindow,
}

impl Drop for WindowGrant {
    fn drop(&mut self) {
        policy::set_direct_active(false);
        self.provider.give_back(self.taken.token, self.taken.window);
    }
}

/// A codec's direct output: the leases' shared state and the window. Kept
/// in [`Codec`], whose drop closes the leases before the codec goes; the
/// window is handed back after (field drop).
pub(super) struct Binding {
    pub(super) shared: Arc<DirectShared>,
    grant: WindowGrant,
}

impl Binding {
    fn window_valid(&self) -> bool {
        self.grant.provider.valid(self.grant.taken.token)
    }
}

// ---------------------------------------------------------------------------
// The decoder's side
// ---------------------------------------------------------------------------

/// Per-stream state of direct output in [`MediaCodecDecoder`].
#[derive(Debug, Default)]
pub(super) struct DirectState {
    /// The stream's choice, made before its codec first opens.
    decision: Option<Decision>,
    /// Direct output failed for this stream.
    refused: bool,
    /// The host took its window back: packets are dropped until one is
    /// attached again, then the codec reopens at a keyframe.
    window_lost: bool,
}

/// The `debug.veylo.video_output` system property (`auto`, `gpu`,
/// `direct`) overrides the app's setting, for testing on a device.
fn effective_pref() -> VideoOutputPref {
    system_property("debug.veylo.video_output")
        .and_then(|v| VideoOutputPref::parse(&v))
        .filter(|p| *p != VideoOutputPref::Auto)
        .unwrap_or_else(policy::video_output_pref)
}

impl MediaCodecDecoder {
    fn direct_binding(&self) -> Option<&Binding> {
        self.codec.as_ref()?.direct.as_ref()
    }

    /// The codec renders into the display's window.
    pub(super) fn direct_active(&self) -> bool {
        self.direct_binding().is_some()
    }

    /// Direct output lends out as many buffers as it may: no more output is
    /// taken from the codec (`blocking` drains take it anyway, see
    /// [`policy::may_take_output`]).
    pub(super) fn direct_full(&self, blocking: bool) -> bool {
        self.direct_binding()
            .is_some_and(|b| !policy::may_take_output(b.shared.outstanding(), blocking))
    }

    /// The first decoder this stream would open (the platform's choice
    /// without a catalog).
    fn first_candidate(&self) -> Option<String> {
        let catalog = CATALOG.read().unwrap_or_else(|e| e.into_inner());
        let c = catalog.as_ref()?;
        candidate_names(
            &c.codecs,
            c.emulator,
            self.kind,
            self.ten_bit,
            self.track.width,
            self.track.height,
        )
        .into_iter()
        .next()
    }

    /// [`policy::decide`]'s inputs for this stream as things stand.
    fn direct_inputs(&self) -> DirectInputs {
        let first = self.first_candidate();
        let key = first.as_deref().unwrap_or(self.kind.mime());
        let transfer = self.track.transfer.unwrap_or(TransferFunction::Sdr);
        let low_ram = system_property("ro.config.low_ram").is_some_and(|v| v.trim() == "true");
        DirectInputs {
            pref: effective_pref(),
            window_available: policy::display_surface().is_some_and(|p| p.available()),
            uhd: self.uhd,
            memory_limited: policy::this_device_memory_limited(low_ram),
            zero_copy_refused: self.surface_refused || surface_refused_for(key, self.uhd),
            gpu_import: super::android_image::gpu_import_allowed(),
            omx_decoder: first
                .as_deref()
                .is_some_and(|n| n.starts_with("OMX.") && !n.starts_with("OMX.google.")),
            dolby_vision_ipt: self.track.dolby_vision_profile == Some(5),
            dv_native: false,
            transfer,
            display_shows_transfer: policy::display_shows(transfer),
            system_tone_maps: false,
            gl_processing: policy::gl_processing_wanted(),
        }
    }

    /// Whether this stream renders straight into the display: decided once,
    /// before its codec first opens (a stream never switches into direct
    /// output mid-way, except to rescue a failed zero-copy start).
    pub(super) fn wants_direct(&mut self) -> bool {
        if self.direct.refused {
            return false;
        }
        if self.direct_active() || self.direct.window_lost {
            return true;
        }
        if let Some(d) = self.direct.decision {
            return d.direct;
        }
        if self.queued_any || self.codec.is_some() {
            return false;
        }
        let key = self
            .first_candidate()
            .unwrap_or_else(|| self.kind.mime().to_owned());
        let decision = if direct_refused_for(&key, self.uhd) {
            Decision {
                direct: false,
                reason: "direct output failed before on this decoder",
            }
        } else {
            policy::decide(&self.direct_inputs())
        };
        // Kept for the stream (without a window now: GPU output throughout).
        log::info!(
            "mediacodec: {} output ({})",
            if decision.direct {
                "direct-to-display"
            } else {
                "GPU"
            },
            decision.reason
        );
        self.direct.decision = Some(decision);
        decision.direct
    }

    /// Direct output failed (`e`) for this stream: GPU paths from now on.
    pub(super) fn direct_refused(&mut self, e: &PlayerError) {
        log::warn!("mediacodec: direct-to-display output refused: {e}");
        self.direct.refused = true;
        self.direct.window_lost = false;
        let key = self
            .first_candidate()
            .unwrap_or_else(|| self.kind.mime().to_owned());
        refuse_direct(&key, self.uhd);
    }

    /// Opens the first of `names` that takes the display's window.
    pub(super) fn open_direct_codec(&mut self, names: &[Option<String>]) -> Result<()> {
        let provider =
            policy::display_surface().ok_or_else(|| hwdec("no display window provider"))?;
        let release_at = release_at_fn()
            .ok_or_else(|| hwdec("AMediaCodec_releaseOutputBufferAtTime is missing"))?;
        let (dw, dh) = policy::display_size(self.track.width, self.track.height, self.track.sar);
        let taken = provider
            .take(dw, dh)
            .ok_or_else(|| hwdec("the display window was not handed over"))?;
        // Handed back on every way out unless a codec takes it.
        let grant = WindowGrant { provider, taken };
        let mime = self.kind.mime();
        let mut last = hwdec(format!("no MediaCodec decoder for {mime}"));
        for name in names {
            let name = name.as_deref();
            if direct_refused_for(name.unwrap_or(mime), self.uhd) {
                continue;
            }
            self.use_operating_rate = true;
            let mut opened = self.try_open_direct(name, grant.taken.window);
            if opened.as_ref().is_err_and(OperatingRateRefused::is) {
                self.use_operating_rate = false;
                opened = self.try_open_direct(name, grant.taken.window);
            }
            match opened {
                Ok(mut codec) => {
                    log::info!(
                        "mediacodec: {} decoding {} {}x{}{} straight to the display",
                        codec.name,
                        self.kind.label(),
                        self.track.width,
                        self.track.height,
                        if self.ten_bit { " (10-bit)" } else { "" }
                    );
                    let shared = Arc::new(DirectShared {
                        inner: Mutex::new(Inner {
                            book: LeaseBook::new(),
                            codec: codec.ptr,
                        }),
                        api: self.api,
                        release_at,
                    });
                    codec.direct = Some(Binding { shared, grant });
                    self.name = format!("mediacodec ({}, direct to display)", codec.name);
                    self.codec = Some(codec);
                    self.opened();
                    self.reader = None;
                    self.direct.window_lost = false;
                    policy::set_direct_active(true);
                    return Ok(());
                }
                Err(e) => {
                    log::debug!("mediacodec: {e}");
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// Create, configure (with `window`) and start one codec.
    fn try_open_direct(&self, name: Option<&str>, window: *mut c_void) -> Result<Codec> {
        let api = self.api;
        let ptr = match name {
            Some(n) => {
                let cname = CString::new(n).map_err(|_| hwdec("codec name contains NUL"))?;
                // SAFETY: valid NUL-terminated name.
                unsafe { (api.create_by_name)(cname.as_ptr()) }
            }
            // SAFETY: valid NUL-terminated MIME type.
            None => unsafe { (api.create_by_type)(self.kind.mime_c().as_ptr()) },
        };
        if ptr.is_null() {
            return Err(hwdec(format!(
                "cannot create {}",
                name.unwrap_or(self.kind.mime())
            )));
        }
        let codec = Codec {
            api,
            ptr,
            name: name.unwrap_or(self.kind.mime()).to_owned(),
            direct: None,
        };
        let format = self.input_format(COLOR_FORMAT_SURFACE)?;
        if super::device_api_level() >= API_ALLOW_FRAME_DROP {
            // The display may drop a picture it had no refresh for, like
            // any video player's Surface (the image reader's must not).
            format.set_i32(c"allow-frame-drop", 1);
        }
        // HDR10: the mastering display and content light levels go with the
        // buffers to the display (the colour keys are set already).
        if self.track.transfer == Some(TransferFunction::Pq) {
            let meta = self.sei_hdr.merge_fallback(&self.track.hdr_metadata);
            if let Some(info) = policy::hdr_static_info(&meta) {
                format.set_buffer(c"hdr-static-info", &info);
            }
        }
        // SAFETY: live codec and format; the display window, which the
        // grant keeps referenced while the codec lives; no crypto; decoder.
        let status =
            unsafe { (api.configure)(codec.ptr, format.ptr, window, std::ptr::null_mut(), 0) };
        drop(format);
        if status != AMEDIA_OK
            && self.use_operating_rate
            && operating_rate(self.track.width, self.track.height, self.track.fps).is_some()
        {
            return Err(OperatingRateRefused.into_error(&codec.name, COLOR_FORMAT_SURFACE, status));
        }
        if status != AMEDIA_OK {
            return Err(hwdec(format!(
                "{} refused the display window: status {status}",
                codec.name
            )));
        }
        // SAFETY: configured codec.
        let status = unsafe { (api.start)(codec.ptr) };
        if status != AMEDIA_OK {
            return Err(hwdec(format!(
                "{} did not start: status {status}",
                codec.name
            )));
        }
        Ok(codec)
    }

    /// Direct output: lends the output buffer `idx` out as a picture, or
    /// releases it unrendered when it is none to show (codec config, empty
    /// end of stream, before the seek or replay floor).
    pub(super) fn direct_output(
        &mut self,
        codec: *mut AMediaCodec,
        idx: usize,
        info: &AMediaCodecBufferInfo,
    ) -> Option<Out> {
        let pts = info.presentation_time_us as f64 / 1_000_000.0;
        let mut picture = info.flags & BUFFER_FLAG_CODEC_CONFIG == 0
            && !(info.size <= 0 && info.flags & BUFFER_FLAG_END_OF_STREAM != 0)
            && !self.seek_floor.is_some_and(|f| pts < f - 0.001);
        if picture {
            if let Some(floor) = self.replay_floor {
                if pts < floor - 0.001 {
                    picture = false;
                } else {
                    self.replay_floor = None;
                }
            }
        }
        let shared = self.direct_binding().map(|b| Arc::clone(&b.shared));
        let Some(shared) = shared.filter(|_| picture) else {
            // SAFETY: `idx` was just dequeued from `codec` and is released once.
            unsafe { (self.api.release_output)(codec, idx, false) };
            return None;
        };
        let (width, height) = match &self.layout {
            Some(l) if l.width > 0 && l.height > 0 => (l.width, l.height),
            _ => (self.track.width, self.track.height),
        };
        let (vis_w, vis_h) = match &self.layout {
            Some(l) => visible_rect(l, self.track.width, self.track.height)
                .map(|v| (v.width as u32, v.height as u32))
                .unwrap_or((width, height)),
            None => (width, height),
        };
        let mut color = self
            .signal
            .or(&self.track_signal)
            .resolve(guess_color_space(vis_h));
        color.hdr_metadata = self.sei_hdr.merge_fallback(&self.track.hdr_metadata);
        if self.track.dolby_vision_profile == Some(5) {
            color.color_space = ColorSpace::DolbyVisionIpt;
            color.transfer = TransferFunction::Pq;
            color.color_range = ColorRange::Full;
        }
        let (format, fourcc) = if self.ten_bit {
            (PixelFormat::P010, crate::hwdec::DRM_FORMAT_P010)
        } else {
            (PixelFormat::Nv12, crate::hwdec::DRM_FORMAT_NV12)
        };
        let generation = shared.issue();
        let lease = DirectLease {
            shared,
            generation,
            index: idx,
            pts_secs: pts,
            done: false,
        };
        if !self.logged_buffer {
            self.logged_buffer = true;
            log::info!(
                "mediacodec: direct pictures {width}x{height} (visible {vis_w}x{vis_h}), {}-bit",
                if self.ten_bit { 10 } else { 8 }
            );
        }
        self.pictures_shown = true;
        Some(Out::Gpu(ZeroCopyFrame {
            dmabuf: DmaBufExport {
                width,
                height,
                fourcc,
                modifier: 0,
                planes: Vec::new(),
                hardware_buffer: None,
                direct: Some(lease),
            },
            display_width: vis_w,
            display_height: vis_h,
            pts_secs: pts,
            format,
            color_space: color.color_space,
            transfer: color.transfer,
            color_range: color.color_range,
            hdr_metadata: color.hdr_metadata,
            sar: color.sar,
            rotation_deg: color.rotation_deg,
            surface_lease: None,
            crop_origin: (0, 0),
            chroma_location: crate::ChromaLocation::default(),
            deinterlace: None,
        }))
    }

    /// Checks that a direct codec's window is still there. When the host
    /// took it back (the Surface went away), the codec closes at once and
    /// the stream waits for a window again; `true` while there is none
    /// (the caller drops the packet; the codec reopens at a keyframe).
    pub(super) fn direct_window_gone(&mut self) -> bool {
        if self.direct_binding().is_some_and(|b| !b.window_valid()) {
            log::info!("mediacodec: the display window went away; direct output waits for it");
            // Leases close, the codec goes, the window is handed back.
            self.codec = None;
            self.ready.clear();
            self.clear_surface_output();
            self.free_input = None;
            self.input_stall.clear();
            self.need_keyframe = true;
            self.resend_csd = true;
            self.direct.window_lost = true;
        }
        if !self.direct.window_lost {
            return false;
        }
        if policy::display_surface().is_some_and(|p| p.available()) {
            // The codec reopens on this packet (waiting for a keyframe).
            self.direct.window_lost = false;
            return false;
        }
        true
    }

    /// Zero-copy output failed before its first picture: when the stream
    /// may go direct instead ([`policy::decide`] with the refusal known),
    /// reopens it so and decodes `replay` again (pictures before the replay
    /// floor are not shown). `Ok(false)`: not tried, or direct failed too
    /// (the caller goes on to system memory with the same `replay`, handed
    /// back).
    pub(super) fn rescue_into_direct(
        &mut self,
        replay: &mut Vec<crate::Packet>,
        frames: &mut Vec<Out>,
    ) -> Result<bool> {
        if self.direct.refused || self.direct_active() || self.csd.is_none() {
            return Ok(false);
        }
        let inputs = DirectInputs {
            zero_copy_refused: true,
            ..self.direct_inputs()
        };
        let decision = policy::decide(&inputs);
        if !decision.direct {
            return Ok(false);
        }
        log::info!(
            "mediacodec: trying direct-to-display output instead ({})",
            decision.reason
        );
        // The zero-copy codec goes before its reader.
        self.codec = None;
        self.reader = None;
        self.clear_surface_output();
        self.free_input = None;
        self.input_stall.clear();
        self.need_keyframe = true;
        self.resend_csd = true;
        self.surface_mode = true;
        self.direct.decision = Some(decision);
        if let Err(e) = self.open_codec() {
            self.direct_refused(&e);
            return Ok(false);
        }
        if !self.direct_active() {
            // open_codec fell back past direct output.
            return Ok(false);
        }
        let packets = std::mem::take(replay);
        if !packets.is_empty() {
            let pts: Vec<f64> = packets.iter().map(|p| p.pts_secs).collect();
            self.replay_floor = surface_out::replay_floor(&pts, super::REPLAY_SHOWN);
            log::info!(
                "mediacodec: decoding {} packets again for the display",
                packets.len()
            );
            let _blocking = super::BlockingInput::new();
            for packet in &packets {
                self.decode_into(packet, frames)?;
            }
        }
        Ok(true)
    }

    /// Direct output failed before its first picture: the codec (by name)
    /// is not asked for direct output again at this size. `true` when it
    /// was direct output that failed.
    pub(super) fn note_direct_failure(&mut self) -> bool {
        if !self.direct_active() {
            return false;
        }
        let key = self.codec_key().to_owned();
        self.direct.refused = true;
        refuse_direct(&key, self.uhd);
        true
    }
}
