//! The Picks brain: one taste model, learned from everything you do, over what each title is about
//! (`gist.rs`) plus a few catalogue features.
//!
//! - Every title becomes a feature vector: what it is about, seen along the main directions titles
//!   differ by (PCA, whitened), then genre, type, style, decade and rating.
//! - Taste is a Gaussian belief over the weights (Bayesian logistic regression, one observation
//!   at a time), so the model knows how sure it is about every direction.
//! - Two time scales. Lasting taste comes from likes, plays and finishes, and lightly from duels.
//!   Tonight starts from lasting taste with room to move; duel votes and moods steer it, and
//!   older votes fade.
//! - The pool is ranked by tonight's best guess: the film you keep stays, and the best one not
//!   shown yet stands against it.
//! - Everything is replayed from a local event log, so a new model of what titles are about never
//!   loses what was learned.
//!
//! Nothing here leaves the device. The log keeps titles' features, never add-on URLs.
use crate::{backend::Media, gist, picks_rules as rules};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, LazyLock, Mutex, OnceLock,
    },
};
use veylo_base::json;
use veylo_base::json::Value;
use veylo_gist::{near, Row};

/// The directions titles differ by that count, of those the model has (`gist::space`).
const K: usize = 96;
/// Genres the model weighs (the app's names; a pair such as "Sci-Fi & Fantasy" counts for both).
const GENRES: [&str; 21] = [
    "Action",
    "Adventure",
    "Comedy",
    "Crime",
    "Documentary",
    "Drama",
    "Family",
    "Fantasy",
    "History",
    "Horror",
    "Music",
    "Mystery",
    "Romance",
    "Sci-Fi",
    "Thriller",
    "War",
    "Western",
    "Sport",
    "Biography",
    "Kids",
    "Politics",
];
/// Decade buckets; the first holds everything before 1970.
const DECADES: [i32; 7] = [1960, 1970, 1980, 1990, 2000, 2010, 2020];
const G0: usize = K;
const KIND0: usize = G0 + GENRES.len();
const ANIM: usize = KIND0 + 2;
const DEC0: usize = ANIM + 1;
const RATING: usize = DEC0 + DECADES.len();
/// Feature dimension.
pub const D: usize = RATING + 1;

/// The weight of what a title is about beside the catalogue features: that part of a typical
/// title's has a norm near 2.4.
const ABOUT_SCALE: f64 = 0.25;
/// A mood is a direction of fixed strength, however long the words. Short, and counted often
/// (`MOOD_TONIGHT`): films of the mood then pass even one much like what was just saved.
const MOOD_NORM: f64 = 1.0;
/// Prior variance of every weight, and the extra room tonight gets on top of lasting taste.
const PRIOR_VAR: f64 = 1.0;
const TONIGHT_VAR: f64 = 0.6;
/// Tonight's belief widens a little before each vote, so recent votes count more (a drifting mood).
/// In every direction at once, so in all by about as much as the vote takes away along its own.
const DRIFT: f64 = 0.01;
/// No weight is ever less sure than tonight's starting point.
const MAX_VAR: f64 = PRIOR_VAR + TONIGHT_VAR;

/// From where on a title is "close to" another one: of two chance titles one pair in a hundred and
/// eighty is, of those that readers go on to from each other one in three.
const CLOSE: f32 = 0.47;
/// From where on a title is said to feel like a mood, and a taste to lean to it. (Of the titles of
/// a mood's own genre more than one in four is there, of the others one in eighteen.)
const FEELS: f64 = 0.15;
const LEANS: f64 = 0.2;
/// A title of which this much is still unknown to the taste is shown to learn from.
const UNKNOWN: f64 = 0.85;

/// How much each signal teaches lasting taste and tonight.
const KEEP: (f64, f64) = (0.3, 1.0);
const NEITHER_TONIGHT: f64 = 0.4;
const PLAY: (f64, f64) = (1.0, 1.5);
const MOOD_TONIGHT: f64 = 5.0;
const LIKED: f64 = 1.5;
const FINISHED: f64 = 1.0;
const SAVED: f64 = 0.5;
const STARTED: f64 = 0.4;

/// Mood words: what Picks can say about tonight, and chips to steer it. The same model reads
/// each from a short description, so it stands among the titles.
pub const MOODS: [(&str, &str); 10] = [
    (
        word!("Funny"),
        "a funny, light-hearted comedy full of jokes and laughs",
    ),
    (
        word!("Dark"),
        "a dark, gritty and bleak story about crime, violence and despair",
    ),
    (
        word!("Tense"),
        "a tense, suspenseful thriller with danger at every turn",
    ),
    (
        word!("Cosy"),
        "a charming, heartwarming family story about friendship and kindness",
    ),
    (
        word!("Romantic"),
        "a romantic love story about relationships and falling in love",
    ),
    (
        word!("Mind-bending"),
        "dreams, memories, time loops and parallel realities: nothing is what it seems",
    ),
    (
        word!("Epic"),
        "an epic battle between kingdoms, armies and heroes on a quest",
    ),
    (
        word!("Scary"),
        "a scary horror story with monsters, ghosts and terror",
    ),
    (
        word!("Thoughtful"),
        "a quiet, moving drama about grief, ageing and the meaning of life",
    ),
    (
        "Action",
        "an action-packed ride with fights, chases and explosions",
    ),
];

// ---------------------------------------------------------------- titles

/// A title's identity across sources: its IMDb id, else name and year. What a night in Picks
/// remembers of a title goes by it: which add-on listed it can change from one ranking to the next.
pub fn id(m: &Media) -> String {
    rules::imdb(m).unwrap_or_else(|| format!("t:{}", rules::title_key(m)))
}

/// What the model knows about a title (or a mood): enough to rebuild its features later.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Item {
    pub name: String,
    pub kind: String,
    pub year: Option<i32>,
    pub genres: Vec<String>,
    pub animated: bool,
    pub rating: Option<f64>,
    /// What it is about, as far as anything tells.
    pub about: Option<gist::Vector>,
    pub mood: bool,
}

impl Item {
    pub fn of(m: &Media) -> Self {
        Item {
            name: m.name.clone(),
            kind: if m.kind == "movie" {
                "movie".into()
            } else {
                "series".into()
            },
            year: m.first_year(),
            genres: GENRES
                .iter()
                .filter(|g| rules::has_genre(m, g))
                .map(|g| (*g).to_owned())
                .collect(),
            animated: rules::is_animated(m),
            rating: rules::RATINGS.iter().find_map(|k| {
                m.raw[*k]
                    .as_str()
                    .and_then(|r| r.trim().parse::<f64>().ok())
                    .or_else(|| m.raw[*k].as_f64())
                    .filter(|r| r.is_finite() && *r > 0.0 && *r <= 10.0)
            }),
            about: gist::of(m),
            mood: false,
        }
    }
    /// A mood by its words: those of a chip stand for its description.
    fn mood(words: &str) -> Self {
        let chip = MOODS.iter().find(|(l, _)| l.eq_ignore_ascii_case(words));
        Item {
            name: words.to_owned(),
            kind: "mood".into(),
            about: gist::read(chip.map_or(words, |(_, phrase)| phrase)),
            mood: true,
            ..Default::default()
        }
    }
    /// As it is written down. What the model tells by a title's `id` or a mood's words is asked of
    /// it again: only what it read in a catalog's description goes along, with which model it was.
    fn encode(&self, id: &str) -> Value {
        let mut v = json!({"n": self.name, "k": self.kind, "y": self.year, "g": self.genres,
            "a": self.animated, "r": self.rating, "m": self.mood});
        let read = self.about.as_deref().filter(|_| !self.mood);
        if let Some(row) = read.filter(|_| gist::of_id(id).is_none()) {
            v["e"] = gist::pack(row).into();
            v["s"] = gist::version().into();
        }
        v
    }
    fn decode(id: &str, v: &Value) -> Option<Self> {
        let name = v["n"].as_str()?;
        if v["m"] == true {
            return Some(Self::mood(name));
        }
        let read = || {
            let same = v["s"] == gist::version();
            v["e"].as_str().filter(|_| same).and_then(gist::unpack)
        };
        Some(Item {
            name: name.to_owned(),
            kind: v["k"].as_str().unwrap_or("movie").to_owned(),
            year: v["y"].as_i64().map(|y| y as i32),
            genres: v["g"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|g| GENRES.contains(g))
                .map(str::to_owned)
                .collect(),
            animated: v["a"].as_bool().unwrap_or(false),
            rating: v["r"].as_f64(),
            about: gist::of_id(id).or_else(read),
            mood: false,
        })
    }
}

/// What the library says about a title: liked or not, finished, saved, how long it was watched.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub id: String,
    pub item: Item,
    /// What it is called where it is shown (`item` knows it by its catalogue's name).
    pub title: String,
    pub liked: i64,
    pub finished: bool,
    pub saved: bool,
    pub watched_ms: i64,
}

impl Fact {
    pub fn of(m: &Media) -> Self {
        Fact {
            id: id(m),
            item: Item::of(m),
            title: m.title().into_owned(),
            liked: m.liked,
            finished: m.watched,
            saved: m.saved,
            watched_ms: m.raw["watched_ms"].as_i64().unwrap_or(0),
        }
    }
}

