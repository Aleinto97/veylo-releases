//! What Veylo knows of titles, and what is yours of them: asked of the store ([`crate::store`]) and changed there.

use anyhow::Result;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicI64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::fields::fields;
use crate::store::{is_no_room, Change, Installed, Store, Tables, Text, Title, Video};
use crate::takeover::{catch_up, take_over, Wanted};

/// Durable metadata budget per row. A resource response is capped at 8 MiB and
/// merged field-by-field, so repeated responses with new large fields could grow
/// one saved/history row without bound; that row is never evicted.
const META_BUDGET_BYTES: usize = 1 << 20;

/// How stale a history-free row's recency may get before an unchanged catalog re-fetch refreshes
/// it (eviction order only; an unchanged row is otherwise not rewritten).
const RECENCY_REFRESH_SECS: i64 = 3600;

/// How far ahead of this clock a remote device's change time may be before it is clamped.
pub(crate) const MAX_REMOTE_SKEW_SECS: i64 = 300;

pub(crate) fn now() -> i64 {
    clock() + CLOCK_OFF.load(Ordering::Relaxed)
}

/// Seconds between this device's clock and the sync service's, once that is known and large
/// enough to matter: a change is stamped with the time both sides agree on.
static CLOCK_OFF: AtomicI64 = AtomicI64::new(0);
/// Offsets below this are the wire's delay and rounding, not a wrong clock.
const CLOCK_TOLERANCE_SECS: i64 = 60;

/// The service's clock says `server` now (unix seconds).
pub(crate) fn set_server_time(server: i64) {
    let off = server - clock();
    CLOCK_OFF.store(
        if off.abs() < CLOCK_TOLERANCE_SECS {
            0
        } else {
            off
        },
        Ordering::Relaxed,
    );
}
fn clock() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// The rows of the store as they are, or as they are by a change that is under way.
pub(crate) trait Rows {
    fn tables(&self) -> &Tables;
    /// A long text of theirs.
    fn read(&self, text: &Text) -> Result<String>;
}
impl Rows for Store {
    fn tables(&self) -> &Tables {
        self.tables()
    }
    fn read(&self, text: &Text) -> Result<String> {
        self.read(text)
    }
}
impl Rows for Change<'_> {
    fn tables(&self) -> &Tables {
        self.tables()
    }
    fn read(&self, text: &Text) -> Result<String> {
        self.read(text)
    }
}

/// Opens the store of a folder. The first time it is made of the one that SQLite kept there, which stays as it
/// is; where there is none, it begins with the add-ons everybody has.
pub(crate) fn open(path: &Path) -> Result<Store> {
    let begin = |store: &mut Store, wanted| {
        if take_over(store, path, wanted)? {
            return Ok(());
        }
        let mut change = store.change();
        for (order, (url, manifest)) in (1..).zip(defaults()) {
            let addon = Installed {
                manifest: manifest.to_string(),
                allow_http: false,
                generation: generation(),
                order,
            };
            change.put_addon(url, addon);
        }
        change.commit()
    };
    // Where the disk has no room for all of it, what is yours comes first; where it has none for that either,
    // the library can be seen as it was, and Veylo starts.
    let no_room = |opened: &Result<Store>| opened.as_ref().err().is_some_and(is_no_room);
    let mut opened = Store::open(path, |store| begin(store, Wanted::All));
    if no_room(&opened) {
        opened = Store::open(path, |store| begin(store, Wanted::Yours));
    }
    if no_room(&opened) {
        return Store::in_memory(|store| begin(store, Wanted::Yours));
    }
    let mut store = opened?;
    if let Err(e) = catch_up(&mut store, path) {
        // (It is looked at again the next time; what is in the store is there all the same.)
        eprintln!("veylo-core: the store of an older version could not be read: {e}");
    }
    Ok(store)
}
/// A name for a state of an add-on that no other one has.
pub(crate) fn generation() -> String {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let some = || RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", some(), some())
}

fn defaults() -> Vec<(&'static str, Value)> {
    vec![
        (
            "https://v3-cinemeta.strem.io/manifest.json",
            json!({
                "id":"com.linvo.cinemeta","name":"Cinemeta","version":"3.0.0",
                "description":"Public movie and series metadata", "types":["movie","series"],
                "resources":["catalog",{"name":"meta","types":["movie","series"],"idPrefixes":["tt"]}],
                "catalogs":[
                    {"type":"movie","id":"top","name":"Movies","extra":[{"name":"search","isRequired":false},{"name":"skip","isRequired":false}]},
                    {"type":"series","id":"top","name":"Series","extra":[{"name":"search","isRequired":false},{"name":"skip","isRequired":false}]}
                ], "bootstrap":true
            }),
        ),
        (
            "https://anime-kitsu.strem.fun/manifest.json",
            json!({
                "id":"com.stremio.kitsu","name":"Kitsu","version":"1.0.0",
                "description":"Anime metadata with distinct Kitsu identities", "types":["anime","movie","series"],
                "resources":["catalog",{"name":"meta","types":["anime","movie","series"],"idPrefixes":["kitsu:"]}],
                "catalogs":[{"type":"anime","id":"kitsu-anime-trending","name":"Anime","extra":[{"name":"search","isRequired":false},{"name":"skip","isRequired":false}]}],
                "bootstrap":true
            }),
        ),
    ]
}

/// Only established namespace formats cross addon boundaries. No anime/IMDb inference.
pub(crate) fn identity(kind: &str, id: &str, addon: &str) -> String {
    let head = id.split(':').next().unwrap_or(id);
    let imdb = head
        .strip_prefix("tt")
        .is_some_and(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()));
    let kitsu = id
        .strip_prefix("kitsu:")
        .and_then(|s| s.split(':').next())
        .is_some_and(|x| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()));
    json!([kind, id, if imdb || kitsu { "" } else { addon }]).to_string()
}

