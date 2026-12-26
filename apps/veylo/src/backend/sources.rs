//! Sources: what the add-ons offer for a video, the Play order (quality, HDR, size, your audio
//! language), the probe that checks the best candidates, and the lists fetched ahead of Play.
use super::*;
use rustmedia_media_proxy::is_public_header;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceKind {
    Direct,
    Torrent,
    External,
}

#[derive(Clone, PartialEq)]
pub struct Source {
    pub addon: String,
    pub name: String,
    pub description: String,
    pub url: String,
    pub filename: String,
    /// Declared size in bytes, or the add-on's own size text; None when absent (never estimated).
    pub size: Option<String>,
    pub size_bytes: Option<u64>,
    pub declared_size: bool,
    /// The size written in the add-on's label (💾), apart from the declared one.
    pub labelled_bytes: Option<u64>,
    /// The torrent is a season pack (its name is a season, not an episode), even when the
    /// file name is the one episode that plays.
    pub pack: bool,
    pub quality: Option<&'static str>,
    pub hdr: Option<&'static str>,
    pub kind: SourceKind,
    pub headers: Vec<(String, String)>,
    /// name, title, description and filename together: what the play order reads.
    pub label: String,
    /// No line of the release names the title being played (an add-on's loose match: "Call Me by
    /// Your Name" for "Your Name"): such sources go after every one that does.
    pub off_title: bool,
    /// The picture the file's own header declares, once Play's check has read it: its size and
    /// HDR then outrank what the label claims.
    pub picture: Option<crate::tracks::Picture>,
    /// Number of main audio tracks read from the container header (used to discount multi-dub bloat).
    pub audio_tracks_count: Option<u8>,
    /// 0-based container audio track indices flagged as commentary / audio description during probing.
    pub extra_audio_tracks: Vec<usize>,
    /// Video codec read from the container header ("av1", "hevc", "avc"), when available.
    pub video_codec: Option<&'static str>,
    /// Whether the file's own tracks have the audio language asked for; None while they are
    /// unread or untagged (its label is then all there is to go by).
    pub in_language: Option<bool>,
}

/// A source's `url` and request `headers` carry add-on and debrid credentials: `{:?}` (panic
/// messages, `dbg!`, assertion failures) shows only their shape, never their values.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("addon", &self.addon)
            .field("name", &self.name)
            .field("filename", &self.filename)
            .field("size_bytes", &self.size_bytes)
            .field("pack", &self.pack)
            .field("quality", &self.quality)
            .field("hdr", &self.hdr)
            .field("kind", &self.kind)
            .field("url", &format_args!("[redacted {} bytes]", self.url.len()))
            .field(
                "headers",
                &format_args!("[redacted {} headers]", self.headers.len()),
            )
            .field("off_title", &self.off_title)
            .finish_non_exhaustive()
    }
}

/// Full metadata and playback context passed to Autoplay so it can match localized titles,
/// pick the right language (with the original language as fallback), reject
/// hidden trailers/extras by runtime, and fit the stream bitrate to the current connection.
#[derive(Clone, Debug, Default)]
pub struct AutoplayContext {
    /// Display title plus original/localized alternate titles (free metadata prioritized).
    pub titles: Vec<String>,
    /// Release year for movies, first-air year for series (None when unknown).
    pub year: Option<i32>,
    /// Episodes in the season for season-pack size splitting.
    pub pack_episodes: Option<usize>,
    /// Expected duration in seconds (free metadata / Cinemeta / TVmaze / TMDB) for pre-probe
    /// bitrate estimation and hidden trailer/clip rejection.
    pub expected_seconds: Option<f64>,
    /// Preferred audio language key (Settings' `stream_language`).
    pub preferred_language: Option<String>,
    /// Film/show's original language key, used as fallback when preferred language isn't present.
    pub original_language: Option<String>,
    /// Requested `(season, episode)` for series streams.
    pub episode_code: Option<(i64, i64)>,
    /// The requested episode's own title, when known: an episode called "Behind the Scenes" is
    /// still the episode, not an extra.
    pub episode_title: Option<String>,
    /// When true, autoplay never silently plays an off-title source (only exact title matches).
    pub strict_title: bool,
    /// IMDb id to look the title up by in `preferred_language`, when that isn't English: releases
    /// in that language carry its title ("Il Padrino"), which must not read as another film.
    pub localized_lookup: Option<String>,
    /// The title itself, while `expected_seconds` is unknown: Play then looks its length up.
    pub length_lookup: Option<Media>,
    /// The line's measurement, the same one for everything a press of Play checks.
    pub(super) line: Option<std::sync::Arc<LineCheck>>,
}

/// How long after Play is pressed the title's name in your language may still be waited for. The
/// add-ons are asked at the same time and usually take longer.
const LOCALIZED_TITLE_WAIT: Duration = Duration::from_millis(3500);
/// And how much longer once there is a release to play without it.
const LOCALIZED_TITLE_MOMENT: Duration = Duration::from_millis(600);

impl AutoplayContext {
    /// Adds the titles a release in the preferred language may be named by.
    pub(super) fn add_titles(&mut self, found: Vec<String>) {
        // Without a display title nothing is matched by name: keep it so.
        if self.titles.is_empty() {
            return;
        }
        for t in found {
            if !self.titles.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                self.titles.push(t);
            }
        }
    }

    pub fn simple(title: &str, year: Option<i32>, pack_episodes: Option<usize>) -> Self {
        Self {
            titles: if title.trim().is_empty() {
                Vec::new()
            } else {
                vec![title.to_owned()]
            },
            year,
            pack_episodes,
            preferred_language: stream_language(),
            strict_title: !title.trim().is_empty(),
            ..Self::default()
        }
    }
}

static_re!(qual_2160, r"(?i)(?:\b|_)(?:2160p|4k)(?:\b|_)");
static_re!(qual_uhd, r"(?i)(?:\b|_)uhd(?:\b|_)");
static_re!(qual_1440, r"(?i)(?:\b|_)1440p(?:\b|_)");
static_re!(qual_1080, r"(?i)(?:\b|_)(?:1080p|fhd)(?:\b|_)");
static_re!(qual_720, r"(?i)(?:\b|_)720p(?:\b|_)");
static_re!(qual_sd, r"(?i)(?:\b|_)(?:576p|480p|360p|240p)(?:\b|_)");

pub(super) fn find_quality(text: &str) -> Option<&'static str> {
    // "1080p.UHD.BluRay" is made from the 4K disc and is no 4K itself.
    let smaller = || {
        [qual_1440(), qual_1080(), qual_720()]
            .iter()
            .any(|q| q.is_match(text))
    };
    if qual_2160().is_match(text) || qual_uhd().is_match(text) && !smaller() {
        Some("4K")
    } else if qual_1440().is_match(text) {
        Some("1440p")
    } else if qual_1080().is_match(text) {
        Some("1080p")
    } else if qual_720().is_match(text) {
        Some("720p")
    } else if qual_sd().is_match(text) {
        Some("SD")
    } else {
        None
    }
}

pub(super) fn find_hdr(text: &str) -> Option<&'static str> {
    match hdr_tier(text) {
        3 => Some("HDR10+"),
        2 => Some("HDR"),
        1 => Some("DV"),
        _ => None,
    }
}

/// "4.2 GiB": a size in bytes as the player shows it.
pub fn file_size_label(bytes: u64) -> String {
    binary_size(bytes as f64)
}

pub(super) fn binary_size(bytes: f64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i >= 3 {
        format!("{v:.1} {}", units[i])
    } else {
        format!("{v:.0} {}", units[i])
    }
}

static_re!(hdr10_plus, r"(?i)\bHDR10(?:\+|[ ._-]?PLUS\b|P\b)");
static_re!(hdr_any, r"(?i)\b(?:HDR10|HDR|HLG)\b");
static_re!(dolby_vision, r"(?i)\b(?:DV|DOVI|DOLBY[ ._-]?VISION)\b");
static_re!(remux, r"(?i)REMUX\b");
static_re!(
    bluray,
    r"(?i)\b(?:BLU[ ._-]?RAY|BDRIP|BRRIP|BDREMUX|BD(?:25|50|66|100))\b"
);
static_re!(web_dl, r"(?i)\bWEB(?:[ ._-]?DL)?\b");
static_re!(web_rip, r"(?i)\bWEB[ ._-]?RIP\b");
static_re!(
    low_source,
    r"(?i)\b(?:HDTV|PDTV|DVDRIP|DVDSCR|HDCAM|CAM|TS|HDTS|TELESYNC|TC|SCREENER)\b"
);
// Filmed or copied in a cinema, pre-release screener, or hardcoded foreign-sub leak: never Play's
// choice, whatever resolution the name claims ("1080p TS" / "1080p HDTS" is a camera copy).
// Container extensions (`.ts`, `.mkv`, `.mp4`, ...) are stripped before testing so MPEG-TS
// `.ts` filenames are never confused with Telesync (`TS`) release tags.
static_re!(
    video_ext_suffix,
    r"(?i)\.(?:mkv|mp4|ts|m2ts|mts|avi|mov|webm|wmv|flv|mpg|mpeg)(?:$|[\s\]\)])"
);
static_re!(
    cinema_copy,
    r"(?i)\b(?:HD[ ._-]?CAM|CAM[ ._-]?RIP|CAM|HD[ ._-]?TS|TS|TELESYNC|HD[ ._-]?TC|TELECINE|DVD[ ._-]?SCR|SCREENER|WORKPRINT|R5|KORSUB|HARD[ ._-]?SUB(?:S|BED)?|HC[ ._-]?(?:HDRIP|WEBRIP|WEB|1080P|720P|2160P|X264|X265))\b"
);
static_re!(
    extra_clip,
    r"(?i)\b(?:TRAILER|TEASER|FEATURETTE|DELETED[ ._-]?SCENES?|BEHIND[ ._-]?THE[ ._-]?SCENES|MAKING[ ._-]?OF|BONUS[ ._-]?FEATURES?|NCOP|NCED)\b"
);
static_re!(
    season_ep_tag,
    r"(?i)\bS(\d{1,2})[ ._-]?E(\d{1,3})(?:(?:[ ._-]?[-–][ ._-]?E?|[ ._-]?E)(\d{1,3}))?\b"
);
static_re!(
    anime_ep_tag,
    r"(?i)(?:[ _-]-[ _-]|_)(\d{2,3})(?:v\d)?(?:[ _\-\[\(]|$)"
);
static_re!(av1, r"(?i)\bAV1\b");
// Resolution or HDR made up after the fact: AI upscales and SDR regraded to HDR.
static_re!(
    upscaled,
    r"(?i)(?:\b|_)(?:AI[ ._-]?)?UPSCALE(?:D|S)?(?:\b|_)|\bUPSCL\b|\bAI[ ._-]?(?:ENHANCED|REMASTER(?:ED)?)\b|\bREGRADED?\b|\bSDR[ ._-]?TO[ ._-]?HDR\b|\bFAKE[ ._-]?HDR\b"
);
static_re!(hevc, r"(?i)\b(?:HEVC|[HX][ ._-]?265)\b");
static_re!(avc, r"(?i)\b(?:AVC|[HX][ ._-]?264)\b");
static_re!(
    episode_mark,
    r"(?i)\bS\d{1,2}[ ._-]?E\d{1,3}\b|\b\d{1,2}x\d{2,3}\b|\bEP?[ ._-]?\d{2,3}\b"
);
static_re!(
    season_pack,
    r"(?i)\bS\d{1,2}\b|\b(?:SEASONS?|STAGION[EI])[ ._-]?\d|\bCOMPLETE\b"
);
// "The.Matrix.Complete.Edition.1999": a film's edition name, not a complete-series pack.
static_re!(
    complete_edition,
    r"(?i)\bCOMPLETE[ ._-]+(?:EDITION|CUT|VERSION|REMASTER(?:ED)?|UNCUT|DIRECTORS?|EXTENDED|THEATRICAL|MOVIE|FILM)\b"
);
// A date-stamped daily show ("Show.2024.05.12") is an episode without SxxEyy.
static_re!(
    air_date,
    r"\b(?:19|20)\d{2}[ ._-](?:0[1-9]|1[0-2])[ ._-](?:0[1-9]|[12]\d|3[01])\b"
);
static_re!(release_year, r"\b(?:19|20)\d{2}\b");
static_re!(html_tag, "<[^>]+>");
static_re!(
    multi_audio,
    r"(?i)\b(?:MULTI|DUAL)(?:[ ._-]?AUDIO)?\b|\bMULTi\b"
);
// Release tags used by Torrentio, AIOStreams and their upstream scrapers.
static_re!(
    stereo_video,
    r"(?i)\b(?:3[ .-]?D|(?:H(?:ALF)?|F(?:ULL)?)[ .-]?(?:SBS|OU|TAB)|SIDE[ .-]BY[ .-]SIDE|TOP[ .-](?:AND[ .-])?BOTTOM|OVER[ .-]UNDER|STEREOSCOPIC)\b"
);
static_re!(stereo_tag, r"(?i)\b(?:SBS|TAB)\b");

pub(super) fn is_3d(label: &str) -> bool {
    let label = label.replace('_', ".");
    // (On an episode SBS is the channel it was on.)
    stereo_video().is_match(&label)
        || stereo_tag().is_match(&label) && !episode_mark().is_match(&label)
}

static_re!(size_label, r"(?i)(?:💾\s*)?(\d[\d.,]*)\s*([KMGT]i?B)\b");

/// HDR10+ (3), HDR10/HDR/HLG (2), Dolby Vision alone (1), SDR (0); "DV HDR10" counts as HDR10.
pub(super) fn hdr_tier(text: &str) -> u8 {
    if hdr10_plus().is_match(text) {
        3
    } else if hdr_any().is_match(text) {
        2
    } else if dolby_vision().is_match(text) {
        1
    } else {
        0
    }
}
/// Remux (4), WEB-DL (3), WEBRip (2), unlabelled (1), HDTV/DVD/cam (0); a Blu-ray re-encode is None.
pub(super) fn source_tier(text: &str) -> Option<u8> {
    if remux().is_match(text) {
        Some(4)
    } else if bluray().is_match(text) {
        None
    } else if web_rip().is_match(text) {
        Some(2)
    } else if web_dl().is_match(text) {
        Some(3)
    } else if is_low_source(text) {
        Some(0)
    } else {
        Some(1)
    }
}

/// The label with container extensions (`.mkv`, `.mp4`, `.ts`...) taken out, so an MPEG-TS `.ts`
/// file is never read as a Telesync `TS` tag.
pub(super) fn without_video_ext(label: &str) -> std::borrow::Cow<'_, str> {
    video_ext_suffix().replace_all(label, " ")
}

/// HDTV / DVD rip / cam style tags in the release name (extension aside).
pub(super) fn is_low_source(label: &str) -> bool {
    low_source().is_match(&without_video_ext(label))
}
pub(super) fn codec_tier(text: &str) -> u8 {
    if av1().is_match(text) {
        3
    } else if hevc().is_match(text) {
        2
    } else if avc().is_match(text) {
        1
    } else {
        0
    }
}

pub(super) fn effective_codec_tier(s: &Source) -> u8 {
    match s.video_codec {
        Some("av1") => 3,
        Some("hevc") => 2,
        Some("avc") => 1,
        _ => codec_tier(&s.label),
    }
}

pub(super) fn is_cinema_copy(label: &str) -> bool {
    cinema_copy().is_match(&without_video_ext(label))
}

/// True when `s` is a non-feature extra (trailer, featurette, making-of, anime NCOP/NCED)
/// and the requested title itself doesn't contain that word.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn is_extra_clip(s: &Source, titles: &[String]) -> bool {
    is_extra_clip_for(s, titles, None)
}

/// `is_extra_clip`, also exempting the requested episode's own title ("Behind the Scenes" the
/// episode is not a bonus feature).
pub(super) fn is_extra_clip_for(
    s: &Source,
    titles: &[String],
    episode_title: Option<&str>,
) -> bool {
    extra_clip().is_match(&s.label)
        && !titles.iter().any(|t| extra_clip().is_match(t))
        && !episode_title.is_some_and(|t| extra_clip().is_match(t))
}

/// True when a stream explicitly names a different episode than `(want_s, want_e)`.
/// For season packs, still validates `s.filename` when present so a mis-mapped episode file is caught.
pub(super) fn wrong_episode(s: &Source, want: (i64, i64)) -> bool {
    if s.pack && s.filename.is_empty() {
        return false;
    }
    let hay = if !s.filename.is_empty() {
        s.filename.as_str()
    } else {
        s.description.lines().next().unwrap_or("")
    };
    let mut found_any = false;
    for cap in season_ep_tag().captures_iter(hay) {
        let Ok(season) = cap[1].parse::<i64>() else {
            continue;
        };
        let Ok(ep_start) = cap[2].parse::<i64>() else {
            continue;
        };
        let ep_end = cap
            .get(3)
            .and_then(|m| m.as_str().parse::<i64>().ok())
            .filter(|&e| e >= ep_start)
            .unwrap_or(ep_start);
        found_any = true;
        if season == want.0 && (ep_start..=ep_end).contains(&want.1) {
            return false;
        }
    }
    if found_any {
        return true;
    }
    // Anime bare episode numbers like `[Group] Show - 06 (1080p).mkv` or `Show_06_[2160p].mp4`.
    if want.0 == 1 {
        let stripped = video_ext_suffix().replace_all(hay, "");
        let mut found_ep = false;
        for cap in anime_ep_tag().captures_iter(&stripped) {
            let Ok(ep) = cap[1].parse::<i64>() else {
                continue;
            };
            if !(1..=500).contains(&ep) || matches!(ep, 264 | 265 | 480) {
                continue;
            }
            found_ep = true;
            if ep == want.1 {
                return false;
            }
        }
        if found_ep {
            return true;
        }
    }
    false
}

/// The size in the add-on's label ("💾 45.3 GB" preferred): text as written, and bytes.
pub(super) fn labelled_size(text: &str) -> Option<(String, u64)> {
    let all: Vec<_> = size_label()
        .captures_iter(text)
        .filter(|c| c[1].chars().any(|d| ('1'..='9').contains(&d)))
        .collect();
    let c = all
        .iter()
        .find(|c| c[0].starts_with('💾'))
        .or(all.first())?;
    let raw = &c[1];
    let number: f64 = (if raw.contains('.') {
        raw.replace(',', "")
    } else {
        raw.replace(',', ".")
    })
    .parse()
    .ok()?;
    let unit = c[2].to_uppercase();
    let power = "BKMGTPE".find(unit.chars().next()?).unwrap_or(0) as i32;
    let base: f64 = if unit.contains('I') { 1024.0 } else { 1000.0 };
    Some((
        format!("{} {}", raw, &c[2]),
        (number * base.powi(power)) as u64,
    ))
}

pub(super) fn source_of(addon: &str, v: &Value) -> Source {
    let hints = &v["behaviorHints"];
    let (name, description) = (
        s(v, "name"),
        [s(v, "description"), s(v, "title")]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
    );
    let filename = s(hints, "filename");
    let url = s(v, "url");
    let kind = if !s(v, "infoHash").is_empty() {
        SourceKind::Torrent
    } else if url.starts_with("https://") || url.starts_with("http://") {
        SourceKind::Direct
    } else {
        SourceKind::External
    };
    let label = format!(
        "{name} {} {} {filename}",
        s(v, "title"),
        s(v, "description")
    );
    let headers = hints["proxyHeaders"]["request"]
        .as_object()
        .map(|h| {
            h.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    let declared = hints["videoSize"]
        .as_u64()
        .or_else(|| hints["videoSize"].as_str().and_then(|x| x.parse().ok()))
        .filter(|b| *b > 0);
    let labelled = labelled_size(&format!(
        "{}\n{}\n{}",
        s(v, "title"),
        s(v, "description"),
        s(v, "name")
    ));
    // Add-ons write the torrent's name on its own line (the file name, if any, on another).
    let pack_text = complete_edition()
        .replace_all(
            &format!("{name}\n{}\n{}", s(v, "title"), s(v, "description")),
            " ",
        )
        .into_owned();
    let pack_label = complete_edition().replace_all(&label, " ");
    let pack = pack_text
        .lines()
        .any(|line| season_pack().is_match(line) && !episode_mark().is_match(line))
        || (!episode_mark().is_match(&pack_label) && season_pack().is_match(&pack_label));
    Source {
        addon: addon.to_owned(),
        name,
        description,
        filename,
        size: declared
            .map(|b| binary_size(b as f64))
            .or_else(|| labelled.as_ref().map(|l| l.0.clone())),
        size_bytes: declared.or(labelled.as_ref().map(|l| l.1)),
        declared_size: declared.is_some(),
        labelled_bytes: labelled.as_ref().map(|l| l.1),
        pack,
        quality: find_quality(&label),
        hdr: find_hdr(&label),
        kind,
        headers,
        url: if kind == SourceKind::Direct {
            url
        } else {
            String::new()
        },
        label,
        off_title: false,
        picture: None,
        audio_tracks_count: None,
        extra_audio_tracks: Vec::new(),
        video_codec: None,
        in_language: None,
    }
}

pub(super) fn quality_rank(q: Option<&str>) -> u8 {
    match q {
        Some("4K") => 0,
        Some("1440p") => 1,
        Some("1080p") => 2,
        Some("720p") => 3,
        Some("SD") => 4,
        _ => 5,
    }
}

/// Every installed stream add-on's sources for one video, best declared quality first; add-on order kept within a quality.
pub async fn sources(kind: &str, video_id: &str) -> Result<(Vec<Source>, Vec<String>)> {
    sources_within(kind, video_id, None, None)
        .await
        .map(|(list, failed, _)| (list, failed))
}

/// Keep the provider and probe work on the backend runtime, with the caller owning its lifetime.
async fn on_source_runtime<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    let runtime = RUNTIME.get().context("Backend not started")?;
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn_on(work, runtime.handle());
    tasks
        .join_next()
        .await
        .expect("source task")
        .map_err(|error| anyhow!("Background source task failed: {error}"))
}

/// How long Play waits for the slower add-ons once one has answered with sources it can play.
pub(super) const ADDON_GRACE: Duration = Duration::from_secs(6);
/// The same once a file that hardly anything can beat was found (`settles_the_search`): the
/// add-ons that answer promptly still count.
pub(super) const ADDON_GRACE_SETTLED: Duration = Duration::from_millis(2500);
/// The same when only add-ons are missing that lately missed the whole wait, twice in a row.
pub(super) const ADDON_GRACE_DOWN: Duration = Duration::from_secs(1);
const DOWN_AFTER: u8 = 2;
/// How long an add-on counts as down after it last kept Play waiting.
const DOWN_FOR: Duration = Duration::from_secs(5 * 60);

/// Add-ons that kept Play waiting for nothing, by link (memory only): how often in a row, and when.
static MISSED: Mutex<Option<HashMap<String, (u8, std::time::Instant)>>> = Mutex::new(None);

fn addon_is_down(url: &str) -> bool {
    MISSED.lock().is_ok_and(|m| {
        m.as_ref()
            .and_then(|m| m.get(url))
            .is_some_and(|(n, at)| *n >= DOWN_AFTER && at.elapsed() < DOWN_FOR)
    })
}

fn note_addon(url: &str, answered: bool) {
    let Ok(mut guard) = MISSED.lock() else { return };
    let missed = guard.get_or_insert_default();
    if answered {
        missed.remove(url);
        return;
    }
    missed.retain(|_, (_, at)| at.elapsed() < DOWN_FOR);
    let entry = missed
        .entry(url.to_owned())
        .or_insert((0, std::time::Instant::now()));
    *entry = (entry.0.saturating_add(1), std::time::Instant::now());
}

/// What Play and the add-ons it is waiting for tell each other.
pub(super) struct Early {
    /// Each add-on's sources as they come, while others are still answering.
    pub sources: tokio::sync::mpsc::UnboundedSender<Vec<Source>>,
    /// Play already checked a file that `settles_the_search`.
    pub settled: std::sync::Arc<tokio::sync::Notify>,
}

/// `sources`, but with `grace` the answer comes that long after the first add-on with a playable
/// source, without waiting for an add-on that is slow or down (the core waits up to 30 s each).
/// The flag says whether every add-on asked answered (false when `grace` left slower ones out).
pub(super) async fn sources_within(
    kind: &str,
    video_id: &str,
    grace: Option<Duration>,
    early: Option<Early>,
) -> Result<(Vec<Source>, Vec<String>, bool)> {
    let request = json!({"op":"streams_targets","type":kind,"id":video_id});
    let targets = on_source_runtime(async move { backend().core.execute(request).await }).await??;
    let targets: Vec<Value> = targets["targets"].as_array().cloned().unwrap_or_default();
    let (mut out, failed, complete) = ask_addons(kind, video_id, targets, grace, early).await?;
    out.sort_by_key(|x| (x.kind != SourceKind::Direct, quality_rank(x.quality)));
    Ok((out, failed, complete))
}

/// One round of `sources_within`: these add-ons' sources, the ones that failed, and
/// whether all of them answered.
pub(super) async fn ask_addons(
    kind: &str,
    video_id: &str,
    targets: Vec<Value>,
    grace: Option<Duration>,
    early: Option<Early>,
) -> Result<(Vec<Source>, Vec<String>, bool)> {
    let (kind, id) = (kind.to_owned(), video_id.to_owned());
    let (groups, complete) = on_source_runtime(async move {
        let mut jobs = tokio::task::JoinSet::new();
        let urls: Vec<String> = targets.iter().map(|t| s(t, "addon_url")).collect();
        let mut waiting: HashSet<usize> = (0..urls.len()).collect();
        for (i, t) in targets.into_iter().enumerate() {
            let request = json!({"op":"streams","type":kind,"id":id,"addon_url":t["addon_url"]});
            jobs.spawn(async move {
                (
                    i,
                    s(&t, "addon_name"),
                    backend().core.execute(request).await,
                )
            });
        }
        let mut groups: Vec<(usize, Value)> = Vec::new();
        let mut first_answer: Option<tokio::time::Instant> = None;
        let mut settled = false;
        let mut complete = true;
        let found = early.as_ref().map(|e| e.settled.clone());
        loop {
            let wait = if waiting.iter().all(|i| addon_is_down(&urls[*i])) {
                ADDON_GRACE_DOWN
            } else if settled {
                ADDON_GRACE_SETTLED
            } else {
                ADDON_GRACE
            };
            let deadline = first_answer.zip(grace).map(|(at, g)| at + g.min(wait));
            let next = tokio::select! {
                biased;
                next = jobs.join_next() => next,
                _ = async { found.as_ref().unwrap().notified().await }, if found.is_some() && !settled => {
                    settled = true;
                    continue;
                }
                _ = tokio::time::sleep_until(deadline.unwrap_or_else(tokio::time::Instant::now)), if deadline.is_some() => {
                    complete = false;
                    break;
                }
            };
            let Some(done) = next else { break };
            let Ok((i, name, answer)) = done else {
                continue;
            };
            waiting.remove(&i);
            note_addon(&urls[i], true);
            match answer {
                Ok(v) => {
                    for g in v["groups"].as_array().into_iter().flatten() {
                        let playable = g["streams"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|st| s(st, "url").starts_with("http"));
                        if playable {
                            first_answer.get_or_insert_with(tokio::time::Instant::now);
                        }
                        if let Some(early) =
                            early.as_ref().filter(|_| playable && !jobs.is_empty())
                        {
                            let addon = s(g, "addon_name");
                            let _ = early.sources.send(
                                g["streams"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .map(|st| source_of(&addon, st))
                                    .collect(),
                            );
                        }
                        groups.push((i, g.clone()));
                    }
                }
                Err(_) => groups.push((
                    i,
                    json!({"addon_name": name, "streams": [], "error": "unavailable"}),
                )),
            }
        }
        // Add-ons still answering are left out. They may go on for a little longer: one that is
        // only slow is not down, and the core keeps its answer for the next time.
        if !complete {
            for i in &waiting {
                note_addon(&urls[*i], false);
            }
            tokio::spawn(tokio::time::timeout(ADDON_GRACE, async move {
                while let Some(done) = jobs.join_next().await {
                    let Ok((i, _, Ok(v))) = done else { continue };
                    let failed = v["groups"]
                        .as_array()
                        .is_none_or(|g| g.iter().any(|g| g.get("error").is_some()));
                    if !failed {
                        note_addon(&urls[i], true);
                    }
                }
            }));
        }
        groups.sort_by_key(|(i, _)| *i);
        (
            groups.into_iter().map(|(_, g)| g).collect::<Vec<Value>>(),
            complete,
        )
    })
    .await?;
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for g in &groups {
        let addon = s(g, "addon_name");
        if g.get("error").is_some() {
            failed.push(addon.clone());
        }
        out.extend(
            g["streams"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|st| source_of(&addon, st)),
        );
    }
    Ok((out, failed, complete))
}

/// Size of the one file that plays. Of a season pack some add-ons (AIOStreams) give the whole
/// torrent's size as the file's, others (Torrentio) the episode's own: it is split among the
/// season's episodes only where one alone cannot be as large. A declared size that is not the
/// labelled one is the file's own. `None` too where the season's length is not known.
pub fn episode_size(src: &Source, pack_episodes: Option<usize>) -> Option<u64> {
    let size = src.size_bytes?;
    if !src.pack || size <= largest_episode(src) {
        return Some(size);
    }
    let n = pack_episodes.filter(|n| *n > 1);
    if src.declared_size {
        if let Some(label) = src.labelled_bytes.filter(|l| *l > 0) {
            if (size as f64 - label as f64).abs() / label as f64 > 0.1 {
                return Some(size);
            }
        }
    }
    n.map(|n| size / n as u64)
}

/// More bytes than an episode of an hour has in the best release of its kind.
fn largest_episode(src: &Source) -> u64 {
    let remux = source_tier(&src.label) == Some(4);
    let gb = match (src.quality, remux) {
        (Some("4K"), true) => 50,
        (Some("4K"), false) => 18,
        (_, true) => 20,
        _ => 7,
    };
    gb * 1_000_000_000
}

/// Play order: 2D direct sources of 1080p or more only (unlabelled ones after every labelled one);
/// HDR before SDR, then 4K > 1440p > 1080p (a file too small for its resolution counts as a
/// 1080p, see `picture_class`), then biggest file (per episode for season packs),
/// remux > WEB-DL > WEBRip > other, HDR10+ > HDR > SDR, then AV1 > H.265 > H.264.
/// Dolby-Vision-only files (usually profile 5, wrong colours without a DV decoder) come last;
/// AI upscales and SDR regraded to HDR after every native file.
/// Torrents, external links and anything under 1080p never.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn play_order(sources: &[Source], pack_episodes: Option<usize>) -> Vec<Source> {
    let language = stream_language();
    play_order_for(sources, pack_episodes, language.as_deref())
}

pub(super) static STREAM_LANGUAGE: Mutex<Option<String>> = Mutex::new(None);
pub(super) fn set_stream_language(language: Option<String>) {
    if let Ok(mut l) = STREAM_LANGUAGE.lock() {
        *l = language;
    }
}

/// The preferred audio language (a `crate::addons::LANGUAGES` key), None for any.
pub fn stream_language() -> Option<String> {
    STREAM_LANGUAGE.lock().ok().and_then(|l| l.clone())
}

/// The language codes a file's tracks use for an audio-language setting, in mpv's `alang`
/// order (ISO 639-1, then -2/B and -2/T).
pub fn track_codes(key: &str) -> &'static [&'static str] {
    crate::addons::language(key).map_or(&[], |l| l.codes)
}

