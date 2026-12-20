/// Rank cropped widescreen sources by width as well as height.
pub fn resolution_class(width: i64, height: i64) -> &'static str {
    match () {
        _ if height >= 2000 || width >= 3600 => "4K",
        _ if height >= 1400 || width >= 2400 => "1440p",
        _ if height >= 1000 || width >= 1800 => "1080p",
        _ if height >= 700 || width >= 1200 => "720p",
        _ if height > 0 => "SD",
        _ => "",
    }
}

pub mod appearance;
pub mod choices;
mod gestures;
#[cfg(target_os = "android")]
mod layer_android;
#[cfg(target_os = "android")]
pub use layer_android::apply_preference as apply_video_output;
mod online;
mod stats_hud;
mod tv;

use crate::{
    backend::{self, Media},
    engine::{Segment, SegmentKind},
    icons::{self, Icon, Prim},
    light::LAMP,
};
use crate::{
    playback,
    presenter::{FallbackPicture, PresenterCounters, VideoPresenter, FALLBACK_MAX_WIDTH},
};
use appearance::{Adjust, Appearance, CaptionColor, Step};
use choices::{
    ClipChoice, ClipChoices, EpisodeChoice, EpisodeChoices, SourceChoice, SourceChoices,
};
use egui::{self, Align2, Color32 as C, Key};
use stats_hud::StatsHud;
// HUD tokens, type and drawing come from the shared glass look.
use crate::glass::{
    divider, edge, head, sheen, strong, white, AMBER, GREY as DUST, WHITE as PEARL,
};
use gestures::{DragKind, Gesture, Gestures};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        Arc,
    },
    time::{Duration, Instant},
};
use veylo_player::{
    audio::{
        dsp::{
            MAX_DIALOGUE_BOOST_DB, MAX_EQ_GAIN_DB, MAX_REPLAY_GAIN_DB, MIN_EQ_GAIN_DB,
            MIN_REPLAY_GAIN_DB,
        },
        AudioDspSettings, MAX_AUDIO_DELAY_SECS, MAX_VOLUME,
    },
    diag::PlaybackDiagnostics,
    engine::{EngineCommand as Cmd, EngineState, PlayerEngine, PlayerHandle},
    render::DrawPath,
    AudioCodec, ChapterInfo, FitMode, SubtitleCodec, TransferFunction,
};

/// The newest session: a session being dropped resets the shared presenter
/// only while no newer one has taken it over.
static SESSION: AtomicU64 = AtomicU64::new(0);

/// Pictures the renderer refused (or could not draw at all) before the first
/// one showed, after which the player gives up on the source.
const FAILED_PICTURES: u64 = 8;

/// The CPU picture shown through an egui texture where the GL presenter
/// cannot draw (no EGL: GLX, Windows).
struct Fallback {
    texture: egui::TextureHandle,
    seq: u64,
    display_aspect: f32,
}

/// What the viewer asked for from inside the player, for the app to carry out. The player
/// stays on screen (paused) until the app hands it a new session or reports a failure with
/// [`Session::open_failed`].
#[derive(Debug)]
pub enum PlayerAction {
    /// Leave the player.
    Close,
    /// Open another source of the same video, at this position.
    SwitchSource { choice: Box<SourceChoice>, at: f64 },
    /// Open another episode of the series (its own source and resume point).
    PlayEpisode(EpisodeChoice),
    /// Open another trailer or clip of the title.
    PlayClip(ClipChoice),
    /// Open the same source again, at this position.
    Retry { at: f64 },
}

/// What the app knows around the video being played: the title's other sources, the series'
/// episodes and the title's clips. Each list only offers its sheet when it has a choice.
#[derive(Clone, Debug, Default)]
pub struct Lineup {
    pub sources: SourceChoices,
    pub episodes: EpisodeChoices,
    pub clips: ClipChoices,
    /// Saved progress (seconds) the session started from, for the resume prompt.
    pub resumed_from: Option<f64>,
}

/// The resume prompt only offers itself for progress past this and short of [`RESUME_MAX`].
pub const RESUME_MIN: f64 = 10.;
/// Fraction of the runtime past which a title counts as finished (no resume prompt).
pub const RESUME_MAX: f64 = 0.95;
/// How long the resume prompt stays up once the picture shows.
const RESUME_PROMPT: Duration = Duration::from_secs(8);
/// The Up Next countdown, and how close to the end it starts without a credits segment.
const UP_NEXT: f64 = 25.;
/// How long Undo is offered after a skip.
const SKIP_UNDO: Duration = Duration::from_secs(5);
/// How long a short status line (a failed switch) stays up.
const FLASH: Duration = Duration::from_secs(4);
/// How long the OSD line after a picture or caption change stays up.
const OSD: Duration = Duration::from_millis(1400);
/// How long a double-tap seek ripple plays.
const RIPPLE: Duration = Duration::from_millis(650);
/// How long the volume / brightness pill stays after a drag.
const LEVEL_PILL: Duration = Duration::from_millis(900);
/// How close to the end the next episode's stream is warmed up (without a credits segment).
const PREWARM_LEAD: f64 = 90.;

/// The touch brightness (dim overlay) as `f32` bits, kept across sessions of one run.
static BRIGHTNESS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

fn saved_brightness() -> f32 {
    let b = f32::from_bits(BRIGHTNESS.load(Relaxed));
    if b.is_finite() {
        b.clamp(gestures::BRIGHTNESS_MIN, gestures::BRIGHTNESS_MAX)
    } else {
        gestures::BRIGHTNESS_MAX
    }
}

/// A double-tap seek's ripple on one side of the picture.
#[derive(Clone, Copy, Debug)]
struct Ripple {
    forward: bool,
    count: u32,
    at: Instant,
}

/// The drag a touch gesture is making: where it started and what was last sent.
#[derive(Clone, Copy, Debug)]
struct DragState {
    from: f64,
    sent: f64,
    unmuted: bool,
}

/// Whether saved progress is worth offering to resume: past the first seconds and short of
/// the end (`duration` 0 when unknown).
pub fn resumable(position: f64, duration: f64) -> bool {
    position.is_finite()
        && position > RESUME_MIN
        && (!(duration.is_finite() && duration > 0.) || position < duration * RESUME_MAX)
}

/// Sleep timer mode: either a countdown deadline or pausing when the current video ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SleepTimer {
    Until(Instant, u32),
    EndOfVideo,
}

/// Persisted Rust renderer & streaming preferences controlled from the Picture sheet.
#[derive(Clone, Debug, PartialEq)]
struct RenderPrefs {
    sharpness: f32,
    deband: f32,
    hdr_tone_map: String,
    hdr_target_nits: f32,
    dynamic_peak: bool,
    contrast_recovery: f32,
    perceptual_gamut: bool,
    output_gamut: String,
    ssd_cache: bool,
    parallel_http: bool,
}

impl Default for RenderPrefs {
    fn default() -> Self {
        Self {
            sharpness: 0.0,
            deband: 0.0,
            hdr_tone_map: "spline".to_owned(),
            hdr_target_nits: backend::DEFAULT_RUST_HDR_TARGET_NITS,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            perceptual_gamut: true,
            output_gamut: "auto".to_owned(),
            ssd_cache: true,
            parallel_http: false,
        }
    }
}

impl RenderPrefs {
    fn from_settings(s: &backend::Settings) -> Self {
        Self {
            sharpness: s.rust_sharpness,
            deband: s.rust_deband,
            hdr_tone_map: s.rust_hdr_tone_map.clone(),
            hdr_target_nits: s.rust_hdr_target_nits,
            dynamic_peak: s.rust_dynamic_peak,
            contrast_recovery: s.rust_contrast_recovery,
            perceptual_gamut: s.rust_perceptual_gamut,
            output_gamut: s.rust_output_gamut.clone(),
            ssd_cache: s.rust_ssd_cache,
            parallel_http: s.rust_parallel_http,
        }
    }

    fn is_picture_default(&self) -> bool {
        self.sharpness.abs() < 0.005
            && self.deband.abs() < 0.005
            && self.hdr_tone_map == "spline"
            && (self.hdr_target_nits - backend::DEFAULT_RUST_HDR_TARGET_NITS).abs() < 0.5
            && self.dynamic_peak
            && (self.contrast_recovery - 0.3).abs() < 0.005
            && self.perceptual_gamut
            && self.output_gamut == "auto"
    }

    fn reset_picture(&mut self) {
        let d = Self::default();
        self.sharpness = d.sharpness;
        self.deband = d.deband;
        self.hdr_tone_map = d.hdr_tone_map;
        self.hdr_target_nits = d.hdr_target_nits;
        self.dynamic_peak = d.dynamic_peak;
        self.contrast_recovery = d.contrast_recovery;
        self.perceptual_gamut = d.perceptual_gamut;
        self.output_gamut = d.output_gamut;
    }

    fn write_to_settings(&self, s: &mut backend::Settings) {
        s.rust_sharpness = self.sharpness;
        s.rust_deband = self.deband;
        s.rust_hdr_tone_map = self.hdr_tone_map.clone();
        s.rust_hdr_target_nits = self.hdr_target_nits;
        s.rust_dynamic_peak = self.dynamic_peak;
        s.rust_contrast_recovery = self.contrast_recovery;
        s.rust_perceptual_gamut = self.perceptual_gamut;
        s.rust_output_gamut = self.output_gamut.clone();
        s.rust_ssd_cache = self.ssd_cache;
        s.rust_parallel_http = self.parallel_http;
    }

    fn persist_and_apply(&self, presenter: &VideoPresenter, appearance: &Appearance) {
        let mut settings = backend::load_settings();
        self.write_to_settings(&mut settings);
        let _ = backend::save_settings(&settings);
        let base = playback::config::render_settings(
            presenter.settings(),
            &settings,
            hdr_surface(),
            false,
        );
        presenter.set_settings(appearance.apply_to(base));
    }
}

/// Whether the picture reaches an HDR surface, which Settings' passthrough curve needs: Android,
/// while a direct codec renders HDR into the video layer. The GPU renderer draws into the
/// interface's SDR surface everywhere.
fn hdr_surface() -> bool {
    #[cfg(target_os = "android")]
    return layer_android::hdr_surface();
    #[cfg(not(target_os = "android"))]
    false
}

/// The Up Next card on screen: what plays next and the seconds left, counted only while playing.
struct UpNext {
    choice: EpisodeChoice,
    left: f64,
    last: Instant,
}

pub struct Session {
    handle: Option<PlayerHandle>,
    /// Draws the picture (shared with the app and the present thread).
    presenter: VideoPresenter,
    /// This session's number in [`SESSION`].
    id: u64,
    /// Keeps the present thread running; cleared when the session goes.
    present_alive: Arc<AtomicBool>,
    present_thread: Option<std::thread::JoinHandle<()>>,
    /// Android: the video layer under the interface, kept up while this session lives.
    #[cfg(target_os = "android")]
    layer: layer_android::LayerLink,
    /// The RGBA fallback picture, without the GL presenter.
    fallback: Option<Fallback>,
    /// Shader programs for the stream's transfer were asked for.
    warmed: bool,
    pub title: String,
    pub source: Option<(Arc<Media>, String)>,
    fit: FitMode,
    last_input: Instant,
    last_save: Instant,
    previous_position: Option<f64>,
    watched: f64,
    /// Playback figures printed under `VEYLO_PROFILE`, `None` otherwise.
    profile: Option<Profile>,
    seen: bool,
    failed: bool,
    fullscreen: bool,
    stats: StatsHud,
    bitmap: Option<(u64, egui::TextureHandle)>,
    /// HUD was on screen last frame (decides whether a tap only wakes it).
    visible: bool,
    swallow_click: bool,
    /// The swallowed press woke a hidden HUD (not a sheet dismissal).
    wake_press: bool,
    /// Where that wake click landed: a button that appears under it takes it.
    wake_at: Option<(egui::Pos2, Instant)>,
    touch: bool,
    menu: Option<Menu>,
    menu_anchor: egui::Rect,
    /// Target of a seek the engine has not reported yet, so the bar holds still.
    pending_seek: Option<(f64, Instant)>,
    /// Start timestamp (A) of an in-progress A-B loop mark, before B is pressed.
    ab_mark: Option<f64>,
    /// The open menu is driven by keys: closing it returns focus to its button.
    menu_keyboard: bool,
    /// Focus the selected row once the menu that a key opened is laid out.
    menu_focus_row: bool,
    /// Focus to give once the HUD widgets of this frame exist. Applied after
    /// they are drawn, so the key that asked for it cannot also click them.
    want_focus: Option<egui::Id>,
    /// Last HUD control with keyboard focus, restored when the HUD wakes on a TV.
    hud_focus: Option<egui::Id>,
    /// The lamp of the HUD: the colour the film being watched lends it.
    pub light: C,
    /// Online subtitle search for the film being played.
    online: online::Online,
    /// Sleep timer: countdown deadline or end of current video.
    sleep: Option<SleepTimer>,
    /// Other sources, episodes and clips the sheets offer.
    lineup: Lineup,
    /// The episode after this one (looked up once).
    next_episode: Option<Option<EpisodeChoice>>,
    /// Picture levels and caption style.
    appearance: Appearance,
    /// Persisted Rust renderer (HDR, CAS, deband, gamut) and streaming preferences.
    render_prefs: RenderPrefs,
    /// Currently inside an Android Picture-in-Picture window (hides HUD and prompts).
    in_pip: bool,
    /// Last time we polled Android's PiP state.
    #[cfg(target_os = "android")]
    last_pip_check: Instant,
    /// Last playback state sent to Android 12+ auto-enter PiP params.
    #[cfg(target_os = "android")]
    last_pip_playing: Option<bool>,
    /// Where the session started (its resume point).
    start: f64,
    /// Intro, recap and credits: the online answer once it arrives (`None` while asked).
    online_segments: Arc<std::sync::Mutex<Option<Vec<Segment>>>>,
    segments_asked: bool,
    /// The position a skip left, offered back as Undo for a few seconds.
    skip_undo: Option<(f64, Instant)>,
    up_next: Option<UpNext>,
    /// Dismissed by the viewer: no Up Next card and no auto-advance this session.
    up_next_dismissed: bool,
    /// The resume prompt's deadline, once the picture shows; `None` once acted on or gone.
    resume_until: Option<Instant>,
    resume_done: bool,
    /// An action was handed to the app and its new session is on the way.
    busy: Option<&'static str>,
    /// A short status line and when it goes.
    flash: Option<(String, Instant)>,
    /// The engine's last recoverable problem seen (`EngineState::warning`), to
    /// tell a new one from the same one.
    last_warning: Option<String>,
    /// The automatic switch to the next source after a failed open was made.
    fallback_tried: bool,
    /// The error panel was up last frame (its first frame focuses Retry on a TV).
    notice_shown: bool,
    /// Touch gestures on the picture.
    gestures: Gestures,
    /// Whether the HUD showed before the last single tap (a double tap puts it back).
    hud_before_tap: Option<bool>,
    /// A tap hid the HUD (also while paused) until the next input.
    tap_hidden: bool,
    /// A television's remote among the player's own TV controls.
    remote: tv::Remote,
    /// The touch drag under way.
    drag: Option<DragState>,
    /// A horizontal drag's preview: target and offset in seconds.
    scrub_preview: Option<(f64, f64)>,
    /// Software brightness of the picture (dim overlay), `0.25..=1.0`.
    brightness: f32,
    /// The volume / brightness pill: what, its value and when it goes.
    level_pill: Option<(DragKind, f32, Instant)>,
    /// The double-tap seek ripple on screen.
    ripple: Option<Ripple>,
    /// Settings: count down Up Next and play it by itself.
    auto_next: bool,
    /// Settings: skip an intro or recap once by itself, with Undo.
    auto_skip_intro: bool,
    /// Intro and recap segments already entered (start, in ms): each is skipped by itself once.
    entered_skips: Vec<i64>,
    /// The next episode whose stream was warmed up.
    prewarmed: Option<String>,
    /// Settings: the audio language (a key of `addons::LANGUAGES`) to switch to once the
    /// tracks are known.
    audio_language: Option<String>,
    /// Settings: the subtitle language (else the audio one) captions already on switch to.
    subtitle_language: Option<String>,
    /// The preferred audio and subtitle languages were looked at (once per session).
    languages_applied: bool,
    /// Paused last frame: pausing writes progress at once.
    was_paused: bool,
    /// This session asked the engine for zero-copy pictures.
    dmabuf: bool,
}