/// Whether a title of the library says something about taste: it was liked or not, finished,
/// saved, or watched for ten minutes.
pub fn says(m: &Media) -> bool {
    m.liked != 0 || m.watched || m.saved || m.raw["watched_ms"].as_i64().unwrap_or(0) >= 600_000
}
/// The library titles that say something about taste. A title the library holds more than once
/// (one entry per source) is one fact, with the strongest of what each entry says: it must not
/// count twice when taste is replayed.
pub fn facts<'a>(library: impl IntoIterator<Item = &'a Media>) -> Vec<Fact> {
    let mut out: Vec<Fact> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for fact in library.into_iter().filter(|m| says(m)).map(Fact::of) {
        match at.get(&fact.id) {
            Some(&i) => {
                let kept = &mut out[i];
                if kept.liked == 0 || (fact.liked != 0 && fact.liked.abs() > kept.liked.abs()) {
                    kept.liked = fact.liked;
                }
                kept.finished |= fact.finished;
                kept.saved |= fact.saved;
                kept.watched_ms = kept.watched_ms.max(fact.watched_ms);
                if kept.item.about.is_none() {
                    kept.item.about = fact.item.about;
                }
                if kept.item.rating.is_none() {
                    kept.item.rating = fact.item.rating;
                }
            }
            None => {
                at.insert(fact.id.clone(), out.len());
                out.push(fact);
            }
        }
    }
    out
}

/// A title's name and year as `rules::title_key` spells them, from what the brain kept of it.
fn item_title_key(item: &Item) -> String {
    let name: String = item
        .name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    format!("{name}|{}", item.year.unwrap_or(0))
}
/// What is compared of each fact with a title on screen, worked out once: its name and year as
/// `rules::title_key` spells them, and what it is about, as it differs from the other titles.
#[derive(Clone, Debug, Default, PartialEq)]
struct Near {
    title: String,
    about: Option<Box<Row>>,
}
/// The features of the titles asked about, by what they are made of: Picks scores its whole pool
/// at every vote.
#[derive(Default)]
struct Known(Mutex<HashMap<u64, Arc<[f64]>>>);
impl Known {
    const MOST: usize = 3000;
    fn key(m: &Media) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&m.id, &m.kind, &m.name, &m.year, &m.genres, &m.description).hash(&mut h);
        rules::RATINGS.map(|k| m.raw[k].as_str()).hash(&mut h);
        h.finish()
    }
}
/// A copy starts empty, and what is known says nothing about the taste.
impl Clone for Known {
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl PartialEq for Known {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Known")
    }
}

// ---------------------------------------------------------------- what titles are about

/// Where `row` lies from `centre` along the directions titles differ by. They differ more along
/// some than along others, and there it says more too: evened out by half, a taste is learned from
/// the fewest votes (tried with likes and duels over films of one kind and another).
fn placed(row: &Row, centre: Option<&[f32]>) -> [f64; K] {
    static EVEN: LazyLock<Vec<f32>> = LazyLock::new(|| {
        let spread = &gist::space().spread;
        let mean = spread.iter().sum::<f32>() / spread.len().max(1) as f32;
        spread.iter().map(|s| 1. / (s * mean).sqrt()).collect()
    });
    let mut from = *row;
    if let Some(centre) = centre {
        from.iter_mut().zip(centre).for_each(|(x, c)| *x -= c);
    }
    let mut z = [0.; K];
    for ((z, along), even) in z.iter_mut().zip(&gist::space().along).zip(&*EVEN) {
        *z = f64::from(near(along, &from) * even) * ABOUT_SCALE;
    }
    z
}
/// A mood as a direction among the titles, always as long.
fn mood_placed(row: &Row) -> [f64; K] {
    let mut z = placed(row, None);
    let length = norm(&z);
    if length > 1e-9 {
        z.iter_mut().for_each(|x| *x *= MOOD_NORM / length);
    }
    z
}
/// The moods of the chips, each with its direction.
fn moods_placed() -> &'static [(&'static str, [f64; K])] {
    static PLACED: LazyLock<Vec<(&str, [f64; K])>> = LazyLock::new(|| {
        let read = |m: &(&'static str, &str)| Some((m.0, mood_placed(&*gist::read(m.1)?)));
        MOODS.iter().filter_map(read).collect()
    });
    &PLACED
}
/// The part of the features that says what a title is about.
fn about(x: &[f64]) -> &[f64] {
    &x[..K]
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn norm(a: &[f64]) -> f64 {
    dot(a, a).sqrt()
}
fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let n = norm(a) * norm(b);
    if n > 1e-12 {
        dot(a, b) / n
    } else {
        0.0
    }
}

// ---------------------------------------------------------------- belief

/// A Gaussian over the taste weights: the best guess and how unsure it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Belief {
    mu: Vec<f64>,
    cov: Vec<f64>,
}

impl Belief {
    fn new(mean: Vec<f64>, var: f64) -> Self {
        let mut cov = vec![0.0; D * D];
        for i in 0..D {
            cov[i * D + i] = var;
        }
        Belief { mu: mean, cov }
    }
    fn mean(&self, x: &[f64]) -> f64 {
        dot(&self.mu, x)
    }
    fn sigma_x(&self, x: &[f64]) -> Vec<f64> {
        (0..D)
            .map(|i| dot(&self.cov[i * D..i * D + D], x))
            .collect()
    }
    fn var(&self, x: &[f64]) -> f64 {
        dot(x, &self.sigma_x(x)).max(0.0)
    }
    /// One logistic observation (y: the title or difference scored above zero), with a weight.
    /// The online Laplace update: the mean moves along Σx, the uncertainty shrinks along it.
    fn observe(&mut self, x: &[f64], y: bool, weight: f64) {
        if weight <= 0.0 || norm(x) < 1e-9 {
            return;
        }
        let s = self.sigma_x(x);
        let v = dot(x, &s).max(0.0);
        let p = prob(self.mean(x), v);
        let h = weight * p * (1.0 - p);
        let g = weight * (if y { 1.0 } else { 0.0 } - p);
        let denom = 1.0 + h * v;
        let shrink = h / denom;
        for i in 0..D {
            let si = s[i];
            if si == 0.0 {
                continue;
            }
            let row = &mut self.cov[i * D..i * D + D];
            for j in 0..D {
                row[j] -= shrink * si * s[j];
            }
        }
        for i in 0..D {
            self.mu[i] += g / denom * s[i];
        }
    }
    /// Room to move: each weight's variance grows by `q`, but never past what tonight started with
    /// (the prior plus tonight's room), however many votes drift it. Only a non-negative amount is
    /// ever added to a diagonal entry, so the covariance stays valid.
    fn widen(&mut self, q: f64) {
        for i in 0..D {
            let v = &mut self.cov[i * D + i];
            *v += q.min((MAX_VAR - *v).max(0.0));
        }
    }
}

/// The probit-moderated chance that a score with this mean and variance is above zero.
fn prob(mean: f64, var: f64) -> f64 {
    sigmoid(mean / (1.0 + std::f64::consts::PI * var / 8.0).sqrt())
}
fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x.clamp(-40.0, 40.0)).exp())
}

// ---------------------------------------------------------------- events

/// A name for a new night, unlike any night's in the log. Every launch and every "New night"
/// begins one: what was said before then counts as an earlier night.
pub fn new_night() -> u64 {
    crate::backend::rand_u64()
}

/// Something you did in Picks. Likes, plays outside Picks and finishes come from the library.
#[derive(Clone, Debug, PartialEq)]
pub enum Signal {
    /// Kept `won` over `lost` in a duel.
    Keep {
        won: String,
        lost: String,
    },
    /// Neither card: both below what tonight wants.
    Neither(String, String),
    /// Played from Picks: the strongest yes.
    Play(String),
    /// A mood turned on or off tonight (its id, "mood:<words>").
    Mood(String),
    Unmood(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub at: i64,
    pub session: u64,
    pub signal: Signal,
}

impl Event {
    fn encode(&self) -> Value {
        let (k, a, b) = match &self.signal {
            Signal::Keep { won, lost } => ("keep", won, Some(lost)),
            Signal::Neither(a, b) => ("neither", a, Some(b)),
            Signal::Play(a) => ("play", a, None),
            Signal::Mood(a) => ("mood", a, None),
            Signal::Unmood(a) => ("unmood", a, None),
        };
        json!({"t": self.at, "s": self.session.to_string(), "k": k, "a": a, "b": b})
    }
    fn decode(v: &Value) -> Option<Self> {
        let a = v["a"].as_str()?.to_owned();
        let b = v["b"].as_str().map(str::to_owned);
        let signal = match v["k"].as_str()? {
            "keep" => Signal::Keep { won: a, lost: b? },
            "neither" => Signal::Neither(a, b?),
            "play" => Signal::Play(a),
            "mood" => Signal::Mood(a),
            "unmood" => Signal::Unmood(a),
            _ => return None,
        };
        Some(Event {
            at: v["t"].as_i64().unwrap_or(0),
            session: v["s"].as_str()?.parse().ok()?,
            signal,
        })
    }
    fn ids(&self) -> Vec<&String> {
        match &self.signal {
            Signal::Keep { won, lost } => vec![won, lost],
            Signal::Neither(a, b) => vec![a, b],
            Signal::Play(a) | Signal::Mood(a) | Signal::Unmood(a) => vec![a],
        }
    }
}

/// Something said in Picks, as the app hands it to the taste ([`Brain::take`]).
#[derive(Clone, Debug)]
pub enum Lesson {
    /// Kept the first over the second.
    Keep(Arc<Media>, Arc<Media>),
    Neither(Arc<Media>, Arc<Media>),
    Play(Arc<Media>),
    /// A mood, by its words, on or off.
    Mood(String, bool),
}

// ---------------------------------------------------------------- the brain

/// Why a card is on screen, in words Picks can show.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    Kept(String),
    Liked(String),
    Mood(String),
    Explore,
    Fits,
}

/// What it was learned from is shared with its copies (a ranking works on one, and so does
/// whoever writes it down) until one of them learns more.
#[derive(Clone, Debug, PartialEq)]
pub struct Brain {
    items: Arc<HashMap<String, Item>>,
    events: Arc<Vec<Event>>,
    facts: Arc<Vec<Fact>>,
    /// Of each fact, in their order.
    near: Arc<Vec<Near>>,
    known: Known,
    prior: Vec<f64>,
    session: u64,
    /// The lasting taste as tonight found it.
    before: Arc<Belief>,
    long: Belief,
    tonight: Belief,
    /// The items not written down yet.
    unsaved: HashSet<String>,
}

