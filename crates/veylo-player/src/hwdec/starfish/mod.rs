//! LG televisions (webOS): the picture and the sound go to the system's own
//! media pipeline ("Starfish", `libplayerAPIs`), which decodes the video and
//! shows it on a layer under the interface's window, HDR10, HLG and Dolby
//! Vision included. Decoded pictures never come back.
//!
//! * [`StarfishDecoder`] takes the place of a hardware decoder: it hands the
//!   compressed pictures over well ahead of their time and gives the engine
//!   an empty [`ZeroCopyFrame`] per picture ([`on_tv_layer`]), so its queue,
//!   buffering and statistics work as everywhere else. The host draws
//!   nothing for such a frame.
//! * The sound goes along on the same pipeline (`audio::starfish`), which
//!   keeps the two together: Dolby Digital (Plus, Atmos) as it is in the
//!   file, for the television or its soundbar to decode, everything else
//!   (DTS and TrueHD, which LG's own decoders do not take, included) as
//!   Veylo's own mix in PCM. The master clock follows [`AudioFeeder::lead`].
//!
//! The pipeline's times are the media's own ([`timeline::Timeline`]), so
//! picture and sound need not know of each other.

mod api;
pub mod payload;
pub mod timeline;

use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use self::api::Fed;
use self::payload::{LoadParams, Sound};
use self::timeline::{Reorder, Timeline};
use crate::bitstream::dovi_rpu::{self, SingleLayer};
use crate::bitstream::{self, hevc::HvccConfig, AvccConfig};
use crate::hwdec::direct_output::{self as policy, DirectSignal};
use crate::{
    ColorRange, ColorSpace, DmaBufExport, HdrMetadata, Packet, PixelFormat, PlayerError, Result,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo, ZeroCopyFrame,
};

/// `DmaBufExport::fourcc` of a picture that is on the television's own layer.
const TV_LAYER: u32 = 0;
/// How far ahead of its time a picture is handed over.
const LEAD_SECS: f64 = 1.2;
/// The least silence that brings a paused pipeline up: little enough to be
/// followed by the sound without a gap ([`timeline::audio_place`]).
const PRIME_SECS: f64 = 0.03;
/// A longer hole between two packets of sound is filled with silence.
const GAP_SECS: f64 = 0.04;
/// A stream loads this long at most before it counts as refused.
const LOAD_LIMIT: Duration = Duration::from_secs(10);
/// A pipeline that plays says where it is far more often than this.
const STUCK_LIMIT: Duration = Duration::from_secs(4);
/// A step between two reports of the position this far off the time that went
/// by (seconds) is an uneven one: more than a picture of a film.
const UNEVEN_SECS: f64 = 0.055;
/// The steps are summed up in the log this often: about once a minute.
const PACE_STEPS: u32 = 300;
/// How soon a stream whose pipeline is gone is asked about again.
const LOST_RETRY: Duration = Duration::from_millis(250);
/// The longest the position is carried on between two reports of the pipeline.
const CARRY_LIMIT: f64 = 0.5;

/// The picture is on the television's layer: there is nothing to draw.
pub fn on_tv_layer(frame: &ZeroCopyFrame) -> bool {
    frame.dmabuf.fourcc == TV_LAYER
}

/// What the app gives the pipeline: its own id and the window for the picture.
#[derive(Debug, Clone)]
pub struct Host {
    pub app_id: String,
    pub window_id: String,
}

static HOST: Mutex<Option<Host>> = Mutex::new(None);
/// The pipeline of the newest decoder.
static ACTIVE: Mutex<Weak<Shared>> = Mutex::new(Weak::new());
/// Counts loads, so the host notices a new picture.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// The one output that may feed sound (0: there is none), and the last number
/// given out.
static FEEDER: AtomicU64 = AtomicU64::new(0);
static FEEDERS: AtomicU64 = AtomicU64::new(0);
/// The sound that output gives.
static SOUND: Mutex<Sound> = Mutex::new(Sound::Pcm);

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_host(host: Host) {
    *guard(&HOST) = Some(host);
}

fn active() -> Option<Arc<Shared>> {
    guard(&ACTIVE).upgrade()
}

/// What the television shows now, for the host's window over it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Showing {
    /// The picture in square pixels.
    pub width: u32,
    pub height: u32,
    /// A picture is on the layer (it plays, or is held paused).
    pub visible: bool,
    /// The television took its decoder back (another app, the screen going
    /// off): the stream shows again after a seek to where it is.
    pub lost: bool,
    pub generation: u64,
}

pub fn showing() -> Option<Showing> {
    let shared = active()?;
    let mut inner = guard(&shared.inner);
    if inner.retired {
        return None;
    }
    let visible = inner.settle();
    // A pipeline that refused the stream, never came up with what it was
    // given or stopped with pictures left starts over where playback is.
    let still = if visible {
        inner.position();
        inner.playing
            && inner.video_end > inner.reported + 0.5
            && inner.reported_at.elapsed() > STUCK_LIMIT
    } else {
        inner.player.is_some() && inner.fed_at.elapsed() > LOAD_LIMIT
    };
    if still && !shared.events.lost.swap(true, Ordering::AcqRel) {
        log::warn!("starfish: no movement at {:.3} s", inner.reported);
    }
    let failed = shared.events.failed.load(Ordering::Acquire);
    Some(Showing {
        width: inner.picture.0,
        height: inner.picture.1,
        visible,
        lost: failed || shared.events.lost.load(Ordering::Acquire),
        generation: GENERATION.load(Ordering::Relaxed),
    })
}

/// The app leaves the screen: the television wants its decoder back.
pub fn release_for_background() {
    if let Some(shared) = active() {
        shared.events.lost.store(true, Ordering::Release);
        guard(&shared.inner).close();
    }
}

/// What the library reports, from its own threads.
#[derive(Default)]
struct Events {
    failed: AtomicBool,
    lost: AtomicBool,
    /// The pipeline's position (its own seconds) and when it said so, about
    /// five times a second.
    time: Mutex<Option<(f64, Instant)>>,
    pace: Mutex<Pace>,
}