#[derive(Clone, Debug)]
pub(crate) struct Media {
    pub key: String,
    pub kind: String,
    pub id: String,
    pub addon: String,
    pub meta: Value,
    pub saved: bool,
    pub watched: bool,
    pub video_watched: bool,
    pub position: i64,
    pub duration: i64,
    pub watched_ms: i64,
    pub liked: i64,
    pub video_id: Option<String>,
    /// What it stands at was played after it had been watched: it is being watched again.
    pub again: bool,
    /// The same, whether that video came to its end once more or not: the ones after it are being
    /// watched again too.
    pub anew: bool,
    /// Episodes of it that are marked, or were played through.
    pub seen_videos: i64,
}

/// What belongs to the viewer and not to the catalogue: never read from stored metadata, where a
/// title sent back as it was answered had left it.
const STATE_FIELDS: [&str; 14] = [
    "library",
    "saved",
    "watched",
    "video_watched",
    "position_ms",
    "duration_ms",
    "watched_ms",
    "liked",
    "video_id",
    "again",
    "anew",
    "seen_videos",
    "seen",
    "reason",
];

/// Whether so much was reached that a video is over: only its credits are left.
pub(crate) fn at_end(position: i64, duration: i64) -> bool {
    duration > 0 && position.saturating_mul(10) >= duration.saturating_mul(9)
}
/// The same for a mark from before marks had a time: it was given from four fifths on.
fn at_old_end(position: i64, duration: i64) -> bool {
    duration > 0 && position.saturating_mul(5) >= duration.saturating_mul(4)
}

/// A video's own record as the app gets it. `again`: it was watched, and is under way once more:
/// the place in it is newer than its mark and short of its end.
pub(crate) fn video_value(id: &str, video: &Video) -> Value {
    let (position, duration) = (video.position, video.duration);
    let over = match video.mark_at {
        Some(mark) => video.place_time() <= mark || at_end(position, duration),
        None => at_old_end(position, duration),
    };
    json!({"video_id":id,"position_ms":position,"duration_ms":duration,"watched_ms":video.watched_ms,
        "watched":video.watched,"again":video.watched && position > 0 && !over})
}

impl Media {
    /// Nothing of it was finished or asked for by the viewer: a title only the catalogue wrote.
    pub fn is_seen(&self) -> bool {
        self.watched || self.watched_ms >= 60_000 || self.seen_videos > 0
    }

    pub fn value(&self) -> Value {
        self.clone().into_value()
    }

    /// The title as the app gets it: what its add-on says, and the viewer's state.
    pub fn into_value(self) -> Value {
        let mut v = if self.meta.is_object() {
            self.meta
        } else {
            json!({})
        };
        let o = v.as_object_mut().unwrap();
        for field in STATE_FIELDS {
            o.remove(field);
        }
        o.insert("id".into(), json!(self.id));
        o.insert("type".into(), json!(self.kind));
        o.insert("addon_url".into(), json!(self.addon));
        o.insert("library".into(), json!(self.saved));
        o.insert("watched".into(), json!(self.watched));
        o.insert("video_watched".into(), json!(self.video_watched));
        o.insert("position_ms".into(), json!(self.position));
        o.insert("duration_ms".into(), json!(self.duration));
        o.insert("watched_ms".into(), json!(self.watched_ms));
        o.insert("liked".into(), json!(self.liked));
        if self.again {
            o.insert("again".into(), json!(true));
        }
        if self.anew {
            o.insert("anew".into(), json!(true));
        }
        if self.seen_videos > 0 {
            o.insert("seen_videos".into(), json!(self.seen_videos));
        }
        if let Some(id) = &self.video_id {
            o.insert("video_id".into(), json!(id));
        }
        v
    }
}
/// What of a title's details weighs the most: its episodes, some hundred bytes each. Lists that only need the
/// title leave these out: they are a text of their own in the store.
const BULKY: [&str; 4] = ["videos", "links", "trailers", "trailerStreams"];

