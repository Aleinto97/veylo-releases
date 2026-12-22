use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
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
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(crate) fn open(path: &Path) -> Result<Connection> {
    std::fs::create_dir_all(path)?;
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
    // SQLite's recommended open-time form: refreshes only drifted statistics, with a bounded
    // analysis, so even a large store opens quickly. A failure is harmless.
    let _ = db.execute_batch("PRAGMA optimize=0x10002;");
    Ok(db)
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
}
impl Media {
    pub fn in_library(&self) -> bool {
        self.saved || self.watched || self.position > 0 || self.liked != 0 || self.watched_ms > 0
    }

    pub fn value(&self) -> Value {
        let mut v = if self.meta.is_object() {
            self.meta.clone()
        } else {
            json!({})
        };
        let o = v.as_object_mut().unwrap();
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
        if let Some(id) = &self.video_id {
            o.insert("video_id".into(), json!(id));
        }
        v
    }
}
// Keep every media projection on the same mapper, including per-video completion.
const MEDIA_SELECT: &str = "SELECT key,type,raw_id,addon_url,meta,saved,watched,position_ms,duration_ms,watched_ms,liked,video_id,COALESCE((SELECT watched FROM playback WHERE media_key=media.key AND video_id=media.video_id),0) FROM media";

fn media_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Media> {
    Ok(Media {
        key: r.get(0)?,
        kind: r.get(1)?,
        id: r.get(2)?,
        addon: r.get(3)?,
        meta: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or(json!({})),
        saved: r.get(5)?,
        watched: r.get(6)?,
        position: r.get(7)?,
        duration: r.get(8)?,
        watched_ms: r.get(9)?,
        liked: r.get(10)?,
        video_id: r.get(11)?,
        video_watched: r.get(12)?,
    })
}

fn media_list(db: &Connection, filter: &str) -> Result<Vec<Media>> {
    let mut stmt =
        db.prepare_cached(&format!("{MEDIA_SELECT}{filter} ORDER BY updated DESC,key"))?;
    let rows = stmt.query_map([], media_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Recommendation/collection input: every history row plus the most recently
/// seen catalog rows, not the whole (up to 10k-row) metadata cache.
const PERSONAL_CANDIDATES: usize = 1500;
pub(crate) fn personal_media(db: &Connection) -> Result<Vec<Media>> {
    media_list(
        db,
        &format!(
            " WHERE saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0
              OR key IN (SELECT key FROM media ORDER BY updated DESC,key LIMIT {PERSONAL_CANDIDATES})"
        ),
    )
}

pub(crate) fn library(db: &Connection) -> Result<Vec<Media>> {
    // Match Media::in_library without loading/parsing inactive catalog metadata.
    media_list(
        db,
        " WHERE saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0",
    )
}

pub(crate) fn media_item(db: &Connection, key: &str) -> Result<Option<Media>> {
    // media.key is already a primary key; no sort, scan, or schema migration needed.
    Ok(db
        .prepare_cached(&format!("{MEDIA_SELECT} WHERE key=?1"))?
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
    if replace_source {
        // Explicit relationships belong to their supplying addon, not an ID alone.
        for field in RELATIONSHIP_FIELDS {
            merged.as_object_mut().unwrap().remove(field);
        }
    }
    let mut size = serde_json::to_vec(&merged)?.len();
    if let Some(new) = value.as_object() {
        for (k, v) in new {
            if v.is_null() {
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
            "video_id":r.get::<_,Option<String>>(11)?,"updated":r.get::<_,i64>(12)?,"history":history}),
        )
    };
    let columns = "m.key,m.type,m.raw_id,m.addon_url,m.meta,m.saved,m.watched,m.position_ms,m.duration_ms,m.watched_ms,m.liked,m.video_id";
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {columns},m.updated AS at,1 FROM media m
         WHERE {HISTORY} AND m.updated>=?1 AND (m.updated>?1 OR m.key>?2)
         UNION ALL
         SELECT {columns},c.cleared_at AS at,0 FROM cleared_media c JOIN media m ON m.key=c.key
         WHERE NOT {HISTORY} AND c.cleared_at>=?1 AND (c.cleared_at>?1 OR c.key>?2)
         ORDER BY at,1 LIMIT 5000"
    ))?;
    let media = stmt
        .query_map(params![media_since, media_after_key], map_media)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let map_playback = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(
            json!({"key":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"id":r.get::<_,String>(2)?,"addon_url":r.get::<_,String>(3)?,
            "video_id":r.get::<_,String>(4)?,"position_ms":r.get::<_,i64>(5)?,"duration_ms":r.get::<_,i64>(6)?,
            "watched_ms":r.get::<_,i64>(7)?,"watched":r.get::<_,bool>(8)?,"updated":r.get::<_,i64>(9)?}),
        )
    };
    let mut playback = if let (Some(after_m), Some(after_v)) =
        (playback_after_media, playback_after_video)
    {
        let mut stmt = db.prepare_cached(
            "SELECT p.media_key,m.type,m.raw_id,m.addon_url,p.video_id,p.position_ms,p.duration_ms,p.watched_ms,p.watched,p.updated
             FROM playback p JOIN media m ON m.key=p.media_key
             WHERE p.updated>?1 OR (p.updated=?1 AND (p.media_key>?2 OR (p.media_key=?2 AND p.video_id>?3)))
             ORDER BY p.updated,p.media_key,p.video_id LIMIT 20000",
        )?;
        let rows = stmt
            .query_map(params![playback_since, after_m, after_v], map_playback)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    } else {
        let mut stmt = db.prepare_cached(
            "SELECT p.media_key,m.type,m.raw_id,m.addon_url,p.video_id,p.position_ms,p.duration_ms,p.watched_ms,p.watched,p.updated
             FROM playback p JOIN media m ON m.key=p.media_key
             WHERE p.updated>?1 ORDER BY p.updated,p.media_key,p.video_id LIMIT 20000",
        )?;
        let rows = stmt
            .query_map([playback_since], map_playback)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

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

    let media_more = media.len() == MEDIA_LIMIT;
    let playback_more = playback.len() == PLAYBACK_LIMIT;
    Ok(json!({
        "media": media,
        "playback": playback,
        "media_more": media_more,
        "playback_more": playback_more,
        "now": now(),
    }))
}