impl Session {
    // The app's open paths pass each of these as they have them.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        url: String,
        headers: Vec<(String, String)>,
        title: String,
        source: Option<(Arc<Media>, String)>,
        resume: f64,
        hardware: bool,
        presenter: &VideoPresenter,
        ctx: egui::Context,
    ) -> anyhow::Result<Self> {
        // The buffers a closing session left are reused: no trim now.
        playback::DeferredTrim::shared().cancel();
        let settings = backend::load_settings();
        // A retry after zero-copy pictures could not be drawn asks for CPU pictures once.
        let dmabuf = presenter.supports_dmabuf_import() && !presenter.take_dmabuf_skip();
        // Android: where the presenter cannot import the decoder's buffers, the decoder is
        // still asked, for direct output alone (it then lends pictures only to the display).
        #[cfg(target_os = "android")]
        let direct_only = layer_android::direct_only(presenter);
        #[cfg(not(target_os = "android"))]
        let direct_only = false;
        let cfg = playback::build_engine_config(
            url,
            &playback::PlaybackConfig {
                // Zero-copy only where the presenter can import DMA-BUFs.
                prefer_dmabuf: dmabuf || direct_only,
                prefer_hwdec: hardware,
                disk_cache: settings.rust_ssd_cache,
                parallel_http: settings.rust_parallel_http,
                headers,
                start_secs: resume,
                ..Default::default()
            },
        );
        // Android: the layer a stream may decode straight into, up before the stream chooses
        // its output (it goes again with this value if the open fails).
        #[cfg(target_os = "android")]
        let layer = layer_android::LayerLink::new(presenter, &settings);
        let (handle, rx, _) = PlayerEngine::start(cfg)?;
        let id = SESSION.fetch_add(1, Relaxed) + 1;
        presenter.reset_for_new_session();
        // Settings' HDR curve and target, gamut, sharpening and debanding; the egui surface
        // is SDR and no wide-gamut screen is known here (Android: the session's layer link
        // sets `hdr_surface` while a direct codec renders HDR into the video layer).
        presenter.set_settings(playback::config::render_settings(
            presenter.settings(),
            &settings,
            false,
            false,
        ));
        let dsp = playback::config::audio_dsp(&settings);
        if dsp != AudioDspSettings::default() {
            let _ = handle.send(Cmd::SetAudioDsp(dsp));
        }
        // Playback is paced by the engine. The presenter keeps only the
        // newest picture, so a busy compositor never piles frames up or
        // blocks decoding, and a replaced zero-copy picture gives its
        // surface back to the decoder at once.
        let present_alive = Arc::new(AtomicBool::new(true));
        let alive = present_alive.clone();
        let target = presenter.clone();
        #[cfg(target_os = "android")]
        let mut pump = layer_android::DirectPump::new(handle.clock());
        let present_thread = std::thread::Builder::new()
            .name("veylo-present".into())
            .spawn(move || loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(frame) => {
                        if !alive.load(Relaxed) {
                            break;
                        }
                        // A direct picture goes to the display at its time; the interface
                        // only hears that one did (captions and the position follow it).
                        #[cfg(target_os = "android")]
                        let frame = match pump.present(frame) {
                            layer_android::Pumped::Layer(wake) => {
                                ctx.request_repaint_after(wake.unwrap_or(Duration::from_micros(1)));
                                continue;
                            }
                            layer_android::Pumped::Gpu(frame) => frame,
                        };
                        if target.submit_frame(frame) {
                            // Not `request_repaint()`: egui runs two passes for each of
                            // those, which would draw every picture twice.
                            ctx.request_repaint_after(Duration::from_micros(1));
                        }
                    }
                    Err(e) if e.is_disconnected() => break,
                    Err(_) if !alive.load(Relaxed) => break,
                    Err(_) => {}
                }
            })?;
        #[cfg(target_os = "android")]
        crate::android::set_immersive(true);
        Ok(Self {
            handle: Some(handle),
            presenter: presenter.clone(),
            id,
            present_alive,
            present_thread: Some(present_thread),
            #[cfg(target_os = "android")]
            layer,
            fallback: None,
            warmed: false,
            title,
            source,
            fit: FitMode::Fit,
            last_input: Instant::now(),
            last_save: Instant::now(),
            previous_position: None,
            watched: 0.,
            profile: crate::profile_enabled().then(Profile::default),
            seen: false,
            failed: false,
            fullscreen: cfg!(target_os = "android"),
            stats: StatsHud::default(),
            bitmap: None,
            visible: false,
            swallow_click: false,
            wake_press: false,
            wake_at: None,
            touch: cfg!(target_os = "android"),
            menu: None,
            menu_anchor: egui::Rect::NOTHING,
            pending_seek: None,
            ab_mark: None,
            menu_keyboard: false,
            menu_focus_row: false,
            want_focus: None,
            hud_focus: None,
            light: LAMP,
            online: online::Online::with_preferred(online::preferred_language()),
            sleep: None,
            lineup: Lineup::default(),
            next_episode: None,
            appearance: Appearance::default(),
            render_prefs: RenderPrefs::from_settings(&settings),
            in_pip: false,
            #[cfg(target_os = "android")]
            last_pip_check: Instant::now(),
            #[cfg(target_os = "android")]
            last_pip_playing: None,
            start: resume.max(0.),
            online_segments: Default::default(),
            segments_asked: false,
            skip_undo: None,
            up_next: None,
            up_next_dismissed: false,
            resume_until: None,
            resume_done: false,
            busy: None,
            flash: None,
            last_warning: None,
            fallback_tried: false,
            notice_shown: false,
            gestures: Gestures::default(),
            hud_before_tap: None,
            tap_hidden: false,
            remote: Default::default(),
            drag: None,
            scrub_preview: None,
            brightness: saved_brightness(),
            level_pill: None,
            ripple: None,
            auto_next: settings.auto_next,
            auto_skip_intro: settings.auto_skip_intro,
            entered_skips: Vec::new(),
            prewarmed: None,
            audio_language: settings
                .stream_language
                .clone()
                .or_else(|| Some(backend::DEFAULT_LANGUAGE.to_owned())),
            subtitle_language: online::preferred_language_key(),
            languages_applied: false,
            was_paused: false,
            dmabuf,
        })
    }

    /// The title's other sources, the series' episodes and the title's clips.
    pub fn set_lineup(&mut self, lineup: Lineup) {
        self.lineup = lineup;
        self.next_episode = None;
    }

    /// Picture levels and caption style carried over from the previous session.
    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
        self.presenter
            .set_settings(appearance.apply_to(self.presenter.settings()));
    }

    pub fn appearance(&self) -> Appearance {
        self.appearance
    }

    pub fn lineup(&self) -> &Lineup {
        &self.lineup
    }

    /// The new session the last action asked for could not be opened: this one stays, and
    /// says so. `message` is the app's own fixed text; it is redacted all the same.
    pub fn open_failed(&mut self, message: &str) {
        self.busy = None;
        self.flash = Some((playback::redact_message(message), Instant::now() + FLASH));
    }

    /// Hands `action` to the app: playback pauses and the player waits for the new session.
    fn hand_over(&mut self, action: PlayerAction, busy: &'static str) -> Option<PlayerAction> {
        // What was played is written before the next session (episode, source) reads or
        // overwrites the history.
        if self.seen {
            self.save();
        }
        if let Some(h) = &self.handle {
            if !h.state_arc().paused {
                let _ = h.send(Cmd::Pause);
            }
        }
        self.menu = None;
        self.busy = Some(busy);
        Some(action)
    }

    /// Intro, recap and credits: what the online databases know, else what the chapter names say.
    fn segments(&self, chapters: &[ChapterInfo], dur: f64) -> Vec<Segment> {
        let online = self
            .online_segments
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default();
        let found: Vec<Segment> = online
            .into_iter()
            .filter(|s| s.start.is_finite() && s.end.is_finite() && s.end > s.start)
            .collect();
        if found.is_empty() {
            chapter_segments(chapters, dur)
        } else {
            found
        }
    }

    /// Asks the online databases for the episode's segments once the runtime is known. Never
    /// blocks: the answer lands in [`Self::online_segments`] and asks for one repaint.
    fn ask_segments(&mut self, dur: f64, ctx: &egui::Context) {
        if self.segments_asked || !(dur.is_finite() && dur > 0.) {
            return;
        }
        let Some((media, video)) = &self.source else {
            return;
        };
        self.segments_asked = true;
        if media.kind != "series" && media.kind != "anime" {
            return;
        }
        let Ok(rt) = backend::runtime() else { return };
        let (slot, video, ctx) = (self.online_segments.clone(), video.clone(), ctx.clone());
        rt.spawn(async move {
            let mut found = backend::online_segments(&video, dur).await;
            if found.is_none() {
                // One retry after a transient failure.
                tokio::time::sleep(Duration::from_secs(3)).await;
                found = backend::online_segments(&video, dur).await;
            }
            let found = found.unwrap_or_default();
            if found.is_empty() {
                return;
            }
            if let Ok(mut g) = slot.lock() {
                *g = Some(found);
            }
            ctx.request_repaint();
        });
    }

    fn save(&mut self) {
        if let (Some((media, id)), Some(handle)) = (&self.source, &self.handle) {
            let s = handle.state_arc();
            if s.position_secs > 0.0 && s.duration_secs > 0.0 {
                backend::record_progress(
                    (**media).clone(),
                    Some(id.clone()),
                    (s.position_secs * 1000.) as i64,
                    (s.duration_secs * 1000.) as i64,
                    (self.watched * 1000.) as i64,
                    true,
                );
            }
        }
        self.last_save = Instant::now();
        self.watched = 0.;
    }

    /// Draws the player for one frame. Returns what the viewer asked the app to do, if anything.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        presenter: &VideoPresenter,
        reduce_motion: bool,
    ) -> Option<PlayerAction> {
        if reduce_motion {
            ui.style_mut().animation_time = 0.;
        }
        if self.last_save.elapsed().as_secs() >= 10 {
            self.save();
        }
        if !self.segments_asked {
            let dur = self
                .handle
                .as_ref()
                .map_or(0., |h| h.state_arc().duration_secs);
            self.ask_segments(dur, ui.ctx());
        }
        // Pausing writes progress at once: an app killed while paused keeps its place.
        let paused_now = self.seen && self.handle.as_ref().is_some_and(|h| h.state_arc().paused);
        if pause_flush(self.was_paused, paused_now) {
            self.save();
        }
        self.was_paused = paused_now;
        let handle = self.handle.as_ref().unwrap();
        let state = handle.state_arc();
        let s = &*state;
        if let Some(msg) = self.online.poll(handle) {
            self.flash = Some((msg, Instant::now() + FLASH));
        }
        // A recoverable engine problem: playback goes on, so at most a short line.
        if s.warning != self.last_warning {
            self.last_warning.clone_from(&s.warning);
            if let Some(msg) = s
                .warning
                .as_deref()
                .and_then(|w| warning_notice(w, self.seen))
            {
                self.flash = Some((msg.to_owned(), Instant::now() + FLASH));
            }
        }
        // The sleep timer pauses once, then is gone.
        match self.sleep {
            Some(SleepTimer::Until(at, _)) if Instant::now() >= at => {
                self.sleep = None;
                if !s.paused {
                    let _ = handle.send(Cmd::Pause);
                }
            }
            Some(SleepTimer::EndOfVideo) if s.ended => {
                self.sleep = None;
            }
            _ => {}
        }
        // Android Picture-in-Picture: poll window state & sync Android 12+ auto-enter params.
        #[cfg(target_os = "android")]
        {
            let poll_every = if self.in_pip {
                Duration::from_millis(120)
            } else {
                Duration::from_millis(250)
            };
            if self.last_pip_check.elapsed() >= poll_every {
                self.last_pip_check = Instant::now();
                self.in_pip = crate::android::is_in_pip();
            }
            let playing = self.seen && !s.paused && !s.ended;
            if self.last_pip_playing != Some(playing) {
                self.last_pip_playing = Some(playing);
                let (w, h) = if s.width > 0 && s.height > 0 {
                    (s.width as i32, s.height as i32)
                } else {
                    (16, 9)
                };
                crate::android::update_pip(playing, w, h);
            }
        }
        if let Some(prev) = self.previous_position.replace(s.position_secs) {
            self.watched += played_delta(prev, s.position_secs);
        }
        // Settings' audio and automatic subtitle rules, once the tracks are known.
        if !self.languages_applied && s.loaded && !s.audio_tracks.is_empty() {
            self.languages_applied = true;
            if let Some(tid) = self.audio_language.as_deref().and_then(|l| {
                playback::config::preferred_audio_track(&s.audio_tracks, s.selected_audio_id, l)
            }) {
                let _ = handle.send(Cmd::SelectAudio(tid));
            }
            if !s.using_external_subtitle {
                let target_lang = self
                    .subtitle_language
                    .as_deref()
                    .or(self.audio_language.as_deref())
                    .and_then(crate::addons::language);
                match playback::config::auto_subtitle_plan(
                    &s.audio_tracks,
                    &s.subtitle_tracks,
                    self.audio_language.as_deref(),
                    self.subtitle_language.as_deref(),
                ) {
                    playback::config::SubtitlePlan::Nothing => {}
                    playback::config::SubtitlePlan::Off => {
                        self.online.cancel_selection();
                        let _ = handle.send(Cmd::SetSubtitleEnabled(false));
                        if s.selected_subtitle_id.is_some() {
                            let _ = handle.send(Cmd::SelectSubtitle(None));
                        }
                    }
                    playback::config::SubtitlePlan::Embedded(tid) => {
                        self.online.cancel_selection();
                        let _ = handle.send(Cmd::SelectSubtitle(Some(tid)));
                        let _ = handle.send(Cmd::SetSubtitleEnabled(true));
                        let label = target_lang.map_or("On", |l| l.label);
                        self.flash = Some((format!("Subtitles: {label}"), Instant::now() + FLASH));
                    }
                    playback::config::SubtitlePlan::EmbeddedForced(tid) => {
                        self.online.cancel_selection();
                        let _ = handle.send(Cmd::SelectSubtitle(Some(tid)));
                        let _ = handle.send(Cmd::SetSubtitleEnabled(true));
                        let label = target_lang.map_or("On", |l| l.label);
                        self.flash = Some((
                            format!("Subtitles: {label} (forced)"),
                            Instant::now() + FLASH,
                        ));
                    }
                    playback::config::SubtitlePlan::Download => {
                        if let (Some((media, video)), Some(lang)) = (&self.source, target_lang) {
                            self.online.auto_download(
                                &media.kind,
                                video,
                                lang.key,
                                lang.label,
                                false,
                                ui.ctx(),
                            );
                        }
                    }
                    playback::config::SubtitlePlan::DownloadForced => {
                        self.online.cancel_selection();
                        let _ = handle.send(Cmd::SetSubtitleEnabled(false));
                        if s.selected_subtitle_id.is_some() {
                            let _ = handle.send(Cmd::SelectSubtitle(None));
                        }
                        if let (Some((media, video)), Some(lang)) = (&self.source, target_lang) {
                            self.online.auto_download(
                                &media.kind,
                                video,
                                lang.key,
                                lang.label,
                                true,
                                ui.ctx(),
                            );
                        }
                    }
                }
            }
        }
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        // The picture fills the whole window; the controls keep clear of the status bar,
        // cutout and gesture bar over an edge-to-edge window (zero on desktop).
        let bars_in = crate::glass::system_insets(&ctx);
        let safe = bars_in.shrink(rect);
        let segments = self.segments(&s.chapters, s.duration_secs);
        if self.next_episode.is_none() && !self.lineup.episodes.is_empty() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            self.next_episode = Some(self.lineup.episodes.next(now));
        }
        let next_episode = self.next_episode.clone().flatten();
        let next_clip = self.lineup.clips.next();
        // What the viewer asked for this frame, handed to the app at the end.
        let mut action: Option<(PlayerAction, &'static str)> = None;
        // macOS: tell the video layer how the picture is fitted; with subtitles on, pictures
        // keep waking the UI (they change with the pictures).
        #[cfg(target_os = "macos")]
        if presenter.set_under_layer_view(self.fit, s.subtitle_enabled) {
            ctx.request_repaint();
        }
        // A platform layer under the UI shows the picture (Windows: a Direct3D 11 swap chain,
        // macOS: the system video layer): its rectangle stays fully transparent, and the layer
        // paints its own black around the picture.
        let under_layer = presenter.under_layer_active();
        if !under_layer {
            ui.painter().rect_filled(rect, 0, C::BLACK);
        }
        // The picture first, under everything else: the GL presenter draws
        // over the whole framebuffer (letterbox bars included) on every
        // repaint, black until the first picture arrives.
        // Android: while the decoder renders into the layer under the window, the picture's
        // rectangle is left transparent instead (`VideoPresenter::under_layer_active`).
        #[cfg(target_os = "android")]
        let under_layer = self.layer.frame(&ctx, presenter, handle, s, self.fit);
        if under_layer {
            // Nothing to draw: the display composes the picture itself.
            #[cfg(not(target_os = "android"))]
            if presenter.under_layer_view(self.fit) {
                ctx.request_repaint();
            }
        } else if let Some(cb) = presenter.paint_callback(ctx.screen_rect(), self.fit, s.paused) {
            ctx.layer_painter(egui::LayerId::background()).add(cb);
            if presenter.wants_repaint() {
                ctx.request_repaint();
            }
        } else {
            // No EGL here (GLX, Windows): the CPU picture as an egui texture.
            if let Some(picture) = presenter.take_fallback_rgba(FALLBACK_MAX_WIDTH) {
                show_fallback(&mut self.fallback, &ctx, picture);
            }
            if let Some(f) = &self.fallback {
                let at = fitted_rect(rect, f.display_aspect, self.fit);
                ui.painter().with_clip_rect(rect).image(
                    f.texture.id(),
                    at,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    C::WHITE,
                );
            }
        }
        // Touch brightness: a dim layer over the picture, under captions and the HUD.
        if let Some(a) = dim_alpha(self.brightness) {
            ui.painter().rect_filled(rect, 0, C::from_black_alpha(a));
        }
        // Build the shader programs of the stream's transfer before its
        // first picture, once the engine has read it.
        if !self.warmed && !self.seen && s.width > 0 {
            self.warmed = true;
            presenter.warm_up(s.transfer);
        }
        let counters = presenter.counters();
        if !self.seen
            && (counters.uploaded > 0
                || presenter.has_frame()
                || self.fallback.is_some()
                || under_layer)
        {
            self.seen = true;
            // How this stream reaches the screen: zero-copy or copied, HDR or tone-mapped, why.
            #[cfg(windows)]
            eprintln!("{}", presenter.video_path_line(s.transfer));
            if let Some(p) = self.profile.as_mut() {
                p.begin(handle, s);
            }
        }
        // Pictures keep failing to draw and none ever showed: give up.
        self.failed = counters.drawn == 0
            && counters.import_failures + counters.unsupported >= FAILED_PICTURES;
        if let Some(p) = self.profile.as_mut() {
            p.sample(presenter, counters.uploaded);
        }
        // The picture is the bottom-most interactive surface: the HUD widgets
        // are created after it, so they win wherever they overlap.
        let picture = ui.interact(rect, ui.id().with("hud-picture"), egui::Sense::CLICK);
        let send = |c| {
            let _ = handle.send(c);
        };
        let key = |k| ctx.input(|i| i.key_pressed(k));
        let hid = ui.id().with("hud");
        let id = move |n: &str| hid.with(n);
        let tv = crate::is_tv();
        let focused = ctx.memory(|m| m.focused());
        // A television's remote drives the player's own TV controls (see `tv`), unless a
        // panel, a wait or an error has the screen.
        let tv_live = tv
            && self.menu.is_none()
            && self.busy.is_none()
            && !self.failed
            && !self.in_pip
            && !fatal_error(s.error.as_deref());
        let mut tv_outs = vec![];
        if tv_live {
            let presses = ctx.input_mut(|i| tv::take_presses(&mut i.events));
            let time = ctx.input(|i| i.time);
            let now = tv::Now {
                visible: self.visible,
                position: self.pending_seek.map_or(s.position_secs, |p| p.0),
                duration: s.duration_secs,
                time,
            };
            for p in presses {
                tv_outs.extend(self.remote.press(p, now));
            }
            if let Some(v) = self.remote.settle(time) {
                tv_outs.push(tv::Out::Seek(v));
            }
            if self.remote.scrub.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        } else if !tv || self.menu.is_none() {
            self.remote.cancel();
        }
        let (plain, pressed) = ctx.input(|i| {
            let m = i.modifiers;
            (
                !(m.ctrl || m.alt || m.command || m.mac_cmd),
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { pressed: true, .. })),
            )
        });
        // On a TV the press that wakes a hidden HUD only shows it: never OK blind.
        let blind = tv && pressed && !self.visible;
        let gate = key_gate(focused.is_some(), self.menu.is_some(), plain, tv, blind);
        // Seeks of this frame: relative steps add up, absolute targets win.
        let mut nudge = 0.;
        let mut seek_abs: Option<f64> = None;
        // Space, K and a click on the picture play again from the start once the film ended.
        let toggle = |seek_abs: &mut Option<f64>| match toggle_or_replay(s.ended) {
            Some(v) => {
                *seek_abs = Some(v);
                send(Cmd::Play)
            }
            None => send(Cmd::TogglePause),
        };
        if gate.pause && key(Key::Space) {
            toggle(&mut seek_abs)
        }
        let mut tv_prompt = false;
        for o in tv_outs {
            match o {
                tv::Out::Show => {
                    self.last_input = Instant::now();
                    self.tap_hidden = false;
                }
                tv::Out::Hide => self.tap_hidden = true,
                tv::Out::Toggle => toggle(&mut seek_abs),
                tv::Out::Seek(v) => seek_abs = Some(v),
                tv::Out::Open(i) => {
                    if let Some((m, r)) = self.remote.orbs.get(i).copied() {
                        self.menu = Some(m);
                        self.menu_anchor = r;
                        self.menu_keyboard = true;
                        self.menu_focus_row = true;
                    }
                }
                tv::Out::Prompt => tv_prompt = true,
            }
        }
        if gate.seek {
            if key(Key::ArrowLeft) {
                nudge -= KEY_SEEK;
            }
            if key(Key::ArrowRight) {
                nudge += KEY_SEEK;
            }
            // Chapter keys (and the remote's page keys): previous / next chapter.
            for (k, forward) in [(Key::PageUp, false), (Key::PageDown, true)] {
                if key(k) {
                    if let Some(v) = chapter_step(&s.chapters, s.position_secs, forward) {
                        seek_abs = Some(v);
                    }
                }
            }
            if key(Key::Home) {
                seek_abs = Some(0.);
            }
        }
        let mut full = false;
        let mut cycle_fit = false;
        if gate.letters {
            if key(Key::M) {
                send(Cmd::ToggleMute)
            }
            // K / J / L: pause, back and forward, as most players read them.
            if gate.pause && key(Key::K) {
                toggle(&mut seek_abs)
            }
            if focused.is_none() {
                if key(Key::J) {
                    nudge -= KEY_SEEK;
                }
                if key(Key::L) {
                    nudge += KEY_SEEK;
                }
            }
            if key(Key::C) {
                let (enable, next) = subtitle_key(
                    s.subtitle_enabled,
                    s.selected_subtitle_id.is_some() || s.using_external_subtitle,
                );
                // Like picking a row: a download still on its way is dropped.
                self.online.cancel_selection();
                if enable {
                    send(Cmd::SetSubtitleEnabled(true))
                }
                if next {
                    send(Cmd::NextSubtitleTrack)
                }
            }
            if key(Key::I) {
                if ctx.input(|i| i.modifiers.shift) {
                    self.stats.toggle_expanded();
                } else {
                    self.stats.toggle();
                }
            }
            if key(Key::B) {
                let (next_mark, cmd) = step_ab_loop(self.ab_mark, s.ab_loop, s.position_secs);
                self.ab_mark = next_mark;
                let long_pos = s.duration_secs >= 3600.;
                if let Some(range) = cmd {
                    send(Cmd::SetAbLoop(range));
                    let label = match range {
                        Some((a, b)) => {
                            format!("A-B {} - {}", clock(a, long_pos), clock(b, long_pos))
                        }
                        None => "A-B loop off".to_owned(),
                    };
                    self.flash = Some((label, Instant::now() + OSD));
                } else if let Some(a) = next_mark {
                    self.flash = Some((
                        format!("A {} ...", clock(a, long_pos)),
                        Instant::now() + OSD,
                    ));
                }
                ctx.request_repaint();
            }
            // One picture at a time while paused.
            if s.paused && key(Key::Period) {
                send(Cmd::StepFrame)
            }
            if s.paused && key(Key::Comma) {
                send(Cmd::StepFrameBackward)
            }
            if key(Key::Z) {
                cycle_fit = true;
            }
            full = key(Key::F);
        }
        // Directional entry into the HUD: TV arrows (and the waking press) and
        // desktop Up/Down land on the last focused control, else on Play.
        if focused.is_none() && self.menu.is_none() && !tv_live {
            let vertical = key(Key::ArrowUp) || key(Key::ArrowDown);
            let arrows = vertical || key(Key::ArrowLeft) || key(Key::ArrowRight);
            if (tv && (arrows || blind)) || (!tv && vertical) {
                self.want_focus = Some(self.hud_focus.unwrap_or_else(|| id("play")));
            }
        }
        if ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::Touch { .. }))
        }) {
            self.touch = true;
        }
        // ---- Touch gestures on the picture: only presses the picture itself received (never a
        // HUD control, the seek bar, a sheet or a prompt), and never while a sheet is open or
        // the player waits on a new session.
        let mut gestured = false;
        if self.touch && !self.in_pip && self.menu.is_none() && self.busy.is_none() {
            let (time, origin, latest, down) = ctx.input(|i| {
                (
                    i.time,
                    i.pointer.press_origin(),
                    i.pointer.latest_pos(),
                    i.pointer.any_down(),
                )
            });
            if self.swallow_click {
                // The touch that dismissed a sheet is not a gesture, until it lifts.
                if !down {
                    self.swallow_click = false;
                }
            } else if !self.gestures.pressing() {
                if picture.is_pointer_button_down_on() {
                    if let Some(o) = origin.or(latest) {
                        self.gestures.press(o, time, rect);
                    }
                } else if picture.clicked() {
                    // Pressed and released inside one frame.
                    if let Some(o) = picture.interact_pointer_pos() {
                        self.gestures.press(o, time, rect);
                    }
                }
            }
            if self.gestures.pressing() {
                gestured = true;
                let mut events: Vec<Gesture> = Vec::with_capacity(2);
                events.extend(latest.and_then(|p| self.gestures.moved(p)));
                if !down {
                    events.extend(self.gestures.release(time));
                }
                let shown_now = self.pending_seek.map_or(s.position_secs, |p| p.0);
                let now = Instant::now();
                for g in events {
                    match g {
                        Gesture::Tap => {
                            self.hud_before_tap = Some(self.visible);
                            (self.last_input, self.tap_hidden) = hud_after_tap(!self.visible, now);
                        }
                        Gesture::SeekTap { forward, count } => {
                            nudge += if forward { KEY_SEEK } else { -KEY_SEEK };
                            // The first tap of the double tap toggled the HUD: put it back.
                            if count == 1 {
                                if let Some(was) = self.hud_before_tap.take() {
                                    (self.last_input, self.tap_hidden) = hud_after_tap(was, now);
                                }
                            }
                            self.ripple = Some(Ripple {
                                forward,
                                count,
                                at: now,
                            });
                        }
                        Gesture::Drag { kind, amount, done } => {
                            let start = match kind {
                                DragKind::Scrub => shown_now,
                                DragKind::Volume if s.muted => 0.,
                                DragKind::Volume => s.volume,
                                DragKind::Brightness => f64::from(self.brightness),
                            };
                            let d = *self.drag.get_or_insert(DragState {
                                from: start,
                                sent: start,
                                unmuted: false,
                            });
                            match kind {
                                DragKind::Scrub => {
                                    let to =
                                        gestures::scrub_target(d.from, amount, s.duration_secs);
                                    self.scrub_preview = (!done).then_some((to, to - d.from));
                                    if done && (to - d.from).abs() >= 0.5 {
                                        seek_abs = Some(to);
                                    }
                                }
                                DragKind::Volume => {
                                    let v = gestures::drag_volume(d.from, amount, VOLUME_MAX);
                                    let mut next = d;
                                    if s.muted && v > 0. && !d.unmuted {
                                        send(Cmd::ToggleMute);
                                        next.unmuted = true;
                                    }
                                    if (v - d.sent).abs() >= 0.005 || (done && v != d.sent) {
                                        send(Cmd::SetVolume(v));
                                        next.sent = v;
                                    }
                                    self.drag = Some(next);
                                    self.level_pill = Some((kind, v as f32, now + LEVEL_PILL));
                                }
                                DragKind::Brightness => {
                                    let b = gestures::drag_brightness(d.from as f32, amount);
                                    self.brightness = b;
                                    BRIGHTNESS.store(b.to_bits(), Relaxed);
                                    self.level_pill = Some((kind, b, now + LEVEL_PILL));
                                }
                            }
                            if done {
                                self.drag = None;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            }
        } else if self.gestures.cancel().is_some() {
            self.drag = None;
            self.scrub_preview = None;
        }
        if !self.touch && ctx.input(|i| i.pointer.any_pressed()) {
            // The press that wakes a hidden HUD must not also pause playback.
            self.swallow_click = !self.visible;
            self.wake_press = !self.visible;
        }
        let fatal = fatal_error(s.error.as_deref());
        let hud = Hud::new(rect.width(), self.touch, tv, self.light);
        let pointer_in_hud = !self.touch
            && ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| rect.contains(p) && hud.holds(rect, p));
        let engaged = self.visible
            && (pointer_in_hud || self.menu.is_some() || ctx.input(|i| i.pointer.any_down()));
        let (pointer_moved, key_input) = ctx.input(|i| {
            (
                i.pointer.delta().length_sq() > 0.0 || i.pointer.any_pressed(),
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { .. })),
            )
        });
        // A touch on the picture is a gesture: it shows or hides the HUD by itself.
        // A television's presses show the controls themselves (see `tv`): Back's own
        // events must not bring back what it just put away.
        if (key_input && !tv_live) || (!gestured && (engaged || pointer_moved)) {
            self.last_input = Instant::now();
            self.tap_hidden = false;
        }
        let forced = self.failed
            || fatal
            || self.busy.is_some()
            || self.menu.is_some()
            || self.remote.scrub.is_some();
        let idle = if tv { tv::IDLE } else { HUD_IDLE };
        let mut controls = !self.in_pip
            && (forced
                || (!self.tap_hidden && (s.paused || s.ended || self.last_input.elapsed() < idle)));
        let esc = key(Key::Escape);
        let mut close = esc && self.menu.is_none();
        // A television's Back puts the controls away before it leaves.
        if tv_live && close && controls {
            close = false;
            self.remote.cancel();
            self.tap_hidden = true;
            controls = false;
        }
        self.visible = controls;
        if esc {
            if let Some(m) = self.menu.take() {
                if self.menu_keyboard && !tv {
                    self.want_focus = Some(menu_button(hid, m));
                }
            }
        }
        let t = if self.in_pip {
            0.0
        } else {
            ctx.animate_bool_with_time_and_easing(
                egui::Id::new("veylo-hud-fade"),
                controls,
                if reduce_motion { 0. } else { 0.2 },
                egui::emath::easing::cubic_out,
            )
        };
        // A wake-up click or a click that dismissed a menu never pauses. Touch taps belong to
        // the gestures (they show or hide the HUD).
        if !self.touch && picture.clicked() {
            if !std::mem::take(&mut self.swallow_click) {
                toggle(&mut seek_abs);
            } else if std::mem::take(&mut self.wake_press) {
                // The HUD's buttons did not exist yet under this click: the one
                // that appears there takes it on the HUD's first frame.
                self.wake_at = picture.interact_pointer_pos().map(|p| (p, Instant::now()));
            }
        }
        if !self.touch && picture.double_clicked() {
            full = true;
        }
        if t == 0.0
            && !s.paused
            && self.seen
            && ctx.pointer_latest_pos().is_some_and(|p| rect.contains(p))
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if self.pending_seek.is_some_and(|(v, at)| {
            seek_settled(v, s.position_secs, s.buffering, s.ended, at.elapsed())
        }) {
            self.pending_seek = None;
        }
        let shown_pos = self.pending_seek.map_or(s.position_secs, |p| p.0);
        let long = s.duration_secs >= 3600.;
        let speed_label = format!("{}×", s.speed);
        let mut avail = avail(s, self.source.is_some(), cfg!(target_os = "android"));
        avail.sources = self.lineup.sources.has_alternatives();
        avail.episodes = self.lineup.episodes.len() > 1;
        avail.clips = self.lineup.clips.has_alternatives();
        avail.picture = presenter.has_gl_renderer();
        avail.pip = pip_supported();
        avail.next = if next_episode.is_some() {
            Some(NextKind::Episode)
        } else if next_clip.is_some() {
            Some(NextKind::Clip)
        } else {
            None
        };
        let dead = self.failed || fatal || s.ended && !self.seen;
        // Why it failed, in fixed English: never the engine's own text (it can carry a link).
        let kind = if fatal {
            playback::classify_error(s.error.as_deref().unwrap_or_default())
        } else if self.failed {
            playback::ErrorKind::UnsupportedCodec
        } else {
            playback::ErrorKind::OpenFailed
        };
        let next_source = self.lineup.sources.next();
        // Zero-copy pictures that never drew (every refused picture was one): the same source
        // opens again once with CPU pictures before any other source is tried.
        if self.failed
            && !self.seen
            && !self.fallback_tried
            && self.busy.is_none()
            && dmabuf_retry(self.dmabuf, counters)
        {
            self.fallback_tried = true;
            presenter.skip_dmabuf_once();
            action = Some((PlayerAction::Retry { at: self.start }, "Opening again…"));
        }
        // A source that never showed a picture falls through to the next one once, by itself.
        if dead
            && !self.seen
            && !self.fallback_tried
            && self.busy.is_none()
            && playback::should_try_next_source(kind)
        {
            if let Some(choice) = next_source.clone() {
                self.fallback_tried = true;
                action = Some((
                    PlayerAction::SwitchSource {
                        choice: Box::new(choice),
                        at: self.start,
                    },
                    "Trying the next source…",
                ));
            }
        }
        // Waiting on data: an arc turns where the centre play sits. Only while the
        // film is actually waiting; it stops repainting the moment it is not.
        let waiting = self.busy.is_some()
            || (!dead && (!self.seen || (s.buffering && !s.paused && !s.ended)));
        // The one message the player shows by itself is laid out first: the
        // transport moves down to make room for it.
        let notice = (dead && self.busy.is_none() && action.is_none()).then(|| {
            let hint = match &self.flash {
                Some((m, _)) => m.clone(),
                None => kind.message().to_owned(),
            };
            let mut buttons = vec![NoticeButton::Retry];
            if next_source.is_some() {
                buttons.push(NoticeButton::Switch);
            }
            buttons.push(NoticeButton::Close);
            Notice::new(ui, safe, &hud, &hint, &buttons)
        });
        if notice.is_some() && !self.notice_shown && tv {
            // A remote lands on Retry; a press never acts blind.
            self.want_focus = Some(hid.with(NoticeButton::Retry.key()));
        }
        self.notice_shown = notice.is_some();
        let (notice_y, centre_y) = match &notice {
            Some(n) => {
                let top = (safe.center().y - (n.size.y + 108. * hud.u) / 2.)
                    .max(safe.top() + hud.m + hud.orb + 8. * hud.u);
                (top + n.size.y / 2., top + n.size.y + 66. * hud.u)
            }
            None => (0., safe.center().y),
        };
        // The bars anchor to the window (safe area) edges, as in the Flutter
        // client: over a letterboxed film they sit on the black bands.
        let mut plan = (t > 0.0).then(|| hud_plan(ui, safe, &hud, long, centre_y, avail));
        let lift = plan
            .as_ref()
            .map_or(0., |p| (rect.bottom() - p.top + 14. - 35.).max(0.) * t);
        if let Some(p) = plan.as_mut() {
            p.ease(t, &hud);
        }
        // Disabled subtitles hide picture cues too, and the last cue's texture
        // is released instead of lingering on screen.
        let bitmap = (s.subtitle_enabled && s.subtitle_bitmap_id != 0)
            .then(|| handle.subtitle_bitmap_arc())
            .flatten()
            .filter(|b| b.width > 0 && b.height > 0 && b.video_width > 0 && b.video_height > 0);
        if bitmap.is_none() {
            self.bitmap = None;
        }
        if let Some(bitmap) = bitmap {
            if self.bitmap.as_ref().is_none_or(|(id, _)| *id != bitmap.id) {
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [bitmap.width as usize, bitmap.height as usize],
                    &bitmap.rgba,
                );
                self.bitmap = Some((
                    bitmap.id,
                    ctx.load_texture("subtitle", img, Default::default()),
                ));
            }
            if let Some((_, tex)) = &self.bitmap {
                let base = egui::vec2(bitmap.video_width as f32, bitmap.video_height as f32);
                let ratios = rect.size() / base;
                let scale = match self.fit {
                    FitMode::Fit => egui::Vec2::splat(ratios.min_elem()),
                    FitMode::Fill => egui::Vec2::splat(ratios.max_elem()),
                    FitMode::Stretch => ratios,
                };
                let start = rect.center() - base * scale * 0.5
                    + egui::vec2(bitmap.x as f32, bitmap.y as f32) * scale;
                let mut at = egui::Rect::from_min_size(start, tex.size_vec2() * scale);
                // Picture cues rise above the HUD like text cues do.
                let limit = rect.bottom() - lift - 8.;
                if lift > 0. && at.bottom() > limit {
                    at = at.translate(egui::vec2(
                        0.,
                        -(at.bottom() - limit).min((at.top() - rect.top()).max(0.)),
                    ));
                }
                ui.painter().image(
                    tex.id(),
                    at,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    C::WHITE,
                );
            }
        }
        if s.subtitle_enabled {
            // Every region where it asked to be: a sign at the top beside
            // dialogue at the bottom, a left- or right-anchored line, an
            // explicit position. The picture the positions refer to is the
            // displayed video.
            let picture = fitted_rect(rect, s.width as f32 / s.height.max(1) as f32, self.fit);
            if s.subtitle_regions.is_empty() {
                if let Some(text) = s.subtitle_text.as_deref() {
                    self.appearance.captions.paint(ui, rect, text, lift);
                }
            }
            for region in &s.subtitle_regions {
                self.appearance.captions.paint_placed(
                    ui,
                    rect,
                    picture,
                    &region.text,
                    &region.placement,
                    lift,
                );
            }
        }
        if let Some(n) = &notice {
            match n.show(ui, egui::pos2(safe.center().x, notice_y), &hud, hid) {
                Some(NoticeButton::Retry) => {
                    action = Some((
                        PlayerAction::Retry {
                            at: if self.seen { shown_pos } else { self.start },
                        },
                        "Opening again…",
                    ))
                }
                Some(NoticeButton::Switch) => {
                    if let Some(choice) = next_source.clone() {
                        action = Some((
                            PlayerAction::SwitchSource {
                                choice: Box::new(choice),
                                at: if self.seen { shown_pos } else { self.start },
                            },
                            "Switching source…",
                        ))
                    }
                }
                Some(NoticeButton::Close) => close = true,
                None => {}
            }
        } else if waiting {
            let c = egui::pos2(safe.center().x, centre_y);
            spinner(ui.painter(), c, ctx.input(|i| i.time), &hud);
            let text: Option<&str> = match (self.busy, action.as_ref()) {
                (Some(b), _) => Some(b),
                (None, Some((_, b))) => Some(b),
                _ => (!self.seen).then_some("Loading picture…"),
            };
            if let Some(text) = text {
                note(ui.painter(), c + egui::vec2(0., 72. * hud.u), text, &hud);
            }
        }
        // A television has its own controls: a big bar, the times and a row of orbs.
        if tv && plan.is_some() {
            let shown = tv::Show {
                title: &self.title,
                meta: "",
                position: shown_pos,
                duration: s.duration_secs,
                speed: s.speed,
                paused: s.paused && !s.ended,
                t,
                lamp: hud.light,
                keys: self.menu.is_none(),
            };
            if self.remote.orbs.len() != tv::orbs(&avail).len()
                || self
                    .remote
                    .orbs
                    .iter()
                    .zip(tv::orbs(&avail))
                    .any(|(a, b)| a.0 != b)
            {
                self.remote.orbs = tv::orbs(&avail)
                    .into_iter()
                    .map(|m| (m, egui::Rect::NOTHING))
                    .collect();
                self.remote.orb = self
                    .remote
                    .orb
                    .map(|i| i.min(self.remote.orbs.len().saturating_sub(1)));
            }
            match tv::paint(ui, rect, &mut self.remote, &shown) {
                Some(tv::Click::Seek(v)) => seek_abs = Some(v),
                Some(tv::Click::Open(i)) => {
                    if let Some((m, r)) = self.remote.orbs.get(i).copied() {
                        self.remote.orb = Some(i);
                        self.menu = Some(m);
                        self.menu_anchor = r;
                        self.menu_keyboard = false;
                    }
                }
                None => {}
            }
        }
        if let Some(plan) = plan.as_ref().filter(|_| !tv) {
            let u = hud.u;
            // A click that woke the hidden HUD presses the button now under it.
            let woke = wake_point(self.wake_at.take(), Instant::now());
            let poked = |item: Item, r: egui::Rect| {
                takes_wake_click(item) && woke.is_some_and(|p| r.contains(p))
            };
            // Scrims: one soft band behind each bar and nothing between them.
            let band = 152. * u;
            scrim(
                ui.painter(),
                egui::Rect::from_min_size(
                    rect.left_top(),
                    egui::vec2(rect.width(), band + bars_in.top),
                ),
                true,
                0.58 * t,
            );
            let low = band.max(rect.bottom() - plan.top + 96. * u);
            scrim(
                ui.painter(),
                egui::Rect::from_min_max(
                    egui::pos2(rect.left(), rect.bottom() - low),
                    rect.right_bottom(),
                ),
                false,
                0.7 * t,
            );

            // Top: Back and the title lead to the film's page; the orbs on the
            // right open the chapter, speed, sleep, shortcut and detail sheets.
            let back_r = plan.back;
            let tx = back_r.right() + 10. * u;
            let mut title_end = plan.title_end;
            if let Some(timer) = self.sleep.filter(|_| !hud.compact) {
                let label = match timer {
                    SleepTimer::Until(at, _) => {
                        let left = at.saturating_duration_since(Instant::now()).as_secs_f64();
                        clock(left.ceil(), left >= 3600.)
                    }
                    SleepTimer::EndOfVideo => "End".to_owned(),
                };
                let (w, badge_r) = sleep_badge(
                    ui.painter(),
                    egui::pos2(title_end, back_r.center().y),
                    &label,
                    &hud,
                    t,
                );
                let badge_resp = ui
                    .interact(badge_r, id("sleep-badge"), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let badge_tip = format!("Sleep timer: {label}");
                badge_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &badge_tip)
                });
                crate::glass::orb_tip(ui, &badge_resp, badge_r, &badge_tip);
                if badge_resp.clicked() {
                    self.menu = if self.menu == Some(Menu::Sleep) {
                        None
                    } else {
                        self.menu_anchor = badge_r;
                        Some(Menu::Sleep)
                    };
                }
                title_end -= w + 8. * u;
            }
            let tw = (title_end - tx).max(40.);
            let title_size = if hud.compact { 19.5 } else { 22. * u };
            let g_title = clipped(
                ui,
                &self.title,
                head(title_size),
                tone(PEARL, t),
                tw,
                -0.02 * title_size,
            );
            let diag_snap = handle.diagnostics();
            let top_meta = build_top_meta(s, &diag_snap, &self.lineup);
            let g_meta = layout_top_meta(ui, &top_meta, tw, &hud, t);
            let total = g_title.size().y + g_meta.as_ref().map_or(0., |g| 2. * u + g.size().y);
            // The display face carries more space under its baseline than above its
            // capitals, so the stack is nudged up to centre on the Back orb optically.
            let mut ty = back_r.center().y - total / 2. - title_size * 0.15;
            let paint = ui.painter();
            let title_h = g_title.size().y;
            let title_w = g_title.size().x;
            paint.galley(egui::pos2(tx, ty), g_title, PEARL);
            ty += title_h + 2. * u;
            if let Some(g) = g_meta {
                paint.galley(egui::pos2(tx, ty), g, DUST);
            }
            // The title is part of the Back target (not a second tab stop).
            let strip = egui::Rect::from_min_max(
                egui::pos2(back_r.right(), back_r.top()),
                egui::pos2((tx + title_w).min(title_end), back_r.bottom()),
            );
            let strip_resp = ui
                .interact(strip, id("back-title"), egui::Sense::CLICK)
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let back = icon_button(
                ui,
                id("back"),
                back_r,
                &icons::ARROW_LEFT,
                "",
                "Back (Esc)",
                false,
                false,
                &hud,
                t,
            );
            if back.clicked() || strip_resp.clicked() {
                close = true;
            }
            // Back answers for the left half of the top bar and the first orb
            // on the right for the rest, so Up from the transport finds them.
            focus_span(
                ui,
                id("back"),
                egui::Rect::from_min_max(
                    egui::pos2(rect.left(), back_r.top()),
                    egui::pos2(plan.split, back_r.bottom()),
                ),
            );
            let first_top = plan
                .items
                .iter()
                .find(|(i, _)| i.zone() == Zone::Top)
                .map(|(i, _)| *i);
            // The seek bar is in the bottom zone too: the row starts after it.
            let first_bottom = plan
                .items
                .iter()
                .find(|(i, _)| i.zone() == Zone::Bottom && *i != Item::Seek)
                .map(|(i, _)| *i);

            // Drawn in the order Tab walks: top bar, transport, seek bar, then
            // the bottom row with mute and the volume slider last.
            for (item, r) in &plan.items {
                let (item, r) = (*item, *r);
                match item {
                    Item::Seek => {
                        let out = seek_bar(
                            ui,
                            id("seek"),
                            r,
                            shown_pos,
                            s.duration_secs,
                            s.buffered_ahead_secs,
                            &s.chapters,
                            &skip_marks(&segments, s.duration_secs),
                            long,
                            &hud,
                            t,
                        );
                        if let Some(v) = out.commit {
                            seek_abs = Some(v);
                        }
                        nudge += out.relative;
                        let shown = out.shown.unwrap_or(shown_pos);
                        let remaining = if s.duration_secs.is_finite() && s.duration_secs > 0. {
                            format!("-{}", clock(s.duration_secs - shown, long))
                        } else {
                            clock(s.duration_secs, long)
                        };
                        let font = strong(13. * u);
                        paint_figures(
                            ui.painter(),
                            plan.left.center(),
                            Align2::CENTER_CENTER,
                            &clock(shown, long),
                            &font,
                            tone(PEARL, t),
                        );
                        paint_figures(
                            ui.painter(),
                            plan.right.center(),
                            Align2::CENTER_CENTER,
                            &remaining,
                            &font,
                            tone(DUST, t),
                        );
                    }
                    Item::Play => {
                        let (ico, tip): (&'static Icon, &str) = if s.ended {
                            (&REPLAY, "Replay")
                        } else if s.paused {
                            (&icons::PLAY, "Play")
                        } else {
                            (&icons::PAUSE, "Pause")
                        };
                        let resp =
                            icon_button(ui, id("play"), r, ico, "", tip, false, true, &hud, t);
                        // Up from the seek bar lands on Play, not on a neighbour.
                        focus_span(ui, id("play"), r.with_max_y(r.bottom() + 10. * u));
                        if resp.clicked() {
                            // From the start, with the bar held at 0:00 until the engine
                            // reports it.
                            toggle(&mut seek_abs);
                        }
                    }
                    Item::Back10 | Item::Fwd10 => {
                        let (ico, tip, step): (&'static Icon, _, _) = if item == Item::Back10 {
                            (&icons::REWIND10, "Back 10 seconds", -KEY_SEEK)
                        } else {
                            (&icons::FORWARD10, "Forward 10 seconds", KEY_SEEK)
                        };
                        if icon_button(ui, id(item.key()), r, ico, "", tip, false, true, &hud, t)
                            .clicked()
                        {
                            nudge += step;
                        }
                    }
                    Item::Mute => {
                        let (ico, tip): (&'static Icon, &str) = if s.muted {
                            (&icons::MUTED, "Unmute (M)")
                        } else {
                            (&icons::AUDIO, "Mute (M)")
                        };
                        if icon_button(ui, id("mute"), r, ico, "", tip, false, false, &hud, t)
                            .clicked()
                            || poked(item, r)
                        {
                            send(Cmd::ToggleMute)
                        }
                    }
                    Item::Volume => {
                        if let Some(v) =
                            volume_slider(ui, id("volume"), r, s.volume, s.muted, &hud, t)
                        {
                            send(Cmd::SetVolume(v));
                        }
                    }
                    Item::Fit => {
                        // The mode itself, as a word: never a second corner-arrow
                        // glyph next to full screen's.
                        let word = fit_label_str(self.fit);
                        let tip = format!("Picture size: {word} (Z)");
                        cycle_fit |= word_button(ui, id("fit"), r, word, &tip, &hud, t).clicked()
                            || poked(item, r);
                    }
                    Item::Full => {
                        let (ico, tip): (&'static Icon, &str) = if self.fullscreen {
                            (&SHRINK, "Leave full screen (F)")
                        } else {
                            (&icons::EXPAND, "Full screen (F)")
                        };
                        full |= icon_button(
                            ui,
                            id("full"),
                            r,
                            ico,
                            "",
                            tip,
                            self.fullscreen,
                            false,
                            &hud,
                            t,
                        )
                        .clicked()
                            || poked(item, r);
                    }
                    Item::Next => {
                        let label = avail.next.map_or("Next", NextKind::label);
                        let resp = pill_button_alpha(
                            ui,
                            id("next"),
                            r,
                            &icons::NEXT,
                            label,
                            false,
                            false,
                            &hud,
                            t,
                        );
                        let tip = if next_episode.is_some() {
                            "Play the next episode (N)"
                        } else {
                            "Play the next clip (N)"
                        };
                        crate::glass::orb_tip(ui, &resp, r, tip);
                        if resp.clicked() {
                            if let Some(ep) = next_episode.clone() {
                                action = Some((
                                    PlayerAction::PlayEpisode(ep),
                                    "Opening the next episode…",
                                ));
                            } else if let Some(clip) = next_clip.clone() {
                                action =
                                    Some((PlayerAction::PlayClip(clip), "Opening the next clip…"));
                            }
                        }
                    }
                    Item::Pip => {
                        let resp = icon_button(
                            ui,
                            id("pip"),
                            r,
                            &icons::PIP,
                            "",
                            "Picture in picture",
                            false,
                            false,
                            &hud,
                            t,
                        );
                        let poke = poked(item, r);
                        if Some(item) == first_top {
                            focus_span(
                                ui,
                                resp.id,
                                egui::Rect::from_min_max(
                                    egui::pos2(plan.split.min(r.left()), r.top()),
                                    r.right_bottom(),
                                ),
                            );
                        }
                        if resp.clicked() || poke {
                            self.menu = None;
                            let (w, h) = if s.width > 0 && s.height > 0 {
                                (s.width as i32, s.height as i32)
                            } else {
                                (16, 9)
                            };
                            if enter_pip(w, h) {
                                self.in_pip = true;
                                self.tap_hidden = true;
                                ctx.request_repaint();
                            }
                        }
                    }
                    Item::Audio
                    | Item::Subtitles
                    | Item::Episodes
                    | Item::Clips
                    | Item::Sources
                    | Item::Chapters
                    | Item::Speed
                    | Item::Sleep
                    | Item::Picture
                    | Item::Shortcuts
                    | Item::Info => {
                        let Some(which) = item.menu() else { continue };
                        let open = self.menu == Some(which);
                        if open {
                            self.menu_anchor = r;
                        }
                        let lit = open
                            || (which == Menu::Sleep && self.sleep.is_some())
                            || (which == Menu::Picture
                                && (!self.appearance.picture.is_default()
                                    || !self.render_prefs.is_picture_default()));
                        let tip = match which {
                            Menu::Speed => format!("Playback speed ({speed_label})"),
                            Menu::Sleep => match self.sleep {
                                Some(SleepTimer::Until(at, _)) => format!(
                                    "Sleep timer: pauses in {}",
                                    time_left(at.saturating_duration_since(Instant::now()))
                                ),
                                Some(SleepTimer::EndOfVideo) => {
                                    "Sleep timer: end of current video".to_owned()
                                }
                                None => "Sleep timer: off".to_owned(),
                            },
                            Menu::Audio => match audio_now(s) {
                                Some(v) => format!("Audio: {v}"),
                                None => "Audio".to_owned(),
                            },
                            Menu::Subtitles => format!("Subtitles: {} (C)", subtitles_now(s)),
                            Menu::Chapters => match current_chapter(&s.chapters, shown_pos)
                                .map(|i| s.chapters[i].title.trim())
                                .filter(|n| !n.is_empty())
                            {
                                Some(n) => format!("Chapters: {n}"),
                                None => "Chapters".to_owned(),
                            },
                            Menu::Picture if lit && !open => "Picture: adjusted".to_owned(),
                            Menu::Details => "Details (I for stats)".to_owned(),
                            _ => which.title().to_owned(),
                        };
                        let resp = icon_button(
                            ui,
                            menu_button(hid, which),
                            r,
                            which.icon(),
                            "",
                            &tip,
                            lit,
                            false,
                            &hud,
                            t,
                        );
                        if Some(item) == first_top {
                            focus_span(
                                ui,
                                resp.id,
                                egui::Rect::from_min_max(
                                    egui::pos2(plan.split.min(r.left()), r.top()),
                                    r.right_bottom(),
                                ),
                            );
                        }
                        if resp.clicked() || poked(item, r) {
                            if open {
                                self.menu = None;
                            } else {
                                // Space/Enter on a focused button: rows take the keys.
                                self.menu = Some(which);
                                self.menu_anchor = r;
                                self.menu_keyboard = resp.has_focus();
                                self.menu_focus_row = self.menu_keyboard;
                            }
                        }
                    }
                }
                if Some(item) == first_bottom {
                    // Down from the seek bar lands on the first of the row.
                    focus_span(ui, id(item.key()), r.with_min_y(r.top() - 10. * u));
                }
            }
        }
        if let Some(plan) = plan.as_ref() {
            let u = hud.u;
            if let Some(menu) = self.menu {
                let online =
                    (menu == Menu::Subtitles && self.source.is_some()).then(|| OnlineView {
                        status: self.online.status().map(str::to_owned),
                        results: self.online.results(),
                        languages: self.online.languages(),
                        language: self.online.language().map(str::to_owned),
                    });
                let rows = match menu {
                    Menu::Audio => audio_rows(s),
                    Menu::Subtitles => {
                        let mut rows = subtitle_rows(s, online.as_ref());
                        // Text captions take a style; picture cues are drawn as they come.
                        if !s.subtitle_tracks.is_empty() || s.has_external_subtitle {
                            rows.extend(caption_rows(&self.appearance));
                        }
                        rows
                    }
                    Menu::Sources => choice_rows(self.lineup.sources.rows(), Act::Source),
                    Menu::Episodes => choice_rows(self.lineup.episodes.rows(), Act::Episode),
                    Menu::Clips => choice_rows(self.lineup.clips.rows(), Act::Clip),
                    Menu::Picture => {
                        let mut rows = picture_rows(&self.appearance, &self.render_prefs);
                        if crate::gpu::running() == Some(crate::gpu::Backend::Wgpu) {
                            // Only the GLES shader has these; on wgpu they would do nothing.
                            const GLES_ONLY: [&str; 4] = [
                                "Sharpness (CAS)",
                                "Deband",
                                "Dynamic peak",
                                "Contrast recovery",
                            ];
                            rows.retain(|r| !GLES_ONLY.contains(&r.label.as_str()));
                        }
                        rows
                    }
                    Menu::Chapters => chapter_rows(&s.chapters, shown_pos, long),
                    Menu::Speed => speed_rows(s.speed),
                    Menu::Sleep => sleep_rows(self.sleep.map(|t| match t {
                        SleepTimer::Until(at, m) => {
                            SleepView::Minutes(m, at.saturating_duration_since(Instant::now()))
                        }
                        SleepTimer::EndOfVideo => SleepView::EndOfVideo,
                    })),
                    Menu::Details => details_rows(s, &self.title, self.stats.visible),
                    Menu::Shortcuts => shortcut_rows(),
                };
                // One sheet floats over the bottom-right corner, above the whole
                // bottom block, whichever control opened it. A television's stands at the
                // right edge, inside the overscan margins, as tall as the rows need.
                let k = rect.height() / 1080.;
                let (pos, width, room) = if tv {
                    let pos = egui::pos2(rect.right() - 96. * k, rect.bottom() - 54. * k);
                    (pos, 760. * k, rect.height() - 108. * k)
                } else {
                    let pos = egui::pos2(safe.right() - hud.m, plan.top - 8. * u);
                    let ceiling = safe.top() + hud.m + hud.orb + 12. * u;
                    (
                        pos,
                        (rect.width() - 2. * hud.m).min(420. * u).max(150.),
                        pos.y - ceiling,
                    )
                };
                let out = sheet(
                    &ctx,
                    &hud,
                    menu.title(),
                    &rows,
                    pos,
                    width,
                    room,
                    self.menu_anchor,
                    &mut self.menu_keyboard,
                    &mut self.menu_focus_row,
                );
                if out.close || out.outside {
                    if let Some(m) = self.menu.take() {
                        if !out.outside && self.menu_keyboard && !tv {
                            self.want_focus = Some(menu_button(hid, m));
                        }
                    }
                    // The press that dismissed the sheet never reaches the picture.
                    self.swallow_click = out.outside;
                    self.wake_press = false;
                }
                // Applied once the rows are drawn: they were built from this
                // frame's state, and some acts change the session itself.
                for act in out.acts {
                    match act {
                        Act::Audio(tid) => send(Cmd::SelectAudio(tid)),
                        Act::SubOff => {
                            self.online.cancel_selection();
                            // `SelectSubtitle(None)` keeps a downloaded file on screen.
                            if s.using_external_subtitle {
                                send(Cmd::SetSubtitleEnabled(false));
                            }
                            send(Cmd::SelectSubtitle(None))
                        }
                        Act::Sub(tid) => {
                            self.online.cancel_selection();
                            if !s.subtitle_enabled {
                                send(Cmd::SetSubtitleEnabled(true));
                            }
                            send(Cmd::SelectSubtitle(Some(tid)))
                        }
                        Act::Speed(v) => send(Cmd::SetSpeed(v)),
                        Act::Volume(v) => send(Cmd::SetVolume(v)),
                        Act::AudioDelay(v) => send(Cmd::SetAudioDelay(v)),
                        Act::SubDelay(v) => send(Cmd::SetSubtitleDelay(v)),
                        Act::Boost(db) => send(Cmd::SetAudioDsp(AudioDspSettings {
                            dialogue_boost_db: db,
                            ..s.audio_dsp
                        })),
                        Act::Night(on) => send(Cmd::SetAudioDsp(AudioDspSettings {
                            night_mode: on,
                            ..s.audio_dsp
                        })),
                        Act::Spatial(on) => send(Cmd::SetAudioDsp(AudioDspSettings {
                            spatial_audio: on,
                            ..s.audio_dsp
                        })),
                        Act::ReplayGain(db) => {
                            let db = db.clamp(MIN_REPLAY_GAIN_DB, MAX_REPLAY_GAIN_DB);
                            backend::update_settings(|st| st.rust_replay_gain_db = db);
                            send(Cmd::SetAudioDsp(AudioDspSettings {
                                replay_gain_db: db,
                                ..s.audio_dsp
                            }));
                        }
                        Act::EqPreset(gains) => {
                            let gains = gains.map(|g| {
                                if g.is_finite() {
                                    g.clamp(MIN_EQ_GAIN_DB, MAX_EQ_GAIN_DB)
                                } else {
                                    0.0
                                }
                            });
                            backend::update_settings(|st| st.rust_eq_gains_db = gains);
                            send(Cmd::SetAudioDsp(AudioDspSettings {
                                eq_gains_db: gains,
                                ..s.audio_dsp
                            }));
                        }
                        Act::Seek(v) => {
                            seek_abs = Some(seek_target(v, 0., s.duration_secs).unwrap_or(v))
                        }
                        Act::Sleep(m) => {
                            self.sleep = m.map(|m| {
                                SleepTimer::Until(
                                    Instant::now() + Duration::from_secs(60 * u64::from(m)),
                                    m,
                                )
                            })
                        }
                        Act::SleepEndOfVideo => {
                            self.sleep = Some(SleepTimer::EndOfVideo);
                        }
                        Act::Stats => self.stats.toggle(),
                        Act::StatsExpanded => {
                            self.stats.open_expanded();
                        }
                        Act::Render(ra) => {
                            let msg = apply_render_action(&mut self.render_prefs, ra);
                            self.render_prefs
                                .persist_and_apply(presenter, &self.appearance);
                            if !dead {
                                self.flash = Some((msg, Instant::now() + OSD));
                            }
                            ctx.request_repaint();
                        }
                        Act::ResetAllPicture => {
                            let app_eff = self.appearance.apply(appearance::Action::ResetPicture);
                            let pref_changed = !self.render_prefs.is_picture_default();
                            if pref_changed {
                                self.render_prefs.reset_picture();
                            }
                            if app_eff != appearance::Effect::None || pref_changed {
                                self.render_prefs
                                    .persist_and_apply(presenter, &self.appearance);
                                if !dead {
                                    self.flash =
                                        Some(("Picture reset".to_owned(), Instant::now() + OSD));
                                }
                                ctx.request_repaint();
                            }
                        }
                        Act::Search => {
                            if let Some((media, video)) = &self.source {
                                self.online.search(&media.kind, video, &ctx);
                            }
                        }
                        Act::Online(i) => self.online.select(i, &ctx),
                        Act::Lang(l) => self.online.set_language(l),
                        Act::Look(a) => {
                            let effect = self.appearance.apply(a);
                            if effect != appearance::Effect::None && !dead {
                                // The OSD line the stepper's change reads as.
                                self.flash =
                                    Some((self.appearance.notice(a), Instant::now() + OSD));
                            }
                            if effect == appearance::Effect::Picture {
                                presenter
                                    .set_settings(self.appearance.apply_to(presenter.settings()));
                                // A paused picture shows the new levels at once.
                                ctx.request_repaint();
                            }
                        }
                        Act::Source(i) => {
                            if self.lineup.sources.current() != Some(i) {
                                if let Some(choice) = self.lineup.sources.get(i) {
                                    action = Some((
                                        PlayerAction::SwitchSource {
                                            choice: Box::new(choice),
                                            at: shown_pos,
                                        },
                                        "Switching source…",
                                    ));
                                }
                            }
                        }
                        Act::Episode(i) => {
                            if self.lineup.episodes.current() != Some(i) {
                                if let Some(ep) = self.lineup.episodes.choose(i) {
                                    action = Some((
                                        PlayerAction::PlayEpisode(ep),
                                        "Opening the episode…",
                                    ));
                                }
                            }
                        }
                        Act::Clip(i) => {
                            if self.lineup.clips.current() != Some(i) {
                                if let Some(clip) = self.lineup.clips.get(i) {
                                    action =
                                        Some((PlayerAction::PlayClip(clip), "Opening the clip…"));
                                }
                            }
                        }
                    }
                }
            }

            // Remember keyboard focus on a HUD control, then hand out focus
            // asked for this frame now that every HUD widget has been drawn.
            if let Some(f) = ctx
                .memory(|m| m.focused())
                .filter(|f| HUD_IDS.iter().any(|n| id(n) == *f))
            {
                self.hud_focus = Some(f);
            }
            if let Some(w) = self.want_focus.take() {
                ctx.memory_mut(|m| m.request_focus(w));
                // An arrow that asked for focus must not also carry it on to a
                // neighbour (Up from Play is Back): for this frame the control
                // answers for the whole picture, so nothing lies beyond it.
                focus_span(ui, w, rect);
                ctx.request_repaint();
            }
        }
        // ---- Gesture feedback: the seek ripple, the scrub preview and the level pill.
        let gesture_now = Instant::now();
        self.ripple = self.ripple.filter(|r| r.at.elapsed() < RIPPLE);
        if let Some(r) = self.ripple {
            if paint_ripple(ui.painter(), rect, r, &hud, reduce_motion) {
                ctx.request_repaint();
            }
        }
        if let Some((to, delta)) = self.scrub_preview {
            paint_scrub(ui.painter(), rect, to, delta, long, &hud);
        }
        self.level_pill = self.level_pill.filter(|(_, _, until)| gesture_now < *until);
        if let Some((kind, value, _)) = self.level_pill {
            paint_level(ui.painter(), rect, kind, value, &hud);
        }
        // ---- Prompts over the picture: Skip, Up Next and Resume, right-aligned above the
        // bottom block while the HUD shows and near the edge while it is hidden.
        let u = hud.u;
        let now = Instant::now();
        let live = !self.in_pip && self.seen && !dead && self.busy.is_none() && action.is_none();
        let unfocused = focused.is_none() && plain && !blind;
        let enter = (unfocused && self.menu.is_none() && key(Key::Enter)) || tv_prompt;
        let right = safe.right() - if hud.compact { 12. } else { 24. * u };
        let mut bottom = plan
            .as_ref()
            .map_or(safe.bottom() - 32. * u, |p| p.top - 14. * u);
        // Skip intro / recap, then Undo for a few seconds.
        self.skip_undo = self.skip_undo.filter(|(_, at)| at.elapsed() < SKIP_UNDO);
        let skip = live.then(|| active_skip(&segments, shown_pos)).flatten();
        // Auto skip (Settings): the first time playback enters an intro or recap, it is skipped
        // once by itself and Undo skip is offered; after Undo it plays.
        if live && !s.paused && self.scrub_preview.is_none() {
            if let Some(seg) = auto_skip(self.auto_skip_intro, &mut self.entered_skips, skip) {
                self.skip_undo = Some((shown_pos, now));
                seek_abs = Some(seek_target(seg.end, 0., s.duration_secs).unwrap_or(seg.end));
            }
        }
        let pill: Option<(&'static Icon, &str)> = if self.skip_undo.is_some() && live {
            Some((&icons::UNDO, "Undo skip"))
        } else {
            skip.map(|seg| -> (&'static Icon, &str) {
                (
                    &icons::NEXT,
                    if seg.kind == SegmentKind::Recap {
                        "Skip recap"
                    } else {
                        "Skip intro"
                    },
                )
            })
        };
        let mut skip_enter = false;
        if let Some((icon, label)) = pill {
            let w = pill_width(ui, label, &hud);
            let r = egui::Rect::from_min_max(
                egui::pos2(right - w, bottom - 40. * u),
                egui::pos2(right, bottom),
            );
            let pressed = pill_button(ui, id("skip"), r, icon, label, false, true, &hud).clicked()
                || (gate.letters && key(Key::S))
                || enter;
            skip_enter = true;
            if pressed {
                if let Some((back, _)) = self.skip_undo.take() {
                    seek_abs = Some(back);
                } else if let Some(seg) = skip {
                    self.skip_undo = Some((shown_pos, now));
                    seek_abs = Some(seek_target(seg.end, 0., s.duration_secs).unwrap_or(seg.end));
                }
            }
            bottom -= 58. * u;
        }
        // Up Next: the next episode, counted down only while playing. Suppressed when
        // "End of current video" sleep timer is active so playback stops cleanly.
        let sleep_end = matches!(self.sleep, Some(SleepTimer::EndOfVideo));
        match next_episode
            .clone()
            .filter(|_| live && !self.up_next_dismissed && !sleep_end)
        {
            Some(next) if s.ended || up_next_due(&segments, shown_pos, s.duration_secs) => {
                match self.up_next.as_mut() {
                    None => {
                        self.up_next = Some(UpNext {
                            choice: next,
                            left: UP_NEXT,
                            last: now,
                        })
                    }
                    Some(c) => {
                        c.left = up_next_left(
                            c.left,
                            c.last.elapsed().as_secs_f64(),
                            !s.paused && !s.buffering,
                            s.ended,
                            self.auto_next,
                        );
                        c.last = now;
                    }
                }
            }
            _ => self.up_next = None,
        }
        // Warm the next episode's stream once Up Next shows or the end is near, so it opens fast.
        if let Some(next) = next_episode.as_ref().filter(|_| {
            live && prewarm_due(
                self.up_next.is_some(),
                &segments,
                shown_pos,
                s.duration_secs,
            )
        }) {
            prewarm_episode(&mut self.prewarmed, self.source.as_ref(), next);
        }
        self.remote.prompt = pill.is_some() || self.up_next.is_some();
        if let Some(c) = self.up_next.as_ref() {
            let card_w = (rect.width() - 48. * u).min(336. * u).max(200.);
            let (pad_x, pad_y) = (16. * u, 14. * u);
            let secs = c.left.max(0.).ceil() as u32;
            let mut job = egui::text::LayoutJob::default();
            let mut f = egui::TextFormat::simple(strong(12. * u), hud.light);
            f.extra_letter_spacing = 0.7 * u;
            let eyebrow = if self.auto_next {
                format!("UP NEXT · {secs}S")
            } else {
                "UP NEXT".to_owned()
            };
            job.append(&eyebrow, 0., f);
            let eyebrow = ui.painter().layout_job(job);
            let name = if c.choice.title.is_empty() {
                c.choice.tag.clone()
            } else {
                format!("{} · {}", c.choice.tag, c.choice.title)
            };
            let mut job =
                egui::text::LayoutJob::simple(name, head(16. * u), PEARL, card_w - 2. * pad_x);
            job.wrap.max_rows = 2;
            job.wrap.overflow_character = Some('…');
            let title = ui.painter().layout_job(job);
            let card_h =
                2. * pad_y + eyebrow.size().y + 5. * u + title.size().y + 10. * u + 36. * u;
            let card = egui::Rect::from_min_max(
                egui::pos2(right - card_w, bottom - card_h),
                egui::pos2(right, bottom),
            );
            panel(ui.painter(), card, 20. * u);
            let mut y = card.top() + pad_y;
            let eyebrow_h = eyebrow.size().y;
            ui.painter()
                .galley(egui::pos2(card.left() + pad_x, y), eyebrow, hud.light);
            y += eyebrow_h + 5. * u;
            let title_h = title.size().y;
            ui.painter()
                .galley(egui::pos2(card.left() + pad_x, y), title, PEARL);
            y += title_h + 10. * u;
            let play_w = pill_width(ui, "Play now", &hud);
            let play_r = egui::Rect::from_min_size(
                egui::pos2(card.left() + pad_x, y),
                egui::vec2(play_w, 36. * u),
            );
            let dismiss_w = pill_width(ui, "Dismiss", &hud);
            let dismiss_r = egui::Rect::from_min_size(
                egui::pos2(play_r.right() + 8. * u, y),
                egui::vec2(dismiss_w, 36. * u),
            );
            let play = pill_button(
                ui,
                id("up-next-play"),
                play_r,
                &icons::PLAY,
                "Play now",
                true,
                false,
                &hud,
            );
            // The countdown runs along the bottom of Play now.
            let done = if self.auto_next {
                (c.left / UP_NEXT).clamp(0., 1.) as f32
            } else {
                0.
            };
            let bar = play_r.shrink2(egui::vec2(play_r.height() / 2., 0.));
            ui.painter().hline(
                bar.left()..=(bar.left() + bar.width() * done),
                play_r.bottom() - 2. * u,
                egui::Stroke::new(2. * u, C::from_black_alpha(140)),
            );
            let dismiss = pill_button(
                ui,
                id("up-next-dismiss"),
                dismiss_r,
                &icons::CLOSE,
                "Dismiss",
                false,
                false,
                &hud,
            );
            let choice = c.choice.clone();
            if dismiss.clicked() {
                self.up_next = None;
                self.up_next_dismissed = true;
            } else if play.clicked()
                || (enter && !skip_enter)
                || up_next_fires(c.left, self.auto_next)
            {
                action = Some((
                    PlayerAction::PlayEpisode(choice),
                    "Opening the next episode…",
                ));
            }
        } else if let Some(at) = self
            .lineup
            .resumed_from
            .filter(|_| live && !self.resume_done)
        {
            // Resume: playback already picked up where it stopped; this offers the start.
            let until = *self.resume_until.get_or_insert(now + RESUME_PROMPT);
            if now >= until {
                self.resume_done = true;
            } else {
                let resume_label = format!("Resume from {}", clock(at, at >= 3600.));
                let rw = pill_width(ui, &resume_label, &hud);
                let sw = pill_width(ui, "Start over", &hud);
                let pad = 10. * u;
                let card = egui::Rect::from_min_max(
                    egui::pos2(
                        right - (rw + sw + 8. * u + 2. * pad),
                        bottom - 36. * u - 2. * pad,
                    ),
                    egui::pos2(right, bottom),
                );
                panel(ui.painter(), card, card.height() / 2.);
                let rr = egui::Rect::from_min_size(
                    card.min + egui::vec2(pad, pad),
                    egui::vec2(rw, 36. * u),
                );
                let sr = egui::Rect::from_min_size(
                    egui::pos2(rr.right() + 8. * u, rr.top()),
                    egui::vec2(sw, 36. * u),
                );
                if pill_button(
                    ui,
                    id("resume"),
                    rr,
                    &icons::PLAY,
                    &resume_label,
                    true,
                    false,
                    &hud,
                )
                .clicked()
                {
                    self.resume_done = true;
                    if (shown_pos - at).abs() > 2. {
                        seek_abs = Some(at);
                    }
                }
                if pill_button(
                    ui,
                    id("start-over"),
                    sr,
                    &icons::UNDO,
                    "Start over",
                    false,
                    false,
                    &hud,
                )
                .clicked()
                {
                    self.resume_done = true;
                    seek_abs = Some(0.);
                }
            }
        }
        if live && gate.letters && key(Key::N) {
            if let Some(ep) = next_episode.clone() {
                action = Some((PlayerAction::PlayEpisode(ep), "Opening the next episode…"));
            } else if let Some(clip) = next_clip.clone() {
                action = Some((PlayerAction::PlayClip(clip), "Opening the next clip…"));
            }
        }
        // A short status line: a switch that did not open.
        self.flash = self.flash.take().filter(|(_, until)| now < *until);
        if !self.in_pip {
            if let (Some((text, _)), None) = (&self.flash, &notice) {
                note(
                    ui.painter(),
                    egui::pos2(safe.center().x, safe.top() + hud.m + hud.orb + 40. * u),
                    text,
                    &hud,
                );
            }
            if let Some(badge) = ab_loop_badge(self.ab_mark, s.ab_loop, long) {
                let p = ui.painter();
                let g = p.layout_no_wrap(badge, strong(12. * u), PEARL);
                let size = g.size() + egui::vec2(24., 12.) * u;
                let y = safe.top() + hud.m + hud.orb + 14. * u + size.y / 2.;
                let r = egui::Rect::from_center_size(
                    egui::pos2(safe.right() - hud.m - size.x / 2., y),
                    size,
                );
                p.rect_filled(r, r.height() / 2., dense());
                rim(p, r, r.height() / 2., 1.);
                p.galley(r.center() - g.size() / 2., g, PEARL);
            }
        }
        if nudge != 0. {
            match seek_target(seek_abs.unwrap_or(shown_pos), nudge, s.duration_secs) {
                Some(v) => seek_abs = Some(v),
                None => send(Cmd::SeekRelative(nudge)),
            }
        }
        if let Some(v) = seek_abs {
            // Absolute targets let repeated steps add up and hold the bar.
            send(Cmd::SeekAbsolute(v));
            self.pending_seek = Some((v, Instant::now()));
            ctx.request_repaint();
        }
        if self.stats.visible && !self.in_pip {
            let host = playback::HostCounters {
                decoded: s.decoded_frames,
                uploaded: counters.uploaded,
                drawn: counters.drawn,
                coalesced: counters.coalesced,
                dynamic_peak_nits: presenter.dynamic_peak_nits(),
                #[cfg(target_os = "android")]
                video_output: self.layer.output(s),
                #[cfg(not(target_os = "android"))]
                video_output: None,
            };
            let diag = handle.diagnostics();
            self.stats.show(
                ui,
                egui::pos2(
                    safe.left() + hud.m + 4. * hud.u,
                    safe.top() + hud.m + hud.orb + 14. * hud.u,
                ),
                safe.width() - 2. * hud.m - 8. * hud.u,
                safe.height() - hud.m - hud.orb - 28. * hud.u,
                hud.u,
                &diag,
                s,
                presenter,
                host,
            );
        }
        if cycle_fit {
            self.fit = next_fit_mode(self.fit);
            self.flash = Some((fit_label_str(self.fit).to_owned(), Instant::now() + OSD));
            ctx.request_repaint();
        }
        if !cfg!(target_os = "android") && close && self.fullscreen && key(Key::Escape) {
            close = false;
            full = true;
        }
        if full || (!cfg!(target_os = "android") && close && self.fullscreen) {
            self.fullscreen = !self.fullscreen;
            apply_fullscreen(&ctx, self.fullscreen);
            if full {
                let label = if self.fullscreen {
                    "Full screen"
                } else {
                    "Exit full screen"
                };
                self.flash = Some((label.to_owned(), Instant::now() + OSD));
            }
            ctx.request_repaint();
        }
        if let Some(p) = self.profile.as_mut() {
            if !(s.paused || s.ended || dead) {
                #[cfg(target_os = "android")]
                let output = self.layer.output(s);
                #[cfg(not(target_os = "android"))]
                let output = None;
                if let Some(line) = p.tick(handle, s, presenter, output) {
                    eprintln!("{line}");
                    if let Some(buffers) = presenter.buffers_line() {
                        eprintln!("{buffers}");
                    }
                }
            }
        }
        // Repaint only as often as something on screen can change. Decoded
        // frames request their own repaint, so a hidden HUD needs no timer
        // beyond keeping watched-time accounting under its 1.5 s step limit.
        let wait = if waiting {
            33
        } else if self.pending_seek.is_some() {
            100
        } else if s.paused || s.ended || self.failed || fatal {
            // Nothing on screen changes by itself: wake only for engine state.
            4000
        } else if controls {
            let left = idle.saturating_sub(self.last_input.elapsed()).as_millis() as u64 + 30;
            left.clamp(16, 250)
        } else {
            500
        };
        // A running sleep timer ticks in its badge and must fire on time.
        let wait = match self.sleep {
            Some(SleepTimer::Until(at, _)) => wait
                .min(1000)
                .min(at.saturating_duration_since(Instant::now()).as_millis() as u64 + 10),
            Some(SleepTimer::EndOfVideo) | None => wait,
        };
        let wait = if self.in_pip { wait.min(150) } else { wait };
        // Prompts that leave on their own wake the frame that removes them; the Up Next
        // count only moves while the film plays.
        let until =
            |at: Instant| at.saturating_duration_since(Instant::now()).as_millis() as u64 + 10;
        let mut wait = wait;
        for at in [
            self.resume_until.filter(|_| !self.resume_done),
            self.skip_undo.map(|(_, at)| at + SKIP_UNDO),
            self.flash.as_ref().map(|(_, at)| *at),
            self.ripple.map(|r| r.at + RIPPLE),
            self.level_pill.map(|(_, _, at)| at),
            self.stats.next_deadline(),
        ]
        .into_iter()
        .flatten()
        {
            wait = wait.min(until(at));
        }
        if self.up_next.is_some() && self.auto_next && !s.paused && !s.ended {
            wait = wait.min(250);
        }
        ctx.request_repaint_after(Duration::from_millis(wait));
        if close {
            return Some(PlayerAction::Close);
        }
        let (action, busy) = action?;
        self.hand_over(action, busy)
    }
}

