//! What a title is called and looks like in the interface's language. The catalogs answer in
//! English; in Italian its name comes from the index inside the app (`atlas.rs`) or, for a title
//! that is not in it, from what ElfHosted said when its page or its picture was last asked for;
//! its poster is BetterPosters' Italian one. `Media::name` itself never changes: sources, history
//! and sync go on knowing the title by the name its catalog gave it.
use super::*;
use std::{borrow::Cow, sync::Arc};

/// IMDb id -> Italian name, of titles the index lacks. Kept on disk ([`FILE`]).
static LEARNED: LazyLock<Mutex<HashMap<String, Arc<str>>>> =
    LazyLock::new(|| Mutex::new(read_learned()));
const FILE: &str = "names-it-v1.json";
/// Names kept: a few shelves' worth of titles too new or too obscure for the index.
const LIMIT: usize = 3000;

fn read_learned() -> HashMap<String, Arc<str>> {
    try_data_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join(FILE)).ok())
        .and_then(|t| serde_json::from_str::<HashMap<String, String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect()
}

/// Remember the Italian name ElfHosted gave a title, unless the index has one.
pub(super) fn learn(imdb: &str, name: &str) {
    learn_all([(imdb, name)]);
}
/// The same for many titles at once: they are written out one time, and not while the interface
/// waits for a name it draws.
pub(super) fn learn_all<'a>(told: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let news = |(imdb, name): &(&str, &str)| {
        !name.is_empty()
            && crate::atlas::italian_name(imdb).is_none()
            && crate::atlas::english_name(imdb) != Some(*name)
    };
    let told: Vec<_> = told.into_iter().filter(news).collect();
    let all: Vec<(String, Arc<str>)> = {
        let Ok(mut names) = LEARNED.lock() else {
            return;
        };
        let mut changed = false;
        for (imdb, name) in told {
            if names.get(imdb).is_none_or(|n| **n != *name) {
                cache_insert(&mut names, LIMIT, imdb.to_owned(), name.into());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        names.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let all: HashMap<&str, &str> = all.iter().map(|(k, v)| (k.as_str(), &**v)).collect();
    if let (Some(dir), Ok(text)) = (try_data_dir(), serde_json::to_string(&all)) {
        write_soon(dir.join(FILE), text);
    }
}

impl Media {
    /// Its name in the interface's language where one is known, else the catalog's.
    pub fn title(&self) -> Cow<'_, str> {
        if !crate::lang::italian() {
            return Cow::Borrowed(&self.name);
        }
        let Some(imdb) = imdb_of(self) else {
            return Cow::Borrowed(&self.name);
        };
        if let Some(name) = crate::atlas::italian_name(&imdb) {
            return Cow::Borrowed(name);
        }
        LEARNED
            .lock()
            .ok()
            .and_then(|n| n.get(&imdb).cloned())
            .map_or(Cow::Borrowed(self.name.as_str()), |n| {
                Cow::Owned(n.to_string())
            })
    }
    /// The poster to show: in Italian BetterPosters' own Italian one (title, genre and awards are
    /// part of the picture), for its posters and for Cinemeta's, which are named by IMDb id. The
    /// rating it carries is asked to be IMDb's, as everywhere else in the app: its own is an
    /// average of several. The caller falls back to `poster` when it cannot be had
    /// (`art::Cache::poster`).
    pub fn shown_poster(&self) -> Cow<'_, str> {
        shown_poster(&self.poster, crate::lang::italian() && better_posters_on())
    }
}

fn shown_poster(poster: &str, italian: bool) -> Cow<'_, str> {
    if let Some(rest) = poster.strip_prefix(BP_BASE) {
        if !rest.starts_with("/poster") {
            return Cow::Borrowed(poster);
        }
        let mut url = poster.to_owned();
        for (name, wanted) in [("lang=it", italian), ("rs=IM", true)] {
            let key = &name[..name.find('=').unwrap_or(0) + 1];
            if wanted && !rest.contains(key) {
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(name);
            }
        }
        return Cow::Owned(url);
    }
    if !italian {
        return Cow::Borrowed(poster);
    }
    let named = poster
        .strip_prefix("https://images.metahub.space/poster/")
        .and_then(|rest| rest.split('/').nth(1))
        .filter(|id| valid_imdb(id));
    match named {
        Some(id) => Cow::Owned(format!(
            "{BP_BASE}/poster-q/imdb/poster-default/{id}.jpg?lang=it&rs=IM"
        )),
        None => Cow::Borrowed(poster),
    }
}