/// Whether a track's language tag is the setting's language ("ita", "it", "it-IT" for Italian).
/// Also for subtitle add-on codes: "pob" is Portuguese, "spl" Latin-American Spanish.
pub fn track_in_language(code: &str, key: &str) -> bool {
    let code = code.trim().to_lowercase().replace('_', "-");
    if code.is_empty() {
        return false;
    }
    let base = code.split('-').next().unwrap_or("");
    let named = crate::engine::language_name(&code);
    track_codes(key).iter().any(|c| {
        *c == code
            || (!c.contains('-') && *c == base && key != "latino")
            || (key == "latino" && code.starts_with("es-") && code != "es-es")
    }) || named == subtitle_language_of(key)
        || (key == "portuguese" && named == "Portuguese (Brazil)")
}

/// `play_order` with a preferred audio language, in three tiers, each in the usual order:
/// sources tagged with it (flag, name or release tag, multi-audio included); then untagged or
/// multi-language ones; then those tagged only with other languages (an Italian-only release
/// when you chose English). English is mostly untagged, so for English the first two are one.
/// Within a tier: Real-Debrid sources first, then the free web add-ons' (NoTorrent, Absolute
/// Cinema); a free web link marked as a trial goes last, as it may stop partway.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn play_order_for(
    sources: &[Source],
    pack_episodes: Option<usize>,
    language: Option<&str>,
) -> Vec<Source> {
    let lang = language.and_then(crate::addons::language);
    let mut out: Vec<Source> = sources.iter().filter(|s| playable(s)).cloned().collect();
    out.sort_by_cached_key(|s| order_key(s, episode_size(s, pack_episodes).unwrap_or(0), lang));
    out
}

static_re!(sample_clip, r"(?i)(?:\b|_)SAMPLE(?:\b|_)");

/// Extensions that are never directly playable video streams (archives, disc images, text/subtitles).
fn non_video_filename(name: &str) -> bool {
    let ext = name
        .rsplit('.')
        .next()
        .filter(|_| name.contains('.'))
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "iso"
            | "rar"
            | "zip"
            | "7z"
            | "tar"
            | "gz"
            | "nfo"
            | "txt"
            | "srt"
            | "sub"
            | "idx"
            | "exe"
            | "jpg"
            | "jpeg"
            | "png"
    )
}

/// What Play may choose: a direct 2D video link, not labelled under 1080p (nor an unlabelled DVD rip
/// or TV capture), never a cinema copy / telesync / screener, and never an archive, disc image, or tiny sample clip.
pub(super) fn playable(s: &Source) -> bool {
    let low = match s.quality {
        Some(q) => quality_rank(Some(q)) > 2,
        None => is_low_source(&s.label),
    };
    let bad_file = !s.filename.is_empty() && non_video_filename(&s.filename);
    let tiny_sample =
        sample_clip().is_match(&s.label) && s.size_bytes.is_some_and(|b| b < 200_000_000);
    s.kind == SourceKind::Direct
        && !is_3d(&s.label)
        && !low
        && !is_cinema_copy(&s.label)
        && !bad_file
        && !tiny_sample
}

/// The language tier one source ranks in (smaller plays first), shared by the pre-probe order, the
/// unified key and the post-probe ranker so they can never disagree:
/// 0 = in your language (its tracks say so, or its label does, or it is untagged English);
/// 1 = untagged / multi-language while you chose another language;
/// 2 = only in other languages by its label, or its tracks lack yours but have the title's original;
/// 3 = its tracks lack yours and the original language too.
pub(super) fn lang_tier(
    lang: Option<&crate::addons::Language>,
    audio: AudioVerdict,
    has_original_lang: bool,
    label: &str,
) -> u8 {
    match (lang, audio) {
        (None, _) => 0,
        (Some(_), Some((true, _))) => 0,
        (Some(l), None) => {
            if l.matches(label) {
                0
            } else if other_language_only(label, l.key) {
                2
            } else {
                u8::from(l.key != "english")
            }
        }
        (Some(_), Some((false, _))) => {
            if has_original_lang {
                2
            } else {
                3
            }
        }
    }
}

pub(super) type OrderKey = (
    bool,
    u8,
    bool,
    u8,
    bool,
    bool,
    bool,
    std::cmp::Reverse<(bool, u8, bool, u64, i16, u8, u8)>,
);

/// Connection bitrate ceiling for autoplay: None means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct BandwidthBudget {
    pub max_encode_mbps: Option<f64>,
    pub max_remux_mbps: Option<f64>,
}

impl BandwidthBudget {
    pub(super) fn unlimited() -> Self {
        Self {
            max_encode_mbps: None,
            max_remux_mbps: None,
        }
    }

    pub(super) fn from_settings(cap: Option<u32>, measured_mbps: Option<f64>) -> Self {
        match cap {
            Some(0) => Self::unlimited(),
            Some(c) => {
                let c = f64::from(c);
                Self {
                    max_encode_mbps: Some(c),
                    max_remux_mbps: Some(c),
                }
            }
            None => match measured_mbps {
                Some(m) if m > 0.0 => Self {
                    // Leave 15% network headroom and account for VBR scene peaks (1.45x encodes, 1.65x remux).
                    max_encode_mbps: Some((m * 0.85 / 1.45).max(4.0)),
                    max_remux_mbps: Some((m * 0.85 / 1.65).max(4.0)),
                },
                _ => Self::unlimited(),
            },
        }
    }

    pub(super) fn current() -> Self {
        Self::from_settings(max_bitrate_mbps(), connection_mbps())
    }
}

/// Estimated or verified average bitrate (Mbps) for a source.
pub fn estimated_avg_mbps(s: &Source, size: u64, expected_seconds: Option<f64>) -> Option<f64> {
    if size == 0 {
        return None;
    }
    let episode = s.pack || episode_mark().is_match(&s.label);
    let secs = s
        .picture
        .and_then(|p| p.seconds)
        .or(expected_seconds)
        .unwrap_or(if episode { 2700.0 } else { 6600.0 });
    (secs > 0.0).then_some(size as f64 * 8.0 / secs / 1e6)
}

/// True when the source's average bitrate exceeds the current connection/manual budget.
pub(super) fn exceeds_budget(
    s: &Source,
    size: u64,
    expected_seconds: Option<f64>,
    budget: BandwidthBudget,
) -> bool {
    let cap = if source_tier(&s.label) == Some(4) {
        budget.max_remux_mbps
    } else {
        budget.max_encode_mbps
    };
    let Some(cap) = cap else { return false };
    estimated_avg_mbps(s, size, expected_seconds).is_some_and(|mbps| mbps > cap)
}

/// Codec- and multi-dub-adjusted size used to compare visual quality fairly within a resolution tier.
/// Remuxes keep a lossless-source weight; bloated multi-dub encodes discount extra audio tracks;
/// HEVC and AV1 encodes get a modest efficiency boost over H.264.
pub(super) fn effective_size(s: &Source, size: u64) -> u64 {
    if size == 0 {
        return 0;
    }
    if source_tier(&s.label) == Some(4) {
        return size.saturating_mul(115) / 100;
    }
    let extra_tracks = s.audio_tracks_count.unwrap_or(1).saturating_sub(1) as u64;
    let audio_bloat = (extra_tracks * 350_000_000).min(size / 2);
    let video_bytes = size.saturating_sub(audio_bloat);
    let factor = match effective_codec_tier(s) {
        3 => 115, // AV1
        2 => 110, // HEVC
        _ => 100, // AVC / unknown
    };
    video_bytes.saturating_mul(factor) / 100
}

/// The HDR scale Play ranks a file by: its header's where Play's check read one that says,
/// else its label's. HDR10+ lives in the frames, so a label's HDR10+ stands over a header's HDR.
pub(super) fn verified_hdr_tier(s: &Source) -> u8 {
    let label = hdr_tier(&s.label);
    match s.picture.and_then(|p| p.hdr_tier()) {
        Some(2) if label == 3 => 3,
        Some(t) => t,
        None => label,
    }
}

/// The resolution Play ranks a file by: its label's, or 1080p's when the file is too small to
/// carry it (a 2 GB "4K" film is a heavy re-encode: among the 1080p files its size decides). An
/// episode (S01E02, or a season pack's share) needs less than a film. Unknown sizes keep their
/// label's class.
pub(super) fn picture_class(s: &Source, size: u64) -> u8 {
    let class = 5 - quality_rank(s.quality);
    // With the file's real length the bitrate decides (about what the size floors mean for a
    // two-hour film or a 45-minute episode).
    if let Some(seconds) = s.picture.and_then(|p| p.seconds).filter(|_| size > 0) {
        let mbps = size as f64 * 8.0 / seconds / 1e6;
        let floor = match s.quality {
            Some("4K") => 3.0,
            Some("1440p") => 2.0,
            _ => 0.0,
        };
        return if mbps < floor {
            class.min(5 - quality_rank(Some("1080p")))
        } else {
            class
        };
    }
    let episode = s.pack || episode_mark().is_match(&s.label);
    let floor: u64 = match (s.quality, episode) {
        (Some("4K"), false) => 3_000_000_000,
        (Some("4K"), true) => 1_000_000_000,
        (Some("1440p"), false) => 2_000_000_000,
        (Some("1440p"), true) => 700_000_000,
        _ => 0,
    };
    if size > 0 && size < floor {
        class.min(5 - quality_rank(Some("1080p")))
    } else {
        class
    }
}

/// Whether the current display natively decodes Dolby Vision (cached cheaply per call).
fn screen_supports_dv() -> bool {
    #[cfg(test)]
    {
        false
    }
    #[cfg(not(test))]
    {
        crate::display::screen().is_some_and(|s| s.dolby_vision)
    }
}

/// The largest picture a decoder takes, either way round (0: no known limit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaxPicture {
    pub width: u32,
    pub height: u32,
}

// Built by `set_decode_caps`' caller, which this app does not have yet: Play ranks as if every
// codec decoded in hardware.
#[allow(dead_code)]
impl MaxPicture {
    pub const ANY: Self = Self {
        width: 0,
        height: 0,
    };

    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Whether a `w` x `h` picture fits (an unknown size on either side fits).
    pub fn fits(self, w: u32, h: u32) -> bool {
        if self.width == 0 || self.height == 0 || w == 0 || h == 0 {
            return true;
        }
        (w <= self.width && h <= self.height) || (w <= self.height && h <= self.width)
    }

    /// The larger of two limits (no limit beats any).
    pub fn larger(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) if a == Self::ANY || b == Self::ANY => Some(Self::ANY),
            (Some(a), Some(b)) => Some(
                if u64::from(b.width) * u64::from(b.height)
                    > u64::from(a.width) * u64::from(a.height)
                {
                    b
                } else {
                    a
                },
            ),
            (a, b) => a.or(b),
        }
    }
}

/// How this device's native player decodes one video codec: through a hardware decoder or a
/// software one, for 8-bit and 10-bit pictures, up to which size. None: it can't. A 10-bit
/// decoder decodes 8-bit pictures too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodecDecode {
    pub hardware: Option<MaxPicture>,
    pub hardware_10bit: Option<MaxPicture>,
    pub software: Option<MaxPicture>,
    pub software_10bit: Option<MaxPicture>,
}

#[allow(dead_code)]
impl CodecDecode {
    /// A hardware decoder for every picture.
    pub const HARDWARE: Self = Self {
        hardware: Some(MaxPicture::ANY),
        hardware_10bit: Some(MaxPicture::ANY),
        software: None,
        software_10bit: None,
    };

    fn takes(
        limit_8bit: Option<MaxPicture>,
        limit_10bit: Option<MaxPicture>,
        ten_bit: bool,
        w: u32,
        h: u32,
    ) -> bool {
        limit_10bit.is_some_and(|l| l.fits(w, h))
            || (!ten_bit && limit_8bit.is_some_and(|l| l.fits(w, h)))
    }
}

/// What this device's native player decodes (set from a decoder probe through `set_decode_caps`;
/// VP9 and other codecs are not ranked by it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeCaps {
    pub h264: CodecDecode,
    pub hevc: CodecDecode,
    pub av1: CodecDecode,
}

#[allow(dead_code)]
impl DecodeCaps {
    /// Every codec in hardware: ranks exactly like unknown capabilities.
    pub const ALL_HARDWARE: Self = Self {
        h264: CodecDecode::HARDWARE,
        hevc: CodecDecode::HARDWARE,
        av1: CodecDecode::HARDWARE,
    };

    /// The same decoders with hardware decoding switched off (the player's hwdec setting).
    pub fn software_only(self) -> Self {
        let sw = |c: CodecDecode| CodecDecode {
            hardware: None,
            hardware_10bit: None,
            ..c
        };
        Self {
            h264: sw(self.h264),
            hevc: sw(self.hevc),
            av1: sw(self.av1),
        }
    }
}

/// How a source's video would be decoded here; Play ranks hardware before software and
/// anything the native player can't decode after every source it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DecodePath {
    Hardware,
    Software,
    Unsupported,
}

#[allow(dead_code)]
static DECODE_CAPS: std::sync::RwLock<Option<DecodeCaps>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static TEST_DECODE_CAPS: std::cell::Cell<Option<DecodeCaps>> = const { std::cell::Cell::new(None) };
}

/// What the native player decodes on this device; None (unknown, or no native player) keeps
/// Play's order as if every codec decoded in hardware.
#[allow(dead_code)] // not called yet: nothing probes the decoders for Play's ranking
pub fn set_decode_caps(caps: Option<DecodeCaps>) {
    *DECODE_CAPS.write().unwrap_or_else(|e| e.into_inner()) = caps;
}

/// The decode capabilities Play ranks by (tests: this thread's own, so they never race).
pub fn decode_caps() -> Option<DecodeCaps> {
    #[cfg(test)]
    {
        TEST_DECODE_CAPS.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        *DECODE_CAPS.read().unwrap_or_else(|e| e.into_inner())
    }
}

static_re!(
    ten_bit_tag,
    r"(?i)(?:\b|_)(?:10[ ._-]?BITS?|HI10P?|MAIN[ ._-]?10)(?:\b|_)"
);

/// Whether a source's video is 10-bit: any HDR or Dolby Vision picture is, and so is a release
/// tagged 10bit / Hi10P. Untagged SDR counts as 8-bit.
pub(super) fn is_ten_bit(s: &Source) -> bool {
    verified_hdr_tier(s) >= 1
        || dolby_vision().is_match(&s.label)
        || ten_bit_tag().is_match(&s.label)
}

/// A source's picture size: its header's, else its label's resolution (0 x 0: unknown).
fn picture_size(s: &Source) -> (u32, u32) {
    if let Some(p) = s.picture.filter(|p| p.width > 0 && p.height > 0) {
        return (p.width, p.height);
    }
    match s.quality {
        Some("4K") => (3840, 2160),
        Some("1440p") => (2560, 1440),
        Some("1080p") => (1920, 1080),
        Some("720p") => (1280, 720),
        Some("SD") => (720, 576),
        _ => (0, 0),
    }
}

/// How `caps` would decode a source's video: an unknown codec or unknown capabilities count as
/// hardware, so they never move a source.
pub fn decode_path(s: &Source, caps: Option<&DecodeCaps>) -> DecodePath {
    let Some(caps) = caps else {
        return DecodePath::Hardware;
    };
    let codec = match effective_codec_tier(s) {
        3 => caps.av1,
        2 => caps.hevc,
        1 => caps.h264,
        _ => return DecodePath::Hardware,
    };
    let ten_bit = is_ten_bit(s);
    let (w, h) = picture_size(s);
    if CodecDecode::takes(codec.hardware, codec.hardware_10bit, ten_bit, w, h) {
        DecodePath::Hardware
    } else if CodecDecode::takes(codec.software, codec.software_10bit, ten_bit, w, h) {
        DecodePath::Software
    } else {
        DecodePath::Unsupported
    }
}

/// The Play-order sort key of one source whose file is `size` bytes: smaller plays first.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(super) fn order_key(s: &Source, size: u64, lang: Option<&crate::addons::Language>) -> OrderKey {
    order_key_for(s, size, lang, screen_supports_dv())
}

pub(super) fn order_key_for(
    s: &Source,
    size: u64,
    lang: Option<&crate::addons::Language>,
    dolby_vision_screen: bool,
) -> OrderKey {
    let tier = lang_tier(lang, None, false, &s.label);
    let provider = u8::from(s.label.to_uppercase().contains("FREE TRIAL"));
    let hdr = verified_hdr_tier(s);
    // Dolby Vision alone (typically profile 5) ranks below SDR on screens without native DV,
    // because without a DV decoder its colours are wrong; on a native DV panel it ranks with HDR.
    let dv_penalty = hdr == 1 && !dolby_vision_screen;
    let is_hdr = hdr >= 2 || (hdr == 1 && dolby_vision_screen);
    let hdr_rank = match hdr {
        1 if dolby_vision_screen => 2,
        1 => 0,
        0 => 1,
        t => t,
    };
    // A file the native player can't decode goes after every one it can; within one picture
    // class a hardware-decoded file beats a software-decoded one.
    let decode = decode_path(s, decode_caps().as_ref());
    // An upscale or regrade goes after every native file: its 4K and HDR are made up, its size padding.
    (
        s.off_title,
        tier,
        decode == DecodePath::Unsupported,
        provider,
        dv_penalty,
        upscaled().is_match(&s.label),
        s.quality.is_none(),
        std::cmp::Reverse((
            is_hdr,
            picture_class(s, size),
            decode == DecodePath::Hardware,
            effective_size(s, size),
            source_tier(&s.label).map_or(-1, i16::from),
            hdr_rank,
            effective_codec_tier(s),
        )),
    )
}

/// Unified quality tie-breaker: sources that fit the connection rank highest-quality first;
/// if every source exceeds the connection budget, lowest-bitrate goes first (bucketed in 5 Mbps
/// bands so a 1 Mbps difference never beats primary-language audio) so playback won't stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QualityOrder {
    /// (HDR, picture class, hardware-decoded, size group), not primary remux, unverified, finer quality.
    Fit(
        std::cmp::Reverse<(bool, u8, bool, u64)>,
        bool,
        bool,
        std::cmp::Reverse<(u64, i16, u8, u8)>,
    ),
    /// Bitrate band, software-decoded, not primary remux, size, codec.
    OverBudget(u64, bool, bool, u64, std::cmp::Reverse<u8>),
}

/// One unified total order used for pre-probe optimism, wave early-stop, and final post-probe
/// selection. `off_title` and connection fit can never be overridden by size.
/// (off_title, language tier, undecodable, over budget, trial, DV-only, upscaled, unlabelled,
/// quality). The language tier comes before the budget: an estimate of burst bitrate (VBR peaks,
/// an assumed runtime) must never put a wrong-language file ahead of one in your language; within
/// one language tier a file the native player can decode beats one it can't, and a file that fits
/// the connection still beats one that doesn't.
pub(super) type UnifiedKey = (bool, u8, bool, bool, u8, bool, bool, bool, QualityOrder);

#[allow(clippy::too_many_arguments)]
pub(super) fn unified_key(
    s: &Source,
    size: u64,
    audio: AudioVerdict,
    has_original_lang: bool,
    lang: Option<&crate::addons::Language>,
    expected_seconds: Option<f64>,
    budget: BandwidthBudget,
    dolby_vision_screen: bool,
    remux_group_size: Option<u64>,
) -> UnifiedKey {
    let over = exceeds_budget(s, size, expected_seconds, budget);
    let lang_tier = lang_tier(lang, audio, has_original_lang, &s.label);
    let provider = u8::from(s.label.to_uppercase().contains("FREE TRIAL"));
    let hdr = verified_hdr_tier(s);
    let dv_penalty = hdr == 1 && !dolby_vision_screen;
    let is_hdr = hdr >= 2 || (hdr == 1 && dolby_vision_screen);
    let hdr_rank = match hdr {
        1 if dolby_vision_screen => 2,
        1 => 0,
        0 => 1,
        t => t,
    };
    let eff = effective_size(s, size);
    let decode = decode_path(s, decode_caps().as_ref());
    let quality = if over {
        let mbps_bucket = estimated_avg_mbps(s, size, expected_seconds)
            .map_or(u64::MAX, |m| (m / 5.0).floor() as u64);
        let not_primary_remux = remux_group_size.is_some() && !matches!(audio, Some((true, true)));
        QualityOrder::OverBudget(
            mbps_bucket,
            decode == DecodePath::Software,
            not_primary_remux,
            size,
            std::cmp::Reverse(effective_codec_tier(s)),
        )
    } else {
        // Group near-identical encodes (within 50 MB) so a container-verified file (audio + picture read)
        // wins cleanly over an unverified twin of virtually identical size.
        let group_size = remux_group_size.unwrap_or_else(|| {
            if eff >= 50_000_000 {
                (eff / 50_000_000) * 50_000_000
            } else {
                eff
            }
        });
        let not_primary_remux = remux_group_size.is_some() && !matches!(audio, Some((true, true)));
        let unverified = s.picture.is_none() && audio.is_none();
        QualityOrder::Fit(
            std::cmp::Reverse((
                is_hdr,
                picture_class(s, size),
                decode == DecodePath::Hardware,
                group_size,
            )),
            not_primary_remux,
            unverified,
            std::cmp::Reverse((
                eff,
                source_tier(&s.label).map_or(-1, i16::from),
                hdr_rank,
                effective_codec_tier(s),
            )),
        )
    };
    (
        s.off_title,
        lang_tier,
        decode == DecodePath::Unsupported,
        over,
        provider,
        dv_penalty,
        upscaled().is_match(&s.label),
        s.quality.is_none(),
        quality,
    )
}