/// The title with its state, and with `meta` of what is said of it.
fn media(tables: &Tables, key: &str, title: &Title, meta: Value) -> Media {
    let video = title.video.as_deref().and_then(|id| tables.video(key, id));
    let (position, duration) = (title.position, title.duration);
    let video_watched = video.is_some_and(|v| v.watched);
    // Played after the mark was given: of a film's own mark, and of the video's.
    let after = |at: Option<i64>, mark: Option<i64>| at.zip(mark).is_some_and(|(at, m)| at > m);
    let place = title.place_at.unwrap_or(title.updated);
    let film = title.watched && title.kind == "movie";
    let mark = video.and_then(|v| v.mark_at);
    let video_place = video.map(Video::place_time);
    let again = (film || video_watched)
        && position > 0
        && !at_end(position, duration)
        && (!film || after(Some(place), title.watched_at))
        && (!video_watched || after(video_place, mark));
    // (A video goes on being played for a while after its mark: its credits, a pause in them.)
    const ANOTHER_DAY: i64 = 6 * 3600;
    let anew = video_watched
        && position > 0
        && mark
            .zip(video_place)
            .is_some_and(|(mark, place)| place - mark > ANOTHER_DAY);
    Media {
        key: key.to_owned(),
        kind: title.kind.clone(),
        id: title.id.clone(),
        addon: title.addon.clone(),
        meta,
        saved: title.saved,
        watched: title.watched,
        video_watched,
        position,
        duration,
        watched_ms: title.watched_ms,
        liked: title.liked,
        video_id: title.video.clone(),
        again,
        anew,
        seen_videos: tables.videos_of(key).filter(|(_, v)| v.watched).count() as i64,
    }
}
/// A long text that is an object. (What cannot be read is nothing: a title shows without it, and its add-on is
/// asked again.)
fn object(rows: &impl Rows, text: Option<&Text>) -> Map<String, Value> {
    let read = text.and_then(|text| rows.read(text).ok());
    let value = read.and_then(|text| serde_json::from_str(&text).ok());
    match value {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    }
}
/// What is said of a title, without what weighs the most; and all of it.
fn short_details(rows: &impl Rows, title: &Title) -> Value {
    Value::Object(object(rows, title.details.short.as_ref()))
}
pub(crate) fn whole_details(rows: &impl Rows, title: &Title) -> Value {
    let mut all = object(rows, title.details.short.as_ref());
    all.extend(object(rows, title.details.rest.as_ref()));
    Value::Object(all)
}
/// What is said of a title as it is written: its two texts, and the collections it is of.
#[derive(Debug, PartialEq)]
pub(crate) struct Written {
    pub short: String,
    pub rest: Option<String>,
    pub sagas: [Option<String>; 3],
}
impl Written {
    fn of(mut details: Map<String, Value>) -> Self {
        let sagas = RELATIONSHIP_FIELDS.map(|field| saga(&details.get(field)?["id"]));
        let bulky = BULKY
            .iter()
            .filter_map(|field| details.remove_entry(*field));
        let rest: Map<String, Value> = bulky.collect();
        Self {
            short: Value::Object(details).to_string(),
            rest: (!rest.is_empty()).then(|| Value::Object(rest).to_string()),
            sagas,
        }
    }
    /// The same from one text, as earlier versions kept it: parted, and not read.
    pub fn parted(text: &str) -> Self {
        let Some(fields) = fields(text) else {
            // (What is no object is nothing: so it was shown, too.)
            return Self::of(Map::new());
        };
        let (rest, short): (Vec<_>, Vec<_>) =
            fields.iter().partition(|(name, _)| BULKY.contains(name));
        let object = |fields: Vec<&(&str, &str)>| {
            let fields = fields
                .iter()
                .map(|(name, value)| format!("\"{name}\":{value}"));
            format!("{{{}}}", fields.collect::<Vec<_>>().join(","))
        };
        let sagas = RELATIONSHIP_FIELDS.map(|field| {
            let (_, named) = fields.iter().rfind(|(name, _)| *name == field)?;
            saga(&serde_json::from_str::<Value>(named).ok()?["id"])
        });
        Self {
            short: object(short),
            rest: (!rest.is_empty()).then(|| object(rest)),
            sagas,
        }
    }
}
/// The id of a collection: add-ons send it as text or as a plain number (TMDB).
fn saga(id: &Value) -> Option<String> {
    match id {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The titles whose keys these are, latest first, each with `details`.
fn listed<'t>(
    store: &Store,
    titles: impl Iterator<Item = (&'t String, &'t Title)>,
    details: fn(&Store, &Title) -> Value,
) -> Vec<Media> {
    let mut titles: Vec<_> = titles.collect();
    titles.sort_unstable_by(|(a, one), (b, two)| two.updated.cmp(&one.updated).then(a.cmp(b)));
    let all = titles.into_iter();
    all.map(|(key, title)| media(store.tables(), key, title, details(store, title)))
        .collect()
}

/// Everything watched or started, latest first, each with when it was last seen (unix seconds).
/// Without the episode lists: the library has them.
/// (And when something of each was last played, 0 for one that was only ever marked.)
pub(crate) fn history(store: &Store, limit: usize) -> Vec<(Media, i64, i64)> {
    let tables = store.tables();
    let mut seen = Vec::new();
    for (key, title) in &tables.titles {
        // Something of it is watched or was started: its own row says so, or one of its episodes.
        let viewed = || {
            tables
                .videos_of(key)
                .map(|(_, v)| v)
                .filter(|v| v.is_viewed())
        };
        let last = viewed().map(|v| v.updated).max();
        if last.is_none() && !title.watched && !title.is_begun() {
            continue;
        }
        let played = viewed().filter(|v| v.position > 0 || v.watched_ms > 0);
        let played = played.map(Video::place_time).max().unwrap_or(0);
        seen.push((last.unwrap_or(title.updated), key, title, played));
    }
    seen.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let latest = seen.into_iter().take(limit);
    let whole = latest.map(|(seen, key, title, played)| {
        let meta = short_details(store, title);
        (media(tables, key, title, meta), seen, played)
    });
    whole.collect()
}

/// Recommendation/collection input: every history row plus the most recently
/// seen catalog rows, not the whole (up to 10k-row) metadata cache.
const PERSONAL_CANDIDATES: usize = 1500;
/// Whether a title is somebody's: with a state of its own, or with an episode that was watched.
fn is_own(tables: &Tables, key: &str, title: &Title) -> bool {
    title.is_yours() || tables.videos_of(key).any(|(_, v)| v.watched)
}
pub(crate) fn personal_media(store: &Store) -> Vec<Media> {
    let tables = store.tables();
    let mut latest: Vec<_> = tables.titles.iter().collect();
    latest.sort_unstable_by(|(a, one), (b, two)| two.updated.cmp(&one.updated).then(a.cmp(b)));
    let some = latest.into_iter().enumerate();
    let some =
        some.filter(|(i, (key, title))| *i < PERSONAL_CANDIDATES || is_own(tables, key, title));
    listed(store, some.map(|(_, title)| title), short_details)
}

pub(crate) fn library(store: &Store) -> Vec<Media> {
    let tables = store.tables();
    let own = tables.titles.iter();
    let own = own.filter(|(key, title)| is_own(tables, key, title));
    listed(store, own, whole_details)
}

/// The other titles of this one's collection, where its add-on names one: (its name, the titles).
pub(crate) fn franchise(store: &Store, key: &str) -> Option<(String, Vec<Media>)> {
    let tables = store.tables();
    let title = tables.titles.get(key)?;
    let details = short_details(store, title);
    for (i, field) in RELATIONSHIP_FIELDS.iter().enumerate() {
        let (Some(id), Some(name)) = (&title.sagas[i], details[field]["name"].as_str()) else {
            continue;
        };
        let same = |other: &Title| {
            other.kind == title.kind
                && other.addon == title.addon
                && other.sagas[i].as_ref() == Some(id)
        };
        let all = tables
            .titles
            .iter()
            .filter(|(_, title)| same(title))
            .take(100);
        let titles: Vec<Media> = all
            .map(|(key, title)| media(tables, key, title, short_details(store, title)))
            .collect();
        if titles.len() > 1 {
            return Some((name.to_owned(), titles));
        }
    }
    None
}

pub(crate) fn media_item(rows: &impl Rows, key: &str) -> Option<Media> {
    let title = rows.tables().titles.get(key)?;
    Some(media(rows.tables(), key, title, whole_details(rows, title)))
}
/// Every title of this kind with this id, whichever add-on it is from, with its key.
pub(crate) fn titles_of<'t>(
    tables: &'t Tables,
    kind: &str,
    id: &str,
) -> impl Iterator<Item = (&'t String, &'t Title)> {
    // (A key is what `identity` writes: those of one id lie together, whatever their add-on.)
    let mut first = json!([kind, id]).to_string();
    first.pop();
    first.push(',');
    let from = tables.titles.range(first.clone()..);
    from.take_while(move |(key, _)| key.starts_with(&first))
}
/// Explicit mutation (library, progress, sync, migration): the supplied source is authoritative.
pub(crate) fn upsert_meta(
    change: &mut Change,
    kind: &str,
    id: &str,
    addon: &str,
    value: &Value,
) -> Result<String> {
    upsert_meta_with(change, kind, id, addon, value, false)
}

