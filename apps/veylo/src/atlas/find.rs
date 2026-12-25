//! Finding a title or a person by the letters typed so far.
//!
//! A name answers when every word typed starts one of its words, in any order. The nearest
//! answers come first: the whole name, a name that begins with the words (after its article),
//! the words in their order, the words scattered; among those as near, the best known. Accents,
//! capitals, apostrophes, hyphens and joined words do not matter ("spiderman", "laereo"), and a
//! word nothing starts with is read as the closest one that exists ("leonrado").
use super::*;
use std::{collections::HashMap, sync::OnceLock};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

/// What a person does, as it is said beside their name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Actor { woman: bool },
    Director,
    ActorDirector { woman: bool },
    DirectorActor { woman: bool },
}
impl Role {
    /// Directing is what they are known for first.
    pub(crate) fn mostly_directs(self) -> bool {
        matches!(self, Role::Director | Role::DirectorActor { .. })
    }
    pub(crate) fn woman(self) -> bool {
        match self {
            Role::Actor { woman }
            | Role::ActorDirector { woman }
            | Role::DirectorActor { woman } => woman,
            Role::Director => false,
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Role::Actor { woman: false } => tr!("Actor"),
            Role::Actor { woman: true } => tr!("Actress"),
            Role::Director => tr!("Director"),
            Role::ActorDirector { woman: false } => tr!("Actor and director"),
            Role::ActorDirector { woman: true } => tr!("Actress and director"),
            Role::DirectorActor { woman: false } => tr!("Director and actor"),
            Role::DirectorActor { woman: true } => tr!("Director and actress"),
        }
    }
}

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
        out.push_str(match word.as_str() {
            "ii" => "2",
            "iii" => "3",
            "iv" => "4",
            "vii" => "7",
            "viii" => "8",
            "ix" => "9",
            w => w,
        });
        word.clear();
    };
    for c in text.nfd().filter(|c| !is_combining_mark(*c)) {
        if c.is_alphanumeric() {
            match c {
                'ß' => word.push_str("ss"),
                'æ' | 'Æ' => word.push_str("ae"),
                'œ' | 'Œ' => word.push_str("oe"),
                'ø' | 'Ø' => word.push('o'),
                'ł' | 'Ł' => word.push('l'),
                'đ' | 'Đ' => word.push('d'),
                'ı' => word.push('i'),
                c => word.extend(c.to_lowercase()),
            }
        } else {
            close(&mut word, &mut out);
        }
    }
    close(&mut word, &mut out);
    out
}
/// Words a title may begin with that nobody types.
const ARTICLES: [&str; 14] = [
    "the", "a", "an", "il", "lo", "la", "i", "gli", "le", "l", "un", "uno", "una", "el",
];

/// Folded names, one a line, and whose each line is.
#[derive(Default)]
struct Names {
    text: String,
    /// Where each line begins, and one past the last.
    starts: Vec<u32>,
    whose: Vec<u16>,
}
impl Names {
    fn push(&mut self, name: &str, whose: u16) {
        self.starts.push(self.text.len() as u32);
        self.whose.push(whose);
        self.text.push_str(&fold(name));
    }
    fn done(mut self) -> Self {
        self.starts.push(self.text.len() as u32);
        self
    }
    fn line(&self, i: usize) -> &str {
        &self.text[self.starts[i] as usize..self.starts[i + 1] as usize]
    }
    fn iter(&self) -> impl Iterator<Item = (&str, u16)> {
        let whose = self.whose.iter().enumerate();
        whose.map(|(i, whose)| (self.line(i), *whose))
    }
}
struct Lists {
    titles: Names,
    people: Names,
    /// The people in the order of their names, for finding one by the whole of it.
    by_name: Vec<u16>,
    /// Every word of the people's names and of the titles, for reading a mistyped one.
    words: Vec<(String, f32)>,
}
static LISTS: OnceLock<Lists> = OnceLock::new();
fn lists() -> &'static Lists {
    LISTS.get_or_init(|| {
        let a = atlas();
        let (mut titles, mut people) = (Names::default(), Names::default());
        let mut words: HashMap<String, f32> = HashMap::new();
        for t in a.all() {
            let i = usize::from(t.0);
            for at in [a.name.u32(i), a.name_it.u32(i), a.name_own.u32(i)] {
                if let Some(name) = a.text(at) {
                    titles.push(name, t.0);
                }
            }
        }
        for p in 0..a.people as u16 {
            people.push(Person(p).name(), p);
        }
        let (titles, people) = (titles.done(), people.done());
        let mut by_name: Vec<u16> = (0..a.people as u16).collect();
        by_name.sort_by(|x, y| people.line((*x).into()).cmp(people.line((*y).into())));
        let known = titles
            .iter()
            .map(|(n, w)| (n, a.known(Title(w))))
            .chain(people.iter().map(|(n, w)| (n, a.known_person(Person(w)))));
        for (name, fame) in known {
            for word in name.split(' ').filter(|w| w.len() >= 4) {
                match words.get_mut(word) {
                    Some(best) => *best = best.max(fame),
                    None => {
                        words.insert(word.to_owned(), fame);
                    }
                }
            }
        }
        Lists {
            titles,
            people,
            by_name,
            words: words.into_iter().collect(),
        }
    })
}
/// Make the lists now, off the UI thread (they take a television a moment), so that the first
/// letter typed is answered at once.
pub(crate) fn warm() {
    let _ = lists();
}
/// Whether they are made: a page that can do without them does not wait.
pub(crate) fn ready() -> bool {
    LISTS.get().is_some()
}