/// Optimistic lower-bound key for an unprobed source (assuming its audio turns out to match your
/// language where its label leaves that open, while respecting its declared size, resolution, HDR,
/// and connection budget). One that says nothing of its audio is English, or has several languages
/// and says that.
pub(super) fn optimistic_key(
    s: &Source,
    size: u64,
    lang: Option<&crate::addons::Language>,
    expected_seconds: Option<f64>,
    budget: BandwidthBudget,
    dolby_vision_screen: bool,
) -> UnifiedKey {
    let optimistic_audio = lang.and_then(|l| {
        let open = l.key == "english" && !other_language_only(&s.label, l.key);
        let may_have_it = open || l.matches(&s.label) || multi_audio().is_match(&s.label);
        may_have_it.then_some((true, true))
    });
    unified_key(
        s,
        size,
        optimistic_audio,
        false,
        lang,
        expected_seconds,
        budget,
        dolby_vision_screen,
        None,
    )
}

/// The source's label names the Audio-language setting's language (flag, name or release tag).
pub fn claims_language(s: &Source) -> bool {
    stream_language()
        .and_then(|l| crate::addons::language(&l))
        .is_some_and(|l| l.matches(&s.label))
}

/// A label tagged with some language other than `key`, and not as a multi-language release.
pub(super) fn other_language_only(label: &str, key: &str) -> bool {
    !multi_audio().is_match(label)
        && crate::addons::LANGUAGES
            .iter()
            .any(|l| l.key != key && l.matches(label))
}

/// The automatic choice: the source that plays, the others to try next ("Another source"),
/// and why nothing played when nothing did. Without a `best`, `rest` holds what could not be
/// checked in time: worth opening all the same.
#[derive(Clone, Debug, Default)]
pub struct Pick {
    pub best: Option<Source>,
    pub rest: Vec<Source>,
    pub debrid: Option<String>,
    /// The chosen file has the audio language asked for: its tracks say so, or its label while
    /// they are unread. True when no language was asked for.
    pub in_language: bool,
}

/// Wave probing limits: smaller waves prevent debrid 429 bursts while mirror failover inside each
/// wave task recovers broken/uncached links without waiting for a second wave.
pub(super) const PROBE_FIRST: usize = 6;
pub(super) const PROBE_NEXT: usize = 4;
pub(super) const PROBE_MAX: usize = 16;
pub(super) const PROBE_BUDGET: Duration = Duration::from_millis(3000);
/// Hard wall-clock ceiling when every candidate is failing/rate-limited so Play never hangs.
pub(super) const PROBE_EMPTY_BUDGET: Duration = Duration::from_secs(7);
/// One probe's limit, and tier-aware grace windows once a working source is found.
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(7);
pub(super) const PROBE_GRACE_HIGH: Duration = Duration::from_millis(2000);
pub(super) const PROBE_GRACE_SAME: Duration = Duration::from_millis(700);
/// A link silent for this long no longer keeps others from being checked: while nothing works
/// more of them are asked beside it, and it gives up its turn at its add-on.
pub(super) const PROBE_PATIENCE: Duration = Duration::from_millis(1500);
/// Maximum mirrors tried sequentially inside a single wave task when mirror #1 fails.
pub(super) const MAX_MIRRORS_PER_GROUP: usize = 3;
/// A debrid service that is "still fetching" a file often has it a moment later (of 11 such files 5
/// worked within six seconds): the best of them are asked again after this pause, so many times.
pub const FETCHING_PAUSE: Duration = Duration::from_millis(1500);
const FETCHING_ASKS: u8 = 2;
const FETCHING_FIRST: usize = 8;
/// While nothing in your language works for this long, the best two others are checked as well.
const PROBE_ASIDE_AFTER: Duration = Duration::from_millis(2500);
/// What a check reads at most to measure the line, for how long, and how much longer where a
/// connection has a long way and is still getting up to speed.
pub(super) const SPEED_BURST_BYTES: usize = 1536 * 1024;
pub(super) const SPEED_BURST_TIME: Duration = Duration::from_millis(360);
pub(super) const SPEED_BURST_MAX_TIME: Duration = Duration::from_millis(720);

/// Play's automatic choice with full metadata context (localized titles, runtime, original
/// language, audio language, episode validation, and connection-aware bitrate fitting).
pub async fn autoplay_for(kind: &str, video_id: &str, mut ctx: AutoplayContext) -> Pick {
    let started = std::time::Instant::now();
    dev_log("autoplay: start");
    ctx.line = Some(line_check());
    let localized = ctx
        .localized_lookup
        .clone()
        .zip(ctx.preferred_language.clone())
        .zip(RUNTIME.get())
        .map(|((imdb, lang), rt)| rt.spawn(async move { localized_titles(&imdb, &lang).await }));
    // Played straight from a card the title's length isn't known yet. It tells an extra from the
    // film or episode, and `confirmed_same_film` needs it.
    let length = ctx
        .length_lookup
        .clone()
        .zip(RUNTIME.get())
        .map(|(film, rt)| {
            rt.spawn(async move { parse_runtime_seconds(&title_meta(&film).await.ok()?.runtime) })
        });
    // While slower add-ons answer, only the top 3 exact-title releases are checked ahead, so that
    // what they are is known when the final list arrives, and that a debrid service has begun to
    // fetch what it lacks.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Source>>();
    let settled = std::sync::Arc::new(tokio::sync::Notify::new());
    let tell = Early {
        sources: tx,
        settled: settled.clone(),
    };
    let early_ctx = ctx.clone();
    let early = async move {
        let mut warmed: HashSet<String> = HashSet::new();
        let mut checks = tokio::task::JoinSet::new();
        while let Some(mut batch) = rx.recv().await {
            classify_sources(&mut batch, &early_ctx);
            let mut order = play_order_with_ctx(&batch, &early_ctx);
            order.retain(|s| !s.off_title);
            let top: Vec<Source> = group_releases(&order, early_ctx.pack_episodes)
                .into_iter()
                .filter(|g| !g.mirrors.iter().any(|m| warmed.contains(&m.url)))
                .take(3)
                .map(|g| g.mirrors[0].clone())
                .collect();
            warmed.extend(top.iter().map(|s| s.url.clone()));
            if !top.is_empty() {
                dev_log(&format!("autoplay: pre-warming {} top sources", top.len()));
                for s in top {
                    let (ctx, settled) = (early_ctx.clone(), settled.clone());
                    checks.spawn(async move {
                        let found = probe_one(s.clone(), ctx.line.clone()).await;
                        if found.is_some_and(|f| settles_the_search(s, &f, &ctx)) {
                            settled.notify_one();
                        }
                    });
                }
            }
        }
        // (Not before: one link that says nothing would keep the other add-ons' unchecked.)
        while checks.join_next().await.is_some() {}
    };
    let fetch = play_sources(kind, video_id, Some(tell));
    tokio::pin!(fetch, early);
    let (mut list, answered) =
        tokio::select! { biased; res = &mut fetch => res, _ = &mut early => fetch.await };
    // What is still looked up is waited for only where it can change something: the title in your
    // language while no release that is recognised is marked with it, and the film's length to tell
    // the film among those that are marked but not recognised.
    let known = |ctx: &AutoplayContext| {
        let mut list = list.clone();
        classify_sources(&mut list, ctx);
        list
    };
    let latest = tokio::time::Instant::from_std(started + LOCALIZED_TITLE_WAIT);
    let now = tokio::time::Instant::now();
    if let Some(lookup) = localized {
        // (Others may be better, under that title: a moment is worth it.)
        let marked = |s: &Source| !s.off_title && playable(s) && label_in_language(s, &ctx);
        let until = if known(&ctx).iter().any(marked) {
            latest.min(now + LOCALIZED_TITLE_MOMENT)
        } else {
            latest
        };
        if let Ok(Ok(Some(found))) = tokio::time::timeout_at(until, lookup).await {
            ctx.add_titles(found);
        }
    }
    if let Some(lookup) = length {
        let (_, unnamed): (Vec<_>, Vec<_>) = known(&ctx).into_iter().partition(|s| !s.off_title);
        let until = if same_film_candidates(&unnamed, &ctx).is_empty() {
            now
        } else {
            latest
        };
        if let Ok(Ok(found)) = tokio::time::timeout_at(until, lookup).await {
            ctx.expected_seconds = found;
        }
    }
    classify_sources(&mut list, &ctx);
    let order = play_order_with_ctx(&list, &ctx);
    let listed = started.elapsed().as_millis();
    if !list
        .iter()
        .any(|s| s.kind == SourceKind::Direct && !is_3d(&s.label))
    {
        let reason = match has_stream_addon(kind, video_id).await {
            true if answered => NO_SOURCES,
            true => NO_ANSWER,
            false => NO_PROVIDER,
        };
        dev_log(&format!("autoplay: nothing to play ({reason})"));
        return Pick {
            debrid: Some(reason.into()),
            ..Default::default()
        };
    }
    // Direct links exist but none is 1080p or better (or all were cinema copies / extras).
    if order.is_empty() {
        dev_log(&format!(
            "autoplay: {} sources, none 1080p or better",
            list.len()
        ));
        return Pick {
            debrid: Some(BELOW_1080P.into()),
            ..Default::default()
        };
    }
    let (exact, off_title): (Vec<Source>, Vec<Source>) =
        if ctx.strict_title && !ctx.titles.is_empty() {
            order.into_iter().partition(|s| !s.off_title)
        } else {
            (order, Vec::new())
        };
    // Releases marked with your language but named in a way the titles above don't cover. They are
    // tried first when no recognised release is marked with it, else only if Play's choice turns
    // out not to have it.
    let mut unnamed = same_film_candidates(&off_title, &ctx);
    let mut dubbed = None;
    if !unnamed.is_empty() && !exact.iter().any(|s| label_in_language(s, &ctx)) {
        dubbed = confirmed_same_film(std::mem::take(&mut unnamed), &ctx).await;
    }
    if let Some((best, mut others)) = dubbed {
        others.extend(exact.iter().cloned());
        dev_log(&format!(
            "autoplay: {} sources, {} matched; chose {} by its audio and length after {} ms",
            list.len(),
            exact.len(),
            source_summary(&best),
            started.elapsed().as_millis()
        ));
        return Pick {
            best: Some(best),
            rest: others,
            in_language: true,
            ..Default::default()
        };
    }
    if exact.is_empty() && !off_title.is_empty() {
        dev_log(&format!(
            "autoplay: {} sources, none matched title (refusing {} off-title)",
            list.len(),
            off_title.len()
        ));
        return Pick {
            best: None,
            rest: off_title,
            debrid: Some(NO_MATCHING_TITLE.into()),
            ..Default::default()
        };
    }
    let exact_len = exact.len();
    let mut pick = pick_source_with(exact, &ctx).await;
    if !pick.in_language && !unnamed.is_empty() {
        if let Some((best, others)) = confirmed_same_film(unnamed, &ctx).await {
            let other = pick.best.replace(best);
            pick.rest.splice(0..0, others.into_iter().chain(other));
            pick.debrid = None;
            pick.in_language = true;
        }
    }
    // Keep off-title candidates out of automatic playback, never silently starting the wrong movie.
    let total_ms = started.elapsed().as_millis();
    let speed_note = connection_mbps()
        .map(|m| format!(" @{m:.0}Mb/s"))
        .unwrap_or_default();
    dev_log(&format!("autoplay: {} sources, {exact_len} matched in {listed} ms{speed_note}; chose {} after {total_ms} ms",
        list.len(), pick.best.as_ref().map(source_summary).unwrap_or_else(|| "nothing".into())));
    if total_ms >= 8000 {
        report_issue_bg("performance",
            format!("Slow autoplay resolution ({total_ms} ms)"),
            format!("kind={kind} sources={} playable={exact_len} list_ms={listed} total_ms={total_ms} picked={}",
                list.len(), pick.best.is_some()));
    }
    // Never append `off_title` to `pick.rest` when strict title matching is enabled:
    // otherwise runtime fallback / language retries could silently play the wrong film.
    if pick.best.is_some() && !ctx.strict_title {
        pick.rest.extend(off_title);
    }
    pick
}

/// A checked file that is worth playing without waiting for the slowest add-ons: 4K, HDR, within
/// the connection's reach and, by its own tracks, in the language asked for.
fn settles_the_search(src: Source, found: &ProbeOutcome, ctx: &AutoplayContext) -> bool {
    let Some(picture) = found.picture.filter(|_| found.ok) else {
        return false;
    };
    if !duration_plausible(&picture, ctx.expected_seconds, ctx.episode_code.is_some()) {
        return false;
    }
    let speaks = ctx.preferred_language.as_deref().is_none_or(|l| {
        found
            .tracks
            .as_ref()
            .is_some_and(|t| crate::tracks::in_language(t, l) == Some(true))
    });
    let src = with_picture(src, picture);
    let size = found
        .bytes
        .or_else(|| episode_size(&src, ctx.pack_episodes))
        .unwrap_or(0);
    speaks
        && picture_class(&src, size) == 5 - quality_rank(Some("4K"))
        && verified_hdr_tier(&src) >= 2
        && !upscaled().is_match(&src.label)
        && !exceeds_budget(&src, size, ctx.expected_seconds, BandwidthBudget::current())
}

/// Whether any installed add-on offers streams for such a video.
async fn has_stream_addon(kind: &str, video_id: &str) -> bool {
    exec(json!({"op":"streams_targets","type":kind,"id":video_id}))
        .await
        .is_ok_and(|v| v["targets"].as_array().is_some_and(|t| !t.is_empty()))
}

/// The source's label names the language asked for (flag, name or release tag).
fn label_in_language(s: &Source, ctx: &AutoplayContext) -> bool {
    ctx.preferred_language
        .as_deref()
        .and_then(crate::addons::language)
        .is_some_and(|l| l.matches(&s.label))
}

/// Films only: the `off_title` releases that may still be the film under its name in the language
/// asked for ("Meet the Robinsons - I Robinson - Una Famiglia Spaziale (2007) … Ita"). The add-on
/// offered them for this film, they are marked with the language, and they name the film's exact
/// year and no other. `confirmed_same_film` then decides by the file itself. English releases carry
/// the display title, so English never needs this.
fn same_film_candidates(off_title: &[Source], ctx: &AutoplayContext) -> Vec<Source> {
    let Some(want) = ctx.year.filter(|_| {
        ctx.episode_code.is_none() && ctx.preferred_language.as_deref() != Some("english")
    }) else {
        return Vec::new();
    };
    off_title
        .iter()
        .filter(|s| label_in_language(s, ctx) && !wrong_episode_or_kind(s, ctx))
        .filter(|s| {
            let mut years = release_year()
                .find_iter(release_name(s))
                .filter_map(|y| y.as_str().parse::<i32>().ok())
                .peekable();
            years.peek().is_some() && years.all(|y| y == want)
        })
        .cloned()
        .collect()
}

/// How far a release's length may be from the film's: catalogues round to minutes, and European
/// discs run 4% faster.
const SAME_FILM_LENGTH: f64 = 0.06;

/// Whether an opened file is the film in the language asked for: its own tracks have the language
/// and it is as long as the film. An unknown length on either side confirms nothing.
pub(super) fn is_same_film(file: &VerifiedSource, expected_seconds: Option<f64>) -> bool {
    let length = file.source.picture.as_ref().and_then(|p| p.seconds);
    matches!(file.audio, Some((true, _)))
        && length
            .zip(expected_seconds.filter(|e| *e >= 1200.0))
            .is_some_and(|(got, want)| (got - want).abs() <= want * SAME_FILM_LENGTH)
}

/// Opens the best few of `same_film_candidates` and returns those that are (`is_same_film`), the
/// best first, and behind them what could not be told in time.
async fn confirmed_same_film(
    candidates: Vec<Source>,
    ctx: &AutoplayContext,
) -> Option<(Source, Vec<Source>)> {
    let lang = ctx
        .preferred_language
        .as_deref()
        .and_then(crate::addons::language)?;
    ctx.expected_seconds?;
    let mut wave = group_releases(&candidates, ctx.pack_episodes);
    wave.truncate(PROBE_FIRST);
    let dv_screen = screen_supports_dv();
    let found = probe_wave(
        wave,
        PROBE_FIRST,
        Some(lang),
        ctx.original_language.as_deref(),
        ctx,
        Some(tokio::time::Instant::now() + PROBE_BUDGET),
        ctx.line.clone().unwrap_or_else(line_check),
        dv_screen,
        None,
        // (Not so: a wrong copy that answers first would end the search.)
        is_same_film,
    )
    .await;
    let ranked = rank_verified(
        found.working,
        Some(lang),
        ctx.pack_episodes,
        ctx.expected_seconds,
        BandwidthBudget::current(),
        dv_screen,
    );
    let mut same = ranked.into_iter().map(|f| Source {
        off_title: false,
        ..f.source
    });
    let best = same.next()?;
    let untold = candidates
        .into_iter()
        .filter(|c| !found.settled.contains(&probe_key(c)));
    Some((best, same.chain(untold).collect()))
}

/// Apply title matching, episode matching, and extra-clip filtering in place.
pub(super) fn classify_sources(list: &mut Vec<Source>, ctx: &AutoplayContext) {
    if ctx.episode_code.is_none() && ctx.pack_episodes.is_none() {
        // A film is no season, whatever its name says ("A Complete Unknown").
        list.iter_mut().for_each(|s| s.pack = false);
    }
    if !ctx.titles.is_empty() {
        list.retain(|s| !is_extra_clip_for(s, &ctx.titles, ctx.episode_title.as_deref()));
    }
    take_titles_out(list, ctx);
    for s in list.iter_mut() {
        s.off_title = !fits_request(s, ctx);
    }
}

/// Takes the title's own words out of the labels: what is left are the release's tags, so "The
/// Italian Job" is not Italian for its name, "Cam" no camera copy and "Jackass 3D" not in 3D.
/// The rows shown to the viewer use the name, description and file name, which stay whole.
fn take_titles_out(list: &mut [Source], ctx: &AutoplayContext) {
    let mut titles: Vec<Vec<String>> = ctx
        .titles
        .iter()
        .chain(&ctx.episode_title)
        .map(|t| label_words(t).into_iter().map(|(w, _)| w).collect())
        .map(|mut t: Vec<String>| {
            // A release may leave the article out.
            if t.len() > 1 && t[0] == "the" {
                t.remove(0);
            }
            t
        })
        .filter(|t| !t.is_empty())
        .collect();
    titles.sort_by_key(|t| std::cmp::Reverse(t.len()));
    for s in list {
        for title in &titles {
            s.label = without_title(s, title);
        }
    }
}

/// The words of `text` as titles are compared (no case, accents or apostrophes, "&" is "and"),
/// each with where it stands in `text`.
fn label_words(text: &str) -> Vec<(String, std::ops::Range<usize>)> {
    let mut out: Vec<(String, std::ops::Range<usize>)> = Vec::new();
    let mut joined = false;
    for (at, c) in text.char_indices() {
        let range = at..at + c.len_utf8();
        if c == '&' {
            out.push(("and".into(), range));
            joined = false;
        } else if c.is_alphanumeric() || (joined && is_combining_mark(c)) {
            let folded = c
                .to_lowercase()
                .flat_map(|l| l.to_string().nfd().collect::<Vec<char>>())
                .filter(|l| !is_combining_mark(*l));
            match out.last_mut().filter(|_| joined) {
                Some((word, r)) => {
                    word.extend(folded);
                    r.end = range.end;
                }
                None => out.push((folded.collect(), range)),
            }
            joined = true;
        } else if !matches!(c, '\'' | '\u{2019}' | '`') {
            joined = false;
        }
    }
    out
}

/// `s.label` without `title`. A title of several words goes wherever it stands; a single word
/// ("Cam") only where a name starts, so the same word among the release tags still counts.
fn without_title(s: &Source, title: &[String]) -> String {
    let label = &s.label;
    let words = label_words(label);
    // Where `source_of` put the add-on's title or description, and the file name.
    let file_at = label.len().saturating_sub(s.filename.len());
    let parts = [
        s.name.len() + 1,
        s.name.len() + 2,
        file_at.saturating_sub(1 + s.description.len()),
        file_at,
    ];
    let starts_part = |i: usize| {
        let at = words[i].1.start;
        let before = &label[if i == 0 { 0 } else { words[i - 1].1.end }..at];
        i == 0
            || parts.contains(&at)
            || before.contains(['\n', '/', '\\', ']'])
            || before.contains(" - ")
            // An emoji or another mark in front of the name.
            || before.chars().any(|c| !c.is_ascii() && !c.is_alphanumeric())
    };
    let starts_name = |i: usize| starts_part(i) || (words[i - 1].0 == "the" && starts_part(i - 1));
    let mut out = String::with_capacity(label.len());
    let mut kept = 0;
    let mut i = 0;
    while i + title.len() <= words.len() {
        let here = words[i..i + title.len()]
            .iter()
            .zip(title)
            .all(|((w, _), t)| w == t);
        if here && (title.len() > 1 || starts_name(i)) {
            out.push_str(&label[kept..words[i].1.start]);
            kept = words[i + title.len() - 1].1.end;
            i += title.len();
        } else {
            i += 1;
        }
    }
    out.push_str(&label[kept..]);
    out
}

/// Whether a source is the requested title and, for a series, the requested episode.
fn fits_request(s: &Source, ctx: &AutoplayContext) -> bool {
    let title_ok = ctx.titles.is_empty()
        || names_title_any_for(s, &ctx.titles, ctx.year, ctx.episode_code.is_some());
    title_ok && !wrong_episode_or_kind(s, ctx)
}

/// A release that is plainly the other kind of title, or another episode: an `S01E01` file
/// offered for a film ("Fargo.S01E01" under the 1996 film), a bare film release ("Hannibal.2001.
/// 1080p.BluRay") offered for a series episode, or a named different episode.
pub(super) fn wrong_episode_or_kind(s: &Source, ctx: &AutoplayContext) -> bool {
    match ctx.episode_code {
        Some(ep) => wrong_episode(s, ep) || looks_like_film(s),
        None => carries_episode_tag(s),
    }
}

/// The text a release is named by: the file name, else the first line of the add-on's text.
fn release_name(s: &Source) -> &str {
    if !s.filename.is_empty() {
        s.filename.rsplit(['/', '\\']).next().unwrap_or(&s.filename)
    } else {
        s.description.lines().next().unwrap_or("")
    }
}

/// The release is named as an episode (`S01E02`, `1x02`) or a whole season: not a film.
fn carries_episode_tag(s: &Source) -> bool {
    let name = release_name(s);
    let title_line = s.description.lines().next().unwrap_or("");
    [name, title_line]
        .iter()
        .any(|text| season_ep_tag().is_match(text) || nxnn_tag().is_match(text))
}
static_re!(nxnn_tag, r"(?i)\b\d{1,2}x\d{2,3}\b");

/// Obviously a film for a series request: no season/episode marker anywhere in its text, not a
/// pack, no air date, no bare anime episode number, and a release year in its file name.
fn looks_like_film(s: &Source) -> bool {
    if s.pack || episode_mark().is_match(&s.label) || season_pack().is_match(&s.label) {
        return false;
    }
    let name = release_name(s);
    let stripped = without_video_ext(name);
    if air_date().is_match(&stripped) || anime_ep_tag().is_match(&stripped) {
        return false;
    }
    release_year().is_match(&stripped)
}

/// Classify and sort sources for the manual Source Chooser using `ctx`: on-title direct sources
/// always come first, while loose add-on matches for another film (e.g. "Judy" returned under
/// "Digger") are flagged `off_title` and pushed to the bottom.
pub(super) fn classify_manual_sources_with(list: &mut Vec<Source>, ctx: &AutoplayContext) {
    take_titles_out(list, ctx);
    // No screen here shows 3D.
    list.retain(|s| !is_3d(&s.label));
    for s in list.iter_mut() {
        s.off_title = !fits_request(s, ctx);
    }
    list.sort_by_key(|x| {
        (
            x.off_title,
            x.kind != SourceKind::Direct,
            quality_rank(x.quality),
        )
    });
}

/// Classify and sort sources for the manual Source Chooser.
pub fn classify_manual_sources(list: &mut Vec<Source>, media: &Media, video_id: &str) {
    let ctx = autoplay_context_for_media(media, video_id, None);
    classify_manual_sources_with(list, &ctx);
}

/// Classify and rank sources for the `--sources` developer CLI using the exact same rules as autoplay.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn play_order_for_cli(list: &mut Vec<Source>, ctx: &AutoplayContext) -> Vec<Source> {
    classify_sources(list, ctx);
    play_order_with_ctx(list, ctx)
}

/// Pre-probe ranking using the unified ranker and current connection budget.
pub(super) fn play_order_with_ctx(sources: &[Source], ctx: &AutoplayContext) -> Vec<Source> {
    let lang = ctx
        .preferred_language
        .as_deref()
        .and_then(crate::addons::language);
    let budget = BandwidthBudget::current();
    let dv_screen = screen_supports_dv();
    let mut out: Vec<Source> = sources.iter().filter(|s| playable(s)).cloned().collect();
    out.sort_by_cached_key(|s| {
        let sz = episode_size(s, ctx.pack_episodes).unwrap_or(0);
        unified_key(
            s,
            sz,
            None,
            false,
            lang,
            ctx.expected_seconds,
            budget,
            dv_screen,
            None,
        )
    });
    out
}

/// Play's source lists, fetched ahead (`prefetch_sources`) or by Play itself, kept for a while:
/// Play joins a fetch already under way instead of asking the add-ons again. The flag says
/// whether every add-on answered; a list without the slower ones is kept only briefly.
pub(super) type Ahead = std::sync::Arc<tokio::sync::OnceCell<(Vec<Source>, bool)>>;
pub(super) static AHEAD: OnceLock<Mutex<HashMap<String, (std::time::Instant, Ahead)>>> =
    OnceLock::new();
