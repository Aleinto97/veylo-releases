//! What Picks offers, decided the same way for every source: one genre vocabulary, formats and
//! kids' titles left out, animation as a style beside the type, series judged by the years they
//! aired, and one entry per title however many sources list it.
use crate::backend::Media;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Live action, animation, or both: the Style switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Live,
    Animation,
    Both,
}

/// The app's name for a genre, whichever source spelled it. A TMDB pair ("Sci-Fi & Fantasy")
/// stays a pair: which half applies is not known, so neither is claimed. One the app has no name
/// of its own for keeps its spelling, unless it is all in small letters or all in capitals.
pub fn canonical_genre(g: &str) -> String {
    let one = |g: &str| -> String {
        let g = g.trim();
        match g.to_lowercase().as_str() {
            "science fiction" | "science-fiction" | "sci-fi" | "scifi" | "sci fi" => {
                "Sci-Fi".into()
            }
            "children" | "kids" => "Kids".into(),
            "reality-tv" | "reality tv" | "reality" => "Reality".into(),
            "talk-show" | "talk show" | "talk" => "Talk".into(),
            "game-show" | "game show" => "Game Show".into(),
            "tv movie" => "TV Movie".into(),
            "musical" => "Musical".into(),
            "war & politics" => "War & Politics".into(),
            _ if g.chars().any(char::is_lowercase) && g.chars().any(char::is_uppercase) => {
                g.to_owned()
            }
            other => {
                let mut c = other.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        }
    };
    if g.contains(" & ") && !g.eq_ignore_ascii_case("war & politics") {
        g.split(" & ").map(one).collect::<Vec<_>>().join(" & ")
    } else {
        one(g)
    }
}

/// The single genres a title offers to the Genre list (pairs split for choosing, never for tagging).
fn halves(g: &str) -> Vec<&str> {
    if g == "War & Politics" {
        vec!["War", "Politics"]
    } else {
        g.split(" & ").collect()
    }
}

/// Formats, not genres: never offered by Picks.
const FORMATS: [&str; 5] = ["Reality", "Talk", "News", "Soap", "Game Show"];
/// Style, not genre: handled by the Style switch.
const STYLES: [&str; 2] = ["Animation", "Anime"];

fn is_format(m: &Media) -> bool {
    m.genres.iter().any(|g| FORMATS.contains(&g.as_str()))
}
fn is_kids(m: &Media) -> bool {
    m.genres.iter().any(|g| g == "Kids")
}

pub fn is_animated(m: &Media) -> bool {
    if m.kind == "anime" {
        return true;
    }
    // Catalogues sometimes tag a live-action film "Animation" (Cinemeta lists The Last Viking,
    // 2025, so): where the index inside the app knows the title, its word counts.
    if let Some(known) = crate::atlas::title_of(m).and_then(crate::atlas::Title::animated) {
        return known;
    }
    m.genres
        .iter()
        .any(|g| STYLES.iter().any(|s| g.eq_ignore_ascii_case(s)))
        || (m.raw["tmdb_id"].as_i64().is_some()
            && m.raw["genre_ids"]
                .as_array()
                .is_some_and(|a| a.iter().any(|g| g.as_i64() == Some(16))))
        || m.raw["show_type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("animation") || t.eq_ignore_ascii_case("anime"))
}
pub fn style_matches(m: &Media, style: Style) -> bool {
    match style {
        Style::Live => !is_animated(m),
        Style::Animation => is_animated(m),
        Style::Both => true,
    }
}

/// Whether a title carries a genre; a pair carries both its halves.
pub fn has_genre(m: &Media, wanted: &str) -> bool {
    let wanted = canonical_genre(wanted);
    m.genres.iter().any(|g| {
        g.eq_ignore_ascii_case(&wanted) || halves(g).iter().any(|h| h.eq_ignore_ascii_case(&wanted))
    })
}

/// Genres to choose from, for the Genre list: single names, no styles or formats.
pub fn genre_choices(m: &Media) -> Vec<String> {
    m.genres
        .iter()
        .flat_map(|g| halves(g).into_iter().map(str::to_owned).collect::<Vec<_>>())
        .filter(|g| !STYLES.contains(&g.as_str()) && !FORMATS.contains(&g.as_str()))
        .collect()
}

/// The years a title was out: a film's year; a series from its first to its last season
/// ("2016–" still running counts to this year).
pub fn year_range(m: &Media, this_year: i32) -> Option<(i32, i32)> {
    let years: Vec<i32> = m
        .year
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| p.len() == 4)
        .filter_map(|p| p.parse().ok())
        .collect();
    let first = *years.first()?;
    if m.kind == "movie" {
        return Some((first, first));
    }
    let open = m.year.trim_end().ends_with(['–', '-']);
    let last = if open {
        this_year
    } else {
        years.get(1).copied().unwrap_or(first)
    };
    Some((first, last.max(first)))
}

/// The same title from another source (Kitsu and Cinemeta for one anime): name and year.
pub fn title_key(m: &Media) -> String {
    let name: String = m
        .name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    format!("{name}|{}", m.first_year().unwrap_or(0))
}

/// A title's genres in the app's names, each once: as every title that enters the app has them.
pub fn tidy_genres<'a>(genres: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in genres.into_iter().map(canonical_genre) {
        if !g.is_empty() && !out.contains(&g) {
            out.push(g);
        }
    }
    out
}