/// Puts a new RGBA fallback picture into the session's texture.
fn show_fallback(slot: &mut Option<Fallback>, ctx: &egui::Context, picture: FallbackPicture) {
    let image = picture.color_image();
    match slot.as_mut() {
        Some(f) if f.seq != picture.seq => {
            f.texture.set(image, egui::TextureOptions::LINEAR);
            f.seq = picture.seq;
            f.display_aspect = picture.display_aspect;
        }
        Some(_) => {}
        None => {
            *slot = Some(Fallback {
                texture: ctx.load_texture("video", image, egui::TextureOptions::LINEAR),
                seq: picture.seq,
                display_aspect: picture.display_aspect,
            })
        }
    }
}

/// Where a picture of `aspect` (width / height) sits in `rect` for `fit`.
fn fitted_rect(rect: egui::Rect, aspect: f32, fit: FitMode) -> egui::Rect {
    let aspect = if aspect.is_finite() && aspect > 0. {
        aspect
    } else {
        16. / 9.
    };
    let size = match fit {
        FitMode::Stretch => return rect,
        FitMode::Fit if rect.width() / rect.height() > aspect => {
            egui::vec2(rect.height() * aspect, rect.height())
        }
        FitMode::Fit => egui::vec2(rect.width(), rect.width() / aspect),
        FitMode::Fill if rect.width() / rect.height() > aspect => {
            egui::vec2(rect.width(), rect.width() / aspect)
        }
        FitMode::Fill => egui::vec2(rect.height() * aspect, rect.height()),
    };
    egui::Rect::from_center_size(rect.center(), size)
}

// ---- HUD: the player chrome of the Flutter client ---------------------------
// True black scrims behind two bars, pearl type, Lucide icons, bare orbs that
// warm under the hand and one dense glass sheet. No glow anywhere: focus is a
// pearl ring. Sizes are that client's logical pixels, times `u` on a TV.

/// Straight-alpha colour.
fn rgba(r: u8, g: u8, b: u8, a: f32) -> C {
    C::from_rgba_unmultiplied(r, g, b, (a * 255.).round() as u8)
}
/// Glass that has nothing blurred behind it: sheets, prompts and the stats panel,
/// the same dense fill as `glass::sheet`.
fn dense() -> C {
    crate::glass::sheet(0).fill
}
fn drop_shadow() -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 12],
        blur: 32,
        spread: 0,
        color: C::from_black_alpha(71),
    }
}
/// A lamp too dark to read on black is lifted until its strongest channel is bright.
fn emissive(c: C) -> C {
    let hi = c.r().max(c.g()).max(c.b());
    if hi >= 170 {
        return c;
    }
    let k = 255. / f32::from(hi.max(1));
    let up = |v: u8| (f32::from(v) * k).min(255.) as u8;
    C::from_rgb(up(c.r()), up(c.g()), up(c.b()))
}
/// Lucide `rotate-ccw`: the centre play once the film has ended.
static REPLAY: Icon = Icon {
    prims: &[
        Prim::Path("M3 12a9 9 0 1 0 9-9a9.75 9.75 0 0 0-6.74 2.74L3 8"),
        Prim::Path("M3 3v5h5"),
    ],
    fillable: false,
};
/// Lucide `minimize`: leave full screen (the corners point inwards).
static SHRINK: Icon = Icon {
    prims: &[Prim::Path(
        "M8 3v3a2 2 0 0 1-2 2H3m18 0h-3a2 2 0 0 1-2-2V3m0 18v-3a2 2 0 0 1 2-2h3M3 16h3a2 2 0 0 1 2 2v3",
    )],
    fillable: false,
};
/// How long a click that woke the hidden HUD waits for the button under it.
const WAKE_CLICK: Duration = Duration::from_millis(800);
const HUD_IDLE: Duration = Duration::from_secs(3);
/// One arrow press or ±10 s button.
const KEY_SEEK: f64 = 10.;
/// One arrow press on the volume slider.
const VOLUME_STEP: f64 = 0.05;
const VOLUME_MAX: f64 = 1.5;
/// A seek the engine reports nowhere near its target, while not buffering,
/// has landed elsewhere (a keyframe, the end) after this long.
const SEEK_SETTLE: Duration = Duration::from_millis(900);
/// A seek still buffering never holds the bar longer than this.
const SEEK_HOLD: Duration = Duration::from_secs(8);
/// HUD controls whose keyboard focus is restored when a TV HUD wakes.
const HUD_IDS: [&str; 22] = [
    "back",
    "episodes",
    "clips",
    "sources",
    "chapters",
    "speed",
    "pip",
    "sleep",
    "picture",
    "shortcuts",
    "info",
    "back10",
    "play",
    "fwd10",
    "seek",
    "audio",
    "subtitles",
    "fit",
    "full",
    "mute",
    "volume",
    "next",
];
/// Playback speeds offered by the speed sheet.
const SPEEDS: [f64; 7] = [0.5, 0.75, 1., 1.25, 1.5, 1.75, 2.];
/// Sleep timer lengths, in minutes.
const SLEEP_MINUTES: [u32; 5] = [15, 30, 45, 60, 90];
/// One step of the audio delay, in seconds.
const AUDIO_DELAY_STEP: f64 = 0.05;
/// One step of the subtitle delay, in seconds.
const SUBTITLE_DELAY_STEP: f64 = 0.1;
const SUBTITLE_DELAY_MAX: f64 = 30.;
/// One step of Dialogue Boost, in dB.
/// Step size for Dialogue Boost in dB.
const BOOST_STEP: f32 = 3.;
/// Step size for ReplayGain trim in dB.
const REPLAY_GAIN_STEP: f32 = 1.;
/// 5-band EQ presets (60 Hz, 250 Hz, 1 kHz, 4 kHz, 12 kHz) in dB.
const EQ_PRESETS: [(&str, [f32; 5]); 5] = [
    ("Flat", [0.0, 0.0, 0.0, 0.0, 0.0]),
    ("Cinema", [3.0, 1.0, -1.0, 2.0, 3.0]),
    ("Bass", [6.0, 3.0, 0.0, -1.0, 0.0]),
    ("Vocal", [-2.0, 0.0, 3.0, 4.0, 1.0]),
    ("Treble", [-1.0, -1.0, 0.0, 3.0, 5.0]),
];

fn eq_preset_index(gains: [f32; 5]) -> Option<usize> {
    EQ_PRESETS.iter().position(|(_, preset)| {
        preset
            .iter()
            .zip(gains.iter())
            .all(|(a, b)| (a - b).abs() <= 0.05)
    })
}

fn eq_preset_name(gains: [f32; 5]) -> &'static str {
    eq_preset_index(gains).map_or("Custom", |i| EQ_PRESETS[i].0)
}

fn eq_preset_step(gains: [f32; 5], dir: isize) -> [f32; 5] {
    let n = EQ_PRESETS.len() as isize;
    let next = match eq_preset_index(gains) {
        Some(i) => (i as isize + dir).rem_euclid(n) as usize,
        None if dir >= 0 => 0,
        None => EQ_PRESETS.len() - 1,
    };
    EQ_PRESETS[next].1
}

/// Cycles A-B loop state on a `B` key press.
///
/// Returns `(next_ab_mark, optional_set_ab_loop_command)`:
/// - No mark and no active loop: marks `pos` as A.
/// - Mark `a` and no active loop: if `pos > a`, sets `(a, pos)` and clears mark;
///   otherwise moves mark A to `pos`.
/// - Active loop: clears both the loop (`Some(None)`) and the mark.
fn step_ab_loop(
    ab_mark: Option<f64>,
    ab_loop: Option<(f64, f64)>,
    pos: f64,
) -> (Option<f64>, Option<Option<(f64, f64)>>) {
    if ab_loop.is_some() {
        return (None, Some(None));
    }
    match ab_mark {
        None => (Some(pos), None),
        Some(a) if pos > a => (None, Some(Some((a, pos)))),
        Some(_) => (Some(pos), None),
    }
}

fn ab_loop_badge(ab_mark: Option<f64>, ab_loop: Option<(f64, f64)>, long: bool) -> Option<String> {
    if let Some((a, b)) = ab_loop {
        Some(format!("A-B {} - {}", clock(a, long), clock(b, long)))
    } else {
        ab_mark.map(|a| format!("A {} ...", clock(a, long)))
    }
}

fn tone(c: C, a: f32) -> C {
    c.gamma_multiply(a.clamp(0., 1.))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Menu {
    Audio,
    Subtitles,
    Sources,
    Episodes,
    Clips,
    Chapters,
    Speed,
    Sleep,
    Picture,
    Details,
    Shortcuts,
}

impl Menu {
    #[cfg(test)]
    const ALL: [Menu; 11] = [
        Menu::Audio,
        Menu::Subtitles,
        Menu::Sources,
        Menu::Episodes,
        Menu::Clips,
        Menu::Chapters,
        Menu::Speed,
        Menu::Sleep,
        Menu::Picture,
        Menu::Details,
        Menu::Shortcuts,
    ];
    /// The id of the HUD button that opens it, under the HUD's id.
    fn key(self) -> &'static str {
        match self {
            Menu::Audio => "audio",
            Menu::Subtitles => "subtitles",
            Menu::Sources => "sources",
            Menu::Episodes => "episodes",
            Menu::Clips => "clips",
            Menu::Chapters => "chapters",
            Menu::Speed => "speed",
            Menu::Sleep => "sleep",
            Menu::Picture => "picture",
            Menu::Details => "info",
            Menu::Shortcuts => "shortcuts",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Menu::Audio => "Audio",
            Menu::Subtitles => "Subtitles",
            Menu::Sources => "Switch source",
            Menu::Episodes => "Episodes",
            Menu::Clips => "Trailers & Clips",
            Menu::Chapters => "Chapters",
            Menu::Speed => "Playback speed",
            Menu::Sleep => "Sleep timer",
            Menu::Picture => "Picture",
            Menu::Details => "Details",
            Menu::Shortcuts => "Keyboard shortcuts",
        }
    }
    fn icon(self) -> &'static Icon {
        match self {
            Menu::Audio => &icons::HEADPHONES,
            Menu::Subtitles => &icons::SUBTITLES,
            Menu::Sources => &icons::LAYERS,
            Menu::Episodes => &icons::STACK,
            Menu::Clips => &icons::FILM,
            Menu::Chapters => &icons::LIST,
            Menu::Speed => &icons::GAUGE,
            Menu::Sleep => &icons::MOON,
            Menu::Picture => &icons::SLIDERS,
            Menu::Details => &icons::INFO,
            Menu::Shortcuts => &icons::KEYBOARD,
        }
    }
}

/// The HUD button that opens `menu`; focus returns to it when the menu closes.
fn menu_button(hud: egui::Id, menu: Menu) -> egui::Id {
    hud.with(menu.key())
}

/// Focused option after `steps` Down (positive) or Up presses, clamped.
fn menu_step(current: usize, steps: i32, len: usize) -> usize {
    let last = len.saturating_sub(1) as i64;
    (current as i64 + i64::from(steps)).clamp(0, last) as usize
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    Episodes,
    Clips,
    Sources,
    Chapters,
    Speed,
    Pip,
    Sleep,
    Picture,
    Shortcuts,
    Info,
    Back10,
    Play,
    Fwd10,
    Seek,
    Audio,
    Subtitles,
    Fit,
    Full,
    Mute,
    Volume,
    /// The Next episode / Next clip pill.
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Zone {
    Top,
    Transport,
    Bottom,
}

impl Item {
    fn zone(self) -> Zone {
        match self {
            Item::Episodes
            | Item::Clips
            | Item::Sources
            | Item::Chapters
            | Item::Speed
            | Item::Pip
            | Item::Sleep
            | Item::Picture
            | Item::Shortcuts
            | Item::Info => Zone::Top,
            Item::Back10 | Item::Play | Item::Fwd10 => Zone::Transport,
            _ => Zone::Bottom,
        }
    }
    fn menu(self) -> Option<Menu> {
        Some(match self {
            Item::Episodes => Menu::Episodes,
            Item::Clips => Menu::Clips,
            Item::Sources => Menu::Sources,
            Item::Chapters => Menu::Chapters,
            Item::Speed => Menu::Speed,
            Item::Sleep => Menu::Sleep,
            Item::Picture => Menu::Picture,
            Item::Shortcuts => Menu::Shortcuts,
            Item::Info => Menu::Details,
            Item::Audio => Menu::Audio,
            Item::Subtitles => Menu::Subtitles,
            _ => return None,
        })
    }
    /// Its id under the HUD's id (one of [`HUD_IDS`]).
    fn key(self) -> &'static str {
        match self {
            Item::Back10 => "back10",
            Item::Play => "play",
            Item::Fwd10 => "fwd10",
            Item::Seek => "seek",
            Item::Fit => "fit",
            Item::Full => "full",
            Item::Mute => "mute",
            Item::Volume => "volume",
            Item::Next => "next",
            Item::Pip => "pip",
            _ => self.menu().map_or("", Menu::key),
        }
    }
}