/// How near `name` is to what was typed, 3 nearest; `None` when it does not answer. `typed` is
/// folded, `words` its words.
fn nearness(name: &str, typed: &str, words: &[&str]) -> Option<f32> {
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
    Some(if in_order { 1.2 } else { 1. })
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
/// The same letters without the spaces between them: "spider man" begins with "spiderman".
fn begins_joined(name: &str, joined: &str) -> bool {
    let mut letters = name.bytes().filter(|b| *b != b' ');
    joined.bytes().all(|b| letters.next() == Some(b))
}

/// How near a name from elsewhere is to what was typed: the score [`search`] gives its own names
/// before their fame, so the two can be put in one order. `None` when it does not answer.
pub(crate) fn near_name(name: &str, query: &str) -> Option<f32> {
    let typed = fold(query);
    let words: Vec<&str> = typed.split(' ').filter(|w| !w.is_empty()).collect();
    nearness(&fold(name), &typed, &words)
}

/// What the index answers to a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Found {
    /// The titles with their scores: 1 to 3 for the name, up to 1.6 more for fame.
    pub titles: Vec<(f32, Title)>,
    pub people: Vec<Person>,
    /// The first person answers better than any title does: the search is for them.
    pub person_first: bool,
    /// What was read instead of a word nothing starts with.
    pub read_as: Option<String>,
    /// The words are the whole name of the first title.
    pub named: Option<Title>,
}
const TITLES: usize = 60;
const PEOPLE: usize = 12;

