//! Search by vibe: the titles that a description fits best, out of the whole index. What each one
//! is about the model tells (`gist.rs`); what the words say outright is taken as said: "under two
//! hours", "a series", "from the eighties", "something like Arrival".
use super::browse::{decade, COUNTRY_WORDS, FILLERS};
use super::find::{Looked, LITTLE};
use super::{atlas, fold, title_of, Title, HIDDEN, SERIES};
use crate::{backend::Media, gist};
use std::ops::RangeInclusive;

/// What a description asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Wish {
    /// What it is to be about.
    about: Option<gist::Vector>,
    /// The title it is to be like, and whether nothing more was said of it.
    like: Option<Title>,
    just: bool,
    /// A series, or a film; either, when the words do not say.
    series: Option<bool>,
    /// It is over after so many minutes.
    minutes: Option<u16>,
    years: Option<RangeInclusive<u16>>,
    /// The mark of the country it is from.
    country: u8,
}

/// What stands before the name of a title that others are to be like.
const LIKE: [&str; 35] = [
    "something like",
    "something similar to",
    "anything like",
    "a film like",
    "films like",
    "a movie like",
    "movies like",
    "a series like",
    "series like",
    "a show like",
    "shows like",
    "similar to",
    "more like",
    "like",
    "qualcosa di simile a",
    "qualcosa come",
    "qualcosa tipo",
    "un film come",
    "un film simile a",
    "un film tipo",
    "film come",
    "film simili a",
    "film tipo",
    "una serie come",
    "una serie simile a",
    "una serie tipo",
    "serie come",
    "serie simili a",
    "serie tipo",
    "simile a",
    "simili a",
    "sullo stile di",
    "nello stile di",
    "come",
    "tipo",
];
/// "Under", however it is said.
const UNDER: [&str; 15] = [
    "under",
    "below",
    "within",
    "less than",
    "shorter than",
    "no longer than",
    "not over",
    "at most",
    "sotto",
    "entro",
    "meno di",
    "al massimo",
    "non oltre",
    "piu corto di",
    "piu breve di",
];

/// Before a time, these say that a story plays then.
const STORY: [&str; 7] = ["in", "nei", "negli", "during", "durante", "about", "sugli"];

