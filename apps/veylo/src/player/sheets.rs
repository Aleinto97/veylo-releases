//! The player's sheets: Picture, Audio, Subtitles, Chapters, Speed, Sleep, Details and
//! Shortcuts rows, and the sheet that draws them.
use super::*;

/// What a Picture-sheet renderer or streaming control changes.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RenderAction {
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

/// HDR tone-mapping curves (`backend::Settings::rust_hdr_tone_map`).
pub(crate) const TONE_MAPS: [(&str, &str); 4] = [
    ("spline", word!("Spline")),
    ("bt2390", word!("BT.2390")),
    ("hable", word!("Hable")),
    ("reinhard", word!("Reinhard")),
];

pub(super) const TARGET_NITS_STEPS: [f32; 10] =
    [100., 150., 203., 250., 300., 400., 500., 600., 800., 1000.];

/// SDR output gamuts (`backend::Settings::rust_output_gamut`; the first one is `auto` too).
pub(crate) const OUTPUT_GAMUTS: [(&str, &str); 2] =
    [("bt709", word!("Rec.709")), ("p3", word!("Display P3"))];

pub(super) fn tone_map_display(key: &str) -> &'static str {
    TONE_MAPS
        .iter()
        .find(|(k, _)| *k == key.trim())
        .map_or(tr!("Spline"), |(_, l)| *l)
}

pub(super) fn output_gamut_display(key: &str) -> &'static str {
    OUTPUT_GAMUTS
        .iter()
        .find(|(k, _)| *k == key.trim())
        .map_or(tr!("Rec.709"), |(_, l)| *l)
}

pub(super) fn percent_label(v: f32) -> String {
    format!("{}%", (v.clamp(0., 1.) * 100.).round() as i32)
}

pub(super) fn apply_render_action(prefs: &mut RenderPrefs, act: RenderAction) -> String {
    match act {
        RenderAction::Sharpness(v) => {
            prefs.sharpness = (v * 10.).round().clamp(0., 10.) / 10.;
            tr!("Sharpness {}", percent_label(prefs.sharpness))
        }
        RenderAction::Deband(v) => {
            prefs.deband = (v * 10.).round().clamp(0., 10.) / 10.;
            tr!("Deband {}", percent_label(prefs.deband))
        }
        RenderAction::ToneMap(k) => {
            prefs.hdr_tone_map = k.to_owned();
            tr!("HDR tone map {}", say(tone_map_display(k)))
        }
        RenderAction::TargetNits(n) => {
            prefs.hdr_target_nits = n.clamp(80., 1000.);
            tr!("HDR target {} nits", prefs.hdr_target_nits.round() as i32)
        }
        RenderAction::DynamicPeak(on) => {
            prefs.dynamic_peak = on;
            if on {
                tr!("Dynamic peak on")
            } else {
                tr!("Dynamic peak off")
            }
            .to_owned()
        }
        RenderAction::ContrastRecovery(v) => {
            prefs.contrast_recovery = (v * 10.).round().clamp(0., 10.) / 10.;
            tr!(
                "Contrast recovery {}",
                percent_label(prefs.contrast_recovery)
            )
        }
        RenderAction::PerceptualGamut(on) => {
            prefs.perceptual_gamut = on;
            if on {
                tr!("Perceptual gamut on")
            } else {
                tr!("Perceptual gamut off")
            }
            .to_owned()
        }
        RenderAction::OutputGamut(k) => {
            prefs.output_gamut = k.to_owned();
            tr!("Output gamut {}", say(output_gamut_display(k)))
        }
        RenderAction::SsdCache(on) => {
            prefs.ssd_cache = on;
            tr!("Applies from the next source").to_owned()
        }
        RenderAction::ParallelHttp(on) => {
            prefs.parallel_http = on;
            tr!("Applies from the next source").to_owned()
        }
    }
}

