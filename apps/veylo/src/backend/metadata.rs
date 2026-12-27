//! Artwork and metadata from outside the add-ons: posters, BetterPosters (charts, tagged posters,
//! fuller details), keyless ElfHosted metadata (cast portraits, logos, trailers, episode stills),
//! TVmaze, AniList/ani.zip and Wikidata/Wikipedia (open.rs). No API keys required.
use super::*;

// ---------------------------------------------------------------- posters

pub(super) static BETTER_POSTERS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Poster images in order of preference: BetterPosters (by IMDb id, rating, genre and
/// 4K/1080p/Dolby quality badges), then the add-on's own poster (Cinemeta for most titles),
/// then the backdrop. A failing image moves on to the next one.
pub fn posters(m: &Media) -> Vec<String> {
    // Only a well-formed IMDb id ("tt" and digits) is ever put into an image URL.
    let imdb = imdb_of(m);
    let mut out = Vec::new();
    if BETTER_POSTERS.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(id) = &imdb {
            out.push(format!(
                "https://btttr.cc/poster-q/imdb/poster-default/{id}.jpg"
            ));
        }
    }
    out.push(m.poster.clone());
    // Cinemeta's image service has a poster for nearly every IMDb title; try high-res first.
    if let Some(id) = &imdb {
        out.push(format!(
            "https://images.metahub.space/poster/large/{id}/img"
        ));
        out.push(format!(
            "https://images.metahub.space/poster/medium/{id}/img"
        ));
    }
    out.push(m.background.clone());
    out.retain(|u| !u.is_empty());
    let mut seen = HashSet::new();
    out.retain(|u| seen.insert(u.clone()));
    out
}

// ---------------------------------------------------------------- BetterPosters

/// BetterPosters (btttr.cc) is a public Stremio add-on: Trakt and TMDB charts, metadata and the
/// tagged posters. Veylo reads it directly, with a short timeout, and never installs it: its
/// titles keep Cinemeta as their add-on, so the Library, history and sources stay keyed as
/// before, and Cinemeta answers whenever BetterPosters is slow or down. "Add-on" in Settings
/// turns all of it off.
pub(super) const BP_BASE: &str = "https://btttr.cc";
/// Home row keys that are BetterPosters charts.
pub(super) const BP_ROW: &str = "betterposters|";
/// The "today" charts (TMDB's most watched today) are Top 10 shelves.
pub(super) const BP_CHARTS: [(&str, &str, &str); 7] = [
    ("movie", "trakt-trending", word!("Trending movies")),
    ("series", "trakt-trending", word!("Trending series")),
    ("movie", "tmdb-today", word!("Top 10 movies today")),
    ("series", "tmdb-today-shows", word!("Top 10 series today")),
    ("movie", "trakt-popular", word!("Popular movies")),
    ("series", "trakt-popular", word!("Popular series")),
    ("movie", "tmdb-top", word!("Top rated movies")),
];
pub(super) fn bp_ranked(id: &str) -> bool {
    id.starts_with("tmdb-today")
}