/// The words of a description, without those that were understood.
struct Words(Vec<String>);
impl Words {
    fn text(&self) -> String {
        self.0.join(" ")
    }
    fn is(&self, at: usize, one_of: &[&str]) -> bool {
        self.0.get(at).is_some_and(|w| one_of.contains(&w.as_str()))
    }
    /// Where these words stand one after the other, and where they end.
    fn find(&self, phrase: &str) -> Option<(usize, usize)> {
        let phrase: Vec<&str> = phrase.split(' ').collect();
        let at = self
            .0
            .windows(phrase.len())
            .position(|w| *w == phrase[..])?;
        Some((at, at + phrase.len()))
    }
    /// "Under two hours", "meno di un'ora e mezza", "at most 100 minutes".
    fn runtime(&mut self) -> Option<u16> {
        for under in UNDER {
            let Some((from, mut at)) = self.find(under) else {
                continue;
            };
            while self.is(at, &["the", "le", "l", "i"]) {
                at += 1;
            }
            let Some(count) = self.0.get(at).and_then(|w| count(w)) else {
                continue;
            };
            let mut long = if self.is(at + 1, &["hour", "hours", "ora", "ore", "h"]) {
                count * 60
            } else if self.is(at + 1, &["minutes", "minute", "minuti", "min"]) {
                count
            } else {
                continue;
            };
            at += 2;
            for half in ["and a half", "e mezza", "e mezzo"] {
                if self.find(half).is_some_and(|h| h.0 == at) {
                    long += 30;
                    at += half.split(' ').count();
                }
            }
            self.0.drain(from..at);
            return Some(long);
        }
        None
    }
    /// When it was made: "from the 80s", "anni ottanta", "of 1994", "prima del 1970". A story *set
    /// in* the eighties is another matter, and a year alone may be anything ("Blade Runner 2049").
    fn years(&mut self) -> Option<RangeInclusive<u16>> {
        for i in 0..self.0.len() {
            let said = self.0[i].as_str();
            let anni = i > 0 && self.is(i - 1, &["anni"]);
            let tens = (anni || said.ends_with('s'))
                .then(|| decade(said.trim_end_matches('s')))
                .flatten();
            let year = said.parse().ok().filter(|y| (1900..2100).contains(y));
            let Some(first) = tens.or(year) else { continue };
            // What stands before it says which years are meant.
            let (mut from, mut of) = (i - usize::from(anni), false);
            while from > 0 {
                let is_of = self.is(from - 1, &["of", "from", "del", "degli", "dagli"]);
                if !is_of && !self.is(from - 1, &["the", "gli", "il"]) {
                    break;
                }
                of |= is_of;
                from -= 1;
            }
            let before = |words: &[&str]| from > 0 && self.is(from - 1, words);
            let (years, also) = if before(&["before", "prima"]) {
                (1880..=first - 1, 1)
            } else if before(&["after", "since", "dopo", "dal", "dagli"]) {
                (first..=u16::MAX, 1)
            } else if of || tens.is_some() && !before(&STORY) {
                (first..=first + if tens.is_some() { 9 } else { 0 }, 0)
            } else {
                continue;
            };
            self.0.drain(from - also..=i);
            return Some(years);
        }
        None
    }
    /// Films or series, when the words say which. (A "TV host" is somebody in a story.)
    fn series(&mut self) -> Option<bool> {
        const FILMS: [&str; 4] = ["film", "films", "movie", "movies"];
        const SERIES: [&str; 5] = ["serie", "series", "miniserie", "miniseries", "telefilm"];
        for show in ["tv show", "tv shows", "serie tv", "tv series"] {
            if let Some((from, to)) = self.find(show) {
                self.0.splice(from..to, ["series".to_owned()]);
            }
        }
        let has = |list: &[&str]| self.0.iter().any(|w| list.contains(&w.as_str()));
        let said = match (has(&FILMS), has(&SERIES)) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => None,
        };
        self.0
            .retain(|w| !FILMS.contains(&w.as_str()) && !SERIES.contains(&w.as_str()));
        said
    }
    /// What is left says nothing by itself.
    fn little(&self) -> bool {
        let nothing = |w: &String| FILLERS.contains(&w.as_str()) || LITTLE.contains(&w.as_str());
        self.0.iter().all(nothing)
    }
    /// "Something like Arrival but funny": the title, and the words after its name.
    fn like(&self) -> Option<(Title, Words)> {
        let said = self.text();
        let begins = |l: &&&str| {
            let rest = said.strip_prefix(**l);
            rest.is_some_and(|r| r.starts_with(' '))
        };
        let opener = LIKE.iter().filter(begins).max_by_key(|l| l.len())?;
        let named = &self.0[opener.split(' ').count()..];
        let but = named
            .iter()
            .position(|w| matches!(w.as_str(), "but" | "ma" | "pero"));
        let (name, more) = named.split_at(but.unwrap_or(named.len()));
        let looked = Looked::at(&name.join(" "));
        let title = looked.plain().named.or_else(|| {
            // With a slip in it, or as it sounds. ("Come" alone is "how" as often as not: there
            // only a name as it is written makes it "like".)
            let found = looked
                .forgiving(&|| true)
                .filter(|_| opener.contains(' '))?;
            found.titles.first().filter(|_| found.sure).map(|(_, t)| *t)
        })?;
        Some((title, Words(more.iter().skip(1).cloned().collect())))
    }
}
/// The number in a runtime.
fn count(word: &str) -> Option<u16> {
    Some(match word {
        "a" | "an" | "one" | "un" | "una" => 1,
        "two" | "due" => 2,
        "three" | "tre" => 3,
        "sixty" | "sessanta" => 60,
        "ninety" | "novanta" => 90,
        figures => figures.parse().ok().filter(|n| (1..=600).contains(n))?,
    })
}

