//! Titles from a backup or another service, added to what this device already has.
use crate::db;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const MAX_TITLES: usize = 20_000;
const MAX_VIDEOS: usize = 5_000;

/// Add `items` (`type`, `id`, optional `name`, `year`, `saved`, `watched`, `liked`, `position_ms`,
/// `duration_ms`, `watched_ms`, `video_id`, `updated`, and `videos` with the same progress fields
/// per video). An import only ever adds: nothing here is un-saved or unmarked, a newer place in a
/// film stays, and so do a known title's name and add-on. It keeps the times it brings, except
/// that a title removed here since then is dated just after the removal, or the removal would win
/// again on the next sync. Answers how many titles changed something.
pub(crate) fn import_history(db: &mut Connection, req: &Value) -> Result<Value> {
    let fallback = crate::addon::normalize(crate::text(req, "addon_url")?, true)?;
    let items = req["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    ensure!(items.len() <= MAX_TITLES, "Too many titles in one import");
    let tx = db.transaction()?;
    let mut imported = 0;
    for item in items {
        let id = item["id"].as_str().unwrap_or_default();
        let kind = item["type"].as_str().unwrap_or("movie");
        if id.is_empty() || id.len() > 2048 || kind.is_empty() || kind.len() > 64 {
            continue;
        }
        if import_title(&tx, kind, id, &fallback, item)? {
            imported += 1;
        }
    }
    tx.commit()?;
    Ok(json!({ "imported": imported }))
}

fn import_title(
    tx: &Connection,
    kind: &str,
    id: &str,
    fallback: &str,
    item: &Value,
) -> Result<bool> {
    let number = |v: &Value, k: &str| v[k].as_i64().unwrap_or(0).max(0);
    let videos: Vec<&Value> = item["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| {
            v["id"]
                .as_str()
                .is_some_and(|x| (1..=512).contains(&x.len()))
        })
        .filter(|v| {
            v["watched"] == true || number(v, "position_ms") > 0 || number(v, "watched_ms") > 0
        })
        .take(MAX_VIDEOS)
        .collect();
    let (saved, watched) = (item["saved"] == true, item["watched"] == true);
    let liked = item["liked"].as_i64().unwrap_or(0).clamp(-1, 1);
    let (position, duration) = (number(item, "position_ms"), number(item, "duration_ms"));
    let measured = number(item, "watched_ms");
    let title_marks = saved || watched || liked != 0 || position > 0 || measured > 0;
    if !title_marks && videos.is_empty() {
        return Ok(false);
    }

    // The title as this device knows it, from whichever add-on; a backup names no add-on.
    let addon: String = tx
        .query_row(
            "SELECT addon_url FROM media WHERE type=?1 AND raw_id=?2
             ORDER BY (saved<>0 OR watched<>0 OR position_ms>0 OR liked<>0 OR watched_ms>0) DESC,updated DESC LIMIT 1",
            params![kind, id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| fallback.to_owned());
    let key = db::identity(kind, id, &addon);
    let known = db::media_item(tx, &key)?;
    let mut meta = serde_json::Map::new();
    for (field, value) in [("name", &item["name"]), ("releaseInfo", &item["year"])] {
        let has = known
            .as_ref()
            .is_some_and(|m| m.meta[field].as_str().is_some_and(|x| !x.is_empty()));
        if let Some(v) = value.as_str().filter(|v| !v.is_empty() && !has) {
            meta.insert(field.into(), json!(v));
        } else if field == "name" && !has {
            meta.insert(field.into(), json!(id));
        }
    }

    let now = db::now();
    let (history, changed) = db::title_state(tx, &key)?;
    // Later than a deletion or clearing here, so that this device's other half (the account)
    // takes the title back too.
    let removed = db::deleted_at(tx, &key)?.unwrap_or(0);
    let stamp = |v: &Value, floor: i64| {
        v["updated"]
            .as_i64()
            .filter(|t| *t > 0)
            .map_or(now, |t| t.min(now + db::MAX_REMOTE_SKEW_SECS))
            .max(floor.saturating_add(1))
    };
    db::upsert_meta(tx, kind, id, &addon, &Value::Object(meta))?;

    let mut wrote = false;
    for v in videos {
        let video = v["id"].as_str().unwrap_or_default();
        let local: Option<(i64, i64, i64, bool, i64)> = tx
            .query_row(
                "SELECT position_ms,duration_ms,watched_ms,watched,updated FROM playback WHERE media_key=?1 AND video_id=?2",
                params![key, video],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let theirs = (
            number(v, "position_ms"),
            number(v, "duration_ms"),
            number(v, "watched_ms"),
            v["watched"] == true,
        );
        let (merged, floor) = match local {
            None => (theirs, removed),
            Some((p, d, m, w, at)) => {
                let newer = v["updated"].as_i64().is_some_and(|t| t > at) || (p == 0 && m == 0);
                let (p2, d2) = if newer && theirs.0 > 0 {
                    (theirs.0, theirs.1)
                } else {
                    (p, d)
                };
                let merged = (p2, d2, m.max(theirs.2), w || theirs.3);
                if merged == (p, d, m, w) {
                    continue;
                }
                (merged, removed.max(at))
            }
        };
        tx.execute(
            "INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,watched,updated) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(media_key,video_id) DO UPDATE SET position_ms=excluded.position_ms,duration_ms=excluded.duration_ms,
               watched_ms=excluded.watched_ms,watched=excluded.watched,updated=excluded.updated",
            params![key, video, merged.0, merged.1, merged.2, merged.3, stamp(v, floor)],
        )?;
        wrote = true;
    }

    if title_marks {
        let before = db::media_item(tx, &key)?.filter(|_| history);
        // An older copy fills in what is missing; only a newer one moves where you are.
        let newer = item["updated"].as_i64().is_some_and(|t| t > changed);
        let (was_saved, was_watched, was_liked, was_position, was_measured) =
            before.as_ref().map_or((false, false, 0, 0, 0), |m| {
                (m.saved, m.watched, m.liked, m.position, m.watched_ms)
            });
        let moves = position > 0 && (was_position == 0 || newer) && position != was_position;
        let next_liked = if was_liked == 0 { liked } else { was_liked };
        let next = (
            was_saved || saved,
            was_watched || watched,
            next_liked,
            was_measured.max(measured),
        );
        if moves || next != (was_saved, was_watched, was_liked, was_measured) {
            tx.execute(
                "UPDATE media SET saved=?2,watched=?3,liked=?4,watched_ms=?5,updated=?6 WHERE key=?1",
                params![key, next.0, next.1, next.2, next.3, stamp(item, removed.max(changed))],
            )?;
            if moves {
                tx.execute(
                    "UPDATE media SET position_ms=?2,duration_ms=?3,video_id=COALESCE(?4,video_id) WHERE key=?1",
                    params![key, position, duration, item["video_id"].as_str()],
                )?;
            }
            wrote = true;
        }
    }
    Ok(wrote)
}