/// A title's IMDb id, whichever source listed it.
pub fn imdb(m: &Media) -> Option<String> {
    Some(m.id.as_str())
        .filter(|i| i.starts_with("tt"))
        .or_else(|| m.raw["imdb_id"].as_str().filter(|i| i.starts_with("tt")))
        .map(|i| i.split(':').next().unwrap_or(i).to_owned())
}

/// Fill what a title is still missing from another source's listing of it: a synopsis, artwork,
/// ratings and genres. Anything already present is kept as it is, and a title that lacks nothing is
/// not copied.
fn fill_missing(existing: &mut Arc<Media>, later: &Media) {
    let lacks = |ours: &str, theirs: &str| ours.trim().is_empty() && !theirs.trim().is_empty();
    if lacks(&existing.description, &later.description) {
        Arc::make_mut(existing).description = later.description.clone();
    }
    if lacks(&existing.poster, &later.poster) {
        Arc::make_mut(existing).poster = later.poster.clone();
    }
    if lacks(&existing.background, &later.background) {
        Arc::make_mut(existing).background = later.background.clone();
    }
    for k in RATINGS {
        let present = |m: &Media| {
            m.raw
                .get(k)
                .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
        };
        if !present(existing) && present(later) {
            Arc::make_mut(existing).raw[k] = later.raw[k].clone();
        }
    }
    for genre in &later.genres {
        if !existing.genres.contains(genre) {
            Arc::make_mut(existing).genres.push(genre.clone());
        }
    }
}
/// Rating fields the sources fill in (read by the brain's features). TMDB's, which the charts
/// give, is not among them: its terms keep its data out of anything that learns.
pub(crate) const RATINGS: [&str; 2] = ["imdbRating", "tvmazeRating"];

/// Add titles to the pool once each: same entry, same IMDb id or same title+kind from another source.
/// Lookups go through indexes built once, so a big pool is not rescanned (and its titles not
/// re-normalised) for every title added.
pub fn merge(pool: &mut Vec<Arc<Media>>, more: impl IntoIterator<Item = Arc<Media>>) {
    let is_movie = |m: &Media| m.kind == "movie";
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut by_imdb: HashMap<String, usize> = HashMap::new();
    // Titles by (movie or not, name and year): every entry, in pool order.
    let mut by_title: HashMap<(bool, String), Vec<usize>> = HashMap::new();
    let mut imdbs: Vec<Option<String>> = Vec::with_capacity(pool.len());
    for (i, old) in pool.iter().enumerate() {
        by_key.entry(old.key()).or_insert(i);
        let id = imdb(old);
        if let Some(id) = &id {
            by_imdb.entry(id.clone()).or_insert(i);
        }
        by_title
            .entry((is_movie(old), title_key(old)))
            .or_default()
            .push(i);
        imdbs.push(id);
    }
    for m in more {
        let title = (is_movie(&m), title_key(&m));
        let id = imdb(&m);
        // The first pool entry that matches, whichever way: same entry; both with an IMDb id and
        // the same one; or, unless both have one, the same kind and title.
        let mut found = by_key.get(&m.key()).copied();
        let mut consider = |i: usize| found = Some(found.map_or(i, |f| f.min(i)));
        if let Some(i) = id.as_ref().and_then(|id| by_imdb.get(id)) {
            consider(*i);
        }
        if let Some(list) = by_title.get(&title) {
            if let Some(i) = list
                .iter()
                .copied()
                .find(|i| id.is_none() || imdbs[*i].is_none())
            {
                consider(i);
            }
        }
        let Some(i) = found else {
            let i = pool.len();
            by_key.entry(m.key()).or_insert(i);
            if let Some(id) = &id {
                by_imdb.entry(id.clone()).or_insert(i);
            }
            by_title.entry(title).or_default().push(i);
            imdbs.push(id);
            pool.push(m);
            continue;
        };
        fill_missing(&mut pool[i], &m);
        // An entry without an IMDb id gains the one a later source knows.
        if imdbs[i].is_none() {
            if let Some(id) = id {
                by_imdb.entry(id.clone()).or_insert(i);
                imdbs[i] = Some(id);
            }
        }
    }
}

