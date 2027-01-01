//! Writes the index inside the app (`apps/veylo/src/atlas.rs` reads it): columns of numbers, one behind the other, and
//! at the end every name once.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};
use veylo_base::letters::bare;

use super::folder::Folder;
use super::genres::GENRES;
use super::people::Person;
use super::titles::{numbers, Tidy, Title};

const VERSION: u32 = 2;
/// From how well known on a title is looked for by its other names.
const KNOWN: f64 = 0.3;
const NONE: u32 = u32::MAX;
const SERIES: u8 = 1;
const HIDDEN: u8 = 2;

/// As the app compares names (`atlas/find.rs` `fold`), about.
pub fn spelled(name: &str) -> String {
    let bare: String = bare(name).collect();
    let bare = bare.to_lowercase();
    let words = bare.split(|letter: char| !letter.is_ascii_alphanumeric());
    words
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
/// Of what else something is called, what its own names do not answer to already.
fn also_called(tidy: &Tidy, names: &[&str], others: &[String], most: usize) -> Vec<String> {
    // A name in another alphabet leaves nothing to compare, and nothing is part of everything: with it "Kimi no Na wa"
    // and every other title spoken in Japanese, Korean or Chinese lost these.
    let mut have: Vec<String> = names
        .iter()
        .map(|name| spelled(name))
        .filter(|name| !name.is_empty())
        .collect();
    let mut all = Vec::new();
    for other in others {
        let long = other.chars().count();
        let is_ours = |letter: char| matches!(letter, '\0'..='\u{24f}' | '\u{2010}'..='\u{2026}');
        if !(3..=60).contains(&long) || !other.chars().all(is_ours) {
            continue;
        }
        let other = tidy.name(other);
        let said = spelled(&other);
        let letters = said.replace(' ', "");
        if letters.len() < 2 {
            continue;
        }
        // "Leonardo Wilhelm DiCaprio" says no more than "Leonardo DiCaprio", nor does a part of it.
        let words: HashSet<&str> = said.split(' ').collect();
        let is_known = |known: &String| {
            known.split(' ').all(|word| words.contains(word))
                || known.contains(&said)
                || letters == known.replace(' ', "")
        };
        if have.iter().any(is_known) {
            continue;
        }
        have.push(said);
        all.push(other);
    }
    all.truncate(most);
    all
}

#[derive(Default)]
struct Names {
    data: Vec<u8>,
    at: HashMap<String, u32>,
}
impl Names {
    fn put(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return NONE;
        }
        if let Some(at) = self.at.get(text) {
            return *at;
        }
        let at = self.data.len() as u32;
        // (The longest are 200 bytes: `titles`, `people`.)
        self.data.push(text.len() as u8);
        self.data.extend(text.as_bytes());
        self.at.insert(text.to_owned(), at);
        at
    }
    /// All of an index, for more to be put there.
    fn read(data: &[u8]) -> Result<(Self, HashMap<u32, String>)> {
        let mut names = Self {
            data: data.to_vec(),
            at: HashMap::new(),
        };
        let (mut by_place, mut at) = (HashMap::new(), 0);
        while at < data.len() {
            let text = data
                .get(at + 1..at + 1 + usize::from(data[at]))
                .context("a name that is cut off")?;
            let text = std::str::from_utf8(text)?.to_owned();
            names.at.entry(text.clone()).or_insert(at as u32);
            at += 1 + text.len();
            by_place.insert((at - 1 - text.len()) as u32, text);
        }
        Ok((names, by_place))
    }
}

#[derive(Default)]
struct Columns(Vec<u8>);
impl Columns {
    fn one(&mut self, all: impl IntoIterator<Item = u8>) {
        self.0.extend(all);
    }
    fn two(&mut self, all: impl IntoIterator<Item = u16>) {
        self.0.extend(all.into_iter().flat_map(u16::to_le_bytes));
    }
    fn four(&mut self, all: impl IntoIterator<Item = u32>) {
        self.0.extend(all.into_iter().flat_map(u32::to_le_bytes));
    }
    fn eight(&mut self, all: impl IntoIterator<Item = u64>) {
        self.0.extend(all.into_iter().flat_map(u64::to_le_bytes));
    }
}
fn share(v: f64) -> u16 {
    (v * 65535.).round_ties_even().clamp(0., 65535.) as u16
}

