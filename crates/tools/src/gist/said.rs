//! What the model before this one is asked beside the plots: single words and short phrases. Plots seldom say how a film
//! feels; a model that has read everything knows that "cosy" is near "warm".
//!
//! `said.json` holds the questions, a text by its key; `gist/said.tsv` which of them say what a text of ours means: an
//! English word the word itself and a film of it, an Italian one those of the English words it is translated with, a
//! phrase itself. The answers are kept beside the questions, so nobody has to ask again: `said.ids` has a key a line
//! (what kind of question, and its words), `said.vec` the numbers of each (32 bits, one after the other), told by
//! bge-small-en-v1.5 (BAAI, MIT). Another model that turns texts into numbers can answer them as well. What has no
//! answer is left out of the lesson, and phrases that were asked about once stay the phrases.
//!
//! The translations are those of the Open Multilingual Wordnet (https://omwn.org): MultiWordNet (CC BY 3.0),
//! ItalWordNet (ODC-BY 1.0) and Princeton WordNet 3.0.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::process::Command;

use veylo_base::error::{Context, Result};
use veylo_base::letters::bare;
use veylo_base::{ensure, json};

use crate::atlas::folder::Folder;
use crate::dice::Dice;
use crate::web::Web;

const NETS: &str = "https://github.com/omwn/omw-data/releases/download/v1.4/";
const ASKED: &str = "Represent this sentence for searching relevant passages: ";
/// Italian endings, and those of the word a dictionary has.
const ENDINGS: &str = "chi co, che ca, ghi go, ghe ga, i o, i e, e a, a o, i io, e ia, ano are, ono ere, ono ire, \
    iscono ire, isce ire, a are, e ere, e ire, o are, ando are, endo ere, endo ire, ato are, ata are, ati are, \
    ate are, uto ere, uta ere, uti ere, ute ere, ito ire, ita ire, iti ire, ite ire, ava are, avano are, eva ere, \
    evano ere, iva ire, ivano ire, ante are, anti are, ente ere, enti ere, ente ire, andosi are, arsi are, ersi ere, \
    irsi ire, si -, lo e, la e, mente o, mente e, mente -";

pub fn fetch(folder: &Folder) -> Result<()> {
    let web = Web::new("veylo-tools/1.0");
    for name in ["en", "it", "iwn"] {
        let net = web.get(&format!("{NETS}omw-{name}-1.4.tar.xz"), &[5, 30])?;
        folder.keep(&format!("omw-{name}.tar.xz"), net)?;
    }
    Ok(())
}

/// Small, and without its marks.
fn fold(text: &str) -> String {
    let small = text.to_lowercase();
    let mut plain = String::with_capacity(small.len());
    for letter in small.chars() {
        match letter {
            'ß' => plain += "ss",
            'æ' => plain += "ae",
            'œ' => plain += "oe",
            'ø' => plain.push('o'),
            'ł' => plain.push('l'),
            letter => plain.push(letter),
        }
    }
    bare(&plain).collect()
}
fn is_word(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// An attribute of a tag, as plain text.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let value = tag[at..].split('"').next()?;
    let signs = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ];
    Some(
        signs
            .iter()
            .fold(value.to_owned(), |value, (sign, letter)| {
                value.replace(sign, letter)
            }),
    )
}
/// Words with the meanings each has, in order.
fn read_net(text: &str, name: &str) -> Vec<(String, Vec<String>)> {
    let (mut words, mut places) = (Vec::<(String, Vec<String>)>::new(), HashMap::new());
    for entry in text.split("<LexicalEntry ").skip(1) {
        let entry = entry.split("</LexicalEntry>").next().unwrap_or_default();
        let tags = |name: &'static str| {
            let tags = entry
                .split('<')
                .filter(move |tag| tag.split([' ', '>', '/']).next() == Some(name));
            tags.map(|tag| tag.split('>').next().unwrap_or_default())
        };
        let Some(word) = tags("Lemma")
            .next()
            .and_then(|tag| attribute(tag, "writtenForm"))
        else {
            continue;
        };
        let place = *places.entry(word.clone()).or_insert_with(|| {
            words.push((word, Vec::new()));
            words.len() - 1
        });
        let of_net = format!("omw-{name}-");
        let meanings = tags("Sense").filter_map(|tag| attribute(tag, "synset"));
        words[place]
            .1
            .extend(meanings.map(|one| one.strip_prefix(&of_net).unwrap_or(&one).to_owned()));
    }
    words
}
fn net(folder: &Folder, name: &str) -> Result<Vec<(String, Vec<String>)>> {
    let mut tar = Command::new("tar");
    tar.arg("-xOf")
        .arg(folder.at(&format!("omw-{name}.tar.xz")))
        .arg(format!("omw-{name}/omw-{name}.xml"));
    let said = tar.output().context("tar")?;
    ensure!(
        said.status.success(),
        "omw-{name}.tar.xz: tar ended with {} (--fetch first)",
        said.status
    );
    Ok(read_net(&String::from_utf8(said.stdout)?, name))
}

