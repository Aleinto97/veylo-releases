//! Online subtitles (the add-ons', then OpenSubtitles) and intro/recap/credits times (IntroDB, AniSkip).
use super::*;
use veylo_player::io::FilmFile;

// ---------------------------------------------------------------- subtitles

/// OpenSubtitles' public add-on, asked when no installed add-on has subtitles for a video.
pub(super) const OPENSUBTITLES: &str = "https://opensubtitles-v3.strem.io";
pub(super) const INTRODB: &str = "https://api.introdb.app/segments";
pub(super) const ANISKIP: &str = "https://api.aniskip.com/v2/skip-times";
pub(super) const KITSU_API: &str = "https://kitsu.app/api/edge/anime";

/// Where an episode's intro times can be looked up, from its video id.
#[derive(Debug, PartialEq)]
pub enum SkipLookup {
    IntroDb {
        imdb: String,
        season: u32,
        episode: u32,
    },
    Kitsu {
        id: u64,
        episode: u32,
    },
    Mal {
        id: u64,
        episode: u32,
    },
}

/// "tt0903747:1:2" (IntroDB), "kitsu:1376:5" and "mal:5114:3" (AniSkip); None for films and the rest.
pub fn skip_lookup(video_id: &str) -> Option<SkipLookup> {
    let parts: Vec<&str> = video_id.split(':').collect();
    match parts.as_slice() {
        [imdb, s, e]
            if imdb.starts_with("tt")
                && imdb[2..].chars().all(|c| c.is_ascii_digit())
                && imdb.len() > 2 =>
        {
            Some(SkipLookup::IntroDb {
                imdb: (*imdb).to_owned(),
                season: s.parse().ok()?,
                episode: e.parse().ok()?,
            })
        }
        ["kitsu", id, e] => Some(SkipLookup::Kitsu {
            id: id.parse().ok()?,
            episode: e.parse().ok()?,
        }),
        ["mal", id, e] => Some(SkipLookup::Mal {
            id: id.parse().ok()?,
            episode: e.parse().ok()?,
        }),
        _ => None,
    }
}

static SEGMENTS_CACHE: OnceLock<Mutex<HashMap<String, Vec<crate::engine::Segment>>>> =
    OnceLock::new();

/// The intro, recap and credits the online databases know for an episode: IntroDB for IMDb
/// episodes, AniSkip for anime (a Kitsu id is turned into its MyAnimeList id first). Only public
/// ids are sent. Returns `Some(list)` on a definitive answer (or non-episode) and `None` on a
/// transient network/HTTP error so the caller can retry once.
pub async fn online_segments(video_id: &str, duration: f64) -> Option<Vec<crate::engine::Segment>> {
    let Some(lookup) = skip_lookup(video_id) else {
        return Some(Vec::new());
    };
    let cache_key = format!("{video_id}|{}", (duration.max(0.0) / 5.0).round() as u64);
    if let Ok(map) = SEGMENTS_CACHE.get_or_init(Default::default).lock() {
        if let Some(hit) = map.get(&cache_key) {
            return Some(hit.clone());
        }
    }
    let found = on_runtime(async move {
        let http = backend_http();
        let get = |url: url::Url| {
            let http = http.clone();
            async move {
                let r = http.get(url).send().await?;
                // AniSkip answers 404 when it has nothing; that is an answer, not a failure.
                if r.status() == reqwest::StatusCode::NOT_FOUND {
                    return Ok::<Value, anyhow::Error>(Value::Null);
                }
                Ok(r.error_for_status()?.json::<Value>().await?)
            }
        };
        let aniskip = |mal: u64, episode: u32| async move {
            let mut url = url::Url::parse(ANISKIP)?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("bad url"))?
                .extend([mal.to_string(), episode.to_string()]);
            {
                let mut q = url.query_pairs_mut();
                for t in ["op", "ed", "mixed-op", "mixed-ed", "recap"] {
                    q.append_pair("types", t);
                }
                q.append_pair("episodeLength", &format!("{:.3}", duration.max(0.0)));
            }
            Ok::<_, anyhow::Error>(aniskip_segments(&get(url).await?, duration))
        };
        match lookup {
            SkipLookup::IntroDb {
                imdb,
                season,
                episode,
            } => {
                let mut url = url::Url::parse(INTRODB)?;
                url.query_pairs_mut()
                    .append_pair("imdb_id", &imdb)
                    .append_pair("season", &season.to_string())
                    .append_pair("episode", &episode.to_string());
                Ok(introdb_segments(&get(url).await?, duration))
            }
            SkipLookup::Mal { id, episode } => aniskip(id, episode).await,
            SkipLookup::Kitsu { id, episode } => {
                let mut url = url::Url::parse(KITSU_API)?;
                url.path_segments_mut()
                    .map_err(|_| anyhow!("bad url"))?
                    .extend([id.to_string(), "mappings".into()]);
                url.query_pairs_mut()
                    .append_pair("filter[externalSite]", "myanimelist/anime");
                match mal_of(&get(url).await?) {
                    Some(mal) => aniskip(mal, episode).await,
                    None => Ok(Vec::new()),
                }
            }
        }
    })
    .await;
    match found {
        Ok(Ok(list)) => {
            if let Ok(mut map) = SEGMENTS_CACHE.get_or_init(Default::default).lock() {
                if map.len() >= 256 {
                    map.clear();
                }
                map.insert(cache_key, list.clone());
            }
            Some(list)
        }
        _ => None,
    }
}

