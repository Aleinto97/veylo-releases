//! What an open asks the engine for: the app's playback settings turned into an
//! [`EngineConfig`], as the Flutter bridge's `rust_player_open` did.

use std::path::PathBuf;

use eframe::egui;
use veylo_player::audio::AudioDspSettings;
use veylo_player::demux::StreamHints;
use veylo_player::engine::EngineConfig;
use veylo_player::render::{HdrToneMapMode, OutputGamut, VideoRenderSettings};
use veylo_player::AudioTrackInfo;

use crate::backend::{self, Settings};
use crate::tracks::is_extra_audio_name;

use veylo_player::io::http::MAX_PARALLEL_CONNECTIONS;

/// The HTTP disk cache behind the RAM cache when the disk cache setting is on.
///
/// The engine streams up to half of this ring ahead of the reader (capped at 256 blocks of
/// 256 KiB = 64 MiB on top of the 48 MiB RAM window), so 256 MiB already reaches the engine's
/// largest look-ahead; the other half keeps played media for seeking back. Larger values would
/// only grow the seek-back history, not the buffer that rides out network dips.
pub const DISK_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// A television keeps the stream in memory alone. Its flash is small, slow, not made to be written
/// to all day and the one its own system runs from, and through the disk ring the whole of every
/// film goes (18.5 GB of one). So it gets more RAM, a part of what is free now, for nearly the same
/// look-ahead.
pub fn television_memory() -> u64 {
    let free = std::fs::read_to_string("/proc/meminfo").ok();
    memory_for(free.as_deref().and_then(available_bytes))
}

const MIB: u64 = 1024 * 1024;

fn memory_for(available: Option<u64>) -> u64 {
    available.map_or(64 * MIB, |a| (a / 3).clamp(64 * MIB, 128 * MIB))
}

/// `MemAvailable` of a `/proc/meminfo`.
fn available_bytes(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib * 1024)
}

/// Connections streaming one HTTP source when parallel HTTP is on: the engine's maximum (one
/// stream plus three helpers).
///
/// A 4K UHD remux peaks at 78–137 Mbit/s, while debrid and CDN hosts commonly cap one
/// connection well under that. With two connections (stream + one helper) the lead drained during
/// bitrate peaks and the reader waited on the network (41 `read_stalls`, 3.8 s in 12 s on
/// "Remux-B"). Helpers only run while the stream's lead is under a quarter of its target and
/// fetch bounded 4 MiB chunks, so low-bitrate sources never open the extra connections.
pub const PARALLEL_CONNECTIONS: usize = MAX_PARALLEL_CONNECTIONS;

/// Media seconds of HTTP read-ahead the engine gathers before its clock starts (open, seek, end
/// of a re-buffer), bounded by [`veylo_player::engine::START_LEAD_MAX_WAIT`].
///
/// Measured on 4K HEVC Main10 remuxes (start 60 s, 2 and 4 connections alike): playback began
/// with 0.00 s of HTTP lead every time, and the TrueHD/Atmos audio starved 0.0–2.8 s in
/// (`first_rebuffer_cause=audio`, up to 3.7 s of read stalls in 12 s), although the network
/// sustained several times the bitrate. 1.5 s covers ~26 MB at a 137 Mbit/s peak.
///
/// On webOS the pictures handed to the television's pipeline count towards it (they are
/// compressed, over a second of them): at 100 Mbit/s, a television's network port, 1.5 s on top
/// of those held a 4K film's first picture back by more than a second.
pub const START_LEAD_SECS: f64 = if cfg!(feature = "webos") { 0.75 } else { 1.5 };

// The value must stay one the engine accepts (it clamps silently otherwise).
const _: () =
    assert!(PARALLEL_CONNECTIONS >= 2 && PARALLEL_CONNECTIONS <= MAX_PARALLEL_CONNECTIONS);

/// One open's playback options. `Debug` never prints the audio link or header values.
#[derive(Clone)]
pub struct PlaybackConfig {
    /// The presenter can import DMA-BUFs through EGL (zero-copy frames).
    pub prefer_dmabuf: bool,
    /// Try the hardware decoder first (setting; on by default).
    pub prefer_hwdec: bool,
    /// Keep an on-disk ring cache behind the RAM cache (setting; on by default).
    pub disk_cache: bool,
    /// RAM for the stream; 0 is the engine's own measure.
    pub memory: u64,
    /// Stream HTTP sources over more than one connection (setting; on by default).
    pub parallel_http: bool,
    /// Play 5.1 / 7.1 as discrete channels instead of a stereo downmix.
    pub prefer_multichannel: bool,
    /// The sound's settings ([`audio_dsp`]).
    pub audio_dsp: AudioDspSettings,
    /// A separate audio stream played with the picture. Never logged.
    pub audio_url: Option<String>,
    /// A local external subtitle file.
    pub external_sub: Option<PathBuf>,
    /// Request headers for HTTP sources. Never logged.
    pub headers: Vec<(String, String)>,
    /// Where the source's link led when it was checked. Never logged.
    pub start_at: Option<String>,
    /// It decodes nothing before it has the screen ([`EngineConfig::at_rest`]).
    pub at_rest: bool,
    /// Where to start, in seconds.
    pub start_secs: f64,
    /// What a stream with several qualities is chosen by ([`stream_hints`]).
    pub stream: StreamHints,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            prefer_dmabuf: false,
            prefer_hwdec: true,
            disk_cache: true,
            memory: 0,
            parallel_http: true,
            prefer_multichannel: false,
            audio_dsp: AudioDspSettings::default(),
            audio_url: None,
            external_sub: None,
            headers: Vec::new(),
            start_at: None,
            at_rest: false,
            start_secs: 0.0,
            stream: StreamHints::default(),
        }
    }
}

impl std::fmt::Debug for PlaybackConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackConfig")
            .field("prefer_dmabuf", &self.prefer_dmabuf)
            .field("prefer_hwdec", &self.prefer_hwdec)
            .field("disk_cache", &self.disk_cache)
            .field("memory", &self.memory)
            .field("parallel_http", &self.parallel_http)
            .field("prefer_multichannel", &self.prefer_multichannel)
            .field("audio_dsp", &self.audio_dsp)
            .field("audio_url", &self.audio_url.as_ref().map(|_| "<set>"))
            .field("external_sub", &self.external_sub.is_some())
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("start_at", &self.start_at.is_some())
            .field("start_secs", &self.start_secs)
            .field("stream", &self.stream)
            .finish()
    }
}

