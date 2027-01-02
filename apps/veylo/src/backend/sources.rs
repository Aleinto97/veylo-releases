//! Sources: what the add-ons offer for a video, the Play order (quality, HDR, size, your audio
//! language), the probe that checks the best candidates, and the lists fetched ahead of Play.
use super::release::{Asked, Names, Refused};
use super::*;
use rustmedia_media_proxy::{is_public_header, is_request_header};
use std::borrow::Cow;
use veylo_http::Redirects;
use veylo_player::decoders::{CodecDecode, DecodeCaps, DecodePath};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SourceKind {
    #[default]
    Direct,
    Torrent,
    External,
}

#[derive(Clone, Default, PartialEq)]
pub struct Source {
    pub addon: String,
    pub name: String,
    pub description: String,
    /// The add-on's link: it leads to the file for as long as it is asked, whatever came of the
    /// address it led to last time.
    pub url: String,
    /// Where `url` led when it was checked. It is opened there at once.
    pub address: Option<String>,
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
    /// For how many episodes the size of the whole counts, where the release tells (`read_names`).
    pub spread: Option<u32>,
    pub quality: Option<&'static str>,
    pub hdr: Option<&'static str>,
    pub kind: SourceKind,
    pub headers: Vec<(String, String)>,
    /// name, title, description and filename together: what the play order reads.
    pub label: Label,
    /// No line of the release names the title being played (an add-on's loose match: "Call Me by
    /// Your Name" for "Your Name"): such sources go after every one that does.
    pub off_title: bool,
    /// Why it is taken for something else.
    pub refused: Option<Refused>,
    /// Nothing says what it is, nor that it is something else ("Original Audio"): the add-on has it
    /// for the title asked for. Play takes such a link when there is no other.
    pub unnamed: bool,
    /// Another series has the name it goes by: its length has to tell which of them it is.
    pub namesake: bool,
    /// Its service lacks the file, as the add-on says, and begins to fetch it when it is asked.
    pub uncached: bool,
    /// An add-on on the internet names an address in this home: only the viewer may open it.
    pub at_home: bool,
    /// The picture the file's own header declares, once Play's check has read it: its size and
    /// HDR then outrank what the label claims.
    pub picture: Option<crate::tracks::Picture>,
    /// Number of main audio tracks read from the container header (used to discount multi-dub bloat).
    pub audio_tracks_count: Option<u8>,
    /// 0-based container audio track indices flagged as commentary / audio description during probing.
    pub extra_audio_tracks: Vec<usize>,
    /// Video codec read from the container header (`tracks::video_codec`), when available.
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
impl Source {
    /// Where it is opened: the address its link led to, where that is known.
    pub fn opens_at(&self) -> &str {
        self.address.as_deref().unwrap_or(&self.url)
    }
    /// The languages of its sound, as its label names them.
    pub fn languages(&self) -> impl Iterator<Item = &'static str> + '_ {
        let spoken = |l: &&crate::addons::Language| self.label.speaks(l);
        crate::addons::LANGUAGES
            .iter()
            .filter(spoken)
            .map(|l| l.label)
    }
    /// What is to be said of it before anybody chooses it.
    pub fn doubt(&self) -> Option<&'static str> {
        if self.at_home {
            return Some(tr!("In your home network"));
        }
        match self.refused.filter(|_| self.off_title)? {
            Refused::Episode => Some(tr!("May be another episode")),
            Refused::Extra => Some(tr!("May be an extra")),
            Refused::Title | Refused::Series | Refused::Film => Some(tr!("May be another title")),
        }
    }
}

/// All an add-on says of a source, and the tags in it. Two thousand of them are put in order, and
/// compared again whenever a link has answered: the tags are looked for once.
#[derive(Clone, Default)]
pub struct Label {
    text: String,
    told: OnceLock<Told>,
    tags: OnceLock<Tags>,
}
/// The tags of a [`Label`]: what a release says of its languages, its picture and where it is from.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tags {
    /// A bit for each of `addons::LANGUAGES`, and whether it says it has several.
    languages: u64,
    multi_audio: bool,
    source_tier: Option<u8>,
    hdr_tier: u8,
    codec: Option<Codec>,
    ten_bit: bool,
    upscaled: bool,
    trial: bool,
    episode: bool,
    is_3d: bool,
    cinema_copy: bool,
    low_source: bool,
    sample: bool,
}
impl Label {
    pub(super) fn tags(&self) -> &Tags {
        self.tags.get_or_init(|| {
            let sound = crate::addons::sound_in(&spaced(&self.text));
            let told = *self.told.get_or_init(|| Told::of(&self.text));
            Tags {
                languages: sound.languages,
                multi_audio: sound.several,
                source_tier: source_tier(told),
                hdr_tier: hdr_tier(told),
                codec: codec_in(told),
                ten_bit: told.has(DOLBY_VISION) || told.has(TEN_BIT),
                upscaled: told.has(UPSCALED),
                trial: told.has(TRIAL),
                episode: told.has(EPISODE),
                is_3d: is_3d(told),
                cinema_copy: is_cinema_copy(told),
                low_source: is_low_source(told),
                sample: told.has(SAMPLE),
            }
        })
    }
    /// It names this language (flag, name or release tag).
    fn speaks(&self, language: &crate::addons::Language) -> bool {
        language.is_among(self.tags().languages)
    }
    /// It names another language than this one, and not that it has several.
    fn speaks_only_others(&self, language: &crate::addons::Language) -> bool {
        let tags = self.tags();
        let own = crate::addons::LANGUAGES
            .iter()
            .position(|l| l.key == language.key);
        !tags.multi_audio && tags.languages & !own.map_or(0, |i| 1 << i) != 0
    }
}
impl std::ops::Deref for Label {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}
impl From<String> for Label {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}
impl From<&str> for Label {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
impl PartialEq for Label {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

/// Full metadata and playback context passed to Autoplay so it can match localized titles,
/// pick the right language (with the original language as fallback), reject
/// hidden trailers/extras by runtime, and fit the stream bitrate to the current connection.
#[derive(Clone, Debug, Default)]
pub struct AutoplayContext {
    /// Display title plus original/localized alternate titles (free metadata prioritized).
    pub titles: Vec<String>,
    /// Those of `titles` that another film or series goes by as well: they count with the year.
    pub shared_titles: Vec<String>,
    /// The one of them the interface shows, where that is not the first.
    pub shown_title: Option<String>,
    /// Its IMDb id. By it the title is looked up in `preferred_language`, when that isn't English:
    /// releases in that language carry its name there ("Il Padrino"), which must not read as
    /// another film.
    pub imdb: Option<String>,
    /// Release year for movies, first-air year for series (None when unknown).
    pub year: Option<i32>,
    /// The years other catalogues have: Cinemeta's is the American one (1990 for "Nuovo Cinema
    /// Paradiso"), and releases go by the first anywhere (1988), or by either.
    pub other_years: Vec<i32>,
    /// Episodes in the season for season-pack size splitting.
    pub pack_episodes: Option<usize>,
    /// How many episodes each season has, without the specials.
    pub seasons: Vec<(i64, usize)>,
    /// When the season asked for was on the air: its first year and its last.
    pub aired: Option<(i32, i32)>,
    /// Where it is from, as the catalogue says: the American "The Office" is another show.
    pub country: String,
    /// Expected duration in seconds (free metadata / Cinemeta / TVmaze / TMDB) for pre-probe
    /// bitrate estimation and hidden trailer/clip rejection.
    pub expected_seconds: Option<f64>,
    /// Preferred audio language key (Settings' `stream_language`).
    pub preferred_language: Option<String>,
    /// Film/show's original language key, used as fallback when preferred language isn't present.
    pub original_language: Option<String>,
    /// Requested `(season, episode)` for series streams.
    pub episode_code: Option<(i64, i64)>,
    /// The requested episode's own names, when known, in the interface's language and in the
    /// catalogue's: an episode called "Behind the Scenes" is still the episode, not an extra.
    pub episode_titles: Vec<String>,
    /// The names of all the others: a file with one of them is not the episode asked for.
    pub other_episodes: Vec<String>,
    /// The title is of an anime catalogue, which has an entry of its own for every season.
    pub anime: bool,
    /// When true, autoplay never silently plays an off-title source (only exact title matches).
    pub strict_title: bool,
    /// The title itself, while its details are not known (it is played straight from a card): Play
    /// then looks them up, for its length, its first year and its other names.
    pub details_lookup: Option<Media>,
    /// The line's measurement, the same one for everything a press of Play checks.
    pub(super) line: Option<std::sync::Arc<LineCheck>>,
}

/// How long after Play is pressed the title's name in your language may still be waited for. The
/// add-ons are asked at the same time and usually take longer.
const LOCALIZED_TITLE_WAIT: Duration = Duration::from_millis(3500);
/// And how much longer once there is a release to play without it.
const LOCALIZED_TITLE_MOMENT: Duration = Duration::from_millis(600);

impl AutoplayContext {
    /// Adds the titles a release in the preferred language may be named by. Whether any was new.
    pub(super) fn add_titles(&mut self, found: Vec<String>) -> bool {
        let known = self.titles.len();
        // Without a display title nothing is matched by name: keep it so.
        for t in found.into_iter().filter(|_| known > 0) {
            let t = t.trim();
            if !t.is_empty() && !self.titles.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                self.titles.push(t.to_owned());
            }
        }
        // (Without its number this one is not told from the others.)
        if let Some(imdb) = &self.imdb {
            let series = self.episode_code.is_some();
            self.shared_titles = crate::atlas::names_of_others(&self.titles, imdb, series);
        }
        self.titles.len() > known
    }
    /// Adds the year another catalogue has.
    pub(super) fn add_year(&mut self, year: Option<i32>) {
        let new = year.filter(|y| self.year != Some(*y) && !self.other_years.contains(y));
        self.other_years.extend(new);
    }
    /// Adds what a title's details tell of it and was not known. Whether that can change how the
    /// names of its releases are read.
    pub(super) fn add_details(&mut self, title: &TitleMeta) -> bool {
        let known = |c: &Self| (c.other_years.len(), c.seasons.len(), c.country.len());
        let before = known(self);
        let length = || parse_runtime_seconds(&title.runtime);
        self.expected_seconds = self.expected_seconds.or_else(length);
        self.add_year(title.first_year());
        if self.original_language.is_none() {
            self.original_language = title.original_language().map(str::to_owned);
        }
        if self.country.is_empty() {
            self.country = title.country.clone();
        }
        if let Some(want) = self.episode_code {
            self.add_episodes(&title.episodes, want);
        }
        let named = self.add_titles(title.alt_titles.clone());
        named || before != known(self)
    }
    /// What the list of a series' episodes tells of the one asked for and of the others.
    pub(super) fn add_episodes(&mut self, all: &[Episode], want: (i64, i64)) {
        let of_season = || all.iter().filter(|e| e.season == want.0);
        // (One says nothing: the list may only just begin.)
        let several = Some(of_season().count()).filter(|n| *n > 1);
        self.pack_episodes = self.pack_episodes.or(several);
        let mut seasons: std::collections::BTreeMap<i64, usize> = Default::default();
        for e in all.iter().filter(|e| e.season > 0) {
            *seasons.entry(e.season).or_default() += 1;
        }
        self.seasons = seasons.into_iter().collect();
        let years = || of_season().filter_map(|e| super::release::year_of(e.released.get(..4)?));
        self.aired = years().min().zip(years().max());
        for e in all {
            let names = e.names().map(str::to_owned);
            if (e.season, e.number) != want {
                self.other_episodes.extend(names);
            } else if self.episode_titles.is_empty() {
                self.episode_titles.extend(names);
            }
        }
    }

