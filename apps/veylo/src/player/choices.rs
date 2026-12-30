//! What the player's Sources, Episodes and Trailers & Clips sheets offer (FLUTTER-SPEC §9).
//!
//! Data and selection only: no network, no store writes, no egui. A `Session` keeps one of
//! each list, draws `rows()` in its sheets and hands the app the chosen entry to open in a
//! `PlayerAction`.
//! Rows and `Debug` output carry only safe names (quality, a release's file name, an
//! episode's title); links, keys, tokens and request headers never leave the entries.
use crate::backend::{self, Episode, Pick, Source, SourceKind, Trailer};

/// One line of a sheet: what the viewer reads, never a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    /// The quieter second line; empty when there is nothing safe to say.
    pub detail: String,
    pub selected: bool,
}

// ---------------------------------------------------------------- sources

/// Another source of the video being played, with its own request headers.
#[derive(Clone)]
pub struct SourceChoice {
    pub source: Source,
    pub label: String,
}

impl std::fmt::Debug for SourceChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceChoice")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// The direct sources of one video, in play order, and the one playing.
#[derive(Clone, Default)]
pub struct SourceChoices {
    list: Vec<Source>,
    current: Option<usize>,
    /// The rows up to this one were tried, and did not open.
    tried: Option<usize>,
}

impl std::fmt::Debug for SourceChoices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceChoices")
            .field("len", &self.list.len())
            .field("current", &self.current)
            .finish()
    }
}

impl SourceChoices {
    /// Play's choice first, then the rest in its order; the best one is current.
    pub fn from_pick(pick: &Pick) -> Self {
        let mut out = Self::from_sources(pick.best.iter().chain(&pick.rest).cloned());
        if pick.best.as_ref().is_some_and(is_direct) {
            out.current = Some(0);
        }
        out
    }

    /// A list in the order given (the manual chooser's), none current yet. Only on-title,
    /// direct http(s) links stay; a link listed twice keeps its first entry and headers.
    pub fn from_sources(list: impl IntoIterator<Item = Source>) -> Self {
        Self::from_chosen(list, None)
    }

    /// The same, and among them the one chosen by hand, whatever it is taken for: the viewer knows
    /// better.
    pub fn from_chosen(list: impl IntoIterator<Item = Source>, chosen: Option<&Source>) -> Self {
        let mut seen = std::collections::HashSet::new();
        let is_it = |s: &Source| chosen.is_some_and(|c| c.url == s.url && c.headers == s.headers);
        let may_play = |s: &Source| is_direct(s) && (!(s.off_title || s.at_home) || is_it(s));
        // (Two add-ons may name one file: their links lead to the same address.)
        let list = list
            .into_iter()
            .filter(may_play)
            .filter(|s| is_it(s) || seen.insert(link_key(s.opens_at())))
            .collect();
        Self {
            list,
            current: None,
            tried: None,
        }
    }

    /// The first source with a file to keep offline: a playlist plays, but there is none.
    pub fn first_file(&self) -> Option<Source> {
        self.list
            .iter()
            .find(|s| !backend::streams_only(s.opens_at()))
            .cloned()
    }