/// The MyAnimeList id in a Kitsu mappings answer.
pub fn mal_of(v: &Value) -> Option<u64> {
    v["data"]
        .as_array()?
        .iter()
        .find(|m| m["attributes"]["externalSite"] == "myanimelist/anime")
        .and_then(|m| m["attributes"]["externalId"].as_str()?.parse().ok())
}

/// A segment from a database, kept only when it fits inside this video (an entry for another cut
/// of the episode can run past its end).
pub(super) fn online_segment(
    kind: crate::engine::SegmentKind,
    start: f64,
    end: f64,
    duration: f64,
) -> Option<crate::engine::Segment> {
    let end = if duration > 0.0 && end > duration {
        if end - duration <= 5.0 {
            duration
        } else {
            return None;
        }
    } else {
        end
    };
    (start >= 0.0 && end - start >= 3.0).then_some(crate::engine::Segment { kind, start, end })
}

pub fn introdb_segments(v: &Value, duration: f64) -> Vec<crate::engine::Segment> {
    use crate::engine::SegmentKind::*;
    [("recap", Recap), ("intro", Intro), ("outro", Credits)]
        .into_iter()
        .filter_map(|(key, kind)| {
            let g = &v[key];
            let start = g["start_ms"]
                .as_f64()
                .map(|ms| ms / 1000.0)
                .or_else(|| g["start_sec"].as_f64())?;
            // Credits to the end can be stored without an end.
            let end = g["end_ms"]
                .as_f64()
                .map(|ms| ms / 1000.0)
                .or_else(|| g["end_sec"].as_f64())
                .or((kind == Credits && duration > 0.0).then_some(duration))?;
            online_segment(kind, start, end, duration)
        })
        .collect()
}

pub fn aniskip_segments(v: &Value, duration: f64) -> Vec<crate::engine::Segment> {
    use crate::engine::SegmentKind::*;
    let mut out: Vec<crate::engine::Segment> = v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let kind = match r["skipType"].as_str()? {
                "op" | "mixed-op" => Intro,
                "ed" | "mixed-ed" => Credits,
                "recap" => Recap,
                _ => return None,
            };
            online_segment(
                kind,
                r["interval"]["startTime"].as_f64()?,
                r["interval"]["endTime"].as_f64()?,
                duration,
            )
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// A subtitle file an add-on offers for the playing video.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OnlineSubtitle {
    pub id: String,
    pub url: String,
    /// The add-on's language code, verbatim ("ita", "pob").
    pub code: String,
    /// The language in English ("Italian"), or the code when it is not known.
    pub language: String,
    /// The file or release it was made for, as the add-on names it (helps pick one in sync).
    pub release: Option<String>,
    /// It was made for the very file that plays.
    pub exact: bool,
    /// The pictures a second of the film it was made for.
    pub fps: Option<f64>,
}

