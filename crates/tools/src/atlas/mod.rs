//! Makes the index inside the app (`apps/veylo/assets/atlas.bin`) from the tables `atlas fetch` keeps in a folder.
//! Wikidata (CC0) says who made what, when, where and of which genre; the page views of Wikipedia (CC0) say how well
//! known it is, in the world and in Italy, and its clickstream (CC0) which title its readers go on to; the categories
//! its English articles stand in say what a film is like, the boxes on its pages which genres it is first and who plays
//! the leads. How near two titles are in what they are about is told by the model inside the app (`crates/gist`), as it
//! learns from their stories.

pub mod fetch;
pub mod folder;
mod genres;
mod near;
mod people;
mod titles;
pub mod wiki;
mod write;

use std::collections::{HashMap, HashSet};

use veylo_base::bail;
use veylo_base::error::Result;

use self::folder::Folder;
use self::titles::{Labels, Title};
use crate::{root, Words};

pub const HOW: &str = "fetch <folder>   what the index is made of: run it again to go on, or delete a file to have it anew
    build <folder>   the index inside the app, from the tables that were fetched, in this order:
      tools/do.sh atlas fetch <folder>      hours: the services are asked politely
      tools/do.sh atlas build <folder>      which titles there are
      tools/do.sh gist prepare <folder>     and what it says at its head: the model is taught anew (gist/near.tsv)
      tools/do.sh atlas build <folder>      now with what each title is like
    build <folder> --to <file>              somewhere else than in the app
    build <folder> --show \"The Godfather\"…   what a title is like, and nothing is written
    build <folder> --names                  the other names of the titles in the index as it is, anew: seconds";

/// So many films and series are in the index.
const FILMS: usize = 24_000;
const SERIES: usize = 6_600;

pub fn run(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    match words.word()?.as_str() {
        "fetch" => {
            let folder = words.path()?;
            std::fs::create_dir_all(&folder)?;
            fetch::all(&Folder::new(&folder))
        }
        "build" => build(words),
        other => bail!("{other}? What there is:\n    {HOW}"),
    }
}
fn build(mut words: Words) -> Result<()> {
    let app = root()?.join("apps/veylo/assets/atlas.bin");
    let to = words.option("--to")?.map_or(app, Into::into);
    let (names, show) = (words.flag("--names"), words.flag("--show"));
    let folder = Folder::new(&words.path()?);
    if names {
        return write::rename(&folder, &to);
    }
    let labels = Labels::read(&folder)?;
    let mut titles = titles::load(&folder, "film", &labels)?;
    println!("films {}", titles.len());
    let shows = titles::load(&folder, "tv", &labels)?;
    println!("series {}", shows.len());
    let known: HashSet<String> = titles.iter().map(|title| title.q.clone()).collect();
    titles.extend(shows.into_iter().filter(|title| !known.contains(&title.q)));
    titles::homes(&mut titles);
    let genres = genres::Genres::new();
    for title in &mut titles {
        (title.mask, title.main, title.share) = genres.facets(title);
    }
    titles::fame(&mut titles);
    let who = folder.json("who_all")?;
    titles::hide(&mut titles, &who);

    let mut titles = pick(titles);
    people::billing(&who, &mut titles);
    let people = people::load(&folder, &who, &titles)?;
    println!("people {}", people.len());
    people::top(&mut titles, &people);
    let (stories, taken) = (
        near::stories(&folder, &titles)?,
        near::paths(&folder, &titles)?,
    );
    if show {
        let names: Vec<String> = words
            .rest()
            .iter()
            .map(|name| name.to_lowercase())
            .collect();
        let is_asked = |title: &Title| {
            [&title.en, &title.it]
                .iter()
                .any(|name| names.contains(&name.to_lowercase()))
        };
        let asked: Vec<usize> = (0..titles.len())
            .filter(|at| is_asked(&titles[*at]))
            .collect();
        let like = near::alike(&titles, &stories, &taken, &asked);
        for (at, like) in asked.iter().zip(like) {
            let title = &titles[*at];
            let (fame, fame_it) = (title.fame, title.fame_it);
            let hidden = if title.hidden { " HIDDEN" } else { "" };
            println!(
                "\n{} | {} ({}) fame {fame:.2}/{fame_it:.2}{hidden}",
                title.en, title.it, title.year
            );
            println!("    {}", genres::names(title.mask).join(", "));
            let like = like
                .iter()
                .map(|at| format!("{} ({})", titles[*at].en, titles[*at].year));
            println!("    {}", like.collect::<Vec<_>>().join(" | "));
        }
        return Ok(());
    }
    let all: Vec<usize> = (0..titles.len()).collect();
    let like = near::alike(&titles, &stories, &taken, &all);
    write::write(&titles, &people, &like, &to)
}
/// One entry for each number at IMDb, the better covered of two items; and of those the best known.
fn pick(mut titles: Vec<Title>) -> Vec<Title> {
    titles.sort_by_key(|title| std::cmp::Reverse(title.links));
    let mut numbers = HashSet::new();
    titles.retain(|title| numbers.insert(title.imdb));
    titles.sort_by(|one, two| two.known().total_cmp(&one.known()));
    let mut left = HashMap::from([(false, FILMS), (true, SERIES)]);
    titles.retain(|title| {
        let left = left.entry(title.is_series).or_default();
        let fits = *left > 0;
        *left = left.saturating_sub(1);
        fits
    });
    titles.sort_by_key(|title| title.is_series);
    titles
}