    /// Mark the entry with this link as playing (the session's opened link); None when absent.
    pub fn mark_current(&mut self, url: &str) -> Option<usize> {
        let key = link_key(url);
        self.current = self.list.iter().position(|s| link_key(&s.url) == key);
        self.current
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The sheet is worth its button: there is something to switch to.
    pub fn has_alternatives(&self) -> bool {
        self.list.len() > 1
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// The currently playing source, for top-bar metadata (HDR badge, file size).
    pub fn current_source(&self) -> Option<&Source> {
        self.current.and_then(|i| self.list.get(i))
    }

    pub fn rows(&self) -> Vec<Row> {
        self.list
            .iter()
            .enumerate()
            .map(|(i, s)| Row {
                label: source_label(s, i),
                detail: source_detail(s),
                selected: self.current == Some(i),
            })
            .collect()
    }

    /// Switch to row `index`: it becomes current and is handed out to open.
    #[cfg(test)]
    pub fn select(&mut self, index: usize) -> Option<SourceChoice> {
        let choice = self.choice(index)?;
        self.current = Some(index);
        Some(choice)
    }

    /// The source after the current one, to fall back to when it fails, and after those that did
    /// not open before; nothing is marked.
    pub fn next(&self) -> Option<SourceChoice> {
        let last = self.current.max(self.tried);
        self.choice(last.map_or(0, |i| i + 1))
    }

    /// The rows up to `index` were tried in vain.
    pub fn tried_to(&mut self, index: usize) {
        self.tried = self.tried.max(Some(index));
    }

    /// The first source after row `index` that `want`s.
    pub fn next_after(&self, index: usize, want: impl Fn(&Source) -> bool) -> Option<usize> {
        (index + 1..self.list.len()).find(|i| want(&self.list[*i]))
    }

    /// Row `index` is the one being opened.
    pub fn set_current(&mut self, index: usize) {
        self.current = (index < self.list.len()).then_some(index);
    }

    /// Row `index` to open, without marking it: the new session marks the link it opened.
    pub fn get(&self, index: usize) -> Option<SourceChoice> {
        self.choice(index)
    }

    fn choice(&self, index: usize) -> Option<SourceChoice> {
        let source = self.list.get(index)?.clone();
        let label = source_label(&source, index);
        Some(SourceChoice { source, label })
    }
}

/// Direct, a well-formed http(s) link with a host, and headers that can be sent.
fn is_direct(s: &Source) -> bool {
    s.kind == SourceKind::Direct
        && veylo_base::url::Url::parse(&s.url).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty())
        })
        && s.headers.iter().all(|(k, v)| {
            !k.is_empty()
                && !k.contains(|c: char| c.is_control() || c == ':' || c.is_whitespace())
                && !v.contains(|c: char| c.is_control())
        })
}

/// The link a duplicate is recognised by: parsed, without its fragment.
fn link_key(raw: &str) -> String {
    match veylo_base::url::Url::parse(raw) {
        Ok(mut u) => {
            u.drop_fragment();
            u.into()
        }
        Err(_) => raw.to_owned(),
    }
}

/// Safe file size label for a source (`"18.2 GiB"`), if known.
pub fn source_size_label(s: &Source) -> Option<String> {
    s.size_bytes
        .filter(|b| *b > 0)
        .map(backend::file_size_label)
        .or_else(|| s.size.as_deref().and_then(|t| safe_text(t, 16)))
}

/// "4K · HDR10+ · 18.2 GiB", or "Source 3" when the add-on says none of it.
fn source_label(s: &Source, index: usize) -> String {
    let size = source_size_label(s);
    let parts: Vec<String> = [s.quality.map(str::to_owned), s.hdr.map(str::to_owned), size]
        .into_iter()
        .flatten()
        .filter(|p| !p.trim().is_empty())
        .collect();
    if parts.is_empty() {
        tr!("Source {}", index + 1)
    } else {
        parts.join(" · ")
    }
}

/// The release's file name, else the add-on's name; empty when neither reads safely.
fn source_detail(s: &Source) -> String {
    file_name(s)
        .or_else(|| safe_text(&s.addon, 40))
        .unwrap_or_default()
}

/// The file name the add-on gave, else the link's last path segment when it names a video.
fn file_name(s: &Source) -> Option<String> {
    let given = s.filename.rsplit(['/', '\\']).next().unwrap_or_default();
    let given = given.split(['?', '#']).next().unwrap_or_default();
    if let Some(name) = release_text(given, 96) {
        return Some(name);
    }
    let url = veylo_base::url::Url::parse(s.opens_at()).ok()?;
    let last = url.path_segments()?.next_back()?;
    let last = percent_decode(last)?;
    VIDEO_EXT
        .iter()
        .any(|e| last.to_ascii_lowercase().ends_with(e))
        .then(|| release_text(&last, 96))
        .flatten()
}

const VIDEO_EXT: [&str; 6] = [".mkv", ".mp4", ".webm", ".mov", ".avi", ".m4v"];

