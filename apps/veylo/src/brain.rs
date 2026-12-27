//! The Picks brain: one taste model, learned from everything you do, over the local embedding
//! model's space (picks_ai) plus a few catalogue features.
//!
//! - Every title becomes a feature vector: its synopsis embedding projected onto the main
//!   directions your catalogue varies along (PCA, whitened), then genre, type, style, decade and
//!   rating.
//! - Taste is a Gaussian belief over the weights (Bayesian logistic regression, one observation
//!   at a time), so the model knows how sure it is about every direction.
//! - Two time scales. Lasting taste comes from likes, plays and finishes, and lightly from duels.
//!   Tonight starts from lasting taste with room to move; duel votes and moods steer it, and
//!   older votes fade.
//! - The pool is ranked by tonight's best guess: the film you keep stays, and the best one not
//!   shown yet stands against it.
//! - Everything is replayed from a local event log, so a new projection or embedding model never
//!   loses what was learned.
//!
//! Nothing here leaves the device. The log keeps titles' features, never add-on URLs.
use crate::{backend::Media, picks_ai, picks_rules as rules};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
};

/// Projected embedding directions.
const K: usize = 24;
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

/// Whitened embedding coordinates have unit variance; this sets their weight beside the catalogue
/// features (a typical title's embedding part then has a norm near 1.7).
const EMB_SCALE: f64 = 0.35;
/// A mood is a direction of fixed strength, however long the words.
const MOOD_NORM: f64 = 1.5;
/// Prior variance of every weight, and the extra room tonight gets on top of lasting taste.
const PRIOR_VAR: f64 = 1.0;
const TONIGHT_VAR: f64 = 0.6;
/// Tonight's belief widens a little before each vote, so recent votes count more (a drifting mood).
const DRIFT: f64 = 0.03;
/// No weight is ever less sure than tonight's starting point.
const MAX_VAR: f64 = PRIOR_VAR + TONIGHT_VAR;

/// How much each signal teaches lasting taste and tonight.
const KEEP: (f64, f64) = (0.3, 1.0);
const NEITHER_TONIGHT: f64 = 0.4;
const PLAY: (f64, f64) = (1.0, 1.5);
const MOOD_TONIGHT: f64 = 1.5;
const LIKED: f64 = 1.5;
const FINISHED: f64 = 1.0;
const SAVED: f64 = 0.5;
const STARTED: f64 = 0.4;

