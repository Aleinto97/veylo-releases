//! What a title is like: for each the ones most like it.

use std::collections::{HashMap, HashSet};

use veylo_base::error::Result;

use super::folder::Folder;
use super::genres::{GENRES, PLAIN};
use super::titles::Title;
use super::write::spelled;

/// So many are told for each.
const LIKE: usize = 14;
/// How much a near story counts beside what two titles share, and from how near on it does; how much it counts that
/// readers went from the one title's article to the other's, and how many of them make half of that.
const STORY: f64 = 0.46;
const STORY_FROM: f64 = 0.36;
const READERS: f64 = 0.3;
const HALF: f64 = 60.;

/// From which title readers went on to which, and how many.
pub type Taken = HashMap<usize, HashMap<usize, f64>>;
/// The titles readers went on to from each one's article, and came from: in the Italian Wikipedia a reader counts as
/// three, there are that many fewer.
pub fn paths(folder: &Folder, titles: &[Title]) -> Result<Taken> {
    let places: HashMap<&str, usize> = titles
        .iter()
        .enumerate()
        .map(|(at, title)| (&*title.q, at))
        .collect();
    let names = titles.iter().map(|title| {
        let names = [&title.en, &title.it, &title.own]
            .into_iter()
            .filter(|name| !name.is_empty());
        names.map(|name| spelled(name)).collect::<Vec<_>>()
    });
    let names: Vec<Vec<String>> = names.collect();
    let begins = |one: &str, other: &str| {
        one.strip_prefix(other)
            .is_some_and(|rest| rest.starts_with(' '))
    };
    let mut taken = Taken::new();
    for (wiki, weight) in [("en", 1.), ("it", 3.)] {
        for row in folder.rows(&format!("clicks_{wiki}"))? {
            let [came, went, many] = &row[..] else {
                continue;
            };
            let (Some(came), Some(went)) = (places.get(&**came), places.get(&**went)) else {
                continue;
            };
            if came == went {
                continue;
            }
            let mut readers = weight * many.parse().unwrap_or(0.);
            // Who looks for Titanic and lands on Titanic II was not sent there by a likeness.
            let in_series = titles[*came]
                .series
                .iter()
                .any(|one| titles[*went].series.contains(one));
            let alike = |one: &String, other: &String| {
                one == other || begins(one, other) || begins(other, one)
            };
            if !in_series
                && names[*came]
                    .iter()
                    .any(|one| names[*went].iter().any(|other| alike(one, other)))
            {
                readers *= 0.15;
            }
            *taken.entry(*came).or_default().entry(*went).or_default() += readers;
            *taken.entry(*went).or_default().entry(*came).or_default() += 0.5 * readers;
        }
    }
    Ok(taken)
}
/// The titles whose stories are near each one's, as the model inside the app has it (`gist/near.tsv`).
pub fn stories(folder: &Folder, titles: &[Title]) -> Result<Vec<Vec<(usize, f64)>>> {
    let places: HashMap<&str, usize> = titles
        .iter()
        .enumerate()
        .map(|(at, title)| (&*title.q, at))
        .collect();
    let mut stories = vec![Vec::new(); titles.len()];
    let text = folder.text("gist/near.tsv")?;
    if text.is_empty() {
        eprintln!("missing gist/near.tsv: no story is compared");
    }
    for line in text.lines() {
        let Some((title, pairs)) = line.split_once('\t') else {
            continue;
        };
        let Some(title) = places.get(title) else {
            continue;
        };
        let pairs = pairs.split(' ').filter_map(|pair| {
            let (other, near) = pair.split_once(':')?;
            Some((*places.get(other)?, near.parse().ok()?))
        });
        stories[*title] = pairs.collect();
    }
    Ok(stories)
}

/// Adds numbers up as if there were twice as many digits (Neumaier's way), so that their order does not matter.
fn sum(numbers: impl Iterator<Item = f64>) -> f64 {
    let (mut all, mut lost) = (0_f64, 0.);
    for number in numbers {
        let more = all + number;
        lost += if all.abs() >= number.abs() {
            all - more + number
        } else {
            number - more + all
        };
        all = more;
    }
    all + lost
}

