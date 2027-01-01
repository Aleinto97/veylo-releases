//! Teaches the model (`veylo_gist`) and writes its file.
//!
//!     cargo run --release -p veylo-gist --example train -- <folder> [gist.bin]
//!
//! `folder` is what `tools/do.sh gist prepare` lays out. Without a file to write, it learns from nine
//! films of ten and sits the exam about the tenth; with one, it learns from all, and tells in
//! `near.tsv` in the folder which titles are near each other, for the index inside the app
//! (`tools/do.sh atlas build`). `strict` after them: nor does it learn of the topics the exam asks
//! about.
//!
//! The lessons, all at once and a little of each: say of a text what the model before said of the
//! film's plot; let the texts stand to each other as it saw the films stand; know a film again in
//! another text or the other language; bring films and what they are about together, and films
//! that readers go on to from each other; say of single words and short phrases what the model
//! before makes of them, for plots seldom tell how a film feels. A few minutes on a laptop, and the
//! same every time.
mod data;
mod exam;
mod file;
mod model;

use data::{Data, Film, SHORT, TEXTS};
use file::Lens;
use model::{each, Feats, Model, Rng};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use veylo_gist::{near, unit, Gist, D};

/// Words with a row: those met `LEAST` times, the most common ones.
const WORDS: usize = 50_000;
const LEAST: usize = 5;
/// The directions Picks weighs, and the best known titles they are taken from.
const DIRECTIONS: usize = 96;
const COMMON: usize = 8_000;

const STEPS: usize = 8000;
/// Texts in a step, for each lesson.
const BATCH: usize = 256;
const RATE: f32 = 0.05;
/// How often a film is read in each of its texts (as `data.rs` has them), and how much each says
/// of a title of the index.
const READ: [f32; TEXTS] = [0.34, 0.3, 0.12, 0.15, 0.09];
const TELLS: [f32; TEXTS] = [1.5, 1.2, 2., 0.8, 0.8];
/// The same of what the model before said of its plot, and of the themes it is filed under.
const TOLD: f32 = 0.7;
const FILED: f32 = 0.7;
/// How often a text is read whole, not a few sentences of it.
const WHOLE: f32 = 0.2;
/// How much each lesson counts beside the first.
const RELATE: f32 = 0.06;
const AGAIN: f32 = 0.2;
const THEMES: f32 = 0.1;
const LINKS: f32 = 0.05;
const SAY: f32 = 0.8;
/// Words so common that they are asked nothing by themselves.
const LITTLE: usize = 300;
/// Titles told of beside each one.
const NEAREST: usize = 120;
/// The smaller, the more only the nearest films count; the larger, the harder strangers are pushed.
const HEAT: f32 = 0.05;
const SHARP: f32 = 12.;

/// The rows of a text: each word's, by the root of how often it stands there.
fn feats(rows: &[u32]) -> Feats {
    let mut rows = rows.to_vec();
    rows.sort_unstable();
    let same = rows.chunk_by(|a, b| a == b);
    same.map(|s| (s[0], (s.len() as f32).sqrt())).collect()
}
/// One of a film's texts, whole or a piece of it; `not` is the one to leave out if there is another.
fn piece(texts: &[Vec<u32>; TEXTS], r: &mut Rng, not: Option<usize>) -> (usize, Feats) {
    let there = |kind: &usize| !texts[*kind].is_empty();
    let another = (0..TEXTS).any(|kind| there(&kind) && Some(kind) != not);
    let mut from: Vec<usize> = (0..TEXTS).filter(there).collect();
    from.retain(|kind| !another || Some(*kind) != not);
    let mut left = r.part() * from.iter().map(|kind| READ[*kind]).sum::<f32>();
    let first = from.iter().find(|kind| {
        left -= READ[**kind];
        left < 0.
    });
    let kind = *first.unwrap_or(&from[0]);
    let text = &texts[kind];
    if kind == SHORT || text.len() < 45 || r.part() < WHOLE {
        return (kind, feats(text));
    }
    let long = 15 + r.below(75.min(text.len() - 16));
    let from = r.below(text.len() - long + 1);
    (kind, feats(&text[from..from + long]))
}

