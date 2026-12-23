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
use std::time::{Duration, Instant};

use super::{
    candidate_names, guess_color_space, hwdec, operating_rate, surface_out, surface_refused_for,
    system_property, visible_rect, AMediaCodec, AMediaCodecBufferInfo, Api, Codec,
    MediaCodecDecoder, OperatingRateRefused, Out, AMEDIA_OK, API_ALLOW_FRAME_DROP,
    BUFFER_FLAG_CODEC_CONFIG, BUFFER_FLAG_END_OF_STREAM, CATALOG, COLOR_FORMAT_SURFACE,
};
use crate::bitstream::dovi_rpu::SingleLayer;
use crate::hwdec::direct_output::{
    self as policy, Decision, DirectFailure, DirectInputs, DirectSignal, DisplaySurface, DvTarget,
    LeaseBook, TakenWindow, VideoOutputPref,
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
    /// The keyframe the codec opens at carries Dolby Vision metadata.
    pub(super) rpu: bool,
    /// The codec takes one layer of a stream that has two.
    pub(super) single_layer: Option<SingleLayer>,
    /// The host took its window back: packets are turned away until one is
    /// attached again, then the codec reopens at a keyframe.
    window_lost: bool,
    /// The window went away while a codec was being opened on it.
    window_died: bool,
    /// When the codec was opened again after failing in mid-stream.
    reopens: Vec<Instant>,
    /// [`policy::policy_epoch`] when `decision` was made.
    epoch: u64,
    /// The last attempt failed for want of a window, not of a decoder.
    no_window: bool,
    /// The last attempt failed on the Dolby Vision decoder only (the
    /// stream's own decoder is not to blame).
    dv_failed: bool,
}

/// The `debug.veylo.video_output` system property (`auto`, `gpu`,
/// `direct`) overrides the app's setting, for testing on a device.
fn effective_pref() -> VideoOutputPref {
    system_property("debug.veylo.video_output")
        .and_then(|v| VideoOutputPref::parse(&v))
        .filter(|p| *p != VideoOutputPref::Auto)
        .unwrap_or_else(policy::video_output_pref)
}