/// How evenly the pictures follow each other, as far as the position tells.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Pace {
    steps: u32,
    uneven: u32,
}

impl Pace {
    /// `moved` seconds of the position in `took` seconds. A longer or missing
    /// step is a pause or a wait for data, not a picture out of turn.
    fn note(&mut self, moved: f64, took: f64) {
        if moved > 0.0 && (0.1..0.3).contains(&took) {
            self.steps += 1;
            self.uneven += u32::from((moved - took).abs() > UNEVEN_SECS);
        }
    }

    /// For the log, once there is something to tell.
    fn sum_up(&mut self) {
        if self.steps > 0 {
            log::info!("starfish: {} of {} steps uneven", self.uneven, self.steps);
        }
        *self = Self::default();
    }
}

struct Inner {
    /// Goes before `events` does: its callbacks use them.
    player: Option<api::Player>,
    events: Arc<Events>,
    timeline: Timeline,
    playing: bool,
    /// The pipeline came up: it did so with its first pictures, not before.
    loaded: bool,
    /// It was told to pause last.
    held: bool,
    /// When it last took a picture, or began to load.
    fed_at: Instant,
    /// The square-pixel size of the picture.
    picture: (u32, u32),
    /// The sound the pipeline was loaded for.
    audio: Option<Sound>,
    /// The end of what was handed over, pipeline seconds.
    video_end: f64,
    /// Where the first picture since the last start is.
    video_first: Option<f64>,
    audio_next: Option<f64>,
    /// The position last reported, when, and whether it moved since playback
    /// (re)started.
    reported: f64,
    reported_at: Instant,
    moving: bool,
    /// The decoder is gone; a newer one may have taken its place.
    retired: bool,
}

impl Inner {
    fn close(&mut self) {
        // Stops the library's callbacks before anything else goes.
        self.player = None;
        guard(&self.events.pace).sum_up();
        self.loaded = false;
        self.held = false;
        self.moving = false;
    }

    /// Whether the pipeline is up. What it was told to do before that counts
    /// from then on.
    fn settle(&mut self) -> bool {
        if !self.loaded
            && self
                .player
                .as_ref()
                .is_some_and(api::Player::load_completed)
        {
            self.loaded = true;
            log::debug!("starfish: loaded, playing={}", self.playing);
            // Neither was told yet.
            self.held = self.playing;
            self.set_playing(self.playing);
        }
        self.loaded
    }

    /// Where the pipeline is, in its own seconds.
    fn position(&mut self) -> f64 {
        let start = self.base();
        if !self.settle() {
            return start;
        }
        let said = *guard(&self.events.time);
        let (raw, at) = said.unwrap_or((f64::NAN, Instant::now()));
        let end = self.video_end.max(self.audio_next.unwrap_or(start));
        // Before the first picture it may say anything.
        if !(raw >= start - 0.05 && raw <= end + 0.5) {
            return self.reported.clamp(start, end.max(start));
        }
        if at > self.reported_at {
            self.moving |= self.playing;
            self.reported = raw;
            self.reported_at = at;
        }
        let carried = if self.playing && self.moving {
            self.reported_at.elapsed().as_secs_f64().min(CARRY_LIMIT)
        } else {
            0.0
        };
        (self.reported + carried).clamp(start, end.max(start))
    }

    /// Silence on the pipeline's own clock; `None` when it takes none now,
    /// else where it ends.
    fn feed_silence(&mut self, from: f64, to: f64) -> Option<f64> {
        let sound = self.audio.unwrap_or_default();
        let player = self.player.as_mut()?;
        feed_silence(player, sound, from, to)
    }

    fn base(&self) -> f64 {
        self.timeline.start()
    }

    fn rebase(&mut self, timeline: Timeline) {
        self.timeline = timeline;
        *guard(&self.events.time) = None;
        let start = self.base();
        self.video_end = start;
        self.video_first = None;
        self.audio_next = None;
        self.reported = start;
        self.reported_at = Instant::now();
        self.moving = false;
    }

    fn set_playing(&mut self, on: bool) {
        if !on {
            // Held where it was, not where it is carried to later.
            let at = self.position();
            self.reported = at;
        }
        self.reported_at = Instant::now();
        self.moving = false;
        self.playing = on;
        // (Told twice to pause, it never says that it has.)
        let told = self.held != on;
        if let Some(player) = self.player.as_mut().filter(|_| self.loaded && !told) {
            let ok = if on { player.play() } else { player.pause() };
            self.held = !on;
            log::debug!("starfish: {} ok={ok}", if on { "play" } else { "pause" });
        }
    }
}

/// See [`Inner::feed_silence`].
fn feed_silence(player: &mut api::Player, sound: Sound, from: f64, to: f64) -> Option<f64> {
    let Some(frame) = sound.silence() else {
        let frames = ((to - from) * f64::from(payload::PCM_RATE)) as usize;
        let silence = vec![0_u8; frames * payload::PCM_CHANNELS * 2];
        let message = payload::feed(&silence, (from * 1e9) as i64, true);
        return (player.feed(&message) == Fed::Taken).then_some(to);
    };
    let mut at = from;
    // Whole frames: a gap shorter than half of one is none.
    while at + payload::SILENCE_SECS / 2.0 < to {
        if player.feed(&payload::feed(frame, (at * 1e9) as i64, true)) != Fed::Taken {
            break;
        }
        at += payload::SILENCE_SECS;
    }
    (at > from || to <= from).then_some(at)
}

struct Shared {
    inner: Mutex<Inner>,
    /// The library's callbacks point here.
    events: Arc<Events>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        guard(&self.inner).close();
    }
}

/// The callback that carries the position, in nanoseconds. (Asked for it, the
/// library answers 0.)
const EVENT_TIME: c_int = 0;

/// # Safety
/// `user` is the `Events` of the pipeline that is loaded; `text` is null or
/// NUL-terminated.
unsafe extern "C" fn on_event(kind: c_int, value: i64, text: *const c_char, user: *mut c_void) {
    let events = &*user.cast::<Events>();
    let text = api::text(text);
    note_event(events, kind, value, &text);
}