/// What words mean, and what an Italian one is in English.
struct Words {
    /// How often each English word is met.
    english: HashMap<String, u32>,
    /// A meaning: the English words for it, and how early it is among the meanings of each.
    meant: HashMap<String, Vec<(String, u32)>>,
    /// What kind of word one is, by how early its meanings of each kind are.
    kinds: HashMap<String, Vec<(char, f64)>>,
    italian: HashMap<String, Vec<String>>,
    endings: Vec<(&'static str, &'static str)>,
}
/// Adds to what something has, and keeps the order in which they came.
fn add<K: PartialEq>(to: &mut Vec<(K, f64)>, what: K, much: f64) {
    match to.iter_mut().find(|(known, _)| *known == what) {
        Some((_, known)) => *known += much,
        None => to.push((what, much)),
    }
}
/// Those that have most; of two that have the same the earlier one first.
fn most<K>(mut of: Vec<(K, f64)>, many: usize) -> Vec<(K, f64)> {
    of.sort_by(|(_, one), (_, two)| two.total_cmp(one));
    of.truncate(many);
    of
}
impl Words {
    fn read(folder: &Folder, english: HashMap<String, u32>) -> Result<Self> {
        let mut words = Self {
            english,
            meant: HashMap::new(),
            kinds: HashMap::new(),
            italian: HashMap::new(),
            endings: ENDINGS
                .split(", ")
                .filter_map(|ending| ending.split_once(' '))
                .map(|(ours, its)| (ours, if its == "-" { "" } else { its }))
                .collect(),
        };
        for (word, meanings) in net(folder, "en")? {
            let mut seen: HashMap<char, u32> = HashMap::new();
            let kinds = words.kinds.entry(fold(&word)).or_default();
            for meaning in meanings {
                let kind = meaning.chars().next_back().unwrap_or('n');
                let seen = seen.entry(kind).or_default();
                words
                    .meant
                    .entry(meaning)
                    .or_default()
                    .push((word.clone(), *seen));
                *seen += 1;
                add(
                    kinds,
                    if kind == 's' { 'a' } else { kind },
                    1. / (1. + f64::from(*seen)),
                );
            }
        }
        for name in ["it", "iwn"] {
            for (word, meanings) in net(folder, name)? {
                let known = words.italian.entry(fold(&word)).or_default();
                let new: Vec<String> = meanings
                    .into_iter()
                    .filter(|one| !known.contains(one))
                    .collect();
                known.extend(new);
            }
        }
        Ok(words)
    }
    /// What the word a dictionary has it under means: "rapinano" stands under "rapinare".
    fn entry(&self, word: &str) -> &[String] {
        if let Some(meanings) = self.italian.get(word) {
            return meanings;
        }
        let under = self.endings.iter().filter_map(|(ours, its)| {
            let begins = word
                .strip_suffix(ours)
                .filter(|begins| begins.chars().count() >= 3)?;
            self.italian.get(&format!("{begins}{its}"))
        });
        under.into_iter().next().map_or(&[], Vec::as_slice)
    }
    /// The English words an Italian one is said with, the likeliest first.
    fn in_english(&self, word: &str) -> Vec<(String, f64)> {
        let mut score = Vec::new();
        for (other, rank) in self
            .entry(word)
            .iter()
            .filter_map(|meaning| self.meant.get(meaning))
            .flatten()
        {
            let other = fold(other).replace('_', " ");
            let met = if other.contains(' ') {
                1
            } else {
                self.english.get(&other).copied().unwrap_or(0)
            };
            let common = (f64::from(2 + met).ln() / 3002_f64.ln()).powi(2);
            add(&mut score, other, 1. / f64::from(1 + rank) * common);
        }
        most(score, 3)
    }
    fn film_of(&self, word: &str) -> String {
        let kinds = self.kinds.get(word).cloned().unwrap_or_default();
        match most(kinds, 1).first() {
            Some(('a', _)) => format!("a {word} film"),
            _ => format!("a film about {word}"),
        }
    }
}