pub(super) const AHEAD_TTL: Duration = Duration::from_secs(10 * 60);
pub(super) const PARTIAL_TTL: Duration = Duration::from_secs(60);

/// Forget the source lists and link checks kept so far: the key, the add-ons or the language
/// changed, so they may hold links that no longer work (or miss new add-ons).
pub fn forget_sources() {
    if let Some(Ok(mut map)) = AHEAD.get().map(|m| m.lock()) {
        map.clear();
    }
    if let Some(Ok(mut map)) = PROBED.get().map(|m| m.lock()) {
        map.clear();
    }
    if let Ok(mut missed) = MISSED.lock() {
        *missed = None;
    }
}

/// And whether every add-on answered.
pub(super) async fn play_sources(
    kind: &str,
    video_id: &str,
    early: Option<Early>,
) -> (Vec<Source>, bool) {
    let cell = {
        let Ok(mut map) = AHEAD.get_or_init(Default::default).lock() else {
            return Default::default();
        };
        // Expired lists, and fetches that found nothing (an add-on may have been down), are asked again.
        map.retain(|_, (at, cell)| {
            let ttl = if cell.get().is_some_and(|(_, complete)| !complete) {
                PARTIAL_TTL
            } else {
                AHEAD_TTL
            };
            at.elapsed() < ttl && cell.get().is_none_or(|(v, _)| !v.is_empty())
        });
        map.entry(format!("{kind}/{video_id}"))
            .or_insert_with(|| (std::time::Instant::now(), Ahead::default()))
            .1
            .clone()
    };
    let (kind, id) = (kind.to_owned(), video_id.to_owned());
    cell.get_or_init(|| async move {
        sources_within(&kind, &id, Some(ADDON_GRACE), early)
            .await
            .map(|(list, failed, complete)| (list, complete && failed.is_empty()))
            .unwrap_or_default()
    })
    .await
    .clone()
}

/// Ask installed add-ons for a video's sources before Play is pressed, only when the viewer
/// opted into browsing prefetch in Settings (off by default to protect browsing privacy).
pub fn prefetch_sources(kind: &str, video_id: &str) {
    if !prefetch_sources_enabled() {
        return;
    }
    let (kind, id) = (kind.to_owned(), video_id.to_owned());
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(async move {
            play_sources(&kind, &id, None).await;
        });
    }
}

/// "4K HDR 58.2 GiB REMUX (Torrentio)": what the log says about a source; never its link.
pub(crate) fn source_summary(s: &Source) -> String {
    format!(
        "{} {} {} ({})",
        s.quality.unwrap_or("?"),
        s.hdr.unwrap_or("SDR"),
        s.size.as_deref().unwrap_or("size?"),
        s.addon
    )
}

/// One line in the developer log (logcat "veylo" on Android, stderr elsewhere). Always redacted.
pub(crate) fn dev_log(message: &str) {
    let clean = redact_diagnostic(message);
    record_diag_line(&clean);
    #[cfg(target_os = "android")]
    crate::android::log(&clean);
    #[cfg(not(target_os = "android"))]
    eprintln!("{clean}");
}

/// Mirrors of the same underlying release (same normalized stem + similar size) grouped together
/// so when mirror #1 fails (e.g. uncached debrid clip), autoplay immediately fails over to mirror #2.
#[derive(Clone, Debug)]
pub(super) struct ReleaseGroup {
    pub mirrors: Vec<Source>,
}

fn normalized_release_stem(s: &Source) -> String {
    let raw = if !s.filename.is_empty() {
        s.filename.rsplit(['/', '\\']).next().unwrap_or(&s.filename)
    } else {
        s.description.lines().next().unwrap_or("")
    };
    let stripped = video_ext_suffix().replace_all(raw, "");
    stripped
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn similar_size(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) if x > 0 && y > 0 => {
            let (lo, hi) = (x.min(y) as f64, x.max(y) as f64);
            (hi - lo) / hi <= 0.08
        }
        _ => true,
    }
}

/// Opaque identity of a source for probe caching and release deduplication: hashes both URL and
/// effective request headers so distinct auth contexts never share a cached probe or resolved URL.
pub(super) fn probe_key(src: &Source) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(src.url.as_bytes());
    let mut headers: Vec<(&str, &str)> = src
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    headers.sort_unstable();
    for (k, v) in headers {
        h.update(b"\0");
        h.update(k.as_bytes());
        h.update(b":");
        h.update(v.as_bytes());
    }
    crate::hex(&h.finalize())
}

/// The same file at the same debrid service, offered by two add-ons (or by one twice): what the
/// service says of one holds for the other, without exception in 23 releases tried.
fn same_file(a: &Source, b: &Source) -> bool {
    static_re!(service_tag, r"\[(?:RD|AD|PM|TB|DL|OC|ED|PKP|SN|ST)\b");
    let exact = |s: &Source| s.size_bytes.filter(|_| s.declared_size);
    let service = |s: &Source| service_tag().find(&s.name).map(|m| m.as_str().to_owned());
    exact(a).is_some()
        && exact(a) == exact(b)
        && service(a).is_some()
        && service(a) == service(b)
        && normalized_release_stem(a) == normalized_release_stem(b)
}

/// Whether this very link was asked lately, or is being asked.
fn is_asked(s: &Source) -> bool {
    let known = PROBED.get_or_init(Default::default).lock();
    known.is_ok_and(|known| known.contains_key(&probe_key(s)))
}

pub(super) fn group_releases(
    candidates: &[Source],
    pack_episodes: Option<usize>,
) -> Vec<ReleaseGroup> {
    let mut groups: Vec<(String, Option<u64>, ReleaseGroup)> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    for c in candidates {
        if !seen_keys.insert(probe_key(c)) {
            continue;
        }
        let stem = normalized_release_stem(c);
        let ep_sz = episode_size(c, pack_episodes);
        if !stem.is_empty() {
            if let Some((_, _, g)) = groups.iter_mut().find(|(st, sz, _)| {
                *st == stem && (similar_size(*sz, ep_sz) || similar_size(*sz, c.size_bytes))
            }) {
                g.mirrors.push(c.clone());
                continue;
            }
        }
        groups.push((
            stem,
            ep_sz.or(c.size_bytes),
            ReleaseGroup {
                mirrors: vec![c.clone()],
            },
        ));
    }
    groups.into_iter().map(|(_, _, g)| g).collect()
}

/// Simple wrapper kept for callers/tests without full metadata context.
pub async fn pick_source(candidates: Vec<Source>, pack_episodes: Option<usize>) -> Pick {
    let ctx = AutoplayContext {
        pack_episodes,
        preferred_language: stream_language(),
        ..AutoplayContext::default()
    };
    pick_source_with(candidates, &ctx).await
}

/// Self-test hook: exercises off-thread `display::screen()` and the Tokio autoplay ranking path
/// (same worker pool as `probe_wave`) so an unguarded UI-thread runtime call on Windows/macOS is
/// caught in CI before release.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) async fn selftest_autoplay_off_thread() -> Result<String> {
    let dv_screen = screen_supports_dv();
    let sample = source_of(
        "SelfTest",
        &json!({
            "title": "SelfTest.2026.2160p.WEB-DL.HDR10.HEVC.mkv",
            "url": "https://self-test.invalid/clip.mkv",
            "behaviorHints": { "filename": "SelfTest.2026.2160p.WEB-DL.HDR10.HEVC.mkv", "videoSize": 12_000_000_000u64 }
        }),
    );
    let lang = crate::addons::language("english");
    let ranked = on_runtime(async move {
        let _ = crate::display::screen();
        let budget = BandwidthBudget::unlimited();
        let _ = optimistic_key(
            &sample,
            12_000_000_000,
            lang,
            Some(6600.0),
            budget,
            dv_screen,
        );
        let working = vec![VerifiedSource {
            source: sample,
            audio: Some((true, true)),
            has_original_lang: true,
        }];
        let _ = rivals_wanted_verified(&working, lang, None, dv_screen);
        rank_verified(working, lang, None, Some(6600.0), budget, dv_screen)
    })
    .await?;
    anyhow::ensure!(ranked.len() == 1, "expected 1 ranked self-test source");
    Ok(format!("off-thread display & autoplay ok (dv={dv_screen})"))
}

/// Verified working source ready for unified final ranking.
#[derive(Clone)]
pub(super) struct VerifiedSource {
    pub source: Source,
    pub audio: AudioVerdict,
    pub has_original_lang: bool,
}

/// Debug shows the source through its redacted `Debug` (never the resolved link or its headers).
impl std::fmt::Debug for VerifiedSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedSource")
            .field("source", &self.source)
            .field("audio", &self.audio)
            .field("has_original_lang", &self.has_original_lang)
            .finish()
    }
}

/// Aggregated failure counts across probe waves so `chose nothing` logs why candidates failed
/// (never URLs or keys).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ProbeStats {
    probed: usize,
    timeout: usize,
    http_429: usize,
    http_4xx: usize,
    http_5xx: usize,
    debrid: usize,
    short_clip: usize,
    small: usize,
}

impl ProbeStats {
    fn add(&mut self, other: Self) {
        self.probed += other.probed;
        self.timeout += other.timeout;
        self.http_429 += other.http_429;
        self.http_4xx += other.http_4xx;
        self.http_5xx += other.http_5xx;
        self.debrid += other.debrid;
        self.short_clip += other.short_clip;
        self.small += other.small;
    }
    fn summary(&self) -> String {
        format!(
            "probed={} timeout={} 429={} 4xx={} 5xx={} debrid={} short={} small={}",
            self.probed,
            self.timeout,
            self.http_429,
            self.http_4xx,
            self.http_5xx,
            self.debrid,
            self.short_clip,
            self.small
        )
    }
}

/// The line is measured once a press of Play, when nothing has in the last minutes and it matters.
fn line_check() -> std::sync::Arc<LineCheck> {
    LineCheck::new(max_bitrate_mbps().is_none() && measured_mbps().is_none())
}

/// Wave-probing source picker with in-wave mirror failover, live CDN bandwidth measurement,
/// MP4 tail-moov parsing, duration sanity checks, and unified post-probe ranking.
pub async fn pick_source_with(candidates: Vec<Source>, ctx: &AutoplayContext) -> Pick {
    let lang = ctx
        .preferred_language
        .as_deref()
        .and_then(crate::addons::language);
    let orig_lang = ctx.original_language.as_deref();
    let started = std::time::Instant::now();
    let mut groups = group_releases(&candidates, ctx.pack_episodes);
    // Links that answered, well or badly: every other one is still worth a try later.
    let mut settled: HashSet<String> = HashSet::new();
    let mut working: Vec<VerifiedSource> = Vec::new();
    let mut debrid = None;
    let mut cursor = 0usize;
    let mut probed_groups = 0usize;
    let mut stats = ProbeStats::default();
    let dv_screen = screen_supports_dv();
    let mut last_budget = BandwidthBudget::current();
    let line = ctx.line.clone().unwrap_or_else(line_check);
    // Those in your language come first, however many they are. When none of them is ready another
    // one is better than nothing.
    let others = best_of_other_languages(&groups, lang, orig_lang);
    let any = !others.is_empty();
    let mut aside = std::pin::pin!(async {
        tokio::time::sleep(PROBE_ASIDE_AFTER).await;
        // (A little earlier than the last of the others, not to be missed at the end.)
        let cap = started + PROBE_EMPTY_BUDGET - Duration::from_millis(200);
        let (width, line) = (others.len(), line.clone());
        let cap = Some(tokio::time::Instant::from_std(cap));
        probe_wave(
            others,
            width,
            lang,
            orig_lang,
            ctx,
            cap,
            line,
            dv_screen,
            None,
            |_, _| true,
        )
        .await
    });
    let mut found_aside: Option<Wave> = None;
    // The best that works, and how many of the next groups may still be better.
    let mut in_hand: Option<UnifiedKey> = None;
    let mut hopes = usize::MAX;
    loop {
        let take = if probed_groups == 0 {
            PROBE_FIRST
        } else {
            PROBE_NEXT
        }
        .min(PROBE_MAX.saturating_sub(probed_groups));
        if take == 0 || cursor >= groups.len() {
            break;
        }
        // `take` of them at once; the ones behind take the place of those that fail.
        let end = (cursor + hopes.min(PROBE_MAX - probed_groups)).min(groups.len());
        let cap = if !working.is_empty() {
            Some(tokio::time::Instant::from_std(
                (started + PROBE_BUDGET).min(std::time::Instant::now() + PROBE_GRACE_HIGH),
            ))
        } else {
            Some(tokio::time::Instant::from_std(started + PROBE_EMPTY_BUDGET))
        };
        let mut round = std::pin::pin!(probe_wave(
            groups[cursor..end].to_vec(),
            take,
            lang,
            orig_lang,
            ctx,
            cap,
            line.clone(),
            dv_screen,
            in_hand,
            |_, _| true,
        ));
        let wave = loop {
            tokio::select! {
                biased;
                wave = &mut round => break wave,
                found = &mut aside, if any && found_aside.is_none() => found_aside = Some(found),
            }
        };
        cursor += wave.started;
        probed_groups += wave.started;
        settled.extend(wave.settled);
        stats.add(wave.stats);
        if wave.debrid.is_some() {
            debrid = wave.debrid;
        }
        working.extend(wave.working);
        // Everything that answered was known already, and nothing measured the line: the file that
        // asks most of it does.
        if line.is_wanted() {
            let heaviest = working.iter().max_by_key(|w| w.source.size_bytes);
            if let Some(src) = heaviest.map(|w| w.source.clone()) {
                let read = file_header(src, None, None, Some(line.clone()));
                let _ = tokio::time::timeout(AUDIO_TIMEOUT, read).await;
            }
        }
        // Now that the line is known, the groups nobody checked yet are put in order again: what
        // fits it goes before what does not.
        let budget = BandwidthBudget::current();
        if budget != last_budget && cursor < groups.len() {
            last_budget = budget;
            groups[cursor..].sort_by_cached_key(|g| {
                let rep = &g.mirrors[0];
                let sz = episode_size(rep, ctx.pack_episodes).unwrap_or(0);
                unified_key(
                    rep,
                    sz,
                    None,
                    false,
                    lang,
                    ctx.expected_seconds,
                    budget,
                    dv_screen,
                    None,
                )
            });
        }
        if working.is_empty() {
            if started.elapsed() >= PROBE_EMPTY_BUDGET {
                break;
            }
            continue;
        }
        let best_key = working
            .iter()
            .map(|w| {
                unified_key(
                    &w.source,
                    episode_size(&w.source, ctx.pack_episodes).unwrap_or(0),
                    w.audio,
                    w.has_original_lang,
                    lang,
                    ctx.expected_seconds,
                    budget,
                    dv_screen,
                    None,
                )
            })
            .min()
            .expect("non-empty");
        in_hand = Some(best_key);
        // Another round is only for the groups that can optimistically beat our best working file
        // (and, early on, for remux rivals still wanted): they come first now.
        let rival = Some(PROBE_GRACE_HIGH)
            .filter(|early| started.elapsed() < *early)
            .and_then(|_| rivals_wanted_verified(&working, lang, ctx.pack_episodes, dv_screen));
        let may_win = |g: &ReleaseGroup| {
            let c = &g.mirrors[0];
            let sz = episode_size(c, ctx.pack_episodes).unwrap_or(0);
            optimistic_key(c, sz, lang, ctx.expected_seconds, budget, dv_screen) < best_key
                || rival.is_some() && remux_class(c) == rival
        };
        let near = (cursor + PROBE_MAX).min(groups.len());
        groups[cursor..near].sort_by_cached_key(|g| !may_win(g));
        hopes = groups[cursor..near].partition_point(may_win);
        if hopes == 0 || probed_groups >= PROBE_MAX || started.elapsed() >= PROBE_BUDGET {
            break;
        }
    }
    if working.is_empty() && any && found_aside.is_none() {
        let left =
            (started + PROBE_EMPTY_BUDGET).saturating_duration_since(std::time::Instant::now());
        found_aside = tokio::time::timeout(left, &mut aside).await.ok();
    }
    if let Some(found) = found_aside {
        settled.extend(found.settled);
        stats.add(found.stats);
        working.extend(found.working);
    }
    if working.is_empty() {
        dev_log(&format!(
            "probe: 0 working ({}, debrid={:?}) in {} ms",
            stats.summary(),
            debrid,
            started.elapsed().as_millis()
        ));
        // What nobody asked yet first, then the links that never answered.
        let (asked, unasked) = groups.split_at(cursor);
        return Pick {
            best: None,
            rest: unasked
                .iter()
                .chain(asked)
                .flat_map(|g| &g.mirrors)
                .filter(|c| !settled.contains(&probe_key(c)))
                .cloned()
                .collect(),
            debrid,
            ..Default::default()
        };
    }
    let budget = BandwidthBudget::current();
    let ranked = rank_verified(
        working,
        lang,
        ctx.pack_episodes,
        ctx.expected_seconds,
        budget,
        dv_screen,
    );
    dev_log(&format!(
        "checked {} working files in {} ms, audio: {}; pictures: {}",
        ranked.len(),
        started.elapsed().as_millis(),
        ranked
            .iter()
            .map(|w| match w.audio {
                Some((true, true)) => "main",
                Some((true, false)) => "yes",
                Some((false, _)) => "no",
                None => "?",
            })
            .collect::<Vec<_>>()
            .join(" "),
        ranked
            .iter()
            .map(|w| picture_summary(&w.source))
            .collect::<Vec<_>>()
            .join(" | ")
    ));
    let in_language = lang.is_none_or(|l| match ranked[0].audio {
        Some((has, _)) => has,
        None => l.matches(&ranked[0].source.label),
    });
    let mut ranked = ranked.into_iter();
    let best = ranked.next().map(|w| w.source);
    // The files that work, then everything not known to fail; your language before the others.
    let mut rest: Vec<(u8, Source)> = ranked
        .map(|w| {
            let tier = lang_tier(lang, w.audio, w.has_original_lang, &w.source.label);
            (tier, w.source)
        })
        .collect();
    // (One that says nothing of its language is no better than one that was found to work with the
    // film's own: only a label with yours goes before that.)
    rest.extend(
        candidates
            .into_iter()
            .filter(|c| !settled.contains(&probe_key(c)))
            .map(|c| match lang_tier(lang, None, false, &c.label) {
                1 => (2, c),
                tier => (tier, c),
            }),
    );
    rest.sort_by_key(|(tier, _)| *tier);
    Pick {
        best,
        rest: rest.into_iter().map(|(_, s)| s).collect(),
        debrid: None,
        in_language,
    }
}

/// The best two releases not marked with your language that may have the film's own, when the ones
/// that are fill the whole first round of checks.
fn best_of_other_languages(
    groups: &[ReleaseGroup],
    lang: Option<&crate::addons::Language>,
    original: Option<&str>,
) -> Vec<ReleaseGroup> {
    let original = original.and_then(crate::addons::language);
    let tier = |g: &ReleaseGroup| lang_tier(lang, None, false, &g.mirrors[0].label);
    if groups.iter().take(PROBE_FIRST).any(|g| tier(g) > 0) {
        return Vec::new();
    }
    let may_do = |g: &&ReleaseGroup| match tier(g) {
        0 => false,
        1 => true,
        _ => original.is_some_and(|o| o.matches(&g.mirrors[0].label)),
    };
    let rest = groups.iter().skip(PROBE_FIRST);
    rest.filter(may_do).take(2).cloned().collect()
}

/// What a file's tracks say about the Audio-language setting: (it has that language, its main
/// track is in it); None when unread or unclear.
pub(super) type AudioVerdict = Option<(bool, bool)>;

/// Single unified post-probe ranker: preserves `off_title`, connection `BandwidthBudget`,
/// verified audio language (keeping untagged English in tier 0, with original-language fallback),
/// verified HDR/resolution/bitrate, and remux primary-language tiebreaking.
pub(super) fn rank_verified(
    mut working: Vec<VerifiedSource>,
    lang: Option<&crate::addons::Language>,
    pack_episodes: Option<usize>,
    expected_seconds: Option<f64>,
    budget: BandwidthBudget,
    dolby_vision_screen: bool,
) -> Vec<VerifiedSource> {
    // Compute max effective size per same-class remux group (among fitting sources with same
    // off_title, over-budget state & language tier) so an original-language remux beats a larger multi-dub remux.
    let lang_tier_of =
        |w: &VerifiedSource| lang_tier(lang, w.audio, w.has_original_lang, &w.source.label);
    let mut remux_max: HashMap<(bool, bool, u8, RemuxClass), u64> = HashMap::new();
    for w in &working {
        if let Some(class) = remux_class(&w.source) {
            let sz = episode_size(&w.source, pack_episodes).unwrap_or(0);
            let over = exceeds_budget(&w.source, sz, expected_seconds, budget);
            let eff = effective_size(&w.source, sz);
            let entry = remux_max
                .entry((w.source.off_title, over, lang_tier_of(w), class))
                .or_insert(0);
            if eff > *entry {
                *entry = eff;
            }
        }
    }
    working.sort_by_cached_key(|w| {
        let sz = episode_size(&w.source, pack_episodes).unwrap_or(0);
        let over = exceeds_budget(&w.source, sz, expected_seconds, budget);
        let group_sz = remux_class(&w.source).and_then(|c| {
            remux_max
                .get(&(w.source.off_title, over, lang_tier_of(w), c))
                .copied()
        });
        unified_key(
            &w.source,
            sz,
            w.audio,
            w.has_original_lang,
            lang,
            expected_seconds,
            budget,
            dolby_vision_screen,
            group_sz,
        )
    });
    working
}

/// Backwards-compatible wrapper used by existing unit tests.
#[cfg(test)]
pub(super) fn rank_by_audio(
    working: Vec<Source>,
    verdicts: Vec<AudioVerdict>,
) -> Vec<(AudioVerdict, Source)> {
    let items: Vec<VerifiedSource> = working
        .into_iter()
        .zip(verdicts)
        .map(|(source, audio)| VerifiedSource {
            source,
            audio,
            has_original_lang: false,
        })
        .collect();
    let lang = crate::addons::language("english");
    rank_verified(items, lang, None, None, BandwidthBudget::unlimited(), false)
        .into_iter()
        .map(|w| (w.audio, w.source))
        .collect()
}

/// A remux's picture class (resolution, HDR, Dolby Vision only, upscaled): remuxes of one class
/// carry the same picture. None for encodes, whose size is their bitrate.
pub(super) type RemuxClass = (Option<&'static str>, bool, bool, bool);
pub(super) fn remux_class(s: &Source) -> Option<RemuxClass> {
    let hdr = verified_hdr_tier(s);
    (source_tier(&s.label) == Some(4))
        .then(|| (s.quality, hdr >= 2, hdr == 1, upscaled().is_match(&s.label)))
}

/// Working remuxes of the best one's class wanted before probing stops, so their audio can decide.
pub(super) const REMUX_RIVALS: usize = 3;

/// The best working source's remux class while fewer than `REMUX_RIVALS` of it work.
#[cfg(test)]
pub(super) fn rivals_wanted(
    working: &[Source],
    lang: Option<&crate::addons::Language>,
    pack_episodes: Option<usize>,
) -> Option<RemuxClass> {
    rivals_wanted_for(working, lang, pack_episodes, screen_supports_dv())
}

pub(super) fn rivals_wanted_for(
    working: &[Source],
    lang: Option<&crate::addons::Language>,
    pack_episodes: Option<usize>,
    dolby_vision_screen: bool,
) -> Option<RemuxClass> {
    let best = working.iter().min_by_key(|s| {
        order_key_for(
            s,
            episode_size(s, pack_episodes).unwrap_or(0),
            lang,
            dolby_vision_screen,
        )
    })?;
    let class = remux_class(best)?;
    (working
        .iter()
        .filter(|s| remux_class(s) == Some(class))
        .count()
        < REMUX_RIVALS)
        .then_some(class)
}

fn rivals_wanted_verified(
    working: &[VerifiedSource],
    lang: Option<&crate::addons::Language>,
    pack_episodes: Option<usize>,
    dolby_vision_screen: bool,
) -> Option<RemuxClass> {
    let sources: Vec<Source> = working.iter().map(|w| w.source.clone()).collect();
    rivals_wanted_for(&sources, lang, pack_episodes, dolby_vision_screen)
}

/// How long a working file's header may take to read.
pub(super) const AUDIO_TIMEOUT: Duration = Duration::from_millis(1400);

/// What checking one link found: it works (and its real size, debrid status clip, audio tracks,
/// picture, video codec, and final resolved CDN URL).
#[derive(Clone, Debug)]
pub(super) struct ProbeOutcome {
    ok: bool,
    status: u64,
    bytes: Option<u64>,
    debrid: Option<String>,
    tracks: Option<Vec<crate::tracks::AudioTrack>>,
    picture: Option<crate::tracks::Picture>,
    video_codec: Option<&'static str>,
    resolved: Option<String>,
}

/// Checks by link, for a while: working links stay cached for 5 min; hard failures (404/410,
/// non-video files, a debrid service's refusal) stay cached for 45 s so waves never re-hit dead
/// clips; a file being fetched is worth asking for again after `FETCHING_PAUSE`; transient
/// timeouts and 429s stay retryable.
pub(super) type Probed = std::sync::Arc<tokio::sync::OnceCell<ProbeOutcome>>;
pub(super) static PROBED: OnceLock<Mutex<HashMap<String, (std::time::Instant, Probed)>>> =
    OnceLock::new();
pub(super) const PROBED_TTL: Duration = Duration::from_secs(5 * 60);
pub(super) const NEG_PROBED_TTL: Duration = Duration::from_secs(45);
/// Checks under way at once for one add-on's links (bounded to prevent debrid 429 storms).
pub(super) const PROBES_PER_ADDON: usize = 6;
/// The pause before checking a link again that answered "too many requests".
pub(super) const RETRY_AFTER_429: Duration = Duration::from_millis(600);
pub(super) static PROBE_GATES: OnceLock<
    Mutex<HashMap<String, std::sync::Arc<tokio::sync::Semaphore>>>,
> = OnceLock::new();

/// Dedicated client for container header reads: never follows redirects automatically so
/// origin-scoped auth headers cannot leak across origins and HTTPS cannot downgrade to HTTP.
fn header_http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // Autoplay reads many headers from a few CDN hosts: keep warm connections to each, and
        // let idle ones go before a CDN closes them under us.
        veylo_http::client()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("header http client")
    })
}