/// Sleep timer state passed to [`sleep_rows`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SleepView {
    Minutes(u32, Duration),
    EndOfVideo,
}
/// What a sheet row does when it is picked. Rows are built from the frame's
/// state and their acts are applied after the sheet is drawn.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Act {
    Audio(u32),
    SubOff,
    Sub(u32),
    /// The file kept beside the film.
    SubBeside,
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
    pub(super) fn closes(&self) -> bool {
        matches!(
            self,
            Act::Audio(_)
                | Act::SubOff
                | Act::Sub(_)
                | Act::SubBeside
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
pub(super) enum Row {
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
pub(super) struct MenuRow {
    pub(super) label: String,
    pub(super) kind: Row,
}

impl MenuRow {
    pub(super) fn head(label: &str) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Head,
        }
    }
    pub(super) fn option(label: String, on: bool, act: Act) -> Self {
        Self::pick(label, None, on, act)
    }
    pub(super) fn pick(label: String, sub: Option<String>, on: bool, act: Act) -> Self {
        Self {
            label,
            kind: Row::Pick { on, sub, act },
        }
    }
    pub(super) fn step(label: &str, value: String, dec: Option<Act>, inc: Option<Act>) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Step { value, dec, inc },
        }
    }
    pub(super) fn toggle(label: &str, on: bool, act: Act) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Toggle { on, act },
        }
    }
    pub(super) fn swatches(label: &str, selected: CaptionColor) -> Self {
        Self {
            label: label.to_owned(),
            kind: Row::Swatches { selected },
        }
    }
    pub(super) fn line(key: &str, value: String) -> Self {
        Self {
            label: key.to_owned(),
            kind: Row::Line(value),
        }
    }
    pub(super) fn keys(keys: &str, what: &str) -> Self {
        Self {
            label: what.to_owned(),
            kind: Row::Keys(keys.to_owned()),
        }
    }
    pub(super) fn note(text: &str) -> Self {
        Self {
            label: text.to_owned(),
            kind: Row::Note,
        }
    }
    /// Rows that take keyboard and remote focus.
    pub(super) fn focusable(&self) -> bool {
        matches!(
            self.kind,
            Row::Pick { .. } | Row::Step { .. } | Row::Toggle { .. } | Row::Swatches { .. }
        )
    }
    pub(super) fn chosen(&self) -> bool {
        matches!(self.kind, Row::Pick { on: true, .. })
    }
    /// What tells it from the other rows wherever it stands: what it does, or its name. (Rows
    /// come and go above it while the panel is open.)
    fn identity(&self) -> (&str, u64) {
        let Row::Pick { act, .. } = &self.kind else {
            return (&self.label, 0);
        };
        let number = |i: usize| i as u64;
        match act {
            Act::Audio(id) => ("audio", u64::from(*id)),
            Act::Sub(id) => ("sub", u64::from(*id)),
            Act::SubOff => ("sub-off", 0),
            Act::SubBeside => ("sub-beside", 0),
            Act::Online(i) => ("online", number(*i)),
            Act::Source(i) => ("source", number(*i)),
            Act::Episode(i) => ("episode", number(*i)),
            Act::Clip(i) => ("clip", number(*i)),
            Act::Seek(at) => ("seek", at.to_bits()),
            Act::Speed(v) => ("speed", v.to_bits()),
            Act::Sleep(m) => ("sleep", m.map_or(0, u64::from)),
            _ => (&self.label, 1),
        }
    }
    /// How high it is, where that does not depend on its words (at a scale of 1).
    fn height(&self) -> Option<f32> {
        Some(match &self.kind {
            Row::Head => 32.,
            Row::Note => return None,
            Row::Line(_) => 28.,
            Row::Keys(_) => 34.,
            Row::Pick { sub, .. } => 2. + if sub.is_some() { 58. } else { 48. },
            Row::Step { .. } | Row::Toggle { .. } | Row::Swatches { .. } => 56.,
        })
    }
}
/// The place of the row that has the keys now that the one at `at` is gone: the one that came in
/// its place, or the nearest before it.
fn stands_in(rows: &[MenuRow], at: usize) -> Option<usize> {
    let takes = |i: &usize| rows.get(*i).is_some_and(MenuRow::focusable);
    let after = (at..rows.len()).find(takes);
    after.or_else(|| (0..at.min(rows.len())).rev().find(takes))
}

/// What the online subtitle search shows in the subtitle sheet.
pub(super) struct OnlineView {
    pub(super) status: Option<String>,
    /// `(index, label, selected)`.
    pub(super) results: Vec<(usize, String, bool)>,
    pub(super) languages: Vec<String>,
    pub(super) language: Option<String>,
}

/// A track's name: its language and title, whichever it has.
pub(super) fn track_label(lang: &str, title: &str, n: usize) -> String {
    let lang = lang.trim();
    let english = if lang.is_empty() || lang.eq_ignore_ascii_case("und") {
        String::new()
    } else {
        crate::engine::language_name(lang)
    };
    let lang = say(&english).to_owned();
    let title = title.trim();
    match (lang.is_empty(), title.is_empty()) {
        (true, true) => tr!("Track {n}"),
        (false, true) => lang,
        (true, false) => title.to_owned(),
        (false, false)
            if [&english, &lang]
                .iter()
                .any(|l| title.eq_ignore_ascii_case(l)) =>
        {
            lang
        }
        (false, false) => format!("{lang} · {title}"),
    }
}