fn note_event(events: &Events, kind: c_int, value: i64, text: &str) {
    if kind == EVENT_TIME {
        let (at, now) = (value as f64 / 1e9, Instant::now());
        if let Some((last, then)) = guard(&events.time).replace((at, now)) {
            let mut pace = guard(&events.pace);
            pace.note(at - last, now.duration_since(then).as_secs_f64());
            if pace.steps >= PACE_STEPS {
                pace.sum_up();
            }
        }
        log::trace!("starfish: event 0 value={value}");
        return;
    }
    // Other numbers differ between versions of webOS: the texts tell.
    log::debug!(
        "starfish: event {kind} value={value} {}",
        text.chars().take(300).collect::<String>()
    );
    let said = |words: &str| text.contains(words);
    if said("policy action") || said("esource released") {
        events.lost.store(true, Ordering::Release);
    } else if said("errorCode") || said("Not Supported") || said("Resource Allocation Error") {
        events.failed.store(true, Ordering::Release);
    }
}

// ---------------------------------------------------------------------------
// The sound's side
// ---------------------------------------------------------------------------

/// The way in for the sound: one at a time, the newest wins.
pub(crate) struct AudioFeeder {
    shared: Mutex<Arc<Shared>>,
    token: u64,
}

/// What became of a run of sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioFed {
    Taken,
    Later,
    /// Another output took over.
    Gone,
}

impl Drop for AudioFeeder {
    fn drop(&mut self) {
        let last = FEEDER.compare_exchange(self.token, 0, Ordering::AcqRel, Ordering::Acquire);
        if last.is_ok() {
            // A pipeline with a silent track would wait for its sound.
            let shared = self.shared();
            let inner = guard(&shared.inner);
            if inner.player.is_some() && inner.audio.is_some() && !inner.retired {
                shared.events.lost.store(true, Ordering::Release);
            }
        }
    }
}

impl AudioFeeder {
    /// For the video decoder opened last; `None` without one. A pipeline
    /// already loaded without sound has to load again for it.
    pub(crate) fn open() -> Option<Self> {
        let shared = active()?;
        {
            let mut inner = guard(&shared.inner);
            if inner.retired {
                return None;
            }
            if inner.player.is_some() && inner.audio.is_none() {
                shared.events.lost.store(true, Ordering::Release);
            }
            inner.audio_next = None;
        }
        let token = FEEDERS.fetch_add(1, Ordering::AcqRel) + 1;
        FEEDER.store(token, Ordering::Release);
        Some(Self {
            shared: Mutex::new(shared),
            token,
        })
    }

    /// The pipeline to feed: the one it opened on, or its successor's.
    fn shared(&self) -> Arc<Shared> {
        let mut shared = guard(&self.shared);
        if guard(&shared.inner).retired {
            if let Some(next) = active() {
                *shared = next;
            }
        }
        Arc::clone(&shared)
    }

    /// Seconds of sound handed over and not heard yet.
    pub(crate) fn lead(&self) -> f64 {
        let shared = self.shared();
        let mut inner = guard(&shared.inner);
        let at = inner.position();
        inner.audio_next.map_or(0.0, |next| (next - at).max(0.0))
    }

    /// A seek: what comes next belongs elsewhere.
    pub(crate) fn restart(&self) {
        let shared = self.shared();
        guard(&shared.inner).audio_next = None;
    }

    /// While paused no sound comes, and a pipeline that is to come up (to show
    /// the picture playback stands at) waits for some: silence up to there.
    pub(crate) fn prime(&self) {
        if FEEDER.load(Ordering::Acquire) != self.token {
            return;
        }
        let shared = self.shared();
        let mut inner = guard(&shared.inner);
        if inner.player.is_none()
            || inner.audio.is_none()
            || inner.audio_next.is_some()
            || inner.settle()
        {
            return;
        }
        let Some(first) = inner.video_first else {
            return;
        };
        let end = inner.base().max(first + PRIME_SECS);
        let fed = inner.feed_silence(first, end);
        log::debug!("starfish: primed {first:.3} to {end:.3}: {fed:?}");
        if fed.is_some() {
            inner.audio_next = fed;
        }
    }

    /// What the sound comes as from now on: a pipeline loaded for another
    /// kind has to load again.
    pub(crate) fn set_sound(&self, sound: Sound) {
        if FEEDER.load(Ordering::Acquire) != self.token {
            return;
        }
        if std::mem::replace(&mut *guard(&SOUND), sound) == sound {
            return;
        }
        log::info!("audio output: {sound:?}");
        let shared = self.shared();
        let inner = guard(&shared.inner);
        if inner.player.is_some() && inner.audio.is_some_and(|a| a != sound) {
            shared.events.lost.store(true, Ordering::Release);
        }
    }

    /// One packet of the stream's own Dolby Digital, `secs` long, that belongs
    /// at `media` seconds; `None`: the stream has none left, silence follows.
    pub(crate) fn feed_packet(&self, packet: Option<(&[u8], f64, f64)>) -> AudioFed {
        if FEEDER.load(Ordering::Acquire) != self.token {
            return AudioFed::Gone;
        }
        if *guard(&SOUND) == Sound::Pcm {
            // Changed since this one was picked: no pipeline will take it.
            return AudioFed::Taken;
        }
        let shared = self.shared();
        let mut inner = guard(&shared.inner);
        if inner.player.is_none() || matches!(inner.audio, None | Some(Sound::Pcm)) {
            return AudioFed::Later;
        }
        let Some((data, media, secs)) = packet else {
            if let Some(next) = inner.audio_next {
                match inner.feed_silence(next, next + payload::SILENCE_SECS) {
                    Some(end) => inner.audio_next = Some(end),
                    None => return AudioFed::Later,
                }
            }
            return AudioFed::Taken;
        };
        let own = inner.timeline.pipe_secs(media);
        let Some(first) = inner.video_first else {
            return AudioFed::Later;
        };
        // The pipeline runs by its sound: it begins where the pictures do.
        let next = inner.audio_next.unwrap_or(first);
        if own + secs / 2.0 < next {
            // From before the start, or its place was filled already.
            log::trace!("starfish: sound {own:.3} left out, {next:.3} is next");
            return AudioFed::Taken;
        }
        if own - next > GAP_SECS {
            match inner.feed_silence(next, own) {
                Some(end) => inner.audio_next = Some(end),
                None => return AudioFed::Later,
            }
            if inner.audio_next.is_some_and(|end| end + GAP_SECS < own) {
                return AudioFed::Later;
            }
        }
        let place = timeline::audio_place(inner.audio_next, own.max(first));
        let message = payload::feed(data, (place * 1e9) as i64, true);
        let fed = inner
            .player
            .as_mut()
            .map_or(Fed::Refused, |p| p.feed(&message));
        log::trace!("starfish: sound {own:.3} at {place:.3}: {fed:?}");
        if fed != Fed::Taken {
            return AudioFed::Later;
        }
        inner.audio_next = Some(place + secs);
        AudioFed::Taken
    }

