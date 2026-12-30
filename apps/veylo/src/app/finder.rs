//! What Search answers to the words typed. The index inside the app (`atlas.rs`) answers every
//! letter at once: titles in either language, the people of that name, the genre the words ask
//! for. The catalogs' answer joins it when it arrives, each title where its name puts it.
use super::*;
use crate::atlas::{self, Browse, Person, Theme};
use veylo_base::task;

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
    /// What the services online are to be asked beside these words.
    beyond: Beyond,
    titles: Vec<(f32, Film)>,
}
/// The catalog's entry of a title both know, with what it leaves out as the index has it: a search
/// answers with little more than a name and a poster, and the page has shown more by then.
fn filled(m: &Film, own: &Media) -> Film {
    let has = |v: &veylo_base::json::Value| match v {
        veylo_base::json::Value::String(s) => !s.trim().is_empty(),
        veylo_base::json::Value::Array(a) => !a.is_empty(),
        other => !other.is_null(),
    };
    const FACTS: [&str; 5] = ["runtime", "background", "genres", "poster", "imdbRating"];
    let lacks = |k: &str| !has(&m.raw[k]) && has(&own.raw[k]);
    if !FACTS.iter().any(|k| lacks(k)) {
        return m.clone();
    }
    let mut out = (**m).clone();
    for k in FACTS.iter().filter(|k| lacks(k)) {
        out.raw[*k] = own.raw[*k].clone();
    }
    if out.background.is_empty() {
        out.background.clone_from(&own.background);
    }
    if out.poster.is_empty() {
        out.poster.clone_from(&own.poster);
    }
    if out.genres.is_empty() {
        out.genres.clone_from(&own.genres);
    }
    Arc::new(out)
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
/// The titles that fit a description best: of the whole index and, of `others` (the library and
/// what the shelves show: new, or their own), those it lacks. The viewer's lasting taste has a
/// little say too, and what they disliked stays out.
pub(super) fn by_vibe(words: &str, others: &Films, taste: &brain::Brain) -> Films {
    let Some(wish) = atlas::Wish::read(words) else {
        return vec![];
    };
    let index = wish.best(150).into_iter();
    let index = index.filter_map(|(fits, t)| Some((fits, Arc::new(t.media()?))));
    let mut all: Vec<(f32, Film)> = index.collect();
    // (An add-on may list one of those without its IMDb number.)
    let title = crate::picks_rules::title_key;
    let mut there: HashSet<String> = all.iter().map(|(_, m)| title(m)).collect();
    let own = others.iter().filter(|m| m.liked >= 0);
    let own = own.filter_map(|m| Some((wish.fits(m)? + 0.04, m.clone())));
    all.extend(own.filter(|(_, m)| there.insert(title(m))));
    let disliked = backend::disliked_among(others.iter().map(|m| &**m));
    all.retain(|(_, m)| !disliked.contains(&m.id));
    for (fits, m) in &mut all {
        *fits += 0.04 * taste.lasting(m) as f32;
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().take(40).map(|(_, m)| m).collect()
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
    #[cfg(test)]
    pub fn to(query: &str) -> Self {
        Self::by(query, read(query, &|| true).unwrap())
    }
    /// The same to the words being typed: None once others are.
    pub fn typed(query: &str) -> Option<Self> {
        Some(Self::by(query, reading(query)?))
    }
    fn by(query: &str, (mut found, mut asked): Read) -> Self {
        let beyond = Beyond::by(&found, asked.as_ref());
        if let Some(b) = asked.as_ref().filter(|b| !b.people().is_empty()) {
            found = atlas::Found {
                people: b.people().to_vec(),
                person_first: true,
                ..Default::default()
            };
            // "film con brad pitt" is what "brad pitt" is.
            if b.only_a_person() {
                asked = None;
            }
        }
        let asked = asked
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
            // A genre comes before somebody of its name, not before the ones it was asked with.
            person_first: found.person_first
                && asked.as_ref().is_none_or(|(b, _)| !b.people().is_empty()),
            asked,
            beyond,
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
    /// How near a catalog's title is to the words, by either of its names: as they were typed, or,
    /// a little less, as they were read.
    fn near(&self, m: &Media) -> Option<f32> {
        let said = m.title();
        let of = |words: &str| {
            let near = [m.name.as_str(), &said].map(|name| atlas::near_name(name, words));
            near.into_iter().flatten().max_by(f32::total_cmp)
        };
        let read = self.read_as.as_deref().and_then(of).map(|near| near - 0.3);
        match (of(&self.query), read) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
    /// A title whose name begins with the words: the words are meant for it as much as for the
    /// first one ("harry potter" is a series and eight films).
    pub fn names(&self, m: &Media) -> bool {
        self.near(m) >= Some(1.5)
    }
    /// The words were read as something else, and a catalog has a title called just that: they
    /// were no mistake. But what everybody knows is likelier than an unknown film with a slip in
    /// its name: "titanik" is Titanic, whatever else is called so.
    fn mistaken(&self, online: &[Film]) -> bool {
        let is = |name: &str| atlas::near_name(name, &self.query) >= Some(2.9);
        let famous = self.person_first || self.titles.first().is_some_and(|t| t.0 >= 3.5);
        self.read_as.is_some() && !famous && online.iter().any(|m| is(&m.name) || is(&m.title()))
    }
    /// The words were right as they were: what the index made of them goes after what is called so.
    fn take_back(&mut self) {
        self.read_as = None;
        self.people.clear();
        self.person_first = false;
        self.named = None;
        self.titles.iter_mut().for_each(|t| t.0 -= 1.5);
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
        // (The first add-on to list a title keeps it.)
        let mut told: HashSet<usize> = HashSet::new();
        for (i, m) in online.iter().enumerate() {
            if backend::imdb_number(&m.id).is_some_and(atlas::left_out) {
                continue;
            }
            if let Some(at) = places.get(&id(m)) {
                if told.insert(*at) {
                    all[*at].1 = filled(m, &all[*at].1);
                }
                continue;
            }
            let near = self.near(m);
            if near.is_none() && self.named.is_some() {
                continue;
            }
            let late = (0.01 * i as f32).min(0.5) + if m.poster.is_empty() { 1.5 } else { 0. };
            let score = near.map_or(0.5, |near| near + worth(m)) - late;
            places.insert(id(m), all.len());
            told.insert(all.len());
            all.push((score, m.clone()));
        }
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.into_iter().map(|(_, m)| m).collect()
    }
}
/// What the services online are asked for beside the words typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Beyond {
    /// How the index read the words, when it has nothing called what was typed.
    pub read_as: Option<String>,
    /// The index has no title and nobody of just this name, and the words ask for no genre: TMDB
    /// may know what it is.
    pub unsure: bool,
}
impl Beyond {
    #[cfg(test)]
    pub fn of(query: &str) -> Self {
        let (found, asked) = read(query, &|| true).unwrap();
        Self::by(&found, asked.as_ref())
    }
    /// For the words being typed.
    pub fn typed(query: &str) -> Self {
        reading(query).map_or_else(Self::default, |(found, asked)| {
            Self::by(&found, asked.as_ref())
        })
    }
    /// By what the index made of the words.
    fn by(found: &atlas::Found, asked: Option<&Browse>) -> Self {
        Self {
            unsure: asked.is_none() && (!found.sure || found.read_as.is_some()),
            read_as: found.read_as.clone(),
        }
    }
}
/// What the index makes of the words: the titles and people called so, and what they ask for.
type Read = (atlas::Found, Option<Browse>);
/// `wanted`: whether somebody still waits for it; None once nobody does.
fn read(query: &str, wanted: &dyn Fn() -> bool) -> Option<Read> {
    // A title or a name that is just this is what was typed.
    let looked = atlas::Looked::at(query);
    let found = looked.plain();
    if found.sure {
        return Some((found, atlas::asked(query, false, true)));
    }
    // Words for a genre are no mistake; the others may be a name with one in it, and when they are
    // not the whole of one, people are looked for among them.
    if let Some(genre) = atlas::asked(query, false, false) {
        return Some((found, Some(genre)));
    }
    let heard = looked.forgiving(wanted)?;
    if heard.sure {
        return Some((heard, None));
    }
    let asked = atlas::asked(query, true, false);
    Some((if asked.is_some() { found } else { heard }, asked))
}
/// The words typed last, and what the index makes of them: worked out once, whoever asks for it
/// first, while the others wait for that.
struct Reading {
    words: String,
    made: std::sync::OnceLock<Option<Read>>,
}
/// What the index makes of the words being typed; None when others have been since, for then it
/// stops where it is.
fn reading(query: &str) -> Option<Read> {
    static LAST: std::sync::Mutex<Option<Arc<Reading>>> = std::sync::Mutex::new(None);
    let last = || LAST.lock().unwrap_or_else(|e| e.into_inner());
    let one = {
        let mut last = last();
        match last.as_ref().filter(|r| r.words == query) {
            Some(same) => same.clone(),
            None => {
                let new = Arc::new(Reading {
                    words: query.to_owned(),
                    made: Default::default(),
                });
                last.insert(new).clone()
            }
        }
    };
    let wanted = || last().as_ref().is_some_and(|r| Arc::ptr_eq(r, &one));
    one.made.get_or_init(|| read(query, &wanted)).clone()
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
            rt.spawn_blocking(move || {
                if let Some(answer) = Answer::typed(&words) {
                    jobs.post(Msg::Answer(Box::new(answer)));
                }
            });
        }
    }
    /// Ask for what fits the description `words`: search number `id`.
    pub(super) fn ask_vibe(&mut self, id: u64, words: String) {
        let library: Films = self.library.iter().cloned().collect();
        let shelves = self.rows.values().flat_map(|(_, list)| list);
        let shown: Films = self.picks.iter().chain(shelves).cloned().collect();
        let (taste, session) = (self.brain.clone(), self.picks_session);
        self.jobs.run(async move {
            let find = move || {
                let taste = taste.unwrap_or_else(|| {
                    let mut taste = brain::load(session);
                    taste.set_facts(brain::facts(library.iter().map(|m| &**m)));
                    taste
                });
                let others = library.into_iter().chain(shown).collect();
                by_vibe(&words, &others, &taste)
            };
            let found = task::spawn_blocking(find).await;
            Msg::Results(id, Ok((found.unwrap_or_default(), vec![])), false)
        });
    }
    /// What the services online are asked beside `query`, when the index has answered it already.
    pub(super) fn beyond(&self, query: &str) -> Option<Beyond> {
        (self.answer.query == query).then(|| self.answer.beyond.clone())
    }
    /// The words typed have found something: they are among the recent ones from now on.
    pub(super) fn keep_words(&mut self) {
        let on_results = self.page == Page::Search && self.detail.is_none() && self.place.is_none();
        let words = self.query.trim().to_owned();
        if on_results && !words.is_empty() {
            backend::remember_query(&mut self.history, &words, self.vibe);
        }
    }
    /// The words are gone, and every answer to them.
    pub(super) fn forget_answers(&mut self) {
        self.results.clear();
        self.online.clear();
        self.wider.clear();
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
            answer.still(&mut self.wider);
            // Those words, typed once more, are asked again: their answer is no longer whole.
            self.asked.catalogs = false;
        }
        self.answer = Arc::new(answer);
        self.results = self.rejoined();
    }
    /// Some of the catalogs answered the words `submitted`: theirs, and what still answers those
    /// words of what the page had before.
    pub(super) fn catalogs_so_far(&mut self, mut list: Films) {
        let there: HashSet<String> = list.iter().map(|m| m.id.clone()).collect();
        let mut rest = std::mem::take(&mut self.online);
        rest.retain(|m| !there.contains(&m.id));
        let words = Answer {
            query: self.submitted.clone(),
            ..Default::default()
        };
        words.still(&mut rest);
        list.append(&mut rest);
        self.online = list;
        self.results = self.rejoined();
    }
    /// The catalogs answered the words `submitted`.
    pub(super) fn catalogs_answered(&mut self, list: Films) {
        self.results = if self.vibe {
            list
        } else {
            self.online = list;
            self.rejoined()
        };
    }
    /// TMDB answered, before the catalogs or after them.
    pub(super) fn tmdb_answered(&mut self, list: Films) {
        self.wider = list;
        self.results = self.rejoined();
    }
    /// Everybody's titles in one order: the index's, the catalogs' and TMDB's, each once.
    fn rejoined(&mut self) -> Films {
        let there: HashSet<&str> = self.online.iter().map(|m| m.id.as_str()).collect();
        let more = self.wider.iter().filter(|m| !there.contains(m.id.as_str()));
        let online: Films = self.online.iter().chain(more).cloned().collect();
        if self.answer.mistaken(&online) {
            Arc::make_mut(&mut self.answer).take_back();
        }
        self.answer.joined(&online)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film(id: &str, name: &str) -> Film {
        let raw = veylo_base::json!({"id": id, "type": "movie", "name": name,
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
    fn a_catalog_that_has_what_was_typed_ends_the_guessing() {
        // Nothing well known sounds like it, so a title of just this name is what was meant.
        let mut answer = Answer::to("squid geim");
        assert_eq!(answer.read_as.as_deref(), Some("squid"));
        assert!(!answer.mistaken(&[film("tt10919420", "Squid Game")]));
        let online = [film("tt99999991", "Squid Geim")];
        assert!(answer.mistaken(&online));
        answer.take_back();
        assert_eq!(answer.joined(&online)[0].name, "Squid Geim");
        // Everybody means Inception; the other one is still there.
        let answer = Answer::to("inseption");
        assert_eq!(answer.read_as.as_deref(), Some("inception"));
        let online = [film("tt99999991", "Inseption")];
        assert!(!answer.mistaken(&online));
        let all = answer.joined(&online);
        assert_eq!(names(&all)[0], "Inception");
        assert!(names(&all).contains(&"Inseption"));
    }
    #[test]
    fn people_are_found_beside_other_words() {
        let names = |a: &Answer| a.people.iter().map(|p| p.name()).collect::<Vec<_>>();
        for words in [
            "film con brad pitt",
            "brad pitt film",
            "tutti i film di brad pitt",
        ] {
            let a = Answer::to(words);
            assert_eq!(names(&a), ["Brad Pitt"], "{words}");
            assert!(a.person_first && a.asked.is_none(), "{words}");
        }
        assert_eq!(
            names(&Answer::to("film con di caprio")),
            ["Leonardo DiCaprio"]
        );
        // Of a kind, or together: their films first.
        let a = Answer::to("thriller con brad pitt");
        let (page, films) = a.asked.as_ref().unwrap();
        assert_eq!(page.name, "Thriller · Brad Pitt");
        assert!(films.iter().any(|m| m.name == "Se7en" || m.name == "Seven"));
        let a = Answer::to("bud spencer e terence hill");
        assert_eq!(names(&a), ["Bud Spencer", "Terence Hill"]);
        assert_eq!(
            a.asked.as_ref().unwrap().0.name,
            "Bud Spencer and Terence Hill"
        );
        assert!(a.asked.as_ref().unwrap().1.len() >= 10);
        // One name with a slip in it is not two people's.
        for (typed, who) in [
            ("jhonny depp", "Johnny Depp"),
            ("arnold svarzeneger", "Arnold Schwarzenegger"),
            ("morgan friman", "Morgan Freeman"),
        ] {
            let a = Answer::to(typed);
            assert_eq!(names(&a), [who], "{typed}");
            assert!(a.asked.is_none() && a.read_as.is_some(), "{typed}");
        }
        // Titles with a genre or a name in them are titles.
        for title in ["la famiglia addams", "guerra e pace", "the italian job"] {
            assert!(Answer::to(title).asked.is_none(), "{title}");
        }
    }
    #[test]
    fn tmdb_is_asked_only_for_what_the_index_does_not_know() {
        for known in [
            "the godfather",
            "brad pitt",
            "commedia italiana",
            "film anni 80",
        ] {
            assert!(!Beyond::of(known).unsure, "{known}");
        }
        assert_eq!(
            Beyond::of("qwxz la vendetta"),
            Beyond {
                read_as: None,
                unsure: true
            }
        );
        let slip = Beyond::of("harry poter");
        assert_eq!(slip.read_as.as_deref(), Some("harry potter"));
        assert!(slip.unsure);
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
    /// What Search answers in Italian to each line of the file `VEYLO_ASK`, for tuning it:
    /// `VEYLO_ASK=words.txt cargo test -p veylo --lib what_search -- --ignored --nocapture`
    /// (`VEYLO_ASK_MOST`, how many titles of each).
    #[test]
    #[ignore]
    fn what_search_answers() {
        crate::lang::TEST_LANG.set(Some(crate::lang::Lang::Italian));
        let words = std::fs::read_to_string(std::env::var("VEYLO_ASK").unwrap()).unwrap();
        let most = std::env::var("VEYLO_ASK_MOST").map_or(5, |n| n.parse().unwrap());
        for line in words.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                println!("{line}");
                continue;
            }
            let a = Answer::to(line);
            let read = a.read_as.as_ref().map(|r| format!(" (read as {r})"));
            println!("{line}{}", read.unwrap_or_default());
            if let Some((page, films)) = &a.asked {
                let best: Vec<_> = films.iter().take(most).map(|m| m.title()).collect();
                println!("    page   {}: {}", page.name, best.join(" | "));
            }
            let who: Vec<_> = a.people.iter().take(4).map(|p| p.name()).collect();
            if !who.is_empty() {
                let first = if a.person_first { "PEOPLE" } else { "people" };
                println!("    {first} {}", who.join(" | "));
            }
            let films: Vec<_> = a
                .titles
                .iter()
                .take(most)
                .map(|(s, m)| format!("{} {} {s:.1}", m.title(), m.year))
                .collect();
            println!("    titles {}", films.join(" | "));
        }
        crate::lang::TEST_LANG.set(None);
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
            "squid geim",
            "commedia italiana anni 80",
            "bud spencer e terence hill",
            "film con aldo giovanni e giacomo",
            "una frase che non vuol dire niente",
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

    /// Regression: when the catalogs answered, their bare entries took the place of the index's:
    /// "Under 2 hours" went empty and the best match lost its picture.
    #[test]
    fn a_catalogs_entry_keeps_what_the_index_knew() {
        let own = |id: &str, name: &str, addon: &str| {
            let raw = veylo_base::json!({"id": id, "type": "movie", "name": name});
            Arc::new(Media::from_json(&raw, addon).unwrap())
        };
        let answer = Answer::to("godfather");
        let online = [
            own("tt0068646", "The Godfather", "https://first.invalid"),
            own("tt0068646", "The Godfather", "https://second.invalid"),
            own("tt99999991", "The Godfather Again", "https://first.invalid"),
            own(
                "tt99999991",
                "The Godfather Again",
                "https://second.invalid",
            ),
        ];
        let all = answer.joined(&online);
        let first = all.iter().find(|m| m.id == "tt0068646").unwrap();
        assert_eq!(first.addon_url, "https://first.invalid");
        assert!(first.raw["runtime"]
            .as_str()
            .is_some_and(|r| r.contains("min")));
        assert!(!first.background.is_empty() && !first.poster.is_empty());
        let new: Vec<_> = all.iter().filter(|m| m.id == "tt99999991").collect();
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].addon_url, "https://first.invalid");
    }
    #[test]
    fn a_new_film_answers_words_written_together() {
        assert!(atlas::near_name("Spider-Man: Brand New Day", "spiderman").is_some());
        assert!(atlas::near_name("Top Gun: Another One", "topgun").is_some());
        assert!(atlas::near_name("Something else", "spiderman").is_none());
    }

    /// Regression: the list was ordered by a taste that never saw the library, so a like, a
    /// dislike or a finished film did not change it.
    #[test]
    fn a_search_by_vibe_follows_the_library_and_knows_more_than_it() {
        // (Names that the model knows no word of.)
        let other = |id: &str, genre: &str| {
            let raw = veylo_base::json!({"id": id, "type": "movie", "name": format!("Xyzzyq {id}"),
                "releaseInfo": "2020", "genres": [genre],
                "description": "Bank robbers plan the heist of their lives in a snowed-in town."});
            Media::from_json(&raw, "fixture").unwrap()
        };
        let heist = "bank robbers plan a heist in a snowed-in town";
        let find = |others: &[&Media], taste: &brain::Brain| -> Vec<String> {
            let others = others.iter().map(|m| Arc::new((*m).clone())).collect();
            let found = by_vibe(heist, &others, taste);
            found.iter().map(|m| m.id.clone()).collect()
        };
        let (a, b) = (other("qa", "Horror"), other("qb", "Comedy"));
        let found = find(&[&a, &b], &brain::Brain::default());
        assert_eq!(found[..2], ["qa", "qb"], "the nearest of all");
        assert_eq!(found.iter().collect::<HashSet<_>>().len(), 40);
        let mut taste = brain::Brain::default();
        let scary = Media {
            liked: -1,
            ..other("qc", "Horror")
        };
        taste.set_facts(brain::facts([&scary]));
        let found = find(&[&a, &b, &scary], &taste);
        assert_eq!(found[..2], ["qb", "qa"]);
        assert!(!found.contains(&scary.id));
        // What was disliked of the index stays out as well, and what an add-on lists of it under
        // a number of its own is no other title.
        let first = atlas::entry(&found[2]).unwrap();
        let again = Media {
            id: "tmdb:1".into(),
            description: a.description.clone(),
            ..first.clone()
        };
        assert!(!find(&[&again], &taste).contains(&again.id));
        let not_that = Media { liked: -1, ..first };
        assert!(!find(&[&not_that], &taste).contains(&not_that.id));
        assert!(by_vibe("xyzzyq", &vec![], &taste).is_empty());
    }
}