/// How soon a packet turned away for want of a window is offered again.
const WINDOW_RETRY: Duration = Duration::from_millis(150);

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

    /// The stream's transfer as far as it is known before a codec opened:
    /// what the parameter sets signal, else what the container says (HDR
    /// wins where they disagree, as in the engine's own merge). A container
    /// that says nothing about colour must not make an HDR stream count as
    /// SDR when its output is chosen.
    fn stream_transfer(&self) -> TransferFunction {
        let hdr = |t: &TransferFunction| *t != TransferFunction::Sdr;
        let signalled = self.csd.as_ref().and_then(|c| c.transfer);
        signalled
            .filter(hdr)
            .or(self.track.transfer.filter(hdr))
            .or(signalled)
            .or(self.track.transfer)
            .unwrap_or(TransferFunction::Sdr)
    }

    /// The `video/dolby-vision` decoder for this stream when it is Dolby
    /// Vision with an HEVC base, the display shows Dolby Vision ("HDR
    /// output" on) and a decoder takes its profile at its level that has
    /// not failed before.
    pub(super) fn dv_target(&self) -> Option<DvTarget> {
        if self.kind != super::Kind::Hevc {
            return None;
        }
        let profile = self.track.dolby_vision_profile?;
        if !policy::display_formats().is_some_and(|f| f.dolby_vision) {
            return None;
        }
        let level = policy::dv_level_for(self.track.width, self.track.height, self.track.fps);
        let decoders: Vec<_> = policy::dolby_vision_decoders()
            .into_iter()
            .filter(|d| !direct_refused_for(&d.name, self.uhd))
            .collect();
        policy::dv_target(&decoders, profile, level).filter(|t| !t.single_layer || self.direct.rpu)
    }

    /// [`policy::decide`]'s inputs for this stream as things stand.
    fn direct_inputs(&self) -> DirectInputs {
        let first = self.first_candidate();
        let key = first.as_deref().unwrap_or(self.kind.mime());
        let transfer = self.stream_transfer();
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
            dv_native: self.dv_target().is_some(),
            transfer,
            display_shows_transfer: policy::display_shows(transfer),
            system_tone_maps: false,
            gl_processing: policy::gl_processing_wanted(),
            rotated: !self.track.rotation_deg.is_multiple_of(360),
        }
    }

    /// [`policy::decide`] for this stream now, or the refusal of its
    /// decoder remembered from earlier in the process.
    fn decide_now(&self) -> Decision {
        let key = self
            .first_candidate()
            .unwrap_or_else(|| self.kind.mime().to_owned());
        if direct_refused_for(&key, self.uhd) {
            Decision {
                direct: false,
                reason: "direct output failed before on this decoder",
            }
        } else {
            policy::decide(&self.direct_inputs())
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
        let decision = self.decide_now();
        // Kept for the stream (without a window now: GPU output until the
        // host says things changed, see `direct_redecide`).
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
        self.direct.epoch = policy::policy_epoch();
        policy::note_decision(decision);
        decision.direct
    }

    /// A seek (the codec is about to be flushed): when the host said that
    /// what [`policy::decide`] looks at changed since this stream chose
    /// its output ([`policy::policy_changed`]: the display's HDR formats,
    /// the picture settings, the preference), the stream chooses again. A
    /// different answer closes the codec; it reopens for the other output
    /// with the first packet after the seek, which starts at a keyframe.
    pub(super) fn direct_redecide(&mut self) {
        let epoch = policy::policy_epoch();
        let Some(old) = self.direct.decision else {
            return;
        };
        if self.direct.epoch == epoch {
            return;
        }
        self.direct.epoch = epoch;
        if self.direct.refused {
            return;
        }
        let new = self.decide_now();
        if new.direct == old.direct {
            return;
        }
        log::info!(
            "mediacodec: switching to {} output ({})",
            if new.direct {
                "direct-to-display"
            } else {
                "GPU"
            },
            new.reason
        );
        // Leases close, the codec goes (before the reader it may render
        // into), a taken window is handed back.
        self.codec = None;
        self.reader = None;
        self.direct.window_lost = false;
        self.direct.decision = Some(new);
        policy::note_decision(new);
    }

    /// Direct output failed (`e`) for this stream: GPU paths from now on.
    /// A decoder that refused the window is not asked again in this
    /// process; a window that was not there to take says nothing about the
    /// decoder.
    pub(super) fn direct_refused(&mut self, e: &PlayerError) {
        log::warn!("mediacodec: direct-to-display output refused: {e}");
        self.direct.refused = true;
        self.direct.window_lost = false;
        if std::mem::take(&mut self.direct.no_window) {
            policy::note_direct_lost("the display window was not handed over");
            return;
        }
        if std::mem::take(&mut self.direct.dv_failed) {
            policy::note_direct_lost("the Dolby Vision decoder failed");
            return;
        }
        policy::note_direct_lost("the decoder refused the display window");
        if self.pictures_shown {
            // It took the window before: this stream's trouble only.
            return;
        }
        let key = self
            .first_candidate()
            .unwrap_or_else(|| self.kind.mime().to_owned());
        refuse_direct(&key, self.uhd);
    }

    /// Opens the first of `names` that takes the display's window.
    pub(super) fn open_direct_codec(&mut self, names: &[Option<String>]) -> Result<()> {
        // Set while the failure is the window's, not a decoder's.
        self.direct.no_window = true;
        let provider =
            policy::display_surface().ok_or_else(|| hwdec("no display window provider"))?;
        let release_at = release_at_fn()
            .ok_or_else(|| hwdec("AMediaCodec_releaseOutputBufferAtTime is missing"))?;
        let (dw, dh) = policy::display_size(self.track.width, self.track.height, self.track.sar);
        let taken = provider
            .take(dw, dh)
            .ok_or_else(|| hwdec("the display window was not handed over"))?;
        self.direct.no_window = false;
        // Handed back on every way out unless a codec takes it.
        let grant = WindowGrant { provider, taken };
        let mime = self.kind.mime();
        let mut last = hwdec(format!("no MediaCodec decoder for {mime}"));
        // Dolby Vision first, where the device decodes and shows it; then
        // the stream's own decoder, unless Dolby Vision was the reason to
        // go direct and the base layer alone would be wrong (Profile 5) or
        // tone-mapped anyway (the display does not show its transfer).
        let dv = self.dv_target();
        let mut attempts: Vec<(Option<&str>, Option<&DvTarget>)> = Vec::new();
        if let Some(t) = &dv {
            attempts.push((Some(t.name.as_str()), Some(t)));
        }
        attempts.extend(names.iter().map(|n| (n.as_deref(), None)));
        let mut dv_failed = false;
        for (name, target) in attempts {
            if target.is_none() && dv_failed {
                let again = self.decide_now();
                if !again.direct {
                    // The GPU paths take the stream (the IPT shader for
                    // Profile 5); the HEVC decoder is not to blame.
                    self.direct.dv_failed = true;
                    self.direct.decision = Some(again);
                    return Err(last);
                }
                dv_failed = false;
            }
            if target.is_none() && direct_refused_for(name.unwrap_or(mime), self.uhd) {
                continue;
            }
            self.use_operating_rate = true;
            let mut opened = self.try_open_direct(name, grant.taken.window, target);
            if opened.as_ref().is_err_and(OperatingRateRefused::is) {
                self.use_operating_rate = false;
                opened = self.try_open_direct(name, grant.taken.window, target);
            }
            match opened {
                Ok(mut codec) => {
                    log::info!(
                        "mediacodec: {} decoding {}{} {}x{}{} straight to the display",
                        codec.name,
                        if target.is_some() {
                            "Dolby Vision "
                        } else {
                            ""
                        },
                        self.kind.label(),
                        self.track.width,
                        self.track.height,
                        if self.ten_bit { " (10-bit)" } else { "" }
                    );
                    policy::set_direct_signal(if target.is_some() {
                        DirectSignal::DolbyVision
                    } else {
                        DirectSignal::for_transfer(
                            self.stream_transfer(),
                            self.hdr10_plus,
                            policy::display_formats(),
                        )
                    });
                    let shared = Arc::new(DirectShared {
                        inner: Mutex::new(Inner {
                            book: LeaseBook::new(),
                            codec: codec.ptr,
                        }),
                        api: self.api,
                        release_at,
                    });
                    codec.direct = Some(Binding { shared, grant });
                    self.direct.single_layer = target
                        .is_some_and(|t| t.single_layer)
                        .then(SingleLayer::default);
                    self.name = format!("mediacodec ({}, direct to display)", codec.name);
                    self.codec = Some(codec);
                    self.opened();
                    self.reader = None;
                    self.direct.window_lost = false;
                    policy::set_direct_active(true);
                    return Ok(());
                }
                Err(e) => {
                    if !grant.provider.valid(grant.taken.token) {
                        // Home was pressed while the codec opened: no fault
                        // of the decoder's.
                        self.direct.window_died = true;
                        return Err(e);
                    }
                    if let Some(t) = target {
                        // Not asked again in this process (`dv_target`).
                        log::warn!("mediacodec: Dolby Vision decoder refused: {e}");
                        refuse_direct(&t.name, self.uhd);
                        dv_failed = true;
                    } else {
                        log::debug!("mediacodec: {e}");
                    }
                    last = e;
                }
            }
        }
        if dv_failed {
            // Dolby Vision was all there was to try.
            self.direct.dv_failed = true;
        }
        Err(last)
    }

    /// Create, configure (with `window`) and start one codec; a Dolby
    /// Vision `dv` target is opened as `video/dolby-vision` with its
    /// profile and level (the stream's HEVC parameter sets are its
    /// configuration, and every NAL unit, the RPU's too, is fed as it is).
    fn try_open_direct(
        &self,
        name: Option<&str>,
        window: *mut c_void,
        dv: Option<&DvTarget>,
    ) -> Result<Codec> {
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
        if let Some(t) = dv {
            format.set_str(c"mime", c"video/dolby-vision");
            format.set_i32(c"profile", t.profile_code);
            format.set_i32(c"level", t.level_code);
        }
        if super::device_api_level() >= API_ALLOW_FRAME_DROP {
            // The display may drop a picture it had no refresh for, like
            // any video player's Surface (the image reader's must not).
            format.set_i32(c"allow-frame-drop", 1);
        }
        // HDR10: the mastering display and content light levels go with the
        // buffers to the display (the colour keys are set already).
        if self.stream_transfer() == TransferFunction::Pq {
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
            dovi: None,
        }))
    }

    /// Closes the direct codec: its leases close and the window is handed
    /// back. The next one opens with the next packet and starts at a
    /// keyframe.
    fn close_direct_codec(&mut self) {
        self.codec = None;
        self.ready.clear();
        self.clear_surface_output();
        self.free_input = None;
        self.input_stall.clear();
        self.need_keyframe = true;
        self.resend_csd = true;
        self.surface_errors = 0;
    }

    /// Whether opening the codec just failed because its window went away:
    /// the stream then waits for the window ([`Self::direct_window_gone`]).
    pub(super) fn window_died_while_opening(&mut self) -> bool {
        if !std::mem::take(&mut self.direct.window_died) {
            return false;
        }
        log::info!("mediacodec: the display window went away while the decoder opened");
        self.direct.window_lost = true;
        true
    }

    /// Direct output is on and has failed: the codec is opened again when
    /// it worked before and did not fail too often lately
    /// ([`policy::after_direct_failure`]). `false`: the caller leaves
    /// direct output.
    pub(super) fn reopen_direct(&mut self, reason: &str) -> bool {
        if !self.direct_active() {
            return false;
        }
        let now = Instant::now();
        self.direct
            .reopens
            .retain(|&at| now.saturating_duration_since(at) < policy::REOPEN_WINDOW);
        let next = policy::after_direct_failure(self.pictures_shown, self.direct.reopens.len());
        if next != DirectFailure::Reopen {
            return false;
        }
        log::warn!("mediacodec: direct output failed ({reason}); opening the decoder again");
        self.direct.reopens.push(now);
        self.close_direct_codec();
        true
    }

    /// The codec now open replaced one that failed in mid-stream, and is
    /// still to prove itself.
    pub(super) fn direct_reopened(&self) -> bool {
        self.direct_active() && !self.direct.reopens.is_empty()
    }

    /// Direct output waits for a window: how soon to ask again.
    pub(super) fn window_retry(&self) -> Option<Duration> {
        self.direct.window_lost.then_some(WINDOW_RETRY)
    }

    /// Checks that a direct codec's window is still there. When the host
    /// took it back (the Surface went away), the codec closes at once and
    /// the stream waits for a window again; `true` while there is none
    /// (the caller turns the packet away, so nothing is read on for a
    /// screen nobody sees; the codec reopens at a keyframe).
    pub(super) fn direct_window_gone(&mut self) -> bool {
        if self.direct_binding().is_some_and(|b| !b.window_valid()) {
            log::info!("mediacodec: the display window went away; direct output waits for it");
            self.close_direct_codec();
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
        self.direct.epoch = policy::policy_epoch();
        policy::note_decision(decision);
        if let Err(e) = self.open_codec() {
            // A window that went away meanwhile is not the decoder's fault.
            self.direct.no_window |= self.direct.window_lost;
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

    /// Direct output failed for this stream. Before its first picture the
    /// codec (by name) is not asked for direct output again at this size.
    /// `true` when it was direct output that failed.
    pub(super) fn note_direct_failure(&mut self) -> bool {
        if !self.direct_active() {
            return false;
        }
        let key = self.codec_key().to_owned();
        self.direct.refused = true;
        if self.pictures_shown {
            policy::note_direct_lost("direct output kept failing");
        } else {
            policy::note_direct_lost("direct output gave no picture");
            refuse_direct(&key, self.uhd);
        }
        true
    }
}