/// The number of a well-formed IMDb id ("tt0068646" is 68646).
pub(crate) fn imdb_number(id: &str) -> Option<u32> {
    valid_imdb(id).then(|| id[2..].parse().ok()).flatten()
}
/// A file of Wikimedia Commons as a picture `width` pixels wide.
pub(crate) fn commons_file(file: &str, width: u32) -> String {
    let name: String = file
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "_".to_owned(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("https://commons.wikimedia.org/wiki/Special:FilePath/{name}?width={width}")
}

/// Whether a title's details want words of another service: the interface speaks another
/// language than the catalogs.
pub(super) fn words_wanted(m: &Media) -> bool {
    crate::lang::italian() && imdb_of(m).is_some()
}
/// ElfHosted's answer for a title when the interface speaks another language than the catalogs.
/// The title page waits for it a little, never for long: without it the page is in English.
pub(super) async fn local_words(m: &Media) -> Option<Answer> {
    if !words_wanted(m) {
        return None;
    }
    let imdb = imdb_of(m)?;
    let kind = if m.kind == "movie" { "movie" } else { "series" };
    on_runtime(async move {
        let ask = elfhosted_meta(kind, &imdb);
        let answer = tokio::time::timeout(Duration::from_secs(4), ask).await;
        answer.ok().flatten()
    })
    .await
    .ok()
    .flatten()
}

/// The add-on's details with the synopsis and the episodes' names and synopses from `words`.
/// The episodes themselves (their ids find sources and watched marks) stay the add-on's.
pub(super) fn with_words(mut meta: Value, words: &Value) -> Value {
    if let Some(text) = words.get("description").filter(|v| filled(v)) {
        meta["description"] = text.clone();
    }
    let place = |e: &Value| {
        let number = e["episode"].as_i64().or_else(|| e["number"].as_i64())?;
        Some((e["season"].as_i64()?, number))
    };
    let said: HashMap<(i64, i64), &Value> = words["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some((place(e)?, e)))
        .collect();
    for e in meta["videos"].as_array_mut().into_iter().flatten() {
        let Some(it) = place(e).and_then(|at| said.get(&at)) else {
            continue;
        };
        // TMDB answers "Episodio 3" for one whose name it only has in English.
        if let Some(name) = Some(s(it, "name")).filter(|n| !n.is_empty() && !numbered(n)) {
            // (Its files go by either.)
            let first = Some(s(e, "title")).filter(|t| !t.is_empty());
            e["original_title"] = json!(first.unwrap_or_else(|| s(e, "name")));
            e["title"] = json!(name);
        }
        if let Some(text) = it.get("overview").filter(|v| filled(v)) {
            e["overview"] = text.clone();
        }
    }
    meta
}
fn numbered(name: &str) -> bool {
    name.strip_prefix("Episodio ")
        .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn italian_posters_come_from_betterposters() {
        let it = |url: &str| shown_poster(url, true).into_owned();
        assert_eq!(
            it("https://btttr.cc/poster/movie/tt0099785/auto~gr.png"),
            "https://btttr.cc/poster/movie/tt0099785/auto~gr.png?lang=it&rs=IM"
        );
        assert_eq!(
            it("https://btttr.cc/poster-q/imdb/poster-default/tt1.jpg?r=2"),
            "https://btttr.cc/poster-q/imdb/poster-default/tt1.jpg?r=2&lang=it&rs=IM"
        );
        assert_eq!(
            it("https://images.metahub.space/poster/medium/tt0068646/img"),
            "https://btttr.cc/poster-q/imdb/poster-default/tt0068646.jpg?lang=it&rs=IM"
        );
        // Only a well-formed id goes into an address, and other pictures stay as they are.
        for same in [
            "https://images.metahub.space/poster/medium/tt1%2F..%2Fx/img",
            "https://image.tmdb.org/t/p/w500/x.jpg",
            "https://btttr.cc/meta/movie/tt1.json",
            "",
        ] {
            assert_eq!(it(same), same);
        }
        // In English only the rating is asked for: IMDb's, like the one beside the title.
        let url = "https://btttr.cc/poster/movie/tt0099785/auto~gr.png";
        assert_eq!(shown_poster(url, false), format!("{url}?rs=IM"));
        let own = "https://images.metahub.space/poster/medium/tt0068646/img";
        assert_eq!(shown_poster(own, false), own);
    }

    #[test]
    fn the_words_change_and_the_episodes_stay_the_add_ons() {
        let meta = json!({"description": "A boy vanishes.", "videos": [
            {"id": "tt1:1:1", "season": 1, "episode": 1, "title": "The Vanishing", "overview": "Night."},
            {"id": "tt1:1:2", "season": 1, "episode": 2, "title": "The Weirdo", "overview": "Day."},
            {"id": "tt1:1:3", "season": 1, "number": 3, "title": "Holly, Jolly"},
        ]});
        let words = json!({"description": "Un ragazzino scompare.", "videos": [
            {"id": "x", "season": 1, "episode": 1, "name": "La scomparsa", "overview": "Notte."},
            {"id": "y", "season": 1, "episode": 2, "name": "Episodio 2", "overview": ""},
            {"id": "z", "season": 1, "episode": 3, "name": "Luci di Natale", "overview": "Lampi."},
        ]});
        let out = with_words(meta, &words);
        assert_eq!(out["description"], "Un ragazzino scompare.");
        let e = &out["videos"];
        assert_eq!(
            (&e[0]["id"], &e[0]["title"]),
            (&json!("tt1:1:1"), &json!("La scomparsa"))
        );
        assert_eq!(
            (&e[1]["title"], &e[1]["overview"]),
            (&json!("The Weirdo"), &json!("Day."))
        );
        assert_eq!(
            (&e[2]["title"], &e[2]["overview"]),
            (&json!("Luci di Natale"), &json!("Lampi."))
        );
    }
}