/// Everything the index has for `query`, nearest first.
pub(crate) fn search(query: &str) -> Found {
    let typed = fold(query);
    // One letter answers with half the index.
    if typed.chars().count() < 2 {
        return Found::default();
    }
    let found = look(&typed);
    if !found.titles.is_empty() || !found.people.is_empty() {
        return found;
    }
    let Some(read) = mended(&typed) else {
        return found;
    };
    let mut found = look(&read);
    if !found.titles.is_empty() || !found.people.is_empty() {
        found.read_as = Some(read);
    }
    found
}
fn look(typed: &str) -> Found {
    let a = atlas();
    let lists = lists();
    let words: Vec<&str> = typed.split(' ').collect();
    let joined: String = words.concat();
    let near = |name: &str| {
        nearness(name, typed, &words).or_else(|| {
            // Six letters at least: shorter ones begin too many joined names.
            (joined.len() >= 6 && begins_joined(name, &joined)).then_some(1.7)
        })
    };
    // Each title once, by its nearest name. Fame decides among names as near, and lets a very
    // well-known title pass a forgotten one that is a little nearer.
    let mut best: HashMap<u16, f32> = HashMap::new();
    let mut keep = |whose: u16, score: f32| {
        best.entry(whose)
            .and_modify(|s| *s = s.max(score))
            .or_insert(score);
    };
    for (name, whose) in lists.titles.iter() {
        if let Some(near) = near(name) {
            let t = Title(whose);
            // What is not for a shelf answers to its whole name only.
            if near < 2.9 && a.is(t, HIDDEN) {
                continue;
            }
            keep(whose, near + 1.6 * a.known(t));
        }
    }
    let mut titles: Vec<(f32, u16)> = best.drain().map(|(t, s)| (s, t)).collect();
    let mut people: Vec<(f32, u16)> = lists
        .people
        .iter()
        .filter_map(|(name, whose)| {
            let near = near(name)?;
            // A surname alone is how most people are looked for.
            let surname = name.rsplit_once(' ').is_some_and(|(_, last)| last == typed);
            let near = if surname { near.max(2.4) } else { near };
            Some((near + 1.6 * a.known_person(Person(whose)), whose))
        })
        .collect();
    let first = |list: &mut Vec<(f32, u16)>, most: usize| {
        list.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
        list.truncate(most);
    };
    first(&mut titles, TITLES);
    first(&mut people, PEOPLE);
    // Of people, only those near enough: "la" is no search for Laura.
    if typed.chars().count() < 3 {
        people.clear();
    }
    let top = people.first().map_or(0., |p| p.0);
    people.retain(|p| p.0 >= 1.3 && p.0 >= top - 1.4);
    Found {
        person_first: match (people.first(), titles.first()) {
            (Some(p), Some(t)) => p.0 > t.0,
            (Some(_), None) => true,
            _ => false,
        },
        named: titles.first().map(|(_, t)| Title(*t)).filter(|t| {
            let i = usize::from(t.0);
            [a.name.u32(i), a.name_it.u32(i), a.name_own.u32(i)]
                .into_iter()
                .filter_map(|at| a.text(at))
                .any(|name| nearness(&fold(name), typed, &words) >= Some(2.9))
        }),
        titles: titles.into_iter().map(|(s, t)| (s, Title(t))).collect(),
        people: people.into_iter().map(|(_, p)| Person(p)).collect(),
        read_as: None,
    }
}
/// The words typed with each one nothing starts with read as the closest word there is.
fn mended(typed: &str) -> Option<String> {
    let lists = lists();
    let known = |w: &str| {
        w.chars().count() < 4 || lists.words.iter().any(|(known, _)| known.starts_with(w))
    };
    let mut changed = false;
    let mended: Vec<String> = typed
        .split(' ')
        .map(|w| {
            if known(w) {
                return w.to_owned();
            }
            match closest(w, &lists.words) {
                Some(other) => {
                    changed = true;
                    other
                }
                None => w.to_owned(),
            }
        })
        .collect();
    changed.then(|| mended.join(" "))
}
/// The best-known word one slip away from `typed` (two in a long one).
fn closest(typed: &str, words: &[(String, f32)]) -> Option<String> {
    let typed: Vec<char> = typed.chars().collect();
    let most = if typed.len() >= 8 { 2 } else { 1 };
    words
        .iter()
        .filter(|(w, _)| w.len().abs_diff(typed.len()) <= most + 4)
        .filter_map(|(w, fame)| {
            let word: Vec<char> = w.chars().collect();
            // Typed in part, a word is held against as much of the other one.
            let slips = slips(&typed, &word, most)?;
            let left = word.len().abs_diff(typed.len()) as f32;
            Some((slips as f32 + 0.12 * left - 0.9 * fame, w))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, w)| w.clone())
}
/// How many letters were missed, added, changed or swapped between `typed` and the beginning of
/// `word`; `None` for more than `most`.
fn slips(typed: &[char], word: &[char], most: usize) -> Option<usize> {
    let (n, m) = (typed.len(), word.len().min(typed.len() + most));
    let mut before: Vec<usize> = vec![];
    let mut last: Vec<usize> = (0..=m).collect();
    for i in 1..=n {
        let mut row = vec![i; m + 1];
        for j in 1..=m {
            let same = usize::from(typed[i - 1] != word[j - 1]);
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + same);
            if i > 1 && j > 1 && typed[i - 1] == word[j - 2] && typed[i - 2] == word[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        if row.iter().min().is_none_or(|least| *least > most) {
            return None;
        }
        before = std::mem::replace(&mut last, row);
    }
    last.into_iter().min().filter(|s| *s <= most)
}
impl Atlas {
    /// The best-known person of exactly this name.
    pub(super) fn person_named(&self, name: &str) -> Option<Person> {
        let name = fold(name);
        let Lists {
            people, by_name, ..
        } = lists();
        let first = by_name.partition_point(|p| people.line((*p).into()) < name.as_str());
        by_name[first..]
            .iter()
            .take_while(|p| people.line((**p).into()) == name)
            .map(|p| Person(*p))
            .max_by(|x, y| self.known_person(*x).total_cmp(&self.known_person(*y)))
    }
}
/// The person a title page names, when the index has them.
pub(crate) fn person_named(name: &str) -> Option<Person> {
    atlas().person_named(name)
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
        assert!(begins_joined("spider man no way home", "spiderman"));
        assert!(begins_joined(
            "mamma ho perso l aereo",
            "mammahopersolaereo"
        ));
        assert!(!begins_joined("spider", "spiderman"));
    }

    #[test]
    fn slips_are_counted_against_the_beginning_of_a_word() {
        let of = |a: &str, b: &str, most| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            slips(&a, &b, most)
        };
        assert_eq!(
            of("leonrado", "leonardo", 2),
            Some(1),
            "two letters swapped"
        );
        assert_eq!(of("sorentino", "sorrentino", 2), Some(1), "one missed");
        assert_eq!(of("padrono", "padrino", 1), Some(1), "one changed");
        assert_eq!(of("tarantno", "tarantino", 2), Some(1));
        assert_eq!(of("scorses", "scorsese", 1), Some(0), "typed in part");
        assert_eq!(of("matrix", "inception", 2), None);
    }
}