/// What a stream with several qualities is chosen by: what this device decodes (`hardware`: with
/// its hardware too), its line, and its screen. What a television shows may be larger than what
/// the app draws on, so there every quality counts.
pub fn stream_hints(hardware: bool, ctx: &egui::Context) -> StreamHints {
    // (Asked before: `input` has the context's one lock while its closure runs.)
    let zoom = ctx.zoom_factor();
    let screen = ctx.input(|i| {
        let size = i.viewport().monitor_size?;
        let points = i.viewport().native_pixels_per_point? * zoom;
        Some((size * points).round())
    });
    let screen = screen.filter(|s| !crate::is_tv() && s.min_elem() >= 1.0);
    StreamHints {
        decodes: backend::decode_caps().map(|caps| match hardware {
            true => caps,
            false => caps.software_only(),
        }),
        line_bps: backend::connection_mbps().map(|mbps| mbps * 1e6),
        screen: screen.map(|s| (s.x as u32, s.y as u32)),
        ..StreamHints::default()
    }
}

/// The engine config for `source` with `opts`. A blank audio link counts as unset, and a negative
/// or non-finite start position starts from the beginning.
pub fn build_engine_config(source: String, opts: &PlaybackConfig) -> EngineConfig {
    let mut config = EngineConfig::new(source.trim());
    config.headers = opts.headers.clone();
    config.start_at = opts.start_at.clone();
    config.at_rest = opts.at_rest;
    config.start_secs = if opts.start_secs.is_finite() && opts.start_secs > 0.0 {
        opts.start_secs
    } else {
        0.0
    };
    config.prefer_dmabuf = opts.prefer_dmabuf;
    config.prefer_hwdec = opts.prefer_hwdec;
    config.enable_audio_output = true;
    config.disk_cache_bytes = if opts.disk_cache { DISK_CACHE_BYTES } else { 0 };
    config.memory_cache_bytes = opts.memory;
    config.parallel_connections = if opts.parallel_http {
        PARALLEL_CONNECTIONS
    } else {
        1
    };
    config.start_lead_secs = START_LEAD_SECS;
    config.prefer_multichannel = opts.prefer_multichannel;
    config.audio_dsp = opts.audio_dsp;
    config.audio_url = non_blank(opts.audio_url.as_deref());
    config.external_sub = opts.external_sub.clone();
    config.stream = opts.stream.clone();
    // Which ones to show is decided by language, once the tracks are known.
    config.first_subtitles = false;
    // The app's cache home (`<root>/veylo/stream-cache`); `None` lets the engine pick its default.
    config.cache_dir = veylo_player::io::cache_root();
    config
}

fn non_blank(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The tone-mapping curve a saved `rust_hdr_tone_map` names.
pub fn tone_map(saved: &str) -> HdrToneMapMode {
    match saved.trim() {
        "bt2390" => HdrToneMapMode::Bt2390,
        "hable" => HdrToneMapMode::Hable,
        "reinhard" => HdrToneMapMode::Reinhard,
        _ => HdrToneMapMode::Spline,
    }
}

/// Whether the system converts the colours of every window for its screen, from the Rec.709 ones it
/// takes them for: numbers for a wider screen would come out paler there, not richer.
pub const SYSTEM_MANAGES_COLOURS: bool = cfg!(any(windows, target_os = "macos"));

/// The SDR output gamut a saved `rust_output_gamut` names.
pub fn output_gamut(saved: &str) -> OutputGamut {
    match saved.trim() {
        "p3" => OutputGamut::DisplayP3,
        _ => OutputGamut::Bt709,
    }
}

/// `base` with the picture settings the Settings screen saves (HDR curve and target, dynamic
/// peak, contrast recovery, perceptual gamut, output gamut, sharpening, debanding) put in,
/// clamped. Picture levels, scaling, zoom and pan of `base` are kept.
pub fn render_settings(base: VideoRenderSettings, s: &Settings) -> VideoRenderSettings {
    VideoRenderSettings {
        hdr_tone_map: tone_map(&s.rust_hdr_tone_map),
        hdr_target_nits: s.rust_hdr_target_nits,
        dynamic_peak: s.rust_dynamic_peak,
        contrast_recovery: s.rust_contrast_recovery,
        perceptual_gamut: s.rust_perceptual_gamut,
        output_gamut: match SYSTEM_MANAGES_COLOURS {
            true => OutputGamut::Bt709,
            false => output_gamut(&s.rust_output_gamut),
        },
        sharpness: s.rust_sharpness,
        deband: s.rust_deband,
        ..base
    }
    .clamped()
}

/// The audio effects the Settings screen saves (Dialogue Boost, Night Mode, Spatial Audio).
pub fn audio_dsp(s: &Settings) -> AudioDspSettings {
    AudioDspSettings {
        dialogue_boost_db: s.rust_dialogue_boost_db,
        night_mode: s.audio_night_mode,
        spatial_audio: s.rust_spatial_audio,
        replay_gain_db: s.rust_replay_gain_db,
        eq_gains_db: s.rust_eq_gains_db,
    }
    .sanitized()
}

/// How a track says that it is in a language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Speaks {
    Not,
    /// As it is spoken elsewhere: "Castellano" where Latin American Spanish is wanted.
    Otherwise,
    /// By a code that says no more ("spa").
    Plainly,
    /// By its name or its region too.
    ByName,
}
fn speaks(lang_tag: &str, title: &str, language: &str) -> Speaks {
    let Some(l) = crate::addons::language(language) else {
        return Speaks::Not;
    };
    if l.matches(title) {
        return Speaks::ByName;
    }
    let tag = lang_tag.trim().to_ascii_lowercase().replace('_', "-");
    let (primary, region) = match tag.split_once('-') {
        Some((primary, _)) => (primary, true),
        None => (tag.as_str(), false),
    };
    let has = |l: &crate::addons::Language, code: &str| !code.is_empty() && l.codes.contains(&code);
    if region && has(l, &tag) {
        return Speaks::ByName;
    }
    if !has(l, &tag) && !has(l, primary) {
        return Speaks::Not;
    }
    // Two of the languages offered share a code: Spanish here and there.
    let shares = |o: &&crate::addons::Language| o.key != l.key && has(o, primary);
    let mut others = crate::addons::LANGUAGES.iter().filter(shares);
    let elsewhere = others.any(|o| o.matches(title) || region && has(o, &tag));
    let regions = l.codes.iter().any(|c| c.contains('-')) && has(l, primary);
    let shared = crate::addons::LANGUAGES.iter().any(|o| shares(&o));
    if elsewhere || region && regions && shared {
        Speaks::Otherwise
    } else {
        Speaks::Plainly
    }
}

