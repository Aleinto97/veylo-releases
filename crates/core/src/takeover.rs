//! What SQLite kept becomes the store's, once: Veylo's library was a file of its until 0.35. That file stays as
//! it is. Whoever goes back to such a version for a while finds it there; what is changed in it then comes
//! over as well, as from another device.

use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use crate::db::{self, Written};
use crate::store::sqlite::{Cell, Database, Unreadable};
use crate::store::{check_file, Installed, Store, Text, Title, Video};

/// What it was called.
const NAME: &str = "core.sqlite3";

/// How much of the old file is taken over.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Wanted {
    All,
    /// Not what only the catalogues know, nor their answers: for where there is no room for that.
    Yours,
}

/// Takes over what is in the old file into a store that has nothing. Says whether there was something.
pub(crate) fn take_over(store: &mut Store, folder: &Path, wanted: Wanted) -> Result<bool> {
    let path = folder.join(NAME);
    let looks = looks(&path).unwrap_or_default();
    let Some(mut old) = Old::open(&path)? else {
        return Ok(false);
    };
    old.write(store, wanted)?;
    old.compare(store, wanted)?;
    if wanted == Wanted::All {
        // (Without them everything is asked for again: no reason to be without the rest.)
        if let Err(e) = old.bring_answers(store) {
            eprintln!("veylo-core: answers kept from add-ons stay behind: {e}");
        }
    }
    let origin = origin(&looks, sum(&path)?, &old.addons);
    let mut change = store.change();
    change.set_origin(Some(origin));
    change.commit()?;
    Ok(true)
}
/// The old file is another one than was taken over: a version from before the store went on with it.
pub(crate) fn catch_up(store: &mut Store, folder: &Path) -> Result<()> {
    let path = folder.join(NAME);
    let known = store.tables().origin.as_deref();
    let known = known.and_then(|known| serde_json::from_str::<Value>(known).ok());
    let mut known = known.unwrap_or_default();
    let Some(looks) = looks(&path).filter(|looks| known["looks"] != **looks) else {
        return Ok(());
    };
    let sum = sum(&path)?;
    let origin = if known["sum"] == written(sum) {
        // (The same file, somewhere else.)
        known["looks"] = json!(looks);
        known.to_string()
    } else {
        let mut old = Old::open(&path)?;
        if let Some(old) = &mut old {
            old.merge(store, &known["addons"])?;
        }
        origin(&looks, sum, &old.map(|old| old.addons).unwrap_or_default())
    };
    let mut change = store.change();
    change.set_origin(Some(origin));
    change.commit()
}
/// What is kept of the old file, to know it again: how it looks from outside, what proves it, and which
/// add-ons it had.
fn origin(looks: &str, sum: u64, addons: &[(String, Installed)]) -> String {
    let addons: Vec<&String> = addons.iter().map(|(url, _)| url).collect();
    json!({"looks":looks,"sum":written(sum),"addons":addons}).to_string()
}
fn written(sum: u64) -> String {
    format!("{sum:016x}")
}
/// How long the file and its log are, when each last changed, and what proves its beginning, where SQLite
/// counts its changes. (A clock may stand still for a while: Windows' does for a sixtieth of a second, that of
/// some file systems for two.)
fn looks(path: &Path) -> Option<String> {
    let of = |path: &Path| {
        let there = std::fs::metadata(path).ok()?;
        let at = there.modified().ok();
        let at = at.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
        let at = at.unwrap_or_default().as_nanos();
        let begins = written(check_file(path, 0, 4096).ok()?);
        Some(format!("{}@{at} {begins}", there.len()))
    };
    let log = of(&beside(path)).unwrap_or_default();
    Some(format!("{} {log}", of(path)?))
}
fn sum(path: &Path) -> Result<u64> {
    let sum = check_file(path, 0, u64::MAX)?;
    Ok(check_file(&beside(path), sum, u64::MAX).unwrap_or(sum))
}
/// SQLite's log of a file.
fn beside(path: &Path) -> PathBuf {
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    log.into()
}