/// The relay's one-byte check of a link, then (when it works) its header for audio tracks,
/// picture, video codec, and optional zero-extra-request CDN speed burst.
pub(super) async fn probe_one(
    src: Source,
    line: Option<std::sync::Arc<LineCheck>>,
) -> Option<ProbeOutcome> {
    let key = probe_key(&src);
    let cell = {
        let mut map = PROBED.get_or_init(Default::default).lock().ok()?;
        map.retain(|_, (at, cell)| {
            let ttl = match cell.get() {
                Some(o) if o.debrid.as_deref() == Some("downloading") => FETCHING_PAUSE,
                Some(o) if !o.ok => NEG_PROBED_TTL,
                _ => PROBED_TTL,
            };
            at.elapsed() < ttl
        });
        if map.len() >= 800 && !map.contains_key(&key) {
            // Evict oldest half rather than clearing all cached probes.
            let mut ages: Vec<(std::time::Instant, String)> =
                map.iter().map(|(k, (at, _))| (*at, k.clone())).collect();
            ages.sort_by_key(|(at, _)| *at);
            for (_, k) in ages.into_iter().take(400) {
                map.remove(&k);
            }
        }
        map.entry(key)
            .or_insert_with(|| (std::time::Instant::now(), Probed::default()))
            .1
            .clone()
    };
    match cell
        .get_or_try_init(|| async move {
            let gate = {
                let mut gates = PROBE_GATES
                    .get_or_init(Default::default)
                    .lock()
                    .map_err(|_| None)?;
                gates
                    .entry(src.addon.clone())
                    .or_insert_with(|| {
                        std::sync::Arc::new(tokio::sync::Semaphore::new(PROBES_PER_ADDON))
                    })
                    .clone()
            };
            let headers = Value::Object(
                src.headers
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            );
            // The relay's own client and runtime do the check, so its connections live where playback
            // streams them, not on the shared runtime.
            let check = || {
                let (url, headers) = (src.url.clone(), headers.clone());
                tokio::time::timeout(
                    PROBE_TIMEOUT,
                    // A plain http link (a server at home) is asked as it is; an https one never
                    // turns into http.
                    on_relay(async move {
                        let plain = url.starts_with("http://");
                        backend().proxy.probe(&url, &headers, plain).await
                    }),
                )
            };
            let mut probe = {
                let turn = gate.clone().acquire_owned().await.map_err(|_| None)?;
                let mut asked = std::pin::pin!(check());
                let answer = match tokio::time::timeout(PROBE_PATIENCE, &mut asked).await {
                    Ok(answer) => answer,
                    // A silent link does not hold back its add-on's others.
                    Err(_) => {
                        drop(turn);
                        asked.await
                    }
                };
                answer
                    .map_err(|_| None)?
                    .map_err(|_| None)?
                    .map_err(|_| None)?
            };
            if probe["status"] == 429 {
                // Release semaphore during backoff and honour Retry-After (clamped 500..=3000 ms) with jitter.
                let base_ms = probe["retry_after_ms"]
                    .as_u64()
                    .map(|ms| ms.clamp(500, 3000))
                    .unwrap_or(RETRY_AFTER_429.as_millis() as u64);
                let jitter = rand_u64() % 250;
                tokio::time::sleep(Duration::from_millis(base_ms + jitter)).await;
                let _turn = gate.clone().acquire_owned().await.map_err(|_| None)?;
                probe = check()
                    .await
                    .map_err(|_| None)?
                    .map_err(|_| None)?
                    .map_err(|_| None)?;
            }
            let status = probe["status"].as_u64().unwrap_or(0);
            let bytes = probe["bytes"].as_u64();
            let stand_in = is_stand_in(&src, bytes);
            let ok = probe["ok"] == true && !stand_in;
            let notice = stand_in.then_some("downloading");
            let debrid = probe["debrid_status"].as_str().or(notice);
            let debrid = debrid.map(str::to_owned);
            let playlist = probe["playlist"] == true;
            let probe_resolved = probe["resolved_url"]
                .as_str()
                .filter(|u| keeps_scheme(&src.url, u))
                .map(str::to_owned);
            // Header reads hit the CDN, not the add-on: run outside the per-addon semaphore gate.
            let mut header_timed_out = false;
            let (tracks, picture, video_codec, header_resolved) = if ok && !playlist {
                match tokio::time::timeout(
                    AUDIO_TIMEOUT,
                    file_header(src, probe_resolved.clone(), bytes, line),
                )
                .await
                {
                    Ok(read) => read,
                    Err(_) => {
                        header_timed_out = true;
                        Default::default()
                    }
                }
            } else {
                (None, None, None, None)
            };
            let resolved = header_resolved.or(probe_resolved);
            let hard_fail =
                !ok && (debrid.is_some() || matches!(status, 404 | 410 | 403 | 200 | 206));
            let outcome = ProbeOutcome {
                ok,
                status,
                bytes,
                debrid,
                tracks,
                picture,
                video_codec,
                resolved,
            };
            // A link that works but whose header read timed out is answered now, yet not remembered:
            // an empty read must not stand for five minutes as "no tracks, no picture".
            if (ok && !header_timed_out) || hard_fail {
                Ok(outcome)
            } else {
                Err(Some(outcome))
            }
        })
        .await
    {
        Ok(found) => Some(found.clone()),
        Err(answer) => answer,
    }
}

/// Whether a link may stand in for the one the add-on gave: never plain http for https.
fn keeps_scheme(given: &str, resolved: &str) -> bool {
    resolved.starts_with("https://")
        || (given.starts_with("http://") && resolved.starts_with("http://"))
}

/// The source's headers for a request to `target`: all of them at the origin the add-on named,
/// only those without credentials elsewhere (never leak to redirected CDNs).
fn headers_for<'a>(src: &'a Source, target: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let all = same_origin(&src.url, target);
    src.headers
        .iter()
        .filter(move |(k, _)| all || is_public_header(k))
        .map(|(k, v)| (k.as_str(), v.as_str()))
}

fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    ua.scheme() == ub.scheme()
        && ua.host_str() == ub.host_str()
        && ua.port_or_known_default() == ub.port_or_known_default()
}

/// Read container header (MKV/MP4 head, plus fast MP4 tail-moov fallback for non-fast-start files),
/// going on with the same answer for a moment where the `line` is to be measured and this one
/// answers first.
pub(super) async fn file_header(
    src: Source,
    probe_resolved: Option<String>,
    total_bytes: Option<u64>,
    line: Option<std::sync::Arc<LineCheck>>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<&'static str>,
    Option<String>,
) {
    let (tracks, pic, codec, resolved, _) =
        file_header_with_client_full(header_http(), src, probe_resolved, total_bytes, line).await;
    (tracks, pic, codec, resolved)
}

#[cfg(test)]
pub(super) async fn file_header_with_client(
    http: &reqwest::Client,
    src: Source,
    probe_resolved: Option<String>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<String>,
) {
    let (tracks, pic, _, resolved, _) =
        file_header_with_client_full(http, src, probe_resolved, None, None).await;
    (tracks, pic, resolved)
}

pub(super) async fn file_header_with_client_full(
    http: &reqwest::Client,
    src: Source,
    probe_resolved: Option<String>,
    total_bytes: Option<u64>,
    line: Option<std::sync::Arc<LineCheck>>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<&'static str>,
    Option<String>,
    Option<(u64, Duration)>,
) {
    let target = probe_resolved.as_deref().unwrap_or(&src.url);
    let range_end = if line.as_ref().is_some_and(|l| l.is_wanted()) {
        SPEED_BURST_BYTES - 1
    } else {
        crate::tracks::HEAD_BYTES - 1
    };
    let mut req = http
        .get(target)
        .header("range", format!("bytes=0-{range_end}"));
    for (k, v) in headers_for(&src, target) {
        req = req.header(k, v);
    }
    let Ok(mut response) = req.send().await else {
        return (None, None, None, probe_resolved, None);
    };
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return (None, None, None, probe_resolved, None);
    }
    let resolved = Some(response.url().to_string())
        .filter(|u| keeps_scheme(&src.url, u) && *u != src.url)
        .or(probe_resolved);
    // Whoever answers first measures the line.
    let measuring = line.as_ref().and_then(|l| l.begin());
    let read_started = std::time::Instant::now();
    let mut burst = Burst::default();
    let mut head = Vec::with_capacity(65536);
    let mut next_parse = 16 * 1024;
    let mut parsed: Option<(
        Vec<crate::tracks::AudioTrack>,
        Option<crate::tracks::Picture>,
        Option<&'static str>,
    )> = None;

    while head.len() < crate::tracks::HEAD_BYTES {
        let Ok(Some(chunk)) = response.chunk().await else {
            break;
        };
        burst.add(read_started.elapsed(), chunk.len() as u64);
        let take = chunk.len().min(crate::tracks::HEAD_BYTES - head.len());
        head.extend_from_slice(&chunk[..take]);
        if head.len() >= next_parse {
            if let Some(tracks) = crate::tracks::audio_tracks(&head) {
                parsed = Some((
                    tracks,
                    crate::tracks::picture(&head),
                    crate::tracks::video_codec(&head),
                ));
                break;
            }
            // Non-fast-start MP4 (`ftyp` + `mdat` with no `moov` in head) or MKV with SeekHead
            // pointing Tracks past HEAD_BYTES: don't waste bandwidth reading 1 MiB of video data!
            if crate::tracks::mp4_moov_at_end(&head) {
                break;
            }
            // A long film's MP4 index doesn't fit in the head either: it is walked below.
            if crate::tracks::mp4_index(&head).is_some_and(|(at, size)| {
                at.saturating_add(size) > crate::tracks::HEAD_BYTES as u64
            }) {
                break;
            }
            if let Some((Some(toff), _)) = crate::tracks::matroska_seek_offsets(&head) {
                if toff >= crate::tracks::HEAD_BYTES as u64 {
                    break;
                }
            }
            next_parse = (next_parse * 2).min(crate::tracks::HEAD_BYTES);
        }
    }

    // The same answer is read on until it says how fast the line is, or a little longer than that
    // usually takes: over a long way a connection needs its time to get up to it.
    while measuring.is_some() && burst.bytes() < SPEED_BURST_BYTES as u64 {
        let so_far = read_started.elapsed();
        let known = so_far >= SPEED_BURST_TIME && burst.line(so_far).is_some();
        let Some(left) = SPEED_BURST_MAX_TIME.checked_sub(so_far).filter(|_| !known) else {
            break;
        };
        // (Between two rounds nothing comes.)
        let wait = left.min(Duration::from_millis(60));
        match tokio::time::timeout(wait, response.chunk()).await {
            Ok(Ok(Some(chunk))) => burst.add(read_started.elapsed(), chunk.len() as u64),
            Ok(_) => break,
            Err(_) => {}
        }
    }
    let speed_sample = burst.line(read_started.elapsed());
    drop(response);
    // Known from here on: what is still to be read of this file takes a while.
    if let Some((bytes, elapsed)) = speed_sample {
        backend().proxy.record_bandwidth_sample(bytes, elapsed);
        if let Some(line) = &line {
            line.done();
        }
    }
    drop(measuring);

    if let Some((tracks, pic, codec)) = parsed {
        return (Some(tracks), pic, codec, resolved, speed_sample);
    }
    let tracks = crate::tracks::audio_tracks(&head);
    let pic = crate::tracks::picture(&head);
    let codec = crate::tracks::video_codec(&head);
    if tracks.is_some() || pic.is_some() {
        return (tracks, pic, codec, resolved, speed_sample);
    }

    // Tail-placed or post-attachment Matroska fallback: jump directly to `SeekHead`'s `Tracks`
    // offset with one small range request to read real audio tracks, video codec, and HDR/size.
    if let Some((Some(tracks_off), _)) = crate::tracks::matroska_seek_offsets(&head) {
        if tracks_off >= head.len() as u64 && total_bytes.is_none_or(|b| tracks_off < b) {
            const MKV_SEEK_CAP: u64 = 131_072;
            let end_byte = total_bytes.map_or(tracks_off + MKV_SEEK_CAP - 1, |b| {
                (tracks_off + MKV_SEEK_CAP - 1).min(b.saturating_sub(1))
            });
            let seek_target = resolved.as_deref().unwrap_or(&src.url);
            let mut sreq = http
                .get(seek_target)
                .header("range", format!("bytes={tracks_off}-{end_byte}"));
            for (k, v) in headers_for(&src, seek_target) {
                sreq = sreq.header(k, v);
            }
            if let Ok(Ok(mut resp)) =
                tokio::time::timeout(Duration::from_millis(600), sreq.send()).await
            {
                if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                    let mut slice = Vec::with_capacity(32768);
                    let deadline = std::time::Instant::now() + Duration::from_millis(600);
                    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now())
                    {
                        match tokio::time::timeout(rem, resp.chunk()).await {
                            Ok(Ok(Some(chunk))) => {
                                if slice.len().saturating_add(chunk.len()) > MKV_SEEK_CAP as usize {
                                    break;
                                }
                                slice.extend_from_slice(&chunk);
                            }
                            _ => break,
                        }
                    }
                    let (s_tracks, s_pic, s_codec) = crate::tracks::parse_matroska_slice(&slice);
                    if s_tracks.is_some() || s_pic.is_some() {
                        return (s_tracks, s_pic, s_codec.or(codec), resolved, speed_sample);
                    }
                }
            }
        }
    }

    // Non-fast-start MP4 fallback: read the last 1 MiB from the resolved URL to parse tail `moov`.
    const TAIL_CAP: usize = 1_048_576;
    let in_tail = |total: u64| {
        total > TAIL_CAP as u64
            && crate::tracks::mp4_index(&head)
                .is_none_or(|(at, _)| at.saturating_add(TAIL_CAP as u64) >= total)
    };
    if crate::tracks::mp4_moov_at_end(&head) && total_bytes.is_some_and(in_tail) {
        let tail_target = resolved.as_deref().unwrap_or(&src.url);
        let mut treq = http
            .get(tail_target)
            .header("range", format!("bytes=-{TAIL_CAP}"));
        for (k, v) in headers_for(&src, tail_target) {
            treq = treq.header(k, v);
        }
        if let Ok(Ok(mut resp)) =
            tokio::time::timeout(Duration::from_millis(600), treq.send()).await
        {
            let expected_len = if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                resp.headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|cr| {
                        let (span, total_s) = cr.strip_prefix("bytes ")?.split_once('/')?;
                        let (a_s, b_s) = span.split_once('-')?;
                        let (a, b, total) = (
                            a_s.parse::<u64>().ok()?,
                            b_s.parse::<u64>().ok()?,
                            total_s.parse::<u64>().ok()?,
                        );
                        let len = b.checked_sub(a)?.checked_add(1)?;
                        let expected_start = total.saturating_sub(TAIL_CAP as u64);
                        (total > b
                            && b.checked_add(1) == Some(total)
                            && a == expected_start
                            && len <= TAIL_CAP as u64)
                            .then_some(len)
                    })
            } else {
                None
            };
            if let Some(expected_len) = expected_len {
                let mut tail = Vec::with_capacity(65536);
                let deadline = std::time::Instant::now() + Duration::from_millis(600);
                let mut ok = true;
                while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
                    match tokio::time::timeout(rem, resp.chunk()).await {
                        Ok(Ok(Some(chunk))) => {
                            if tail.len().saturating_add(chunk.len()) > expected_len as usize {
                                ok = false;
                                break;
                            }
                            tail.extend_from_slice(&chunk);
                        }
                        Ok(Ok(None)) => break,
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && tail.len() as u64 == expected_len {
                    let (t_tracks, t_pic, t_codec) = crate::tracks::parse_mp4_tail(&tail);
                    if t_tracks.is_some() || t_pic.is_some() {
                        return (t_tracks, t_pic, t_codec.or(codec), resolved, speed_sample);
                    }
                }
            }
        }
    }

    // A long film's index is larger than either read, nearly all of it sample tables.
    if let Some((index, _)) = crate::tracks::mp4_index(&head) {
        let target = resolved.as_deref().unwrap_or(&src.url);
        if let Some(moov) = walk_mp4_index(http, &src, target, &head, index).await {
            return (
                crate::tracks::audio_tracks(&moov),
                crate::tracks::picture(&moov),
                crate::tracks::video_codec(&moov),
                resolved,
                speed_sample,
            );
        }
    }

    (None, None, codec, resolved, speed_sample)
}

/// Reads the MP4 index at `at` box by box, skipping its sample tables: a small MP4 with the same
/// tracks, or None when it cannot be read to its end.
async fn walk_mp4_index(
    http: &reqwest::Client,
    src: &Source,
    target: &str,
    head: &[u8],
    at: u64,
) -> Option<Vec<u8>> {
    /// A track's own description comes first and is a few KB.
    const PART: u64 = 16 * 1024;
    /// Requests for one index: a film has a handful of tracks.
    const MOST_READS: usize = 12;
    let mut reads = 0;
    // The bytes at hand and where they start.
    let mut window = (0u64, head.to_vec());
    let mut out = crate::tracks::IndexParts::default();
    let mut at = at;
    let mut end = at + 8;
    while at < end {
        let have = window
            .0
            .checked_add(window.1.len() as u64)
            .filter(|_| at >= window.0)
            .map_or(0, |to| to.saturating_sub(at));
        let from = |w: &(u64, Vec<u8>)| w.1.get((at - w.0) as usize..).map(<[u8]>::to_vec);
        let mut part = (have > 0)
            .then(|| from(&window))
            .flatten()
            .unwrap_or_default();
        if !out.enough(&part, PART as usize) {
            reads += 1;
            if reads > MOST_READS {
                return None;
            }
            let bytes = read_range(http, src, target, at, PART).await?;
            window = (at, bytes);
            part = from(&window)?;
        }
        let step = out.take(&part, PART as usize)?;
        if let Some(index_end) = step.index_size {
            end = at.checked_add(index_end)?;
        }
        at = at.checked_add(step.skip)?;
    }
    Some(out.finish())
}

/// `len` bytes of a file from `start` (fewer at its end); None when the server does not send them.
async fn read_range(
    http: &reqwest::Client,
    src: &Source,
    target: &str,
    start: u64,
    len: u64,
) -> Option<Vec<u8>> {
    let mut request = http
        .get(target)
        .header("range", format!("bytes={start}-{}", start + len - 1));
    for (k, v) in headers_for(src, target) {
        request = request.header(k, v);
    }
    let mut response = request.send().await.ok()?;
    let starts_there = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with(&format!("bytes {start}-")));
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT || !starts_there {
        return None;
    }
    let mut out = Vec::with_capacity(len as usize);
    while let Some(chunk) = response.chunk().await.ok()? {
        if out.len() + chunk.len() > len as usize {
            return None;
        }
        out.extend_from_slice(&chunk);
    }
    Some(out)
}

/// A working file as its header declares it: its resolution and HDR replace the label's (the
/// label stays where the header can't tell).
pub(super) fn with_picture(mut src: Source, picture: crate::tracks::Picture) -> Source {
    let class = crate::player::resolution_class(picture.width as i64, picture.height as i64);
    if !class.is_empty() {
        src.quality = Some(class);
    }
    src.picture = Some(picture);
    src.hdr = match verified_hdr_tier(&src) {
        3 => Some("HDR10+"),
        2 => Some("HDR"),
        1 => Some("DV"),
        _ => None,
    };
    src
}

/// "3840x1608 PQ DV8 24 Mb/s": what the log says about a file's own picture.
pub(super) fn picture_summary(s: &Source) -> String {
    let Some(p) = s.picture else {
        return "?".into();
    };
    let transfer = match p.transfer {
        crate::tracks::Transfer::Pq => " PQ",
        crate::tracks::Transfer::Hlg => " HLG",
        crate::tracks::Transfer::Sdr => " SDR",
        _ => "",
    };
    let dv = p
        .dolby_vision
        .map(|d| format!(" DV{d}"))
        .unwrap_or_default();
    let rate = p
        .seconds
        .zip(s.size_bytes)
        .map(|(sec, b)| format!(" {:.0} Mb/s", b as f64 * 8.0 / sec / 1e6))
        .unwrap_or_default();
    format!("{}x{}{transfer}{dv}{rate}", p.width, p.height)
}

/// The link answers with a clip of a few MB where its label promised a film: the notice a debrid
/// service plays while it is still fetching the file.
fn is_stand_in(s: &Source, bytes: Option<u64>) -> bool {
    bytes.is_some_and(|b| b > 0 && b < notice_below(s))
}

/// A file smaller than this many bytes is such a notice, not what the source promised (0: any may
/// be it). The size of a whole season is not the file's, but an episode has its part of it, and
/// none in 1080p or more is as small as that.
pub fn notice_below(s: &Source) -> u64 {
    /// Few seasons have more episodes.
    const LONG_SEASON: u64 = 30;
    const LARGEST_NOTICE: u64 = 40_000_000;
    let promised = s.labelled_bytes.max(s.size_bytes).unwrap_or(0);
    let least = if s.pack && quality_rank(s.quality) <= quality_rank(Some("1080p")) {
        LARGEST_NOTICE
    } else if s.pack {
        promised / LONG_SEASON / 10
    } else if promised >= 200_000_000 {
        promised / 10
    } else {
        0
    };
    least.min(LARGEST_NOTICE)
}

/// Reject hidden trailers, bumpers, or broken short clips when the container reports a real duration.
pub(super) fn duration_plausible(
    pic: &crate::tracks::Picture,
    expected_seconds: Option<f64>,
    is_episode: bool,
) -> bool {
    let Some(secs) = pic.seconds else { return true };
    if secs < 120.0 {
        return false;
    }
    if let Some(exp) = expected_seconds.filter(|e| *e >= 1200.0) {
        let min_secs = if is_episode {
            (exp * 0.35).max(120.0)
        } else {
            (exp * 0.45).max(300.0)
        };
        if secs < min_secs {
            return false;
        }
    }
    true
}

/// What one round of link checks found.
#[derive(Default)]
pub(super) struct Wave {
    pub working: Vec<VerifiedSource>,
    pub debrid: Option<String>,
    pub stats: ProbeStats,
    /// `probe_key` of every link that gave a final answer: it works, or it failed.
    pub settled: HashSet<String>,
    /// How many groups, from the first, were checked.
    pub started: usize,
}

