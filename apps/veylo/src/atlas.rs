//! The index inside the app: about thirty thousand films and series and the people who made them,
//! made from Wikidata (CC0) by `tools/atlas/build.py`. It answers while a word is still being
//! typed, without a network: titles in English and Italian, actors and directors, genres (an
//! Italian comedy is one), and what else a film is like. The catalogs add what it lacks.
//!
//! `assets/atlas.bin` is read where it lies: columns of little-endian numbers, one entry per title
//! (in the order of their IMDb numbers) or person, and the names one after the other. Only the
//! names as they are searched (small letters, no accents) are made at run time, once, on the
//! first search.
mod browse;
mod find;
mod heard;
mod vibe;
mod who;
pub(crate) use browse::{asked, themes, themes_for, Browse, Theme};
pub(crate) use find::{fold, near_name, ready, spelled, Found, Looked, PARTS};
pub(crate) use vibe::Wish;
pub(crate) use who::{person_named, person_of, Role};

use crate::backend::{imdb_number, Media};
use serde_json::json;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

static DATA: &[u8] = include_bytes!("../assets/atlas.bin");
static ATLAS: LazyLock<Atlas> = LazyLock::new(|| Atlas::read(DATA).unwrap_or_default());

/// A title's place in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Title(u16);
/// A person's place in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Person(u16);