type Videos = BTreeMap<String, BTreeMap<String, Video>>;
/// The old tables, but for what weighs the most: titles with what is said of them, and answers, are read some at
/// a time.
struct Old {
    db: Database,
    addons: Vec<(String, Installed)>,
    videos: Videos,
    forgotten: Times,
    cleared: Times,
    /// It is damaged: rows of it cannot be read, or are there twice.
    odd: bool,
}
/// When something was done to a title.
type Times = BTreeMap<String, i64>;
struct OldTitle {
    key: String,
    title: Title,
    /// What is said of it.
    meta: String,
}
impl OldTitle {
    /// (What is no object is nothing: so it was shown, too.)
    fn details(&self) -> Map<String, Value> {
        serde_json::from_str(&self.meta).unwrap_or_default()
    }
    fn is_wanted(&self, videos: &Videos, wanted: Wanted) -> bool {
        wanted == Wanted::All || self.title.is_yours() || videos.contains_key(&self.key)
    }
}

fn number(cell: &Cell) -> i64 {
    cell.integer().unwrap_or(0)
}
fn take_text(row: &mut [Cell], i: usize) -> Option<String> {
    std::mem::replace(&mut row[i], Cell::Null).into_text()
}

impl Old {
    /// Opens the old file, if there is one and something was ever written to it. (What can be read of a
    /// damaged one is taken over, and the file is still there for a repair.)
    fn open(path: &Path) -> Result<Option<Self>> {
        let mut whole = Self::read(path, false);
        if whole.is_err() {
            // (Somebody may just be at it: a version from before, at its last words.)
            let a_moment = if cfg!(any(test, fuzzing)) { 0 } else { 300 };
            std::thread::sleep(Duration::from_millis(a_moment));
            whole = Self::read(path, false);
        }
        let Err(e) = whole else {
            return Ok(whole?);
        };
        eprintln!("veylo-core: {e}");
        match Self::read(path, true) {
            Err(Unreadable::Damaged(_)) => Ok(None),
            some => Ok(some?),
        }
    }
    fn read(path: &Path, what_can_be: bool) -> std::result::Result<Option<Self>, Unreadable> {
        let Some(mut db) = Database::open(path)? else {
            return Ok(None);
        };
        db.what_can_be = what_can_be;
        let version = db.version;
        if version == 0 && !what_can_be {
            return Ok(None);
        }
        let mut addons: Vec<(String, Installed)> = Vec::new();
        let columns = ["url", "manifest", "allow_http", "generation"];
        db.rows("addons", &columns, |mut row| {
            let (url, manifest) = (take_text(&mut row, 0), take_text(&mut row, 1));
            let generation = take_text(&mut row, 3).filter(|text| !text.is_empty());
            if let Some((url, manifest)) = url.zip(manifest) {
                let addon = Installed {
                    manifest,
                    allow_http: number(&row[2]) != 0,
                    generation: generation.unwrap_or_else(db::generation),
                    order: addons.len() as i64 + 1,
                };
                addons.push((url, addon));
            }
        })?;
        let mut videos = Videos::new();
        let columns = [
            "media_key",
            "video_id",
            "position_ms",
            "duration_ms",
            "watched_ms",
            "watched",
            "updated",
            "mark_at",
            "place_at",
        ];
        db.rows("playback", &columns, |mut row| {
            let mut video = Video {
                position: number(&row[2]),
                duration: number(&row[3]),
                watched_ms: number(&row[4]),
                watched: number(&row[5]) != 0,
                updated: number(&row[6]),
                mark_at: row[7].integer(),
                place_at: row[8].integer(),
            };
            bring_up_video(&mut video, version);
            let (key, id) = (take_text(&mut row, 0), take_text(&mut row, 1));
            if let Some((key, id)) = key.zip(id) {
                videos.entry(key).or_default().insert(id, video);
            }
        })?;
        let mut times = |table: &str, at: &str| {
            let mut times = BTreeMap::new();
            let read = db.rows(table, &["key", at], |mut row| {
                let at = number(&row[1]);
                times.extend(take_text(&mut row, 0).map(|key| (key, at)));
            });
            read.map(|()| times)
        };
        let forgotten = times("deleted_media", "deleted_at")?;
        let cleared = times("cleared_media", "cleared_at")?;
        // (Before anything is made of it, it is known that all of it can be read.)
        db.rows("media", &["key"], |_| {})?;
        Ok(Some(Self {
            db,
            addons,
            videos,
            forgotten,
            cleared,
            odd: what_can_be,
        }))
    }