const RELATIONSHIP_FIELDS: [&str; 3] = ["collection", "belongsToCollection", "franchise"];

/// `passive` is catalog/search caching: it refreshes what it knows but must never
/// re-attribute a row the user has history on to another addon, nor strip or
/// overwrite its addon-supplied relationships.
fn upsert_meta_with(
    change: &mut Change,
    kind: &str,
    id: &str,
    addon: &str,
    value: &Value,
    passive: bool,
) -> Result<String> {
    let key = identity(kind, id, addon);
    let old = change.tables().titles.get(&key).cloned();
    let empty = value.as_object().is_some_and(Map::is_empty);
    if empty && old.is_some() {
        // Empty metadata is a merge of no fields, NOT a request to clear metadata
        // or replace its source. Avoid reading/rewriting the old JSON on progress.
        return Ok(key);
    }
    let history = old.as_ref().is_some_and(Title::is_yours);
    let protected = passive && history;
    let foreign = old.as_ref().is_some_and(|title| title.addon != addon);
    let replace_source = foreign
        && !protected
        && value
            .as_object()
            .is_some_and(|object| object.keys().any(|key| key != "id" && key != "type"));
    // What is stored now, to skip a write that would change nothing.
    let read = |text: Option<Text>| text.map(|text| change.read(&text).unwrap_or_default());
    let details = old.as_ref().map(|title| title.details).unwrap_or_default();
    let stored = (read(details.short), read(details.rest));
    let object = |text: &Option<String>| -> Map<String, Value> {
        let text = text.as_deref().unwrap_or("{}");
        serde_json::from_str(text).unwrap_or_default()
    };
    let mut merged = object(&stored.0);
    merged.extend(object(&stored.1));
    // What an earlier version kept of the viewer's state among a title's own data.
    for field in STATE_FIELDS {
        merged.remove(field);
    }
    if replace_source {
        // Explicit relationships belong to their supplying addon, not an ID alone.
        for field in RELATIONSHIP_FIELDS {
            merged.remove(field);
        }
    }
    let mut size = serde_json::to_vec(&merged)?.len();
    for (k, v) in value.as_object().into_iter().flatten() {
        if v.is_null() || STATE_FIELDS.contains(&k.as_str()) {
            continue;
        }
        // A foreign addon's relationships never attach to a protected row's source.
        if protected && foreign && RELATIONSHIP_FIELDS.contains(&k.as_str()) {
            continue;
        }
        // Bound the durable row: keep the fields that fit, drop the rest.
        let new_bytes = serde_json::to_vec(v)?.len();
        let next_size = if let Some(previous) = merged.get(k) {
            // A replacement changes the value cost, not the key or separators.
            size.saturating_sub(serde_json::to_vec(previous)?.len())
                .saturating_add(new_bytes)
        } else {
            size.saturating_add(
                serde_json::to_vec(k)?.len() + 1 + new_bytes + usize::from(!merged.is_empty()),
            )
        };
        if next_size > META_BUDGET_BYTES {
            continue;
        }
        size = next_size;
        merged.insert(k.clone(), v.clone());
    }
    let mut merged = Value::Object(merged);
    strip_streams(&mut merged);
    merged["id"] = json!(id);
    merged["type"] = json!(kind);
    let Value::Object(merged) = merged else {
        unreachable!("it was an object");
    };
    let Written { short, rest, sagas } = Written::of(merged);
    let now = now();
    let same = stored.0.as_deref() == Some(&short) && stored.1 == rest;
    if old.is_some() && !replace_source && same {
        // A catalog re-fetch of unchanged metadata: nothing is written and nothing changes for sync. A row
        // without history still counts as recently seen for eviction, refreshed at most hourly.
        if let Some(title) = change.title(&key) {
            if !history && title.updated < now - RECENCY_REFRESH_SECS {
                title.updated = now;
            }
        }
        return Ok(key);
    }
    let mut title = old.unwrap_or_else(|| Title {
        kind: kind.to_owned(),
        id: id.to_owned(),
        addon: addon.to_owned(),
        ..Title::default()
    });
    if replace_source {
        title.addon = addon.to_owned();
    }
    // Recency for cache eviction. Rows with history keep their activity time.
    if !history {
        title.updated = now;
    }
    title.sagas = sagas;
    change.put_title(&key, title, Some(&short), rest.as_deref());
    Ok(key)
}
/// Whether the title has state of its own, and when that last changed: 0 for a title only the
/// catalogue wrote. (A clearing is remembered even once the cache has dropped the title's row.)
pub(crate) fn title_state(tables: &Tables, key: &str) -> (bool, i64) {
    match tables.titles.get(key).filter(|title| title.is_yours()) {
        Some(title) => (true, title.updated),
        None => (false, tables.cleared.get(key).copied().unwrap_or(0)),
    }
}

/// When a title's marks (saved, liked, watched) and the place in it last changed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Times {
    pub marks: i64,
    pub place: i64,
}
impl Times {
    fn last(self) -> i64 {
        self.marks.max(self.place)
    }
}

/// Whether the title has state of its own, and the times of its two halves.
pub(crate) fn title_times(tables: &Tables, key: &str) -> (bool, Times) {
    let (history, last) = title_state(tables, key);
    let title = tables.titles.get(key);
    let times = Times {
        marks: title.and_then(|title| title.marks_at).unwrap_or(last),
        place: title.and_then(|title| title.place_at).unwrap_or(last),
    };
    (history, times)
}