pub fn write(titles: &[Title], people: &[Person], like: &[Vec<usize>], to: &Path) -> Result<()> {
    let mut order: Vec<usize> = (0..titles.len()).collect();
    order.sort_by_key(|at| titles[*at].imdb);
    let mut places = vec![0_u16; titles.len()];
    order
        .iter()
        .enumerate()
        .for_each(|(place, at)| places[*at] = place as u16);
    let who: HashMap<&str, u16> = people
        .iter()
        .enumerate()
        .map(|(at, one)| (&*one.q, at as u16))
        .collect();
    let sorted = || order.iter().map(|at| &titles[*at]);
    let mut names = Names::default();

    let mut tally: Vec<(&str, usize)> = Vec::new();
    for country in sorted().flat_map(|title| title.country.iter().take(2)) {
        match tally.iter_mut().find(|(known, _)| known == country) {
            Some((_, many)) => *many += 1,
            None => tally.push((country, 1)),
        }
    }
    tally.sort_by_key(|(_, many)| std::cmp::Reverse(*many));
    let countries: Vec<&str> = tally
        .iter()
        .take(200)
        .map(|(name, _)| *name)
        .filter(|name| !name.is_empty())
        .collect();
    let mark = |country: Option<&&String>| {
        let place = country.and_then(|country| countries.iter().position(|one| one == country));
        place.map_or(0, |place| place as u8 + 1)
    };
    // Italy is kept when it is one of a co-production's many countries.
    let pair = |title: &Title| {
        let is_italy = |country: &&String| *country == "Italy";
        let mut from: Vec<&String> = title.country.iter().collect();
        if title
            .country
            .iter()
            .skip(2)
            .any(|country| is_italy(&country))
        {
            from.sort_by_key(|country| !is_italy(country));
        }
        [mark(from.first()), mark(from.get(1))]
    };

    let (mut cast, mut cast_at, mut behind) = (Vec::new(), vec![0], Vec::new());
    let (mut sims, mut like_at) = (Vec::new(), vec![0]);
    for at in &order {
        let title = &titles[*at];
        let known = |all: &[String]| {
            all.iter()
                .filter_map(|person| who.get(&**person))
                .copied()
                .collect::<Vec<_>>()
        };
        let directors = known(&title.directors[..title.directors.len().min(3)]);
        behind.push(directors.len() as u8);
        cast.extend(directors);
        cast.extend(known(&title.top));
        cast_at.push(cast.len() as u32);
        sims.extend(like[*at].iter().map(|other| places[*other]));
        like_at.push(sims.len() as u32);
    }
    let tidy = Tidy::new();
    let (mut akas, mut who_akas) = (Vec::new(), Vec::new());
    for (at, title) in sorted()
        .enumerate()
        .filter(|(_, title)| title.known() >= KNOWN && !title.hidden)
    {
        let others = also_called(&tidy, &[&title.en, &title.it, &title.own], &title.aka, 3);
        akas.extend(others.iter().map(|name| (at as u16, names.put(name))));
    }
    for (at, person) in people.iter().enumerate() {
        let others = also_called(&tidy, &[&person.name], &person.aka, 2);
        who_akas.extend(others.iter().map(|name| (at as u16, names.put(name))));
    }

    let mut body = Columns::default();
    body.four(sorted().map(|title| title.imdb));
    body.two(sorted().map(|title| title.year));
    body.two(sorted().map(|title| title.until));
    // (Shorter than that they are no whole film and no episode.)
    let long = |title: &Title| {
        if title.minutes >= if title.is_series { 15 } else { 40 } {
            title.minutes
        } else {
            0
        }
    };
    body.two(sorted().map(long));
    let flags = |title: &Title| if title.is_series { SERIES } else { 0 } | if title.hidden { HIDDEN } else { 0 };
    body.one(sorted().map(flags));
    body.two(sorted().map(|title| share(title.fame)));
    body.two(sorted().map(|title| share(title.fame_it)));
    body.eight(sorted().map(|title| title.mask));
    body.eight(sorted().map(|title| title.share));
    body.one(sorted().flat_map(pair));
    body.four(
        sorted()
            .map(|title| names.put(&title.en))
            .collect::<Vec<_>>(),
    );
    body.four(
        sorted()
            .map(|title| names.put(&title.it))
            .collect::<Vec<_>>(),
    );
    body.four(
        sorted()
            .map(|title| names.put(&title.own))
            .collect::<Vec<_>>(),
    );
    body.four(cast_at);
    body.one(behind);
    body.one(sorted().map(|title| title.billed as u8));
    body.four(like_at);
    body.four(
        people
            .iter()
            .map(|one| names.put(&one.name))
            .collect::<Vec<_>>(),
    );
    body.four(people.iter().map(|one| one.q[1..].parse().unwrap_or(0)));
    body.four(
        people
            .iter()
            .map(|one| names.put(&one.image))
            .collect::<Vec<_>>(),
    );
    body.two(people.iter().map(|one| share(one.fame)));
    body.two(people.iter().map(|one| share(one.fame_it)));
    body.one(people.iter().map(|one| one.flags));
    body.two(people.iter().map(|one| one.born));
    let (credits, likenesses) = (cast.len(), sims.len());
    body.two(cast);
    body.two(sims);
    for akas in [&akas, &who_akas] {
        body.two(akas.iter().map(|(at, _)| *at));
        body.four(akas.iter().map(|(_, name)| *name));
    }
    body.four(GENRES.map(|(name, _)| names.put(name)));
    body.four(
        countries
            .iter()
            .map(|name| names.put(name))
            .collect::<Vec<_>>(),
    );
    let many = [
        titles.len(),
        people.len(),
        credits,
        likenesses,
        GENRES.len(),
        countries.len(),
        names.data.len(),
        akas.len(),
        who_akas.len(),
    ];
    let mut whole = Columns(b"VATL".to_vec());
    whole.four([VERSION]);
    whole.four(many.map(|many| many as u32));
    whole.one(body.0);
    let long = names.data.len();
    whole.one(names.data);
    std::fs::write(to, &whole.0)?;
    println!(
        "{}: {:.2} MB, {} titles, {} people, {credits} credits, {likenesses} likenesses, {} + {} other names, {:.2} MB \
         of names",
        to.display(),
        whole.0.len() as f64 / 1e6,
        titles.len(),
        people.len(),
        akas.len(),
        who_akas.len(),
        long as f64 / 1e6
    );
    Ok(())
}