    /// Hands over all titles, some at a time, with everybody's videos.
    fn titles(&mut self, mut with: impl FnMut(&[OldTitle], &Videos) -> Result<()>) -> Result<()> {
        /// So many of them, or with so much said of them.
        const SOME: usize = 500;
        const MOST: usize = 4 << 20;
        let columns = [
            "key",
            "type",
            "raw_id",
            "addon_url",
            "meta",
            "video_id",
            "saved",
            "watched",
            "liked",
            "position_ms",
            "duration_ms",
            "watched_ms",
            "updated",
            "marks_at",
            "place_at",
            "watched_at",
        ];
        let (db, videos) = (&mut self.db, &self.videos);
        let version = db.version;
        let (mut some, mut long, mut done) = (Vec::new(), 0, Ok(()));
        db.rows("media", &columns, |mut row| {
            let mut text = |i: usize| take_text(&mut row, i);
            let (Some(key), Some(kind), Some(id), Some(addon)) =
                (text(0), text(1), text(2), text(3))
            else {
                return;
            };
            let (meta, video) = (text(4).unwrap_or_default(), text(5));
            let mut title = Title {
                kind,
                id,
                addon,
                video,
                saved: number(&row[6]) != 0,
                watched: number(&row[7]) != 0,
                liked: number(&row[8]),
                position: number(&row[9]),
                duration: number(&row[10]),
                watched_ms: number(&row[11]),
                updated: number(&row[12]),
                marks_at: row[13].integer(),
                place_at: row[14].integer(),
                watched_at: row[15].integer(),
                ..Title::default()
            };
            bring_up_title(&mut title, videos.get(&key), version);
            long += meta.len();
            some.push(OldTitle { key, title, meta });
            if (some.len() == SOME || long >= MOST) && done.is_ok() {
                done = with(&some, videos);
                some.clear();
                long = 0;
            }
        })?;
        done?;
        with(&some, videos)
    }

    /// Writes what is wanted into a store that has nothing.
    fn write(&mut self, store: &mut Store, wanted: Wanted) -> Result<()> {
        let mut change = store.change();
        for (url, addon) in &self.addons {
            change.put_addon(url, addon.clone());
        }
        for (key, at) in &self.forgotten {
            change.forget(key, *at);
        }
        for (key, at) in &self.cleared {
            change.clear(key, *at);
        }
        change.commit()?;
        let mut twice = false;
        let written = self.titles(|some, videos| {
            let mut change = store.change();
            for old in some.iter().filter(|old| old.is_wanted(videos, wanted)) {
                twice |= change.tables().titles.contains_key(&old.key);
                let said = Written::parted(&old.meta);
                let title = Title {
                    sagas: said.sagas,
                    ..old.title.clone()
                };
                change.put_title(&old.key, title, Some(&said.short), said.rest.as_deref());
                // (An episode without its title was never there.)
                for (id, video) in videos.get(&old.key).into_iter().flatten() {
                    change.put_video(&old.key, id, video.clone());
                }
            }
            change.commit()
        });
        self.odd |= twice;
        written
    }
    /// Reads the new store from its file and the old one again, and holds every row of one against the other.
    fn compare(&mut self, store: &Store, wanted: Wanted) -> Result<()> {
        let tables = store.as_written()?;
        ensure!(
            tables == *store.tables(),
            "The new store is not what was written"
        );
        if self.odd {
            return Ok(());
        }
        let addons: BTreeMap<_, _> = self.addons.iter().cloned().collect();
        ensure!(
            tables.addons == addons,
            "Add-ons were lost on their way to the new store"
        );
        ensure!(
            tables.forgotten == self.forgotten && tables.cleared == self.cleared,
            "Marks were lost on their way to the new store"
        );
        let (mut titles, mut with_videos) = (0, 0);
        self.titles(|some, videos| {
            for old in some.iter().filter(|old| old.is_wanted(videos, wanted)) {
                let now = tables.titles.get(&old.key);
                let now = now.context("A title was lost on its way to the new store")?;
                let said = Written::parted(&old.meta);
                let same = Title {
                    sagas: said.sagas,
                    details: now.details,
                    ..old.title.clone()
                };
                ensure!(*now == same, "A title changed on its way to the new store");
                let read = |text: Option<Text>| text.map(|text| store.read(&text)).transpose();
                let details = (read(now.details.short)?, read(now.details.rest)?);
                ensure!(
                    details == (Some(said.short), said.rest),
                    "What is said of a title changed on its way to the new store"
                );
                let videos = videos.get(&old.key);
                ensure!(
                    tables.videos.get(&old.key) == videos,
                    "Episodes changed on their way to the new store"
                );
                titles += 1;
                with_videos += usize::from(videos.is_some());
            }
            Ok(())
        })?;
        ensure!(
            titles == tables.titles.len() && with_videos == tables.videos.len(),
            "There is more in the new store than in the old one"
        );
        Ok(())
    }
    /// The newest answers of the add-ons come along, so that the first Home need not wait for them.
    fn bring_answers(&mut self, store: &mut Store) -> Result<()> {
        const MOST: usize = 16 << 20;
        let (mut newest, mut long) = (BTreeMap::new(), 0);
        let columns = ["key", "body", "expires", "updated"];
        self.db.rows("cache", &columns, |mut row| {
            let (key, body) = (take_text(&mut row, 0), take_text(&mut row, 1));
            let Some((key, body)) = key.zip(body) else {
                return;
            };
            long += body.len();
            newest.insert((number(&row[3]), key), (number(&row[2]), body));
            while long > MOST {
                let oldest = newest.pop_first();
                long -= oldest.map_or(long, |(_, (_, body))| body.len());
            }
        })?;
        let mut change = store.change();
        for ((updated, key), (expires, body)) in newest {
            change.put_answer(&key, &body, expires, updated);
            if change.is_long() {
                change.commit()?;
                change = store.change();
            }
        }
        change.commit()
    }