/// Before a title changes: its halves get the times they had so far, so that the one that does
/// not change keeps its own.
pub(crate) fn settle_times(change: &mut Change, key: &str) {
    let (_, times) = title_times(change.tables(), key);
    if let Some(title) = change.title(key) {
        title.marks_at = Some(times.marks);
        title.place_at = Some(times.place);
    }
}

/// When the title or one of its videos last changed: a new change is stamped after it.
pub(crate) fn last_change(tables: &Tables, key: &str) -> i64 {
    let videos = tables.videos_of(key).map(|(_, v)| v.updated).max();
    title_state(tables, key).1.max(videos.unwrap_or(0))
}

/// The time for a change made here. Always after the title's last one: a row taken from a device
/// whose clock is a little ahead would otherwise beat it. A last change beyond the allowed skew
/// is a broken clock's, and is not followed.
pub(crate) fn change_time(last: i64) -> i64 {
    let now = now();
    now.max(last.saturating_add(1).min(now + MAX_REMOTE_SKEW_SECS))
}

/// The time measured in all videos of a title together.
pub(crate) fn measured(tables: &Tables, key: &str) -> i64 {
    tables.videos_of(key).map(|(_, v)| v.watched_ms).sum()
}

/// What of a title's metadata names and shows it on another device: the rest comes back from its
/// add-on.
const SYNCED: [&str; 11] = [
    "name",
    "poster",
    "background",
    "logo",
    "releaseInfo",
    "year",
    "genres",
    "imdbRating",
    "runtime",
    "imdb_id",
    "description",
];
/// That, and of its episodes their numbers and dates.
fn synced_details(rows: &impl Rows, title: &Title) -> Value {
    let mut all = object(rows, title.details.short.as_ref());
    if all.is_empty() {
        return json!({});
    }
    let mut out = Map::new();
    for field in SYNCED {
        out.insert(field.into(), all.remove(field).unwrap_or_default());
    }
    let mut rest = object(rows, title.details.rest.as_ref());
    let episode = |e: &Value| {
        let released = e["released"].as_str();
        json!({"id":e["id"],"season":e["season"],"episode":e["episode"],
            "released":released.map(|day| day.chars().take(10).collect::<String>())})
    };
    let videos = match rest.remove("videos") {
        Some(Value::Array(videos)) => {
            let episodes = videos.iter().filter(|e| e.is_object());
            Value::Array(episodes.map(episode).collect())
        }
        _ => Value::Null,
    };
    out.insert("videos".into(), videos);
    Value::Object(out)
}

/// Sync between devices: the titles and per-video records changed after the caller's per-table
/// cursors (seconds), oldest first, so the app can upload independently paged batches without a
/// newer playback row skipping unread media rows. A title without history is listed only when it
/// lost its marks, with that time: its row's own is when a catalogue last showed it, which is no
/// change of yours.
pub(crate) fn sync_changes(store: &Store, req: &Value) -> Value {
    let since = req["since"].as_i64().unwrap_or(0);
    let media_since = req["media_since"].as_i64().unwrap_or(since);
    let media_after_key = req["media_after_key"].as_str();
    let playback_since = req["playback_since"].as_i64().unwrap_or(since);
    let playback_after =
        (req["playback_after_media"].as_str()).zip(req["playback_after_video"].as_str());

    // What names a title on another device.
    const TITLE_FIELDS: [&str; 3] = ["name", "poster", "releaseInfo"];
    const MEDIA_LIMIT: usize = 5000;
    const PLAYBACK_LIMIT: usize = 20000;

    let tables = store.tables();
    // Only what a title is called and looks like, and its episodes' numbers and dates, goes to
    // another device: the rest (synopses, pictures of every episode, cast) is not sent.
    let title_row = |key: &str, title: &Title, at: i64| -> Value {
        let history = title.is_yours();
        let meta = match history {
            true => synced_details(store, title),
            false => json!({}),
        };
        json!({"key":key,"type":title.kind,"id":title.id,"addon_url":title.addon,
            "meta":meta,"saved":title.saved,"watched":title.watched,"position_ms":title.position,
            "duration_ms":title.duration,"watched_ms":title.watched_ms,"liked":title.liked,
            "video_id":title.video,"updated":at,"history":history,
            "marks_at":title.marks_at.unwrap_or(at),"place_at":title.place_at.unwrap_or(at),
            "watched_at":title.watched_at,"deleted_at":tables.forgotten.get(key)})
    };
    let mut changed: Vec<(i64, &String, &Title)> = Vec::new();
    for (key, title) in &tables.titles {
        let at = match title.is_yours() {
            true => Some(title.updated),
            false => tables.cleared.get(key).copied(),
        };
        let after = media_after_key.is_some_and(|after| key.as_str() > after);
        if let Some(at) = at.filter(|at| *at > media_since || *at == media_since && after) {
            changed.push((at, key, title));
        }
    }
    changed.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let media_more = changed.len() >= MEDIA_LIMIT;
    changed.truncate(MEDIA_LIMIT);
    // Rows that a merge made here and the other side has not seen, whenever they changed.
    let titles: HashSet<&String> = changed.iter().map(|(_, key, _)| *key).collect();
    let mut media: Vec<Value> = (changed.iter())
        .map(|(at, key, title)| title_row(key, title, *at))
        .collect();
    for named in req["also_media"].as_array().into_iter().flatten() {
        let Some(key) = named_key(named).filter(|k| !titles.contains(k)) else {
            continue;
        };
        if let Some(title) = tables.titles.get(&key) {
            let at = title_state(tables, &key).1;
            let mut row = title_row(&key, title, at);
            // (A half without a time of its own has the row's.)
            row["marks_at"] = json!(title.marks_at.unwrap_or(title.updated));
            row["place_at"] = json!(title.place_at.unwrap_or(title.updated));
            media.push(row);
        }
    }

    let video_row = |key: &str, id: &str, video: &Video| -> Option<Value> {
        let title = tables.titles.get(key)?;
        Some(
            json!({"key":key,"type":title.kind,"id":title.id,"addon_url":title.addon,
            "video_id":id,"position_ms":video.position,"duration_ms":video.duration,
            "watched_ms":video.watched_ms,"watched":video.watched,"updated":video.updated,
            "mark_at":video.mark_time(),"place_at":video.place_time()}),
        )
    };
    let mut changed: Vec<(i64, &String, &String, &Video)> = Vec::new();
    for (key, videos) in &tables.videos {
        for (id, video) in videos {
            let after = playback_after.is_some_and(|after| (key.as_str(), id.as_str()) > after);
            let at = video.updated;
            if at > playback_since || at == playback_since && after {
                changed.push((at, key, id, video));
            }
        }
    }
    changed.sort_unstable_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
    let playback_more = changed.len() >= PLAYBACK_LIMIT;
    changed.truncate(PLAYBACK_LIMIT);
    let videos: HashSet<(&String, &String)> =
        changed.iter().map(|(_, key, id, _)| (*key, *id)).collect();
    let mut playback: Vec<Value> = (changed.iter())
        .filter_map(|(_, key, id, video)| video_row(key, id, video))
        .collect();
    for named in req["also_playback"].as_array().into_iter().flatten() {
        let Some((key, id)) = named_key(named).zip(field(named, "video_id")) else {
            continue;
        };
        if !videos.contains(&(&key, &id)) {
            let video = tables.video(&key, &id);
            playback.extend(video.and_then(|video| video_row(&key, &id, video)));
        }
    }

    // The title of episodes marked on their own isn't listed itself: its name and poster travel
    // with them, or another device would show an "Untitled".
    let mut titles: HashMap<String, Value> = HashMap::new();
    for row in &mut playback {
        let key = row["key"].as_str().unwrap_or_default();
        if !titles.contains_key(key) {
            let unlisted = tables.titles.get(key).filter(|title| !title.is_yours());
            let stored = unlisted.map_or(Value::Null, |title| short_details(store, title));
            let named: Map<String, Value> = TITLE_FIELDS
                .iter()
                .filter_map(|k| Some(((*k).to_owned(), stored.get(*k)?.clone())))
                .collect();
            titles.insert(key.to_owned(), Value::Object(named));
        }
        if let Some(meta) = titles
            .get(key)
            .filter(|m| m["name"].as_str().is_some_and(|n| !n.is_empty()))
        {
            row["meta"] = meta.clone();
        }
    }

    json!({
        "media": media,
        "playback": playback,
        "media_more": media_more,
        "playback_more": playback_more,
        "now": now(),
    })
}