/// Narrow the pool to what the filters ask for ([`matches_filters`]), without reordering it.
/// Formats never pass; kids' titles only when Kids is among the chosen genres.
pub fn filter_picks(
    items: &[Arc<Media>],
    kind: Option<&str>,
    style: Style,
    genres: &[String],
    from: Option<i32>,
    to: Option<i32>,
    this_year: i32,
) -> Vec<Arc<Media>> {
    let wants_kids = genres.iter().any(|g| canonical_genre(g) == "Kids");
    items
        .iter()
        .filter(|m| {
            matches_filters(m, kind, style, genres, from, to, this_year)
                && !is_format(m)
                && (wants_kids || !is_kids(m))
        })
        .cloned()
        .collect()
}

/// Whether a title is what the filters ask for: unknown years never match a bound; a series
/// matches if it aired in the range; multiple genres combine with AND (a title must carry every
/// chosen genre).
pub fn matches_filters(
    m: &Media,
    kind: Option<&str>,
    style: Style,
    genres: &[String],
    from: Option<i32>,
    to: Option<i32>,
    this_year: i32,
) -> bool {
    let kind_ok = kind.is_none_or(|k| {
        if k == "series" {
            m.kind == "series" || m.kind == "anime"
        } else {
            m.kind == k
        }
    });
    let years_ok = if from.is_none() && to.is_none() {
        true
    } else {
        year_range(m, this_year)
            .is_some_and(|(a, b)| from.is_none_or(|f| b >= f) && to.is_none_or(|t| a <= t))
    };
    kind_ok && style_matches(m, style) && years_ok && genres.iter().all(|g| has_genre(m, g))
}

/// Whether an episode's release date allows playing it on `today` ("YYYY-MM-DD"). No date at all
/// (older episodes often carry none) counts as released; a placeholder such as "TBA" or "TBD"
/// is an episode that has not been announced yet, so it does not.
fn released_by(released: &str, today: &str) -> bool {
    let released = released.trim();
    if released.is_empty() {
        return true;
    }
    match released.get(..10) {
        Some(date)
            if date.as_bytes().iter().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            }) =>
        {
            date <= today
        }
        _ => {
            let word = released.to_lowercase();
            !(word.starts_with("tba")
                || word.starts_with("tbd")
                || word.starts_with("to be")
                || word.starts_with("unannounced"))
        }
    }
}

/// Whether an episode is out (see [`released_by`]).
pub fn aired(e: &crate::backend::Episode, now: i64) -> bool {
    let (y, m, d, _) = crate::backend::civil(now);
    released_by(&e.released, &format!("{y:04}-{m:02}-{d:02}"))
}