/// A column of numbers in the file.
#[derive(Clone, Copy, Default)]
struct Column(&'static [u8]);
impl Column {
    fn byte(self, i: usize) -> u8 {
        self.0.get(i).copied().unwrap_or(0)
    }
    fn u16(self, i: usize) -> u16 {
        self.0
            .get(i * 2..i * 2 + 2)
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(self, i: usize) -> u32 {
        self.0
            .get(i * 4..i * 4 + 4)
            .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(self, i: usize) -> u64 {
        u64::from(self.u32(i * 2)) | u64::from(self.u32(i * 2 + 1)) << 32
    }
}
/// No name (an Italian name that is the English one, a person without a portrait).
const NONE: u32 = u32::MAX;
const VERSION: u32 = 2;
/// IMDb numbers of films that show children in sexual scenes: neither the index nor anything
/// Veylo lists by itself has them (`tools/atlas/build.py` reads them from here).
const NEVER: [u32; 3] = [76749, 77682, 125845];
pub(crate) fn left_out(imdb: u32) -> bool {
    NEVER.contains(&imdb)
}

#[derive(Default)]
pub(crate) struct Atlas {
    titles: usize,
    people: usize,
    /// Genres and themes, by the bit that stands for them in `genres`.
    facets: Vec<&'static str>,
    countries: Vec<&'static str>,
    imdb: Column,
    year: Column,
    until: Column,
    minutes: Column,
    flags: Column,
    fame: Column,
    fame_it: Column,
    genres: Column,
    /// How much of the title each of them is: two bits for a plain genre, one for a theme.
    share: Column,
    country: Column,
    name: Column,
    name_it: Column,
    name_own: Column,
    /// Where a title's people start in `cast`, its directors first, and how many those are.
    cast_at: Column,
    directors: Column,
    /// How many of its players its articles name, in the order of the credits: they come first.
    billed: Column,
    /// Where the titles like it start in `like`.
    like_at: Column,
    who_name: Column,
    /// Their Wikidata numbers.
    who_item: Column,
    who_image: Column,
    who_fame: Column,
    who_fame_it: Column,
    who_flags: Column,
    who_born: Column,
    cast: Column,
    like: Column,
    /// What else titles and people are called: whose a name is, and the name.
    akas: usize,
    aka_of: Column,
    aka: Column,
    who_akas: usize,
    who_aka_of: Column,
    who_aka: Column,
    names: &'static [u8],
}

/// The plain genres, the ones that say most about a title first: a page shows one.
const TELLING: [&str; browse::PLAIN_GENRES] = [
    "Animation",
    "Documentary",
    "Horror",
    "Sci-Fi",
    "Musical",
    "Crime",
    "Western",
    "War",
    "Fantasy",
    "Comedy",
    "Romance",
    "Thriller",
    "Action",
    "Adventure",
    "Mystery",
    "Biography",
    "History",
    "Sport",
    "Family",
    "Drama",
];
/// Title flags.
const SERIES: u8 = 1;
/// Not for a shelf: found only by its name.
const HIDDEN: u8 = 2;
/// Person flags.
const ACTS: u8 = 1;
const DIRECTS: u8 = 2;
const WOMAN: u8 = 4;

impl Atlas {
    /// `None` when the file is not one this version reads.
    fn read(data: &'static [u8]) -> Option<Self> {
        let head = Column(data.get(4..)?);
        if data.get(..4)? != b"VATL" || head.u32(0) != VERSION {
            return None;
        }
        let count = |i: usize| head.u32(i) as usize;
        let (titles, people, cast, like) = (count(1), count(2), count(3), count(4));
        let (facets, countries, names) = (count(5), count(6), count(7));
        let (akas, who_akas) = (count(8), count(9));
        let mut at = 4usize + 10 * 4;
        let mut take = |len: usize| -> Option<Column> {
            let part = data.get(at..at.checked_add(len)?)?;
            at += len;
            Some(Column(part))
        };
        let mut atlas = Self {
            titles,
            people,
            facets: vec![],
            countries: vec![],
            imdb: take(titles * 4)?,
            year: take(titles * 2)?,
            until: take(titles * 2)?,
            minutes: take(titles * 2)?,
            flags: take(titles)?,
            fame: take(titles * 2)?,
            fame_it: take(titles * 2)?,
            genres: take(titles * 8)?,
            share: take(titles * 8)?,
            country: take(titles * 2)?,
            name: take(titles * 4)?,
            name_it: take(titles * 4)?,
            name_own: take(titles * 4)?,
            cast_at: take((titles + 1) * 4)?,
            directors: take(titles)?,
            billed: take(titles)?,
            like_at: take((titles + 1) * 4)?,
            who_name: take(people * 4)?,
            who_item: take(people * 4)?,
            who_image: take(people * 4)?,
            who_fame: take(people * 2)?,
            who_fame_it: take(people * 2)?,
            who_flags: take(people)?,
            who_born: take(people * 2)?,
            cast: take(cast * 2)?,
            like: take(like * 2)?,
            akas,
            aka_of: take(akas * 2)?,
            aka: take(akas * 4)?,
            who_akas,
            who_aka_of: take(who_akas * 2)?,
            who_aka: take(who_akas * 4)?,
            names: &[],
        };
        let facet_names = take(facets * 4)?;
        let country_names = take(countries * 4)?;
        atlas.names = take(names)?.0;
        atlas.facets = (0..facets)
            .map(|i| atlas.text(facet_names.u32(i)).unwrap_or_default())
            .collect();
        atlas.countries = (0..countries)
            .map(|i| atlas.text(country_names.u32(i)).unwrap_or_default())
            .collect();
        Some(atlas)
    }
    /// The name at `at`: its length in one byte, then its text.
    fn text(&self, at: u32) -> Option<&'static str> {
        if at == NONE {
            return None;
        }
        let rest = self.names.get(at as usize..)?;
        let (len, rest) = rest.split_first()?;
        std::str::from_utf8(rest.get(..usize::from(*len))?).ok()
    }
    fn all(&self) -> impl Iterator<Item = Title> {
        (0..self.titles as u16).map(Title)
    }
    fn by_imdb(&self, number: u32) -> Option<Title> {
        let (mut lo, mut hi) = (0, self.titles);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.imdb.u32(mid).cmp(&number) {
                std::cmp::Ordering::Equal => return Some(Title(mid as u16)),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }
    fn english(&self, t: Title) -> &'static str {
        self.text(self.name.u32(t.0.into())).unwrap_or_default()
    }
    /// How well known a title is in Italy, 0 to 1.
    fn known_in_italy(&self, t: Title) -> f32 {
        f32::from(self.fame_it.u16(t.0.into())) / f32::from(u16::MAX)
    }
    /// How well known a title is, 0 to 1, where the interface's language is spoken.
    fn known(&self, t: Title) -> f32 {
        let i = usize::from(t.0);
        fame(self.fame.u16(i), self.fame_it.u16(i))
    }
    fn known_person(&self, p: Person) -> f32 {
        let i = usize::from(p.0);
        fame(self.who_fame.u16(i), self.who_fame_it.u16(i))
    }
    fn is(&self, t: Title, flag: u8) -> bool {
        self.flags.byte(t.0.into()) & flag != 0
    }
    fn year_of(&self, t: Title) -> u16 {
        self.year.u16(t.0.into())
    }
    fn genres_of(&self, t: Title) -> u64 {
        self.genres.u64(t.0.into())
    }
    /// Each of the plain genres among these is more than a trace in it.
    fn has_some_of_each(&self, t: Title, mask: u64) -> bool {
        let share = self.share.u64(t.0.into());
        (0..browse::PLAIN_GENRES).all(|i| mask >> i & 1 == 0 || share >> (2 * i) & 3 != 0)
    }
    /// How much of the title these genres are, 0 to 1: Pulp Fiction is a comedy, but not first of
    /// all.
    fn share_of(&self, t: Title, mask: u64) -> f32 {
        let share = self.share.u64(t.0.into());
        let bits = (0..self.facets.len()).filter(|i| mask >> i & 1 == 1);
        let (mut all, mut sum) = (0., 0.);
        for i in bits {
            all += 1.;
            sum += if i < browse::PLAIN_GENRES {
                (share >> (2 * i) & 3) as f32 / 3.
            } else {
                (share >> (browse::PLAIN_GENRES + i) & 1) as f32
            };
        }
        if all > 0. {
            sum / all
        } else {
            0.
        }
    }
    fn made_in(&self, t: Title, country: u8) -> bool {
        let i = usize::from(t.0) * 2;
        country != 0 && (self.country.byte(i) == country || self.country.byte(i + 1) == country)
    }
    /// The mark of a country in `country`; 0 stands for none.
    fn country_mark(&self, name: &str) -> u8 {
        self.countries
            .iter()
            .position(|c| *c == name)
            .map_or(0, |i| i as u8 + 1)
    }
    /// The bits of these genres and themes together.
    fn mask(&self, names: &[&str]) -> u64 {
        names
            .iter()
            .filter_map(|n| self.facets.iter().position(|f| f == n))
            .fold(0, |mask, bit| mask | 1 << bit)
    }
    /// The people of a title, its directors first, and how many of them those are.
    fn people_of(&self, t: Title) -> (impl Iterator<Item = Person> + '_, usize) {
        let i = usize::from(t.0);
        let range = self.cast_at.u32(i) as usize..self.cast_at.u32(i + 1) as usize;
        let people = range.map(|at| Person(self.cast.u16(at)));
        (people, usize::from(self.directors.byte(i)))
    }
    fn like(&self, t: Title) -> impl Iterator<Item = Title> + '_ {
        let i = usize::from(t.0);
        (self.like_at.u32(i) as usize..self.like_at.u32(i + 1) as usize)
            .map(|at| Title(self.like.u16(at)))
    }
}
/// A place's fame between the world's and Italy's, for who reads Italian.
fn fame(world: u16, italy: u16) -> f32 {
    let of = |v: u16| f32::from(v) / f32::from(u16::MAX);
    if crate::lang::italian() {
        of(world) * 0.45 + of(italy) * 0.55
    } else {
        of(world)
    }
}

/// The index, read on first use.
pub(crate) fn atlas() -> &'static Atlas {
    &ATLAS
}
/// A title's Italian name, when the index has one: none is listed where it is the English one, nor
/// where nobody has written it down.
pub(crate) fn italian_name(imdb: &str) -> Option<&'static str> {
    let atlas = atlas();
    let t = atlas.by_imdb(imdb_number(imdb)?)?;
    atlas.text(atlas.name_it.u32(t.0.into()))
}
/// A title's name in English.
pub(crate) fn english_name(imdb: &str) -> Option<&'static str> {
    let t = atlas().by_imdb(imdb_number(imdb)?)?;
    Some(atlas().english(t))
}
/// Make what the index answers from now, off the UI thread (it takes a television a moment), so
/// that the first letter typed is answered at once.
pub(crate) fn warm() {
    find::warm();
    let _ = roles();
}
/// What each person does, by one walk over every title's credits: [`Person::work`] walks them all
/// for one.
fn roles() -> &'static [Role] {
    static ROLES: std::sync::OnceLock<Vec<Role>> = std::sync::OnceLock::new();
    ROLES.get_or_init(|| {
        let a = atlas();
        let mut counts = vec![(0u32, 0u32); a.people];
        for t in a.all() {
            let (people, directors) = a.people_of(t);
            for (i, p) in people.enumerate() {
                if let Some(count) = counts.get_mut(usize::from(p.0)) {
                    if i < directors {
                        count.0 += 1;
                    } else {
                        count.1 += 1;
                    }
                }
            }
        }
        let of = |(i, (directed, acted)): (usize, &(u32, u32))| {
            let p = Person(i as u16);
            let woman = p.is(WOMAN);
            match (p.is(ACTS), p.is(DIRECTS)) {
                (true, true) if directed * 2 >= *acted => Role::DirectorActor { woman },
                (true, true) => Role::ActorDirector { woman },
                (false, true) => Role::Director,
                _ => Role::Actor { woman },
            }
        };
        counts.iter().enumerate().map(of).collect()
    })
}
/// What the files of a title may be called: every name the index has for it, in English, in Italian,
/// in its own language, and what else it goes by ("Kimi no Na wa" for Your Name).
pub(crate) fn names(imdb: &str) -> Vec<&'static str> {
    let a = atlas();
    let Some(t) = imdb_number(imdb).and_then(|number| a.by_imdb(number)) else {
        return vec![];
    };
    let own = [a.name, a.name_it, a.name_own].map(|column| column.u32(t.0.into()));
    let others = (0..a.akas).filter(|i| a.aka_of.u16(*i) == t.0);
    let names = own.into_iter().chain(others.map(|i| a.aka.u32(i)));
    names.filter_map(|at| a.text(at)).collect()
}
/// The year a title first came out anywhere, when the index has it.
pub(crate) fn first_year(imdb: &str) -> Option<i32> {
    let a = atlas();
    let year = a.year_of(a.by_imdb(imdb_number(imdb)?)?);
    (year > 0).then_some(year.into())
}
/// Which of a title's names another film (or series, as it is one) goes by that is about as well
/// known, or better: "The Lion King" is two, and "Fast and Furious", as Italians call the first of
/// them, is the fourth.
pub(crate) fn names_of_others(names: &[String], imdb: &str, series: bool) -> Vec<String> {
    let a = atlas();
    let itself = imdb_number(imdb).and_then(|n| a.by_imdb(n));
    let fame = |t: Title| {
        let of = |column: Column| column.u16(t.0.into());
        f32::from(of(a.fame).max(of(a.fame_it)))
    };
    let known = itself.map_or(0., fame) * 0.8;
    let plain = |name: &str| {
        let name = fold(&name.replace('&', " and "));
        name.strip_prefix("the ")
            .map_or(name.clone(), str::to_owned)
    };
    // (To fold thirty thousand names takes a television a while: only those that begin alike.)
    let first = |name: &str| {
        let name = name.strip_prefix("The ").unwrap_or(name);
        let letter = name.chars().find(|c| c.is_alphanumeric())?;
        letter.nfd().next().map(|c| c.to_ascii_lowercase())
    };
    let mut wanted: Vec<_> = (names.iter())
        .map(|name| (first(name), plain(name), name, false))
        .collect();
    let another = |t: &Title| Some(*t) != itself && a.is(*t, SERIES) == series;
    for t in a.all().filter(|t| another(t) && fame(*t) >= known) {
        for name in [a.name, a.name_it].map(|column| a.text(column.u32(t.0.into()))) {
            let Some(name) = name else { continue };
            let begins = first(name);
            for (letter, wanted, _, found) in &mut wanted {
                let near = *letter == begins && name.len().abs_diff(wanted.len()) < 12;
                *found |= !*found && near && plain(name) == *wanted;
            }
        }
    }
    let found = wanted.into_iter().filter(|(.., found)| *found);
    found.map(|(_, _, name, _)| name.clone()).collect()
}
/// The index's own entry for a title, when it has it.
pub(crate) fn entry(imdb: &str) -> Option<Media> {
    atlas().by_imdb(imdb_number(imdb)?)?.media()
}
/// The title an entry of a catalog is, when the index has it.
pub(crate) fn title_of(m: &Media) -> Option<Title> {
    let id = m.id.split(':').next().unwrap_or(&m.id);
    let number = imdb_number(id).or_else(|| imdb_number(m.raw["imdb_id"].as_str()?))?;
    atlas().by_imdb(number)
}