/// The key here of the title a row names (`type`, `id`, `addon_url`).
fn named_key(row: &Value) -> Option<String> {
    let (kind, id) = (field(row, "type")?, field(row, "id")?);
    Some(identity(&kind, &id, row["addon_url"].as_str()?))
}

/// Text of a synced row that names something: present, and no longer than any real one.
fn field(v: &Value, k: &str) -> Option<String> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && s.len() <= 2048)
        .map(str::to_owned)
}
fn number(v: &Value, k: &str) -> i64 {
    v[k].as_i64().unwrap_or(0).max(0)
}

/// The title was forgotten at `at`: what is older than that goes, here too, and older records
/// that still arrive are refused. A half of the title, or an episode, that changed later stays.
/// True when something of it stayed.
fn apply_deletion(change: &mut Change, key: &str, at: i64) -> bool {
    let (history, ours) = title_times(change.tables(), key);
    let known = change.tables().forgotten.get(key).copied();
    change.forget(key, known.map_or(at, |known| known.max(at)));
    change.remove_videos(key, |v| v.updated <= at);
    let (marks, place) = (history && ours.marks > at, history && ours.place > at);
    // Episodes watched or marked after the deletion stay, and with them their title's row.
    let episodes = change.tables().videos_of(key).any(|(_, v)| v.is_viewed());
    if !(marks || place || episodes) {
        change.remove_title(key);
        return false;
    }
    settle_times(change, key);
    if let Some(title) = change.title(key) {
        if !marks {
            (title.saved, title.liked, title.watched) = (false, 0, false);
            (title.watched_at, title.marks_at) = (None, Some(at));
        }
        if !place {
            (title.position, title.duration, title.watched_ms) = (0, 0, 0);
            (title.video, title.place_at) = (None, Some(at));
        }
    }
    if !title_state(change.tables(), key).0 {
        change.clear(key, at);
    }
    true
}

/// What a synced title brings that is not known here: its details fill in what is missing and
/// never replace what its add-on said here, which is fuller (synopses, the episodes' pictures).
fn unknown_details(stored: Option<&Value>, brought: &Value) -> Value {
    let Some(brought) = brought.as_object() else {
        return json!({});
    };
    let empty = Value::Null;
    let stored = stored.unwrap_or(&empty);
    let missing = |v: &Value| match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    };
    let mut out = serde_json::Map::new();
    for (k, v) in brought {
        if missing(&stored[k]) {
            if !v.is_null() {
                out.insert(k.clone(), v.clone());
            }
        } else if k == "videos" {
            // Episodes that came out since: those not in the list yet join it.
            let known: HashSet<&str> = stored[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e["id"].as_str())
                .collect();
            let new: Vec<&Value> = v
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["id"].as_str().is_some_and(|id| !known.contains(id)))
                .collect();
            if !new.is_empty() && !known.is_empty() {
                let all = stored[k].as_array().into_iter().flatten().chain(new);
                out.insert(k.clone(), all.cloned().collect());
            }
        }
    }
    Value::Object(out)
}