/// For `tools/do.sh atlas build`: a line for each title, its key, then the titles nearest to it with
/// how near they are.
fn near_each_other(data: &Data, rows: &[Vec<f32>]) -> String {
    let mut middle = vec![0f32; D];
    for row in rows {
        let part = row.iter().map(|x| x / rows.len() as f32);
        middle.iter_mut().zip(part).for_each(|(m, x)| *m += x);
    }
    let apart: Vec<Vec<f32>> = each(rows.len(), |i| {
        let mut row: Vec<f32> = rows[i].iter().zip(&middle).map(|(x, m)| x - m).collect();
        unit(&mut row);
        row
    });
    let lines = each(rows.len(), |i| {
        let others = (0..rows.len()).filter(|j| *j != i);
        let mut others: Vec<(f32, usize)> =
            others.map(|j| (near(&apart[i], &apart[j]), j)).collect();
        others.select_nth_unstable_by(NEAREST, |a, b| b.0.total_cmp(&a.0));
        others.truncate(NEAREST);
        others.sort_by(|a, b| b.0.total_cmp(&a.0));
        let id = |j: usize| &data.films[j].id;
        let others = others
            .iter()
            .map(|(near, j)| format!("{}:{near:.3}", id(*j)));
        format!("{}\t{}\n", id(i), others.collect::<Vec<_>>().join(" "))
    });
    lines.concat()
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let strict = args.iter().any(|a| a == "strict");
    let paths: Vec<PathBuf> = args
        .iter()
        .filter(|a| *a != "strict")
        .map(PathBuf::from)
        .collect();
    let [folder, out @ ..] = &paths[..] else {
        eprintln!("train <folder> [gist.bin] [strict]");
        std::process::exit(2);
    };
    let start = std::time::Instant::now();
    let data = Data::read(folder)?;
    let make = out.first();
    let learnt = |f: &Film| make.is_some() || !f.exam;

    // What the model before said, along the directions that matter most of it.
    let said: Vec<&[f32]> = data
        .films
        .iter()
        .filter(|f| learnt(f))
        .filter_map(|f| f.told.as_deref())
        .collect();
    let lens = Lens::new(&said, D);
    let told: Vec<Option<Vec<f32>>> = each(data.films.len(), |i| {
        data.films[i].told.as_ref().map(|t| lens.see(t))
    });

    // The words worth a row. (Rows are dealt out by chance: each thread then has common ones.)
    let mut count: HashMap<&str, usize> = HashMap::new();
    for w in data
        .films
        .iter()
        .filter(|f| learnt(f))
        .flat_map(|f| f.texts.iter().flatten())
    {
        *count.entry(w).or_default() += 1;
    }
    let themes: Vec<&data::Theme> = data
        .themes
        .iter()
        .filter(|t| !(strict && t.asked))
        .collect();
    for w in themes.iter().flat_map(|t| &t.words) {
        *count.entry(w).or_default() += LEAST;
    }
    let mut known: Vec<(&str, usize)> = count.into_iter().filter(|w| w.1 >= LEAST).collect();
    known.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    known.truncate(WORDS);
    let mut r = Rng(0x2026);
    let mut deal: Vec<u32> = (0..known.len() as u32).collect();
    for i in (1..deal.len()).rev() {
        deal.swap(i, r.below(i + 1));
    }
    let row_of: HashMap<&str, u32> = known.iter().map(|w| w.0).zip(deal).collect();
    let rows = |text: &[String]| -> Vec<u32> {
        text.iter()
            .filter_map(|w| row_of.get(w.as_str()).copied())
            .collect()
    };
    let texts: Vec<[Vec<u32>; TEXTS]> = each(data.films.len(), |i| {
        std::array::from_fn(|k| rows(&data.films[i].texts[k]))
    });

    // What there is to learn from.
    let films: Vec<usize> = (0..data.films.len())
        .filter(|i| learnt(&data.films[*i]) && texts[*i].iter().any(|t| !t.is_empty()))
        .collect();
    let taught: Vec<usize> = films
        .iter()
        .copied()
        .filter(|i| told[*i].is_some())
        .collect();
    let mine: Vec<bool> = {
        let mut mine = vec![false; data.films.len()];
        films.iter().for_each(|i| mine[*i] = true);
        mine
    };
    let links: Vec<(usize, usize)> = data
        .links
        .iter()
        .copied()
        .filter(|(a, b)| mine[*a] && mine[*b])
        .collect();
    let themes: Vec<(Feats, Vec<usize>, &data::Theme)> = themes
        .into_iter()
        .map(|t| {
            (
                feats(&rows(&t.words)),
                t.films
                    .iter()
                    .copied()
                    .filter(|f| mine[*f])
                    .collect::<Vec<_>>(),
                t,
            )
        })
        .filter(|(words, films, _)| !words.is_empty() && films.len() >= 4)
        .collect();
    println!(
        "{} films, {} words, {} themes, {} links; ready after {:.0?}",
        films.len(),
        known.len(),
        themes.len(),
        links.len(),
        start.elapsed()
    );

    let little: HashSet<&str> = known.iter().take(LITTLE).map(|w| w.0).collect();
    let said: Vec<(Feats, Vec<f32>)> = data
        .said
        .iter()
        .filter(|(words, _)| words.len() > 1 || !little.contains(words[0].as_str()))
        .map(|(words, row)| (feats(&rows(words)), lens.turn(row)))
        .filter(|(words, _)| !words.is_empty())
        .collect();
    println!("{} words and phrases", said.len());

    let mut m = Model::new(known.len(), &mut r);
    let mut losses = [0f32; 6];
    for step in 0..STEPS {
        let rate = RATE * (1. - step as f32 / STEPS as f32).max(0.05);
        let some: Vec<usize> = (0..BATCH).map(|_| taught[r.below(taught.len())]).collect();
        let read: Vec<Feats> = some
            .iter()
            .map(|f| piece(&texts[*f], &mut r, None).1)
            .collect();
        let want: Vec<&[f32]> = some.iter().filter_map(|f| told[*f].as_deref()).collect();
        losses[0] += m.imitate(&read, &want, rate, 1.);
        losses[1] += m.relate(&read, &want, HEAT, rate, RELATE);

        let some: Vec<usize> = (0..BATCH / 2)
            .map(|_| films[r.below(films.len())])
            .collect();
        let first: Vec<(usize, Feats)> = some
            .iter()
            .map(|f| piece(&texts[*f], &mut r, None))
            .collect();
        let again: Vec<Feats> = some
            .iter()
            .zip(&first)
            .map(|(f, x)| piece(&texts[*f], &mut r, Some(x.0)).1)
            .collect();
        let read: Vec<Feats> = first.into_iter().map(|x| x.1).chain(again).collect();
        losses[2] += m.pair(&read, SHARP, rate, AGAIN, |i, j| some[i] == some[j]);

        let some: Vec<(usize, usize)> = (0..BATCH / 2)
            .map(|_| {
                let t = r.below(themes.len());
                (t, themes[t].1[r.below(themes[t].1.len())])
            })
            .collect();
        let films_of = some.iter().map(|x| piece(&texts[x.1], &mut r, None).1);
        let films_of: Vec<Feats> = films_of.collect();
        let read: Vec<Feats> = some
            .iter()
            .map(|x| themes[x.0].0.clone())
            .chain(films_of)
            .collect();
        losses[3] += m.pair(&read, SHARP, rate, THEMES, |i, j| {
            themes[some[i].0].2.set.contains(&some[j].1)
        });

        let some: Vec<(usize, usize)> = (0..BATCH / 2)
            .map(|_| links[r.below(links.len())])
            .collect();
        let read: Vec<Feats> = some
            .iter()
            .map(|x| x.0)
            .chain(some.iter().map(|x| x.1))
            .map(|f| piece(&texts[f], &mut r, None).1)
            .collect();
        losses[4] += m.pair(&read, SHARP, rate, LINKS, |i, j| {
            data.linked[some[i].0].contains(&some[j].1) || some[i].0 == some[j].1
        });

        let some: Vec<usize> = (0..BATCH).map(|_| r.below(said.len())).collect();
        let read: Vec<Feats> = some.iter().map(|i| said[*i].0.clone()).collect();
        let want: Vec<&[f32]> = some.iter().map(|i| said[*i].1.as_slice()).collect();
        losses[5] += m.imitate(&read, &want, rate, SAY);
        if step % 500 == 499 {
            let l = losses.map(|l| l / 500.);
            println!("step {} after {:.0?}: {l:.2?}", step + 1, start.elapsed());
            losses = [0.; 6];
        }
    }

    // Every title: from all its texts, what the model before said, and what it is about (not when
    // the exam will ask for just that).
    let mut about: Vec<Vec<usize>> = vec![Vec::new(); data.films.len()];
    if make.is_some() {
        for (t, theme) in themes.iter().enumerate() {
            theme.2.films.iter().for_each(|f| about[*f].push(t));
        }
    }
    let theme_rows: Vec<Vec<f32>> = each(themes.len(), |t| m.read(&themes[t].0));
    let all: Vec<Vec<f32>> = each(data.films.len(), |i| {
        let mut sum = vec![0f32; D];
        let mut add = |much: f32, row: &[f32]| {
            sum.iter_mut().zip(row).for_each(|(s, x)| *s += much * x);
        };
        for (much, text) in TELLS.into_iter().zip(&texts[i]) {
            add(much, &m.read(&feats(text)));
        }
        if let Some(t) = &told[i] {
            add(TOLD, t);
        }
        let mut themes = vec![0f32; D];
        for t in &about[i] {
            themes
                .iter_mut()
                .zip(&theme_rows[*t])
                .for_each(|(s, x)| *s += x);
        }
        unit(&mut themes);
        add(FILED, &themes);
        unit(&mut sum);
        sum
    });
    // Those of the index; one that nothing at all is known of has none.
    let told = |row: &[f32]| row.iter().any(|x| *x != 0.);
    let titles = data.films.iter().zip(&all);
    let titles = titles.filter(|(f, row)| f.listed && told(row));
    let titles: Vec<(u32, Vec<f32>)> = titles
        .filter_map(|(f, row)| Some((f.imdb?, row.clone())))
        .collect();
    let rows: Vec<(&str, &[f32])> = known
        .iter()
        .map(|w| (w.0, &m.rows[row_of[w.0] as usize * D..][..D]))
        .collect();
    let file = file::write(&rows, &titles, COMMON, DIRECTIONS);
    let gist = Gist::open(&file).expect("the file just written");
    println!(
        "{} words and {} titles in {:.1} MB after {:.0?}",
        gist.len().0,
        gist.len().1,
        file.len() as f32 / 1e6,
        start.elapsed()
    );
    if let Some(out) = make {
        std::fs::write(out, &file)?;
        return std::fs::write(folder.join("near.tsv"), near_each_other(&data, &all));
    }
    let exam = exam::Exam::new(&data);
    exam.sit("new films, by a few sentences", &gist, false);
    exam.sit("films of the index", &gist, true);
    Ok(())
}