    /// `pcm` (16-bit stereo at [`payload::PCM_RATE`]) that belongs at `media`
    /// seconds of the stream (NaN: right after what came before).
    pub(crate) fn feed(&self, pcm: &[i16], media: f64) -> AudioFed {
        if FEEDER.load(Ordering::Acquire) != self.token {
            return AudioFed::Gone;
        }
        if *guard(&SOUND) != Sound::Pcm {
            // The track turned out to be Dolby Digital after this block was mixed: waiting for
            // a pipeline that takes it would be waiting for ever.
            return AudioFed::Taken;
        }
        let shared = self.shared();
        let mut inner = guard(&shared.inner);
        if inner.player.is_none() || inner.audio != Some(Sound::Pcm) {
            return AudioFed::Later;
        }
        let own = inner.timeline.pipe_secs(media);
        if inner.audio_next.is_none() && !own.is_finite() {
            // Silence before anything was heard has no place yet.
            return AudioFed::Taken;
        }
        if inner.audio_next.is_none() {
            // The pipeline runs by its sound: it waits for ever where the
            // pictures begin (at a keyframe, before the place sought) unless
            // the sound begins there too.
            let Some(first) = inner.video_first else {
                return AudioFed::Later;
            };
            if first < own {
                if inner.feed_silence(first, own).is_none() {
                    return AudioFed::Later;
                }
                inner.audio_next = Some(own);
            }
        }
        let place = timeline::audio_place(inner.audio_next, own);
        // Silence took the place of sound that came too late: what is left of
        // it goes on where it belongs, or it would stay late for good.
        let over = timeline::overlap(place, own, f64::from(payload::PCM_RATE));
        let Some(pcm) = pcm
            .get(over * payload::PCM_CHANNELS..)
            .filter(|p| !p.is_empty())
        else {
            return AudioFed::Taken;
        };
        // SAFETY: i16 has no padding; the library reads the bytes in place.
        let bytes = unsafe {
            std::slice::from_raw_parts(pcm.as_ptr().cast::<u8>(), std::mem::size_of_val(pcm))
        };
        let message = payload::feed(bytes, (place * 1e9) as i64, true);
        let fed = inner
            .player
            .as_mut()
            .map_or(Fed::Refused, |p| p.feed(&message));
        match fed {
            Fed::Taken => {
                let frames = pcm.len() / payload::PCM_CHANNELS;
                inner.audio_next = Some(place + frames as f64 / f64::from(payload::PCM_RATE));
                AudioFed::Taken
            }
            Fed::Later | Fed::Refused => AudioFed::Later,
        }
    }
}

// ---------------------------------------------------------------------------
// The decoder
// ---------------------------------------------------------------------------

/// The NAL-unit form of an H.264 / HEVC stream.
#[derive(Debug, Clone, Default)]
struct NalStream {
    hevc: bool,
    /// Length prefix size in the packets; 0 for Annex B.
    length_size: u8,
    /// The parameter sets in Annex B, sent before a keyframe without its own.
    parameter_sets: Vec<u8>,
    ten_bit: bool,
    /// The temporal layers an HEVC stream has.
    layers: u8,
    transfer: Option<TransferFunction>,
    /// The Dolby Vision units go along (else the HDR10 base layer alone).
    keep_dolby: bool,
}

const HEVC_VPS: u8 = 32;
const HEVC_SPS: u8 = 33;
const HEVC_PPS: u8 = 34;
/// Dolby Vision's metadata and enhancement-layer units.
const HEVC_DOLBY: [u8; 2] = [62, 63];

impl NalStream {
    fn of(track: &VideoTrackInfo) -> Result<Self> {
        let hevc = track.codec == VideoCodec::Hevc;
        let extra = &track.extra_data;
        let mut s = Self {
            hevc,
            length_size: match track.nal_length_size {
                n @ (1 | 2 | 4) => n,
                _ => 0,
            },
            ..Self::default()
        };
        if extra.is_empty() {
            return Ok(s);
        }
        if bitstream::looks_like_annexb(extra) {
            s.adopt_sets(&bitstream::split_annexb_nals(extra));
        } else if hevc {
            let cfg = HvccConfig::parse(extra)?;
            s.length_size = cfg.nal_length_size;
            let sets = cfg.parameter_sets();
            s.adopt_sets(&sets.iter().map(Vec::as_slice).collect::<Vec<_>>());
            s.ten_bit |= cfg.bit_depth_luma_minus8 > 0 || cfg.general_profile_idc == 2;
        } else {
            let cfg = AvccConfig::parse(extra)?;
            s.length_size = cfg.nal_length_size;
            let sets: Vec<&[u8]> = cfg.sps.iter().chain(&cfg.pps).map(Vec::as_slice).collect();
            s.adopt_sets(&sets);
            s.ten_bit |= matches!(cfg.profile_indication, 110 | 122 | 244);
        }
        Ok(s)
    }

    fn kind(&self, nal: &[u8]) -> u8 {
        nal.first()
            .map_or(0, |b| if self.hevc { (b >> 1) & 0x3f } else { b & 0x1f })
    }