/// Probe `ReleaseGroup`s concurrently, `width` at once. Within each group task, if mirror #1 fails
/// (e.g. uncached debrid status clip), immediately fail over to mirror #2/#3. While nothing works
/// the next group starts as soon as one fails, and a few more when nobody answers for a while, so
/// a silent link never keeps good ones behind it unchecked. Stops as soon as no pending group's
/// optimistic key can beat the best verified working candidate, or on a tier-aware grace deadline.
/// `in_hand`: what an earlier round found.
#[allow(clippy::too_many_arguments)]
pub(super) async fn probe_wave(
    wave: Vec<ReleaseGroup>,
    width: usize,
    lang: Option<&'static crate::addons::Language>,
    orig_lang: Option<&str>,
    ctx: &AutoplayContext,
    cap: Option<tokio::time::Instant>,
    line: std::sync::Arc<LineCheck>,
    dv_screen: bool,
    in_hand: Option<UnifiedKey>,
    wanted_film: fn(&VerifiedSource, Option<f64>) -> bool,
) -> Wave {
    let pack_episodes = ctx.pack_episodes;
    let expected_seconds = ctx.expected_seconds;
    let is_episode = ctx.episode_code.is_some() || pack_episodes.is_some();
    let orig_key = orig_lang.map(str::to_owned);
    on_source_runtime(async move {
        let mut jobs = tokio::task::JoinSet::new();
        let settled = std::sync::Arc::new(Mutex::new(HashSet::<String>::new()));
        let start = |jobs: &mut tokio::task::JoinSet<_>, i: usize, again: bool| {
            let settled = settled.clone();
            let mut mirrors = wave[i].mirrors.clone();
            let orig_key = orig_key.clone();
            let line = line.clone();
            jobs.spawn(async move {
                if again {
                    tokio::time::sleep(FETCHING_PAUSE).await;
                }
                let mut last_status: Option<String> = None;
                let mut last_http_429 = false;
                let mut st = ProbeStats::default();
                // The link that was checked ahead, if one was, has its answer first.
                mirrors.sort_by_cached_key(|m| !is_asked(m));
                let mut fetching: Vec<Source> = Vec::new();
                for mirror in mirrors {
                    if fetching.iter().any(|f| same_file(f, &mirror)) {
                        if let Ok(mut s) = settled.lock() {
                            s.insert(probe_key(&mirror));
                        }
                        continue;
                    }
                    if st.probed == MAX_MIRRORS_PER_GROUP {
                        break;
                    }
                    st.probed += 1;
                    // A small file may come from a server that is no measure.
                    let big = mirror.size_bytes.is_none_or(|b| b >= 3_000_000_000);
                    let asked = std::time::Instant::now();
                    let outcome = probe_one(mirror.clone(), big.then(|| line.clone())).await;
                    // Silent to the end is no answer, whichever limit was reached first.
                    let silent = outcome.is_none() && asked.elapsed() >= PROBE_TIMEOUT;
                    // "Too many requests" says nothing about the file.
                    if !silent && outcome.as_ref().is_none_or(|r| r.ok || r.status != 429) {
                        if let Ok(mut s) = settled.lock() {
                            s.insert(probe_key(&mirror));
                        }
                    }
                    let Some(result) = outcome else {
                        st.timeout += 1;
                        continue;
                    };
                    if !result.ok {
                        if result.debrid.is_some() {
                            st.debrid += 1;
                            if result.debrid.as_deref() == Some("downloading") {
                                fetching.push(mirror);
                            }
                            last_status = result.debrid;
                        } else if result.status == 429 {
                            st.http_429 += 1;
                            last_http_429 = true;
                        } else if (400..500).contains(&result.status) {
                            st.http_4xx += 1;
                        } else if result.status >= 500 {
                            st.http_5xx += 1;
                        } else if matches!(result.status, 200 | 206) {
                            st.small += 1;
                        } else {
                            st.timeout += 1;
                        }
                        continue;
                    }
                    if let Some(pic) = &result.picture {
                        if !duration_plausible(pic, expected_seconds, is_episode) {
                            st.short_clip += 1;
                            continue;
                        }
                    }
                    let audio = lang.zip(result.tracks.as_ref()).and_then(|(l, t)| {
                        crate::tracks::in_language(t, l.key)
                            .map(|has| (has, crate::tracks::primary_in_language(t, l.key)))
                    });
                    let has_original_lang = orig_key
                        .as_deref()
                        .zip(result.tracks.as_ref())
                        .is_some_and(|(o, t)| crate::tracks::in_language(t, o) == Some(true));
                    let mut src = mirror;
                    src.in_language = audio.map(|(has, _)| has);
                    if let Some(picture) = result.picture {
                        src = with_picture(src, picture);
                    }
                    if let Some(tracks) = &result.tracks {
                        let main_count = tracks
                            .iter()
                            .filter(|t| !t.extra())
                            .count()
                            .min(u8::MAX as usize) as u8;
                        if main_count > 0 {
                            src.audio_tracks_count = Some(main_count);
                        }
                        src.extra_audio_tracks = tracks
                            .iter()
                            .enumerate()
                            .filter_map(|(idx, t)| t.extra().then_some(idx))
                            .collect();
                    }
                    if result.video_codec.is_some() {
                        src.video_codec = result.video_codec;
                    }
                    if let Some(url) = result.resolved {
                        // Never carry origin-scoped auth headers onto a redirected third-party CDN URL.
                        if !same_origin(&src.url, &url) {
                            src.headers.retain(|(k, _)| is_public_header(k));
                        }
                        src.url = url;
                    }
                    if let Some(bytes) = result.bytes.filter(|b| *b > 0) {
                        src.size_bytes = Some(bytes);
                        src.size = Some(binary_size(bytes as f64));
                        src.declared_size = true;
                        src.labelled_bytes = None;
                        src.pack = false;
                    }
                    return (
                        i,
                        Some(VerifiedSource {
                            source: src,
                            audio,
                            has_original_lang,
                        }),
                        None,
                        false,
                        st,
                    );
                }
                (i, None, last_status, last_http_429, st)
            });
        };
        let mut next_group = width.min(wave.len());
        for i in 0..next_group {
            start(&mut jobs, i, false);
        }
        let mut pending: HashSet<usize> = (0..next_group).collect();
        let mut asked_again = vec![0u8; wave.len()];
        let mut widen_at = tokio::time::Instant::now() + PROBE_PATIENCE;
        let mut working: Vec<VerifiedSource> = Vec::new();
        let mut debrid = None;
        let mut wave_stats = ProbeStats::default();
        let mut deadline: Option<tokio::time::Instant> = cap;
        let mut first_working_at: Option<tokio::time::Instant> = None;
        let started = std::time::Instant::now();
        let trace = std::env::var_os("VEYLO_PROBE_TRACE").is_some();
        while !pending.is_empty() {
            let waiting_groups = working.is_empty() && next_group < wave.len();
            let widen = waiting_groups.then_some(widen_at);
            let until = deadline.into_iter().chain(widen).min();
            let next = match until {
                Some(at) => match tokio::time::timeout_at(at, jobs.join_next()).await {
                    Ok(n) => n,
                    Err(_) if widen == until && widen != deadline => {
                        let end = (next_group + PROBE_NEXT).min(wave.len());
                        for i in next_group..end {
                            start(&mut jobs, i, false);
                            pending.insert(i);
                        }
                        next_group = end;
                        widen_at += PROBE_PATIENCE;
                        continue;
                    }
                    Err(_) => break,
                },
                None => jobs.join_next().await,
            };
            let Some(Ok((i, found, status, hit_429, st))) = next else {
                if next.is_none() {
                    break;
                } else {
                    continue;
                }
            };
            wave_stats.add(st);
            pending.remove(&i);
            if trace {
                let rep = &wave[i].mirrors[0];
                let what = match &found {
                    Some(v) => format!(
                        "OK bytes={:?} {}",
                        v.source.size_bytes,
                        picture_summary(&v.source)
                    ),
                    None => format!("FAIL status={status:?} 429={hit_429}"),
                };
                // Never log raw filenames into DIAG_RING: log only technical summary.
                dev_log(&format!(
                    "  wave #{i} ({} mirrors) {} -> {what} at {} ms",
                    wave[i].mirrors.len(),
                    source_summary(rep),
                    started.elapsed().as_millis()
                ));
            }
            let fetching = status.as_deref() == Some("downloading")
                && i < FETCHING_FIRST
                && asked_again[i] < FETCHING_ASKS;
            if let Some(verified) = found.filter(|f| wanted_film(f, expected_seconds)) {
                working.push(verified);
            } else if status.is_some() {
                debrid = status;
            } else if hit_429 && debrid.is_none() {
                debrid = Some("busy".into());
            }
            if working.is_empty() && next_group < wave.len() {
                start(&mut jobs, next_group, false);
                pending.insert(next_group);
                next_group += 1;
            }
            let budget = BandwidthBudget::current();
            let keys = working.iter().map(|w| {
                unified_key(
                    &w.source,
                    episode_size(&w.source, pack_episodes).unwrap_or(0),
                    w.audio,
                    w.has_original_lang,
                    lang,
                    expected_seconds,
                    budget,
                    dv_screen,
                    None,
                )
            });
            let Some(best_key) = keys.chain(in_hand).min() else {
                if fetching {
                    asked_again[i] += 1;
                    start(&mut jobs, i, true);
                    pending.insert(i);
                }
                continue;
            };
            let wanted = rivals_wanted_verified(&working, lang, pack_episodes, dv_screen);
            // Whether a group can optimistically beat our best verified source, and if so whether
            // by a strictly higher tier (better language, decodable, better budget fit, or better
            // HDR/resolution class).
            let could_beat = |g: usize| {
                let rep = &wave[g].mirrors[0];
                let sz = episode_size(rep, pack_episodes).unwrap_or(0);
                let opt = optimistic_key(rep, sz, lang, expected_seconds, budget, dv_screen);
                if opt >= best_key && (wanted.is_none() || remux_class(rep) != wanted) {
                    return None;
                }
                let higher_quality = match (opt.8, best_key.8) {
                    (QualityOrder::Fit(a, _, _, _), QualityOrder::Fit(b, _, _, _)) => {
                        (a.0 .0, a.0 .1) > (b.0 .0, b.0 .1)
                    }
                    (QualityOrder::Fit(..), QualityOrder::OverBudget(..)) => true,
                    _ => false,
                };
                let higher =
                    (opt.0, opt.1, opt.2, opt.3) < (best_key.0, best_key.1, best_key.2, best_key.3);
                Some(higher || higher_quality)
            };
            // What is being fetched is waited for only where it is better by a whole tier.
            if fetching && could_beat(i) == Some(true) {
                asked_again[i] += 1;
                start(&mut jobs, i, true);
                pending.insert(i);
            }
            if working.is_empty() {
                continue;
            }
            let now = tokio::time::Instant::now();
            let first = *first_working_at.get_or_insert(now);
            let hopes: Vec<bool> = pending.iter().filter_map(|&p| could_beat(p)).collect();
            if hopes.is_empty() {
                break;
            }
            let grace = if hopes.contains(&true) {
                PROBE_GRACE_HIGH
            } else {
                PROBE_GRACE_SAME
            };
            let target = first + grace;
            deadline = Some(cap.map_or(target, |c| c.min(target)));
        }
        // Which of them fits is a matter of the line: while it is being measured that is waited
        // for.
        let until = tokio::time::Instant::now() + SPEED_BURST_MAX_TIME;
        while line.is_under_way() && !working.is_empty() {
            match tokio::time::timeout_at(until, jobs.join_next()).await {
                Ok(Some(Ok((_, found, _, _, st)))) => {
                    wave_stats.add(st);
                    working.extend(found.filter(|f| wanted_film(f, expected_seconds)));
                }
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
        // The others are called off. Whoever has its answer already gives it: it counts as checked.
        jobs.abort_all();
        while let Some(done) = jobs.join_next().await {
            if let Ok((_, found, _, _, st)) = done {
                wave_stats.add(st);
                working.extend(found.filter(|f| wanted_film(f, expected_seconds)));
            }
        }
        let settled = settled.lock().map(|s| s.clone()).unwrap_or_default();
        Wave {
            working,
            debrid,
            stats: wave_stats,
            settled,
            started: next_group,
        }
    })
    .await
    .unwrap_or_default()
}

/// `Pick::debrid` when the only direct links are under 1080p (Play never chooses those).
pub(super) const BELOW_1080P: &str = "below-1080p";
/// `Pick::debrid` when no playable source matched the requested title (strict title safety).
pub(super) const NO_MATCHING_TITLE: &str = "no-matching-title";
/// `Pick::debrid` when no installed add-on offers streams.
pub(super) const NO_PROVIDER: &str = "no-provider";
/// `Pick::debrid` when the add-ons answered with nothing that can be opened.
pub(super) const NO_SOURCES: &str = "no-sources";
/// `Pick::debrid` when there is nothing to open and an add-on did not answer.
pub(super) const NO_ANSWER: &str = "no-answer";

/// Why Play could not choose a source (`reason`: `Pick::debrid`).
pub fn no_source_message(reason: Option<&str>) -> &'static str {
    match reason {
        Some(NO_PROVIDER) => tr!("No playable source. Add a provider in Settings."),
        Some(NO_SOURCES) => tr!("Your providers have nothing to play for this title right now. Try again later."),
        Some(NO_ANSWER) => tr!("Your providers did not answer. Check your connection, or try again in a moment."),
        Some("downloading") => tr!("This source is still preparing the file. Try again later or choose another source."),
        Some("failed") => tr!("This source could not provide the file. Choose another source."),
        Some("busy") => tr!("Your sources are refusing requests for a moment (too many at once). Try again in a minute."),
        Some(BELOW_1080P) => tr!("No source is 1080p or better, so Play didn't choose one. Use \"Choose a source\" on its page."),
        Some(NO_MATCHING_TITLE) => tr!("No source matched this title, so Play didn't start the wrong one. Use \"Choose a source\" on its page."),
        _ => tr!("No source responded. Try again or choose another source."),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Runs `f` with this thread's Play ranking seeing `caps` as the device's decoders.
    fn with_decode_caps<T>(caps: Option<DecodeCaps>, f: impl FnOnce() -> T) -> T {
        TEST_DECODE_CAPS.with(|c| c.set(caps));
        let out = f();
        TEST_DECODE_CAPS.with(|c| c.set(None));
        out
    }

    fn named(title: &str) -> Source {
        source_of(
            "A",
            &json!({"title": title, "url": format!("https://x.invalid/{}", title.len())}),
        )
    }

    fn verified_order(list: &[Source]) -> Vec<Source> {
        let items = list
            .iter()
            .cloned()
            .map(|source| VerifiedSource {
                source,
                audio: None,
                has_original_lang: false,
            })
            .collect();
        rank_verified(
            items,
            None,
            None,
            Some(7200.0),
            BandwidthBudget::unlimited(),
            false,
        )
        .into_iter()
        .map(|w| w.source)
        .collect()
    }

    /// AV1 with no decoder, H.264 and HEVC in hardware.
    fn no_av1() -> DecodeCaps {
        DecodeCaps {
            av1: CodecDecode::default(),
            ..DecodeCaps::ALL_HARDWARE
        }
    }

    #[test]
    fn undecodable_av1_gives_way_to_hevc_of_the_same_quality() {
        let av1 = named("Film 2025 2160p WEB-DL HDR10 AV1 💾 20 GB");
        let hevc = named("Film 2025 2160p WEB-DL HDR10 HEVC 💾 20 GB");
        let list = vec![hevc.clone(), av1.clone()];
        // Unknown decoders: AV1 first, as before.
        assert_eq!(play_order_for(&list, None, None)[0], av1);
        assert_eq!(verified_order(&list)[0], av1);
        with_decode_caps(Some(no_av1()), || {
            assert_eq!(
                decode_path(&av1, decode_caps().as_ref()),
                DecodePath::Unsupported
            );
            let order = play_order_for(&list, None, None);
            assert_eq!(
                order,
                vec![hevc.clone(), av1.clone()],
                "demoted, not hidden"
            );
            assert_eq!(verified_order(&list), vec![hevc.clone(), av1.clone()]);
            // Undecodable goes after every decodable file, even a lower class.
            let sdr_1080 = named("Film 2025 1080p WEB-DL x264 💾 8 GB");
            let order = play_order_for(&[av1.clone(), sdr_1080.clone()], None, None);
            assert_eq!(order, vec![sdr_1080.clone(), av1.clone()]);
            assert_eq!(
                verified_order(&[av1.clone(), sdr_1080.clone()]),
                vec![sdr_1080, av1.clone()]
            );
        });
        // AV1 only in software (dav1d): hardware HEVC wins within the class, even when smaller...
        let sw_av1 = DecodeCaps {
            av1: CodecDecode {
                software: Some(MaxPicture::ANY),
                software_10bit: Some(MaxPicture::ANY),
                ..CodecDecode::default()
            },
            ..DecodeCaps::ALL_HARDWARE
        };
        let big_av1 = named("Film 2025 2160p WEB-DL HDR10 AV1 💾 24 GB");
        with_decode_caps(Some(sw_av1), || {
            assert_eq!(
                decode_path(&big_av1, decode_caps().as_ref()),
                DecodePath::Software
            );
            assert_eq!(
                play_order_for(&[big_av1.clone(), hevc.clone()], None, None)[0],
                hevc
            );
            assert_eq!(verified_order(&[big_av1.clone(), hevc.clone()])[0], hevc);
            // ...but a software 4K HDR file still beats a hardware 1080p SDR one.
            let sdr_1080 = named("Film 2025 1080p WEB-DL HEVC 💾 8 GB");
            assert_eq!(
                play_order_for(&[sdr_1080.clone(), big_av1.clone()], None, None)[0],
                big_av1
            );
            assert_eq!(verified_order(&[sdr_1080, big_av1.clone()])[0], big_av1);
        });
    }

    #[test]
    fn decodable_everywhere_keeps_the_order() {
        let list: Vec<Source> = [
            "Film 2025 2160p WEB-DL HDR10 AV1 💾 20 GB",
            "Film 2025 2160p WEB-DL HDR10 HEVC 💾 20 GB",
            "Film 2025 2160p BluRay REMUX HDR10 HEVC 💾 60 GB",
            "Film 2025 2160p WEB-DL DV HEVC 💾 18 GB",
            "Film 2025 2160p WEB-DL HDR10+ HEVC 💾 16 GB",
            "Film 2025 2160p WEB x265 10bit 💾 9 GB",
            "Film 2025 1080p WEB-DL x264 💾 8 GB",
            "Film 2025 1080p WEB-DL Hi10P x264 💾 6 GB",
            "Film 2025 1080p BluRay x265 💾 12 GB",
            "Film 2025 1080p WEBRip AV1 💾 3 GB",
            "Film 2025 2160p AI Upscaled HEVC 💾 30 GB",
            "Film 2025 WEB-DL HEVC 💾 5 GB",
        ]
        .iter()
        .map(|t| named(t))
        .collect();
        let before = (play_order_for(&list, None, None), verified_order(&list));
        let sized = CodecDecode {
            hardware: Some(MaxPicture::new(4096, 2304)),
            hardware_10bit: Some(MaxPicture::new(4096, 2304)),
            ..CodecDecode::default()
        };
        for caps in [
            DecodeCaps::ALL_HARDWARE,
            DecodeCaps {
                h264: sized,
                hevc: sized,
                av1: sized,
            },
        ] {
            let after = with_decode_caps(Some(caps), || {
                (play_order_for(&list, None, None), verified_order(&list))
            });
            assert_eq!(after, before, "{caps:?}");
        }
        // Everything in software (no hardware decoder at all) is one tier too: same order.
        let soft = with_decode_caps(Some(DecodeCaps::ALL_HARDWARE.software_only()), || {
            assert_eq!(
                decode_path(&list[0], decode_caps().as_ref()),
                DecodePath::Unsupported
            );
            (play_order_for(&list, None, None), verified_order(&list))
        });
        assert_eq!(soft, before);
        let every_sw = CodecDecode {
            software: Some(MaxPicture::ANY),
            software_10bit: Some(MaxPicture::ANY),
            ..CodecDecode::default()
        };
        let sw = DecodeCaps {
            h264: every_sw,
            hevc: every_sw,
            av1: every_sw,
        };
        assert_eq!(
            with_decode_caps(Some(sw), || (
                play_order_for(&list, None, None),
                verified_order(&list)
            )),
            before
        );
    }

    #[test]
    fn ten_bit_and_size_limits_decide_what_decodes() {
        let hdr = named("Film 2025 2160p WEB-DL HDR10 HEVC 💾 20 GB");
        let sdr = named("Film 2025 2160p WEB-DL HEVC 💾 18 GB");
        let tagged = named("Film 2025 2160p WEB x265 10bit 💾 18 GB");
        let dv = named("Film 2025 2160p WEB-DL DV HEVC 💾 18 GB");
        assert!(is_ten_bit(&hdr) && is_ten_bit(&tagged) && is_ten_bit(&dv) && !is_ten_bit(&sdr));
        // An 8-bit-only HEVC decoder (no Main10): HDR, DV and 10bit files can't play.
        let eight_bit = DecodeCaps {
            hevc: CodecDecode {
                hardware: Some(MaxPicture::ANY),
                ..CodecDecode::default()
            },
            ..DecodeCaps::ALL_HARDWARE
        };
        with_decode_caps(Some(eight_bit), || {
            let caps = decode_caps();
            assert_eq!(decode_path(&hdr, caps.as_ref()), DecodePath::Unsupported);
            assert_eq!(decode_path(&tagged, caps.as_ref()), DecodePath::Unsupported);
            assert_eq!(decode_path(&dv, caps.as_ref()), DecodePath::Unsupported);
            assert_eq!(decode_path(&sdr, caps.as_ref()), DecodePath::Hardware);
            // HDR normally first: here the 8-bit SDR file plays first.
            assert_eq!(
                play_order_for(&[hdr.clone(), sdr.clone()], None, None)[0],
                sdr
            );
            assert_eq!(verified_order(&[hdr.clone(), sdr.clone()])[0], sdr);
        });
        assert_eq!(
            play_order_for(&[sdr.clone(), hdr.clone()], None, None)[0],
            hdr
        );
        // A Main10 decoder up to 1080p (a phone's): 4K HDR can't play, 1080p HDR can.
        let small = DecodeCaps {
            hevc: CodecDecode {
                hardware: Some(MaxPicture::new(1920, 1088)),
                hardware_10bit: Some(MaxPicture::new(1920, 1088)),
                ..CodecDecode::default()
            },
            ..DecodeCaps::ALL_HARDWARE
        };
        let hdr_1080 = named("Film 2025 1080p WEB-DL HDR10 HEVC 💾 6 GB");
        with_decode_caps(Some(small), || {
            let caps = decode_caps();
            assert_eq!(decode_path(&hdr, caps.as_ref()), DecodePath::Unsupported);
            assert_eq!(decode_path(&hdr_1080, caps.as_ref()), DecodePath::Hardware);
            assert_eq!(
                play_order_for(&[hdr.clone(), hdr_1080.clone()], None, None)[0],
                hdr_1080
            );
            // The header's picture size counts over the label's.
            let mut big = hdr_1080.clone();
            big.picture = Some(crate::tracks::Picture {
                width: 3840,
                height: 2160,
                transfer: crate::tracks::Transfer::Pq,
                ..Default::default()
            });
            assert_eq!(decode_path(&big, caps.as_ref()), DecodePath::Unsupported);
        });
        // Hi10P H.264: no hardware decoder takes it; a 10-bit software one (libavcodec) does.
        let hi10 = named("Film 2025 1080p WEB-DL Hi10P x264 💾 6 GB");
        let avc = named("Film 2025 1080p WEB-DL x264 💾 6 GB");
        let h264 = CodecDecode {
            hardware: Some(MaxPicture::ANY),
            software: Some(MaxPicture::ANY),
            software_10bit: Some(MaxPicture::ANY),
            ..CodecDecode::default()
        };
        let caps = DecodeCaps {
            h264,
            ..DecodeCaps::ALL_HARDWARE
        };
        assert_eq!(decode_path(&hi10, Some(&caps)), DecodePath::Software);
        assert_eq!(decode_path(&avc, Some(&caps)), DecodePath::Hardware);
        // Unknown capabilities never move a source.
        assert_eq!(decode_path(&hi10, None), DecodePath::Hardware);
        assert_eq!(
            MaxPicture::larger(
                Some(MaxPicture::new(1920, 1080)),
                Some(MaxPicture::new(3840, 2160))
            ),
            Some(MaxPicture::new(3840, 2160))
        );
        assert_eq!(
            MaxPicture::larger(Some(MaxPicture::ANY), Some(MaxPicture::new(3840, 2160))),
            Some(MaxPicture::ANY)
        );
        assert_eq!(MaxPicture::larger(None, None), None);
        assert!(
            MaxPicture::new(4096, 2160).fits(3840, 1608)
                && !MaxPicture::new(1920, 1080).fits(2560, 1440)
        );
    }

    #[test]
    fn playable_rejects_non_video_extensions_and_tiny_samples() {
        let mk = |title: &str, filename: &str, bytes: u64| {
            source_of(
                "A",
                &json!({
                    "title": title, "url": "https://x.invalid/v",
                    "behaviorHints": {"filename": filename, "videoSize": bytes}
                }),
            )
        };
        assert!(!playable(&mk(
            "Film 2160p HDR",
            "Film.2160p.iso",
            50_000_000_000
        )));
        assert!(!playable(&mk(
            "Film 2160p HDR",
            "Film.2160p.rar",
            50_000_000_000
        )));
        assert!(!playable(&mk("Film 2160p HDR", "Film.2160p.srt", 100_000)));
        assert!(!playable(&mk(
            "Film.2025.2160p.SAMPLE.mkv",
            "Film.2025.2160p.sample.mkv",
            50_000_000
        )));
        assert!(playable(&mk(
            "Film.2025.2160p.HDR.mkv",
            "Film.2025.2160p.HDR.mkv",
            25_000_000_000
        )));
        // A full film whose title happens to contain "Sample" is not rejected.
        assert!(playable(&mk(
            "The Sample 2025 1080p WEB-DL",
            "The.Sample.2025.1080p.mkv",
            5_000_000_000
        )));
    }

    #[test]
    fn dolby_vision_only_ranks_with_hdr_on_dv_screens_only() {
        let src =
            |title: &str| source_of("A", &json!({"title": title, "url": "https://x.invalid/a"}));
        let dv = src("Film 2025 2160p DV WEB-DL 💾 25 GB");
        let sdr = src("Film 2025 2160p WEB-DL 💾 30 GB");
        // Non-DV screen: SDR beats DV-only.
        assert!(
            order_key_for(&sdr, 30_000_000_000, None, false)
                < order_key_for(&dv, 25_000_000_000, None, false)
        );
        // Native DV screen: DV-only beats SDR.
        assert!(
            order_key_for(&dv, 25_000_000_000, None, true)
                < order_key_for(&sdr, 30_000_000_000, None, true)
        );
    }

    #[test]
    fn remux_class_uses_verified_header_hdr() {
        use crate::tracks::{Picture, Transfer};
        let mut unlabeled_hdr = source_of(
            "A",
            &json!({"title": "Film 2160p REMUX 60 GB", "url": "https://x.invalid/1"}),
        );
        unlabeled_hdr = with_picture(
            unlabeled_hdr,
            Picture {
                width: 3840,
                height: 2160,
                transfer: Transfer::Pq,
                dolby_vision: None,
                seconds: Some(7200.0),
            },
        );
        let labeled_hdr = source_of(
            "A",
            &json!({"title": "Film 2160p HDR REMUX 65 GB", "url": "https://x.invalid/2"}),
        );
        assert_eq!(remux_class(&unlabeled_hdr), remux_class(&labeled_hdr));
    }

    #[test]
    fn same_origin_guards_redirected_header_forwarding() {
        assert!(same_origin(
            "https://addon.example/a",
            "https://addon.example/b"
        ));
        assert!(!same_origin(
            "https://addon.example/a",
            "https://cdn.other.example/file.mkv"
        ));
        assert!(!same_origin(
            "https://addon.example:8443/a",
            "https://addon.example/a"
        ));
    }

    #[test]
    fn autoplay_ranking_matrix_language_trial_and_rivals() {
        let mk = |addon: &str, title: &str, url: &str| {
            source_of(addon, &json!({"title": title, "url": url}))
        };
        let ita_4k = mk(
            "Addon A",
            "Film 2025 2160p HDR ITA 💾 20 GB",
            "https://x.invalid/ita-4k",
        );
        let ita_trial = mk(
            "Addon A",
            "Film 2025 2160p HDR ITA FREE TRIAL 💾 30 GB",
            "https://x.invalid/ita-trial",
        );
        let ita_1080 = mk(
            "Addon B",
            "Film 2025 1080p ITA 💾 12 GB",
            "https://x.invalid/ita-1080",
        );
        let multi = mk(
            "Addon B",
            "Film 2025 2160p HDR MULTI 💾 40 GB",
            "https://x.invalid/multi",
        );
        let eng_only = mk(
            "Addon B",
            "Film 2025 2160p HDR ENG 💾 50 GB",
            "https://x.invalid/eng",
        );
        let order = play_order_for(
            &[
                eng_only.clone(),
                ita_trial.clone(),
                multi.clone(),
                ita_4k.clone(),
                ita_1080.clone(),
            ],
            None,
            Some("italian"),
        );
        let urls: Vec<&str> = order.iter().map(|s| s.url.as_str()).collect();
        // Tier 0 (Italian claimed): full 4K > full 1080p > trial; Tier 1 (untagged/MULTI); Tier 2 (other language only).
        assert_eq!(
            urls,
            [
                ita_4k.url.as_str(),
                ita_1080.url.as_str(),
                ita_trial.url.as_str(),
                multi.url.as_str(),
                eng_only.url.as_str()
            ]
        );

        // Rivals wanted asks for up to REMUX_RIVALS working remuxes of the best class.
        let r1 = mk(
            "Addon B",
            "Film 2025 2160p HDR REMUX 💾 65 GB",
            "https://x.invalid/r1",
        );
        let r2 = mk(
            "Addon B",
            "Film 2025 2160p HDR REMUX 💾 60 GB",
            "https://x.invalid/r2",
        );
        let r3 = mk(
            "Addon B",
            "Film 2025 2160p HDR REMUX 💾 58 GB",
            "https://x.invalid/r3",
        );
        assert!(rivals_wanted(&[r1.clone(), r2.clone()], None, None).is_some());
        assert!(rivals_wanted(&[r1, r2, r3], None, None).is_none());
    }

    #[test]
    fn file_header_reads_chunked_206_and_never_leaks_headers_cross_origin() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let clip = include_bytes!("../../assets/selftest.mp4");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen_headers = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
            let seen_srv = seen_headers.clone();
            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut req_buf = [0u8; 2048];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    seen_srv.lock().unwrap().push(String::from_utf8_lossy(&req_buf[..n]).to_lowercase());
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        clip.len() - 1, clip.len(), clip.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(clip).await;
                }
            });
            let client = veylo_http::client().build().unwrap();
            let local_url = format!("http://127.0.0.1:{port}/video.mp4");
            // Same-origin fetch: Authorization header is sent; picture and audio track parse.
            let mut src = source_of("A", &json!({"title": "Film 2160p", "url": local_url}));
            src.headers.push(("Authorization".into(), "Bearer secret-token".into()));
            let (tracks, pic, _) = file_header_with_client(&client, src.clone(), None).await;
            assert_eq!(tracks.as_ref().map(Vec::len), Some(1));
            assert_eq!(pic.map(|p| (p.width, p.height)), Some((320, 240)));

            // Cross-origin resolved URL: Authorization header MUST NOT be forwarded.
            src.url = "https://addon.origin.invalid/resolve/123".into();
            let (tracks2, pic2, _) = file_header_with_client(&client, src, Some(local_url)).await;
            assert_eq!(tracks2.as_ref().map(Vec::len), Some(1));
            assert_eq!(pic2.map(|p| (p.width, p.height)), Some((320, 240)));

            server.await.unwrap();
            let reqs = seen_headers.lock().unwrap();
            assert!(reqs[0].contains("authorization: bearer secret-token"), "same-origin must send header");
            assert!(!reqs[1].contains("secret-token"), "cross-origin resolved URL must never receive origin secret headers");
        });
    }

    #[test]
    fn digger_rejects_telesync_and_off_title_never_beats_on_title() {
        let mk = |name: &str, bytes: u64| {
            source_of(
                "AIOStreams",
                &json!({
                    "title": name, "url": format!("https://x.invalid/{}", name.len() + (bytes as usize % 997)),
                    "behaviorHints": {"filename": name, "videoSize": bytes}
                }),
            )
        };
        // Bare TS / D.TS.1O8Op camrips are rejected, while MPEG-TS `.ts` container stays playable.
        assert!(!playable(&mk(
            "Digger.2026.TS.1080p.MULTi.mkv",
            4_600_000_000
        )));
        assert!(!playable(&mk("Digger.2026.D.TS.1O8Op.mkv", 4_400_000_000)));
        assert!(!playable(&mk(
            "Digger.2026.TS.1080p.Dragon.Money.Studio",
            4_400_000_000
        )));
        assert!(playable(&mk(
            "Digger.2026.1080p.WEB.H264-POKE.mkv",
            1_700_000_000
        )));
        assert!(playable(&mk(
            "Film.2025.2160p.UHD.BluRay.REMUX.HEVC.ts",
            55_000_000_000
        )));

        // Off-title Judy (with English audio) MUST NEVER beat on-title Digger even when Digger audio is unread/other.
        let mut digger = mk("Digger.2026.1080p.WEB.H264-POKE.mkv", 1_700_000_000);
        let mut judy = mk("Judy.BDRemux.1080p.pk.mkv", 18_400_000_000);
        digger.off_title = !names_title(&digger, "Digger", Some(2026));
        judy.off_title = !names_title(&judy, "Digger", Some(2026));
        assert!(!digger.off_title && judy.off_title);

        let ranked = rank_verified(
            vec![
                VerifiedSource {
                    source: judy.clone(),
                    audio: Some((true, true)),
                    has_original_lang: true,
                },
                VerifiedSource {
                    source: digger.clone(),
                    audio: Some((false, false)),
                    has_original_lang: false,
                },
            ],
            crate::addons::language("english"),
            None,
            Some(6600.0),
            BandwidthBudget::unlimited(),
            false,
        );
        assert_eq!(ranked[0].source.filename, digger.filename);

        // Manual Source Chooser also flags Judy as off-title and sorts Digger ahead of it.
        let ctx = AutoplayContext::simple("Digger", Some(2026), None);
        let mut manual = vec![judy.clone(), digger.clone()];
        classify_manual_sources_with(&mut manual, &ctx);
        assert_eq!(manual[0].filename, digger.filename);
        assert!(!manual[0].off_title);
        assert!(manual[1].off_title);
    }

    #[test]
    fn untagged_english_4k_beats_tagged_1080p_while_italian_prefers_italian() {
        let mk = |name: &str, url: &str, bytes: u64| {
            source_of(
                "AIOStreams",
                &json!({
                    "title": name, "url": url,
                    "behaviorHints": {"filename": name, "videoSize": bytes}
                }),
            )
        };
        let yts_4k = mk(
            "Clashing.Through.The.Snow.2026.2160p.4K.WEB.x265.10bit.AAC5.1-YTS.mkv",
            "https://x.invalid/yts",
            4_900_000_000,
        );
        let mircrew = mk(
            "Clashing Through the Snow (2026) 1080p H264 iTA EnG AC3-MIRCrew.mkv",
            "https://x.invalid/mir",
            2_500_000_000,
        );
        let amen_vf = mk(
            "Clashing.Through.The.Snow.2026.MULTI.VF2.2160p.WEB.DV.HDR10+.H265-Amen.mkv",
            "https://x.invalid/amen",
            10_200_000_000,
        );

        // English user: untagged 4K YTS (audio: None) beats tagged 1080p MIRCrew (audio: Some((true, false))).
        let eng = rank_verified(
            vec![
                VerifiedSource {
                    source: mircrew.clone(),
                    audio: Some((true, false)),
                    has_original_lang: true,
                },
                VerifiedSource {
                    source: yts_4k.clone(),
                    audio: None,
                    has_original_lang: false,
                },
            ],
            crate::addons::language("english"),
            None,
            Some(6600.0),
            BandwidthBudget::unlimited(),
            false,
        );
        assert_eq!(eng[0].source.url, yts_4k.url);

        // Italian user: MIRCrew (verified Italian) beats Amen (French+English only) and untagged YTS.
        let ita = rank_verified(
            vec![
                VerifiedSource {
                    source: amen_vf,
                    audio: Some((false, false)),
                    has_original_lang: true,
                },
                VerifiedSource {
                    source: yts_4k,
                    audio: None,
                    has_original_lang: false,
                },
                VerifiedSource {
                    source: mircrew.clone(),
                    audio: Some((true, true)),
                    has_original_lang: true,
                },
            ],
            crate::addons::language("italian"),
            None,
            Some(6600.0),
            BandwidthBudget::unlimited(),
            false,
        );
        assert_eq!(ita[0].source.url, mircrew.url);
    }

    #[test]
    fn release_groups_preserve_mirrors_for_failover_and_dedup_across_scrapers() {
        let mk = |addon: &str, name: &str, url: &str, bytes: u64| {
            source_of(
                addon,
                &json!({
                    "title": name, "url": url,
                    "behaviorHints": {"filename": name, "videoSize": bytes}
                }),
            )
        };
        let amen1 = mk(
            "AIOStreams",
            "Clashing.Through.The.Snow.2026.2160p.HDR10+-Amen.mkv",
            "https://x.invalid/a1",
            10_950_000_000,
        );
        let amen2 = mk(
            "AIOStreams",
            "Clashing.Through.The.Snow.2026.2160p.HDR10+-Amen.mkv",
            "https://x.invalid/a2",
            10_950_000_000,
        );
        let yts1 = mk(
            "AIOStreams",
            "Clashing.Through.The.Snow.2026.2160p.WEB.x265-YTS.mkv",
            "https://x.invalid/y1",
            5_260_000_000,
        );
        let yts2 = mk(
            "Torrentio RD",
            "Clashing.Through.The.Snow.2026.2160p.WEB.x265-YTS.mkv",
            "https://x.invalid/y2",
            4_880_000_000,
        );
        let groups = group_releases(&[amen1, amen2, yts1, yts2], None);
        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0].mirrors.len(),
            2,
            "both Amen mirrors kept for failover"
        );
        assert_eq!(
            groups[1].mirrors.len(),
            2,
            "AIOStreams & Torrentio YTS merged into one group"
        );
    }

    #[test]
    fn bandwidth_budget_fits_connection_and_degrades_gracefully() {
        let mk = |title: &str, url: &str, bytes: u64| {
            source_of(
                "Torrentio",
                &json!({
                    "title": title, "url": url, "behaviorHints": {"videoSize": bytes}
                }),
            )
        };
        // 2-hour movie (7200 s):
        // remux = 54 GB ≈ 60 Mbps; web4k = 11.7 GB ≈ 13 Mbps; web1080 = 3.6 GB ≈ 4 Mbps.
        let remux = mk(
            "Film 2026 2160p HDR REMUX",
            "https://x.invalid/remux",
            54_000_000_000,
        );
        let web4k = mk(
            "Film 2026 2160p HDR10+ WEB-DL H265",
            "https://x.invalid/web4k",
            11_700_000_000,
        );
        let web1080 = mk(
            "Film 2026 1080p WEB-DL H265",
            "https://x.invalid/web1080",
            3_600_000_000,
        );
        let all = || {
            vec![
                VerifiedSource {
                    source: remux.clone(),
                    audio: Some((true, true)),
                    has_original_lang: true,
                },
                VerifiedSource {
                    source: web4k.clone(),
                    audio: Some((true, true)),
                    has_original_lang: true,
                },
                VerifiedSource {
                    source: web1080.clone(),
                    audio: Some((true, true)),
                    has_original_lang: true,
                },
            ]
        };
        let eng = crate::addons::language("english");

        // Fast 150 Mbps fiber (Auto): 60 Mbps 4K Remux fits and wins.
        let fast = rank_verified(
            all(),
            eng,
            None,
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(150.0)),
            false,
        );
        assert_eq!(fast[0].source.url, remux.url);

        // 30 Mbps tablet Wi-Fi (Auto -> ~17.6 Mbps encode / ~15.5 Mbps remux safe cap): 13 Mbps 4K HDR10+ wins!
        let wifi = rank_verified(
            all(),
            eng,
            None,
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(30.0)),
            false,
        );
        assert_eq!(wifi[0].source.url, web4k.url);

        // Slow 5 Mbps hotel Wi-Fi (Auto -> 4.0 Mbps floor; only 4 Mbps 1080p fits, or if all over, smallest wins).
        let slow = rank_verified(
            all(),
            eng,
            None,
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(5.0)),
            false,
        );
        assert_eq!(slow[0].source.url, web1080.url);

        // Manual Unlimited (Some(0)): Remux wins even on 15 Mbps measured speed.
        let unlim = rank_verified(
            all(),
            eng,
            None,
            Some(7200.0),
            BandwidthBudget::from_settings(Some(0), Some(15.0)),
            false,
        );
        assert_eq!(unlim[0].source.url, remux.url);
    }

    #[test]
    fn original_language_fallback_duration_extras_and_wrong_episode() {
        use crate::tracks::{Picture, Transfer};
        let mk = |title: &str, url: &str, bytes: u64| {
            source_of(
                "A",
                &json!({
                    "title": title, "url": url, "behaviorHints": {"filename": title, "videoSize": bytes}
                }),
            )
        };
        // Foreign-original Korean film when no English dub exists: original Korean beats French dub.
        let kor = mk(
            "Parasite.2019.2160p.HDR.WEB-DL.KOR.mkv",
            "https://x.invalid/kor",
            12_000_000_000,
        );
        let fre = mk(
            "Parasite.2019.2160p.HDR.REMUX.FRE.mkv",
            "https://x.invalid/fre",
            55_000_000_000,
        );
        let ranked = rank_verified(
            vec![
                VerifiedSource {
                    source: fre,
                    audio: Some((false, false)),
                    has_original_lang: false,
                },
                VerifiedSource {
                    source: kor.clone(),
                    audio: Some((false, false)),
                    has_original_lang: true,
                },
            ],
            crate::addons::language("english"),
            None,
            Some(7920.0),
            BandwidthBudget::unlimited(),
            false,
        );
        assert_eq!(ranked[0].source.url, kor.url);

        // Localized title matching via `names_title_any`.
        let ita_release = mk(
            "Scontrarsi a Natale (2026) iTA-ENG.WEBDL.1080p.x264.mkv",
            "https://x.invalid/it",
            2_700_000_000,
        );
        assert!(names_title_any(
            &ita_release,
            &[
                "Clashing Through the Snow".into(),
                "Scontrarsi a Natale".into()
            ],
            Some(2026)
        ));

        // Duration sanity rejects trailers/clips while accepting real cuts.
        let trailer_pic = Picture {
            width: 1920,
            height: 1080,
            transfer: Transfer::Sdr,
            dolby_vision: None,
            seconds: Some(150.0),
        };
        let feature_pic = Picture {
            width: 3840,
            height: 2160,
            transfer: Transfer::Pq,
            dolby_vision: None,
            seconds: Some(6200.0),
        };
        assert!(!duration_plausible(&trailer_pic, Some(6600.0), false));
        assert!(duration_plausible(&feature_pic, Some(6600.0), false));

        // Extra clips rejected unless the title itself contains the word.
        let making = mk(
            "Digger.2026.Making.Of.1080p.WEB.mkv",
            "https://x.invalid/m",
            800_000_000,
        );
        assert!(is_extra_clip(&making, &["Digger".into()]));
        let tpb = mk(
            "Trailer.Park.Boys.S01E01.1080p.WEB.mkv",
            "https://x.invalid/tpb",
            900_000_000,
        );
        assert!(!is_extra_clip(&tpb, &["Trailer Park Boys".into()]));

        // Wrong episode rejected (both SxxEyy and anime bare numbers); matching & multi-episode allowed.
        let ep2 = mk(
            "Show.S01E02.1080p.WEB.mkv",
            "https://x.invalid/e2",
            1_500_000_000,
        );
        let ep12 = mk(
            "Show.S01E01-E02.1080p.WEB.mkv",
            "https://x.invalid/e12",
            3_000_000_000,
        );
        let anime_ep6 = mk(
            "[SickeClipse]_Solo_Leveling_06_[2160p][x265].mp4",
            "https://x.invalid/a6",
            1_400_000_000,
        );
        let anime_ep1 = mk(
            "[Salieri] Solo Leveling - 01 (1080p) (HDR) [Dual Audio].mkv",
            "https://x.invalid/a1",
            1_400_000_000,
        );
        assert!(wrong_episode(&ep2, (1, 1)));
        assert!(!wrong_episode(&ep12, (1, 1)));
        assert!(!wrong_episode(&ep12, (1, 2)));
        assert!(wrong_episode(&anime_ep6, (1, 1)));
        assert!(!wrong_episode(&anime_ep1, (1, 1)));

        // Regression tests: `384kbps` must not match 4K, `S01E01.5.1` is ep 1 (not 1..=5),
        // anime ep 10 is validated, and "Subs: ITA" must not match as Italian audio.
        assert_eq!(
            find_quality("Movie.2024.1080p.DDP5.1.384kbps.mkv"),
            Some("1080p")
        );
        assert_eq!(find_quality("Movie.2024.384kbps.AC3.mkv"), None);
        assert_eq!(find_quality("Movie.2024.360p.WEB.mp4"), Some("SD"));
        let ep1_51 = mk(
            "Show.S01E01.5.1.1080p.WEB.mkv",
            "https://x.invalid/e151",
            1_500_000_000,
        );
        assert!(!wrong_episode(&ep1_51, (1, 1)));
        assert!(wrong_episode(&ep1_51, (1, 3)));
        let anime_ep10 = mk(
            "[SubGroup] Anime - 10 (1080p).mkv",
            "https://x.invalid/a10",
            1_200_000_000,
        );
        assert!(wrong_episode(&anime_ep10, (1, 1)));
        assert!(!wrong_episode(&anime_ep10, (1, 10)));
        assert!(track_in_language("es_419", "latino"));
        let ita = crate::addons::language("italian").unwrap();
        assert!(!ita.matches("Movie.2024.1080p.ENG | Subs: ITA FRE SPA"));
        assert!(ita.matches("Movie.2024.1080p.ITA.ENG | Subs: ENG"));

        // Distinct request headers on the same URL must never collide in probe cache or release dedup.
        let mut s_a = mk(
            "Movie.2024.2160p.WEB.mkv",
            "https://cdn.invalid/stream",
            4_000_000_000,
        );
        s_a.headers
            .push(("Authorization".into(), "Bearer token-a".into()));
        let mut s_b = mk(
            "Movie.2024.2160p.WEB.mkv",
            "https://cdn.invalid/stream",
            4_000_000_000,
        );
        s_b.headers
            .push(("Authorization".into(), "Bearer token-b".into()));
        assert_ne!(probe_key(&s_a), probe_key(&s_b));
        let grouped = group_releases(&[s_a, s_b], None);
        assert_eq!(grouped[0].mirrors.len(), 2);
    }
}