impl Default for Brain {
    fn default() -> Self {
        Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 0)
    }
}

impl Brain {
    pub fn new(
        items: HashMap<String, Item>,
        events: Vec<Event>,
        prior: Vec<f64>,
        session: u64,
    ) -> Self {
        let prior = if prior.len() == D {
            prior
        } else {
            vec![0.0; D]
        };
        let mut b = Brain {
            items: Arc::new(items),
            events: Arc::new(events),
            facts: Default::default(),
            near: Default::default(),
            known: Known::default(),
            before: Arc::new(Belief::new(prior.clone(), PRIOR_VAR)),
            long: Belief::new(prior.clone(), PRIOR_VAR),
            tonight: Belief::new(prior.clone(), PRIOR_VAR + TONIGHT_VAR),
            prior,
            session,
            unsaved: HashSet::new(),
        };
        b.rebuild();
        b
    }

    fn x(item: &Item) -> Vec<f64> {
        let mut x = vec![0.0; D];
        if let Some(row) = &item.about {
            x[..K].copy_from_slice(&if item.mood {
                mood_placed(row)
            } else {
                placed(row, Some(&gist::space().mean))
            });
        }
        if item.mood {
            return x;
        }
        let n = (item.genres.len().max(1) as f64).sqrt();
        for g in &item.genres {
            if let Some(i) = GENRES.iter().position(|x| x == g) {
                x[G0 + i] = 1.0 / n;
            }
        }
        x[KIND0 + usize::from(item.kind != "movie")] = 0.5;
        if item.animated {
            x[ANIM] = 0.6;
        }
        if let Some(y) = item.year {
            let i = DECADES.iter().rposition(|d| y >= *d).unwrap_or(0);
            x[DEC0 + i] = 0.5;
        }
        if let Some(r) = item.rating {
            x[RATING] = ((r - 6.8) / 1.2).clamp(-2.0, 2.0) * 0.4;
        }
        x
    }
    pub fn features(&self, m: &Media) -> Arc<[f64]> {
        let key = Known::key(m);
        let known = self.known.0.lock().ok();
        if let Some(x) = known.and_then(|k| k.get(&key).cloned()) {
            return x;
        }
        let mut item = Item::of(m);
        if item.about.is_none() {
            item.about = self.items.get(&id(m)).and_then(|i| i.about.clone());
        }
        let x: Arc<[f64]> = Self::x(&item).into();
        if let Ok(mut known) = self.known.0.lock() {
            if known.len() >= Known::MOST {
                known.clear();
            }
            known.insert(key, x.clone());
        }
        x
    }
    fn x_id(&self, id: &str) -> Option<Vec<f64>> {
        self.items.get(id).map(Self::x)
    }

    /// Replay: lasting taste from the old profile, the library and earlier nights; tonight from
    /// that with room to move, then tonight's moods and votes in order.
    fn rebuild(&mut self) {
        let mut base = Belief::new(self.prior.clone(), PRIOR_VAR);
        let xs: Vec<Vec<f64>> = self.facts.iter().map(|f| Self::x(&f.item)).collect();
        let near = |f: &Fact| Near {
            title: item_title_key(&f.item),
            about: f.item.about.as_ref().map(|row| Box::new(gist::apart(row))),
        };
        self.near = Arc::new(self.facts.iter().map(near).collect());
        for (f, x) in self.facts.iter().zip(xs) {
            if f.liked > 0 {
                base.observe(&x, true, LIKED);
            }
            if f.liked < 0 {
                // The verdict on a title is the dislike alone: having finished or saved it before
                // is no yes, and as one it would cancel what the dislike says.
                base.observe(&x, false, LIKED);
                continue;
            }
            if f.finished {
                base.observe(&x, true, FINISHED);
            } else if f.watched_ms >= 600_000 {
                base.observe(&x, true, STARTED);
            }
            if f.saved {
                base.observe(&x, true, SAVED);
            }
        }
        for e in self.events.iter().filter(|e| e.session != self.session) {
            self.teach(&mut base, e, true);
        }
        self.before = Arc::new(base);
        self.replay_tonight();
    }
    /// Tonight's moods and votes, over what was known before them.
    fn replay_tonight(&mut self) {
        let mut long = (*self.before).clone();
        let mut night = long.clone();
        night.widen(TONIGHT_VAR);
        let tonight = self.events.iter().filter(|e| e.session == self.session);
        let tonight: Vec<&Event> = tonight.collect();
        for mood in active_moods(&tonight) {
            if let Some(x) = self.x_id(&mood) {
                night.observe(&x, true, MOOD_TONIGHT);
            }
        }
        for e in &tonight {
            self.teach(&mut long, e, true);
            if !matches!(e.signal, Signal::Mood(_) | Signal::Unmood(_)) {
                night.widen(DRIFT);
                self.teach(&mut night, e, false);
            }
        }
        self.long = long;
        self.tonight = night;
    }

    /// One event's lesson for lasting taste (`lasting`) or tonight. Moods are handled by replay.
    fn teach(&self, b: &mut Belief, e: &Event, lasting: bool) {
        let pick = |w: (f64, f64)| if lasting { w.0 } else { w.1 };
        match &e.signal {
            Signal::Keep { won, lost } => {
                if let (Some(a), Some(c)) = (self.x_id(won), self.x_id(lost)) {
                    let d: Vec<f64> = a.iter().zip(&c).map(|(x, y)| x - y).collect();
                    b.observe(&d, true, pick(KEEP));
                }
            }
            Signal::Neither(a, c) => {
                if !lasting {
                    for id in [a, c] {
                        if let Some(x) = self.x_id(id) {
                            b.observe(&x, false, NEITHER_TONIGHT);
                        }
                    }
                }
            }
            Signal::Play(a) => {
                if let Some(x) = self.x_id(a) {
                    b.observe(&x, true, pick(PLAY));
                }
            }
            Signal::Mood(_) | Signal::Unmood(_) => {}
        }
    }

    fn remember(&mut self, m: &Media) -> String {
        let key = id(m);
        let mut item = Item::of(m);
        if item.about.is_none() {
            item.about = self.items.get(&key).and_then(|i| i.about.clone());
        }
        self.put(&key, item);
        key
    }
    fn put(&mut self, key: &str, item: Item) {
        if self.items.get(key) != Some(&item) {
            Arc::make_mut(&mut self.items).insert(key.to_owned(), item);
            self.unsaved.insert(key.to_owned());
        }
    }