impl Title {
    pub(crate) fn imdb(self) -> String {
        format!("tt{:07}", atlas().imdb.u32(self.0.into()))
    }
    /// Who made it: its directors first, then who plays in it.
    pub(crate) fn people(self) -> Vec<Person> {
        let mut out: Vec<Person> = vec![];
        for p in atlas().people_of(self).0 {
            if !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }
    /// Whether it is animated; not where the index does not know what kind of title it is.
    pub(crate) fn animated(self) -> Option<bool> {
        let genres = atlas().genres_of(self);
        (genres != 0).then(|| genres & atlas().mask(&["Animation"]) != 0)
    }
    /// The titles like it, nearest first.
    pub(crate) fn like(self) -> Vec<Title> {
        atlas().like(self).collect()
    }
    /// As a catalog's entry: Cinemeta knows it by the same id, so it opens, plays and is saved
    /// like any other.
    pub(crate) fn media(self) -> Option<Media> {
        let a = atlas();
        let id = self.imdb();
        let series = a.is(self, SERIES);
        let (year, until) = (a.year_of(self), a.until.u16(self.0.into()));
        let aired = match (series, year, until) {
            (_, 0, _) => String::new(),
            (false, y, _) => y.to_string(),
            (true, y, 0) => format!("{y}–"),
            (true, y, u) if u == y => y.to_string(),
            (true, y, u) => format!("{y}–{u}"),
        };
        // What it is most of all, then the rest.
        let mut genres: Vec<&str> = TELLING
            .into_iter()
            .filter(|g| a.genres_of(self) & a.mask(&[g]) != 0)
            .collect();
        let share = |g: &str| a.share_of(self, a.mask(&[g]));
        genres.sort_by(|x, y| share(y).total_cmp(&share(x)));
        genres.truncate(3);
        let runtime = match a.minutes.u16(self.0.into()) {
            0 => String::new(),
            m => format!("{m} min"),
        };
        let entry = json!({
            "id": id,
            "type": if series { "series" } else { "movie" },
            "name": a.english(self),
            "releaseInfo": aired,
            "runtime": runtime,
            "genres": genres,
            "poster": format!("https://images.metahub.space/poster/medium/{id}/img"),
            "background": format!("https://images.metahub.space/background/medium/{id}/img"),
        });
        Media::from_json(&entry, crate::backend::CINEMETA)
    }
}

impl Person {
    pub(crate) fn name(self) -> &'static str {
        let a = atlas();
        a.text(a.who_name.u32(self.0.into())).unwrap_or_default()
    }
    /// The person's Wikidata number.
    pub(crate) fn item(self) -> u32 {
        atlas().who_item.u32(self.0.into())
    }
    /// The portrait on Wikimedia Commons, `width` pixels wide (330 is one of the widths it keeps
    /// ready; it refuses others it would have to make first).
    pub(crate) fn portrait(self, width: u32) -> Option<String> {
        let a = atlas();
        let file = a.text(a.who_image.u32(self.0.into()))?;
        Some(crate::backend::commons_file(file, width))
    }
    pub(crate) fn woman(self) -> bool {
        self.is(WOMAN)
    }
    pub(crate) fn born(self) -> Option<u16> {
        Some(atlas().who_born.u16(self.0.into())).filter(|y| *y > 0)
    }
    fn is(self, flag: u8) -> bool {
        atlas().who_flags.byte(self.0.into()) & flag != 0
    }
    /// What the person is known for: directing, acting, or both, whichever is more of it first.
    pub(crate) fn role(self) -> Role {
        let known = roles().get(usize::from(self.0)).copied();
        known.unwrap_or(Role::Actor { woman: false })
    }
    /// Every title they had a hand in, in the index's order.
    fn titles(self) -> Vec<Title> {
        let a = atlas();
        let there = |t: &Title| a.people_of(*t).0.any(|p| p == self);
        a.all().filter(there).collect()
    }
    /// The titles directed and the ones acted in, the best known first; a part among the leads
    /// before one among the others.
    pub(crate) fn work(self) -> (Vec<Title>, Vec<Title>) {
        let a = atlas();
        let (mut directed, mut acted) = (vec![], vec![]);
        for t in a.all() {
            let (people, directors) = a.people_of(t);
            let billed = usize::from(a.billed.byte(t.0.into()));
            // Who directs a film and acts in it stands in both parts of its list.
            for (i, _) in people.enumerate().filter(|(_, p)| *p == self) {
                if i < directors {
                    directed.push((a.known(t), t));
                    continue;
                }
                let less = match i - directors {
                    // Nobody says how large the part is; in a series it is a guest's as often as not.
                    _ if billed == 0 && a.is(t, SERIES) => 0.25,
                    _ if billed == 0 => 0.1,
                    // Its articles name others: a moment on the screen.
                    place if place >= billed => 0.35,
                    0..=2 => 0.,
                    3..=6 => 0.08,
                    _ => 0.16,
                };
                acted.push((a.known(t) - less, t));
            }
        }
        [directed, acted]
            .map(|mut list| {
                list.sort_by(|x, y| y.0.total_cmp(&x.0));
                list.into_iter().map(|(_, t)| t).collect()
            })
            .into()
    }
}