/// Mood words: what Picks can say about tonight, and chips to steer it. Each is embedded with
/// the same model from a short description, so it lives in the titles' space.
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
    (word!("Cosy"), "a cosy, warm and comforting feel-good story"),
    (
        word!("Romantic"),
        "a romantic love story about relationships and falling in love",
    ),
    (
        word!("Mind-bending"),
        "a mind-bending, cerebral story with twists, puzzles and strange realities",
    ),
    (
        word!("Epic"),
        "an epic adventure with huge battles, quests and spectacular worlds",
    ),
    (
        word!("Scary"),
        "a scary horror story with monsters, ghosts and terror",
    ),
    (
        word!("Thoughtful"),
        "a thoughtful, moving drama about real life, family and human emotions",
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
    /// Shared: the brain is copied for saving (`persist`) without copying every embedding.
    pub emb: Option<std::sync::Arc<[f32]>>,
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
            emb: picks_ai::embedding(m),
            mood: false,
        }
    }
    fn mood(text: &str, emb: picks_ai::Vector) -> Self {
        Item {
            name: text.to_owned(),
            kind: "mood".into(),
            emb: Some(emb),
            mood: true,
            ..Default::default()
        }
    }
    fn encode(&self) -> Value {
        json!({"n": self.name, "k": self.kind, "y": self.year, "g": self.genres, "a": self.animated, "r": self.rating,
            "e": self.emb.as_deref().map(picks_ai::pack), "m": self.mood})
    }
    fn decode(v: &Value) -> Option<Self> {
        Some(Item {
            name: v["n"].as_str()?.to_owned(),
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
            emb: v["e"].as_str().and_then(picks_ai::unpack).map(Into::into),
            mood: v["m"].as_bool().unwrap_or(false),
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
                if kept.item.emb.is_none() {
                    kept.item.emb = fact.item.emb;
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
/// `rules::title_key` spells them, and its embedding's part among the features, at length one.
#[derive(Clone, Debug, Default, PartialEq)]
struct Near {
    title: String,
    e: Vec<f64>,
}
/// At length one, so that a product with another is the cosine; none without a length.
fn unit(e: &[f64]) -> Option<Vec<f64>> {
    let n = norm(e);
    (n > 1e-6).then(|| e.iter().map(|x| x / n).collect())
}
/// The features of the titles asked about, by what they are made of: Picks scores its whole pool
/// at every vote, and only a vector the model has read since changes them.
#[derive(Default)]
struct Known(Mutex<HashMap<u64, KnownFeatures>>);
/// Whether the model has read the title, and its features.
type KnownFeatures = (bool, Arc<[f64]>);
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

// ---------------------------------------------------------------- the embedding space

/// The main directions titles differ along in embedding space, from the titles embedded so far.
/// Whitening gives every direction the same prior weight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Space {
    mean: Vec<f32>,
    basis: Vec<Vec<f32>>,
    scale: Vec<f64>,
    pub count: usize,
}

impl Space {
    /// Principal directions by subspace iteration on the covariance. None with too few titles.
    pub fn fit<V: AsRef<[f32]>>(vectors: &[V]) -> Option<Space> {
        let dim = picks_ai::DIM;
        let vectors: Vec<&[f32]> = vectors
            .iter()
            .map(AsRef::as_ref)
            .filter(|v| v.len() == dim && v.iter().all(|x| x.is_finite()))
            .collect();
        let n = vectors.len();
        if n < 16 {
            return None;
        }
        let k = K.min(n / 2);
        let mut mean = vec![0f64; dim];
        for v in &vectors {
            for (m, x) in mean.iter_mut().zip(v.iter()) {
                *m += f64::from(*x);
            }
        }
        for m in &mut mean {
            *m /= n as f64;
        }
        let mut cov = vec![0f64; dim * dim];
        let mut centered = vec![0f64; dim];
        for v in &vectors {
            for (c, (x, m)) in centered.iter_mut().zip(v.iter().zip(&mean)) {
                *c = f64::from(*x) - m;
            }
            for i in 0..dim {
                let ci = centered[i];
                if ci == 0.0 {
                    continue;
                }
                let row = &mut cov[i * dim..i * dim + dim];
                for j in i..dim {
                    row[j] += ci * centered[j];
                }
            }
        }
        for i in 0..dim {
            for j in i..dim {
                let v = cov[i * dim + j] / n as f64;
                cov[i * dim + j] = v;
                cov[j * dim + i] = v;
            }
        }
        // A fixed start keeps the result reproducible; 40 rounds settle the leading directions.
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        let mut q: Vec<Vec<f64>> = (0..k).map(|_| (0..dim).map(|_| next()).collect()).collect();
        orthonormalize(&mut q);
        for _ in 0..40 {
            q = q
                .iter()
                .map(|col| {
                    (0..dim)
                        .map(|i| dot(&cov[i * dim..i * dim + dim], col))
                        .collect()
                })
                .collect();
            orthonormalize(&mut q);
        }
        let mut pairs: Vec<(f64, Vec<f64>)> = q
            .into_iter()
            .map(|col| {
                let cq: Vec<f64> = (0..dim)
                    .map(|i| dot(&cov[i * dim..i * dim + dim], &col))
                    .collect();
                (dot(&col, &cq).max(0.0), col)
            })
            .collect();
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        // Directions with next to no spread are numerical noise; whitening would blow them up.
        let top = pairs.first().map_or(0.0, |p| p.0);
        pairs.retain(|(l, _)| *l > 1e-8 && *l > top * 1e-4);
        if pairs.is_empty() {
            return None;
        }
        Some(Space {
            mean: mean.iter().map(|m| *m as f32).collect(),
            scale: pairs.iter().map(|(l, _)| 1.0 / l.sqrt()).collect(),
            basis: pairs
                .into_iter()
                .map(|(_, c)| c.iter().map(|x| *x as f32).collect())
                .collect(),
            count: n,
        })
    }
    fn dims(&self) -> usize {
        self.basis.len()
    }
    /// Whitened coordinates of `e` around `center`.
    fn project(&self, e: &[f32], center: &[f32]) -> Vec<f64> {
        if e.len() != self.mean.len() || center.len() != self.mean.len() {
            return vec![0.0; self.dims()];
        }
        let c: Vec<f64> = e
            .iter()
            .zip(center)
            .map(|(x, m)| f64::from(*x) - f64::from(*m))
            .collect();
        self.basis
            .iter()
            .zip(&self.scale)
            .map(|(b, s)| {
                b.iter()
                    .zip(&c)
                    .map(|(x, y)| f64::from(*x) * y)
                    .sum::<f64>()
                    * s
                    * EMB_SCALE
            })
            .collect()
    }
    fn encode(&self) -> Value {
        json!({"version": picks_ai::SPACE_VERSION, "count": self.count, "mean": picks_ai::pack(&self.mean),
            "scale": self.scale, "basis": self.basis.iter().map(|b| picks_ai::pack(b)).collect::<Vec<_>>()})
    }
    fn decode(v: &Value) -> Option<Space> {
        if v["version"] != picks_ai::SPACE_VERSION {
            return None;
        }
        let mean = picks_ai::unpack(v["mean"].as_str()?)?;
        let basis: Vec<Vec<f32>> = v["basis"]
            .as_array()?
            .iter()
            .map(|b| b.as_str().and_then(picks_ai::unpack))
            .collect::<Option<_>>()?;
        let scale: Vec<f64> = v["scale"]
            .as_array()?
            .iter()
            .map(Value::as_f64)
            .collect::<Option<_>>()?;
        (basis.len() == scale.len()
            && !basis.is_empty()
            && basis.len() <= K
            && scale.iter().all(|s| s.is_finite() && *s > 0.0))
        .then_some(Space {
            mean,
            basis,
            scale,
            count: v["count"].as_u64().unwrap_or(0) as usize,
        })
    }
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

fn orthonormalize(q: &mut [Vec<f64>]) {
    for i in 0..q.len() {
        for j in 0..i {
            let p = dot(&q[i], &q[j]);
            let (head, tail) = q.split_at_mut(i);
            for (x, y) in tail[0].iter_mut().zip(&head[j]) {
                *x -= p * y;
            }
        }
        let n = norm(&q[i]);
        if n > 1e-12 {
            for x in &mut q[i] {
                *x /= n;
            }
        } else {
            q[i].fill(0.0);
        }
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
    /// A mood on (with its words' embedding) or off.
    Mood(String, Option<picks_ai::Vector>),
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

/// The words of the moods with their embeddings.
type Anchors = Vec<(String, picks_ai::Vector)>;
/// What it was learned from is shared with its copies (a ranking works on one, and so does
/// whoever writes it down) until one of them learns more.
#[derive(Clone, Debug, PartialEq)]
pub struct Brain {
    pub space: Option<Space>,
    items: Arc<HashMap<String, Item>>,
    events: Arc<Vec<Event>>,
    facts: Arc<Vec<Fact>>,
    /// Of each fact, in their order.
    near: Arc<Vec<Near>>,
    known: Known,
    prior: Vec<f64>,
    anchors: Anchors,
    session: u64,
    long: Belief,
    tonight: Belief,
    /// The items not written down yet.
    unsaved: HashSet<String>,
}

impl Default for Brain {
    fn default() -> Self {
        Brain::new(
            None,
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            0,
        )
    }
}

impl Brain {
    pub fn new(
        space: Option<Space>,
        items: HashMap<String, Item>,
        events: Vec<Event>,
        facts: Vec<Fact>,
        prior: Vec<f64>,
        anchors: Anchors,
        session: u64,
    ) -> Self {
        let prior = if prior.len() == D {
            prior
        } else {
            vec![0.0; D]
        };
        let mut b = Brain {
            space,
            items: Arc::new(items),
            events: Arc::new(events),
            facts: Arc::new(facts),
            near: Default::default(),
            known: Known::default(),
            long: Belief::new(prior.clone(), PRIOR_VAR),
            tonight: Belief::new(prior.clone(), PRIOR_VAR + TONIGHT_VAR),
            prior,
            anchors,
            session,
            unsaved: HashSet::new(),
        };
        b.rebuild();
        b
    }

    /// The anchors' average: queries share an offset that says nothing about mood.
    fn query_center(&self) -> Option<Vec<f32>> {
        if self.anchors.is_empty() {
            return None;
        }
        let dim = self.anchors[0].1.len();
        let mut c = vec![0f32; dim];
        for (_, a) in &self.anchors {
            for (x, y) in c.iter_mut().zip(a.iter()) {
                *x += y;
            }
        }
        for x in &mut c {
            *x /= self.anchors.len() as f32;
        }
        Some(c)
    }

    fn x(&self, item: &Item) -> Vec<f64> {
        let mut x = vec![0.0; D];
        if let (Some(space), Some(e)) = (&self.space, &item.emb) {
            // Titles centre on the catalogue's mean (borrowed, not copied: this runs for every title scored).
            let query_center = if item.mood { self.query_center() } else { None };
            let mut z = space.project(e, query_center.as_deref().unwrap_or(&space.mean));
            if item.mood {
                let n = norm(&z);
                if n > 1e-9 {
                    for v in &mut z {
                        *v *= MOOD_NORM / n;
                    }
                }
            }
            x[..z.len()].copy_from_slice(&z);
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
        if let Some((read, x)) = known.as_ref().and_then(|k| k.get(&key)) {
            if *read || picks_ai::embedding(m).is_none() {
                return x.clone();
            }
        }
        drop(known);
        let mut item = Item::of(m);
        if item.emb.is_none() {
            item.emb = self.items.get(&id(m)).and_then(|i| i.emb.clone());
        }
        let x: Arc<[f64]> = self.x(&item).into();
        if let Ok(mut known) = self.known.0.lock() {
            if known.len() >= Known::MOST {
                known.clear();
            }
            known.insert(key, (item.emb.is_some(), x.clone()));
        }
        x
    }
    fn x_id(&self, id: &str) -> Option<Vec<f64>> {
        self.items.get(id).map(|i| self.x(i))
    }

    /// Replay: lasting taste from the old profile, the library and earlier nights; tonight from
    /// that with room to move, then tonight's moods and votes in order.
    fn rebuild(&mut self) {
        let mut base = Belief::new(self.prior.clone(), PRIOR_VAR);
        let xs: Vec<Vec<f64>> = self.facts.iter().map(|f| self.x(&f.item)).collect();
        let near = |(f, x): (&Fact, &Vec<f64>)| Near {
            title: item_title_key(&f.item),
            e: unit(self.emb_part(x)).unwrap_or_default(),
        };
        self.near = Arc::new(self.facts.iter().zip(&xs).map(near).collect());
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
        let (earlier, tonight): (Vec<&Event>, Vec<&Event>) =
            self.events.iter().partition(|e| e.session != self.session);
        for e in earlier {
            self.teach(&mut base, e, true);
        }
        let mut long = base.clone();
        let mut night = base;
        night.widen(TONIGHT_VAR);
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
        if item.emb.is_none() {
            item.emb = self.items.get(&key).and_then(|i| i.emb.clone());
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
            Lesson::Mood(words, emb) => self.set_mood(words, emb.clone()),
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
                    Some(ours) if ours.emb.is_none() && item.emb.is_some() => {
                        ours.emb = item.emb.clone();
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
    /// Turn a mood on (with the words' embedding) or off; tonight is replayed.
    pub fn set_mood(&mut self, words: &str, emb: Option<picks_ai::Vector>) -> Event {
        let key = mood_id(words);
        let signal = match emb {
            Some(e) => {
                self.put(&key, Item::mood(words, e));
                Signal::Mood(key)
            }
            None => Signal::Unmood(key),
        };
        let e = Event {
            at: crate::backend::now_secs(),
            session: self.session,
            signal,
        };
        self.push_event(e.clone());
        self.rebuild();
        e
    }
    /// Turn every active mood off with a single belief rebuild.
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
        self.rebuild();
        out
    }
    /// Whether tonight's taste leans to this mood.
    pub fn has_mood(&self, words: &str) -> bool {
        let tonight: Vec<&Event> = self
            .events
            .iter()
            .filter(|e| e.session == self.session)
            .collect();
        active_moods(&tonight).contains(&mood_id(words))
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

    pub fn set_facts(&mut self, facts: Vec<Fact>) {
        // A title's embedding outlives the embedding cache in the brain's own store.
        let facts: Vec<Fact> = facts
            .into_iter()
            .map(|mut f| {
                match (
                    &f.item.emb,
                    self.items.get(&f.id).and_then(|i| i.emb.clone()),
                ) {
                    (None, Some(e)) => f.item.emb = Some(e),
                    (Some(_), stored)
                        if stored.is_none() && (f.liked != 0 || f.finished || f.saved) =>
                    {
                        self.put(&f.id, f.item.clone());
                    }
                    _ => {}
                }
                f
            })
            .collect();
        if facts != *self.facts {
            self.facts = Arc::new(facts);
            self.rebuild();
        }
    }
    pub fn set_space(&mut self, space: Option<Space>) {
        if space != self.space {
            self.space = space;
            self.known = Known::default();
            self.rebuild();
        }
    }
    pub fn set_anchors(&mut self, anchors: Anchors) {
        if anchors != self.anchors {
            self.anchors = anchors;
            self.rebuild();
        }
    }
    pub fn set_session(&mut self, session: u64) {
        if session != self.session {
            self.session = session;
            self.rebuild();
        }
    }
    /// Fill in embeddings computed since a title was remembered.
    pub fn refresh_items<'a>(&mut self, pool: impl IntoIterator<Item = &'a Media>) {
        let mut changed = false;
        for m in pool {
            let key = id(m);
            let Some(item) = self.items.get(&key).filter(|i| i.emb.is_none()) else {
                continue;
            };
            if let Some(e) = picks_ai::embedding(m) {
                let item = Item {
                    emb: Some(e),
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

    fn anchor_dirs(&self) -> Vec<(String, Vec<f64>)> {
        let (Some(space), Some(center)) = (&self.space, self.query_center()) else {
            return Vec::new();
        };
        self.anchors
            .iter()
            .map(|(label, e)| (label.clone(), space.project(e, &center)))
            .collect()
    }
    fn emb_part<'a>(&self, x: &'a [f64]) -> &'a [f64] {
        &x[..self.space.as_ref().map_or(0, Space::dims)]
    }
    /// Which moods tonight leans to, strongest first (only once the votes say something).
    pub fn leaning(&self) -> Vec<(String, f64)> {
        let taste = self.emb_part(&self.tonight.mu).to_vec();
        if norm(&taste) < 0.15 {
            return Vec::new();
        }
        let mut out: Vec<(String, f64)> = self
            .anchor_dirs()
            .into_iter()
            .map(|(l, a)| (l, cosine(&taste, &a)))
            .filter(|(_, c)| *c > 0.12)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.truncate(3);
        out
    }
    /// The moods a title itself carries, strongest first.
    pub fn feels(&self, m: &Media) -> Vec<String> {
        let x = self.features(m);
        let e = self.emb_part(&x);
        if norm(e) < 1e-6 {
            return Vec::new();
        }
        let mut out: Vec<(String, f64)> = self
            .anchor_dirs()
            .into_iter()
            .map(|(l, a)| (l, cosine(e, &a)))
            .filter(|(_, c)| *c > 0.2)
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out.into_iter().take(2).map(|(l, _)| l).collect()
    }
    /// The reason to show beside a card: the nearest title you kept or liked, tonight's mood,
    /// exploration, or a plain fit.
    pub fn why(&self, m: &Media, kept: &[Arc<Media>]) -> Option<Why> {
        let x = self.features(m);
        if let Some(e) = unit(self.emb_part(&x)) {
            let (me, my_id) = (rules::title_key(m), id(m));
            let best_kept = kept
                .iter()
                .filter(|k| rules::title_key(k) != me && id(k) != my_id)
                .map(|k| (cosine(&e, self.emb_part(&self.features(k))), k))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, k)) = best_kept.filter(|(c, _)| *c > 0.5) {
                return Some(Why::Kept(k.title().into_owned()));
            }
            if let Some(f) = self.closest(&e, &my_id, &me, |f| f.liked > 0) {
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
        if before > 1e-9 && v / before > 0.75 && self.votes_tonight() > 0 {
            return Some(Why::Explore);
        }
        (self.score(m) > 0.3).then_some(Why::Fits)
    }
    /// Of the facts `of` lets through, the one closest to `e` (at length one), if any is close.
    /// Never the title itself (`id`, `title`: its name and year), however its source named it.
    fn closest(
        &self,
        e: &[f64],
        id: &str,
        title: &str,
        of: impl Fn(&Fact) -> bool,
    ) -> Option<&Fact> {
        self.facts
            .iter()
            .zip(self.near.iter())
            .filter(|(f, near)| of(f) && f.id != id && near.title != title)
            .map(|(f, near)| (dot(e, &near.e), f))
            .filter(|(c, _)| *c > 0.5)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, f)| f)
    }
    /// A reason for Home from lasting taste: the liked or finished title it is closest to.
    pub fn home_reason(&self, m: &Media) -> Option<String> {
        let e = unit(self.emb_part(&self.features(m)))?;
        let (me, my_id) = (rules::title_key(m), id(m));
        let f = self.closest(&e, &my_id, &me, |f| f.liked > 0 || f.finished)?;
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
const SPACE_FILE: &str = "picks-brain-space.json";
/// The profile of the earlier duel model: its genre, type and decade weights seed lasting taste.
const OLD_TASTE_FILE: &str = "picks-taste.json";
/// Everything "Start over" removes. The projection goes too: it was fitted to the titles that
/// are being forgotten, and is fitted again from what comes next.
const RESET_FILES: [&str; 5] = [
    ITEMS_FILE,
    EVENTS_FILE,
    SPACE_FILE,
    OLD_TASTE_FILE,
    "picks-duel.json",
];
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
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // An embedding only means something in the space it was made in.
    let same_space = v["space"] == picks_ai::SPACE_VERSION;
    v["items"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, i)| {
            let mut item = Item::decode(i)?;
            if !same_space || item.emb.as_ref().is_some_and(|e| e.len() != picks_ai::DIM) {
                item.emb = None;
            }
            Some((k.clone(), item))
        })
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
    let map: serde_json::Map<String, Value> = items
        .iter()
        .filter(|(k, _)| keep.as_ref().is_none_or(|s| s.contains(k)))
        .map(|(k, i)| (k.clone(), i.encode()))
        .collect();
    json!({"version": 1, "space": picks_ai::SPACE_VERSION, "items": map})
}

/// An event as a line of the log: with it goes what the titles it names are, where the store does
/// not hold them yet, so that a vote costs a line and not the whole store. (A version that does
/// not read them passes over the vote.)
fn log_line(event: &Event, titles: &[(String, Item)]) -> String {
    let mut line = event.encode();
    if !titles.is_empty() {
        let titles = titles.iter().map(|(id, item)| (id.clone(), item.encode()));
        line["i"] = Value::Object(titles.collect());
    }
    line.to_string()
}
/// The log's events, the latest `MAX_EVENTS` of them, and the titles that stand in it.
fn load_log(dir: &Path) -> (Vec<Event>, Vec<(String, Item)>) {
    let text = std::fs::read_to_string(dir.join(EVENTS_FILE)).unwrap_or_default();
    let (mut events, mut titles) = (Vec::new(), Vec::new());
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let told = v["i"].as_object().into_iter().flatten();
        titles.extend(told.filter_map(|(id, item)| Some((id.clone(), Item::decode(item)?))));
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
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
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

fn load_space(dir: &Path) -> Option<Space> {
    std::fs::read_to_string(dir.join(SPACE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| Space::decode(&v))
}

fn known_anchors() -> Anchors {
    let read = |&(label, phrase): &(&str, &str)| {
        Some((label.to_owned(), picks_ai::query_embedding(phrase)?))
    };
    MOODS.iter().filter_map(read).collect()
}
/// Everything the brain needs, from a folder (the app's data folder, or a test's own).
pub fn load_from(dir: &Path, session: u64) -> Brain {
    let (events, told) = load_log(dir);
    let mut items = load_items(dir);
    items.extend(told);
    Brain::new(
        load_space(dir),
        items,
        events,
        Vec::new(),
        load_prior(dir),
        known_anchors(),
        session,
    )
}

fn dir() -> PathBuf {
    crate::backend::backend_data_dir()
}

/// The brain last read from disk, and its files' sizes and times then: reading thousands of titles
/// again is only needed once the files changed.
type FilesPrint = Vec<Option<(u64, std::time::SystemTime)>>;
static LOADED: Mutex<Option<(FilesPrint, Brain)>> = Mutex::new(None);

fn files_print(dir: &Path) -> FilesPrint {
    [ITEMS_FILE, EVENTS_FILE, SPACE_FILE, OLD_TASTE_FILE]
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
    // The mood words may have been embedded since, and the night may differ.
    b.set_anchors(known_anchors());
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

/// A projection fitted to the titles embedded so far, when there is none yet or the catalogue
/// has grown well past the one in use. Runs off the UI thread.
pub async fn refresh_space(current: Option<Space>, titles: Titles) -> Option<Space> {
    let dir = dir();
    crate::backend::on_runtime(async move {
        tokio::task::spawn_blocking(move || {
            // Counted before anything is gathered: thousands of vectors, at every ranking.
            let n = picks_ai::embedded() + titles.embeddings().count();
            let stale = match &current {
                None => n >= 16,
                Some(s) => n >= s.count + 40 && n * 2 >= s.count * 3,
            };
            if !stale {
                return None;
            }
            let mut vectors = picks_ai::all_embeddings();
            vectors.extend(titles.embeddings().cloned());
            let space = Space::fit(&vectors)?;
            let _ = crate::backend::write_private_file(
                &dir.join(SPACE_FILE),
                space.encode().to_string().as_bytes(),
            );
            Some(space)
        })
        .await
        .ok()
        .flatten()
    })
    .await
    .ok()
    .flatten()
}

/// The titles a taste knows, for fitting the projection.
#[derive(Clone, Default)]
pub struct Titles(Arc<HashMap<String, Item>>);
impl Titles {
    fn embeddings(&self) -> impl Iterator<Item = &picks_ai::Vector> {
        let titles = self.0.values().filter(|i| !i.mood);
        titles.filter_map(|i| i.emb.as_ref())
    }
}
impl Brain {
    pub fn titles(&self) -> Titles {
        Titles(self.items.clone())
    }
    /// The moods' words, as far as the model has read them by now.
    pub fn refresh_anchors(&mut self) {
        self.set_anchors(known_anchors());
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
    /// A unit vector mostly along `main`, with a little of `side`.
    fn axis(main: usize, side: usize, amount: f32) -> picks_ai::Vector {
        let mut v = vec![0.0f32; picks_ai::DIM];
        v[main] = 1.0;
        v[side] += amount;
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }
    /// A space where directions 0..8 vary across titles.
    fn space() -> Space {
        let vectors: Vec<picks_ai::Vector> = (0..64)
            .map(|i| axis(i % 8, 8 + (i % 5), 0.3 + (i % 3) as f32 * 0.1))
            .collect();
        Space::fit(&vectors).unwrap()
    }
    fn embedded(name: &str, main: usize, side: usize) -> Media {
        let m = media(name, "series", "2020", &["Drama"]);
        picks_ai::cache_test_embedding(&m, axis(main, side, 0.2));
        m
    }

    #[test]
    fn space_finds_the_directions_titles_vary_along() {
        let s = space();
        assert!(s.dims() >= 8);
        let a = s.project(&axis(0, 8, 0.2), &s.mean);
        let b = s.project(&axis(1, 8, 0.2), &s.mean);
        assert!(
            cosine(&a, &b) < 0.5,
            "different titles stay apart: {}",
            cosine(&a, &b)
        );
        assert_eq!(Space::decode(&s.encode()).map(|d| d.dims()), Some(s.dims()));
        assert!(Space::fit(&[axis(0, 1, 0.1)]).is_none());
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
        let mut brain = Brain::new(
            Some(space()),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            7,
        );
        let dark: Vec<Media> = (0..6)
            .map(|i| embedded(&format!("steer dark {i}"), 0, 8 + i % 4))
            .collect();
        let light: Vec<Media> = (0..6)
            .map(|i| embedded(&format!("steer light {i}"), 1, 8 + i % 4))
            .collect();
        for (d, l) in dark.iter().zip(&light) {
            brain.keep(d, l);
        }
        let (fresh_dark, fresh_light) = (
            embedded("steer dark fresh", 0, 12),
            embedded("steer light fresh", 1, 12),
        );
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
    fn a_vote_gains_its_titles_embeddings_once_they_are_computed() {
        let plain = |name: &str| media(name, "series", "2020", &["Drama"]);
        let mut brain = Brain {
            space: Some(space()),
            ..Brain::default()
        };
        brain.keep(&plain("late a"), &plain("late b"));
        let (a, b) = (
            embedded("late near a", 2, 11),
            embedded("late near b", 3, 11),
        );
        assert!((brain.score(&a) - brain.score(&b)).abs() < 1e-9);
        let titles = [embedded("late a", 2, 9), embedded("late b", 3, 9)];
        brain.refresh_items(&titles);
        assert!(brain.score(&a) > brain.score(&b) + 0.1);
    }

    #[test]
    fn replay_rebuilds_the_same_taste_and_a_new_night_starts_fresh() {
        let mut brain = Brain::new(
            Some(space()),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            1,
        );
        let (a, b) = (embedded("replay a", 2, 9), embedded("replay b", 3, 9));
        for _ in 0..4 {
            brain.keep(&a, &b);
        }
        brain.play(&a);
        let replayed = Brain::new(
            brain.space.clone(),
            (*brain.items).clone(),
            (*brain.events).clone(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            1,
        );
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
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let (kept, lost, near) = (
            embedded("night kept", 0, 9),
            embedded("night lost", 1, 9),
            embedded("night near", 0, 12),
        );
        std::fs::write(dir.join(SPACE_FILE), space().encode().to_string()).unwrap();
        // What an installed version left behind, all of it under night 0.
        let mut before = load_from(dir, 0);
        let events = [
            before.keep(&kept, &lost),
            before.neither(&near, &lost),
            before.set_mood("Scary", Some(axis(3, 9, 0.1))),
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
        let mut brain = Brain::new(
            None,
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            42,
        );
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
        let loaded = Brain::new(
            None,
            load_items(&dir),
            load_log(&dir).0,
            Vec::new(),
            load_prior(&dir),
            Vec::new(),
            42,
        );
        assert_eq!(loaded.events, brain.events);
        assert!((loaded.score(&a) - brain.score(&a)).abs() < 1e-9);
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
        let brain = Brain::new(
            None,
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            load_prior(&dir),
            Vec::new(),
            1,
        );
        assert!(
            brain.lasting(&media("old horror", "movie", "1984", &["Horror"]))
                > brain.lasting(&media("old comedy", "movie", "1984", &["Comedy"]))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn library_likes_and_dislikes_shape_lasting_taste() {
        let mut brain = Brain::new(
            Some(space()),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            1,
        );
        let liked = embedded("library liked", 4, 10);
        let disliked = embedded("library disliked", 5, 10);
        let mut a = Fact::of(&liked);
        a.liked = 1;
        let mut b = Fact::of(&disliked);
        b.liked = -1;
        brain.set_facts(vec![a, b]);
        let (near_liked, near_disliked) = (
            embedded("library near liked", 4, 11),
            embedded("library near disliked", 5, 11),
        );
        assert!(brain.lasting(&near_liked) > brain.lasting(&near_disliked));
        assert!(
            brain.score(&near_liked) > brain.score(&near_disliked),
            "tonight starts from lasting taste"
        );
    }

    #[test]
    fn a_dislike_counts_in_full_for_a_title_that_was_finished_or_saved() {
        let near = embedded("dislike near", 5, 11);
        let taught = |finished: bool, saved: bool, watched_ms: i64| {
            let mut f = Fact::of(&embedded("disliked in full", 5, 10));
            (f.liked, f.finished, f.saved, f.watched_ms) = (-1, finished, saved, watched_ms);
            let mut brain = Brain {
                space: Some(space()),
                ..Brain::default()
            };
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
        let s = space();
        let anchors = vec![
            ("Dark".to_owned(), axis(0, 9, 0.1)),
            ("Funny".to_owned(), axis(1, 9, 0.1)),
            ("Cosy".to_owned(), axis(2, 9, 0.1)),
        ];
        let mut brain = Brain::new(
            Some(s),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            anchors,
            3,
        );
        let (dark, funny) = (embedded("mood dark", 0, 12), embedded("mood funny", 1, 12));
        let before = brain.score(&dark) - brain.score(&funny);
        brain.set_mood("Dark", Some(axis(0, 9, 0.1)));
        assert_eq!(brain.moods(), ["Dark"]);
        assert!(brain.score(&dark) - brain.score(&funny) > before + 0.2);
        assert_eq!(brain.leaning().first().map(|l| l.0.as_str()), Some("Dark"));
        assert!(brain.feels(&dark).contains(&"Dark".to_owned()));
        brain.set_mood("Dark", None);
        assert!(brain.moods().is_empty());
        assert!((brain.score(&dark) - brain.score(&funny) - before).abs() < 1e-6);
    }

    #[test]
    fn reasons_name_the_nearest_kept_title() {
        let mut brain = Brain::new(
            Some(space()),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            1,
        );
        let kept = Arc::new(embedded("why kept", 6, 9));
        let near = embedded("why near", 6, 10);
        let far = embedded("why far", 7, 10);
        brain.keep(&kept, &far);
        assert_eq!(
            brain.why(&near, std::slice::from_ref(&kept)),
            Some(Why::Kept("why kept".into()))
        );
        assert_ne!(
            brain.why(&far, std::slice::from_ref(&kept)),
            Some(Why::Kept("why kept".into()))
        );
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
        let own = library_entry(
            "tt0001010",
            "Liked Film (Extended Cut)",
            "a",
            1,
            true,
            false,
        );
        let card = library_entry("tt0001010", "Liked Film", "b", 0, false, false);
        let neighbour = library_entry("tt0001011", "Neighbour Film", "a", 0, true, false);
        let mut brain = Brain::new(
            Some(space()),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            vec![0.0; D],
            Vec::new(),
            1,
        );
        for (m, side) in [(&own, 9), (&card, 9), (&neighbour, 10)] {
            picks_ai::cache_test_embedding(m, axis(6, side, 0.2));
        }
        brain.set_facts(facts(&[own.clone(), neighbour.clone()]));
        // The same IMDb id is the same title, whatever each source calls it.
        assert_eq!(
            brain.home_reason(&card),
            Some("Close to Neighbour Film, which you watched".to_owned())
        );
        assert_ne!(
            brain.why(&card, &[]),
            Some(Why::Liked("Liked Film (Extended Cut)".into()))
        );
        assert_eq!(
            brain.why(&neighbour, &[]),
            Some(Why::Liked("Liked Film (Extended Cut)".into()))
        );
    }

    #[test]
    fn start_over_removes_the_learned_projection_too() {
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
        assert!(RESET_FILES.contains(&SPACE_FILE));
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
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::fs::write(dir.join(SPACE_FILE), space().encode().to_string()).unwrap();
        let film = |n: usize| Arc::new(embedded(&format!("meanwhile {n}"), n % 4, 9));
        let films: Vec<Arc<Media>> = (0..4).map(film).collect();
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
        vote(
            &mut in_use,
            Lesson::Mood("Dark".into(), Some(axis(0, 9, 0.1))),
        );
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        brain.set_space(Some(space()));
        let liked = |n: usize| {
            let mut m = embedded(&format!("fact {n}"), n % 8, 9);
            m.liked = 1;
            m
        };
        let library: Vec<Media> = (0..40).map(liked).collect();
        brain.set_facts(facts(&library));
        assert_eq!(brain.near.len(), 40);
        let film = embedded("a pick", 3, 9);
        let reason = brain.home_reason(&film).unwrap();
        assert!(reason.starts_with("Close to fact "), "{reason}");
        // What was worked out for them is what it is compared with.
        brain.near = Arc::new(vec![Near::default(); 40]);
        assert_eq!(brain.home_reason(&film), None);
    }
}
