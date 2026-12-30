//! The pages Search opens: a genre's, its films on shelves, and a person's, who they are and what
//! they made. The index inside the app (`atlas.rs`) fills one at once; what the services know
//! beyond it (`backend/people.rs`) is added when it arrives, on a shelf of its own or at the end
//! of one, so nothing moves under the viewer. A page stands over the section it was opened from.
use super::*;
use crate::atlas::{self, Browse, Person, Role};
use veylo_base::task;
use view::Shelf;

/// Whose page it is.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Subject {
    Genre(Browse),
    Person(Box<Who>),
}
/// A person as their page shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Who {
    pub name: String,
    pub photo: Option<String>,
    /// What they do, when the index knows.
    pub role: Option<Role>,
    pub born: Option<u16>,
    pub woman: bool,
    pub bio: String,
}
impl Who {
    /// "Director and actor · born in 1955".
    pub fn line(&self) -> String {
        let role = self.role.map(|r| r.label().to_owned());
        let born = self.born.map(|y| {
            if self.woman {
                tr!("born in {y}##woman")
            } else {
                tr!("born in {y}")
            }
        });
        [role, born]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    }
}
#[derive(Clone)]
pub(super) struct Place {
    /// Its number: each visit is a place of its own, left where the viewer stood.
    pub id: u64,
    pub subject: Subject,
    pub shelves: Arc<Vec<Shelf>>,
    /// The services have not answered yet.
    pub waiting: bool,
}
impl Place {
    pub fn name(&self) -> &str {
        match &self.subject {
            Subject::Genre(b) => &b.name,
            Subject::Person(who) => &who.name,
        }
    }
    pub fn person(&self) -> Option<&Who> {
        match &self.subject {
            Subject::Person(who) => Some(who),
            Subject::Genre(_) => None,
        }
    }
}
/// A title's page the viewer went on from, to a title like it or to somebody who made it, kept as
/// it stood: Back returns to it, one page at a time, instead of dropping the whole way there.
pub(super) struct Step {
    film: Film,
    /// The place that page stood over.
    place: Option<Place>,
    nav: view::TitleNav,
    meta: Option<Arc<TitleMeta>>,
    similar: Arc<Films>,
    visit: u64,
    /// It went on to a person's page, not to another title's.
    to_place: bool,
}
/// The most pages Back returns through.
const TRAIL: usize = 20;
/// What the services answered.
pub(super) enum More {
    /// Films and series of the genre popular now.
    Popular(Films, Films),
    About(backend::About),
    /// Titles directed, and acted in.
    Credits(Films, Films),
}