/// The file subtitles are wanted for, so that they are in step with it.
#[derive(Clone, Default)]
pub struct SubtitlesFor {
    /// Its name, as the add-on that offers it says.
    pub name: Option<String>,
    /// What the film itself is called: a release has that before what it says of the subtitles.
    pub titles: Vec<String>,
    /// Its pictures a second; 0 where nobody knows.
    pub fps: f64,
    /// The file itself, to tell it from any other.
    pub file: Option<FilmFile>,
    /// Somebody waits for the list: what tells the file from others may be read for it, and not
    /// only be known already. (Few files have subtitles that are known to be theirs.)
    pub asked: bool,
}
impl SubtitlesFor {
    /// What an add-on is told of it. A server that takes long to say what file it has is not
    /// waited for: the name does then.
    async fn extra(&self) -> serde_json::Map<String, Value> {
        const PATIENCE: Duration = Duration::from_secs(2);
        let mut extra = serde_json::Map::new();
        if let Some(file) = self.file.clone() {
            let at_hand = !self.asked;
            let read = tokio::task::spawn_blocking(move || file.mark(at_hand));
            let read = tokio::time::timeout(PATIENCE, read).await;
            if let Ok(Ok(Some(mark))) = read {
                extra.insert("videoHash".into(), json!(format!("{:016x}", mark.sum)));
                extra.insert("videoSize".into(), json!(mark.bytes.to_string()));
            }
        }
        let name = self.name.as_deref().map(str::trim);
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            extra.insert("filename".into(), json!(name));
        }
        extra
    }
    /// Subtitles made for so many pictures a second run away from it: a film sped up for European
    /// television is four minutes shorter than it was.
    fn runs_away(&self, fps: Option<f64>) -> bool {
        let european = |f: f64| (f - 25.).abs() < 0.3 || (f - 50.).abs() < 0.6;
        fps.is_some_and(|f| f > 1. && self.fps > 1. && european(f) != european(self.fps))
    }
}

/// Every subtitle the add-ons offer for one video: the preferred language first, then English,
/// then the rest by name; within a language, those in step with the playing file first.
pub async fn online_subtitles(
    kind: &str,
    video_id: &str,
    film: &SubtitlesFor,
) -> Result<Vec<OnlineSubtitle>> {
    let extra = film.extra().await;
    let req = if extra.is_empty() {
        json!({"op":"subtitles","type":kind,"id":video_id})
    } else {
        json!({"op":"subtitles","type":kind,"id":video_id,"extra":extra})
    };
    // OpenSubtitles is always asked too, alongside the add-ons: they usually carry only a few
    // languages, and a viewer searching the list for another one must be able to find it.
    let imdb = valid_imdb(video_id.split(':').next().unwrap_or(""));
    let (v, os) = tokio::join!(exec(req), async {
        match imdb {
            true => Some(opensubtitles(kind, video_id, &extra).await),
            false => None,
        }
    });
    // Somebody who may well have some did not answer.
    let silent = os.as_ref().is_some_and(Result::is_err);
    let os_list = os.and_then(Result::ok);
    let addons = v.ok();
    let mut list: Vec<OnlineSubtitle> = addons
        .as_ref()
        .and_then(|v| v["subtitles"].as_array())
        .map(|raw| raw.iter().filter_map(subtitle_of).collect())
        .unwrap_or_default();
    // The same file can come from both (an installed OpenSubtitles add-on): keep it once.
    for sub in os_list.iter().flatten().filter_map(subtitle_of) {
        if !list
            .iter()
            .any(|s| s.url == sub.url || (s.id == sub.id && s.code == sub.code))
        {
            list.push(sub);
        }
    }
    if list.is_empty() && !all_answered(addons.as_ref(), silent) {
        anyhow::bail!("Subtitle providers could not be reached");
    }
    let preferred = preferred_subtitle_language(kind, video_id);
    Ok(rank_subtitles_for(list, preferred.as_deref(), film))
}

