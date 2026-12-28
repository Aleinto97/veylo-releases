//! The exam: how well a model finds the films that fit. It reads through the finished file, as the
//! app does, and is asked about films it did not learn from.
use crate::data::{Data, Film};
use crate::model::{each, Rng};
use std::collections::HashSet;
use veylo_gist::{near, unit, Gist, D};

/// The moods to tap in Picks, by their words there, and the genres that show whether a film is of
/// them.
const MOODS: [(&str, &[&str]); 7] = [
    (
        "a funny, light-hearted comedy full of jokes and laughs",
        &["Comedy"],
    ),
    (
        "a dark, gritty and bleak story about crime, violence and despair",
        &["Crime", "Horror", "Thriller"],
    ),
    (
        "a tense, suspenseful thriller with danger at every turn",
        &["Thriller"],
    ),
    (
        "a romantic love story about relationships and falling in love",
        &["Romance"],
    ),
    (
        "an epic battle between kingdoms, armies and heroes on a quest",
        &["Adventure", "War", "History", "Fantasy"],
    ),
    (
        "a scary horror story with monsters, ghosts and terror",
        &["Horror"],
    ),
    (
        "an action-packed ride with fights, chases and explosions",
        &["Action"],
    ),
];

/// Words for how a film feels, English and Italian, and what then it is, and is not.
const FEELS: [(&str, &str, &[&str], &[&str]); 9] = [
    (
        "scary frightening terrifying creepy",
        "spaventoso pauroso terrificante inquietante",
        &["Horror"],
        &[],
    ),
    (
        "funny hilarious amusing silly",
        "divertente comico buffo esilarante",
        &["Comedy"],
        &[],
    ),
    (
        "cheerful comforting cosy heartwarming lighthearted",
        "allegro confortante accogliente leggero spensierato",
        &["Comedy", "Family", "Romance", "Animation"],
        &["Horror", "Thriller", "Crime", "War"],
    ),
    (
        "sad moving touching tearful",
        "triste commovente toccante malinconico",
        &["Drama"],
        &["Comedy", "Action", "Horror"],
    ),
    (
        "exciting thrilling breathtaking",
        "emozionante adrenalinico mozzafiato",
        &["Action", "Adventure", "Thriller"],
        &[],
    ),
    (
        "gloomy bleak disturbing violent",
        "cupo tetro disturbante violento",
        &["Crime", "Horror", "Thriller", "War"],
        &["Comedy", "Family"],
    ),
    (
        "romantic passionate tender",
        "romantico appassionato tenero",
        &["Romance"],
        &[],
    ),
    (
        "magical enchanted fantastic",
        "magico incantato fiabesco",
        &["Fantasy", "Animation"],
        &[],
    ),
    (
        "epic heroic majestic",
        "epico eroico maestoso",
        &["Adventure", "War", "History", "Fantasy"],
        &[],
    ),
];

