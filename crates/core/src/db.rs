use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::atomic::{AtomicI64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Durable metadata budget per row. A resource response is capped at 8 MiB and
/// merged field-by-field, so repeated responses with new large fields could grow
/// one saved/history row without bound; that row is never evicted.
const META_BUDGET_BYTES: usize = 1 << 20;

/// How stale a history-free row's recency may get before an unchanged catalog re-fetch refreshes
/// it (eviction order only; an unchanged row is otherwise not rewritten).
const RECENCY_REFRESH_SECS: i64 = 3600;

/// How far ahead of this clock a remote device's change time may be before it is clamped.
pub(crate) const MAX_REMOTE_SKEW_SECS: i64 = 300;

/// A title with state of its own (saved, watched, liked, started). The same text as the
/// `media_in_library` index, so queries can use it.
const HISTORY: &str = "(saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0)";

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

/// Opens the store. One that is damaged is put aside (`core.damaged-<time>.sqlite3`, kept for a
/// repair) and an empty one takes its place: without it the app could never start again, and
/// whoever has an account gets the library back from there.
pub(crate) fn open(path: &Path) -> Result<Connection> {
    std::fs::create_dir_all(path)?;
    match open_store(path) {
        Err(e) if is_damaged(&e) => {
            put_aside(path)?;
            open_store(path)
        }
        opened => opened,
    }
}
fn is_damaged(e: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    e.downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
        .is_some_and(|code| matches!(code, DatabaseCorrupt | NotADatabase))
}
fn put_aside(path: &Path) -> Result<()> {
    let stamp = clock();
    for (from, to) in [("", ""), ("-wal", "-wal"), ("-shm", "-shm")] {
        let from = path.join(format!("core.sqlite3{from}"));
        if from.exists() {
            std::fs::rename(from, path.join(format!("core.damaged-{stamp}.sqlite3{to}")))?;
        }
    }
    eprintln!("veylo-core: the store was damaged; it was put aside and a new one begun");
    Ok(())
}

fn open_store(path: &Path) -> Result<Connection> {
    let db_path = path.join("core.sqlite3");
    let mut db = Connection::open(&db_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
    }
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON;")?;
    // Bounded WAL file after checkpoints and an ~8 MiB page cache. No mmap: 32-bit Android TVs
    // have little address space, and the page cache already holds the hot rows.
    db.execute_batch("PRAGMA journal_size_limit=16777216; PRAGMA cache_size=-8000;")?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > 3 {
        bail!("Database was created by a newer core");
    }
    if version == 0 {
        let tx = db.transaction()?;
        tx.execute_batch("
          CREATE TABLE addons(url TEXT PRIMARY KEY, manifest TEXT NOT NULL, allow_http INTEGER NOT NULL DEFAULT 0);
          CREATE TABLE cache(key TEXT PRIMARY KEY, body TEXT NOT NULL, expires INTEGER NOT NULL, updated INTEGER NOT NULL);
          CREATE TABLE media(
            key TEXT PRIMARY KEY, type TEXT NOT NULL, raw_id TEXT NOT NULL, addon_url TEXT NOT NULL,
            meta TEXT NOT NULL, saved INTEGER NOT NULL DEFAULT 0, watched INTEGER NOT NULL DEFAULT 0,
            position_ms INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0,
            watched_ms INTEGER NOT NULL DEFAULT 0, liked INTEGER NOT NULL DEFAULT 0,
            video_id TEXT, updated INTEGER NOT NULL
          );
          CREATE TABLE playback(
            media_key TEXT NOT NULL REFERENCES media(key) ON DELETE CASCADE, video_id TEXT NOT NULL,
            position_ms INTEGER NOT NULL, duration_ms INTEGER NOT NULL, watched_ms INTEGER NOT NULL,
            updated INTEGER NOT NULL, PRIMARY KEY(media_key,video_id)
          );
          CREATE INDEX media_activity ON media(saved,watched,liked);
          PRAGMA user_version=1;
        ")?;
        for (url, manifest) in defaults() {
            tx.execute(
                "INSERT INTO addons(url,manifest) VALUES(?1,?2)",
                params![url, manifest.to_string()],
            )?;
        }
        tx.commit()?;
    }
    if version < 2 {
        let tx = db.transaction()?;
        tx.execute_batch(
            "
          ALTER TABLE playback ADD COLUMN watched INTEGER NOT NULL DEFAULT 0;
          UPDATE playback SET watched=1 WHERE duration_ms>0
            AND watched_ms*5>=duration_ms*4 AND position_ms*10>=duration_ms*9;
          ALTER TABLE addons ADD COLUMN generation TEXT NOT NULL DEFAULT '';
          UPDATE addons SET generation=lower(hex(randomblob(16)));
          PRAGMA user_version=2;
        ",
        )?;
        // v1 conflated manual title marks with automatic episode completion. Preserve
        // those title flags rather than silently discard an explicit user decision.
        tx.commit()?;
    }
    if version < 3 {
        // Before v3 the app marked a film or episode watched once playback passed 80%, without
        // measured time (watched_ms 0) and sometimes without the mark landing. Keep what it showed.
        let tx = db.transaction()?;
        tx.execute_batch(
            "
          UPDATE playback SET watched=1 WHERE watched=0 AND watched_ms=0
            AND duration_ms>0 AND position_ms*5>=duration_ms*4;
          UPDATE media SET watched=1 WHERE watched=0 AND type='movie' AND watched_ms=0
            AND duration_ms>0 AND position_ms*5>=duration_ms*4;
          -- Playback before v3 was never measured: count what was reached as watched, so a
          -- film half-seen then is completed by watching the rest now.
          UPDATE playback SET watched_ms=position_ms WHERE watched_ms=0 AND position_ms>0;
          UPDATE media SET watched_ms=(SELECT COALESCE(SUM(watched_ms),0) FROM playback WHERE media_key=media.key)
            WHERE watched_ms=0 AND EXISTS (SELECT 1 FROM playback WHERE media_key=media.key AND watched_ms>0);
          PRAGMA user_version=3;
        ",
        )?;
        tx.commit()?;
    }
    // Idempotent indexes for hot sync, library, playback, cache, and recommendation queries
    // (100% compatible with existing databases; no schema version bump required).
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS media_updated ON media(updated DESC, key);
         CREATE INDEX IF NOT EXISTS media_type_raw_id ON media(type, raw_id);
         CREATE INDEX IF NOT EXISTS media_in_library ON media(updated DESC, key)
           WHERE saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0;
         CREATE INDEX IF NOT EXISTS cache_updated ON cache(updated DESC, key);
         CREATE INDEX IF NOT EXISTS playback_updated ON playback(updated);",
    )?;
    db.execute_batch(
        // cleared_media: when a title lost its last mark (un-saved, un-liked, unmarked) while its
        // row stayed. `media.updated` can't say it: without history it is only cache recency.
        "CREATE TABLE IF NOT EXISTS deleted_media(key TEXT PRIMARY KEY, deleted_at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS cleared_media(key TEXT PRIMARY KEY, cleared_at INTEGER NOT NULL);",
    )?;
    add_columns(&db)?;
    // SQLite's recommended open-time form: refreshes only drifted statistics, with a bounded
    // analysis, so even a large store opens quickly. A failure is harmless.
    let _ = db.execute_batch("PRAGMA optimize=0x10002;");
    Ok(db)
}

/// Columns that came after their tables. An older version of the app opens the store all the
/// same, so the schema's number stays.
///
/// A title is two things that change apart, on different devices at once: its marks (saved,
/// liked, watched) and the place in it (position, length, measured time, which video). Each has
/// a time of its own, and so has an episode's mark. NULL is a row from before that, or from a
/// device that does not tell them apart: its one `updated` stands for both.
const ADDED_COLUMNS: [(&str, &str); 5] = [
    ("media", "marks_at"),
    ("media", "place_at"),
    // When `watched` alone was last set or taken off, to tell a film watched again.
    ("media", "watched_at"),
    ("playback", "mark_at"),
    ("playback", "place_at"),
];
fn add_columns(db: &Connection) -> Result<()> {
    for (table, column) in ADDED_COLUMNS {
        let there: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            params![table, column],
            |r| r.get(0),
        )?;
        if !there {
            db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} INTEGER;"))?;
        }
    }
    Ok(())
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