const DIRECTED: &str = word!("As director");
const SERIES: &str = word!("Series");
const POPULAR: &str = word!("Popular now");
const POPULAR_SERIES: &str = word!("Popular series");
fn acted_name(role: Option<Role>) -> &'static str {
    match role {
        // Mostly as themselves.
        Some(Role::Director) => word!("Appears in"),
        Some(r) if r.woman() => word!("As actress"),
        _ => word!("As actor"),
    }
}
fn shelf(name: &str, films: Films) -> Shelf {
    Shelf {
        name: name.to_owned(),
        films,
        wide: false,
    }
}
/// A genre's shelves from the index.
fn genre_shelves(genre: &Browse) -> Vec<Shelf> {
    genre
        .shelves(finder::this_year() as u16)
        .into_iter()
        .map(|(name, titles)| shelf(&name, finder::films_of(titles)))
        .collect()
}
/// A person's shelves from the index: what they are known for first.
fn person_shelves(person: Person) -> Vec<Shelf> {
    let (directed, acted) = person.work();
    let role = person.role();
    let mut shelves = vec![];
    place_credits(
        &mut shelves,
        finder::films_of(directed),
        finder::films_of(acted),
        Some(role),
    );
    shelves
}
/// Put titles on a person's shelves: what they directed, the films and the series they are in.
/// A title already there stays where it is; the others go after those.
fn place_credits(shelves: &mut Vec<Shelf>, directed: Films, acted: Films, role: Option<Role>) {
    let (films, series): (Films, Films) = acted.into_iter().partition(|m| m.kind == "movie");
    let behind = role.is_some_and(Role::mostly_directs);
    let mut wanted = [
        (DIRECTED, directed),
        (acted_name(role), films),
        (SERIES, series),
    ];
    if !behind {
        wanted.rotate_left(1);
    }
    for (name, films) in wanted {
        if films.is_empty() {
            continue;
        }
        match shelves.iter_mut().find(|s| s.name == name) {
            Some(s) => {
                let there: HashSet<String> = s.films.iter().map(|m| m.id.clone()).collect();
                s.films
                    .extend(films.into_iter().filter(|m| !there.contains(&m.id)));
            }
            None => shelves.push(shelf(name, films)),
        }
    }
}
impl App {
    /// The section of the app is on show, with nothing opened from it.
    pub(super) fn on(&self, page: Page) -> bool {
        self.page == page && self.detail.is_none() && self.place.is_none()
    }
    /// From the title's page on show to a title like it.
    pub(super) fn go_to_title(&mut self, m: Film) {
        self.leave_title(false);
        self.open(m);
    }
    /// From the title's page on show to the page of somebody who made it.
    pub(super) fn go_to_person(&mut self, name: &str, photo: Option<String>) {
        let of = self.detail.clone();
        self.leave_title(true);
        self.open_person(of.as_deref(), name, photo);
    }
    fn leave_title(&mut self, to_place: bool) {
        let Some(film) = self.detail.clone() else {
            return;
        };
        if self.trail.len() >= TRAIL {
            self.trail.remove(0);
        }
        self.trail.push(Step {
            film,
            place: self.place.clone(),
            nav: std::mem::take(&mut self.tv.title),
            meta: self.meta.clone(),
            similar: self.similar.clone(),
            visit: self.visit,
            to_place,
        });
    }
    /// Back to the title's page this one was reached from. `false` when it was not reached from
    /// one.
    pub(super) fn step_back(&mut self) -> bool {
        let here = self.detail.is_some();
        let Some(step) = self.trail.pop_if(|s| {
            if s.to_place {
                !here && self.place.is_some()
            } else {
                here
            }
        }) else {
            return false;
        };
        self.place = step.place;
        self.open(step.film);
        // Its facts are here already: the page stands as it was left.
        self.meta = step.meta;
        self.similar = step.similar;
        self.tv.title = step.nav;
        self.visit = step.visit;
        true
    }
    /// A genre's page.
    pub(super) fn open_genre(&mut self, genre: Browse) {
        self.keep_words();
        let shelves = genre_shelves(&genre);
        if shelves.is_empty() {
            return;
        }
        let live = genre.live;
        let id = self.show_place(Subject::Genre(genre), shelves, live.is_some());
        if let Some(live) = live {
            self.jobs.run(async move {
                let (movies, series) = backend::popular_in(live).await;
                Msg::Place(id, More::Popular(films(movies), films(series)))
            });
        }
    }
    /// The page of somebody the index knows.
    pub(super) fn open_known(&mut self, person: Person) {
        self.open_who(person.name(), None, Some(person));
    }
    /// The page of a person the page of the title `of` names, with the portrait it shows them by.
    fn open_person(&mut self, of: Option<&Media>, name: &str, photo: Option<String>) {
        if let Some(name) = watched::person_query(name) {
            let person = match of {
                Some(m) => atlas::person_of(m, &name),
                None => atlas::person_named(&name),
            };
            self.open_who(&name, photo, person);
        }
    }
    fn open_who(&mut self, name: &str, photo: Option<String>, person: Option<Person>) {
        let who = Who {
            name: name.to_owned(),
            // The picture its card showed, so it is there at once.
            photo: photo.or_else(|| person.and_then(|p| p.portrait(330))),
            role: person.map(Person::role),
            born: person.and_then(Person::born),
            woman: person.is_some_and(Person::woman),
            bio: String::new(),
        };
        let shelves = person.map(person_shelves).unwrap_or_default();
        let id = self.show_place(Subject::Person(Box::new(who)), shelves, true);
        let (jobs, name) = (self.jobs.clone(), name.to_owned());
        let item = person.map(Person::item);
        let Ok(rt) = backend::runtime() else { return };
        rt.spawn(async move {
            let credits = |item: u32| {
                let jobs = jobs.clone();
                async move {
                    let (directed, acted) = backend::person_credits(item).await;
                    jobs.post(Msg::Place(id, More::Credits(films(directed), films(acted))));
                }
            };
            let about = async {
                let (about, found) = backend::about_person(name, item).await;
                jobs.post(Msg::Place(id, More::About(about)));
                found
            };
            match item {
                Some(item) => {
                    task::all_of!(about, credits(item));
                }
                // Somebody the index lacks is looked for by name first.
                None => match about.await {
                    Some(item) => credits(item).await,
                    None => jobs.post(Msg::Place(id, More::Credits(vec![], vec![]))),
                },
            }
        });
    }
    /// Show a place over the page, and its number.
    fn show_place(&mut self, subject: Subject, shelves: Vec<Shelf>, waiting: bool) -> u64 {
        self.settle_page();
        self.place_id += 1;
        self.close_title();
        self.place = Some(Place {
            id: self.place_id,
            subject,
            shelves: Arc::new(shelves),
            waiting,
        });
        self.place_id
    }
    /// The title's page is left, and what it knew goes with it.
    pub(super) fn close_title(&mut self) {
        self.sources = None;
        self.theatre = None;
        self.detail = None;
        self.meta = None;
        self.episode_progress = (String::new(), Default::default());
        self.similar = Default::default();
    }
    /// What the services answered for place `id`, wherever it stands on the way back.
    pub(super) fn place_answered(&mut self, id: u64, more: More) {
        let kept = self.trail.iter_mut().filter_map(|s| s.place.as_mut());
        if let Some(place) = self.place.iter_mut().chain(kept).find(|p| p.id == id) {
            place.add(more);
        }
    }
}
/// Where the films popular now go among a genre's shelves, and where its series.
fn popular_at(list: &[Shelf]) -> usize {
    1.min(list.len())
}
fn popular_series_at(list: &[Shelf]) -> usize {
    let after = list.iter().position(|s| s.name == tr!("Series"));
    after.map_or(list.len(), |i| i + 1)
}
impl Place {
    /// The shelves as the page draws them: while what is popular now is on its way, its places are
    /// held by shelves with nothing on them yet, so that nothing moves when it is there.
    pub(super) fn drawn(&self) -> std::borrow::Cow<'_, [Shelf]> {
        let live = matches!(&self.subject, Subject::Genre(b) if b.live.is_some());
        if !(self.waiting && live) {
            return std::borrow::Cow::Borrowed(self.shelves.as_slice());
        }
        let mut list = self.shelves.to_vec();
        list.insert(popular_at(&list), shelf(POPULAR, vec![]));
        list.insert(popular_series_at(&list), shelf(POPULAR_SERIES, vec![]));
        std::borrow::Cow::Owned(list)
    }
    fn add(&mut self, more: More) {
        let role = self.person().and_then(|w| w.role);
        match more {
            More::Popular(films, series) => {
                self.waiting = false;
                let list = Arc::make_mut(&mut self.shelves);
                if !films.is_empty() {
                    list.insert(popular_at(list), shelf(POPULAR, films));
                }
                if !series.is_empty() {
                    list.insert(popular_series_at(list), shelf(POPULAR_SERIES, series));
                }
            }
            More::About(about) => {
                if let Subject::Person(who) = &mut self.subject {
                    who.bio = about.bio;
                    if who.photo.is_none() {
                        who.photo = about.photo;
                    }
                }
            }
            More::Credits(directed, acted) => {
                self.waiting = false;
                place_credits(Arc::make_mut(&mut self.shelves), directed, acted, role);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film(id: &str, kind: &str) -> Film {
        let raw = veylo_base::json!({"id": id, "type": kind, "name": id});
        Arc::new(Media::from_json(&raw, "fixture").unwrap())
    }
    fn ids(s: &Shelf) -> Vec<&str> {
        s.films.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn what_arrives_late_goes_after_what_is_there() {
        let mut shelves = vec![];
        let role = Some(Role::DirectorActor { woman: false });
        place_credits(
            &mut shelves,
            vec![film("a", "movie")],
            vec![film("b", "movie")],
            role,
        );
        assert_eq!(shelves[0].name, "As director");
        place_credits(
            &mut shelves,
            vec![film("c", "movie"), film("a", "movie")],
            vec![film("d", "series"), film("b", "movie")],
            role,
        );
        let said: Vec<_> = shelves.iter().map(|s| (s.name.as_str(), ids(s))).collect();
        assert_eq!(
            said,
            [
                ("As director", vec!["a", "c"]),
                ("As actor", vec!["b"]),
                ("Series", vec!["d"]),
            ]
        );
        // Who acts first of all has their films first.
        let mut shelves = vec![];
        let role = Some(Role::Actor { woman: true });
        place_credits(
            &mut shelves,
            vec![film("a", "movie")],
            vec![film("b", "movie")],
            role,
        );
        assert_eq!((shelves[0].name.as_str(), shelves.len()), ("As actress", 2));
    }
    #[test]
    fn a_genres_popular_titles_take_the_second_shelf() {
        let genre = atlas::asked("commedia", true, false).unwrap();
        let mut place = Place {
            id: 1,
            shelves: Arc::new(genre_shelves(&genre)),
            subject: Subject::Genre(genre),
            waiting: true,
        };
        let first = place.shelves[0].name.clone();
        place.add(More::Popular(
            vec![film("n", "movie")],
            vec![film("s", "series")],
        ));
        assert!(!place.waiting);
        assert_eq!(place.shelves[0].name, first);
        assert_eq!(place.shelves[1].name, "Popular now");
        let series = place
            .shelves
            .iter()
            .position(|s| s.name == "Series")
            .unwrap();
        assert_eq!(place.shelves[series + 1].name, "Popular series");
    }
    #[test]
    fn a_persons_line_says_what_they_do_and_since_when() {
        let who = Who {
            role: Some(Role::Director),
            born: Some(1970),
            ..Default::default()
        };
        assert_eq!(who.line(), "Director · born in 1970");
        crate::lang::TEST_LANG.set(Some(crate::lang::Lang::Italian));
        assert_eq!(who.line(), "Regista · nato nel 1970");
        let she = Who { woman: true, ..who };
        assert_eq!(she.line(), "Regista · nata nel 1970");
        crate::lang::TEST_LANG.set(None);
        assert_eq!(Who::default().line(), "");
    }
}