/// Another device's changes (as `sync_changes` lists them, `deleted` for a title it forgot).
/// The marks of a title and the place in it are taken each by its own time, and so are an
/// episode's mark and place: whichever changed last wins, and a film that is playing on one
/// device never undoes the heart it was given on another. A row keeps the times it brings, so it
/// is not listed again as a change of this device's. Per-title deletion tombstones block older
/// playback records from resurrecting forgotten titles across page boundaries.
///
/// `again_media` and `again_playback` name the rows (`type`, `id`, `addon_url`, `video_id`) where this device had something newer than
/// the other side: what came of it is to be sent back (`also_media` and `also_playback` of
/// `sync_changes`).
pub(crate) fn sync_apply(store: &mut Store, request: &Value) -> Result<Value> {
    let mut change = store.change();
    let answer = apply_sync(&mut change, request)?;
    change.commit()?;
    Ok(answer)
}
pub(crate) fn apply_sync(tx: &mut Change, request: &Value) -> Result<Value> {
    let mut applied = 0;
    let (mut again_media, mut again_playback) = (Vec::new(), Vec::new());
    // A device with a far-future clock must not lock a row or tombstone against every
    // later honest write: remote times are clamped to a small skew allowance.
    let horizon = now().saturating_add(MAX_REMOTE_SKEW_SECS);
    // A time of the row's own for one half, else its one time for both.
    let said = |v: &Value, k: &str, updated: i64| v[k].as_i64().map_or(updated, |t| t.min(horizon));
    let forgotten = |tx: &Change, key: &str| tx.tables().forgotten.get(key).copied();
    for m in request["media"].as_array().into_iter().flatten() {
        let (Some(kind), Some(id), Some(addon)) = (
            field(m, "type"),
            field(m, "id"),
            m["addon_url"].as_str().map(str::to_owned),
        ) else {
            continue;
        };
        let Some(updated) = m["updated"].as_i64().map(|t| t.min(horizon)) else {
            continue;
        };
        let key = identity(&kind, &id, &addon);
        let name = json!({"type":kind,"id":id,"addon_url":addon});
        if m["deleted"] == true {
            let (history, ours) = title_times(tx.tables(), &key);
            if history && ours.marks >= updated && ours.place >= updated {
                again_media.push(name);
                continue;
            }
            if apply_deletion(tx, &key, updated) {
                again_media.push(name);
            }
            applied += 1;
            continue;
        }
        // The title was removed before it came back: a device that missed the removal hears of it
        // from the title's newer row, and lets go of the episodes from before it.
        if let Some(at) = m["deleted_at"].as_i64().map(|t| t.min(horizon)) {
            if forgotten(tx, &key).is_none_or(|known| known < at) {
                apply_deletion(tx, &key, at);
            }
        }
        let theirs = Times {
            marks: said(m, "marks_at", updated),
            place: said(m, "place_at", updated),
        };
        let (history, ours) = title_times(tx.tables(), &key);
        // An older copy (this device's own last upload, or another device's) never undoes an
        // un-save, un-like or unmark made here since, nor anything removed since.
        let gone = forgotten(tx, &key).unwrap_or(0);
        let marks = theirs.marks > ours.marks.max(gone);
        let place = theirs.place > ours.place.max(gone);
        if ours.marks > theirs.marks || ours.place > theirs.place {
            again_media.push(name);
        }
        if !(marks || place) {
            continue;
        }
        let stored = media_item(tx, &key);
        let details = unknown_details(stored.as_ref().map(|s| &s.meta), &m["meta"]);
        upsert_meta(tx, &kind, &id, &addon, &details)?;
        settle_times(tx, &key);
        let shown = match history {
            true => title_state(tx.tables(), &key).1,
            false => 0,
        };
        if let Some(title) = tx.title(&key) {
            if marks {
                (title.saved, title.watched) = (m["saved"] == true, m["watched"] == true);
                title.liked = m["liked"].as_i64().unwrap_or(0).clamp(-1, 1);
                title.marks_at = Some(theirs.marks);
                let watched_at = m["watched_at"].as_i64().map(|t| t.min(horizon));
                title.watched_at = watched_at.filter(|_| title.watched);
            }
            if place {
                (title.position, title.duration) =
                    (number(m, "position_ms"), number(m, "duration_ms"));
                title.watched_ms = number(m, "watched_ms");
                title.video = m["video_id"].as_str().map(str::to_owned);
                title.place_at = Some(theirs.place);
            }
        }
        let (_, now) = title_times(tx.tables(), &key);
        if let Some(title) = tx.title(&key) {
            title.updated = now.last().max(shown);
        }
        if !title_state(tx.tables(), &key).0 {
            tx.clear(&key, now.last());
        }
        applied += 1;
    }
    for p in request["playback"].as_array().into_iter().flatten() {
        let (Some(kind), Some(id), Some(addon), Some(video)) = (
            field(p, "type"),
            field(p, "id"),
            p["addon_url"].as_str().map(str::to_owned),
            field(p, "video_id"),
        ) else {
            continue;
        };
        let Some(updated) = p["updated"].as_i64().map(|t| t.min(horizon)) else {
            continue;
        };
        let key = identity(&kind, &id, &addon);
        if forgotten(tx, &key).is_some_and(|t| t >= updated) {
            continue;
        }
        let (their_mark, their_place) = (said(p, "mark_at", updated), said(p, "place_at", updated));
        let ours = tx.tables().video(&key, &video).cloned();
        // A video not known here is taken whatever its times say.
        let (our_mark, our_place) =
            (ours.as_ref()).map_or((-1, -1), |v| (v.mark_time(), v.place_time()));
        let (mark, place) = (their_mark > our_mark, their_place > our_place);
        if our_mark > their_mark || our_place > their_place {
            again_playback.push(json!({"type":kind,"id":id,"addon_url":addon,"video_id":video}));
        }
        if !(mark || place) {
            continue;
        }
        let stored = media_item(tx, &key);
        let details = unknown_details(stored.as_ref().map(|s| &s.meta), &p["meta"]);
        let key = upsert_meta(tx, &kind, &id, &addon, &details)?;
        let is_new = ours.is_none();
        let mut now = ours.unwrap_or_default();
        (now.mark_at, now.place_at) = (Some(now.mark_time()), Some(now.place_time()));
        if mark {
            (now.watched, now.mark_at) = (p["watched"] == true, Some(their_mark));
        }
        if place {
            (now.position, now.duration) = (number(p, "position_ms"), number(p, "duration_ms"));
            (now.watched_ms, now.place_at) = (number(p, "watched_ms"), Some(their_place));
        }
        let last = now.mark_time().max(now.place_time());
        now.updated = last.max(if is_new { updated } else { 0 });
        tx.put_video(&key, &video, now);
        applied += 1;
    }
    Ok(json!({"applied":applied,"again_media":again_media,"again_playback":again_playback}))
}
pub(crate) fn cache_metas(
    change: &mut Change,
    body: &Value,
    kind: &str,
    addon: &str,
) -> Result<()> {
    let listed = body
        .get("metas")
        .and_then(Value::as_array)
        .into_iter()
        .flat_map(|metas| metas.iter().take(2000));
    let single = body.get("meta").filter(|m| m.is_object());
    for meta in listed.chain(single) {
        if let Some(id) = meta.get("id").and_then(Value::as_str) {
            let kind = meta.get("type").and_then(Value::as_str).unwrap_or(kind);
            upsert_meta_with(change, kind, id, addon, meta, true)?;
        }
    }
    Ok(())
}