/// Which optional HUD controls have something real behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Avail {
    audio: bool,
    subtitles: bool,
    chapters: bool,
    shortcuts: bool,
    /// Another source of the same video to switch to.
    sources: bool,
    /// More than one episode of the series.
    episodes: bool,
    /// More than one playable clip.
    clips: bool,
    /// The GL presenter draws the picture, so its levels can change.
    picture: bool,
    /// Android Picture-in-Picture is available on this device.
    pip: bool,
    /// What the Next pill opens, if anything follows.
    next: Option<NextKind>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NextKind {
    Episode,
    Clip,
}

impl NextKind {
    fn label(self) -> &'static str {
        match self {
            NextKind::Episode => "Next",
            NextKind::Clip => "Next clip",
        }
    }
}

/// Audio needs a track; subtitles a track, a loaded file or a film to search
/// for online; chapters at least two; shortcuts a keyboard (not a phone).
fn avail(s: &EngineState, online: bool, android: bool) -> Avail {
    Avail {
        audio: !s.audio_tracks.is_empty(),
        subtitles: !s.subtitle_tracks.is_empty() || s.has_external_subtitle || online,
        chapters: s.chapters.len() >= 2,
        shortcuts: !android,
        ..Avail::default()
    }
}

/// Size class and metrics. A TV is read from across the room, so its HUD grows
/// with the screen; touch and narrow windows get 44 px targets.
struct Hud {
    u: f32,
    /// Margin between the bars and the edges of the picture.
    m: f32,
    /// A top-bar orb.
    orb: f32,
    /// A bottom-row orb, and the height of that row.
    h: f32,
    /// The seek row: the whole of it takes the pointer.
    seek_h: f32,
    compact: bool,
    touch: bool,
    tv: bool,
    /// The lamp: the colour the film lends, kept bright enough to read on black.
    light: C,
}

impl Hud {
    fn new(width: f32, touch: bool, tv: bool, light: C) -> Self {
        let compact = width < 600.;
        let u = if tv && !compact {
            (width / 1280.).clamp(1., 2.)
        } else {
            1.
        };
        let fine = !(touch || compact);
        Self {
            u,
            m: if compact { 12. } else { 20. * u },
            orb: 48. * u,
            h: if fine { 42. * u } else { 44. },
            seek_h: if fine { 36. * u } else { 44. },
            compact,
            touch,
            tv,
            light: emissive(light),
        }
    }
    /// Gap between the centre play and its neighbours.
    fn transport_gap(&self, width: f32) -> f32 {
        let discs = PLAY_ORB + 2. * SKIP_ORB;
        (52. * self.u).min(((width - 2. * self.m - discs * self.u) / 2.).max(8.))
    }
    /// Where a resting pointer keeps the HUD awake: over either bar or the transport.
    fn holds(&self, rect: egui::Rect, p: egui::Pos2) -> bool {
        let u = self.u;
        let d = p - rect.center();
        p.y < rect.top() + 152. * u
            || p.y > rect.bottom() - (self.h + self.seek_h + 120. * u)
            || (d.y.abs() < 58. * u
                && d.x.abs()
                    < (PLAY_ORB / 2. + SKIP_ORB) * u + 28. * u + self.transport_gap(rect.width()))
    }
}

/// One line, truncated with an ellipsis instead of wrapping. `tracking` is extra
/// letter spacing (the display face is set tight).
fn clipped(
    ui: &egui::Ui,
    s: &str,
    font: egui::FontId,
    color: C,
    max_w: f32,
    tracking: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(s.to_owned(), font, color);
    if let Some(section) = job.sections.first_mut() {
        section.format.extra_letter_spacing = tracking;
    }
    job.wrap.max_width = max_w.max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// Inter's figures are proportional and egui cannot ask a font for tabular ones:
/// every digit is set in the widest digit's cell, so a running clock holds still.
fn figures(
    p: &egui::Painter,
    text: &str,
    font: &egui::FontId,
) -> (Vec<(Arc<egui::Galley>, f32)>, egui::Vec2) {
    let lay = |s: String| p.layout_no_wrap(s, font.clone(), C::WHITE);
    let cell = (0..10)
        .map(|d| lay(d.to_string()).size().x)
        .fold(0., f32::max);
    let mut size = egui::Vec2::ZERO;
    let cells = text
        .chars()
        .map(|ch| {
            let g = lay(ch.to_string());
            let w = if ch.is_ascii_digit() {
                cell
            } else {
                g.size().x
            };
            size.x += w;
            size.y = size.y.max(g.size().y);
            (g, w)
        })
        .collect();
    (cells, size)
}

/// Paints `text` with tabular figures, anchored at `at`. Returns its size.
fn paint_figures(
    p: &egui::Painter,
    at: egui::Pos2,
    anchor: Align2,
    text: &str,
    font: &egui::FontId,
    colour: C,
) -> egui::Vec2 {
    let (cells, size) = figures(p, text, font);
    let r = anchor.anchor_size(at, size);
    let mut x = r.left();
    for (g, w) in cells {
        let at = egui::pos2((x + (w - g.size().x) / 2.).round(), r.top().round());
        p.galley_with_override_text_color(at, g, colour);
        x += w;
    }
    size
}

/// Black edge gradient: `peak` on the screen edge, clear where it meets the picture.
fn scrim(p: &egui::Painter, r: egui::Rect, top_edge: bool, peak: f32) {
    const N: usize = 10;
    let mut m = egui::epaint::Mesh::default();
    for i in 0..=N {
        let f = i as f32 / N as f32;
        let y = r.top() + r.height() * f;
        let k = if top_edge { 1. - f } else { f };
        // A touch fuller where the controls sit, easing out into the picture.
        let a = peak.clamp(0., 1.) * (0.5 * k + 0.5 * k * (2. - k));
        let c = C::from_black_alpha((a * 255.) as u8);
        m.colored_vertex(egui::pos2(r.left(), y), c);
        m.colored_vertex(egui::pos2(r.right(), y), c);
        if i > 0 {
            let b = (i * 2) as u32;
            m.add_triangle(b - 2, b - 1, b);
            m.add_triangle(b - 1, b + 1, b);
        }
    }
    p.add(egui::Shape::mesh(m));
}

/// `glass::rim` faded by the HUD's `t`.
fn rim(p: &egui::Painter, r: egui::Rect, radius: f32, t: f32) {
    crate::glass::rim(p, r, radius, tone(edge(), t), tone(sheen(), t), 1.);
}

/// A dense glass panel with its shadow and rim.
fn panel(p: &egui::Painter, r: egui::Rect, radius: f32) {
    let s = drop_shadow();
    crate::glass::shadow(p, r, radius, s.color, s.blur, s.offset[1]);
    p.rect_filled(r, radius, dense());
    rim(p, r, radius, 1.);
}

/// The focus ring's width, as `glass::ring` draws it.
fn ring_width(tv: bool) -> f32 {
    if tv {
        3.
    } else {
        2.
    }
}

/// `glass::ring` (a pearl ring standing just off the control) faded by the HUD's `t`.
fn ring(p: &egui::Painter, r: egui::Rect, radius: f32, t: f32) {
    let mut p = p.clone();
    p.multiply_opacity(t.clamp(0., 1.));
    crate::glass::ring(&p, r, radius);
}

/// Arrow keys (keyboard, TV remote) move focus to the nearest control whose box
/// lines up with the focused one. `span` is the box `id` answers with when it is
/// looked for: it must contain the control, and may be wider or taller than what
/// the pointer can press, so the corners and the centre of the picture stay in
/// reach of each other. Tab order and the keys themselves are untouched.
fn focus_span(ui: &egui::Ui, id: egui::Id, span: egui::Rect) {
    ui.ctx().check_for_id_clash(id, span, "");
}

/// The soft shadow under a round thumb.
fn thumb_shadow(p: &egui::Painter, c: egui::Pos2, d: f32, alpha: f32) {
    let shade = C::from_black_alpha((255. * alpha.clamp(0., 1.)) as u8);
    crate::glass::shadow(
        p,
        egui::Rect::from_center_size(c, egui::Vec2::splat(d)),
        d / 2.,
        shade,
        6,
        1,
    );
}

/// A HUD control drawn with a Lucide icon. Bare at rest, it warms under the hand
/// or focus; `lit` marks a live state (menu open, full screen) with a pearl disc
/// and a black icon; `disc` is the transport in the middle of the picture, which
/// has no scrim behind it and so carries its own dark disc with a thin edge.
/// A `label` makes it a pill. The tooltip carries the accessible label.
#[allow(clippy::too_many_arguments)]
fn icon_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    icon: &'static Icon,
    label: &str,
    tip: &str,
    lit: bool,
    disc: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        // Mouse and touch clicks must not leave keyboard focus on the button,
        // otherwise Space would stop being play/pause.
        resp.surrender_focus();
    }
    let p = ui.painter();
    let down = resp.is_pointer_button_down_on();
    let hot = ui.ctx().animate_bool_with_time(
        id.with("hot"),
        resp.hovered() || down || resp.has_focus(),
        ui.style().animation_time.min(0.12),
    );
    let u = hud.u;
    // The centre play is the one large control: it moves a little more.
    let large = r.height() >= 70. * u;
    let (swell, sink) = if large { (0.06, 0.91) } else { (0.03, 0.94) };
    let scale = if down { sink } else { 1. + swell * hot };
    let body = egui::Rect::from_center_size(r.center(), r.size() * scale);
    let radius = body.height() / 2.;
    let ink = if disc {
        let fill = rgba(10, 11, 15, DISC_REST).lerp_to_gamma(rgba(18, 19, 24, DISC_HOT), hot);
        p.rect_filled(body, radius, tone(fill, t));
        p.rect_stroke(
            body,
            radius,
            egui::Stroke::new(1.0_f32, tone(edge().lerp_to_gamma(sheen(), hot), t)),
            egui::StrokeKind::Inside,
        );
        PEARL
    } else if lit {
        p.rect_filled(body, radius, tone(PEARL, t));
        C::BLACK
    } else {
        if hot > 0.01 {
            p.rect_filled(body, radius, tone(white(0.12 * hot), t));
        }
        PEARL
    };
    let ink = tone(ink, t);
    let c = body.center();
    let glyph = scale
        * u
        * if large {
            40.
        } else if !label.is_empty() {
            18.
        } else if r.height() >= 50. * u {
            30.
        } else if r.height() <= 40. * u {
            18.
        } else {
            22.
        };
    if label.is_empty() {
        icons::paint(
            p,
            egui::Rect::from_center_size(c, egui::Vec2::splat(glyph)),
            icon,
            ink,
            large || lit,
        );
    } else {
        let g = p.layout_no_wrap(label.to_owned(), strong(13.5 * u), C::WHITE);
        let gap = 6. * u;
        let x = c.x - (glyph + gap + g.size().x) / 2.;
        icons::paint(
            p,
            egui::Rect::from_center_size(egui::pos2(x + glyph / 2., c.y), egui::Vec2::splat(glyph)),
            icon,
            ink,
            lit,
        );
        p.galley_with_override_text_color(
            egui::pos2(x + glyph + gap, c.y - g.size().y / 2.),
            g,
            ink,
        );
    }
    if resp.has_focus() {
        ring(p, body, radius, t);
    }
    crate::glass::orb_tip(ui, &resp, r, tip);
    resp
}

/// The widest word the fit button shows, so the row never shifts as it cycles.
const FIT_WIDEST: &str = "Stretch";

/// The fit button's width: the widest mode word in its outlined pill, never
/// narrower than a round orb of the row.
fn word_button_width(ui: &egui::Ui, h: f32, u: f32) -> f32 {
    let g = ui
        .painter()
        .layout_no_wrap(FIT_WIDEST.to_owned(), strong(13. * u), C::WHITE);
    (g.size().x + 2. * 12. * u + 8. * u).max(h)
}

/// A HUD control that reads as a word in a thin outlined pill (the fit mode:
/// Fit, Fill, Stretch). The whole row height takes the pointer; it warms under
/// the hand or focus like the orbs and carries the same tooltip.
fn word_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    word: &str,
    tip: &str,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        resp.surrender_focus();
    }
    let p = ui.painter();
    let down = resp.is_pointer_button_down_on();
    let hot = ui.ctx().animate_bool_with_time(
        id.with("hot"),
        resp.hovered() || down || resp.has_focus(),
        ui.style().animation_time.min(0.12),
    );
    let u = hud.u;
    let g = p.layout_no_wrap(word.to_owned(), strong(13. * u), C::WHITE);
    let h = (r.height() - 14. * u).clamp(24. * u, 30. * u);
    let w = (r.width() - 8. * u).max(g.size().x + 16. * u);
    let scale = if down { 0.94 } else { 1. + 0.03 * hot };
    let body = egui::Rect::from_center_size(r.center(), egui::vec2(w, h) * scale);
    let radius = body.height() / 2.;
    if hot > 0.01 {
        p.rect_filled(body, radius, tone(white(0.12 * hot), t));
    }
    p.rect_stroke(
        body,
        radius,
        egui::Stroke::new(1.5 * u, tone(PEARL, (0.62 + 0.38 * hot) * t)),
        egui::StrokeKind::Inside,
    );
    p.galley_with_override_text_color(body.center() - g.size() / 2., g, tone(PEARL, t));
    if resp.has_focus() {
        ring(p, body, radius, t);
    }
    crate::glass::orb_tip(ui, &resp, r, tip);
    resp
}

/// Where the click that woke a hidden HUD landed, if it is still fresh.
fn wake_point(at: Option<(egui::Pos2, Instant)>, now: Instant) -> Option<egui::Pos2> {
    at.filter(|(_, when)| now.saturating_duration_since(*when) < WAKE_CLICK)
        .map(|(p, _)| p)
}

/// Controls a click on the hidden HUD presses once they appear under it:
/// the sheets and the harmless toggles. Never Back, Next, the transport or
/// the sliders, which would leave, skip or seek from a click meant to wake.
fn takes_wake_click(item: Item) -> bool {
    item.menu().is_some() || matches!(item, Item::Fit | Item::Full | Item::Mute | Item::Pip)
}

/// The selected audio track, named as its sheet names it.
fn audio_now(s: &EngineState) -> Option<String> {
    let n = s
        .audio_tracks
        .iter()
        .position(|tr| Some(tr.track_id) == s.selected_audio_id)?;
    let tr = &s.audio_tracks[n];
    Some(track_label(&tr.lang, &tr.title, n + 1))
}

/// The subtitles on screen, as the sheet reads them: Off, a downloaded file or a track.
fn subtitles_now(s: &EngineState) -> String {
    if !s.subtitle_enabled {
        return "Off".to_owned();
    }
    if s.using_external_subtitle {
        return "Downloaded".to_owned();
    }
    s.subtitle_tracks
        .iter()
        .position(|tr| Some(tr.track_id) == s.selected_subtitle_id)
        .map_or_else(
            || "Off".to_owned(),
            |n| {
                let tr = &s.subtitle_tracks[n];
                track_label(&tr.lang, &tr.title, n + 1)
            },
        )
}

/// Centre play and the ±10 s orbs: one dark glass for all three, opaque enough
/// that the picture behind (blue bars, a bright sky) never tints one differently.
const DISC_REST: f32 = 0.9;
const DISC_HOT: f32 = 0.95;
/// Diameters (at u = 1) of the centre play and the ±10 s orbs.
const PLAY_ORB: f32 = 72.;
const SKIP_ORB: f32 = 54.;

struct SeekOut {
    /// Position under the finger/pointer while scrubbing, or the target the
    /// bar already shows on the frame a seek is committed.
    shown: Option<f64>,
    /// Absolute position to seek to: when a press ends, or per arrow press.
    commit: Option<f64>,
    /// Arrow steps in seconds when the duration is unknown.
    relative: f64,
}

/// Keeps Left/Right on a focused slider (Up/Down still move focus, and with
/// `vertical` those are kept too).
fn lock_arrows(ui: &egui::Ui, id: egui::Id, vertical: bool) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: vertical,
                ..Default::default()
            },
        )
    });
}

/// Right presses minus Left presses this frame (key repeats included).
fn arrow_steps(ui: &egui::Ui) -> i32 {
    ui.input(|i| i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32)
}

/// Custom seek bar: hover preview with a time label, press/drag scrubbing,
/// one seek when the press ends. The hit area is the whole row (44 px on touch).
/// Focused (keyboard or TV remote), Left/Right step by [`KEY_SEEK`].
/// Chapter starts are marked on the line and named in the time bubble.
#[allow(clippy::too_many_arguments)]
fn seek_bar(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    pos: f64,
    dur: f64,
    buffered: f64,
    chapters: &[ChapterInfo],
    skips: &[(f32, f32)],
    long: bool,
    hud: &Hud,
    t: f32,
) -> SeekOut {
    let resp = ui
        .interact(r, id, egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let u = hud.u;
    let (x0, x1) = (r.left() + 6. * u, r.right() - 6. * u);
    let span = (x1 - x0).max(1.);
    let frac_at = |x: f32| ((x - x0) / span).clamp(0., 1.);
    let known = dur.is_finite() && dur > 0.;
    let down = resp.is_pointer_button_down_on();
    let ptr = ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos()));
    let hover_f = if resp.hovered() && !down {
        ptr.map(|p| frac_at(p.x))
    } else {
        None
    };
    let (down_key, last_key) = (id.with("down"), id.with("last"));
    let was_down = ui.data(|d| d.get_temp::<bool>(down_key)).unwrap_or(false);
    ui.data_mut(|d| d.insert_temp(down_key, down));
    let mut scrub = None;
    if down {
        if let Some(p) = ptr {
            let f = frac_at(p.x);
            ui.data_mut(|d| d.insert_temp(last_key, f));
        }
        scrub = ui.data(|d| d.get_temp::<f32>(last_key));
    }
    // A quick tap can press and release within one UI frame: the bar never
    // saw it down, but egui still reports the click and where it landed.
    let tapped = resp.clicked_by(egui::PointerButton::Primary);
    let mut commit = None;
    if !down && (was_down || tapped) {
        let last = ui.data(|d| d.get_temp::<f32>(last_key));
        let tap = resp.interact_pointer_pos().map(|p| frac_at(p.x));
        commit = press_end(was_down, down, tapped, last, tap)
            .filter(|_| known)
            .map(|f| f64::from(f) * dur);
        resp.surrender_focus();
    }
    let focus = resp.has_focus();
    let mut relative = 0.;
    if focus {
        lock_arrows(ui, id, false);
        let steps = arrow_steps(ui);
        if steps != 0 && !down && commit.is_none() {
            let d = f64::from(steps) * KEY_SEEK;
            match seek_target(pos, d, dur) {
                Some(v) => commit = Some(v),
                None => relative = d,
            }
        }
    }
    let scrub = scrub.filter(|_| known);
    let base = if known {
        (pos / dur).clamp(0., 1.) as f32
    } else {
        0.
    };
    let base = if base.is_finite() { base } else { 0. };
    // The frame that commits already draws the target, so the bar never
    // flicks back to the old position while the seek is sent.
    let target = commit
        .filter(|_| known)
        .map(|v| (v / dur).clamp(0., 1.) as f32);
    let buffered = buffered.max(0.) as f32;
    let f = scrub.or(target).unwrap_or(base);

    let hv = ui.ctx().animate_bool_with_time(
        id.with("hv"),
        resp.hovered() || down || focus,
        ui.style().animation_time.min(0.12),
    );
    let held = ui.ctx().animate_bool_with_time(
        id.with("held"),
        down || scrub.is_some(),
        ui.style().animation_time.min(0.12),
    );
    // 4 at rest, 6 under the pointer, in the hand or focused: easy to see over
    // bright frames and to find with a finger.
    let th = seek_track(hv) * u;
    let cy = r.center().y;
    let p = ui.painter();
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(egui::pos2(a, cy - th / 2.), egui::pos2(b, cy + th / 2.))
    };
    let fx = x0 + span * f;
    p.rect_filled(band(x0, x1), th / 2., tone(white(0.22), t));
    if known && dur > 0. {
        let ahead = (f64::from(buffered) / dur).clamp(0., 1.) as f32;
        let bx = (fx + span * ahead).min(x1);
        if bx > fx {
            p.rect_filled(band(x0, bx), th / 2., tone(PEARL, 0.36 * t));
        }
    }
    if let Some(h) = hover_f.filter(|h| *h > f) {
        p.rect_filled(band(x0, x0 + span * h), th / 2., tone(PEARL, 0.22 * t));
    }
    if fx > x0 + 0.5 {
        p.rect_filled(band(x0, fx), th / 2., tone(hud.light, t));
    }
    // Intro and recap: quiet pearl spans over the played fill.
    for (a, b) in skips {
        let (sa, sb) = (x0 + span * a.clamp(0., 1.), x0 + span * b.clamp(0., 1.));
        let sb = sb.max(sa + 2.).min(x1);
        p.rect_filled(band(sa, sb), th / 2., tone(rgba(242, 239, 234, 0.58), t));
    }
    for m in chapter_marks(chapters, dur) {
        let mx = x0 + span * m;
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(mx - 0.75, cy - th / 2.),
                egui::pos2(mx + 0.75, cy + th / 2.),
            ),
            0.,
            tone(rgba(12, 12, 15, 0.74), t),
        );
    }
    // The knob: 14 at rest, a little more under the pointer, 18 while dragged,
    // with the lamp's glow once it is in the hand.
    let d = seek_knob(hv, held) * u;
    if hv > 0.01 {
        let glow = egui::Rect::from_center_size(egui::pos2(fx, cy), egui::Vec2::splat(d + 4. * u));
        crate::glass::shadow(
            p,
            glow,
            glow.height() / 2.,
            tone(hud.light, 0.45 * hv * t),
            10,
            0,
        );
    }
    thumb_shadow(p, egui::pos2(fx, cy), d, 0.6 * t);
    p.circle_filled(egui::pos2(fx, cy), d / 2., tone(PEARL, t));
    if focus {
        ring(p, seek_focus(x0, x1, cy, u), 9. * u, t);
    }
    if known {
        // Keyboard focus shows the time at the handle, so remote steps read.
        if let Some(h) = hover_f.or(scrub).or(focus.then_some(f)) {
            let hx = x0 + span * h;
            let secs = if hover_f.is_none() && scrub.is_none() {
                commit.unwrap_or(pos)
            } else {
                f64::from(h) * dur
            };
            let (text, font) = (clock(secs, long), strong(12. * u));
            let size = figures(p, &text, &font).1;
            // Inside a chapter the bubble names it over the time.
            let name = (chapters.len() >= 2)
                .then(|| current_chapter(chapters, secs))
                .flatten()
                .map(|i| chapters[i].title.trim())
                .filter(|n| !n.is_empty())
                .map(|n| clipped(ui, n, font.clone(), tone(PEARL, t), 180. * u, 0.));
            let name_h = name.as_ref().map_or(0., |g| g.size().y + 2. * u);
            let inner = name.as_ref().map_or(size.x, |g| g.size().x.max(size.x));
            let (bw, bh) = (inner + 20. * u, size.y + name_h + 8. * u);
            let lift = (if hud.touch { 30. } else { 14. }) * u;
            let cx = hx.clamp(r.left() + bw / 2., r.right() - bw / 2.);
            let b = egui::Rect::from_min_size(
                egui::pos2(cx - bw / 2., cy - lift - bh),
                egui::vec2(bw, bh),
            );
            p.rect_filled(b, 10. * u, tone(rgba(12, 12, 15, 0.90), t));
            p.rect_stroke(
                b,
                10. * u,
                egui::Stroke::new(1.0_f32, tone(PEARL, 0.18 * t)),
                egui::StrokeKind::Inside,
            );
            if let Some(g) = name {
                p.galley(
                    egui::pos2(b.center().x - g.size().x / 2., b.top() + 4. * u),
                    g,
                    PEARL,
                );
            }
            paint_figures(
                p,
                egui::pos2(b.center().x, b.bottom() - 4. * u - size.y / 2.),
                Align2::CENTER_CENTER,
                &text,
                &font,
                tone(PEARL, t),
            );
        }
    }
    SeekOut {
        shown: scrub.map(|f| f64::from(f) * dur).or(commit),
        commit,
        relative,
    }
}

/// The seek track's thickness (points at u = 1): 4 at rest, 6 when `hot`
/// (hovered, dragged or focused).
fn seek_track(hot: f32) -> f32 {
    4. + 2. * hot.clamp(0., 1.)
}

/// The seek knob's diameter (points at u = 1): 14 at rest, 15 under the
/// pointer, 18 while `held` (dragged).
fn seek_knob(hot: f32, held: f32) -> f32 {
    let (hot, held) = (hot.clamp(0., 1.), held.clamp(0., 1.));
    (14. + hot).max(14. + 4. * held)
}

/// The ring drawn round a focused seek line.
fn seek_focus(x0: f32, x1: f32, cy: f32, u: f32) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(x0 - 8. * u, cy - 9. * u),
        egui::pos2(x1 + 8. * u, cy + 9. * u),
    )
}
/// Volume 0..=1.5, amber past 100 %. Returns the new value while changing.
/// Focused, Left/Right step by [`VOLUME_STEP`].
fn volume_slider(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    v: f64,
    muted: bool,
    hud: &Hud,
    t: f32,
) -> Option<f64> {
    let resp = ui
        .interact(r, id, egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Slider, true, "Volume"));
    let u = hud.u;
    let (x0, x1) = (r.left() + 6. * u, r.right() - 6. * u);
    let span = (x1 - x0).max(1.);
    let down = resp.is_pointer_button_down_on();
    let focus = resp.has_focus();
    // Steps sent but not yet reported by the engine, so fast repeats add up.
    let key_id = id.with("key");
    let now = ui.input(|i| i.time);
    let held = ui
        .data(|d| d.get_temp::<(f64, f64)>(key_id))
        .filter(|(_, at)| now - at < 0.5)
        .map(|(x, _)| x);
    // A tap whose press and release share one UI frame is never seen down.
    let tapped = resp.clicked_by(egui::PointerButton::Primary);
    let mut out = None;
    if down || tapped {
        if let Some(p) = resp.interact_pointer_pos() {
            let nv = volume_at((p.x - x0) / span);
            if (nv - v).abs() > 0.004 {
                out = Some(nv);
            }
        }
    } else if focus {
        lock_arrows(ui, id, false);
        let steps = arrow_steps(ui);
        if steps != 0 {
            let nv = volume_step(held.unwrap_or(v), steps);
            if (nv - v).abs() > 1e-6 {
                out = Some(nv);
            }
            ui.data_mut(|d| d.insert_temp(key_id, (nv, now)));
        }
    }
    let shown = out.or(held.filter(|_| focus)).unwrap_or(v);
    let f = (shown / VOLUME_MAX).clamp(0., 1.) as f32;
    let hv = ui.ctx().animate_bool_with_time(
        id.with("hv"),
        resp.hovered() || down || focus,
        ui.style().animation_time.min(0.12),
    );
    let th = (3. + 1.5 * hv) * u;
    let cy = r.center().y;
    let p = ui.painter();
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(egui::pos2(a, cy - th / 2.), egui::pos2(b, cy + th / 2.))
    };
    p.rect_filled(band(x0, x1), th / 2., tone(white(0.22), t));
    let fx = x0 + span * f;
    if fx > x0 + 0.5 {
        // Amber past 100 %: the boost is worth noticing.
        let fill = if muted {
            tone(PEARL, 0.36)
        } else if shown > 1.004 {
            AMBER
        } else {
            hud.light
        };
        p.rect_filled(band(x0, fx), th / 2., tone(fill, t));
    }
    let d = 11. * u * (1. + 0.2 * hv);
    thumb_shadow(p, egui::pos2(fx, cy), d, 0.55 * t);
    p.circle_filled(
        egui::pos2(fx, cy),
        d / 2.,
        tone(if muted { DUST } else { PEARL }, t),
    );
    if focus {
        ring(p, seek_focus(x0, x1, cy, u), 9. * u, t);
    }
    let tip = if muted {
        "Volume: muted".to_owned()
    } else {
        format!("Volume {}%", (shown * 100.).round() as i64)
    };
    crate::glass::orb_tip(ui, &resp, r, &tip);
    out
}

struct Plan {
    /// Every control in the order Tab walks them: top bar, transport, seek
    /// bar, bottom row.
    items: Vec<(Item, egui::Rect)>,
    back: egui::Rect,
    seek: egui::Rect,
    left: egui::Rect,
    right: egui::Rect,
    /// Top edge of the bottom block (the seek row).
    top: f32,
    /// Where the title must stop, short of the orbs on the right.
    title_end: f32,
    /// Between the centre play and Forward: where the two halves of the top bar
    /// meet for the arrow keys.
    split: f32,
    /// How far the bars still have to slide in: 0 once the HUD is fully shown.
    rise: f32,
}

impl Plan {
    /// The bars slide in from their edges and the transport grows into place.
    fn ease(&mut self, t: f32, hud: &Hud) {
        self.rise = (1. - t) * 0.35;
        let drop = egui::vec2(0., self.rise * (hud.h + hud.seek_h));
        let lift = egui::vec2(0., -self.rise * hud.orb);
        for (item, r) in &mut self.items {
            *r = match item.zone() {
                Zone::Transport => {
                    egui::Rect::from_center_size(r.center(), r.size() * (0.94 + 0.06 * t))
                }
                Zone::Top => r.translate(lift),
                Zone::Bottom => r.translate(drop),
            };
        }
        self.back = self.back.translate(lift);
        for r in [&mut self.seek, &mut self.left, &mut self.right] {
            *r = r.translate(drop);
        }
    }
}

/// HUD geometry: Back, the title and the sheet orbs along the top; Rewind,
/// Play and Forward in the middle of the picture (at `centre_y`); and a
/// bottom block of the clocks either side of the seek bar over one
/// right-aligned row of orbs.
fn hud_plan(
    ui: &egui::Ui,
    rect: egui::Rect,
    hud: &Hud,
    long: bool,
    centre_y: f32,
    avail: Avail,
) -> Plan {
    let u = hud.u;
    let cx = rect.center().x;
    // Top bar, left to right: what else to watch (Episodes, Clips, Sources,
    // Chapters), how it plays (Speed, Sleep, Picture), then Shortcuts and Info.
    // A narrow screen drops the gaps between the groups, shrinks the orbs and,
    // when they still crowd the title, leaves out the least needed ones.
    let orb = if hud.compact { 44. } else { hud.orb };
    // Both bars hang from the window's edges (Flutter: top 20, bottom 16), so
    // a letterboxed film keeps them on its black bands, over their scrims.
    let top = rect.top() + hud.m;
    let at = |x: f32| egui::Rect::from_min_size(egui::pos2(x, top), egui::Vec2::splat(orb));
    let mut bar = top_items(avail);
    let room = (rect.right() - hud.m) - (rect.left() + hud.m + orb + 10. * u + 60.);
    while top_width(&bar, orb, hud.compact, u) > room {
        let Some(drop) = TOP_DROP_ORDER
            .iter()
            .find_map(|d| bar.iter().position(|i| i == d))
        else {
            break;
        };
        bar.remove(drop);
    }
    let mut x = rect.right() - hud.m;
    let mut items = Vec::new();
    for (n, item) in bar.iter().enumerate().rev() {
        x -= orb;
        items.push((*item, at(x)));
        if n > 0 {
            x -= top_gap(bar[n - 1], *item, hud.compact, u);
        }
    }
    let title_end = x - 12. * u;
    items.reverse();

    let disc = |x: f32, d: f32| {
        egui::Rect::from_center_size(egui::pos2(x, centre_y), egui::Vec2::splat(d))
    };
    let gap = hud.transport_gap(rect.width());
    let step = (PLAY_ORB + SKIP_ORB) / 2. * u + gap;
    items.extend([
        (Item::Back10, disc(cx - step, SKIP_ORB * u)),
        (Item::Play, disc(cx, PLAY_ORB * u)),
        (Item::Fwd10, disc(cx + step, SKIP_ORB * u)),
    ]);

    // The bottom row reads audio, subtitles, fit, full screen, mute, volume:
    // the slider keeps Left/Right for itself, so it sits at the end of the
    // row where the arrow keys never have to cross it.
    let h = hud.h;
    let base = if hud.compact { 12. } else { 16. * u };
    let bottom = rect.bottom() - base;
    // Wide windows and landscape tablets read the timeline and the orbs as one
    // row (the Flutter layout); TV, portrait tablets and narrow windows keep two rows.
    let single = !hud.compact
        && !hud.tv
        && (rect.width() >= 900.
            || (hud.touch && rect.width() >= 720. && rect.width() >= rect.height()));
    let mut x = rect.right() - hud.m;
    let mut place = |item: Item, w: f32| {
        x -= w;
        (
            item,
            egui::Rect::from_min_size(egui::pos2(x, bottom - h), egui::vec2(w, h)),
        )
    };
    let mut row: Vec<(Item, egui::Rect)> = Vec::new();
    row.extend((rect.width() >= 640.).then(|| place(Item::Volume, 90. * u)));
    row.push(place(Item::Mute, h));
    row.push(place(Item::Full, h));
    row.push(place(Item::Fit, word_button_width(ui, h, u)));
    if avail.subtitles {
        row.push(place(Item::Subtitles, h));
    }
    if avail.audio {
        row.push(place(Item::Audio, h));
    }
    // The Next pill leads the row: the slider at its end keeps Left/Right, so
    // anything after it would be out of the arrow keys' reach.
    if let Some(next) = avail.next {
        let w = pill_width(ui, next.label(), hud);
        let (item, mut r) = place(Item::Next, w + 8. * u);
        r.max.x -= 8. * u;
        r = r.shrink2(egui::vec2(0., 4. * u));
        row.push((item, r));
    }
    row.reverse();

    let seek_top = if single {
        bottom - h / 2. - hud.seek_h / 2.
    } else {
        bottom - h - 2. * u - hud.seek_h
    };
    let orbs_left = row.first().map_or(rect.right() - hud.m, |(_, r)| r.left());
    let clock_font = strong(13. * u);
    let sample = if long { "8:88:88" } else { "88:88" };
    let pad = 16. * u;
    let left_w = (figures(ui.painter(), sample, &clock_font).1.x + pad).max(58. * u);
    let right_w = (figures(ui.painter(), &format!("-{sample}"), &clock_font)
        .1
        .x
        + pad)
        .max(62. * u);
    let (x0, mut x1) = (rect.left() + hud.m + 4. * u, rect.right() - hud.m);
    if single {
        x1 = orbs_left - 8. * u;
    }
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(
            egui::pos2(a, seek_top),
            egui::pos2(b, seek_top + hud.seek_h),
        )
    };
    let seek = band(x0 + left_w + 2. * u, x1 - right_w - 2. * u);
    items.push((Item::Seek, seek));
    items.extend(row);
    Plan {
        items,
        back: at(rect.left() + hud.m),
        seek,
        left: band(x0, x0 + left_w),
        right: band(x1 - right_w, x1),
        top: seek_top,
        title_end,
        split: cx + PLAY_ORB / 2. * u + gap / 2.,
        rise: 0.,
    }
}

/// The top bar's orbs, left to right, for what is available.
fn top_items(avail: Avail) -> Vec<Item> {
    [
        (avail.episodes, Item::Episodes),
        (avail.clips, Item::Clips),
        (avail.sources, Item::Sources),
        (avail.chapters, Item::Chapters),
        (true, Item::Speed),
        (avail.pip, Item::Pip),
        (true, Item::Sleep),
        (avail.picture, Item::Picture),
        (avail.shortcuts, Item::Shortcuts),
        (true, Item::Info),
    ]
    .into_iter()
    .filter_map(|(on, item)| on.then_some(item))
    .collect()
}