/// Whether an empty list means that there are none: everybody asked has answered.
fn all_answered(addons: Option<&Value>, silent: bool) -> bool {
    let fine = |v: &Value| v["errors"].as_array().is_none_or(|e| e.is_empty());
    !silent && addons.is_some_and(fine)
}

/// The subtitle language to rank first for a video: the one remembered for this title (what the
/// viewer last picked in the player), else the one chosen in Settings, else the audio's.
pub(super) fn preferred_subtitle_language(kind: &str, video_id: &str) -> Option<String> {
    // A series' video id is "<title id>:<season>:<episode>" ("kitsu:<id>:<episode>" for anime).
    let parts: Vec<&str> = video_id.split(':').collect();
    let title_id = match parts.first() {
        Some(&("kitsu" | "mal" | "anilist" | "anidb")) if parts.len() >= 2 => parts[..2].join(":"),
        _ => parts.first().map(|p| (*p).to_owned()).unwrap_or_default(),
    };
    let remembered = load_track_pref_for_title(kind, &title_id)
        .filter(|p| !p.sub_off)
        .and_then(|p| p.sub_lang)
        .map(|code| crate::engine::language_name(&code))
        .filter(|l| !l.is_empty());
    let chosen = shared_settings().subtitle_language.clone();
    remembered.or_else(|| {
        let key = chosen.or_else(stream_language)?;
        Some(subtitle_language_of(&key))
    })
}

/// "Portuguese (Brazil)" is "Portuguese": the base language name, lower case, without a region.
fn language_base(label: &str) -> String {
    label
        .split('(')
        .next()
        .unwrap_or(label)
        .trim()
        .to_lowercase()
}

/// Whether a subtitle's language label is the wanted one. A wanted language without a region
/// ("Portuguese") takes its regional variants ("Portuguese (Brazil)"); one with a region
/// ("Spanish (Latin America)") takes only that.
pub(super) fn same_language(label: &str, wanted: &str) -> bool {
    if label.trim().eq_ignore_ascii_case(wanted.trim()) {
        return true;
    }
    !wanted.contains('(') && language_base(label) == language_base(wanted)
}

async fn opensubtitles(
    kind: &str,
    video_id: &str,
    extra: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>> {
    let url = opensubtitles_url(kind, video_id, extra)?;
    let body: Value = on_runtime(async move {
        backend_http()
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await
    })
    .await?
    .context("Subtitle add-on unavailable")?;
    Ok(body["subtitles"].as_array().cloned().unwrap_or_default())
}

fn opensubtitles_url(
    kind: &str,
    video_id: &str,
    extra: &serde_json::Map<String, Value>,
) -> Result<url::Url> {
    let mut url = url::Url::parse(OPENSUBTITLES)?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("Invalid subtitle add-on"))?
        .extend(["subtitles", kind, video_id]);
    let said = extra.iter().filter_map(|(k, v)| Some((k, v.as_str()?)));
    let said = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(said)
        .finish();
    let path = match said.as_str() {
        "" => format!("{}.json", url.path()),
        said => format!("{}/{said}.json", url.path()),
    };
    url.set_path(&path);
    Ok(url)
}

/// The subtitle-list name of an audio-language setting (`crate::addons::LANGUAGES` key): the two
/// lists name a few languages differently.
pub fn subtitle_language_of(key: &str) -> String {
    match key {
        "latino" => "Spanish (Latin America)".into(),
        other => crate::addons::language(other)
            .map(|l| l.label.to_owned())
            .unwrap_or_default(),
    }
}

pub(super) fn subtitle_of(v: &Value) -> Option<OnlineSubtitle> {
    let url = v["url"].as_str()?.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    let code = v["lang"].as_str().unwrap_or("").trim().to_owned();
    let language = Some(crate::engine::language_name(&code))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "Unknown".into());
    let id = v["id"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| v["id"].as_i64().map(|n| n.to_string()))
        .unwrap_or_else(|| url.to_owned());
    let release = ["subtitleFileName", "movieReleaseName"]
        .iter()
        .find_map(|k| {
            v[*k]
                .as_str()
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
        });
    Some(OnlineSubtitle {
        id,
        url: url.to_owned(),
        code,
        language,
        release,
        exact: v["m"].as_str() == Some("h"),
        fps: v["fpsMilli"].as_f64().map(|f| f / 1000.),
    })
}