/// A few words in a row of a title's description, as somebody would type them.
fn piece(row: &[&str]) -> Option<String> {
    let (q, exam, told) = (row[0], row[4], row[12]);
    if exam == "1" || told.is_empty() {
        return None;
    }
    let mut dice = Dice::new(q[1..].parse().unwrap_or(0));
    let told = [", ", " - ", " – "]
        .iter()
        .fold(told.to_owned(), |told, sign| told.replace(sign, "\n"));
    let parts = told.split(|letter: char| ".;:!?()\"“”\n".contains(letter));
    let parts: Vec<Vec<&str>> = parts
        .map(|part| part.split_whitespace().collect())
        .collect();
    let parts: Vec<&Vec<&str>> = parts.iter().filter(|part| part.len() >= 3).collect();
    if parts.is_empty() {
        return None;
    }
    let part = dice.any(&parts);
    let long = (dice.from(2, 9) as usize).min(part.len());
    let at = dice.from(0, (part.len() - long) as i32) as usize;
    Some(part[at..at + long].join(" "))
}

/// The questions, each with its key, in the order they are asked.
#[derive(Default)]
struct Asked {
    all: Vec<(String, String)>,
    known: HashSet<String>,
}
impl Asked {
    fn ask(&mut self, key: String, text: String) -> String {
        if self.known.insert(key.clone()) {
            self.all.push((key.clone(), text));
        }
        key
    }
    /// A word, and a film of it.
    fn word(&mut self, words: &Words, word: &str) -> [String; 2] {
        [
            self.ask(format!("w:{word}"), format!("{ASKED}{word}")),
            self.ask(
                format!("f:{word}"),
                format!("{ASKED}{}", words.film_of(word)),
            ),
        ]
    }
}