/// Which top-bar orbs a narrow screen gives up first. Episodes, Sources and Info always stay.
const TOP_DROP_ORDER: [Item; 7] = [
    Item::Shortcuts,
    Item::Clips,
    Item::Chapters,
    Item::Sleep,
    Item::Pip,
    Item::Picture,
    Item::Speed,
];

/// The group a top-bar orb belongs to: 0 what to watch, 1 how it plays, 2 help.
fn top_group(item: Item) -> u8 {
    match item {
        Item::Episodes | Item::Clips | Item::Sources | Item::Chapters => 0,
        Item::Speed | Item::Pip | Item::Sleep | Item::Picture => 1,
        _ => 2,
    }
}

/// Space between two neighbouring top-bar orbs: 12 between groups, 4 between Shortcuts and Info.
fn top_gap(a: Item, b: Item, compact: bool, u: f32) -> f32 {
    if compact {
        return 0.;
    }
    let (ga, gb) = (top_group(a), top_group(b));
    u * if ga != gb {
        12.
    } else if ga == 2 {
        4.
    } else {
        0.
    }
}

fn top_width(bar: &[Item], orb: f32, compact: bool, u: f32) -> f32 {
    bar.len() as f32 * orb
        + bar
            .windows(2)
            .map(|w| top_gap(w[0], w[1], compact, u))
            .sum::<f32>()
}

/// Width of a small pill with an icon and `label`.
fn pill_width(ui: &egui::Ui, label: &str, hud: &Hud) -> f32 {
    let u = hud.u;
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(13.5 * u), C::WHITE);
    g.size().x + 18. * u + 6. * u + 2. * 14. * u
}

/// A glass pill button over the picture: lamp-filled when `accent`, focus ring, accessible
/// label. Used by the prompts and the error panel.
#[allow(clippy::too_many_arguments)]
fn pill_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    icon: &'static Icon,
    label: &str,
    accent: bool,
    glass: bool,
    hud: &Hud,
) -> egui::Response {
    pill_button_alpha(ui, id, r, icon, label, accent, glass, hud, 1.)
}

#[allow(clippy::too_many_arguments)]
fn pill_button_alpha(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    icon: &'static Icon,
    label: &str,
    accent: bool,
    glass: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        resp.surrender_focus();
    }
    let p = ui.painter();
    let hot = resp.hovered() || resp.has_focus() || resp.is_pointer_button_down_on();
    let radius = r.height() / 2.;
    let ink = if accent {
        p.rect_filled(
            r,
            radius,
            tone(
                if hot {
                    hud.light.gamma_multiply(0.9)
                } else {
                    hud.light
                },
                t,
            ),
        );
        tone(C::BLACK, t)
    } else {
        if glass {
            p.rect_filled(r, radius, tone(dense(), t));
            rim(p, r, radius, t);
        }
        p.rect_filled(r, radius, tone(white(if hot { 0.16 } else { 0.09 }), t));
        tone(PEARL, t)
    };
    let u = hud.u;
    let glyph = 18. * u;
    let g = p.layout_no_wrap(label.to_owned(), strong(13.5 * u), C::WHITE);
    let gap = 6. * u;
    let x = r.center().x - (glyph + gap + g.size().x) / 2.;
    icons::paint(
        p,
        egui::Rect::from_center_size(
            egui::pos2(x + glyph / 2., r.center().y),
            egui::Vec2::splat(glyph),
        ),
        icon,
        ink,
        accent,
    );
    p.galley_with_override_text_color(
        egui::pos2(x + glyph + gap, r.center().y - g.size().y / 2.),
        g,
        ink,
    );
    if resp.has_focus() {
        ring(p, r, radius, t);
    }
    resp
}

/// "Unable to play this source": an amber mark, two lines and the ways out (Retry, Switch
/// source, Close) in a glass panel.
struct Notice {
    title: Arc<egui::Galley>,
    hint: Arc<egui::Galley>,
    pad: f32,
    size: egui::Vec2,
    /// `(button, width)`, laid out in rows of `rows`.
    buttons: Vec<(NoticeButton, f32)>,
    rows: Vec<std::ops::Range<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NoticeButton {
    Retry,
    Switch,
    Close,
}

impl NoticeButton {
    fn key(self) -> &'static str {
        match self {
            NoticeButton::Retry => "retry",
            NoticeButton::Switch => "switch",
            NoticeButton::Close => "close-player",
        }
    }
    fn label(self) -> &'static str {
        match self {
            NoticeButton::Retry => "Retry",
            NoticeButton::Switch => "Switch source",
            NoticeButton::Close => "Close",
        }
    }
    fn icon(self) -> &'static Icon {
        match self {
            NoticeButton::Retry => &icons::REFRESH,
            NoticeButton::Switch => &icons::LAYERS,
            NoticeButton::Close => &icons::CLOSE,
        }
    }
}

/// Buttons of `widths` in rows no wider than `max`, `gap` apart.
fn wrap_rows(widths: &[f32], max: f32, gap: f32) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let (mut from, mut w) = (0, 0.);
    for (i, bw) in widths.iter().enumerate() {
        if i > from && w + gap + bw > max {
            rows.push(from..i);
            from = i;
            w = 0.;
        }
        w += if i > from { gap } else { 0. } + bw;
    }
    if from < widths.len() {
        rows.push(from..widths.len());
    }
    rows
}

impl Notice {
    fn new(
        ui: &egui::Ui,
        rect: egui::Rect,
        hud: &Hud,
        hint: &str,
        buttons: &[NoticeButton],
    ) -> Self {
        let u = hud.u;
        let pad = if hud.compact { 20. } else { 28. * u };
        let wrap = ((rect.width() - 2. * hud.m).min(520. * u) - 2. * pad).max(120.);
        let centred = |text: &str, font: egui::FontId, colour: C| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, colour, wrap);
            job.halign = egui::Align::Center;
            ui.painter().layout_job(job)
        };
        let title = centred("Unable to play this source", strong(16. * u), PEARL);
        let hint = centred(hint, egui::FontId::proportional(14. * u), DUST);
        let buttons: Vec<(NoticeButton, f32)> = buttons
            .iter()
            .map(|b| (*b, pill_width(ui, b.label(), hud)))
            .collect();
        let widths: Vec<f32> = buttons.iter().map(|b| b.1).collect();
        let rows = wrap_rows(&widths, wrap, 10. * u);
        let row_w = rows
            .iter()
            .map(|r| widths[r.clone()].iter().sum::<f32>() + 10. * u * (r.len() as f32 - 1.))
            .fold(0., f32::max);
        let buttons_h = if rows.is_empty() {
            0.
        } else {
            16. * u + rows.len() as f32 * 40. * u + (rows.len() as f32 - 1.) * 10. * u
        };
        let size = egui::vec2(
            title.size().x.max(hint.size().x).max(row_w) + 2. * pad,
            2. * pad + 40. * u + title.size().y + 6. * u + hint.size().y + buttons_h,
        );
        Self {
            title,
            hint,
            pad,
            size,
            buttons,
            rows,
        }
    }
    /// Paints the panel and its buttons; returns the one pressed.
    fn show(
        &self,
        ui: &egui::Ui,
        centre: egui::Pos2,
        hud: &Hud,
        hid: egui::Id,
    ) -> Option<NoticeButton> {
        let u = hud.u;
        let p = ui.painter();
        let r = egui::Rect::from_center_size(centre, self.size);
        panel(p, r, 24. * u);
        let mut y = r.top() + self.pad;
        icons::paint(
            p,
            egui::Rect::from_center_size(
                egui::pos2(centre.x, y + 15. * u),
                egui::Vec2::splat(30. * u),
            ),
            &icons::ALERT,
            AMBER,
            false,
        );
        y += 40. * u;
        p.galley(egui::pos2(centre.x, y), self.title.clone(), PEARL);
        y += self.title.size().y + 6. * u;
        p.galley(egui::pos2(centre.x, y), self.hint.clone(), DUST);
        y += self.hint.size().y + 16. * u;
        let mut pressed = None;
        for row in &self.rows {
            let items = &self.buttons[row.clone()];
            let w = items.iter().map(|b| b.1).sum::<f32>() + 10. * u * (items.len() as f32 - 1.);
            let mut x = centre.x - w / 2.;
            for (n, (b, bw)) in items.iter().enumerate() {
                let br = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(*bw, 40. * u));
                let accent = row.start + n == 0;
                if pill_button(
                    ui,
                    hid.with(b.key()),
                    br,
                    b.icon(),
                    b.label(),
                    accent,
                    false,
                    hud,
                )
                .clicked()
                {
                    pressed = Some(*b);
                }
                x += bw + 10. * u;
            }
            y += 50. * u;
        }
        pressed
    }
}

/// Waiting on data: a pearl arc turning on a faint ring, just outside the centre play.
fn spinner(p: &egui::Painter, c: egui::Pos2, time: f64, hud: &Hud) {
    let u = hud.u;
    let radius = 47. * u;
    p.circle_stroke(c, radius, egui::Stroke::new(2. * u, white(0.14)));
    let start = (time * 0.9 % 1.) as f32 * std::f32::consts::TAU;
    let arc: Vec<egui::Pos2> = (0..=24)
        .map(|i| {
            let a = start + 1.6 * i as f32 / 24.;
            c + egui::vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    p.add(egui::Shape::line(arc, egui::Stroke::new(2.5 * u, PEARL)));
}

/// A short status line in a small glass pill, centred on `at`.
fn note(p: &egui::Painter, at: egui::Pos2, text: &str, hud: &Hud) {
    let u = hud.u;
    let g = p.layout_no_wrap(text.to_owned(), strong(13. * u), PEARL);
    let r = egui::Rect::from_center_size(at, g.size() + egui::vec2(28., 14.) * u);
    p.rect_filled(r, r.height() / 2., dense());
    rim(p, r, r.height() / 2., 1.);
    p.galley(r.center() - g.size() / 2., g, PEARL);
}

/// Metadata shown on the second line under the player title (Flutter parity):
/// episode subtitle / resolution / codec, HDR tag in lamp colour, and file size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TopMeta {
    subtitle: Option<String>,
    quality: Option<String>,
    hdr: Option<String>,
    size: Option<String>,
}

impl TopMeta {
    fn is_empty(&self) -> bool {
        self.subtitle.is_none()
            && self.quality.is_none()
            && self.hdr.is_none()
            && self.size.is_none()
    }
}

fn build_top_meta(s: &EngineState, diag: &PlaybackDiagnostics, lineup: &Lineup) -> TopMeta {
    let subtitle = lineup.episodes.current_episode().map(|ep| {
        if ep.title.is_empty() {
            ep.tag
        } else {
            format!("{} · {}", ep.tag, ep.title)
        }
    });
    let current_src = lineup.sources.current_source();
    let res = resolution_class(i64::from(s.width), i64::from(s.height));
    let quality = current_src
        .and_then(|src| src.quality.map(str::to_owned))
        .or_else(|| (!res.is_empty()).then(|| res.to_owned()))
        .map(|q| {
            if !s.codec.is_empty() && subtitle.is_none() && current_src.is_none() {
                format!("{q} · {}", s.codec.to_uppercase())
            } else {
                q
            }
        })
        .or_else(|| (!s.codec.is_empty()).then(|| s.codec.to_uppercase()));
    let hdr = current_src
        .and_then(|src| src.hdr.map(str::to_owned))
        .or_else(|| {
            if diag.source.dolby_vision {
                Some("DV".to_owned())
            } else {
                let tr = if diag.source.bit_depth > 0 {
                    diag.source.transfer
                } else {
                    s.transfer
                };
                match tr {
                    TransferFunction::Pq => Some("HDR10".to_owned()),
                    TransferFunction::Hlg => Some("HLG".to_owned()),
                    TransferFunction::Sdr => None,
                }
            }
        });
    let size = current_src.and_then(choices::source_size_label);
    TopMeta {
        subtitle,
        quality,
        hdr,
        size,
    }
}

fn layout_top_meta(
    ui: &egui::Ui,
    meta: &TopMeta,
    max_w: f32,
    hud: &Hud,
    t: f32,
) -> Option<Arc<egui::Galley>> {
    if meta.is_empty() {
        return None;
    }
    let u = hud.u;
    let normal_col = tone(rgba(242, 239, 234, 0.72), t);
    let normal_fmt = egui::TextFormat::simple(egui::FontId::proportional(13. * u), normal_col);
    let hdr_fmt = egui::TextFormat::simple(strong(13. * u), tone(hud.light, t));
    let mut job = egui::text::LayoutJob::default();
    let mut first = true;
    let mut push = |text: &str, fmt: egui::TextFormat| {
        if !first {
            job.append(" · ", 0., normal_fmt.clone());
        }
        first = false;
        job.append(text, 0., fmt);
    };
    if let Some(sub) = meta.subtitle.as_deref() {
        push(sub, normal_fmt.clone());
    }
    if let Some(q) = meta.quality.as_deref() {
        push(q, normal_fmt.clone());
    }
    if let Some(hdr) = meta.hdr.as_deref() {
        push(hdr, hdr_fmt);
    }
    if let Some(sz) = meta.size.as_deref() {
        push(sz, normal_fmt.clone());
    }
    job.wrap.max_width = max_w.max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    Some(ui.painter().layout_job(job))
}

fn pip_supported() -> bool {
    #[cfg(target_os = "android")]
    {
        crate::android::pip_supported()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

fn enter_pip(w: i32, h: i32) -> bool {
    #[cfg(target_os = "android")]
    {
        crate::android::enter_pip(w, h)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (w, h);
        false
    }
}

/// What a Picture-sheet renderer or streaming control changes.
#[derive(Clone, Debug, PartialEq)]
enum RenderAction {
    Sharpness(f32),
    Deband(f32),
    ToneMap(&'static str),
    TargetNits(f32),
    DynamicPeak(bool),
    ContrastRecovery(f32),
    PerceptualGamut(bool),
    OutputGamut(&'static str),
    SsdCache(bool),
    ParallelHttp(bool),
}

const TONE_MAPS: [(&str, &str); 4] = [
    ("spline", "Spline"),
    ("bt2390", "BT.2390"),
    ("hable", "Hable"),
    ("reinhard", "Reinhard"),
];

const TARGET_NITS_STEPS: [f32; 10] = [100., 150., 203., 250., 300., 400., 500., 600., 800., 1000.];

const OUTPUT_GAMUTS: [(&str, &str); 3] =
    [("auto", "Auto"), ("bt709", "Rec.709"), ("p3", "Display P3")];

fn tone_map_display(key: &str) -> &'static str {
    TONE_MAPS
        .iter()
        .find(|(k, _)| *k == key.trim())
        .map_or("Spline", |(_, l)| *l)
}

fn output_gamut_display(key: &str) -> &'static str {
    OUTPUT_GAMUTS
        .iter()
        .find(|(k, _)| *k == key.trim())
        .map_or("Auto", |(_, l)| *l)
}

fn percent_label(v: f32) -> String {
    format!("{}%", (v.clamp(0., 1.) * 100.).round() as i32)
}

fn apply_render_action(prefs: &mut RenderPrefs, act: RenderAction) -> String {
    match act {
        RenderAction::Sharpness(v) => {
            prefs.sharpness = (v * 10.).round().clamp(0., 10.) / 10.;
            format!("Sharpness {}", percent_label(prefs.sharpness))
        }
        RenderAction::Deband(v) => {
            prefs.deband = (v * 10.).round().clamp(0., 10.) / 10.;
            format!("Deband {}", percent_label(prefs.deband))
        }
        RenderAction::ToneMap(k) => {
            prefs.hdr_tone_map = k.to_owned();
            format!("HDR tone map {}", tone_map_display(k))
        }
        RenderAction::TargetNits(n) => {
            prefs.hdr_target_nits = n.clamp(80., 1000.);
            format!("HDR target {} nits", prefs.hdr_target_nits.round() as i32)
        }
        RenderAction::DynamicPeak(on) => {
            prefs.dynamic_peak = on;
            if on {
                "Dynamic peak on"
            } else {
                "Dynamic peak off"
            }
            .to_owned()
        }
        RenderAction::ContrastRecovery(v) => {
            prefs.contrast_recovery = (v * 10.).round().clamp(0., 10.) / 10.;
            format!(
                "Contrast recovery {}",
                percent_label(prefs.contrast_recovery)
            )
        }
        RenderAction::PerceptualGamut(on) => {
            prefs.perceptual_gamut = on;
            if on {
                "Perceptual gamut on"
            } else {
                "Perceptual gamut off"
            }
            .to_owned()
        }
        RenderAction::OutputGamut(k) => {
            prefs.output_gamut = k.to_owned();
            format!("Output gamut {}", output_gamut_display(k))
        }
        RenderAction::SsdCache(on) => {
            prefs.ssd_cache = on;
            "Applies from the next source".to_owned()
        }
        RenderAction::ParallelHttp(on) => {
            prefs.parallel_http = on;
            "Applies from the next source".to_owned()
        }
    }
}

/// Sleep timer state passed to [`sleep_rows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SleepView {
    Minutes(u32, Duration),
    EndOfVideo,
}
/// What a sheet row does when it is picked. Rows are built from the frame's
/// state and their acts are applied after the sheet is drawn.
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Audio(u32),
    SubOff,
    Sub(u32),
    Speed(f64),
    Volume(f64),
    AudioDelay(f64),
    SubDelay(f64),
    Boost(f32),
    Night(bool),
    Spatial(bool),
    ReplayGain(f32),
    EqPreset([f32; 5]),
    Seek(f64),
    Sleep(Option<u32>),
    SleepEndOfVideo,
    Stats,
    StatsExpanded,
    /// Look for subtitles of the film online.
    Search,
    /// Use one of the online results, by its index.
    Online(usize),
    /// Narrow the online search to a language (`None`: any).
    Lang(Option<String>),
    /// Change the picture or the caption style.
    Look(appearance::Action),
    /// Change persisted Rust renderer (HDR, CAS, deband, gamut) or streaming toggle.
    Render(RenderAction),
    /// Reset both session picture levels and persisted HDR/CAS/deband settings.
    ResetAllPicture,
    /// Switch to row `n` of the sources sheet.
    Source(usize),
    /// Open row `n` of the episodes sheet.
    Episode(usize),
    /// Open row `n` of the clips sheet.
    Clip(usize),
}

impl Act {
    /// A choice that settles the sheet closes it; adjustments keep it open.
    fn closes(&self) -> bool {
        matches!(
            self,
            Act::Audio(_)
                | Act::SubOff
                | Act::Sub(_)
                | Act::Speed(_)
                | Act::Seek(_)
                | Act::Sleep(_)
                | Act::SleepEndOfVideo
                | Act::StatsExpanded
                | Act::Source(_)
                | Act::Episode(_)
                | Act::Clip(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// A section heading.
    Head,
    /// One choice of several; `on` wears the check.
    Pick {
        on: bool,
        sub: Option<String>,
        act: Act,
    },
    /// − value +; Left/Right step it when focused. `None`: at that end.
    Step {
        value: String,
        dec: Option<Act>,
        inc: Option<Act>,
    },
    /// One button reading On or Off.
    Toggle { on: bool, act: Act },
    /// Four circular colour swatches for text captions.
    Swatches { selected: CaptionColor },
    /// A detail: the label is the key.
    Line(String),
    /// A shortcut: the label is what the keys do.
    Keys(String),
    /// A line of status text.
    Note,
}

#[derive(Clone, Debug, PartialEq)]
struct MenuRow {
    label: String,
    kind: Row,
}

impl MenuRow {
    fn head(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Head,
        }
    }
    fn option(label: String, on: bool, act: Act) -> Self {
        Self::pick(label, None, on, act)
    }
    fn pick(label: String, sub: Option<String>, on: bool, act: Act) -> Self {
        Self {
            label,
            kind: Row::Pick { on, sub, act },
        }
    }
    fn step(label: &str, value: String, dec: Option<Act>, inc: Option<Act>) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Step { value, dec, inc },
        }
    }
    fn toggle(label: &str, on: bool, act: Act) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Toggle { on, act },
        }
    }
    fn swatches(label: &str, selected: CaptionColor) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Swatches { selected },
        }
    }
    fn line(key: &str, value: String) -> Self {
        Self {
            label: key.to_owned(),
            kind: Row::Line(value),
        }
    }
    fn keys(keys: &str, what: &str) -> Self {
        Self {
            label: what.to_owned(),
            kind: Row::Keys(keys.to_owned()),
        }
    }
    fn note(text: &str) -> Self {
        Self {
            label: text.to_owned(),
            kind: Row::Note,
        }
    }
    /// Rows that take keyboard and remote focus.
    fn focusable(&self) -> bool {
        matches!(
            self.kind,
            Row::Pick { .. } | Row::Step { .. } | Row::Toggle { .. } | Row::Swatches { .. }
        )
    }
    fn chosen(&self) -> bool {
        matches!(self.kind, Row::Pick { on: true, .. })
    }
}

/// What the online subtitle search shows in the subtitle sheet.
struct OnlineView {
    status: Option<String>,
    /// `(index, label, selected)`.
    results: Vec<(usize, String, bool)>,
    languages: Vec<String>,
    language: Option<String>,
}

/// A track's name: its language and title, whichever it has.
fn track_label(lang: &str, title: &str, n: usize) -> String {
    let lang = lang.trim();
    let lang = if lang.is_empty() || lang.eq_ignore_ascii_case("und") {
        String::new()
    } else {
        crate::engine::language_name(lang)
    };
    let title = title.trim();
    match (lang.is_empty(), title.is_empty()) {
        (true, true) => format!("Track {n}"),
        (false, true) => lang,
        (true, false) => title.to_owned(),
        (false, false) if title.eq_ignore_ascii_case(&lang) => lang,
        (false, false) => format!("{lang} · {title}"),
    }
}

fn audio_codec_name(c: &AudioCodec) -> String {
    match c {
        AudioCodec::Aac => "AAC".into(),
        AudioCodec::Mp3 => "MP3".into(),
        AudioCodec::Flac => "FLAC".into(),
        AudioCodec::Opus => "Opus".into(),
        AudioCodec::Vorbis => "Vorbis".into(),
        AudioCodec::Ac3 => "Dolby Digital".into(),
        AudioCodec::Eac3 => "Dolby Digital Plus".into(),
        AudioCodec::Pcm => "PCM".into(),
        AudioCodec::Unknown(s) => s.to_uppercase(),
    }
}

fn subtitle_codec_name(c: &SubtitleCodec) -> String {
    match c {
        SubtitleCodec::Srt => "SubRip".into(),
        SubtitleCodec::WebVtt => "WebVTT".into(),
        SubtitleCodec::Ass => "ASS".into(),
        SubtitleCodec::Tx3g => "Timed text".into(),
        SubtitleCodec::Pgs => "PGS".into(),
        SubtitleCodec::VobSub => "VobSub".into(),
        SubtitleCodec::Unknown(s) => s.to_uppercase(),
    }
}

fn channels_name(n: u16) -> String {
    match n {
        0 => String::new(),
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    }
}

/// `v` moved `steps` times on a grid of `step`, kept within ±`max`.
fn delay_step(v: f64, steps: i32, step: f64, max: f64) -> f64 {
    let v = if v.is_finite() { v } else { 0. };
    let grid = (v / step).round() + f64::from(steps);
    ((grid * step * 1000.).round() / 1000.).clamp(-max, max)
}

/// Both ends of a stepper: `None` where it cannot go further.
fn step_acts(v: f64, step: f64, max: f64, make: fn(f64) -> Act) -> (Option<Act>, Option<Act>) {
    let down = delay_step(v, -1, step, max);
    let up = delay_step(v, 1, step, max);
    (
        (down < v - 1e-9).then(|| make(down)),
        (up > v + 1e-9).then(|| make(up)),
    )
}

fn delay_ms(v: f64) -> String {
    let ms = (v * 1000.).round() as i64;
    if ms == 0 {
        "0 ms".into()
    } else {
        format!("{ms:+} ms")
    }
}

fn delay_secs(v: f64) -> String {
    let tenths = (v * 10.).round() as i64;
    if tenths == 0 {
        "0.0 s".into()
    } else {
        format!("{:+.1} s", tenths as f64 / 10.)
    }
}

/// Audio: the track (when there is a choice), volume up to 150 %, the
/// engine's Dialogue Boost, Night Mode and Spatial Audio, and the delay.
fn audio_rows(s: &EngineState) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if s.audio_tracks.len() >= 2 {
        rows.push(MenuRow::head("Track"));
        for (n, tr) in s.audio_tracks.iter().enumerate() {
            let sub = [audio_codec_name(&tr.codec), channels_name(tr.channels)]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            rows.push(MenuRow::pick(
                track_label(&tr.lang, &tr.title, n + 1),
                (!sub.is_empty()).then_some(sub),
                Some(tr.track_id) == s.selected_audio_id,
                Act::Audio(tr.track_id),
            ));
        }
    }
    rows.push(MenuRow::head("Sound"));
    let v = s.volume;
    rows.push(MenuRow::step(
        "Volume",
        format!("{}%", (v * 100.).round() as i64),
        (v > 1e-6).then(|| Act::Volume(volume_step(v, -1))),
        (v < MAX_VOLUME - 1e-6).then(|| Act::Volume(volume_step(v, 1))),
    ));
    let dsp = s.audio_dsp;
    let db = dsp.dialogue_boost_db;
    rows.push(MenuRow::step(
        "Dialogue boost",
        if db <= 0. {
            "Off".into()
        } else {
            format!("+{} dB", db.round() as i32)
        },
        (db > 0.).then(|| Act::Boost((db - BOOST_STEP).max(0.))),
        (db < MAX_DIALOGUE_BOOST_DB)
            .then(|| Act::Boost((db + BOOST_STEP).min(MAX_DIALOGUE_BOOST_DB))),
    ));
    rows.push(MenuRow::toggle(
        "Night mode",
        dsp.night_mode,
        Act::Night(!dsp.night_mode),
    ));
    rows.push(MenuRow::toggle(
        "Spatial audio",
        dsp.spatial_audio,
        Act::Spatial(!dsp.spatial_audio),
    ));
    let rg = dsp
        .replay_gain_db
        .clamp(MIN_REPLAY_GAIN_DB, MAX_REPLAY_GAIN_DB);
    rows.push(MenuRow::step(
        "ReplayGain",
        if rg.abs() < 0.05 {
            "Off".into()
        } else {
            format!("{:+.0} dB", rg.round())
        },
        (rg > MIN_REPLAY_GAIN_DB + 0.05)
            .then(|| Act::ReplayGain((rg - REPLAY_GAIN_STEP).max(MIN_REPLAY_GAIN_DB))),
        (rg < MAX_REPLAY_GAIN_DB - 0.05)
            .then(|| Act::ReplayGain((rg + REPLAY_GAIN_STEP).min(MAX_REPLAY_GAIN_DB))),
    ));
    let eq = dsp.eq_gains_db;
    rows.push(MenuRow::step(
        "EQ",
        eq_preset_name(eq).to_owned(),
        Some(Act::EqPreset(eq_preset_step(eq, -1))),
        Some(Act::EqPreset(eq_preset_step(eq, 1))),
    ));
    if eq.iter().any(|g| g.abs() > 0.05) {
        rows.push(MenuRow::option(
            "Reset EQ".to_owned(),
            false,
            Act::EqPreset([0.0; 5]),
        ));
    }
    rows.push(MenuRow::head("Timing"));
    let (dec, inc) = step_acts(
        s.audio_delay_secs,
        AUDIO_DELAY_STEP,
        MAX_AUDIO_DELAY_SECS,
        Act::AudioDelay,
    );
    rows.push(MenuRow::step(
        "Audio delay",
        delay_ms(s.audio_delay_secs),
        dec,
        inc,
    ));
    if let Some(e) = &s.audio_error {
        rows.push(MenuRow::note(&playback::redact_message(e)));
    }
    rows
}

/// Subtitles: off, each track and the delay when there is something to show;
/// then the online search when the film is known.
fn subtitle_rows(s: &EngineState, online: Option<&OnlineView>) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if !s.subtitle_tracks.is_empty() || s.has_external_subtitle {
        rows.push(MenuRow::head("Track"));
        // `SelectSubtitle(None)` keeps `subtitle_enabled`, and a disabled
        // track stays selected: both read as Off.
        let enabled = s.subtitle_enabled;
        let showing = enabled && (s.selected_subtitle_id.is_some() || s.using_external_subtitle);
        rows.push(MenuRow::option("Off".to_owned(), !showing, Act::SubOff));
        for (n, tr) in s.subtitle_tracks.iter().enumerate() {
            let mut sub = subtitle_codec_name(&tr.codec);
            if tr.forced {
                sub.push_str(" · Forced");
            }
            rows.push(MenuRow::pick(
                track_label(&tr.lang, &tr.title, n + 1),
                Some(sub),
                enabled
                    && !s.using_external_subtitle
                    && Some(tr.track_id) == s.selected_subtitle_id,
                Act::Sub(tr.track_id),
            ));
        }
        rows.push(MenuRow::head("Timing"));
        let (dec, inc) = step_acts(
            s.subtitle_delay_secs,
            SUBTITLE_DELAY_STEP,
            SUBTITLE_DELAY_MAX,
            Act::SubDelay,
        );
        rows.push(MenuRow::step(
            "Subtitle delay",
            delay_secs(s.subtitle_delay_secs),
            dec,
            inc,
        ));
    }
    if let Some(o) = online {
        rows.push(MenuRow::head("Online subtitles"));
        if !o.languages.is_empty() {
            let at = o
                .language
                .as_ref()
                .and_then(|l| o.languages.iter().position(|x| x == l))
                .map_or(0, |i| i + 1);
            let lang = |i: usize| Act::Lang((i > 0).then(|| o.languages[i - 1].clone()));
            rows.push(MenuRow::step(
                "Language",
                if at == 0 {
                    "Any".to_owned()
                } else {
                    o.languages[at - 1].clone()
                },
                (at > 0).then(|| lang(at - 1)),
                (at < o.languages.len()).then(|| lang(at + 1)),
            ));
        }
        rows.push(MenuRow::option(
            "Search online".to_owned(),
            false,
            Act::Search,
        ));
        if let Some(st) = &o.status {
            rows.push(MenuRow::note(st));
        }
        for (i, label, on) in &o.results {
            rows.push(MenuRow::option(label.clone(), *on, Act::Online(*i)));
        }
    }
    rows
}

/// The chapter playing at `pos`: the last one started by then.
fn current_chapter(chapters: &[ChapterInfo], pos: f64) -> Option<usize> {
    chapters.iter().rposition(|c| c.start_secs <= pos + 0.25)
}

/// Where chapters start along the seek bar, as fractions. A chapter at the
/// very start or past the end has nothing to mark.
fn chapter_marks(chapters: &[ChapterInfo], dur: f64) -> Vec<f32> {
    if !(dur.is_finite() && dur > 0.) {
        return Vec::new();
    }
    chapters
        .iter()
        .filter(|c| c.start_secs > 0.5 && c.start_secs < dur)
        .map(|c| (c.start_secs / dur) as f32)
        .collect()
}

/// Intro, recap and credits read from chapter names ("Opening", "Previously on", "End
/// Credits", ...): each runs to the next chapter's start, the last to the end.
fn chapter_segments(chapters: &[ChapterInfo], dur: f64) -> Vec<Segment> {
    let known = dur.is_finite() && dur > 0.;
    let mut out = Vec::new();
    for (n, c) in chapters.iter().enumerate() {
        let name = c.title.trim().to_ascii_lowercase();
        let words: Vec<&str> = name
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let has = |w: &str| words.contains(&w);
        let kind = if has("recap") || name.starts_with("previously") {
            SegmentKind::Recap
        } else if has("intro") || has("opening") || has("op") {
            SegmentKind::Intro
        } else if has("credits") || has("ending") || has("ed") || has("outro") {
            SegmentKind::Credits
        } else {
            continue;
        };
        let end = chapters
            .get(n + 1)
            .map(|c| c.start_secs)
            .unwrap_or(if known { dur } else { f64::NAN });
        if c.start_secs.is_finite() && end.is_finite() && end > c.start_secs + 1. {
            out.push(Segment {
                kind,
                start: c.start_secs.max(0.),
                end,
            });
        }
    }
    out
}

/// The intro or recap playing at `pos`, while there is still something left to skip.
fn active_skip(segments: &[Segment], pos: f64) -> Option<Segment> {
    segments
        .iter()
        .find(|s| {
            matches!(s.kind, SegmentKind::Intro | SegmentKind::Recap)
                && pos >= s.start
                && pos < s.end - 1.
        })
        .copied()
}

/// Where the intro and recap lie along the seek bar, as fractions.
fn skip_marks(segments: &[Segment], dur: f64) -> Vec<(f32, f32)> {
    if !(dur.is_finite() && dur > 0.) {
        return Vec::new();
    }
    segments
        .iter()
        .filter(|s| matches!(s.kind, SegmentKind::Intro | SegmentKind::Recap))
        .map(|s| ((s.start / dur) as f32, (s.end.min(dur) / dur) as f32))
        .filter(|(a, b)| b > a)
        .collect()
}

/// Whether the Up Next card is due at `pos`: in the credits, or in the last seconds.
fn up_next_due(segments: &[Segment], pos: f64, dur: f64) -> bool {
    if !(dur.is_finite() && dur > 120.) {
        return false;
    }
    let credits = segments
        .iter()
        .any(|s| s.kind == SegmentKind::Credits && pos >= s.start && s.start > dur * 0.5);
    credits || dur - pos <= UP_NEXT
}

/// One row per entry of a lineup sheet, picking `make(index)`.
fn choice_rows(rows: Vec<choices::Row>, make: fn(usize) -> Act) -> Vec<MenuRow> {
    rows.into_iter()
        .enumerate()
        .map(|(i, r)| {
            MenuRow::pick(
                r.label,
                (!r.detail.is_empty()).then_some(r.detail),
                r.selected,
                make(i),
            )
        })
        .collect()
}