    /// An older version went on with its own file for a while: what changed there comes over, as from another
    /// device. Whichever changed last wins, for a title's marks and the place in it, and for each episode.
    /// `known`: the add-ons it had before.
    fn merge(&mut self, store: &mut Store, known: &Value) -> Result<()> {
        let mut media: Vec<Value> = Vec::new();
        for (key, at) in &self.forgotten {
            let here = store.tables().forgotten.get(key);
            // (Its row is gone, but the key says what it is called.)
            let name = serde_json::from_str::<[String; 3]>(key);
            if let Some([kind, id, addon]) = name.ok().filter(|_| here.is_none_or(|here| here < at))
            {
                let name =
                    json!({"type":kind,"id":id,"addon_url":addon,"deleted":true,"updated":at});
                media.push(name);
            }
        }
        db::sync_apply(store, &json!({"media":media}))?;
        let marks = (
            std::mem::take(&mut self.cleared),
            std::mem::take(&mut self.forgotten),
        );
        self.titles(|some, videos| {
            let mut change = store.change();
            db::apply_sync(&mut change, &as_synced(some, videos, &marks))?;
            for old in some {
                let Some(here) = change.tables().titles.get(&old.key).cloned() else {
                    continue;
                };
                if here.details.short.is_none() {
                    // What was said of it here was lost (see `Store::open`): there it still is.
                    let (kind, id) = (&old.title.kind, &old.title.id);
                    let details = Value::Object(old.details());
                    db::upsert_meta(&mut change, kind, id, &here.addon, &details)?;
                }
                if !here.is_yours() && here.updated < old.title.updated {
                    // (Only its episodes are: no device tells another when it was last touched.)
                    let here = change.title(&old.key).into_iter();
                    here.for_each(|here| here.updated = old.title.updated);
                }
            }
            change.commit()
        })?;
        // An add-on that came there comes here, and one that went goes.
        let known = known.as_array().into_iter().flatten();
        let known: HashSet<&str> = known.filter_map(Value::as_str).collect();
        let mut change = store.change();
        let orders = change.tables().addons.values().map(|addon| addon.order);
        let mut order = orders.max().unwrap_or(0);
        for (url, addon) in &self.addons {
            if !known.contains(url.as_str()) && !change.tables().addons.contains_key(url) {
                order += 1;
                let addon = addon.clone();
                change.put_addon(url, Installed { order, ..addon });
            }
        }
        for url in known {
            if !self.addons.iter().any(|(there, _)| there == url) {
                change.remove_addon(url);
            }
        }
        change.commit()
    }
}
/// Titles and their videos as another device would tell of them, which knows when some were cleared or forgotten.
fn as_synced(some: &[OldTitle], videos: &Videos, (cleared, forgotten): &(Times, Times)) -> Value {
    let (mut media, mut playback) = (Vec::new(), Vec::new());
    for old in some {
        let title = &old.title;
        let cleared = cleared.get(&old.key).filter(|_| !title.is_yours());
        let updated = *cleared.unwrap_or(&title.updated);
        let name = json!({"type":title.kind,"id":title.id,"addon_url":title.addon});
        let videos = videos.get(&old.key).into_iter().flatten();
        let videos: Vec<_> = videos.collect();
        if !title.is_yours() && cleared.is_none() && videos.is_empty() {
            continue;
        }
        let details = Value::Object(old.details());
        for (id, video) in videos {
            let mut row = name.clone();
            row["meta"] = json!({"name":details["name"],"poster":details["poster"]});
            row["video_id"] = json!(id);
            row["updated"] = json!(video.updated);
            row["mark_at"] = json!(video.mark_time());
            row["place_at"] = json!(video.place_time());
            row["watched"] = json!(video.watched);
            row["position_ms"] = json!(video.position);
            row["duration_ms"] = json!(video.duration);
            row["watched_ms"] = json!(video.watched_ms);
            playback.push(row);
        }
        if title.is_yours() || cleared.is_some() {
            let mut row = name;
            row["meta"] = details;
            row["updated"] = json!(updated);
            row["marks_at"] = json!(title.marks_at.unwrap_or(updated));
            row["place_at"] = json!(title.place_at.unwrap_or(updated));
            row["saved"] = json!(title.saved);
            row["watched"] = json!(title.watched);
            row["liked"] = json!(title.liked);
            row["position_ms"] = json!(title.position);
            row["duration_ms"] = json!(title.duration);
            row["watched_ms"] = json!(title.watched_ms);
            row["video_id"] = json!(title.video);
            row["watched_at"] = json!(title.watched_at);
            // (Forgotten once, and there again.)
            row["deleted_at"] = json!(forgotten.get(&old.key));
            media.push(row);
        }
    }
    json!({"media":media,"playback":playback})
}