/// People to meet before anything is typed: the ones behind the titles in `kept` (saved, liked,
/// watched), most of them first, then the best known. All have a portrait.
pub(crate) fn faces(kept: &[std::sync::Arc<Media>], most: usize) -> Vec<Person> {
    let a = atlas();
    let mut tally: std::collections::HashMap<Person, f32> = Default::default();
    for m in kept.iter().filter(|m| m.liked >= 0) {
        let Some(t) = title_of(m) else { continue };
        let (people, directors) = a.people_of(t);
        for (i, p) in people.enumerate().take(directors + 5) {
            *tally.entry(p).or_default() += if i < directors { 1. } else { 0.7 };
        }
    }
    let known = |p: Person| a.known_person(p);
    let seen = |p: Person| a.text(a.who_image.u32(p.0.into())).is_some();
    // One film is no sign of a liking; fame decides among as many.
    let mut own: Vec<(f32, Person)> = tally
        .into_iter()
        .filter(|(p, n)| *n > 1. && seen(*p))
        .map(|(p, n)| (n + known(p), p))
        .collect();
    own.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
    let mut famous: Vec<Person> = (0..a.people as u16)
        .map(Person)
        .filter(|p| seen(*p))
        .collect();
    famous.sort_by(|x, y| known(*y).total_cmp(&known(*x)));
    let mut out: Vec<Person> = own.into_iter().map(|(_, p)| p).take(most / 2).collect();
    for p in famous {
        if out.len() >= most {
            break;
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Titles like `m`, nearest first: what the index worked out from their stories, genres, people
/// and times (`tools/atlas/build.py`), or, for a title newer than the index, from what its page
/// says about it.
pub(crate) fn like(m: &Media, clues: &Clues) -> Vec<Media> {
    let a = atlas();
    let own = title_of(m);
    let mut near: Vec<Title> = own.map(|t| a.like(t).collect()).unwrap_or_default();
    // Too little is known of some titles to say what they are like.
    if near.len() < ENOUGH {
        for t in a.near(m, clues) {
            if Some(t) != own && !near.contains(&t) {
                near.push(t);
            }
        }
        near.truncate(18);
    }
    near.into_iter().filter_map(Title::media).collect()
}
/// Fewer titles than this are no row of their own.
pub(crate) const ENOUGH: usize = 8;
/// What a title's page tells about it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Clues {
    pub directors: Vec<String>,
    pub cast: Vec<String>,
    pub genres: Vec<String>,
    pub country: String,
}
impl Atlas {
    /// The titles nearest to one the index does not have: the same people first, then as many of
    /// its genres as possible, from its years and its country, the well known before the others.
    fn near(&self, m: &Media, clues: &Clues) -> Vec<Title> {
        let series = m.kind != "movie";
        let genres: Vec<&str> = m
            .genres
            .iter()
            .chain(&clues.genres)
            .map(String::as_str)
            .collect();
        let mask = self.mask(&genres);
        let people = |names: &[String], most: usize| -> Vec<Person> {
            names
                .iter()
                .take(most)
                .filter_map(|n| self.person_named(n))
                .collect()
        };
        let (directors, cast) = (people(&clues.directors, 3), people(&clues.cast, 8));
        let countries: Vec<u8> = clues
            .country
            .split(',')
            .map(|c| self.country_mark(c.trim()))
            .filter(|c| *c != 0)
            .collect();
        let year = m.first_year().unwrap_or(0);
        // Of the wanted genres, a rare one says more than Drama does.
        let weights: Vec<(u64, f32)> = (0..self.facets.len())
            .map(|bit| 1u64 << bit)
            .filter(|bit| mask & bit != 0)
            .map(|bit| {
                let with = self.all().filter(|t| self.genres_of(*t) & bit != 0).count();
                (bit, (self.titles as f32 / with.max(1) as f32).ln().max(0.2))
            })
            .collect();
        let whole: f32 = weights.iter().map(|w| w.1).sum::<f32>().max(0.1);
        let mut scored: Vec<(f32, Title)> = self
            .all()
            .filter(|t| self.is(*t, SERIES) == series && !self.is(*t, HIDDEN))
            .filter_map(|t| {
                let has = self.genres_of(t);
                let shared: f32 = weights
                    .iter()
                    .filter(|(bit, _)| has & bit != 0)
                    .map(|w| w.1)
                    .sum::<f32>()
                    / whole;
                let (who, behind) = self.people_of(t);
                let mut known: f32 = 0.;
                for (i, p) in who.enumerate() {
                    if i < behind && directors.contains(&p) {
                        known += 0.7;
                    } else if cast.contains(&p) {
                        known += 0.22;
                    }
                }
                if shared < 0.3 && known == 0. {
                    return None;
                }
                let at = i32::from(self.year_of(t));
                let apart = if year > 0 && at > 0 {
                    ((year - at).abs() as f32 / 25.).min(1.)
                } else {
                    0.5
                };
                let home = countries.iter().any(|c| self.made_in(t, *c));
                let score = shared
                    + known.min(1.2)
                    + 0.35 * f32::from(u8::from(home && !countries.is_empty()))
                    + 0.45 * self.known(t)
                    - 0.35 * apart;
                Some((score, t))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().take(18).map(|(_, t)| t).collect()
    }
}

#[cfg(test)]
mod tests;