/// Picture: levels, CAS sharpness, deband, HDR tone mapping & gamut, scaling, Reset, and
/// streaming cache/HTTP toggles (matching Flutter's Picture sheet).
fn picture_rows(a: &Appearance, prefs: &RenderPrefs) -> Vec<MenuRow> {
    let look = |action: appearance::Action| a.can(action).then_some(Act::Look(action));
    let mut rows = vec![MenuRow::head("Levels")];
    for adj in Adjust::ALL {
        rows.push(MenuRow::step(
            adj.label(),
            a.level_value(adj),
            look(appearance::Action::Adjust(adj, Step::Down)),
            look(appearance::Action::Adjust(adj, Step::Up)),
        ));
    }

    rows.push(MenuRow::head("Enhancement & HDR"));
    let sharp = prefs.sharpness.clamp(0., 1.);
    rows.push(MenuRow::step(
        "Sharpness (CAS)",
        percent_label(sharp),
        (sharp > 0.005).then(|| Act::Render(RenderAction::Sharpness((sharp - 0.1).max(0.)))),
        (sharp < 0.995).then(|| Act::Render(RenderAction::Sharpness((sharp + 0.1).min(1.)))),
    ));
    let deband = prefs.deband.clamp(0., 1.);
    rows.push(MenuRow::step(
        "Deband",
        percent_label(deband),
        (deband > 0.005).then(|| Act::Render(RenderAction::Deband((deband - 0.1).max(0.)))),
        (deband < 0.995).then(|| Act::Render(RenderAction::Deband((deband + 0.1).min(1.)))),
    ));
    let tm_idx = TONE_MAPS
        .iter()
        .position(|(k, _)| *k == prefs.hdr_tone_map.trim())
        .unwrap_or(0);
    rows.push(MenuRow::step(
        "HDR tone map",
        TONE_MAPS[tm_idx].1.to_owned(),
        Some(Act::Render(RenderAction::ToneMap(
            TONE_MAPS[(tm_idx + TONE_MAPS.len() - 1) % TONE_MAPS.len()].0,
        ))),
        Some(Act::Render(RenderAction::ToneMap(
            TONE_MAPS[(tm_idx + 1) % TONE_MAPS.len()].0,
        ))),
    ));
    let nits_idx = TARGET_NITS_STEPS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (*a - prefs.hdr_target_nits)
                .abs()
                .total_cmp(&(*b - prefs.hdr_target_nits).abs())
        })
        .map_or(2, |(i, _)| i);
    rows.push(MenuRow::step(
        "HDR target",
        format!("{} nits", prefs.hdr_target_nits.round() as i32),
        (nits_idx > 0)
            .then(|| Act::Render(RenderAction::TargetNits(TARGET_NITS_STEPS[nits_idx - 1]))),
        (nits_idx + 1 < TARGET_NITS_STEPS.len())
            .then(|| Act::Render(RenderAction::TargetNits(TARGET_NITS_STEPS[nits_idx + 1]))),
    ));
    rows.push(MenuRow::toggle(
        "Dynamic peak",
        prefs.dynamic_peak,
        Act::Render(RenderAction::DynamicPeak(!prefs.dynamic_peak)),
    ));
    let cr = prefs.contrast_recovery.clamp(0., 1.);
    rows.push(MenuRow::step(
        "Contrast recovery",
        percent_label(cr),
        (cr > 0.005).then(|| Act::Render(RenderAction::ContrastRecovery((cr - 0.1).max(0.)))),
        (cr < 0.995).then(|| Act::Render(RenderAction::ContrastRecovery((cr + 0.1).min(1.)))),
    ));
    rows.push(MenuRow::toggle(
        "Perceptual gamut (Oklab)",
        prefs.perceptual_gamut,
        Act::Render(RenderAction::PerceptualGamut(!prefs.perceptual_gamut)),
    ));
    let g_idx = OUTPUT_GAMUTS
        .iter()
        .position(|(k, _)| *k == prefs.output_gamut.trim())
        .unwrap_or(0);
    rows.push(MenuRow::step(
        "Output gamut",
        OUTPUT_GAMUTS[g_idx].1.to_owned(),
        Some(Act::Render(RenderAction::OutputGamut(
            OUTPUT_GAMUTS[(g_idx + OUTPUT_GAMUTS.len() - 1) % OUTPUT_GAMUTS.len()].0,
        ))),
        Some(Act::Render(RenderAction::OutputGamut(
            OUTPUT_GAMUTS[(g_idx + 1) % OUTPUT_GAMUTS.len()].0,
        ))),
    ));

    rows.push(MenuRow::head("Scaling"));
    rows.push(MenuRow::toggle(
        "High quality scaling",
        a.picture.high_quality_scaling,
        Act::Look(appearance::Action::ToggleHighQualityScaling),
    ));
    if !a.picture.is_default() || !prefs.is_picture_default() {
        rows.push(MenuRow::option(
            "Reset picture".to_owned(),
            false,
            Act::ResetAllPicture,
        ));
    }

    rows.push(MenuRow::head("Streaming"));
    rows.push(MenuRow::toggle(
        "SSD ring cache (256 MiB)",
        prefs.ssd_cache,
        Act::Render(RenderAction::SsdCache(!prefs.ssd_cache)),
    ));
    rows.push(MenuRow::toggle(
        "Parallel HTTP boost",
        prefs.parallel_http,
        Act::Render(RenderAction::ParallelHttp(!prefs.parallel_http)),
    ));
    rows
}

/// Caption style in the subtitle sheet: size, position, 4 colour swatches, box and Reset.
fn caption_rows(a: &Appearance) -> Vec<MenuRow> {
    let look = |action: appearance::Action| a.can(action).then_some(Act::Look(action));
    let mut rows = vec![
        MenuRow::head("Appearance"),
        MenuRow::step(
            "Size",
            a.caption_size_value(),
            look(appearance::Action::CaptionSize(Step::Down)),
            look(appearance::Action::CaptionSize(Step::Up)),
        ),
        // `−` raises the captions, `+` lowers them towards the edge.
        MenuRow::step(
            "Position",
            a.caption_position_value(),
            look(appearance::Action::CaptionPosition(Step::Down)),
            look(appearance::Action::CaptionPosition(Step::Up)),
        ),
        MenuRow::swatches("Colour", a.captions.color),
        MenuRow::toggle(
            "Background box",
            a.captions.boxed,
            Act::Look(appearance::Action::ToggleCaptionBox),
        ),
    ];
    if a.captions != appearance::Captions::default() {
        rows.push(MenuRow::option(
            "Reset subtitle style".to_owned(),
            false,
            Act::Look(appearance::Action::ResetCaptions),
        ));
    }
    rows
}

fn chapter_rows(chapters: &[ChapterInfo], pos: f64, long: bool) -> Vec<MenuRow> {
    let current = current_chapter(chapters, pos);
    chapters
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let title = c.title.trim();
            MenuRow::pick(
                if title.is_empty() {
                    format!("Chapter {}", n + 1)
                } else {
                    title.to_owned()
                },
                Some(clock(c.start_secs, long)),
                Some(n) == current,
                Act::Seek(c.start_secs.max(0.)),
            )
        })
        .collect()
}

fn speed_rows(speed: f64) -> Vec<MenuRow> {
    SPEEDS
        .iter()
        .map(|&v| {
            MenuRow::option(
                if v == 1. {
                    "Normal".into()
                } else {
                    format!("{v}×")
                },
                (speed - v).abs() < 0.01,
                Act::Speed(v),
            )
        })
        .collect()
}

/// "12 min", or seconds in the last minute.
fn time_left(d: Duration) -> String {
    let secs = d.as_secs_f64().ceil() as u64;
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min", secs.div_ceil(60))
    }
}

/// `running`: countdown minutes + remaining duration, or end of current video.
fn sleep_rows(running: Option<SleepView>) -> Vec<MenuRow> {
    let mut rows = vec![MenuRow::option(
        "Off".to_owned(),
        running.is_none(),
        Act::Sleep(None),
    )];
    for m in SLEEP_MINUTES {
        let chosen = match running {
            Some(SleepView::Minutes(set, left)) if set == m => Some(left),
            _ => None,
        };
        rows.push(MenuRow::pick(
            format!("{m} minutes"),
            chosen.map(|left| format!("Pauses in {}", time_left(left))),
            chosen.is_some(),
            Act::Sleep(Some(m)),
        ));
    }
    rows.push(MenuRow::pick(
        "End of current video".to_owned(),
        (running == Some(SleepView::EndOfVideo)).then(|| "Stops when this video ends".to_owned()),
        running == Some(SleepView::EndOfVideo),
        Act::SleepEndOfVideo,
    ));
    rows
}

/// What is playing and how, with the stats overlay switch (key I).
fn details_rows(s: &EngineState, title: &str, stats: bool) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if !title.trim().is_empty() {
        rows.push(MenuRow::line("Title", title.trim().to_owned()));
    }
    if s.duration_secs.is_finite() && s.duration_secs > 0. {
        rows.push(MenuRow::line(
            "Runtime",
            clock(s.duration_secs, s.duration_secs >= 3600.),
        ));
    }
    if s.width > 0 && s.height > 0 {
        let class = resolution_class(i64::from(s.width), i64::from(s.height));
        rows.push(MenuRow::line(
            "Picture",
            format!("{} × {} · {class}", s.width, s.height),
        ));
    }
    if !s.codec.is_empty() {
        let mut v = s.codec.to_uppercase();
        if s.video_fps > 0. {
            v.push_str(&format!(" · {:.3} fps", s.video_fps).replace(".000", ""));
        }
        rows.push(MenuRow::line("Video", v));
    }
    if !s.pixel_format.is_empty() {
        let range = match s.transfer {
            TransferFunction::Sdr => "SDR",
            TransferFunction::Pq => "HDR10",
            TransferFunction::Hlg => "HLG",
        };
        rows.push(MenuRow::line(
            "Format",
            format!("{} · {range}", s.pixel_format),
        ));
    }
    if !s.hwdec.is_empty() {
        rows.push(MenuRow::line("Decoder", s.hwdec.clone()));
    }
    if let Some((n, tr)) = s
        .audio_tracks
        .iter()
        .enumerate()
        .find(|(_, t)| Some(t.track_id) == s.selected_audio_id)
    {
        let v = [
            track_label(&tr.lang, &tr.title, n + 1),
            audio_codec_name(&tr.codec),
            channels_name(tr.channels),
        ]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        rows.push(MenuRow::line("Audio", v));
    }
    if let Some(h) = s.http_stats.as_ref().filter(|h| h.throughput_bps > 0) {
        rows.push(MenuRow::line(
            "Network",
            format!("{:.1} Mbit/s", h.throughput_bps as f64 * 8. / 1e6),
        ));
    }
    if s.buffered_ahead_secs > 0. {
        rows.push(MenuRow::line(
            "Buffer",
            format!("{:.0} s ahead", s.buffered_ahead_secs),
        ));
    }
    rows.push(MenuRow::line(
        "Frames",
        format!(
            "{} decoded · {} dropped",
            s.decoded_frames, s.dropped_frames
        ),
    ));
    rows.push(MenuRow::toggle("Stats overlay", stats, Act::Stats));
    rows.push(MenuRow::option(
        "Playback diagnostics".to_owned(),
        false,
        Act::StatsExpanded,
    ));
    rows
}

/// The keys the player answers to, exactly as [`Session::show`] reads them.
fn shortcut_rows() -> Vec<MenuRow> {
    [
        ("Space / K", "Play or pause"),
        ("Left / Right", "Back or forward 10 seconds"),
        ("J / L", "Back or forward 10 seconds"),
        ("Page Up / Page Down", "Previous or next chapter"),
        ("Home", "Back to the start"),
        ("S / Enter", "Skip intro or recap, or undo the skip"),
        ("N", "Next episode or clip"),
        ("Up / Down", "Show the controls and move between them"),
        ("Tab", "Next control"),
        ("M", "Mute"),
        ("C", "Next subtitle track"),
        ("Z", "Fit, fill, stretch"),
        ("F", "Full screen"),
        ("Double-click", "Full screen"),
        ("I", "Stats overlay"),
        ("Shift+I", "Expand or compact the stats HUD"),
        ("B", "Set or clear A-B loop"),
        (".", "Next frame while paused"),
        ("Esc", "Close a panel, leave full screen, then go back"),
    ]
    .into_iter()
    .map(|(k, what)| MenuRow::keys(k, what))
    .collect()
}

struct SheetOut {
    /// Acts picked this frame, in order.
    acts: Vec<Act>,
    /// A choice was made or Close was pressed.
    close: bool,
    /// A press landed outside the sheet and the button that opened it.
    outside: bool,
}

fn width_of(ctx: &egui::Context, s: &str, font: &egui::FontId) -> f32 {
    ctx.fonts(|f| {
        f.layout_no_wrap(s.to_owned(), font.clone(), C::WHITE)
            .size()
            .x
    })
}

/// The one dense glass sheet: a title with Close, then rows that scroll.
/// Focus is trapped inside while it is open: Up/Down walk Close and the
/// rows, Tab cycles them, Left/Right step a focused stepper, and when focus
/// cannot move further the arrows scroll the body.
#[allow(clippy::too_many_arguments)]
fn sheet(
    ctx: &egui::Context,
    hud: &Hud,
    title: &str,
    rows: &[MenuRow],
    pos: egui::Pos2,
    max_w: f32,
    room: f32,
    anchor: egui::Rect,
    keyboard: &mut bool,
    focus_row: &mut bool,
) -> SheetOut {
    let u = hud.u;
    let menu_id = egui::Id::new("veylo-hud-menu");
    let row_id = |i: usize| menu_id.with(("row", i));
    let close_id = menu_id.with("close");
    let key = |k| ctx.input(|i| i.key_pressed(k));
    let targets: Vec<egui::Id> = std::iter::once(close_id)
        .chain(
            rows.iter()
                .enumerate()
                .filter(|(_, r)| r.focusable())
                .map(|(i, _)| row_id(i)),
        )
        .collect();
    let focused = ctx.memory(|m| m.focused());
    let current = focused.and_then(|f| targets.iter().position(|&t| t == f));
    let tab = key(Key::Tab);
    let entering = (focused.is_none() && (key(Key::ArrowUp) || key(Key::ArrowDown)))
        || (current.is_none() && tab);
    // Requested only after the rows are drawn, so the Enter that opened the
    // sheet cannot also pick its first row.
    let mut focus_to = None;
    let mut scroll = 0;
    if std::mem::take(focus_row) || entering {
        *keyboard = true;
        focus_to = Some(
            rows.iter()
                .position(MenuRow::chosen)
                .or_else(|| rows.iter().position(MenuRow::focusable))
                .map_or(close_id, row_id),
        );
    } else if let Some(k) = current {
        // The sheet owns every arrow: focus never wanders to the HUD underneath.
        *keyboard = true;
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                targets[k],
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    tab: true,
                    ..Default::default()
                },
            )
        });
        let steps = ctx
            .input(|i| i.num_presses(Key::ArrowDown) as i32 - i.num_presses(Key::ArrowUp) as i32);
        let mut next = menu_step(k, steps, targets.len());
        if tab {
            let back = ctx.input(|i| i.modifiers.shift);
            let len = targets.len();
            next = if back {
                (k + len - 1) % len
            } else {
                (k + 1) % len
            };
        }
        if next != k {
            focus_to = Some(targets[next]);
        } else if steps != 0 {
            scroll = steps;
        }
    }

    let label_font = strong(15. * u);
    let small = strong(14. * u);
    let need = rows
        .iter()
        .map(|r| match &r.kind {
            Row::Head | Row::Note => 0.,
            Row::Pick { sub, .. } => {
                let sub_w = sub.as_ref().map_or(0., |s| {
                    width_of(ctx, s, &egui::FontId::proportional(13. * u))
                });
                width_of(ctx, &r.label, &label_font).max(sub_w) + 86. * u
            }
            Row::Step { .. } => width_of(ctx, &r.label, &small) + 186. * u,
            Row::Toggle { .. } => width_of(ctx, &r.label, &small) + 110. * u,
            Row::Swatches { .. } => width_of(ctx, &r.label, &small) + 164. * u,
            Row::Line(v) => width_of(ctx, v, &strong(14.5 * u)) + 136. * u,
            Row::Keys(k) => {
                width_of(ctx, k, &strong(12.5 * u))
                    + width_of(ctx, &r.label, &egui::FontId::proportional(13.5 * u))
                    + 64. * u
            }
        })
        .fold(width_of(ctx, title, &head(20. * u)) + 100. * u, f32::max);
    let sheet_w = need.clamp((300. * u).min(max_w), max_w);
    let head_h = 62. * u;
    let body_h = (room - head_h - 2.).max(48. * u * 3.);

    let mut acts = Vec::new();
    let mut close = false;
    let area = egui::Area::new(menu_id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .pivot(Align2::RIGHT_BOTTOM)
        .show(ctx, |ui| {
            let radius = 24. * u;
            let frame = egui::Frame::new()
                .fill(dense())
                .corner_radius(radius)
                .shadow(drop_shadow())
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    // The area is placed by its pivot, so it must be offered its full height.
                    ui.set_max_height(head_h + body_h);
                    let (_, hr) = ui.allocate_space(egui::vec2(sheet_w, head_h));
                    let close_r = egui::Rect::from_center_size(
                        egui::pos2(hr.right() - 14. * u - 19. * u, hr.center().y),
                        egui::Vec2::splat(38. * u),
                    );
                    let g = clipped(
                        ui,
                        title,
                        head(20. * u),
                        PEARL,
                        close_r.left() - hr.left() - 28. * u,
                        -0.4 * u,
                    );
                    ui.painter().galley(
                        egui::pos2(hr.left() + 20. * u, hr.center().y - g.size().y / 2.),
                        g,
                        PEARL,
                    );
                    if icon_button(
                        ui,
                        close_id,
                        close_r,
                        &icons::CLOSE,
                        "",
                        "Close",
                        false,
                        false,
                        hud,
                        1.,
                    )
                    .clicked()
                    {
                        close = true;
                    }
                    ui.painter().hline(
                        hr.x_range(),
                        hr.bottom() - 0.5,
                        egui::Stroke::new(1.0_f32, divider()),
                    );
                    egui::ScrollArea::vertical()
                        .id_salt(menu_id.with("body"))
                        .max_height(body_h)
                        .show(ui, |ui| {
                            if scroll != 0 {
                                ui.scroll_with_delta(egui::vec2(0., -48. * u * scroll as f32));
                            }
                            ui.add_space(8. * u);
                            for (i, row) in rows.iter().enumerate() {
                                if let Some(a) = sheet_row(ui, hud, row, row_id(i), sheet_w) {
                                    close |= a.closes();
                                    acts.push(a);
                                }
                            }
                            ui.add_space(8. * u);
                        });
                });
            rim(ui.painter(), frame.response.rect, radius, 1.);
        });
    let outside = ctx.input(|i| i.pointer.any_pressed())
        && ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p));
    if close || outside {
        focus_to = None;
    }
    if let Some(f) = focus_to {
        ctx.memory_mut(|m| m.request_focus(f));
        ctx.request_repaint();
    }
    SheetOut {
        acts,
        close,
        outside,
    }
}

/// A small rounded button inside a sheet row: − / + of a stepper, On/Off.
fn step_button(p: &egui::Painter, r: egui::Rect, hot: bool, on: Option<C>, enabled: bool) -> C {
    let fill = match on {
        Some(lamp) => lamp,
        None => white(if hot && enabled { 0.16 } else { 0.09 }),
    };
    p.rect_filled(r, 10. * (r.height() / 34.), fill);
    match (on.is_some(), enabled) {
        (true, _) => C::BLACK,
        (false, true) => PEARL,
        (false, false) => tone(PEARL, 0.35),
    }
}

/// Draws one row of a sheet and returns its act when picked or stepped.
fn sheet_row(
    ui: &mut egui::Ui,
    hud: &Hud,
    row: &MenuRow,
    id: egui::Id,
    sheet_w: f32,
) -> Option<Act> {
    let u = hud.u;
    let row_w = sheet_w - 16. * u;
    let focus_ring = |p: &egui::Painter, r: egui::Rect, round: f32| {
        // Inside the row: the sheet clips what stands off it.
        p.rect_stroke(
            r,
            round,
            egui::Stroke::new(ring_width(hud.tv), PEARL),
            egui::StrokeKind::Inside,
        );
    };
    match &row.kind {
        Row::Head => {
            let (_, r) = ui.allocate_space(egui::vec2(sheet_w, 32. * u));
            let mut job = egui::text::LayoutJob::default();
            let mut f = egui::TextFormat::simple(strong(11. * u), DUST);
            f.extra_letter_spacing = 0.9 * u;
            job.append(&row.label.to_uppercase(), 0., f);
            let g = ui.painter().layout_job(job);
            ui.painter().galley(
                egui::pos2(r.left() + 20. * u, r.bottom() - 6. * u - g.size().y),
                g,
                DUST,
            );
            None
        }
        Row::Note => {
            let g = ui.painter().layout(
                row.label.clone(),
                egui::FontId::proportional(13. * u),
                DUST,
                row_w - 24. * u,
            );
            let (_, r) = ui.allocate_space(egui::vec2(sheet_w, g.size().y + 16. * u));
            ui.painter()
                .galley(egui::pos2(r.left() + 20. * u, r.top() + 8. * u), g, DUST);
            None
        }
        Row::Line(value) => {
            let (_, r) = ui.allocate_space(egui::vec2(sheet_w, 28. * u));
            let x = r.left() + 20. * u;
            let p = ui.painter();
            p.text(
                egui::pos2(x, r.center().y),
                Align2::LEFT_CENTER,
                &row.label,
                egui::FontId::proportional(14. * u),
                DUST,
            );
            let g = clipped(
                ui,
                value,
                strong(14.5 * u),
                PEARL,
                r.right() - 20. * u - (x + 96. * u),
                0.,
            );
            let y = r.center().y - g.size().y / 2.;
            ui.painter().galley(egui::pos2(x + 96. * u, y), g, PEARL);
            None
        }
        Row::Keys(keys) => {
            let (_, r) = ui.allocate_space(egui::vec2(sheet_w, 34. * u));
            let p = ui.painter();
            let g = p.layout_no_wrap(keys.clone(), strong(12.5 * u), PEARL);
            let cap = egui::Rect::from_min_size(
                egui::pos2(r.left() + 18. * u, r.center().y - 12. * u),
                egui::vec2((g.size().x + 16. * u).max(26. * u), 24. * u),
            );
            p.rect_filled(cap, 6. * u, white(0.08));
            p.rect_stroke(
                cap,
                6. * u,
                egui::Stroke::new(1.0_f32, edge()),
                egui::StrokeKind::Inside,
            );
            p.galley(cap.center() - g.size() / 2., g, PEARL);
            let x = cap.right() + 12. * u;
            let what = clipped(
                ui,
                &row.label,
                egui::FontId::proportional(13.5 * u),
                PEARL,
                r.right() - 16. * u - x,
                0.,
            );
            let y = r.center().y - what.size().y / 2.;
            ui.painter().galley(egui::pos2(x, y), what, PEARL);
            None
        }
        Row::Pick { on, sub, act } => {
            let h = if sub.is_some() { 58. } else { 48. } * u;
            let (_, slot) = ui.allocate_space(egui::vec2(sheet_w, h + 2. * u));
            let r = egui::Rect::from_min_size(
                egui::pos2(slot.left() + 8. * u, slot.top()),
                egui::vec2(row_w, h),
            );
            let resp = ui
                .interact(r, id, egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, *on, &row.label)
            });
            if resp.gained_focus() {
                resp.scroll_to_me(None);
            }
            let p = ui.painter();
            let round = 16. * u;
            if *on {
                p.rect_filled(r, round, tone(hud.light, 0.16));
            }
            if resp.hovered() || resp.has_focus() {
                p.rect_filled(r, round, white(0.07));
            }
            let g = clipped(ui, &row.label, strong(15. * u), PEARL, row_w - 54. * u, 0.);
            let sub_g = sub.as_ref().map(|s| {
                clipped(
                    ui,
                    s,
                    egui::FontId::proportional(13. * u),
                    DUST,
                    row_w - 54. * u,
                    0.,
                )
            });
            let total = g.size().y + sub_g.as_ref().map_or(0., |s| 2. * u + s.size().y);
            let mut y = r.center().y - total / 2.;
            let gh = g.size().y;
            ui.painter()
                .galley(egui::pos2(r.left() + 12. * u, y), g, PEARL);
            y += gh + 2. * u;
            if let Some(s) = sub_g {
                ui.painter()
                    .galley(egui::pos2(r.left() + 12. * u, y), s, DUST);
            }
            let p = ui.painter();
            if *on {
                // The chosen row wears a pearl check.
                icons::paint(
                    p,
                    egui::Rect::from_center_size(
                        egui::pos2(r.right() - 21. * u, r.center().y),
                        egui::Vec2::splat(18. * u),
                    ),
                    &icons::CHECK,
                    PEARL,
                    false,
                );
            }
            if resp.has_focus() {
                focus_ring(p, r, round);
            }
            resp.clicked().then(|| act.clone())
        }
        Row::Step { value, dec, inc } => {
            let (_, slot) = ui.allocate_space(egui::vec2(sheet_w, 56. * u));
            let r = egui::Rect::from_min_size(
                egui::pos2(slot.left() + 8. * u, slot.top() + 3. * u),
                egui::vec2(row_w, 50. * u),
            );
            // One stop for the remote: Left/Right step it, the pointer
            // presses − or +.
            let resp = ui.interact(r, id, egui::Sense::focusable_noninteractive());
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Slider,
                    true,
                    format!("{}: {value}", row.label),
                )
            });
            if resp.gained_focus() {
                resp.scroll_to_me(None);
            }
            let cy = r.center().y;
            let plus = egui::Rect::from_center_size(
                egui::pos2(r.right() - 12. * u - 18. * u, cy),
                egui::vec2(36. * u, 34. * u),
            );
            let val = egui::Rect::from_center_size(
                egui::pos2(plus.left() - 29. * u, cy),
                egui::vec2(58. * u, 34. * u),
            );
            let minus = egui::Rect::from_center_size(
                egui::pos2(val.left() - 18. * u, cy),
                egui::vec2(36. * u, 34. * u),
            );
            let b_dec = ui
                .interact(minus, id.with("dec"), egui::Sense::CLICK)
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let b_inc = ui
                .interact(plus, id.with("inc"), egui::Sense::CLICK)
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let p = ui.painter();
            let round = 16. * u;
            p.rect_filled(r, round, white(if resp.has_focus() { 0.08 } else { 0.04 }));
            let label = clipped(
                ui,
                &row.label,
                strong(14. * u),
                PEARL,
                minus.left() - r.left() - 20. * u,
                0.,
            );
            let p = ui.painter();
            p.galley(
                egui::pos2(r.left() + 12. * u, cy - label.size().y / 2.),
                label,
                PEARL,
            );
            let ink = step_button(p, minus, b_dec.hovered(), None, dec.is_some());
            p.hline(
                (minus.center().x - 6. * u)..=(minus.center().x + 6. * u),
                cy,
                egui::Stroke::new(2. * u, ink),
            );
            let ink = step_button(p, plus, b_inc.hovered(), None, inc.is_some());
            icons::paint(
                p,
                egui::Rect::from_center_size(plus.center(), egui::Vec2::splat(16. * u)),
                &icons::PLUS,
                ink,
                false,
            );
            paint_figures(
                p,
                val.center(),
                Align2::CENTER_CENTER,
                value,
                &strong(13. * u),
                PEARL,
            );
            if resp.has_focus() {
                focus_ring(p, r, round);
            }
            let mut out = None;
            if b_dec.clicked() {
                out = dec.clone();
            }
            if b_inc.clicked() {
                out = inc.clone();
            }
            if resp.has_focus() {
                match arrow_steps(ui).signum() {
                    -1 => out = dec.clone(),
                    1 => out = inc.clone(),
                    _ => {}
                }
            }
            out
        }
        Row::Toggle { on, act } => {
            let (_, slot) = ui.allocate_space(egui::vec2(sheet_w, 56. * u));
            let r = egui::Rect::from_min_size(
                egui::pos2(slot.left() + 8. * u, slot.top() + 3. * u),
                egui::vec2(row_w, 50. * u),
            );
            let resp = ui
                .interact(r, id, egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *on, &row.label)
            });
            if resp.gained_focus() {
                resp.scroll_to_me(None);
            }
            let p = ui.painter();
            let round = 16. * u;
            let hot = resp.hovered() || resp.has_focus();
            p.rect_filled(r, round, white(if hot { 0.08 } else { 0.04 }));
            let text = if *on { "On" } else { "Off" };
            let g = p.layout_no_wrap(text.to_owned(), strong(13. * u), C::WHITE);
            let b = egui::Rect::from_min_size(
                egui::pos2(
                    r.right() - 12. * u - (g.size().x + 20. * u).max(52. * u),
                    r.center().y - 17. * u,
                ),
                egui::vec2((g.size().x + 20. * u).max(52. * u), 34. * u),
            );
            let label = clipped(
                ui,
                &row.label,
                strong(14. * u),
                PEARL,
                b.left() - r.left() - 24. * u,
                0.,
            );
            let p = ui.painter();
            p.galley(
                egui::pos2(r.left() + 12. * u, r.center().y - label.size().y / 2.),
                label,
                PEARL,
            );
            let ink = step_button(p, b, hot, on.then_some(hud.light), true);
            p.galley_with_override_text_color(b.center() - g.size() / 2., g, ink);
            if resp.has_focus() {
                focus_ring(p, r, round);
            }
            resp.clicked().then(|| act.clone())
        }
        Row::Swatches { selected } => {
            let (_, slot) = ui.allocate_space(egui::vec2(sheet_w, 56. * u));
            let r = egui::Rect::from_min_size(
                egui::pos2(slot.left() + 8. * u, slot.top() + 3. * u),
                egui::vec2(row_w, 50. * u),
            );
            let resp = ui.interact(r, id, egui::Sense::focusable_noninteractive());
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::RadioGroup,
                    true,
                    format!("{}: {}", row.label, selected.label()),
                )
            });
            if resp.gained_focus() {
                resp.scroll_to_me(None);
            }
            let round = 16. * u;
            ui.painter()
                .rect_filled(r, round, white(if resp.has_focus() { 0.08 } else { 0.04 }));
            let d = 24. * u;
            let gap = 10. * u;
            let n = CaptionColor::ALL.len();
            let total_w = n as f32 * d + (n.saturating_sub(1)) as f32 * gap;
            let x0 = r.right() - 12. * u - total_w;
            let cy = r.center().y;
            let label = clipped(
                ui,
                &row.label,
                strong(14. * u),
                PEARL,
                x0 - r.left() - 20. * u,
                0.,
            );
            ui.painter().galley(
                egui::pos2(r.left() + 12. * u, cy - label.size().y / 2.),
                label,
                PEARL,
            );
            let mut out = None;
            for (idx, col) in CaptionColor::ALL.iter().enumerate() {
                let cx = x0 + d * 0.5 + idx as f32 * (d + gap);
                let hit =
                    egui::Rect::from_center_size(egui::pos2(cx, cy), egui::Vec2::splat(d + 8. * u));
                let sw_resp = ui
                    .interact(hit, id.with(("sw", idx)), egui::Sense::CLICK)
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                sw_resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::RadioButton,
                        true,
                        *col == *selected,
                        col.label(),
                    )
                });
                let active = *col == *selected;
                let radius = if sw_resp.hovered() { d * 0.54 } else { d * 0.5 };
                let p = ui.painter();
                p.circle_filled(egui::pos2(cx, cy), radius, col.color());
                p.circle_stroke(
                    egui::pos2(cx, cy),
                    radius,
                    egui::Stroke::new(
                        if active { 2.5 * u } else { 1.0 * u },
                        if active { PEARL } else { white(0.24) },
                    ),
                );
                if sw_resp.clicked() && !active {
                    out = Some(Act::Look(appearance::Action::CaptionColor(*col)));
                }
            }
            if resp.has_focus() {
                focus_ring(ui.painter(), r, round);
                let step = arrow_steps(ui).signum();
                if step != 0 {
                    let cur = CaptionColor::ALL
                        .iter()
                        .position(|c| *c == *selected)
                        .unwrap_or(0);
                    let next = (cur as i32 + step).clamp(0, (n - 1) as i32) as usize;
                    if next != cur {
                        out = Some(Act::Look(appearance::Action::CaptionColor(
                            CaptionColor::ALL[next],
                        )));
                    }
                }
            }
            out
        }
    }
}

/// The sleep timer's badge in the top bar, right-aligned on `right`; returns `(width, rect)`.
fn sleep_badge(
    p: &egui::Painter,
    right: egui::Pos2,
    label: &str,
    hud: &Hud,
    t: f32,
) -> (f32, egui::Rect) {
    let u = hud.u;
    let font = strong(13. * u);
    let size = figures(p, label, &font).1;
    let w = 12. * u + 16. * u + 6. * u + size.x + 12. * u;
    let r = egui::Rect::from_min_size(
        egui::pos2(right.x - w, right.y - 16. * u),
        egui::vec2(w, 32. * u),
    );
    p.rect_filled(r, r.height() / 2., tone(dense(), t));
    rim(p, r, r.height() / 2., t);
    icons::paint(
        p,
        egui::Rect::from_center_size(
            egui::pos2(r.left() + 20. * u, r.center().y),
            egui::Vec2::splat(16. * u),
        ),
        &icons::MOON,
        tone(hud.light, t),
        false,
    );
    paint_figures(
        p,
        egui::pos2(r.left() + 34. * u, r.center().y),
        Align2::LEFT_CENTER,
        label,
        &font,
        tone(PEARL, t),
    );
    (w, r)
}

fn clock(t: f64, long: bool) -> String {
    let t = if t.is_finite() { t.max(0.) as u64 } else { 0 };
    if long {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.save();
        self.present_alive.store(false, Relaxed);
        let handle = self.handle.take();
        if let Some(h) = &handle {
            h.stop();
        }
        let present = self.present_thread.take();
        let presenter = self.presenter.clone();
        let id = self.id;
        // Off the UI thread: wait for the engine, then for the present thread,
        // so no picture of this session reaches the presenter afterwards.
        std::thread::spawn(move || {
            if let Some(h) = handle {
                h.join();
            }
            if let Some(thread) = present {
                let _ = thread.join();
            }
            // A newer session owns the presenter (and cancelled the trim).
            if SESSION.load(Relaxed) == id {
                presenter.reset_for_new_session();
                playback::DeferredTrim::shared().schedule();
            }
        });
        if SESSION.load(Relaxed) == id {
            // The held picture (and its decoder surface) goes now; a late one
            // is dropped by the reset above.
            self.presenter.reset_for_new_session();
            #[cfg(target_os = "android")]
            {
                crate::android::update_pip(false, 16, 9);
                crate::android::set_immersive(false);
            }
        }
    }
}

fn next_fit_mode(fit: FitMode) -> FitMode {
    match fit {
        FitMode::Fit => FitMode::Fill,
        FitMode::Fill => FitMode::Stretch,
        FitMode::Stretch => FitMode::Fit,
    }
}

fn fit_label_str(fit: FitMode) -> &'static str {
    match fit {
        FitMode::Fit => "Fit",
        FitMode::Fill => "Fill",
        FitMode::Stretch => "Stretch",
    }
}

fn apply_fullscreen(ctx: &egui::Context, on: bool) {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android::set_immersive(on);
    }
    #[cfg(not(target_os = "android"))]
    {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }
}

/// The HUD after a touch tap: `show` it (input now) or hide it (input long ago, and hidden
/// even while paused until the next input). `(last_input, tap_hidden)`.
fn hud_after_tap(show: bool, now: Instant) -> (Instant, bool) {
    if show {
        (now, false)
    } else {
        (now.checked_sub(HUD_IDLE).unwrap_or(now), true)
    }
}

/// Alpha of the black layer for touch brightness `b`; `None` at full brightness.
fn dim_alpha(b: f32) -> Option<u8> {
    if !b.is_finite() || b >= gestures::BRIGHTNESS_MAX - 0.001 {
        return None;
    }
    let b = b.clamp(gestures::BRIGHTNESS_MIN, gestures::BRIGHTNESS_MAX);
    Some(((1. - b) * 255.).round() as u8)
}

/// Where Page Up / Page Down go: the next chapter's start, or back to the start of this one
/// (the previous one within its first seconds). `None` without chapters there.
fn chapter_step(chapters: &[ChapterInfo], pos: f64, forward: bool) -> Option<f64> {
    if forward {
        return chapters
            .iter()
            .map(|c| c.start_secs)
            .find(|&start| start > pos + 0.5);
    }
    let cur = current_chapter(chapters, pos)?;
    let start = chapters[cur].start_secs;
    if pos - start > 3. || cur == 0 {
        Some(start)
    } else {
        Some(chapters[cur - 1].start_secs)
    }
}

/// The intro or recap to skip by itself: `skip` (the one playing) the first time playback is
/// in it, when auto skip is on. Every segment entered is remembered, so it is skipped at most
/// once and Undo lets it play.
fn auto_skip(enabled: bool, entered: &mut Vec<i64>, skip: Option<Segment>) -> Option<Segment> {
    let seg = skip?;
    let key = (seg.start * 1000.).round() as i64;
    if entered.contains(&key) {
        return None;
    }
    entered.push(key);
    enabled.then_some(seg)
}

/// The Up Next seconds left after `dt` seconds: counted only while playing, at most one second
/// per frame, zero once the film ended. Without auto next it never counts.
fn up_next_left(left: f64, dt: f64, playing: bool, ended: bool, auto: bool) -> f64 {
    if !auto {
        left
    } else if ended {
        0.
    } else if playing && dt.is_finite() {
        left - dt.clamp(0., 1.)
    } else {
        left
    }
}

/// Up Next plays by itself: only with auto next, once the count ran out.
fn up_next_fires(left: f64, auto: bool) -> bool {
    auto && left <= 0.
}

/// Whether to warm the next episode's stream: Up Next is up, the credits started, or the end
/// is within [`PREWARM_LEAD`].
fn prewarm_due(up_next: bool, segments: &[Segment], pos: f64, dur: f64) -> bool {
    if up_next {
        return true;
    }
    if !(dur.is_finite() && dur > 120. && pos.is_finite() && pos > 0.) {
        return false;
    }
    let credits = segments
        .iter()
        .any(|s| s.kind == SegmentKind::Credits && pos >= s.start && s.start > dur * 0.5);
    credits || dur - pos <= PREWARM_LEAD
}

