use veylo_base::task;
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
mod frames;
mod gestures;
#[cfg(target_os = "android")]
mod layer_android;
#[cfg(target_os = "android")]
use layer_android as video_link;
#[cfg(target_os = "android")]
pub use layer_android::apply_preference as apply_video_output;
#[cfg(feature = "webos")]
mod layer_webos;
#[cfg(feature = "webos")]
use layer_webos as video_link;
#[cfg(feature = "webos")]
pub use layer_webos::active as webos_layer_active;
mod controls;
mod fetch;
pub mod moments;
mod online;
pub mod opening;
mod profile;
mod quiet;
mod rtl;
mod said;
mod sheets;
mod stats_hud;
mod tv;

use crate::{
    backend::{self, Media},
    engine::{Segment, SegmentKind},
    icons::{self, Icon, Prim},
    light::LAMP,
};
use crate::{
    playback::{self, config::SubtitlePlan},
    presenter::{FallbackPicture, PresenterCounters, VideoPresenter, FALLBACK_MAX_WIDTH},
};
use appearance::{Adjust, Appearance, CaptionColor, Step};
use choices::{
    ClipChoice, ClipChoices, EpisodeChoice, EpisodeChoices, SourceChoice, SourceChoices,
};
use controls::*;
use egui::{self, Align2, Color32 as C, Key};
use profile::*;
use said::Jump;
use sheets::*;
pub(crate) use sheets::{OUTPUT_GAMUTS, TONE_MAPS};
use stats_hud::StatsHud;
// HUD tokens, type and drawing come from the shared glass look.
use crate::glass::{
    divider, edge, head, sheen, strong, white, AMBER, GREY as DUST, WHITE as PEARL,
};
use crate::lang::say;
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
    engine::{EngineCommand as Cmd, EngineFrame, EngineState, PlayerEngine, PlayerHandle},
    io::CancelToken,
    render::DrawPath,
    AudioCodec, AudioTrackInfo, ChapterInfo, FitMode, SubtitleCodec, TransferFunction,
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
    /// Give up what is being opened: this film stays.
    CancelOpen,
    /// Open another source of the same video, at this position. `others`: the ones after it too
    /// when it does not open (not when the viewer picked it from the list).
    SwitchSource {
        choice: Box<SourceChoice>,
        at: f64,
        others: bool,
    },
    /// Open another episode of the series (its own source and resume point).
    PlayEpisode(EpisodeChoice),
    /// Open another trailer or clip of the title.
    PlayClip(ClipChoice),
    /// Open the same source again, at this position.
    Retry { at: f64 },
    /// Ask what the viewer remembers of the film, and go on from there.
    Remember,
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
    /// The film stands at its first picture until [`Session::begin`].
    pub held: bool,
    /// The viewer may have slept through some of it: going back is offered.
    pub slept: bool,
    /// How long the film is, in seconds, as it was played before or its page says; 0 where nobody
    /// knows. (A service may show a clip of its own in its place.)
    pub length: f64,
    /// Subtitles kept beside the film on this device.
    pub captions: Option<std::path::PathBuf>,
    /// Sources gone on to by the player itself, one after the other, since the viewer chose.
    pub steps: u32,
}
impl Lineup {
    /// The file that plays, for subtitles in step with it. `media`: the film.
    fn subtitles_for(&self, handle: &PlayerHandle, media: &Media) -> backend::SubtitlesFor {
        let source = self.sources.current_source();
        backend::SubtitlesFor {
            name: source.map(|s| s.filename.clone()),
            titles: vec![media.name.clone(), media.title().into_owned()],
            fps: handle.state_arc().video_fps,
            file: handle.file().cloned(),
            asked: false,
        }
    }
}

/// The resume prompt only offers itself for progress past this and short of [`RESUME_MAX`].
pub const RESUME_MIN: f64 = 10.;
/// Fraction of the runtime past which a title counts as finished (no resume prompt).
pub const RESUME_MAX: f64 = 0.95;
/// So many seconds from the start on are clearly somebody who watches it from there.
const BEGUN_ANEW: f64 = 300.;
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
/// Seconds the film has ahead of itself before the line also brings its stills while it plays.
const SPARE: f64 = 8.;
/// Whether the line has room for one that somebody points at: the film has enough ahead of itself,
/// or as much as is kept, or it is a file here and needs no line.
fn spares(s: &EngineState) -> bool {
    s.paused || s.http_stats.is_none() || s.buffered_ahead_secs >= SPARE || is_full(s)
}
/// Whether it has room for those nobody asked for: on one that brings little more than the film
/// takes, its reserve grows first.
fn spares_much(s: &EngineState) -> bool {
    let Some(h) = &s.http_stats else { return true };
    let left = s.duration_secs - s.position_secs;
    let film = h.remaining_bytes as f64 / left.max(1.);
    let fast = left > 0. && h.line_bps as f64 >= 2. * film;
    s.paused || is_full(s) || s.buffered_ahead_secs >= SPARE && fast
}
/// Whether as much of the stream is kept ahead as there is room for.
fn is_full(s: &EngineState) -> bool {
    let full = |h: &veylo_player::io::HttpStats| {
        h.ram_capacity_bytes > 0 && h.prefetch_ahead_bytes >= h.ram_capacity_bytes / 2
    };
    s.http_stats.as_ref().is_some_and(full)
}
/// Whether the film needs the whole line for itself, `now` that it does or does not: from too few
/// seconds ahead of itself (`LOW`) until it has plenty.
fn needs_line(s: &EngineState, now: bool) -> bool {
    const LOW: f64 = 20.;
    const PLENTY: f64 = 60.;
    let streams = s.http_stats.is_some() && s.loaded && !s.ended && s.error.is_none();
    let enough = s.buffered_ahead_secs >= if now { PLENTY } else { LOW };
    let to_end =
        s.duration_secs > 0. && s.duration_secs - s.position_secs <= s.buffered_ahead_secs + 1.;
    streams && !(enough || to_end || is_full(s))
}
/// How close to the end the next episode's stream is warmed up (without a credits segment), as soon
/// as the line has room beside the film.
const PREWARM_LEAD: f64 = 180.;
/// Sources the player goes on to by itself, until the viewer chooses again.
const MOST_STEPS: u32 = 3;
/// Width by height of the film's picture as it is shown.
fn shape(s: &EngineState) -> f32 {
    if s.display_aspect > 0. {
        s.display_aspect
    } else {
        s.width as f32 / s.height.max(1) as f32
    }
}
/// A number for the captions shown now.
fn caption_of(s: &EngineState) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    s.subtitle_bitmap_id.hash(&mut h);
    s.subtitle_text.hash(&mut h);
    for region in &s.subtitle_regions {
        region.text.hash(&mut h);
    }
    h.finish()
}
/// Tells when the captions are others than with the picture before. The interface paints them, and
/// where the picture has a layer of its own it is not drawn for every one of those.
#[derive(Default)]
struct CaptionWake(u64);
impl CaptionWake {
    fn changed(&mut self, s: &EngineState) -> bool {
        let now = caption_of(s);
        std::mem::replace(&mut self.0, now) != now
    }
}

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

/// The hour it was here at a moment (unix seconds), where the platform can tell.
pub fn hour_at(at: i64) -> Option<u32> {
    tv::clock_at(at).map(|(hour, _)| hour)
}

/// Where Play starts (seconds) a video whose saved place is `position` of `duration`, in ms. One
/// left at its end starts over: its saved place shows no picture. So does one that is `over`,
/// watched and not begun once more: what is left of it are its credits.
pub fn start_position(position: i64, duration: i64, over: bool) -> f64 {
    if over || duration > 0 && position as f64 >= duration as f64 * RESUME_MAX {
        return 0.;
    }
    position.max(0) as f64 / 1000.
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
        let settings = backend::update_settings(|s| self.write_to_settings(s));
        let base = playback::config::render_settings(presenter.settings(), &settings);
        presenter.set_settings(appearance.apply_to(base));
    }
}

/// The app has the whole screen by itself: there is no window to put the player back into.
const ALWAYS_FULL: bool = cfg!(any(target_os = "android", feature = "webos"));

/// The Up Next card on screen: what plays next and the seconds left, counted only while playing.
struct UpNext {
    choice: EpisodeChoice,
    left: f64,
    last: Instant,
}

/// Whether Up Next may still play by itself. Once what it played failed to open it waits for
/// the viewer: the card comes back as soon as the player is free, already at its end, and
/// would fire again at once, after every failure, for as long as the player stays open.
#[derive(Default)]
struct NextGate {
    /// Up Next fired, and its episode is opening.
    fired: bool,
    /// An episode Up Next fired failed to open.
    held: bool,
}

impl NextGate {
    fn fired(&mut self) {
        self.fired = true;
    }
    /// The new session asked for could not be opened.
    fn failed(&mut self) {
        if std::mem::take(&mut self.fired) {
            self.held = true;
        }
    }
    /// Whether Up Next counts down and plays by itself, with the viewer's auto next `setting`.
    fn auto(&self, setting: bool) -> bool {
        setting && !self.held
    }
}

/// What a session opened off the UI thread still has to do once it takes the screen.
struct Starting {
    frames: veylo_base::channel::Receiver<EngineFrame>,
    settings: backend::Settings,
    ctx: egui::Context,
}

pub struct Session {
    handle: Option<PlayerHandle>,
    /// Draws the picture (shared with the app and the present thread).
    presenter: VideoPresenter,
    /// This session's number in [`SESSION`]; 0 until [`Session::activate`].
    id: u64,
    /// What [`Session::activate`] needs, until then.
    starting: Option<Box<Starting>>,
    /// Keeps the present thread running; cleared when the session goes.
    present_alive: Arc<AtomicBool>,
    present_thread: Option<std::thread::JoinHandle<()>>,
    /// Android: the video layer under the interface, kept up while this session lives.
    #[cfg(any(target_os = "android", feature = "webos"))]
    layer: video_link::LayerLink,
    /// The RGBA fallback picture, without the GL presenter.
    fallback: Option<Fallback>,
    /// Shader programs for the stream's transfer were asked for.
    warmed: Option<veylo_player::TransferFunction>,
    pub title: String,
    pub source: Option<(Arc<Media>, String)>,
    fit: FitMode,
    last_input: Instant,
    /// Back put the controls away: a remote's pointer does not bring them back before this.
    put_away: Option<Instant>,
    last_save: Instant,
    /// A progress report with the title's metadata was written (see `save`).
    meta_sent: bool,
    /// The position the last progress report wrote, and whether the sync was asked since.
    reported: Option<(f64, bool)>,
    previous_position: Option<(f64, Instant)>,
    watched: f64,
    /// Playback figures printed under `VEYLO_PROFILE`, `None` otherwise.
    profile: Option<Profile>,
    seen: bool,
    /// When its first picture came.
    seen_at: Option<Instant>,
    /// The first frame of the interface with a picture in it is over.
    shown: bool,
    /// When the interface drew it last: a hidden window draws nothing.
    drawn: Instant,
    /// Seconds of film played in all.
    played: f64,
    /// It could not go on where it was left, and plays from the start: that place is kept until
    /// somebody clearly watches from here.
    unreached: bool,
    /// Tracks chosen by hand that are still to be written down (the sound, the subtitles), and
    /// since when.
    chosen: Option<(bool, bool, Instant)>,
    /// The film needs the whole line (see [`needs_line`]).
    needs_line: bool,
    failed: bool,
    fullscreen: bool,
    stats: StatsHud,
    bitmap: Option<(u64, egui::TextureHandle)>,
    /// The dark room a film opens in is over the picture (see [`Session::veil`]).
    veiled: bool,
    /// HUD was on screen last frame (decides whether a tap only wakes it).
    visible: bool,
    swallow_click: bool,
    /// The swallowed press woke a hidden HUD (not a sheet dismissal).
    wake_press: bool,
    /// Where that wake click landed: a button that appears under it takes it.
    wake_at: Option<(egui::Pos2, Instant)>,
    /// The last click only woke the controls: with the next one it is a double click, which pauses
    /// nothing.
    woke_by_click: bool,
    touch: bool,
    /// The system took the finger away: it never lifts, and the pointer stays down until the next.
    touch_gone: bool,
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
    /// The "unable to play" card is on screen: its reason is reported once.
    notice_shown: bool,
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
    /// Whether Up Next may still play by itself (see [`NextGate`]).
    next_gate: NextGate,
    /// The resume prompt's deadline, once the picture shows; `None` once acted on or gone.
    resume_until: Option<Instant>,
    resume_done: bool,
    /// An action was handed to the app and its new session is on the way.
    busy: Option<&'static str>,
    /// The film was playing when that action was handed over.
    played_on: bool,
    /// Why what was asked for last could not be opened.
    refused: Option<String>,
    /// A short status line and when it goes.
    flash: Option<(String, Instant)>,
    /// The engine's last recoverable problem seen (`EngineState::warning`), to
    /// tell a new one from the same one.
    last_warning: Option<String>,
    /// The same of why there is no sound (`EngineState::audio_error`).
    last_silence: Option<String>,
    /// The automatic switch to the next source after a failed open was made.
    fallback_tried: bool,
    /// Touch gestures on the picture.
    gestures: Gestures,
    /// Whether the HUD showed before the last single tap (a double tap puts it back).
    hud_before_tap: Option<bool>,
    /// A tap hid the HUD (also while paused) until the next input.
    tap_hidden: bool,
    /// A television's remote among the player's own TV controls.
    remote: tv::Remote,
    /// The film's frames, to choose where it goes on.
    frames: frames::Frames,
    /// When its lines are said, and the last ones once more.
    said: said::Said,
    /// A step back shows the lines from there to where the film was (Settings).
    say_again: bool,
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
    /// Intro and recap segments already entered: each is skipped by itself once.
    entered_skips: Vec<Segment>,
    /// The rows of a long list, while its panel is open.
    listed: Option<(Menu, Vec<MenuRow>)>,
    /// The next episode whose stream was warmed up.
    prewarmed: Option<String>,
    /// Settings: the audio language (a key of `addons::LANGUAGES`) to switch to once the
    /// tracks are known.
    audio_language: Option<String>,
    /// Settings: the subtitle language (else the audio one) captions already on switch to.
    subtitle_language: Option<String>,
    /// The preferred audio and subtitle languages were looked at (once per session).
    languages_applied: bool,
    /// The sound alone was: the subtitles wait for the film's index.
    sound_chosen: bool,
    /// Paused last frame: pausing writes progress at once.
    was_paused: bool,
    /// This session asked the engine for zero-copy pictures.
    dmabuf: bool,
    /// What the film leaves behind for the next time.
    moments: moments::Moments,
    /// It stands at its first picture, for what the dark room tells before it goes on.
    held: bool,
    /// The jumps shown when it was sent elsewhere from there: one more, and it stands there.
    sent: Option<u64>,
    /// What a film left paused turns into, and when it was drawn last.
    quiet: quiet::Quiet,
    quiet_at: Instant,
    /// The line's speed noted last.
    line: u64,
}

/// Where a film is. Kept in memory only; never logged or shown.
#[derive(Clone, Default)]
pub struct Link {
    pub url: String,
    /// Where `url` led when it was checked: opened there at once, and `url` asked again when that
    /// address has expired.
    pub address: Option<String>,
    /// The sound's own link, when `url` is the picture alone (a YouTube trailer's fallback).
    pub audio_url: Option<String>,
    pub headers: Vec<(String, String)>,
}
impl Link {
    /// A file, or an address that nothing more is known of.
    pub fn to(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Self::default()
        }
    }
    pub fn of(source: &backend::Source) -> Self {
        Self {
            url: source.url.clone(),
            address: source.address.clone(),
            audio_url: None,
            headers: source.headers.clone(),
        }
    }
}