#[cfg(test)]
pub fn rank_subtitles(list: Vec<OnlineSubtitle>, preferred: Option<&str>) -> Vec<OnlineSubtitle> {
    rank_subtitles_for(list, preferred, &SubtitlesFor::default())
}

/// File extensions a release name may end with (never part of the tags).
const RELEASE_EXTENSIONS: [&str; 16] = [
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "webm", "ts", "m2ts", "mpg", "mpeg", "flv", "srt",
    "ass", "vtt", "sub",
];

fn release_tokens(name: &str) -> Vec<String> {
    static_re!(web_dl_re, r"(?i)\bweb[ ._-]?dl\b");
    static_re!(web_rip_re, r"(?i)\bweb[ ._-]?rip\b");
    static_re!(blu_ray_re, r"(?i)\bblu[ ._-]?ray\b");
    static_re!(bd_rip_re, r"(?i)\bbd[ ._-]?rip\b");
    let stem = name.rsplit(['/', '\\']).next().unwrap_or(name);
    // Only a known video or subtitle extension is cut: "Show.S01E01.DDP5.1-NTb" has none, and
    // its ".1-NTb" is the audio layout and the release group.
    let stem = match stem.rsplit_once('.') {
        Some((a, ext))
            if RELEASE_EXTENSIONS
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e)) =>
        {
            a
        }
        _ => stem,
    };
    // "WEB-DL" is one tag, not "web" and "dl" (and likewise WEBRip, Blu-ray, BDRip).
    let stem = web_dl_re().replace_all(stem, "webdl");
    let stem = web_rip_re().replace_all(&stem, "webrip");
    let stem = blu_ray_re().replace_all(&stem, "bluray");
    let stem = bd_rip_re().replace_all(&stem, "bdrip");
    stem.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(str::to_owned)
        .collect()
}

/// Higher score = stronger release-tag overlap between the playing video filename and subtitle release.
pub fn release_match_score(sub_release: Option<&str>, playing_filename: Option<&str>) -> u32 {
    let (Some(sub), Some(play)) = (sub_release, playing_filename) else {
        return 0;
    };
    let pt = release_tokens(play);
    let st = release_tokens(sub);
    if pt.is_empty() || st.is_empty() {
        return 0;
    }
    let mut score = 0u32;
    // Exact release group match (last token) is the strongest indicator of frame-accurate sync.
    if pt.last() == st.last() {
        score += 5;
    }
    for tok in &st {
        if pt.contains(tok) {
            score += match tok.as_str() {
                "bluray" | "bdrip" | "remux" | "webdl" | "webrip" | "web" | "hdtv" | "imax"
                | "extended" | "unrated" => 3,
                _ => 1,
            };
        }
    }
    score
}

pub fn rank_subtitles_for(
    mut list: Vec<OnlineSubtitle>,
    preferred: Option<&str>,
    film: &SubtitlesFor,
) -> Vec<OnlineSubtitle> {
    let mut seen = HashSet::new();
    list.retain(|s| seen.insert(s.url.clone()));
    // A stable sort keeps the add-on's order for those that fit equally well.
    list.sort_by_cached_key(|s| {
        (
            !preferred.is_some_and(|p| same_language(&s.language, p)),
            !same_language(&s.language, "English"),
            s.language == "Unknown",
            s.language.clone(),
            !s.exact,
            film.runs_away(s.fps),
            std::cmp::Reverse(release_match_score(
                s.release.as_deref(),
                film.name.as_deref(),
            )),
        )
    });
    list
}

/// Subtitles whose language name or code starts a word with the query ("ita", "port", "pob").
pub fn subtitle_matches(s: &OnlineSubtitle, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    s.code.to_lowercase() == q
        || s.language
            .to_lowercase()
            .split([' ', '(', ')', ','])
            .any(|w| w.starts_with(&q))
        || s.language.to_lowercase().starts_with(&q)
}