/// Another device's changes (as `sync_changes` lists them, `deleted` for a title it forgot): each
/// title and per-video record replaces this one's only when it is newer, and keeps its own time
/// so it isn't listed again as a change of this device's. Per-title deletion tombstones block older
/// playback records from resurrecting forgotten titles across page boundaries.
pub(crate) fn sync_apply(db: &mut Connection, request: &Value) -> Result<Value> {
    let tx = db.transaction()?;
    let mut applied = 0;
    // A device with a far-future clock must not lock a row or tombstone against every
    // later honest write: remote times are clamped to a small skew allowance.
    let horizon = now().saturating_add(MAX_REMOTE_SKEW_SECS);
    let field = |v: &Value, k: &str| {
        v[k].as_str()
            .filter(|s| !s.is_empty() && s.len() <= 2048)
            .map(str::to_owned)
    };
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
        let (history, changed) = title_state(&tx, &key)?;
        if history && changed >= updated {
            continue;
        }
        if m["deleted"] == true {
            tx.execute(
                "INSERT INTO deleted_media(key,deleted_at) VALUES(?1,?2)
                 ON CONFLICT(key) DO UPDATE SET deleted_at=MAX(deleted_media.deleted_at,excluded.deleted_at)",
                params![key, updated],
            )?;
            tx.execute(
                "DELETE FROM playback WHERE media_key=?1 AND updated<=?2",
                params![key, updated],
            )?;
            // Episodes watched or marked after the deletion stay, and with them their title's row.
            let later: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM playback WHERE media_key=?1 AND (watched<>0 OR position_ms>0 OR watched_ms>0))",
                [&key],
                |r| r.get(0),
            )?;
            if later {
                tx.execute(
                    "UPDATE media SET saved=0,watched=0,position_ms=0,duration_ms=0,watched_ms=0,liked=0,video_id=NULL WHERE key=?1",
                    [&key],
                )?;
                record_cleared(&tx, &key, updated)?;
            } else {
                tx.execute("DELETE FROM playback WHERE media_key=?1", [&key])?;
                tx.execute("DELETE FROM media WHERE key=?1", [&key])?;
            }
            applied += 1;
            continue;
        }
        // An older copy (this device's own last upload, or another device's) never undoes an
        // un-save, un-like or unmark made here since.
        if changed >= updated || deleted_at(&tx, &key)?.is_some_and(|t| t >= updated) {
            continue;
        }
        let meta = if m["meta"].is_object() {
            m["meta"].clone()
        } else {
            json!({})
        };
        upsert_meta(&tx, &kind, &id, &addon, &meta)?;
        tx.execute(
            "UPDATE media SET saved=?2,watched=?3,position_ms=?4,duration_ms=?5,watched_ms=?6,liked=?7,video_id=?8,updated=?9 WHERE key=?1",
            params![key, m["saved"] == true, m["watched"] == true, m["position_ms"].as_i64().unwrap_or(0).max(0),
                m["duration_ms"].as_i64().unwrap_or(0).max(0), m["watched_ms"].as_i64().unwrap_or(0).max(0),
                m["liked"].as_i64().unwrap_or(0).clamp(-1, 1), m["video_id"].as_str(), updated],
        )?;
        if !title_state(&tx, &key)?.0 {
            record_cleared(&tx, &key, updated)?;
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
        // The title's name comes with episodes marked on their own; one already known here stays.
        let unnamed = p["meta"].is_object()
            && media_item(&tx, &key)?
                .is_none_or(|m| m.meta["name"].as_str().unwrap_or("").is_empty());
        let meta = if unnamed {
            p["meta"].clone()
        } else {
            json!({})
        };
        let key = upsert_meta(&tx, &kind, &id, &addon, &meta)?;
        applied += tx.execute(
            "INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,watched,updated) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(media_key,video_id) DO UPDATE SET position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,
               watched_ms=excluded.watched_ms,watched=excluded.watched,updated=excluded.updated WHERE playback.updated<excluded.updated",
            params![key, video, p["position_ms"].as_i64().unwrap_or(0).max(0), p["duration_ms"].as_i64().unwrap_or(0).max(0),
                p["watched_ms"].as_i64().unwrap_or(0).max(0), p["watched"] == true, updated],
        )?;
    }
    tx.commit()?;
    Ok(json!({"applied":applied}))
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