impl Session {
    /// Opens a source, on any thread but the UI one. It touches nothing the film on screen uses
    /// (it may still be cancelled, and then finish late): [`Session::activate`] takes the screen.
    // The app's open paths pass each of these as they have them.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        link: Link,
        title: String,
        source: Option<(Arc<Media>, String)>,
        resume: f64,
        hardware: bool,
        presenter: &VideoPresenter,
        ctx: egui::Context,
        cancel: CancelToken,
    ) -> veylo_base::error::Result<Self> {
        // The buffers a closing session left are reused: no trim now.
        playback::DeferredTrim::shared().cancel();
        let settings = backend::load_settings();
        // A retry after zero-copy pictures could not be drawn asks for CPU pictures once.
        let dmabuf = presenter.supports_dmabuf_import() && !presenter.take_dmabuf_skip();
        // Android: where the presenter cannot import the decoder's buffers, the decoder is
        // still asked, for direct output alone (it then lends pictures only to the display).
        #[cfg(any(target_os = "android", feature = "webos"))]
        let direct_only = video_link::direct_only(presenter);
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        let direct_only = false;
        let tv = crate::is_tv();
        let cfg = playback::build_engine_config(
            link.url,
            &playback::PlaybackConfig {
                // Zero-copy only where the presenter can import DMA-BUFs.
                prefer_dmabuf: dmabuf || direct_only,
                prefer_hwdec: hardware,
                disk_cache: settings.rust_ssd_cache && !tv,
                memory: if tv {
                    playback::config::television_memory()
                } else {
                    0
                },
                parallel_http: settings.rust_parallel_http,
                audio_dsp: playback::config::audio_dsp(&settings),
                headers: link.headers,
                start_at: link.address,
                at_rest: cfg!(any(target_os = "android", feature = "webos")),
                audio_url: link.audio_url,
                start_secs: resume,
                stream: playback::config::stream_hints(hardware, &ctx),
                ..Default::default()
            },
        );
        // Android: the layer a stream may decode straight into, up before the stream chooses
        // its output (it goes again with this value if the open fails).
        #[cfg(any(target_os = "android", feature = "webos"))]
        let layer = video_link::LayerLink::new(presenter, &settings);
        let (handle, frames, _) = PlayerEngine::start_cancellable(cfg, cancel)?;
        // It stands at its first picture until it has the screen ([`Session::activate`]): nobody
        // hears a film they do not see yet, or have left already.
        let _ = handle.send(Cmd::Pause);
        Ok(Self {
            handle: Some(handle),
            presenter: presenter.clone(),
            id: 0,
            present_alive: Arc::new(AtomicBool::new(true)),
            present_thread: None,
            #[cfg(any(target_os = "android", feature = "webos"))]
            layer,
            fallback: None,
            warmed: None,
            title,
            source,
            fit: FitMode::Fit,
            last_input: Instant::now(),
            put_away: None,
            last_save: Instant::now(),
            meta_sent: false,
            reported: None,
            previous_position: None,
            watched: 0.,
            profile: crate::profile_enabled().then(Profile::default),
            seen: false,
            seen_at: None,
            shown: false,
            drawn: Instant::now(),
            played: 0.,
            unreached: false,
            chosen: None,
            needs_line: false,
            failed: false,
            fullscreen: ALWAYS_FULL,
            stats: StatsHud::default(),
            bitmap: None,
            veiled: false,
            visible: false,
            swallow_click: false,
            wake_press: false,
            wake_at: None,
            woke_by_click: false,
            touch: cfg!(target_os = "android"),
            touch_gone: false,
            menu: None,
            menu_anchor: egui::Rect::NOTHING,
            pending_seek: None,
            ab_mark: None,
            menu_keyboard: false,
            menu_focus_row: false,
            want_focus: None,
            notice_shown: false,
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
            next_gate: NextGate::default(),
            resume_until: None,
            resume_done: false,
            busy: None,
            played_on: false,
            refused: None,
            flash: None,
            last_warning: None,
            last_silence: None,
            fallback_tried: false,
            gestures: Gestures::default(),
            hud_before_tap: None,
            tap_hidden: false,
            remote: Default::default(),
            frames: Default::default(),
            said: Default::default(),
            say_again: settings.say_again,
            drag: None,
            scrub_preview: None,
            brightness: saved_brightness(),
            level_pill: None,
            ripple: None,
            auto_next: settings.auto_next,
            auto_skip_intro: settings.auto_skip_intro,
            entered_skips: Vec::new(),
            listed: None,
            prewarmed: None,
            audio_language: settings
                .stream_language
                .clone()
                .or_else(|| Some(backend::DEFAULT_LANGUAGE.to_owned())),
            subtitle_language: online::preferred_language_key(),
            languages_applied: false,
            sound_chosen: false,
            was_paused: false,
            dmabuf,
            moments: moments::Moments::begin(resume.max(0.)),
            held: false,
            sent: None,
            quiet: Default::default(),
            quiet_at: Instant::now(),
            line: 0,
            starting: Some(Box::new(Starting {
                frames,
                settings,
                ctx,
            })),
        })
    }

    /// Takes the screen from the session shown until now (drop that one afterwards): from here
    /// on this one owns the presenter and its pictures reach it. UI thread, once. It stands still
    /// until [`Self::go`], for what the viewer set to be there first.
    pub fn activate(&mut self) -> veylo_base::error::Result<()> {
        let Some(starting) = self.starting.take() else {
            return Ok(());
        };
        let Starting {
            frames: rx,
            settings,
            ctx,
        } = *starting;
        let presenter = &self.presenter;
        self.id = SESSION.fetch_add(1, Relaxed) + 1;
        let number = presenter.reset_for_new_session();
        // Settings' HDR curve and target, gamut, sharpening and debanding.
        presenter.set_settings(playback::config::render_settings(
            presenter.settings(),
            &settings,
        ));
        // Playback is paced by the engine. The presenter keeps only the
        // newest picture, so a busy compositor never piles frames up or
        // blocks decoding, and a replaced zero-copy picture gives its
        // surface back to the decoder at once.
        let alive = self.present_alive.clone();
        let target = presenter.clone();
        let handle = veylo_base::error::Context::context(self.handle.as_ref(), "session closed")?;
        let watch = handle.state_watch();
        #[cfg(target_os = "android")]
        let title = self.title.clone();
        #[cfg(any(target_os = "android", feature = "webos"))]
        let mut pump = {
            #[cfg(feature = "webos")]
            {
                video_link::DirectPump::new(handle.state_watch())
            }
            #[cfg(not(feature = "webos"))]
            {
                video_link::DirectPump::new(handle.clock(), handle.state_watch())
            }
        };
        self.present_thread = Some(
            std::thread::Builder::new()
                .name("veylo-present".into())
                .spawn(move || {
                    let mut film = crate::awake::Film::default();
                    let mut captions = CaptionWake::default();
                    #[cfg(target_os = "android")]
                    let mut rests = false;
                    loop {
                        let state = watch.state_arc();
                        film.plays(plays(&state));
                        #[cfg(target_os = "android")]
                        film.is_at(&title, &state);
                        #[cfg(target_os = "android")]
                        if crate::android::film::away() != rests {
                            rests = !rests;
                            println!(
                                "{}",
                                if rests {
                                    "the film rests: Veylo is not on the screen"
                                } else {
                                    "the film is on the screen again"
                                }
                            );
                            watch.rest(rests);
                        }
                        // The headphones are gone, a call came, the app was left; or the call is
                        // over. (Not in `show`: a hidden interface draws nothing.)
                        #[cfg(target_os = "android")]
                        if let Some(play) = crate::android::film::wish() {
                            if play == state.paused {
                                watch.set_paused(!play);
                            }
                        }
                        match rx.recv_timeout(Duration::from_millis(100)) {
                            Ok(frame) => {
                                if !alive.load(Relaxed) {
                                    break;
                                }
                                // A direct picture goes to the display at its time; the interface
                                // only hears that one did (captions and the position follow it).
                                #[cfg(any(target_os = "android", feature = "webos"))]
                                let frame = match pump.present(frame) {
                                    video_link::Pumped::Layer(wake) => {
                                        ctx.request_repaint_after(
                                            wake.unwrap_or(Duration::from_micros(1)),
                                        );
                                        continue;
                                    }
                                    video_link::Pumped::Gpu(frame) => frame,
                                };
                                let first = target.submit_frame(frame, number);
                                if captions.changed(&watch.state_arc()) || first {
                                    // Not `request_repaint()`: egui runs two passes for each of
                                    // those, which would draw every picture twice.
                                    ctx.request_repaint_after(Duration::from_micros(1));
                                }
                            }
                            Err(e) if e.is_disconnected() => break,
                            Err(_) if !alive.load(Relaxed) => break,
                            Err(_) => {
                                // A still that stays for long has its lines too.
                                if captions.changed(&watch.state_arc()) {
                                    ctx.request_repaint_after(Duration::from_micros(1));
                                }
                            }
                        }
                    }
                })?,
        );
        #[cfg(target_os = "android")]
        crate::android::screen::immersive(true);
        Ok(())
    }

    /// It has the screen and what the viewer set: it shows its first picture, and plays (unless it
    /// is held).
    pub fn go(&mut self, ctx: &egui::Context) {
        let Some(state) = self.handle.as_ref().map(PlayerHandle::state_arc) else {
            return;
        };
        // In the right language from the first sample on: an LG loads its pipeline for one track.
        self.choose_tracks(&state, ctx);
        if let Some(handle) = &self.handle {
            // (It began at rest where its decoder takes the display from the film that was on.)
            let _ = handle.send(Cmd::Rest(false));
            if !self.held {
                let _ = handle.send(Cmd::Play);
            }
        }
    }

    /// Its first picture is on screen.
    pub fn has_shown(&self) -> bool {
        self.seen
    }
    /// That picture moves. One that stands there for long (a slow line) is seen as it is, with
    /// what the player says of it.
    pub fn plays(&self) -> bool {
        const STANDS: Duration = Duration::from_secs(3);
        let still = self.handle.as_ref().is_some_and(|h| {
            let s = h.state_arc();
            s.buffering && !s.paused && !s.ended && s.error.is_none()
        });
        self.seen && (!still || self.seen_at.is_none_or(|t| t.elapsed() > STANDS))
    }
    /// It stands at its first picture and is not heard, nor does it note anything, until it is
    /// told to [`begin`](Self::begin).
    pub fn hold(&mut self) {
        self.held = true;
        if let Some(h) = &self.handle {
            let _ = h.send(Cmd::Pause);
        }
    }
    pub fn held(&self) -> bool {
        self.held
    }
    /// Nobody saw anything of it: closing it notes nothing.
    pub fn unseen(&mut self) {
        self.held = true;
    }
    /// The film goes on, and its sound comes up from silence.
    pub fn begin(&mut self) {
        /// Seconds its sound takes.
        const RISES: f64 = 1.8;
        if let Some(h) = self.handle.as_ref().filter(|_| self.held) {
            let _ = h.send(Cmd::FadeIn(RISES));
            let _ = h.send(Cmd::Play);
        }
        self.held = false;
    }
    /// It goes on from here instead, while it is held.
    pub fn go_to(&mut self, secs: f64) {
        if let Some(h) = &self.handle {
            // The way to its beginning counts as a jump too, whose picture may still come.
            let shown = h.state_arc().seeks_shown;
            self.sent = Some(shown.max(u64::from(self.start > 0.)));
            let _ = h.send(Cmd::SeekAbsolute(secs));
            self.pending_seek = Some((secs, Instant::now()));
            self.start = secs;
            self.moments = moments::Moments::begin(secs);
        }
    }
    /// Where its picture is on the screen, once it stands where it goes on.
    pub fn stands(&self, ctx: &egui::Context) -> Option<egui::Rect> {
        let s = self.handle.as_ref()?.state_arc();
        #[cfg(feature = "webos")]
        let shows = layer_webos::settled();
        #[cfg(not(feature = "webos"))]
        let shows = true;
        let there = self.sent.is_none_or(|n| s.seeks_shown > n);
        let picture = || fitted_rect(ctx.content_rect(), shape(&s), self.fit);
        (self.seen && shows && there).then(picture)
    }
    /// That picture may still come: nothing says that this source does not play.
    pub fn waits(&self) -> bool {
        !self.seen && !self.notice_shown
    }
    /// The dark room is over the picture: the wait is said there, and once it opens the film
    /// stands alone until a key asks for the controls.
    pub fn veil(&mut self, on: bool) {
        self.veiled = on;
        self.tap_hidden |= on;
    }
    /// The black the film leaves above and below its picture, each a share of the height.
    pub fn bars(&self, ctx: &egui::Context) -> f32 {
        let state = self.handle.as_ref().map(|h| h.state_arc());
        let Some(s) = state.filter(|s| s.width > 0 && s.height > 0) else {
            return 0.;
        };
        let rect = ctx.content_rect();
        let picture = fitted_rect(rect, shape(&s), self.fit);
        ((rect.height() - picture.height()) / 2. / rect.height()).max(0.)
    }

    /// The title's other sources, the series' episodes and the title's clips.
    pub fn set_lineup(&mut self, lineup: Lineup) {
        self.lineup = lineup;
        self.next_episode = None;
        self.listed = None;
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

    /// How loud it is, and whether it is muted.
    pub fn loudness(&self) -> Option<(f64, bool)> {
        let s = self.handle.as_ref()?.state_arc();
        Some((s.volume, s.muted))
    }
    pub fn set_loudness(&self, (volume, muted): (f64, bool)) {
        if let Some(h) = &self.handle {
            let _ = h.send(Cmd::SetVolume(volume));
            let _ = h.send(Cmd::SetMuted(muted));
        }
    }

    /// Shows the subtitles in this file, which somebody gave the player.
    pub fn show_file(&mut self, path: std::path::PathBuf) {
        self.online.cancel_selection();
        if let Some(h) = &self.handle {
            let _ = h.send(Cmd::SetSubtitleDelay(0.));
            let _ = h.send(Cmd::LoadExternalSubtitle(path.clone().into()));
            let _ = h.send(Cmd::SetSubtitleEnabled(true));
        }
        self.lineup.captions = Some(path);
        // (Nothing chooses others now.)
        self.languages_applied = true;
    }

    /// What the viewer set in `old`, the session this one takes over from (the next episode,
    /// another source, a retry), after [`Session::activate`]. The sound and picture choices
    /// made for the title stay with it; the audio and subtitle delays belong to one file.
    pub fn carry_over(&mut self, old: &Session) {
        self.sleep = old.sleep;
        // Android: the new session is immersive already.
        if !ALWAYS_FULL {
            self.fullscreen = old.fullscreen;
        }
        let same_title = match (&self.source, &old.source) {
            (Some((a, _)), Some((b, _))) => a.key() == b.key(),
            (None, None) => self.title == old.title,
            _ => false,
        };
        if same_title {
            self.fit = old.fit;
        }
        let (Some(new), Some(old_handle)) = (&self.handle, &old.handle) else {
            return;
        };
        let was = old_handle.state_arc();
        if old.next_gate.fired {
            self.moments.follow(&old.moments, was.position_secs);
        }
        let _ = new.send(Cmd::SetVolume(was.volume));
        let _ = new.send(Cmd::SetMuted(was.muted));
        if same_title {
            let _ = new.send(Cmd::SetSpeed(was.speed));
            let _ = new.send(Cmd::SetAudioDsp(was.audio_dsp));
        }
    }

    pub fn lineup(&self) -> &Lineup {
        &self.lineup
    }
    /// The lineup for another session of the same video in this one's place. "Start over" and
    /// "Fell asleep?" were offered with the first picture: where there was none, they still are.
    pub fn lineup_again(&self) -> Lineup {
        lineup_again(&self.lineup, self.seen, self.held)
    }
    /// The series' episodes, found out after the film was opened.
    pub fn set_episodes(&mut self, episodes: EpisodeChoices) {
        self.lineup.episodes = episodes;
        self.next_episode = None;
        self.listed = None;
    }

    /// The new session the last action asked for could not be opened: this one stays, and
    /// says so. `message` is the app's own fixed text; it is redacted all the same. `reached`: the
    /// last of the title's sources that was tried.
    pub fn open_failed(&mut self, message: &str, reached: Option<usize>) {
        self.busy = None;
        self.next_gate.failed();
        if let Some(reached) = reached {
            self.lineup.sources.tried_to(reached);
        }
        let message = playback::redact_message(message);
        self.refused = Some(message.clone());
        self.flash = Some((message, Instant::now() + FLASH));
    }

    /// The viewer gave up what was being opened: this film stays, with nothing to say about it,
    /// and goes on if it was playing.
    pub fn open_cancelled(&mut self) {
        self.busy = None;
        self.next_gate.failed();
        if std::mem::take(&mut self.played_on) {
            if let Some(h) = &self.handle {
                let _ = h.send(Cmd::Play);
            }
        }
    }

    /// What the wait for another source or episode is about by now.
    pub fn waits_for(&mut self, what: &'static str) {
        if self.busy.is_some() {
            self.busy = Some(what);
        }
    }

    /// What opened is not the film but what a debrid service shows in its place: as such, because
    /// it is smaller than `least` bytes, or because it is over in no time where the film is `known`
    /// (seconds, 0: nobody knows) long.
    pub fn notice(&self, least: u64, known: f64) -> Option<opening::Notice> {
        let handle = self.handle.as_ref()?;
        let at_its_link = || {
            let (at, bytes) = handle.file()?.led_to()?;
            let small = (bytes < least).then_some("clip");
            rustmedia_media_proxy::debrid_status_clip(&at, Some(bytes).filter(|b| *b > 0)).or(small)
        };
        let secs = handle.state_arc().duration_secs;
        let short = !opening::is_the_film(secs, known);
        let short = || short.then_some("short").filter(|_| self.source.is_some());
        at_its_link().or_else(short).map(opening::Notice)
    }

    /// The audio tracks of the file (known as soon as it opened).
    pub fn audio_tracks(&self) -> Vec<AudioTrackInfo> {
        self.handle
            .as_ref()
            .map(|h| h.state_arc().audio_tracks.clone())
            .unwrap_or_default()
    }

    /// Hands `action` to the app: playback pauses and the player waits for the new session.
    fn hand_over(&mut self, action: PlayerAction, busy: &'static str) -> Option<PlayerAction> {
        // What was played is written before the next session (episode, source) reads or
        // overwrites the history.
        if self.seen {
            self.save(true, true);
        }
        if let Some(h) = &self.handle {
            self.played_on = !h.state_arc().paused;
            if self.played_on {
                let _ = h.send(Cmd::Pause);
            }
        }
        self.refused = None;
        self.menu = None;
        self.busy = Some(busy);
        Some(action)
    }

    /// Intro, recap and credits: what the online databases know, and of what those do not what the
    /// chapter names say. (A film's "Opening" is its beginning, not something to skip.)
    fn segments(&self, chapters: &[ChapterInfo], dur: f64) -> Vec<Segment> {
        let online = self
            .online_segments
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default();
        let film = (self.source.as_ref()).is_some_and(|(m, _)| !crate::app::is_episodic(&m.kind));
        all_segments(online, chapter_segments(chapters, dur), film)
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
        if !crate::app::is_episodic(&media.kind) {
            return;
        }
        let Ok(rt) = backend::runtime() else { return };
        let (slot, video, ctx) = (self.online_segments.clone(), video.clone(), ctx.clone());
        rt.spawn(async move {
            let mut found = backend::online_segments(&video, dur).await;
            if found.is_none() {
                // One retry after a transient failure.
                task::sleep(Duration::from_secs(3)).await;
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

    /// Write where playback is. `last` for the session's final report (it is closing or
    /// handing over): that one and the first carry the title's metadata, the ones between only
    /// merge, as `record_progress` asks. `sync` when your other devices should know at once.
    fn save(&mut self, last: bool, sync: bool) {
        if self.held {
            // Nothing of it was seen.
            return;
        }
        if last {
            self.note_choices(true);
        }
        if self.unreached {
            // The place it was left at stands.
            self.last_save = Instant::now();
            return;
        }
        if last || sync {
            self.leave_mark();
        }
        if let (Some((media, id)), Some(handle)) = (&self.source, &self.handle) {
            let s = handle.state_arc();
            if let Some((at, synced)) = self.reported {
                if nothing_new(at, s.position_secs, self.watched, s.paused) {
                    if sync && !synced {
                        backend::sync_soon();
                        self.reported = Some((at, true));
                    }
                    self.last_save = Instant::now();
                    return;
                }
            }
            // (Nothing of what a service shows in the film's place belongs to the film.)
            let ours = opening::is_the_film(s.duration_secs, self.lineup.length);
            if s.position_secs > 0.0 && s.duration_secs > 0.0 && ours {
                let ms = |secs: f64| (secs * 1000.) as i64;
                let segments = self.segments(&s.chapters, s.duration_secs);
                let progress = backend::Progress {
                    position_ms: ms(s.position_secs),
                    duration_ms: ms(s.duration_secs),
                    watched_ms: ms(self.watched),
                    credits_ms: credits_start(&segments, s.duration_secs).map(ms),
                };
                let with_meta = with_meta(self.meta_sent, last);
                backend::record_progress(media, Some(id.clone()), progress, with_meta, sync);
                self.meta_sent = true;
                self.reported = Some((s.position_secs, sync));
            }
        }
        self.last_save = Instant::now();
        self.watched = 0.;
    }

    /// Where the film stands, for what it leaves behind.
    fn place(&self, s: &EngineState) -> Option<(Arc<Media>, backend::Place)> {
        let (media, video) = self.source.as_ref()?;
        let known = s.position_secs > 0. && s.duration_secs > 0.;
        let ms = |secs: f64| (secs * 1000.) as i64;
        known.then(|| {
            let place = backend::Place {
                video: video.clone(),
                at: ms(s.position_secs),
                of: ms(s.duration_secs),
                alone: ms(self.moments.alone.secs(s.position_secs)),
            };
            (media.clone(), place)
        })
    }
    /// The film is left here, or stands: noted, with its picture.
    fn leave_mark(&mut self) {
        let Some(s) = self.handle.as_ref().map(PlayerHandle::state_arc) else {
            return;
        };
        let Some((media, place)) = self.place(&s) else {
            return;
        };
        if !backend::load_settings().scenes {
            return;
        }
        if self.moments.is_news(s.position_secs) {
            backend::trail_left(&media, &place, self.moments.asleep());
        }
        // Held to choose where it goes on, it is not left here.
        let chooses = self.remote.scrub.is_some() || self.frames.on_screen();
        let source = self.handle.as_ref().and_then(PlayerHandle::still_source);
        if let Some(source) = source.filter(|_| !chooses && self.moments.missing(s.position_secs)) {
            self.moments.take(&media, &place, source);
        }
    }
    /// How fast the line is, as the film that loads shows it, for what Play chooses next.
    fn note_line(&mut self) {
        if backend::downloads_run() {
            // The film has only a part of it.
            return;
        }
        let source = self.lineup.sources.current_source();
        let state = self.handle.as_ref().map(|h| h.state_arc());
        let line = state.and_then(|s| s.http_stats).map_or(0, |h| h.line_bps);
        if let Some(source) = source.filter(|_| line != self.line) {
            self.line = line;
            backend::note_line(source.opens_at(), line);
        }
    }
    /// Each frame: who is there, and the pictures the film leaves behind while it plays.
    fn note_moments(&mut self, ctx: &egui::Context) {
        if self.held {
            return;
        }
        let Some(s) = self.handle.as_ref().map(PlayerHandle::state_arc) else {
            return;
        };
        if !self.seen {
            return;
        }
        let gone = self.moments.watch(ctx, s.position_secs, s.ended);
        let plays = !s.paused && !s.buffering && !s.ended;
        if gone || plays && self.moments.due(s.position_secs) {
            self.leave_mark();
        }
    }

    /// The first picture is there, or what there is to hear of a stream without any.
    fn look_for_picture(&mut self, s: &EngineState) {
        if self.seen {
            return;
        }
        let drawn = self.presenter.has_shown();
        let heard = s.loaded && s.codec.is_empty() && !s.buffering;
        if drawn || heard && s.position_secs > self.start + 0.5 {
            self.seen = true;
            self.seen_at = Some(Instant::now());
        }
        if drawn && !self.dmabuf {
            self.presenter.copies_drew();
        }
    }

    /// What goes on with the film whether or not its window is seen: its place is noted, the time
    /// watched is counted, its languages are chosen, the sleep timer runs out.
    fn keep_up(&mut self, ctx: &egui::Context) {
        let Some(state) = self.handle.as_ref().map(PlayerHandle::state_arc) else {
            return;
        };
        let s = &*state;
        self.look_for_picture(s);
        let now = Instant::now();
        if let Some((prev, at)) = self.previous_position.replace((s.position_secs, now)) {
            let ran = played_delta(prev, s.position_secs, (now - at).as_secs_f64() * s.speed);
            self.watched += ran;
            self.played += ran;
        }
        if self.unreached && (self.played >= BEGUN_ANEW || s.position_secs >= self.start) {
            self.unreached = false;
        }
        if self.last_save.elapsed().as_secs() >= 10 {
            self.note_line();
            self.save(false, false);
        }
        self.ask_segments(s.duration_secs, ctx);
        // Pausing writes progress at once: an app killed while paused keeps its place.
        let paused_now = self.seen && !self.held && s.paused;
        if pause_flush(self.was_paused, paused_now) {
            self.reported = None;
            self.save(false, true);
        }
        self.was_paused = paused_now;
        let needs = needs_line(s, self.needs_line);
        if needs != self.needs_line {
            self.needs_line = needs;
            backend::film_needs_line(needs);
        }
        self.note_choices(false);
        self.sleep_timer(s);
        self.choose_tracks(s, ctx);
    }
    /// The sleep timer pauses once, then is gone.
    fn sleep_timer(&mut self, s: &EngineState) {
        match self.sleep {
            // One that runs out while the next session opens is left for that one to act on.
            Some(SleepTimer::Until(at, _)) if self.busy.is_none() && Instant::now() >= at => {
                self.sleep = None;
                self.moments.dozed(s.position_secs);
                if let Some(h) = self.handle.as_ref().filter(|_| !s.paused) {
                    let _ = h.send(Cmd::Pause);
                }
            }
            Some(SleepTimer::EndOfVideo) if s.ended => {
                self.sleep = None;
                self.moments.dozed(s.position_secs);
                // The timer is gone from here on: this is what keeps the next episode from
                // playing by itself.
                self.up_next_dismissed = true;
            }
            _ => {}
        }
    }
    /// Writes down what was chosen for this title, once the engine has it (or `at_once`): the next
    /// episode begins with it, another source of this one, and the next evening.
    fn note_choices(&mut self, at_once: bool) {
        let Some((sound, subtitles, since)) = self.chosen else {
            return;
        };
        if !at_once && since.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.chosen = None;
        let (Some((media, _)), Some(handle)) = (&self.source, &self.handle) else {
            return;
        };
        let state = handle.state_arc();
        let s = &*state;
        let tag = |l: &str| {
            let known = !crate::engine::language_name(l).is_empty();
            known.then(|| l.trim().to_owned())
        };
        let on = s
            .audio_tracks
            .iter()
            .find(|t| Some(t.track_id) == s.selected_audio_id);
        let hears = on.and_then(|t| tag(&t.lang));
        let shows =
            s.subtitle_enabled && (s.using_external_subtitle || s.selected_subtitle_id.is_some());
        let track = s
            .subtitle_tracks
            .iter()
            .find(|t| Some(t.track_id) == s.selected_subtitle_id);
        let reads = if s.using_external_subtitle {
            self.online.active_language().and_then(tag)
        } else {
            // One with the foreign parts only is no wish to read the rest.
            let full = |t: &&veylo_player::SubtitleTrackInfo| {
                !t.forced && !playback::config::is_forced_name(&t.title)
            };
            track.filter(full).and_then(|t| tag(&t.lang))
        };
        backend::save_track_pref(&media.key(), |pref| {
            if sound && hears.is_some() {
                pref.audio_lang = hears;
            }
            if subtitles {
                (pref.sub_off, pref.sub_lang) = (!shows, reads);
            }
        });
    }
    /// The sound and the subtitles a film begins with, once its tracks are known: what was chosen
    /// for the title before, else by the languages in Settings.
    fn choose_tracks(&mut self, s: &EngineState, ctx: &egui::Context) {
        use playback::config;
        if self.languages_applied || !s.loaded || s.audio_tracks.is_empty() {
            return;
        }
        let Some(handle) = &self.handle else { return };
        // Which subtitles hold the foreign parts only is told by the film's index: where that is
        // still on its way the sound is chosen now, and they are then.
        let again = std::mem::replace(&mut self.sound_chosen, true);
        self.languages_applied = !handle.index_on_its_way();
        if !self.languages_applied {
            // (A television draws nothing by itself while a film plays.)
            ctx.request_repaint_after(Duration::from_millis(100));
            if again {
                return;
            }
        }
        let source = self.source.as_ref();
        let pref = source.and_then(|(m, _)| backend::track_pref(m));
        let pref = pref.unwrap_or_default();
        // What the check before Play saw to be a commentary is not the film's own sound.
        let current = self.lineup.sources.current_source();
        let extras = current.map_or(&[][..], |s| &s.extra_audio_tracks);
        let tracks = s.audio_tracks.iter().enumerate();
        let own = tracks.filter(|(i, _)| !extras.contains(i));
        let mut own: Vec<AudioTrackInfo> = own.map(|(_, t)| t.clone()).collect();
        if own.is_empty() {
            own = s.audio_tracks.clone();
        }
        let has = |tag: &&str| own.iter().any(|t| config::same_tag(&t.lang, tag));
        let wanted = pref.audio_lang.as_deref().filter(has);
        let on = s.selected_audio_id;
        let sound = match (wanted, self.audio_language.as_deref()) {
            (Some(tag), _) => config::track_tagged(&own, on, tag),
            (None, Some(l)) => config::preferred_audio_track(&own, on, l),
            (None, None) => None,
        };
        if let Some(id) = sound.filter(|_| !again) {
            let _ = handle.send(Cmd::SelectAudio(id));
        }
        if s.using_external_subtitle || !self.languages_applied {
            return;
        }
        if let Some(tag) = wanted {
            // Only what is heard tells whether anything has to be read.
            own.retain(|t| config::same_tag(&t.lang, tag));
        }
        let now_said = said::Now {
            s,
            spoken: handle.spoken(),
            shown: s.position_secs,
            reads: self.subtitle_language.as_deref(),
            hears: self.audio_language.as_deref(),
            again: self.say_again,
            forced_file: false,
            stills: None,
        };
        let mut subtitles = s.subtitle_tracks.clone();
        for t in &mut subtitles {
            t.forced |= now_said.is_partial(t);
        }
        let reads = self.subtitle_language.as_deref();
        let by_settings = reads.or(self.audio_language.as_deref());
        let (plan, lang) = match &pref.sub_lang {
            _ if pref.sub_off => (SubtitlePlan::Off, None),
            Some(tag) => config::subtitles_tagged(&subtitles, tag),
            None => {
                let hears = self.audio_language.as_deref();
                let plan = config::auto_subtitle_plan(&own, &subtitles, hears, reads);
                (plan, by_settings.and_then(crate::addons::language))
            }
        };
        // A film from the disk with a file of its name beside it: somebody put it there to be read.
        let beside = source.is_none() && self.lineup.captions.is_some() && !pref.sub_off;
        let shown = beside_too(plan, beside);
        let label = lang
            .filter(|_| shown == plan)
            .map_or(tr!("On"), |l| say(l.label));
        let mut told = None;
        match shown {
            SubtitlePlan::Nothing | SubtitlePlan::Off => {}
            SubtitlePlan::Embedded(id) => {
                let _ = handle.send(Cmd::SelectSubtitle(Some(id)));
                told = Some(tr!("Subtitles: {label}"));
            }
            SubtitlePlan::EmbeddedForced(id) => {
                let _ = handle.send(Cmd::SelectSubtitle(Some(id)));
                told = Some(tr!("Subtitles: {label} (forced)"));
            }
            SubtitlePlan::Download if self.lineup.captions.is_some() => {
                // Kept beside the film: they are there without a line too.
                let file = self.lineup.captions.clone().unwrap_or_default();
                let _ = handle.send(Cmd::LoadExternalSubtitle(file.into()));
                told = Some(tr!("Subtitles: {label}"));
            }
            SubtitlePlan::Download | SubtitlePlan::DownloadForced => {
                let forced = shown == SubtitlePlan::DownloadForced;
                let marked = lang.filter(|_| forced);
                if let Some(id) = marked.and_then(|l| config::may_mark_forced(&subtitles, l.key)) {
                    // (Until there is a file with them, if any.)
                    let _ = handle.send(Cmd::SelectForcedPictures(id));
                }
                if let (Some((media, video)), Some(lang)) = (source, lang) {
                    let film = self.lineup.subtitles_for(handle, media);
                    // (The few lines of the foreign parts do not tell whether they fit.)
                    let said = match forced {
                        true => Default::default(),
                        false => self.said.lines(&now_said).starts(),
                    };
                    self.online.for_film(film, said);
                    let (key, label) = (lang.key, lang.label);
                    self.online
                        .auto_download(&media.kind, video, key, label, forced, ctx);
                }
            }
        }
        if let Some(told) = told {
            self.flash = Some((told, Instant::now() + FLASH));
        }
    }
    /// The episode after this one, looked up once.
    fn find_next(&mut self) -> Option<EpisodeChoice> {
        if self.next_episode.is_none() && !self.lineup.episodes.is_empty() {
            self.next_episode = Some(self.lineup.episodes.next(backend::now_secs()));
        }
        self.next_episode.clone().flatten()
    }
    /// Called now and then by the app, seen or not. While the window is hidden nothing is drawn, and
    /// the film goes on all the same: this keeps up with it, and says what follows at its end.
    pub fn hidden(&mut self, ctx: &egui::Context) -> Option<PlayerAction> {
        /// A film that plays on a window that is seen is drawn more often than that.
        const HIDDEN: Duration = Duration::from_millis(1500);
        let s = self.handle.as_ref()?.state_arc();
        if !s.paused && !s.ended {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.drawn.elapsed() < HIDDEN {
            return None;
        }
        self.keep_up(ctx);
        let over = s.ended && !s.paused && self.busy.is_none() && !self.held;
        let on = self.next_gate.auto(self.auto_next)
            && !self.up_next_dismissed
            && !self.moments.tired(s.position_secs);
        let next = Some(())
            .filter(|()| over && on)
            .and_then(|()| self.find_next())?;
        self.next_gate.fired();
        self.hand_over(
            PlayerAction::PlayEpisode(next),
            tr!("Opening the next episode…"),
        )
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
        self.drawn = Instant::now();
        self.keep_up(ui.ctx());
        self.note_moments(ui.ctx());
        let next_episode = self.find_next();
        let handle = self.handle.as_ref().unwrap();
        let state = handle.state_arc();
        let s = &*state;
        if let Some(msg) = self.online.poll(handle) {
            self.flash = Some((msg, Instant::now() + FLASH));
        }
        // A recoverable engine problem: playback goes on, so at most a short line.
        if s.warning != self.last_warning {
            self.last_warning.clone_from(&s.warning);
            self.unreached |= !self.seen && no_way_there(s.warning.as_deref()) && self.start > 0.;
            if let Some(msg) = s
                .warning
                .as_deref()
                .and_then(|w| warning_notice(w, self.seen))
            {
                self.flash = Some((msg.to_owned(), Instant::now() + FLASH));
            }
        }
        // A film without its sound says so once it is seen.
        if self.seen && s.audio_error != self.last_silence {
            self.last_silence.clone_from(&s.audio_error);
            if s.audio_error.is_some() && !self.failed {
                let words = playback::ErrorKind::AudioUnavailable.message();
                self.flash = Some((words.to_owned(), Instant::now() + FLASH));
            }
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
                self.in_pip = crate::android::screen::is_small_window();
            }
            let playing = self.seen && !s.paused && !s.ended;
            if self.last_pip_playing != Some(playing) {
                self.last_pip_playing = Some(playing);
                let (w, h) = window_shape(s);
                crate::android::screen::small_window_when_left(playing, w, h);
            }
        }
        let now_said = said::Now {
            s,
            spoken: handle.spoken(),
            shown: self.pending_seek.map_or(s.position_secs, |p| p.0),
            reads: self.subtitle_language.as_deref(),
            hears: self.audio_language.as_deref(),
            again: self.say_again,
            forced_file: self.online.holds_forced(),
            stills: handle.still_source(),
        };
        // The frames somebody may want next are made while the film plays.
        if self.seen && !s.buffering && !s.ended && !self.in_pip {
            let at = self.remote.scrub.map_or(now_said.shown, |c| c.target);
            let state = (at, s.paused, spares_much(s));
            let lines = || self.said.lines(&now_said);
            self.frames
                .prepare(handle.still_source(), ui.ctx(), state, lines);
        }
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        // The picture fills the whole window; the controls keep clear of the status bar,
        // cutout and gesture bar over an edge-to-edge window (zero on desktop).
        let bars_in = crate::glass::system_insets(&ctx);
        let safe = bars_in.shrink(rect);
        let segments = self.segments(&s.chapters, s.duration_secs);
        let next_clip = self.lineup.clips.next();
        // What the viewer asked for this frame, handed to the app at the end.
        let mut action: Option<(PlayerAction, &'static str)> = None;
        // macOS: tell the video layer how the picture is fitted.
        #[cfg(target_os = "macos")]
        if presenter.set_under_layer_view(self.fit) {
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
        #[cfg(any(target_os = "android", feature = "webos"))]
        let under_layer = self.layer.frame(&ctx, presenter, handle, s, self.fit);
        if under_layer {
            // Nothing to draw: the display composes the picture itself.
            #[cfg(not(any(target_os = "android", feature = "webos")))]
            if presenter.under_layer_view(self.fit) {
                ctx.request_repaint();
            }
        } else if let Some(cb) = presenter.paint_callback(ctx.content_rect(), self.fit, s.paused) {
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
        // first picture, once the engine has read it (again should it read
        // another one on the way there).
        if !self.seen && s.width > 0 && self.warmed != Some(s.transfer) {
            self.warmed = Some(s.transfer);
            presenter.warm_up(s.transfer);
        }
        let counters = presenter.counters();
        if !self.seen {
            if presenter.has_frame() || self.fallback.is_some() {
                // It is painted with this frame: the next one knows whether that worked.
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        } else if !std::mem::replace(&mut self.shown, true) {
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
        let picture = ui.interact(rect, ui.scope_id().with("hud-picture"), egui::Sense::CLICK);
        let send = |c| {
            let _ = handle.send(c);
        };
        let key = |k| ctx.input(|i| i.key_pressed(k));
        let hid = ui.scope_id().with("hud");
        let id = move |n: &str| hid.with(n);
        let tv = crate::is_tv();
        let focused = ctx.memory(|m| m.focused());
        // A television's remote drives the player's own TV controls (see `tv`), unless a
        // panel, a wait or an error (also an end without one picture) has the screen.
        let stillborn = s.ended && !self.seen;
        let tv_live = tv
            && self.menu.is_none()
            && self.busy.is_none()
            && !self.failed
            && !stillborn
            && !self.in_pip
            && !fatal_error(s.error.as_deref());
        // The end was reached with an episode to go on to: OK and Play take that one.
        let go_next = s.ended && next_episode.is_some() && !self.up_next_dismissed;
        let mut tv_presses: Vec<Option<tv::Press>> = vec![];
        let time = ctx.input(|i| i.time);
        if tv_live {
            let presses = ctx.input_mut(|i| tv::take_presses(&mut i.events));
            let position = self.pending_seek.map_or(s.position_secs, |p| p.0);
            if presses.iter().any(tv::Press::scrubs) && self.remote.may_scrub(self.visible) {
                if presses.iter().any(|p| matches!(p, tv::Press::Left { .. })) {
                    self.said.expect(&now_said);
                }
                let lines = self.said.lines(&now_said);
                self.frames
                    .lay(handle.still_source(), &ctx, position, lines);
            }
            // One after the other, below: each finds things as the one before it left them.
            tv_presses.extend(presses.into_iter().map(Some).chain([None]));
            if self.remote.scrub.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        } else if (!tv || self.menu.is_none()) && self.remote.cancel() {
            let _ = handle.send(Cmd::Play);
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
        let mut jump = Jump::There;
        // Space, K and a click on the picture play again from the start once the film ended.
        let toggle = |seek_abs: &mut Option<f64>| match toggle_or_replay(s.ended) {
            Some(v) => {
                *seek_abs = Some(v);
                send(Cmd::Play)
            }
            None => send(Cmd::TogglePause),
        };
        // Held down, a key that turns something over counts once.
        let once = |k: Key| {
            let fresh = |e: &egui::Event| matches!(e, egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == k);
            ctx.input(|i| i.events.iter().any(fresh))
        };
        if gate.pause && once(Key::Space) {
            toggle(&mut seek_abs)
        }
        let mut tv_prompt = None;
        // The Play/Pause key pauses and plays whatever has the other keys: a panel, a button.
        // (With the TV controls it is among their presses.) Held down it counts once.
        if once(crate::MEDIA_PLAY) && !stillborn && !(s.ended && self.busy.is_some()) {
            if go_next {
                tv_prompt = Some(tv::Prompt::Next);
            } else {
                toggle(&mut seek_abs);
            }
        }
        // The film held for a choice goes on, once it was sent where it goes on from.
        let mut go_on = false;
        // The button for the next episode, or clip, was pressed.
        let mut next_pressed = false;
        for press in tv_presses {
            let now = tv::Now {
                visible: self.visible,
                playing: (!s.paused || self.frames.will_play()) && !s.ended,
                position: self.pending_seek.map_or(s.position_secs, |p| p.0),
                duration: s.duration_secs,
                places: self.frames.places(),
                time,
                next: go_next,
                ended: s.ended,
            };
            let outs = match press {
                Some(press) => self.remote.press(press, now),
                None => self.remote.settle(time),
            };
            let mut goes = outs.contains(&tv::Out::Go);
            for o in outs {
                match o {
                    tv::Out::Show => {
                        self.last_input = Instant::now();
                        self.tap_hidden = false;
                    }
                    tv::Out::Hide => self.tap_hidden = true,
                    tv::Out::Toggle => toggle(&mut seek_abs),
                    tv::Out::Seek(v) => (seek_abs, jump) = (Some(v), Jump::Step),
                    tv::Out::Land(place, v) => {
                        goes &= !self.frames.land(&ctx, place, goes, s.seeks_shown);
                        (seek_abs, jump) = (Some(v), Jump::Frame);
                    }
                    tv::Out::Hold => {
                        go_on = false;
                        send(Cmd::Pause)
                    }
                    tv::Out::Go => {}
                    tv::Out::Closer(closer) => {
                        let at = self.remote.scrub.map_or(0., |s| s.target);
                        if let Some((place, v)) = self.frames.closer(closer, at) {
                            self.remote.stand_on(place, v);
                        }
                    }
                    tv::Out::Take(i) => match self.remote.orbs.get(i).copied() {
                        Some((tv::Orb::Next(_), _)) => next_pressed = true,
                        Some((tv::Orb::Panel(m), r)) => {
                            self.menu = Some(m);
                            self.menu_anchor = r;
                            self.menu_keyboard = true;
                            self.menu_focus_row = true;
                        }
                        None => {}
                    },
                    tv::Out::Prompt(p) => tv_prompt = Some(p),
                }
            }
            go_on |= goes;
        }
        // The frame chosen to go on from, maybe just now, covers the picture until the film is there.
        if self.frames.landing() {
            let picture = fitted_rect(rect, shape(s), self.fit);
            #[cfg(feature = "webos")]
            let shows = layer_webos::settled();
            #[cfg(not(feature = "webos"))]
            let shows = true;
            let there = shows.then_some(s.seeks_shown);
            if self.frames.paint_landing(ui, picture, there) {
                let _ = handle.send(Cmd::Play);
            }
        }
        if gate.seek {
            if key(Key::ArrowLeft) {
                nudge -= KEY_SEEK;
            }
            if key(Key::ArrowRight) {
                nudge += KEY_SEEK;
            }
            if key(Key::Home) {
                seek_abs = Some(0.);
            }
        }
        // Previous / next chapter: Page Up / Page Down, and a remote's CH- / CH+ (CH+ arrives as
        // Page Up, and counts chapters up). From a jump still on its way, the next press goes on.
        // (Not while the frames of another place are chosen from.)
        let steps = (gate.seek || tv_live && plain) && self.remote.scrub.is_none();
        if steps {
            for (k, forward) in [(Key::PageUp, tv), (Key::PageDown, !tv)] {
                if key(k) {
                    let from = self.pending_seek.map_or(s.position_secs, |p| p.0);
                    if let Some(v) = chapter_step(&s.chapters, from, forward) {
                        seek_abs = Some(v);
                        // The bar shows where it went.
                        self.last_input = Instant::now();
                        self.tap_hidden = false;
                    }
                }
            }
        }
        // A remote's own keys for it: the next episode or clip, and out.
        let mut stop = false;
        if plain && self.busy.is_none() && once(Key::Pause) && !s.paused {
            send(Cmd::Pause);
            (self.last_input, self.tap_hidden) = (Instant::now(), false);
        }
        if plain && self.menu.is_none() && self.busy.is_none() {
            next_pressed |= once(Key::MediaTrackNext);
            stop = once(Key::MediaStop);
            let mut back = once(Key::MediaTrackPrevious);
            // The headphones, the small window and a watch ask the same things.
            #[cfg(target_os = "android")]
            for asked in crate::android::film::asked() {
                use crate::android::film::Asked;
                match asked {
                    Asked::Stop => stop = true,
                    Asked::Next => next_pressed = true,
                    Asked::Previous => back = true,
                    Asked::Forward => nudge += KEY_SEEK,
                    Asked::Back => nudge -= KEY_SEEK,
                    Asked::Seek(to) => seek_abs = Some(to.clamp(0., s.duration_secs.max(0.))),
                }
            }
            if std::mem::take(&mut back) {
                let from = self.pending_seek.map_or(s.position_secs, |p| p.0);
                seek_abs = Some(chapter_step(&s.chapters, from, false).unwrap_or(0.));
            }
        }
        let mut full = false;
        let mut cycle_fit = false;
        if gate.letters {
            if once(Key::M) {
                send(Cmd::ToggleMute)
            }
            // K / J / L: pause, back and forward, as most players read them.
            if gate.pause && once(Key::K) {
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
            if once(Key::C) {
                by_hand(&mut self.chosen, false, true);
                let (enable, next) = subtitle_key(
                    s.subtitle_enabled,
                    s.selected_subtitle_id.is_some() || s.using_external_subtitle,
                );
                // Like picking a row: a download still on its way is dropped.
                self.online.cancel_selection();
                // The film brings none, but there is a file beside it.
                let none = s.subtitle_tracks.is_empty() && !s.has_external_subtitle;
                let beside = self.lineup.captions.clone().filter(|_| none);
                if enable || beside.is_some() {
                    send(Cmd::SetSubtitleEnabled(true))
                }
                if let Some(file) = beside {
                    send(Cmd::LoadExternalSubtitle(file.into()))
                } else if next {
                    send(Cmd::NextSubtitleTrack)
                }
            }
            if once(Key::I) {
                if ctx.input(|i| i.modifiers.shift) {
                    self.stats.toggle_expanded();
                } else {
                    self.stats.toggle();
                }
            }
            if once(Key::B) {
                let (next_mark, cmd) = step_ab_loop(self.ab_mark, s.ab_loop, s.position_secs);
                self.ab_mark = next_mark;
                let long_pos = s.duration_secs >= 3600.;
                if let Some(range) = cmd {
                    send(Cmd::SetAbLoop(range));
                    let label = match range {
                        Some((a, b)) => {
                            format!("A-B {} - {}", clock(a, long_pos), clock(b, long_pos))
                        }
                        None => tr!("A-B loop off").to_owned(),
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
            if once(Key::Z) {
                cycle_fit = true;
            }
            full = once(Key::F);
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
        // A finger the system takes for a gesture of its own never lifts here: what it had begun is
        // over, and nothing is down until the next one.
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Touch { phase, .. } = e {
                    match phase {
                        egui::TouchPhase::Cancel => self.touch_gone = true,
                        egui::TouchPhase::Start => self.touch_gone = false,
                        _ => {}
                    }
                    if self.touch_gone {
                        self.gestures.cancel();
                        (self.drag, self.scrub_preview) = (None, None);
                    }
                }
            }
        });
        let held_down = ctx.input(|i| i.pointer.any_down()) && !self.touch_gone;
        // ---- Touch gestures on the picture: only presses the picture itself received (never a
        // HUD control, the seek bar, a sheet or a prompt), and never while a sheet is open or
        // the player waits on a new session.
        let mut gestured = false;
        if self.touch && !self.in_pip && self.menu.is_none() && self.busy.is_none() {
            let (origin, latest) =
                ctx.input(|i| (i.pointer.press_origin(), i.pointer.latest_pos()));
            let down = held_down;
            if self.swallow_click {
                // The touch that dismissed a sheet is not a gesture, until it lifts.
                if !down {
                    self.swallow_click = false;
                }
            } else if !self.gestures.pressing() {
                if picture.is_pointer_button_down_on() && !self.touch_gone {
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
                                        (seek_abs, jump) = (Some(to), Jump::About);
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
        // A television's pointer goes to sleep where it was left, often on a control just used:
        // only its moves keep the controls up.
        let pointer_in_hud = !self.touch
            && !tv
            && ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| rect.contains(p) && hud.holds(rect, p));
        let engaged = self.visible && (pointer_in_hud || self.menu.is_some() || held_down);
        // The hand that presses Back moves the pointer of a remote that has one.
        let put_away = self.put_away.is_some_and(|until| Instant::now() < until);
        let (pointer_moved, key_input) = ctx.input(|i| {
            (
                (!put_away && i.pointer.delta().length_sq() > 0.0) || i.pointer.any_pressed(),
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
            || stillborn
            || self.busy.is_some()
            || self.menu.is_some()
            || self.remote.scrub.is_some();
        let idle = if tv { tv::IDLE } else { HUD_IDLE };
        // Paused and left alone, it is no player any more.
        let stands = s.paused && self.seen && !s.ended && !self.held && !self.veiled;
        let alone = self.last_input.elapsed() >= quiet::after(tv);
        let rests = stands && alone && !forced && !self.in_pip && !self.frames.on_screen();
        let mut controls = !self.in_pip
            && !rests
            && (forced
                || (!self.tap_hidden && (s.paused || s.ended || self.last_input.elapsed() < idle)));
        let esc = key(Key::Escape);
        // Back on the quiet screen only brings the film back; while something else opens it gives
        // that up, and the film stays.
        let wakes = esc && self.quiet.is_up();
        let gives_up = esc && self.menu.is_none() && self.busy.is_some();
        if wakes {
            self.last_input = Instant::now();
            (self.tap_hidden, controls) = (false, true);
        }
        let mut close = esc && self.menu.is_none() && !wakes && !gives_up;
        // A television's Back puts the controls and Up Next away before it leaves.
        if tv_live && close {
            let back = self.remote.back(controls, s.ended);
            go_on |= back.go;
            close = back == tv::Back::default();
            if back.hide {
                self.tap_hidden = true;
                self.put_away = Some(Instant::now() + tv::PUT_AWAY);
                // (Somebody is there: the quiet screen does not come in the controls' place.)
                self.last_input = Instant::now();
                controls = false;
            }
            if back.dismiss {
                self.up_next = None;
                self.up_next_dismissed = true;
            }
        }
        self.visible = controls;
        if !controls {
            self.remote.lit = None;
        }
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
                egui::Id::unique("veylo-hud-fade"),
                controls,
                if reduce_motion { 0. } else { 0.2 },
                egui::emath::easing::cubic_out,
            )
        };
        // A wake-up click or a click that dismissed a menu never pauses. Touch taps belong to
        // the gestures (they show or hide the HUD).
        if !self.touch && picture.clicked() {
            let double = picture.double_clicked();
            if !std::mem::take(&mut self.swallow_click) {
                let woke = std::mem::take(&mut self.woke_by_click);
                if self.remote.scrub.is_some() {
                    // Beside the frames to choose from: they go, and the film is where it was.
                    go_on |= self.remote.cancel();
                } else if !(double && woke) {
                    // (Of a double click the first turned it over already, unless it only woke
                    // the controls: then neither does.)
                    toggle(&mut seek_abs);
                }
            } else if std::mem::take(&mut self.wake_press) {
                self.woke_by_click = true;
                // The HUD's buttons did not exist yet under this click: the one
                // that appears there takes it on the HUD's first frame.
                self.wake_at = picture.interact_pointer_pos().map(|p| (p, Instant::now()));
            }
            full |= double && !ALWAYS_FULL;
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
        let more = self.source.is_some() || self.lineup.captions.is_some();
        let mut avail = avail(s, more, cfg!(target_os = "android"));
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
        #[cfg(target_os = "android")]
        {
            let playing = self.lineup.episodes.current_episode();
            let line = playing.map(|e| e.line()).unwrap_or_default();
            crate::android::film::beside(&line, avail.next.is_some());
        }
        let dead = self.failed || fatal || stillborn;
        // Why it failed, in fixed English: never the engine's own text (it can carry a link).
        let kind = if fatal {
            playback::classify_error(s.error.as_deref().unwrap_or_default())
        } else if self.failed {
            playback::ErrorKind::UnsupportedCodec
        } else {
            playback::ErrorKind::OpenFailed
        };
        let next_source = self.lineup.sources.next();
        // One that played for a while was no failed try.
        if self.played > 60. {
            self.lineup.steps = 0;
        }
        // Where another source goes on: where this one stands, or was to go.
        let from_here = if self.seen && !self.unreached {
            shown_pos
        } else {
            self.start
        };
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
            action = Some((
                PlayerAction::Retry { at: self.start },
                tr!("Opening again…"),
            ));
        }
        // A source that never showed a picture falls through to the next one once, by itself. So
        // does one that has nothing more to give (its link expired during a long pause, or the rest
        // of the file is missing): the next one goes on where this one stood.
        let expired = fatal && self.seen && playback::source_is_spent(s.error.as_deref());
        if dead
            && (!self.seen || expired)
            && !self.fallback_tried
            && self.lineup.steps < MOST_STEPS
            && self.busy.is_none()
            && playback::should_try_next_source(kind)
        {
            if let Some(choice) = next_source.clone() {
                self.fallback_tried = true;
                self.lineup.steps += 1;
                action = Some((
                    PlayerAction::SwitchSource {
                        choice: Box::new(choice),
                        at: from_here,
                        others: true,
                    },
                    tr!("Trying the next source…"),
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
            // (Why another source did not open either, once one was asked for.)
            let hint = self.refused.clone();
            let hint = hint.unwrap_or_else(|| kind.message().to_owned());
            let mut buttons = vec![NoticeButton::Retry];
            if next_source.is_some() {
                buttons.push(NoticeButton::Switch);
            }
            buttons.push(NoticeButton::Close);
            Notice::new(ui, safe, &hud, &hint, &buttons)
        });
        if notice.is_some() && !self.notice_shown {
            backend::report_playback_failure(kind.code());
        }
        self.notice_shown = notice.is_some();
        if let Some(n) = notice.as_ref().filter(|_| tv && self.menu.is_none()) {
            // A remote lands on Retry; a press never acts blind.
            self.want_focus = n.travel(&ctx, hid).or(self.want_focus);
        }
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
        let lift = plan.as_ref().map_or(0., |p| {
            // A television's bar (see `tv`) stands higher than this plan's.
            let top = if tv { tv::bar_top(rect) } else { p.top };
            (rect.bottom() - top + 14. - 35.).max(0.) * t
        });
        // What the title takes at the top.
        let title_high = match &plan {
            Some(_) if tv => rect.height() * 150. / 1080. * t,
            Some(_) => (bars_in.top + hud.m + hud.orb + 14. * hud.u) * t,
            None => 0.,
        };
        if let Some(p) = plan.as_mut() {
            p.ease(t, &hud);
        }
        let shade = Shade::take(ui.painter());
        // What is said where the film was is not said in the frames to choose from.
        let captions = (s.subtitle_enabled || s.saying_again) && !self.frames.on_screen();
        // Disabled subtitles hide picture cues too, and the last cue's texture
        // is released instead of lingering on screen.
        let bitmap = (captions && s.subtitle_bitmap_id != 0)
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
                let canvas = egui::vec2(bitmap.video_width as f32, bitmap.video_height as f32);
                let corner = egui::pos2(bitmap.x as f32, bitmap.y as f32);
                let cell = egui::Rect::from_min_size(corner, tex.resolution_vec2());
                // A DVD's subtitles are drawn on its own picture, whose pixels are not square.
                let own = bitmap.video_width == s.width && bitmap.video_height == s.height;
                let pixel = shape(s) * s.height.max(1) as f32 / s.width.max(1) as f32;
                let pixel = if own { pixel.clamp(0.5, 2.) } else { 1. };
                let at = place_picture(rect, canvas, cell, pixel, self.fit, lift);
                ui.painter().image(
                    tex.id(),
                    at,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                    C::WHITE,
                );
            }
        }
        if captions {
            // Every region where it asked to be: a sign at the top beside
            // dialogue at the bottom, a left- or right-anchored line, an
            // explicit position. The picture the positions refer to is the
            // displayed video.
            let picture = fitted_rect(rect, shape(s), self.fit);
            if s.subtitle_regions.is_empty() {
                if let Some(text) = s.subtitle_text.as_deref() {
                    self.appearance.captions.paint(ui, rect, text, lift);
                }
            }
            for region in &s.subtitle_regions {
                (self.appearance.captions).paint_placed(
                    ui,
                    rect,
                    picture,
                    region,
                    (lift, title_high),
                );
            }
        }
        let since = std::mem::replace(&mut self.quiet_at, Instant::now()).elapsed();
        let quiet_due = self.quiet.step(rests, since.as_secs_f32(), reduce_motion);
        if self.quiet.is_up() {
            let left = quiet::Left {
                position: shown_pos,
                duration: s.duration_secs,
                speed: s.speed,
            };
            self.quiet.paint(ui, rect, &left);
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if let Some(n) = &notice {
            match n.show(ui, egui::pos2(safe.center().x, notice_y), &hud, hid) {
                Some(NoticeButton::Retry) => {
                    self.lineup.steps = 0;
                    action = Some((PlayerAction::Retry { at: from_here }, tr!("Opening again…")))
                }
                Some(NoticeButton::Switch) => {
                    if let Some(choice) = next_source.clone() {
                        self.lineup.steps = 0;
                        action = Some((
                            PlayerAction::SwitchSource {
                                choice: Box::new(choice),
                                at: from_here,
                                others: true,
                            },
                            tr!("Switching source…"),
                        ))
                    }
                }
                Some(NoticeButton::Close) => close = true,
                None => {}
            }
        } else if waiting && !self.veiled && !self.frames.covers(&ctx) {
            let c = egui::pos2(safe.center().x, centre_y);
            spinner(ui.painter(), c, ctx.input(|i| i.time), &hud);
            let refill = s.refill.map(|part| {
                let percent = (part * 100.).clamp(0., 99.) as u32;
                tr!("Slow connection. Loading ahead… {percent}%")
            });
            let text: Option<&str> = match (self.busy, action.as_ref()) {
                (Some(b), _) => Some(b),
                (None, Some((_, b))) => Some(b),
                _ if s.offline => Some(tr!("No connection. Playback goes on when it is back.")),
                _ if refill.is_some() => refill.as_deref(),
                _ => (!self.seen).then_some(tr!("Loading picture…")),
            };
            if let Some(text) = text {
                note(ui.painter(), c + egui::vec2(0., 72. * hud.u), text, &hud);
            }
        }
        if plan.is_none() && self.remote.scrub.is_none() {
            // They went with the controls, however far they had folded.
            self.frames.put_away();
        }
        // A television has its own controls: a big bar, the times and a row of orbs.
        if tv && plan.is_some() {
            let line = |e: &EpisodeChoice| e.line();
            let playing = self.lineup.episodes.current_episode();
            let clip = || next_clip.as_ref().map(|c| c.label.clone());
            let next = next_episode.as_ref().map(line).or_else(clip);
            let shown = tv::Show {
                title: &self.title,
                meta: &playing.as_ref().map(line).unwrap_or_default(),
                next: &next.unwrap_or_default(),
                position: shown_pos,
                duration: s.duration_secs,
                speed: s.speed,
                paused: s.paused && !s.ended,
                t,
                lamp: hud.light,
                keys: self.menu.is_none(),
                chapters: &s.chapters,
                aspect: shape(s),
                stills: handle.still_source(),
                spare: spares(s),
                shade,
            };
            self.remote.show_orbs(tv::orbs(&avail));
            match tv::paint(ui, rect, &mut self.remote, &mut self.frames, &shown) {
                Some(tv::Click::Seek(v)) => (seek_abs, jump) = (Some(v), Jump::About),
                Some(tv::Click::Frame(place)) => {
                    let time = self.frames.places().map(|p| p.times[place]);
                    self.remote.stand_on(place, time.unwrap_or(shown_pos));
                    // As OK on it does.
                    go_on = !self.frames.land(&ctx, place, true, s.seeks_shown);
                    (seek_abs, jump) = (time, Jump::Frame);
                    self.remote.cancel();
                    self.tap_hidden = true;
                }
                Some(tv::Click::Take(i)) => match self.remote.orbs.get(i).copied() {
                    Some((tv::Orb::Next(_), _)) => next_pressed = true,
                    Some((tv::Orb::Panel(m), r)) => {
                        self.remote.orb = Some(i);
                        self.menu = Some(m);
                        self.menu_anchor = r;
                        self.menu_keyboard = false;
                    }
                    None => {}
                },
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
            // One soft band behind each bar and nothing between them.
            let band = 152. * u;
            let low = band.max(rect.bottom() - plan.top + 96. * u);
            let top = rect.with_max_y(rect.top() + band + bars_in.top);
            let bottom = rect.with_min_y(rect.bottom() - low);
            shade.paint(ui.painter(), (top, 0.58 * t), (bottom, 0.7 * t));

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
                    SleepTimer::EndOfVideo => tr!("End").to_owned(),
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
                let badge_tip = tr!("Sleep timer: {label}");
                badge_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, &badge_tip)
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
                &icons::CLOSE,
                "",
                tr!("Back (Esc)"),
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
                        let aspect = shape(s);
                        let spare = spares(s);
                        let mut peek = |secs| {
                            let source = handle.still_source();
                            self.frames.peek(source, &ctx, secs, spare, aspect)
                        };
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
                            &mut peek,
                        );
                        if let Some(v) = out.commit {
                            (seek_abs, jump) = (Some(v), Jump::About);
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
                        // One sign for both: it shines while the film is held.
                        let bars = Face::Icon(&icons::PAUSE, "");
                        let (face, tip) = if s.ended {
                            (Face::Word(tr!("Replay")), tr!("Replay"))
                        } else if s.paused {
                            (bars, tr!("Play"))
                        } else {
                            (bars, tr!("Pause"))
                        };
                        let held = s.paused && !s.ended;
                        let resp = disc_button(ui, id("play"), r, face, tip, held, &hud, t);
                        // Up from the seek bar lands on Play, not on a neighbour.
                        focus_span(ui, id("play"), r.with_max_y(r.bottom() + 10. * u));
                        if resp.clicked() {
                            // From the start, with the bar held at 0:00 until the engine
                            // reports it.
                            toggle(&mut seek_abs);
                        }
                    }
                    Item::Back10 | Item::Fwd10 => {
                        let (word, tip, step) = if item == Item::Back10 {
                            ("−10", tr!("Back 10 seconds"), -KEY_SEEK)
                        } else {
                            ("+10", tr!("Forward 10 seconds"), KEY_SEEK)
                        };
                        let (id, face) = (id(item.key()), Face::Word(word));
                        if disc_button(ui, id, r, face, tip, false, &hud, t).clicked() {
                            nudge += step;
                        }
                    }
                    Item::Mute => {
                        let (ico, tip): (&'static Icon, &str) = if s.muted {
                            (&icons::MUTED, tr!("Unmute (M)"))
                        } else {
                            (&icons::AUDIO, tr!("Mute (M)"))
                        };
                        if icon_button(ui, id("mute"), r, ico, "", tip, false, &hud, t).clicked()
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
                        let tip = tr!("Picture size: {word} (Z)");
                        cycle_fit |= word_button(ui, id("fit"), r, word, &tip, &hud, t).clicked()
                            || poked(item, r);
                    }
                    Item::Full => {
                        let (ico, tip): (&'static Icon, &str) = if self.fullscreen {
                            (&SHRINK, tr!("Leave full screen (F)"))
                        } else {
                            (&icons::EXPAND, tr!("Full screen (F)"))
                        };
                        full |=
                            icon_button(ui, id("full"), r, ico, "", tip, self.fullscreen, &hud, t)
                                .clicked()
                                || poked(item, r);
                    }
                    Item::Next => {
                        let label = avail.next.map_or("", |next| next.label(safe.width()));
                        let resp =
                            pill_button_alpha(ui, id("next"), r, label, false, false, &hud, t);
                        let tip = if next_episode.is_some() {
                            tr!("Play the next episode (N)")
                        } else {
                            tr!("Play the next clip (N)")
                        };
                        crate::glass::orb_tip(ui, &resp, r, tip);
                        next_pressed |= resp.clicked();
                    }
                    Item::Pip => {
                        let resp = icon_button(
                            ui,
                            id("pip"),
                            r,
                            &icons::PIP,
                            "",
                            tr!("Picture in picture"),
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
                            let (w, h) = window_shape(s);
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
                            Menu::Speed => tr!("Playback speed ({speed_label})"),
                            Menu::Sleep => match self.sleep {
                                Some(SleepTimer::Until(at, _)) => tr!(
                                    "Sleep timer: pauses in {}",
                                    time_left(at.saturating_duration_since(Instant::now()))
                                ),
                                Some(SleepTimer::EndOfVideo) => {
                                    tr!("Sleep timer: end of current video").to_owned()
                                }
                                None => tr!("Sleep timer: off").to_owned(),
                            },
                            Menu::Audio => match audio_now(s) {
                                Some(v) => tr!("Audio: {v}"),
                                None => tr!("Audio").to_owned(),
                            },
                            Menu::Subtitles => tr!("Subtitles: {} (C)", subtitles_now(s)),
                            Menu::Chapters => match current_chapter(&s.chapters, shown_pos)
                                .map(|i| s.chapters[i].title.trim())
                                .filter(|n| !n.is_empty())
                            {
                                Some(n) => tr!("Chapters: {n}"),
                                None => tr!("Chapters").to_owned(),
                            },
                            Menu::Picture if lit && !open => tr!("Picture: adjusted").to_owned(),
                            Menu::Details => tr!("Details (I for stats)").to_owned(),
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
                        status: self.online.status().map(|s| say(s).to_owned()),
                        results: self.online.results(),
                        languages: self.online.languages(),
                        language: self.online.language().map(str::to_owned),
                    });
                let kept = self.listed.take().filter(|(m, _)| *m == menu);
                let rows = match menu {
                    // (Hundreds of episodes are not made anew for every picture.)
                    _ if kept.is_some() => kept.map(|(_, rows)| rows).unwrap_or_default(),
                    Menu::Audio => audio_rows(s),
                    Menu::Subtitles => {
                        let beside = self.lineup.captions.is_some().then(|| {
                            let theirs = self.online.results().iter().any(|r| r.2);
                            s.subtitle_enabled && s.using_external_subtitle && !theirs
                        });
                        let mut rows = subtitle_rows(s, beside, online.as_ref());
                        // Text captions take a style; picture cues are drawn as they come.
                        let any = !s.subtitle_tracks.is_empty() || s.has_external_subtitle;
                        if any && !shows_pictures(s) {
                            rows.extend(caption_rows(&self.appearance));
                        }
                        rows
                    }
                    Menu::Sources => choice_rows(self.lineup.sources.rows(), Act::Source),
                    Menu::Episodes => choice_rows(self.lineup.episodes.rows(), Act::Episode),
                    Menu::Clips => choice_rows(self.lineup.clips.rows(), Act::Clip),
                    Menu::Picture => {
                        let mut rows = picture_rows(&self.appearance, &self.render_prefs);
                        let has = crate::gpu::picture();
                        if !has.shader {
                            const GLES_ONLY: [&str; 4] = [
                                word!("Sharpness (CAS)"),
                                word!("Deband"),
                                word!("Dynamic peak"),
                                word!("Contrast recovery"),
                            ];
                            rows.retain(|r| !GLES_ONLY.iter().any(|k| say(k) == r.label));
                        }
                        if !has.any {
                            let streaming = rows.iter().position(|r| r.label == tr!("Streaming"));
                            rows.drain(..streaming.unwrap_or(0));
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
                    (pos, 860. * k, rect.height() - 108. * k)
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
                let lists = matches!(menu, Menu::Sources | Menu::Episodes | Menu::Clips);
                self.listed = lists.then_some((menu, rows));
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
                        Act::Audio(tid) => {
                            by_hand(&mut self.chosen, true, false);
                            send(Cmd::SelectAudio(tid))
                        }
                        Act::SubOff => {
                            by_hand(&mut self.chosen, false, true);
                            self.online.cancel_selection();
                            // `SelectSubtitle(None)` keeps a downloaded file on screen.
                            if s.using_external_subtitle {
                                send(Cmd::SetSubtitleEnabled(false));
                            }
                            send(Cmd::SelectSubtitle(None))
                        }
                        Act::Sub(tid) => {
                            by_hand(&mut self.chosen, false, true);
                            self.online.cancel_selection();
                            if !s.subtitle_enabled {
                                send(Cmd::SetSubtitleEnabled(true));
                            }
                            send(Cmd::SelectSubtitle(Some(tid)))
                        }
                        Act::SubBeside => {
                            if let Some(file) = self.lineup.captions.clone() {
                                self.online.cancel_selection();
                                send(Cmd::LoadExternalSubtitle(file.into()));
                                send(Cmd::SetSubtitleEnabled(true));
                            }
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
                                self.appearance.keep(app_eff);
                                self.render_prefs
                                    .persist_and_apply(presenter, &self.appearance);
                                if !dead {
                                    self.flash = Some((
                                        tr!("Picture reset").to_owned(),
                                        Instant::now() + OSD,
                                    ));
                                }
                                ctx.request_repaint();
                            }
                        }
                        Act::Search => {
                            if let Some((media, video)) = &self.source {
                                let film = backend::SubtitlesFor {
                                    asked: true,
                                    ..self.lineup.subtitles_for(handle, media)
                                };
                                let said = self.said.lines(&now_said).starts();
                                self.online.for_film(film, said);
                                self.online.search(&media.kind, video, true, &ctx);
                            }
                        }
                        Act::Online(i) => {
                            by_hand(&mut self.chosen, false, true);
                            if let Some((media, _)) = &self.source {
                                // Whatever was looked for at first, this one is to be in step.
                                let film = self.lineup.subtitles_for(handle, media);
                                let said = self.said.lines(&now_said).starts();
                                self.online.for_film(film, said);
                            }
                            self.online.select(i, &ctx)
                        }
                        Act::Lang(l) => self.online.set_language(l),
                        Act::Look(a) => {
                            let effect = self.appearance.apply(a);
                            self.appearance.keep(effect);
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
                                    self.lineup.steps = 0;
                                    action = Some((
                                        PlayerAction::SwitchSource {
                                            choice: Box::new(choice),
                                            at: from_here,
                                            others: false,
                                        },
                                        tr!("Switching source…"),
                                    ));
                                }
                            }
                        }
                        Act::Episode(i) => {
                            if self.lineup.episodes.current() != Some(i) {
                                if let Some(ep) = self.lineup.episodes.choose(i) {
                                    action = Some((
                                        PlayerAction::PlayEpisode(ep),
                                        tr!("Opening the episode…"),
                                    ));
                                }
                            }
                        }
                        Act::Clip(i) => {
                            if self.lineup.clips.current() != Some(i) {
                                if let Some(clip) = self.lineup.clips.get(i) {
                                    action = Some((
                                        PlayerAction::PlayClip(clip),
                                        tr!("Opening the clip…"),
                                    ));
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
            let aspect = shape(s);
            let spare = spares(s);
            let source = handle.still_source();
            let peek = self.frames.peek(source, &ctx, to, spare, aspect);
            paint_scrub(ui.painter(), rect, to, delta, long, peek, &hud);
        }
        self.level_pill = self.level_pill.filter(|(_, _, until)| gesture_now < *until);
        if let Some((kind, value, _)) = self.level_pill {
            paint_level(ui.painter(), rect, kind, value, &hud);
        }
        // ---- Prompts over the picture: Skip, Up Next and Resume, right-aligned above the
        // bottom block while the HUD shows and near the edge while it is hidden.
        let u = hud.u;
        let now = Instant::now();
        let live = !self.in_pip
            && self.seen
            && !self.held
            && !dead
            && self.busy.is_none()
            && action.is_none()
            && !self.frames.on_screen();
        let unfocused = focused.is_none() && plain && !blind;
        let enter = unfocused && self.menu.is_none() && key(Key::Enter);
        // On a television the prompts belong to the remote (see `tv`): the button OK would
        // take is lit like its other controls, pearl with black ink.
        let lit = tv_live.then(|| self.remote.ok_takes(controls)).flatten();
        let lit_hud = Hud {
            light: PEARL,
            ..hud
        };
        let mut prompts = vec![];
        let mut remember = false;
        let look = |p: tv::Prompt| if lit == Some(p) { &lit_hud } else { &hud };
        let asked = |p: tv::Prompt| tv_prompt == Some(p);
        let right = safe.right() - if hud.compact { 12. } else { 24. * u };
        let mut bottom = match &plan {
            // Above the television's bar and its times.
            Some(_) if tv => tv::bar_top(rect) - 14. * u,
            Some(p) => p.top - 14. * u,
            None => safe.bottom() - 32. * u,
        };
        // Skip intro / recap, then Undo for a few seconds.
        self.skip_undo = self.skip_undo.filter(|(_, at)| at.elapsed() < SKIP_UNDO);
        let skip = live.then(|| active_skip(&segments, shown_pos)).flatten();
        // Auto skip (Settings): the first time playback enters an intro or recap, it is skipped
        // once by itself and Undo skip is offered; after Undo it plays.
        if live && !s.paused && self.scrub_preview.is_none() {
            // (Only of an episode: a file's own name for its first chapter says little.)
            let on = self.auto_skip_intro && self.source.is_some();
            let entered = &mut self.entered_skips;
            if let Some(seg) = auto_skip(on, entered, skip, s.duration_secs) {
                self.skip_undo = Some((shown_pos, now));
                seek_abs = Some(seek_target(seg.end, 0., s.duration_secs).unwrap_or(seg.end));
            }
        }
        let pill: Option<&str> = if self.skip_undo.is_some() && live {
            Some(tr!("Undo skip"))
        } else {
            skip.map(|seg| -> &str {
                if seg.kind == SegmentKind::Recap {
                    tr!("Skip recap")
                } else {
                    tr!("Skip intro")
                }
            })
        };
        let mut skip_enter = false;
        if let Some(label) = pill {
            let w = pill_width(ui, label, &hud);
            let r = egui::Rect::from_min_max(
                egui::pos2(right - w, bottom - 40. * u),
                egui::pos2(right, bottom),
            );
            let on = lit == Some(tv::Prompt::Skip);
            let hud = look(tv::Prompt::Skip);
            let pressed = pill_button(ui, id("skip"), r, label, on, true, hud).clicked()
                || (gate.letters && once(Key::S))
                || enter
                || asked(tv::Prompt::Skip);
            skip_enter = true;
            prompts.push(tv::Prompt::Skip);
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
        let tired = self.moments.tired(shown_pos);
        let plays_on = self.next_gate.auto(self.auto_next) && !tired;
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
                            // Paused and moved to the end, the film did not play out.
                            s.ended && !s.paused,
                            plays_on,
                        );
                        c.last = now;
                    }
                }
            }
            _ => self.up_next = None,
        }
        // Warm the next episode's stream once Up Next shows or the end is near, so it opens fast.
        // Only when it comes by itself: the add-ons are asked for it, which nobody else wished for.
        // Not while the line has enough to do with this one.
        if let Some(next) = next_episode.as_ref().filter(|_| {
            live && plays_on
                && spares(s)
                && prewarm_due(
                    self.up_next.is_some(),
                    &segments,
                    shown_pos,
                    s.duration_secs,
                )
        }) {
            prewarm_episode(&mut self.prewarmed, self.source.as_ref(), next);
        }
        if let Some(c) = self.up_next.as_ref() {
            let card_w = (rect.width() - 48. * u).min(336. * u).max(200.);
            let (pad_x, pad_y) = (16. * u, 14. * u);
            let secs = up_next_shown(c.left, shown_pos, s.duration_secs);
            let mut job = egui::text::LayoutJob::default();
            let mut f = egui::TextFormat::simple(strong(12. * u), hud.light);
            f.extra_letter_spacing = 0.7 * u;
            let auto = plays_on;
            let eyebrow = if auto {
                tr!("UP NEXT · {secs}S")
            } else if tired {
                tr!("STILL WATCHING?").to_owned()
            } else {
                tr!("UP NEXT").to_owned()
            };
            job.append(&eyebrow, 0., f);
            let eyebrow = ui.painter().layout_job(job);
            let name = c.choice.line();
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
            let play_w = pill_width(ui, tr!("Play now"), &hud);
            let play_r = egui::Rect::from_min_size(
                egui::pos2(card.left() + pad_x, y),
                egui::vec2(play_w, 36. * u),
            );
            let dismiss_w = pill_width(ui, tr!("Dismiss"), &hud);
            let dismiss_r = egui::Rect::from_min_size(
                egui::pos2(play_r.right() + 8. * u, y),
                egui::vec2(dismiss_w, 36. * u),
            );
            let play = pill_button(
                ui,
                id("up-next-play"),
                play_r,
                tr!("Play now"),
                true,
                false,
                look(tv::Prompt::Next),
            );
            // The countdown runs along the bottom of Play now.
            let done = if auto {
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
                tr!("Dismiss"),
                lit == Some(tv::Prompt::Dismiss),
                false,
                look(tv::Prompt::Dismiss),
            );
            prompts.extend([tv::Prompt::Next, tv::Prompt::Dismiss]);
            let choice = c.choice.clone();
            if dismiss.clicked() || asked(tv::Prompt::Dismiss) {
                self.up_next = None;
                self.up_next_dismissed = true;
            } else if play.clicked() || (enter && !skip_enter) || asked(tv::Prompt::Next) {
                action = Some((
                    PlayerAction::PlayEpisode(choice),
                    tr!("Opening the next episode…"),
                ));
            } else if up_next_fires(c.left, auto) {
                self.next_gate.fired();
                action = Some((
                    PlayerAction::PlayEpisode(choice),
                    tr!("Opening the next episode…"),
                ));
            }
        } else if live
            && !self.resume_done
            && (self.lineup.resumed_from.is_some() || self.lineup.slept)
        {
            // Resume: playback already picked up where it stopped; this offers the start, and to
            // who may have slept what they remember.
            let until = self.resume_until.get_or_insert(now + RESUME_PROMPT);
            let offers = [
                self.lineup.slept.then_some(tv::Prompt::Asleep),
                self.lineup.resumed_from.and(Some(tv::Prompt::StartOver)),
            ];
            let offers: Vec<tv::Prompt> = offers.into_iter().flatten().collect();
            if lit.is_some_and(|l| offers.contains(&l)) {
                // It does not go from under the remote.
                *until = (*until).max(now + Duration::from_secs(1));
            }
            if now >= *until {
                self.resume_done = true;
            } else {
                let label = |p: tv::Prompt| match p {
                    tv::Prompt::Asleep => tr!("Fell asleep?"),
                    _ => tr!("Start over"),
                };
                let (pad, gap, high) = (10. * u, 8. * u, 36. * u);
                let wide: Vec<f32> =
                    (offers.iter().map(|p| pill_width(ui, label(*p), &hud))).collect();
                let all = wide.iter().sum::<f32>() + gap * (wide.len() - 1) as f32 + 2. * pad;
                let card = egui::Rect::from_min_max(
                    egui::pos2(right - all, bottom - high - 2. * pad),
                    egui::pos2(right, bottom),
                );
                panel(ui.painter(), card, card.height() / 2.);
                let mut x = card.left() + pad;
                for (offer, w) in offers.into_iter().zip(wide) {
                    let at = egui::pos2(x, card.top() + pad);
                    let r = egui::Rect::from_min_size(at, egui::vec2(w, high));
                    x += w + gap;
                    prompts.push(offer);
                    let (on, name) = (lit == Some(offer), id(label(offer)));
                    let pressed = pill_button(ui, name, r, label(offer), on, false, look(offer));
                    if !(pressed.clicked() || asked(offer)) {
                        continue;
                    }
                    self.resume_done = true;
                    if offer == tv::Prompt::StartOver {
                        seek_abs = Some(0.);
                    } else {
                        remember = true;
                    }
                }
            }
        }
        if self.remote.offer(prompts, s.ended) {
            ctx.request_repaint();
        }
        next_pressed |= live && gate.letters && once(Key::N);
        if next_pressed && action.is_none() {
            if let Some(ep) = next_episode.clone() {
                action = Some((
                    PlayerAction::PlayEpisode(ep),
                    tr!("Opening the next episode…"),
                ));
            } else if let Some(clip) = next_clip.clone() {
                action = Some((PlayerAction::PlayClip(clip), tr!("Opening the next clip…")));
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
            let from = seek_abs.unwrap_or_else(|| self.said.meant(shown_pos));
            match seek_target(from, nudge, s.duration_secs) {
                Some(v) => (seek_abs, jump) = (Some(v), Jump::Step),
                None => send(Cmd::SeekRelative(nudge)),
            }
        }
        if let Some(v) = seek_abs {
            // Absolute targets let repeated steps add up and hold the bar.
            let (cmd, at) = self.said.go(v, jump, &now_said);
            send(cmd);
            self.moments.sent(shown_pos, at);
            self.unreached = false;
            self.pending_seek = Some((at, Instant::now()));
            ctx.request_repaint();
        }
        let film = || {
            let (media, id) = self.source.as_ref()?;
            Some((
                media.kind.clone(),
                id.clone(),
                self.lineup.subtitles_for(handle, media),
            ))
        };
        let moving = self.pending_seek.is_some();
        if let Some(cmd) = self.said.follow(film, moving, &now_said, &ctx) {
            send(cmd);
        }
        if go_on {
            send(Cmd::Play);
        }
        if self.stats.visible && !self.in_pip {
            let host = playback::HostCounters {
                decoded: s.decoded_frames,
                uploaded: counters.uploaded,
                drawn: counters.drawn,
                coalesced: counters.coalesced,
                dynamic_peak_nits: presenter.dynamic_peak_nits(),
                #[cfg(any(target_os = "android", feature = "webos"))]
                video_output: self.layer.output(s),
                #[cfg(not(any(target_os = "android", feature = "webos")))]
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
        close |= stop;
        if !ALWAYS_FULL && close && self.fullscreen && key(Key::Escape) {
            close = false;
            full = true;
        }
        if full || (!ALWAYS_FULL && close && self.fullscreen) {
            self.fullscreen = !self.fullscreen;
            apply_fullscreen(&ctx, self.fullscreen);
            if full {
                let label = if self.fullscreen {
                    tr!("Full screen")
                } else {
                    tr!("Exit full screen")
                };
                self.flash = Some((label.to_owned(), Instant::now() + OSD));
            }
            ctx.request_repaint();
        }
        if let Some(p) = self.profile.as_mut() {
            if !(s.paused || s.ended || dead) {
                #[cfg(any(target_os = "android", feature = "webos"))]
                let output = self.layer.output(s);
                #[cfg(not(any(target_os = "android", feature = "webos")))]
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
        // (One that has passed already wakes nothing: whatever it was for is not on screen, or
        // waits for something else.)
        let now = Instant::now();
        let until = |at: Instant| (at - now).as_millis() as u64 + 10;
        let mut wait = wait;
        for at in [
            self.resume_until.filter(|_| !self.resume_done),
            self.skip_undo.map(|(_, at)| at + SKIP_UNDO),
            self.flash.as_ref().map(|(_, at)| *at),
            self.ripple.map(|r| r.at + RIPPLE),
            self.level_pill.map(|(_, _, at)| at),
            self.stats.next_deadline(),
            (stands && !rests).then(|| self.last_input + quiet::after(tv)),
        ]
        .into_iter()
        .flatten()
        .filter(|at| *at > now)
        {
            wait = wait.min(until(at));
        }
        if let Some(due) = quiet_due {
            wait = wait.min(due.as_millis() as u64);
        }
        if self.up_next.is_some() && plays_on && !s.paused && !s.ended {
            wait = wait.min(250);
        }
        ctx.request_repaint_after(Duration::from_millis(wait));
        if gives_up {
            return Some(PlayerAction::CancelOpen);
        }
        if close {
            return Some(PlayerAction::Close);
        }
        if remember {
            return Some(PlayerAction::Remember);
        }
        let (action, busy) = action?;
        self.hand_over(action, busy)
    }
}

/// Tracks were chosen by hand: the sound, the subtitles (see [`Session::note_choices`]).
fn by_hand(chosen: &mut Option<(bool, bool, Instant)>, sound: bool, subtitles: bool) {
    let (a, b) = chosen.map_or((false, false), |c| (c.0, c.1));
    *chosen = Some((a || sound, b || subtitles, Instant::now()));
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

/// The shape of the small window a film goes on in.
fn window_shape(s: &EngineState) -> (i32, i32) {
    if s.width == 0 || s.height == 0 {
        return (16, 9);
    }
    // (Android takes nothing narrower or wider.)
    ((shape(s).clamp(0.42, 2.39) * 1000.) as i32, 1000)
}
/// Whether the subtitles on now are pictures, as a disc has them: they come as they are.
fn shows_pictures(s: &EngineState) -> bool {
    let on = s
        .subtitle_tracks
        .iter()
        .find(|t| Some(t.track_id) == s.selected_subtitle_id);
    let track = on.is_some_and(|t| playback::config::is_image_subtitle(&t.codec));
    s.subtitle_enabled
        && if s.using_external_subtitle {
            s.subtitle_bitmap_id != 0
        } else {
            track
        }
}
/// Where a picture subtitle goes: `cell` on the `canvas` it was drawn for, laid over the window
/// `rect` as the film is (`fit`), its pixels `pixel` times as wide as high. Never beyond the edge of
/// the window, and above the `lift` the controls take at the foot.
fn place_picture(
    rect: egui::Rect,
    canvas: egui::Vec2,
    cell: egui::Rect,
    pixel: f32,
    fit: FitMode,
    lift: f32,
) -> egui::Rect {
    const EDGE: f32 = 8.;
    let ratios = rect.size() / egui::vec2(canvas.x * pixel, canvas.y);
    let scale = match fit {
        FitMode::Fit => egui::Vec2::splat(ratios.min_elem()),
        FitMode::Fill => egui::Vec2::splat(ratios.max_elem()),
        FitMode::Stretch => ratios,
    } * egui::vec2(pixel, 1.);
    let start = rect.center() - canvas * scale * 0.5 + cell.min.to_vec2() * scale;
    let mut at = egui::Rect::from_min_size(start, cell.size() * scale);
    let foot = rect.bottom() - lift - EDGE;
    let down = (at.bottom() - foot)
        .max(0.)
        .min((at.top() - rect.top()).max(0.));
    at = at.translate(egui::vec2(0., -down));
    let up = (rect.top() - at.top())
        .max(0.)
        .min((foot - at.bottom()).max(0.));
    let left = (at.right() - rect.right())
        .max(0.)
        .min((at.left() - rect.left()).max(0.));
    let right = (rect.left() - at.left())
        .max(0.)
        .min((rect.right() - at.right()).max(0.));
    at.translate(egui::vec2(right - left, up))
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
fn pip_supported() -> bool {
    #[cfg(target_os = "android")]
    {
        crate::android::screen::has_small_window()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// The film goes on: nothing the viewer did, or that went wrong, has stopped it.
fn plays(s: &EngineState) -> bool {
    s.loaded && !s.paused && !s.ended && s.error.is_none()
}

fn enter_pip(w: i32, h: i32) -> bool {
    #[cfg(target_os = "android")]
    {
        crate::android::screen::enter_small_window(w, h)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (w, h);
        false
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // One that never took the screen leaves no trace: no progress, no reset of what the
        // film on screen uses.
        let shown = self.starting.is_none();
        if shown {
            self.save(true, true);
        }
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
            if shown && SESSION.load(Relaxed) == id {
                presenter.reset_for_new_session();
                playback::DeferredTrim::shared().schedule();
            }
        });
        if shown && SESSION.load(Relaxed) == id {
            // The held picture (and its decoder surface) goes now; a late one
            // is dropped by the reset above.
            self.presenter.reset_for_new_session();
            backend::film_needs_line(false);
            #[cfg(target_os = "android")]
            {
                crate::android::screen::small_window_when_left(false, 16, 9);
                crate::android::screen::immersive(false);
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
        FitMode::Fit => tr!("Fit"),
        FitMode::Fill => tr!("Fill"),
        FitMode::Stretch => tr!("Stretch"),
    }
}

fn apply_fullscreen(ctx: &egui::Context, on: bool) {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android::screen::immersive(on);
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

/// What the databases know (`online`), and what they do not as the chapters are `named`. A `film` is
/// asked for its credits alone.
fn all_segments(online: Vec<Segment>, named: Vec<Segment>, film: bool) -> Vec<Segment> {
    let sound = |s: &Segment| s.start.is_finite() && s.end.is_finite() && s.end > s.start;
    let mut found: Vec<Segment> = online.into_iter().filter(sound).collect();
    let known: Vec<SegmentKind> = found.iter().map(|s| s.kind).collect();
    found.extend(named.into_iter().filter(|s| !known.contains(&s.kind)));
    found.retain(|s| !film || s.kind == SegmentKind::Credits);
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    found
}

/// The intro or recap to skip by itself: `skip` (the one playing) the first time playback is
/// in it, when auto skip is on. Every segment entered is remembered, so it is skipped at most
/// once and Undo lets it play, also when another source of it puts it a little elsewhere. Never
/// to where a film of `dur` seconds ends.
fn auto_skip(
    enabled: bool,
    entered: &mut Vec<Segment>,
    skip: Option<Segment>,
    dur: f64,
) -> Option<Segment> {
    const TO_THE_END: f64 = 30.;
    let seg = skip?;
    let same = |s: &Segment| s.kind == seg.kind && s.start < seg.end && seg.start < s.end;
    if entered.iter().any(same) {
        return None;
    }
    entered.push(seg);
    let ends = dur > 0. && seg.end > dur - TO_THE_END;
    (enabled && !ends).then_some(seg)
}

/// The Up Next seconds left after `dt` seconds: counted only while playing, at most one second
/// per frame, zero once the film played to its end. Without auto next it never counts.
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

/// The seconds Up Next shows: its count, or what is left of the film when that is less (it goes
/// on at the end in any case).
fn up_next_shown(count: f64, pos: f64, dur: f64) -> u32 {
    let rest = dur - pos;
    let secs = if rest.is_finite() && rest > 0. {
        count.min(rest)
    } else {
        count
    };
    secs.max(0.).ceil() as u32
}

/// Up Next plays by itself: only with auto next, once the count ran out.
fn up_next_fires(left: f64, auto: bool) -> bool {
    auto && left <= 0.
}

/// Where the credits at the end of it begin, when that is known.
fn credits_start(segments: &[Segment], dur: f64) -> Option<f64> {
    let credits = segments.iter().filter(|s| s.kind == SegmentKind::Credits);
    credits.map(|s| s.start).find(|start| *start > dur * 0.5)
}

/// See [`Session::lineup_again`]; `seen`: its picture was.
fn lineup_again(old: &Lineup, seen: bool, held: bool) -> Lineup {
    Lineup {
        resumed_from: old.resumed_from.filter(|_| !seen),
        slept: old.slept && !seen,
        held,
        ..old.clone()
    }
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
    let credits = credits_start(segments, dur).is_some_and(|start| pos >= start);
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
    let Some((media, _)) = source.filter(|(m, _)| crate::app::is_episodic(&m.kind)) else {
        return;
    };
    *prewarmed = Some(ep.video_id.clone());
    let Ok(rt) = backend::runtime() else { return };
    let (media, video) = (media.clone(), ep.video_id.clone());
    rt.spawn(async move {
        // A downloaded episode opens from disk.
        if backend::find_download(&media, &video).is_some() {
            return;
        }
        let ctx = backend::autoplay_context_for_media(&media, &video, None);
        let pick = backend::autoplay_for(&media.kind, &video, ctx).await;
        if let Some(src) = pick.best.filter(|s| s.kind == backend::SourceKind::Direct) {
            let _ = playback::prewarm_next(src.url, src.address, src.headers);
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
fn paint_scrub(
    p: &egui::Painter,
    rect: egui::Rect,
    to: f64,
    delta: f64,
    long: bool,
    peek: Option<frames::Peek>,
    hud: &Hud,
) {
    let u = hud.u;
    let big = p.layout_no_wrap(clock(to, long), head(28. * u), PEARL);
    let small = p.layout_no_wrap(gestures::signed_clock(delta), strong(14. * u), hud.light);
    let (bs, ss) = (big.size(), small.size());
    // The picture there over its time, where the film has one to show.
    let pad = 6. * u;
    let picture = peek.as_ref().map_or(egui::Vec2::ZERO, |it| {
        let w = (rect.width() * 0.42).min(320. * u);
        egui::vec2(w, w / it.aspect.max(0.4))
    });
    let words = egui::vec2(bs.x.max(ss.x) + 40. * u, bs.y + ss.y + 28. * u);
    let size = egui::vec2(
        words.x.max(picture.x + 2. * pad),
        words.y + if picture.y > 0. { picture.y + pad } else { 0. },
    );
    let card = egui::Rect::from_center_size(rect.center(), size);
    panel(p, card, 18. * u);
    if let Some(it) = peek {
        let min = egui::pos2(card.center().x - picture.x / 2., card.top() + pad);
        let at = egui::Rect::from_min_size(min, picture);
        match it.still {
            Some((id, ink)) => p.add(frames::textured(id, at, 13. * u, ink)),
            None => p.add(egui::Shape::rect_filled(at, 13. * u, white(0.06))),
        };
    }
    let top = card.bottom() - words.y + 12. * u;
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
        DragKind::Volume => (tr!("Volume"), VOLUME_MAX as f32),
        DragKind::Brightness => (tr!("Brightness"), gestures::BRIGHTNESS_MAX),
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

/// How much of the film ran while its place went from `before` to `after` in `could` seconds of it at
/// most: nothing of a jump, nor of a way back.
fn played_delta(before: f64, after: f64, could: f64) -> f64 {
    /// The place is told four times a second.
    const LATE: f64 = 0.75;
    let delta = after - before;
    if (0.0..=could.max(0.) + LATE).contains(&delta) {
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

/// Whether a progress report would only repeat the last one (written at `reported`). A report
/// is newer than every other device's, so one from a player left paused would undo what was
/// watched elsewhere meanwhile. Paused, the position still settles a little after the pause.
fn nothing_new(reported: f64, position: f64, watched: f64, paused: bool) -> bool {
    let slack = if paused { 2. } else { 0. };
    (position - reported).abs() <= slack && watched <= slack
}

/// Whether a progress report carries the title's metadata: the session's first and last do,
/// the ones every ten seconds between them only merge where playback is.
fn with_meta(sent: bool, last: bool) -> bool {
    !sent || last
}
/// What a film begins with where a file of subtitles lies `beside` it on the disk: that one, unless
/// its sound is known to need none.
fn beside_too(plan: SubtitlePlan, beside: bool) -> SubtitlePlan {
    match plan {
        SubtitlePlan::Nothing | SubtitlePlan::Off if beside => SubtitlePlan::Download,
        plan => plan,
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

/// The engine's warning that a jump led nowhere.
fn no_way_there(warning: Option<&str>) -> bool {
    warning.is_some_and(|w| w.starts_with("seek to "))
}

/// The fixed English line for a recoverable engine problem, if it is worth one
/// (never the engine's own text: it can carry a file name or a link). Subtitle
/// files are reported by the subtitle flow itself; decode hiccups only in the log.
/// `seen`: a picture was shown (before one, a failed seek is the resume position).
fn warning_notice(warning: &str, seen: bool) -> Option<&'static str> {
    if no_way_there(Some(warning)) {
        Some(if seen {
            tr!("Could not jump there")
        } else {
            tr!("Could not resume there; playing from the start")
        })
    } else if warning.starts_with("selecting audio track") {
        Some(tr!("Could not switch the audio track"))
    } else if warning.starts_with("subtitle track not available") {
        Some(tr!("Could not switch the subtitles"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    /// Tests that put a session on screen take turns: its number is the app's (`SESSION`).
    static ON_SCREEN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A context with the player's type faces (egui's own stand in for them).
    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let prop = fonts.families[&egui::FontFamily::Proportional].clone();
        for n in ["Strong", "Head"] {
            fonts
                .families
                .insert(egui::FontFamily::Name(n.into()), prop.clone());
        }
        ctx.set_fonts(fonts);
        ctx
    }
    /// A 1280 x 720 screen, with `keys` pressed and let go.
    fn input(keys: &[egui::Key]) -> egui::RawInput {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280., 720.));
        let event = |key, pressed| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        egui::RawInput {
            screen_rect: Some(screen),
            events: keys
                .iter()
                .flat_map(|k| [event(*k, true), event(*k, false)])
                .collect(),
            ..Default::default()
        }
    }
    /// A film on a television, driven by the remote.
    struct Sofa {
        ctx: egui::Context,
        presenter: super::VideoPresenter,
        session: super::Session,
        _turn: std::sync::MutexGuard<'static, ()>,
    }
    impl Drop for Sofa {
        fn drop(&mut self) {
            crate::TEST_TV.set(false);
        }
    }
    impl Sofa {
        /// The second of three episodes (180 silent seconds), from `at`, with auto next off.
        fn new(at: f64) -> Self {
            use super::*;
            let turn = ON_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
            crate::init_test_backend();
            crate::TEST_TV.set(true);
            let ctx = context();
            let presenter = VideoPresenter::new_unavailable();
            let mut session = Session::open(
                Link::to(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/assets/colour-bars.mp4"
                )),
                "Bars".into(),
                None,
                at,
                false,
                &presenter,
                ctx.clone(),
                CancelToken::new(),
            )
            .unwrap();
            let episodes: Vec<_> = (1..=3)
                .map(|n| backend::Episode {
                    id: format!("e{n}"),
                    season: 1,
                    number: n,
                    title: String::new(),
                    original_title: String::new(),
                    thumbnail: String::new(),
                    overview: String::new(),
                    released: String::new(),
                })
                .collect();
            session.set_lineup(Lineup {
                episodes: EpisodeChoices::new(&episodes, "e2"),
                ..Default::default()
            });
            session.auto_next = false;
            session.activate().unwrap();
            session.go(&ctx);
            let mut sofa = Self {
                ctx,
                presenter,
                session,
                _turn: turn,
            };
            sofa.until("the picture shows", |s| s.session.seen);
            sofa
        }
        fn state(&self) -> std::sync::Arc<super::EngineState> {
            self.session.handle.as_ref().unwrap().state_arc()
        }
        fn press(&mut self, keys: &[egui::Key]) -> Option<super::PlayerAction> {
            self.frame(input(keys))
        }
        fn frame(&mut self, raw: egui::RawInput) -> Option<super::PlayerAction> {
            let mut out = None;
            let (session, presenter) = (&mut self.session, &self.presenter);
            let _ = crate::run_headless(&self.ctx, raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    if let Some(a) = session.show(ui, presenter, true) {
                        out = Some(a);
                    }
                });
            });
            out
        }
        fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
            let start = super::Instant::now();
            while !done(self) {
                assert!(start.elapsed().as_secs() < 20, "{what}");
                assert!(self.press(&[]).is_none(), "{what}: nothing was pressed");
                std::thread::sleep(super::Duration::from_millis(5));
            }
        }
    }

    /// Regression: Play/Pause arrived as OK. It opened the lit button's panel, picked the lit
    /// row of an open one, and with the controls down only showed them.
    #[test]
    fn the_remotes_play_pause_only_pauses_and_plays() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        assert!(!tv.state().paused);
        // The controls are down.
        tv.session.tap_hidden = true;
        tv.press(&[]);
        assert!(!tv.session.visible);
        tv.press(&[crate::MEDIA_PLAY]);
        tv.until("paused", |t| t.state().paused);
        // A button is lit, the first that opens a panel.
        tv.press(&[Key::ArrowDown]);
        assert_eq!(tv.session.remote.orb, Some(1));
        tv.press(&[crate::MEDIA_PLAY]);
        tv.until("playing", |t| !t.state().paused);
        assert!(tv.session.menu.is_none());
        // Its panel is open, on the episode playing.
        tv.press(&[Key::Enter]);
        assert_eq!(tv.session.menu, Some(Menu::Episodes));
        tv.press(&[]);
        assert!(tv.press(&[crate::MEDIA_PLAY]).is_none());
        tv.until("paused under the panel", |t| t.state().paused);
        assert_eq!(tv.session.menu, Some(Menu::Episodes));
    }

    /// The row under the bar has the next episode, in front of its panels.
    #[test]
    fn a_television_goes_on_to_the_next_episode_when_asked() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        tv.session.last_input = Instant::now();
        tv.press(&[]);
        assert!(tv.session.visible);
        tv.press(&[Key::ArrowDown]);
        assert!(tv.press(&[Key::ArrowLeft]).is_none());
        let on = tv.session.remote.orb.map(|i| tv.session.remote.orbs[i].0);
        assert_eq!(on, Some(tv::Orb::Next(NextKind::Episode)));
        let asked = tv.press(&[Key::Enter]);
        assert!(matches!(asked, Some(PlayerAction::PlayEpisode(e)) if e.video_id == "e3"));
        assert!(tv.session.menu.is_none());
        // The last one has none after it.
        tv.session.lineup.episodes.mark_current("e3");
        tv.session.next_episode = None;
        (tv.session.busy, tv.session.last_input) = (None, Instant::now());
        tv.press(&[]);
        let panels = |o: &(tv::Orb, egui::Rect)| matches!(o.0, tv::Orb::Panel(_));
        assert!(tv.session.remote.orbs.iter().all(panels));
    }

    /// Left and Right hold the film and lay its frames out; OK goes on from the one chosen, Back
    /// from where the film was.
    #[test]
    fn a_frame_is_chosen_and_the_film_goes_on_from_it() {
        crate::init_test_backend();
        use super::*;
        // Its key pictures are ten seconds apart.
        let mut tv = Sofa::new(41.);
        let playing = |t: &Sofa| !t.state().paused && !t.state().buffering;
        tv.until("it plays", playing);
        tv.press(&[Key::ArrowRight]);
        tv.press(&[Key::ArrowRight]);
        let scrub = tv.session.remote.scrub.expect("the frames are out");
        assert!(scrub.cell.is_some() && scrub.target == 60., "{scrub:?}");
        tv.until("the film is held", |t| t.state().paused);
        tv.until("the frame is there", |t| t.session.frames.shows_middle());
        // However long that takes, the choice is the viewer's.
        assert!(tv.session.remote.scrub.is_some() && tv.session.visible);
        assert!(tv.press(&[Key::Enter]).is_none());
        assert!(tv.session.frames.landing() && !tv.session.visible);
        tv.until("it plays on from there", |t| {
            playing(t) && t.state().position_secs >= 60. && !t.session.frames.on_screen()
        });
        assert!(tv.state().position_secs < 65.);
        // Back leaves the film where it was, not the player.
        let at = tv.state().position_secs;
        tv.press(&[Key::ArrowLeft]);
        tv.press(&[Key::ArrowLeft]);
        tv.until("the film is held", |t| t.state().paused);
        assert!(tv.press(&[Key::Escape]).is_none());
        tv.until("it plays on", playing);
        assert!((at..at + 5.).contains(&tv.state().position_secs));
        assert!(tv.session.remote.scrub.is_none() && !tv.session.visible);
        // One press lands by itself.
        tv.press(&[Key::ArrowRight]);
        tv.until("it hops", |t| playing(t) && t.state().position_secs >= 70.);
    }

    /// What the dark room tells has the film wait at its first picture, and may send it elsewhere.
    #[test]
    fn a_held_film_stands_until_it_begins() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(41.);
        let ctx = tv.ctx.clone();
        tv.session.hold();
        tv.until("it stands", |t| {
            t.state().paused && t.session.stands(&ctx).is_some()
        });
        // Nothing of it was seen: nothing is noted, and no controls come up for a pause.
        tv.session.last_save = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        tv.press(&[]);
        assert!(tv.session.reported.is_none() && !tv.session.was_paused);
        tv.session.go_to(60.);
        // (A quick computer may be there before this line is.)
        let stands = tv.session.stands(&ctx).is_some();
        let is_there = (tv.state().position_secs - 60.).abs() < 0.1;
        assert!(!stands || is_there, "it is on its way");
        tv.until("it stands there", |t| t.session.stands(&ctx).is_some());
        assert!(tv.state().paused && (tv.state().position_secs - 60.).abs() < 0.1);
        tv.session.begin();
        tv.until("it plays", |t| {
            !t.state().paused && t.state().position_secs > 60.2
        });
        assert!(!tv.session.held());
    }

    #[test]
    fn a_film_leaves_a_picture_where_it_is_paused() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(41.);
        let film = veylo_base::json!({"id": "tt-moment", "type": "series", "video_id": "e2"});
        let film = Arc::new(Media::from_json(&film, "x").unwrap());
        tv.session.source = Some((film.clone(), "e2".into()));
        tv.until("it plays", |t| t.state().position_secs > 45.);
        let _ = tv.session.handle.as_ref().unwrap().send(Cmd::Pause);
        let left = || backend::trail_of(&film).filter(|t| !t.prints.is_empty());
        tv.until("its picture is there", |_| left().is_some());
        let trail = left().unwrap();
        // The last of its key pictures, which are ten seconds apart.
        assert_eq!((trail.video.as_str(), trail.prints[0].at), ("e2", 40_000));
        assert!((45_000..50_000).contains(&trail.at) && !trail.asleep);
        let shown = Media {
            position_ms: trail.at,
            ..(*film).clone()
        };
        let file = backend::trail_file(&backend::trail_frame(&shown).unwrap()).unwrap();
        assert!(std::fs::read(&file).unwrap().starts_with(&[0xff, 0xd8]));
        backend::trail_forget(&film);
        assert!(!file.exists() && backend::trail_frame(&shown).is_none());
    }

    /// Regression: an LG remote's pointer left on the seek bar kept the controls up for good,
    /// with the remote still on the button used last.
    #[test]
    fn a_resting_pointer_lets_the_controls_go() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        let mut raw = input(&[]);
        let bar = egui::pos2(900., 587.);
        raw.events.push(egui::Event::PointerMoved(bar));
        tv.frame(raw);
        tv.press(&[]);
        assert!(tv.session.visible, "its move shows them");
        tv.session.last_input = Instant::now().checked_sub(tv::IDLE).unwrap();
        tv.press(&[]);
        assert!(!tv.session.visible, "at rest it does not hold them");
    }

    /// Regression: the hand's tremble brought the controls back after every Back, which then
    /// only put them away again: leaving took six presses.
    #[test]
    fn two_backs_leave_with_a_pointer_in_the_hand() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        let trembles = |tv: &mut Sofa, x: f32| {
            let mut raw = input(&[]);
            raw.events
                .push(egui::Event::PointerMoved(egui::pos2(x, 300.)));
            tv.frame(raw);
        };
        trembles(&mut tv, 600.);
        assert!(tv.session.visible);
        assert!(tv.press(&[Key::Escape]).is_none());
        trembles(&mut tv, 660.);
        assert!(!tv.session.visible);
        let left = tv.press(&[Key::Escape]);
        assert!(matches!(left, Some(PlayerAction::Close)));
    }

    /// Regression: with auto next off, OK at the end of an episode started it over, though the
    /// Up Next card offered the next one; and the card could not be put away.
    #[test]
    fn at_the_end_ok_goes_on_to_the_next_episode() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(177.);
        tv.until("the end", |t| t.state().ended);
        let Some(PlayerAction::PlayEpisode(next)) = tv.press(&[Key::Enter]) else {
            panic!("OK plays the next episode");
        };
        assert_eq!(next.video_id, "e3");

        drop(tv);
        let mut tv = Sofa::new(170.);
        tv.session.tap_hidden = true;
        tv.press(&[]);
        assert!(tv.session.up_next.is_some());
        // Back puts the card away and stays in the player; the next Back leaves.
        assert!(tv.press(&[Key::Escape]).is_none());
        assert!(tv.session.up_next.is_none() && tv.session.up_next_dismissed);
        tv.press(&[]);
        assert!(tv.session.up_next.is_none());
        let left = tv.press(&[Key::Escape]);
        assert!(matches!(left, Some(PlayerAction::Close)));
    }

    /// Regression: a file that ended without one picture left Retry and Close out of the remote's
    /// reach, and a press towards the controls behind them lost it for good.
    #[test]
    fn the_remote_stays_on_retry_and_close() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(177.);
        tv.until("the end", |t| t.state().ended);
        // As if no picture had come.
        tv.presenter = VideoPresenter::new_unavailable();
        tv.session.presenter = tv.presenter.clone();
        tv.session.fallback = None;
        tv.session.seen = false;
        tv.press(&[]);
        let lit = tv.ctx.memory(|m| m.focused());
        assert!(lit.is_some());
        for key in [Key::ArrowLeft, Key::ArrowUp] {
            assert!(tv.press(&[key]).is_none());
            assert_eq!(tv.ctx.memory(|m| m.focused()), lit);
        }
        for key in [Key::ArrowDown, Key::ArrowRight, Key::ArrowDown] {
            assert!(tv.press(&[key]).is_none());
        }
        let left = tv.press(&[Key::Enter]);
        assert!(matches!(left, Some(PlayerAction::Close)));
    }

    /// Regression: a panel never followed the remote. The lit row walked off its bottom, a long
    /// series opened at its first episode, and one panel opened where another was left.
    #[test]
    fn a_panel_keeps_the_lit_row_in_view() {
        use super::*;
        let ctx = context();
        let hud = Hud::new(1280., false, true, LAMP);
        let rows = |n: usize, on: usize| -> Vec<MenuRow> {
            (0..n)
                .map(|i| {
                    let act = Act::Episode(i);
                    MenuRow::pick(format!("Episode {i}"), Some("Line".into()), i == on, act)
                })
                .collect()
        };
        let (mut keyboard, mut focus_row) = (false, false);
        let row =
            |i: usize| egui::Id::unique("veylo-hud-menu").with(("row", ("episode", i as u64)));
        // The rows wholly inside what the panel shows of them.
        let whole = std::cell::RefCell::new(vec![]);
        let mut show = |title: &str, rows: &[MenuRow], open: bool, keys: &[Key]| {
            focus_row |= open;
            let _ = crate::run_headless(&ctx, input(keys), |ui| {
                // The controls the panel lies over.
                for i in 0..12 {
                    let at = egui::pos2(720. + 40. * i as f32, 60. * i as f32);
                    let r = egui::Rect::from_min_size(at, egui::Vec2::splat(30.));
                    ui.interact(r, egui::Id::unique(("orb", i)), egui::Sense::click());
                }
                sheet(
                    ui.ctx(),
                    &hud,
                    title,
                    rows,
                    egui::pos2(1200., 700.),
                    500.,
                    600.,
                    egui::Rect::NOTHING,
                    &mut keyboard,
                    &mut focus_row,
                );
                let drawn = |i: &usize| ui.ctx().read_response(row(*i));
                let shown = |r: egui::Response| r.rect.is_positive() && r.interact_rect == r.rect;
                *whole.borrow_mut() = (0..30).filter(|i| drawn(i).is_some_and(shown)).collect();
            });
        };
        let in_view = |i: usize| {
            let whole = whole.borrow();
            assert!(whole.contains(&i), "{i} is not among {whole:?}");
        };
        let lit = |i: usize| {
            assert_eq!(ctx.memory(|m| m.focused()), Some(row(i)));
            in_view(i);
        };
        let _ = crate::run_headless(&ctx, input(&[]), |_| {});
        let series = rows(30, 25);
        show("Episodes", &series, true, &[]);
        show("Episodes", &series, false, &[]);
        lit(25);
        // Every press, to both ends, also several in one frame.
        for (key, last, step) in [(Key::ArrowDown, 29, 1), (Key::ArrowUp, 0, -1)] {
            let mut at: usize = if step > 0 { 25 } else { 29 };
            while at != last {
                at = at.checked_add_signed(step).unwrap();
                show("Episodes", &series, false, &[key]);
                show("Episodes", &series, false, &[]);
                lit(at);
            }
        }
        // A press on every frame, as a held key gives on a slow television: the controls beside
        // the panel never take the light.
        for i in 1..12 {
            show("Episodes", &series, false, &[Key::ArrowDown]);
            assert_eq!(ctx.memory(|m| m.focused()), Some(row(i)));
        }
        for _ in 0..11 {
            show("Episodes", &series, false, &[Key::ArrowUp]);
        }
        show("Episodes", &series, false, &[]);
        lit(0);
        show("Episodes", &series, false, &[Key::ArrowDown; 12]);
        show("Episodes", &series, false, &[]);
        lit(12);
        // Closed and opened by a pointer: at the chosen row, with nothing lit.
        let _ = crate::run_headless(&ctx, input(&[]), |_| {});
        let _ = crate::run_headless(&ctx, input(&[]), |_| {});
        ctx.memory_mut(|m| m.stop_text_input());
        show("Episodes", &series, false, &[]);
        show("Episodes", &series, false, &[]);
        in_view(25);
        // Another panel has a place of its own.
        show("Audio", &rows(20, 40), false, &[]);
        show("Audio", &rows(20, 40), false, &[]);
        in_view(0);
    }
    #[test]
    fn up_next_never_shows_more_than_is_left() {
        use super::up_next_shown;
        assert_eq!(up_next_shown(25., 1200., 1300.), 25);
        assert_eq!(up_next_shown(24., 1288., 1300.), 12);
        assert_eq!(up_next_shown(3.2, 1300., 1300.), 4);
        assert_eq!(up_next_shown(-1., 0., f64::NAN), 0);
    }

    /// One test at a time plays: which session is the newest is told for the whole program.
    fn one_session() -> std::sync::MutexGuard<'static, ()> {
        ON_SCREEN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An open that was cancelled can still finish while another film plays: it must not reset
    /// the presenter, nor take the newest session's place.
    #[test]
    fn a_late_cancelled_open_leaves_the_playing_film_alone() {
        crate::init_test_backend();
        use super::*;
        let _one = one_session();
        crate::init_test_backend();
        let presenter = VideoPresenter::new_unavailable();
        // A silent clip: no test may be heard.
        let clip = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/colour-bars.mp4");
        let open = |cancel: CancelToken| {
            Session::open(
                Link::to(clip),
                "Bars".into(),
                None,
                0.,
                false,
                &presenter,
                egui::Context::default(),
                cancel,
            )
        };
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < until, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut playing = open(CancelToken::new()).unwrap();
        assert!(playing.id == 0 && presenter.counters().coalesced == 0);
        playing.activate().unwrap();
        playing.go(&egui::Context::default());
        wait("the film's pictures arrive", &|| {
            presenter.counters().coalesced > 3
        });
        let newest = SESSION.load(Relaxed);
        // Cancelled in time: no decoder (which could take the film's window) is opened.
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(open(cancelled).is_err());
        // Cancelled too late: it opened, and goes.
        let late = open(CancelToken::new()).unwrap();
        assert_eq!(SESSION.load(Relaxed), newest);
        let shown = presenter.counters().coalesced;
        drop(late);
        std::thread::sleep(Duration::from_millis(400));
        assert!(presenter.counters().coalesced >= shown, "nothing was reset");
        assert_eq!(SESSION.load(Relaxed), newest);
        // The film's own end still resets.
        drop(playing);
        assert_eq!(presenter.counters().coalesced, 0);
    }

    /// A playing session of the silent clip, of `source`'s title, with an episode after it.
    fn playing(source: Option<(super::Arc<super::Media>, String)>) -> super::Session {
        use super::*;
        crate::init_test_backend();
        let presenter = VideoPresenter::new_unavailable();
        let mut session = Session::open(
            Link::to(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/colour-bars.mp4"
            )),
            "Bars".into(),
            source,
            0.,
            false,
            &presenter,
            egui::Context::default(),
            CancelToken::new(),
        )
        .unwrap();
        session.activate().unwrap();
        session.go(&egui::Context::default());
        session.auto_next = true;
        let episode = |number: i64| backend::Episode {
            id: format!("e{number}"),
            season: 1,
            number,
            title: String::new(),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: String::new(),
        };
        session.set_lineup(Lineup {
            episodes: EpisodeChoices::new(&[episode(1), episode(2)], "e1"),
            ..Lineup::default()
        });
        session
    }
    fn until(session: &super::Session, what: &str, done: impl Fn(&super::EngineState) -> bool) {
        let until = super::Instant::now() + super::Duration::from_secs(20);
        while !done(&session.handle.as_ref().unwrap().state_arc()) {
            assert!(super::Instant::now() < until, "{what}");
            std::thread::sleep(super::Duration::from_millis(5));
        }
    }
    /// Draws the player until its picture shows, moves to the end (`paused` or playing) and
    /// draws on a while: what the player asked the app for.
    fn drawn_past_the_end(
        session: &mut super::Session,
        paused: bool,
    ) -> Option<super::PlayerAction> {
        use super::*;
        let ctx = egui::Context::default();
        crate::app::setup_fonts_for_tests(&ctx);
        let presenter = session.presenter.clone();
        let started = Instant::now();
        let (mut moved, mut after) = (false, 0);
        while after < 10 {
            assert!(started.elapsed() < Duration::from_secs(20), "no end");
            let mut asked = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 800.),
                )),
                ..Default::default()
            };
            crate::run_headless(&ctx, input, |ui| {
                asked = asked.take().or(session.show(ui, &presenter, true));
            });
            if asked.is_some() {
                return asked;
            }
            let h = session.handle.as_ref().unwrap();
            if session.seen && !std::mem::replace(&mut moved, session.seen) {
                if paused {
                    h.send(Cmd::Pause).unwrap();
                }
                h.send(Cmd::SeekAbsolute(h.state_arc().duration_secs))
                    .unwrap();
            }
            if h.state_arc().ended {
                after += 1;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    /// Regression: the timer was cleared on the frame the film ended, and Up Next played the
    /// next episode all the same.
    #[test]
    fn the_end_of_video_sleep_timer_stops_the_next_episode() {
        crate::init_test_backend();
        use super::*;
        let _one = one_session();
        let mut session = playing(None);
        assert!(matches!(
            drawn_past_the_end(&mut session, false),
            Some(PlayerAction::PlayEpisode(_))
        ));
        let mut session = playing(None);
        session.sleep = Some(SleepTimer::EndOfVideo);
        assert!(drawn_past_the_end(&mut session, false).is_none());
        assert!(session.sleep.is_none(), "the timer is spent");
    }

    /// Regression: dragging the bar of a paused film to its end opened the next episode.
    #[test]
    fn a_paused_film_moved_to_its_end_stays() {
        crate::init_test_backend();
        let _one = one_session();
        let mut session = playing(None);
        assert!(drawn_past_the_end(&mut session, true).is_none());
        assert!(session.up_next.is_some(), "the card is offered");
    }

    /// Regression: the next episode began without the sleep timer, at full volume, and with
    /// the player thinking it was in a window.
    #[test]
    fn the_next_session_keeps_what_the_viewer_set() {
        crate::init_test_backend();
        use super::*;
        let _one = one_session();
        let series = |id: &str| {
            let v = veylo_base::json!({"id": id, "type": "series", "name": "Bars"});
            Arc::new(Media::from_json(&v, "https://catalog.invalid").unwrap())
        };
        let mut old = playing(Some((series("tt1"), "tt1:1:1".into())));
        let timer = SleepTimer::Until(Instant::now() + Duration::from_secs(900), 15);
        old.sleep = Some(timer);
        old.fullscreen = true;
        old.fit = FitMode::Fill;
        let night = AudioDspSettings {
            night_mode: true,
            ..Default::default()
        };
        let h = old.handle.as_ref().unwrap();
        for cmd in [
            Cmd::SetVolume(0.25),
            Cmd::SetMuted(true),
            Cmd::SetSpeed(1.5),
            Cmd::SetAudioDsp(night),
            Cmd::SetAudioDelay(0.2),
        ] {
            h.send(cmd).unwrap();
        }
        until(&old, "set", |s| s.audio_delay_secs == 0.2);
        let mut next = playing(Some((series("tt1"), "tt1:1:2".into())));
        next.carry_over(&old);
        assert_eq!(next.sleep, Some(timer));
        assert!(next.fullscreen && next.fit == FitMode::Fill);
        until(&next, "carried", |s| {
            s.volume == 0.25 && s.muted && s.speed == 1.5 && s.audio_dsp == night
        });
        // The delay was for that one file.
        assert_eq!(
            next.handle.as_ref().unwrap().state_arc().audio_delay_secs,
            0.
        );
        // Another title: the room stays as it is, what was set for the title does not.
        let mut other = playing(Some((series("tt2"), "tt2:1:1".into())));
        other.carry_over(&old);
        assert_eq!(other.sleep, Some(timer));
        assert!(other.fullscreen && other.fit == FitMode::Fit);
        until(&other, "carried", |s| s.volume == 0.25 && s.muted);
        let s = other.handle.as_ref().unwrap().state_arc();
        assert!(s.speed == 1. && s.audio_dsp != night);
    }

    /// Regression: a player left paused wrote its place every few seconds, each time as the
    /// newest, so it undid what was watched on another device meanwhile. Closing it did too.
    #[test]
    fn a_player_left_paused_does_not_undo_progress_made_elsewhere() {
        crate::init_test_backend();
        use super::*;
        let _one = one_session();
        let v = veylo_base::json!({"id": "tt-paused", "type": "movie", "name": "Bars"});
        let film = Arc::new(Media::from_json(&v, "https://catalog.invalid").unwrap());
        let mut here = playing(Some((film.clone(), film.id.clone())));
        until(&here, "it opens", |s| s.loaded && s.duration_secs > 0.);
        let h = here.handle.as_ref().unwrap();
        h.send(Cmd::Pause).unwrap();
        h.send(Cmd::SeekAbsolute(60.)).unwrap();
        until(&here, "at 60 s", |s| {
            s.paused && (s.position_secs - 60.).abs() < 1. && !s.buffering
        });
        let rt = backend::runtime().unwrap();
        let stored = || rt.block_on(async { backend::video_place(&film, &film.id).await.at });
        here.save(false, true);
        assert!((59_000..=61_000).contains(&stored()));
        // Watched on, on another device.
        let elsewhere = |at: i64| {
            let progress = backend::Progress {
                position_ms: at,
                duration_ms: 180_000,
                ..Default::default()
            };
            backend::record_progress(&film, Some(film.id.clone()), progress, false, false);
        };
        elsewhere(120_000);
        here.save(false, false);
        assert_eq!(stored(), 120_000, "the regular report");
        drop(here);
        assert_eq!(stored(), 120_000, "closing it");
        // Played on or moved, it does report.
        assert!(!nothing_new(60., 60.5, 0.5, false));
        assert!(!nothing_new(60., 75., 0., true));
        assert!(nothing_new(60., 60.3, 0.3, true));
        assert!(nothing_new(180., 180., 0., false), "left at its end");
    }

    #[test]
    fn a_video_left_at_its_end_starts_over() {
        use super::start_position;
        let hour = 3_600_000;
        assert_eq!(start_position(hour, hour, true), 0.);
        assert_eq!(start_position(hour, hour, false), 0.);
        assert_eq!(start_position(hour / 100 * 96, hour, false), 0.);
        // Left in the credits: watched, so it starts over; not watched, it goes on.
        assert_eq!(start_position(hour / 10 * 9, hour, true), 0.);
        assert_eq!(start_position(hour / 10 * 9, hour, false), 3240.);
        // A film left at four fifths of it is not over.
        assert_eq!(start_position(hour / 100 * 82, hour, false), 2952.);
        // No known length (or nothing saved).
        assert_eq!(start_position(90_000, 0, false), 90.);
        assert_eq!(start_position(-5, 0, true), 0.);
    }

    #[test]
    fn clock_formats_short_and_long_runtimes() {
        assert_eq!(super::clock(75., false), "1:15");
        assert_eq!(super::clock(3725., true), "1:02:05");
        assert_eq!(super::clock(f64::NAN, true), "0:00:00");
    }

    #[test]
    fn paused_time_and_seeks_are_not_watched_time() {
        for n in [0., 9., 10., 20., 3600., f64::NAN] {
            assert_eq!(super::played_delta(10., n, 0.5), 0.);
        }
        assert_eq!(super::played_delta(10., 10.5, 0.5), 0.5);
        // While the window is hidden it is looked at once a second, or less often.
        assert_eq!(super::played_delta(10., 13., 3.), 3.);
        assert_eq!(super::played_delta(10., 14.5, 3.), 0.);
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

    /// Regression: "Film.srt" beside a film whose sound does not say its language was never shown,
    /// and there was no button to choose it with.
    #[test]
    fn a_file_beside_a_film_is_there_to_be_read() {
        use super::{beside_too, playback::config::SubtitlePlan as Plan};
        assert_eq!(beside_too(Plan::Nothing, true), Plan::Download);
        assert_eq!(beside_too(Plan::Off, true), Plan::Download);
        assert_eq!(beside_too(Plan::Nothing, false), Plan::Nothing);
        for plan in [Plan::Embedded(3), Plan::DownloadForced, Plan::Download] {
            assert_eq!(beside_too(plan, true), plan);
        }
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
        let hud = egui::Id::unique("hud");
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
        let auto_skip = |on, entered: &mut Vec<_>, skip| auto_skip(on, entered, skip, 1600.);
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

    /// Regression: an episode Up Next played by itself that failed to open (no source yet)
    /// was asked for again as soon as the player was free, and again after every failure.
    #[test]
    fn up_next_that_failed_to_open_waits_for_the_viewer() {
        let mut gate = super::NextGate::default();
        // A source switch that fails leaves Up Next as it was.
        gate.failed();
        assert!(gate.auto(true));
        gate.fired();
        gate.failed();
        assert!(!gate.auto(true));
        assert!(!gate.auto(false));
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
        assert_eq!(up_next_left(10., 0.5, true, true, true), 0.);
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

    /// Regression: an anime's next episode was never made ready.
    #[test]
    fn the_next_episode_of_an_anime_is_warmed_too() {
        crate::init_test_backend();
        let next = super::EpisodeChoice {
            video_id: "a:1:2".into(),
            season: 1,
            number: 2,
            tag: "S1 E2".into(),
            title: String::new(),
        };
        for (kind, warmed) in [("anime", true), ("series", true), ("movie", false)] {
            let v = veylo_base::json!({"id": "a", "type": kind, "name": "A"});
            let media = crate::backend::Media::from_json(&v, "https://catalog.invalid").unwrap();
            let mut done = None;
            let source = (super::Arc::new(media), "a:1:1".to_owned());
            super::prewarm_episode(&mut done, Some(&source), &next);
            assert_eq!(done.is_some(), warmed, "{kind}");
        }
    }

    /// Regression: a long message ran off both edges of a phone held upright.
    #[test]
    fn a_long_message_stays_on_a_narrow_screen() {
        let ctx = egui::Context::default();
        crate::app::setup_fonts_for_tests(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360., 740.));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut pills = vec![];
        crate::run_headless(&ctx, input, |ui| {
            let hud = super::Hud::new(360., true, false, super::LAMP);
            let long = "No playable source found. Try again in a moment, or choose one in Sources.";
            pills = ["Fit", long]
                .map(|t| super::note(ui.painter(), egui::pos2(180., 112.), t, &hud))
                .to_vec();
        });
        let (short, long) = (pills[0], pills[1]);
        assert!(long.left() >= 11. && long.right() <= 349., "{long:?}");
        assert!(long.height() > short.height() * 1.4);
        assert!((short.center().y - 112.).abs() < 1. && (short.top() - long.top()).abs() < 0.5);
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
            "SSD ring cache (256 MiB)",
            "Parallel HTTP boost",
        ] {
            let _ = row(&rows, label);
        }
        // (Windows and macOS see to the screen's colours themselves.)
        assert_eq!(
            rows.iter().any(|r| r.label == "Output gamut"),
            !crate::playback::config::SYSTEM_MANAGES_COLOURS
        );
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
    fn a_dolby_track_says_what_it_takes_to_stay_surround() {
        use super::{dolby_note, EngineState};
        use veylo_player::AudioCodec;
        let mut s = EngineState::default();
        assert_eq!(dolby_note(&s), None);
        s.audio_tracks.push(audio_track(1, "eng"));
        s.audio_tracks[0].codec = AudioCodec::Eac3;
        s.audio_tracks[0].channels = 6;
        assert_eq!(dolby_note(&s), None, "not the one that plays");
        s.selected_audio_id = Some(1);
        (s.volume, s.speed) = (1., 1.);
        assert!(dolby_note(&s).unwrap().starts_with("Dolby surround is on"));
        for change in [
            |s: &mut EngineState| s.audio_dsp.spatial_audio = true,
            |s: &mut EngineState| s.volume = 0.9,
            |s: &mut EngineState| s.speed = 1.25,
            |s: &mut EngineState| s.muted = true,
        ] {
            let mut s = s.clone();
            change(&mut s);
            assert!(dolby_note(&s).unwrap().starts_with("In stereo now"));
        }
        s.audio_tracks[0].channels = 2;
        assert_eq!(dolby_note(&s), None);
        s.audio_tracks[0].channels = 6;
        s.audio_tracks[0].codec = AudioCodec::Unknown("A_DTS".into());
        assert_eq!(dolby_note(&s), None, "stereo whatever is chosen");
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
        assert!(subtitle_rows(&s, None, None).is_empty());
        s.subtitle_tracks = vec![subtitle_track(3, "eng"), subtitle_track(4, "ita")];
        s.subtitle_enabled = true;
        s.selected_subtitle_id = Some(4);
        s.subtitle_delay_secs = -0.1;
        let rows = subtitle_rows(&s, None, None);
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
        assert!(picks(&subtitle_rows(&s, None, None))[0].1);
        // A file beside the film is offered with nothing else too.
        let beside = subtitle_rows(&EngineState::default(), Some(true), None);
        assert_eq!(picks(&beside)[1].2, Act::SubBeside);
        assert!(picks(&beside)[1].1);

        let view = OnlineView {
            status: Some("Searching…".into()),
            results: vec![
                (0, "English · Release".into(), false),
                (5, "Italiano".into(), true),
            ],
            languages: vec!["en".into(), "it".into()],
            language: Some("en".into()),
        };
        let rows = subtitle_rows(&EngineState::default(), None, Some(&view));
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
            let _ = crate::run_headless(&ctx, input(), |_| {});
            let _ = crate::run_headless(&ctx, input(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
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
            let _ = crate::run_headless(&ctx, input(), |_| {});
            let _ = crate::run_headless(&ctx, input(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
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
        let _ = crate::run_headless(&ctx, tablet_input(), |_| {});
        let _ = crate::run_headless(&ctx, tablet_input(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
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
        assert_eq!(draw_path_word(DrawPath::MetalTexture, true, 0), "texture");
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

    /// The title's metadata went with every ten-second report; only the first and the last
    /// carry it now.
    #[test]
    fn only_the_first_and_last_progress_report_carry_the_metadata() {
        use super::with_meta;
        assert!(with_meta(false, false), "the first");
        assert!(!with_meta(true, false), "the ones between");
        assert!(with_meta(true, true), "the last");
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

    #[test]
    fn what_was_never_offered_is_offered_by_the_source_in_its_place() {
        use super::*;
        let old = Lineup {
            resumed_from: Some(2400.),
            slept: true,
            ..Default::default()
        };
        let again = lineup_again(&old, false, true);
        assert_eq!(
            (again.resumed_from, again.slept, again.held),
            (Some(2400.), true, true)
        );
        let again = lineup_again(&old, true, false);
        assert_eq!(
            (again.resumed_from, again.slept, again.held),
            (None, false, false)
        );
    }

    /// Regression: with the picture on a layer of its own a line came and went up to half a second
    /// late, for nothing woke the interface that paints it.
    #[test]
    fn another_line_wakes_the_interface() {
        let mut wake = super::CaptionWake::default();
        let mut s = super::EngineState::default();
        wake.changed(&s);
        assert!(!wake.changed(&s));
        s.position_secs = 1.;
        assert!(!wake.changed(&s), "only the captions count");
        s.subtitle_text = Some("Hello".into());
        assert!(wake.changed(&s) && !wake.changed(&s));
        s.subtitle_bitmap_id = 3;
        assert!(wake.changed(&s));
        s.subtitle_text = None;
        assert!(wake.changed(&s));
    }

    /// Regression: a film from the disk never had "room on the line" for a picture over the bar,
    /// and on a line that just carries a film the pictures nobody asked for kept its reserve low.
    #[test]
    fn pictures_take_the_line_only_where_there_is_more_than_the_film_needs() {
        use super::*;
        let mut s = EngineState {
            loaded: true,
            duration_secs: 3700.,
            position_secs: 100.,
            buffered_ahead_secs: 0.16,
            ..Default::default()
        };
        assert!(spares(&s) && spares_much(&s), "it is a file");
        let mut line = |secs: f64, times: f64, ahead: u64| {
            s.buffered_ahead_secs = secs;
            s.http_stats = Some(veylo_player::io::HttpStats {
                remaining_bytes: 3600 * 1_000_000,
                line_bps: (times * 1e6) as u64,
                ram_capacity_bytes: 64 << 20,
                prefetch_ahead_bytes: ahead,
                ..Default::default()
            });
            (spares(&s), spares_much(&s))
        };
        assert_eq!(line(3., 5., 0), (false, false));
        assert_eq!(
            line(8., 1.15, 4 << 20),
            (true, false),
            "the reserve grows first"
        );
        assert_eq!(line(8., 2.1, 4 << 20), (true, true));
        assert_eq!(line(8., 1.15, 40 << 20), (true, true), "until it is full");
        s.paused = true;
        assert!(spares(&s) && spares_much(&s));
    }

    /// Regression: downloads and the next episode took the line from a film that had little ahead.
    #[test]
    fn a_film_has_the_line_until_it_has_plenty() {
        use super::*;
        let mut s = EngineState {
            loaded: true,
            duration_secs: 7200.,
            position_secs: 100.,
            http_stats: Some(Default::default()),
            ..Default::default()
        };
        let mut now = false;
        let mut at = |ahead: f64, s: &mut EngineState| {
            s.buffered_ahead_secs = ahead;
            now = needs_line(s, now);
            now
        };
        assert!(at(5., &mut s));
        assert!(at(40., &mut s), "until there is plenty");
        assert!(!at(70., &mut s) && !at(30., &mut s) && at(15., &mut s));
        // All there is of it is here.
        s.position_secs = 7190.;
        assert!(!at(10., &mut s));
        s.position_secs = 100.;
        // One from the disk, or that ended, needs none.
        s.ended = true;
        assert!(!at(5., &mut s));
        (s.ended, s.http_stats) = (false, None);
        assert!(!at(5., &mut s));
    }

    /// Regression: with the picture on "Fill" the lines of a disc lay below the edge of a phone.
    #[test]
    fn picture_subtitles_stay_on_the_screen() {
        use super::*;
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2400., 1080.));
        let canvas = egui::vec2(1920., 1080.);
        let line = egui::Rect::from_min_max(egui::pos2(600., 950.), egui::pos2(1320., 1030.));
        let place = |fit, lift| place_picture(rect, canvas, line, 1., fit, lift);
        for fit in [FitMode::Fit, FitMode::Fill, FitMode::Stretch] {
            let at = place(fit, 0.);
            assert!(at.bottom() <= 1080. && at.width() > 0., "{fit:?}: {at:?}");
            assert!(place(fit, 200.).bottom() <= 880.);
        }
        let fit = place(FitMode::Fit, 0.);
        assert_eq!(
            (fit.top(), fit.center().x),
            (950., 1200.),
            "nothing moves without need"
        );
        // A sign at the top edge is not cut either.
        let sign = egui::Rect::from_min_max(egui::pos2(0., 0.), egui::pos2(400., 60.));
        let at = place_picture(rect, canvas, sign, 1., FitMode::Fill, 0.);
        assert!(at.top() >= 0. && at.left() >= 0.);
        // A DVD's canvas is as wide as its picture, whose pixels are wider than high.
        let wide = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920., 1080.));
        let all = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720., 560.));
        let dvd = egui::vec2(720., 576.);
        let at = place_picture(wide, dvd, all, 64. / 45., FitMode::Fit, 0.);
        assert!((at.width() - 1920.).abs() < 1., "{at:?}");
    }

    /// Regression: one time from the databases hid all the chapters of the file; a chapter called
    /// "Opening" was skipped in a film too, however long it was.
    #[test]
    fn chapters_say_what_the_databases_do_not() {
        use super::*;
        let seg = |kind, start, end| Segment { kind, start, end };
        let kinds = |s: &[Segment]| s.iter().map(|s| s.kind).collect::<Vec<_>>();
        let ch = [
            chapter(60., "Intro Start"),
            chapter(150., "Intro End"),
            chapter(2400., "Credits"),
            chapter(2500., "Post-Credits Scene"),
        ];
        let named = chapter_segments(&ch, 2700.);
        assert_eq!(kinds(&named), [SegmentKind::Intro, SegmentKind::Credits]);
        assert_eq!((named[0].start, named[0].end), (60., 150.));
        let online = vec![seg(SegmentKind::Credits, 2410., 2490.)];
        let all = all_segments(online.clone(), named.clone(), false);
        assert_eq!(kinds(&all), [SegmentKind::Intro, SegmentKind::Credits]);
        assert_eq!(all[1].start, 2410., "of those both know the online one");
        assert_eq!(
            kinds(&all_segments(online, named, true)),
            [SegmentKind::Credits]
        );
        // The first chapter of a film is no intro, and nothing is skipped to the end.
        let film = [chapter(0., "Opening Credits"), chapter(360., "The heist")];
        assert!(chapter_segments(&film, 7200.).is_empty());
        let last = Some(seg(SegmentKind::Intro, 2500., 2690.));
        assert!(auto_skip(true, &mut vec![], last, 2700.).is_none());
        // Undone once, it plays, also where another source puts it a little elsewhere.
        let mut entered = vec![];
        let intro = |start| Some(seg(SegmentKind::Intro, start, start + 90.));
        assert!(auto_skip(true, &mut entered, intro(60.), 2700.).is_some());
        assert!(auto_skip(true, &mut entered, intro(62.5), 2700.).is_none());
    }

    /// Regression: the next episode began before the scene after the credits.
    #[test]
    fn up_next_waits_for_the_scene_after_the_credits() {
        use super::*;
        let credits = |start, end| {
            [Segment {
                kind: SegmentKind::Credits,
                start,
                end,
            }]
        };
        assert!(!up_next_due(&credits(1310., 1400.), 1320., 1440.));
        assert!(up_next_due(&credits(1310., 1400.), 1401., 1440.));
        assert!(
            up_next_due(&credits(1310., 1430.), 1320., 1440.),
            "nothing comes after these"
        );
    }

    /// Regression: a row that came in above moved the light on to another one, and the row lost it
    /// for good when it went.
    #[test]
    fn the_light_of_a_panel_stays_on_its_row() {
        use super::*;
        let ctx = context();
        let hud = Hud::new(1280., false, true, LAMP);
        let online = |i: usize| MenuRow::option(format!("Release {i}"), false, Act::Online(i));
        let search = || MenuRow::option("Search".into(), false, Act::Search);
        let (mut keyboard, mut focus_row) = (false, true);
        let mut show = |rows: &[MenuRow], raw: egui::RawInput| {
            let mut acts = vec![];
            let _ = crate::run_headless(&ctx, raw, |ui| {
                let at = egui::pos2(1200., 700.);
                let (anchor, by, row) = (egui::Rect::NOTHING, &mut keyboard, &mut focus_row);
                acts = sheet(
                    ui.ctx(),
                    &hud,
                    "Subtitles",
                    rows,
                    at,
                    500.,
                    600.,
                    anchor,
                    by,
                    row,
                )
                .acts;
            });
            acts
        };
        let mut rows = vec![search(), online(0), online(1), online(2)];
        show(&rows, input(&[]));
        for _ in 0..3 {
            show(&rows, input(&[Key::ArrowDown]));
        }
        assert_eq!(show(&rows, input(&[Key::Enter])), [Act::Online(2)]);
        // The answer to that press comes with a line of its own above the results.
        rows.insert(1, MenuRow::note("Loading"));
        rows.insert(0, MenuRow::head("Track"));
        show(&rows, input(&[]));
        assert_eq!(show(&rows, input(&[Key::Enter])), [Act::Online(2)]);
        // Gone, its place is taken by the one before it.
        rows.pop();
        show(&rows, input(&[]));
        show(&rows, input(&[]));
        assert_eq!(show(&rows, input(&[Key::Enter])), [Act::Online(1)]);
        // OK held down is pressed once.
        let held = || {
            let mut raw = input(&[Key::Enter]);
            raw.events.pop();
            raw
        };
        assert_eq!(show(&rows, held()), [Act::Online(1)]);
        assert!(show(&rows, held()).is_empty() && show(&rows, held()).is_empty());
    }

    /// Regression: every row of a list was laid out for every picture, a thousand of them too.
    #[test]
    fn rows_out_of_sight_take_their_room_and_no_more() {
        use super::*;
        let ctx = context();
        let hud = Hud::new(1280., false, true, LAMP);
        let row = |i: usize| MenuRow::option(format!("Episode {i}"), i == 500, Act::Episode(i));
        let rows: Vec<MenuRow> = (0..1000).map(row).collect();
        let (mut keyboard, mut focus_row) = (false, true);
        let id = |i: u64| egui::Id::unique("veylo-hud-menu").with(("row", ("episode", i)));
        let mut drawn = vec![];
        for _ in 0..3 {
            let _ = crate::run_headless(&ctx, input(&[]), |ui| {
                let at = egui::pos2(1200., 700.);
                let (anchor, by, row) = (egui::Rect::NOTHING, &mut keyboard, &mut focus_row);
                sheet(
                    ui.ctx(),
                    &hud,
                    "Episodes",
                    &rows,
                    at,
                    500.,
                    600.,
                    anchor,
                    by,
                    row,
                );
                drawn = (0..1000)
                    .filter(|i| ui.ctx().read_response(id(*i)).is_some())
                    .collect();
            });
        }
        assert!(drawn.contains(&500) && drawn.len() < 40, "{}", drawn.len());
        assert_eq!(ctx.memory(|m| m.focused()), Some(id(500)));
    }

    /// Regression: a jump back and OK in one picture asked for a frame that was not laid out any
    /// more, and the app closed.
    #[test]
    fn two_presses_in_one_picture_are_taken_one_after_the_other() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(41.);
        tv.until("it plays", |t| !t.state().paused && !t.state().buffering);
        tv.press(&[Key::ArrowRight]);
        tv.press(&[Key::ArrowDown]);
        let scrub = tv.session.remote.scrub.expect("the frames are out");
        assert!(tv.press(&[Key::ArrowUp, Key::Enter]).is_none());
        assert!(tv.session.remote.scrub.is_none());
        let to = tv.session.pending_seek.expect("it goes there").0;
        assert!(
            (to - scrub.target).abs() < 10.1,
            "{to} for {}",
            scrub.target
        );
        // A place that is not there does nothing.
        tv.press(&[Key::ArrowRight]);
        let ctx = tv.ctx.clone();
        assert!(!tv.session.frames.land(&ctx, 100_000, true, 0));
    }

    /// Regression: Back on the quiet screen left the film; at the end of one a second OK started
    /// it over.
    #[test]
    fn back_wakes_the_quiet_screen_and_ok_at_the_end_only_shows_the_controls() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        let ago = |secs| {
            Instant::now()
                .checked_sub(Duration::from_secs(secs))
                .unwrap()
        };
        let _ = tv.session.handle.as_ref().unwrap().send(Cmd::Pause);
        tv.until("paused", |t| t.state().paused);
        tv.session.last_input = ago(60);
        tv.until("the quiet screen", |t| t.session.quiet.is_up());
        assert!(tv.press(&[Key::Escape]).is_none(), "it is not left");
        tv.until("the film is back", |t| !t.session.quiet.is_up());
        assert!(tv.session.visible);
        // Just before it would come Back puts the controls away, and the next one leaves: it does not
        // come in between, which took two presses more.
        tv.session.last_input = ago(13);
        assert!(tv.press(&[Key::Escape]).is_none());
        assert!(!tv.session.visible);
        let waited = Instant::now();
        tv.until("a while", |_| {
            waited.elapsed() > Duration::from_millis(1500)
        });
        assert!(!tv.session.quiet.is_up());
        assert!(tv.press(&[Key::Escape]).is_some(), "it is left");

        drop(tv);
        let mut tv = Sofa::new(177.);
        tv.until("the end", |t| t.state().ended);
        tv.session.up_next_dismissed = true;
        tv.session.tap_hidden = true;
        tv.press(&[]);
        assert!(!tv.session.visible);
        assert!(tv.press(&[Key::Enter]).is_none());
        assert!(tv.session.pending_seek.is_none(), "it does not begin again");
        tv.press(&[]);
        assert!(tv.session.visible);
    }

    /// Regression: Back while the next episode was being opened closed the film too.
    #[test]
    fn back_gives_up_only_what_is_being_opened() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        tv.until("it plays", |t| !t.state().paused);
        let next = tv.session.find_next().expect("there is one");
        tv.session
            .hand_over(PlayerAction::PlayEpisode(next), "Opening");
        tv.until("it waits", |t| t.state().paused);
        let asked = tv.press(&[Key::Escape]);
        assert!(matches!(asked, Some(PlayerAction::CancelOpen)), "{asked:?}");
        tv.session.open_cancelled();
        tv.until("it plays on", |t| !t.state().paused);
        // One that was paused stays so.
        let _ = tv.session.handle.as_ref().unwrap().send(Cmd::Pause);
        tv.until("paused", |t| t.state().paused);
        tv.session
            .hand_over(PlayerAction::Retry { at: 1. }, "Opening");
        tv.session.open_cancelled();
        std::thread::sleep(Duration::from_millis(60));
        assert!(tv.state().paused);
    }

    /// Regression: a film began to play, and was heard, before its window had it.
    #[test]
    fn a_film_waits_for_the_screen() {
        crate::init_test_backend();
        use super::*;
        let _turn = ON_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        crate::init_test_backend();
        let presenter = VideoPresenter::new_unavailable();
        let film = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/colour-bars.mp4");
        let mut session = Session::open(
            Link::to(film),
            "Bars".into(),
            None,
            30.,
            false,
            &presenter,
            context(),
            CancelToken::new(),
        )
        .unwrap();
        let state = |s: &Session| s.handle.as_ref().unwrap().state_arc();
        std::thread::sleep(Duration::from_millis(700));
        assert!(state(&session).paused && state(&session).position_secs <= 30.05);
        session.activate().unwrap();
        session.go(&context());
        let since = Instant::now();
        while state(&session).position_secs < 30.2 {
            assert!(since.elapsed().as_secs() < 20, "it plays once it has it");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Regression: a film whose window was hidden went on, and nothing of it was noted; at its end
    /// nothing followed.
    #[test]
    fn a_film_goes_on_behind_another_window() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(170.);
        tv.session.auto_next = true;
        let ctx = tv.ctx.clone();
        assert!(tv.session.hidden(&ctx).is_none());
        let since = Instant::now();
        let next = loop {
            assert!(since.elapsed().as_secs() < 30, "it ends");
            if let Some(action) = tv.session.hidden(&ctx) {
                break action;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        assert!(matches!(next, PlayerAction::PlayEpisode(e) if e.video_id == "e3"));
        assert!(
            tv.session.played > 7.,
            "what ran was counted: {}",
            tv.session.played
        );
    }

    /// Regression: a film that could not go on where it was left lost that place ten seconds later.
    #[test]
    fn a_place_that_could_not_be_reached_is_kept() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(1.);
        let film = veylo_base::json!({"id": "tt-unreached", "type": "movie"});
        let film = Arc::new(Media::from_json(&film, "x").unwrap());
        tv.session.source = Some((film, "tt-unreached".into()));
        (tv.session.unreached, tv.session.start) = (true, 100.);
        tv.session.save(false, false);
        assert!(tv.session.reported.is_none());
        // Whoever moves the film watches it from there.
        tv.press(&[Key::Home]);
        tv.session.unreached = false;
        tv.session.save(false, false);
        assert!(tv.session.reported.is_some());
        // A clip in its place says nothing about the film.
        tv.session.reported = None;
        tv.session.lineup.length = 7200.;
        tv.session.save(false, false);
        assert!(tv.session.reported.is_none());
    }

    /// A pointer's press and release at `p`, in one picture each.
    fn click(tv: &mut Sofa, p: egui::Pos2, touch: bool) {
        for pressed in [true, false] {
            let mut raw = input(&[]);
            if touch {
                let phase = match pressed {
                    true => egui::TouchPhase::Start,
                    false => egui::TouchPhase::End,
                };
                raw.events.push(finger(phase, p));
            }
            raw.events.push(egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            });
            tv.frame(raw);
        }
    }
    fn finger(phase: egui::TouchPhase, pos: egui::Pos2) -> egui::Event {
        egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(1),
            phase,
            pos,
            force: None,
        }
    }

    /// Regression: a double click on a film whose controls were down went full screen and left it
    /// paused.
    #[test]
    fn a_double_click_never_pauses() {
        if super::ALWAYS_FULL {
            return;
        }
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(10.);
        crate::TEST_TV.set(false);
        tv.until("it plays", |t| !t.state().paused && !t.state().buffering);
        let at = egui::pos2(300., 250.);
        let mut raw = input(&[]);
        raw.events.push(egui::Event::PointerMoved(at));
        tv.frame(raw);
        for hidden in [true, false] {
            if hidden {
                tv.session.last_input = Instant::now().checked_sub(HUD_IDLE).unwrap();
                tv.press(&[]);
                assert!(!tv.session.visible);
            }
            let full = tv.session.fullscreen;
            click(&mut tv, at, false);
            click(&mut tv, at, false);
            assert_ne!(tv.session.fullscreen, full, "hidden: {hidden}");
            std::thread::sleep(Duration::from_millis(120));
            assert!(!tv.state().paused, "hidden: {hidden}");
            // (Not one row of four.)
            for _ in 0..60 {
                tv.press(&[]);
            }
        }
    }

    /// Regression: a touch the system took for a gesture of its own was never over, and the next
    /// tap moved the film by up to two minutes.
    #[test]
    fn a_touch_taken_away_leaves_nothing_behind() {
        crate::init_test_backend();
        use super::*;
        let mut tv = Sofa::new(60.);
        crate::TEST_TV.set(false);
        tv.until("it plays", |t| !t.state().paused && !t.state().buffering);
        let (from, to) = (egui::pos2(400., 200.), egui::pos2(520., 200.));
        let mut raw = input(&[]);
        raw.events.push(finger(egui::TouchPhase::Start, from));
        raw.events.push(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        tv.frame(raw);
        let mut raw = input(&[]);
        raw.events.push(finger(egui::TouchPhase::Move, to));
        raw.events.push(egui::Event::PointerMoved(to));
        tv.frame(raw);
        assert!(tv.session.scrub_preview.is_some());
        let mut raw = input(&[]);
        raw.events.push(finger(egui::TouchPhase::Cancel, to));
        raw.events.push(egui::Event::PointerGone);
        tv.frame(raw);
        assert!(tv.session.scrub_preview.is_none() && tv.session.drag.is_none());
        tv.press(&[]);
        let shown = tv.session.visible;
        click(&mut tv, egui::pos2(700., 200.), true);
        assert!(tv.session.pending_seek.is_none(), "a tap moves nothing");
        tv.press(&[]);
        assert_ne!(tv.session.visible, shown);
    }
}