/// What a title has that another one can have, too, and how much each says.
fn features(title: &Title) -> Vec<(String, f64)> {
    let mut all: Vec<(String, f64)> = Vec::new();
    let mut add = |kind: &str, name: &str, much: f64| {
        let name = format!("{kind}:{name}");
        match all.iter_mut().find(|(known, _)| *known == name) {
            Some((_, known)) => *known = much,
            None => all.push((name, much)),
        }
    };
    title
        .kinds
        .iter()
        .for_each(|(kind, says)| add("c", kind, *says));
    let genres = title.genres.split(" | ").filter(|genre| !genre.is_empty());
    genres.for_each(|genre| add("g", &genre.to_lowercase(), 1.));
    let has = |at: usize| title.mask >> at & 1 == 1;
    let mine = || {
        GENRES
            .iter()
            .enumerate()
            .filter(|(at, _)| has(*at))
            .map(|(at, (name, _))| (at, *name))
    };
    mine().for_each(|(_, name)| add("m", name, 0.6));
    // Where it is from is part of what a film is like, but for the American ones everybody sees.
    for country in title
        .country
        .iter()
        .take(2)
        .filter(|country| !matches!(&***country, "" | "United States"))
    {
        add("h", country, 1.2);
        for (_, name) in mine().filter(|(at, _)| *at < PLAIN) {
            add("h", &format!("{country} {name}"), 0.8);
        }
    }
    title.subject.iter().for_each(|one| add("s", one, 1.1));
    title.series.iter().for_each(|one| add("r", one, 2.2));
    title.based.iter().for_each(|one| add("b", one, 1.2));
    title.directors.iter().for_each(|one| add("d", one, 1.25));
    title
        .writers
        .iter()
        .take(4)
        .for_each(|one| add("w", one, 0.4));
    title.top.iter().for_each(|one| add("a", one, 0.45));
    all
}