fn format_vtt_time(ms: i64) -> String {
    let ms = ms.max(0);
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1000;
    let frac = ms % 1000;
    format!("{h:02}:{m:02}:{s:02}.{frac:03}")
}

static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// A staged (`no-store`) subtitle file is only needed while the player has it open.
const STAGED_SUBTITLE_TTL: Duration = Duration::from_secs(6 * 3600);

/// A private staging path unique to this request (the subtitle's URL and a counter): two videos,
/// or two requests for one, never overwrite the file the player is reading. Staged files from
/// earlier requests (and the old fixed `sub-ephemeral.*` names) are swept first.
fn staged_subtitle_path(url: &str, ext: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let dir = backend_data_dir();
    sweep_staged_subtitles(&dir, STAGED_SUBTITLE_TTL);
    let tag: String = Sha256::digest(url.as_bytes())
        .iter()
        .take(5)
        .map(|b| format!("{b:02x}"))
        .collect();
    let seq = STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(
        "sub-ephemeral-{tag}-{:x}-{seq:x}.{ext}",
        std::process::id()
    ))
}

fn sweep_staged_subtitles(dir: &std::path::Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("sub-ephemeral") || !(name.ends_with(".ass") || name.ends_with(".vtt"))
        {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_none_or(|age| age > max_age);
        // The legacy fixed names are never in use by a player of this version.
        if stale || name == "sub-ephemeral.ass" || name == "sub-ephemeral.vtt" {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// One cue's text made safe inside a WebVTT block: a blank line would end the cue early and
/// `-->` would read as a timing line.
pub(super) fn sanitize_cue_text(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<String> = unified
        .lines()
        .map(|l| l.replace("-->", "->").trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

/// Download and validate one subtitle through core and return its local file path for the player.
/// Never falls back to handing an unvalidated remote URL directly to libmpv.
pub async fn fetch_subtitle(url: &str) -> Result<String> {
    fetch_subtitle_for_lang(url, None).await
}

/// Download and validate one subtitle with an optional language hint (ISO 639-1/2 code or name)
/// so legacy non-UTF-8 encodings decode using the right code page.
pub async fn fetch_subtitle_for_lang(url: &str, lang: Option<&str>) -> Result<String> {
    // (Only text, and only from where its add-on may point: see the core's `subtitles`.)
    let mut req =
        json!({"op":"subtitle_file","url":url,"allow_http":url.starts_with("http://")});
    if let Some(l) = lang.map(str::trim).filter(|s| !s.is_empty()) {
        req["lang"] = json!(l);
    }
    let v = exec(req).await?;
    if let Some(path) = v["cache_path"].as_str().filter(|p| !p.is_empty()) {
        return Ok(path.to_owned());
    }
    // Valid `Cache-Control: no-store` ASS subtitle: stage the core-validated ASS bytes ephemerally.
    if let Some(ass) = v["raw_ass"].as_str().filter(|s| !s.is_empty()) {
        let path = staged_subtitle_path(url, "ass");
        write_private_file(&path, ass.as_bytes()).context("Couldn't stage subtitle")?;
        return Ok(path.to_string_lossy().into_owned());
    }
    // Valid `Cache-Control: no-store` SRT/VTT subtitle: render the core-validated cues into an ephemeral
    // private VTT file rather than bypassing core validation with the raw remote URL.
    let cues = v["cues"]
        .as_array()
        .filter(|c| !c.is_empty())
        .context("Subtitle could not be cached or read")?;
    let vtt = cues_to_vtt(cues);
    anyhow::ensure!(
        vtt.len() > "WEBVTT\n\n".len(),
        "Subtitle could not be cached or read"
    );
    let path = staged_subtitle_path(url, "vtt");
    write_private_file(&path, vtt.as_bytes()).context("Couldn't stage subtitle")?;
    Ok(path.to_string_lossy().into_owned())
}

fn cues_to_vtt(cues: &[Value]) -> String {
    let mut vtt = String::from("WEBVTT\n\n");
    for cue in cues {
        let (Some(start), Some(end), Some(text)) = (
            cue["start_ms"].as_i64(),
            cue["end_ms"].as_i64(),
            cue["text"].as_str(),
        ) else {
            continue;
        };
        let text = sanitize_cue_text(text);
        if text.is_empty() || end <= start {
            continue;
        }
        vtt.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_time(start),
            format_vtt_time(end),
            text
        ));
    }
    vtt
}

#[cfg(test)]
mod release_sync_tests {
    use super::*;
    /// Regression: with no add-on for subtitles and OpenSubtitles out of reach there were "none"
    /// until the film was opened again.
    #[test]
    fn nobody_answering_is_not_the_same_as_no_subtitles() {
        let fine = json!({"subtitles": [], "errors": []});
        let failed = json!({"subtitles": [], "errors": ["x"]});
        assert!(all_answered(Some(&fine), false));
        assert!(!all_answered(Some(&fine), true));
        assert!(!all_answered(Some(&failed), false) && !all_answered(None, false));
    }
    #[test]
    fn release_matching_subtitles_rank_first_within_language() {
        let subs = vec![
            OnlineSubtitle {
                id: "1".into(),
                url: "https://a/1.srt".into(),
                code: "eng".into(),
                language: "English".into(),
                release: Some("Movie.2024.HDTV.x264-OTHER".into()),
                ..Default::default()
            },
            OnlineSubtitle {
                id: "2".into(),
                url: "https://a/2.srt".into(),
                code: "eng".into(),
                language: "English".into(),
                release: Some("Movie.2024.2160p.WEB-DL.DDP5.1-NTb".into()),
                ..Default::default()
            },
        ];
        let ranked = rank_subtitles_for(
            subs,
            Some("English"),
            &SubtitlesFor {
                name: Some("Movie.2024.2160p.WEB-DL.H265-NTb.mkv".into()),
                ..Default::default()
            },
        );
        assert_eq!(ranked[0].id, "2");
    }

    /// Rows as the keyless OpenSubtitles add-on answers them (2026-12-26).
    #[test]
    fn subtitles_made_for_this_very_file_come_first_and_those_that_run_away_last() {
        let row = |id: &str, by: &str, fps: u32, release: &str| {
            let it = json!({"id": id, "url": format!("https://subs.example/{id}"), "lang": "ita",
                "m": by, "g": "1", "movieReleaseName": release, "fpsMilli": fps});
            subtitle_of(&it).unwrap()
        };
        let mut unsaid = row("5", "i", 0, "Film.2019.DVDRip-OLD");
        unsaid.fps = None;
        let rows = vec![
            row("1", "i", 25_000, "Film.2019.1080p.BluRay.x265-GRP"),
            row("2", "i", 23_976, "Film.2019.HDTV-ELSE"),
            row("3", "i", 24_000, "Film.2019.1080p.BluRay.x264-GRP"),
            row("4", "h", 25_000, "Film.2019.SOMETHING"),
            unsaid,
        ];
        assert_eq!((rows[3].exact, rows[1].fps), (true, Some(23.976)));
        let ids = |film: &SubtitlesFor| -> Vec<String> {
            let ranked = rank_subtitles_for(rows.clone(), Some("Italian"), film);
            ranked.into_iter().map(|s| s.id).collect()
        };
        let mut film = SubtitlesFor {
            name: Some("Film.2019.1080p.BluRay.x265-GRP.mkv".into()),
            fps: 23.976,
            ..Default::default()
        };
        assert_eq!(ids(&film), ["4", "3", "2", "5", "1"]);
        // Its own pace is the European one.
        film.fps = 25.;
        assert_eq!(ids(&film), ["4", "1", "5", "3", "2"]);
        film.fps = 0.;
        assert_eq!(ids(&film)[..3], ["4", "1", "3"]);
    }

    #[test]
    fn an_add_on_is_told_which_file_plays() {
        let path = std::env::temp_dir().join(format!("veylo-subs-for-{}", std::process::id()));
        std::fs::write(&path, vec![0; 200_000]).unwrap();
        let film = SubtitlesFor {
            name: Some(" Film & Co. 100%.mkv ".into()),
            file: Some(FilmFile::local(path.clone())),
            ..Default::default()
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let extra = runtime.block_on(film.extra());
        let _ = std::fs::remove_file(path);
        let url = opensubtitles_url("series", "tt1:2:3", &extra).unwrap();
        assert_eq!(
            url.as_str(),
            "https://opensubtitles-v3.strem.io/subtitles/series/tt1:2:3/\
             filename=Film+%26+Co.+100%25.mkv&videoHash=0000000000030d40&videoSize=200000.json"
        );
        let none = runtime.block_on(SubtitlesFor::default().extra());
        assert_eq!(
            opensubtitles_url("movie", "tt1", &none).unwrap().as_str(),
            "https://opensubtitles-v3.strem.io/subtitles/movie/tt1.json"
        );
    }

    #[test]
    fn release_tokens_keep_group_and_join_web_dl() {
        assert_eq!(
            release_tokens("Show.S01E01.DDP5.1-NTb")
                .last()
                .map(String::as_str),
            Some("ntb")
        );
        assert_eq!(
            release_tokens("Show.S01E01.1080p.WEB-DL.H264-NTb.mkv")
                .last()
                .map(String::as_str),
            Some("ntb")
        );
        assert!(release_tokens("Movie.2024.WEB-DL.x264.mkv").contains(&"webdl".to_owned()));
        assert!(release_tokens("Movie 2024 Blu-Ray x264.mkv").contains(&"bluray".to_owned()));
        // WEB-DL in the subtitle's release matches WEBDL in the file name.
        assert!(
            release_match_score(
                Some("Movie.2024.WEB-DL-GRP"),
                Some("Movie.2024.WEBDL-GRP.mkv")
            ) >= 8
        );
    }

    #[test]
    fn regional_variants_match_the_base_language() {
        let sub = |id: &str, lang: &str| OnlineSubtitle {
            id: id.into(),
            url: format!("https://a/{id}.srt"),
            code: "x".into(),
            language: lang.into(),
            ..Default::default()
        };
        assert!(same_language("Portuguese (Brazil)", "Portuguese"));
        assert!(same_language("Portuguese", "Portuguese"));
        assert!(!same_language("Spanish", "Spanish (Latin America)"));
        assert!(!same_language("Portuguese", "Spanish"));
        let ranked = rank_subtitles_for(
            vec![
                sub("1", "English"),
                sub("2", "Portuguese (Brazil)"),
                sub("3", "French"),
            ],
            Some("Portuguese"),
            &SubtitlesFor::default(),
        );
        assert_eq!(ranked[0].id, "2");
        assert_eq!(ranked[1].id, "1");
    }

    #[test]
    fn cue_text_cannot_break_out_of_its_vtt_block() {
        assert_eq!(
            sanitize_cue_text("one\n\ntwo --> three\r\n  "),
            "one\ntwo -> three"
        );
        let vtt = cues_to_vtt(&[
            json!({"start_ms": 1000, "end_ms": 2000, "text": "a\n\nb"}),
            json!({"start_ms": 3000, "end_ms": 3500, "text": "\n\n"}),
            json!({"start_ms": 4000, "end_ms": 3000, "text": "backwards"}),
        ]);
        assert_eq!(vtt, "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\na\nb\n\n");
    }

    #[test]
    fn staging_sweeps_only_old_staged_subtitles() {
        let dir = std::env::temp_dir().join(format!("veylo-sub-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "sub-ephemeral.ass",
            "sub-ephemeral-ab-1-1.vtt",
            "settings.json",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        sweep_staged_subtitles(&dir, Duration::from_secs(3600));
        // The legacy fixed name goes at once; a fresh unique one stays; other files are never touched.
        assert!(!dir.join("sub-ephemeral.ass").exists());
        assert!(dir.join("sub-ephemeral-ab-1-1.vtt").exists());
        assert!(dir.join("settings.json").exists());
        std::thread::sleep(Duration::from_millis(20));
        sweep_staged_subtitles(&dir, Duration::from_millis(1));
        assert!(!dir.join("sub-ephemeral-ab-1-1.vtt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