/// So many fifths of a video were reached.
fn reached(fifths: i64, position: i64, duration: i64) -> bool {
    duration > 0 && position.saturating_mul(5) >= duration.saturating_mul(fifths)
}
/// What earlier versions of the tables did not say of a video, as each version after them worked it out.
fn bring_up_video(video: &mut Video, version: u32) {
    let Video {
        position,
        duration,
        watched_ms: measured,
        ..
    } = *video;
    if version < 2 {
        video.watched = reached(4, measured, duration) && db::at_end(position, duration);
    }
    if version < 3 && measured == 0 {
        // Before this the app marked a film or episode watched once playback passed 80%, without measured
        // time and sometimes without the mark landing. Keep what it showed. And playback was never measured:
        // what was reached counts as watched.
        video.watched |= reached(4, position, duration);
        video.watched_ms = position.max(0);
    }
}
/// The same for a title, whose videos are brought up already.
fn bring_up_title(title: &mut Title, videos: Option<&BTreeMap<String, Video>>, version: u32) {
    if version < 3 && title.watched_ms == 0 {
        title.watched |= title.kind == "movie" && reached(4, title.position, title.duration);
        let videos = videos.into_iter().flatten();
        title.watched_ms = videos.map(|(_, video)| video.watched_ms).sum();
    }
}

/// Any bytes, taken over as an old store: how long it is, the file, and its log.
#[cfg(fuzzing)]
pub fn fuzzed(bytes: &[u8]) {
    let Some((long, rest)) = bytes.split_first_chunk() else {
        return;
    };
    let long = u32::from_le_bytes(*long) as usize;
    let (file, log) = rest.split_at(long.min(rest.len()));
    let folder = std::env::temp_dir().join(format!("veylo-fuzz-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let path = folder.join(NAME);
    std::fs::write(&path, file).expect("a file");
    std::fs::write(beside(&path), log).expect("its log");
    for wanted in [Wanted::All, Wanted::Yours] {
        let _ = Store::in_memory(|store| {
            // (Whatever could be read of it comes over whole.)
            take_over(store, &folder, wanted).expect("it is taken over");
            catch_up(store, &folder)
        });
    }
    let _ = Store::in_memory(|store| catch_up(store, &folder));
}