/// The first line of a text: control characters dropped, cut to `max` letters.
fn one_line(raw: &str, max: usize) -> Option<String> {
    let first = raw.lines().next().unwrap_or_default();
    let line: String = first.chars().filter(|c| !c.is_control()).collect();
    let line = line.trim();
    if line.chars().count() <= max {
        return (!line.is_empty()).then(|| line.to_owned());
    }
    let cut: String = line.chars().take(max.saturating_sub(1)).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// One line of provider text fit to show (see [`one_line`]). Anything that reads like a link, a
/// query or a token is refused instead of shown. (Not for the name of an episode, which comes from
/// the catalogue: "Ti fidi di me?", "Rock & Roll".)
fn safe_text(raw: &str, max: usize) -> Option<String> {
    let line = one_line(raw, usize::MAX)?;
    let lower = line.to_ascii_lowercase();
    let linkish = lower.contains("://")
        || lower.contains("www.")
        || line.contains(['?', '&', '=', '@', '<', '>'])
        || lower.contains("token")
        || lower.contains("apikey")
        || lower.contains("api_key");
    if linkish || has_token_run(&line) {
        return None;
    }
    one_line(&line, max)
}

/// The name of a release fit to show. Unlike other text it may well hold signs that links have too
/// ("Deadpool.&.Wolverine", "...-GROUP@Site"); a link, or a key given with a name, is refused.
fn release_text(raw: &str, max: usize) -> Option<String> {
    let line = one_line(raw, usize::MAX)?;
    let lower = line.to_ascii_lowercase();
    let secret = [
        "://",
        "www.",
        "token=",
        "apikey",
        "api_key",
        "key=",
        "password=",
    ];
    if secret.iter().any(|s| lower.contains(s)) || has_token_run(&line) {
        return None;
    }
    one_line(&line, max)
}

/// A long unbroken run of letters and digits mixed: how keys and debrid tokens look, never a
/// release name ("2160p", "x265", "DDP5" are short).
fn has_token_run(s: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric()).any(|run| {
        run.len() >= 20
            && run.bytes().any(|b| b.is_ascii_digit())
            && run.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

/// `%20`-style escapes in a path segment; None when they do not make UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// ---------------------------------------------------------------- episodes

/// An episode to open in place of the one playing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpisodeChoice {
    pub video_id: String,
    pub season: i64,
    pub number: i64,
    /// "S2 E5" or "Special 3", for the toast and the Up Next card.
    pub tag: String,
    pub title: String,
}
impl EpisodeChoice {
    /// "S1 E4 · The title", or the tag alone where the title is not known.
    pub fn line(&self) -> String {
        if self.title.is_empty() {
            self.tag.clone()
        } else {
            format!("{} · {}", self.tag, self.title)
        }
    }
}

/// A series' episodes in watching order (seasons ascending, specials last) and the one playing.
#[derive(Clone, Debug, Default)]
pub struct EpisodeChoices {
    list: Vec<Episode>,
    current: Option<usize>,
}

impl EpisodeChoices {
    /// `episodes` as `TitleMeta::episodes` lists them; an id listed twice keeps its first entry.
    pub fn new(episodes: &[Episode], current_video: &str) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut list: Vec<Episode> = episodes
            .iter()
            .filter(|e| !e.id.is_empty() && seen.insert(e.id.as_str()))
            .cloned()
            .collect();
        list.sort_by_key(|e| (e.season <= 0, e.season, e.number));
        let current = find_episode_index(&list, current_video);
        Self { list, current }
    }

    pub fn list(&self) -> &[Episode] {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Mark the episode with this id as playing (a new session of the same series).
    pub fn mark_current(&mut self, video_id: &str) -> Option<usize> {
        self.current = find_episode_index(&self.list, video_id);
        self.current
    }

    pub fn current_episode(&self) -> Option<EpisodeChoice> {
        self.current.and_then(|i| self.choose(i))
    }

    /// "S1 E4 · The title" of the episode with this id.
    pub fn line_of(&self, video_id: &str) -> Option<String> {
        let e = self.choose(find_episode_index(&self.list, video_id)?)?;
        Some(e.line())
    }

    pub fn rows(&self) -> Vec<Row> {
        self.list
            .iter()
            .enumerate()
            .map(|(i, e)| Row {
                label: episode_line(e),
                detail: if e.released.trim().is_empty() {
                    String::new()
                } else {
                    safe_text(&backend::date_label(&e.released), 24).unwrap_or_default()
                },
                selected: self.current == Some(i),
            })
            .collect()
    }

    /// Row `index`, to open; the list keeps its current one until the new session builds its own.
    pub fn choose(&self, index: usize) -> Option<EpisodeChoice> {
        let e = self.list.get(index)?;
        Some(EpisodeChoice {
            video_id: e.id.clone(),
            season: e.season,
            number: e.number,
            tag: episode_tag(e),
            title: one_line(&e.title, 80).unwrap_or_default(),
        })
    }

    /// The released regular episode after the one playing, across seasons. A special plays on
    /// its own: nothing follows it, and the last regular episode never rolls into the specials.
    pub fn next(&self, now_secs: i64) -> Option<EpisodeChoice> {
        let at = &self.list[self.current?];
        if at.season <= 0 {
            return None;
        }
        let released = crate::picks_rules::regular_episodes(&self.list, now_secs);
        let next = released
            .iter()
            .find(|e| (e.season, e.number) > (at.season, at.number) && e.id != at.id)?;
        self.choose(self.list.iter().position(|e| e.id == next.id)?)
    }
}

fn find_episode_index(list: &[Episode], video_id: &str) -> Option<usize> {
    list.iter()
        .position(|e| e.id == video_id)
        .or_else(|| {
            list.iter()
                .position(|e| e.id.eq_ignore_ascii_case(video_id))
        })
        .or_else(|| {
            let (season, number) = parse_season_episode(video_id)?;
            list.iter()
                .position(|e| e.season == season && e.number == number)
        })
}

/// Parses trailing `:<season>:<episode>` from a Stremio/TMDB/IMDb video id.
fn parse_season_episode(video_id: &str) -> Option<(i64, i64)> {
    let mut parts = video_id.trim().rsplit(':');
    let number = parts.next()?.parse::<i64>().ok()?;
    let season = parts.next()?.parse::<i64>().ok()?;
    (season >= 0 && number > 0).then_some((season, number))
}

fn episode_tag(e: &Episode) -> String {
    if e.season <= 0 {
        tr!("Special {}", e.number)
    } else {
        backend::episode_tag(e.season, e.number)
    }
}

/// "S1 E3 · Pilot", or the tag alone when the add-on gave no title.
fn episode_line(e: &Episode) -> String {
    match one_line(&e.title, 80) {
        Some(title) => format!("{} · {title}", episode_tag(e)),
        None => episode_tag(e),
    }
}

// ---------------------------------------------------------------- clips

/// A trailer or clip the native player can open: a direct https video file.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipChoice {
    pub url: String,
    pub label: String,
}

impl std::fmt::Debug for ClipChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipChoice")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// A title's playable trailers and clips in the add-on's order, and the one playing.
#[derive(Clone, Default)]
pub struct ClipChoices {
    list: Vec<String>,
    current: Option<usize>,
}

impl std::fmt::Debug for ClipChoices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipChoices")
            .field("len", &self.list.len())
            .field("current", &self.current)
            .finish()
    }
}