    /// Learn from a duel vote, Neither or a play, now; the event is returned for the log.
    pub fn keep(&mut self, won: &Media, lost: &Media) -> Event {
        let (w, l) = (self.remember(won), self.remember(lost));
        self.learn(Signal::Keep { won: w, lost: l })
    }
    pub fn neither(&mut self, a: &Media, b: &Media) -> Event {
        let (x, y) = (self.remember(a), self.remember(b));
        self.learn(Signal::Neither(x, y))
    }
    pub fn play(&mut self, m: &Media) -> Event {
        let x = self.remember(m);
        self.learn(Signal::Play(x))
    }
    /// Learn one [`Lesson`]; the event is returned for the log.
    pub fn take(&mut self, lesson: &Lesson) -> Event {
        match lesson {
            Lesson::Keep(won, lost) => self.keep(won, lost),
            Lesson::Neither(a, b) => self.neither(a, b),
            Lesson::Play(m) => self.play(m),
            Lesson::Mood(words, on) => self.set_mood(words, *on),
        }
    }
    /// Take over from the taste in use while this one was being made. This one read the log
    /// before the latest votes, so the other's log and night stand, and every title it knows
    /// comes along: the next save writes this one's titles over the file.
    pub fn carry_on(&mut self, old: Brain) {
        let mut changed = self.session != old.session || self.events != old.events;
        self.session = old.session;
        self.events = old.events;
        self.unsaved.extend(old.unsaved);
        if !Arc::ptr_eq(&self.items, &old.items) {
            let items = Arc::make_mut(&mut self.items);
            for (key, item) in old.items.iter() {
                match items.get_mut(key) {
                    None => {
                        items.insert(key.clone(), item.clone());
                        changed = true;
                    }
                    Some(ours) if ours.about.is_none() && item.about.is_some() => {
                        ours.about = item.about.clone();
                        changed = true;
                    }
                    _ => {}
                }
            }
        }
        if changed {
            self.rebuild();
        }
    }
    fn push_event(&mut self, e: Event) {
        let events = Arc::make_mut(&mut self.events);
        events.push(e);
        if events.len() > MAX_EVENTS {
            let excess = events.len() - MAX_EVENTS;
            events.drain(..excess);
        }
    }
    fn learn(&mut self, signal: Signal) -> Event {
        let e = Event {
            at: crate::backend::now_secs(),
            session: self.session,
            signal,
        };
        let (mut long, mut night) = (self.long.clone(), self.tonight.clone());
        self.teach(&mut long, &e, true);
        night.widen(DRIFT);
        self.teach(&mut night, &e, false);
        self.long = long;
        self.tonight = night;
        self.push_event(e.clone());
        e
    }
    /// Turn a mood on or off; tonight is replayed.
    pub fn set_mood(&mut self, words: &str, on: bool) -> Event {
        let key = mood_id(words);
        let signal = if on {
            self.put(&key, Item::mood(words));
            Signal::Mood(key)
        } else {
            Signal::Unmood(key)
        };
        let e = Event {
            at: crate::backend::now_secs(),
            session: self.session,
            signal,
        };
        self.push_event(e.clone());
        self.replay_tonight();
        e
    }
    /// Turn every active mood off, with a single replay.
    pub fn clear_moods(&mut self) -> Vec<Event> {
        let on = self.moods();
        if on.is_empty() {
            return Vec::new();
        }
        let at = crate::backend::now_secs();
        let mut out = Vec::with_capacity(on.len());
        for words in on {
            let e = Event {
                at,
                session: self.session,
                signal: Signal::Unmood(mood_id(&words)),
            };
            self.push_event(e.clone());
            out.push(e);
        }
        self.replay_tonight();
        out
    }
    /// Whether tonight's taste leans to this mood: it is on, and its words say something to the
    /// model.
    pub fn has_mood(&self, words: &str) -> bool {
        let tonight: Vec<&Event> = self
            .events
            .iter()
            .filter(|e| e.session == self.session)
            .collect();
        let key = mood_id(words);
        let read = |key: &String| self.items.get(key).is_some_and(|i| i.about.is_some());
        active_moods(&tonight).contains(&key) && read(&key)
    }
    /// Moods on tonight, as their words.
    pub fn moods(&self) -> Vec<String> {
        let tonight: Vec<&Event> = self
            .events
            .iter()
            .filter(|e| e.session == self.session)
            .collect();
        active_moods(&tonight)
            .into_iter()
            .map(|k| {
                self.items
                    .get(&k)
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| k.trim_start_matches("mood:").to_owned())
            })
            .collect()
    }

    pub fn set_facts(&mut self, mut facts: Vec<Fact>) {
        for f in facts.iter_mut().filter(|f| f.item.about.is_none()) {
            f.item.about = self.items.get(&f.id).and_then(|i| i.about.clone());
        }
        if facts != *self.facts {
            self.facts = Arc::new(facts);
            self.rebuild();
        }
    }
    pub fn set_session(&mut self, session: u64) {
        if session != self.session {
            self.session = session;
            self.rebuild();
        }
    }
    /// What titles are about that were remembered without it (by a version with another model, or
    /// from a catalog that told nothing of them), now that one is here that tells.
    pub fn refresh_items<'a>(&mut self, pool: impl IntoIterator<Item = &'a Media>) {
        let mut changed = false;
        for m in pool {
            let key = id(m);
            let Some(item) = self.items.get(&key).filter(|i| i.about.is_none()) else {
                continue;
            };
            if let Some(row) = gist::of(m) {
                let item = Item {
                    about: Some(row),
                    ..item.clone()
                };
                self.put(&key, item);
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
    }
    pub fn votes_tonight(&self) -> usize {
        self.events
            .iter()
            .filter(|e| e.session == self.session && matches!(e.signal, Signal::Keep { .. }))
            .count()
    }

    // ------------------------------------------------------------ reading the model

    /// Average features of a list: the "typical title" a match is measured against.
    pub fn reference(&self, pool: &[Arc<Media>]) -> Vec<f64> {
        let mut r = vec![0.0; D];
        let take = &pool[..pool.len().min(120)];
        for m in take {
            for (a, b) in r.iter_mut().zip(self.features(m).iter()) {
                *a += b;
            }
        }
        if !take.is_empty() {
            for a in &mut r {
                *a /= take.len() as f64;
            }
        }
        r
    }
    /// How likely tonight you'd rather watch this than a typical title in the pool (0–1).
    pub fn match_of(&self, m: &Media, reference: &[f64]) -> f64 {
        let x: Vec<f64> = self
            .features(m)
            .iter()
            .zip(reference)
            .map(|(a, b)| a - b)
            .collect();
        prob(self.tonight.mean(&x), self.tonight.var(&x))
    }
    pub fn score(&self, m: &Media) -> f64 {
        self.tonight.mean(&self.features(m))
    }
    pub fn lasting(&self, m: &Media) -> f64 {
        self.long.mean(&self.features(m))
    }
    /// How much tonight's uncertainty has shrunk over the pool, 0 (nothing known) to 1.
    pub fn learning(&self, pool: &[Arc<Media>], reference: &[f64]) -> f64 {
        let (mut now, mut before) = (0.0, 0.0);
        for m in pool.iter().take(60) {
            let x: Vec<f64> = self
                .features(m)
                .iter()
                .zip(reference)
                .map(|(a, b)| a - b)
                .collect();
            now += self.tonight.var(&x);
            before += dot(&x, &x) * (PRIOR_VAR + TONIGHT_VAR);
        }
        if before <= 1e-9 {
            0.0
        } else {
            (1.0 - now / before).clamp(0.0, 1.0)
        }
    }
    /// Titles in order of tonight's taste.
    pub fn ranked(&self, titles: &[Arc<Media>]) -> Vec<Arc<Media>> {
        let mut scored: Vec<(f64, &Arc<Media>)> =
            titles.iter().map(|m| (self.score(m), m)).collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().map(|(_, m)| m.clone()).collect()
    }

    /// Which moods tonight leans to, strongest first (only once the votes say something).
    pub fn leaning(&self) -> Vec<(String, f64)> {
        let taste = about(&self.tonight.mu);
        if norm(taste) < 0.15 {
            return Vec::new();
        }
        let mut out: Vec<(String, f64)> = moods_placed()
            .iter()
            .map(|(l, a)| ((*l).to_owned(), cosine(taste, a)))
            .filter(|(_, c)| *c > LEANS)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(3);
        out
    }
    /// The moods a title itself carries, strongest first.
    pub fn feels(&self, m: &Media) -> Vec<String> {
        let x = self.features(m);
        let mut out: Vec<(&str, f64)> = moods_placed()
            .iter()
            .map(|(l, a)| (*l, cosine(about(&x), a)))
            .filter(|(_, c)| *c > FEELS)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.into_iter().take(2).map(|(l, _)| l.to_owned()).collect()
    }
    /// The reason to show beside a card: the nearest title you kept or liked, tonight's mood,
    /// exploration, or a plain fit.
    pub fn why(&self, m: &Media, kept: &[Arc<Media>]) -> Option<Why> {
        let x = self.features(m);
        if let Some(row) = self.row(m) {
            let (me, my_id) = (rules::title_key(m), id(m));
            let best_kept = kept
                .iter()
                .filter(|k| rules::title_key(k) != me && id(k) != my_id)
                .filter_map(|k| Some((near(&row, &self.row(k)?), k)))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, k)) = best_kept.filter(|(near, _)| *near > CLOSE) {
                return Some(Why::Kept(k.title().into_owned()));
            }
            if let Some(f) = self.closest(&row, &my_id, &me, |f| f.liked > 0) {
                return Some(Why::Liked(f.title.clone()));
            }
            if let Some((mood, _)) = self.leaning().first() {
                if self.feels(m).contains(mood) {
                    return Some(Why::Mood(mood.clone()));
                }
            }
        }
        let v = self.tonight.var(&x);
        let before = dot(&x, &x) * (PRIOR_VAR + TONIGHT_VAR);
        if before > 1e-9 && v / before > UNKNOWN && self.votes_tonight() > 0 {
            return Some(Why::Explore);
        }
        (self.score(m) > 0.3).then_some(Why::Fits)
    }
    /// What a title is about, as it differs from the others.
    fn row(&self, m: &Media) -> Option<Row> {
        let kept = || self.items.get(&id(m))?.about.clone();
        Some(gist::apart(&*gist::of(m).or_else(kept)?))
    }
    /// Of the facts `of` lets through, the one closest to `row`, if any is close. Never the title
    /// itself (`id`, `title`: its name and year), however its source named it.
    fn closest(
        &self,
        row: &Row,
        id: &str,
        title: &str,
        of: impl Fn(&Fact) -> bool,
    ) -> Option<&Fact> {
        self.facts
            .iter()
            .zip(self.near.iter())
            .filter(|(f, near)| of(f) && f.id != id && near.title != title)
            .filter_map(|(f, other)| Some((near(row, &**other.about.as_ref()?), f)))
            .filter(|(near, _)| *near > CLOSE)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, f)| f)
    }
    /// A reason for Home from lasting taste: the liked or finished title it is closest to.
    pub fn home_reason(&self, m: &Media) -> Option<String> {
        let (me, my_id) = (rules::title_key(m), id(m));
        let f = self.closest(&self.row(m)?, &my_id, &me, |f| f.liked > 0 || f.finished)?;
        Some(if f.liked > 0 {
            tr!("Close to {}, which you liked", f.title)
        } else {
            tr!("Close to {}, which you watched", f.title)
        })
    }
}

fn mood_id(words: &str) -> String {
    format!("mood:{}", words.trim().to_lowercase())
}

/// Moods still on at the end of these events, in the order they were turned on.
fn active_moods(events: &[&Event]) -> Vec<String> {
    let mut on: Vec<String> = Vec::new();
    for e in events {
        match &e.signal {
            Signal::Mood(k) => {
                if !on.contains(k) {
                    on.push(k.clone());
                }
            }
            Signal::Unmood(k) => on.retain(|x| x != k),
            _ => {}
        }
    }
    on
}

// ---------------------------------------------------------------- storage

const ITEMS_FILE: &str = "picks-brain-items.json";
const EVENTS_FILE: &str = "picks-brain-events.jsonl";
/// The profile of the earlier duel model: its genre, type and decade weights seed lasting taste.
const OLD_TASTE_FILE: &str = "picks-taste.json";
/// Everything "Start over" removes.
const RESET_FILES: [&str; 4] = [ITEMS_FILE, EVENTS_FILE, OLD_TASTE_FILE, "picks-duel.json"];
fn remove_learned(dir: &Path) {
    for f in RESET_FILES {
        let _ = std::fs::remove_file(dir.join(f));
    }
}
const MAX_EVENTS: usize = 3000;
const MAX_ITEMS: usize = 4000;