/// For each title of `wanted` the ones most like it. A feature two titles share counts by how rare it is; who made
/// them, what they are about, their genres, how near their stories are and whether readers of the one go on to the
/// other count most, then their years, their country and, a little, how well known the other one is.
pub fn alike(
    titles: &[Title],
    stories: &[Vec<(usize, f64)>],
    taken: &Taken,
    wanted: &[usize],
) -> Vec<Vec<usize>> {
    let features: Vec<Vec<(String, f64)>> = titles.iter().map(features).collect();
    let mut numbers: HashMap<&str, usize> = HashMap::new();
    let mut having: Vec<Vec<(usize, f64)>> = Vec::new();
    let features: Vec<Vec<(usize, f64)>> = features
        .iter()
        .enumerate()
        .map(|(title, features)| {
            let numbered = features.iter().map(|(name, much)| {
                let number = *numbers.entry(name).or_insert_with(|| {
                    having.push(Vec::new());
                    having.len() - 1
                });
                having[number].push((title, *much));
                (number, *much)
            });
            numbered.collect()
        })
        .collect();
    // Past a point, rarer is not more telling: two films are not twins for one odd subject.
    let all = titles.len() as f64;
    let rare: Vec<f64> = having
        .iter()
        .map(|having| (all / having.len() as f64).ln().min(5.))
        .collect();
    // A title of which little is known is not close to everything that shares it.
    let size = |features: &Vec<(usize, f64)>| {
        (80. + sum(features
            .iter()
            .map(|(feature, much)| (much * rare[*feature]).powi(2))))
        .sqrt()
    };
    let size: Vec<f64> = features.iter().map(size).collect();
    let one = |title: &usize| {
        like(
            *title,
            titles,
            &features,
            &having,
            &rare,
            &size,
            &stories[*title],
            taken,
        )
    };
    let threads = std::thread::available_parallelism().map_or(1, |many| many.get());
    let share = wanted.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let parts = wanted
            .chunks(share)
            .map(|part| scope.spawn(|| part.iter().map(one).collect::<Vec<_>>()));
        let parts: Vec<_> = parts.collect();
        parts
            .into_iter()
            .flat_map(|part| part.join().unwrap_or_default())
            .collect()
    })
}
#[allow(clippy::too_many_arguments)]
fn like(
    at: usize,
    titles: &[Title],
    features: &[Vec<(usize, f64)>],
    having: &[Vec<(usize, f64)>],
    rare: &[f64],
    size: &[f64],
    stories: &[(usize, f64)],
    taken: &Taken,
) -> Vec<usize> {
    let title = &titles[at];
    if title.hidden {
        return Vec::new();
    }
    let mut score: HashMap<usize, f64> = HashMap::new();
    for (feature, much) in &features[at] {
        if having[*feature].len() > 4000 {
            continue;
        }
        let gain = much * rare[*feature].powi(2);
        for (other, much) in &having[*feature] {
            *score.entry(*other).or_default() += gain * much;
        }
    }
    let told: HashMap<usize, f64> = stories.iter().copied().collect();
    let none = HashMap::new();
    let readers = taken.get(&at).unwrap_or(&none);
    for other in told.keys().chain(readers.keys()) {
        score.entry(*other).or_default();
    }
    let plain = (1 << PLAIN) - 1;
    let mut ranked = Vec::new();
    for (other, shared) in score {
        let one = &titles[other];
        if other == at || one.hidden || one.is_series != title.is_series {
            continue;
        }
        let apart = match (title.year, one.year) {
            (0, _) | (_, 0) => 15.,
            (one, other) => f64::from(one.abs_diff(other)),
        };
        // Shared plain genres that are too common to count above still have to agree.
        let both = [(title.mask, one.mask), (title.main, one.main)]
            .into_iter()
            .fold(0., |all, (mine, theirs)| {
                let (mine, theirs) = (mine & plain, theirs & plain);
                let (shared, either) = ((mine & theirs).count_ones(), (mine | theirs).count_ones());
                all + 0.5 * f64::from(shared) / f64::from(either.max(1))
            });
        // A story about a shark is not like another one when the one is for children: how near it is, and where readers
        // go, counts as far as the genres agree.
        let readers = readers.get(&other).copied().unwrap_or(0.);
        let told = told.get(&other).copied().unwrap_or(0.);
        let near = shared / (size[at] * size[other])
            + (0.25 + 0.75 * both)
                * (STORY * (told - STORY_FROM).max(0.) + READERS * readers / (readers + HALF));
        if near < 0.02 {
            continue;
        }
        let home = title
            .country
            .iter()
            .any(|country| one.country.contains(country));
        // Who watches an Italian (or a Korean) film looks for others from there more than who watches an American one
        // does.
        let abroad = !title
            .country
            .iter()
            .any(|country| country == "United States");
        let place = match (abroad, home) {
            (true, true) => 1.4,
            (true, false) => 0.8,
            (false, true) => 1.08,
            (false, false) => 0.95,
        };
        // Nobody looks for the forgotten cousin of a film everyone knows.
        let lesser = (title.known() - one.known()).max(0.);
        let much = near
            * (0.55 + 0.45 * both)
            * place
            * (-apart / 60. - 2.2 * lesser).exp()
            * (0.4 + one.known());
        ranked.push((much, other));
    }
    ranked.sort_by(|(one, a), (two, b)| {
        two.total_cmp(one)
            .then_with(|| titles[*a].q.cmp(&titles[*b].q))
    });
    // The same hand is a likeness, not the only one: past seven, a director's films go last.
    let (mut same, mut others, mut by) = (Vec::new(), Vec::new(), HashMap::<&String, usize>::new());
    let mine: HashSet<&String> = title.directors.iter().collect();
    for (_, other) in ranked.into_iter().take(LIKE * 4) {
        let one = &titles[other];
        let shared: HashSet<&String> = one
            .directors
            .iter()
            .filter(|one| mine.contains(one))
            .collect();
        let many = shared.iter().map(|director| {
            let many = by.entry(director).or_default();
            *many += 1;
            *many
        });
        let many = many.max().unwrap_or(0);
        let sequel = title
            .series
            .iter()
            .any(|series| one.series.contains(series));
        if many > 7 && !sequel {
            &mut others
        } else {
            &mut same
        }
        .push(other);
    }
    same.extend(others);
    same.truncate(LIKE);
    same
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_shares_more_is_nearer() {
        let title = |q: &str, kinds: &[&str], director: &str| Title {
            q: q.into(),
            kinds: kinds.iter().map(|kind| (kind.to_string(), 1.)).collect(),
            directors: vec![director.into()],
            country: vec!["Italy".into()],
            mask: 1,
            main: 1,
            fame: 0.5,
            ..Title::default()
        };
        let mut titles = vec![
            title("Q1", &["heist films", "road movies"], "Q7"),
            title("Q2", &["heist films"], "Q8"),
            title("Q3", &["heist films", "road movies"], "Q7"),
        ];
        titles.extend((0..40).map(|at| title(&format!("Q9{at}"), &["war films"], "Q9")));
        let none = vec![Vec::new(); titles.len()];
        let like = alike(&titles, &none, &Taken::new(), &[0, 1]);
        assert_eq!((like[0][0], like[0][1], like[1][0]), (2, 1, 2));
        // Where readers go on to says something, too.
        let taken = Taken::from([(1, HashMap::from([(30, 6000.)]))]);
        assert_eq!(alike(&titles, &none, &taken, &[1])[0][0], 30);
        assert_eq!(sum([1e100, 1., -1e100].into_iter()), 1.);
    }
}
