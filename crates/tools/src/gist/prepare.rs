//! Lays out what Veylo's small model (`crates/gist`) learns from, out of the tables `atlas fetch` keeps.
//!
//! What it learns from: the plots of the English and the Italian Wikipedia and what they tell of the critics (CC BY-SA;
//! read, never copied into the model), the themes its articles are filed under, Wikidata's subjects and genres in both
//! languages (CC0), which title Wikipedia's readers go on to (CC0), the few sentences Cinemeta tells of a title, as the
//! app gets them, and what the model before this one said of the plots (`stories.vec`) and of words and short phrases
//! (`said.vec`, see said.rs): bge-small-en-v1.5 by BAAI, MIT. Nothing was written for it by an AI, and nothing may be
//! (their makers forbid it).
//!
//! `tools/gist/exam.txt` holds the questions of the exam, in both languages, and the themes that answer them.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use veylo_base::ensure;
use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Value};

use super::themes::{self, stems, Themes};
use crate::atlas::fetch::{self, Asks, TEXT};
use crate::atlas::folder::{item, spaced, strings, Folder};
use crate::atlas::wiki::{text_of, Wiki};
use crate::root;
use crate::web::Web;

const SHORT: &str = "short_en.jsonl";
/// One title of so many is kept for the exam.
const KEPT: u64 = 10;

type Texts = HashMap<String, String>;

/// The rows of the films' and of the series' table of a name.
fn tables(folder: &Folder, name: &str) -> Result<Vec<(&'static str, String, String)>> {
    let mut all = Vec::new();
    for kind in ["film", "tv"] {
        if folder.has(&format!("{kind}_{name}.tsv")) {
            let rows = folder
                .rows(&format!("{kind}_{name}"))?
                .into_iter()
                .filter(|row| row.len() > 1);
            all.extend(rows.map(|mut row| (kind, item(&row[0]).to_owned(), row.swap_remove(1))));
        }
    }
    Ok(all)
}
fn labels(folder: &Folder, language: &str) -> Result<Texts> {
    let quoted = crate::atlas::folder::Quoted::new();
    let mut labels = Texts::new();
    for (_, q, value) in tables(folder, language)? {
        if let Some(text) = quoted.plain(&value) {
            labels.entry(q).or_insert_with(|| spaced(&text));
        }
    }
    Ok(labels)
}
/// The numbers at IMDb, by item.
pub fn numbers(folder: &Folder) -> Result<Texts> {
    let mut numbers = Texts::new();
    for (_, q, value) in tables(folder, "id")? {
        let number = value.trim_matches('"');
        if number.starts_with("tt") {
            numbers.entry(q).or_insert_with(|| number.to_owned());
        }
    }
    Ok(numbers)
}
pub fn kinds(folder: &Folder) -> Result<HashMap<String, &'static str>> {
    Ok(tables(folder, "id")?
        .into_iter()
        .map(|(kind, q, _)| (q, kind))
        .collect())
}
/// A title's number at IMDb, without the letters.
pub fn number(of: &str) -> Option<u32> {
    of.strip_prefix("tt")?.parse().ok()
}
/// The numbers of the titles in the index inside the app, and how well known each is there.
pub fn index() -> Result<HashMap<u32, u16>> {
    let data = std::fs::read(root()?.join("apps/veylo/assets/atlas.bin"))?;
    let bytes = crate::bytes::Bytes(&data);
    let many = bytes.u32(8).context("no index")?;
    // (Its columns: numbers, first and last year, minutes, flags, fame in the world and in Italy.)
    let fame = 44 + 11 * many;
    let one = |at: usize| {
        let known = bytes
            .u16(fame + 2 * at)?
            .max(bytes.u16(fame + 2 * (many + at))?);
        Some((u32::try_from(bytes.u32(44 + 4 * at)?).ok()?, known as u16))
    };
    (0..many)
        .map(one)
        .collect::<Option<_>>()
        .context("an index that is cut off")
}
/// The first text of each item of these answers.
fn first_texts(folder: &Folder, name: &str) -> Result<Vec<(String, String)>> {
    let all = folder.json(name)?;
    let texts = all.iter().filter_map(|(q, texts)| {
        let text = texts.as_array()?.first()?.as_str()?;
        (!text.is_empty()).then(|| (q.clone(), spaced(text)))
    });
    Ok(texts.collect())
}
/// The few sentences of a title: its name, its year, its genres and they.
fn few_sentences(folder: &Folder) -> Result<HashMap<String, [String; 4]>> {
    let mut few = HashMap::new();
    for line in folder.text(SHORT)?.lines() {
        let row: Value = json::from_str(line).ok().context(SHORT)?;
        let text = |at: usize| {
            row.get(at)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        if text(5).chars().count() >= 30 {
            few.insert(
                text(0),
                [text(2), text(3), strings(row.get(4)).join("|"), text(5)],
            );
        }
    }
    Ok(few)
}

/// Those of these titles that are kept for the exam.
fn in_exam<'q>(
    titles: impl Iterator<Item = &'q String>,
    exam: &HashSet<&String>,
) -> Vec<&'q String> {
    let mut titles: Vec<&String> = titles.filter(|q| exam.contains(*q)).collect();
    titles.sort_unstable();
    titles
}