/// Whether a container language tag (`"ita"`, `"en-US"`) or a track title names `language`
/// (a key of `addons::LANGUAGES`).
pub fn track_speaks(lang_tag: &str, title: &str, language: &str) -> bool {
    speaks(lang_tag, title, language) != Speaks::Not
}

/// The audio track to switch to so playback speaks the preferred `language` (Settings' stream
/// language): `None` when the selected track already does as well as any, or no track does.
/// Commentary and audio-description tracks never win.
pub fn preferred_audio_track(
    tracks: &[AudioTrackInfo],
    selected: Option<u32>,
    language: &str,
) -> Option<u32> {
    let how = |t: &AudioTrackInfo| match is_extra_audio_name(&t.title) {
        true => Speaks::Not,
        false => speaks(&t.lang, &t.title, language),
    };
    let best = tracks.iter().map(how).max().filter(|s| *s != Speaks::Not)?;
    let mut ours = tracks.iter().filter(|t| how(t) == best);
    if ours.clone().any(|t| Some(t.track_id) == selected) {
        return None;
    }
    let first = |t: &&AudioTrackInfo| (t.default, std::cmp::Reverse(t.track_id));
    ours.by_ref().max_by_key(first).map(|t| t.track_id)
}

/// The track in the very language somebody chose for this title before, by the tag it had.
pub fn track_tagged(tracks: &[AudioTrackInfo], selected: Option<u32>, tag: &str) -> Option<u32> {
    let own = |t: &&AudioTrackInfo| same_tag(&t.lang, tag) && !is_extra_audio_name(&t.title);
    let mut ours = tracks.iter().filter(own);
    if ours.clone().any(|t| Some(t.track_id) == selected) {
        return None;
    }
    let first = |t: &&AudioTrackInfo| (t.default, std::cmp::Reverse(t.track_id));
    ours.by_ref().max_by_key(first).map(|t| t.track_id)
}
/// What to do for the subtitles somebody chose for this title before, by the tag they had: the
/// film's own track with every line, else one from the web in that language.
pub fn subtitles_tagged(
    tracks: &[veylo_player::SubtitleTrackInfo],
    tag: &str,
) -> (SubtitlePlan, Option<&'static crate::addons::Language>) {
    let own = |t: &&veylo_player::SubtitleTrackInfo| {
        same_tag(&t.lang, tag)
            && !(t.forced || is_forced_name(&t.title) || is_extra_audio_name(&t.title))
            && !is_subsetted_ass_track(t)
    };
    let rank = |t: &&veylo_player::SubtitleTrackInfo| {
        let text = !is_image_subtitle(&t.codec);
        let last = std::cmp::Reverse(t.track_id);
        (text, !names_sounds(&t.title), t.default, last)
    };
    let language = crate::addons::LANGUAGES
        .iter()
        .find(|l| track_speaks(tag, "", l.key));
    let plan = match tracks.iter().filter(own).max_by_key(rank) {
        Some(t) => SubtitlePlan::Embedded(t.track_id),
        None if language.is_some() => SubtitlePlan::Download,
        None => SubtitlePlan::Nothing,
    };
    (plan, language)
}
/// Whether two language tags are one language: "jpn" is "ja", "en-US" is "eng".
pub fn same_tag(a: &str, b: &str) -> bool {
    let name = |tag: &str| crate::engine::language_name(tag.trim());
    !name(a).is_empty() && name(a) == name(b)
}

/// What automatic subtitle selection should do once a stream's tracks are known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitlePlan {
    /// None: the audio tracks are missing or untagged, and nothing says that any are needed.
    Nothing,
    /// Turn subtitles off (no audio language preference).
    Off,
    /// Turn on this full (non-forced) embedded subtitle track (audio is in another language).
    Embedded(u32),
    /// Turn on this embedded forced subtitle track (audio already matches, forced signs/foreign parts).
    EmbeddedForced(u32),
    /// Audio is in another language and no full embedded subtitle matches: download one online.
    Download,
    /// Audio already matches and no embedded forced track exists: turn subtitles off, and search
    /// online for a forced subtitle (enabling it only if a forced track is found).
    DownloadForced,
}

/// Whether a subtitle track's title marks one with the foreign parts only ("Forced", "Forzati").
pub fn is_forced_name(text: &str) -> bool {
    let text = text.to_lowercase();
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    is_forced(&words)
}
fn is_forced(words: &[&str]) -> bool {
    const PARTS: [&str; 5] = ["parts", "audio", "language", "dialogue", "only"];
    let word = |w: &&str| {
        matches!(*w, "forced" | "forcé" | "forcés")
            || ["forzat", "forzad", "forçad", "erzwungen"]
                .iter()
                .any(|s| w.starts_with(s))
    };
    let pair = |w: &[&str]| match w {
        ["foreign", of] => PARTS.contains(of),
        ["non", "english"] | ["signs", "songs"] => true,
        _ => false,
    };
    let signs = |w: &[&str]| w == ["signs", "and", "songs"];
    words.iter().any(word) || words.windows(2).any(pair) || words.windows(3).any(signs)
}
/// The same of a release, which has the film's own name first: every line of "Forced Vengeance"
/// is in its subtitles.
pub fn is_forced_release(release: &str, titles: &[String]) -> bool {
    let words = |text: &str| -> Vec<String> {
        let text = text.to_lowercase();
        let words = text.split(|c: char| !c.is_alphanumeric());
        words.filter(|w| !w.is_empty()).map(str::to_owned).collect()
    };
    let name = words(release);
    let begins = titles
        .iter()
        .map(|t| words(t))
        .filter(|t| name.starts_with(t));
    let own = begins.map(|t| t.len()).max().unwrap_or(0);
    let rest: Vec<&str> = name[own..].iter().map(String::as_str).collect();
    is_forced(&rest)
}
/// Subtitles for who does not hear: the sounds are in them too.
pub fn names_sounds(title: &str) -> bool {
    let title = title.to_ascii_lowercase();
    let mut words = title.split(|c: char| !c.is_ascii_alphanumeric());
    words.any(|w| matches!(w, "sdh" | "cc" | "hi" | "hearing" | "udenti"))
}