    fn is_sps(&self, nal: &[u8]) -> bool {
        self.kind(nal) == if self.hevc { HEVC_SPS } else { 7 }
    }

    fn is_set(&self, nal: &[u8]) -> bool {
        let kind = self.kind(nal);
        if self.hevc {
            matches!(kind, HEVC_VPS | HEVC_SPS | HEVC_PPS)
        } else {
            matches!(kind, 7 | 8)
        }
    }

    /// Takes the parameter sets among `nals`, and what the SPS tells.
    fn adopt_sets(&mut self, nals: &[&[u8]]) {
        let sets: Vec<&[u8]> = nals.iter().copied().filter(|n| self.is_set(n)).collect();
        let Some(sps) = sets.iter().find(|n| self.is_sps(n)) else {
            return;
        };
        let signal = if self.hevc {
            self.layers = sps.get(2).map_or(0, |b| ((b >> 1) & 7) + 1);
            bitstream::hevc::ParsedNal::new(sps)
                .ok()
                .and_then(|p| bitstream::hevc::Sps::parse(&p.rbsp).ok())
                .map(|s| s.color_signal())
        } else {
            self.ten_bit |= sps.get(1).is_some_and(|p| matches!(p, 110 | 122 | 244));
            sps.get(1..)
                .and_then(|b| bitstream::h264::Sps::parse(&bitstream::rbsp_from_ebsp(b)).ok())
                .map(|s| s.color_signal())
        };
        self.transfer = signal.and_then(|s| s.transfer).or(self.transfer);
        self.parameter_sets = bitstream::avcc_to_annexb_from(&sets);
    }

    fn split<'a>(&self, data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        if self.length_size == 0 {
            return Ok(bitstream::split_annexb_nals(data));
        }
        match bitstream::split_avcc_nals(data, self.length_size) {
            Ok(nals) => Ok(nals),
            Err(_) if bitstream::looks_like_annexb(data) => Ok(bitstream::split_annexb_nals(data)),
            Err(e) => Err(e),
        }
    }

    fn random_access(&self, nals: &[&[u8]]) -> bool {
        nals.iter().any(|n| {
            let kind = self.kind(n);
            if self.hevc {
                bitstream::hevc::is_irap(kind)
            } else {
                kind == 5
            }
        })
    }

    /// No other picture is made from this one.
    fn disposable(&self, nals: &[&[u8]]) -> bool {
        let mut slices = nals
            .iter()
            .filter(|n| {
                let kind = self.kind(n);
                if self.hevc {
                    kind < 32
                } else {
                    (1..=5).contains(&kind)
                }
            })
            .peekable();
        slices.peek().is_some()
            && slices.all(|n| {
                if self.hevc {
                    // The even numbers below 16 are used by no picture of
                    // their own layer: by none at all in the highest one.
                    let layer = n.get(1).map_or(0, |b| b & 7);
                    let kind = self.kind(n);
                    kind < 16 && kind.is_multiple_of(2) && layer == self.layers
                } else {
                    n[0] & 0x60 == 0
                }
            })
    }

    /// The access unit as the television takes it.
    fn access_unit(&self, nals: &[&[u8]], with_sets: bool, out: &mut Vec<u8>) {
        out.clear();
        if with_sets && !nals.iter().any(|n| self.is_sps(n)) {
            out.extend_from_slice(&self.parameter_sets);
        }
        for nal in nals {
            if self.hevc && !self.keep_dolby && HEVC_DOLBY.contains(&self.kind(nal)) {
                continue;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
}

/// The Dolby Vision profile the television decodes itself: the single-layer
/// ones. Profile 7 is made one of them ([`StarfishDecoder::two_layers`]).
fn dolby_profile(track: &VideoTrackInfo) -> Option<u8> {
    track
        .dolby_vision_profile
        .filter(|p| track.codec == VideoCodec::Hevc && matches!(p, 5 | 8))
}

/// A stream on the television's own pipeline (see the module).
pub struct StarfishDecoder {
    shared: Arc<Shared>,
    track: VideoTrackInfo,
    codec: &'static str,
    nals: Option<NalStream>,
    dolby: Option<u8>,
    /// A Blu-ray's two-layer Dolby Vision, made a single layer on its way.
    two_layers: Option<SingleLayer>,
    hdr: HdrMetadata,
    reorder: Reorder,
    /// The access unit being handed over (kept for its memory).
    unit: Vec<u8>,
    seek_floor: Option<f64>,
    /// The keyframe the pipeline started at last.
    first: f64,
    speed: f64,
    /// The pipeline starts over at the next keyframe.
    restart: bool,
    /// The colours were told to the pipeline that is loaded.
    hdr_told: bool,
    /// Loads in a row that ended in an error.
    failures: u32,
    /// What stands in for the picture's DMA-BUF.
    null: std::fs::File,
}

impl std::fmt::Debug for StarfishDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StarfishDecoder")
            .field("codec", &self.codec)
            .field("dolby", &self.dolby)
            .finish_non_exhaustive()
    }
}

fn would_block() -> PlayerError {
    PlayerError::Io(std::io::ErrorKind::WouldBlock.into())
}

pub fn create_video_decoder(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    api::available().map_err(|e| PlayerError::HwDec(format!("starfish: {e}")))?;
    if guard(&HOST).is_none() {
        return Err(PlayerError::HwDec(
            "starfish: no window for the picture".into(),
        ));
    }
    Ok(Box::new(StarfishDecoder::new(track)?))
}