/// Fetches what only the model wants: the Italian plots, what critics wrote, and the few sentences of each title.
pub fn fetch_more(folder: &Folder) -> Result<()> {
    let (web, reads) = (fetch::web(), Wiki::new());
    for kind in ["film", "tv"] {
        let (file, names) = (
            format!("both_{kind}_it"),
            fetch::articles(folder, kind, "it")?,
        );
        let asks = Asks {
            wiki: "it",
            file: &file,
            names: &names,
            property: TEXT,
            lanes: 3,
        };
        let story = |page: &Value| {
            reads
                .story(text_of(page))
                .map(Value::String)
                .into_iter()
                .collect()
        };
        fetch::wikipedia(folder, &web, &asks, story)?;
    }
    // Of the most read titles only, first the most read: the articles of the others say little of this.
    for (wiki, kind, most) in [
        ("en", "film", 9000),
        ("it", "film", 6000),
        ("en", "tv", 2500),
        ("it", "tv", 1500),
    ] {
        let (file, views) = (
            format!("critics_{kind}_{wiki}"),
            folder.json(&format!("views_{kind}_{wiki}"))?,
        );
        let mut names: Vec<(String, String)> =
            fetch::articles(folder, kind, wiki)?.into_iter().collect();
        names.sort_by_key(|(_, q)| {
            std::cmp::Reverse(views.get(q).and_then(Value::as_i64).unwrap_or(0))
        });
        let names = names.into_iter().take(most).collect();
        let asks = Asks {
            wiki,
            file: &file,
            names: &names,
            property: TEXT,
            lanes: 3,
        };
        let critics = |page: &Value| {
            reads
                .critics(text_of(page))
                .map(Value::String)
                .into_iter()
                .collect()
        };
        fetch::wikipedia(folder, &web, &asks, critics)?;
    }
    fetch_sentences(folder, &web)
}
/// What Cinemeta tells of each title, seven a second; goes on where it stopped.
fn fetch_sentences(folder: &Folder, web: &Web) -> Result<()> {
    let have: HashSet<String> = folder
        .text(SHORT)?
        .lines()
        .filter_map(|line| {
            json::from_str::<Value>(line)
                .ok()?
                .get(0)?
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    let (ids, kinds, known) = (numbers(folder)?, kinds(folder)?, index()?);
    let mut told: HashSet<String> = HashSet::new();
    for kind in ["film", "tv"] {
        told.extend(
            first_texts(folder, &format!("plot_{kind}_en"))?
                .into_iter()
                .map(|(q, _)| q),
        );
    }
    let is_listed = |id: &str| number(id).is_some_and(|number| known.contains_key(&number));
    let todo = ids
        .iter()
        .filter(|(q, id)| (told.contains(*q) || is_listed(id)) && !have.contains(*q));
    let mut todo: Vec<(&String, &String)> = todo.collect();
    todo.sort_unstable();
    println!("{} titles to ask for", todo.len());
    let out = std::fs::File::options()
        .append(true)
        .create(true)
        .open(folder.at(SHORT))?;
    let (out, next, turn) = (
        Mutex::new(out),
        AtomicUsize::new(0),
        Mutex::new(Instant::now()),
    );
    let one = |q: &str, id: &str| -> Result<Value> {
        let kind = if kinds.get(q) == Some(&"tv") {
            "series"
        } else {
            "movie"
        };
        {
            let mut turn = turn.lock().unwrap_or_else(|held| held.into_inner());
            std::thread::sleep(turn.saturating_duration_since(Instant::now()));
            *turn = Instant::now() + Duration::from_secs(1) / 7;
        }
        let said = web.get(
            &format!("https://v3-cinemeta.strem.io/meta/{kind}/{id}.json"),
            &[4, 20, 40],
        );
        // (Of some nothing is known.)
        let said = said
            .ok()
            .and_then(|said| json::from_slice::<Value>(&said).ok())
            .unwrap_or_default();
        let meta = said.get("meta").cloned().unwrap_or_default();
        let text = |name: &str| spaced(meta.get(name).and_then(Value::as_str).unwrap_or_default());
        let year = if text("releaseInfo").is_empty() {
            text("year")
        } else {
            text("releaseInfo")
        };
        let year: String = year.chars().take(4).collect();
        Ok(json::json!([
            q,
            id,
            text("name"),
            year,
            strings(meta.get("genres")),
            text("description")
        ]))
    };
    let lane = || -> Result<()> {
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some((q, id)) = todo.get(at) else {
                return Ok(());
            };
            let row = json::to_string(&one(q, id)?) + "\n";
            out.lock()
                .unwrap_or_else(|held| held.into_inner())
                .write_all(row.as_bytes())?;
            if (at + 1) % 1000 == 0 {
                println!("{} of {}", at + 1, todo.len());
            }
        }
    };
    std::thread::scope(|scope| {
        let lanes: Vec<_> = (0..8).map(|_| scope.spawn(lane)).collect();
        lanes
            .into_iter()
            .try_for_each(|lane| lane.join().unwrap_or(Ok(())))
    })
}

pub fn lay_out(folder: &Folder) -> Result<()> {
    std::fs::create_dir_all(folder.at("gist"))?;
    let (mut english, mut italian) = (Texts::new(), Texts::new());
    let mut said = [Texts::new(), Texts::new()];
    for kind in ["film", "tv"] {
        for (said, wiki) in said.iter_mut().zip(["en", "it"]) {
            said.extend(first_texts(folder, &format!("critics_{kind}_{wiki}"))?);
        }
        english.extend(first_texts(folder, &format!("plot_{kind}_en"))?);
        for name in [format!("both_{kind}_it"), format!("plot_{kind}_it")] {
            for (q, plot) in first_texts(folder, &name)? {
                italian.entry(q).or_insert(plot);
            }
        }
    }
    let names = [labels(folder, "en")?, labels(folder, "it")?];
    let (ids, known, kinds) = (numbers(folder)?, index()?, kinds(folder)?);
    // The titles of the index, one item for each of its numbers (the better told one).
    let mut better: Vec<&String> = ids.keys().collect();
    better.sort_by_key(|q| (!english.contains_key(*q), !italian.contains_key(*q), *q));
    let (mut taken, mut listed) = (HashSet::new(), HashMap::new());
    for q in better {
        let number = number(&ids[q]);
        if let Some((number, known)) = number.and_then(|number| Some((number, known.get(&number)?)))
        {
            if taken.insert(number) {
                listed.insert(q.clone(), *known);
            }
        }
    }
    let every: HashSet<String> = english
        .keys()
        .chain(italian.keys())
        .chain(listed.keys())
        .cloned()
        .collect();
    let short = few_sentences(folder)?;
    let mut fame: HashMap<String, i64> = HashMap::new();
    for kind in ["film", "tv"] {
        let views = folder.json(&format!("views_{kind}_en"))?;
        fame.extend(
            views
                .iter()
                .map(|(q, views)| (q.clone(), views.as_i64().unwrap_or(0))),
        );
    }
    // The exam is about titles the app could meet: with a description, by their number, not by choice.
    let is_kept = |q: &&String| q[1..].parse::<u64>().is_ok_and(|number| number % KEPT == 0);
    let exam = short
        .keys()
        .filter(|q| english.contains_key(*q))
        .filter(is_kept);
    let exam: HashSet<&String> = exam.collect();

    // Those of the index first, the best known before the others.
    let mut order: Vec<&String> = every.iter().collect();
    let fame = |q: &String| fame.get(q).copied().unwrap_or(0);
    order.sort_by_key(|q| {
        (
            -listed.get(*q).map_or(-1, |known| i64::from(*known)),
            -fame(q),
            *q,
        )
    });
    let mut films = String::new();
    for q in order {
        let get = |texts: &Texts| texts.get(q).cloned().unwrap_or_default();
        let name = |first: usize| {
            let names = [&names[first], &names[1 - first]]
                .into_iter()
                .filter_map(|names| names.get(q));
            names
                .into_iter()
                .find(|name| !name.is_empty())
                .cloned()
                .unwrap_or_default()
        };
        let digit = |is: bool| String::from(if is { "1" } else { "0" });
        let kind = kinds.get(q).copied().unwrap_or("film").to_owned();
        let mut row = vec![
            q.clone(),
            get(&ids),
            kind,
            digit(listed.contains_key(q)),
            digit(exam.contains(q)),
        ];
        row.extend([name(0), get(&english), name(1), get(&italian)]);
        row.extend(short.get(q).cloned().unwrap_or_default());
        row.extend(said.iter().map(get));
        let row: Vec<String> = row.iter().map(|part| part.replace('\t', " ")).collect();
        let _ = writeln!(films, "{}", row.join("\t"));
    }
    folder.keep("gist/films.tsv", films)?;

    let mut themes = Themes::new();
    themes::filed(folder, &every, &mut themes)?;
    themes::subjects(folder, &every, &mut themes)?;
    let (mut questions, mut topics) = (Vec::new(), HashSet::new());
    let asked = std::fs::read_to_string(root()?.join("tools/gist/exam.txt"))?;
    for line in asked.lines() {
        let parts: Vec<&str> = line.split('|').map(str::trim).collect();
        let [keys, en, it] = parts[..] else {
            veylo_base::bail!("exam.txt: {line:?} has not three parts");
        };
        [keys, en, it]
            .iter()
            .for_each(|text| topics.extend(stems(text)));
        let answers = keys
            .split(';')
            .filter_map(|key| themes.get(key.trim()))
            .flatten();
        let answers: HashSet<&String> = answers.collect();
        ensure!(
            !answers.is_empty(),
            "nothing is filed under what answers: {en}"
        );
        questions.push((en.to_owned(), it.to_owned(), answers));
    }
    let plain = stems(themes::PLAIN);
    topics.retain(|topic| !plain.contains(topic));
    let joined = |titles: &[&String]| {
        titles
            .iter()
            .map(|q| q.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };

    let (mut all, mut sheet, mut asked) = (String::new(), String::new(), 0);
    for (en, it, titles) in &questions {
        let titles = in_exam(titles.iter().copied(), &exam);
        if titles.len() >= 4 {
            asked += 1;
            let _ = writeln!(sheet, "{en}\t{it}\t{}", joined(&titles));
        }
    }
    for (phrase, titles) in themes.iter().filter(|(phrase, _)| !phrase.is_empty()) {
        if titles.len() >= 4 {
            let topic = i32::from(stems(phrase).iter().any(|stem| topics.contains(stem)));
            let _ = writeln!(
                all,
                "{phrase}\t{topic}\t{}",
                joined(&titles.iter().collect::<Vec<_>>())
            );
        }
        // And what few films are about, as it is filed.
        let titles = in_exam(titles.iter(), &exam);
        if phrase.starts_with("about ") && (3..=13).contains(&titles.len()) {
            let _ = writeln!(sheet, "a film {phrase}\t\t{}", joined(&titles));
        }
    }
    folder.keep("gist/themes.tsv", all)?;
    folder.keep("gist/exam.tsv", sheet)?;
    let mut clicks = String::new();
    for row in folder.rows("clicks_en")? {
        if let [a, b, ..] = &row[..] {
            if a != b && every.contains(a) && every.contains(b) {
                let _ = writeln!(clicks, "{a}\t{b}");
            }
        }
    }
    folder.keep("gist/clicks.tsv", clicks)?;
    for name in ["stories.ids", "stories.vec", "said.ids", "said.vec"] {
        std::fs::copy(folder.at(name), folder.at("gist").join(name)).context(name)?;
    }
    println!(
        "{} titles, {} of the index; {} told in English, {} in Italian, {} in a few sentences, {} by critics, {} by \
         Italian ones; {} for the exam, {} themes, {asked} of {} questions",
        every.len(),
        listed.len(),
        english.len(),
        italian.len(),
        short.len(),
        said[0].len(),
        said[1].len(),
        exam.len(),
        themes.len(),
        questions.len()
    );
    Ok(())
}