#[cfg(test)]
mod match_tests {
    use super::*;

    fn mk(name: &str, bytes: u64) -> Source {
        source_of(
            "A",
            &json!({
                "title": name, "url": format!("https://x.invalid/{}", name.len()),
                "behaviorHints": {"filename": name, "videoSize": bytes}
            }),
        )
    }

    #[test]
    fn a_release_named_in_your_language_is_the_film_and_plays_first() {
        let rows = json!([
            {"t": {"value": "Il padrino"}},
            {"t": {"value": "Il Signore degli Anelli - La Compagnia dell'Anello"}},
        ]);
        let found = parse_localized_titles(&rows);
        assert_eq!(
            found.len(),
            3,
            "the apostrophe spelled both ways: {found:?}"
        );

        let mut film = AutoplayContext {
            titles: vec!["The Godfather".into()],
            year: Some(1972),
            preferred_language: Some("italian".into()),
            strict_title: true,
            ..Default::default()
        };
        let list = vec![
            mk(
                "The.Godfather.1972.2160p.BluRay.REMUX.HDR.mkv",
                60_000_000_000,
            ),
            mk(
                "Il.Padrino.1972.iTA.ENG.1080p.BluRay.x264.mkv",
                10_000_000_000,
            ),
            mk("Il.Padrino.Parte.II.1974.iTA.ENG.1080p.mkv", 11_000_000_000),
        ];
        // The English title alone takes the Italian release for another film.
        let mut before = list.clone();
        classify_sources(&mut before, &film);
        assert!(before[1].off_title);

        film.add_titles(found);
        let mut list = list;
        classify_sources(&mut list, &film);
        assert!(!list[0].off_title && !list[1].off_title);
        assert!(list[2].off_title, "the sequel stays another film");
        let order = play_order_with_ctx(&list, &film);
        assert!(order[0].filename.starts_with("Il.Padrino.1972"));

        let ring = AutoplayContext {
            titles: parse_localized_titles(&rows),
            year: Some(2001),
            strict_title: true,
            ..Default::default()
        };
        for name in [
            "Il.Signore.degli.Anelli.La.Compagnia.dell.Anello.2001.iTA.1080p.mkv",
            "Il Signore degli Anelli - La Compagnia dell'Anello (2001) ITA 1080p.mkv",
        ] {
            let mut one = vec![mk(name, 9_000_000_000)];
            classify_sources(&mut one, &ring);
            assert!(!one[0].off_title, "{name}");
        }
    }

    /// Without the film's Italian title (its lookup was late), the add-ons' Italian copies are
    /// still offered to the check by audio and length; other films and other years are not.
    #[test]
    fn copies_in_your_language_survive_an_unknown_title() {
        let film = AutoplayContext {
            titles: vec!["Meet the Robinsons".into()],
            year: Some(2007),
            expected_seconds: Some(95.0 * 60.0),
            preferred_language: Some("italian".into()),
            strict_title: true,
            ..Default::default()
        };
        let mut list = vec![
            mk("Meet the Robinsons 2007 1080p BluRay REMUX AVC DTS-HD MA 5 1-DJSF.mkv", 20_554_523_942),
            mk("Meet the Robinsons - I Robinson - Una Famiglia Spaziale (2007) - 1080p H264 Eng Deu Fre Ita Ac3.mkv", 6_453_995_139),
            mk("(2007) I Robinsons - Una Famiglia Spaziale ITA 1080p.mkv", 3_030_000_000),
            mk("(2006) I Robinson - The Robinson ITA ENG 1080p.mkv", 3_100_000_000),
            mk("Bienvenue Chez Les Robinson (2007) French 1080p.mkv", 1_980_000_000),
            mk("I.Robinson.S01E02.2007.ITA.1080p.mkv", 1_900_000_000),
        ];
        classify_sources(&mut list, &film);
        let off: Vec<Source> = list.iter().filter(|s| s.off_title).cloned().collect();
        assert_eq!(off.len(), 5);
        let names = |ctx: &AutoplayContext| -> Vec<String> {
            same_film_candidates(&off, ctx)
                .into_iter()
                .map(|s| s.filename.chars().take(26).collect())
                .collect()
        };
        assert_eq!(
            names(&film),
            ["Meet the Robinsons - I Rob", "(2007) I Robinsons - Una F"]
        );
        let english = AutoplayContext {
            preferred_language: Some("english".into()),
            ..film.clone()
        };
        assert!(names(&english).is_empty());

        // A debrid service's "still getting ready" clip is not the film.
        assert!(is_stand_in(&off[0], Some(3_100_000)));
        assert!(!is_stand_in(&off[0], Some(6_453_995_139)));
        assert!(!is_stand_in(&off[0], None));

        // Only a file with Italian audio and the film's length is taken for it.
        let file = |audio, seconds| {
            let mut source = off[0].clone();
            source.picture = Some(crate::tracks::Picture {
                width: 1920,
                height: 1080,
                seconds,
                ..Default::default()
            });
            is_same_film(
                &VerifiedSource {
                    source,
                    audio,
                    has_original_lang: true,
                },
                film.expected_seconds,
            )
        };
        assert!(file(Some((true, false)), Some(5670.72)));
        assert!(!file(Some((false, false)), Some(5670.72)), "no Italian");
        assert!(!file(None, Some(5670.72)), "tracks unread");
        assert!(!file(Some((true, true)), Some(7200.0)), "another film");
        assert!(!file(Some((true, true)), None), "length unknown");
    }

    #[test]
    fn movies_and_series_never_cross_match() {
        // A film: an episode release of the same name is another title.
        let film = AutoplayContext {
            titles: vec!["Fargo".into()],
            year: Some(1996),
            strict_title: true,
            ..Default::default()
        };
        let mut list = vec![
            mk("Fargo.S01E01.1080p.WEB.mkv", 2_000_000_000),
            mk("Fargo.1996.1080p.BluRay.mkv", 9_000_000_000),
        ];
        classify_sources(&mut list, &film);
        assert!(
            list[0].off_title,
            "an S01E01 release must not play for the film"
        );
        assert!(!list[1].off_title);

        // A series episode: a bare film release is another title, even with the show's year.
        let show = AutoplayContext {
            titles: vec!["Hannibal".into()],
            year: Some(2013),
            episode_code: Some((1, 1)),
            strict_title: true,
            ..Default::default()
        };
        let mut list = vec![
            mk("Hannibal.2001.1080p.BluRay.x264.mkv", 9_000_000_000),
            mk("Hannibal.2013.1080p.BluRay.x264.mkv", 9_000_000_000),
            mk("Hannibal.S01E01.1080p.WEB.mkv", 2_000_000_000),
            mk("Hannibal.S02E01.1080p.WEB.mkv", 2_000_000_000),
            mk("Hannibal.2013.S01E01.1080p.WEB.mkv", 2_000_000_000),
            mk("Hannibal.S01E01.1984.1080p.WEB.mkv", 2_000_000_000),
        ];
        classify_sources(&mut list, &show);
        let off: Vec<bool> = list.iter().map(|s| s.off_title).collect();
        assert_eq!(off, [true, true, false, true, false, false]);

        // A daily show's air date and an anime's bare number are episodes without SxxEyy.
        let daily = AutoplayContext {
            titles: vec!["The Daily Show".into()],
            year: Some(1996),
            episode_code: Some((1, 1)),
            strict_title: true,
            ..Default::default()
        };
        let mut list = vec![mk("The.Daily.Show.2024.05.12.1080p.WEB.mkv", 1_000_000_000)];
        classify_sources(&mut list, &daily);
        assert!(!list[0].off_title);
    }

    #[test]
    fn parses_anime_ids_and_runtimes() {
        assert_eq!(parse_video_episode("kitsu:123:5"), Some((1, 5)));
        assert_eq!(parse_video_episode("mal:123:5"), Some((1, 5)));
        assert_eq!(parse_video_episode("kitsu:123"), None);
        assert_eq!(parse_video_episode("tt0903747:1:2"), Some((1, 2)));
        assert_eq!(parse_video_episode("tt0903747"), None);
        assert_eq!(parse_runtime_seconds("1 hr 52 min"), Some(6720.0));
        assert_eq!(parse_runtime_seconds("1h 52m"), Some(6720.0));
        assert_eq!(parse_runtime_seconds("1h52m"), Some(6720.0));
        assert_eq!(parse_runtime_seconds("112 min"), Some(6720.0));
        assert_eq!(parse_runtime_seconds("173"), Some(10380.0));
        assert_eq!(parse_runtime_seconds("1:52"), Some(6720.0));
        assert_eq!(parse_runtime_seconds("2 hours"), Some(7200.0));
        assert_eq!(parse_runtime_seconds(""), None);
    }