pub(super) fn audio_codec_name(c: &AudioCodec) -> String {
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

pub(super) fn subtitle_codec_name(c: &SubtitleCodec) -> String {
    match c {
        SubtitleCodec::Srt => "SubRip".into(),
        SubtitleCodec::WebVtt => "WebVTT".into(),
        SubtitleCodec::Ass => "ASS".into(),
        SubtitleCodec::Tx3g => tr!("Timed text").into(),
        SubtitleCodec::Pgs => "PGS".into(),
        SubtitleCodec::VobSub => "VobSub".into(),
        SubtitleCodec::Unknown(s) => s.to_uppercase(),
    }
}

pub(super) fn channels_name(n: u16) -> String {
    match n {
        0 => String::new(),
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => tr!("{n} ch"),
    }
}

/// `v` moved `steps` times on a grid of `step`, kept within ±`max`.
pub(super) fn delay_step(v: f64, steps: i32, step: f64, max: f64) -> f64 {
    let v = if v.is_finite() { v } else { 0. };
    let grid = (v / step).round() + f64::from(steps);
    ((grid * step * 1000.).round() / 1000.).clamp(-max, max)
}

/// Both ends of a stepper: `None` where it cannot go further.
pub(super) fn step_acts(
    v: f64,
    step: f64,
    max: f64,
    make: fn(f64) -> Act,
) -> (Option<Act>, Option<Act>) {
    let down = delay_step(v, -1, step, max);
    let up = delay_step(v, 1, step, max);
    (
        (down < v - 1e-9).then(|| make(down)),
        (up > v + 1e-9).then(|| make(up)),
    )
}

pub(super) fn delay_ms(v: f64) -> String {
    let ms = (v * 1000.).round() as i64;
    if ms == 0 {
        "0 ms".into()
    } else {
        format!("{ms:+} ms")
    }
}

pub(super) fn delay_secs(v: f64) -> String {
    let tenths = (v * 10.).round() as i64;
    if tenths == 0 {
        "0.0 s".into()
    } else {
        format!("{:+.1} s", tenths as f64 / 10.)
    }
}

/// An LG plays Dolby surround itself, and only as it is in the file: whatever Veylo does to the
/// sound makes it stereo. Nothing else says so.
pub(super) fn dolby_note(s: &EngineState) -> Option<&'static str> {
    let track = s
        .audio_tracks
        .iter()
        .find(|t| Some(t.track_id) == s.selected_audio_id)?;
    let surround = matches!(track.codec, AudioCodec::Ac3 | AudioCodec::Eac3) && track.channels > 2;
    let as_is =
        !s.muted && s.volume == 1.0 && s.speed == 1.0 && s.audio_dsp == AudioDspSettings::default();
    surround.then_some(if as_is {
        tr!("Dolby surround is on. Any change here makes it stereo.")
    } else {
        tr!("In stereo now. Dolby surround needs normal speed, volume at 100% and everything here off.")
    })
}