/// Normal released episodes only; specials must not become a new viewer's first episode.
pub(crate) fn regular_episodes(
    list: &[crate::backend::Episode],
    now: i64,
) -> Vec<&crate::backend::Episode> {
    let (y, m, d, _) = crate::backend::civil(now);
    let today = format!("{y:04}-{m:02}-{d:02}");
    let mut out: Vec<_> = list
        .iter()
        .filter(|e| e.season > 0 && e.number > 0 && released_by(&e.released, &today))
        .collect();
    out.sort_by_key(|e| (e.season, e.number));
    out
}
pub fn series_complete(list: &[crate::backend::Episode], seen: &HashSet<String>, now: i64) -> bool {
    let available = regular_episodes(list, now);
    !available.is_empty() && available.iter().all(|e| seen.contains(&e.id))
}

/// What a series goes on with.
#[derive(Clone, Debug, PartialEq)]
pub enum GoesOn<'a> {
    /// The video it was left in the middle of.
    Resume(String),
    /// This episode; `first` when nothing of the series was seen yet.
    Play {
        episode: &'a crate::backend::Episode,
        first: bool,
    },
    /// Every episode that is out was seen.
    Done,
    /// Its episodes are not known (or none is out yet).
    Unknown,
}
/// The one answer to what Play on a series plays, for every button that says it, for Continue
/// watching and for Play itself: what is under way; else the episode after the last one watched;
/// else, when that one was seen too (episodes were marked by hand, or brought by an import), the
/// one after the furthest seen; else one that was passed over. An episode that is not out yet is
/// never offered. `seen`: the episodes watched.
pub fn goes_on<'a>(
    media: &Media,
    list: &'a [crate::backend::Episode],
    seen: &HashSet<String>,
    now: i64,
) -> GoesOn<'a> {
    if crate::backend::in_progress(media) {
        if let Some(video) = &media.last_video_id {
            return GoesOn::Resume(video.clone());
        }
    }
    let episodes = regular_episodes(list, now);
    let last = media.last_video_id.as_deref();
    let is_last = |e: &crate::backend::Episode| {
        let named = || crate::backend::parse_video_episode(last?);
        last == Some(e.id.as_str()) || last.is_some() && named() == Some((e.season, e.number))
    };
    let was_seen =
        |e: &crate::backend::Episode| seen.contains(&e.id) || media.video_watched && is_last(e);
    let play = |episode| GoesOn::Play {
        episode,
        first: !media.video_watched && seen.is_empty(),
    };
    if episodes.is_empty() {
        // Specials alone, or nothing out yet.
        let mut out = list.iter().filter(|e| aired(e, now));
        return match out.find(|e| !was_seen(e)) {
            Some(e) => play(e),
            None if list.iter().any(|e| aired(e, now)) => GoesOn::Done,
            None => GoesOn::Unknown,
        };
    }
    let at = episodes
        .iter()
        .position(|e| is_last(e))
        .filter(|_| media.video_watched);
    let follows = at.and_then(|i| episodes.get(i + 1).copied());
    if media.anew && at.is_some() {
        // Watched all over again: on with the next one, seen or not.
        return follows.map_or(GoesOn::Done, play);
    }
    if let Some(e) = follows.filter(|e| !was_seen(e)) {
        return play(e);
    }
    let furthest = episodes.iter().rposition(|e| was_seen(e));
    let after = furthest.and_then(|i| episodes.get(i + 1).copied());
    let passed = || episodes.iter().copied().find(|e| !was_seen(e));
    after.or_else(passed).map_or(GoesOn::Done, play)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn media(id: &str, kind: &str, year: &str, genres: &[&str]) -> Media {
        let v = json!({"id": id, "type": kind, "name": id, "releaseInfo": year, "genres": genres});
        Media::from_json(&v, "a").unwrap()
    }
    fn title(id: &str, kind: &str, year: &str, genres: &[&str]) -> Arc<Media> {
        Arc::new(media(id, kind, year, genres))
    }
    fn ids(v: Vec<Arc<Media>>) -> Vec<String> {
        v.into_iter().map(|m| m.id.clone()).collect()
    }

    /// What is saved is wanted: "Saved only" asks for the chosen filters alone, while the pool of
    /// suggestions also leaves out what nobody asked for.
    #[test]
    fn a_saved_kids_title_passes_the_filters_it_matches() {
        let v = serde_json::json!({"id": "tt1", "type": "movie", "name": "Little Ones",
            "releaseInfo": "2019", "genres": ["Kids", "Comedy"]});
        let m = Arc::new(Media::from_json(&v, "https://catalog.invalid").unwrap());
        let comedy = ["Comedy".to_owned()];
        let one = std::slice::from_ref(&m);
        assert!(filter_picks(one, None, Style::Both, &comedy, None, None, 2026).is_empty());
        let fits = |kind| matches_filters(&m, kind, Style::Both, &comedy, Some(2018), None, 2026);
        assert!(fits(None) && fits(Some("movie")) && !fits(Some("series")));
    }
    /// Cinemeta lists live-action films as Animation now and then: the index knows better.
    #[test]
    fn the_index_corrects_a_wrong_animation_tag() {
        let inception = media("tt1375666", "movie", "2010", &["Animation", "Action"]);
        assert!(!is_animated(&inception) && style_matches(&inception, Style::Live));
        let spirited_away = media("tt0245429", "movie", "2001", &["Adventure"]);
        assert!(is_animated(&spirited_away));
        // One it does not know is what its catalogue says.
        assert!(is_animated(&media("x", "movie", "2025", &["Animation"])));
    }
    /// Regression: the genres came to Picks as each catalogue spells them. The chip "Science
    /// Fiction" matched none of its own films, and talk shows stood in the duel.
    #[test]
    fn genres_have_the_apps_names_from_the_start() {
        let m = media(
            "x",
            "movie",
            "2020",
            &["Science Fiction", "sci-fi", "Reality-TV", "Film-Noir"],
        );
        assert_eq!(m.genres, ["Sci-Fi", "Reality", "Film-Noir"]);
        assert!(has_genre(&m, &genre_choices(&m)[0]) && is_format(&m));
        assert_eq!(canonical_genre("COMEDY"), "Comedy");
        assert_eq!(canonical_genre("martial arts"), "Martial arts");
    }

    fn episode(season: i64, number: i64, released: &str) -> crate::backend::Episode {
        crate::backend::Episode {
            id: format!("tt-fixture:{season}:{number}"),
            season,
            number,
            title: String::new(),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: released.into(),
        }
    }
    #[test]
    fn cards_start_at_first_regular_episode_resume_mid_series_and_skip_finished_episode() {
        let mut media = media("tt-fixture", "series", "2020", &["Drama"]);
        let episodes = vec![
            episode(0, 1, "2020-01-01"),
            episode(3, 5, "2020-01-01"),
            episode(1, 1, "2020-01-01"),
            episode(3, 4, "2020-01-01"),
            episode(4, 1, "2099-01-01"),
        ];
        let now = 1_800_000_000;
        let mut seen: HashSet<String> = HashSet::new();
        let video = |m: &Media, seen: &HashSet<String>| match goes_on(m, &episodes, seen, now) {
            GoesOn::Resume(v) => format!("resume {v}"),
            GoesOn::Play { episode, first } => {
                format!("{} {}", if first { "first" } else { "then" }, episode.id)
            }
            GoesOn::Done => "done".into(),
            GoesOn::Unknown => "unknown".into(),
        };
        assert_eq!(video(&media, &seen), "first tt-fixture:1:1");
        media.last_video_id = Some("tt-fixture:3:4".into());
        media.position_ms = 120_000;
        assert_eq!(video(&media, &seen), "resume tt-fixture:3:4");
        media.watched = true; // A prior season was complete; the current episode is unfinished.
        assert_eq!(video(&media, &seen), "resume tt-fixture:3:4");
        assert!(!series_complete(&episodes, &seen, now));
        // Finished: on with the next one, as the library's copy knows before the marks are read.
        media.video_watched = true;
        assert_eq!(video(&media, &seen), "then tt-fixture:3:5");
        seen.extend(["tt-fixture:3:4".into(), "tt-fixture:3:5".into()]);
        // The one after was marked by hand; the first was passed over. Season 4 is not out yet.
        assert_eq!(video(&media, &seen), "then tt-fixture:1:1");
        seen.insert("tt-fixture:1:1".into());
        assert!(series_complete(&episodes, &seen, now));
        assert!(!series_complete(&[], &seen, now));
        assert_eq!(video(&media, &seen), "done");
        // Watched all over again from the first: on with the second, though it was seen.
        media.last_video_id = Some("tt-fixture:1:1".into());
        media.anew = true;
        assert_eq!(video(&media, &seen), "then tt-fixture:3:4");
        assert_eq!(goes_on(&media, &[], &seen, now), GoesOn::Unknown);
    }

    #[test]
    fn marks_by_hand_and_specials_do_not_send_a_series_back_to_its_start() {
        let list: Vec<_> = [(0, 1), (1, 1), (1, 2), (2, 1)]
            .map(|(s, n)| episode(s, n, "2020-01-01"))
            .into();
        let seen = |ids: &[&str]| -> HashSet<String> {
            ids.iter().map(|i| format!("tt-fixture:{i}")).collect()
        };
        let next = |m: &Media, seen: &HashSet<String>| match goes_on(m, &list, seen, 1_800_000_000)
        {
            GoesOn::Play { episode, .. } => episode.id.clone(),
            other => format!("{other:?}"),
        };
        // Three seasons imported, nothing ever played here.
        let mut m = media("tt-fixture", "series", "2020", &[]);
        assert_eq!(next(&m, &seen(&["1:1", "1:2"])), "tt-fixture:2:1");
        // The last thing watched was a special.
        m.last_video_id = Some("tt-fixture:0:1".into());
        m.video_watched = true;
        assert_eq!(next(&m, &seen(&["0:1", "1:1", "1:2"])), "tt-fixture:2:1");
        // Nothing but a special follows the last regular episode, and it is not offered.
        m.last_video_id = Some("tt-fixture:2:1".into());
        assert_eq!(next(&m, &seen(&["1:1", "1:2", "2:1"])), "Done");
    }

    #[test]
    fn genres_share_one_vocabulary_and_pairs_are_not_split_into_claims() {
        assert_eq!(canonical_genre("Science Fiction"), "Sci-Fi");
        assert_eq!(canonical_genre("Science-Fiction"), "Sci-Fi");
        assert_eq!(canonical_genre("Sci-Fi & Fantasy"), "Sci-Fi & Fantasy");
        assert_eq!(canonical_genre("Children"), "Kids");
        let m = media("x", "series", "2019", &["Sci-Fi & Fantasy"]);
        assert_eq!(m.genres, ["Sci-Fi & Fantasy"]);
        assert!(has_genre(&m, "Science Fiction") && has_genre(&m, "Fantasy"));
        assert_eq!(
            genre_choices(&media("y", "movie", "2020", &["Animation", "Comedy"])),
            ["Comedy"]
        );
    }

    #[test]
    fn duplicate_metadata_preserves_animation_and_live_action_excludes_it() {
        let sparse = title("simpsons", "series", "1989", &["Comedy", "Family"]);
        let mut detailed = (*sparse).clone();
        detailed.genres.push("Animation".into());
        let mut pool = vec![sparse];
        merge(&mut pool, [Arc::new(detailed)]);
        assert_eq!(pool.len(), 1);
        assert!(is_animated(&pool[0]));
        assert!(filter_picks(&pool, None, Style::Live, &[], None, None, 2026).is_empty());
        assert_eq!(
            filter_picks(&pool, None, Style::Animation, &[], None, None, 2026).len(),
            1
        );
        let mut raw = media("raw", "series", "2020", &["Comedy"]);
        raw.raw["tmdb_id"] = serde_json::json!(1);
        raw.raw["genre_ids"] = serde_json::json!([16, 35]);
        assert!(is_animated(&raw));
        raw.raw["genre_ids"] = serde_json::Value::Null;
        raw.raw["show_type"] = serde_json::json!("Animation");
        assert!(is_animated(&raw));
    }
    #[test]
    fn type_and_style_combine_and_formats_and_kids_stay_out() {
        let c = [
            title("film", "movie", "2000", &["Drama"]),
            title("toon", "movie", "2010", &["Animation"]),
            title("show", "series", "2015", &["Drama"]),
            title("anime", "anime", "2020", &[]),
            title("reality", "series", "2018", &["Reality-TV"]),
            title("kids", "series", "2016", &["Children"]),
        ];
        assert_eq!(
            ids(filter_picks(&c, None, Style::Live, &[], None, None, 2026)),
            ["film", "show"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                Some("movie"),
                Style::Animation,
                &[],
                None,
                None,
                2026
            )),
            ["toon"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                Some("series"),
                Style::Animation,
                &[],
                None,
                None,
                2026
            )),
            ["anime"]
        );
        assert_eq!(
            ids(filter_picks(&c, None, Style::Both, &[], None, None, 2026)),
            ["film", "toon", "show", "anime"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                None,
                Style::Both,
                &["Kids".into()],
                None,
                None,
                2026
            )),
            ["kids"]
        );
    }

    #[test]
    fn multiple_genres_combine_with_and() {
        let c = [
            title("both", "movie", "2020", &["Sci-Fi", "Thriller"]),
            title("only-scifi", "movie", "2020", &["Sci-Fi", "Drama"]),
            title("pair", "series", "2021", &["Sci-Fi & Fantasy", "Thriller"]),
            title("kids-comedy", "series", "2022", &["Kids", "Comedy"]),
        ];
        assert_eq!(
            ids(filter_picks(
                &c,
                None,
                Style::Both,
                &["Sci-Fi".into(), "Thriller".into()],
                None,
                None,
                2026
            )),
            ["both", "pair"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                None,
                Style::Both,
                &["Kids".into(), "Comedy".into()],
                None,
                None,
                2026
            )),
            ["kids-comedy"]
        );
    }

    #[test]
    fn series_match_any_year_they_aired_and_unknown_years_never_match_a_bound() {
        let c = [
            title("a", "movie", "2000", &["Drama"]),
            title("b", "series", "2010–2017", &["Drama"]),
            title("c", "series", "2016–", &["Drama"]),
            title("d", "movie", "", &["Drama"]),
        ];
        assert_eq!(
            ids(filter_picks(
                &c,
                None,
                Style::Both,
                &["drama".into()],
                Some(2000),
                Some(2010),
                2026
            )),
            ["a", "b"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                None,
                Style::Both,
                &[],
                Some(2020),
                None,
                2026
            )),
            ["c"]
        );
        assert_eq!(
            ids(filter_picks(
                &c,
                Some("movie"),
                Style::Both,
                &[],
                None,
                None,
                2026
            )),
            ["a", "d"]
        );
        assert!(filter_picks(&c, None, Style::Both, &[], Some(2021), Some(2000), 2026).is_empty());
    }

    fn listed(id: &str, kind: &str, name: &str, year: &str) -> Arc<Media> {
        let v = json!({"id": id, "type": kind, "name": name, "releaseInfo": year});
        Arc::new(Media::from_json(&v, "a").unwrap())
    }
    #[test]
    fn merge_keeps_conflicting_imdb_ids_and_different_kinds_separate() {
        let mut pool = vec![listed("tt0000001", "movie", "Crash", "2004")];
        merge(&mut pool, [listed("tt0000002", "movie", "Crash", "2004")]);
        assert_eq!(
            pool.len(),
            2,
            "different IMDb ids must never merge even with equal title/year"
        );
        let mut pool = vec![listed("tmdb:100", "movie", "Fargo", "2014")];
        merge(&mut pool, [listed("tvmaze:100", "series", "Fargo", "2014")]);
        assert_eq!(
            pool.len(),
            2,
            "movie and series must not merge by title_key alone"
        );
    }

    #[test]
    fn the_same_title_from_two_sources_is_kept_once() {
        let mut pool = vec![title("kitsu:1", "anime", "2023", &[])];
        let more = [
            title("tt1", "series", "2023", &["Animation"]),
            title("tt2", "series", "2023", &[]),
        ];
        merge(&mut pool, more);
        // Same names would merge; these differ by name ("kitsu:1" vs "tt1").
        assert_eq!(pool.len(), 3);
        let name = "Frieren: Beyond Journey's End";
        let mut pool = vec![listed("kitsu:9", "anime", name, "2023")];
        let other = listed(
            "tt22248376",
            "series",
            &name.replace('\'', "\u{2019}"),
            "2023–",
        );
        merge(&mut pool, [other]);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn reality_talk_and_game_shows_keep_one_name_whichever_way_they_are_spelled() {
        for g in ["Reality TV", "reality tv", "Reality-TV", "Reality"] {
            assert_eq!(canonical_genre(g), "Reality", "{g}");
        }
        for g in ["Talk Show", "talk show", "Talk-Show", "Talk"] {
            assert_eq!(canonical_genre(g), "Talk", "{g}");
        }
        for g in ["Game Show", "game show", "Game-Show"] {
            assert_eq!(canonical_genre(g), "Game Show", "{g}");
        }
        assert!(
            is_format(&media("tv", "series", "2020", &["Reality TV"]))
                && is_format(&media("tv2", "series", "2020", &["Talk Show"]))
        );
    }

    #[test]
    fn a_later_source_fills_in_a_missing_synopsis_and_rating_but_never_replaces_them() {
        let mut sparse = media("tt0000010", "movie", "2020", &["Drama"]);
        sparse.raw["imdbRating"] = json!("7.4");
        let mut detailed = sparse.clone();
        detailed.description = "A full synopsis.".into();
        detailed.poster = "poster.jpg".into();
        detailed.raw["imdbRating"] = json!("1.0");
        detailed.raw["tvmazeRating"] = json!(8.1);
        detailed.raw["tmdbRating"] = json!(7.9);
        let mut pool = vec![Arc::new(sparse)];
        merge(&mut pool, [Arc::new(detailed.clone())]);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool[0].description, "A full synopsis.");
        assert_eq!(pool[0].poster, "poster.jpg");
        assert_eq!(
            pool[0].raw["imdbRating"],
            json!("7.4"),
            "a rating already there stays"
        );
        assert_eq!(pool[0].raw["tvmazeRating"], json!(8.1));
        assert!(pool[0].raw["tmdbRating"].is_null(), "TMDB's stays out");
        // Once present, a different later synopsis does not replace it, and nothing is copied.
        let before = pool[0].clone();
        let mut other = detailed;
        other.description = "Another synopsis.".into();
        merge(&mut pool, [Arc::new(other)]);
        assert!(Arc::ptr_eq(&pool[0], &before));
    }

    #[test]
    fn merging_many_titles_matches_one_at_a_time_and_prefers_the_first_match() {
        let a = title("tt1", "movie", "2001", &["Drama"]);
        let b = title("tt2", "movie", "2002", &["Drama"]);
        // Same title and year as `a`, but another source without an IMDb id.
        let v = json!({"id": "tmdb:5", "type": "movie", "name": "tt1", "releaseInfo": "2001", "genres": ["Comedy"]});
        let a_other = Arc::new(Media::from_json(&v, "b").unwrap());
        let more = [
            a_other,
            b.clone(),
            a.clone(),
            title("tt3", "series", "2003", &[]),
        ];
        let mut pool = vec![a.clone(), b.clone()];
        merge(&mut pool, more.clone());
        assert_eq!(ids(pool.clone()), ["tt1", "tt2", "tt3"]);
        assert!(pool[0].genres.iter().any(|g| g == "Comedy"));
        // The same batch merged one title at a time gives the same pool.
        let mut single = vec![a, b];
        for m in more {
            merge(&mut single, [m]);
        }
        assert_eq!(ids(single), ["tt1", "tt2", "tt3"]);
    }

    #[test]
    fn episodes_without_a_date_count_as_out_and_placeholders_do_not() {
        let now = 1_800_000_000;
        let list = vec![
            episode(1, 1, ""),
            episode(1, 2, "TBA"),
            episode(1, 3, "2020-05-01T00:00:00.000Z"),
            episode(1, 4, "tbd"),
            episode(1, 5, "2099-01-01"),
            episode(1, 6, "  "),
            episode(1, 7, "To be announced"),
        ];
        let numbers: Vec<i64> = regular_episodes(&list, now)
            .iter()
            .map(|e| e.number)
            .collect();
        assert_eq!(numbers, [1, 3, 6]);
        assert!(series_complete(
            &list,
            &[
                "tt-fixture:1:1".to_owned(),
                "tt-fixture:1:3".to_owned(),
                "tt-fixture:1:6".to_owned()
            ]
            .into_iter()
            .collect(),
            now
        ));
    }
}