impl StarfishDecoder {
    fn new(track: &VideoTrackInfo) -> Result<Self> {
        let codec = payload::codec_name(&track.codec).ok_or_else(|| {
            PlayerError::UnsupportedCodec(format!(
                "the television does not decode {:?}",
                track.codec
            ))
        })?;
        let dolby = dolby_profile(track);
        let nals = match track.codec {
            VideoCodec::H264 | VideoCodec::Hevc => {
                let mut n = NalStream::of(track)?;
                n.keep_dolby = dolby.is_some();
                Some(n)
            }
            _ => None,
        };
        refuse_ten_bit_h264(track, nals.as_ref())?;
        let events = Arc::new(Events::default());
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                player: None,
                events: Arc::clone(&events),
                timeline: Timeline::new(0.0, 1.0, 0.0),
                playing: false,
                loaded: false,
                held: false,
                fed_at: Instant::now(),
                picture: square_pixels(track),
                audio: None,
                video_end: 0.0,
                video_first: None,
                audio_next: None,
                reported: 0.0,
                reported_at: Instant::now(),
                moving: false,
                retired: false,
            }),
            events,
        });
        *guard(&ACTIVE) = Arc::downgrade(&shared);
        Ok(Self {
            shared,
            track: track.clone(),
            codec,
            nals,
            dolby,
            two_layers: (track.codec == VideoCodec::Hevc && track.dolby_vision_profile == Some(7))
                .then(SingleLayer::default),
            hdr: track.hdr_metadata,
            reorder: Reorder::default(),
            unit: Vec::new(),
            seek_floor: None,
            first: 0.0,
            speed: 1.0,
            restart: true,
            hdr_told: false,
            failures: 0,
            null: std::fs::File::open("/dev/null")?,
        })
    }

    /// The stream's transfer: what its parameter sets say, else the container.
    fn transfer(&self) -> TransferFunction {
        if self.track.dolby_vision_profile == Some(5) {
            return TransferFunction::Pq;
        }
        let hdr = |t: &TransferFunction| *t != TransferFunction::Sdr;
        let signalled = self.nals.as_ref().and_then(|n| n.transfer);
        signalled
            .filter(hdr)
            .or(self.track.transfer.filter(hdr))
            .unwrap_or(TransferFunction::Sdr)
    }

    /// Starts over at `media` seconds, with a new pipeline: one that was
    /// flushed instead showed its pictures unevenly from then on (LG CX, two
    /// of them out of turn about every second), and is up only 0.2 s sooner.
    /// `first` is where its first picture, a keyframe, is.
    fn start_at(&mut self, media: f64, first: f64) -> Result<()> {
        let events = &self.shared.events;
        let mut inner = guard(&self.shared.inner);
        self.reorder.clear();
        inner.close();
        let timeline = Timeline::new(media, self.speed, first);
        inner.rebase(timeline);
        inner.audio = (FEEDER.load(Ordering::Acquire) != 0).then(|| *guard(&SOUND));
        events.failed.store(false, Ordering::Release);
        events.lost.store(false, Ordering::Release);
        let host = guard(&HOST)
            .clone()
            .ok_or_else(|| PlayerError::HwDec("starfish: no window for the picture".into()))?;
        let message = payload::load(&LoadParams {
            app_id: host.app_id,
            window_id: host.window_id,
            codec: self.codec,
            width: self.track.width,
            height: self.track.height,
            fps: self.track.fps,
            audio: inner.audio,
            start_ns: (timeline.start() * 1e9) as i64,
            dolby_vision: self.dolby,
        });
        log::trace!("starfish: {message}");
        let mut player =
            api::Player::new().map_err(|e| PlayerError::HwDec(format!("starfish: {e}")))?;
        let user = Arc::as_ptr(events).cast_mut().cast::<c_void>();
        // `events` lives in the Arc whose drop closes the player first.
        let started = player.load(&message, on_event, user);
        log::info!(
            "starfish: loads {} {}x{} {:.3} fps, sound={:?} dolby={:?} at {media:.3} s, started={started}",
            self.codec, self.track.width, self.track.height, self.track.fps, inner.audio, self.dolby
        );
        if !started {
            return Err(PlayerError::HwDec(
                "starfish: the pipeline did not load".into(),
            ));
        }
        GENERATION.fetch_add(1, Ordering::Relaxed);
        inner.player = Some(player);
        inner.fed_at = Instant::now();
        self.hdr_told = false;
        self.restart = false;
        let signal = match (self.dolby, self.transfer()) {
            (Some(_), _) => DirectSignal::DolbyVision,
            (_, TransferFunction::Pq) => DirectSignal::Hdr10,
            (_, TransferFunction::Hlg) => DirectSignal::Hlg,
            _ => DirectSignal::Sdr,
        };
        policy::set_direct_signal(signal);
        Ok(())
    }

    /// Whether the pipeline takes data: `Err` while it loads (`WouldBlock`)
    /// and when it refused the stream.
    fn ready(&mut self) -> Result<()> {
        let events = &self.shared.events;
        let late = {
            let mut inner = guard(&self.shared.inner);
            !inner.settle() && inner.player.is_some() && inner.fed_at.elapsed() > LOAD_LIMIT
        };
        if events.failed.load(Ordering::Acquire) || late {
            self.failures += 1;
            guard(&self.shared.inner).close();
            self.restart = true;
            if self.two_layers.take().is_some() {
                // Then as before: the HDR10 base layer alone.
                log::warn!("starfish: no Dolby Vision for this two-layer stream");
                self.failures = 0;
                self.dolby = None;
                if let Some(n) = self.nals.as_mut() {
                    n.keep_dolby = false;
                }
            }
            // Said twice, the stream is not for this decoder: "internal
            // decoding error" makes the engine look for another one.
            let words = if self.failures >= 2 {
                "internal decoding error"
            } else {
                "the pipeline reported an error"
            };
            return Err(PlayerError::HwDec(format!("starfish: {words}")));
        }
        if !self.hdr_told {
            if self.dolby.is_none() {
                if let Some(message) = payload::hdr_info(self.transfer(), &self.hdr) {
                    let mut inner = guard(&self.shared.inner);
                    if let Some(player) = inner.player.as_mut() {
                        let ok = player.set_hdr_info(&message);
                        log::debug!("starfish: HDR info told={ok}");
                        if !ok {
                            // Not while it still builds up: with the next picture.
                            return Ok(());
                        }
                    }
                }
            }
            self.hdr_told = true;
        }
        Ok(())
    }

    fn lost(&self) -> bool {
        self.shared.events.lost.load(Ordering::Acquire)
    }

    /// Hands one packet over. `false`: it was left out (waiting for a keyframe).
    fn hand_over(&mut self, packet: &Packet) -> Result<bool> {
        let mut unit = std::mem::take(&mut self.unit);
        let result = self.hand_over_in(packet, &mut unit);
        self.unit = unit;
        result
    }

    fn hand_over_in(&mut self, packet: &Packet, unit: &mut Vec<u8>) -> Result<bool> {
        if self.lost() && !self.restart {
            return Err(would_block());
        }
        let mut keyframe = packet.is_keyframe;
        if let Some(stream) = self.nals.as_mut() {
            let nals = stream.split(&packet.data)?;
            keyframe |= stream.random_access(&nals);
            if self.restart && keyframe && self.two_layers.is_some() {
                // On a disc the metadata may be in a stream of its own.
                stream.keep_dolby = dovi_rpu::has_rpu(&nals);
                self.dolby = stream.keep_dolby.then_some(8);
            }
            if keyframe {
                stream.adopt_sets(&nals);
                if stream.hevc {
                    for nal in &nals {
                        if let Some(h) = bitstream::hevc::sei_hdr_metadata(nal) {
                            self.hdr = h.merge_fallback(&self.hdr);
                        }
                    }
                }
                refuse_ten_bit_h264(&self.track, self.nals.as_ref())?;
            }
        }
        if self.restart {
            if !keyframe {
                return Ok(false);
            }
            // Before the seek's own place the decoder only prepares.
            let start = self.seek_floor.unwrap_or(packet.pts_secs);
            self.start_at(start, packet.pts_secs)?;
            self.first = packet.pts_secs;
        }
        if packet.pts_secs < self.first {
            // Pictures shown before the keyframe need ones from before the
            // seek, and the pipeline stops at what lies before its start.
            return Ok(false);
        }
        self.ready()?;
        let before = self.seek_floor.is_some_and(|f| packet.pts_secs < f - 0.001);
        let data: &[u8] = match self.nals.as_ref() {
            Some(stream) => {
                let nals = stream.split(&packet.data)?;
                if before && stream.disposable(&nals) {
                    // Nobody sees it, and it would take a turn of the screen.
                    return Ok(false);
                }
                match self.two_layers.as_mut().filter(|_| stream.keep_dolby) {
                    Some(layers) => {
                        let single = layers.access_unit(&nals);
                        let single: Vec<&[u8]> = single.iter().map(AsRef::as_ref).collect();
                        stream.access_unit(&single, keyframe, unit);
                    }
                    None => stream.access_unit(&nals, keyframe, unit),
                }
                unit
            }
            None => &packet.data,
        };
        if data.is_empty() {
            return Ok(false);
        }
        let mut inner = guard(&self.shared.inner);
        let pts = inner.timeline.pipe_ns(packet.pts_secs);
        let Some(player) = inner.player.as_mut() else {
            return Err(would_block());
        };
        match player.feed(&payload::feed(data, pts, false)) {
            Fed::Taken => {
                inner.video_end = inner.video_end.max(pts as f64 / 1e9);
                log::trace!("starfish: fed {:.3}, {} bytes", packet.pts_secs, data.len());
                let first = (pts as f64 / 1e9).max(inner.base());
                inner.video_first.get_or_insert(first);
                inner.fed_at = Instant::now();
                if inner.loaded {
                    self.failures = 0;
                }
                Ok(true)
            }
            Fed::Later => {
                log::trace!("starfish: no room for {:.3}", packet.pts_secs);
                Err(would_block())
            }
            Fed::Refused => Err(PlayerError::HwDec("starfish: a picture was refused".into())),
        }
    }

    fn frame(&self, pts: f64) -> Result<ZeroCopyFrame> {
        let ten_bit = self.nals.as_ref().is_some_and(|n| n.ten_bit)
            || self.transfer() != TransferFunction::Sdr;
        let t = &self.track;
        Ok(ZeroCopyFrame {
            dmabuf: DmaBufExport {
                width: t.width,
                height: t.height,
                fourcc: TV_LAYER,
                modifier: 0,
                #[cfg(target_os = "linux")]
                fd: self.null.try_clone()?.into(),
                planes: Vec::new(),
            },
            display_width: t.width,
            display_height: t.height,
            pts_secs: pts,
            format: if ten_bit {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            },
            color_space: if t.dolby_vision_profile == Some(5) {
                ColorSpace::DolbyVisionIpt
            } else {
                t.color_space.unwrap_or_else(|| {
                    if self.transfer() != TransferFunction::Sdr {
                        ColorSpace::Bt2020
                    } else if t.height > 576 {
                        ColorSpace::Bt709
                    } else {
                        ColorSpace::Bt601
                    }
                })
            },
            transfer: self.transfer(),
            color_range: t.color_range.unwrap_or(ColorRange::Limited),
            hdr_metadata: self.hdr,
            sar: t.sar,
            rotation_deg: t.rotation_deg,
            surface_lease: None,
            crop_origin: (0, 0),
            chroma_location: crate::ChromaLocation::default(),
            deinterlace: None,
            dovi: None,
        })
    }
}