/// Inline video streams may contain bearer URLs; only non-stream metadata reaches disk.
pub(crate) fn strip_streams(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("streams");
            for value in object.values_mut() {
                strip_streams(value);
            }
        }
        Value::Array(array) => {
            for value in array {
                strip_streams(value);
            }
        }
        _ => {}
    }
}

pub(crate) fn contains_streams(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            object.contains_key("streams") || object.values().any(contains_streams)
        }
        Value::Array(array) => array.iter().any(contains_streams),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Data;

    /// Changes the store by hand, or by what is asked of it here.
    fn change<T>(store: &mut Store, with: impl FnOnce(&mut Change) -> T) -> T {
        let mut change = store.change();
        let done = with(&mut change);
        change.commit().unwrap();
        done
    }
    fn cache(store: &mut Store, body: &Value, addon: &str) {
        change(store, |change| cache_metas(change, body, "movie", addon)).unwrap();
    }

    #[test]
    fn metadata_merge_refreshes_eviction_time_only_without_history() {
        let data = Data::new();
        let mut store = open(&data.0).unwrap();
        let addon = "https://v3-cinemeta.strem.io/manifest.json";
        let [seen, saved] = change(&mut store, |change| {
            let keys = ["tt1", "tt2"]
                .map(|id| upsert_meta(change, "movie", id, addon, &json!({"name":"A"})).unwrap());
            change.title(&keys[1]).unwrap().saved = true;
            for key in &keys {
                change.title(key).unwrap().updated = 1;
            }
            keys
        });
        change(&mut store, |change| {
            for id in ["tt1", "tt2"] {
                upsert_meta(change, "movie", id, addon, &json!({"name":"B"})).unwrap();
            }
        });
        let updated = |key: &str| store.tables().titles[key].updated;
        assert!(
            updated(&seen) > 1,
            "catalog row must count as recently seen"
        );
        assert_eq!(updated(&saved), 1, "history order must not change");
    }

    #[test]
    fn unchanged_catalog_metadata_is_not_rewritten() {
        let data = Data::new();
        let mut store = open(&data.0).unwrap();
        let addon = "https://a.test/manifest.json";
        let body = json!({"metas":[{"id":"tt1","type":"movie","name":"Film"}]});
        cache(&mut store, &body, addon);
        let key = identity("movie", "tt1", addon);
        let recent = now() - 10;
        change(&mut store, |change| {
            change.title(&key).unwrap().updated = recent;
        });
        let file = || std::fs::read(data.0.join(crate::store::NAME)).unwrap();
        let before = file();
        cache(&mut store, &body, addon);
        assert!(file() == before, "an identical re-fetch writes nothing");
        assert_eq!(store.tables().titles[&key].updated, recent);
        // A stale recency is still refreshed so eviction keeps seen titles.
        change(&mut store, |change| change.title(&key).unwrap().updated = 1);
        cache(&mut store, &body, addon);
        assert!(store.tables().titles[&key].updated > 1);
        // Changed metadata is written.
        let changed = json!({"metas":[{"id":"tt1","type":"movie","name":"Film 2"}]});
        cache(&mut store, &changed, addon);
        assert_eq!(media_item(&store, &key).unwrap().meta["name"], "Film 2");
    }

    #[test]
    fn passive_catalog_cache_never_reattributes_or_strips_history_rows() {
        let data = Data::new();
        let mut store = open(&data.0).unwrap();
        let a = "https://a.test/manifest.json";
        let b = "https://b.test/manifest.json";
        let collection = json!({"id":"c1","name":"Saga"});
        let [saved, seen] = change(&mut store, |change| {
            // Saved with relationships supplied by addon A (explicit mutation).
            let film = json!({"name":"Film","collection":collection});
            let saved = upsert_meta(change, "movie", "tt1", a, &film).unwrap();
            change.title(&saved).unwrap().saved = true;
            // A history-free row from A that B's catalog also lists.
            let film = json!({"name":"Seen","collection":collection});
            [
                saved,
                upsert_meta(change, "movie", "tt2", a, &film).unwrap(),
            ]
        });
        // Another addon's catalog lists the same IMDb ids with different data.
        let body = json!({"metas":[
            {"id":"tt1","type":"movie","name":"Film (B)","collection":{"id":"other","name":"Other"}},
            {"id":"tt2","type":"movie","name":"Seen (B)"}
        ]});
        cache(&mut store, &body, b);
        let film = media_item(&store, &saved).unwrap();
        assert_eq!(film.addon, a, "history row keeps its source");
        assert_eq!(
            film.meta["collection"], collection,
            "relationships are not stripped or replaced"
        );
        assert_eq!(
            film.meta["name"], "Film (B)",
            "non-relationship metadata still refreshes"
        );
        // A row with no history is still re-attributed by a passive refresh.
        let film = media_item(&store, &seen).unwrap();
        assert_eq!(film.addon, b);
        assert!(film.meta.get("collection").is_none());
        // An explicit mutation still switches the source of a history row.
        change(&mut store, |change| {
            upsert_meta(change, "movie", "tt1", b, &json!({"name":"Film"})).unwrap();
        });
        assert_eq!(media_item(&store, &saved).unwrap().addon, b);
    }
}