/// Resolves `ep`'s source the way Play would and fetches its head in the background, once per
/// episode. Nothing about the link or its headers is logged; failures are ignored.
fn prewarm_episode(
    prewarmed: &mut Option<String>,
    source: Option<&(Arc<Media>, String)>,
    ep: &EpisodeChoice,
) {
    if prewarmed.as_deref() == Some(ep.video_id.as_str()) {
        return;
    }
    *prewarmed = Some(ep.video_id.clone());
    let Some((media, _)) = source else { return };
    if media.kind != "series" {
        return;
    }
    let Ok(rt) = backend::runtime() else { return };
    let (media, video) = (media.clone(), ep.video_id.clone());
    rt.spawn(async move {
        // A downloaded episode opens from disk.
        if backend::find_download(&media.key(), &video).is_some() {
            return;
        }
        let ctx = backend::autoplay_context_for_media(&media, &video, None);
        let pick = backend::autoplay_for(&media.kind, &video, ctx).await;
        if let Some(src) = pick.best.filter(|s| s.kind == backend::SourceKind::Direct) {
            let _ = playback::prewarm_next(src.url, src.headers);
        }
    });
}

/// The double-tap seek ripple: a circle swelling on the tapped side with the step's label.
/// Whether it still animates (asks for the next frame); under reduced motion it holds still.
fn paint_ripple(
    p: &egui::Painter,
    rect: egui::Rect,
    r: Ripple,
    hud: &Hud,
    reduce_motion: bool,
) -> bool {
    let u = hud.u;
    let k = (r.at.elapsed().as_secs_f32() / RIPPLE.as_secs_f32()).clamp(0., 1.);
    let x = if r.forward {
        rect.right() - rect.width() / 6.
    } else {
        rect.left() + rect.width() / 6.
    };
    let c = egui::pos2(x, rect.center().y);
    let (radius, alpha, label) = if reduce_motion {
        (84. * u, 0.16, 1.)
    } else {
        let e = 1. - (1. - k).powi(3);
        (
            48. * u + 72. * u * e,
            0.22 * (1. - k),
            (1. - (k - 0.6).max(0.) / 0.4).clamp(0., 1.),
        )
    };
    p.circle_filled(c, radius, white(alpha));
    p.text(
        c,
        Align2::CENTER_CENTER,
        gestures::ripple_label(r.forward, r.count, KEY_SEEK),
        strong(18. * u),
        tone(PEARL, label),
    );
    !reduce_motion && k < 1.
}

/// The horizontal drag's preview: the target clock and how far it moves.
fn paint_scrub(p: &egui::Painter, rect: egui::Rect, to: f64, delta: f64, long: bool, hud: &Hud) {
    let u = hud.u;
    let big = p.layout_no_wrap(clock(to, long), head(28. * u), PEARL);
    let small = p.layout_no_wrap(gestures::signed_clock(delta), strong(14. * u), hud.light);
    let (bs, ss) = (big.size(), small.size());
    let card = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2(bs.x.max(ss.x) + 40. * u, bs.y + ss.y + 28. * u),
    );
    panel(p, card, 18. * u);
    let top = card.top() + 12. * u;
    p.galley(egui::pos2(card.center().x - bs.x / 2., top), big, PEARL);
    p.galley(
        egui::pos2(card.center().x - ss.x / 2., top + bs.y + 4. * u),
        small,
        hud.light,
    );
}

/// The volume (right) or brightness (left) pill while a vertical drag adjusts it.
fn paint_level(p: &egui::Painter, rect: egui::Rect, kind: DragKind, value: f32, hud: &Hud) {
    let (label, max) = match kind {
        DragKind::Volume => ("Volume", VOLUME_MAX as f32),
        DragKind::Brightness => ("Brightness", gestures::BRIGHTNESS_MAX),
        DragKind::Scrub => return,
    };
    let u = hud.u;
    let w = (220. * u).min(rect.width() - 2. * hud.m).max(120.);
    let h = 54. * u;
    let x = if kind == DragKind::Volume {
        rect.right() - hud.m - w
    } else {
        rect.left() + hud.m
    };
    let card = egui::Rect::from_min_size(
        egui::pos2(x, rect.top() + hud.m + hud.orb + 16. * u),
        egui::vec2(w, h),
    );
    panel(p, card, h / 2.);
    let pad = 18. * u;
    let row = card.top() + 18. * u;
    p.text(
        egui::pos2(card.left() + pad, row),
        Align2::LEFT_CENTER,
        label,
        strong(13. * u),
        PEARL,
    );
    p.text(
        egui::pos2(card.right() - pad, row),
        Align2::RIGHT_CENTER,
        format!("{} %", (value * 100.).round() as i32),
        strong(13. * u),
        DUST,
    );
    let bar_y = card.bottom() - 16. * u;
    let (x0, x1) = (card.left() + pad, card.right() - pad);
    let f = if value.is_finite() {
        (value / max).clamp(0., 1.)
    } else {
        0.
    };
    p.line_segment(
        [egui::pos2(x0, bar_y), egui::pos2(x1, bar_y)],
        egui::Stroke::new(4. * u, white(0.18)),
    );
    if f > 0. {
        p.line_segment(
            [egui::pos2(x0, bar_y), egui::pos2(x0 + (x1 - x0) * f, bar_y)],
            egui::Stroke::new(4. * u, hud.light),
        );
    }
}

// Account for actual progression, excluding pauses, backwards jumps and seeks.
fn played_delta(before: f64, after: f64) -> f64 {
    let delta = after - before;
    if (0.0..=1.5).contains(&delta) {
        delta
    } else {
        0.
    }
}

/// Which global shortcuts this frame may act on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct KeyGate {
    /// Space toggles playback.
    pause: bool,
    /// Left/Right seek.
    seek: bool,
    /// M, C, I and F.
    letters: bool,
}

/// A focused widget owns Space/Enter and the arrows (sliders adjust, buttons
/// move focus); an open menu owns the arrows; TV arrows always navigate;
/// Ctrl/Alt/Cmd combinations are never player shortcuts; and on a TV the
/// press that wakes a hidden HUD (`blind`) only shows it.
fn key_gate(focused: bool, menu: bool, plain: bool, tv: bool, blind: bool) -> KeyGate {
    KeyGate {
        pause: plain && !focused && !blind,
        seek: plain && !focused && !menu && !tv,
        letters: plain && !blind,
    }
}

/// The C key: `(enable, next)`. Turning disabled subtitles back on shows the
/// selected track before cycling to another one.
fn subtitle_key(enabled: bool, has_source: bool) -> (bool, bool) {
    if enabled {
        (false, true)
    } else {
        (true, !has_source)
    }
}

/// Play/pause from Space, K, a click or the centre button: `Some(0.)` (seek there and play)
/// once the film ended, where toggling the pause would do nothing.
fn toggle_or_replay(ended: bool) -> Option<f64> {
    ended.then_some(0.)
}

/// Whether a source whose pictures never drew should be opened again without zero-copy:
/// it asked for DMA-BUFs and every picture the renderer refused was one.
fn dmabuf_retry(dmabuf: bool, c: PresenterCounters) -> bool {
    dmabuf && c.drawn == 0 && c.dmabuf_failures > 0 && c.dmabuf_failures == c.import_failures
}

/// Progress is written on the frame playback becomes paused.
fn pause_flush(was_paused: bool, paused: bool) -> bool {
    paused && !was_paused
}

/// Absolute target of a relative step, or `None` when the duration is unknown.
fn seek_target(from: f64, delta: f64, dur: f64) -> Option<f64> {
    (dur.is_finite() && dur > 0. && from.is_finite() && delta.is_finite())
        .then(|| (from + delta).clamp(0., dur))
}

/// A pending seek stops holding the bar once the engine reports it, once the
/// engine settled elsewhere without buffering, or after [`SEEK_HOLD`].
fn seek_settled(target: f64, position: f64, buffering: bool, ended: bool, held: Duration) -> bool {
    // An `ended` read right after a seek away from the end is the state from before it: only
    // one that outlasts the settle time means the seek ran to the end.
    (ended && held >= SEEK_SETTLE)
        || (position - target).abs() < 1.5
        || held >= SEEK_HOLD
        || (!buffering && held >= SEEK_SETTLE)
}

/// Volume after `steps` arrow presses, on the [`VOLUME_STEP`] grid.
fn volume_step(v: f64, steps: i32) -> f64 {
    let v = if v.is_finite() { v } else { 1. };
    let grid = (v / VOLUME_STEP).round() + f64::from(steps);
    ((grid * VOLUME_STEP * 100.).round() / 100.).clamp(0., VOLUME_MAX)
}

/// Volume at fraction `f` of the slider, held at 100 % near it.
fn volume_at(f: f32) -> f64 {
    let f = if f.is_finite() { f.clamp(0., 1.) } else { 0. };
    let v = f64::from(f) * VOLUME_MAX;
    if (v - 1.).abs() < 0.04 {
        1.
    } else {
        v
    }
}

/// Fraction of the bar a pointer press ends on, once: the last point under
/// the pointer when the press spanned frames, the tap point when press and
/// release came in one frame (never both, nothing while still down).
fn press_end(
    was_down: bool,
    down: bool,
    tapped: bool,
    last: Option<f32>,
    tap: Option<f32>,
) -> Option<f32> {
    let f = match (down, was_down, tapped) {
        (true, ..) => None,
        (false, true, _) => last,
        (false, false, true) => tap,
        (false, false, false) => None,
    }?;
    f.is_finite().then(|| f.clamp(0., 1.))
}

/// An engine error stops playback: the engine reports only unplayable sources in
/// `error`; everything it plays on after (a failed seek or track switch, a decode
/// error mid-stream, an unreadable subtitle file) is a `warning` instead.
fn fatal_error(error: Option<&str>) -> bool {
    error.is_some()
}

/// The fixed English line for a recoverable engine problem, if it is worth one
/// (never the engine's own text: it can carry a file name or a link). Subtitle
/// files are reported by the subtitle flow itself; decode hiccups only in the log.
/// `seen`: a picture was shown (before one, a failed seek is the resume position).
fn warning_notice(warning: &str, seen: bool) -> Option<&'static str> {
    if warning.starts_with("seek to ") {
        Some(if seen {
            "Could not jump there"
        } else {
            "Could not resume there; playing from the start"
        })
    } else if warning.starts_with("selecting audio track") {
        Some("Could not switch the audio track")
    } else if warning.starts_with("subtitle track not available") {
        Some("Could not switch the subtitles")
    } else {
        None
    }
}

// ---- Playback profile (`VEYLO_PROFILE`) -------------------------------------
// One fixed line of numbers on stderr about every [`PROFILE_EVERY`] while
// playing. Counters run from the first picture handed to the UI. Nothing here
// exists without `VEYLO_PROFILE`. Never a URL, file name, header, error or
// other text: numbers and one fixed draw-path word.

/// How often the profile line is printed while playing.
const PROFILE_EVERY: Duration = Duration::from_secs(2);
/// Upload timings kept for one line at most.
const PROFILE_SAMPLES: usize = 4096;

/// Counters that are totals since the engine or session started.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Totals {
    decoded: u64,
    late: u64,
    error: u64,
    host: u64,
    coalesced: u64,
    uploaded: u64,
    drawn: u64,
    dmabuf_draws: u64,
    cpu_draws: u64,
    import_failures: u64,
    rebuffers: u64,
    underruns: u64,
}

impl Totals {
    fn read(s: &EngineState, d: &PlaybackDiagnostics, c: PresenterCounters) -> Self {
        Self {
            decoded: s.decoded_frames,
            late: d.drops.late_sync,
            error: d.drops.decode_error,
            host: d.drops.host_overflow,
            coalesced: c.coalesced,
            uploaded: c.uploaded,
            drawn: c.drawn,
            dmabuf_draws: c.dmabuf_draws,
            cpu_draws: c.cpu_draws,
            import_failures: c.import_failures + c.unsupported,
            rebuffers: u64::from(d.rebuffer.count),
            underruns: d.audio.underruns,
        }
    }

    /// Growth since `base` (an engine restart never goes negative).
    fn since(self, base: Self) -> Self {
        Self {
            decoded: self.decoded.saturating_sub(base.decoded),
            late: self.late.saturating_sub(base.late),
            error: self.error.saturating_sub(base.error),
            host: self.host.saturating_sub(base.host),
            coalesced: self.coalesced.saturating_sub(base.coalesced),
            uploaded: self.uploaded.saturating_sub(base.uploaded),
            drawn: self.drawn.saturating_sub(base.drawn),
            dmabuf_draws: self.dmabuf_draws.saturating_sub(base.dmabuf_draws),
            cpu_draws: self.cpu_draws.saturating_sub(base.cpu_draws),
            import_failures: self.import_failures.saturating_sub(base.import_failures),
            rebuffers: self.rebuffers.saturating_sub(base.rebuffers),
            underruns: self.underruns.saturating_sub(base.underruns),
        }
    }
}

/// One profile line's figures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ProfileSample {
    time_ms: u64,
    pos_secs: f64,
    target_fps: f64,
    hardware: bool,
    counts: Totals,
    upload_p50_us: u32,
    upload_p95_us: u32,
    av_offset_ms: f64,
    /// Direct output (Android): pictures released to the display and dropped as late in this
    /// session, and whether the picture leaves as HDR.
    direct_shown: u64,
    direct_late: u64,
    hdr_out: bool,
    path: &'static str,
}

#[derive(Default)]
struct Profile {
    /// The first picture handed to the UI and the totals just before it.
    start: Option<(Instant, Totals)>,
    last_line: Option<Instant>,
    /// Import / upload times (µs) of new pictures since the last line.
    upload_us: Vec<u32>,
    /// The presenter's upload count at the last sample.
    last_uploaded: u64,
}

impl Profile {
    /// Called at the first picture; only the first call sets the start.
    fn begin(&mut self, handle: &PlayerHandle, s: &EngineState) {
        if self.start.is_none() {
            let d = handle.diagnostics();
            self.start = Some((
                Instant::now(),
                Totals::read(s, &d, PresenterCounters::default()),
            ));
            self.upload_us.reserve(256);
        }
    }

    /// Records the last draw's import + upload time when a new picture went up.
    fn sample(&mut self, presenter: &VideoPresenter, uploaded: u64) {
        if uploaded == self.last_uploaded {
            return;
        }
        self.last_uploaded = uploaded;
        let d = presenter.draw_info();
        let ms = d.import_ms + d.upload_ms;
        if self.upload_us.len() < PROFILE_SAMPLES && ms.is_finite() && ms >= 0. {
            self.upload_us
                .push((ms * 1000.).round().min(u32::MAX as f32) as u32);
        }
    }

    /// The line due now, if one is (call only while playing).
    fn tick(
        &mut self,
        handle: &PlayerHandle,
        s: &EngineState,
        presenter: &VideoPresenter,
        output: Option<playback::VideoOutput>,
    ) -> Option<String> {
        let (start, base) = self.start?;
        let now = Instant::now();
        let since = self.last_line.unwrap_or(start);
        if now.saturating_duration_since(since) < PROFILE_EVERY {
            return None;
        }
        self.last_line = Some(now);
        let d = handle.diagnostics();
        let c = presenter.counters();
        self.upload_us.sort_unstable();
        let sample = ProfileSample {
            time_ms: u64::try_from(now.saturating_duration_since(start).as_millis())
                .unwrap_or(u64::MAX),
            pos_secs: s.position_secs,
            target_fps: target_fps(s.video_fps, d.content_frame_ms),
            hardware: d.decoder.hw_active,
            counts: Totals::read(s, &d, c).since(base),
            upload_p50_us: percentile(&self.upload_us, 0.50),
            upload_p95_us: percentile(&self.upload_us, 0.95),
            av_offset_ms: s.audio_sync_offset_ms,
            direct_shown: output.map_or(0, |o| o.rendered),
            direct_late: output.map_or(0, |o| o.late),
            hdr_out: output.is_some_and(|o| o.hdr),
            path: if output.is_some_and(|o| o.direct) {
                // The decoder renders into the display's layer: nothing is drawn here.
                "direct"
            } else {
                draw_path_word(
                    presenter.draw_info().path,
                    presenter.has_gl_renderer(),
                    c.cpu_draws,
                )
            },
        };
        self.upload_us.clear();
        Some(profile_line(&sample))
    }
}

/// The profile line's draw-path word: `dmabuf`, `layer` (macOS: the decoder's pixel buffer on
/// the system video layer), `layer_copied` (a CPU picture copied into one), `cpu`,
/// `cpu_fallback` (the RGBA texture without the GL presenter) or `none`.
fn draw_path_word(path: DrawPath, gl_renderer: bool, cpu_draws: u64) -> &'static str {
    match path {
        #[cfg(windows)]
        DrawPath::DmaBuf(veylo_player::render::DmaBufImportPath::D3d11Texture) => "d3d11_texture",
        #[cfg(windows)]
        DrawPath::DmaBuf(veylo_player::render::DmaBufImportPath::D3d11GpuCopy) => "d3d11_gpu_copy",
        DrawPath::DmaBuf(_) => "dmabuf",
        DrawPath::SystemLayer { zero_copy: true } => "layer",
        DrawPath::SystemLayer { zero_copy: false } => "layer_copied",
        DrawPath::CpuUpload => "cpu",
        DrawPath::None if !gl_renderer && cpu_draws > 0 => "cpu_fallback",
        DrawPath::None => "none",
    }
}

/// The container's frame rate, else the one the packet durations give.
fn target_fps(video_fps: f64, content_frame_ms: f32) -> f64 {
    if video_fps.is_finite() && video_fps > 0. {
        video_fps
    } else if content_frame_ms.is_finite() && content_frame_ms > 0. {
        1000. / f64::from(content_frame_ms)
    } else {
        0.
    }
}