/// 10-bit H.264: LG's decoder shows garbage for it.
fn refuse_ten_bit_h264(track: &VideoTrackInfo, nals: Option<&NalStream>) -> Result<()> {
    if track.codec == VideoCodec::H264 && nals.is_some_and(|n| n.ten_bit) {
        return Err(PlayerError::UnsupportedCodec(
            "the television does not decode 10-bit H.264".into(),
        ));
    }
    Ok(())
}

/// The picture's size with square pixels, turned as it is shown.
fn square_pixels(track: &VideoTrackInfo) -> (u32, u32) {
    let (num, den) = (track.sar.0.max(1), track.sar.1.max(1));
    let width = (f64::from(track.width) * f64::from(num) / f64::from(den)).round() as u32;
    if track.rotation_deg % 180 == 90 {
        (track.height, width)
    } else {
        (width, track.height)
    }
}

impl Drop for StarfishDecoder {
    fn drop(&mut self) {
        // An output may still hold the pipeline: it goes with the decoder.
        let mut inner = guard(&self.shared.inner);
        inner.retired = true;
        inner.close();
    }
}

impl VideoDecoder for StarfishDecoder {
    fn name(&self) -> &str {
        "starfish"
    }

    fn decode(&mut self, _packet: &Packet) -> Result<Vec<VideoFrame>> {
        Err(PlayerError::HwDec(
            "starfish: pictures stay on the television's layer".into(),
        ))
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        Ok(Vec::new())
    }

