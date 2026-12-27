//! Finding a title or a person by the letters typed so far.
//!
//! A name answers when every word typed starts one of its words, in any order. The nearest
//! answers come first: the whole name, a name that begins with the words (after its article),
//! the words in their order, the words scattered; among those as near, the best known. Accents,
//! capitals, apostrophes, hyphens and joined words do not matter ("spiderman", "di caprio").
//! What that does not find for sure is looked for as it sounds (`heard.rs`).
use super::heard::{letters, look_near, sound};
use super::who::person_near;
use super::*;
use std::{collections::HashMap, sync::OnceLock};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

/// Letters as they are compared: small, without accents, words apart by one space, sequels'
/// numbers in figures ("Rocky II" is "rocky 2").
pub(crate) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let close = |word: &mut String, out: &mut String| {
        if word.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        let part = PARTS.contains(&out.trim_end().rsplit(' ').next().unwrap_or_default());
        out.push_str(match word.as_str() {
            "ii" => "2",
            "iii" => "3",
            "iv" => "4",
            "vii" => "7",
            "viii" => "8",
            "ix" => "9",
            w if part => figure(w),
            w => w,
        });
        word.clear();
    };
    for c in text.nfd().filter(|c| !is_combining_mark(*c)) {
        if c.is_alphanumeric() {
            match spelled(c) {
                Some(plain) => word.push_str(plain),
                None => word.extend(c.to_lowercase()),
            }
        } else {
            close(&mut word, &mut out);
        }
    }
    close(&mut word, &mut out);
    out
}
/// How a letter is written by who has no key for it, where it is no other one with an accent:
/// "Jo Nesbo" for "Jo Nesbø".
pub(crate) fn spelled(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' | 'ẞ' => "ss",
        'æ' | 'Æ' => "ae",
        'œ' | 'Œ' => "oe",
        'ø' | 'Ø' => "o",
        'ł' | 'Ł' => "l",
        'đ' | 'Đ' => "d",
        'ı' => "i",
        _ => return None,
    })
}
/// Words after which a number is meant, however it is written: "Part Two", "Parte due", "Vol. I".
pub(crate) const PARTS: [&str; 14] = [
    "part", "parte", "chapter", "capitolo", "volume", "vol", "episode", "episodio", "act", "atto",
    "season", "stagione", "book", "libro",
];
/// A number in figures, when the word is one.
pub(super) fn figure(word: &str) -> &str {
    match word {
        "i" | "one" | "uno" | "primo" | "prima" => "1",
        "two" | "due" | "secondo" | "seconda" => "2",
        "three" | "tre" | "terzo" | "terza" => "3",
        "four" | "quattro" => "4",
        "v" | "five" | "cinque" => "5",
        "vi" | "six" | "sei" => "6",
        "seven" | "sette" => "7",
        "eight" | "otto" => "8",
        "nine" | "nove" => "9",
        "x" | "ten" | "dieci" => "10",
        "eleven" | "undici" => "11",
        "twelve" | "dodici" => "12",
        w => w,
    }
}
/// Words a title may begin with that nobody types.
pub(super) const ARTICLES: [&str; 14] = [
    "the", "a", "an", "il", "lo", "la", "i", "gli", "le", "l", "un", "uno", "una", "el",
];
/// Words that are often typed where a name has none, or another one.
pub(super) const LITTLE: [&str; 38] = [
    "the", "a", "an", "of", "and", "in", "on", "to", "il", "lo", "la", "i", "gli", "le", "l", "un",
    "uno", "una", "e", "ed", "di", "da", "de", "del", "della", "dei", "degli", "delle", "d", "con",
    "per", "nel", "nella", "al", "el", "y", "et", "und",
];
/// Texts one after the other, each by its place.
#[derive(Default)]
pub(super) struct Texts {
    text: String,
    starts: Vec<u32>,
}
impl Texts {
    fn push(&mut self, text: &str) -> u32 {
        self.starts.push(self.text.len() as u32);
        self.text.push_str(text);
        self.starts.len() as u32 - 1
    }
    pub(super) fn get(&self, i: usize) -> &str {
        let end = self.starts.get(i + 1);
        &self.text[self.starts[i] as usize..end.map_or(self.text.len(), |e| *e as usize)]
    }
}
/// Every different word of the names: as it is written and as it sounds.
#[derive(Default)]
pub(super) struct Words {
    pub written: Texts,
    pub sounds: Texts,
    /// The letters in the sound of each, a bit for one: what lacks too many is not compared.
    pub letters: Vec<u32>,
    /// The places of the numbers in words ("seven", which sounds as "7" does).
    pub numbers: Vec<u32>,
}
/// Folded names, one a line, whose each line is and the words it is made of.
#[derive(Default)]
pub(super) struct Names {
    lines: Texts,
    pub whose: Vec<u16>,
    /// The words of all the lines, by their places in [`Words`], and where each line's begin.
    words: Vec<u32>,
    first: Vec<u32>,
}
impl Names {
    fn push(&mut self, name: &str, whose: u16, words: &mut Words, known: &mut Known) {
        let name = fold(name);
        self.lines.push(&name);
        self.whose.push(whose);
        self.first.push(self.words.len() as u32);
        for w in name.split(' ').filter(|w| !w.is_empty()) {
            let place = known.get(w).copied().unwrap_or_else(|| {
                let sound = sound(w);
                words.letters.push(letters(&sound));
                words.sounds.push(&sound);
                let place = words.written.push(w);
                if w.len() > 2 && figure(w) != w {
                    words.numbers.push(place);
                }
                known.insert(w.to_owned(), place);
                place
            });
            self.words.push(place);
        }
    }
    pub(super) fn line(&self, i: usize) -> &str {
        self.lines.get(i)
    }
    pub(super) fn words_of(&self, i: usize) -> &[u32] {
        let end = self.first.get(i + 1);
        &self.words[self.first[i] as usize..end.map_or(self.words.len(), |e| *e as usize)]
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, u16)> {
        let whose = self.whose.iter().enumerate();
        whose.map(|(i, whose)| (self.line(i), *whose))
    }
}
/// The places of the words met so far, while the lists are made.
type Known = HashMap<String, u32>;
pub(super) struct Lists {
    pub titles: Names,
    pub people: Names,
    /// The people in the order of their names, for finding one by the whole of it.
    pub by_name: Vec<u16>,
    pub words: Words,
}
static LISTS: OnceLock<Lists> = OnceLock::new();
pub(super) fn lists() -> &'static Lists {
    LISTS.get_or_init(|| {
        let a = atlas();
        let (mut titles, mut people) = (Names::default(), Names::default());
        let (mut words, mut known) = (Words::default(), Known::new());
        for t in a.all() {
            let i = usize::from(t.0);
            for at in [a.name.u32(i), a.name_it.u32(i), a.name_own.u32(i)] {
                if let Some(name) = a.text(at) {
                    titles.push(name, t.0, &mut words, &mut known);
                }
            }
        }
        for p in 0..a.people as u16 {
            people.push(Person(p).name(), p, &mut words, &mut known);
        }
        // What else they are called, after the names they go by.
        for i in 0..a.akas {
            if let Some(name) = a.text(a.aka.u32(i)) {
                titles.push(name, a.aka_of.u16(i), &mut words, &mut known);
            }
        }
        for i in 0..a.who_akas {
            if let Some(name) = a.text(a.who_aka.u32(i)) {
                people.push(name, a.who_aka_of.u16(i), &mut words, &mut known);
            }
        }
        let mut by_name: Vec<u16> = (0..a.people as u16).collect();
        by_name.sort_by(|x, y| people.line((*x).into()).cmp(people.line((*y).into())));
        Lists {
            titles,
            people,
            by_name,
            words,
        }
    })
}
/// Makes the lists.
pub(super) fn warm() {
    let _ = lists();
}
/// Whether they are made: a page that can do without them does not wait.
pub(crate) fn ready() -> bool {
    LISTS.get().is_some()
}
/// How near `name` is to what was typed, 3 nearest; `None` when it does not answer. `typed` is
/// folded, `words` its words.
pub(super) fn nearness(name: &str, typed: &str, words: &[&str]) -> Option<f32> {
    if words.is_empty() {
        return None;
    }
    if name == typed {
        return Some(3.);
    }
    let bare = name
        .split_once(' ')
        .filter(|(first, _)| ARTICLES.contains(first))
        .map_or(name, |(_, rest)| rest);
    if bare == typed {
        return Some(2.9);
    }
    // Begins with it; a whole word more than a part of one ("dune" is not first "dunedin").
    let begins = |n: &str| {
        n.strip_prefix(typed)
            .map(|rest| if rest.starts_with(' ') { 2.1 } else { 1.9 })
    };
    if let Some(near) = begins(name).or_else(|| begins(bare)) {
        return Some(near);
    }
    // Each begins the next word of it: "russel crow".
    let mut parts = bare.split(' ');
    if words.len() > 1
        && words
            .iter()
            .all(|w| parts.next().is_some_and(|n| n.starts_with(w)))
    {
        return Some(1.8);
    }
    // Every word typed starts a word of the name: in their order, or scattered.
    let mut from = 0;
    let mut in_order = true;
    for w in words {
        match word_at(name, w, from) {
            Some(at) => from = at + w.len(),
            None => {
                in_order = false;
                word_at(name, w, 0)?;
            }
        }
    }
    if in_order {
        return Some(1.2);
    }
    // One word of the name does not answer for two ("la la land" is not John Landis).
    (name.split(' ').count() >= words.len()).then_some(1.)
}
/// Where in `name`, from `from` on, a word begins with `start`.
fn word_at(name: &str, start: &str, from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(i) = name.get(at..)?.find(start) {
        let found = at + i;
        if found == 0 || name.as_bytes()[found - 1] == b' ' {
            return Some(found);
        }
        at = found + 1;
        while !name.is_char_boundary(at) {
            at += 1;
        }
    }
    None
}
/// Where the letters typed stand in a name when the spaces of both are left out.
struct Run {
    /// From its first word (or the one after its article) on, not from a later one.
    first: bool,
    /// Up to the end of a word, and of the whole name.
    ends: bool,
    last: bool,
}
/// The same letters without the spaces between them, from the beginning of one of its words on:
/// "spider man" has "spiderman", "leonardo dicaprio" has "di caprio", "robert de niro" "deniro".
fn run(name: &str, joined: &str) -> Option<Run> {
    let letters = name.as_bytes();
    let mut at = 0;
    loop {
        let mut rest = joined.bytes();
        let mut next = rest.next();
        let mut i = at;
        while next.is_some() && i < letters.len() {
            if letters[i] != b' ' {
                if Some(letters[i]) != next {
                    break;
                }
                next = rest.next();
            }
            i += 1;
        }
        if next.is_none() {
            return Some(Run {
                first: at == 0 || ARTICLES.contains(&&name[..at - 1]),
                ends: i == letters.len() || letters[i] == b' ',
                last: i == letters.len(),
            });
        }
        at += name[at..].find(' ')? + 1;
    }
}
pub(super) fn nearness_joined(name: &str, joined: &str) -> Option<f32> {
    let letters = joined.chars().count();
    if letters < 4 {
        return None;
    }
    let run = run(name, joined)?;
    // Short ones have to be whole words: "xmen" is the X-Men, not the beginning of anything.
    match (run.first, run.ends) {
        (true, true) if run.last => Some(2.8),
        (true, true) => Some(1.9),
        (true, false) if letters >= 6 => Some(1.7),
        (false, true) if letters >= 5 && run.last => Some(1.6),
        (false, _) if letters >= 6 => Some(1.1),
        _ => None,
    }
}
/// How near a name from elsewhere is to what was typed: the score [`search`] gives its own names
/// before their fame, so the two can be put in one order. `None` when it does not answer.
pub(crate) fn near_name(name: &str, query: &str) -> Option<f32> {
    let typed = fold(query);
    let words: Vec<&str> = typed.split(' ').filter(|w| !w.is_empty()).collect();
    let name = fold(name);
    // ("spiderman" is the Spider-Man of a new film as it is of the ones known.)
    nearness(&name, &typed, &words).or_else(|| nearness_joined(&name, &words.concat()))
}
/// What the index answers to a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Found {
    /// The titles with their scores: 1 to 3 for the name, up to 1.6 more for fame.
    pub titles: Vec<(f32, Title)>,
    pub people: Vec<Person>,
    /// The first person answers better than any title does: the search is for them.
    pub person_first: bool,
    /// What the words were read as, when nothing is called what was typed.
    pub read_as: Option<String>,
    /// A name is just what was typed, or, read as it sounds, the whole of it is somebody's or a
    /// title's: the words ask for nothing else.
    pub sure: bool,
    /// The words are the whole name of the first title.
    pub named: Option<Title>,
}
const TITLES: usize = 60;
const PEOPLE: usize = 12;
/// What answers, with its score, nearest first.
#[derive(Clone, Default)]
pub(super) struct Hits {
    pub titles: Vec<(f32, u16)>,
    pub people: Vec<(f32, u16)>,
    /// How near the nearest name is, whoever's it is.
    pub near: f32,
    /// How many there were before the farther ones were left out.
    pub all: usize,
    /// The best of them is the whole of what was typed, read as it sounds.
    pub entire: bool,
}
impl Hits {
    /// Nobody wants the words read another way: a name is what was typed, or begins with it, and
    /// is not one nobody knows.
    fn sure(&self) -> bool {
        self.near >= 1.9 && self.best() >= 2.6
    }
    pub(super) fn best(&self) -> f32 {
        let of = |list: &[(f32, u16)]| list.first().map_or(0., |h| h.0);
        of(&self.titles).max(of(&self.people))
    }
    /// The nearest first, and no more than are looked at.
    pub(super) fn sorted(mut self) -> Self {
        for (list, most) in [(&mut self.titles, TITLES), (&mut self.people, PEOPLE)] {
            list.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
            list.truncate(most);
        }
        self
    }
    /// Both, each once by its better score.
    fn and(mut self, other: Self) -> Self {
        for (list, more) in [
            (&mut self.titles, other.titles),
            (&mut self.people, other.people),
        ] {
            for (score, whose) in more {
                match list.iter_mut().find(|h| h.1 == whose) {
                    Some(h) => h.0 = h.0.max(score),
                    None => list.push((score, whose)),
                }
            }
        }
        self.sorted()
    }
}
/// Everything the index has for some words, nearest first: as they are written ([`Looked::plain`]),
/// and, where that is not sure, as they sound and with a slip in them.
pub(crate) struct Looked {
    typed: String,
    hits: Hits,
}
impl Looked {
    pub(crate) fn at(query: &str) -> Self {
        let typed = fold(query);
        // One letter answers with half the index.
        let hits = if typed.chars().count() < 2 {
            Hits::default()
        } else {
            look(&typed)
        };
        Self { typed, hits }
    }
    pub(crate) fn plain(&self) -> Found {
        Found {
            sure: self.hits.sure(),
            ..found(self.hits.clone(), &self.typed, None)
        }
    }
    /// `wanted`: whether somebody still waits for it, asked between one pass over the names and
    /// the next (each takes a television a while). None once nobody does.
    pub(crate) fn forgiving(self, wanted: &dyn Fn() -> bool) -> Option<Found> {
        if self.hits.sure() || self.typed.chars().count() < 2 {
            return Some(self.plain());
        }
        let (near, read) = look_near(&self.typed, wanted)?;
        let entire = near.entire;
        // As it is written comes before as it may have been meant, unless that is much the better.
        if near.best() < self.hits.best() + 0.3 {
            return Some(self.plain());
        }
        let Self { typed, hits } = self;
        Some(Found {
            sure: entire,
            ..found(hits.and(near), &typed, read.filter(|r| *r != typed))
        })
    }
}
/// Both at once. With `forgiving`, words that name nothing are read as they sound.
#[cfg(test)]
pub(crate) fn search(query: &str, forgiving: bool) -> Found {
    let looked = Looked::at(query);
    if forgiving {
        looked.forgiving(&|| true).unwrap()
    } else {
        looked.plain()
    }
}
/// Whether a word is one of the names' own: several of them have it.
pub(super) fn is_a_names(word: &str) -> bool {
    let lists = lists();
    let written = &lists.words.written;
    let place = (0..lists.words.letters.len()).find(|i| written.get(*i) == word);
    let Some(place) = place.map(|p| p as u32) else {
        return false;
    };
    let words = lists.titles.words.iter().chain(&lists.people.words);
    words.filter(|w| **w == place).take(3).count() == 3
}
/// Each one once, by its nearest name.
pub(super) fn once(hits: impl Iterator<Item = (f32, u16)>) -> Vec<(f32, u16)> {
    let mut best: HashMap<u16, f32> = HashMap::new();
    for (score, whose) in hits {
        let kept = best.entry(whose).or_insert(score);
        *kept = kept.max(score);
    }
    best.into_iter().map(|(whose, s)| (s, whose)).collect()
}
/// How well known one is, as it counts beside how near its name is. Fame decides among names as
/// near, and lets a very well-known one pass a forgotten one that is a little nearer.
pub(super) fn title_fame(t: u16) -> f32 {
    1.6 * atlas().known(Title(t))
}
pub(super) fn person_fame(p: u16) -> f32 {
    1.6 * atlas().known_person(Person(p))
}
/// What answers the words as they are written.
fn look(typed: &str) -> Hits {
    let a = atlas();
    let lists = lists();
    let words: Vec<&str> = typed.split(' ').collect();
    let joined: String = words.concat();
    let mut nearest: f32 = 0.;
    let titles = lists.titles.iter().filter_map(|(name, whose)| {
        let near = nearness(name, typed, &words).or_else(|| nearness_joined(name, &joined))?;
        // What is not for a shelf answers to its whole name only.
        if near < 2.9 && a.is(Title(whose), HIDDEN) {
            return None;
        }
        nearest = nearest.max(near);
        Some((near + title_fame(whose), whose))
    });
    let titles = once(titles);
    let people = lists.people.iter().filter_map(|(name, whose)| {
        let near = person_near(name, typed, &words, &joined)?;
        nearest = nearest.max(near);
        Some((near + person_fame(whose), whose))
    });
    Hits {
        people: once(people),
        titles,
        near: nearest,
        all: 0,
        entire: false,
    }
    .sorted()
}
fn found(hits: Hits, typed: &str, read_as: Option<String>) -> Found {
    let a = atlas();
    let typed = read_as.as_deref().unwrap_or(typed);
    let words: Vec<&str> = typed.split(' ').collect();
    let Hits {
        titles, mut people, ..
    } = hits;
    // Of people, only those near enough: "la" is no search for Laura.
    if typed.chars().count() < 3 {
        people.clear();
    }
    let named = titles.first().map(|(_, t)| Title(*t)).filter(|t| {
        let i = usize::from(t.0);
        [a.name.u32(i), a.name_it.u32(i), a.name_own.u32(i)]
            .into_iter()
            .filter_map(|at| a.text(at))
            .any(|name| nearness(&fold(name), typed, &words) >= Some(2.9))
    });
    let top = people.first().map_or(0., |p| p.0);
    // Who only happens to have a word like it is not looked for with a title's whole name.
    let title = titles
        .first()
        .filter(|_| named.is_some())
        .map_or(0., |t| t.0);
    people.retain(|p| p.0 >= 1.3 && p.0 >= top - 1.4 && p.0 >= title - 1.6);
    Found {
        person_first: match (people.first(), titles.first()) {
            (Some(p), Some(t)) => p.0 > t.0,
            (Some(_), None) => true,
            _ => false,
        },
        named,
        titles: titles.into_iter().map(|(s, t)| (s, Title(t))).collect(),
        people: people.into_iter().map(|(_, p)| Person(p)).collect(),
        read_as,
        sure: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_folded_the_way_people_type() {
        assert_eq!(fold("Mamma, ho perso l'aereo"), "mamma ho perso l aereo");
        assert_eq!(
            fold("  Amélie — Il favoloso  mondo"),
            "amelie il favoloso mondo"
        );
        assert_eq!(fold("Rocky III"), "rocky 3");
        assert_eq!(fold("Spider-Man: No Way Home"), "spider man no way home");
        assert_eq!(fold("Così è (se vi pare)"), "cosi e se vi pare");
        assert_eq!(fold("Dune - Parte due"), "dune parte 2");
        assert_eq!(fold("The Godfather Part III"), "the godfather part 3");
        assert_eq!(fold("Due cuori e una capanna"), "due cuori e una capanna");
        assert_eq!(fold("Łukasz Żal"), "lukasz zal");
    }

    fn near(name: &str, typed: &str) -> Option<f32> {
        let words: Vec<&str> = typed.split(' ').collect();
        nearness(name, typed, &words)
    }

    #[test]
    fn nearer_names_score_higher() {
        let whole = near("dune", "dune").unwrap();
        let after_article = near("the godfather", "godfather").unwrap();
        let begins = near("dune part two", "dune").unwrap();
        let part = near("dunedin", "dune").unwrap();
        let ordered = near("the lord of the rings", "lord rings").unwrap();
        let scattered = near("the lord of the rings", "rings lord").unwrap();
        assert!(whole > after_article && after_article > begins);
        assert!(begins > part && part > ordered && ordered > scattered);
        assert_eq!(near("the godfather", "father"), None, "not inside a word");
        assert_eq!(near("the godfather", "god mother"), None);
        assert_eq!(
            near("john landis", "la la land"),
            None,
            "one word is not two"
        );
    }

    #[test]
    fn joined_and_parted_words_are_the_same() {
        let near = |name: &str, typed: &str| nearness_joined(name, typed).unwrap_or(0.);
        assert_eq!(near("top gun", "topgun"), 2.8);
        assert!(near("spider man no way home", "spiderman") > 1.8);
        assert!(near("mamma ho perso l aereo", "mammahopersolaereo") > 2.);
        assert!(near("the x files", "xfiles") > 2.);
        assert_eq!(near("spider", "spiderman"), 0.);
        // From a later word on, and to the end: a surname.
        assert_eq!(near("robert de niro", "deniro"), 1.6);
        assert_eq!(near("leonardo dicaprio", "dicaprio"), 1.6);
        // A few letters have to be whole words.
        assert!(near("x men apocalypse", "xmen") > 1.8);
        assert_eq!(near("x menace", "xmen"), 0.);
    }
}