    /// Of a title and its year alone.
    #[cfg(test)]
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

/// Names are written with points, spaces or underscores: a pattern takes the last for letters, and
/// would not find "Film_2024_1080p_TS".
fn spaced(text: &str) -> Cow<'_, str> {
    if text.contains('_') {
        Cow::Owned(text.replace('_', " "))
    } else {
        Cow::Borrowed(text)
    }
}

/// What names and labels are looked through for, all in one go: an add-on offers hundreds of sources.
macro_rules! told {
    ($($(#[$doc:meta])* $name:ident = $pattern:expr;)*) => {
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        enum Number { $($name),* }
        $($(#[$doc])* pub(super) const $name: u64 = 1 << Number::$name as u32;)*
        const TOLD: &[&str] = &[$($pattern),*];
    };
}
const EPISODE_MARK: &str =
    r"(?i)\bS\d{1,2}[ ._-]?E\d{1,3}\b|\b\d{1,2}x\d{2,3}\b|\bEP?[ ._-]?\d{2,3}\b";
const VIDEO_EXT: &str =
    r"(?i)\.(?:mkv|mp4|ts|m2ts|mts|avi|mov|webm|wmv|flv|mpg|mpeg)(?:$|[\s\]\)])";
// The service lacks the file: Torrentio's "[RD download]", others' hourglass or arrow beside its tag.
const NOT_THERE: &str =
    r"(?i)\[[^\]\n]*(?:DOWNLOAD|⏳|⬇)[^\]\n]*\]|⏳|\bUNCACHED\b|\bNOT[ ._-]CACHED\b";
told! {
    P2160 = r"(?i)\b2160p\b";
    UHD = r"(?i)\b(?:4k|uhd)\b";
    P1440 = r"(?i)\b1440p\b";
    P1080 = r"(?i)\b(?:1080p|fhd)\b";
    P720 = r"(?i)\b720p\b";
    SD = r"(?i)\b(?:576p|480p|360p|240p)\b";
    HDR10_PLUS = r"(?i)\bHDR10(?:\+|[ ._-]?PLUS\b|P\b)";
    HDR = r"(?i)\b(?:HDR10|HDR|HLG)\b";
    DOLBY_VISION = r"(?i)\b(?:DV|DOVI|DOLBY[ ._-]?VISION)\b";
    TEN_BIT = r"(?i)\b(?:10[ ._-]?BITS?|HI10P?|HI(?:422|444)P{0,2}|MAIN[ ._-]?10)\b";
    REMUX = r"(?i)REMUX\b";
    BLURAY = r"(?i)\b(?:BLU[ ._-]?RAY|BDRIP|BRRIP|BDREMUX|BD(?:25|50|66|100))\b";
    WEB_DL = r"(?i)\bWEB(?:[ ._-]?DL)?\b";
    WEB_RIP = r"(?i)\bWEB[ ._-]?RIP\b";
    LOW_SOURCE = r"(?i)\b(?:HDTV|PDTV|DVDRIP|DVDSCR|HDCAM|CAM|TS|HDTS|TELESYNC|TC|SCREENER)\b";
    /// Filmed or copied in a cinema, pre-release screener, or hardcoded foreign-sub leak: never Play's
    /// choice, whatever resolution the name claims ("1080p TS" / "1080p HDTS" is a camera copy).
    CINEMA_COPY = r"(?i)\b(?:HD[ ._-]?CAM|CAM[ ._-]?RIP|CAM|HD[ ._-]?TS|TS|TELESYNC|HD[ ._-]?TC|TELECINE|DVD[ ._-]?SCR|SCREENER|WORKPRINT|R5|KORSUB|HARD[ ._-]?SUB(?:S|BED)?|HC[ ._-]?(?:HDRIP|WEBRIP|WEB|1080P|720P|2160P|X264|X265))\b";
    VIDEO_FILE = VIDEO_EXT;
    AV1 = r"(?i)\bAV1\b";
    HEVC = r"(?i)\b(?:HEVC|[HX][ ._-]?265)\b";
    AVC = r"(?i)\b(?:AVC|[HX][ ._-]?264)\b";
    VP9 = r"(?i)\bVP9\b";
    OLDER_CODEC = r"(?i)\b(?:VC-?1|MPEG-?[24]|XVID|DIVX)\b";
    LOST_CODEC = r"(?i)\bWMV\b";
    /// Resolution or HDR made up after the fact: AI upscales and SDR regraded to HDR.
    UPSCALED = r"(?i)\b(?:AI[ ._-]?)?UPSCALE(?:D|S)?\b|\bUPSCL\b|\bAI[ ._-]?(?:ENHANCED|REMASTER(?:ED)?)\b|\bREGRADED?\b|\bSDR[ ._-]?TO[ ._-]?HDR\b|\bFAKE[ ._-]?HDR\b";
    EPISODE = EPISODE_MARK;
    SEASON = r"(?i)\bS\d{1,2}\b|\b(?:SEASONS?|STAGION[EI])[ ._-]?\d|\bCOMPLETE\b";
    UNCACHED = NOT_THERE;
    // Release tags used by Torrentio, AIOStreams and their upstream scrapers.
    STEREO = r"(?i)\b(?:3[ .-]?D|(?:H(?:ALF)?|F(?:ULL)?)[ .-]?(?:SBS|OU|TAB)|SIDE[ .-]BY[ .-]SIDE|TOP[ .-](?:AND[ .-])?BOTTOM|OVER[ .-]UNDER|STEREOSCOPIC)\b";
    SBS = r"(?i)\b(?:SBS|TAB)\b";
    SAMPLE = r"(?i)\bSAMPLE\b";
    TRIAL = r"(?i)FREE TRIAL";
}
/// Those of them a text has.
#[derive(Clone, Copy, Debug)]
pub(super) struct Told {
    /// As it is written, with spaces for what stands for them, and without a video file's ending: an
    /// MPEG-TS `.ts` file is no Telesync (`TS`).
    written: u64,
    spaced: u64,
    bare: u64,
}
impl Told {
    pub fn of(text: &str) -> Self {
        static ALL: OnceLock<Patterns> = OnceLock::new();
        let all = ALL.get_or_init(|| Patterns::new(TOLD));
        let written = all.which(text);
        let with_spaces = spaced(text);
        let spaced = match &with_spaces {
            Cow::Borrowed(_) => written,
            Cow::Owned(text) => all.which(text),
        };
        let bare = match spaced & VIDEO_FILE {
            0 => spaced,
            _ => all.which(&without_video_ext(&with_spaces)),
        };
        Self {
            written,
            spaced,
            bare,
        }
    }
    pub fn has(self, tag: u64) -> bool {
        self.spaced & tag != 0
    }
}
impl From<&str> for Told {
    fn from(text: &str) -> Self {
        Self::of(text)
    }
}

pub(super) fn find_quality(told: impl Into<Told>) -> Option<&'static str> {
    let told = told.into();
    // "1080p.UHD.BluRay" and "4K.Remaster.1080p" are made from something finer and are none.
    let smaller = P1440 | P1080 | P720;
    Some(match told {
        _ if told.has(P2160) || told.has(UHD) && !told.has(smaller) => "4K",
        _ if told.has(P1440) => "1440p",
        _ if told.has(P1080) => "1080p",
        _ if told.has(P720) => "720p",
        _ if told.has(SD) => "SD",
        _ => return None,
    })
}

pub(super) fn find_hdr(told: impl Into<Told>) -> Option<&'static str> {
    match hdr_tier(told.into()) {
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

static_re!(video_ext_suffix, VIDEO_EXT);
static_re!(episode_mark, EPISODE_MARK);
static_re!(not_cached, NOT_THERE);
// What is not the film itself: what comes with it, half of it ("CD1", "2CD"), or jokes told over it.
static_re!(
    extra_clip,
    r"(?i)\b(?:TRAILER|TEASER|FEATURETTE|DELETED[ ._-]?SCENES?|BEHIND[ ._-]?THE[ ._-]?SCENES|MAKING[ ._-]?OF|BONUS[ ._-]?FEATURES?|NCOP|NCED|RIFFTRAX|CD[ ._-]?[1-9]|[2-9][ ._-]?CDS?)\b"
);
// "The.Matrix.Complete.Edition.1999": a film's edition name, not a complete-series pack.
static_re!(
    complete_edition,
    r"(?i)\bCOMPLETE[ ._-]+(?:EDITION|CUT|VERSION|REMASTER(?:ED)?|UNCUT|DIRECTORS?|EXTENDED|THEATRICAL|MOVIE|FILM)\b"
);
static_re!(release_year, r"\b(?:19|20)\d{2}\b");
static_re!(html_tag, "<[^>]+>");

pub(super) fn is_3d(told: impl Into<Told>) -> bool {
    let told = told.into();
    // (On an episode SBS is the channel it was on.)
    told.has(STEREO) || told.has(SBS) && !told.has(EPISODE)
}

static_re!(size_label, r"(?i)(?:💾\s*)?(\d[\d.,]*)\s*([KMGT]i?B)\b");

/// HDR10+ (3), HDR10/HDR/HLG (2), Dolby Vision alone (1), SDR (0); "DV HDR10" counts as HDR10.
fn hdr_tier(told: Told) -> u8 {
    match told {
        _ if told.has(HDR10_PLUS) => 3,
        _ if told.has(HDR) => 2,
        _ if told.has(DOLBY_VISION) => 1,
        _ => 0,
    }
}
/// Remux (4), WEB-DL (3), WEBRip (2), unlabelled (1), HDTV/DVD/cam (0); a Blu-ray re-encode is None.
pub(super) fn source_tier(told: impl Into<Told>) -> Option<u8> {
    let told = told.into();
    match told {
        _ if told.has(REMUX) => Some(4),
        _ if told.has(BLURAY) => None,
        _ if told.has(WEB_RIP) => Some(2),
        _ if told.has(WEB_DL) => Some(3),
        _ if is_low_source(told) => Some(0),
        _ => Some(1),
    }
}

/// The label with container extensions (`.mkv`, `.mp4`, `.ts`...) taken out, so an MPEG-TS `.ts`
/// file is never read as a Telesync `TS` tag.
pub(super) fn without_video_ext(label: &str) -> std::borrow::Cow<'_, str> {
    video_ext_suffix().replace_all(label, " ")
}

/// HDTV / DVD rip / cam style tags in the release name (extension aside).
pub(super) fn is_low_source(told: impl Into<Told>) -> bool {
    told.into().bare & LOW_SOURCE != 0
}
/// The video codecs Play tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Codec {
    Av1,
    Hevc,
    H264,
    Vp9,
    /// VC-1 and MPEG-2, which many discs of the first years have, and what came before them.
    Older,
    /// One that nothing here decodes (Windows Media, Microsoft's MPEG-4).
    Lost,
}
pub(super) fn codec_in(told: impl Into<Told>) -> Option<Codec> {
    let told = told.into();
    [
        (AV1, Codec::Av1),
        (HEVC, Codec::Hevc),
        (AVC, Codec::H264),
        (VP9, Codec::Vp9),
        (OLDER_CODEC, Codec::Older),
        (LOST_CODEC, Codec::Lost),
    ]
    .into_iter()
    .find_map(|(tag, codec)| told.has(tag).then_some(codec))
}

/// The file's codec: its header's where Play's check read one, else its label's.
pub(super) fn codec_of(s: &Source) -> Option<Codec> {
    match s.video_codec {
        Some("av1") => Some(Codec::Av1),
        Some("hevc") => Some(Codec::Hevc),
        Some("avc") => Some(Codec::H264),
        Some("vp9") => Some(Codec::Vp9),
        Some("vc1" | "wmv3" | "mpeg2" | "mpeg4" | "vp8") => Some(Codec::Older),
        Some(_) => Some(Codec::Lost),
        None => s.label.tags().codec,
    }
}

pub(super) fn effective_codec_tier(s: &Source) -> u8 {
    match codec_of(s) {
        Some(Codec::Av1) => 3,
        Some(Codec::Hevc) => 2,
        Some(Codec::H264) => 1,
        _ => 0,
    }
}

pub(super) fn is_cinema_copy(told: impl Into<Told>) -> bool {
    told.into().bare & CINEMA_COPY != 0
}

/// True when `s` is a non-feature extra (trailer, featurette, making-of, anime NCOP/NCED)
/// and the requested title itself doesn't contain that word.
#[cfg(test)]
pub(super) fn is_extra_clip(s: &Source, titles: &[String]) -> bool {
    is_extra_clip_for(s, titles, &[])
}

/// `is_extra_clip`, also exempting the requested episode's own title ("Behind the Scenes" the
/// episode is not a bonus feature). Its own name says it: a whole season's may tell what else is in
/// it ("S01-S04 + OVA + NCOP").
pub(super) fn is_extra_clip_for(s: &Source, titles: &[String], episode_titles: &[String]) -> bool {
    let name = spaced(release_name(s));
    let comes_along = |before: &str| {
        let before = before.trim_end_matches([' ', '.', '[', '(']);
        let word = before.rsplit(|c: char| !c.is_alphanumeric()).next();
        before.ends_with(['+', '&', ','])
            || word.is_some_and(|w| {
                ["and", "with", "plus", "e", "con", "incl", "including"]
                    .iter()
                    .any(|a| w.eq_ignore_ascii_case(a))
            })
    };
    let mut told = extra_clip().find_all(&name);
    told.any(|m| !comes_along(m.before()))
        && !(titles.iter().chain(episode_titles)).any(|t| extra_clip().is_match(t))
}

/// The size in the add-on's label ("💾 45.3 GB" preferred): text as written, and bytes.
pub(super) fn labelled_size(text: &str) -> Option<(String, u64)> {
    let all: Vec<_> = size_label()
        .find_all(text)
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
    // (Some write a file's name into it as it is.)
    let url = s(v, "url").trim().replace(' ', "%20");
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
    let told = Told::of(&label);
    // Add-ons write the torrent's name on its own line (the file name, if any, on another). What none of
    // the label's words says is in none of its lines.
    let is_pack = || {
        let text = format!("{name}\n{}\n{}", s(v, "title"), s(v, "description"));
        let of_season = |text: &str| {
            let written = Told::of(text).written;
            written & SEASON != 0 && written & EPISODE == 0
        };
        let without_editions = |text| complete_edition().replace_all(text, " ");
        without_editions(&text).lines().any(of_season) || of_season(&without_editions(&label))
    };
    let pack = told.written & SEASON != 0 && is_pack();
    let uncached = told.written & UNCACHED != 0 && not_cached().is_match(&name);
    Source {
        addon: addon.to_owned(),
        uncached,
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
        spread: None,
        quality: find_quality(told),
        hdr: find_hdr(told),
        kind,
        headers,
        url: if kind == SourceKind::Direct {
            url
        } else {
            String::new()
        },
        label: Label {
            text: label,
            told: told.into(),
            tags: OnceLock::new(),
        },
        ..Source::default()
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

/// The sources of a video for who chooses by hand, in the chooser's order: `tell` has them whenever
/// another add-on has answered, not only when the last one has, and what Play was told lately at
/// once. Returns the whole list and the add-ons that did not answer.
pub async fn sources_as_they_come(
    media: &Media,
    video_id: &str,
    mut tell: impl FnMut(Vec<Source>),
) -> Result<(Vec<Source>, Vec<String>)> {
    let sorted = |list: &[Source]| {
        let mut list = list.to_vec();
        classify_manual_sources(&mut list, media, video_id);
        list
    };
    let mut so_far = Vec::new();
    if let Some((list, complete)) = kept_sources(&media.kind, video_id) {
        if complete {
            // (Its name in the viewer's language may say more of them.)
            learn_localized_titles(media).await;
            return Ok((sorted(&list), vec![]));
        }
        so_far = sorted(&list);
        tell(so_far.clone());
    }
    let mut there: HashSet<String> = so_far.iter().map(probe_key).collect();
    let (tx, rx) = channel::unbounded::<Vec<Source>>();
    let early = Early {
        sources: tx,
        settled: Default::default(),
    };
    let fetch = sources_within(&media.kind, video_id, None, Some(early));
    let known = learn_localized_titles(media);
    let mut fetch = std::pin::pin!(fetch);
    let mut known = std::pin::pin!(known);
    let (mut learned, mut more) = (false, true);
    let found = loop {
        task::first_of! {
            found = &mut fetch => break found,
            _ = &mut known, if !learned => learned = true,
            batch = rx.next(), if more => {
                let Some(mut batch) = batch else {
                    more = false;
                    continue;
                };
                // (Each name is read once more at the end, with all that is known by then.)
                classify_manual_sources(&mut batch, media, video_id);
                // A file that two add-ons offer has its row already.
                batch.retain(|s| s.url.is_empty() || there.insert(probe_key(s)));
                so_far.append(&mut batch);
                sort_manual_sources(&mut so_far);
                tell(so_far.clone());
            }
        }
    };
    if !learned {
        known.await;
    }
    found.map(|(list, failed, _)| (sorted(&as_shown(list, &so_far)), failed))
}
/// `list` in the order in which `shown` has its sources, the others after them: what ranks the
/// same stays where the viewer sees it, not where its add-on stands in Settings.
fn as_shown(mut list: Vec<Source>, shown: &[Source]) -> Vec<Source> {
    let row = shown.iter().enumerate();
    let row: HashMap<String, usize> = row.map(|(i, s)| (probe_key(s), i)).collect();
    list.sort_by_cached_key(|s| row.get(&probe_key(s)).copied().unwrap_or(usize::MAX));
    list
}

/// Keep the provider and probe work on the backend runtime, with the caller owning its lifetime.
async fn on_source_runtime<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    let runtime = RUNTIME.get().context("Backend not started")?;
    let done = runtime.spawn(work).while_wanted().await;
    done.map_err(|error| error!("Background source task failed: {error}"))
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
    pub sources: channel::Sender<Vec<Source>>,
    /// Play already checked a file that `settles_the_search`.
    pub settled: std::sync::Arc<task::Notify>,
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
    // What each add-on offers, or that it did not answer, by its place and its name.
    struct Offer {
        place: usize,
        addon: String,
        sources: Option<Vec<Source>>,
    }
    let (offers, complete) = on_source_runtime(async move {
        let mut jobs = task::JoinSet::new();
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
        let mut offers: Vec<Offer> = Vec::new();
        let asked = task::Instant::now();
        let mut first_answer: Option<task::Instant> = None;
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
            let mut deadline = first_answer.zip(grace).map(|(at, g)| at + g.min(wait));
            if let Some(until) = deadline.as_mut() {
                // Only who may still be there by then is waited for; and with a good file in hand
                // only for as long as it is expected.
                let most = until.saturating_duration_since(asked);
                let of = waiting.iter().map(|i| pace::patience(&urls[*i], most));
                let longest = of.max().unwrap_or(most);
                if settled || longest.is_zero() {
                    *until = asked + longest;
                }
            }
            let next = task::first_of! {
                next = jobs.join_next() => next,
                _ = async { found.as_ref().unwrap().notified().await }, if found.is_some() && !settled => {
                    settled = true;
                    continue;
                }
                _ = task::sleep_until(deadline.unwrap_or_else(task::Instant::now)), if deadline.is_some() => {
                    complete = false;
                    break;
                }
            };
            let Some(done) = next else { break };
            let Ok((i, name, answer)) = done else {
                continue;
            };
            waiting.remove(&i);
            // (One that failed after so long would have kept Play waiting all the same.)
            note_addon(&urls[i], answer.is_ok() || asked.elapsed() < ADDON_GRACE);
            if answer.is_ok() {
                pace::took(&urls[i], asked.elapsed());
            }
            let Ok(answer) = answer else {
                offers.push(Offer {
                    place: i,
                    addon: name,
                    sources: None,
                });
                continue;
            };
            for g in answer["groups"].as_array().into_iter().flatten() {
                let addon = s(g, "addon_name");
                let streams = g["streams"].as_array().into_iter().flatten();
                let sources: Vec<Source> = streams
                    .map(|st| {
                        let mut source = source_of(&addon, st);
                        source.at_home = leads_home(&urls[i], &source);
                        source
                    })
                    .collect();
                let playable = sources.iter().any(|s| s.kind == SourceKind::Direct);
                if playable {
                    first_answer.get_or_insert_with(task::Instant::now);
                }
                if let Some(early) = early.as_ref().filter(|_| playable && !jobs.is_empty()) {
                    let _ = early.sources.send(sources.clone());
                }
                offers.push(Offer {
                    place: i,
                    addon,
                    sources: g.get("error").is_none().then_some(sources),
                });
            }
        }
        // Add-ons still answering are left out. They may go on for a little longer: one that is
        // only slow is not down, and the core keeps its answer for the next time.
        if !complete {
            let (left, ms) = (waiting.len(), asked.elapsed().as_millis());
            dev_log(&format!("sources: {left} add-ons left out after {ms} ms"));
            for i in &waiting {
                // (Who was not waited for to the end may be as good as ever.)
                let waited = asked.elapsed() >= ADDON_GRACE_SETTLED;
                if waited {
                    note_addon(&urls[*i], false);
                }
            }
            let until = task::Instant::now() + ADDON_GRACE;
            task::spawn(async move {
                while let Ok(Some(done)) = task::timeout_at(until, jobs.join_next()).await {
                    let Ok((i, _, Ok(v))) = done else { continue };
                    waiting.remove(&i);
                    pace::took(&urls[i], asked.elapsed());
                    let failed = v["groups"]
                        .as_array()
                        .is_none_or(|g| g.iter().any(|g| g.get("error").is_some()));
                    if !failed {
                        note_addon(&urls[i], true);
                    }
                }
                // (That is how long it takes at least.)
                for i in waiting {
                    pace::took(&urls[i], asked.elapsed());
                }
            });
        }
        offers.sort_by_key(|o| o.place);
        (offers, complete)
    })
    .await?;
    let mut out = Vec::new();
    let mut failed = Vec::new();
    for offer in offers {
        match offer.sources {
            Some(sources) => out.extend(sources),
            None => failed.push(offer.addon),
        }
    }
    Ok((out, failed, complete))
}
/// Whether an add-on on the internet names an address in the viewer's home, or on this device.
fn leads_home(addon: &str, source: &Source) -> bool {
    let place = |link: &str| veylo_base::url::Url::parse(link).ok();
    let (from, to) = (place(addon), place(&source.url));
    from.zip(to)
        .is_some_and(|(from, to)| !veylo_http::may_name(&from, &to))
}

/// Size of the one file that plays. Of a season pack some add-ons (AIOStreams) give the whole
/// torrent's size as the file's, others (Torrentio) the episode's own: it is split among the
/// episodes it has (`Source::spread`, else the season's) only where one alone cannot be as large. A
/// declared size that is not the labelled one is the file's own. `None` too where it is not known
/// how many there are, or where even so it is no size for one of them.
pub fn episode_size(src: &Source, pack_episodes: Option<usize>) -> Option<u64> {
    let size = src.size_bytes?;
    if !src.pack {
        return Some(size).filter(|size| *size <= LARGEST_FILM);
    }
    let largest = largest_episode(src);
    if size <= largest {
        return Some(size);
    }
    if src.declared_size {
        if let Some(label) = src.labelled_bytes.filter(|l| *l > 0) {
            if (size as f64 - label as f64).abs() / label as f64 > 0.1 {
                return Some(size);
            }
        }
    }
    let episodes = src.spread.map(|n| n as usize).or(pack_episodes);
    let episodes = episodes.filter(|n| *n > 1);
    let one = episodes.map(|n| size / n as u64);
    one.filter(|one| *one <= largest * 3 / 2)
}

/// No film is as large (the longest take 130 GB on disc): it is the size of a collection.
const LARGEST_FILM: u64 = 160_000_000_000;

/// More bytes than an episode of an hour has in the best release of its kind.
fn largest_episode(src: &Source) -> u64 {
    let remux = src.label.tags().source_tier == Some(4);
    let gb = match (src.quality, remux) {
        (Some("4K"), true) => 50,
        (Some("4K"), false) => 18,
        (_, true) => 20,
        _ => 7,
    };
    gb * 1_000_000_000
}

/// The order of a list as its labels have it, for a line that carries everything.
#[cfg(test)]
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

/// `play_order` with a preferred audio language, in three tiers (`lang_tier`), each in the usual
/// order.
#[cfg(test)]
pub fn play_order_for(
    sources: &[Source],
    pack_episodes: Option<usize>,
    language: Option<&str>,
) -> Vec<Source> {
    let wish = Wish::in_test(language, None, BandwidthBudget::unlimited());
    Wish {
        pack_episodes,
        ..wish
    }
    .order(sources)
}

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
/// or TV capture), never a cinema copy / telesync / screener, and never an archive, disc image, or
/// tiny sample clip. An address in this home that an add-on on the internet names is the viewer's to
/// open: it may be a router's.
pub(super) fn playable(s: &Source) -> bool {
    let low = match s.quality {
        Some(q) => quality_rank(Some(q)) > 2,
        None => s.label.tags().low_source,
    };
    let bad_file = !s.filename.is_empty() && non_video_filename(&s.filename);
    let tiny_sample = s.label.tags().sample && s.size_bytes.is_some_and(|b| b < 200_000_000);
    s.kind == SourceKind::Direct
        && !s.at_home
        && !s.label.tags().is_3d
        && !low
        && !s.label.tags().cinema_copy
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
    label: &Label,
) -> u8 {
    match (lang, audio) {
        (None, _) => 0,
        (Some(_), Some((true, _))) => 0,
        (Some(l), None) => {
            if label.speaks(l) {
                0
            } else if label.speaks_only_others(l) {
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
    let episode = s.pack || s.label.tags().episode;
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
    let cap = if s.label.tags().source_tier == Some(4) {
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
    if s.label.tags().source_tier == Some(4) {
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
    let label = s.label.tags().hdr_tier;
    match s.picture.and_then(|p| p.hdr_tier()) {
        Some(2) if label == 3 => 3,
        Some(t) => t,
        None => label,
    }
}

/// The bytes a file of this resolution has at least, if it carries it: 3 Mbit/s for 4K, for as long
/// as it runs, as far as that is known (else a film of two hours, or an episode of 45 minutes).
fn least_size(s: &Source, expected_seconds: Option<f64>) -> u64 {
    let mbps = match s.quality {
        Some("4K") => 3.0,
        Some("1440p") => 2.0,
        Some("1080p") => 1.5,
        _ => 0.75,
    };
    (runs_for(s, expected_seconds) * mbps * 1e6 / 8.0) as u64
}
/// How long it runs in seconds, as far as that is known, else as long as most do.
fn runs_for(s: &Source, expected_seconds: Option<f64>) -> f64 {
    let episode = s.pack || s.label.tags().episode;
    let told = s.picture.and_then(|p| p.seconds).or(expected_seconds);
    told.unwrap_or(if episode { 2700.0 } else { 7200.0 })
}
/// The bytes of a picture in 1080p that no more would make any better: a disc has 40 Mbit/s at most.
/// (What is larger has the sound of many languages, or states the size of more than the film. An
/// episode may be twice as long as its series' usually are.)
fn most_size(s: &Source, expected_seconds: Option<f64>) -> u64 {
    let mbps = if s.label.tags().episode { 80e6 } else { 40e6 };
    match s.quality {
        Some("4K" | "1440p") => u64::MAX,
        _ => (runs_for(s, expected_seconds) * mbps / 8.0) as u64,
    }
}
/// The resolution Play ranks a file by: its label's, or 1080p's when the file is too small to
/// carry it (a 2 GB "4K" film is a heavy re-encode: among the 1080p files its size decides).
/// Unknown sizes keep their label's class.
pub(super) fn picture_class(s: &Source, size: u64, expected_seconds: Option<f64>) -> u8 {
    let class = 5 - quality_rank(s.quality);
    let full = 5 - quality_rank(Some("1080p"));
    if size > 0 && class > full && size < least_size(s, expected_seconds) {
        full
    } else {
        class
    }
}

/// What the screen shows of a picture beyond the ordinary (`crate::display`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Shows {
    pub hdr: bool,
    pub dolby_vision: bool,
}
impl Shows {
    /// This device's screen. (In a test, one that shows HDR10.)
    pub fn here() -> Self {
        if cfg!(test) {
            return Self {
                hdr: true,
                dolby_vision: false,
            };
        }
        crate::display::screen().map_or_else(Self::default, |s| Self {
            hdr: s.hdr,
            dolby_vision: s.dolby_vision,
        })
    }
}

/// Whether a source's video is 10-bit: as its header says, where Play's check read one that does.
/// Else any HDR or Dolby Vision picture is, and so is a release tagged 10bit / Hi10P; untagged SDR
/// counts as 8-bit. (Hi422P and Hi444PP count too: what they have more is chroma, but no chip takes
/// those either.)
pub(super) fn is_ten_bit(s: &Source) -> bool {
    let told = s.picture.and_then(|p| p.ten_bit);
    told.unwrap_or_else(|| verified_hdr_tier(s) >= 1 || s.label.tags().ten_bit)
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
    let Some((caps, codec)) = caps.zip(codec_of(s)) else {
        return DecodePath::Hardware;
    };
    let by: &CodecDecode = match codec {
        Codec::Av1 => &caps.av1,
        Codec::Hevc => &caps.hevc,
        Codec::H264 => &caps.h264,
        Codec::Vp9 => &caps.vp9,
        Codec::Older => &caps.older,
        Codec::Lost => return DecodePath::Unsupported,
    };
    let (w, h) = picture_size(s);
    by.path(is_ten_bit(s), w, h)
}

/// Nothing on this device can show the source's picture: it is no choice while there is any other.
pub fn is_undecodable(s: &Source) -> bool {
    decode_path(s, decode_caps().as_ref()) == DecodePath::Unsupported
}

/// Dolby Vision without another picture under it, which the player turns into HDR10 where the screen
/// does not show it, in HEVC (see `hwdec::check_dolby_vision`): in anything else its colours are
/// wrong.
fn has_wrong_colours(s: &Source, hdr: u8, shows: Shows) -> bool {
    hdr == 1 && !shows.dolby_vision && codec_of(s).is_some_and(|c| c != Codec::Hevc)
}

/// Unified quality tie-breaker: sources that fit the connection rank highest-quality first;
/// if every source exceeds the connection budget, lowest-bitrate goes first (bucketed in 5 Mbps
/// bands so a 1 Mbps difference never beats primary-language audio) so playback won't stall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QualityOrder {
    /// (Weight, picture class, HDR that the screen shows), not primary remux, unverified, finer
    /// quality.
    Fit(
        std::cmp::Reverse<(u64, u8, bool)>,
        bool,
        bool,
        std::cmp::Reverse<(u64, i16, u8, u8)>,
    ),
    /// Bitrate band, software-decoded, not primary remux, size, codec.
    OverBudget(u64, bool, bool, u64, std::cmp::Reverse<u8>),
}
impl QualityOrder {
    /// Better by a whole step: a finer picture, or HDR where the other has none.
    fn is_a_step_above(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Fit(a, ..), Self::Fit(b, ..)) => {
                let ((weight, class, hdr), (than, other_class, other_hdr)) = (a.0, b.0);
                weight > than && (class > other_class || class == other_class && hdr && !other_hdr)
            }
            (Self::Fit(..), Self::OverBudget(..)) => true,
            _ => false,
        }
    }
}

/// How well a source is one to play: 0 where its name says what it is and the device decodes it, 1
/// where nothing says what it is (`Source::unnamed`), 2 where nothing here shows its picture.
fn standing(s: &Source, decode: DecodePath) -> u8 {
    match decode {
        DecodePath::Unsupported => 2,
        _ => u8::from(s.unnamed),
    }
}
/// How soon it plays: 0 at once, 1 at once but a trial, which may stop partway, 2 when its service
/// has fetched it.
fn readiness(s: &Source) -> u8 {
    match s.uncached {
        true => 2,
        false => u8::from(s.label.tags().trial),
    }
}

/// One unified total order used for pre-probe optimism, wave early-stop, and final post-probe
/// selection. `off_title` and connection fit can never be overridden by size.
/// (off_title, standing, language tier, over budget, readiness, wrong colours, upscaled, unlabelled,
/// quality). A file this device cannot decode is no better for its language: it shows nothing. The
/// language tier comes before the budget: an estimate of burst bitrate (VBR peaks, an assumed
/// runtime) must never put a wrong-language file ahead of one in your language; within one
/// language tier a file that fits the connection still beats one that doesn't.
pub(super) type UnifiedKey = (bool, u8, u8, bool, u8, bool, bool, bool, QualityOrder);

/// What every file of one press of Play is compared by, beside itself.
#[derive(Clone, Copy)]
pub(super) struct Wish {
    pub lang: Option<&'static crate::addons::Language>,
    pub pack_episodes: Option<usize>,
    pub expected_seconds: Option<f64>,
    pub budget: BandwidthBudget,
    pub shows: Shows,
}

impl Wish {
    #[cfg(test)]
    fn in_test(language: Option<&str>, seconds: Option<f64>, budget: BandwidthBudget) -> Self {
        Self {
            lang: language.and_then(crate::addons::language),
            pack_episodes: None,
            expected_seconds: seconds,
            budget,
            shows: Shows::here(),
        }
    }
    /// As things stand now: the line may have been measured since the last time.
    pub fn of(ctx: &AutoplayContext) -> Self {
        Self {
            lang: (ctx.preferred_language.as_deref()).and_then(crate::addons::language),
            pack_episodes: ctx.pack_episodes,
            expected_seconds: ctx.expected_seconds,
            budget: BandwidthBudget::current(),
            shows: Shows::here(),
        }
    }
    fn size(&self, s: &Source) -> u64 {
        episode_size(s, self.pack_episodes).unwrap_or(0)
    }
    /// The place of a source: smaller plays first. `remux`: the size its class of remuxes counts for.
    pub fn key_of(
        &self,
        s: &Source,
        audio: AudioVerdict,
        has_original_lang: bool,
        remux: Option<u64>,
    ) -> UnifiedKey {
        let size = self.size(s);
        let over = exceeds_budget(s, size, self.expected_seconds, self.budget);
        let lang_tier = lang_tier(self.lang, audio, has_original_lang, &s.label);
        let tags = s.label.tags();
        let hdr = verified_hdr_tier(s);
        let wrong_colours = has_wrong_colours(s, hdr, self.shows);
        let seen_hdr = hdr >= 1 && self.shows.hdr && !wrong_colours;
        // (Dolby Vision alone becomes HDR10 on the way: nearly as good.)
        let hdr_rank = match hdr {
            1 if self.shows.dolby_vision => 2,
            1 if wrong_colours => 0,
            tier => tier,
        };
        let eff = effective_size(s, size);
        let decode = decode_path(s, decode_caps().as_ref());
        let not_primary_remux = remux.is_some() && !matches!(audio, Some((true, true)));
        let quality = if over {
            let mbps_bucket = estimated_avg_mbps(s, size, self.expected_seconds)
                .map_or(u64::MAX, |m| (m / 5.0).floor() as u64);
            QualityOrder::OverBudget(
                mbps_bucket,
                decode == DecodePath::Software,
                not_primary_remux,
                size,
                std::cmp::Reverse(effective_codec_tier(s)),
            )
        } else {
            // Group near-identical encodes (within 50 MB) so a container-verified file (audio + picture read)
            // wins cleanly over an unverified twin of virtually identical size. (One of unknown size
            // counts as the least there is.)
            let group_size = remux.unwrap_or(match eff / 50_000_000 {
                _ if size == 0 => least_size(s, self.expected_seconds),
                0 => eff,
                n => n * 50_000_000,
            });
            // 4K is worth a picture in 1080p of up to four times the size, and HDR an ordinary one
            // of twice the size, but no more: a disc is better than a thin copy that was blown up or
            // given "HDR" afterwards. What the hardware decodes is worth four times what it does not.
            let class = picture_class(s, size, self.expected_seconds);
            let in_hardware = decode == DecodePath::Hardware;
            let steps = class + u8::from(seen_hdr) + 2 * u8::from(in_hardware);
            let useful = group_size.min(most_size(s, self.expected_seconds));
            let weight = useful.saturating_mul(1 << steps);
            let unverified = s.picture.is_none() && audio.is_none();
            QualityOrder::Fit(
                std::cmp::Reverse((weight, class, seen_hdr)),
                not_primary_remux,
                unverified,
                std::cmp::Reverse((
                    eff,
                    tags.source_tier.map_or(-1, i16::from),
                    hdr_rank,
                    effective_codec_tier(s),
                )),
            )
        };
        (
            s.off_title,
            standing(s, decode),
            lang_tier,
            over,
            readiness(s),
            wrong_colours,
            tags.upscaled,
            s.quality.is_none(),
            quality,
        )
    }
    /// As far as its label tells.
    pub fn key(&self, s: &Source) -> UnifiedKey {
        self.key_of(s, None, false, None)
    }
    fn key_of_checked(&self, w: &VerifiedSource) -> UnifiedKey {
        self.key_of(&w.source, w.audio, w.has_original_lang, None)
    }
    /// Optimistic lower-bound key for an unprobed source (assuming its audio turns out to match your
    /// language where its label leaves that open, while respecting its declared size, resolution, HDR,
    /// and connection budget). One that says nothing of its audio is English, or has several languages
    /// and says that.
    fn hope(&self, s: &Source) -> UnifiedKey {
        let optimistic_audio = self.lang.and_then(|l| {
            let open = l.key == "english" && !s.label.speaks_only_others(l);
            let may_have_it = open || s.label.speaks(l) || s.label.tags().multi_audio;
            may_have_it.then_some((true, true))
        });
        self.key_of(s, optimistic_audio, false, None)
    }
    /// What Play may choose of these, the best first.
    pub fn order(&self, sources: &[Source]) -> Vec<Source> {
        let mut out: Vec<Source> = sources.iter().filter(|s| playable(s)).cloned().collect();
        out.sort_by_cached_key(|s| self.key(s));
        out
    }

    /// Single unified post-probe ranker: preserves `off_title`, connection `BandwidthBudget`,
    /// verified audio language (keeping untagged English in tier 0, with original-language fallback),
    /// verified HDR/resolution/bitrate, and remux primary-language tiebreaking.
    pub fn rank(&self, mut working: Vec<VerifiedSource>) -> Vec<VerifiedSource> {
        // Compute max effective size per same-class remux group (among fitting sources with the same
        // first fields of the key) so an original-language remux beats a larger multi-dub remux.
        let group =
            |w: &VerifiedSource| Some((remux_class(&w.source)?, first(&self.key_of_checked(w))));
        let groups: Vec<_> = working.iter().map(group).collect();
        let mut largest: HashMap<_, u64> = HashMap::new();
        for (w, group) in working.iter().zip(&groups) {
            if let Some(group) = group {
                let size = effective_size(&w.source, self.size(&w.source));
                let most = largest.entry(*group).or_default();
                *most = size.max(*most);
            }
        }
        working.sort_by_cached_key(|w| {
            let size = group(w).and_then(|g| largest.get(&g).copied());
            self.key_of(&w.source, w.audio, w.has_original_lang, size)
        });
        working
    }

    /// The best working source's remux class while fewer than `REMUX_RIVALS` of it work: their audio
    /// decides among them, so a few more are wanted.
    pub fn rivals(&self, working: &[VerifiedSource]) -> Option<Rivals> {
        let best = working.iter().min_by_key(|w| self.key_of_checked(w))?;
        let rivals = Rivals {
            class: remux_class(&best.source)?,
            place: first(&self.key_of_checked(best)),
        };
        let theirs = |w: &&VerifiedSource| {
            remux_class(&w.source) == Some(rivals.class)
                && first(&self.key_of_checked(w)) == rivals.place
        };
        (working.iter().filter(theirs).count() < REMUX_RIVALS).then_some(rivals)
    }
    /// Whether an unchecked source may turn out to be one of them: as good in all that comes before
    /// the picture.
    fn is_rival(&self, s: &Source, rivals: Option<Rivals>) -> bool {
        rivals.is_some_and(|r| remux_class(s) == Some(r.class) && first(&self.hope(s)) == r.place)
    }
}
/// What decides before the quality does: the title, how well it plays here, its language, the line.
type First = (bool, u8, u8, bool);
fn first(key: &UnifiedKey) -> First {
    (key.0, key.1, key.2, key.3)
}
/// See [`Wish::rivals`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rivals {
    class: RemuxClass,
    place: First,
}

/// The source's label names the Audio-language setting's language (flag, name or release tag).
#[cfg(test)]
pub fn claims_language(s: &Source) -> bool {
    stream_language()
        .and_then(|l| crate::addons::language(&l))
        .is_some_and(|l| s.label.speaks(l))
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
/// Of the files that a service lacks so many are asked for, and only where nothing it has is left:
/// it begins to fetch each of them into the viewer's account.
const MOST_FETCHED: usize = 2;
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
    // English releases carry the display title already.
    let language = (ctx.preferred_language.clone()).filter(|l| l != "english");
    let localized = (ctx.imdb.clone().zip(language))
        .zip(RUNTIME.get())
        .map(|((imdb, lang), rt)| rt.spawn(async move { localized_titles(&imdb, &lang).await }));
    // Played straight from a card, the title's length isn't known yet, nor the year it first came
    // out and what else it is called. The length tells an extra from the film or episode, and
    // `confirmed_same_film` needs it.
    let details = ctx
        .details_lookup
        .clone()
        .zip(RUNTIME.get())
        .map(|(title, rt)| rt.spawn(async move { title_meta(&title).await.ok() }));
    // And what this device decodes, should nobody have asked yet.
    learn_decoders();
    // While slower add-ons answer, only the top 3 exact-title releases are checked ahead, so that
    // what they are is known when the final list arrives, and that a debrid service has begun to
    // fetch what it lacks.
    let (tx, rx) = channel::unbounded::<Vec<Source>>();
    let settled = std::sync::Arc::new(task::Notify::new());
    let tell = Early {
        sources: tx,
        settled: settled.clone(),
    };
    let early_ctx = ctx.clone();
    let early = async move {
        let mut warmed: HashSet<String> = HashSet::new();
        let mut checks = task::JoinSet::new();
        while let Some(mut batch) = rx.next().await {
            classify_sources(&mut batch, &early_ctx);
            let mut order = play_order_with_ctx(&batch, &early_ctx);
            order.retain(|s| !(s.off_title || s.unnamed || s.uncached));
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
                        let line = ctx.line.clone().filter(|_| measures_the_line(&s));
                        let found = probe_one(s.clone(), line).await;
                        if found.is_some_and(|f| settles_the_search(s, &f, &ctx)) {
                            let ms = started.elapsed().as_millis();
                            dev_log(&format!("autoplay: one that is good enough after {ms} ms"));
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
    let mut fetch = std::pin::pin!(fetch);
    let mut early = std::pin::pin!(early);
    let (mut list, answered) =
        task::first_of! { res = &mut fetch => res, _ = &mut early => fetch.await };
    decoders_known().await;
    // What is still looked up is waited for only where it can change something: the title in your
    // language while no release that is recognised is marked with it; the film's details where
    // releases are refused, maybe for a name or a year that is not known, and its length to tell the
    // film among those that are marked but not recognised.
    let whole = list.clone();
    classify_sources(&mut list, &ctx);
    let latest = task::Instant::from_std(started + LOCALIZED_TITLE_WAIT);
    let now = task::Instant::now();
    let mut learned = false;
    if let Some(lookup) = localized {
        // (Others may be better, under that title: a moment is worth it.)
        let marked =
            |s: &Source| !(s.off_title || s.unnamed) && playable(s) && label_in_language(s, &ctx);
        let until = if list.iter().any(marked) {
            latest.min(now + LOCALIZED_TITLE_MOMENT)
        } else {
            latest
        };
        if let Ok(Ok(Some(found))) = task::timeout_at(until, lookup).await {
            learned |= ctx.add_titles(found);
        }
    }
    if let Some(lookup) = details {
        let refused = list.iter().filter(|s| s.off_title && playable(s));
        let refused: Vec<Source> = refused.cloned().collect();
        let until = if refused.is_empty() {
            now
        } else if refused.len() * 2 > list.len() || !same_film_candidates(&refused, &ctx).is_empty()
        {
            latest
        } else {
            latest.min(now + LOCALIZED_TITLE_MOMENT)
        };
        if let Ok(Ok(Some(found))) = task::timeout_at(until, lookup).await {
            learned |= ctx.add_details(&found);
        }
    }
    if learned {
        list = whole;
        classify_sources(&mut list, &ctx);
    }
    let wish = Wish::of(&ctx);
    let order = wish.order(&list);
    let listed = started.elapsed().as_millis();
    if !list
        .iter()
        .any(|s| s.kind == SourceKind::Direct && !s.label.tags().is_3d)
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
    if order.is_empty() && list.iter().any(|s| s.at_home) {
        dev_log("autoplay: only addresses in this home");
        return Pick {
            debrid: Some(AT_HOME.into()),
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
    // Releases marked with your language but named in a way the titles above don't cover, or not at
    // all. They are tried first when no recognised release is marked with it, else only if Play's
    // choice turns out not to have it.
    let doubtful = |s: &&Source| s.off_title || s.unnamed;
    let doubtful: Vec<Source> = (off_title.iter().chain(&exact))
        .filter(doubtful)
        .cloned()
        .collect();
    let mut strangers = same_film_candidates(&doubtful, &ctx);
    let known = |s: &Source| !s.unnamed && label_in_language(s, &ctx);
    let mut dubbed = None;
    if !strangers.is_empty() && !exact.iter().any(known) {
        dubbed = confirmed_same_film(std::mem::take(&mut strangers), &ctx).await;
    }
    if let Some((best, mut others)) = dubbed {
        let told: HashSet<String> = others.iter().chain([&best]).map(probe_key).collect();
        let rest = exact.iter().filter(|s| !told.contains(&probe_key(s)));
        others.extend(rest.cloned());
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
    // (Checking those above has measured the line, maybe: what fits it goes first.)
    let now = Wish::of(&ctx);
    let exact = if now.budget == wish.budget {
        exact
    } else {
        now.order(&exact)
    };
    let mut pick = pick_source_with(exact, &ctx).await;
    if !pick.in_language && !strangers.is_empty() {
        if let Some((best, others)) = confirmed_same_film(strangers, &ctx).await {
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
        && !src.unnamed
        && picture_class(&src, size, ctx.expected_seconds) == 5 - quality_rank(Some("4K"))
        && (verified_hdr_tier(&src) >= 2 || !Shows::here().hdr)
        && !src.label.tags().upscaled
        && !is_undecodable(&src)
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
        .is_some_and(|l| s.label.speaks(l))
}

/// Films only: the `off_title` releases that may still be the film under its name in the language
/// asked for ("Meet the Robinsons - I Robinson - Una Famiglia Spaziale (2007) … Ita"). The add-on
/// offered them for this film, they are marked with the language, and they name the film's exact
/// year and no other, or its title without the year that tells it from its namesake ("Dune [BluRay
/// 1080p][Castellano]"); or nothing at all (`Source::unnamed`). `confirmed_same_film` then decides
/// by the file itself. English releases carry the display title, so English never needs this.
fn same_film_candidates(off_title: &[Source], ctx: &AutoplayContext) -> Vec<Source> {
    let Some(want) = ctx.year.filter(|_| {
        ctx.episode_code.is_none() && ctx.preferred_language.as_deref() != Some("english")
    }) else {
        return Vec::new();
    };
    let asked = Asked::new(ctx);
    let its_year = |y: i32| y == want || ctx.other_years.contains(&y);
    let may_be = |s: &&Source| {
        let names = Names::of(s);
        let years = names.years(&asked);
        !names.is_episode()
            && match years.is_empty() {
                false => years.into_iter().all(its_year),
                true => s.unnamed || asked.lacks_its_year(&names),
            }
    };
    let marked = off_title.iter().filter(|s| label_in_language(s, ctx));
    marked.filter(may_be).cloned().collect()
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

/// The text a release is named by: the file name, else the first line of the add-on's text.
fn release_name(s: &Source) -> &str {
    if !s.filename.is_empty() {
        s.filename.rsplit(['/', '\\']).next().unwrap_or(&s.filename)
    } else {
        s.description.lines().next().unwrap_or("")
    }
}

/// Opens the best few of `same_film_candidates` and returns those that are (`is_same_film`) and
/// play here, the best first, and behind them what could not be told in time.
async fn confirmed_same_film(
    candidates: Vec<Source>,
    ctx: &AutoplayContext,
) -> Option<(Source, Vec<Source>)> {
    ctx.preferred_language
        .as_deref()
        .and_then(crate::addons::language)?;
    ctx.expected_seconds?;
    let mut wave = group_releases(&candidates, ctx.pack_episodes);
    wave.truncate(PROBE_FIRST);
    let found = probe_wave(
        wave,
        PROBE_FIRST,
        ctx,
        Some(task::Instant::now() + PROBE_BUDGET),
        ctx.line.clone().unwrap_or_else(line_check),
        None,
        // (Not so: a wrong copy that answers first would end the search.)
        is_same_film,
    )
    .await;
    let ranked = Wish::of(ctx).rank(found.working);
    let mut same = ranked.into_iter().map(|f| Source {
        off_title: false,
        refused: None,
        unnamed: false,
        ..f.source
    });
    let best = same.next().filter(|best| !is_undecodable(best))?;
    let untold = candidates
        .into_iter()
        .filter(|c| !found.settled.contains(&probe_key(c)));
    Some((best, same.chain(untold).collect()))
}

/// Apply title matching, episode matching, and extra-clip filtering in place.
pub(super) fn classify_sources(list: &mut Vec<Source>, ctx: &AutoplayContext) {
    if !ctx.titles.is_empty() {
        list.retain(|s| !is_extra_clip_for(s, &ctx.titles, &ctx.episode_titles));
    }
    let mut asked = Asked::new(ctx);
    let offered: Vec<Names> = list.iter().map(Names::of).collect();
    asked.place_part(offered.iter());
    drop(offered);
    for s in list.iter_mut() {
        read_names(s, &asked, ctx);
    }
}

/// Reads the names of a source once for all they tell: whether it is what was asked for (an
/// `S01E01` file offered for a film is not, nor a bare film release for an episode, nor another
/// episode or what came along with it), for how many episodes its size is, and which tags are left
/// when the title is taken out of its label.
fn read_names(s: &mut Source, asked: &Asked, ctx: &AutoplayContext) {
    let told = asked.read(&Names::of(s), s.pack);
    without_titles(s, asked);
    (s.off_title, s.refused) = (told.refused.is_some(), told.refused);
    (s.unnamed, s.namesake) = (told.unnamed, told.namesake);
    if ctx.episode_code.is_some() {
        // One episode is not as large: it is the size of all there are.
        s.pack |= told.several || s.size_bytes.is_some_and(|b| b > largest_episode(s));
        s.spread = told.episodes.map(|n| n as u32);
    } else {
        // A film is no season, whatever its name says ("A Complete Unknown").
        s.pack &= ctx.pack_episodes.is_some();
    }
}

#[cfg(test)]
fn fits_request(s: &Source, ctx: &AutoplayContext) -> bool {
    let mut s = s.clone();
    read_names(&mut s, &Asked::new(ctx), ctx);
    !s.off_title
}
#[cfg(test)]
pub(super) fn wrong_episode(s: &Source, want: (i64, i64)) -> bool {
    let ctx = AutoplayContext {
        episode_code: Some(want),
        ..Default::default()
    };
    let told = Asked::new(&ctx).read(&Names::of(s), s.pack);
    told.refused == Some(super::release::Refused::Episode)
}

/// Takes the title's own words out of the label: what is left are the release's tags, so "The
/// Italian Job" is not Italian for its name, "Cam" no camera copy and "Jackass 3D" not in 3D.
/// The rows shown to the viewer use the name, description and file name, which stay whole.
fn without_titles(s: &mut Source, asked: &Asked) {
    // Where `source_of` put the add-on's title or description, and the file name.
    let file_at = s.label.len().saturating_sub(s.filename.len());
    let starts = [
        s.name.len() + 1,
        s.name.len() + 2,
        file_at.saturating_sub(1 + s.description.len()),
        file_at,
    ];
    let titles = asked.titles_in(&s.label, &starts);
    if titles.is_empty() {
        return;
    }
    let mut left = String::with_capacity(s.label.len());
    let mut kept = 0;
    for title in titles {
        left.push_str(&s.label[kept..title.start]);
        kept = title.end;
    }
    left.push_str(&s.label[kept..]);
    s.label = left.into();
}

/// Classify and sort sources for the manual Source Chooser using `ctx`: on-title direct sources
/// always come first, then those that name nothing, while loose add-on matches for another film
/// (e.g. "Judy" returned under "Digger") are flagged `off_title` and pushed to the bottom: the
/// viewer can tell by their names what nobody foresaw (`Source::doubt`).
pub(super) fn classify_manual_sources_with(list: &mut Vec<Source>, ctx: &AutoplayContext) {
    let mut asked = Asked::new(ctx);
    let offered: Vec<Names> = list.iter().map(Names::of).collect();
    asked.place_part(offered.iter());
    drop(offered);
    for s in list.iter_mut() {
        read_names(s, &asked, ctx);
        // (Play takes no "Dune [1080p]" for one of the two, the viewer may.)
        s.off_title &= !asked.lacks_its_year(&Names::of(s));
    }
    // No screen here shows 3D, and one link is one row.
    let mut seen = HashSet::new();
    list.retain(|s| !s.label.tags().is_3d && (s.url.is_empty() || seen.insert(probe_key(s))));
    sort_manual_sources(list);
}
/// The chooser's order.
fn sort_manual_sources(list: &mut [Source]) {
    list.sort_by_cached_key(|x| {
        (
            x.off_title,
            x.kind != SourceKind::Direct,
            is_undecodable(x),
            x.unnamed || x.at_home,
            quality_rank(x.quality),
        )
    });
}

/// Classify and sort sources for the manual Source Chooser.
pub fn classify_manual_sources(list: &mut Vec<Source>, media: &Media, video_id: &str) {
    let ctx = autoplay_context_for_media(media, video_id, None);
    classify_manual_sources_with(list, &ctx);
}

/// What Play chooses of a list, the best first.
#[cfg(test)]
pub(super) fn classify_and_order(list: &mut Vec<Source>, ctx: &AutoplayContext) -> Vec<Source> {
    classify_sources(list, ctx);
    play_order_with_ctx(list, ctx)
}

/// What Play may choose of a list, the best first, as far as the labels tell and the line is known.
pub(super) fn play_order_with_ctx(sources: &[Source], ctx: &AutoplayContext) -> Vec<Source> {
    Wish::of(ctx).order(sources)
}

/// Play's source lists, fetched ahead (`prefetch_sources`) or by Play itself, kept for a while:
/// Play joins a fetch already under way instead of asking the add-ons again. The flag says
/// whether every add-on answered; a list without the slower ones is kept only briefly.
pub(super) type Ahead = std::sync::Arc<task::OnceCell<(Vec<Source>, bool)>>;
pub(super) static AHEAD: OnceLock<Mutex<HashMap<String, (std::time::Instant, Ahead)>>> =
    OnceLock::new();
pub(super) const AHEAD_TTL: Duration = Duration::from_secs(10 * 60);
pub(super) const PARTIAL_TTL: Duration = Duration::from_secs(60);
/// So many lists are kept: the largest take two megabytes each.
const MOST_AHEAD: usize = 3;

/// Whether a list, or the asking for one, is still of use. Those that found nothing are not (an
/// add-on may have been down).
fn is_fresh(at: std::time::Instant, list: &Ahead) -> bool {
    let ttl = match list.get() {
        Some((_, false)) => PARTIAL_TTL,
        _ => AHEAD_TTL,
    };
    at.elapsed() < ttl && list.get().is_none_or(|(v, _)| !v.is_empty())
}
/// What Play was told of this video lately, and whether every add-on had answered.
fn kept_sources(kind: &str, video_id: &str) -> Option<(Vec<Source>, bool)> {
    let map = AHEAD.get()?.lock().ok()?;
    let (at, list) = map.get(&format!("{kind}/{video_id}"))?;
    list.get().filter(|_| is_fresh(*at, list)).cloned()
}
/// A film plays: of the lists only its own is kept, for as long as it may be asked for again.
pub fn keep_sources_of(kind: &str, video_id: &str) {
    if let Some(Ok(mut map)) = AHEAD.get().map(|m| m.lock()) {
        let own = format!("{kind}/{video_id}");
        map.retain(|key, (at, list)| *key == own && is_fresh(*at, list));
    }
}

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
        // Expired lists are asked again.
        map.retain(|_, (at, list)| is_fresh(*at, list));
        let key = format!("{kind}/{video_id}");
        while map.len() >= MOST_AHEAD && !map.contains_key(&key) {
            let oldest = map.iter().min_by_key(|(_, (at, _))| *at);
            let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
                break;
            };
            map.remove(&oldest);
        }
        map.entry(key)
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

/// The name of a source's release, its letters and digits alone.
fn normalized_release_stem(s: &Source) -> String {
    let stripped = video_ext_suffix().replace_all(release_name(s), "");
    stripped
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
/// Whether two sources of that name are one release: it has a year or an episode, or is as long as
/// only a release's is. "Original Audio" and "master.m3u8" are the names of many.
fn names_a_release(s: &Source, stem: &str) -> bool {
    let name = release_name(s);
    stem.len() >= 20 || release_year().is_match(name) || episode_mark().is_match(name)
}

fn similar_size(x: u64, y: u64) -> bool {
    let (lo, hi) = (x.min(y) as f64, x.max(y) as f64);
    (hi - lo) / hi <= 0.08
}

/// Opaque identity of a source for probe caching and release deduplication: hashes both URL and
/// effective request headers so distinct auth contexts never share a cached probe or resolved URL.
pub(super) fn probe_key(src: &Source) -> String {
    let mut h = crate::secrets::Sum::new();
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
    let service = |s: &Source| service_tag().find(&s.name).map(|m| m[0].to_owned());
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
    struct Kind {
        stem: String,
        size: Option<u64>,
        quality: Option<&'static str>,
        group: ReleaseGroup,
    }
    let mut kinds: Vec<Kind> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    for c in candidates {
        if !seen_keys.insert(probe_key(c)) {
            continue;
        }
        let stem = normalized_release_stem(c);
        let size = episode_size(c, pack_episodes);
        let named = names_a_release(c, &stem);
        let same = |k: &&mut Kind| {
            let sized = |a: Option<u64>| match (k.size, a) {
                (Some(x), Some(y)) if x > 0 && y > 0 => similar_size(x, y),
                // (Without a size the name has to tell.)
                _ => named,
            };
            k.stem == stem && k.quality == c.quality && (sized(size) || sized(c.size_bytes))
        };
        if !stem.is_empty() {
            if let Some(kind) = kinds.iter_mut().find(same) {
                kind.group.mirrors.push(c.clone());
                continue;
            }
        }
        kinds.push(Kind {
            stem,
            size: size.or(c.size_bytes),
            quality: c.quality,
            group: ReleaseGroup {
                mirrors: vec![c.clone()],
            },
        });
    }
    let mut groups: Vec<ReleaseGroup> = kinds.into_iter().map(|k| k.group).collect();
    for g in &mut groups {
        // What one service has is not fetched for another.
        if g.mirrors.iter().any(|m| !m.uncached) {
            g.mirrors.retain(|m| !m.uncached);
        }
    }
    groups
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

/// Whether what this source sends says how fast the line is: a small file may come from a small host,
/// which has none to give, and one in this home does not come over it.
fn measures_the_line(s: &Source) -> bool {
    const LARGE: u64 = 3_000_000_000;
    let place = |link: &str| {
        veylo_base::url::Url::parse(link)
            .ok()
            .map(|u| veylo_http::place_of(&u))
    };
    let far = match place(s.opens_at()) {
        // (In a test every server is here.)
        Some(veylo_http::Place::Here) => cfg!(test),
        Some(place) => place == veylo_http::Place::Public,
        None => false,
    };
    far && s.size_bytes.is_some_and(|b| b >= LARGE)
}

/// The line is measured once a press of Play, when nothing has in the last minutes and it matters.
fn line_check() -> std::sync::Arc<LineCheck> {
    LineCheck::new(max_bitrate_mbps().is_none() && measured_mbps().is_none())
}

/// Wave-probing source picker with in-wave mirror failover, live CDN bandwidth measurement,
/// MP4 tail-moov parsing, duration sanity checks, and unified post-probe ranking.
pub async fn pick_source_with(candidates: Vec<Source>, ctx: &AutoplayContext) -> Pick {
    let mut wish = Wish::of(ctx);
    let started = std::time::Instant::now();
    let mut groups = group_releases(&candidates, ctx.pack_episodes);
    let mut to_fetch = 0;
    groups.retain(|g| {
        to_fetch += usize::from(g.mirrors[0].uncached);
        !g.mirrors[0].uncached || to_fetch <= MOST_FETCHED
    });
    // Links that answered, well or badly: every other one is still worth a try later.
    let mut settled: HashSet<String> = HashSet::new();
    let mut working: Vec<VerifiedSource> = Vec::new();
    let mut debrid = None;
    let mut cursor = 0usize;
    let mut probed_groups = 0usize;
    let mut stats = ProbeStats::default();
    let line = ctx.line.clone().unwrap_or_else(line_check);
    // Those in your language come first, however many they are. When none of them is ready another
    // one is better than nothing.
    let others = best_of_other_languages(&groups, wish.lang, ctx.original_language.as_deref());
    let any = !others.is_empty();
    let mut aside = std::pin::pin!(async {
        task::sleep(PROBE_ASIDE_AFTER).await;
        // (A little earlier than the last of the others, not to be missed at the end.)
        let cap = started + PROBE_EMPTY_BUDGET - Duration::from_millis(200);
        let (width, line) = (others.len(), line.clone());
        let cap = Some(task::Instant::from_std(cap));
        probe_wave(others, width, ctx, cap, line, None, |_, _| true).await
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
            Some(task::Instant::from_std(
                (started + PROBE_BUDGET).min(std::time::Instant::now() + PROBE_GRACE_HIGH),
            ))
        } else {
            Some(task::Instant::from_std(started + PROBE_EMPTY_BUDGET))
        };
        let mut round = std::pin::pin!(probe_wave(
            groups[cursor..end].to_vec(),
            take,
            ctx,
            cap,
            line.clone(),
            in_hand,
            |_, _| true,
        ));
        let wave = loop {
            task::first_of! {
                wave = &mut round => break wave,
                found = &mut aside, if any && found_aside.is_none() => found_aside = Some(found),
            }
        };
        cursor += wave.started;
        probed_groups += wave.started;
        settled.extend(wave.settled);
        stats.add(wave.stats);
        debrid = worst_of(debrid, wave.debrid);
        working.extend(wave.working);
        // Everything that answered was known already, and nothing measured the line: the file that
        // asks most of it does.
        if line.is_wanted() {
            let may = working.iter().filter(|w| measures_the_line(&w.source));
            let heaviest = may.max_by_key(|w| w.source.size_bytes);
            if let Some(src) = heaviest.map(|w| w.source.clone()) {
                let read = file_header(src, None, None, Vec::new(), Some(line.clone()));
                let _ = task::timeout(AUDIO_TIMEOUT, read).await;
            }
        }
        // Now that the line is known, the groups nobody checked yet are put in order again: what
        // fits it goes before what does not.
        let budget = BandwidthBudget::current();
        if budget != wish.budget {
            wish.budget = budget;
            groups[cursor..].sort_by_cached_key(|g| wish.key(&g.mirrors[0]));
        }
        if working.is_empty() {
            if started.elapsed() >= PROBE_EMPTY_BUDGET {
                break;
            }
            continue;
        }
        let best_key = working.iter().map(|w| wish.key_of_checked(w)).min();
        let best_key = best_key.expect("non-empty");
        in_hand = Some(best_key);
        // Another round is only for the groups that can optimistically beat our best working file
        // (and, early on, for remux rivals still wanted): they come first now.
        let rivals = Some(PROBE_GRACE_HIGH)
            .filter(|early| started.elapsed() < *early)
            .and_then(|_| wish.rivals(&working));
        let may_win = |g: &ReleaseGroup| {
            let c = &g.mirrors[0];
            wish.hope(c) < best_key || wish.is_rival(c, rivals)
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
        found_aside = task::timeout(left, &mut aside).await.ok();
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
        // What nobody asked yet first, then the links that never answered, and last what its service
        // would have to fetch.
        let (asked, unasked) = groups.split_at(cursor);
        let grouped = unasked.iter().chain(asked).flat_map(|g| &g.mirrors);
        let left = grouped.filter(|c| !settled.contains(&probe_key(c)));
        let mut rest: Vec<Source> = left.cloned().collect();
        let known: HashSet<String> = groups
            .iter()
            .flat_map(|g| &g.mirrors)
            .map(probe_key)
            .collect();
        rest.extend(
            candidates
                .into_iter()
                .filter(|c| !known.contains(&probe_key(c))),
        );
        rest.sort_by_key(|c| c.uncached);
        return Pick {
            best: None,
            rest,
            debrid,
            ..Default::default()
        };
    }
    let lang = wish.lang;
    let ranked = Wish::of(ctx).rank(working);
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
        None => ranked[0].source.label.speaks(l),
    });
    let mut ranked = ranked.into_iter();
    let best = ranked.next().map(|w| w.source);
    // The files that work, then everything not known to fail; your language before the others, what
    // names nothing after all that does, and last what nothing here decodes or nobody has.
    let place = |tier: u8, s: Source| ((is_undecodable(&s), s.unnamed, s.uncached, tier), s);
    let mut rest: Vec<((bool, bool, bool, u8), Source)> = ranked
        .map(|w| {
            let tier = lang_tier(lang, w.audio, w.has_original_lang, &w.source.label);
            place(tier, w.source)
        })
        .collect();
    // (One that says nothing of its language is no better than one that was found to work with the
    // film's own: only a label with yours goes before that.)
    rest.extend(
        candidates
            .into_iter()
            .filter(|c| !settled.contains(&probe_key(c)))
            .map(|c| match lang_tier(lang, None, false, &c.label) {
                1 => place(2, c),
                tier => place(tier, c),
            }),
    );
    rest.sort_by_key(|(place, _)| *place);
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
    lang: Option<&'static crate::addons::Language>,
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
        _ => original.is_some_and(|o| g.mirrors[0].label.speaks(o)),
    };
    let rest = groups.iter().skip(PROBE_FIRST);
    rest.filter(may_do).take(2).cloned().collect()
}

/// What a file's tracks say about the Audio-language setting: (it has that language, its main
/// track is in it); None when unread or unclear.
pub(super) type AudioVerdict = Option<(bool, bool)>;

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
    let wish = Wish::in_test(Some("english"), None, BandwidthBudget::unlimited());
    let ranked = wish.rank(items).into_iter();
    ranked.map(|w| (w.audio, w.source)).collect()
}

/// A remux's picture class (resolution, HDR, Dolby Vision only, upscaled): remuxes of one class
/// carry the same picture. None for encodes, whose size is their bitrate.
pub(super) type RemuxClass = (Option<&'static str>, bool, bool, bool);
pub(super) fn remux_class(s: &Source) -> Option<RemuxClass> {
    let hdr = verified_hdr_tier(s);
    let tags = s.label.tags();
    (tags.source_tier == Some(4)).then_some((s.quality, hdr >= 2, hdr == 1, tags.upscaled))
}

/// Working remuxes of the best one's class wanted before probing stops, so their audio can decide.
pub(super) const REMUX_RIVALS: usize = 3;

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

/// What a service answered in the film's place (`ProbeOutcome::debrid`): it is still fetching it, or
/// a clip whose picture alone says why. The first may be there a moment later, and so may the other.
const FETCHING: &str = "downloading";
const NOTICE: &str = "clip";
fn may_come_soon(answer: &str) -> bool {
    matches!(answer, FETCHING | NOTICE)
}
/// Of what several services said, what the viewer is to be told: that one of them is at it, else why
/// one refused, else that there was no more than a notice.
fn worst_of(a: Option<String>, b: Option<String>) -> Option<String> {
    let rank = |said: &Option<String>| match said.as_deref() {
        Some(FETCHING) => 4,
        Some("failed") => 3,
        Some(NOTICE) => 2,
        Some(_) => 1,
        None => 0,
    };
    if rank(&b) > rank(&a) {
        b
    } else {
        a
    }
}

/// Checks by link, for a while: working links stay cached for 5 min; hard failures (404/410,
/// non-video files, a debrid service's refusal) stay cached for 45 s so waves never re-hit dead
/// clips; a file being fetched is worth asking for again after `FETCHING_PAUSE`; transient
/// timeouts and 429s stay retryable.
pub(super) type Probed = std::sync::Arc<task::OnceCell<ProbeOutcome>>;
pub(super) static PROBED: OnceLock<Mutex<HashMap<String, (std::time::Instant, Probed)>>> =
    OnceLock::new();
pub(super) const PROBED_TTL: Duration = Duration::from_secs(5 * 60);
pub(super) const NEG_PROBED_TTL: Duration = Duration::from_secs(45);
/// Checks under way at once for one add-on's links (bounded to prevent debrid 429 storms).
pub(super) const PROBES_PER_ADDON: usize = 6;
/// The pause before checking a link again that answered "too many requests".
pub(super) const RETRY_AFTER_429: Duration = Duration::from_millis(600);
pub(super) static PROBE_GATES: OnceLock<Mutex<HashMap<String, std::sync::Arc<task::Semaphore>>>> =
    OnceLock::new();

/// Dedicated client for container header reads: never follows redirects automatically so
/// origin-scoped auth headers cannot leak across origins and HTTPS cannot downgrade to HTTP.
fn header_http() -> &'static veylo_http::Client {
    static CLIENT: OnceLock<veylo_http::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // Autoplay reads many headers from a few CDN hosts: keep warm connections to each, and
        // let idle ones go before a CDN closes them under us.
        Client::builder()
            .redirects(Redirects::None)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .in_common()
            .build()
    })
}

/// The relay's check of a link, whose answer is how its file begins: audio tracks, picture, video
/// codec; where that does not say it, or the line is to be measured, more of the file is read.
pub(super) async fn probe_one(
    src: Source,
    line: Option<std::sync::Arc<LineCheck>>,
) -> Option<ProbeOutcome> {
    let key = probe_key(&src);
    let cell = {
        let mut map = PROBED.get_or_init(Default::default).lock().ok()?;
        map.retain(|_, (at, cell)| {
            let ttl = match cell.get() {
                Some(o) if o.debrid.as_deref().is_some_and(may_come_soon) => FETCHING_PAUSE,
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
                    .or_insert_with(|| std::sync::Arc::new(task::Semaphore::new(PROBES_PER_ADDON)))
                    .clone()
            };
            let headers = Value::Object(
                src.headers
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect(),
            );
            // (Timed, and so on the runtime that nothing else keeps busy.)
            let check = || {
                let (url, headers) = (src.url.clone(), headers.clone());
                let asked = async move { backend().proxy.probe(&url, &headers).await };
                task::timeout(PROBE_TIMEOUT, on_relay(asked))
            };
            let mut checked = {
                let turn = gate.clone().acquire_owned().await;
                let mut asked = std::pin::pin!(check());
                let answer = match task::timeout(PROBE_PATIENCE, &mut asked).await {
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
            if checked.verdict["status"] == 429 {
                // Release semaphore during backoff and honour Retry-After (clamped 500..=3000 ms) with jitter.
                let base_ms = checked.verdict["retry_after_ms"]
                    .as_u64()
                    .map(|ms| ms.clamp(500, 3000))
                    .unwrap_or(RETRY_AFTER_429.as_millis() as u64);
                let jitter = rand_u64() % 250;
                task::sleep(Duration::from_millis(base_ms + jitter)).await;
                let _turn = gate.clone().acquire_owned().await;
                checked = check()
                    .await
                    .map_err(|_| None)?
                    .map_err(|_| None)?
                    .map_err(|_| None)?;
            }
            let (probe, head) = (checked.verdict, checked.head);
            let status = probe["status"].as_u64().unwrap_or(0);
            let playlist = probe["playlist"] == true;
            // (A playlist's own few hundred bytes are no film's.)
            let bytes = probe["bytes"].as_u64().filter(|_| !playlist);
            let stand_in = is_stand_in(&src, bytes);
            let ok = probe["ok"] == true && !stand_in;
            let debrid = probe["debrid_status"]
                .as_str()
                .or(stand_in.then_some(NOTICE));
            let debrid = debrid.map(str::to_owned);
            let probe_resolved = probe["resolved_url"].as_str().map(str::to_owned);
            // Header reads hit the CDN, not the add-on: run outside the per-addon semaphore gate.
            let mut header_timed_out = false;
            let (tracks, picture, video_codec, header_resolved) = if ok && !playlist {
                match task::timeout(
                    AUDIO_TIMEOUT,
                    file_header(src, probe_resolved.clone(), bytes, head, line),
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

/// The source's headers for a request to `target`: all of them at the origin the add-on named,
/// only those without credentials elsewhere (never leak to redirected CDNs).
fn headers_for<'a>(src: &'a Source, target: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let all = same_origin(&src.url, target);
    src.headers
        .iter()
        .filter(move |(k, _)| !is_request_header(k) && (all || is_public_header(k)))
        .map(|(k, v)| (k.as_str(), v.as_str()))
}

fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (
        veylo_base::url::Url::parse(a),
        veylo_base::url::Url::parse(b),
    ) else {
        return false;
    };
    ua.scheme() == ub.scheme()
        && ua.host_str() == ub.host_str()
        && ua.port_or_known_default() == ub.port_or_known_default()
}

/// Read container header (MKV/MP4 head, plus fast MP4 tail-moov fallback for non-fast-start files),
/// going on with the same answer for a moment where the `line` is to be measured and this one
/// answers first. `head`: what is there of it already.
pub(super) async fn file_header(
    src: Source,
    probe_resolved: Option<String>,
    total_bytes: Option<u64>,
    head: Vec<u8>,
    line: Option<std::sync::Arc<LineCheck>>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<&'static str>,
    Option<String>,
) {
    let (tracks, pic, codec, resolved, _) =
        file_header_with_client_full(header_http(), src, probe_resolved, total_bytes, head, line)
            .await;
    (tracks, pic, codec, resolved)
}

#[cfg(test)]
pub(super) async fn file_header_with_client(
    http: &veylo_http::Client,
    src: Source,
    probe_resolved: Option<String>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<String>,
) {
    let (tracks, pic, _, resolved, _) =
        file_header_with_client_full(http, src, probe_resolved, None, Vec::new(), None).await;
    (tracks, pic, resolved)
}

/// What the beginning of a film's file says of it.
type Header = (
    Vec<crate::tracks::AudioTrack>,
    Option<crate::tracks::Picture>,
    Option<&'static str>,
);
/// Whether more of the beginning would say more.
enum Looked {
    /// It is all there.
    Parsed(Header),
    /// What is missing stands somewhere else.
    Elsewhere,
    More,
}
fn look_at(head: &[u8]) -> Looked {
    if let Some(tracks) = crate::tracks::audio_tracks(head) {
        let picture = crate::tracks::picture(head);
        return Looked::Parsed((tracks, picture, crate::tracks::video_codec(head)));
    }
    // Non-fast-start MP4 (`ftyp` + `mdat` with no `moov` in head) or MKV with SeekHead
    // pointing Tracks past HEAD_BYTES: don't waste bandwidth reading 1 MiB of video data!
    // A long film's MP4 index doesn't fit in the head either: it is walked.
    let beyond = |at: u64| at > crate::tracks::HEAD_BYTES as u64;
    let index = || crate::tracks::mp4_index(head);
    let tracks = || crate::tracks::matroska_seek_offsets(head).and_then(|(tracks, _)| tracks);
    if crate::tracks::mp4_moov_at_end(head)
        || index().is_some_and(|(at, size)| beyond(at.saturating_add(size)))
        || tracks().is_some_and(|at| beyond(at.saturating_add(1)))
    {
        return Looked::Elsewhere;
    }
    Looked::More
}

pub(super) async fn file_header_with_client_full(
    http: &veylo_http::Client,
    src: Source,
    probe_resolved: Option<String>,
    total_bytes: Option<u64>,
    mut head: Vec<u8>,
    line: Option<std::sync::Arc<LineCheck>>,
) -> (
    Option<Vec<crate::tracks::AudioTrack>>,
    Option<crate::tracks::Picture>,
    Option<&'static str>,
    Option<String>,
    Option<(u64, Duration)>,
) {
    let mut looked = match head.is_empty() {
        true => Looked::More,
        false => look_at(&head),
    };
    let (mut resolved, mut speed_sample) = (probe_resolved, None);
    // Whoever is here first measures the line, and alone: what the others would ask for meanwhile
    // comes over it as well.
    let measuring = line.as_ref().and_then(|l| l.begin());
    if measuring.is_some() || matches!(looked, Looked::More) {
        let target = resolved.clone().unwrap_or_else(|| src.url.clone());
        let range_end = if measuring.is_some() {
            SPEED_BURST_BYTES - 1
        } else {
            crate::tracks::HEAD_BYTES - 1
        };
        let mut req = http
            .get(&target)
            .header("range", format!("bytes={}-{range_end}", head.len()));
        for (k, v) in headers_for(&src, &target) {
            req = req.header(k, v);
        }
        let answer = req.send().await.ok();
        let answer = answer.filter(|a| a.status() == veylo_http::StatusCode::PARTIAL_CONTENT);
        match answer {
            Some(mut response) => {
                resolved = Some(response.url().to_string())
                    .filter(|u| *u != src.url)
                    .or(resolved);
                let read_started = std::time::Instant::now();
                let mut burst = Burst::default();
                let mut next_look = (head.len() * 2).max(16 * 1024);
                while matches!(looked, Looked::More) && head.len() < crate::tracks::HEAD_BYTES {
                    let Ok(Some(chunk)) = response.chunk().await else {
                        break;
                    };
                    burst.add(read_started.elapsed(), chunk.len() as u64);
                    let take = chunk.len().min(crate::tracks::HEAD_BYTES - head.len());
                    head.extend_from_slice(&chunk[..take]);
                    if head.len() >= next_look {
                        looked = look_at(&head);
                        next_look = (next_look * 2).min(crate::tracks::HEAD_BYTES);
                    }
                }

                // The same answer is read on until it says how fast the line is, or a little longer
                // than that usually takes: over a long way a connection needs its time to get up to
                // it.
                while measuring.is_some() && burst.bytes() < SPEED_BURST_BYTES as u64 {
                    let so_far = read_started.elapsed();
                    let known = so_far >= SPEED_BURST_TIME && burst.line(so_far).is_some();
                    let left = SPEED_BURST_MAX_TIME.checked_sub(so_far);
                    let Some(left) = left.filter(|_| !known) else {
                        break;
                    };
                    // (Between two rounds nothing comes.)
                    let wait = left.min(Duration::from_millis(60));
                    match task::timeout(wait, response.chunk()).await {
                        Ok(Ok(Some(chunk))) => {
                            burst.add(read_started.elapsed(), chunk.len() as u64);
                        }
                        Ok(_) => break,
                        Err(_) => {}
                    }
                }
                speed_sample = burst
                    .line(read_started.elapsed())
                    .filter(|_| measuring.is_some());
                drop(response);
                // Known from here on: what is still to be read of this file takes a while.
                if let Some((bytes, elapsed)) = speed_sample {
                    backend().proxy.record_bandwidth_sample(bytes, elapsed);
                    if let Some(line) = &line {
                        line.done();
                    }
                }
            }
            None if head.is_empty() => return (None, None, None, resolved, None),
            None => {}
        }
    }

    if let Looked::Parsed((tracks, pic, codec)) = looked {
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
            if let Ok(Ok(mut resp)) = task::timeout(Duration::from_millis(600), sreq.send()).await {
                if resp.status() == veylo_http::StatusCode::PARTIAL_CONTENT {
                    let mut slice = Vec::with_capacity(32768);
                    let deadline = std::time::Instant::now() + Duration::from_millis(600);
                    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now())
                    {
                        match task::timeout(rem, resp.chunk()).await {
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
        if let Ok(Ok(mut resp)) = task::timeout(Duration::from_millis(600), treq.send()).await {
            let expected_len = if resp.status() == veylo_http::StatusCode::PARTIAL_CONTENT {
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
                    match task::timeout(rem, resp.chunk()).await {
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
        if let Some((moov, whole)) = walk_mp4_index(http, &src, target, &head, index).await {
            let mut tracks = crate::tracks::audio_tracks(&moov);
            if let Some(tracks) = tracks.as_mut().filter(|_| !whole) {
                // (Another language may be in what was not read.)
                tracks.push(crate::tracks::AudioTrack {
                    lang: String::new(),
                    name: String::new(),
                    commentary: false,
                });
            }
            return (
                tracks,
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
/// tracks, and whether those are all. None when nothing can be read.
async fn walk_mp4_index(
    http: &veylo_http::Client,
    src: &Source,
    target: &str,
    head: &[u8],
    at: u64,
) -> Option<(Vec<u8>, bool)> {
    /// A track's own description comes first and is a few KB.
    const PART: u64 = 16 * 1024;
    /// Subtitles have small tables, and a film may have forty of them: once there, many are read at
    /// a time.
    const SMALL_TRACK: u64 = 96 * 1024;
    const MANY_TRACKS: u64 = 256 * 1024;
    /// Requests for one index: the picture's, one for each audio track, and the subtitles'.
    const MOST_READS: usize = 14;
    let mut reads = 0;
    // The bytes at hand and where they start.
    let mut window = (0u64, head.to_vec());
    let mut out = crate::tracks::IndexParts::default();
    let mut at = at;
    let mut end = at + 8;
    let mut len = PART;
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
            let bytes = match reads <= MOST_READS {
                true => read_range(http, src, target, at, len).await,
                false => None,
            };
            let Some(bytes) = bytes else {
                return out.has_tracks().then(|| (out.finish(), false));
            };
            window = (at, bytes);
            part = from(&window)?;
        }
        let step = out.take(&part, PART as usize)?;
        if let Some(index_end) = step.index_size {
            end = at.checked_add(index_end)?;
        }
        let small = (PART / 8..SMALL_TRACK).contains(&step.skip);
        len = if small { MANY_TRACKS } else { PART };
        at = at.checked_add(step.skip)?;
    }
    Some((out.finish(), true))
}

/// `len` bytes of a file from `start` (fewer at its end); None when the server does not send them.
async fn read_range(
    http: &veylo_http::Client,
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
    if response.status() != veylo_http::StatusCode::PARTIAL_CONTENT || !starts_there {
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

/// Whether a file that goes by a name two series have is about as long as an episode of the one asked
/// for: "Avatar - La leggenda di Aang" is a cartoon of 23 minutes and a series of an hour.
fn is_the_right_namesake(pic: Option<&crate::tracks::Picture>, expected: Option<f64>) -> bool {
    let known = pic
        .and_then(|p| p.seconds)
        .zip(expected.filter(|e| *e >= 600.0));
    known.is_none_or(|(got, want)| (want * 0.6..=want * 1.7).contains(&got))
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
pub(super) async fn probe_wave(
    wave: Vec<ReleaseGroup>,
    width: usize,
    ctx: &AutoplayContext,
    cap: Option<task::Instant>,
    line: std::sync::Arc<LineCheck>,
    in_hand: Option<UnifiedKey>,
    wanted_film: fn(&VerifiedSource, Option<f64>) -> bool,
) -> Wave {
    let mut wish = Wish::of(ctx);
    let (lang, expected_seconds) = (wish.lang, ctx.expected_seconds);
    let is_episode = ctx.episode_code.is_some() || ctx.pack_episodes.is_some();
    let orig_key = ctx.original_language.clone();
    on_source_runtime(async move {
        let mut jobs = task::JoinSet::new();
        let settled = std::sync::Arc::new(Mutex::new(HashSet::<String>::new()));
        let start = |jobs: &mut task::JoinSet<_>, i: usize, again: bool| {
            let settled = settled.clone();
            let mut mirrors = wave[i].mirrors.clone();
            let orig_key = orig_key.clone();
            let line = line.clone();
            jobs.spawn(async move {
                if again {
                    task::sleep(FETCHING_PAUSE).await;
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
                    let asked = std::time::Instant::now();
                    let line = measures_the_line(&mirror).then(|| line.clone());
                    let outcome = probe_one(mirror.clone(), line).await;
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
                            if result.debrid.as_deref().is_some_and(may_come_soon) {
                                fetching.push(mirror);
                            }
                            // (That one of them is fetching it stands, whatever a copy says.)
                            last_status = worst_of(last_status, result.debrid);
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
                    let pic = result.picture.as_ref();
                    let another = mirror.namesake && !is_the_right_namesake(pic, expected_seconds);
                    let short = |p| !duration_plausible(p, expected_seconds, is_episode);
                    if another || pic.is_some_and(short) {
                        st.short_clip += 1;
                        continue;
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
                    // (The link stays with it: an address expires, and it leads to the next.)
                    (src.address, src.uncached) = (result.resolved, false);
                    if let Some(bytes) = result.bytes.filter(|b| *b > 0) {
                        src.size_bytes = Some(bytes);
                        src.size = Some(binary_size(bytes as f64));
                        src.declared_size = true;
                        src.labelled_bytes = None;
                        (src.pack, src.spread) = (false, None);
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
        let mut widen_at = task::Instant::now() + PROBE_PATIENCE;
        let mut working: Vec<VerifiedSource> = Vec::new();
        let mut debrid = None;
        let mut wave_stats = ProbeStats::default();
        let mut deadline: Option<task::Instant> = cap;
        let mut first_working_at: Option<task::Instant> = None;
        let started = std::time::Instant::now();
        let trace = std::env::var_os("VEYLO_PROBE_TRACE").is_some();
        while !pending.is_empty() {
            let waiting_groups = working.is_empty() && next_group < wave.len();
            let widen = waiting_groups.then_some(widen_at);
            let until = deadline.into_iter().chain(widen).min();
            let next = match until {
                Some(at) => match task::timeout_at(at, jobs.join_next()).await {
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
            // (A notice that says nothing may be anything: once more is enough.)
            let asks = match status.as_deref() {
                Some(FETCHING) => FETCHING_ASKS,
                Some(NOTICE) => 1,
                _ => 0,
            };
            let fetching = i < FETCHING_FIRST && asked_again[i] < asks;
            if let Some(verified) = found.filter(|f| wanted_film(f, expected_seconds)) {
                working.push(verified);
            } else {
                debrid = worst_of(debrid, status.or(hit_429.then(|| "busy".into())));
            }
            if working.is_empty() && next_group < wave.len() {
                start(&mut jobs, next_group, false);
                pending.insert(next_group);
                next_group += 1;
            }
            wish.budget = BandwidthBudget::current();
            let keys = working.iter().map(|w| wish.key_of_checked(w));
            let Some(best_key) = keys.chain(in_hand).min() else {
                if fetching {
                    asked_again[i] += 1;
                    start(&mut jobs, i, true);
                    pending.insert(i);
                }
                continue;
            };
            let rivals = wish.rivals(&working);
            // Whether a group can optimistically beat our best verified source, and if so whether
            // by a strictly higher tier (better language, decodable, better budget fit, or better
            // HDR/resolution class).
            let could_beat = |g: usize| {
                let rep = &wave[g].mirrors[0];
                let hope = wish.hope(rep);
                if hope >= best_key && !wish.is_rival(rep, rivals) {
                    return None;
                }
                let higher = first(&hope) < first(&best_key);
                Some(higher || hope < best_key && hope.8.is_a_step_above(&best_key.8))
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
            let now = task::Instant::now();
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
        let until = task::Instant::now() + SPEED_BURST_MAX_TIME;
        while line.is_under_way() && !working.is_empty() {
            match task::timeout_at(until, jobs.join_next()).await {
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
/// `Pick::debrid` when all there is are addresses in the viewer's home that somebody else named.
pub(super) const AT_HOME: &str = "in-your-home";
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
        Some(NOTICE) => tr!("The service sent a notice instead of the film. Check your account with it, or choose another source."),
        Some(AT_HOME) => tr!("The only sources are in your home network. Use \"Choose a source\" on its page."),
        Some("busy") => tr!("Your sources are refusing requests for a moment (too many at once). Try again in a minute."),
        Some(BELOW_1080P) => tr!("No source is 1080p or better, so Play didn't choose one. Use \"Choose a source\" on its page."),
        Some(NO_MATCHING_TITLE) => tr!("No source matched this title, so Play didn't start the wrong one. Use \"Choose a source\" on its page."),
        _ => tr!("No source responded. Try again or choose another source."),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::super::decodes::tests::with_decode_caps;
    use veylo_player::decoders::MaxPicture;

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
        let wish = Wish::in_test(None, Some(7200.0), BandwidthBudget::unlimited());
        wish.rank(items).into_iter().map(|w| w.source).collect()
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
        // AV1 only in software: hardware HEVC wins within the class, even when smaller...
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
                vp9: sized,
                av1: sized,
                older: sized,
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
            vp9: every_sw,
            av1: every_sw,
            older: every_sw,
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
        // Hi10P H.264: hardly any chip takes it; our own decoder does.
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
        for kind in ["Hi422P", "Hi444PP", "Hi444P"] {
            let more = named(&format!("Film 2025 1080p BD {kind} x264 💾 6 GB"));
            assert_eq!(
                decode_path(&more, Some(&caps)),
                DecodePath::Software,
                "{kind}"
            );
        }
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

    /// A picture in HDR weighs twice where the screen shows it, and nowhere more than that.
    #[test]
    fn hdr_wins_within_reason_and_only_where_it_is_seen() {
        let of = |shows: Shows, a: &str, b: &str| {
            let wish = Wish {
                shows,
                ..Wish::in_test(Some("english"), None, BandwidthBudget::unlimited())
            };
            wish.key(&named(a)) < wish.key(&named(b))
        };
        let hdr = Shows::here();
        let none = Shows::default();
        let vision = Shows {
            dolby_vision: true,
            ..hdr
        };
        // Made up from an ordinary disc: a real list for an anime.
        let thin = "[Salieri] Attack On Titan S1 - 01 (1080p) (HDR) [Dual Audio] 💾 1.5 GB";
        let disc = "Shingeki no Kyojin - E01 [BD 1080p Hybrid REMUX] 💾 8.3 GB";
        assert!(of(hdr, disc, thin) && of(none, disc, thin));
        let (web, larger) = (
            "Film 2025 2160p WEB-DL HDR10 HEVC 💾 16 GB",
            "Film 2025 2160p WEB-DL HEVC 💾 30 GB",
        );
        assert!(of(hdr, web, larger) && of(none, larger, web));
        // Never before a finer picture.
        let small = "Film 2025 1080p WEB-DL HDR10 HEVC 💾 14 GB";
        assert!(of(hdr, "Film 2025 2160p WEB-DL HEVC 💾 9 GB", small));
        // Dolby Vision alone becomes HDR10 on the way: a little less than one that is.
        let dv = "Film 2025 2160p WEB-DL DV HEVC 💾 16 GB";
        assert!(of(hdr, dv, larger) && of(vision, dv, larger));
        assert!(of(hdr, web, dv));
        assert!(of(hdr, dv, "Film.2025.1080p.BluRay.x264 💾 12 GB"));
        // But not in AV1, where nobody turns its colours.
        let av1 = "Film 2025 2160p WEB-DL DV AV1 💾 30 GB";
        assert!(of(hdr, "Film 2025 1080p WEB-DL HEVC 💾 4 GB", av1));
        assert!(of(vision, av1, "Film 2025 1080p WEB-DL HEVC 💾 4 GB"));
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
                ten_bit: None,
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
        let works = |s: &Source| VerifiedSource {
            source: s.clone(),
            audio: Some((true, true)),
            has_original_lang: true,
        };
        let wish = Wish::in_test(Some("english"), Some(7200.0), BandwidthBudget::unlimited());
        let rivals = wish.rivals(&[works(&r1), works(&r2)]);
        assert!(rivals.is_some() && wish.is_rival(&r3, rivals));
        assert!(wish.rivals(&[works(&r1), works(&r2), works(&r3)]).is_none());
        // One in another language, or too heavy for the line, can not win: nobody waits for it.
        let german = mk(
            "Addon B",
            "Film 2025 2160p HDR REMUX GERMAN 💾 58 GB",
            "https://x.invalid/r4",
        );
        assert!(!wish.is_rival(&german, rivals));
        let slow = Wish {
            budget: BandwidthBudget::from_settings(Some(66), None),
            ..wish
        };
        let light = mk(
            "Addon B",
            "Film 2025 2160p HDR REMUX 💾 50 GB",
            "https://x.invalid/r5",
        );
        let rivals = slow.rivals(&[works(&light)]);
        assert!(slow.is_rival(&r3, rivals) && !slow.is_rival(&r1, rivals));
    }

    #[test]
    fn file_header_reads_chunked_206_and_never_leaks_headers_cross_origin() {
        let clip = include_bytes!("../../assets/selftest.mp4");
        let rt = task::Runtime::alone();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen_headers = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
            let seen_srv = seen_headers.clone();
            let server = std::thread::spawn(move || {
                for _ in 0..2 {
                    let (mut sock, _) = listener.accept().unwrap();
                    let mut req_buf = [0u8; 2048];
                    let n = sock.read(&mut req_buf).unwrap_or(0);
                    seen_srv.lock().unwrap().push(String::from_utf8_lossy(&req_buf[..n]).to_lowercase());
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        clip.len() - 1, clip.len(), clip.len()
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    let _ = sock.write_all(clip);
                }
            });
            let client = Client::builder().build();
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

            server.join().unwrap();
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

        let ranked = Wish::in_test(Some("english"), Some(6600.0), BandwidthBudget::unlimited())
            .rank(vec![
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
            ]);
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
        let eng =
            Wish::in_test(Some("english"), Some(6600.0), BandwidthBudget::unlimited()).rank(vec![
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
            ]);
        assert_eq!(eng[0].source.url, yts_4k.url);

        // Italian user: MIRCrew (verified Italian) beats Amen (French+English only) and untagged YTS.
        let ita =
            Wish::in_test(Some("italian"), Some(6600.0), BandwidthBudget::unlimited()).rank(vec![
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
            ]);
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

        // Fast 150 Mbps fiber (Auto): 60 Mbps 4K Remux fits and wins.
        let fast = Wish::in_test(
            Some("english"),
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(150.0)),
        )
        .rank(all());
        assert_eq!(fast[0].source.url, remux.url);

        // 30 Mbps tablet Wi-Fi (Auto -> ~17.6 Mbps encode / ~15.5 Mbps remux safe cap): 13 Mbps 4K HDR10+ wins!
        let wifi = Wish::in_test(
            Some("english"),
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(30.0)),
        )
        .rank(all());
        assert_eq!(wifi[0].source.url, web4k.url);

        // Slow 5 Mbps hotel Wi-Fi (Auto -> 4.0 Mbps floor; only 4 Mbps 1080p fits, or if all over, smallest wins).
        let slow = Wish::in_test(
            Some("english"),
            Some(7200.0),
            BandwidthBudget::from_settings(None, Some(5.0)),
        )
        .rank(all());
        assert_eq!(slow[0].source.url, web1080.url);

        // Manual Unlimited (Some(0)): Remux wins even on 15 Mbps measured speed.
        let unlim = Wish::in_test(
            Some("english"),
            Some(7200.0),
            BandwidthBudget::from_settings(Some(0), Some(15.0)),
        )
        .rank(all());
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
        let ranked = Wish::in_test(Some("english"), Some(7920.0), BandwidthBudget::unlimited())
            .rank(vec![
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
            ]);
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
            ten_bit: None,
        };
        let feature_pic = Picture {
            width: 3840,
            height: 2160,
            transfer: Transfer::Pq,
            dolby_vision: None,
            seconds: Some(6200.0),
            ten_bit: None,
        };
        assert!(!duration_plausible(&trailer_pic, Some(6600.0), false));
        let advert = Picture {
            seconds: Some(30.0),
            ..trailer_pic
        };
        assert!(!duration_plausible(&advert, None, false));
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
        let budget = BandwidthBudget::from_settings(Some(15), None);
        let big_ita = mk("Film.2025.2160p.REMUX.ITA.mkv", 70_000_000_000);
        let small_eng = mk("Film.2025.1080p.WEB-DL.ENG.mkv", 3_000_000_000);
        let key = |s: &Source| Wish::in_test(Some("italian"), Some(7200.0), budget).key(s);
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
        assert!(is_extra_clip_for(&bts, &["Show".into()], &[]));
        assert!(!is_extra_clip_for(
            &bts,
            &["Show".into()],
            &["Behind the Scenes".into()]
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
        let all: veylo_base::json::Map<String, Value> =
            veylo_base::json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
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
                    picture_class(src, ranked, None),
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
    use std::net::TcpListener;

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
                    let mut body = mkv(parts[2]);
                    if request.contains("bytes=0-32767\r") {
                        body.truncate(32768);
                    }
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
        task::Runtime::alone().block_on(work)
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
        // (It takes a moment: by then the other one has failed, however busy the computer is.)
        list.push(film(
            port,
            "/300/eng/b.mkv",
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
            probe_wave(groups, 2, &ctx, None, line, None, |_, _| true).await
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
        let italian = crate::addons::language("italian").unwrap();
        assert!(!list[0].label.speaks_only_others(italian));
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
            let (sources, _keep) = channel::unbounded();
            let settled = std::sync::Arc::new(task::Notify::new());
            settled.notify_one();
            let (took, found) = ask("probe-top", "one", Some(Early { sources, settled })).await;
            assert_eq!(found, 1);
            assert!(took < Duration::from_secs(5), "{took:?}");
            // One that always takes four seconds is not waited for at all once there is such a file,
            // and without one as before.
            let slow = addon("probe-late", Duration::from_secs(4));
            install(&addon("probe-late", Duration::ZERO)).await;
            install(&slow).await;
            (0..3).for_each(|_| pace::took(&slow, Duration::from_secs(4)));
            let (sources, _keep) = channel::unbounded();
            let settled = std::sync::Arc::new(task::Notify::new());
            settled.notify_one();
            let (took, found) = ask("probe-late", "one", Some(Early { sources, settled })).await;
            assert_eq!(found, 1);
            assert!(took < Duration::from_secs(2), "{took:?}");
            let (took, found) = ask("probe-late", "two", None).await;
            assert_eq!(found, 2);
            assert!(took >= Duration::from_secs(4), "{took:?}");
            // And one that never comes in six is not waited for either way.
            (0..5).for_each(|_| pace::took(&slow, Duration::from_secs(12)));
            let (took, found) = ask("probe-late", "three", None).await;
            assert_eq!(found, 1);
            assert!(took < Duration::from_secs(2), "{took:?}");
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

    /// A two-hour film's MP4: an index far larger than the head, or after the media data; and with so
    /// many dubs and subtitles.
    fn long_mp4(index_first: bool, dubs: usize, subtitles: usize) -> Vec<u8> {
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
        for _ in 0..dubs {
            moov.extend(track(b"soun", b"fra", &atom(b"mp4a", &[0; 28]), 700_000));
        }
        moov.extend(track(b"soun", b"ita", &atom(b"mp4a", &[0; 28]), 700_000));
        for _ in 0..subtitles {
            moov.extend(track(b"text", b"eng", &atom(b"tx3g", &[0; 28]), 24_000));
        }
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
        run(async {
            let films = [
                (true, 0, 0),
                (false, 0, 0),
                (true, 0, 40),
                (false, 0, 40),
                (true, 15, 9),
            ];
            for (index_first, dubs, subtitles) in films {
                let file = std::sync::Arc::new(long_mp4(index_first, dubs, subtitles));
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port();
                let served = file.clone();
                std::thread::spawn(move || {
                    while let Ok((mut sock, _)) = listener.accept() {
                        let file = served.clone();
                        std::thread::spawn(move || {
                            let mut buf = [0u8; 2048];
                            let n = sock.read(&mut buf).unwrap_or(0);
                            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                            let range = request.split("bytes=").nth(1).unwrap();
                            let (a, b) = range.lines().next().unwrap().split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b = b.trim().parse::<usize>().unwrap().min(file.len() - 1);
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                file.len(), b + 1 - a
                            );
                            let _ = sock.write_all(head.as_bytes());
                            for part in file[a..=b].chunks(16 * 1024) {
                                if sock.write_all(part).is_err() {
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
                let client = Client::builder().build();
                let total = Some(file.len() as u64);
                let (tracks, picture, codec, ..) =
                    file_header_with_client_full(&client, src, None, total, Vec::new(), None).await;
                let tracks = tracks.unwrap();
                if dubs == 0 {
                    let langs: Vec<&str> = tracks.iter().map(|t| t.lang.as_str()).collect();
                    assert_eq!(langs, ["eng", "ita"], "{subtitles} subtitles");
                } else {
                    // Too many to read them all: what was found counts, what was not is not known.
                    assert_eq!(crate::tracks::in_language(&tracks, "english"), Some(true));
                    assert_eq!(crate::tracks::in_language(&tracks, "italian"), None);
                }
                let picture = picture.unwrap();
                assert_eq!((picture.width, picture.height), (3840, 2160));
                assert_eq!(picture.seconds, Some(7200.0));
                assert_eq!(codec, Some("hevc"));
            }
        });
    }
}