pub fn better_posters_on() -> bool {
    BETTER_POSTERS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The titles of one of BetterPosters' charts, by its `path`.
pub(super) async fn bp_chart(path: String) -> Option<Answer> {
    answers::answer(format!("{BP_BASE}/catalog/{path}"), answers::LIST).await
}

/// A chart's titles as Cinemeta titles (`origin`): only IMDb ids, which Cinemeta also serves.
/// The rating a chart gives as IMDb's is TMDB's (7.5 where IMDb says 7.8, and 0.4 to 0.9 away on
/// average; the title's own details have the right one): it goes by its own name, and nobody sees
/// one number turn into another.
pub(super) fn bp_titles(v: &Value, origin: &str) -> Vec<Media> {
    let named = |m: &Value| {
        let mut m = m.clone();
        if let Some(rating) = m.as_object_mut().and_then(|m| m.remove("imdbRating")) {
            m["tmdbRating"] = rating;
        }
        m
    };
    v["metas"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| valid_imdb(&s(m, "id")))
        .filter_map(|m| Media::from_json(&named(m), origin))
        .scan(HashSet::new(), |seen, m| {
            Some(seen.insert(m.key()).then_some(m))
        })
        .flatten()
        .collect()
}

/// BetterPosters' details of a film or series with an IMDb id (under `meta`).
pub(super) async fn bp_meta(m: &Media) -> Option<Answer> {
    if !better_posters_on() || !matches!(m.kind.as_str(), "movie" | "series") {
        return None;
    }
    let id = imdb_of(m)?;
    // A new title's rating changes from day to day.
    let rule = if ratings::is_new(m) {
        answers::AIRING
    } else {
        answers::TITLE
    };
    let said = answers::answer(format!("{BP_BASE}/meta/{}/{id}.json", m.kind), rule).await?;
    said["meta"].is_object().then_some(said)
}

pub(super) fn filled(v: &Value) -> bool {
    !(v.is_null()
        || v.as_str().is_some_and(|t| t.trim().is_empty())
        || v.as_array().is_some_and(Vec::is_empty))
}

/// The add-on's metadata with BetterPosters' laid over it: BetterPosters wins where it has a
/// value, its trailers and credits come first, and the add-on's episode list stays (its ids
/// find sources and keep watched marks) with BetterPosters' titles, stills and synopses on it.
pub(super) fn merge_meta(mut meta: Value, bp: Option<&Value>) -> Value {
    let Some(bp) = bp.filter(|b| b.is_object()) else {
        return meta;
    };
    if !meta.is_object() {
        return bp.clone();
    }
    let new = ratings::details_new(&meta);
    for key in [
        "logo",
        "runtime",
        "imdbRating",
        "released",
        "country",
        "description",
        "genres",
        "director",
        "cast",
        "writer",
    ] {
        // Each has the rating right for some titles (see `ratings`). The add-on's countries begin
        // with the title's own; BetterPosters has one, which may be any ("Mexico" for the American
        // True Detective).
        let told = filled(&meta[key]) && (key == "country" || key == "imdbRating" && !new);
        if let Some(v) = bp.get(key).filter(|v| filled(v) && !told) {
            meta[key] = v.clone();
        }
    }
    for key in ["trailers", "trailerStreams", "links"] {
        let mut list: Vec<Value> = bp[key].as_array().cloned().unwrap_or_default();
        list.extend(meta[key].as_array().cloned().unwrap_or_default());
        if !list.is_empty() {
            meta[key] = Value::Array(list);
        }
    }
    let episodes: HashMap<String, &Value> = bp["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| (s(e, "id"), e))
        .collect();
    match meta["videos"].as_array_mut().filter(|v| !v.is_empty()) {
        Some(videos) => {
            for e in videos {
                if let Some(b) = episodes.get(&s(e, "id")) {
                    for key in ["title", "thumbnail", "overview"] {
                        if let Some(v) = b.get(key).filter(|v| filled(v)) {
                            e[key] = v.clone();
                        }
                    }
                }
            }
        }
        None => {
            if !episodes.is_empty() {
                meta["videos"] = bp["videos"].clone();
            }
        }
    }
    meta
}

pub(super) static IDENTS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
const IDENTS_CACHE_FILE: &str = "idents-v1.json";

fn idents_cache() -> &'static Mutex<HashMap<String, bool>> {
    IDENTS.get_or_init(|| {
        let map = BACKEND
            .get()
            .and_then(|b| std::fs::read_to_string(b.data_dir.join(IDENTS_CACHE_FILE)).ok())
            .and_then(|t| serde_json::from_str::<HashMap<String, bool>>(&t).ok())
            .unwrap_or_default();
        Mutex::new(map)
    })
}

/// The studio logos that read as white idents: transparent around the mark. A logo printed on its
/// own solid background would turn into a white box, so it is left out. Persisted across launches.
pub async fn idents(studios: Vec<Studio>) -> Vec<Studio> {
    let cache = idents_cache();
    let mut results: Vec<Option<Studio>> = vec![None; studios.len()];
    let mut pending = Vec::new();
    for (i, st) in studios.into_iter().enumerate() {
        let known = cache.lock().ok().and_then(|c| c.get(&st.logo).copied());
        match known {
            Some(true) => results[i] = Some(st),
            Some(false) => {}
            None => pending.push((i, st)),
        }
    }
    if !pending.is_empty() {
        let checked = on_runtime(async move {
            let mut jobs = tokio::task::JoinSet::new();
            for (i, st) in pending {
                jobs.spawn(async move {
                    let probe = st
                        .logo
                        .replace("/w500/", "/w92/")
                        .replace("/w300/", "/w92/")
                        .replace("/w185/", "/w92/")
                        .replace("?width=360", "?width=92");
                    let ok = transparent_edges_inner(probe).await;
                    (i, st, ok)
                });
            }
            let mut done = Vec::new();
            while let Some(res) = jobs.join_next().await {
                if let Ok(item) = res {
                    done.push(item);
                }
            }
            done
        })
        .await
        .unwrap_or_default();
        let mut snapshot: Option<String> = None;
        if let Ok(mut c) = cache.lock() {
            let mut changed = false;
            for (_, st, ok) in &checked {
                // Only cache definite decode verdicts; transient network errors retry next visit.
                if let Some(verdict) = *ok {
                    cache_insert(&mut c, 500, st.logo.clone(), verdict);
                    changed = true;
                }
            }
            if changed {
                snapshot = serde_json::to_string(&*c).ok();
            }
        }
        if let Some(text) = snapshot {
            if let Some(b) = BACKEND.get() {
                write_soon(b.data_dir.join(IDENTS_CACHE_FILE), text);
            }
        }
        for (i, st, ok) in checked {
            if ok == Some(true) {
                results[i] = Some(st);
            }
        }
    }
    results.into_iter().flatten().collect()
}

/// Whether the logo is a mark on see-through ground: a transparent corner, and ink over less than
/// about half of it (a solid plate with rounded corners is not an ident).
async fn transparent_edges_inner(url: String) -> Option<bool> {
    const MAX_LOGO_BYTES: usize = 2 * 1024 * 1024;
    let mut resp = backend()
        .http
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_LOGO_BYTES as u64)
    {
        return Some(false);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_LOGO_BYTES {
            return Some(false);
        }
        bytes.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let corner = [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)]
            .iter()
            .any(|&(x, y)| img.get_pixel(x, y)[3] < 128);
        let ink = img.pixels().filter(|p| p[3] >= 128).count() as f64 / (w as f64 * h as f64);
        Some(corner && ink < 0.55)
    })
    .await
    .ok()
    .flatten()
}