/// Audio: the track (when there is a choice), volume up to 150 %, the
/// engine's Dialogue Boost, Night Mode and Spatial Audio, and the delay.
pub(super) fn audio_rows(s: &EngineState) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if s.audio_tracks.len() >= 2 {
        rows.push(MenuRow::head(tr!("Track")));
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
    rows.push(MenuRow::head(tr!("Sound")));
    if let Some(note) = dolby_note(s).filter(|_| cfg!(feature = "webos")) {
        rows.push(MenuRow::note(note));
    }
    let v = s.volume;
    rows.push(MenuRow::step(
        tr!("Volume"),
        format!("{}%", (v * 100.).round() as i64),
        (v > 1e-6).then(|| Act::Volume(volume_step(v, -1))),
        (v < MAX_VOLUME - 1e-6).then(|| Act::Volume(volume_step(v, 1))),
    ));
    let dsp = s.audio_dsp;
    let db = dsp.dialogue_boost_db;
    rows.push(MenuRow::step(
        tr!("Dialogue boost"),
        if db <= 0. {
            tr!("Off").into()
        } else {
            format!("+{} dB", db.round() as i32)
        },
        (db > 0.).then(|| Act::Boost((db - BOOST_STEP).max(0.))),
        (db < MAX_DIALOGUE_BOOST_DB)
            .then(|| Act::Boost((db + BOOST_STEP).min(MAX_DIALOGUE_BOOST_DB))),
    ));
    rows.push(MenuRow::toggle(
        tr!("Night mode"),
        dsp.night_mode,
        Act::Night(!dsp.night_mode),
    ));
    rows.push(MenuRow::toggle(
        tr!("Spatial audio"),
        dsp.spatial_audio,
        Act::Spatial(!dsp.spatial_audio),
    ));
    let rg = dsp
        .replay_gain_db
        .clamp(MIN_REPLAY_GAIN_DB, MAX_REPLAY_GAIN_DB);
    rows.push(MenuRow::step(
        "ReplayGain",
        if rg.abs() < 0.05 {
            tr!("Off").into()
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
        say(eq_preset_name(eq)).to_owned(),
        Some(Act::EqPreset(eq_preset_step(eq, -1))),
        Some(Act::EqPreset(eq_preset_step(eq, 1))),
    ));
    if eq.iter().any(|g| g.abs() > 0.05) {
        rows.push(MenuRow::option(
            tr!("Reset EQ").to_owned(),
            false,
            Act::EqPreset([0.0; 5]),
        ));
    }
    rows.push(MenuRow::head(tr!("Timing")));
    let (dec, inc) = step_acts(
        s.audio_delay_secs,
        AUDIO_DELAY_STEP,
        MAX_AUDIO_DELAY_SECS,
        Act::AudioDelay,
    );
    rows.push(MenuRow::step(
        tr!("Audio delay"),
        delay_ms(s.audio_delay_secs),
        dec,
        inc,
    ));
    if let Some(e) = &s.audio_error {
        rows.push(MenuRow::note(&playback::redact_message(e)));
    }
    rows
}

/// Subtitles: off, each track, the file `beside` the film (whether it is on) and the delay when
/// there is something to show; then the online search when the film is known.
pub(super) fn subtitle_rows(
    s: &EngineState,
    beside: Option<bool>,
    online: Option<&OnlineView>,
) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if !s.subtitle_tracks.is_empty() || s.has_external_subtitle || beside.is_some() {
        rows.push(MenuRow::head(tr!("Track")));
        // `SelectSubtitle(None)` keeps `subtitle_enabled`, and a disabled
        // track stays selected: both read as Off.
        let enabled = s.subtitle_enabled;
        let showing = enabled && (s.selected_subtitle_id.is_some() || s.using_external_subtitle);
        rows.push(MenuRow::option(
            tr!("Off").to_owned(),
            !showing,
            Act::SubOff,
        ));
        for (n, tr) in s.subtitle_tracks.iter().enumerate() {
            let mut sub = subtitle_codec_name(&tr.codec);
            if tr.forced {
                sub.push_str(" · ");
                sub.push_str(tr!("Forced"));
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
        if let Some(on) = beside {
            let name = tr!("The file beside the film").to_owned();
            rows.push(MenuRow::option(name, on, Act::SubBeside));
        }
        rows.push(MenuRow::head(tr!("Timing")));
        let (dec, inc) = step_acts(
            s.subtitle_delay_secs,
            SUBTITLE_DELAY_STEP,
            SUBTITLE_DELAY_MAX,
            Act::SubDelay,
        );
        rows.push(MenuRow::step(
            tr!("Subtitle delay"),
            delay_secs(s.subtitle_delay_secs),
            dec,
            inc,
        ));
    }
    if let Some(o) = online {
        rows.push(MenuRow::head(tr!("Online subtitles")));
        if !o.languages.is_empty() {
            let at = o
                .language
                .as_ref()
                .and_then(|l| o.languages.iter().position(|x| x == l))
                .map_or(0, |i| i + 1);
            let lang = |i: usize| Act::Lang((i > 0).then(|| o.languages[i - 1].clone()));
            rows.push(MenuRow::step(
                tr!("Language"),
                if at == 0 {
                    tr!("Any").to_owned()
                } else {
                    say(&o.languages[at - 1]).to_owned()
                },
                (at > 0).then(|| lang(at - 1)),
                (at < o.languages.len()).then(|| lang(at + 1)),
            ));
        }
        rows.push(MenuRow::option(
            tr!("Search online").to_owned(),
            false,
            Act::Search,
        ));
        if let Some(st) = &o.status {
            rows.push(MenuRow::note(st));
        }
        for (i, label, on) in &o.results {
            // From the sofa the release, which tells them apart, has a line of its own.
            let (name, release) = match label.split_once(" · ") {
                Some((l, r)) if crate::is_tv() => (l.to_owned(), Some(r.to_owned())),
                _ => (label.clone(), None),
            };
            rows.push(MenuRow::pick(name, release, *on, Act::Online(*i)));
        }
    }
    rows
}

/// The chapter playing at `pos`: the last one started by then.
pub(super) fn current_chapter(chapters: &[ChapterInfo], pos: f64) -> Option<usize> {
    chapters.iter().rposition(|c| c.start_secs <= pos + 0.25)
}

/// Where chapters start along the seek bar, as fractions. A chapter at the
/// very start or past the end has nothing to mark.
pub(super) fn chapter_marks(chapters: &[ChapterInfo], dur: f64) -> Vec<f32> {
    if !(dur.is_finite() && dur > 0.) {
        return Vec::new();
    }
    chapters
        .iter()
        .filter(|c| c.start_secs > 0.5 && c.start_secs < dur)
        .map(|c| (c.start_secs / dur) as f32)
        .collect()
}

/// No intro is longer (seconds), and no recap: a chapter of that name that is has the beginning of
/// the story in it.
const LONGEST_INTRO: f64 = 240.;
const LONGEST_RECAP: f64 = 360.;

/// Intro, recap and credits read from chapter names ("Opening", "Previously on", "End
/// Credits", ...): each runs to the next chapter's start, the last to the end.
pub(super) fn chapter_segments(chapters: &[ChapterInfo], dur: f64) -> Vec<Segment> {
    let known = dur.is_finite() && dur > 0.;
    let mut out = Vec::new();
    for (n, c) in chapters.iter().enumerate() {
        let name = c.title.trim().to_ascii_lowercase();
        let words: Vec<&str> = name
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let has = |w: &str| words.contains(&w);
        // "Intro End", "After the intro", "Post-credits scene": what comes after one.
        let after = has("after") || has("post") || has("mid") || has("scene");
        let over = after || has("end") || has("ends");
        let kind = if (has("recap") || name.starts_with("previously")) && !over {
            SegmentKind::Recap
        } else if (has("intro") || has("opening") || has("op")) && !over {
            SegmentKind::Intro
        } else if (has("credits") || has("ending") || has("ed") || has("outro")) && !after {
            SegmentKind::Credits
        } else {
            continue;
        };
        let end = chapters
            .get(n + 1)
            .map(|c| c.start_secs)
            .unwrap_or(if known { dur } else { f64::NAN });
        let longest = match kind {
            SegmentKind::Intro => LONGEST_INTRO,
            SegmentKind::Recap => LONGEST_RECAP,
            _ => f64::INFINITY,
        };
        let long = end - c.start_secs;
        if c.start_secs.is_finite() && end.is_finite() && long > 1. && long <= longest {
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
pub(super) fn active_skip(segments: &[Segment], pos: f64) -> Option<Segment> {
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
pub(super) fn skip_marks(segments: &[Segment], dur: f64) -> Vec<(f32, f32)> {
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

/// Whether the Up Next card is due at `pos`: in the credits, or in the last seconds. Where the
/// credits are followed by more of the story, once that begins.
pub(super) fn up_next_due(segments: &[Segment], pos: f64, dur: f64) -> bool {
    /// More than so many seconds after the credits are a scene.
    const SCENE: f64 = 20.;
    if !(dur.is_finite() && dur > 120.) {
        return false;
    }
    let due = |s: &Segment| if dur - s.end > SCENE { s.end } else { s.start };
    let credits = segments
        .iter()
        .any(|s| s.kind == SegmentKind::Credits && s.start > dur * 0.5 && pos >= due(s));
    credits || dur - pos <= UP_NEXT
}

/// One row per entry of a lineup sheet, picking `make(index)`.
pub(super) fn choice_rows(rows: Vec<choices::Row>, make: fn(usize) -> Act) -> Vec<MenuRow> {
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
pub(super) fn picture_rows(a: &Appearance, prefs: &RenderPrefs) -> Vec<MenuRow> {
    let look = |action: appearance::Action| a.can(action).then_some(Act::Look(action));
    let mut rows = vec![MenuRow::head(tr!("Levels"))];
    for adj in Adjust::ALL {
        rows.push(MenuRow::step(
            adj.label(),
            a.level_value(adj),
            look(appearance::Action::Adjust(adj, Step::Down)),
            look(appearance::Action::Adjust(adj, Step::Up)),
        ));
    }

    rows.push(MenuRow::head(tr!("Enhancement & HDR")));
    let sharp = prefs.sharpness.clamp(0., 1.);
    rows.push(MenuRow::step(
        tr!("Sharpness (CAS)"),
        percent_label(sharp),
        (sharp > 0.005).then(|| Act::Render(RenderAction::Sharpness((sharp - 0.1).max(0.)))),
        (sharp < 0.995).then(|| Act::Render(RenderAction::Sharpness((sharp + 0.1).min(1.)))),
    ));
    let deband = prefs.deband.clamp(0., 1.);
    rows.push(MenuRow::step(
        tr!("Deband"),
        percent_label(deband),
        (deband > 0.005).then(|| Act::Render(RenderAction::Deband((deband - 0.1).max(0.)))),
        (deband < 0.995).then(|| Act::Render(RenderAction::Deband((deband + 0.1).min(1.)))),
    ));
    let tm_idx = TONE_MAPS
        .iter()
        .position(|(k, _)| *k == prefs.hdr_tone_map.trim())
        .unwrap_or(0);
    rows.push(MenuRow::step(
        tr!("HDR tone map"),
        say(TONE_MAPS[tm_idx].1).to_owned(),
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
        tr!("HDR target"),
        tr!("{} nits", prefs.hdr_target_nits.round() as i32),
        (nits_idx > 0)
            .then(|| Act::Render(RenderAction::TargetNits(TARGET_NITS_STEPS[nits_idx - 1]))),
        (nits_idx + 1 < TARGET_NITS_STEPS.len())
            .then(|| Act::Render(RenderAction::TargetNits(TARGET_NITS_STEPS[nits_idx + 1]))),
    ));
    rows.push(MenuRow::toggle(
        tr!("Dynamic peak"),
        prefs.dynamic_peak,
        Act::Render(RenderAction::DynamicPeak(!prefs.dynamic_peak)),
    ));
    let cr = prefs.contrast_recovery.clamp(0., 1.);
    rows.push(MenuRow::step(
        tr!("Contrast recovery"),
        percent_label(cr),
        (cr > 0.005).then(|| Act::Render(RenderAction::ContrastRecovery((cr - 0.1).max(0.)))),
        (cr < 0.995).then(|| Act::Render(RenderAction::ContrastRecovery((cr + 0.1).min(1.)))),
    ));
    rows.push(MenuRow::toggle(
        tr!("Perceptual gamut (Oklab)"),
        prefs.perceptual_gamut,
        Act::Render(RenderAction::PerceptualGamut(!prefs.perceptual_gamut)),
    ));
    if !crate::playback::config::SYSTEM_MANAGES_COLOURS {
        let g_idx = OUTPUT_GAMUTS
            .iter()
            .position(|(k, _)| *k == prefs.output_gamut.trim())
            .unwrap_or(0);
        rows.push(MenuRow::step(
            tr!("Output gamut"),
            say(OUTPUT_GAMUTS[g_idx].1).to_owned(),
            Some(Act::Render(RenderAction::OutputGamut(
                OUTPUT_GAMUTS[(g_idx + OUTPUT_GAMUTS.len() - 1) % OUTPUT_GAMUTS.len()].0,
            ))),
            Some(Act::Render(RenderAction::OutputGamut(
                OUTPUT_GAMUTS[(g_idx + 1) % OUTPUT_GAMUTS.len()].0,
            ))),
        ));
    }

    rows.push(MenuRow::head(tr!("Scaling")));
    rows.push(MenuRow::toggle(
        tr!("High quality scaling"),
        a.picture.high_quality_scaling,
        Act::Look(appearance::Action::ToggleHighQualityScaling),
    ));
    if !a.picture.is_default() || !prefs.is_picture_default() {
        rows.push(MenuRow::option(
            tr!("Reset picture").to_owned(),
            false,
            Act::ResetAllPicture,
        ));
    }

    rows.push(MenuRow::head(tr!("Streaming")));
    // (A television keeps the stream in memory.)
    if !crate::is_tv() {
        rows.push(MenuRow::toggle(
            tr!("SSD ring cache (256 MiB)"),
            prefs.ssd_cache,
            Act::Render(RenderAction::SsdCache(!prefs.ssd_cache)),
        ));
    }
    rows.push(MenuRow::toggle(
        tr!("Parallel HTTP boost"),
        prefs.parallel_http,
        Act::Render(RenderAction::ParallelHttp(!prefs.parallel_http)),
    ));
    rows
}

/// Caption style in the subtitle sheet: size, position, 4 colour swatches, box and Reset.
pub(super) fn caption_rows(a: &Appearance) -> Vec<MenuRow> {
    let look = |action: appearance::Action| a.can(action).then_some(Act::Look(action));
    let mut rows = vec![
        MenuRow::head(tr!("Appearance")),
        MenuRow::step(
            tr!("Size"),
            a.caption_size_value(),
            look(appearance::Action::CaptionSize(Step::Down)),
            look(appearance::Action::CaptionSize(Step::Up)),
        ),
        // `−` raises the captions, `+` lowers them towards the edge.
        MenuRow::step(
            tr!("Position"),
            a.caption_position_value(),
            look(appearance::Action::CaptionPosition(Step::Down)),
            look(appearance::Action::CaptionPosition(Step::Up)),
        ),
        MenuRow::swatches(tr!("Colour"), a.captions.color),
        MenuRow::toggle(
            tr!("Background box"),
            a.captions.boxed,
            Act::Look(appearance::Action::ToggleCaptionBox),
        ),
    ];
    if a.captions != appearance::Captions::default() {
        rows.push(MenuRow::option(
            tr!("Reset subtitle style").to_owned(),
            false,
            Act::Look(appearance::Action::ResetCaptions),
        ));
    }
    rows
}

pub(super) fn chapter_rows(chapters: &[ChapterInfo], pos: f64, long: bool) -> Vec<MenuRow> {
    let current = current_chapter(chapters, pos);
    chapters
        .iter()
        .enumerate()
        .map(|(n, c)| {
            let title = c.title.trim();
            MenuRow::pick(
                if title.is_empty() {
                    tr!("Chapter {}", n + 1)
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

pub(super) fn speed_rows(speed: f64) -> Vec<MenuRow> {
    SPEEDS
        .iter()
        .map(|&v| {
            MenuRow::option(
                if v == 1. {
                    tr!("Normal").into()
                } else {
                    tr!("{v}×")
                },
                (speed - v).abs() < 0.01,
                Act::Speed(v),
            )
        })
        .collect()
}

/// "12 min", or seconds in the last minute.
pub(super) fn time_left(d: Duration) -> String {
    let secs = d.as_secs_f64().ceil() as u64;
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min", secs.div_ceil(60))
    }
}

/// `running`: countdown minutes + remaining duration, or end of current video.
pub(super) fn sleep_rows(running: Option<SleepView>) -> Vec<MenuRow> {
    let mut rows = vec![MenuRow::option(
        tr!("Off").to_owned(),
        running.is_none(),
        Act::Sleep(None),
    )];
    for m in SLEEP_MINUTES {
        let chosen = match running {
            Some(SleepView::Minutes(set, left)) if set == m => Some(left),
            _ => None,
        };
        rows.push(MenuRow::pick(
            tr!("{m} minutes"),
            chosen.map(|left| tr!("Pauses in {}", time_left(left))),
            chosen.is_some(),
            Act::Sleep(Some(m)),
        ));
    }
    rows.push(MenuRow::pick(
        tr!("End of current video").to_owned(),
        (running == Some(SleepView::EndOfVideo))
            .then(|| tr!("Stops when this video ends").to_owned()),
        running == Some(SleepView::EndOfVideo),
        Act::SleepEndOfVideo,
    ));
    rows
}

/// What is playing and how, with the stats overlay switch (key I).
pub(super) fn details_rows(s: &EngineState, title: &str, stats: bool) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    if !title.trim().is_empty() {
        rows.push(MenuRow::line(tr!("Title"), title.trim().to_owned()));
    }
    if s.duration_secs.is_finite() && s.duration_secs > 0. {
        rows.push(MenuRow::line(
            tr!("Runtime"),
            clock(s.duration_secs, s.duration_secs >= 3600.),
        ));
    }
    if s.width > 0 && s.height > 0 {
        let class = resolution_class(i64::from(s.width), i64::from(s.height));
        rows.push(MenuRow::line(
            tr!("Picture"),
            format!("{} × {} · {class}", s.width, s.height),
        ));
    }
    if !s.codec.is_empty() {
        let mut v = s.codec.to_uppercase();
        if s.video_fps > 0. {
            v.push_str(&format!(" · {:.3} fps", s.video_fps).replace(".000", ""));
        }
        rows.push(MenuRow::line(tr!("Video"), v));
    }
    if !s.pixel_format.is_empty() {
        let range = match s.transfer {
            TransferFunction::Sdr => "SDR",
            TransferFunction::Pq => "HDR10",
            TransferFunction::Hlg => "HLG",
        };
        rows.push(MenuRow::line(
            tr!("Format"),
            format!("{} · {range}", s.pixel_format),
        ));
    }
    if !s.hwdec.is_empty() {
        rows.push(MenuRow::line(tr!("Decoder"), s.hwdec.clone()));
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
        rows.push(MenuRow::line(tr!("Audio"), v));
    }
    if let Some(h) = s.http_stats.as_ref().filter(|h| h.throughput_bps > 0) {
        rows.push(MenuRow::line(
            tr!("Network"),
            format!("{:.1} Mbit/s", h.throughput_bps as f64 * 8. / 1e6),
        ));
    }
    if s.buffered_ahead_secs > 0. {
        rows.push(MenuRow::line(
            tr!("Buffer"),
            tr!("{:.0} s ahead", s.buffered_ahead_secs),
        ));
    }
    rows.push(MenuRow::line(
        tr!("Frames"),
        tr!(
            "{} decoded · {} dropped",
            s.decoded_frames,
            s.dropped_frames
        ),
    ));
    rows.push(MenuRow::toggle(tr!("Stats overlay"), stats, Act::Stats));
    rows.push(MenuRow::option(
        tr!("Playback diagnostics").to_owned(),
        false,
        Act::StatsExpanded,
    ));
    rows
}

/// The keys the player answers to, exactly as [`Session::show`] reads them.
pub(super) fn shortcut_rows() -> Vec<MenuRow> {
    [
        (tr!("Space / K"), tr!("Play or pause")),
        (tr!("Left / Right"), tr!("Back or forward 10 seconds")),
        ("J / L", tr!("Back or forward 10 seconds")),
        (tr!("Page Up / Page Down"), tr!("Previous or next chapter")),
        ("Home", tr!("Back to the start")),
        (
            tr!("S / Enter"),
            tr!("Skip intro or recap, or undo the skip"),
        ),
        ("N", tr!("Next episode or clip")),
        (
            tr!("Up / Down"),
            tr!("Show the controls and move between them"),
        ),
        ("Tab", tr!("Next control")),
        ("M", tr!("Mute")),
        ("C", tr!("Next subtitle track")),
        ("Z", tr!("Fit, fill, stretch")),
        ("F", tr!("Full screen")),
        (tr!("Double-click"), tr!("Full screen")),
        ("I", tr!("Stats overlay")),
        (tr!("Shift+I"), tr!("Expand or compact the stats HUD")),
        ("B", tr!("Set or clear A-B loop")),
        (".", tr!("Next frame while paused")),
        ("Esc", tr!("Close a panel, leave full screen, then go back")),
    ]
    .into_iter()
    .map(|(k, what)| MenuRow::keys(k, what))
    .collect()
}

pub(super) struct SheetOut {
    /// Acts picked this frame, in order.
    pub(super) acts: Vec<Act>,
    /// A choice was made or Close was pressed.
    pub(super) close: bool,
    /// A press landed outside the sheet and the button that opened it.
    pub(super) outside: bool,
}

pub(super) fn width_of(ctx: &egui::Context, s: &str, font: &egui::FontId) -> f32 {
    ctx.fonts_mut(|f| {
        f.layout_no_wrap(s.to_owned(), font.clone(), C::WHITE)
            .size()
            .x
    })
}

/// The one dense glass sheet: a title with Close, then rows that scroll.
/// Focus is trapped inside while it is open: Up/Down walk Close and the
/// rows, Tab cycles them, Left/Right step a focused stepper, and when focus
/// cannot move further the arrows scroll the body. It opens at the chosen row, and the row
/// with the keys never leaves the view.
#[allow(clippy::too_many_arguments)]
pub(super) fn sheet(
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
    let menu_id = egui::Id::unique("veylo-hud-menu");
    // OK held a moment too long opened the panel and must not press its first row too.
    ctx.input_mut(|i| {
        let held = |e: &egui::Event| {
            matches!(
                e,
                egui::Event::Key {
                    key: Key::Enter | Key::Space,
                    repeat: true,
                    ..
                }
            )
        };
        i.events.retain(|e| !held(e));
    });
    let row_id = |i: usize| menu_id.with(("row", rows[i].identity()));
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
    // A sheet that was not on screen the pass before is opening.
    let pass = ctx.cumulative_pass_nr();
    let opening = ctx.data_mut(|d| {
        let was = d.get_temp::<(String, u64)>(menu_id);
        d.insert_temp(menu_id, (title.to_owned(), pass));
        was.is_none_or(|(t, p)| t != title || p + 1 < pass)
    });
    let chosen = rows.iter().position(MenuRow::chosen);
    // The row with the keys may be gone (a "Reset" that was pressed): the one in its place has them.
    let stood_id = menu_id.with("stood");
    let stood = ctx.data(|d| d.get_temp::<usize>(stood_id));
    let gone = stood.filter(|_| *keyboard && !opening && current.is_none() && !*focus_row);
    if let Some(row) = gone.and_then(|at| stands_in(rows, at)) {
        focus_to = Some(row_id(row));
    } else if std::mem::take(focus_row) || entering {
        *keyboard = true;
        focus_to = Some(
            chosen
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
            );
            // A press right after a move comes before the new row holds that lock.
            m.move_focus(egui::FocusDirection::None);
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
    let stands = focus_to.or(focused);
    let stands = stands.and_then(|f| (0..rows.len()).find(|i| row_id(*i) == f));
    ctx.data_mut(|d| match stands {
        Some(at) => {
            d.insert_temp(stood_id, at);
        }
        None => {
            d.remove::<usize>(stood_id);
        }
    });
    // The row to bring into view, on the pass before it wears the focus: egui's `gained_focus`
    // never fires for a focus given after the rows were drawn.
    let reveal = focus_to.or_else(|| chosen.filter(|_| opening).map(row_id));

    let label_font = strong(15. * u);
    let small = strong(14. * u);
    // Measured once for a long list: its rows are the same as long as it is open.
    const LONG: usize = 80;
    let wide_id = menu_id.with("wide");
    let known = ctx.data(|d| d.get_temp::<(usize, f32, f32)>(wide_id));
    let known = known.filter(|(n, at, _)| rows.len() >= LONG && *n == rows.len() && *at == u);
    let measure = || {
        rows.iter()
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
            .fold(width_of(ctx, title, &head(20. * u)) + 100. * u, f32::max)
    };
    let need = known.map_or_else(measure, |k| k.2);
    ctx.data_mut(|d| d.insert_temp(wide_id, (rows.len(), u, need)));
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
                        tr!("Close"),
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
                        // Each panel keeps a place of its own.
                        .id_salt(menu_id.with(("body", title)))
                        .max_height(body_h)
                        // A held key would outrun a glide.
                        .animated(false)
                        .show(ui, |ui| {
                            if scroll != 0 {
                                ui.scroll_with_delta(egui::vec2(0., -48. * u * scroll as f32));
                            }
                            ui.add_space(8. * u);
                            let seen = ui.clip_rect();
                            for (i, row) in rows.iter().enumerate() {
                                let top = ui.cursor().min;
                                // One out of sight takes its room and no more, unless it has the
                                // keys: egui takes them from what is not there.
                                if let Some(h) = row.height().map(|h| h * u) {
                                    let hidden = top.y > seen.bottom() || top.y + h < seen.top();
                                    let id = row_id(i);
                                    let kept = focused == Some(id) || reveal == Some(id);
                                    if hidden && !kept {
                                        ui.allocate_space(egui::vec2(sheet_w, h));
                                        continue;
                                    }
                                }
                                if let Some(a) = sheet_row(ui, hud, row, row_id(i), sheet_w) {
                                    close |= a.closes();
                                    acts.push(a);
                                }
                                if reveal == Some(row_id(i)) {
                                    // With what is next to it: a heading, or half a row.
                                    let room = egui::vec2(0., 40. * u);
                                    let r = egui::Rect::from_min_max(top, ui.cursor().min);
                                    let align = opening.then_some(egui::Align::Center);
                                    ui.scroll_to_rect(r.expand2(room), align);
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
pub(super) fn step_button(
    p: &egui::Painter,
    r: egui::Rect,
    hot: bool,
    on: Option<C>,
    enabled: bool,
) -> C {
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
pub(super) fn sheet_row(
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
                egui::WidgetInfo::selected(egui::Role::RadioButton, true, *on, &row.label)
            });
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
                    egui::Role::Slider,
                    true,
                    format!("{}: {value}", row.label),
                )
            });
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
                egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, &row.label)
            });
            let p = ui.painter();
            let round = 16. * u;
            let hot = resp.hovered() || resp.has_focus();
            p.rect_filled(r, round, white(if hot { 0.08 } else { 0.04 }));
            let text = if *on { tr!("On") } else { tr!("Off") };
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
                    egui::Role::RadioGroup,
                    true,
                    format!("{}: {}", row.label, selected.label()),
                )
            });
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
                        egui::Role::RadioButton,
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
pub(super) fn sleep_badge(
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

pub(super) fn clock(t: f64, long: bool) -> String {
    let t = if t.is_finite() { t.max(0.) as u64 } else { 0 };
    if long {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}
