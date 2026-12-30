//! Titles from a backup or another service, added to what this device already has.
use crate::db;
use crate::store::{Change, Store, Video};
use veylo_base::error::{ensure, Result};
use veylo_base::json;
use veylo_base::json::Value;

const MAX_TITLES: usize = 20_000;
const MAX_VIDEOS: usize = 5_000;

/// Add `items` (`type`, `id`, optional `name`, `year`, `saved`, `watched`, `liked`, `position_ms`,
/// `duration_ms`, `watched_ms`, `video_id`, `updated`, and `videos` with the same progress fields
/// per video). An import only ever adds: nothing here is un-saved or unmarked, a newer place in a
/// film stays, and so do a known title's name and add-on. It keeps the times it brings, except
/// that a title removed here since then is dated just after the removal, or the removal would win
/// again on the next sync. Answers how many titles changed something.
pub(crate) fn import_history(db: &mut Store, req: &Value) -> Result<Value> {
    let fallback = crate::addon::normalize(crate::text(req, "addon_url")?, true)?;
    let items = req["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    ensure!(items.len() <= MAX_TITLES, "Too many titles in one import");
    let mut tx = db.change();
    let mut imported = 0;
    for item in items {
        let id = item["id"].as_str().unwrap_or_default();
        let kind = item["type"].as_str().unwrap_or("movie");
        if id.is_empty() || id.len() > 2048 || kind.is_empty() || kind.len() > 64 {
            continue;
        }
        if import_title(&mut tx, kind, id, &fallback, item)? {
            imported += 1;
        }
    }
    tx.commit()?;
    Ok(json!({ "imported": imported }))
}

fn import_title(
    tx: &mut Change,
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
    let known = db::titles_of(tx.tables(), kind, id);
    let known = known.max_by_key(|(_, title)| (title.is_yours(), title.updated));
    let addon = known.map_or(fallback, |(_, title)| &title.addon).to_owned();
    let key = db::identity(kind, id, &addon);
    let known = db::media_item(tx, &key);
    let mut meta = json::Map::new();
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
    let (history, times) = db::title_times(tx.tables(), &key);
    // Later than a deletion or clearing here, so that this device's other half (the account)
    // takes the title back too.
    let removed = tx.tables().forgotten.get(&key).copied().unwrap_or(0);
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
        // What is here, with the times of its mark and of the place in it.
        let local = tx.tables().video(&key, video).cloned();
        let theirs = (
            number(v, "position_ms"),
            number(v, "duration_ms"),
            number(v, "watched_ms"),
            v["watched"] == true,
        );
        let (merged, floor, marked, moved) = match &local {
            None => (theirs, removed, theirs.3, theirs.0 > 0 || theirs.2 > 0),
            Some(here) => {
                let (p, d) = (here.position, here.duration);
                let (m, w) = (here.watched_ms, here.watched);
                let at = here.place_time();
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
                let floor = removed.max(here.mark_time()).max(at);
                (
                    merged,
                    floor,
                    merged.3 != w,
                    (merged.0, merged.1, merged.2) != (p, d, m),
                )
            }
        };
        // Only the half that the import changed takes its time (see `ADDED_COLUMNS` in db.rs).
        let at = stamp(v, floor);
        let time = |changed: bool, was: fn(&Video) -> i64| match changed {
            true => Some(at),
            false => Some(local.as_ref().map_or(0, was)),
        };
        let new = Video {
            position: merged.0,
            duration: merged.1,
            watched_ms: merged.2,
            watched: merged.3,
            updated: at,
            mark_at: time(marked, Video::mark_time),
            place_at: time(moved, Video::place_time),
        };
        tx.put_video(&key, video, new);
        wrote = true;
    }

    if title_marks {
        let was = tx.tables().titles.get(&key).cloned().filter(|_| history);
        let was = was.unwrap_or_default();
        // An older copy fills in what is missing; only a newer one moves where you are.
        let newer = item["updated"].as_i64().is_some_and(|t| t > times.place);
        let (was_saved, was_watched, was_liked) = (was.saved, was.watched, was.liked);
        let (was_position, was_measured) = (was.position, was.watched_ms);
        let moves = position > 0 && (was_position == 0 || newer) && position != was_position;
        let next_liked = if was_liked == 0 { liked } else { was_liked };
        let next = (
            was_saved || saved,
            was_watched || watched,
            next_liked,
            was_measured.max(measured),
        );
        let marks = (next.0, next.1, next.2) != (was_saved, was_watched, was_liked);
        if moves || marks || next.3 != was_measured {
            let floor = removed.max(times.marks).max(times.place);
            let at = stamp(item, floor);
            db::settle_times(tx, &key);
            if let Some(title) = tx.title(&key) {
                if next.1 && !title.watched {
                    title.watched_at = Some(at);
                }
                (title.saved, title.watched, title.liked, title.watched_ms) = next;
                title.updated = at;
                if marks {
                    title.marks_at = Some(at);
                }
                if moves || next.3 != was_measured {
                    title.place_at = Some(at);
                }
                if moves {
                    (title.position, title.duration) = (position, duration);
                    if let Some(video) = item["video_id"].as_str() {
                        title.video = Some(video.to_owned());
                    }
                }
            }
            wrote = true;
        }
    }
    Ok(wrote)
}