/// What else its titles are called, made anew in the index as it is: the rest takes the model.
pub fn rename(folder: &Folder, path: &Path) -> Result<()> {
    let data = std::fs::read(path)?;
    let four = |at: usize| {
        data.get(at..)?
            .first_chunk()
            .map(|four| u32::from_le_bytes(*four))
    };
    let head: Option<Vec<u32>> = (0..10).map(|at| four(4 + 4 * at)).collect();
    let mut head = head.context("no index")?;
    ensure!(head[0] == VERSION, "an index of version {}", head[0]);
    let [_, titles, people, cast, like, facets, countries, _, akas, who_akas] = head[..] else {
        unreachable!();
    };
    let (titles, akas) = (titles as usize, akas as usize);
    // The columns of `write`, one after the other: the titles', their casts and what they are like, the people, and
    // then these names.
    let widths = [4, 2, 2, 2, 1, 2, 2, 8, 8, 2, 4, 4, 4];
    let starts: Vec<usize> = widths
        .iter()
        .scan(44, |at, width| {
            Some(std::mem::replace(at, *at + titles * width))
        })
        .collect();
    let at = 44 + titles * widths.iter().sum::<usize>();
    let at = at + 8 * (titles + 1) + 2 * titles + 19 * people as usize + 2 * (cast + like) as usize;
    let after = at + 6 * akas;
    let texts = after + 6 * who_akas as usize + 4 * (facets + countries) as usize;
    let (mut names, called) = Names::read(data.get(texts..).context("an index that is cut off")?)?;
    let two = |column: usize, title: usize| {
        let at = starts[column] + 2 * title;
        f64::from(u16::from_le_bytes([data[at], data[at + 1]])) / 65535.
    };
    // The better covered of two items with one number, as in `build`.
    let mut items: HashMap<u32, (i64, Vec<String>)> = HashMap::new();
    for kind in ["film", "tv"] {
        let others = [
            folder.texts(&format!("{kind}_aka_it"))?,
            folder.texts(&format!("{kind}_aka_en"))?,
        ];
        let numbers = numbers(folder, kind)?;
        let mut sorted: Vec<_> = numbers.into_iter().collect();
        sorted.sort();
        for (q, (number, links)) in sorted {
            if items.get(&number).is_none_or(|(known, _)| links > *known) {
                let others = others
                    .iter()
                    .flat_map(|table| table.get(&q))
                    .cloned()
                    .collect();
                items.insert(number, (links, others));
            }
        }
    }
    let (tidy, mut found) = (Tidy::new(), Vec::new());
    for title in 0..titles {
        let is_hidden = data[starts[4] + title] & HIDDEN != 0;
        if two(5, title).max(two(6, title)) < KNOWN || is_hidden {
            continue;
        }
        let name = |column: usize| {
            called
                .get(&four(starts[column] + 4 * title)?)
                .map(String::as_str)
        };
        let own = [10, 11, 12].map(|column| name(column).unwrap_or_default());
        let number = four(starts[0] + 4 * title).unwrap_or(0);
        let others = items.get(&number).map_or(&[][..], |(_, others)| others);
        for name in also_called(&tidy, &own, others, 3) {
            found.push((title as u16, names.put(&name)));
        }
    }
    (head[7], head[8]) = (names.data.len() as u32, found.len() as u32);
    let mut whole = Columns(b"VATL".to_vec());
    whole.four(head);
    whole.one(data[44..at].iter().copied());
    whole.two(found.iter().map(|(at, _)| *at));
    whole.four(found.iter().map(|(_, name)| *name));
    whole.one(data[after..texts].iter().copied());
    whole.one(names.data);
    std::fs::write(path, whole.0)?;
    println!(
        "{}: {akas} other names of titles before, {} now",
        path.display(),
        found.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_say_no_more_are_left_out() {
        let tidy = Tidy::new();
        let called = |names: &[&str], others: &[&str]| {
            let others: Vec<String> = others.iter().map(ToString::to_string).collect();
            also_called(&tidy, names, &others, 3)
        };
        let others = [
            "Leonardo Wilhelm DiCaprio",
            "Leo",
            "DiCaprio",
            "Lenny D",
            "レオ",
            "LeonardoDiCaprio",
        ];
        assert_eq!(called(&["Leonardo DiCaprio"], &others), ["Lenny D"]);
        assert_eq!(
            called(&["君の名は。"], &["Kimi no Na wa (film)", "Kimi no na wa"]),
            ["Kimi no Na wa"]
        );
        assert_eq!(
            spelled("Il Buono, il Brutto è L'Altro!"),
            "il buono il brutto e l altro"
        );
    }
    #[test]
    fn a_name_is_written_once() {
        let mut names = Names::default();
        assert_eq!(
            (
                names.put("Roma"),
                names.put("è"),
                names.put("Roma"),
                names.put("")
            ),
            (0, 5, 0, NONE)
        );
        let (mut again, called) = Names::read(&names.data).unwrap();
        assert_eq!(
            (again.put("è"), &*called[&5], again.put("Milano")),
            (5, "è", 8)
        );
        assert!(Names::read(&[9, 1]).is_err());
        assert_eq!((share(0.5), share(2.), share(-1.)), (32768, 65535, 0));
    }
}