impl Wish {
    /// `None` when nothing of the words is understood.
    pub(crate) fn read(said: &str) -> Option<Self> {
        let mut words = Words(fold(said).split(' ').map(str::to_owned).collect());
        let mut wish = Self {
            minutes: words.runtime(),
            ..Self::default()
        };
        let like = words.like();
        wish.series = words.series();
        if let Some((title, more)) = like {
            wish.about = gist::like(&title.imdb(), &more.text());
            (wish.like, wish.just) = (Some(title), more.0.is_empty());
            return wish.about.is_some().then_some(wish);
        }
        wish.years = words.years();
        let country = |w: &String| COUNTRY_WORDS.iter().find(|(k, _)| k == w);
        if let Some((_, country)) = words.0.iter().find_map(country) {
            wish.country = atlas().country_mark(country);
        }
        wish.about = (!words.little())
            .then(|| gist::read(&words.text()))
            .flatten();
        let asks = wish.about.is_some() || wish.years.is_some() || wish.minutes.is_some();
        asks.then_some(wish)
    }
    /// Whether a title of the index is what was said outright.
    fn takes(&self, t: Title) -> bool {
        let a = atlas();
        let long = a.minutes.u16(t.0.into());
        !a.is(t, HIDDEN)
            && Some(t) != self.like
            && self.series.is_none_or(|s| a.is(t, SERIES) == s)
            && self.minutes.is_none_or(|most| (1..=most).contains(&long))
            && (self.years.as_ref()).is_none_or(|y| y.contains(&a.year_of(t)))
    }
    /// What counts beside how near a title is: that it is from the country named, and a little
    /// that people know it.
    fn beside(&self, t: Title) -> f32 {
        let a = atlas();
        let home = self.country != 0 && a.made_in(t, self.country);
        0.08 * a.known(t) + if home { 0.12 } else { 0. }
    }
    /// The titles of the index that fit best, each with how well.
    pub(crate) fn best(&self, most: usize) -> Vec<(f32, Title)> {
        let a = atlas();
        let mut all: Vec<(f32, Title)> = match &self.about {
            Some(row) => gist::nearness(row)
                .filter_map(|(imdb, near)| Some((near, a.by_imdb(imdb)?)))
                .collect(),
            None => a.all().map(|t| (0., t)).collect(),
        };
        all.retain(|(_, t)| self.takes(*t));
        for (score, t) in &mut all {
            *score += self.beside(*t);
        }
        // What the index worked out for that very title comes first.
        let like: Vec<Title> = match self.like.filter(|_| self.just) {
            Some(t) => a.like(t).collect(),
            None => vec![],
        };
        for (score, t) in &mut all {
            if let Some(place) = like.iter().position(|l| l == t) {
                *score = 100. - place as f32;
            }
        }
        all.sort_by(|x, y| y.0.total_cmp(&x.0));
        all.truncate(most);
        all
    }
    /// How well a title fits that the index does not have; `None` for one it has, for one that is
    /// not what was said outright, and for one that nothing is known of.
    pub(crate) fn fits(&self, m: &Media) -> Option<f32> {
        let year = m.first_year().and_then(|y| u16::try_from(y).ok());
        let when = |y: &RangeInclusive<u16>| year.is_some_and(|year| y.contains(&year));
        // (How long it is its catalog may not say.)
        let said = title_of(m).is_none()
            && self.minutes.is_none()
            && self.series.is_none_or(|s| (m.kind != "movie") == s)
            && self.years.as_ref().is_none_or(when);
        let about = self.about.as_ref().filter(|_| said)?;
        Some(gist::near(&about[..], &gist::apart(&*gist::of(m)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wish(said: &str) -> Wish {
        Wish::read(said).unwrap_or_else(|| panic!("nothing understood of: {said}"))
    }
    fn best(said: &str, most: usize) -> Vec<&'static str> {
        let best = wish(said).best(most).into_iter();
        best.map(|(_, t)| atlas().english(t)).collect()
    }

    #[test]
    fn what_is_said_outright_is_understood() {
        for (said, minutes) in [
            ("old friends on a road trip, under two hours", 120),
            ("un film che scalda il cuore, sotto le due ore", 120),
            ("meno di un'ora e mezza, comico", 90),
            ("a western, less than an hour and a half", 90),
            ("horror di al massimo 100 minuti", 100),
        ] {
            assert_eq!(wish(said).minutes, Some(minutes), "{said}");
        }
        for said in [
            "two hours of terror",
            "a man under a train",
            "sotto il sole di due estati",
        ] {
            assert_eq!(wish(said).minutes, None, "{said}");
        }
        for (said, years) in [
            ("a slow thriller from the 80s", 1980..=1989),
            ("commedia sexy anni settanta", 1970..=1979),
            ("un giallo degli anni 90", 1990..=1999),
            ("space adventure of 1977", 1977..=1977),
            ("un musical di prima del 1960", 1880..=1959),
            ("western, prima degli anni 60", 1880..=1959),
            ("robots, after 2015", 2015..=u16::MAX),
            ("zombie dal 2015", 2015..=u16::MAX),
        ] {
            assert_eq!(wish(said).years, Some(years), "{said}");
        }
        // The time of a story is not when it was filmed.
        for said in [
            "growing up in the 50s",
            "una famiglia negli anni ottanta",
            "a story about the 60s",
            "a village in 1944",
            "blade runner 2049",
        ] {
            assert_eq!(wish(said).years, None, "{said}");
        }
        assert_eq!(wish("una serie su un detective cieco").series, Some(true));
        assert_eq!(wish("a film about a blind detective").series, Some(false));
        assert_eq!(wish("a blind detective").series, None);
        assert_eq!(wish("serie tv su un detective cieco").series, Some(true));
        assert_eq!(wish("a TV host is taken hostage").series, None);
        assert_eq!(Wish::read("xyzzyq"), None);
        assert_eq!(Wish::read("the"), None);
        assert_eq!(Wish::read(""), None);
    }

    #[test]
    fn what_was_asked_for_is_what_comes() {
        let a = atlas();
        let all = wish("un film di fantascienza sotto le due ore, anni 80").best(40);
        assert_eq!(all.len(), 40);
        for (_, t) in all {
            assert!((1..=120).contains(&a.minutes.u16(t.0.into())));
            assert!((1980..=1989).contains(&a.year_of(t)) && !a.is(t, SERIES));
        }
        let sharks = best("a shark attacks swimmers at the beach", 15);
        assert!(sharks.contains(&"Jaws"), "{sharks:?}");
        let squali = best("uno squalo attacca i bagnanti", 15);
        assert!(squali.contains(&"Jaws"), "{squali:?}");
    }

    #[test]
    fn like_a_title_is_like_that_title() {
        for said in [
            "Something like Arrival",
            "qualcosa come Arrival",
            "like arrival",
        ] {
            let wish = wish(said);
            assert_eq!(
                wish.like.map(|t| atlas().english(t)),
                Some("Arrival"),
                "{said}"
            );
            // First what the index worked out for that very title, then whatever is near it.
            let best = wish.best(30);
            assert!(best.iter().all(|(_, t)| Some(*t) != wish.like));
            let like: Vec<Title> = atlas().like(wish.like.unwrap()).collect();
            assert!((8..30).contains(&like.len()));
            assert!(best.iter().map(|b| b.1).take(like.len()).eq(like));
        }
        let slip = wish("films like Arival").like;
        assert_eq!(slip.map(|t| atlas().english(t)), Some("Arrival"));
        assert_eq!(
            wish("something like a long lost love of the sea").like,
            None
        );
        let funny = wish("something like Dracula but funny");
        assert!(funny.like.is_some() && !funny.just);
        // "Come" is "how" too.
        assert_eq!(wish("come sopravvivere agli zombie").like, None);
    }
}