fn load_items(dir: &Path) -> HashMap<String, Item> {
    let v: Value = std::fs::read_to_string(dir.join(ITEMS_FILE))
        .ok()
        .and_then(|t| json::from_str(&t).ok())
        .unwrap_or_default();
    let items = v["items"].as_object().into_iter().flatten();
    items
        .filter_map(|(id, i)| Some((id.clone(), Item::decode(id, i)?)))
        .collect()
}

fn items_value(items: &HashMap<String, Item>, events: &[Event], facts: &[Fact]) -> Value {
    // Past the cap, keep what the log and the library still use.
    let keep: Option<HashSet<&String>> = (items.len() > MAX_ITEMS).then(|| {
        events
            .iter()
            .flat_map(Event::ids)
            .chain(facts.iter().map(|f| &f.id))
            .collect()
    });
    let map: json::Map<String, Value> = items
        .iter()
        .filter(|(k, _)| keep.as_ref().is_none_or(|s| s.contains(k)))
        .map(|(k, i)| (k.clone(), i.encode(k)))
        .collect();
    json!({"version": 1, "items": map})
}

/// An event as a line of the log: with it goes what the titles it names are, where the store does
/// not hold them yet, so that a vote costs a line and not the whole store. (A version that does
/// not read them passes over the vote.)
fn log_line(event: &Event, titles: &[(String, Item)]) -> String {
    let mut line = event.encode();
    if !titles.is_empty() {
        let titles = titles
            .iter()
            .map(|(id, item)| (id.clone(), item.encode(id)));
        line["i"] = Value::Object(titles.collect());
    }
    line.to_string()
}
/// The log's events, the latest `MAX_EVENTS` of them, and the titles that stand in it.
fn load_log(dir: &Path) -> (Vec<Event>, Vec<(String, Item)>) {
    let text = std::fs::read_to_string(dir.join(EVENTS_FILE)).unwrap_or_default();
    let (mut events, mut titles) = (Vec::new(), Vec::new());
    for line in text.lines() {
        let Ok(v) = json::from_str::<Value>(line) else {
            continue;
        };
        let told = v["i"].as_object().into_iter().flatten();
        titles.extend(told.filter_map(|(id, item)| Some((id.clone(), Item::decode(id, item)?))));
        events.extend(Event::decode(&v));
    }
    let excess = events.len().saturating_sub(MAX_EVENTS);
    events.drain(..excess);
    (events, titles)
}
/// The store and the log without what each has too much of: the titles that stand in the log go
/// over to the store, and events of long ago go. Only before anything writes to them.
fn compact(dir: &Path) {
    /// So many titles may stand in the log.
    const MOST: usize = 150;
    let lines = std::fs::read_to_string(dir.join(EVENTS_FILE)).map_or(0, |t| t.lines().count());
    let (events, titles) = load_log(dir);
    if titles.len() < MOST && lines <= MAX_EVENTS * 2 {
        return;
    }
    let mut items = load_items(dir);
    items.extend(titles);
    // (Past the cap what stays is for a save that knows the library: see `items_value`.)
    let store = items_value(&items, &[], &[]).to_string();
    let kept = items.len() <= MAX_ITEMS
        && crate::backend::write_private_file(&dir.join(ITEMS_FILE), store.as_bytes()).is_ok();
    if kept {
        let log: String = events.iter().map(|e| log_line(e, &[]) + "\n").collect();
        let _ = crate::backend::write_private_file(&dir.join(EVENTS_FILE), log.as_bytes());
    }
}

/// Appends these lines to the log. Says how many of them stand in it: after one that did not go
/// in whole, none does.
fn append_lines<'a>(dir: &Path, lines: impl Iterator<Item = &'a String>) -> usize {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut options = std::fs::OpenOptions::new();
    let log = options.create(true).read(true).append(true);
    let Ok(mut log) = log.open(dir.join(EVENTS_FILE)) else {
        return 0;
    };
    // A line cut short by a full disk must not take the next one with it.
    let mut last = *b"\n";
    let _ = log
        .seek(SeekFrom::End(-1))
        .and_then(|_| log.read(&mut last));
    let mut cut = last != *b"\n";
    let mut done = 0;
    for line in lines {
        let start = if std::mem::take(&mut cut) { "\n" } else { "" };
        if log
            .write_all(format!("{start}{line}\n").as_bytes())
            .is_err()
        {
            break;
        }
        done += 1;
    }
    done
}

fn load_prior(dir: &Path) -> Vec<f64> {
    let mut prior = vec![0.0; D];
    let Some(v) = std::fs::read_to_string(dir.join(OLD_TASTE_FILE))
        .ok()
        .and_then(|t| json::from_str::<Value>(&t).ok())
    else {
        return prior;
    };
    let weight = |w: f64| (w / 4.0).clamp(-1.0, 1.0);
    for (g, w) in v["genres"].as_object().into_iter().flatten() {
        let name = rules::canonical_genre(g);
        if let (Some(i), Some(w)) = (
            GENRES.iter().position(|x| x.eq_ignore_ascii_case(&name)),
            w.as_f64(),
        ) {
            prior[G0 + i] = weight(w);
        }
    }
    for (k, w) in v["kinds"].as_object().into_iter().flatten() {
        if let Some(w) = w.as_f64() {
            prior[KIND0 + usize::from(k != "movie")] += weight(w);
        }
    }
    for (d, w) in v["decades"].as_object().into_iter().flatten() {
        if let (Some(y), Some(w)) = (d.trim_end_matches('s').parse::<i32>().ok(), w.as_f64()) {
            prior[DEC0 + DECADES.iter().rposition(|x| y >= *x).unwrap_or(0)] = weight(w);
        }
    }
    prior
}

/// Everything the brain needs, from a folder (the app's data folder, or a test's own).
pub fn load_from(dir: &Path, session: u64) -> Brain {
    let (events, told) = load_log(dir);
    let mut items = load_items(dir);
    items.extend(told);
    Brain::new(items, events, load_prior(dir), session)
}

fn dir() -> PathBuf {
    crate::backend::backend_data_dir()
}

/// The brain last read from disk, and its files' sizes and times then: reading thousands of titles
/// again is only needed once the files changed.
type FilesPrint = Vec<Option<(u64, std::time::SystemTime)>>;
static LOADED: Mutex<Option<(FilesPrint, Brain)>> = Mutex::new(None);

fn files_print(dir: &Path) -> FilesPrint {
    [ITEMS_FILE, EVENTS_FILE, OLD_TASTE_FILE]
        .iter()
        .map(|f| {
            std::fs::metadata(dir.join(f))
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)))
        })
        .collect()
}

pub fn load(session: u64) -> Brain {
    let dir = dir();
    let print = files_print(&dir);
    let loaded = LOADED.lock().ok().and_then(|l| l.clone());
    if loaded.is_none() {
        // (Nothing has written yet: whoever writes has loaded first.)
        compact(&dir);
    }
    let cached = loaded.filter(|(p, _)| *p == print).map(|(_, b)| b);
    let Some(mut b) = cached else {
        let print = files_print(&dir);
        let b = load_from(&dir, session);
        if let Ok(mut l) = LOADED.lock() {
            *l = Some((print, b.clone()));
        }
        return b;
    };
    // (The night may differ.)
    b.set_session(session);
    b
}

/// The title store waiting to be written, shared with the taste it is of; past the cap the log and
/// the library's facts decide which titles are kept.
type PendingItems = (Arc<HashMap<String, Item>>, Arc<Vec<Event>>, Arc<Vec<Fact>>);
enum PersistMsg {
    Write {
        gen: u64,
        dir: PathBuf,
        line: Option<String>,
        items: Option<PendingItems>,
    },
    Reset {
        dir: PathBuf,
        done: mpsc::SyncSender<()>,
    },
}
static RESET_GEN: AtomicU64 = AtomicU64::new(0);
static WRITER: OnceLock<mpsc::Sender<PersistMsg>> = OnceLock::new();

/// What the writer has not put on disk yet: the title store, and the log's next lines.
/// Neither is let go before it is written, so a failed write is retried, not forgotten.
#[derive(Default)]
struct Pending {
    items: Option<(u64, PathBuf, PendingItems)>,
    held: Vec<(u64, PathBuf, String)>,
}

impl Pending {
    fn accept(
        &mut self,
        gen: u64,
        dir: PathBuf,
        line: Option<String>,
        items: Option<PendingItems>,
    ) {
        if gen < RESET_GEN.load(Ordering::Acquire) {
            return;
        }
        if let Some(i) = items {
            self.items = Some((gen, dir.clone(), i));
        }
        if let Some(line) = line {
            self.held.push((gen, dir, line));
            if self.held.len() > MAX_EVENTS {
                self.held.remove(0);
            }
        }
    }
    fn waiting(&self) -> bool {
        self.items.is_some() || !self.held.is_empty()
    }
    fn reset(&mut self) {
        self.items = None;
        self.held.clear();
    }
    /// Write the title store. It stays pending when the write fails.
    fn flush_items(&mut self) -> bool {
        let Some((gen, dir, (items, events, facts))) = &self.items else {
            return true;
        };
        if *gen < RESET_GEN.load(Ordering::Acquire) {
            self.items = None;
            return true;
        }
        let written = crate::backend::write_private_file(
            &dir.join(ITEMS_FILE),
            items_value(items, events, facts).to_string().as_bytes(),
        )
        .is_ok();
        if written {
            self.items = None;
        }
        written
    }
    /// The log's lines, from the first; those that cannot be written wait for the next attempt.
    fn flush_lines(&mut self) -> bool {
        let now = RESET_GEN.load(Ordering::Acquire);
        self.held.retain(|(gen, ..)| *gen >= now);
        let Some((_, dir, _)) = self.held.first() else {
            return true;
        };
        let done = append_lines(dir, self.held.iter().map(|(.., line)| line));
        self.held.drain(..done);
        self.held.is_empty()
    }
    /// The titles first: an event whose titles are nowhere would be passed over when the log is
    /// read. (Those that are new with it stand in its own line.)
    fn flush(&mut self) -> bool {
        let items = self.flush_items();
        self.flush_lines() && items
    }
}