    fn reset(&mut self) -> Result<()> {
        self.restart = true;
        self.reorder.clear();
        Ok(())
    }

    fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        if !self.hand_over(packet)? {
            return Ok(Some(Vec::new()));
        }
        let next = self.reorder.push(packet.pts_secs);
        Ok(Some(match next {
            Some(pts) => vec![self.frame(pts)?],
            None => Vec::new(),
        }))
    }

    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        let mut out = Vec::new();
        while let Some(pts) = self.reorder.pop() {
            out.push(self.frame(pts)?);
        }
        Ok(Some(out))
    }

    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs;
    }

    fn held_retry(&self) -> Option<Duration> {
        self.lost().then_some(LOST_RETRY)
    }

    fn holds_clock(&self) -> bool {
        let mut inner = guard(&self.shared.inner);
        inner.position();
        !inner.moving
    }

    fn coming_up(&self) -> bool {
        let mut inner = guard(&self.shared.inner);
        inner.player.is_some() && !inner.settle() && !self.lost()
    }

    fn ahead_pictures(&self) -> Option<usize> {
        let fps = if self.track.fps.is_finite() && self.track.fps > 1.0 {
            self.track.fps.min(120.0)
        } else {
            30.0
        };
        Some((fps * LEAD_SECS * self.speed.max(1.0)).ceil() as usize)
    }

    fn set_playing(&mut self, on: bool) {
        guard(&self.shared.inner).set_playing(on);
    }

    fn set_speed(&mut self, speed: f64) -> bool {
        let changed = (speed - self.speed).abs() > 1e-6;
        self.speed = speed;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec: VideoCodec) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 1440,
            height: 1080,
            fps: 23.976,
            timescale: 1000,
            duration_secs: 60.0,
            extra_data: Vec::new(),
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: HdrMetadata::default(),
            sar: (4, 3),
            rotation_deg: 0,
            dolby_vision_profile: None,
        }
    }

    #[test]
    fn a_picture_is_measured_in_square_pixels() {
        let mut t = track(VideoCodec::H264);
        assert_eq!(square_pixels(&t), (1920, 1080));
        t.rotation_deg = 90;
        assert_eq!(square_pixels(&t), (1080, 1920));
    }

    #[test]
    fn single_layer_dolby_vision_goes_to_the_television() {
        let mut t = track(VideoCodec::Hevc);
        assert_eq!(dolby_profile(&t), None);
        for (profile, taken) in [(5, true), (7, false), (8, true)] {
            t.dolby_vision_profile = Some(profile);
            assert_eq!(dolby_profile(&t), taken.then_some(profile));
        }
        t.codec = VideoCodec::Av1;
        assert_eq!(dolby_profile(&t), None);
    }

    #[test]
    fn an_access_unit_carries_its_parameter_sets() {
        let mut s = NalStream {
            hevc: true,
            length_size: 4,
            parameter_sets: vec![0, 0, 0, 1, 0x42, 1, 9],
            ..NalStream::default()
        };
        // An IDR picture (type 19) and a Dolby Vision unit (type 62).
        let data = [0, 0, 0, 3, 19 << 1, 1, 7, 0, 0, 0, 3, 62 << 1, 1, 8];
        let nals = s.split(&data).unwrap();
        assert!(s.random_access(&nals));
        let mut out = Vec::new();
        s.access_unit(&nals, true, &mut out);
        assert_eq!(
            out,
            [0, 0, 0, 1, 0x42, 1, 9, 0, 0, 0, 1, 19 << 1, 1, 7],
            "the base layer alone"
        );
        s.keep_dolby = true;
        s.access_unit(&nals, false, &mut out);
        assert_eq!(out, [0, 0, 0, 1, 19 << 1, 1, 7, 0, 0, 0, 1, 62 << 1, 1, 8]);
    }

    #[test]
    fn pictures_nothing_is_made_from_are_told_apart() {
        let mut s = NalStream::default();
        assert!(s.disposable(&[&[0x01, 9]]), "H.264 with nal_ref_idc 0");
        assert!(!s.disposable(&[&[0x41, 9]]));
        assert!(!s.disposable(&[&[0x67, 9]]), "no picture in it");
        s.hevc = true;
        s.layers = 1;
        assert!(s.disposable(&[&[0, 1, 9]]), "TRAIL_N in the only layer");
        assert!(!s.disposable(&[&[1 << 1, 1, 9]]), "TRAIL_R");
        s.layers = 2;
        assert!(!s.disposable(&[&[0, 1, 9]]), "a higher layer may use it");
        assert!(s.disposable(&[&[0, 2, 9]]));
    }

    #[test]
    fn uneven_steps_are_told_from_pauses() {
        let mut p = Pace::default();
        // Four or five pictures of a film in 0.2 s, then two and seven.
        for moved in [0.167, 0.209, 0.083, 0.292] {
            p.note(moved, 0.2);
        }
        assert_eq!((p.steps, p.uneven), (4, 2));
        // A pause, a wait, a seek back.
        p.note(0.0, 0.2);
        p.note(0.2, 1.4);
        p.note(-7.0, 0.2);
        assert_eq!(p.steps, 4);
    }

    #[test]
    fn events_are_read_by_their_words() {
        let e = Events::default();
        note_event(&e, 22, 0, "true");
        assert!(!e.failed.load(Ordering::Relaxed));
        note_event(&e, 9, 101, "Video Codec Not Supported");
        assert!(e.failed.load(Ordering::Relaxed) && !e.lost.load(Ordering::Relaxed));
        note_event(&e, 9, 0, "resource released by policy action[x]");
        assert!(e.lost.load(Ordering::Relaxed));
    }
}
