//! What Search answers to the words typed. The index inside the app (`atlas.rs`) answers every
//! letter at once: titles in either language, the people of that name, the genre the words ask
//! for. The catalogs' answer joins it when it arrives, each title where its name puts it.
use super::*;
use crate::atlas::{self, Browse, Person, Theme};

#[derive(Clone, Debug, Default)]
pub(super) struct Answer {
    /// The words answered.
    pub query: String,
    /// What they were read as, when nothing is called what was typed.
    pub read_as: Option<String>,
    pub people: Vec<Person>,
    /// The words are somebody's name before they are a title.
    pub person_first: bool,
    /// The genre, country or decade the words ask for, and its best known titles.
    pub asked: Option<(Browse, Films)>,
    /// The tiles whose names the words begin.
    pub themes: Vec<&'static Theme>,
    /// The title the words name beyond doubt: what it is like, and who made it.
    pub named: Option<Named>,
    titles: Vec<(f32, Film)>,
}
pub(super) fn this_year() -> i32 {
    (1970. + backend::now_secs() as f64 / 31_556_952.) as i32
}
/// A title named in full.
#[derive(Clone, Debug)]
pub(super) struct Named {
    pub title: String,
    pub like: Films,
    pub people: Vec<Person>,
}
/// Films for a list of the index's titles.
pub(super) fn films_of(titles: impl IntoIterator<Item = atlas::Title>) -> Films {
    titles
        .into_iter()
        .filter_map(atlas::Title::media)
        .map(Arc::new)
        .collect()
}
/// The films and series somebody is known for, most of them first.
pub(super) fn films_with(who: Person) -> Films {
    let (directed, acted) = who.work();
    let (mut all, more) = if who.role().mostly_directs() {
        (directed, acted)
    } else {
        (acted, directed)
    };
    let more: Vec<_> = more.into_iter().filter(|t| !all.contains(t)).collect();
    all.extend(more);
    films_of(all.into_iter().take(40))
}
/// What the row of those is called.
pub(super) fn work_name(who: Person) -> String {
    let name = who.name();
    if who.role().mostly_directs() {
        tr!("Directed by {name}")
    } else {
        tr!("With {name}")
    }
}
impl Answer {
    /// The index's answer. Takes a few milliseconds (the first one more), so it runs off the UI
    /// thread.
    pub fn to(query: &str) -> Self {
        let found = atlas::search(query);
        let asked = atlas::asked(query)
            .map(|b| {
                let films = films_of(b.best());
                (b, films)
            })
            .filter(|(_, films)| !films.is_empty());
        let named = found.named.and_then(|t| {
            Some(Named {
                title: t.media()?.title().into_owned(),
                like: films_of(t.like()),
                people: t.people(),
            })
        });
        Self {
            query: query.to_owned(),
            named,
            read_as: found.read_as,
            people: found.people,
            person_first: found.person_first && asked.is_none(),
            asked,
            themes: atlas::themes_for(query),
            titles: found
                .titles
                .into_iter()
                .filter_map(|(score, t)| Some((score, Arc::new(t.media()?))))
                .collect(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.titles.is_empty()
            && self.people.is_empty()
            && self.asked.is_none()
            && self.themes.is_empty()
    }
    fn words(&self) -> &str {
        self.read_as.as_deref().unwrap_or(&self.query)
    }
    /// How near a catalog's title is to the words, by either of its names.
    fn near(&self, m: &Media) -> Option<f32> {
        let of = |name: &str| atlas::near_name(name, self.words());
        let own = of(&m.name);
        let said = m.title();
        if said == m.name {
            return own;
        }
        // Some name over none, then the nearer.
        match (own, of(&said)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
    /// The catalogs' titles that still answer these words, of an answer to earlier ones.
    pub fn still(&self, online: &mut Films) {
        online.retain(|m| self.near(m).is_some());
    }
    /// The index's titles and the catalogs', nearest first. A title both have is the catalog's
    /// (it knows more of it); one only a catalog has stands where its name puts it, or, found by
    /// something else than its name, after those: unless the words name a title, when that is no
    /// answer. What not even a poster is known of comes last.
    pub fn joined(&self, online: &[Film]) -> Films {
        let id = |m: &Media| (m.kind == "movie", m.id.clone());
        // What the index lacks is little known, or too new for it: that one is looked for.
        let last_year = this_year() - 1;
        let worth = |m: &Media| {
            if m.first_year() >= Some(last_year) {
                0.7
            } else {
                0.2
            }
        };
        let mut places: std::collections::HashMap<(bool, String), usize> = self
            .titles
            .iter()
            .enumerate()
            .map(|(i, (_, m))| (id(m), i))
            .collect();
        let mut all = self.titles.clone();
        for (i, m) in online.iter().enumerate() {
            if backend::imdb_number(&m.id).is_some_and(atlas::left_out) {
                continue;
            }
            if let Some(at) = places.get(&id(m)) {
                all[*at].1 = m.clone();
                continue;
            }
            let near = self.near(m);
            if near.is_none() && self.named.is_some() {
                continue;
            }
            let late = (0.01 * i as f32).min(0.5) + if m.poster.is_empty() { 1.5 } else { 0. };
            let score = near.map_or(0.5, |near| near + worth(m)) - late;
            places.insert(id(m), all.len());
            all.push((score, m.clone()));
        }
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.into_iter().map(|(_, m)| m).collect()
    }
}
impl App {
    /// Ask the index for the words typed.
    pub(super) fn look_up(&self) {
        let query = self.query.trim().to_owned();
        if self.vibe || query.is_empty() || self.answer.query == query {
            return;
        }
        let (jobs, words) = (self.jobs.clone(), query);
        if let Ok(rt) = backend::runtime() {
            rt.spawn_blocking(move || jobs.post(Msg::Answer(Box::new(Answer::to(&words)))));
        }
    }
    /// The words are gone, and every answer to them.
    pub(super) fn forget_answers(&mut self) {
        self.results.clear();
        self.online.clear();
        self.answer = Default::default();
        self.search_failed_addons.clear();
    }
    /// The index answered: its titles are on the page before the catalogs are even asked.
    pub(super) fn answered(&mut self, answer: Answer) {
        if self.vibe || answer.query != self.query.trim() {
            return;
        }
        if self.submitted != answer.query {
            answer.still(&mut self.online);
        }
        self.answer = Arc::new(answer);
        self.results = self.answer.joined(&self.online);
    }
    /// The catalogs answered the words `submitted`.
    pub(super) fn catalogs_answered(&mut self, list: Films) {
        self.results = if self.vibe {
            list
        } else {
            self.online = list;
            self.answer.joined(&self.online)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film(id: &str, name: &str) -> Film {
        let raw = serde_json::json!({"id": id, "type": "movie", "name": name,
            "poster": "https://example.invalid/p.jpg", "description": "From a catalog."});
        Arc::new(Media::from_json(&raw, "https://v3-cinemeta.strem.io").unwrap())
    }
    fn names(films: &[Film]) -> Vec<&str> {
        films.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn the_catalogs_titles_stand_where_their_names_put_them() {
        let answer = Answer::to("godfather");
        let alone = answer.joined(&[]);
        assert_eq!(alone[0].name, "The Godfather");
        let online = [
            film("tt0068646", "The Godfather"),
            film("tt99999991", "Godfather"),
            film("tt99999992", "Something else"),
        ];
        let all = answer.joined(&online);
        // Both have it: once, and as the catalog tells it.
        assert_eq!(all[0].description, "From a catalog.");
        let exact = names(&all).iter().position(|n| *n == "Godfather").unwrap();
        assert!(exact < 6, "{:?}", names(&all));
        // The words name a film: what does not go by them is no answer.
        assert_eq!(all.len(), alone.len() + 1);
        // While they are still being typed it may be one, after the others.
        let answer = Answer::to("godfa");
        let all = answer.joined(&online);
        assert_eq!(names(&all).last(), Some(&"Something else"));
    }
    #[test]
    fn titles_that_no_longer_answer_go_as_the_words_go_on() {
        let answer = Answer::to("the matrix re");
        let mut online = vec![
            film("tt0133093", "The Matrix"),
            film("tt0234215", "The Matrix Reloaded"),
        ];
        answer.still(&mut online);
        assert_eq!(names(&online), ["The Matrix Reloaded"]);
    }
    #[test]
    fn words_for_a_genre_answer_with_its_films() {
        let answer = Answer::to("commedia italiana");
        let (page, films) = answer.asked.as_ref().unwrap();
        assert_eq!(page.theme().unwrap().name, "Italian comedy");
        assert!(films.len() >= 30);
        assert!(!answer.person_first);
        assert!(Answer::to("the godfather").asked.is_none());
        assert!(Answer::to("xqzwkj").is_empty());
    }
    /// How long an answer takes: `cargo test -p veylo --lib how_long -- --ignored --nocapture`
    /// (a television's processor takes five to ten times a desktop's).
    #[test]
    #[ignore]
    fn how_long_an_answer_takes() {
        let since = Instant::now();
        atlas::warm();
        println!("lists: {:?}", since.elapsed());
        for words in [
            "go",
            "godf",
            "il padrino",
            "leonrado dicaprio",
            "commedia italiana anni 80",
        ] {
            let since = Instant::now();
            let answer = Answer::to(words);
            println!(
                "{words}: {:?}, {} titles",
                since.elapsed(),
                answer.titles.len()
            );
        }
    }
}