impl ClipChoices {
    /// Only https links to a video file (mp4, mkv, webm, mov) stay; watch pages and YouTube
    /// never do. `current` is the link playing now, if a clip is.
    pub fn new(trailers: &[Trailer], current: Option<&str>) -> Self {
        let mut list: Vec<String> = Vec::new();
        for link in trailers.iter().filter_map(|t| t.url.as_deref()) {
            if native_clip(link) && !list.iter().any(|l| link_key(l) == link_key(link)) {
                list.push(link.to_owned());
            }
        }
        let current = current.and_then(|c| list.iter().position(|l| link_key(l) == link_key(c)));
        Self { list, current }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.list.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The HUD shows Trailers & Clips only with more than one (FLUTTER-SPEC §9 top bar).
    pub fn has_alternatives(&self) -> bool {
        self.list.len() > 1
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn rows(&self) -> Vec<Row> {
        (0..self.list.len())
            .map(|i| Row {
                label: self.label(i),
                detail: clip_format(&self.list[i]),
                selected: self.current == Some(i),
            })
            .collect()
    }

    #[cfg(test)]
    pub fn select(&mut self, index: usize) -> Option<ClipChoice> {
        let url = self.list.get(index)?.clone();
        self.current = Some(index);
        Some(ClipChoice {
            url,
            label: self.label(index),
        })
    }

    /// Mark the clip with this link as playing (a new session of the same title).
    pub fn mark_current(&mut self, url: &str) -> Option<usize> {
        let key = link_key(url);
        self.current = self.list.iter().position(|l| link_key(l) == key);
        self.current
    }

    /// Row `index` to open, without marking it: the new session marks the clip it opened.
    pub fn get(&self, index: usize) -> Option<ClipChoice> {
        Some(ClipChoice {
            url: self.list.get(index)?.clone(),
            label: self.label(index),
        })
    }

    /// The clip after the playing one, for the Next clip pill; nothing is marked.
    pub fn next(&self) -> Option<ClipChoice> {
        let index = self.current? + 1;
        Some(ClipChoice {
            url: self.list.get(index)?.clone(),
            label: self.label(index),
        })
    }

    fn label(&self, index: usize) -> String {
        if self.list.len() == 1 {
            tr!("Trailer").into()
        } else {
            tr!("Trailer {}", index + 1)
        }
    }
}

/// An https link with a host whose path ends in a video file, on no YouTube host.
fn native_clip(raw: &str) -> bool {
    let Ok(url) = veylo_base::url::Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let youtube = ["youtube.com", "youtu.be", "youtube-nocookie.com"]
        .iter()
        .any(|y| host == *y || host.ends_with(&format!(".{y}")));
    let path = url.path().to_ascii_lowercase();
    url.scheme() == "https"
        && !host.is_empty()
        && !youtube
        && [".mp4", ".mkv", ".webm", ".mov"]
            .iter()
            .any(|ext| path.ends_with(ext))
}

/// "MP4": the container a clip's link names.
fn clip_format(raw: &str) -> String {
    veylo_base::url::Url::parse(raw)
        .ok()
        .and_then(|u| {
            let path = u.path().to_ascii_lowercase();
            ["mp4", "mkv", "webm", "mov"]
                .into_iter()
                .find(|e| path.ends_with(&format!(".{e}")))
                .map(str::to_ascii_uppercase)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_takes_the_first_source_that_is_a_file() {
        let list = SourceChoices::from_sources([
            src("https://a.invalid/film.M3U8?token=x", ""),
            src("https://a.invalid/film.mpd", ""),
            src("https://a.invalid/get/film.m3u8/film.mkv", "Film.mkv"),
        ]);
        let file = list.first_file().unwrap();
        assert_eq!(file.filename, "Film.mkv");
        let streams = SourceChoices::from_sources([src("https://a.invalid/film.m3u8", "")]);
        assert!(streams.first_file().is_none());
    }

    fn src(url: &str, filename: &str) -> Source {
        Source {
            addon: "Provider".into(),
            url: url.into(),
            filename: filename.into(),
            quality: Some("1080p"),
            kind: SourceKind::Direct,
            ..Source::default()
        }
    }

    fn ep(id: &str, season: i64, number: i64, released: &str) -> Episode {
        Episode {
            id: id.into(),
            season,
            number,
            title: format!("Title {id}"),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: released.into(),
        }
    }

    fn trailer(url: &str) -> Trailer {
        Trailer {
            youtube: None,
            url: Some(url.into()),
        }
    }

    const JAN_2030: i64 = 1_893_456_000;

    #[test]
    fn sources_keep_pick_order_and_only_direct_on_title_links() {
        let mut torrent = src("magnet:?xt=urn:btih:abc", "t.mkv");
        torrent.kind = SourceKind::Torrent;
        let mut off = src("https://cdn.example/off.mkv", "Other.Film.mkv");
        off.off_title = true;
        let pick = Pick {
            best: Some(src("https://cdn.example/a.mkv", "A.mkv")),
            rest: vec![
                torrent,
                src("ftp://cdn.example/b.mkv", "B.mkv"),
                src("not a link", "C.mkv"),
                off,
                src("https://cdn.example/d.mkv", "D.mkv"),
                src("http://cdn.example/e.mkv", "E.mkv"),
            ],
            ..Default::default()
        };
        let choices = SourceChoices::from_pick(&pick);
        let rows = choices.rows();
        let names: Vec<&str> = rows.iter().map(|r| r.detail.as_str()).collect();
        assert_eq!(names, ["A.mkv", "D.mkv", "E.mkv"]);
        assert_eq!(choices.current(), Some(0));
        assert!(rows[0].selected && !rows[1].selected);
        assert!(choices.has_alternatives());
    }

    #[test]
    fn duplicate_links_keep_the_first_entry_and_its_own_headers() {
        let mut first = src("https://cdn.example/a.mkv", "A.mkv");
        first.headers = vec![("Authorization".into(), "Bearer one".into())];
        let mut second = src("https://cdn.example/a.mkv#t=10", "A copy.mkv");
        second.headers = vec![("Cookie".into(), "two".into())];
        let third = src("https://cdn.example/b.mkv", "B.mkv");
        let mut choices = SourceChoices::from_sources([first, second, third]);
        assert_eq!(choices.len(), 2);
        let a = choices.select(0).unwrap();
        assert_eq!(
            a.source.headers,
            vec![("Authorization".to_string(), "Bearer one".to_string())]
        );
        let b = choices.select(1).unwrap();
        assert!(b.source.headers.is_empty());
        assert_eq!(choices.current(), Some(1));
    }

    #[test]
    fn headers_that_cannot_be_sent_drop_the_entry() {
        let mut bad = src("https://cdn.example/a.mkv", "A.mkv");
        bad.headers = vec![("X-Key".into(), "one\r\nInjected: two".into())];
        assert!(SourceChoices::from_sources([bad]).is_empty());
    }

    #[test]
    fn current_follows_the_opened_link_and_next_walks_on() {
        let mut choices = SourceChoices::from_sources([
            src("https://cdn.example/a.mkv", "A.mkv"),
            src("https://cdn.example/b.mkv", "B.mkv"),
        ]);
        assert_eq!(choices.current(), None);
        assert_eq!(choices.next().unwrap().source.filename, "A.mkv");
        assert_eq!(choices.mark_current("https://cdn.example/b.mkv"), Some(1));
        assert!(choices.next().is_none());
        assert_eq!(choices.mark_current("https://other.example/x.mkv"), None);
        // Looking a row up for a switch leaves the mark alone.
        choices.mark_current("https://cdn.example/a.mkv");
        assert_eq!(choices.get(1).unwrap().source.filename, "B.mkv");
        assert_eq!(choices.current(), Some(0));
        assert!(choices.get(2).is_none());
    }

    #[test]
    fn labels_and_debug_never_carry_links_keys_or_headers() {
        let mut s = src(
            "https://user:pw@debrid.example/dl/ab12cd34ef56gh78ij90kl12/movie.mkv?token=SECRET",
            "",
        );
        s.headers = vec![("Authorization".into(), "Bearer SECRET".into())];
        s.addon = "https://addon.example/abc123def456ghi789jkl0/manifest.json".into();
        s.quality = None;
        let mut choices = SourceChoices::from_sources([s]);
        let row = &choices.rows()[0];
        assert_eq!(row.label, "Source 1");
        assert_eq!(row.detail, "movie.mkv");
        let choice = choices.select(0).unwrap();
        for text in [
            format!("{choices:?}"),
            format!("{choice:?}"),
            format!("{row:?}"),
            format!("{:?}", Box::new(choice.clone())),
        ] {
            assert!(!text.contains("SECRET") && !text.contains("://"), "{text}");
            assert!(
                !text.contains("ab12cd34") && !text.contains("pw@"),
                "{text}"
            );
        }
    }

    #[test]
    fn source_labels_read_quality_hdr_and_size() {
        let mut s = src("https://cdn.example/x", "Film.2024.2160p.WEB-DL.mkv");
        s.quality = Some("4K");
        s.hdr = Some("HDR10+");
        s.size_bytes = Some(5 * 1024 * 1024 * 1024);
        let row = &SourceChoices::from_sources([s]).rows()[0];
        assert_eq!(row.label, "4K · HDR10+ · 5.0 GiB");
        assert_eq!(row.detail, "Film.2024.2160p.WEB-DL.mkv");
    }

    #[test]
    fn token_like_file_names_fall_back_to_the_provider_name() {
        let s = src(
            "https://cdn.example/dl/9f8e7d6c5b4a39281706f5e4",
            "9f8e7d6c5b4a39281706f5e4d3c2b1a0",
        );
        assert_eq!(
            SourceChoices::from_sources([s]).rows()[0].detail,
            "Provider"
        );
        assert_eq!(safe_text("a\nb", 10).as_deref(), Some("a"));
        assert_eq!(safe_text("abcdefghij", 5).as_deref(), Some("abcd…"));
        assert!(safe_text("file.mkv?sig=1", 40).is_none());
    }

    /// Regression: a title with a question mark read as a link, and the player said "S1 E2" alone.
    #[test]
    fn an_episode_keeps_the_marks_in_its_name() {
        let called = |n: i64, title: String| Episode {
            title,
            ..ep(&format!("s1e{n}"), 1, n, "")
        };
        let names = ["Ti fidi di me?", "Crime & Punishment", "Token", "2 + 2 = 5"];
        let list = [1, 2, 3, 4].map(|n| called(n, names[n as usize - 1].to_owned()));
        let choices = EpisodeChoices::new(&list, "s1e1");
        for (i, name) in names.iter().enumerate() {
            let line = format!("S1 E{} · {name}", i + 1);
            assert_eq!(choices.choose(i).unwrap().line(), line);
            assert_eq!(choices.rows()[i].label, line);
        }
        let long = EpisodeChoices::new(&[called(1, "word ".repeat(40))], "s1e1");
        let title = long.choose(0).unwrap().title;
        assert!(title.ends_with('…') && title.chars().count() <= 80);
    }

    #[test]
    fn episodes_order_seasons_then_specials_and_dedup() {
        let list = [
            ep("s0e1", 0, 1, ""),
            ep("s2e1", 2, 1, ""),
            ep("s1e2", 1, 2, ""),
            ep("s1e1", 1, 1, ""),
            ep("s1e1", 1, 1, "dup"),
            ep("", 1, 3, ""),
        ];
        let choices = EpisodeChoices::new(&list, "s1e2");
        let rows = choices.rows();
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "S1 E1 · Title s1e1",
                "S1 E2 · Title s1e2",
                "S2 E1 · Title s2e1",
                "Special 1 · Title s0e1"
            ]
        );
        assert_eq!(choices.current(), Some(1));
        assert!(rows[1].selected);
        assert_eq!(choices.current_episode().unwrap().video_id, "s1e2");
        assert_eq!(choices.choose(3).unwrap().tag, "Special 1");
        let mut moved = choices.clone();
        assert_eq!(moved.mark_current("s2e1"), Some(2));
        assert!(moved.rows()[2].selected && !moved.rows()[1].selected);
        assert_eq!(moved.mark_current("gone"), None);
    }

    #[test]
    fn next_episode_crosses_seasons_but_not_into_or_out_of_specials() {
        let list = [
            ep("s1e1", 1, 1, "2020-01-01"),
            ep("s1e2", 1, 2, "2020-01-08"),
            ep("s2e1", 2, 1, "2021-01-01"),
            ep("s0e1", 0, 1, "2020-06-01"),
            ep("s0e2", 0, 2, "2020-07-01"),
        ];
        let next = |id| EpisodeChoices::new(&list, id).next(JAN_2030);
        assert_eq!(next("s1e1").unwrap().video_id, "s1e2");
        assert_eq!(next("s1e2").unwrap().video_id, "s2e1");
        assert!(next("s2e1").is_none());
        assert!(next("s0e1").is_none());
        assert!(next("missing").is_none());
    }

    #[test]
    fn next_episode_skips_what_has_not_aired() {
        let list = [
            ep("s1e1", 1, 1, "2020-01-01"),
            ep("s1e2", 1, 2, "2099-01-01"),
        ];
        assert!(EpisodeChoices::new(&list, "s1e1").next(JAN_2030).is_none());
    }

    #[test]
    fn current_episode_matches_across_catalog_id_prefixes() {
        let list = [
            ep("tt0903747:1:1", 1, 1, "2008-01-20"),
            ep("tt0903747:1:2", 1, 2, "2008-01-27"),
        ];
        let choices = EpisodeChoices::new(&list, "tmdb:1396:1:1");
        assert_eq!(choices.current(), Some(0));
        assert_eq!(
            choices.next(JAN_2030).map(|e| e.video_id),
            Some("tt0903747:1:2".into())
        );
    }

    #[test]
    fn clips_are_native_https_video_files_only() {
        let trailers = [
            trailer("https://cdn.example/t1.mp4"),
            trailer("https://cdn.example/t1.mp4"),
            trailer("http://cdn.example/plain.mp4"),
            trailer("https://www.youtube.com/watch?v=abcdefghijk"),
            trailer("https://youtu.be/clip.mp4"),
            trailer("https://cdn.example/page.html"),
            Trailer {
                youtube: Some("abcdefghijk".into()),
                url: None,
            },
            trailer("https://cdn.example/t2.WEBM"),
        ];
        let mut clips = ClipChoices::new(&trailers, Some("https://cdn.example/t1.mp4"));
        assert_eq!(clips.len(), 2);
        assert!(!clips.is_empty() && ClipChoices::default().is_empty());
        assert!(clips.has_alternatives());
        let rows = clips.rows();
        assert_eq!(rows[0].label, "Trailer 1");
        assert_eq!(rows[1].detail, "WEBM");
        assert!(rows[0].selected);
        let next = clips.next().unwrap();
        assert_eq!(next.url, "https://cdn.example/t2.WEBM");
        assert!(!format!("{next:?}").contains("cdn.example"));
        assert!(!format!("{clips:?}").contains("cdn.example"));
        assert_eq!(clips.get(1).unwrap().label, "Trailer 2");
        assert_eq!(clips.current(), Some(0));
        assert_eq!(clips.select(1).unwrap().label, "Trailer 2");
        assert!(clips.next().is_none());
        assert_eq!(clips.mark_current("https://cdn.example/t1.mp4#x"), Some(0));
        assert_eq!(clips.next().unwrap().label, "Trailer 2");
    }

    #[test]
    fn a_single_clip_is_the_trailer_and_offers_no_sheet() {
        let clips = ClipChoices::new(&[trailer("https://cdn.example/t.mov")], None);
        assert_eq!(clips.rows()[0].label, "Trailer");
        assert!(!clips.has_alternatives());
        assert!(clips.next().is_none());
    }

    /// Regression: the rows of "Deadpool & Wolverine" all read "Torrentio".
    #[test]
    fn a_release_is_named_whatever_signs_are_in_it() {
        for name in [
            "Deadpool.&.Wolverine.2024.2160p.mkv",
            "Fast & Furious (2009) [1080p].mkv",
            "Film.2020.1080p-GROUP@Site.mkv",
            "The.Token.2020.mkv",
        ] {
            let list = SourceChoices::from_sources([src("https://cdn.example/x", name)]);
            assert_eq!(list.rows()[0].detail, name);
        }
        for name in ["www.site.example.mkv", "film apikey=abc.mkv", "x?token=1"] {
            let list = SourceChoices::from_sources([src("https://cdn.example/x", name)]);
            assert!(!list.rows()[0].detail.contains("key="), "{name}");
        }
    }

    /// Regression: "Switch source" began again with the sources that had just failed.
    #[test]
    fn the_next_source_comes_after_those_that_failed() {
        let one = |n: usize| src(&format!("https://a.invalid/{n}.mkv"), &format!("{n}.mkv"));
        let mut list = SourceChoices::from_sources((0..7).map(one));
        list.set_current(0);
        let next = |l: &SourceChoices| l.next().map(|c| c.source.filename);
        assert_eq!(next(&list).as_deref(), Some("1.mkv"));
        list.tried_to(4);
        assert_eq!(next(&list).as_deref(), Some("5.mkv"));
        // Also once another one plays, and a shorter round does not take that back.
        list.set_current(2);
        list.tried_to(3);
        assert_eq!(next(&list).as_deref(), Some("5.mkv"));
        list.tried_to(6);
        assert!(next(&list).is_none());
    }
}