/// Decides subtitles from the preferred audio language (Settings' `stream_language`) and optional
/// subtitle-language override:
/// - No audio language (`None` / `"any"`): subtitles off.
/// - Main audio already speaks `audio_language`: pick an embedded forced subtitle track in the
///   target language if present (preferring text over bitmap), else turn subtitles off and look
///   online for a forced track (`DownloadForced`).
/// - Main audio is empty or contains an untagged track (`""`, `"und"`, ...): nobody knows whether
///   any are needed. On if a full track in the target language is the file's own default, or a
///   subtitle language was chosen; else left off.
/// - Otherwise (every main audio track is tagged in a different language): enable a full
///   (non-forced) embedded subtitle in `subtitle_language.or(audio_language)`, preferring text over
///   bitmap tracks and plain ones over those that name the sounds, else ask for an online subtitle
///   download (`Download`).
pub fn auto_subtitle_plan(
    audio_tracks: &[AudioTrackInfo],
    subtitle_tracks: &[veylo_player::SubtitleTrackInfo],
    audio_language: Option<&str>,
    subtitle_language: Option<&str>,
) -> SubtitlePlan {
    let Some(audio_lang) = audio_language.and_then(crate::addons::language) else {
        return SubtitlePlan::Off;
    };
    let main_audio: Vec<&AudioTrackInfo> = audio_tracks
        .iter()
        .filter(|t| !is_extra_audio_name(&t.title))
        .collect();
    let target = subtitle_language
        .and_then(crate::addons::language)
        .unwrap_or(audio_lang);
    let rank = |t: &&veylo_player::SubtitleTrackInfo| {
        (
            !is_image_subtitle(&t.codec),
            speaks(&t.lang, &t.title, target.key),
            !names_sounds(&t.title),
            t.default,
            std::cmp::Reverse(t.track_id),
        )
    };
    let full = || {
        let ours = subtitle_tracks.iter().filter(|t| {
            !is_subsetted_ass_track(t)
                && !(t.forced || is_forced_name(&t.title) || is_extra_audio_name(&t.title))
                && track_speaks(&t.lang, &t.title, target.key)
        });
        ours.max_by_key(rank)
    };
    if main_audio
        .iter()
        .any(|t| track_speaks(&t.lang, &t.title, audio_lang.key))
    {
        let forced = subtitle_tracks
            .iter()
            .filter(|t| {
                !is_subsetted_ass_track(t)
                    && (t.forced || is_forced_name(&t.title))
                    && track_speaks(&t.lang, &t.title, target.key)
            })
            .max_by_key(rank);
        return match forced {
            Some(t) => SubtitlePlan::EmbeddedForced(t.track_id),
            None => SubtitlePlan::DownloadForced,
        };
    }
    let unknown = |t: &&AudioTrackInfo| unknown_audio_language(&t.lang, &t.title);
    if main_audio.is_empty() || main_audio.iter().any(unknown) {
        let meant = full().filter(|t| t.default || subtitle_language.is_some());
        return meant.map_or(SubtitlePlan::Nothing, |t| {
            SubtitlePlan::Embedded(t.track_id)
        });
    }
    match full() {
        Some(t) => SubtitlePlan::Embedded(t.track_id),
        None => SubtitlePlan::Download,
    }
}

/// Many discs mark the pictures of their subtitles that are to be seen without subtitles too: what
/// is said in a foreign language. The track in this language they may be in, where it has no track
/// of its own for them.
pub fn may_mark_forced(tracks: &[veylo_player::SubtitleTrackInfo], language: &str) -> Option<u32> {
    let full = |t: &&veylo_player::SubtitleTrackInfo| {
        is_image_subtitle(&t.codec)
            && !(t.forced || is_forced_name(&t.title) || is_extra_audio_name(&t.title))
            && track_speaks(&t.lang, &t.title, language)
    };
    tracks.iter().find(full).map(|t| t.track_id)
}

fn is_subsetted_ass_track(t: &veylo_player::SubtitleTrackInfo) -> bool {
    if t.codec != veylo_player::SubtitleCodec::Ass || t.extra_data.is_empty() {
        return false;
    }
    let header = veylo_player::subs::decode_text(&t.extra_data);
    veylo_player::subs::ass::header_uses_subsetted_fonts(&header)
}

pub fn is_image_subtitle(codec: &veylo_player::SubtitleCodec) -> bool {
    matches!(
        codec,
        veylo_player::SubtitleCodec::Pgs | veylo_player::SubtitleCodec::VobSub
    )
}