fn writer() -> &'static mpsc::Sender<PersistMsg> {
    WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<PersistMsg>();
        std::thread::spawn(move || {
            let mut pending = Pending::default();
            loop {
                let msg = if pending.waiting() {
                    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                        Ok(m) => m,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            pending.flush();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(m) => m,
                        Err(_) => break,
                    }
                };
                match msg {
                    PersistMsg::Reset { dir, done } => {
                        pending.reset();
                        remove_learned(&dir);
                        let _ = done.send(());
                    }
                    PersistMsg::Write {
                        gen,
                        dir,
                        line,
                        items,
                    } => {
                        pending.accept(gen, dir, line, items);
                        // Coalesce any already-queued writes so a burst of votes writes items once
                        // before appending every queued event in order.
                        let mut reset_after: Option<(PathBuf, mpsc::SyncSender<()>)> = None;
                        while let Ok(next) = rx.try_recv() {
                            match next {
                                PersistMsg::Reset { dir, done } => {
                                    pending.reset();
                                    reset_after = Some((dir, done));
                                    break;
                                }
                                PersistMsg::Write {
                                    gen,
                                    dir,
                                    line,
                                    items,
                                } => pending.accept(gen, dir, line, items),
                            }
                        }
                        if let Some((rdir, done)) = reset_after {
                            remove_learned(&rdir);
                            let _ = done.send(());
                            continue;
                        }
                        // Items alone wait for the timeout above (one write per burst); events go now.
                        if !pending.held.is_empty() {
                            pending.flush();
                        }
                    }
                }
            }
        });
        tx
    })
}

/// Queue an event for the single ordered background writer so the UI voting thread never blocks
/// on disk I/O. The titles it names that the store lacks go in its line; when a ranking brought
/// others (what was liked or finished since), the store is written too.
pub fn persist(brain: &mut Brain, event: &Event) {
    let gen = RESET_GEN.load(Ordering::Acquire);
    let (line, items) = brain.write_of(event);
    let _ = writer().send(PersistMsg::Write {
        gen,
        dir: dir(),
        line: Some(line),
        items,
    });
}
impl Brain {
    fn write_of(&mut self, event: &Event) -> (String, Option<PendingItems>) {
        let ids = event.ids().into_iter();
        let new: Vec<(String, Item)> = ids
            .filter(|id| self.unsaved.remove(*id))
            .filter_map(|id| Some((id.clone(), self.items.get(id)?.clone())))
            .collect();
        let rest = !std::mem::take(&mut self.unsaved).is_empty();
        let all = || (self.items.clone(), self.events.clone(), self.facts.clone());
        (log_line(event, &new), rest.then(all))
    }
}

