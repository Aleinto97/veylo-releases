//! The Home shelves as they last loaded, kept on disk so the next launch shows them at once
//! while the live catalogues load (a catalogue answer is cached 15 minutes, BetterPosters'
//! charts not at all, so most launches waited on the network for every shelf).
//!
//! Only what a shelf draws and opens is kept. Inline streams are left out, as the core leaves
//! them out of its own response cache. The file is private to the user like the rest of the
//! store.
use super::{backend, write_soon, Media};
use std::{path::Path, sync::Arc};
use veylo_base::json;
use veylo_base::json::Value;

const FILE: &str = "home-rows.json";
const VERSION: u64 = 1;
/// A saved Home older than this is not shown: its charts have moved on.
const MAX_AGE_SECS: i64 = 14 * 24 * 3600;

/// One shelf: its place on Home, its title and its titles.
pub type SavedRow = (usize, String, Vec<Media>);

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Home's shelves by their place.
pub type HomeRows = std::collections::BTreeMap<usize, (String, Vec<Arc<Media>>)>;

/// Keeps these shelves for the next launch. Blocking: up to 850 titles are written out.
pub fn save_home_rows(rows: HomeRows) {
    let text = home_text(&rows, now_secs());
    write_soon(backend().data_dir.join(FILE), text);
}

/// The shelves the last launch saved, if they are recent. Blocking: reads a file.
pub fn saved_home_rows() -> Vec<SavedRow> {
    read_home(&backend().data_dir.join(FILE), now_secs())
}

fn home_text(rows: &HomeRows, now: i64) -> String {
    let rows: Vec<Value> = rows
        .iter()
        .map(|(i, (name, items))| {
            json!({"i": i, "name": name, "items": items.iter().map(|m| to_json(m)).collect::<Vec<_>>()})
        })
        .collect();
    json!({"version": VERSION, "saved": now, "rows": rows}).to_string()
}

fn read_home(path: &Path, now: i64) -> Vec<SavedRow> {
    let Some(v) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| json::from_str::<Value>(&t).ok())
    else {
        return vec![];
    };
    let saved = v["saved"].as_i64().unwrap_or(0);
    if v["version"].as_u64() != Some(VERSION) || !(0..MAX_AGE_SECS).contains(&(now - saved)) {
        return vec![];
    }
    v["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let i = usize::try_from(r["i"].as_u64()?).ok()?;
            let name = r["name"].as_str()?.to_owned();
            let items: Vec<Media> = r["items"]
                .as_array()?
                .iter()
                .filter_map(from_json)
                .collect();
            (!items.is_empty()).then_some((i, name, items))
        })
        .collect()
}

fn to_json(m: &Media) -> Value {
    let mut raw = m.raw.clone();
    strip_streams(&mut raw);
    json!({
        "id": m.id, "kind": m.kind, "name": m.name, "addon_url": m.addon_url,
        "poster": m.poster, "background": m.background, "description": m.description,
        "year": m.year, "genres": m.genres, "reason": m.reason, "liked": m.liked,
        "watched": m.watched, "saved": m.saved, "video_watched": m.video_watched,
        "again": m.again, "anew": m.anew, "seen_videos": m.seen_videos,
        "position_ms": m.position_ms, "duration_ms": m.duration_ms,
        "last_video_id": m.last_video_id, "raw": raw,
    })
}

fn from_json(v: &Value) -> Option<Media> {
    let text = |k: &str| v[k].as_str().map(str::to_owned);
    Some(Media {
        id: text("id").filter(|s| !s.is_empty())?,
        kind: text("kind")?,
        name: text("name")?,
        addon_url: text("addon_url").filter(|s| !s.is_empty())?,
        poster: text("poster").unwrap_or_default(),
        background: text("background").unwrap_or_default(),
        description: text("description").unwrap_or_default(),
        year: text("year").unwrap_or_default(),
        genres: crate::picks_rules::tidy_genres(
            v["genres"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        ),
        reason: text("reason").unwrap_or_default(),
        liked: v["liked"].as_i64().unwrap_or(0),
        watched: v["watched"].as_bool().unwrap_or(false),
        saved: v["saved"].as_bool().unwrap_or(false),
        video_watched: v["video_watched"].as_bool().unwrap_or(false),
        again: v["again"] == true,
        anew: v["anew"] == true,
        seen_videos: v["seen_videos"].as_i64().unwrap_or(0),
        position_ms: v["position_ms"].as_i64().unwrap_or(0),
        duration_ms: v["duration_ms"].as_i64().unwrap_or(0),
        last_video_id: text("last_video_id"),
        raw: v["raw"].clone(),
    })
}

/// Removes every `streams` field (an add-on's inline playable links), at any depth.
fn strip_streams(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.remove("streams");
            o.values_mut().for_each(strip_streams);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_streams),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film(id: &str) -> Arc<Media> {
        let raw = json!({"id": id, "type": "movie", "name": "Dune", "poster": "https://p/1.jpg",
            "imdb_id": id, "streams": [{"url": "https://addon.example/secret/play"}]});
        let mut m = Media::from_json(&raw, "https://addon.example/manifest.json").unwrap();
        m.poster = "https://image.tmdb.org/t/p/w780/x.jpg".into();
        m.reason = "Because you liked Arrival".into();
        Arc::new(m)
    }

    #[test]
    fn shelves_come_back_as_they_were_saved_without_streams() {
        let dir = veylo_base::temp::folder().unwrap();
        let path = dir.path().join(FILE);
        let second = film("tt2");
        let a = vec![film("tt1"), second.clone()];
        let b = vec![film("tt3")];
        let rows = [
            (0, ("Popular".into(), a)),
            (90, ("From the archive".into(), b)),
        ];
        let text = home_text(&HomeRows::from(rows), 1_000);
        assert!(!text.contains("secret"), "inline streams are not kept");
        std::fs::write(&path, text).unwrap();
        let rows = read_home(&path, 1_000 + 3600);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0, rows[0].1.as_str()), (0, "Popular"));
        assert_eq!((rows[1].0, rows[1].2.len()), (90, 1));
        let got = &rows[0].2[1];
        let mut want = (*second).clone();
        strip_streams(&mut want.raw);
        assert_eq!(got, &want);
    }

    #[test]
    fn old_missing_or_foreign_files_give_nothing() {
        let dir = veylo_base::temp::folder().unwrap();
        let path = dir.path().join(FILE);
        assert!(read_home(&path, 0).is_empty());
        let rows = HomeRows::from([(0, ("Popular".into(), vec![film("tt1")]))]);
        std::fs::write(&path, home_text(&rows, 1_000)).unwrap();
        assert!(read_home(&path, 1_000 + MAX_AGE_SECS).is_empty());
        assert!(
            read_home(&path, 500).is_empty(),
            "saved in the future: clock moved"
        );
        std::fs::write(&path, r#"{"version": 99, "saved": 1000, "rows": []}"#).unwrap();
        assert!(read_home(&path, 1_000).is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(read_home(&path, 1_000).is_empty());
    }
}