pub struct Exam<'a> {
    data: &'a Data,
    /// The films it is about.
    films: Vec<usize>,
}
impl<'a> Exam<'a> {
    pub fn new(data: &'a Data) -> Self {
        let films = (0..data.films.len()).filter(|i| data.films[*i].exam);
        Self {
            data,
            films: films.collect(),
        }
    }
    /// Places in `films`, the nearest to `row` first.
    fn order(rows: &[Vec<f32>], row: &[f32]) -> Vec<usize> {
        let mut all: Vec<(f32, usize)> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (near(r, row), i))
            .collect();
        all.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        all.into_iter().map(|x| x.1).collect()
    }
    /// How well the first twenty of `order` do, the first ones counting most (nDCG).
    fn mark(order: impl Iterator<Item = usize>, fit: &HashSet<usize>) -> f32 {
        let worth = |place: usize| 1. / ((place + 2) as f32).log2();
        let got = order.take(20).enumerate().filter(|(_, i)| fit.contains(i));
        let best: f32 = (0..fit.len().min(20)).map(worth).sum();
        got.map(|(place, _)| worth(place)).sum::<f32>() / best
    }
    /// The model as it is in `gist`. `known`: the films are taken from the index, not read from
    /// their few sentences.
    pub fn sit(&self, name: &str, gist: &Gist, known: bool) {
        let read = |text: &str| gist.read(text).map_or_else(|| vec![0.; D], |r| r.to_vec());
        self.mark_all(name, &read, &|film| {
            let ready = film.imdb.filter(|_| known).and_then(|n| gist.title(n));
            ready.map_or_else(|| read(&film.short), |r| r.to_vec())
        });
    }
    /// Any model: what it says of a text, and of a film.
    pub fn mark_all(
        &self,
        name: &str,
        read: &(dyn Fn(&str) -> Vec<f32> + Sync),
        film: &(dyn Fn(&Film) -> Vec<f32> + Sync),
    ) {
        let rows = each(self.films.len(), |i| film(&self.data.films[self.films[i]]));
        let long = rows[0].len();
        // Among films what all have in common says nothing.
        let mut mean = vec![0f32; long];
        for r in &rows {
            mean.iter_mut()
                .zip(r)
                .for_each(|(m, x)| *m += x / rows.len() as f32);
        }
        let apart = each(rows.len(), |i| {
            let mut r: Vec<f32> = rows[i].iter().zip(&mean).map(|(x, m)| x - m).collect();
            unit(&mut r);
            r
        });
        let here: std::collections::HashMap<usize, usize> = self
            .films
            .iter()
            .enumerate()
            .map(|(i, f)| (*f, i))
            .collect();
        let fits = |films: &HashSet<usize>| -> HashSet<usize> {
            films.iter().filter_map(|f| here.get(f).copied()).collect()
        };
        let average = |marks: Vec<f32>| marks.iter().sum::<f32>() / marks.len().max(1) as f32;
        let ask = |text: &str, films| {
            Self::mark(Self::order(&apart, &read(text)).into_iter(), &fits(films))
        };
        let questions = &self.data.questions;
        let both = || questions.iter().filter(|q| !q.italian.is_empty());
        let english = average(both().map(|q| ask(&q.english, &q.films)).collect());
        let italian = average(both().map(|q| ask(&q.italian, &q.films)).collect());
        let rare = questions.iter().filter(|q| q.italian.is_empty());
        let rare = average(rare.map(|q| ask(&q.english, &q.films)).collect());
        // How often a film of the mood's genres stands before another.
        let before = |words: &str, has: &dyn Fn(&Film) -> Option<bool>| {
            let (mut before, mut own, mut others) = (0u64, 0u64, 0u64);
            for i in Self::order(&apart, &read(words)).into_iter().rev() {
                match has(&self.data.films[self.films[i]]) {
                    Some(true) => {
                        before += others;
                        own += 1;
                    }
                    Some(false) => others += 1,
                    None => {}
                }
            }
            before as f32 / (own * others) as f32
        };
        let one_of =
            |film: &Film, genres: &[&str]| film.genres.iter().any(|g| genres.contains(&g.as_str()));
        let moods = average(
            MOODS
                .iter()
                .map(|(words, genres)| before(words, &|f| Some(one_of(f, genres))))
                .collect(),
        );
        let feels = |italian: bool| {
            average(
                FEELS
                    .iter()
                    .map(|(en, it, is, not)| {
                        let words = if italian { it } else { en };
                        average(
                            words
                                .split(' ')
                                .map(|w| before(w, &|f| Some(one_of(f, is) && !one_of(f, not))))
                                .collect(),
                        )
                    })
                    .collect(),
            )
        };
        let (feels_en, feels_it) = (feels(false), feels(true));
        // Five films of a kind were liked and five others not: does it bring more of the kind?
        let mut r = Rng(2027);
        let mut taste = Vec::new();
        for q in both() {
            let mut own: Vec<usize> = fits(&q.films).into_iter().collect();
            own.sort_unstable();
            if own.len() < 12 {
                continue;
            }
            for _ in 0..4 {
                for i in 0..5 {
                    let other = i + r.below(own.len() - i);
                    own.swap(i, other);
                }
                let (liked, rest) = own.split_at(5);
                let mut want = vec![0f32; long];
                for i in liked {
                    want.iter_mut().zip(&apart[*i]).for_each(|(w, x)| *w += x);
                }
                for i in (0..5)
                    .map(|_| r.below(apart.len()))
                    .filter(|i| !own.contains(i))
                    .collect::<Vec<_>>()
                {
                    want.iter_mut()
                        .zip(&apart[i])
                        .for_each(|(w, x)| *w -= 0.5 * x);
                }
                let order = Self::order(&apart, &want)
                    .into_iter()
                    .filter(|i| !liked.contains(i));
                taste.push(Self::mark(order, &rest.iter().copied().collect()));
            }
        }
        // Which of the films stand beside one: those that readers go on to from it?
        let next = each(self.films.len(), |i| {
            let to = fits(&self.data.linked[self.films[i]]);
            (!to.is_empty()).then(|| {
                let order = Self::order(&apart, &apart[i]);
                let found = order
                    .iter()
                    .filter(|j| **j != i)
                    .take(20)
                    .filter(|j| to.contains(j));
                found.count() as f32 / to.len().min(20) as f32
            })
        });
        let next = average(next.into_iter().flatten().collect());
        println!(
            "{name:<28} English {english:.3}  Italian {italian:.3}  rare {rare:.3}  moods {moods:.3}  feels {feels_en:.3} {feels_it:.3}  taste {:.3}  goes on to {next:.3}",
            average(taste)
        );
    }
}