/// Forget everything Picks learned: the log, the titles and the earlier profile.
pub fn reset() {
    let dir = dir();
    RESET_GEN.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut l) = LOADED.lock() {
        l.take();
    }
    if let Some(tx) = WRITER.get() {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        if tx
            .send(PersistMsg::Reset {
                dir: dir.clone(),
                done: done_tx,
            })
            .is_ok()
        {
            let _ = done_rx.recv();
            return;
        }
    }
    remove_learned(&dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a valid covariance has one.
    fn cholesky(a: &[f64]) -> Option<Vec<f64>> {
        let mut l = vec![0.0; D * D];
        for i in 0..D {
            for j in 0..=i {
                let s: f64 = (0..j).map(|k| l[i * D + k] * l[j * D + k]).sum();
                if i == j {
                    let d = a[i * D + i] + 1e-9 - s;
                    if d <= 0.0 || !d.is_finite() {
                        return None;
                    }
                    l[i * D + i] = d.sqrt();
                } else {
                    l[i * D + j] = (a[i * D + j] - s) / l[j * D + j];
                }
            }
        }
        Some(l)
    }

    fn media(name: &str, kind: &str, year: &str, genres: &[&str]) -> Media {
        Media::from_json(&json!({"id": format!("brain-test:{name}"), "type": kind, "name": name, "releaseInfo": year, "genres": genres,
            "description": format!("An isolated brain test synopsis with enough detail for {name}.")}), "fixture").unwrap()
    }
    /// Seven, Zodiac, The Silence of the Lambs, Prisoners, Gone Girl, The Bone Collector.
    const MURDERS: [&str; 6] = [
        "tt0114369",
        "tt0443706",
        "tt0102926",
        "tt1392214",
        "tt2267998",
        "tt0145681",
    ];
    /// Notting Hill, When Harry Met Sally, You've Got Mail, Sleepless in Seattle, Bridget Jones's
    /// Diary, Love Actually.
    const LOVES: [&str; 6] = [
        "tt0125439",
        "tt0098635",
        "tt0128853",
        "tt0108160",
        "tt0243155",
        "tt0314331",
    ];
    /// A title of the index, like every other one here but for what it is about.
    fn film(imdb: &str) -> Media {
        let alike = json!({"id": imdb, "type": "movie", "name": format!("Film {imdb}"),
            "releaseInfo": "2000", "genres": ["Drama"]});
        let m = Media::from_json(&alike, "fixture").unwrap();
        assert!(gist::of(&m).is_some(), "{imdb} is in the index");
        m
    }

    #[test]
    fn titles_stand_near_those_that_are_about_the_same() {
        let place = |imdb: &str| Brain::x(&Item::of(&film(imdb)));
        let near = |a: &str, b: &str| cosine(about(&place(a)), about(&place(b)));
        let to_all = |a: &str, of: [&str; 6]| {
            let others = of.iter().filter(|b| **b != a);
            others.map(|b| near(a, b)).sum::<f64>() / 5.
        };
        for (murder, love) in MURDERS.iter().zip(LOVES) {
            assert!(to_all(murder, MURDERS) > to_all(murder, LOVES) + 0.1);
            assert!(to_all(love, LOVES) > to_all(love, MURDERS) + 0.1);
        }
        // Nothing is said of what nothing is known of.
        let blank = media("blank", "movie", "2000", &["Drama"]);
        let blank = Media {
            description: String::new(),
            ..blank
        };
        assert!(about(&Brain::x(&Item::of(&blank))).iter().all(|x| *x == 0.));
    }

    #[test]
    fn belief_learns_a_preference_and_grows_surer() {
        let mut b = Belief::new(vec![0.0; D], PRIOR_VAR);
        let mut x = vec![0.0; D];
        x[3] = 1.0;
        let before = b.var(&x);
        for _ in 0..20 {
            b.observe(&x, true, 1.0);
        }
        assert!(b.mean(&x) > 1.0 && b.var(&x) < before / 3.0);
        assert!(b.mu.iter().chain(&b.cov).all(|v| v.is_finite()));
        // Thousands of identical votes stay bounded.
        for _ in 0..5000 {
            b.observe(&x, true, 1.0);
        }
        assert!(b.mean(&x).is_finite() && b.mean(&x) < 40.0);
        assert!(cholesky(&b.cov).is_some());
    }

    #[test]
    fn duels_steer_tonight_toward_what_is_kept() {
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 7);
        for (dark, light) in MURDERS.iter().zip(LOVES).skip(1) {
            brain.keep(&film(dark), &film(light));
        }
        let (fresh_dark, fresh_light) = (film(MURDERS[0]), film(LOVES[0]));
        assert!(brain.score(&fresh_dark) > brain.score(&fresh_light));
        let pool = [&fresh_dark, &fresh_light].map(|m| Arc::new(m.clone()));
        let reference = brain.reference(&pool);
        assert!(brain.match_of(&fresh_dark, &reference) > 0.6);
        assert!(brain.learning(&pool, &reference) > 0.05);
        // Duels count lightly for lasting taste, fully for tonight.
        assert!(
            brain.score(&fresh_dark) - brain.score(&fresh_light)
                > brain.lasting(&fresh_dark) - brain.lasting(&fresh_light)
        );
    }

    #[test]
    fn a_vote_counts_in_full_once_somebody_tells_what_its_titles_are_about() {
        let told = |name: &str, story: &str| {
            let mut m = media(name, "movie", "2000", &["Drama"]);
            m.description = story.to_owned();
            m
        };
        let mut brain = Brain::default();
        brain.keep(&told("late a", ""), &told("late b", ""));
        let (dark, light) = (film(MURDERS[0]), film(LOVES[0]));
        assert!((brain.score(&dark) - brain.score(&light)).abs() < 1e-9);
        brain.refresh_items(&[
            told(
                "late a",
                "Two detectives hunt a serial killer who murders by a plan.",
            ),
            told(
                "late b",
                "A bookseller and an actress fall in love and are happy.",
            ),
        ]);
        assert!(brain.score(&dark) > brain.score(&light) + 0.1);
    }

    #[test]
    fn replay_rebuilds_the_same_taste_and_a_new_night_starts_fresh() {
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 1);
        let (a, b) = (film(MURDERS[0]), film(LOVES[0]));
        for _ in 0..4 {
            brain.keep(&a, &b);
        }
        brain.play(&a);
        let (items, events) = ((*brain.items).clone(), (*brain.events).clone());
        let replayed = Brain::new(items, events, vec![0.0; D], 1);
        assert!((replayed.score(&a) - brain.score(&a)).abs() < 1e-6);
        let mut next = replayed.clone();
        next.set_session(2);
        assert!(
            next.score(&a) - next.score(&b) < brain.score(&a) - brain.score(&b),
            "a new night keeps lasting taste, not tonight's"
        );
        assert!(next.lasting(&a) > next.lasting(&b));
        assert_eq!(next.votes_tonight(), 0);
    }

    /// Regression: every launch was night 0, so the moods and votes of any earlier day came
    /// back as tonight's.
    #[test]
    fn a_later_launch_is_another_night_and_forgets_nothing_lasting() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        let (kept, lost, near) = (film(MURDERS[0]), film(LOVES[0]), film(MURDERS[1]));
        // What an installed version left behind, all of it under night 0.
        let mut before = load_from(dir, 0);
        let events = [
            before.keep(&kept, &lost),
            before.neither(&near, &lost),
            before.set_mood("Scary", true),
        ];
        assert_eq!((before.moods().len(), before.votes_tonight()), (1, 1));
        append_lines(
            dir,
            events
                .iter()
                .map(|e| log_line(e, &[]))
                .collect::<Vec<_>>()
                .iter(),
        );
        std::fs::write(
            dir.join(ITEMS_FILE),
            items_value(&before.items, &before.events, &[]).to_string(),
        )
        .unwrap();
        let after = load_from(dir, new_night());
        assert_eq!(*after.events, events, "the log is kept whole");
        assert!(after.moods().is_empty());
        assert_eq!(after.votes_tonight(), 0);
        for m in [&kept, &lost, &near] {
            assert!((after.lasting(m) - before.lasting(m)).abs() < 1e-3);
            // Tonight starts from the lasting taste, without the mood and the Neither.
            assert!((after.score(m) - after.lasting(m)).abs() < 1e-9);
        }
        assert!(after.score(&kept) > after.score(&lost));
        assert_ne!(new_night(), new_night());
    }

    #[test]
    fn events_and_items_round_trip_in_an_isolated_store() {
        let dir = std::env::temp_dir().join(format!(
            "veylo-brain-{}-{}",
            std::process::id(),
            crate::backend::rand_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 42);
        let (a, b) = (
            media("store a", "movie", "1994", &["Crime"]),
            media("store b", "series", "2019", &["Comedy"]),
        );
        let events = [brain.keep(&a, &b), brain.neither(&a, &b), brain.play(&a)];
        let lines: Vec<String> = events.iter().map(|e| log_line(e, &[])).collect();
        assert_eq!(append_lines(&dir, lines.iter()), 3);
        std::fs::write(
            dir.join(ITEMS_FILE),
            items_value(&brain.items, &brain.events, &[]).to_string(),
        )
        .unwrap();
        let loaded = Brain::new(load_items(&dir), load_log(&dir).0, load_prior(&dir), 42);
        assert_eq!(loaded.events, brain.events);
        assert!((loaded.score(&a) - brain.score(&a)).abs() < 1e-3);
        // Nothing that names a provider is stored.
        let text = std::fs::read_to_string(dir.join(ITEMS_FILE)).unwrap()
            + &std::fs::read_to_string(dir.join(EVENTS_FILE)).unwrap();
        assert!(!text.contains("fixture") && !text.contains("http"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_old_profile_seeds_lasting_taste() {
        let dir = std::env::temp_dir().join(format!(
            "veylo-brain-old-{}-{}",
            std::process::id(),
            crate::backend::rand_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OLD_TASTE_FILE), json!({"genres": {"horror": 3.0, "comedy": -2.0}, "kinds": {"movie": 1.0}, "decades": {"1980s": 2.0}}).to_string()).unwrap();
        let brain = Brain::new(HashMap::new(), Vec::new(), load_prior(&dir), 1);
        assert!(
            brain.lasting(&media("old horror", "movie", "1984", &["Horror"]))
                > brain.lasting(&media("old comedy", "movie", "1984", &["Comedy"]))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn library_likes_and_dislikes_shape_lasting_taste() {
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 1);
        let mut a = Fact::of(&film(MURDERS[0]));
        a.liked = 1;
        let mut b = Fact::of(&film(LOVES[0]));
        b.liked = -1;
        brain.set_facts(vec![a, b]);
        let (near_liked, near_disliked) = (film(MURDERS[1]), film(LOVES[1]));
        assert!(brain.lasting(&near_liked) > brain.lasting(&near_disliked));
        assert!(
            brain.score(&near_liked) > brain.score(&near_disliked),
            "tonight starts from lasting taste"
        );
    }

    #[test]
    fn a_dislike_counts_in_full_for_a_title_that_was_finished_or_saved() {
        let near = film(MURDERS[1]);
        let taught = |finished: bool, saved: bool, watched_ms: i64| {
            let mut f = Fact::of(&film(MURDERS[0]));
            (f.liked, f.finished, f.saved, f.watched_ms) = (-1, finished, saved, watched_ms);
            let mut brain = Brain::default();
            brain.set_facts(vec![f]);
            brain.lasting(&near)
        };
        let alone = taught(false, false, 0);
        assert!(alone < -0.5, "{alone}");
        assert_eq!(taught(true, true, 0), alone);
        assert_eq!(taught(false, true, 900_000), alone);
    }

    #[test]
    fn moods_steer_tonight_and_can_be_turned_off() {
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 3);
        let (dark, love) = (film(MURDERS[0]), film(LOVES[0]));
        let lead = |brain: &Brain| brain.score(&dark) - brain.score(&love);
        assert_eq!(lead(&brain), 0.);
        for words in ["Dark", "un assassino che uccide senza pietà"] {
            brain.set_mood(words, true);
            assert_eq!(brain.moods(), [words]);
            assert!(brain.has_mood(words) && lead(&brain) > 0.2, "{words}");
            brain.set_mood(words, false);
            assert!(brain.moods().is_empty() && lead(&brain).abs() < 1e-6);
        }
        brain.set_mood("Romantic", true);
        assert!(lead(&brain) < -0.2);
        let leaning = brain.leaning();
        assert_eq!(leaning.first().map(|l| l.0.as_str()), Some("Romantic"));
        assert!(brain.feels(&love).contains(&"Romantic".to_owned()));
        // It is what tonight is about: a film much like one that was saved comes after it.
        let mut saved = Fact::of(&dark);
        saved.saved = true;
        brain.set_facts(vec![saved]);
        assert!(brain.score(&film(MURDERS[5])) < brain.score(&film(LOVES[1])));
        // Words that say nothing move nothing, and are not said to be followed.
        brain.set_facts(Vec::new());
        brain.set_mood("Romantic", false);
        brain.set_mood("Xyzzyq", true);
        assert!(!brain.has_mood("Xyzzyq") && lead(&brain).abs() < 1e-6);
    }

    /// What versions until 0.26 wrote down: every title and mood with what their model said of it,
    /// which means nothing to ours. The votes are about the same films as before.
    #[test]
    fn votes_of_a_version_with_another_model_keep_counting() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        let other = "gAD/".repeat(256);
        let title = |name: &str| json!({"n": name, "k": "movie", "y": 2000, "g": ["Drama"], "a": false, "r": null, "e": other, "m": false});
        let mood = json!({"n": "Dark", "k": "mood", "y": null, "g": [], "a": false, "r": null, "e": other, "m": true});
        let items = json!({"version": 1, "space": "bge-small-en-v1.5-v1", "items": {
            MURDERS[0]: title("Seven"), LOVES[0]: title("Notting Hill"),
            "t:unlisted|2000": title("Unlisted"), "mood:dark": mood}});
        std::fs::write(dir.join(ITEMS_FILE), items.to_string()).unwrap();
        let log = [
            json!({"t": 1, "s": "5", "k": "keep", "a": MURDERS[0], "b": LOVES[0]}),
            json!({"t": 2, "s": "5", "k": "play", "a": MURDERS[2], "b": null,
                "i": {MURDERS[2]: title("The Silence of the Lambs")}}),
            json!({"t": 3, "s": "5", "k": "mood", "a": "mood:dark", "b": null}),
        ];
        let log: String = log.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.join(EVENTS_FILE), log).unwrap();
        let brain = load_from(dir, 5);
        assert!(brain.has_mood("dark"));
        assert!(brain.items["t:unlisted|2000"].about.is_none());
        assert!(brain.score(&film(MURDERS[1])) > brain.score(&film(LOVES[1])) + 0.5);
        let after = load_from(dir, 6);
        assert!(after.lasting(&film(MURDERS[1])) > after.lasting(&film(LOVES[1])) + 0.2);
    }

    /// What the model tells by itself is not written down with every vote; what it read in the
    /// text of a catalog is.
    #[test]
    fn only_what_a_catalog_told_is_kept() {
        let known = Item::of(&film(MURDERS[0]));
        let written = known.encode(MURDERS[0]);
        assert!(written["e"].is_null());
        assert_eq!(Item::decode(MURDERS[0], &written), Some(known));
        let read = Item::of(&media("read", "movie", "2000", &["Drama"]));
        let mut written = read.encode("t:read|2000");
        let back = Item::decode("t:read|2000", &written).unwrap();
        let (a, b) = (read.about.unwrap(), back.about.unwrap());
        assert!(near(&a[..], &b[..]) > 0.9999);
        // Another model's numbers are none of ours.
        written["s"] = json!(gist::version() ^ 1);
        assert_eq!(Item::decode("t:read|2000", &written).unwrap().about, None);
    }

    #[test]
    fn reasons_name_the_nearest_kept_title() {
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 1);
        let kept = Arc::new(film(MURDERS[0]));
        let (near, far) = (film(MURDERS[1]), film(LOVES[0]));
        brain.keep(&kept, &far);
        let kept = [kept];
        let why = Some(Why::Kept(kept[0].name.clone()));
        assert_eq!(brain.why(&near, &kept), why);
        assert_ne!(brain.why(&far, &kept), why);
    }

    #[test]
    fn a_title_listed_by_several_sources_is_in_the_pool_once() {
        let from = |addon: &str, year: &str| {
            Arc::new(Media::from_json(&json!({"id": "tt0111161", "type": "movie", "name": "Same Film", "releaseInfo": year}), addon).unwrap())
        };
        let mut pool = vec![from("https://a.invalid/manifest.json", "1994")];
        let others = [
            from("https://b.invalid/manifest.json", "1994"),
            from("https://c.invalid/manifest.json", "1995"),
        ];
        rules::merge(&mut pool, others);
        assert_eq!(pool.len(), 1, "one entry per IMDb title");
    }

    #[test]
    fn belief_variance_never_widens_past_tonights_starting_point() {
        let mut b = Belief::new(vec![0.0; D], PRIOR_VAR);
        b.widen(TONIGHT_VAR);
        assert!((b.cov[0] - MAX_VAR).abs() < 1e-12);
        for _ in 0..10_000 {
            b.widen(DRIFT);
        }
        assert!(
            (0..D).all(|i| b.cov[i * D + i] <= MAX_VAR + 1e-12),
            "the diagonal is capped"
        );
        assert!(b.cov.iter().all(|v| v.is_finite()) && cholesky(&b.cov).is_some());
        // A learned direction is still sure there, and a vote can still narrow it afterwards.
        let mut x = vec![0.0; D];
        x[3] = 1.0;
        for _ in 0..20 {
            b.observe(&x, true, 1.0);
        }
        let sure = b.var(&x);
        b.widen(DRIFT);
        assert!(b.var(&x) > sure && b.var(&x) < MAX_VAR);
    }

    fn library_entry(
        id: &str,
        name: &str,
        source: &str,
        liked: i64,
        watched: bool,
        saved: bool,
    ) -> Media {
        let mut m = Media::from_json(&json!({"id": id, "type": "movie", "name": name, "releaseInfo": "2010", "genres": ["Drama"],
            "description": format!("A library duplicate test synopsis long enough for {name}.")}), source).unwrap();
        m.liked = liked;
        m.watched = watched;
        m.saved = saved;
        m
    }

    #[test]
    fn a_title_held_by_two_sources_is_one_fact_with_the_strongest_signals() {
        let a = library_entry("tt0001001", "Twice Held", "a", 0, true, false);
        let mut b = library_entry("tt0001001", "Twice Held", "b", 1, false, true);
        b.raw["watched_ms"] = json!(900_000);
        let other = library_entry("tt0001002", "Held Once", "a", 0, true, false);
        let ignored = library_entry("tt0001003", "Nothing Said", "a", 0, false, false);
        let facts = facts(&[a, b, other, ignored]);
        assert_eq!(facts.len(), 2);
        let twice = facts.iter().find(|f| f.id == "tt0001001").unwrap();
        assert!(twice.finished && twice.saved && twice.liked == 1 && twice.watched_ms == 900_000);
        assert_eq!(
            facts[1].id, "tt0001002",
            "order of first appearance is kept"
        );
    }

    #[test]
    fn reasons_never_name_the_title_itself_under_another_source_name() {
        let (own, near) = (MURDERS[0], MURDERS[1]);
        let cut = "Liked Film (Extended Cut)";
        let own_card = library_entry(own, "Liked Film", "b", 0, false, false);
        let own = library_entry(own, cut, "a", 1, true, false);
        let neighbour = library_entry(near, "Neighbour Film", "a", 0, true, false);
        let mut brain = Brain::new(HashMap::new(), Vec::new(), vec![0.0; D], 1);
        brain.set_facts(facts(&[own.clone(), neighbour.clone()]));
        // The same IMDb id is the same title, whatever each source calls it.
        assert_eq!(
            brain.home_reason(&own_card),
            Some("Close to Neighbour Film, which you watched".to_owned())
        );
        assert_ne!(
            brain.why(&own_card, &[]),
            Some(Why::Liked("Liked Film (Extended Cut)".into()))
        );
        assert_eq!(
            brain.why(&neighbour, &[]),
            Some(Why::Liked("Liked Film (Extended Cut)".into()))
        );
    }

    #[test]
    fn start_over_removes_what_was_learned_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!(
            "veylo-brain-reset-{}-{}",
            std::process::id(),
            crate::backend::rand_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for f in RESET_FILES {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::fs::write(dir.join("keep.json"), "x").unwrap();
        remove_learned(&dir);
        for f in RESET_FILES {
            assert!(!dir.join(f).exists(), "{f} should be gone");
        }
        assert!(dir.join("keep.json").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Regression: a ranking loads its own copy of the taste and then replaces the one in use.
    /// A vote made meanwhile was missing from it, and the next vote wrote that copy's titles
    /// over the file: the first vote stayed in the log without its titles, never read again.
    #[test]
    fn votes_made_while_another_taste_is_made_are_kept_with_their_titles() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        let films = [MURDERS[0], LOVES[0], MURDERS[1], LOVES[1]].map(|imdb| Arc::new(film(imdb)));
        let vote = |brain: &mut Brain, lesson: Lesson| {
            let event = brain.take(&lesson);
            let (line, items) = brain.write_of(&event);
            assert!(items.is_none(), "a vote never writes the whole store");
            let mut pending = Pending::default();
            let gen = RESET_GEN.load(Ordering::Acquire);
            pending.accept(gen, dir.to_path_buf(), Some(line), items);
            assert!(pending.flush());
        };
        let mut in_use = load_from(dir, 7);
        let mut ranked = load_from(dir, 7);
        vote(
            &mut in_use,
            Lesson::Keep(films[0].clone(), films[1].clone()),
        );
        vote(&mut in_use, Lesson::Mood("Dark".into(), true));
        let score = in_use.score(&films[0]);
        ranked.carry_on(in_use);
        assert!((ranked.score(&films[0]) - score).abs() < 1e-9);
        assert!(ranked.has_mood("dark"));
        vote(
            &mut ranked,
            Lesson::Keep(films[2].clone(), films[3].clone()),
        );
        let again = load_from(dir, 7);
        assert_eq!(again.events.len(), 3);
        for m in &films {
            assert!(again.items.contains_key(&id(m)), "{} is gone", m.name);
        }
        assert!((again.score(&films[0]) - ranked.score(&films[0])).abs() < 1e-3);
    }

    /// Regression: a vote whose line could not be appended was forgotten, though the writer said it
    /// keeps what is not written.
    #[test]
    fn a_vote_waits_until_it_is_written() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        // Neither the store nor the log can be written here.
        std::fs::create_dir_all(dir.join(ITEMS_FILE)).unwrap();
        std::fs::create_dir_all(dir.join(EVENTS_FILE)).unwrap();
        let mut brain = Brain::default();
        let liked = media("liked", "movie", "1999", &["Crime"]);
        brain.put("tt-liked", Item::of(&liked));
        let event = brain.play(&media("pending", "movie", "1999", &["Crime"]));
        let (line, items) = brain.write_of(&event);
        assert!(items.is_some(), "a ranking brought another title");
        let mut pending = Pending::default();
        let gen = RESET_GEN.load(Ordering::Acquire);
        pending.accept(gen, dir.to_path_buf(), Some(line), items);
        assert!(!pending.flush(), "the write fails");
        assert!(
            pending.held.len() == 1 && pending.items.is_some(),
            "nothing is dropped"
        );
        // The log can be written again: the vote is there with its title, the store still waits.
        std::fs::remove_dir_all(dir.join(EVENTS_FILE)).unwrap();
        assert!(!pending.flush() && pending.held.is_empty());
        let (events, titles) = load_log(dir);
        assert_eq!((events, titles.len()), (vec![event], 1));
        std::fs::remove_dir_all(dir.join(ITEMS_FILE)).unwrap();
        assert!(pending.flush() && !pending.waiting());
        assert_eq!(load_items(dir).len(), 2);
    }
    #[test]
    fn a_line_cut_short_costs_only_itself_and_the_titles_go_over_to_the_store() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        let mut brain = Brain::default();
        let mut vote = |n: usize| {
            let event = brain.play(&media(&format!("cut {n}"), "movie", "1999", &["Crime"]));
            brain.write_of(&event).0
        };
        append_lines(dir, [vote(0)].iter());
        let half = &vote(1)[..30];
        let log = dir.join(EVENTS_FILE);
        let whole = std::fs::read_to_string(&log).unwrap();
        std::fs::write(&log, whole + half).unwrap();
        let rest: Vec<String> = (2..200).map(&mut vote).collect();
        assert_eq!(append_lines(dir, rest.iter()), 198);
        assert_eq!((load_log(dir).0.len(), load_log(dir).1.len()), (199, 199));
        compact(dir);
        assert_eq!((load_log(dir).0.len(), load_log(dir).1.len()), (199, 0));
        assert_eq!(load_items(dir).len(), 199);
        assert_eq!(load_from(dir, 1).items.len(), 199);
    }
    /// Regression: for each of ninety picks every liked and finished title's features were worked
    /// out again, to say which one it is close to.
    #[test]
    fn the_reason_for_a_pick_asks_nothing_of_the_facts_again() {
        let mut brain = Brain::default();
        let liked = |imdb: &&str| Media {
            liked: 1,
            ..film(imdb)
        };
        let library: Vec<Media> = MURDERS[1..].iter().chain(&LOVES).map(liked).collect();
        brain.set_facts(facts(&library));
        assert_eq!(brain.near.len(), library.len());
        let pick = film(MURDERS[0]);
        let reason = brain.home_reason(&pick).unwrap();
        assert!(reason.starts_with("Close to Film tt"), "{reason}");
        // What was worked out for them is what it is compared with.
        brain.near = Arc::new(vec![Near::default(); library.len()]);
        assert_eq!(brain.home_reason(&pick), None);
    }
}
