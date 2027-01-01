//! What there is to learn from, as `tools/do.sh gist prepare` lays it out.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use veylo_gist::words;

/// The texts a film is told in: the English plot, the Italian one, a few sentences, what critics
/// said of it, and what Italian ones did.
pub const TEXTS: usize = 5;
pub const SHORT: usize = 2;

pub struct Film {
    /// Its item in Wikidata.
    pub id: String,
    pub imdb: Option<u32>,
    /// The index inside the app has it, so it gets a row of its own.
    pub listed: bool,
    /// It is asked about in the exam.
    pub exam: bool,
    /// Of the few sentences: title and text as the app gives them, and the genres.
    pub short: String,
    pub genres: Vec<String>,
    /// Empty when there is none.
    pub texts: [Vec<String>; TEXTS],
    /// What the model before this one said of its plot.
    pub told: Option<Vec<f32>>,
}
pub struct Theme {
    pub words: Vec<String>,
    /// The exam asks about it.
    pub asked: bool,
    pub films: Vec<usize>,
    pub set: HashSet<usize>,
}
pub struct Question {
    pub english: String,
    /// Empty when it is asked in English only (what few films are about).
    pub italian: String,
    pub films: HashSet<usize>,
}
pub struct Data {
    /// The best known first.
    pub films: Vec<Film>,
    pub themes: Vec<Theme>,
    pub questions: Vec<Question>,
    /// Which film Wikipedia's readers go on to from which.
    pub links: Vec<(usize, usize)>,
    pub linked: Vec<HashSet<usize>>,
    /// Words and short phrases, and what the model before makes of each: how far it is from what
    /// it makes of all questions.
    pub said: Vec<(Vec<String>, Vec<f32>)>,
}
impl Data {
    pub fn read(folder: &Path) -> std::io::Result<Self> {
        let file = |name: &str| std::fs::read_to_string(folder.join(name));
        let mut told: HashMap<String, Vec<f32>> = answers(folder, "stories")?.into_iter().collect();
        let text = file("films.tsv")?;
        let mut place = HashMap::new();
        let mut films = Vec::new();
        for line in text.lines() {
            let p: Vec<&str> = line.split('\t').collect();
            let [id, imdb, _, listed, exam, title, plot, titolo, trama, name, _, genres, short, critics, critica] =
                p[..]
            else {
                panic!("a row of {} parts: {line:.60}", p.len());
            };
            let told_of = |title: &str, text: &str| match text {
                "" => Vec::new(),
                text => words(&format!("{title}. {text}")),
            };
            place.insert(id, films.len());
            films.push(Film {
                id: id.to_owned(),
                imdb: imdb.strip_prefix("tt").and_then(|n| n.parse().ok()),
                listed: listed == "1",
                exam: exam == "1",
                short: if short.is_empty() {
                    String::new()
                } else {
                    format!("{name}. {short}")
                },
                genres: genres.split('|').map(str::to_owned).collect(),
                texts: [
                    told_of(title, plot),
                    told_of(titolo, trama),
                    told_of(name, short),
                    words(critics),
                    words(critica),
                ],
                told: told.remove(id),
            });
        }
        let places = |ids: &str| -> Vec<usize> {
            ids.split(' ')
                .filter_map(|id| place.get(id).copied())
                .collect()
        };
        let themes = file("themes.tsv")?;
        let themes = themes.lines().filter_map(|line| {
            let mut p = line.split('\t');
            let (phrase, asked, films) = (p.next()?, p.next()? == "1", places(p.next()?));
            Some(Theme {
                words: words(phrase),
                asked,
                set: films.iter().copied().collect(),
                films,
            })
        });
        let questions = file("exam.tsv")?;
        let questions = questions.lines().filter_map(|line| {
            let mut p = line.split('\t');
            let (english, italian) = (p.next()?.to_owned(), p.next()?.to_owned());
            Some(Question {
                english,
                italian,
                films: places(p.next()?).into_iter().collect(),
            })
        });
        let mut data = Self {
            said: said(&file("said.tsv")?, answers(folder, "said")?),
            themes: themes.collect(),
            questions: questions.collect(),
            links: Vec::new(),
            linked: vec![HashSet::new(); films.len()],
            films,
        };
        for line in file("clicks.tsv")?.lines() {
            let Some((a, b)) = line.split_once('\t') else {
                continue;
            };
            if let (Some(a), Some(b)) = (place.get(a), place.get(b)) {
                data.links.push((*a, *b));
                data.linked[*a].insert(*b);
                data.linked[*b].insert(*a);
            }
        }
        Ok(data)
    }
}

/// What the model before said: the keys in `name.ids`, a line each, and the numbers in `name.vec`.
fn answers(folder: &Path, name: &str) -> std::io::Result<Vec<(String, Vec<f32>)>> {
    let ids = std::fs::read_to_string(folder.join(format!("{name}.ids")))?;
    let raw = std::fs::read(folder.join(format!("{name}.vec")))?;
    let numbers = raw.len() / 4 / ids.lines().count();
    let float = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let rows = raw.chunks_exact(numbers * 4);
    let rows = rows.map(|b| b.chunks_exact(4).map(float).collect());
    Ok(ids.lines().map(str::to_owned).zip(rows).collect())
}
/// Each text of `said.tsv` with the answers it stands on, put together.
fn said(text: &str, answers: Vec<(String, Vec<f32>)>) -> Vec<(Vec<String>, Vec<f32>)> {
    // What all questions of a kind (the first letter of their keys) have in common says nothing.
    let mut means: HashMap<u8, (Vec<f32>, f32)> = HashMap::new();
    for (id, row) in &answers {
        let mean = means.entry(id.as_bytes()[0]);
        let (sum, count) = mean.or_insert_with(|| (vec![0.; row.len()], 0.));
        sum.iter_mut().zip(row).for_each(|(s, x)| *s += x);
        *count += 1.;
    }
    let answers = answers.into_iter();
    let answers: HashMap<String, Vec<f32>> = answers
        .map(|(id, row)| (id.replace(' ', "_"), row))
        .collect();
    let one = |line: &str| {
        let (text, from) = line.split_once('\t')?;
        let mut sum = Vec::new();
        for part in from.split(' ') {
            let (id, much) = part.rsplit_once('|')?;
            let much: f32 = much.parse().ok()?;
            let ((mean, count), row) = (&means[&id.as_bytes()[0]], answers.get(id)?);
            sum.resize(row.len(), 0f32);
            let apart = row.iter().zip(mean).map(|(x, m)| x - m / count);
            sum.iter_mut().zip(apart).for_each(|(s, x)| *s += much * x);
        }
        Some((words(text), sum))
    };
    text.lines().filter_map(one).collect()
}