fn unknown_audio_language(lang_tag: &str, title: &str) -> bool {
    let tag = lang_tag.trim().to_ascii_lowercase();
    let tag_unknown =
        tag.is_empty() || matches!(tag.as_str(), "und" | "mul" | "zxx" | "mis" | "unknown");
    if !tag_unknown {
        return false;
    }
    crate::addons::languages_in(title) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HTTP block size the engine streams with, and how many of them it keeps ahead in RAM (its
    /// `HttpConfig` defaults).
    const HTTP_BLOCK_BYTES: u64 = 256 * 1024;
    const RAM_AHEAD_BLOCKS: u64 = 192;
    /// The most the engine streams past the RAM window onto the disk ring.
    const MAX_DISK_AHEAD_BYTES: u64 = 256 * HTTP_BLOCK_BYTES;

    /// Bytes the engine can hold ahead of the reader for one HTTP source: the RAM look-ahead plus
    /// the disk look-ahead (half the ring, capped), as `HttpRangeReader::open` sizes them.
    fn stream_lead_bytes(disk_cache: bool) -> u64 {
        let ram = RAM_AHEAD_BLOCKS * HTTP_BLOCK_BYTES;
        let disk = if disk_cache {
            let slots = DISK_CACHE_BYTES / HTTP_BLOCK_BYTES;
            (slots / 2).min(slots.saturating_sub(RAM_AHEAD_BLOCKS)) * HTTP_BLOCK_BYTES
        } else {
            0
        };
        ram + disk.min(MAX_DISK_AHEAD_BYTES)
    }

    /// Seconds of playback that lead covers at `mbit_per_sec`.
    fn lead_secs(lead_bytes: u64, mbit_per_sec: f64) -> f64 {
        if !(mbit_per_sec.is_finite() && mbit_per_sec > 0.) {
            return f64::INFINITY;
        }
        lead_bytes as f64 * 8. / (mbit_per_sec * 1_000_000.)
    }

    #[test]
    fn defaults_match_the_settings_defaults() {
        let opts = PlaybackConfig::default();
        assert!(opts.prefer_hwdec && opts.disk_cache && opts.parallel_http);
        assert!(!opts.prefer_dmabuf && !opts.prefer_multichannel);
        let c = build_engine_config("https://example.invalid/a.mkv".into(), &opts);
        assert_eq!(c.source, "https://example.invalid/a.mkv");
        assert!(c.enable_audio_output);
        assert!(c.prefer_hwdec);
        assert!(!c.prefer_dmabuf);
        assert_eq!(c.disk_cache_bytes, 256 * 1024 * 1024);
        assert_eq!(c.parallel_connections, 4);
        assert_eq!(c.start_secs, 0.0);
        assert_eq!(c.start_lead_secs, START_LEAD_SECS);
        assert_eq!(c.cache_dir, veylo_player::io::cache_root());
        assert!(c.audio_url.is_none() && c.external_sub.is_none());
    }

    #[test]
    fn switches_turn_features_off() {
        let opts = PlaybackConfig {
            prefer_dmabuf: true,
            prefer_hwdec: false,
            disk_cache: false,
            parallel_http: false,
            prefer_multichannel: true,
            ..PlaybackConfig::default()
        };
        let c = build_engine_config("/media/a.mkv".into(), &opts);
        assert!(c.prefer_dmabuf);
        assert!(!c.prefer_hwdec);
        assert!(c.prefer_multichannel);
        assert_eq!(c.disk_cache_bytes, 0);
        assert_eq!(c.parallel_connections, 1);
    }

    #[test]
    fn passes_streams_headers_and_start() {
        let opts = PlaybackConfig {
            audio_url: Some("https://example.invalid/a.m4a".into()),
            external_sub: Some(PathBuf::from("/tmp/x.srt")),
            headers: vec![("Authorization".into(), "Bearer secret".into())],
            start_secs: 42.5,
            ..PlaybackConfig::default()
        };
        let c = build_engine_config("  /media/a.mkv ".into(), &opts);
        assert_eq!(c.source, "/media/a.mkv");
        assert_eq!(
            c.audio_url.as_deref(),
            Some("https://example.invalid/a.m4a")
        );
        assert_eq!(c.external_sub, Some(PathBuf::from("/tmp/x.srt")));
        assert_eq!(
            c.headers,
            vec![("Authorization".to_string(), "Bearer secret".to_string())]
        );
        assert_eq!(c.start_secs, 42.5);
    }

    #[test]
    fn blank_strings_and_bad_starts_are_unset() {
        for start in [-3.0, f64::NAN, f64::INFINITY] {
            let opts = PlaybackConfig {
                audio_url: Some(String::new()),
                start_secs: start,
                ..PlaybackConfig::default()
            };
            let c = build_engine_config("a.mkv".into(), &opts);
            assert!(c.audio_url.is_none());
            assert_eq!(c.start_secs, 0.0);
        }
    }

    #[test]
    fn debug_hides_secrets() {
        let opts = PlaybackConfig {
            audio_url: Some("https://cdn.example.invalid/a.m4a?token=abc123".into()),
            headers: vec![("Authorization".into(), "Bearer topsecret".into())],
            ..PlaybackConfig::default()
        };
        let text = format!("{opts:?}");
        assert!(!text.contains("abc123"));
        assert!(!text.contains("topsecret"));
        assert!(!text.contains("cdn.example"));
        assert!(text.contains("Authorization"));
    }

    #[test]
    fn high_bitrate_streams_use_every_connection_the_engine_allows() {
        assert_eq!(PARALLEL_CONNECTIONS, MAX_PARALLEL_CONNECTIONS);
        assert_eq!(PARALLEL_CONNECTIONS, 4);
        let c = build_engine_config(
            "https://example.invalid/remux.mkv".into(),
            &PlaybackConfig::default(),
        );
        assert_eq!(c.parallel_connections, MAX_PARALLEL_CONNECTIONS);
        // Parallel HTTP off still means exactly one connection.
        let off = PlaybackConfig {
            parallel_http: false,
            ..PlaybackConfig::default()
        };
        assert_eq!(
            build_engine_config("a".into(), &off).parallel_connections,
            1
        );
    }

    #[test]
    fn a_stream_is_chosen_for_the_screen_it_is_seen_on() {
        let ctx = egui::Context::default();
        assert_eq!(stream_hints(true, &ctx).screen, None, "nobody told yet");
        let mut input = egui::RawInput::default();
        let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
        window.monitor_size = Some(egui::vec2(1280., 720.));
        window.native_pixels_per_point = Some(1.5);
        let mut frame = ctx.run_ui(input, |ui| {
            // While a frame is drawn, and from another thread, as a film is opened.
            let ctx = ui.ctx().clone();
            let there = std::thread::spawn(move || stream_hints(true, &ctx).screen);
            assert_eq!(there.join().unwrap(), Some((1920, 1080)));
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn the_start_lead_fits_the_stream_and_stays_short() {
        // Wanted at a 137 Mbit/s peak: well inside what the stream holds ahead (with or
        // without the disk tier), so the engine's own cap never cuts it short.
        let need = START_LEAD_SECS * 137e6 / 8.;
        assert!(need < 0.75 * stream_lead_bytes(false) as f64, "{need}");
        // Long enough to matter, short enough that a fast link hardly adds start-up time.
        assert!((0.75..=2.0).contains(&START_LEAD_SECS));
        assert!(veylo_player::engine::START_LEAD_MAX_WAIT <= std::time::Duration::from_secs(3));
        // Every open asks for it, local files included (the engine ignores it there).
        let c = build_engine_config(
            "/media/a.mkv".into(),
            &PlaybackConfig {
                parallel_http: false,
                ..Default::default()
            },
        );
        assert_eq!(c.start_lead_secs, START_LEAD_SECS);
    }

    #[test]
    fn the_disk_ring_reaches_the_engines_full_look_ahead() {
        // 48 MiB in RAM + 64 MiB on disk.
        assert_eq!(stream_lead_bytes(true), 112 * 1024 * 1024);
        assert_eq!(stream_lead_bytes(false), 48 * 1024 * 1024);
        // A bigger ring would not buffer further ahead: the disk look-ahead is already capped.
        let slots = DISK_CACHE_BYTES / HTTP_BLOCK_BYTES;
        assert!(slots / 2 * HTTP_BLOCK_BYTES >= MAX_DISK_AHEAD_BYTES);
    }

    #[test]
    fn a_television_streams_through_its_memory() {
        let meminfo = "MemTotal:        2681052 kB\nMemFree:           54420 kB\n\
                       MemAvailable:     558080 kB\nBuffers:            4096 kB\n";
        assert_eq!(available_bytes(meminfo), Some(558_080 * 1024));
        assert_eq!(available_bytes("MemAvailable: much"), None);
        assert_eq!(
            memory_for(Some(545 * MIB)),
            128 * MIB,
            "an LG CX with a film on"
        );
        assert_eq!(memory_for(Some(300 * MIB)), 100 * MIB);
        assert_eq!(
            memory_for(Some(90 * MIB)),
            64 * MIB,
            "never less than elsewhere"
        );
        assert_eq!(memory_for(None), 64 * MIB);
        let opts = PlaybackConfig {
            disk_cache: false,
            memory: 128 * MIB,
            ..Default::default()
        };
        let c = build_engine_config("a".into(), &opts);
        assert_eq!((c.disk_cache_bytes, c.memory_cache_bytes), (0, 128 * MIB));
        // Three quarters of it ahead: close to what the disk ring reached.
        assert!(128 * MIB * 3 / 4 >= stream_lead_bytes(true) * 8 / 10);
    }

    #[test]
    fn the_lead_rides_out_a_remux_peak() {
        // Remux-B peaks at 137 Mbit/s: the full lead still covers over six seconds.
        let secs = lead_secs(stream_lead_bytes(true), 137.);
        assert!(secs > 6.5 && secs < 7.0, "{secs}");
        // Without the disk tier it would be under three.
        assert!(lead_secs(stream_lead_bytes(false), 137.) < 3.);
        assert!(lead_secs(1, 0.).is_infinite());
        assert!(lead_secs(1, f64::NAN).is_infinite());
    }

    fn audio(id: u32, lang: &str, title: &str, default: bool) -> AudioTrackInfo {
        AudioTrackInfo {
            track_id: id,
            codec: veylo_player::AudioCodec::Aac,
            sample_rate: 48_000,
            channels: 2,
            extra_data: Vec::new(),
            duration_secs: 0.,
            lang: lang.into(),
            title: title.into(),
            default,
            forced: false,
            pcm_format: None,
        }
    }

    fn sub(id: u32, lang: &str, forced: bool) -> veylo_player::SubtitleTrackInfo {
        veylo_player::SubtitleTrackInfo {
            track_id: id,
            codec: veylo_player::SubtitleCodec::Srt,
            lang: lang.into(),
            title: String::new(),
            default: false,
            forced,
            extra_data: Vec::new(),
        }
    }

    #[test]
    fn saved_tone_map_and_gamut_reach_the_renderer() {
        let s = Settings {
            rust_hdr_tone_map: "hable".into(),
            rust_output_gamut: "p3".into(),
            rust_hdr_target_nits: 400.,
            rust_dynamic_peak: false,
            rust_contrast_recovery: 0.75,
            rust_perceptual_gamut: false,
            rust_sharpness: 0.4,
            rust_deband: 0.2,
            ..Settings::default()
        };
        let base = VideoRenderSettings {
            brightness: 0.1,
            high_quality_scaling: true,
            ..VideoRenderSettings::default()
        };
        let v = render_settings(base, &s);
        let wide = match SYSTEM_MANAGES_COLOURS {
            true => OutputGamut::Bt709,
            false => OutputGamut::DisplayP3,
        };
        assert_eq!(
            (v.hdr_tone_map, v.output_gamut),
            (HdrToneMapMode::Hable, wide)
        );
        assert_eq!(
            (
                v.hdr_target_nits,
                v.contrast_recovery,
                v.sharpness,
                v.deband
            ),
            (400., 0.75, 0.4, 0.2)
        );
        assert!(!v.dynamic_peak && !v.perceptual_gamut);
        // Picture levels and scaling the session set stay.
        assert_eq!(v.brightness, 0.1);
        assert!(v.high_quality_scaling);
        // The defaults: spline, Rec.709.
        let d = render_settings(VideoRenderSettings::default(), &Settings::default());
        assert_eq!(
            (d.hdr_tone_map, d.output_gamut),
            (HdrToneMapMode::Spline, OutputGamut::Bt709)
        );
        assert!(d.dynamic_peak && d.perceptual_gamut);
        assert_eq!(
            d.hdr_target_nits,
            crate::backend::DEFAULT_RUST_HDR_TARGET_NITS
        );
    }

    #[test]
    fn every_choice_does_something_of_its_own() {
        let curves = crate::player::TONE_MAPS.map(|(k, _)| tone_map(k));
        for (i, curve) in curves.iter().enumerate() {
            assert!(!curves[..i].contains(curve), "{curve:?} twice");
        }
        // One kept from a version that had others.
        assert_eq!(tone_map("passthrough"), HdrToneMapMode::Spline);
        let gamuts = crate::player::OUTPUT_GAMUTS.map(|(k, _)| output_gamut(k));
        assert_eq!(gamuts, [OutputGamut::Bt709, OutputGamut::DisplayP3]);
        assert_eq!(output_gamut("auto"), OutputGamut::Bt709);
    }

    #[test]
    fn saved_audio_effects_reach_the_engine() {
        let s = Settings {
            rust_dialogue_boost_db: 6.,
            rust_replay_gain_db: -3.5,
            rust_eq_gains_db: [3.0, -2.0, 0.0, 1.5, 4.0],
            audio_night_mode: true,
            rust_spatial_audio: true,
            ..Settings::default()
        };
        let d = audio_dsp(&s);
        assert_eq!(d.dialogue_boost_db, 6.);
        assert_eq!(d.replay_gain_db, -3.5);
        assert_eq!(d.eq_gains_db, [3.0, -2.0, 0.0, 1.5, 4.0]);
        assert!(d.night_mode && d.spatial_audio);
        assert_eq!(audio_dsp(&Settings::default()), AudioDspSettings::default());
        let wild = Settings {
            rust_dialogue_boost_db: f32::NAN,
            rust_replay_gain_db: 99.0,
            rust_eq_gains_db: [f32::NAN, -99.0, 99.0, f32::INFINITY, -f32::INFINITY],
            ..Settings::default()
        };
        let wd = audio_dsp(&wild);
        assert!(wd.dialogue_boost_db.is_finite());
        assert_eq!(wd.replay_gain_db, 12.0);
        assert_eq!(wd.eq_gains_db, [0.0, -12.0, 12.0, 0.0, 0.0]);
    }

    #[test]
    fn the_preferred_audio_language_is_picked_once_it_is_offered() {
        let tracks = [
            audio(1, "fre", "VFF 5.1", true),
            audio(2, "eng", "English Commentary", false),
            audio(3, "en-US", "English 5.1", false),
            audio(4, "ita", "", false),
        ];
        assert_eq!(preferred_audio_track(&tracks, Some(1), "english"), Some(3));
        assert_eq!(preferred_audio_track(&tracks, Some(1), "italian"), Some(4));
        // Already speaking it, or nothing speaks it: no switch.
        assert_eq!(preferred_audio_track(&tracks, Some(3), "english"), None);
        assert_eq!(preferred_audio_track(&tracks, Some(1), "german"), None);
        assert_eq!(preferred_audio_track(&tracks, Some(1), "klingon"), None);
        // A title alone names the language.
        let titled = [
            audio(1, "", "Italian AC3", true),
            audio(2, "", "English AC3", false),
        ];
        assert_eq!(preferred_audio_track(&titled, Some(1), "english"), Some(2));
        assert_eq!(preferred_audio_track(&[], None, "english"), None);
    }

    #[test]
    fn auto_subtitles_pick_forced_when_audio_matches_and_full_when_audio_is_foreign() {
        let eng_audio = [audio(1, "eng", "English 5.1", true)];
        let dual_audio = [
            audio(1, "eng", "English 5.1", true),
            audio(2, "ita", "Italian 5.1", false),
        ];
        let mut pgs_ita = sub(1, "ita", false);
        pgs_ita.codec = veylo_player::SubtitleCodec::Pgs;
        let srt_ita = sub(2, "ita", false);
        let forced_ita = sub(3, "ita", true);
        let eng_sub = sub(4, "eng", false);
        let mut eng_forced_title = sub(5, "eng", false);
        eng_forced_title.title = "English (Forced)".into();

        // Audio setting English + English audio + no forced English sub => DownloadForced (keeps full subs off).
        assert_eq!(
            auto_subtitle_plan(
                &eng_audio,
                std::slice::from_ref(&eng_sub),
                Some("english"),
                None
            ),
            SubtitlePlan::DownloadForced
        );
        // Audio setting English + English audio + embedded English forced (even via title) => EmbeddedForced.
        assert_eq!(
            auto_subtitle_plan(
                &eng_audio,
                &[eng_sub.clone(), eng_forced_title.clone()],
                Some("english"),
                None,
            ),
            SubtitlePlan::EmbeddedForced(5)
        );
        // Audio setting Italian + Italian audio + embedded Italian forced => EmbeddedForced.
        assert_eq!(
            auto_subtitle_plan(
                &dual_audio,
                &[srt_ita.clone(), forced_ita.clone()],
                Some("italian"),
                None,
            ),
            SubtitlePlan::EmbeddedForced(3)
        );
        // Audio setting Italian + Italian audio + only full Italian sub => DownloadForced (turns full off).
        assert_eq!(
            auto_subtitle_plan(
                &dual_audio,
                std::slice::from_ref(&srt_ita),
                Some("italian"),
                None
            ),
            SubtitlePlan::DownloadForced
        );
        // Audio setting Italian + English-only audio + embedded Italian tracks => picks full text over PGS & forced.
        assert_eq!(
            auto_subtitle_plan(
                &eng_audio,
                &[pgs_ita.clone(), forced_ita.clone(), srt_ita.clone()],
                Some("italian"),
                None,
            ),
            SubtitlePlan::Embedded(2)
        );
        // Audio setting Italian + English-only audio + only forced Italian => Download full.
        assert_eq!(
            auto_subtitle_plan(&eng_audio, &[forced_ita, eng_sub], Some("italian"), None),
            SubtitlePlan::Download
        );
        // Explicit subtitle language override applies when audio is foreign.
        let spa_sub = sub(6, "spa", false);
        assert_eq!(
            auto_subtitle_plan(&eng_audio, &[spa_sub], Some("italian"), Some("spanish")),
            SubtitlePlan::Embedded(6)
        );
        // With untagged audio nobody knows: only what the file itself puts first, or somebody who
        // chose a language for subtitles, turns any on.
        let und = [audio(1, "und", "", true)];
        let only = std::slice::from_ref(&srt_ita);
        let plan = |subs, chosen| auto_subtitle_plan(&und, subs, Some("italian"), chosen);
        assert_eq!(plan(only, None), SubtitlePlan::Nothing);
        assert_eq!(plan(only, Some("italian")), SubtitlePlan::Embedded(2));
        assert_eq!(plan(only, Some("german")), SubtitlePlan::Nothing);
        let mut own = srt_ita.clone();
        own.default = true;
        let two = [sub(4, "eng", false), own];
        assert_eq!(plan(&two, None), SubtitlePlan::Embedded(2));
        // Commentary in the preferred language does not count as main audio.
        let commentary = [
            audio(1, "eng", "English 5.1", true),
            audio(2, "ita", "Italian Commentary", false),
        ];
        assert_eq!(
            auto_subtitle_plan(&commentary, &[srt_ita], Some("italian"), None),
            SubtitlePlan::Embedded(2)
        );
        // "any" / None audio language turns subtitles off.
        assert_eq!(
            auto_subtitle_plan(&eng_audio, &[pgs_ita], Some("any"), None),
            SubtitlePlan::Off
        );
        // Forced-name classifier catches forced/foreign labels without false positives on "Force".
        assert!(is_forced_name("English (Forced)"));
        assert!(is_forced_name("Movie.2024.1080p.Forced"));
        assert!(is_forced_name("Foreign Parts Only"));
        assert!(is_forced_name("Signs & Songs"));
        assert!(!is_forced_name("Air Force One 1080p BluRay"));
        for title in [
            "Italiano (Forzati)",
            "Français (forcé)",
            "Español forzados",
            "Erzwungen",
        ] {
            assert!(is_forced_name(title), "{title}");
        }
        assert!(!is_forced_name("Foreign Correspondent"));
        // A film's own name says nothing about its subtitles.
        let film = ["Forced Vengeance".to_owned(), "Forza d'urto".to_owned()];
        assert!(!is_forced_release(
            "Forced.Vengeance.1982.1080p.BluRay",
            &film
        ));
        assert!(is_forced_release(
            "Forced.Vengeance.1982.FORCED.1080p.BluRay",
            &film
        ));
        assert!(is_forced_release("Another.1982.FORCED", &film));
        assert!(!is_forced_name("English SDH"));

        // Font-subsetted ASS forced tracks are skipped in favour of PGS or online download.
        let mut subset_ass = sub(7, "eng", true);
        subset_ass.codec = veylo_player::SubtitleCodec::Ass;
        subset_ass.extra_data =
            b"[Script Info]\n; Font Subset by AssFontSubset\n[V4+ Styles]\nStyle: Sign,8K2m9P1q,40,&H00FFFFFF,0,0,0,0,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1\n"
                .to_vec();
        assert_eq!(
            auto_subtitle_plan(
                &eng_audio,
                std::slice::from_ref(&subset_ass),
                Some("english"),
                None
            ),
            SubtitlePlan::DownloadForced
        );
        let mut pgs_eng_forced = sub(8, "eng", true);
        pgs_eng_forced.codec = veylo_player::SubtitleCodec::Pgs;
        assert_eq!(
            auto_subtitle_plan(
                &eng_audio,
                &[subset_ass, pgs_eng_forced],
                Some("english"),
                None
            ),
            SubtitlePlan::EmbeddedForced(8)
        );
    }

    /// Regression: captions for the deaf were taken for the plain ones when they came first.
    #[test]
    fn plain_subtitles_come_before_those_that_name_the_sounds() {
        let titled = |id: u32, title: &str| {
            let mut s = sub(id, "ita", false);
            s.title = title.into();
            s
        };
        let eng = [audio(1, "eng", "", true)];
        let plan = |subs: &[veylo_player::SubtitleTrackInfo]| {
            auto_subtitle_plan(&eng, subs, Some("italian"), None)
        };
        let sounds = titled(1, "Italian SDH");
        assert_eq!(
            plan(&[sounds.clone(), titled(2, "Italian")]),
            SubtitlePlan::Embedded(2)
        );
        assert_eq!(
            plan(&[sounds]),
            SubtitlePlan::Embedded(1),
            "better than none"
        );
        // What the director says is not what is said in the film.
        assert_eq!(
            plan(&[titled(1, "Commento del regista")]),
            SubtitlePlan::Download
        );
    }

    /// Regression: a commentary in the wanted language became the film's sound, and with it went
    /// the subtitles.
    #[test]
    fn a_commentary_is_never_the_films_sound() {
        let tracks = [
            audio(1, "eng", "", true),
            audio(2, "ita", "Commento del regista", false),
        ];
        assert_eq!(preferred_audio_track(&tracks, Some(1), "italian"), None);
        let subs = [sub(1, "ita", false)];
        let plan = auto_subtitle_plan(&tracks, &subs, Some("italian"), None);
        assert_eq!(plan, SubtitlePlan::Embedded(1));
        assert_eq!(track_tagged(&tracks, Some(1), "it"), None);
        // The language somebody chose before, whichever way the next file writes it.
        let next = [audio(1, "it", "", true), audio(2, "ja", "", false)];
        assert_eq!(track_tagged(&next, Some(1), "jpn"), Some(2));
        assert_eq!(track_tagged(&next, Some(2), "jpn"), None);
        assert!(same_tag("en-US", "eng") && !same_tag("", "") && !same_tag("ita", "eng"));
    }

    /// Regression: with both in a file nobody could have the Latin American sound.
    #[test]
    fn spanish_from_here_and_from_there_are_told_apart() {
        let two = [
            audio(1, "spa", "Castellano", true),
            audio(2, "spa", "Latino", false),
        ];
        assert_eq!(preferred_audio_track(&two, Some(1), "latino"), Some(2));
        assert_eq!(preferred_audio_track(&two, Some(2), "spanish"), Some(1));
        assert_eq!(preferred_audio_track(&two, Some(1), "spanish"), None);
        let tagged = [audio(1, "es-ES", "", true), audio(2, "es-419", "", false)];
        assert_eq!(preferred_audio_track(&tagged, Some(1), "latino"), Some(2));
        assert_eq!(preferred_audio_track(&tagged, Some(2), "spanish"), Some(1));
        // One that does not say which is better than the wrong one, and that better than none.
        let one = [
            audio(1, "eng", "", true),
            audio(2, "spa", "Castellano", false),
        ];
        assert_eq!(preferred_audio_track(&one, Some(1), "latino"), Some(2));
        let plain = [
            audio(1, "spa", "Castellano", true),
            audio(2, "spa", "", false),
        ];
        assert_eq!(preferred_audio_track(&plain, Some(1), "latino"), Some(2));
        // Languages that share nothing are as before.
        assert!(track_speaks("en-US", "", "english") && track_speaks("pt-BR", "", "portuguese"));
        assert_eq!(speaks("en-US", "", "english"), Speaks::Plainly);
    }
}