/// One video's record, for `video_value`.
pub(crate) const VIDEO_COLUMNS: &str =
    "video_id,position_ms,duration_ms,watched_ms,watched,mark_at,COALESCE(place_at,updated)";
/// A video's own record as the app gets it. `again`: it was watched, and is under way once more:
/// the place in it is newer than its mark and short of its end.
pub(crate) fn video_value(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let (position, duration): (i64, i64) = (r.get(1)?, r.get(2)?);
    let watched: bool = r.get(4)?;
    let (mark, place): (Option<i64>, i64) = (r.get(5)?, r.get(6)?);
    let over = match mark {
        Some(mark) => place <= mark || at_end(position, duration),
        None => at_old_end(position, duration),
    };
    Ok(
        json!({"video_id":r.get::<_, String>(0)?,"position_ms":position,"duration_ms":duration,
        "watched_ms":r.get::<_, i64>(3)?,"watched":watched,"again":watched && position > 0 && !over}),
    )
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
// Keep every media projection on the same mapper, including per-video completion.
const MEDIA_COLUMNS: &str = "m.saved,m.watched,m.position_ms,m.duration_ms,m.watched_ms,m.liked,m.video_id,COALESCE(p.watched,0),
    COALESCE(m.place_at,m.updated),m.watched_at,p.mark_at,COALESCE(p.place_at,p.updated),
    (SELECT COUNT(*) FROM playback s WHERE s.media_key=m.key AND s.watched<>0)";
const MEDIA_FROM: &str =
    "FROM media m LEFT JOIN playback p ON p.media_key=m.key AND p.video_id=m.video_id";
/// What a title's episodes weigh: some hundred bytes each, a long series near the whole budget.
/// Lists that only need the title leave them (and the other bulky parts) out.
const LEAN_META: &str = "CASE WHEN json_valid(m.meta) THEN json_remove(m.meta,'$.videos','$.links','$.trailers','$.trailerStreams') ELSE '{}' END";

fn media_select(meta: &str) -> String {
    format!("SELECT m.key,m.type,m.raw_id,m.addon_url,{meta},{MEDIA_COLUMNS} {MEDIA_FROM}")
}

fn media_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Media> {
    let (kind, watched, position, duration): (String, bool, i64, i64) =
        (r.get(1)?, r.get(6)?, r.get(7)?, r.get(8)?);
    let video_watched: bool = r.get(12)?;
    // Played after the mark was given: of a film's own mark, and of the video's.
    let after = |at: Option<i64>, mark: Option<i64>| at.zip(mark).is_some_and(|(at, m)| at > m);
    let film_again = || Ok::<_, rusqlite::Error>(after(r.get(13)?, r.get(14)?));
    let video_again = || Ok::<_, rusqlite::Error>(after(r.get(16)?, r.get(15)?));
    let again = (watched && kind == "movie" || video_watched)
        && position > 0
        && !at_end(position, duration)
        && (!(watched && kind == "movie") || film_again()?)
        && (!video_watched || video_again()?);
    // (A video goes on being played for a while after its mark: its credits, a pause in them.)
    const ANOTHER_DAY: i64 = 6 * 3600;
    let (mark, place): (Option<i64>, Option<i64>) = (r.get(15)?, r.get(16)?);
    let anew = video_watched
        && position > 0
        && mark
            .zip(place)
            .is_some_and(|(mark, place)| place - mark > ANOTHER_DAY);
    Ok(Media {
        again,
        anew,
        seen_videos: r.get(17)?,
        key: r.get(0)?,
        kind,
        id: r.get(2)?,
        addon: r.get(3)?,
        meta: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(json!({})),
        saved: r.get(5)?,
        watched,
        position,
        duration,
        watched_ms: r.get(9)?,
        liked: r.get(10)?,
        video_id: r.get(11)?,
        video_watched,
    })
}

fn media_list(db: &Connection, meta: &str, filter: &str) -> Result<Vec<Media>> {
    let select = media_select(meta);
    let mut stmt = db.prepare_cached(&format!("{select}{filter} ORDER BY m.updated DESC,m.key"))?;
    let rows = stmt.query_map([], media_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Something of the title is watched or was started: its own row says so, or one of its episodes.
const VIEWED: &str = "(m.watched<>0 OR m.position_ms>0 OR m.watched_ms>0
    OR EXISTS (SELECT 1 FROM playback v WHERE v.media_key=m.key AND (v.watched<>0 OR v.position_ms>0 OR v.watched_ms>0)))";

/// Everything watched or started, latest first, each with when it was last seen (unix seconds).
/// Without the episode lists: the library has them.
/// (And when something of each was last played, 0 for one that was only ever marked.)
pub(crate) fn history(db: &Connection, limit: i64) -> Result<Vec<(Media, i64, i64)>> {
    let select = media_select(LEAN_META).replacen(
        MEDIA_COLUMNS,
        &format!(
            "{MEDIA_COLUMNS},COALESCE((SELECT MAX(v.updated) FROM playback v WHERE v.media_key=m.key
             AND (v.watched<>0 OR v.position_ms>0 OR v.watched_ms>0)),m.updated) AS seen_at,
             COALESCE((SELECT MAX(COALESCE(v.place_at,v.updated)) FROM playback v WHERE v.media_key=m.key
             AND (v.position_ms>0 OR v.watched_ms>0)),0)"
        ),
        1,
    );
    let mut stmt = db.prepare_cached(&format!(
        "{select} WHERE {VIEWED} ORDER BY seen_at DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map([limit], |r| Ok((media_row(r)?, r.get(18)?, r.get(19)?)))?;
    // A row that can't be read is left out, not the whole history.
    Ok(rows.filter_map(rusqlite::Result::ok).collect())
}

/// Recommendation/collection input: every history row plus the most recently
/// seen catalog rows, not the whole (up to 10k-row) metadata cache.
const PERSONAL_CANDIDATES: usize = 1500;
/// The keys of the titles that are somebody's: with a state of their own (from an index that
/// holds only those), or with an episode that was watched.
const OWN_KEYS: &str = "SELECT key FROM media
      WHERE saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0
    UNION SELECT media_key FROM playback WHERE watched<>0";
pub(crate) fn personal_media(db: &Connection) -> Result<Vec<Media>> {
    media_list(
        db,
        LEAN_META,
        &format!(
            " WHERE m.key IN ({OWN_KEYS}
              UNION SELECT key FROM (SELECT key FROM media ORDER BY updated DESC,key LIMIT {PERSONAL_CANDIDATES}))"
        ),
    )
}

pub(crate) fn library(db: &Connection) -> Result<Vec<Media>> {
    // Not one inactive catalog row is loaded or parsed.
    media_list(db, "m.meta", &format!(" WHERE m.key IN ({OWN_KEYS})"))
}

/// The other titles of this one's collection, where its add-on names one: (its name, the titles).
/// One title is read to know that there is none, never the whole store.
pub(crate) fn franchise(db: &Connection, key: &str) -> Result<Option<(String, Vec<Media>)>> {
    let Some(title) = media_item(db, key)? else {
        return Ok(None);
    };
    for field in RELATIONSHIP_FIELDS {
        let named = &title.meta[field];
        // Add-ons send collection ids as text or as plain numbers (TMDB).
        let id = match &named["id"] {
            Value::String(s) if !s.is_empty() => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let Some(name) = named["name"].as_str() else {
            continue;
        };
        let select = media_select(LEAN_META);
        let mut stmt = db.prepare_cached(&format!(
            "{select} WHERE m.type=?1 AND m.addon_url=?2 AND instr(m.meta,?3)>0
             AND CASE WHEN json_valid(m.meta) THEN CAST(json_extract(m.meta,?4) AS TEXT) END=?5
             ORDER BY m.key LIMIT 100"
        ))?;
        let titles = stmt
            .query_map(
                params![
                    title.kind,
                    title.addon,
                    format!("\"{field}\""),
                    format!("$.{field}.id"),
                    id
                ],
                media_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if titles.len() > 1 {
            return Ok(Some((name.to_owned(), titles)));
        }
    }
    Ok(None)
}

pub(crate) fn media_item(db: &Connection, key: &str) -> Result<Option<Media>> {
    // media.key is already a primary key; no sort, scan, or schema migration needed.
    Ok(db
        .prepare_cached(&format!("{} WHERE m.key=?1", media_select("m.meta")))?
        .query_row([key], media_row)
        .optional()?)
}
/// Explicit mutation (library, progress, sync, migration): the supplied source is authoritative.
pub(crate) fn upsert_meta(
    db: &Connection,
    kind: &str,
    id: &str,
    addon: &str,
    value: &Value,
) -> Result<String> {
    upsert_meta_with(db, kind, id, addon, value, false)
}

const RELATIONSHIP_FIELDS: [&str; 3] = ["collection", "belongsToCollection", "franchise"];

/// `passive` is catalog/search caching: it refreshes what it knows but must never
/// re-attribute a row the user has history on to another addon, nor strip or
/// overwrite its addon-supplied relationships.
fn upsert_meta_with(
    db: &Connection,
    kind: &str,
    id: &str,
    addon: &str,
    value: &Value,
    passive: bool,
) -> Result<String> {
    let key = identity(kind, id, addon);
    if value.as_object().is_some_and(|object| object.is_empty()) {
        // Empty metadata is a merge of no fields, NOT a request to clear metadata
        // or replace its source. Avoid reading/rewriting the old JSON on progress.
        db.execute(
            "INSERT INTO media(key,type,raw_id,addon_url,meta,updated) VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(key) DO NOTHING",
            params![
                key,
                kind,
                id,
                addon,
                json!({"id":id,"type":kind}).to_string(),
                now()
            ],
        )?;
        return Ok(key);
    }
    let old: Option<(String, String, bool, i64)> = db
        .query_row(
            "SELECT meta,addon_url,(saved<>0 OR watched<>0 OR position_ms>0 OR watched_ms>0 OR liked<>0),updated
             FROM media WHERE key=?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    // What is stored now, to skip a write that would change nothing.
    let unchanged_from = old
        .as_ref()
        .map(|(meta, _, history, updated)| (meta.clone(), *history, *updated));
    let protected = passive && old.as_ref().is_some_and(|(_, _, history, _)| *history);
    let foreign = old
        .as_ref()
        .is_some_and(|(_, source, _, _)| source != addon);
    let replace_source = foreign
        && !protected
        && value
            .as_object()
            .is_some_and(|object| object.keys().any(|key| key != "id" && key != "type"));
    let old = old.map(|(meta, source, _, _)| (meta, source));
    let mut merged = old
        .and_then(|(s, _)| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or(json!({}));
    if let Some(stored) = merged.as_object_mut() {
        // What an earlier version kept of the viewer's state among a title's own data.
        for field in STATE_FIELDS {
            stored.remove(field);
        }
        if replace_source {
            // Explicit relationships belong to their supplying addon, not an ID alone.
            for field in RELATIONSHIP_FIELDS {
                stored.remove(field);
            }
        }
    }
    let mut size = serde_json::to_vec(&merged)?.len();
    if let Some(new) = value.as_object() {
        for (k, v) in new {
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
                    serde_json::to_vec(k)?.len()
                        + 1
                        + new_bytes
                        + usize::from(!merged.as_object().unwrap().is_empty()),
                )
            };
            if next_size > META_BUDGET_BYTES {
                continue;
            }
            size = next_size;
            merged[k] = v.clone();
        }
    }
    strip_streams(&mut merged);
    merged["id"] = json!(id);
    merged["type"] = json!(kind);
    let merged_text = merged.to_string();
    if let Some((stored, history, updated)) = unchanged_from {
        if !replace_source && stored == merged_text {
            // A catalog re-fetch of unchanged metadata: no WAL churn and no sync change. A row
            // without history still counts as recently seen for eviction, refreshed at most hourly.
            let now = now();
            if !history && updated < now - RECENCY_REFRESH_SECS {
                db.execute(
                    "UPDATE media SET updated=?2 WHERE key=?1 AND saved=0 AND watched=0
                     AND position_ms=0 AND watched_ms=0 AND liked=0",
                    params![key, now],
                )?;
            }
            return Ok(key);
        }
    }
    db.execute(
        "INSERT INTO media(key,type,raw_id,addon_url,meta,updated) VALUES(?1,?2,?3,?4,?5,?6)
        ON CONFLICT(key) DO UPDATE SET meta=excluded.meta, addon_url=CASE WHEN ?7 THEN excluded.addon_url ELSE media.addon_url END,
        -- Recency for cache eviction. Rows with history keep their activity time.
        updated=CASE WHEN media.saved=0 AND media.watched=0 AND media.position_ms=0
          AND media.watched_ms=0 AND media.liked=0 THEN excluded.updated ELSE media.updated END",
        params![key, kind, id, addon, merged_text, now(), replace_source],
    )?;
    Ok(key)
}
/// Whether the title has state of its own, and when that last changed: 0 for a title only the
/// catalogue wrote. (A clearing is remembered even once the cache has dropped the title's row.)
pub(crate) fn title_state(db: &Connection, key: &str) -> Result<(bool, i64)> {
    let row: Option<(bool, i64)> = db
        .prepare_cached(&format!("SELECT {HISTORY},updated FROM media WHERE key=?1"))?
        .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((true, updated)) = row {
        return Ok((true, updated));
    }
    let cleared = db
        .prepare_cached("SELECT cleared_at FROM cleared_media WHERE key=?1")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    Ok((false, cleared.unwrap_or(0)))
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
pub(crate) fn title_times(db: &Connection, key: &str) -> Result<(bool, Times)> {
    let (history, last) = title_state(db, key)?;
    let said: Option<(Option<i64>, Option<i64>)> = db
        .prepare_cached("SELECT marks_at,place_at FROM media WHERE key=?1")?
        .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (marks, place) = said.unwrap_or_default();
    let times = Times {
        marks: marks.unwrap_or(last),
        place: place.unwrap_or(last),
    };
    Ok((history, times))
}

/// Before a title changes: its halves get the times they had so far, so that the one that does
/// not change keeps its own.
pub(crate) fn settle_times(db: &Connection, key: &str) -> Result<()> {
    let (_, times) = title_times(db, key)?;
    db.execute(
        "UPDATE media SET marks_at=?2,place_at=?3 WHERE key=?1 AND (marks_at IS NULL OR place_at IS NULL)",
        params![key, times.marks, times.place],
    )?;
    Ok(())
}

/// When the title or one of its videos last changed: a new change is stamped after it.
pub(crate) fn last_change(db: &Connection, key: &str) -> Result<i64> {
    let videos: i64 = db.query_row(
        "SELECT COALESCE(MAX(updated),0) FROM playback WHERE media_key=?1",
        [key],
        |r| r.get(0),
    )?;
    Ok(title_state(db, key)?.1.max(videos))
}

/// The time for a change made here. Always after the title's last one: a row taken from a device
/// whose clock is a little ahead would otherwise beat it. A last change beyond the allowed skew
/// is a broken clock's, and is not followed.
pub(crate) fn change_time(last: i64) -> i64 {
    let now = now();
    now.max(last.saturating_add(1).min(now + MAX_REMOTE_SKEW_SECS))
}

/// Remember when a title lost its last mark, so an older copy of it can't bring the mark back.
pub(crate) fn record_cleared(db: &Connection, key: &str, at: i64) -> Result<()> {
    db.execute(
        "INSERT INTO cleared_media(key,cleared_at) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET cleared_at=excluded.cleared_at",
        params![key, at],
    )?;
    Ok(())
}

pub(crate) fn deleted_at(db: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT deleted_at FROM deleted_media WHERE key=?1",
            [key],
            |r| r.get(0),
        )
        .optional()?)
}

/// What of a title's metadata names and shows it on another device: the rest comes back from its
/// add-on. Made by SQLite, so that a series' whole page is never parsed to send its name.
const SYNCED_META: &str = "CASE WHEN json_valid(m.meta) THEN json_object(
    'name',json(m.meta->'$.name'),'poster',json(m.meta->'$.poster'),
    'background',json(m.meta->'$.background'),'logo',json(m.meta->'$.logo'),
    'releaseInfo',json(m.meta->'$.releaseInfo'),'year',json(m.meta->'$.year'),
    'genres',json(m.meta->'$.genres'),'imdbRating',json(m.meta->'$.imdbRating'),
    'runtime',json(m.meta->'$.runtime'),'imdb_id',json(m.meta->'$.imdb_id'),
    'description',json(m.meta->'$.description'),
    'videos',json(CASE WHEN json_type(m.meta,'$.videos')='array' THEN
       (SELECT json_group_array(json_object('id',json(e.value->'$.id'),'season',json(e.value->'$.season'),
          'episode',json(e.value->'$.episode'),'released',substr(e.value->>'$.released',1,10)))
        FROM json_each(m.meta,'$.videos') e WHERE e.type='object') END)) ELSE '{}' END";

/// Sync between devices: the titles and per-video records changed after the caller's per-table
/// cursors (seconds), oldest first, so the app can upload independently paged batches without a
/// newer playback row skipping unread media rows. A title without history is listed only when it
/// lost its marks, with that time: its row's own is when a catalogue last showed it, which is no
/// change of yours.
pub(crate) fn sync_changes(db: &Connection, req: &Value) -> Result<Value> {
    let since = req["since"].as_i64().unwrap_or(0);
    let media_since = req["media_since"].as_i64().unwrap_or(since);
    let media_after_key = req["media_after_key"].as_str();
    let playback_since = req["playback_since"].as_i64().unwrap_or(since);
    let playback_after_media = req["playback_after_media"].as_str();
    let playback_after_video = req["playback_after_video"].as_str();

    // What names a title on another device.
    const TITLE_FIELDS: [&str; 3] = ["name", "poster", "releaseInfo"];
    const MEDIA_LIMIT: usize = 5000;
    const PLAYBACK_LIMIT: usize = 20000;

    let map_media = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        let history: bool = r.get(13)?;
        let meta = if history {
            serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(json!({}))
        } else {
            json!({})
        };
        Ok(
            json!({"key":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"id":r.get::<_,String>(2)?,"addon_url":r.get::<_,String>(3)?,
            "meta":meta,"saved":r.get::<_,bool>(5)?,"watched":r.get::<_,bool>(6)?,"position_ms":r.get::<_,i64>(7)?,
            "duration_ms":r.get::<_,i64>(8)?,"watched_ms":r.get::<_,i64>(9)?,"liked":r.get::<_,i64>(10)?,
            "video_id":r.get::<_,Option<String>>(11)?,"updated":r.get::<_,i64>(12)?,"history":history,
            "marks_at":r.get::<_,i64>(14)?,"place_at":r.get::<_,i64>(15)?,"watched_at":r.get::<_,Option<i64>>(16)?,
            "deleted_at":r.get::<_,Option<i64>>(17)?}),
        )
    };
    // Only what a title is called and looks like, and its episodes' numbers and dates, goes to
    // another device: the rest (synopses, pictures of every episode, cast) is not even read here.
    let columns = format!(
        "m.key,m.type,m.raw_id,m.addon_url,{SYNCED_META},m.saved,m.watched,m.position_ms,m.duration_ms,m.watched_ms,m.liked,m.video_id"
    );
    let rest = "m.watched_at,(SELECT deleted_at FROM deleted_media d WHERE d.key=m.key)";
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {columns},m.updated AS at,1,COALESCE(m.marks_at,m.updated),COALESCE(m.place_at,m.updated),{rest} FROM media m
         WHERE {HISTORY} AND m.updated>=?1 AND (m.updated>?1 OR m.key>?2)
         UNION ALL
         SELECT {columns},c.cleared_at AS at,0,COALESCE(m.marks_at,c.cleared_at),COALESCE(m.place_at,c.cleared_at),{rest}
         FROM cleared_media c JOIN media m ON m.key=c.key
         WHERE NOT {HISTORY} AND c.cleared_at>=?1 AND (c.cleared_at>?1 OR c.key>?2)
         ORDER BY at,1 LIMIT 5000"
    ))?;
    let mut media = stmt
        .query_map(params![media_since, media_after_key], map_media)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let media_more = media.len() == MEDIA_LIMIT;
    // Rows that a merge made here and the other side has not seen, whenever they changed.
    let mut one = db.prepare_cached(&format!(
        "SELECT {columns},CASE WHEN {HISTORY} THEN m.updated ELSE COALESCE(c.cleared_at,0) END,{HISTORY},
           COALESCE(m.marks_at,m.updated),COALESCE(m.place_at,m.updated),{rest}
         FROM media m LEFT JOIN cleared_media c ON c.key=m.key WHERE m.key=?1"
    ))?;
    let listed = |rows: &[Value]| -> HashSet<(String, String)> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        (rows.iter().map(|r| (text(&r["key"]), text(&r["video_id"])))).collect()
    };
    let titles: HashSet<String> = listed(&media).into_iter().map(|(key, _)| key).collect();
    for named in req["also_media"].as_array().into_iter().flatten() {
        let Some(key) = named_key(named).filter(|k| !titles.contains(k)) else {
            continue;
        };
        media.extend(one.query_row([key], map_media).optional()?);
    }

    let map_playback = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(
            json!({"key":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"id":r.get::<_,String>(2)?,"addon_url":r.get::<_,String>(3)?,
            "video_id":r.get::<_,String>(4)?,"position_ms":r.get::<_,i64>(5)?,"duration_ms":r.get::<_,i64>(6)?,
            "watched_ms":r.get::<_,i64>(7)?,"watched":r.get::<_,bool>(8)?,"updated":r.get::<_,i64>(9)?,
            "mark_at":r.get::<_,i64>(10)?,"place_at":r.get::<_,i64>(11)?}),
        )
    };
    const PLAYBACK: &str =
        "SELECT p.media_key,m.type,m.raw_id,m.addon_url,p.video_id,p.position_ms,p.duration_ms,p.watched_ms,p.watched,p.updated,
           COALESCE(p.mark_at,p.updated),COALESCE(p.place_at,p.updated)
         FROM playback p JOIN media m ON m.key=p.media_key";
    let mut playback = if let (Some(after_m), Some(after_v)) =
        (playback_after_media, playback_after_video)
    {
        let mut stmt = db.prepare_cached(&format!(
            "{PLAYBACK} WHERE p.updated>?1 OR (p.updated=?1 AND (p.media_key>?2 OR (p.media_key=?2 AND p.video_id>?3)))
             ORDER BY p.updated,p.media_key,p.video_id LIMIT 20000",
        ))?;
        let rows = stmt
            .query_map(params![playback_since, after_m, after_v], map_playback)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    } else {
        let mut stmt = db.prepare_cached(&format!(
            "{PLAYBACK} WHERE p.updated>?1 ORDER BY p.updated,p.media_key,p.video_id LIMIT 20000",
        ))?;
        let rows = stmt
            .query_map([playback_since], map_playback)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let playback_more = playback.len() == PLAYBACK_LIMIT;
    let mut one = db.prepare_cached(&format!(
        "{PLAYBACK} WHERE p.media_key=?1 AND p.video_id=?2"
    ))?;
    let videos = listed(&playback);
    for named in req["also_playback"].as_array().into_iter().flatten() {
        let Some(it) = named_key(named).zip(field(named, "video_id")) else {
            continue;
        };
        if !videos.contains(&it) {
            playback.extend(one.query_row([&it.0, &it.1], map_playback).optional()?);
        }
    }

    // The title of episodes marked on their own isn't listed itself: its name and poster travel
    // with them, or another device would show an "Untitled".
    let mut titles: HashMap<String, Value> = HashMap::new();
    let mut unlisted = db.prepare_cached(&format!(
        "SELECT CASE WHEN {HISTORY} THEN NULL ELSE meta END FROM media WHERE key=?1"
    ))?;
    for row in &mut playback {
        let key = row["key"].as_str().unwrap_or_default();
        if !titles.contains_key(key) {
            let stored: Option<String> = unlisted.query_row([key], |r| r.get(0))?;
            let stored: Value = stored
                .and_then(|m| serde_json::from_str(&m).ok())
                .unwrap_or_default();
            let named: serde_json::Map<String, Value> = TITLE_FIELDS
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

    Ok(json!({
        "media": media,
        "playback": playback,
        "media_more": media_more,
        "playback_more": playback_more,
        "now": now(),
    }))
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
fn apply_deletion(tx: &Connection, key: &str, at: i64) -> Result<bool> {
    let (history, ours) = title_times(tx, key)?;
    tx.execute(
        "INSERT INTO deleted_media(key,deleted_at) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET deleted_at=MAX(deleted_media.deleted_at,excluded.deleted_at)",
        params![key, at],
    )?;
    tx.execute(
        "DELETE FROM playback WHERE media_key=?1 AND updated<=?2",
        params![key, at],
    )?;
    let (marks, place) = (history && ours.marks > at, history && ours.place > at);
    // Episodes watched or marked after the deletion stay, and with them their title's row.
    let episodes: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM playback WHERE media_key=?1 AND (watched<>0 OR position_ms>0 OR watched_ms>0))",
        [key],
        |r| r.get(0),
    )?;
    if !(marks || place || episodes) {
        tx.execute("DELETE FROM playback WHERE media_key=?1", [key])?;
        tx.execute("DELETE FROM media WHERE key=?1", [key])?;
        return Ok(false);
    }
    settle_times(tx, key)?;
    if !marks {
        tx.execute(
            "UPDATE media SET saved=0,liked=0,watched=0,watched_at=NULL,marks_at=?2 WHERE key=?1",
            params![key, at],
        )?;
    }
    if !place {
        tx.execute(
            "UPDATE media SET position_ms=0,duration_ms=0,watched_ms=0,video_id=NULL,place_at=?2 WHERE key=?1",
            params![key, at],
        )?;
    }
    if !title_state(tx, key)?.0 {
        record_cleared(tx, key, at)?;
    }
    Ok(true)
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
pub(crate) fn sync_apply(db: &mut Connection, request: &Value) -> Result<Value> {
    let tx = db.transaction()?;
    let mut applied = 0;
    let (mut again_media, mut again_playback) = (Vec::new(), Vec::new());
    // A device with a far-future clock must not lock a row or tombstone against every
    // later honest write: remote times are clamped to a small skew allowance.
    let horizon = now().saturating_add(MAX_REMOTE_SKEW_SECS);
    // A time of the row's own for one half, else its one time for both.
    let said = |v: &Value, k: &str, updated: i64| v[k].as_i64().map_or(updated, |t| t.min(horizon));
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
            let (history, ours) = title_times(&tx, &key)?;
            if history && ours.marks >= updated && ours.place >= updated {
                again_media.push(name);
                continue;
            }
            if apply_deletion(&tx, &key, updated)? {
                again_media.push(name);
            }
            applied += 1;
            continue;
        }
        // The title was removed before it came back: a device that missed the removal hears of it
        // from the title's newer row, and lets go of the episodes from before it.
        if let Some(at) = m["deleted_at"].as_i64().map(|t| t.min(horizon)) {
            if deleted_at(&tx, &key)?.is_none_or(|known| known < at) {
                apply_deletion(&tx, &key, at)?;
            }
        }
        let theirs = Times {
            marks: said(m, "marks_at", updated),
            place: said(m, "place_at", updated),
        };
        let (history, ours) = title_times(&tx, &key)?;
        // An older copy (this device's own last upload, or another device's) never undoes an
        // un-save, un-like or unmark made here since, nor anything removed since.
        let gone = deleted_at(&tx, &key)?.unwrap_or(0);
        let marks = theirs.marks > ours.marks.max(gone);
        let place = theirs.place > ours.place.max(gone);
        if ours.marks > theirs.marks || ours.place > theirs.place {
            again_media.push(name);
        }
        if !(marks || place) {
            continue;
        }
        let stored = media_item(&tx, &key)?;
        let details = unknown_details(stored.as_ref().map(|s| &s.meta), &m["meta"]);
        upsert_meta(&tx, &kind, &id, &addon, &details)?;
        settle_times(&tx, &key)?;
        let shown = if history {
            title_state(&tx, &key)?.1
        } else {
            0
        };
        if marks {
            tx.execute(
                "UPDATE media SET saved=?2,watched=?3,liked=?4,marks_at=?5,watched_at=CASE WHEN ?3 THEN ?6 END WHERE key=?1",
                params![key, m["saved"] == true, m["watched"] == true, m["liked"].as_i64().unwrap_or(0).clamp(-1, 1),
                    theirs.marks, m["watched_at"].as_i64().map(|t| t.min(horizon))],
            )?;
        }
        if place {
            tx.execute(
                "UPDATE media SET position_ms=?2,duration_ms=?3,watched_ms=?4,video_id=?5,place_at=?6 WHERE key=?1",
                params![key, number(m, "position_ms"), number(m, "duration_ms"), number(m, "watched_ms"),
                    m["video_id"].as_str(), theirs.place],
            )?;
        }
        let (_, now) = title_times(&tx, &key)?;
        tx.execute(
            "UPDATE media SET updated=?2 WHERE key=?1",
            params![key, now.last().max(shown)],
        )?;
        if !title_state(&tx, &key)?.0 {
            record_cleared(&tx, &key, now.last())?;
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
        if deleted_at(&tx, &key)?.is_some_and(|t| t >= updated) {
            continue;
        }
        let (their_mark, their_place) = (said(p, "mark_at", updated), said(p, "place_at", updated));
        let ours: Option<(i64, i64)> = tx
            .prepare_cached("SELECT COALESCE(mark_at,updated),COALESCE(place_at,updated) FROM playback WHERE media_key=?1 AND video_id=?2")?
            .query_row([&key, &video], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        // A video not known here is taken whatever its times say.
        let (our_mark, our_place) = ours.unwrap_or((-1, -1));
        let (mark, place) = (their_mark > our_mark, their_place > our_place);
        if our_mark > their_mark || our_place > their_place {
            again_playback.push(json!({"type":kind,"id":id,"addon_url":addon,"video_id":video}));
        }
        if !(mark || place) {
            continue;
        }
        let stored = media_item(&tx, &key)?;
        let details = unknown_details(stored.as_ref().map(|s| &s.meta), &p["meta"]);
        let key = upsert_meta(&tx, &kind, &id, &addon, &details)?;
        tx.execute(
            "INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,watched,updated,mark_at,place_at)
             VALUES(?1,?2,0,0,0,0,0,0,0) ON CONFLICT(media_key,video_id) DO UPDATE SET
               mark_at=COALESCE(mark_at,updated),place_at=COALESCE(place_at,updated)",
            params![key, video],
        )?;
        if mark {
            tx.execute(
                "UPDATE playback SET watched=?3,mark_at=?4 WHERE media_key=?1 AND video_id=?2",
                params![key, video, p["watched"] == true, their_mark],
            )?;
        }
        if place {
            tx.execute(
                "UPDATE playback SET position_ms=?3,duration_ms=?4,watched_ms=?5,place_at=?6 WHERE media_key=?1 AND video_id=?2",
                params![key, video, number(p, "position_ms"), number(p, "duration_ms"), number(p, "watched_ms"), their_place],
            )?;
        }
        applied += tx.execute(
            "UPDATE playback SET updated=MAX(mark_at,place_at,?3) WHERE media_key=?1 AND video_id=?2",
            params![key, video, if ours.is_some() { 0 } else { updated }],
        )?;
    }
    tx.commit()?;
    Ok(json!({"applied":applied,"again_media":again_media,"again_playback":again_playback}))
}
pub(crate) fn cache_metas(
    db: &mut Connection,
    body: &Value,
    kind: &str,
    addon: &str,
) -> Result<()> {
    let tx = db.transaction()?;
    let listed = body
        .get("metas")
        .and_then(Value::as_array)
        .into_iter()
        .flat_map(|metas| metas.iter().take(2000));
    let single = body.get("meta").filter(|m| m.is_object());
    for meta in listed.chain(single) {
        if let Some(id) = meta.get("id").and_then(Value::as_str) {
            let kind = meta.get("type").and_then(Value::as_str).unwrap_or(kind);
            upsert_meta_with(&tx, kind, id, addon, meta, true)?;
        }
    }
    tx.commit()?;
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

    #[test]
    fn metadata_merge_refreshes_eviction_time_only_without_history() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/test-data/db-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = open(&dir).unwrap();
        let addon = "https://v3-cinemeta.strem.io/manifest.json";
        let seen = upsert_meta(&db, "movie", "tt1", addon, &json!({"name":"A"})).unwrap();
        let saved = upsert_meta(&db, "movie", "tt2", addon, &json!({"name":"A"})).unwrap();
        db.execute("UPDATE media SET saved=1 WHERE key=?1", [&saved])
            .unwrap();
        db.execute("UPDATE media SET updated=1", []).unwrap();
        for id in ["tt1", "tt2"] {
            upsert_meta(&db, "movie", id, addon, &json!({"name":"B"})).unwrap();
        }
        let updated = |key: &str| -> i64 {
            db.query_row("SELECT updated FROM media WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert!(
            updated(&seen) > 1,
            "catalog row must count as recently seen"
        );
        assert_eq!(updated(&saved), 1, "history order must not change");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unchanged_catalog_metadata_is_not_rewritten() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/test-data/db-noop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = open(&dir).unwrap();
        let addon = "https://a.test/manifest.json";
        let body = json!({"metas":[{"id":"tt1","type":"movie","name":"Film"}]});
        cache_metas(&mut db, &body, "movie", addon).unwrap();
        let key = identity("movie", "tt1", addon);
        let recent = now() - 10;
        db.execute(
            "UPDATE media SET updated=?2 WHERE key=?1",
            params![key, recent],
        )
        .unwrap();
        let changes = |db: &Connection| -> i64 {
            db.query_row("SELECT total_changes()", [], |r| r.get(0))
                .unwrap()
        };
        let before = changes(&db);
        cache_metas(&mut db, &body, "movie", addon).unwrap();
        assert_eq!(changes(&db), before, "an identical re-fetch writes nothing");
        let updated = |db: &Connection| -> i64 {
            db.query_row("SELECT updated FROM media WHERE key=?1", [&key], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(updated(&db), recent);
        // A stale recency is still refreshed so eviction keeps seen titles.
        db.execute("UPDATE media SET updated=1 WHERE key=?1", [&key])
            .unwrap();
        cache_metas(&mut db, &body, "movie", addon).unwrap();
        assert!(updated(&db) > 1);
        // Changed metadata is written.
        let changed = json!({"metas":[{"id":"tt1","type":"movie","name":"Film 2"}]});
        cache_metas(&mut db, &changed, "movie", addon).unwrap();
        let meta: String = db
            .query_row("SELECT meta FROM media WHERE key=?1", [&key], |r| r.get(0))
            .unwrap();
        assert!(meta.contains("Film 2"));
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn passive_catalog_cache_never_reattributes_or_strips_history_rows() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/test-data/db-passive-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = open(&dir).unwrap();
        let a = "https://a.test/manifest.json";
        let b = "https://b.test/manifest.json";
        let collection = json!({"id":"c1","name":"Saga"});
        // Saved with relationships supplied by addon A (explicit mutation).
        let saved = upsert_meta(
            &db,
            "movie",
            "tt1",
            a,
            &json!({"name":"Film","collection":collection}),
        )
        .unwrap();
        db.execute("UPDATE media SET saved=1 WHERE key=?1", [&saved])
            .unwrap();
        // A history-free row from A that B's catalog also lists.
        let seen = upsert_meta(
            &db,
            "movie",
            "tt2",
            a,
            &json!({"name":"Seen","collection":collection}),
        )
        .unwrap();
        // Another addon's catalog lists the same IMDb ids with different data.
        let body = json!({"metas":[
            {"id":"tt1","type":"movie","name":"Film (B)","collection":{"id":"other","name":"Other"}},
            {"id":"tt2","type":"movie","name":"Seen (B)"}
        ]});
        cache_metas(&mut db, &body, "movie", b).unwrap();
        let row = |key: &str| -> (String, Value) {
            db.query_row(
                "SELECT addon_url,meta FROM media WHERE key=?1",
                [key],
                |r| {
                    Ok((
                        r.get(0)?,
                        serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
                    ))
                },
            )
            .unwrap()
        };
        let (addon, meta) = row(&saved);
        assert_eq!(addon, a, "history row keeps its source");
        assert_eq!(
            meta["collection"], collection,
            "relationships are not stripped or replaced"
        );
        assert_eq!(
            meta["name"], "Film (B)",
            "non-relationship metadata still refreshes"
        );
        // A row with no history is still re-attributed by a passive refresh (cache behaviour unchanged).
        let (addon, meta) = row(&seen);
        assert_eq!(addon, b);
        assert!(meta.get("collection").is_none());
        // An explicit mutation still switches the source of a history row.
        upsert_meta(&db, "movie", "tt1", b, &json!({"name":"Film"})).unwrap();
        assert_eq!(row(&saved).0, b);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