/// Nearest-rank percentile of sorted samples, 0 when there are none.
fn percentile(sorted: &[u32], q: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q.clamp(0., 1.) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// A finite number with `places` decimals (anything else prints as 0).
fn fixed(v: f64, places: usize) -> String {
    format!("{:.*}", places, if v.is_finite() { v } else { 0. })
}

/// The profile line: a fixed prefix and fixed `key=number` fields only.
fn profile_line(p: &ProfileSample) -> String {
    let c = &p.counts;
    format!(
        "Veylo playback time_ms={} pos_s={} target_fps={} hw={} decoded={} \
         drop_late={} drop_error={} drop_host={} coalesced={} uploaded={} drawn={} \
         dmabuf_draws={} cpu_draws={} import_failures={} \
         upload_p50_us={} upload_p95_us={} rebuffers={} audio_underruns={} av_offset_ms={} \
         direct_shown={} direct_late={} hdr_out={} path={}",
        p.time_ms,
        fixed(p.pos_secs, 3),
        fixed(p.target_fps, 3),
        u8::from(p.hardware),
        c.decoded,
        c.late,
        c.error,
        c.host,
        c.coalesced,
        c.uploaded,
        c.drawn,
        c.dmabuf_draws,
        c.cpu_draws,
        c.import_failures,
        p.upload_p50_us,
        p.upload_p95_us,
        c.rebuffers,
        c.underruns,
        fixed(p.av_offset_ms, 1),
        p.direct_shown,
        p.direct_late,
        u8::from(p.hdr_out),
        p.path,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn clock_formats_short_and_long_runtimes() {
        assert_eq!(super::clock(75., false), "1:15");
        assert_eq!(super::clock(3725., true), "1:02:05");
        assert_eq!(super::clock(f64::NAN, true), "0:00:00");
    }

    #[test]
    fn paused_time_and_seeks_are_not_watched_time() {
        for n in [0., 9., 10., 20., 3600., f64::NAN] {
            assert_eq!(super::played_delta(10., n), 0.);
        }
        assert_eq!(super::played_delta(10., 10.5), 0.5);
    }

    #[test]
    fn focused_widgets_and_menus_own_their_keys() {
        use super::key_gate;
        // Desktop, nothing focused: every shortcut works.
        let g = key_gate(false, false, true, false, false);
        assert!(g.pause && g.seek && g.letters);
        // A focused control owns Space and the arrows, not the letters.
        let g = key_gate(true, false, true, false, false);
        assert!(!g.pause && !g.seek && g.letters);
        // An open menu owns the arrows.
        assert!(!key_gate(false, true, true, false, false).seek);
        // TV arrows navigate, never seek.
        assert!(!key_gate(false, false, true, true, false).seek);
        // Ctrl+C, Ctrl+F, Alt+Left ... are not player shortcuts.
        let g = key_gate(false, false, false, false, false);
        assert!(!g.pause && !g.seek && !g.letters);
        // The press that wakes a hidden TV HUD only shows it.
        let g = key_gate(false, false, true, true, true);
        assert!(!g.pause && !g.letters);
    }

    #[test]
    fn subtitle_key_reenables_before_cycling() {
        assert_eq!(super::subtitle_key(true, true), (false, true));
        assert_eq!(super::subtitle_key(false, true), (true, false));
        assert_eq!(super::subtitle_key(false, false), (true, true));
    }

    #[test]
    fn relative_steps_become_clamped_absolute_targets() {
        use super::seek_target;
        assert_eq!(seek_target(50., 10., 100.), Some(60.));
        assert_eq!(seek_target(5., -10., 100.), Some(0.));
        assert_eq!(seek_target(95., 10., 100.), Some(100.));
        // Repeated presses build on the pending target, not the stale position.
        let first = seek_target(50., 10., 100.).unwrap();
        assert_eq!(seek_target(first, 10., 100.), Some(70.));
        assert_eq!(seek_target(50., 10., 0.), None);
        assert_eq!(seek_target(50., 10., f64::NAN), None);
        assert_eq!(seek_target(50., f64::NAN, 100.), None);
    }

    #[test]
    fn pending_seek_holds_while_the_engine_catches_up() {
        use super::seek_settled;
        use std::time::Duration;
        let ms = Duration::from_millis;
        // A slow network seek keeps the bar on its target instead of snapping back.
        assert!(!seek_settled(600., 120., true, false, ms(2_000)));
        assert!(!seek_settled(600., 120., false, false, ms(300)));
        // Reported, settled elsewhere, ended or timed out: release it.
        assert!(seek_settled(600., 600.4, true, false, ms(50)));
        assert!(seek_settled(600., 596., false, false, ms(1_000)));
        // A stale `ended` from before a seek away from the end does not release the bar
        // (repeated Left presses from the end add up); one that lasts does.
        assert!(!seek_settled(600., 120., true, true, ms(10)));
        assert!(!seek_settled(600., 120., false, true, ms(300)));
        assert!(seek_settled(600., 120., true, true, ms(1_000)));
        assert!(seek_settled(600., 120., true, false, ms(8_000)));
    }

    #[test]
    fn volume_steps_snap_to_the_grid_and_clamp() {
        use super::volume_step;
        assert_eq!(volume_step(1., 1), 1.05);
        assert_eq!(volume_step(1., -2), 0.9);
        assert_eq!(volume_step(0.73, 1), 0.8);
        assert_eq!(volume_step(0.73, -1), 0.7);
        assert_eq!(volume_step(0.02, -3), 0.);
        assert_eq!(volume_step(1.48, 5), 1.5);
        assert_eq!(volume_step(0.95, 1), 1.);
        assert_eq!(volume_step(f64::NAN, 0), 1.);
    }

    #[test]
    fn menu_focus_moves_inside_its_options() {
        use super::{menu_button, menu_step, Item, Menu, HUD_IDS};
        assert_eq!(menu_step(0, -1, 4), 0);
        assert_eq!(menu_step(0, 2, 4), 2);
        assert_eq!(menu_step(3, 1, 4), 3);
        assert_eq!(menu_step(0, 1, 1), 0);
        let hud = egui::Id::new("hud");
        // Every sheet returns focus to its own button, which a TV HUD remembers.
        for (i, a) in Menu::ALL.iter().enumerate() {
            assert!(HUD_IDS.contains(&a.key()), "{a:?}");
            assert_eq!(menu_button(hud, *a), hud.with(a.key()));
            for b in &Menu::ALL[i + 1..] {
                assert_ne!(menu_button(hud, *a), menu_button(hud, *b));
            }
        }
        for item in [
            Item::Chapters,
            Item::Speed,
            Item::Sleep,
            Item::Shortcuts,
            Item::Info,
            Item::Back10,
            Item::Play,
            Item::Fwd10,
            Item::Seek,
            Item::Audio,
            Item::Subtitles,
            Item::Fit,
            Item::Full,
            Item::Mute,
            Item::Volume,
            Item::Episodes,
            Item::Clips,
            Item::Sources,
            Item::Picture,
            Item::Next,
        ] {
            assert!(HUD_IDS.contains(&item.key()), "{item:?}");
        }
    }

    #[test]
    fn auto_skip_fires_once_per_segment_and_undo_lets_it_play() {
        use super::{active_skip, auto_skip, chapter_segments};
        let ch = [
            chapter(0., "Cold open"),
            chapter(40., "Opening"),
            chapter(130., "Part 1"),
        ];
        let segs = chapter_segments(&ch, 1600.);
        let mut entered = Vec::new();
        // Not in a segment: nothing.
        assert!(auto_skip(true, &mut entered, active_skip(&segs, 20.)).is_none());
        // Entering the intro skips it once.
        let seg = auto_skip(true, &mut entered, active_skip(&segs, 41.)).expect("skipped");
        assert_eq!((seg.start, seg.end), (40., 130.));
        // Undo puts playback back inside it: it is not skipped again.
        assert!(auto_skip(true, &mut entered, active_skip(&segs, 41.)).is_none());
        assert!(auto_skip(true, &mut entered, active_skip(&segs, 90.)).is_none());
        // With auto skip off a segment is only remembered, never skipped.
        let mut off = Vec::new();
        assert!(auto_skip(false, &mut off, active_skip(&segs, 50.)).is_none());
        assert_eq!(off.len(), 1);
        // Turning it on later does not skip a segment already entered.
        assert!(auto_skip(true, &mut off, active_skip(&segs, 60.)).is_none());
    }

    #[test]
    fn up_next_counts_only_with_auto_next() {
        use super::{up_next_fires, up_next_left, UP_NEXT};
        // Playing: counts down, at most one second per frame.
        assert_eq!(
            up_next_left(UP_NEXT, 0.25, true, false, true),
            UP_NEXT - 0.25
        );
        assert_eq!(up_next_left(UP_NEXT, 9., true, false, true), UP_NEXT - 1.);
        // Paused or buffering: holds.
        assert_eq!(up_next_left(10., 0.5, false, false, true), 10.);
        // The end plays it at once.
        assert_eq!(up_next_left(10., 0.5, false, true, true), 0.);
        assert!(up_next_fires(0., true));
        assert!(!up_next_fires(0.5, true));
        // Auto next off: never counts, never plays by itself, even at the end.
        assert_eq!(up_next_left(UP_NEXT, 0.5, true, false, false), UP_NEXT);
        assert_eq!(up_next_left(UP_NEXT, 0.5, false, true, false), UP_NEXT);
        assert!(!up_next_fires(0., false));
        assert!(!up_next_fires(-3., false));
    }

    #[test]
    fn the_next_episode_is_warmed_near_the_end() {
        use super::{chapter_segments, prewarm_due, PREWARM_LEAD};
        assert!(prewarm_due(true, &[], 10., 0.));
        assert!(!prewarm_due(false, &[], 100., 1600.));
        assert!(prewarm_due(false, &[], 1600. - PREWARM_LEAD, 1600.));
        assert!(!prewarm_due(false, &[], 0., 1600.));
        // Credits start it earlier.
        let segs = chapter_segments(
            &[chapter(0., "Part 1"), chapter(1300., "End Credits")],
            1600.,
        );
        assert!(prewarm_due(false, &segs, 1301., 1600.));
        // Unknown or too short runtimes never warm without Up Next.
        assert!(!prewarm_due(false, &[], 100., 110.));
        assert!(!prewarm_due(false, &[], 100., f64::NAN));
    }

    #[test]
    fn a_tap_shows_or_hides_the_hud_even_while_paused() {
        use super::{hud_after_tap, HUD_IDLE};
        let now = std::time::Instant::now() + HUD_IDLE * 2;
        assert_eq!(hud_after_tap(true, now), (now, false));
        let (at, hidden) = hud_after_tap(false, now);
        assert!(hidden);
        assert!(now.duration_since(at) >= HUD_IDLE);
    }

    #[test]
    fn brightness_dims_the_picture_within_its_range() {
        use super::dim_alpha;
        assert_eq!(dim_alpha(1.), None);
        assert_eq!(dim_alpha(f32::NAN), None);
        assert_eq!(dim_alpha(0.5), Some(128));
        // Never darker than the floor.
        assert_eq!(dim_alpha(0.), dim_alpha(super::gestures::BRIGHTNESS_MIN));
        assert_eq!(dim_alpha(0.25), Some(191));
        assert!((super::saved_brightness() - 1.).abs() < 1e-6 || super::saved_brightness() >= 0.25);
    }

    #[test]
    fn page_keys_step_between_chapters() {
        use super::chapter_step;
        let ch = [chapter(0., "A"), chapter(100., "B"), chapter(200., "C")];
        assert_eq!(chapter_step(&ch, 50., true), Some(100.));
        assert_eq!(chapter_step(&ch, 99.8, true), Some(200.));
        assert_eq!(chapter_step(&ch, 250., true), None);
        // Back: the start of this chapter, or the previous one within its first seconds.
        assert_eq!(chapter_step(&ch, 150., false), Some(100.));
        assert_eq!(chapter_step(&ch, 101., false), Some(0.));
        assert_eq!(chapter_step(&ch, 1., false), Some(0.));
        assert_eq!(chapter_step(&[], 50., false), None);
        assert_eq!(chapter_step(&[], 50., true), None);
    }

    #[test]
    fn segments_come_from_chapter_names_and_offer_skips() {
        use super::{active_skip, chapter_segments, skip_marks, up_next_due, SegmentKind};
        let ch = [
            chapter(0., "Previously on"),
            chapter(40., "Opening"),
            chapter(130., "Part 1"),
            chapter(1500., "End Credits"),
        ];
        let segs = chapter_segments(&ch, 1600.);
        let kinds: Vec<SegmentKind> = segs.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [SegmentKind::Recap, SegmentKind::Intro, SegmentKind::Credits]
        );
        assert_eq!((segs[1].start, segs[1].end), (40., 130.));
        assert_eq!(segs[2].end, 1600.);
        // "Development" or "Bedtime" never read as an ending.
        assert!(
            chapter_segments(&[chapter(10., "Development"), chapter(20., "Bedtime")], 60.)
                .is_empty()
        );
        assert_eq!(
            active_skip(&segs, 50.).map(|s| s.kind),
            Some(SegmentKind::Intro)
        );
        assert_eq!(
            active_skip(&segs, 10.).map(|s| s.kind),
            Some(SegmentKind::Recap)
        );
        // Nothing left to skip in its last second, and credits are Up Next's.
        assert!(active_skip(&segs, 129.5).is_none());
        assert!(active_skip(&segs, 1550.).is_none());
        let marks = skip_marks(&segs, 1600.);
        assert_eq!(marks.len(), 2);
        assert!(skip_marks(&segs, 0.).is_empty());
        assert!(up_next_due(&segs, 1501., 1600.));
        assert!(!up_next_due(&segs, 1400., 1600.));
        assert!(up_next_due(&[], 1576., 1600.));
        assert!(!up_next_due(&[], 1570., 1600.));
        // Too short for an Up Next card.
        assert!(!up_next_due(&[], 100., 110.));
    }

    #[test]
    fn resume_is_offered_only_between_the_first_seconds_and_the_end() {
        use super::resumable;
        assert!(!resumable(5., 3600.));
        assert!(resumable(600., 3600.));
        assert!(!resumable(3500., 3600.));
        // An unknown runtime still offers it.
        assert!(resumable(600., 0.));
        assert!(!resumable(f64::NAN, 3600.));
    }

    #[test]
    fn error_buttons_wrap_into_rows() {
        use super::wrap_rows;
        assert_eq!(wrap_rows(&[90., 140., 85.], 400., 10.), vec![0..3]);
        assert_eq!(wrap_rows(&[90., 140., 85.], 250., 10.), vec![0..2, 2..3]);
        // A button wider than the room still gets its own row.
        assert_eq!(wrap_rows(&[300., 50.], 200., 10.), vec![0..1, 1..2]);
        assert!(wrap_rows(&[], 200., 10.).is_empty());
    }

    #[test]
    fn picture_and_caption_sheets_step_the_appearance() {
        use super::{
            appearance, apply_render_action, caption_rows, picture_rows, Act, Appearance,
            RenderAction, RenderPrefs, Row,
        };
        let mut a = Appearance::default();
        let mut prefs = RenderPrefs::default();
        let rows = picture_rows(&a, &prefs);
        let brightness = row(&rows, "Brightness");
        let Row::Step { value, dec, inc } = brightness else {
            panic!("{brightness:?}")
        };
        assert_eq!(value, "0");
        let Some(Act::Look(up)) = inc.clone() else {
            panic!()
        };
        assert!(dec.is_some());
        assert_eq!(a.apply(up), appearance::Effect::Picture);
        // Picture sheet exposes CAS Sharpness, Deband, HDR, Gamut and Streaming controls.
        for label in [
            "Sharpness (CAS)",
            "Deband",
            "HDR tone map",
            "HDR target",
            "Dynamic peak",
            "Contrast recovery",
            "Perceptual gamut (Oklab)",
            "Output gamut",
            "SSD ring cache (256 MiB)",
            "Parallel HTTP boost",
        ] {
            let _ = row(&rows, label);
        }
        // Reset shows once something changed.
        assert!(!rows.iter().any(|r| r.label == "Reset picture"));
        assert!(picture_rows(&a, &prefs)
            .iter()
            .any(|r| r.label == "Reset picture"));
        // Changing a renderer preference also reveals Reset picture and formats an OSD notice.
        let a_default = Appearance::default();
        assert_eq!(
            apply_render_action(&mut prefs, RenderAction::Sharpness(0.4)),
            "Sharpness 40%"
        );
        assert!(picture_rows(&a_default, &prefs)
            .iter()
            .any(|r| r.label == "Reset picture"));
        assert_eq!(
            apply_render_action(&mut prefs, RenderAction::ToneMap("hable")),
            "HDR tone map Hable"
        );
        assert_eq!(
            apply_render_action(&mut prefs, RenderAction::TargetNits(400.)),
            "HDR target 400 nits"
        );
        prefs.reset_picture();
        assert!(prefs.is_picture_default());

        let caps = caption_rows(&a);
        for label in ["Size", "Position", "Colour", "Background box"] {
            let _ = row(&caps, label);
        }
        assert_eq!(
            row(&caps, "Colour"),
            &Row::Swatches {
                selected: appearance::CaptionColor::White
            }
        );
        a.apply(appearance::Action::CaptionColor(
            appearance::CaptionColor::Cyan,
        ));
        let caps = caption_rows(&a);
        assert_eq!(
            row(&caps, "Colour"),
            &Row::Swatches {
                selected: appearance::CaptionColor::Cyan
            }
        );
    }

    #[test]
    fn lineup_rows_pick_by_index_and_close_the_sheet() {
        use super::{choice_rows, choices, Act};
        let rows = choice_rows(
            vec![
                choices::Row {
                    label: "1080p".into(),
                    detail: "Film.mkv".into(),
                    selected: true,
                },
                choices::Row {
                    label: "4K".into(),
                    detail: String::new(),
                    selected: false,
                },
            ],
            Act::Source,
        );
        let p = picks(&rows);
        assert_eq!(p[0], ("1080p".to_owned(), true, Act::Source(0)));
        assert_eq!(p[1], ("4K".to_owned(), false, Act::Source(1)));
        assert!(Act::Source(1).closes() && Act::Episode(0).closes() && Act::Clip(0).closes());
        assert!(!Act::Look(super::appearance::Action::ResetPicture).closes());
    }

    fn picks(rows: &[super::MenuRow]) -> Vec<(String, bool, super::Act)> {
        rows.iter()
            .filter_map(|r| match &r.kind {
                super::Row::Pick { on, act, .. } => Some((r.label.clone(), *on, act.clone())),
                _ => None,
            })
            .collect()
    }

    fn row<'a>(rows: &'a [super::MenuRow], label: &str) -> &'a super::Row {
        &rows
            .iter()
            .find(|r| r.label == label)
            .unwrap_or_else(|| panic!("no row {label}"))
            .kind
    }

    fn chapter(start: f64, title: &str) -> veylo_player::ChapterInfo {
        veylo_player::ChapterInfo {
            start_secs: start,
            end_secs: None,
            title: title.into(),
        }
    }

    fn audio_track(id: u32, lang: &str) -> veylo_player::AudioTrackInfo {
        veylo_player::AudioTrackInfo {
            track_id: id,
            codec: veylo_player::AudioCodec::Eac3,
            sample_rate: 48_000,
            channels: 6,
            extra_data: vec![],
            duration_secs: 0.,
            lang: lang.into(),
            title: String::new(),
            default: false,
            forced: false,
            pcm_format: None,
        }
    }

    fn subtitle_track(id: u32, lang: &str) -> veylo_player::SubtitleTrackInfo {
        veylo_player::SubtitleTrackInfo {
            track_id: id,
            codec: veylo_player::SubtitleCodec::Srt,
            lang: lang.into(),
            title: String::new(),
            default: false,
            forced: false,
            extra_data: vec![],
        }
    }

    #[test]
    fn only_controls_with_something_behind_them_are_offered() {
        use super::{avail, EngineState};
        let mut s = EngineState::default();
        let none = avail(&s, false, true);
        assert!(!none.audio && !none.subtitles && !none.chapters && !none.shortcuts);
        // A film known to the catalogue can always look for subtitles online.
        assert!(avail(&s, true, true).subtitles);
        assert!(avail(&s, false, false).shortcuts);
        s.audio_tracks.push(audio_track(1, "eng"));
        s.subtitle_tracks.push(subtitle_track(3, "eng"));
        s.chapters.push(chapter(0., "Intro"));
        let one = avail(&s, false, true);
        assert!(one.audio && one.subtitles && !one.chapters);
        s.chapters.push(chapter(300., "Part two"));
        assert!(avail(&s, false, true).chapters);
    }

    #[test]
    fn chapters_mark_the_bar_check_the_current_one_and_seek_to_its_start() {
        use super::{chapter_marks, chapter_rows, current_chapter, Act};
        let ch = [
            chapter(0., ""),
            chapter(300., "Heist"),
            chapter(900., "End"),
        ];
        assert_eq!(current_chapter(&ch, 0.), Some(0));
        assert_eq!(current_chapter(&ch, 299.9), Some(1));
        assert_eq!(current_chapter(&ch, 1200.), Some(2));
        assert_eq!(current_chapter(&ch[1..], 10.), None);
        let rows = chapter_rows(&ch, 450., false);
        let p = picks(&rows);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].0, "Chapter 1");
        assert_eq!((p[1].0.as_str(), p[1].1), ("Heist", true));
        assert!(!p[0].1 && !p[2].1);
        assert_eq!(p[2].2, Act::Seek(900.));
        assert!(Act::Seek(900.).closes());
        // Nothing to mark at the very start or past the end; unknown runtime, no marks.
        let marks = chapter_marks(
            &[chapter(0.2, ""), chapter(250., ""), chapter(1000., "")],
            1000.,
        );
        assert_eq!(marks, vec![0.25]);
        assert!(chapter_marks(&ch, 0.).is_empty());
        assert!(chapter_marks(&ch, f64::NAN).is_empty());
    }

    #[test]
    fn speed_sheet_offers_one_and_three_quarters() {
        use super::{speed_rows, Act};
        let p = picks(&speed_rows(1.75));
        assert_eq!(p.len(), 7);
        let on: Vec<_> = p.iter().filter(|r| r.1).collect();
        assert_eq!(on.len(), 1);
        assert_eq!((on[0].0.as_str(), &on[0].2), ("1.75×", &Act::Speed(1.75)));
        assert!(picks(&speed_rows(1.))
            .iter()
            .any(|r| r.0 == "Normal" && r.1));
    }

    #[test]
    fn audio_sheet_steps_the_engine_settings() {
        use super::{audio_rows, Act, EngineState, Row};
        let mut s = EngineState::default();
        s.audio_tracks.push(audio_track(1, "eng"));
        // One track is no choice: no track list.
        assert!(picks(&audio_rows(&s)).is_empty());
        s.audio_tracks.push(audio_track(2, "ita"));
        s.selected_audio_id = Some(2);
        let rows = audio_rows(&s);
        let p = picks(&rows);
        assert_eq!(p.len(), 2);
        assert!(!p[0].1 && p[1].1);
        assert_eq!(p[0].2, Act::Audio(1));
        // Volume up to 150 %.
        s.volume = 1.5;
        match row(&audio_rows(&s), "Volume") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "150%");
                assert_eq!(dec, &Some(Act::Volume(1.45)));
                assert_eq!(inc, &None);
            }
            r => panic!("{r:?}"),
        }
        // Audio delay moves in 50 ms steps within the engine's ±5 s.
        s.audio_delay_secs = 0.1;
        match row(&audio_rows(&s), "Audio delay") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "+100 ms");
                assert_eq!(dec, &Some(Act::AudioDelay(0.05)));
                assert_eq!(inc, &Some(Act::AudioDelay(0.15)));
            }
            r => panic!("{r:?}"),
        }
        s.audio_delay_secs = 5.;
        assert!(matches!(
            row(&audio_rows(&s), "Audio delay"),
            Row::Step { inc: None, .. }
        ));
        // Dialogue Boost, Night Mode and Spatial Audio read and flip the engine's own settings.
        s.audio_dsp.night_mode = true;
        s.audio_dsp.dialogue_boost_db = 12.;
        let rows = audio_rows(&s);
        assert_eq!(
            row(&rows, "Night mode"),
            &Row::Toggle {
                on: true,
                act: Act::Night(false)
            }
        );
        assert_eq!(
            row(&rows, "Spatial audio"),
            &Row::Toggle {
                on: false,
                act: Act::Spatial(true)
            }
        );
        match row(&rows, "Dialogue boost") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "+12 dB");
                assert_eq!(dec, &Some(Act::Boost(9.)));
                assert_eq!(inc, &None);
            }
            r => panic!("{r:?}"),
        }
        assert!(!Act::Night(true).closes() && !Act::AudioDelay(0.).closes());
    }

    #[test]
    fn audio_sheet_replay_gain_and_eq_presets() {
        use super::{
            audio_rows, eq_preset_name, eq_preset_step, Act, EngineState, Row, EQ_PRESETS,
        };
        let mut s = EngineState::default();
        let rows = audio_rows(&s);
        match row(&rows, "ReplayGain") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "Off");
                assert_eq!(dec, &Some(Act::ReplayGain(-1.)));
                assert_eq!(inc, &Some(Act::ReplayGain(1.)));
            }
            r => panic!("{r:?}"),
        }
        match row(&rows, "EQ") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "Flat");
                assert_eq!(dec, &Some(Act::EqPreset(EQ_PRESETS[4].1)));
                assert_eq!(inc, &Some(Act::EqPreset(EQ_PRESETS[1].1)));
            }
            r => panic!("{r:?}"),
        }
        assert!(!rows.iter().any(|r| r.label == "Reset EQ"));

        // At minimum ReplayGain and with a non-flat EQ preset.
        s.audio_dsp.replay_gain_db = -24.;
        s.audio_dsp.eq_gains_db = EQ_PRESETS[1].1; // Cinema
        let rows = audio_rows(&s);
        match row(&rows, "ReplayGain") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "-24 dB");
                assert_eq!(dec, &None);
                assert_eq!(inc, &Some(Act::ReplayGain(-23.)));
            }
            r => panic!("{r:?}"),
        }
        match row(&rows, "EQ") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "Cinema");
                assert_eq!(dec, &Some(Act::EqPreset(EQ_PRESETS[0].1)));
                assert_eq!(inc, &Some(Act::EqPreset(EQ_PRESETS[2].1)));
            }
            r => panic!("{r:?}"),
        }
        assert!(rows.iter().any(|r| r.label == "Reset EQ"));
        assert_eq!(eq_preset_name([1., 2., 3., 4., 5.]), "Custom");
        assert_eq!(eq_preset_step([1., 2., 3., 4., 5.], 1), EQ_PRESETS[0].1);
        assert_eq!(eq_preset_step([1., 2., 3., 4., 5.], -1), EQ_PRESETS[4].1);

        // At maximum ReplayGain.
        s.audio_dsp.replay_gain_db = 12.;
        match row(&audio_rows(&s), "ReplayGain") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "+12 dB");
                assert_eq!(dec, &Some(Act::ReplayGain(11.)));
                assert_eq!(inc, &None);
            }
            r => panic!("{r:?}"),
        }
        assert!(!Act::ReplayGain(0.).closes() && !Act::EqPreset([0.; 5]).closes());
    }

    #[test]
    fn ab_loop_key_cycles_mark_set_replace_and_clear() {
        use super::{ab_loop_badge, step_ab_loop};
        // 1st press: mark A.
        assert_eq!(step_ab_loop(None, None, 10.0), (Some(10.0), None));
        assert_eq!(
            ab_loop_badge(Some(10.0), None, false),
            Some("A 0:10 ...".into())
        );
        // 2nd press at <= A: replaces mark A.
        assert_eq!(step_ab_loop(Some(10.0), None, 5.0), (Some(5.0), None));
        assert_eq!(step_ab_loop(Some(10.0), None, 10.0), (Some(10.0), None));
        // 2nd press at > A: sets loop and clears mark.
        assert_eq!(
            step_ab_loop(Some(10.0), None, 25.0),
            (None, Some(Some((10.0, 25.0))))
        );
        assert_eq!(
            ab_loop_badge(None, Some((10.0, 25.0)), false),
            Some("A-B 0:10 - 0:25".into())
        );
        // 3rd press while loop active: clears loop and mark.
        assert_eq!(
            step_ab_loop(None, Some((10.0, 25.0)), 15.0),
            (None, Some(None))
        );
        assert_eq!(
            step_ab_loop(Some(12.0), Some((10.0, 25.0)), 15.0),
            (None, Some(None))
        );
        assert_eq!(ab_loop_badge(None, None, false), None);
    }

    #[test]
    fn delays_snap_to_their_grid() {
        use super::{delay_ms, delay_secs, delay_step};
        assert_eq!(delay_step(0., 1, 0.05, 5.), 0.05);
        assert_eq!(delay_step(0.07, -1, 0.05, 5.), 0.0);
        assert_eq!(delay_step(-4.98, -2, 0.05, 5.), -5.);
        assert_eq!(delay_step(0.3, 1, 0.1, 30.), 0.4);
        assert_eq!(delay_step(f64::NAN, 1, 0.1, 30.), 0.1);
        assert_eq!(delay_ms(0.), "0 ms");
        assert_eq!(delay_ms(-0.25), "-250 ms");
        assert_eq!(delay_secs(0.), "0.0 s");
        assert_eq!(delay_secs(1.2), "+1.2 s");
    }

    #[test]
    fn subtitle_sheet_tracks_timing_and_online_search() {
        use super::{subtitle_rows, Act, EngineState, OnlineView, Row};
        let mut s = EngineState::default();
        // Nothing embedded and no film to search for: nothing at all.
        assert!(subtitle_rows(&s, None).is_empty());
        s.subtitle_tracks = vec![subtitle_track(3, "eng"), subtitle_track(4, "ita")];
        s.subtitle_enabled = true;
        s.selected_subtitle_id = Some(4);
        s.subtitle_delay_secs = -0.1;
        let rows = subtitle_rows(&s, None);
        let p = picks(&rows);
        assert_eq!(p[0], ("Off".to_owned(), false, Act::SubOff));
        assert!(!p[1].1 && p[2].1);
        assert_eq!(p[1].2, Act::Sub(3));
        match row(&rows, "Subtitle delay") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "-0.1 s");
                assert_eq!(dec, &Some(Act::SubDelay(-0.2)));
                assert_eq!(inc, &Some(Act::SubDelay(0.)));
            }
            r => panic!("{r:?}"),
        }
        // Disabled reads as Off.
        s.subtitle_enabled = false;
        assert!(picks(&subtitle_rows(&s, None))[0].1);

        let view = OnlineView {
            status: Some("Searching…".into()),
            results: vec![
                (0, "English · Release".into(), false),
                (5, "Italiano".into(), true),
            ],
            languages: vec!["en".into(), "it".into()],
            language: Some("en".into()),
        };
        let rows = subtitle_rows(&EngineState::default(), Some(&view));
        assert!(rows
            .iter()
            .any(|r| r.label == "Searching…" && r.kind == Row::Note));
        let p = picks(&rows);
        assert_eq!(p[0], ("Search online".to_owned(), false, Act::Search));
        assert_eq!(p[2], ("Italiano".to_owned(), true, Act::Online(5)));
        assert!(!Act::Search.closes() && !Act::Online(5).closes());
        match row(&rows, "Language") {
            Row::Step { value, dec, inc } => {
                assert_eq!(value, "en");
                assert_eq!(dec, &Some(Act::Lang(None)));
                assert_eq!(inc, &Some(Act::Lang(Some("it".into()))));
            }
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn sleep_timer_offers_off_lengths_and_end_of_video() {
        use super::{sleep_rows, time_left, Act, SleepView};
        use std::time::Duration;
        let p = picks(&sleep_rows(None));
        assert_eq!(p[0], ("Off".to_owned(), true, Act::Sleep(None)));
        assert_eq!(p.len(), 7);
        assert_eq!(
            p[6],
            (
                "End of current video".to_owned(),
                false,
                Act::SleepEndOfVideo
            )
        );
        let rows = sleep_rows(Some(SleepView::Minutes(30, Duration::from_secs(600))));
        let p = picks(&rows);
        assert!(!p[0].1);
        assert_eq!((p[2].0.as_str(), p[2].1), ("30 minutes", true));
        match &rows[2].kind {
            super::Row::Pick { sub, .. } => assert_eq!(sub.as_deref(), Some("Pauses in 10 min")),
            r => panic!("{r:?}"),
        }
        let end_rows = sleep_rows(Some(SleepView::EndOfVideo));
        let ep = picks(&end_rows);
        assert!(!ep[0].1 && ep[6].1);
        assert_eq!(time_left(Duration::from_millis(41_200)), "42 s");
        assert_eq!(time_left(Duration::from_secs(61)), "2 min");
        assert!(Act::Sleep(Some(15)).closes());
        assert!(Act::SleepEndOfVideo.closes());
    }

    #[test]
    fn top_meta_builds_episode_quality_hdr_and_size() {
        use super::{build_top_meta, EngineState, Lineup, PlaybackDiagnostics, TransferFunction};
        let mut s = EngineState {
            width: 3840,
            height: 2160,
            codec: "hevc".into(),
            transfer: TransferFunction::Pq,
            ..Default::default()
        };
        let diag = PlaybackDiagnostics::default();
        let meta = build_top_meta(&s, &diag, &Lineup::default());
        assert_eq!(meta.subtitle, None);
        assert_eq!(meta.quality.as_deref(), Some("4K · HEVC"));
        assert_eq!(meta.hdr.as_deref(), Some("HDR10"));
        assert_eq!(meta.size, None);

        s.transfer = TransferFunction::Sdr;
        let mut dv_diag = PlaybackDiagnostics::default();
        dv_diag.source.dolby_vision = true;
        let dv_meta = build_top_meta(&s, &dv_diag, &Lineup::default());
        assert_eq!(dv_meta.hdr.as_deref(), Some("DV"));
    }

    #[test]
    fn details_show_real_figures_and_the_stats_switch() {
        use super::{details_rows, Act, EngineState, Row};
        let s = EngineState {
            width: 3840,
            height: 1600,
            codec: "hevc".into(),
            video_fps: 23.976,
            decoded_frames: 120,
            dropped_frames: 2,
            ..Default::default()
        };
        let rows = details_rows(&s, "Film", true);
        assert_eq!(row(&rows, "Picture"), &Row::Line("3840 × 1600 · 4K".into()));
        assert_eq!(row(&rows, "Video"), &Row::Line("HEVC · 23.976 fps".into()));
        assert_eq!(
            row(&rows, "Frames"),
            &Row::Line("120 decoded · 2 dropped".into())
        );
        assert_eq!(
            row(&rows, "Stats overlay"),
            &Row::Toggle {
                on: true,
                act: Act::Stats
            }
        );
        // Figures the engine does not have are left out, not invented.
        assert!(!rows
            .iter()
            .any(|r| r.label == "Network" || r.label == "Decoder"));
    }

    #[test]
    fn shortcuts_list_the_keys_the_player_reads() {
        let rows = super::shortcut_rows();
        let keys: Vec<_> = rows
            .iter()
            .filter_map(|r| match &r.kind {
                super::Row::Keys(k) => Some(k.as_str()),
                _ => None,
            })
            .collect();
        for k in [
            "Space / K",
            "J / L",
            "Page Up / Page Down",
            "Left / Right",
            "M",
            "C",
            "F",
            "I",
            "Shift+I",
            "B",
            ".",
            "Esc",
            "Tab",
        ] {
            assert!(keys.contains(&k), "{k}");
        }
        assert!(rows.iter().any(|r| r.label == "Next frame while paused"));
        assert!(rows.iter().all(|r| !r.focusable()));
    }

    #[test]
    fn track_names_use_language_and_title() {
        use super::track_label;
        assert_eq!(track_label("", "", 2), "Track 2");
        assert_eq!(track_label("und", "Commentary", 1), "Commentary");
        assert!(track_label("eng", "", 1).contains("English"));
        assert_eq!(track_label("eng", "English", 1), "English");
    }

    /// A pass of the HUD layout on a 390 × 844 phone and a 1280 × 720 window.
    #[test]
    fn hud_layout_fits_compact_and_keeps_a_logical_order() {
        use super::{hud_plan, Avail, Hud, Item, Zone, LAMP};
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let prop = fonts.families[&egui::FontFamily::Proportional].clone();
        for n in ["Strong", "Head"] {
            fonts
                .families
                .insert(egui::FontFamily::Name(n.into()), prop.clone());
        }
        ctx.set_fonts(fonts);
        let full = Avail {
            audio: true,
            subtitles: true,
            chapters: true,
            shortcuts: true,
            sources: true,
            episodes: true,
            clips: true,
            picture: true,
            pip: true,
            next: Some(super::NextKind::Episode),
        };
        let film = Avail {
            audio: true,
            subtitles: true,
            chapters: true,
            shortcuts: true,
            ..Avail::default()
        };
        for ((w, h), all) in [(390., 844.), (1280., 720.), (1920., 1080.)]
            .into_iter()
            .flat_map(|size| [(size, film), (size, full)])
        {
            let input = || egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input(), |_| {});
            let _ = ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                    let hud = Hud::new(w, w < 600., false, LAMP);
                    let plan = hud_plan(ui, rect, &hud, true, rect.center().y, all);
                    let items: Vec<Item> = plan.items.iter().map(|(i, _)| *i).collect();
                    // Tab walks the top bar, the transport, the seek bar, then the row.
                    let zones: Vec<Zone> = items.iter().map(|i| i.zone()).collect();
                    let mut sorted = zones.clone();
                    sorted.sort_by_key(|z| *z as u8);
                    assert_eq!(zones, sorted);
                    let seek = items.iter().position(|i| *i == Item::Seek).unwrap();
                    assert!(items[seek + 1..].iter().all(|i| i.zone() == Zone::Bottom));
                    let row: Vec<Item> = items[seek + 1..].to_vec();
                    let expect_end: &[Item] = if w >= 640. {
                        &[Item::Mute, Item::Volume]
                    } else {
                        &[Item::Mute]
                    };
                    assert!(row.ends_with(expect_end), "{row:?}");
                    let lead = if all.next.is_some() {
                        Item::Next
                    } else {
                        Item::Audio
                    };
                    assert_eq!(row[0], lead);
                    // Tab walks each bar in reading order, left to right.
                    for zone in [Zone::Top, Zone::Bottom] {
                        let xs: Vec<f32> = plan
                            .items
                            .iter()
                            .filter(|(i, _)| i.zone() == zone && *i != Item::Seek)
                            .map(|(_, r)| r.left())
                            .collect();
                        assert!(xs.windows(2).all(|p| p[0] < p[1]), "{w}: {zone:?} {xs:?}");
                    }
                    // A wide window keeps every orb; a phone keeps Episodes, Sources and Info.
                    let top: Vec<Item> = items
                        .iter()
                        .copied()
                        .filter(|i| i.zone() == Zone::Top)
                        .collect();
                    if w >= 1280. {
                        assert_eq!(top, super::top_items(all), "{w}");
                    }
                    if all.episodes {
                        assert!(top.contains(&Item::Episodes) && top.contains(&Item::Sources));
                    }
                    assert_eq!(top.last(), Some(&Item::Info));
                    // Everything on screen, nothing overlapping, room for the title.
                    let boxes: Vec<egui::Rect> = plan
                        .items
                        .iter()
                        .filter(|(i, _)| *i != Item::Seek)
                        .map(|(_, r)| *r)
                        .chain([plan.back])
                        .collect();
                    for (n, a) in boxes.iter().enumerate() {
                        assert!(rect.contains_rect(*a), "{w}: {a:?}");
                        for b in &boxes[n + 1..] {
                            assert!(!a.shrink(0.5).intersects(*b), "{w}: {a:?} {b:?}");
                        }
                    }
                    assert!(plan.title_end - plan.back.right() >= 60., "{w}");
                    assert!(plan.seek.width() > 100.);
                });
            });
        }
    }

    #[test]
    fn the_seek_bar_grows_in_the_hand() {
        use super::{seek_knob, seek_track};
        assert_eq!(seek_track(0.), 4.);
        assert_eq!(seek_track(1.), 6.);
        assert_eq!(seek_track(7.), 6.);
        assert_eq!(seek_knob(0., 0.), 14.);
        assert_eq!(seek_knob(1., 0.), 15.);
        assert_eq!(seek_knob(1., 1.), 18.);
        assert_eq!(seek_knob(0., 1.), 18.);
        // Easing in, the knob only ever grows.
        let mut last = 0.;
        for i in 0..=10 {
            let d = seek_knob(1., i as f32 / 10.);
            assert!(d >= last);
            last = d;
        }
    }

    #[test]
    fn a_click_that_wakes_the_hud_presses_only_harmless_buttons() {
        use super::{takes_wake_click, wake_point, Item, WAKE_CLICK};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let p = egui::pos2(1236., 79.);
        assert_eq!(wake_point(Some((p, now)), now), Some(p));
        assert_eq!(
            wake_point(Some((p, now)), now + WAKE_CLICK - Duration::from_millis(1)),
            Some(p)
        );
        assert_eq!(wake_point(Some((p, now)), now + WAKE_CLICK), None);
        assert_eq!(wake_point(None, now), None);
        for item in [
            Item::Speed,
            Item::Sleep,
            Item::Shortcuts,
            Item::Info,
            Item::Picture,
            Item::Audio,
            Item::Subtitles,
            Item::Fit,
            Item::Full,
            Item::Mute,
        ] {
            assert!(takes_wake_click(item), "{item:?}");
        }
        for item in [
            Item::Play,
            Item::Back10,
            Item::Fwd10,
            Item::Seek,
            Item::Volume,
            Item::Next,
        ] {
            assert!(!takes_wake_click(item), "{item:?}");
        }
    }

    #[test]
    fn hud_bars_hang_from_the_window_edges_and_read_as_one_row_when_wide() {
        use super::{Avail, Hud, Item, LAMP};
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let prop = fonts.families[&egui::FontFamily::Proportional].clone();
        for n in ["Strong", "Head"] {
            fonts
                .families
                .insert(egui::FontFamily::Name(n.into()), prop.clone());
        }
        ctx.set_fonts(fonts);
        let run = |w: f32, h: f32, out: &mut Vec<super::Plan>| {
            let input = || egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(w, h),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input(), |_| {});
            let _ = ctx.run(input(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                    let hud = Hud::new(w, false, false, LAMP);
                    out.push(super::hud_plan(
                        ui,
                        rect,
                        &hud,
                        false,
                        rect.center().y,
                        Avail::default(),
                    ));
                });
            });
        };
        let mut plans = Vec::new();
        run(1440., 900., &mut plans);
        run(844., 390., &mut plans);
        run(800., 1280., &mut plans);
        let find =
            |p: &super::Plan, item: Item| p.items.iter().find(|(i, _)| *i == item).unwrap().1;
        // Both bars hang from the window's edges (Flutter: top 20, bottom 16), so a
        // letterboxed film (16:9 in 1440x900: 45 px bands) keeps them on its black bands.
        for p in &plans[..2] {
            assert_eq!(p.back.top(), 20.);
        }
        assert_eq!(find(&plans[0], Item::Mute).bottom(), 900. - 16.);
        assert_eq!(find(&plans[1], Item::Mute).bottom(), 390. - 16.);
        // Fit reads as a word in a pill wider than the round full-screen orb beside it.
        let (fit, full) = (find(&plans[0], Item::Fit), find(&plans[0], Item::Full));
        assert!(fit.width() > full.width() && fit.right() <= full.left());
        // From here on: [1] is the wide window, [2] the portrait tablet.
        plans.swap(0, 1);
        // Wide window: seek, clocks and orbs share one centre line, and the seek bar stops short of the orbs.
        for (item, r) in &plans[1].items {
            if item.zone() == super::Zone::Bottom && *item != Item::Seek {
                assert_eq!(r.center().y, plans[1].seek.center().y, "{item:?}");
            }
        }
        assert!(plans[1].seek.right() < find(&plans[1], Item::Fit).left());
        assert_eq!(plans[1].back.top(), 20.);
        // A portrait tablet keeps the two-row layout: the orbs sit under the seek bar.
        assert!(find(&plans[2], Item::Mute).top() > plans[2].seek.bottom());
        // The three transport discs share one centre line and the play disc is the largest.
        let (b, p, f) = (
            find(&plans[1], Item::Back10),
            find(&plans[1], Item::Play),
            find(&plans[1], Item::Fwd10),
        );
        assert_eq!((b.center().y, f.center().y), (p.center().y, p.center().y));
        assert_eq!(b.width(), f.width());
        assert!(p.width() > b.width() && p.width() >= 64. && p.width() <= 72.);
        assert!((f.center().x - p.center().x - (p.center().x - b.center().x)).abs() < 0.01);

        // A landscape touch tablet also uses the Flutter single-row bottom bar with Next right of the seek bar.
        let mut tablet_plan = None;
        let tablet_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024., 640.),
            )),
            ..Default::default()
        };
        let _ = ctx.run(tablet_input(), |_| {});
        let _ = ctx.run(tablet_input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1024., 640.));
                let hud = Hud::new(1024., true, false, LAMP);
                let avail = Avail {
                    audio: true,
                    subtitles: true,
                    next: Some(super::NextKind::Episode),
                    ..Avail::default()
                };
                tablet_plan = Some(super::hud_plan(
                    ui,
                    rect,
                    &hud,
                    false,
                    rect.center().y,
                    avail,
                ));
            });
        });
        let tp = tablet_plan.unwrap();
        let next_r = find(&tp, Item::Next);
        assert_eq!(next_r.center().y, tp.seek.center().y);
        assert!(tp.seek.right() < next_r.left());
        assert!(tp.seek.width() > 200.);
    }

    #[test]
    fn a_dark_lamp_is_lifted_and_keeps_its_hue() {
        use super::{emissive, LAMP};
        // The default lamp is already bright: it is used as it is.
        assert_eq!(emissive(LAMP), LAMP);
        // A film too dark to read on black is lifted, keeping its hue.
        let dim = emissive(egui::Color32::from_rgb(20, 40, 30));
        assert!(dim.g() >= 170 && dim.g() > dim.r() && dim.g() > dim.b());
    }

    #[test]
    fn a_tap_seeks_once_even_inside_one_frame() {
        use super::press_end;
        // Press and release in one UI frame: never seen down, still seeks.
        assert_eq!(press_end(false, false, true, None, Some(0.25)), Some(0.25));
        // A press over several frames ends where the pointer last was, once.
        assert_eq!(
            press_end(true, false, true, Some(0.6), Some(0.7)),
            Some(0.6)
        );
        assert_eq!(press_end(true, false, false, Some(0.6), None), Some(0.6));
        // Still down, or nothing happened: no seek.
        assert_eq!(press_end(false, true, false, Some(0.6), None), None);
        assert_eq!(press_end(true, true, true, Some(0.6), Some(0.6)), None);
        assert_eq!(press_end(false, false, false, Some(0.6), Some(0.6)), None);
        // Clamped to the bar, and nothing for a missing or broken point.
        assert_eq!(press_end(false, false, true, None, Some(1.4)), Some(1.));
        assert_eq!(press_end(false, false, true, None, Some(-0.2)), Some(0.));
        assert_eq!(press_end(false, false, true, None, None), None);
        assert_eq!(press_end(false, false, true, None, Some(f32::NAN)), None);
    }

    #[test]
    fn a_volume_tap_lands_where_it_falls_and_holds_full() {
        use super::{volume_at, VOLUME_MAX};
        assert_eq!(volume_at(0.), 0.);
        assert_eq!(volume_at(1.), VOLUME_MAX);
        assert_eq!(volume_at(2.), VOLUME_MAX);
        assert_eq!(volume_at(-1.), 0.);
        assert_eq!(volume_at(f32::NAN), 0.);
        // Near 100 % it snaps to exactly 100 %.
        assert_eq!(volume_at(1. / VOLUME_MAX as f32 + 0.01), 1.);
        assert!((volume_at(0.4) - 0.6).abs() < 1e-6);
    }

    #[test]
    fn only_the_engine_error_ends_playback_and_warnings_stay_fixed_text() {
        use super::{fatal_error, warning_notice};
        assert!(!fatal_error(None));
        assert!(fatal_error(Some("opening source: connection refused")));
        let seek = "seek to 12.000 s failed: https://example.invalid/x?token=1";
        assert_eq!(warning_notice(seek, true), Some("Could not jump there"));
        assert!(warning_notice(seek, false).is_some_and(|m| m.contains("from the start")));
        assert!(warning_notice("selecting audio track 2: gone", true).is_some());
        // The subtitle flow and the log speak for these.
        assert_eq!(
            warning_notice("loading subtitles a.srt: invalid data", true),
            None
        );
        assert_eq!(
            warning_notice("video decode at 3.000 s: corrupt slice", true),
            None
        );
    }

    #[test]
    fn draw_path_words_are_fixed() {
        use super::draw_path_word;
        use veylo_player::render::{DmaBufImportPath, DrawPath};
        assert_eq!(
            draw_path_word(DrawPath::DmaBuf(DmaBufImportPath::ExternalOes), true, 0),
            "dmabuf"
        );
        assert_eq!(draw_path_word(DrawPath::CpuUpload, true, 3), "cpu");
        assert_eq!(
            draw_path_word(DrawPath::SystemLayer { zero_copy: true }, true, 0),
            "layer"
        );
        assert_eq!(
            draw_path_word(DrawPath::SystemLayer { zero_copy: false }, true, 3),
            "layer_copied"
        );
        assert_eq!(draw_path_word(DrawPath::None, false, 3), "cpu_fallback");
        assert_eq!(draw_path_word(DrawPath::None, true, 3), "none");
        assert_eq!(draw_path_word(DrawPath::None, false, 0), "none");
    }

    #[test]
    fn the_fallback_picture_keeps_its_aspect() {
        use super::fitted_rect;
        use veylo_player::FitMode;
        let r = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000., 1000.));
        let fit = fitted_rect(r, 2., FitMode::Fit);
        assert_eq!(fit.size(), egui::vec2(1000., 500.));
        assert_eq!(fit.center(), r.center());
        assert_eq!(
            fitted_rect(r, 2., FitMode::Fill).size(),
            egui::vec2(2000., 1000.)
        );
        assert_eq!(
            fitted_rect(r, 0.5, FitMode::Fit).size(),
            egui::vec2(500., 1000.)
        );
        assert_eq!(fitted_rect(r, 2., FitMode::Stretch), r);
        assert_eq!(fitted_rect(r, f32::NAN, FitMode::Fit).size().x, 1000.);
    }

    #[test]
    fn profile_figures_are_percentiles_rates_and_deltas() {
        use super::{percentile, target_fps, Totals};
        assert_eq!(percentile(&[], 0.5), 0);
        let v: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&v, 0.5), 50);
        assert_eq!(percentile(&v, 0.95), 95);
        assert_eq!(percentile(&[7], 0.95), 7);
        assert_eq!(target_fps(23.976, 40.), 23.976);
        assert_eq!(target_fps(0., 40.), 25.);
        assert_eq!(target_fps(f64::NAN, 0.), 0.);
        let base = Totals {
            decoded: 10,
            late: 1,
            coalesced: 2,
            ..Totals::default()
        };
        let now = Totals {
            decoded: 58,
            late: 3,
            coalesced: 2,
            uploaded: 48,
            drawn: 60,
            dmabuf_draws: 60,
            ..Totals::default()
        };
        let d = now.since(base);
        assert_eq!((d.decoded, d.late, d.coalesced, d.uploaded), (48, 2, 0, 48));
        assert_eq!((d.drawn, d.dmabuf_draws, d.cpu_draws), (60, 60, 0));
        // A smaller total (the engine restarted) never goes negative.
        assert_eq!(base.since(now).decoded, 0);
    }

    #[test]
    fn the_profile_line_is_fixed_and_numbers_only() {
        use super::{profile_line, ProfileSample, Totals};
        let line = profile_line(&ProfileSample {
            time_ms: 2003,
            pos_secs: 12.3456,
            target_fps: 23.976,
            hardware: true,
            counts: Totals {
                decoded: 48,
                late: 1,
                error: 0,
                host: 2,
                coalesced: 3,
                uploaded: 45,
                drawn: 50,
                dmabuf_draws: 49,
                cpu_draws: 1,
                import_failures: 2,
                rebuffers: 0,
                underruns: 4,
            },
            upload_p50_us: 812,
            upload_p95_us: 1450,
            av_offset_ms: f64::NAN,
            direct_shown: 0,
            direct_late: 0,
            hdr_out: false,
            path: "dmabuf",
        });
        assert_eq!(
            line,
            "Veylo playback time_ms=2003 pos_s=12.346 target_fps=23.976 hw=1 decoded=48 \
             drop_late=1 drop_error=0 drop_host=2 coalesced=3 uploaded=45 drawn=50 \
             dmabuf_draws=49 cpu_draws=1 import_failures=2 \
             upload_p50_us=812 upload_p95_us=1450 rebuffers=0 audio_underruns=4 av_offset_ms=0.0 \
             direct_shown=0 direct_late=0 hdr_out=0 path=dmabuf"
        );
        let fields = line.strip_prefix("Veylo playback ").unwrap();
        for field in fields.split(' ') {
            let (key, value) = field.split_once('=').unwrap();
            assert!(key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'));
            if key == "path" {
                assert!(["dmabuf", "cpu", "cpu_fallback", "none", "direct"].contains(&value));
            } else {
                assert!(value.parse::<f64>().is_ok_and(f64::is_finite), "{field}");
            }
        }
        assert!(!line.contains('\n'));
    }

    #[test]
    fn play_pause_at_the_end_replays_from_the_start() {
        use super::toggle_or_replay;
        // Space, K and a click toggled the pause of an ended film: nothing happened.
        assert_eq!(toggle_or_replay(true), Some(0.));
        assert_eq!(toggle_or_replay(false), None);
    }

    #[test]
    fn pausing_writes_progress_once() {
        use super::pause_flush;
        assert!(pause_flush(false, true));
        assert!(!pause_flush(true, true));
        assert!(!pause_flush(true, false));
        assert!(!pause_flush(false, false));
    }

    #[test]
    fn refused_zero_copy_pictures_retry_without_them() {
        use super::{dmabuf_retry, PresenterCounters};
        let c = |drawn, import_failures, dmabuf_failures| PresenterCounters {
            drawn,
            import_failures,
            dmabuf_failures,
            ..PresenterCounters::default()
        };
        assert!(dmabuf_retry(true, c(0, 8, 8)));
        // Not asked for zero-copy, a picture already drew, or CPU pictures failed too.
        assert!(!dmabuf_retry(false, c(0, 8, 8)));
        assert!(!dmabuf_retry(true, c(3, 8, 8)));
        assert!(!dmabuf_retry(true, c(0, 8, 5)));
        assert!(!dmabuf_retry(true, c(0, 0, 0)));
    }
}