pub fn lay_out(folder: &Folder) -> Result<()> {
    let text = folder.text("gist/films.tsv")?;
    ensure!(!text.is_empty(), "no gist/films.tsv: `gist prepare` first");
    let films: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    // Each word belongs to the language it is met more in; there is twice as much English.
    let mut met: HashMap<String, [u32; 2]> = HashMap::new();
    for film in &films {
        ensure!(
            film.len() == 15,
            "gist/films.tsv: a row of {} parts",
            film.len()
        );
        for (title, text, language) in [(5, 6, 0), (7, 8, 1), (9, 12, 0)] {
            if film[text].is_empty() {
                continue;
            }
            let text = fold(&format!("{}. {}", film[title], film[text]));
            let words = text.split(|letter: char| !letter.is_alphanumeric());
            for word in words.filter(|word| !word.is_empty()) {
                match met.get_mut(word) {
                    Some(met) => met[language] += 1,
                    None => met.entry(word.to_owned()).or_default()[language] += 1,
                }
            }
        }
    }
    let mut common: Vec<(&String, [u32; 2])> = met.iter().map(|(word, met)| (word, *met)).collect();
    common.retain(|(_, [en, it])| en + it >= 5);
    common.sort_by_key(|(word, [en, it])| (std::cmp::Reverse(en + it), *word));
    common.truncate(60_000);
    let is_english = |[en, it]: [u32; 2]| en >= 5 && f64::from(en) / 2.2 >= f64::from(it);
    let english: Vec<&(&String, [u32; 2])> =
        common.iter().filter(|(_, met)| is_english(*met)).collect();
    let italian: Vec<&String> = common
        .iter()
        .filter(|(_, met)| !is_english(*met) && met[1] >= 5)
        .map(|(word, _)| *word)
        .collect();
    let words = Words::read(
        folder,
        english
            .iter()
            .map(|(word, met)| ((*word).clone(), met[0]))
            .collect(),
    )?;

    let is_digits = |word: &str| word.chars().all(char::is_numeric);
    let long = |word: &str| word.chars().count();
    let (mut asked, mut said) = (Asked::default(), String::new());
    let mut say = |text: &str, keys: &[(String, String)]| {
        let keys = keys
            .iter()
            .map(|(key, much)| format!("{}|{much}", key.replace(' ', "_")));
        let _ = writeln!(said, "{text}\t{}", keys.collect::<Vec<_>>().join(" "));
    };
    let whole = |key: String| (key, "1".to_owned());
    for (word, _) in english
        .iter()
        .filter(|(word, _)| long(word) > 1 && !is_digits(word))
    {
        say(word, &asked.word(&words, word).map(whole));
    }
    let mut told = 0;
    for word in italian
        .iter()
        .filter(|word| long(word) > 2 && !is_digits(word))
    {
        let also = words.in_english(word);
        let Some(top) = also.first().map(|(_, top)| *top) else {
            continue;
        };
        told += 1;
        let mut keys = Vec::new();
        for (other, much) in also.iter().filter(|(_, much)| *much >= top * 0.35) {
            let much: f64 = format!("{:.2}", much / top).parse()?;
            keys.extend(
                asked
                    .word(&words, other)
                    .map(|key| (key, format!("{much:?}"))),
            );
        }
        say(word, &keys);
    }
    let answered = folder.text("said.ids")?;
    let mut pieces: Vec<String> = answered
        .lines()
        .filter(|key| key.starts_with('s'))
        .map(|key| key[2..].into())
        .collect();
    if pieces.is_empty() {
        pieces = films.iter().filter_map(|film| piece(film)).collect();
    }
    let ours: HashSet<&str> = italian.iter().map(|word| word.as_str()).collect();
    let phrases = folder.text("gist/themes.tsv")?;
    let phrases = phrases.lines().filter_map(|line| line.split('\t').next());
    let themes = phrases.filter(|phrase| {
        let folded = fold(phrase);
        let mut words = folded
            .split(|letter| !is_word(letter))
            .filter(|word| !word.is_empty())
            .peekable();
        words.peek().is_some() && words.all(|word| !ours.contains(word))
    });
    let themes: Vec<String> = themes.map(str::to_owned).collect();
    for (kind, phrases) in [('s', &pieces), ('t', &themes)] {
        for phrase in phrases {
            say(
                phrase,
                &[whole(asked.ask(
                    format!("{kind}:{phrase}"),
                    format!("{ASKED}{phrase}"),
                ))],
            );
        }
    }
    let questions = asked
        .all
        .iter()
        .map(|(key, text)| format!("{}: {}", json::to_string(key), json::to_string(text)));
    folder.keep(
        "said.json",
        format!("{{{}}}", questions.collect::<Vec<_>>().join(", ")),
    )?;
    folder.keep("gist/said.tsv", said)?;
    println!(
        "{} English words, {told} of {} Italian ones told by them, {} pieces of descriptions, {} themes: {} questions",
        english.len(),
        italian.len(),
        pieces.len(),
        themes.len(),
        asked.all.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_net_of_words_is_read() {
        let text = r#"<LexicalEntry id="a"><Lemma writtenForm="rock &amp; roll" partOfSpeech="n"/>
            <Sense id="b" synset="omw-en-1-n"><Count>3</Count></Sense><Sense id="c" synset="omw-en-2-v"/>
            </LexicalEntry><LexicalEntry id="d"><Lemma writtenForm="cosy"/><Sense id="e" synset="omw-en-3-a"/>
            </LexicalEntry><LexicalEntry id="f"><Lemma writtenForm="rock &amp; roll"/>
            <Sense id="g" synset="omw-en-4-n"/></LexicalEntry>"#;
        let words = read_net(text, "en");
        assert_eq!(
            words[0],
            (
                "rock & roll".into(),
                vec!["1-n".into(), "2-v".into(), "4-n".into()]
            )
        );
        assert_eq!(words[1].0, "cosy");
    }
    #[test]
    fn an_italian_word_is_found_under_another_form() {
        let word = |word: &str, meaning: &str| (word.to_owned(), vec![meaning.to_owned()]);
        let mut words = Words {
            english: HashMap::from([("rob".to_owned(), 100)]),
            meant: HashMap::from([(
                "1-v".to_owned(),
                vec![("rob".to_owned(), 0), ("hold_up".to_owned(), 1)],
            )]),
            kinds: HashMap::from([("cosy".to_owned(), vec![('n', 0.5), ('a', 0.5), ('a', 1.)])]),
            italian: HashMap::from([word("rapinare", "1-v")]),
            endings: vec![("ano", "are")],
        };
        let said = words.in_english("rapinano");
        assert_eq!(
            (&*said[0].0, &*said[1].0, said.len()),
            ("rob", "hold up", 2)
        );
        assert!(words.in_english("mano").is_empty());
        words
            .kinds
            .insert("warm".into(), vec![('a', 1.), ('n', 0.5)]);
        assert_eq!(
            (words.film_of("warm"), words.film_of("rob")),
            ("a warm film".into(), "a film about rob".into())
        );
    }
    #[test]
    fn a_few_words_of_a_description() {
        let told = "A thief, who steals secrets through dreams, is given a last job.";
        let row = |exam| ["Q7", "", "", "", exam, "", "", "", "", "", "", "", told];
        let piece = piece(&row("0")).unwrap();
        assert!(
            told.contains(&piece) && piece.split(' ').count() >= 2,
            "{piece}"
        );
        assert!(super::piece(&row("1")).is_none());
    }
}