    #[test]
    fn right_language_outranks_budget_but_budget_still_orders_within_a_language() {
        let ita = crate::addons::language("italian");
        let budget = BandwidthBudget::from_settings(Some(15), None);
        let big_ita = mk("Film.2025.2160p.REMUX.ITA.mkv", 70_000_000_000);
        let small_eng = mk("Film.2025.1080p.WEB-DL.ENG.mkv", 3_000_000_000);
        let key = |s: &Source| {
            unified_key(
                s,
                s.size_bytes.unwrap(),
                None,
                false,
                ita,
                Some(7200.0),
                budget,
                false,
                None,
            )
        };
        assert!(exceeds_budget(
            &big_ita,
            70_000_000_000,
            Some(7200.0),
            budget
        ));
        assert!(
            key(&big_ita) < key(&small_eng),
            "an over-budget file in your language still beats a wrong-language one"
        );
        // Same language tier: the file that fits wins over the one that doesn't.
        let fits = mk("Film.2025.1080p.WEB-DL.ITA.mkv", 4_000_000_000);
        assert!(key(&fits) < key(&big_ita));
    }

    #[test]
    fn video_extension_is_not_a_telesync_tag() {
        assert_eq!(source_tier("Show.S01E01.1080p.x264.ts"), Some(1));
        assert_eq!(source_tier("Film.2025.TS.x264.mkv"), Some(0));
        assert!(!is_low_source("Film.2025.1080p.x264.ts"));
        assert!(is_low_source("Film.2025.HDTV.x264.mkv"));
    }

    #[test]
    fn complete_edition_films_are_not_season_packs_and_episode_titles_are_not_extras() {
        assert!(
            !mk(
                "The.Matrix.1999.Complete.Edition.1080p.BluRay.mkv",
                9_000_000_000
            )
            .pack
        );
        assert!(
            source_of(
                "A",
                &json!({"title": "Show.COMPLETE.1080p.WEB", "url": "https://x.invalid/p"})
            )
            .pack
        );
        let bts = mk("Show.S01E03.Behind.the.Scenes.1080p.WEB.mkv", 1_000_000_000);
        assert!(is_extra_clip_for(&bts, &["Show".into()], None));
        assert!(!is_extra_clip_for(
            &bts,
            &["Show".into()],
            Some("Behind the Scenes")
        ));
    }

    #[test]
    fn source_debug_never_shows_links_or_headers() {
        let mut src = mk("Film.2025.1080p.mkv", 3_000_000_000);
        src.url = "https://addon.example/KEYSECRET/stream.mkv".into();
        src.headers
            .push(("Authorization".into(), "Bearer TOKENSECRET".into()));
        let shown = format!(
            "{src:?} {:?}",
            VerifiedSource {
                source: src.clone(),
                audio: None,
                has_original_lang: false
            }
        );
        assert!(
            !shown.contains("KEYSECRET")
                && !shown.contains("TOKENSECRET")
                && !shown.contains("addon.example"),
            "{shown}"
        );
    }
}

#[cfg(test)]
mod audit {
    use super::*;

    /// Developer audit, nothing played or resolved: Play's order on saved source lists
    /// (VEYLO_AUDIT: {"movie/tt…": {"name", "year", "kind", "streams": [add-on streams]}}),
    /// printing each title's first three. `cargo test ranking_audit -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn ranking_audit() {
        let path = std::env::var("VEYLO_AUDIT")
            .expect("VEYLO_AUDIT: a saved list of titles and their streams");
        let all: serde_json::Map<String, Value> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for (key, t) in &all {
            let (name, year, series) = (
                s(t, "name"),
                t["year"].as_i64().map(|y| y as i32),
                t["kind"] == "series",
            );
            let mut list: Vec<Source> = t["streams"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| source_of("Torrentio", v))
                .collect();
            for src in &mut list {
                src.off_title = !names_title(src, &name, if series { None } else { year });
            }
            let order = play_order_for(&list, series.then_some(10), Some("english"));
            println!(
                "== {name} ({key}): {} sources, {} playable",
                list.len(),
                order.len()
            );
            for src in order.iter().take(3) {
                let release = src
                    .description
                    .lines()
                    .next()
                    .unwrap_or(&src.filename)
                    .chars()
                    .take(78)
                    .collect::<String>();
                let ranked = episode_size(src, series.then_some(10)).unwrap_or(0);
                println!(
                    "   {:5} {:6} {:>10} (ranked as {:.2} GB, class {}) {}{}",
                    src.quality.unwrap_or("?"),
                    src.hdr.unwrap_or("SDR"),
                    src.size.as_deref().unwrap_or("?"),
                    ranked as f64 / 1e9,
                    picture_class(src, ranked),
                    if src.off_title { "[off-title] " } else { "" },
                    release
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "sources_choice_tests.rs"]
mod choice_tests;

/// Play's choice against a loopback server that fails the ways real links do.
#[cfg(test)]
mod play_tests {
    use super::*;
    use std::io::{Read, Write};

    fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.push(0x01);
        v.extend(&(payload.len() as u64).to_be_bytes()[1..]);
        v.extend(payload);
        v
    }

    /// The start of a 4K Matroska file with one audio track.
    fn mkv(lang: &str) -> Vec<u8> {
        let mut size = el(&[0xB0], &[0x0F, 0x00]);
        size.extend(el(&[0xBA], &[0x08, 0x70]));
        let mut video = el(&[0x83], &[1]);
        video.extend(el(&[0xE0], &size));
        let mut audio = el(&[0x83], &[2]);
        audio.extend(el(&[0x22, 0xB5, 0x9C], lang.as_bytes()));
        let mut tracks = el(&[0xAE], &video);
        tracks.extend(el(&[0xAE], &audio));
        let mut segment = el(&[0x16, 0x54, 0xAE, 0x6B], &tracks);
        segment.extend(el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 40_000]));
        let mut file = el(&[0x1A, 0x45, 0xDF, 0xA3], b"hdr");
        file.extend([
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        file.extend(segment);
        file
    }

    /// Answers `/<delay ms>/<what>/<name>`: `404`, or a film whose audio is in that language.
    fn server() -> u16 {
        serve(std::net::TcpListener::bind("127.0.0.1:0").unwrap())
    }

    fn serve(listener: std::net::TcpListener) -> u16 {
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let path = request.split(' ').nth(1).unwrap_or("").to_owned();
                    let parts: Vec<&str> = path.split('/').collect();
                    std::thread::sleep(Duration::from_millis(parts[1].parse().unwrap()));
                    if parts[2] == "404" {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    }
                    let body = if request.contains("bytes=0-0\r") {
                        vec![0x1A]
                    } else {
                        mkv(parts[2])
                    };
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nContent-Range: bytes 0-{}/20000000000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len() - 1,
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        port
    }

    fn film(port: u16, path: &str, name: &str, gb: u64) -> Source {
        source_of(
            // One add-on per server: the turns at an add-on are shared by every test.
            &format!("addon {port}"),
            &json!({
                "title": name,
                "url": format!("http://127.0.0.1:{port}{path}"),
                "behaviorHints": {"filename": name, "videoSize": gb * 1_000_000_000}
            }),
        )
    }

    fn run<T>(work: impl Future<Output = T>) -> T {
        crate::init_test_backend();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(work)
    }

    fn in_italian() -> AutoplayContext {
        AutoplayContext {
            preferred_language: Some("italian".into()),
            original_language: Some("english".into()),
            ..Default::default()
        }
    }

    #[test]
    fn sources_that_had_not_answered_yet_stay_in_the_list() {
        let port = server();
        let list: Vec<Source> = (0..6u64)
            .map(|i| {
                let delay = if i == 0 { 0 } else { 900 };
                film(
                    port,
                    &format!("/{delay}/eng/{i}.mkv"),
                    &format!("Film.2020.2160p.WEB-DL.HDR.HEVC-G{i}.mkv"),
                    20 - i,
                )
            })
            .collect();
        let pick = run(pick_source_with(list, &AutoplayContext::default()));
        assert!(pick.best.unwrap().filename.contains("-G0"));
        let rest: Vec<&str> = pick.rest.iter().map(|s| &s.filename[..]).collect();
        assert_eq!(rest.len(), 5, "{rest:?}");
        assert!(rest[0].contains("-G1") && rest[4].contains("-G5"));
    }

    #[test]
    fn links_that_failed_are_not_offered_again() {
        let port = server();
        let mut list = vec![film(
            port,
            "/0/404/a.mkv",
            "Film.2020.2160p.WEB-DL-A.mkv",
            20,
        )];
        list.push(film(
            port,
            "/0/eng/b.mkv",
            "Film.2020.2160p.WEB-DL-B.mkv",
            10,
        ));
        // The same release elsewhere: asked only if the first link fails.
        list.push(film(
            port,
            "/0/eng/b2.mkv",
            "Film.2020.2160p.WEB-DL-B.mkv",
            10,
        ));
        let pick = run(pick_source_with(list, &AutoplayContext::default()));
        assert!(pick.best.unwrap().url.ends_with("/b.mkv"));
        assert_eq!(pick.rest.len(), 1);
        assert!(pick.rest[0].url.ends_with("/b2.mkv"));
    }

    #[test]
    fn a_silent_link_does_not_end_play_while_good_ones_wait_behind_it() {
        let port = server();
        let bad = |i: u64, path: &str| {
            let name = format!("Film.2020.2160p.WEB-DL.HDR.HEVC-B{i}.mkv");
            film(port, &format!("{path}b{i}.mkv"), &name, 40 - i)
        };
        let good = |i: u64| bad(i, "/0/eng/");
        let ctx = AutoplayContext::default();
        // Five dead links and one that never answers.
        let mut list: Vec<Source> = (0..5).map(|i| bad(i, "/0/404/")).collect();
        list.push(bad(5, "/60000/eng/"));
        list.extend((6..12).map(good));
        let started = std::time::Instant::now();
        let pick = run(pick_source_with(list, &ctx));
        assert!(pick.best.unwrap().url.contains("/0/eng/"));
        assert!(started.elapsed() < Duration::from_secs(3));
        // Six that never answer.
        let mut list: Vec<Source> = (20..26).map(|i| bad(i, "/60000/eng/")).collect();
        list.extend((26..30).map(good));
        let started = std::time::Instant::now();
        let pick = run(pick_source_with(list, &ctx));
        assert!(pick.best.unwrap().url.contains("/0/eng/"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Regression: a link silent until its own limit was taken for one that had failed, and never
    /// tried again; which limit came first, its own or Play's, was a matter of chance.
    #[test]
    fn a_link_that_never_answers_has_not_failed() {
        let port = server();
        let silent = film(port, "/60000/eng/n.mkv", "Film.2020.2160p-N.mkv", 50);
        let dead = film(port, "/0/404/m.mkv", "Film.2020.2160p-M.mkv", 40);
        let groups = group_releases(&[silent.clone(), dead.clone()], None);
        let wave = run(async move {
            let ctx = AutoplayContext::default();
            let line = LineCheck::new(false);
            probe_wave(
                groups,
                2,
                None,
                None,
                &ctx,
                None,
                line,
                false,
                None,
                |_, _| true,
            )
            .await
        });
        assert_eq!(wave.stats.timeout, 1);
        assert!(!wave.settled.contains(&probe_key(&silent)));
        assert!(wave.settled.contains(&probe_key(&dead)));
    }

    #[test]
    fn with_nothing_checked_in_time_the_unasked_sources_are_handed_on() {
        let port = server();
        let mut list = vec![film(
            port,
            "/60000/eng/s.mkv",
            "Film.2020.2160p.WEB-DL-S.mkv",
            50,
        )];
        list.extend((0..18u64).map(|i| {
            let name = format!("Film.2020.2160p.WEB-DL-D{i}.mkv");
            film(port, &format!("/0/404/d{i}.mkv"), &name, 40 - i)
        }));
        let pick = run(pick_source_with(list, &AutoplayContext::default()));
        assert!(pick.best.is_none());
        let rest: Vec<&str> = pick.rest.iter().map(|s| &s.filename[..]).collect();
        // The seventeenth to nineteenth were never asked; the silent one comes after them.
        assert_eq!(rest.len(), 4, "{rest:?}");
        assert!(rest[0].contains("-D15") && rest[3].contains("-S"));
    }

    #[test]
    fn the_next_source_is_in_your_language_too() {
        let port = server();
        let list = vec![
            film(
                port,
                "/0/ita/a.mkv",
                "Film.2020.iTA.ENG.2160p.WEB-DL-A.mkv",
                30,
            ),
            film(port, "/0/eng/b.mkv", "Film.2020.2160p.WEB-DL-B.mkv", 28),
            film(
                port,
                "/900/ita/c.mkv",
                "Film.2020.iTA.ENG.2160p.WEB-DL-C.mkv",
                20,
            ),
        ];
        let pick = run(pick_source_with(list, &in_italian()));
        let best = pick.best.unwrap();
        assert!(best.filename.contains("-A") && pick.in_language);
        assert_eq!(best.in_language, Some(true));
        assert!(pick.rest[0].filename.contains("-C"), "Italian first");
        assert!(pick.rest[1].filename.contains("-B"));
    }

    fn titled(title: &str, year: i32) -> AutoplayContext {
        AutoplayContext {
            titles: vec![title.into()],
            year: Some(year),
            strict_title: true,
            ..in_italian()
        }
    }

    fn named(name: &str, gb: u64) -> Source {
        source_of(
            "A",
            &json!({"title": name, "url": format!("https://x.invalid/{name}"),
                "behaviorHints": {"filename": name, "videoSize": gb * 1_000_000_000}}),
        )
    }

    /// What Play would try for `title`, in order.
    fn order(title: &str, year: i32, names: &[&str]) -> Vec<String> {
        let ctx = titled(title, year);
        let mut list: Vec<Source> = names.iter().map(|n| named(n, 9)).collect();
        classify_sources(&mut list, &ctx);
        play_order_with_ctx(&list, &ctx)
            .into_iter()
            .filter(|s| !s.off_title)
            .map(|s| s.filename)
            .collect()
    }

    #[test]
    fn a_title_that_names_a_language_is_not_in_it() {
        let english = "The.Italian.Job.2003.2160p.WEB-DL.HDR.HEVC-EN.mkv";
        let italian = "The.Italian.Job.2003.iTA.ENG.1080p.BluRay.x264-IT.mkv";
        assert_eq!(
            order("The Italian Job", 2003, &[english, italian]),
            [italian, english]
        );
        let film = "Shang-Chi.and.the.Legend.of.the.Ten.Rings.2021.2160p.WEB-DL.mkv";
        let ctx = titled("Shang-Chi and the Legend of the Ten Rings", 2021);
        let mut list = vec![named(film, 9)];
        classify_sources(&mut list, &ctx);
        assert!(!other_language_only(&list[0].label, "italian"));
        assert_eq!(list[0].filename, film, "what the viewer reads is whole");
    }

    #[test]
    fn a_title_that_reads_like_a_tag_still_plays() {
        for (title, year, name) in [
            ("Cam", 2018, "Cam.2018.1080p.NF.WEB-DL.x264.mkv"),
            ("Jackass 3D", 2010, "Jackass.3D.2010.1080p.BluRay.x264.mkv"),
            (
                "Step Up 3D",
                2010,
                "Step.Up.3D.2010.iTA.ENG.1080p.BluRay.mkv",
            ),
            ("TS", 2019, "[site] TS.2019.1080p.WEB-DL.mkv"),
        ] {
            assert_eq!(order(title, year, &[name]), [name]);
        }
        // The same words among the release's own tags still count.
        for (title, name) in [
            ("Film", "Film.2018.1080p.HDCAM.x264.mkv"),
            ("Film", "Film.2018.3D.HSBS.1080p.BluRay.mkv"),
            ("Cam", "Cam.2018.1080p.CAM.x264.mkv"),
            ("Jackass 3D", "Jackass.3D.2018.1080p.3D.HSBS.BluRay.mkv"),
        ] {
            assert_eq!(order(title, 2018, &[name]), [""; 0], "{name}");
        }
        // The chooser lists the film, not its 3D release.
        let mut list = vec![
            named("Jackass.3D.2010.1080p.BluRay.x264.mkv", 9),
            named("Jackass.3D.2010.3D.HSBS.1080p.mkv", 9),
        ];
        classify_manual_sources_with(&mut list, &titled("Jackass 3D", 2010));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn a_language_straight_after_the_title_is_a_release_tag() {
        let ctx = titled("Interstellar", 2014);
        for name in [
            "Interstellar.iTALiAN.1080p.BluRay.mkv",
            "Interstellar.iTALiAN.ENGLiSH.AC3.1080p.mkv",
            "Interstellar.Italiano.2014.1080p.mkv",
        ] {
            assert!(fits_request(&named(name, 9), &ctx), "{name}");
        }
        assert!(!fits_request(
            &named("Interstellar.Italian.Cooking.1080p.mkv", 9),
            &ctx
        ));
        assert!(!fits_request(
            &named("Interstellar.iTALiAN.1998.1080p.mkv", 9),
            &ctx
        ));
        let series = AutoplayContext {
            episode_code: Some((1, 2)),
            ..titled("Suburra", 2017)
        };
        assert!(fits_request(
            &named("Suburra.Stagione.1.iTA.1080p.WEB-DL", 9),
            &series
        ));
    }

    /// This computer's address on its network, if it has one: a plain http link that is not
    /// loopback. Nothing is sent.
    fn lan_address() -> Option<std::net::IpAddr> {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("192.0.2.1:9").ok()?;
        let ip = socket.local_addr().ok()?.ip();
        (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
    }

    #[test]
    fn a_plain_http_link_from_a_home_server_plays() {
        let Some(ip) = lan_address() else { return };
        let listener = std::net::TcpListener::bind((ip, 0)).unwrap();
        let port = serve(listener);
        let mut source = film(port, "/0/ita/home.mkv", "Film.2020.2160p.WEB-DL.mkv", 9);
        source.url = source.url.replace("127.0.0.1", &ip.to_string());
        let pick = run(pick_source_with(vec![source], &in_italian()));
        assert!(pick.in_language);
        assert!(pick.best.unwrap().url.starts_with("http://"));
    }

    #[test]
    fn only_headers_without_credentials_follow_a_redirect() {
        let mut src = named("Film.2020.1080p.mkv", 9);
        src.headers = [
            ("Authorization", "a"),
            ("Referer", "b"),
            ("Cookie", "c"),
            ("User-Agent", "d"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec();
        let names = |to: &str| headers_for(&src, to).map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(names("https://x.invalid/other").len(), 4);
        assert_eq!(names("https://cdn.invalid/film"), ["Referer", "User-Agent"]);
        assert!(keeps_scheme("http://a.invalid/", "http://b.invalid/"));
        assert!(!keeps_scheme("https://a.invalid/", "http://b.invalid/"));
    }

    /// An add-on that offers one film of type `kind`, answering its streams after `delay`.
    fn addon(kind: &'static str, delay: Duration) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let body = if request.contains("manifest.json") {
                        json!({"id": format!("test.{port}"), "version": "1.0.0", "name": format!("Test {port}"),
                            "resources": ["stream"], "types": [kind], "catalogs": []})
                    } else {
                        std::thread::sleep(delay);
                        json!({"streams": [{"title": "Film.2020.1080p.mkv", "url": "https://x.invalid/film"}]})
                    }
                    .to_string();
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                });
            }
        });
        format!("http://127.0.0.1:{port}/manifest.json")
    }

    /// How long Play waits for the sources of `id`.
    async fn ask(kind: &str, id: &str, early: Option<Early>) -> (Duration, usize) {
        let started = std::time::Instant::now();
        let (list, _, _) = sources_within(kind, id, Some(ADDON_GRACE), early)
            .await
            .unwrap();
        (started.elapsed(), list.len())
    }

    async fn install(url: &str) {
        exec(json!({"op":"install_addon","url":url})).await.unwrap();
    }

    #[test]
    fn an_add_on_that_is_down_stops_delaying_play() {
        run(async {
            // A type of its own, so no other test meets these add-ons.
            install(&addon("probe-down", Duration::ZERO)).await;
            install(&addon("probe-down", Duration::from_secs(60))).await;
            for id in ["one", "two"] {
                let (took, found) = ask("probe-down", id, None).await;
                assert_eq!(found, 1);
                assert!(took >= ADDON_GRACE, "it may only be slow: {took:?}");
            }
            let (took, found) = ask("probe-down", "three", None).await;
            assert_eq!(found, 1);
            assert!(took < Duration::from_secs(3), "{took:?}");
        });
    }

    #[test]
    fn a_top_file_in_your_language_shortens_the_wait() {
        run(async {
            install(&addon("probe-top", Duration::ZERO)).await;
            install(&addon("probe-top", Duration::from_secs(60))).await;
            let (sources, _keep) = tokio::sync::mpsc::unbounded_channel();
            let settled = std::sync::Arc::new(tokio::sync::Notify::new());
            settled.notify_one();
            let (took, found) = ask("probe-top", "one", Some(Early { sources, settled })).await;
            assert_eq!(found, 1);
            assert!(took < Duration::from_secs(5), "{took:?}");
        });
        let port = server();
        let settles = |lang: &str, name: &str| {
            let src = film(port, &format!("/0/{lang}/{name}"), name, 20);
            run(async {
                let found = probe_one(src.clone(), None).await.unwrap();
                settles_the_search(src, &found, &in_italian())
            })
        };
        assert!(settles("ita", "Film.2020.2160p.WEB-DL.HDR.mkv"));
        assert!(!settles("eng", "Film.2020.iTA.2160p.WEB-DL.HDR.mkv"));
        assert!(!settles("ita", "Film.2020.2160p.WEB-DL.mkv"), "SDR");
    }

    #[test]
    fn play_says_why_it_found_nothing() {
        run(async {
            let ctx = AutoplayContext::default();
            let pick = autoplay_for("probe-none", "x", ctx.clone()).await;
            assert_eq!(
                no_source_message(pick.debrid.as_deref()),
                "No playable source. Add a provider in Settings."
            );
            install(&addon("probe-low", Duration::ZERO)).await;
            let ctx = AutoplayContext {
                titles: vec!["Another".into()],
                strict_title: true,
                ..ctx
            };
            let pick = autoplay_for("probe-low", "x", ctx).await;
            assert!(no_source_message(pick.debrid.as_deref()).contains("matched this title"));
        });
        let said: HashSet<&str> = [
            Some(NO_PROVIDER),
            Some(NO_SOURCES),
            Some(NO_MATCHING_TITLE),
            Some(BELOW_1080P),
            Some("downloading"),
            Some("busy"),
            None,
        ]
        .map(no_source_message)
        .into();
        assert_eq!(said.len(), 7, "each reason has its own words");
    }

    /// A two-hour film's MP4: an index far larger than the head, or after the media data.
    fn long_mp4(index_first: bool) -> Vec<u8> {
        fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend(kind);
            v.extend(payload);
            v
        }
        let track = |handler: &[u8; 4], lang: &[u8; 3], entry: &[u8], table: usize| {
            let mut hdlr = vec![0u8; 8];
            hdlr.extend(handler);
            hdlr.extend([0; 13]);
            let code = lang.iter().fold(0u16, |n, c| n << 5 | u16::from(c - 0x60));
            let mut mdhd = vec![0u8; 20];
            mdhd.extend(code.to_be_bytes());
            mdhd.extend([0; 2]);
            let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
            stsd.extend(entry);
            let mut stbl = atom(b"stsd", &stsd);
            stbl.extend(atom(b"stsz", &vec![0; table]));
            let mut mdia = atom(b"mdhd", &mdhd);
            mdia.extend(atom(b"hdlr", &hdlr));
            mdia.extend(atom(b"minf", &atom(b"stbl", &stbl)));
            atom(b"trak", &atom(b"mdia", &mdia))
        };
        let mut picture = vec![0u8; 78];
        picture[24..28].copy_from_slice(&[0x0F, 0x00, 0x08, 0x70]);
        let mut mvhd = vec![0u8; 12];
        mvhd.extend(1000u32.to_be_bytes());
        mvhd.extend(7_200_000u32.to_be_bytes());
        mvhd.extend([0; 80]);
        let mut moov = atom(b"mvhd", &mvhd);
        moov.extend(track(b"vide", b"und", &atom(b"hvc1", &picture), 1_400_000));
        moov.extend(track(b"soun", b"eng", &atom(b"mp4a", &[0; 28]), 700_000));
        moov.extend(track(b"soun", b"ita", &atom(b"mp4a", &[0; 28]), 700_000));
        let mut file = atom(b"ftyp", b"isom0000");
        let media = atom(b"mdat", &[0; 3_000_000]);
        let moov = atom(b"moov", &moov);
        for part in if index_first {
            [moov, media]
        } else {
            [media, moov]
        } {
            file.extend(part);
        }
        file
    }

    #[test]
    fn the_language_of_a_long_mp4_is_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        run(async {
            for index_first in [true, false] {
                let file = std::sync::Arc::new(long_mp4(index_first));
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let served = file.clone();
                let server = tokio::spawn(async move {
                    loop {
                        let (mut sock, _) = listener.accept().await.unwrap();
                        let file = served.clone();
                        tokio::spawn(async move {
                            let mut buf = [0u8; 2048];
                            let n = sock.read(&mut buf).await.unwrap_or(0);
                            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                            let range = request.split("bytes=").nth(1).unwrap();
                            let (a, b) = range.lines().next().unwrap().split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b = b.trim().parse::<usize>().unwrap().min(file.len() - 1);
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                file.len(), b + 1 - a
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            for part in file[a..=b].chunks(16 * 1024) {
                                if sock.write_all(part).await.is_err() {
                                    return;
                                }
                            }
                        });
                    }
                });
                let src = source_of(
                    "A",
                    &json!({"title": "Film 2160p", "url": format!("http://127.0.0.1:{port}/film.mp4")}),
                );
                let client = veylo_http::client().build().unwrap();
                let total = Some(file.len() as u64);
                let (tracks, picture, codec, ..) =
                    file_header_with_client_full(&client, src, None, total, None).await;
                server.abort();
                let langs: Vec<String> = tracks.unwrap().into_iter().map(|t| t.lang).collect();
                assert_eq!(langs, ["eng", "ita"]);
                let picture = picture.unwrap();
                assert_eq!((picture.width, picture.height), (3840, 2160));
                assert_eq!(picture.seconds, Some(7200.0));
                assert_eq!(codec, Some("hevc"));
            }
        });
    }
}