/// Its place in BetterPosters' "today" chart (TMDB's most watched today; 1 is the top), if it is in it.
pub async fn today_rank(m: &Media) -> Option<u64> {
    if !better_posters_on() {
        return None;
    }
    let id = imdb_of(m)?;
    let chart = if m.kind == "series" {
        "series/tmdb-today-shows.json"
    } else {
        "movie/tmdb-today.json"
    };
    let v = bp_chart(chart.into()).await?;
    v["metas"]
        .as_array()?
        .iter()
        .find(|x| s(x, "id") == id)
        .and_then(|x| x["_rank"].as_u64())
}

/// A logo by its lighter address: fanart.tv keeps the same drawing 400 pixels wide in 18 KB, where
/// the one it is named by is 800 wide and close to a megabyte.
fn light_logo(url: String) -> String {
    const FANART: &str = "https://assets.fanart.tv/";
    match url
        .strip_prefix(FANART)
        .and_then(|r| r.strip_prefix("fanart/"))
    {
        Some(name) => format!("{FANART}bigpreview/{name}"),
        None => url,
    }
}

/// Without a TMDB key, BetterPosters lends the same TMDB backdrop, logo and trailers.
pub(super) async fn bp_artwork(m: &Media) -> Option<Artwork> {
    let said = bp_meta(m).await?;
    let meta = &said["meta"];
    let art = Artwork {
        genres: meta["genres"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(crate::picks_rules::canonical_genre)
            .collect(),
        backdrop: Some(s(meta, "background")).filter(|u| u.starts_with("https://")),
        logo: Some(s(meta, "logo")).filter(|u| u.starts_with("https://")),
        rating: ratings::told(meta),
        trailers: meta["trailers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| s(t, "source"))
            .filter(|k| !k.is_empty())
            .collect(),
        ..Artwork::default()
    };
    (art.backdrop.is_some() || art.logo.is_some()).then_some(art)
}

// ---------------------------------------------------------------- keyless ElfHosted metadata

/// Wide artwork and production details merged across BetterPosters, ElfHosted, TVmaze, AniList
/// and Wikidata. Empty fields fall back to the add-on's (Metahub) images.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Artwork {
    pub genres: Vec<String>,
    pub backdrop: Option<String>,
    /// True only when `backdrop` comes from a verified clean / ad-free source.
    pub backdrop_clean: bool,
    pub logo: Option<String>,
    pub poster: Option<String>,
    /// YouTube trailers and teasers (video keys), best first.
    pub trailers: Vec<String>,
    /// Additional official frames, tagline, cast with photos and parts, key crew, studio and
    /// network logos, certificate, original language, season posters and videos.
    pub stills: Vec<String>,
    pub tagline: Option<String>,
    pub cast: Vec<Person>,
    /// Key crew by job ("Directed by", "Created by", "Written by", "Music by", "Cinematography by"),
    /// at most three each, with their photos where known.
    pub crew: Vec<(String, Vec<Person>)>,
    pub studios: Vec<Studio>,
    pub certificate: Option<String>,
    pub language: Option<String>,
    /// ISO 639-1 original language code (e.g. "en", "ko", "ja", "it") for autoplay fallback.
    pub original_language: Option<String>,
    /// Original and localized alternate titles (e.g. "Scontrarsi a Natale") for autoplay matching.
    pub alt_titles: Vec<String>,
    /// Expected movie/episode duration in seconds, for pre-probe bitrate and trailer rejection.
    pub runtime_secs: Option<f64>,
    pub season_posters: HashMap<i64, String>,
    pub videos: Vec<Video>,
    /// IMDb's rating.
    pub rating: Option<String>,
    /// The title and synopsis in the interface's language, when that is not the catalogs' English.
    pub title: Option<String>,
    pub overview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Person {
    pub name: String,
    pub role: String,
    pub photo: Option<String>,
    pub tvmaze_id: Option<i64>,
    pub wikidata_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Studio {
    pub name: String,
    pub logo: String,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Video {
    pub youtube: String,
    pub name: String,
    pub kind: String,
    pub official: bool,
}

const ELFHOSTED_BASE: &str = "https://tmdb.elfhosted.com";
/// The add-on's own option (`{"language":"it-IT"}` in its address) that has it answer in Italian:
/// name, synopsis, logo, trailers and a series' episodes.
const ELFHOSTED_ITALIAN: &str = "/%7B%22language%22%3A%22it-IT%22%7D";
pub(super) static ARTWORK: OnceLock<Mutex<HashMap<String, Artwork>>> = OnceLock::new();

/// An IMDb id safe to put in a URL path or query: "tt" and 1-10 digits, nothing else.
pub(super) fn valid_imdb(id: &str) -> bool {
    id.len() > 2
        && id.len() <= 12
        && id.starts_with("tt")
        && id[2..].bytes().all(|b| b.is_ascii_digit())
}

/// The title's IMDb id when it has a well-formed one (its own id, else the add-on's `imdb_id`):
/// the only way an id reaches a URL, so a crafted id ("tt1/../x", "tt1?key=") never does.
pub(super) fn imdb_of(m: &Media) -> Option<String> {
    let first = |id: &str| id.split(':').next().unwrap_or(id).to_owned();
    Some(first(&m.id)).filter(|id| valid_imdb(id)).or_else(|| {
        m.raw["imdb_id"]
            .as_str()
            .map(first)
            .filter(|id| valid_imdb(id))
    })
}

/// Same as `imdb_of`: kept under the name the scrapers in open.rs use.
pub(super) fn checked_imdb(m: &Media) -> Option<String> {
    imdb_of(m)
}

/// Downscale oversized `/original/` TMDB image URLs to a crisp WebView-friendly size.
fn sized_tmdb_img(url: &str, size: &str) -> String {
    if url.contains("image.tmdb.org/t/p/original/") {
        url.replacen("/original/", &format!("/{size}/"), 1)
    } else {
        url.to_owned()
    }
}

/// Parse runtime strings like `"2h47min"`, `"166 min"`, `"45min"`, or `"1h 32m"` into seconds.
pub(super) fn parse_runtime_secs(raw: &str) -> Option<f64> {
    let lower = raw.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut mins: u64 = 0;
    let mut cur: u64 = 0;
    let mut saw_digit = false;
    let mut saw_unit = false;
    for ch in lower.chars() {
        if let Some(d) = ch.to_digit(10) {
            cur = cur.saturating_mul(10).saturating_add(u64::from(d));
            saw_digit = true;
        } else if ch == 'h' && saw_digit {
            mins = mins.saturating_add(cur.saturating_mul(60));
            cur = 0;
            saw_digit = false;
            saw_unit = true;
        } else if ch == 'm' && saw_digit {
            mins = mins.saturating_add(cur);
            cur = 0;
            saw_digit = false;
            saw_unit = true;
        }
    }
    if saw_digit && !saw_unit {
        mins = mins.saturating_add(cur);
    }
    (mins > 0 && mins <= 600).then(|| (mins * 60) as f64)
}

/// The address of ElfHosted's keyless TMDB add-on for a title, in the interface's language. One
/// answer of 3 to 5 KB (compressed) has all that a page shows first: the synopsis and the logo in
/// that language, the picture, the cast with their photos, the certificate, IMDb's rating of a
/// title that is not new.
fn elfhosted_address(kind: &str, imdb: &str) -> Option<String> {
    if !matches!(kind, "movie" | "series") || !valid_imdb(imdb) {
        return None;
    }
    let option = if crate::lang::italian() {
        ELFHOSTED_ITALIAN
    } else {
        ""
    };
    // The address is what the answer is kept under: each language has its own.
    Some(format!("{ELFHOSTED_BASE}{option}/meta/{kind}/{imdb}.json"))
}
/// What it answers for a title (under `meta`).
pub(super) async fn elfhosted_meta(kind: &str, imdb: &str) -> Option<Answer> {
    // A series gets new episodes, whose names are in here.
    let rule = if kind == "series" {
        answers::AIRING
    } else {
        answers::TITLE
    };
    let said = answers::answer(elfhosted_address(kind, imdb)?, rule).await?;
    said["meta"].is_object().then_some(said)
}

/// The most titles of a kind taken from one of TMDB's answers.
const FOUND: usize = 10;
/// The films and series TMDB has by these words, through the same keyless add-on: for what neither
/// the index inside the app nor the catalogs know. Each is a title as Cinemeta tells it, by its
/// IMDb number, so that it is saved, played and its sources are found like any other; what TMDB
/// calls it in the interface's language is learned beside it.
pub async fn tmdb_search(words: String) -> Vec<Media> {
    if words.chars().count() < 3 {
        return vec![];
    }
    let (films, series) = tokio::join!(tmdb_found("movie", &words), tmdb_found("series", &words));
    let films = films.into_iter().map(|t| ("movie", t));
    let titles = films.chain(series.into_iter().map(|t| ("series", t)));
    let mut set = tokio::task::JoinSet::new();
    for (place, (kind, (imdb, entry))) in titles.enumerate() {
        set.spawn(async move { (place, tmdb_title(kind, imdb, entry).await) });
    }
    let mut found: Vec<(usize, Media)> = vec![];
    while let Some(done) = set.join_next().await {
        if let Ok((place, Some(m))) = done {
            found.push((place, m));
        }
    }
    found.sort_by_key(|(place, _)| *place);
    found.into_iter().map(|(_, m)| m).collect()
}
async fn tmdb_title(kind: &'static str, imdb: String, mut entry: Value) -> Option<Media> {
    if let Some(m) = crate::atlas::entry(&imdb) {
        return Some(m);
    }
    let name = s(&entry, "name");
    if crate::lang::italian() {
        local::learn(&imdb, &name);
    }
    // Picks' model reads the stories of the titles somebody keeps, and TMDB's may not go into one.
    // The title's page asks for its story by itself.
    if let Some(entry) = entry.as_object_mut() {
        entry.remove("description");
    }
    let ask = json!({"op":"meta","type":kind,"id":imdb,"addon_url":CINEMETA});
    let known = match tokio::time::timeout(Duration::from_secs(4), exec(ask)).await {
        Ok(Ok(v)) => v.get("meta").filter(|m| !s(m, "name").is_empty()).cloned(),
        _ => None,
    };
    Media::from_json(
        &with_both_names(known.unwrap_or(entry), kind, &imdb, &name),
        CINEMETA,
    )
}
/// An entry under its IMDb number, with TMDB's name for it kept beside its own: releases go by
/// either.
fn with_both_names(mut entry: Value, kind: &str, imdb: &str, name: &str) -> Value {
    entry["id"] = json!(imdb);
    entry["type"] = json!(kind);
    if s(&entry, "original_title").is_empty() && s(&entry, "name") != name {
        entry["original_title"] = json!(name);
    }
    entry
}
/// The IMDb numbers and entries of one kind of title that TMDB finds by these words.
async fn tmdb_found(kind: &str, words: &str) -> Vec<(String, Value)> {
    let option = if crate::lang::italian() {
        ELFHOSTED_ITALIAN
    } else {
        ""
    };
    let words = people::in_address(words);
    let url = format!("{ELFHOSTED_BASE}{option}/catalog/{kind}/tmdb.search/search={words}.json");
    let answer = answers::answer(url, answers::WORDS).await;
    answer.map_or(vec![], |a| found_titles(&a))
}
fn found_titles(answer: &Value) -> Vec<(String, Value)> {
    answer["metas"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let imdb = s(m, "imdb_id");
            let known = valid_imdb(&imdb) && !s(m, "name").is_empty();
            let left_out = imdb_number(&imdb).is_some_and(crate::atlas::left_out);
            (known && !left_out).then(|| (imdb, m.clone()))
        })
        .take(FOUND)
        .collect()
}

/// TMDB's Italian name of a genre in English, which the app's rules know; others as they are.
fn tmdb_genre(name: &str) -> &str {
    match name {
        "Azione" => "Action",
        "Avventura" => "Adventure",
        "Animazione" => "Animation",
        "Commedia" => "Comedy",
        "Documentario" => "Documentary",
        "Dramma" => "Drama",
        "Famiglia" => "Family",
        "Fantascienza" => "Science Fiction",
        "Guerra" => "War",
        "Mistero" => "Mystery",
        "Musica" => "Music",
        "Storia" => "History",
        "televisione film" | "Film TV" => "TV Movie",
        other => other,
    }
}

/// Parse an ElfHosted `/meta/{kind}/{imdb}.json` object into Veylo's `Artwork` model.
pub(super) fn parse_elfhosted_artwork(meta: &Value) -> Artwork {
    let url_of = |key: &str, size: &str| {
        Some(s(meta, key))
            .filter(|u| u.starts_with("https://"))
            .map(|u| sized_tmdb_img(&u, size))
    };
    // TMDB draws its vector logos as pictures too, under the same name.
    let logo = url_of("logo", "w500").map(|u| match u.strip_suffix(".svg") {
        Some(name) if u.contains("image.tmdb.org") => format!("{name}.png"),
        _ => light_logo(u),
    });
    let said = |key: &str| Some(s(meta, key)).filter(|t| crate::lang::italian() && !t.is_empty());
    let genres: Vec<String> = meta["genres"]
        .as_array()
        .or_else(|| meta["genre"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|g| crate::picks_rules::canonical_genre(tmdb_genre(g)))
        .collect();
    let trailers: Vec<String> = meta["trailers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| s(t, "source"))
        .filter(|k| !k.is_empty())
        .collect();
    let videos: Vec<Video> = meta["trailers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let youtube = s(t, "source");
            if youtube.is_empty() {
                return None;
            }
            let kind = Some(s(t, "type"))
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| "Trailer".into());
            let name = Some(s(t, "name"))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| kind.clone());
            Some(Video {
                youtube,
                name,
                kind,
                official: true,
            })
        })
        .take(12)
        .collect();
    let cast: Vec<Person> = meta["app_extras"]["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .take(15)
        .filter_map(|c| {
            let name = s(c, "name");
            if name.is_empty() {
                return None;
            }
            let role = s(c, "character");
            let photo = Some(s(c, "photo")).filter(|u| u.starts_with("https://"));
            Some(Person {
                name,
                role,
                photo,
                ..Default::default()
            })
        })
        .collect();
    let mut crew: Vec<(String, Vec<Person>)> = Vec::new();
    for (field_name, label) in [("director", "Directed by"), ("writer", "Written by")] {
        let people: Vec<Person> = meta[field_name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .take(3)
            .map(|name| Person {
                name: name.to_owned(),
                ..Default::default()
            })
            .collect();
        if !people.is_empty() {
            crew.push((label.to_owned(), people));
        }
    }
    let certificate = Some(s(meta, "ageRating")).filter(|c| !c.is_empty() && c.len() <= 10);
    let runtime_secs = parse_runtime_secs(&s(meta, "runtime"));
    Artwork {
        genres,
        title: said("name"),
        overview: said("description"),
        backdrop: url_of("background", "w1280"),
        logo,
        poster: url_of("poster", "w780"),
        rating: ratings::told(meta),
        trailers,
        cast,
        crew,
        certificate,
        runtime_secs,
        videos,
        ..Artwork::default()
    }
}

/// BetterPosters' logo and trailers are the English ones: what ElfHosted has in the interface's
/// language goes before them.
fn in_words(bp: Option<Artwork>, elf: Option<&Artwork>) -> Option<Artwork> {
    let mut art = bp?;
    if let Some(elf) = elf.filter(|_| crate::lang::italian()) {
        if elf.logo.is_some() {
            art.logo = elf.logo.clone();
        }
        let english = std::mem::take(&mut art.trailers);
        art.trailers = elf.trailers.clone();
        for t in english {
            if !art.trailers.contains(&t) {
                art.trailers.push(t);
            }
        }
    }
    Some(art)
}

/// Keyless ElfHosted artwork & production metadata (backdrop, logo, cast portraits, trailers,
/// age rating, runtime); cached for the session.
pub async fn elfhosted_artwork(m: &Media) -> Option<Artwork> {
    let imdb = imdb_of(m)?;
    let kind = if m.kind == "movie" {
        "movie"
    } else if m.kind == "series" {
        "series"
    } else {
        return None;
    };
    let cache = ARTWORK.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok()?.get(&imdb).cloned() {
        return Some(hit);
    }
    let said = elfhosted_meta(kind, &imdb).await?;
    let art = parse_elfhosted_artwork(&said["meta"]);
    if let Some(name) = &art.title {
        super::local::learn(&imdb, name);
    }
    if let Ok(mut c) = cache.lock() {
        cache_insert(&mut c, 800, imdb, art.clone());
    }
    Some(art)
}

/// Free keyless artwork for a title across the whole app (Home, Library, Picks, Related):
/// BetterPosters (and TVmaze untouched originals for series) come first; keyless ElfHosted runs
/// in parallel and fills any gaps (cast portraits, logos, backdrops, trailers, runtime).
pub async fn artwork(m: &Media) -> Option<Artwork> {
    let (bp, elf) = tokio::join!(bp_artwork(m), elfhosted_artwork(m));
    let bp = in_words(bp, elf.as_ref());
    let free = match bp {
        Some(art) if art.backdrop.is_some() => Some(art),
        other => match tvmaze_backdrop_artwork(m).await {
            Some(tv) => Some(with_extras(other.unwrap_or_default(), tv)),
            None => other,
        },
    };
    match (free, elf) {
        (Some(f), Some(e)) => Some(with_extras(f, e)),
        (Some(f), None) => Some(f),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

/// Hero artwork kept per title: when it was made, and whether it is degraded (a source was
/// down, or there was no backdrop yet). Complete artwork is kept 30 minutes; a degraded one
/// only 90 seconds, so a slow or failed source is asked again soon.
type ArtEntry = (std::time::Instant, bool, Artwork);
static TITLE_ART_CACHE: OnceLock<Mutex<HashMap<String, ArtEntry>>> = OnceLock::new();
/// What was put together with BetterPosters on (or off) is not for the other choice.
pub(super) fn clear_title_artwork_cache() {
    if let Some(Ok(mut c)) = TITLE_ART_CACHE.get().map(|c| c.lock()) {
        c.clear();
    }
}
const TITLE_ART_TTL: Duration = Duration::from_secs(30 * 60);
const TITLE_ART_DEGRADED_TTL: Duration = Duration::from_secs(90);

/// The language on screen changed: what was kept in the old one is asked for again.
pub fn forget_worded() {
    answers::let_go();
    clear_title_meta_cache();
    if let Some(Ok(mut c)) = TITLE_ART_CACHE.get().map(|c| c.lock()) {
        c.clear();
    }
    if let Some(Ok(mut c)) = ARTWORK.get().map(|c| c.lock()) {
        c.clear();
    }
}

fn art_entry_fresh(entry: &ArtEntry) -> bool {
    entry.0.elapsed()
        < if entry.1 {
            TITLE_ART_DEGRADED_TTL
        } else {
            TITLE_ART_TTL
        }
}

/// Synchronously read cached title hero artwork from this session so re-opening a title paints
/// its clean backdrop, logo, tagline, and videos on Frame 0 with zero loading state.
pub fn cached_title_artwork(m: &Media) -> Option<Artwork> {
    let cache = TITLE_ART_CACHE.get()?.lock().ok()?;
    cache
        .get(&m.key())
        .filter(|e| art_entry_fresh(e))
        .map(|(_, _, art)| art.clone())
}

/// Synchronously read cached card artwork (Home Tonight's pick, Library week cards, Picks duel)
/// from session caches so returning to a screen paints artwork on Frame 0.
pub fn cached_artwork(m: &Media) -> Option<Artwork> {
    if let Some(hit) = cached_title_artwork(m) {
        return Some(hit);
    }
    let imdb = imdb_of(m)?;
    ARTWORK.get()?.lock().ok()?.get(&imdb).cloned()
}

/// How long the service that has a title's words may take before the other is asked too.
const WORDS_WAIT: Duration = Duration::from_millis(1200);
/// How long the words that are here wait for the rating of a new title.
const RATING_WAIT: Duration = Duration::from_millis(250);
/// What `first` gives, and what `second`, asked at the same time, gives by then or a little later.
async fn with_grace<A, B>(
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
    grace: Duration,
) -> (A, Option<B>) {
    tokio::pin!(first, second);
    let mut b = None;
    let a = loop {
        tokio::select! {
            a = &mut first => break a,
            v = &mut second, if b.is_none() => b = Some(v),
        }
    };
    if b.is_none() {
        b = tokio::time::timeout(grace, &mut second).await.ok();
    }
    (a, b)
}
/// BetterPosters' and ElfHosted's artwork, and whether BetterPosters was asked. In Italian one
/// answer of ElfHosted's has everything but a new title's rating: the other is asked for that, and
/// when the first is slow or has a gap. In English they are asked together, BetterPosters being
/// the quicker one.
async fn in_words_first(m: &Media) -> (Option<Artwork>, Option<Artwork>, bool) {
    if !crate::lang::italian() {
        let (bp, elf) = tokio::join!(bp_artwork(m), elfhosted_artwork(m));
        return (bp, elf, true);
    }
    if ratings::is_new(m) {
        let (elf, bp) = with_grace(elfhosted_artwork(m), bp_artwork(m), RATING_WAIT).await;
        return (bp.flatten(), elf, true);
    }
    let elf = elfhosted_artwork(m);
    tokio::pin!(elf);
    match tokio::time::timeout(WORDS_WAIT, &mut elf).await {
        Ok(Some(e)) if e.backdrop.is_some() && e.logo.is_some() => (None, Some(e), false),
        Ok(e) => (bp_artwork(m).await, e, true),
        Err(_) => {
            let (bp, elf) = tokio::join!(bp_artwork(m), elf);
            (bp, elf, true)
        }
    }
}

/// Fast title hero artwork: BetterPosters and keyless ElfHosted, without waiting on slower
/// TVmaze/AniList/Wikidata calls. Their answers are kept on disk, so a title seen before has it in
/// a few milliseconds.
pub async fn title_artwork_fast(m: &Media) -> Option<Artwork> {
    if let Some(hit) = cached_title_artwork(m) {
        return Some(hit);
    }
    let (bp, elf, asked) = in_words_first(m).await;
    // One source missing (when BetterPosters was asked, it is expected to answer) is a degraded
    // answer.
    let mut degraded = elf.is_none() || (asked && better_posters_on() && bp.is_none());
    let rating = |a: &Option<Artwork>| a.as_ref().and_then(|a| a.rating.clone());
    let rating = ratings::right(
        ratings::is_new(m),
        ratings::told(&m.raw),
        rating(&bp),
        rating(&elf),
    );
    let bp = in_words(bp, elf.as_ref());
    let mut out = match (bp, elf) {
        (Some(f), Some(e)) => Some(with_extras(f, e)),
        (Some(f), None) => Some(f),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    };
    // A second frame via Metahub (usually a distinct textless backdrop from BetterPosters).
    if let Some(ref mut art) = out {
        art.rating = rating;
        if art.stills.is_empty() && art.backdrop.is_some() {
            if let Some(imdb) = imdb_of(m) {
                let metahub = format!("https://images.metahub.space/background/medium/{imdb}/img");
                if art.backdrop.as_deref() != Some(metahub.as_str()) {
                    art.stills.push(metahub);
                }
            }
        }
    }
    if let Some(ref art) = out {
        degraded |= art.backdrop.is_none();
        if let Ok(mut c) = TITLE_ART_CACHE.get_or_init(Default::default).lock() {
            c.retain(|_, e| art_entry_fresh(e));
            cache_insert(
                &mut c,
                400,
                m.key(),
                (std::time::Instant::now(), degraded, art.clone()),
            );
        }
    }
    out
}

/// Popular, well-rated titles for a genre, type, style and years, as Cinemeta titles (IMDb ids)
/// so they open and play like any other. Fully keyless via Cinemeta's ranked catalogs.
pub async fn discover_candidates(
    selected_genres: Vec<String>,
    kind: Option<String>,
    style: Style,
    from: Option<i32>,
    to: Option<i32>,
    pages: Vec<u32>,
) -> Vec<Media> {
    cinemeta_candidates(selected_genres, kind, style, from, to, pages).await
}

pub(super) fn tvmaze_genres(s: &Value) -> Vec<String> {
    let mut genres: Vec<String> = s["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|g| {
            if g == "Science-Fiction" {
                "Sci-Fi".to_owned()
            } else {
                g.to_owned()
            }
        })
        .collect();
    // TVmaze classifies animation in the show's TYPE, often not its genres (e.g. Simpsons).
    if s["type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("animation") || t.eq_ignore_ascii_case("anime"))
        && !genres.iter().any(|g| g.eq_ignore_ascii_case("animation"))
    {
        genres.push("Animation".into());
    }
    genres
}

/// Episode stills for one season: episode number -> high-resolution image URL.
/// Free keyless sources ALWAYS come first: TVmaze untouched originals (all series), then
/// ARM + ani.zip TVDB screencaps (for animated series), then keyless ElfHosted stills for any
/// remaining missing episodes.
pub async fn season_stills(m: &Media, season: i64) -> HashMap<i64, String> {
    let (mut out, anime) = tokio::join!(tvmaze_stills(m, season), anime_stills(m, season));
    for (ep, url) in anime {
        out.entry(ep).or_insert(url);
    }
    if m.kind != "series" {
        return out;
    }
    let Some(imdb) = imdb_of(m) else { return out };
    let Some(said) = elfhosted_meta("series", &imdb).await else {
        return out;
    };
    for e in said["meta"]["videos"].as_array().into_iter().flatten() {
        if e["season"].as_i64() != Some(season) {
            continue;
        }
        let num = e["episode"].as_i64().or_else(|| e["number"].as_i64());
        let thumb = e["thumbnail"]
            .as_str()
            .filter(|u| u.starts_with("https://"));
        if let (Some(num), Some(thumb)) = (num, thumb) {
            out.entry(num)
                .or_insert_with(|| sized_tmdb_img(thumb, "w780"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmdb_finds_titles_by_their_imdb_numbers() {
        let answer = json!({"metas": [
            {"id": "tmdb:110283", "imdb_id": "tt6864602", "name": "Mare Fuori", "type": "series"},
            {"id": "tmdb:1", "name": "No number of its own"},
            {"id": "tmdb:2", "imdb_id": "tt0000002; drop", "name": "Not a number"},
            {"id": "tmdb:3", "imdb_id": "tt0076749", "name": "Left out"},
        ]});
        let found = found_titles(&answer);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "tt6864602");
        assert!(found_titles(&Value::Null).is_empty());
        // Cinemeta's name stays the title's own; TMDB's is one its releases may go by.
        let known = json!({"id": "tt6864602", "name": "The Sea Beyond", "releaseInfo": "2020-"});
        let both = with_both_names(known, "series", "tt6864602", "Mare Fuori");
        let m = Media::from_json(&both, CINEMETA).unwrap();
        assert_eq!((m.id.as_str(), m.kind.as_str()), ("tt6864602", "series"));
        assert_eq!(m.name, "The Sea Beyond");
        assert_eq!(m.raw["original_title"], "Mare Fuori");
        // Unknown to Cinemeta, it is as TMDB tells it.
        let alone = with_both_names(found[0].1.clone(), "series", "tt6864602", "Mare Fuori");
        assert_eq!(alone["id"], "tt6864602");
        assert!(alone["original_title"].is_null());
    }
    /// Asks the real service: `VEYLO_DX_DATA=$(mktemp -d) cargo test -p veylo live_tmdb -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_tmdb_in_italian() {
        assert!(
            std::env::var_os("VEYLO_DX_DATA").is_some(),
            "point VEYLO_DX_DATA at an empty folder"
        );
        init().unwrap();
        crate::lang::set(Some("it"));
        for words in ["mare fuori", "harry poter", "checco zalone"] {
            let since = std::time::Instant::now();
            let found = runtime().unwrap().block_on(tmdb_search(words.into()));
            let names: Vec<_> = found.iter().map(|m| (m.title(), m.id.as_str())).collect();
            println!("{words} ({:?}): {names:?}", since.elapsed());
            assert!(!found.is_empty(), "{words}");
        }
    }
}
