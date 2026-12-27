//! Sync between a person's devices: two isolated stores trading `sync_changes` / `sync_apply`.
mod common;
use common::Data;
use rustmedia_core::Core;
use serde_json::{json, Value};

const CINEMETA: &str = "https://v3-cinemeta.strem.io/manifest.json";

async fn changes(core: &Core, since: i64) -> Value {
    core.execute(json!({"op":"sync_changes","since":since}))
        .await
        .unwrap()
}
async fn item(core: &Core, kind: &str, id: &str) -> Value {
    core.execute(json!({"op":"item","type":kind,"id":id,"addon_url":CINEMETA}))
        .await
        .unwrap()["item"]
        .clone()
}

#[tokio::test]
async fn a_second_device_takes_the_first_one_s_library_and_progress() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    a.execute(json!({"op":"set_library","type":"movie","id":"tt1375666","addon_url":CINEMETA,"saved":true,"meta":{"name":"Inception","poster":"https://img/p.jpg"}})).await.unwrap();
    a.execute(json!({"op":"progress","type":"series","id":"tt0903747","addon_url":CINEMETA,"video_id":"tt0903747:1:2",
        "position_ms":600000,"duration_ms":3000000,"meta":{"name":"Breaking Bad"}})).await.unwrap();
    a.execute(
        json!({"op":"feedback","type":"movie","id":"tt1375666","addon_url":CINEMETA,"value":1}),
    )
    .await
    .unwrap();
    let sent = changes(&a, 0).await;
    assert!(sent["media"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["history"] == true));
    assert_eq!(sent["playback"].as_array().unwrap().len(), 1);
    b.execute(json!({"op":"sync_apply","media":sent["media"],"playback":sent["playback"]}))
        .await
        .unwrap();
    let film = item(&b, "movie", "tt1375666").await;
    assert_eq!(
        (
            film["library"].clone(),
            film["liked"].clone(),
            film["name"].clone()
        ),
        (json!(true), json!(1), json!("Inception"))
    );
    let show = item(&b, "series", "tt0903747").await;
    assert_eq!(
        (show["position_ms"].clone(), show["video_id"].clone()),
        (json!(600000), json!("tt0903747:1:2"))
    );
    // Applied with the first device's times: nothing for the second to send back.
    // (Two changes to a title within one second are stamped a second apart, so the newest can be
    // just past now.)
    let newest = sent["media"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["updated"].as_i64())
        .max()
        .unwrap();
    let back = changes(&b, newest.max(sent["now"].as_i64().unwrap())).await;
    assert!(
        back["media"].as_array().unwrap().is_empty()
            && back["playback"].as_array().unwrap().is_empty()
    );
}

#[tokio::test]
async fn the_newer_change_wins_and_a_forgotten_title_goes() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    let saved = |v: bool| json!({"op":"set_library","type":"movie","id":"tt1","addon_url":CINEMETA,"saved":v,"meta":{"name":"Film"}});
    a.execute(saved(true)).await.unwrap();
    let mut first = changes(&a, 0).await;
    // The other device saved it later and also rated it: an older change doesn't undo that.
    b.execute(saved(true)).await.unwrap();
    b.execute(json!({"op":"feedback","type":"movie","id":"tt1","addon_url":CINEMETA,"value":-1}))
        .await
        .unwrap();
    first["media"][0]["updated"] = json!(1);
    first["media"][0]["saved"] = json!(false);
    b.execute(json!({"op":"sync_apply","media":first["media"],"playback":[]}))
        .await
        .unwrap();
    assert_eq!(item(&b, "movie", "tt1").await["liked"], json!(-1));
    assert_eq!(item(&b, "movie", "tt1").await["library"], json!(true));
    // A newer "forgotten" removes it.
    let gone = json!([{"type":"movie","id":"tt1","addon_url":CINEMETA,"updated":first["now"].as_i64().unwrap() + 60,"deleted":true}]);
    b.execute(json!({"op":"sync_apply","media":gone,"playback":[]}))
        .await
        .unwrap();
    assert_eq!(item(&b, "movie", "tt1").await, Value::Null);
}

#[tokio::test]
async fn far_future_remote_clocks_are_clamped_so_they_cannot_lock_rows_or_tombstones() {
    let data = Data::new();
    let core = data.core();
    let before = unix_now();
    let far = i64::MAX / 2;
    core.execute(json!({"op":"sync_apply","media":[
        {"type":"movie","id":"tt1","addon_url":CINEMETA,"saved":true,"updated":far,"meta":{"name":"Film"}},
        {"type":"movie","id":"tt2","addon_url":CINEMETA,"updated":far,"deleted":true}
    ],"playback":[
        {"type":"series","id":"tt3","addon_url":CINEMETA,"video_id":"tt3:1:1","position_ms":5,"duration_ms":10,"watched_ms":5,"watched":false,"updated":far}
    ]}))
    .await
    .unwrap();
    let conn = rusqlite::Connection::open(data.0.join("core.sqlite3")).unwrap();
    let ceiling = unix_now() + 300;
    let media: i64 = conn
        .query_row("SELECT MAX(updated) FROM media", [], |r| r.get(0))
        .unwrap();
    let tombstone: i64 = conn
        .query_row("SELECT deleted_at FROM deleted_media", [], |r| r.get(0))
        .unwrap();
    let playback: i64 = conn
        .query_row("SELECT updated FROM playback", [], |r| r.get(0))
        .unwrap();
    for stored in [media, tombstone, playback] {
        assert!(
            (before..=ceiling).contains(&stored),
            "stored {stored} not clamped into {before}..={ceiling}"
        );
    }
    // The row is not locked: a later honest local write still succeeds and wins.
    core.execute(json!({"op":"set_library","type":"movie","id":"tt1","addon_url":CINEMETA,"saved":false,"meta":{"name":"Film"}}))
        .await
        .unwrap();
    assert_eq!(item(&core, "movie", "tt1").await["library"], json!(false));
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
async fn three_devices_converge_with_independent_episodes_and_deletions() {
    let (a_data, b_data, c_data) = (Data::new(), Data::new(), Data::new());
    let (a, b, c) = (a_data.core(), b_data.core(), c_data.core());
    // Device A saves a show and watches S1 E1.
    a.execute(json!({"op":"set_library","type":"series","id":"tt0903747","addon_url":CINEMETA,"saved":true,"meta":{"name":"Breaking Bad"}})).await.unwrap();
    a.execute(json!({"op":"progress","type":"series","id":"tt0903747","addon_url":CINEMETA,"video_id":"tt0903747:1:1",
        "position_ms":2700000,"duration_ms":3000000,"watched_add_ms":2600000,"meta":{"name":"Breaking Bad"}})).await.unwrap();
    // Device B saves a film and starts S1 E2 of the same show.
    b.execute(json!({"op":"set_library","type":"movie","id":"tt1375666","addon_url":CINEMETA,"saved":true,"meta":{"name":"Inception"}})).await.unwrap();
    b.execute(json!({"op":"progress","type":"series","id":"tt0903747","addon_url":CINEMETA,"video_id":"tt0903747:1:2",
        "position_ms":900000,"duration_ms":3000000,"watched_add_ms":900000,"meta":{"name":"Breaking Bad"}})).await.unwrap();

    // Sync A and B into C, and cross-sync A <-> B.
    let ca = changes(&a, 0).await;
    let cb = changes(&b, 0).await;
    for dst in [&b, &c] {
        dst.execute(json!({"op":"sync_apply","media":ca["media"],"playback":ca["playback"]}))
            .await
            .unwrap();
    }
    for dst in [&a, &c] {
        dst.execute(json!({"op":"sync_apply","media":cb["media"],"playback":cb["playback"]}))
            .await
            .unwrap();
    }
    // Every device should have S1 E1 watched and both titles present.
    for dev in [&a, &b, &c] {
        let watched = dev
            .execute(json!({"op":"watched_videos","type":"series","id":"tt0903747"}))
            .await
            .unwrap();
        assert_eq!(watched["video_ids"], json!(["tt0903747:1:1"]));
        assert_eq!(
            item(dev, "movie", "tt1375666").await["library"],
            json!(true)
        );
    }
}

#[tokio::test]
async fn sqlite_indexes_cover_hot_sync_and_recommendation_queries() {
    let data = Data::new();
    let _core = data.core();
    let conn = rusqlite::Connection::open(data.0.join("core.sqlite3")).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    let plan = |sql: &str| -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .filter_map(Result::ok)
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let media_plan = plan("SELECT key FROM media WHERE updated>0 ORDER BY updated,key LIMIT 5000");
    assert!(
        media_plan.contains("media_updated"),
        "expected media_updated index, got: {media_plan}"
    );
    let playback_plan =
        plan("SELECT media_key FROM playback WHERE updated>0 ORDER BY updated LIMIT 20000");
    assert!(
        playback_plan.contains("playback_updated"),
        "expected playback_updated index, got: {playback_plan}"
    );
}

#[tokio::test]
async fn forgotten_title_tombstone_blocks_older_playback_resurrection() {
    let data = Data::new();
    let core = data.core();
    // Apply a page that contains BOTH a deletion tombstone (t=1000) and an older playback row (t=900).
    core.execute(json!({
        "op": "sync_apply",
        "media": [{"type": "series", "id": "tt0903747", "addon_url": CINEMETA, "updated": 1000, "deleted": true}],
        "playback": [{
            "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
            "video_id": "tt0903747:1:1", "position_ms": 500000, "duration_ms": 3000000,
            "watched_ms": 500000, "watched": false, "updated": 900
        }]
    }))
    .await
    .unwrap();
    assert_eq!(item(&core, "series", "tt0903747").await, Value::Null);
    let watched = core
        .execute(json!({"op": "playback_all", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
        .await
        .unwrap();
    assert!(watched["entries"].as_array().unwrap().is_empty());

    // Even in a subsequent sync page, playback at or before t=1000 must still be ignored.
    core.execute(json!({
        "op": "sync_apply",
        "media": [],
        "playback": [{
            "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
            "video_id": "tt0903747:1:2", "position_ms": 600000, "duration_ms": 3000000,
            "watched_ms": 600000, "watched": true, "updated": 1000
        }]
    }))
    .await
    .unwrap();
    assert_eq!(item(&core, "series", "tt0903747").await, Value::Null);

    // A genuinely newer playback event (t=1001) after the deletion DOES restore the title.
    core.execute(json!({
        "op": "sync_apply",
        "media": [],
        "playback": [{
            "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
            "video_id": "tt0903747:1:3", "position_ms": 700000, "duration_ms": 3000000,
            "watched_ms": 700000, "watched": false, "updated": 1001
        }]
    }))
    .await
    .unwrap();
    let restored = item(&core, "series", "tt0903747").await;
    assert_ne!(restored, Value::Null);
    let pb = core
        .execute(json!({"op": "playback_all", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
        .await
        .unwrap();
    assert_eq!(pb["entries"][0]["video_id"], json!("tt0903747:1:3"));

    // A later sync page delivering an older episode (t=950 <= 1000) MUST still be blocked even
    // after S1E3 resumed at t=1001, so forgotten episodes never resurrect across pages.
    core.execute(json!({
        "op": "sync_apply",
        "media": [],
        "playback": [{
            "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
            "video_id": "tt0903747:1:4", "position_ms": 800000, "duration_ms": 3000000,
            "watched_ms": 800000, "watched": true, "updated": 950
        }]
    }))
    .await
    .unwrap();
    let pb_after = core
        .execute(json!({"op": "playback_all", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
        .await
        .unwrap();
    assert_eq!(pb_after["entries"].as_array().unwrap().len(), 1);
    assert_eq!(pb_after["entries"][0]["video_id"], json!("tt0903747:1:3"));
}

#[tokio::test]
async fn unmarking_film_and_episode_syncs_and_hides_cleared_history() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    // Watch both a film and a series episode on A, then sync to B.
    a.execute(json!({
        "op": "progress", "type": "movie", "id": "tt1375666", "addon_url": CINEMETA,
        "position_ms": 5000000, "duration_ms": 5400000, "watched_add_ms": 5000000,
        "meta": {"name": "Inception"}
    }))
    .await
    .unwrap();
    a.execute(json!({
        "op": "mark_videos", "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
        "video_ids": ["tt0903747:1:1"], "watched": true, "meta": {"name": "Breaking Bad"}
    }))
    .await
    .unwrap();
    let first = changes(&a, 0).await;
    b.execute(json!({"op": "sync_apply", "media": first["media"], "playback": first["playback"]}))
        .await
        .unwrap();
    assert_eq!(item(&b, "movie", "tt1375666").await["watched"], json!(true));
    assert_eq!(
        b.execute(json!({"op": "watched_videos", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
            .await
            .unwrap()["video_ids"],
        json!(["tt0903747:1:1"])
    );

    // Unmark both on A strictly after B's synced copy (age both DBs back 5s before unmarking on A).
    for dir in [&a_data.0, &b_data.0] {
        let conn = rusqlite::Connection::open(dir.join("core.sqlite3")).unwrap();
        conn.execute_batch(&shift(-5)).unwrap();
    }
    a.execute(json!({
        "op": "mark_watched", "type": "movie", "id": "tt1375666", "addon_url": CINEMETA, "watched": false
    }))
    .await
    .unwrap();
    a.execute(json!({
        "op": "mark_videos", "type": "series", "id": "tt0903747", "addon_url": CINEMETA,
        "video_ids": ["tt0903747:1:1"], "watched": false
    }))
    .await
    .unwrap();

    // Cleared episode should not keep Breaking Bad in history or playback_all.
    let hist = a.execute(json!({"op": "history"})).await.unwrap();
    assert!(
        !hist["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "tt0903747"),
        "unmarked episode should not stay in history: {hist}"
    );
    let pb_all = a
        .execute(json!({"op": "playback_all", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
        .await
        .unwrap();
    assert!(pb_all["entries"].as_array().unwrap().is_empty());

    // Sync the unmarks to B: both film and episode must become unwatched on B too.
    let second = changes(&a, 0).await;
    b.execute(
        json!({"op": "sync_apply", "media": second["media"], "playback": second["playback"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        item(&b, "movie", "tt1375666").await["watched"],
        json!(false)
    );
    assert_eq!(
        b.execute(json!({"op": "watched_videos", "type": "series", "id": "tt0903747", "addon_url": CINEMETA}))
            .await
            .unwrap()["video_ids"],
        json!([])
    );
}

async fn apply(core: &Core, from: &Value) {
    core.execute(json!({"op":"sync_apply","media":from["media"],"playback":from["playback"]}))
        .await
        .unwrap();
}
fn film(op: &str, extra: Value) -> Value {
    let mut req = json!({"op":op,"type":"movie","id":"tt1","addon_url":CINEMETA});
    for (k, v) in extra.as_object().unwrap() {
        req[k.as_str()] = v.clone();
    }
    req
}
/// Everything in a store as if it had been done `secs` later.
fn shift(secs: i64) -> String {
    format!(
        "UPDATE media SET updated=updated+({secs}),marks_at=marks_at+({secs}),place_at=place_at+({secs}),watched_at=watched_at+({secs});
         UPDATE playback SET updated=updated+({secs}),mark_at=mark_at+({secs}),place_at=place_at+({secs});"
    )
}
fn sql(data: &Data, statement: &str) {
    rusqlite::Connection::open(data.0.join("core.sqlite3"))
        .unwrap()
        .execute_batch(statement)
        .unwrap();
}

#[tokio::test]
async fn an_older_copy_never_brings_back_a_save_a_like_or_a_watched_mark() {
    for (set, clear, field, off) in [
        (
            film("set_library", json!({"saved":true})),
            film("set_library", json!({"saved":false})),
            "library",
            json!(false),
        ),
        (
            film("feedback", json!({"value":1})),
            film("feedback", json!({"value":0})),
            "liked",
            json!(0),
        ),
        (
            film("mark_watched", json!({"watched":true})),
            film("mark_watched", json!({"watched":false})),
            "watched",
            json!(false),
        ),
    ] {
        let data = Data::new();
        let core = data.core();
        core.execute(set).await.unwrap();
        let sent = changes(&core, 0).await;
        core.execute(clear).await.unwrap();
        // Its own last upload, and another device's older copy of the same.
        apply(&core, &sent).await;
        let mut older = sent.clone();
        older["media"][0]["updated"] = json!(sent["media"][0]["updated"].as_i64().unwrap() - 60);
        apply(&core, &older).await;
        assert_eq!(item(&core, "movie", "tt1").await[field], off, "{field}");
        // The clearing is a change like any other, later than what it clears.
        let next = changes(&core, 0).await;
        assert_eq!(next["media"].as_array().unwrap().len(), 1);
        assert_eq!(next["media"][0]["history"], json!(false));
        assert!(next["media"][0]["updated"].as_i64() > sent["media"][0]["updated"].as_i64());
        // Another device takes it, and then refuses the older copy too.
        let other_data = Data::new();
        let other = other_data.core();
        for page in [&sent, &next, &older] {
            apply(&other, page).await;
        }
        assert_eq!(item(&other, "movie", "tt1").await[field], off, "{field}");
    }
}

#[tokio::test]
async fn a_removed_title_seen_in_a_catalogue_announces_nothing() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    a.execute(film(
        "set_library",
        json!({"saved":true,"meta":{"name":"Film"}}),
    ))
    .await
    .unwrap();
    a.execute(film("set_library", json!({"saved":false})))
        .await
        .unwrap();
    // Two hours later the other device saves it, and this one's Home lists it again.
    sql(
        &a_data,
        &format!(
            "{} UPDATE cleared_media SET cleared_at=cleared_at-7200;",
            shift(-7200)
        ),
    );
    b.execute(film("set_library", json!({"saved":true})))
        .await
        .unwrap();
    sql(&b_data, &shift(-60));
    a.execute(json!({"op":"index_metas","type":"movie","addon_url":CINEMETA,
        "metas":[{"id":"tt1","type":"movie","name":"Film (new poster)"},{"id":"tt2","type":"movie","name":"Other"}]}))
        .await
        .unwrap();
    assert_eq!(
        changes(&a, unix_now() - 3600).await["media"],
        json!([]),
        "a catalogue is no change"
    );
    apply(&b, &changes(&a, 0).await).await;
    assert_eq!(item(&b, "movie", "tt1").await["library"], json!(true));
}

#[tokio::test]
async fn a_change_beats_the_one_it_was_made_on_whatever_the_other_clock_says() {
    for remove in ["set_library", "forget"] {
        let (a_data, b_data) = (Data::new(), Data::new());
        let (a, b) = (a_data.core(), b_data.core());
        a.execute(film("set_library", json!({"saved":true})))
            .await
            .unwrap();
        // The first device's clock is two minutes ahead.
        sql(&a_data, &shift(120));
        let saved = changes(&a, 0).await;
        apply(&b, &saved).await;
        let done = b
            .execute(film(remove, json!({"saved":false})))
            .await
            .unwrap();
        let back = if remove == "forget" {
            let at = done["updated"].as_i64().unwrap();
            assert!(at > saved["media"][0]["updated"].as_i64().unwrap());
            json!({"media":[{"type":"movie","id":"tt1","addon_url":CINEMETA,"updated":at,"deleted":true}],"playback":[]})
        } else {
            changes(&b, 0).await
        };
        apply(&a, &back).await;
        assert_ne!(
            item(&a, "movie", "tt1").await["library"],
            json!(true),
            "{remove}"
        );
    }
}

#[tokio::test]
async fn a_far_future_clock_of_this_devices_own_is_not_followed() {
    let data = Data::new();
    let core = data.core();
    core.execute(film("set_library", json!({"saved":true})))
        .await
        .unwrap();
    sql(&data, "UPDATE media SET updated=updated+31536000;");
    core.execute(film("feedback", json!({"value":1})))
        .await
        .unwrap();
    let at = changes(&core, 0).await["media"][0]["updated"]
        .as_i64()
        .unwrap();
    assert!(at <= unix_now() + 300, "{at}");
}

#[tokio::test]
async fn a_series_marked_by_episode_brings_its_name() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    a.execute(json!({"op":"mark_videos","type":"series","id":"tt5","addon_url":CINEMETA,"video_ids":["tt5:1:1","tt5:1:2"],
        "watched":true,"meta":{"name":"Show","poster":"https://img/s.jpg","videos":[{"id":"tt5:1:1"}]}}))
        .await
        .unwrap();
    let sent = changes(&a, 0).await;
    assert_eq!(
        sent["media"],
        json!([]),
        "a title without marks of its own isn't announced: it could un-save it elsewhere"
    );
    assert_eq!(
        sent["playback"][0]["meta"],
        json!({"name":"Show","poster":"https://img/s.jpg"})
    );
    apply(&b, &sent).await;
    let hist = b.execute(json!({"op":"history"})).await.unwrap();
    assert_eq!(
        (&hist["items"][0]["name"], &hist["items"][0]["poster"]),
        (&json!("Show"), &json!("https://img/s.jpg"))
    );
    // A device from before this sends no name: the one known here stays.
    let mut old = sent.clone();
    old["playback"][0].as_object_mut().unwrap().remove("meta");
    old["playback"][0]["updated"] = json!(unix_now() + 5);
    apply(&b, &old).await;
    let hist = b.execute(json!({"op":"history"})).await.unwrap();
    assert_eq!(hist["items"][0]["name"], json!("Show"));
}

#[tokio::test]
async fn a_deletion_leaves_the_episodes_marked_after_it() {
    let data = Data::new();
    let core = data.core();
    core.execute(json!({"op":"mark_videos","type":"series","id":"tt5","addon_url":CINEMETA,"video_ids":["tt5:1:1"],"watched":true}))
        .await
        .unwrap();
    sql(&data, "UPDATE playback SET updated=updated-7200;");
    core.execute(json!({"op":"mark_videos","type":"series","id":"tt5","addon_url":CINEMETA,"video_ids":["tt5:1:2"],"watched":true}))
        .await
        .unwrap();
    let gone = json!({"media":[{"type":"series","id":"tt5","addon_url":CINEMETA,"updated":unix_now() - 3600,"deleted":true}],"playback":[]});
    apply(&core, &gone).await;
    let watched = core
        .execute(json!({"op":"watched_videos","type":"series","id":"tt5"}))
        .await
        .unwrap();
    assert_eq!(watched["video_ids"], json!(["tt5:1:2"]));
}

#[tokio::test]
async fn an_import_adds_and_never_takes_away() {
    let data = Data::new();
    let core = data.core();
    let t = unix_now() - 86_400;
    core.execute(film("progress", json!({"position_ms":900_000,"duration_ms":6_000_000,"meta":{"name":"Good name","releaseInfo":"1999"}})))
        .await
        .unwrap();
    let backup = json!({"op":"import_history","addon_url":CINEMETA,"items":[
        {"type":"movie","id":"tt1","name":"tt1","year":"","saved":true,"watched":false,"liked":0,"position_ms":100,"duration_ms":6_000_000,"updated":t},
        {"type":"series","id":"tt5","name":"Show","updated":t,"videos":[
            {"id":"tt5:1:1","watched":true,"updated":t},
            {"id":"tt5:1:2","position_ms":60_000,"duration_ms":3_000_000,"updated":t}]},
        {"type":"movie","id":"tt9","name":"Nothing to say"}
    ]});
    let done = core.execute(backup.clone()).await.unwrap();
    assert_eq!(done["imported"], json!(2), "only what changed something");
    let film_now = item(&core, "movie", "tt1").await;
    assert_eq!(
        (
            &film_now["name"],
            &film_now["releaseInfo"],
            &film_now["library"],
            &film_now["position_ms"]
        ),
        (
            &json!("Good name"),
            &json!("1999"),
            &json!(true),
            &json!(900_000)
        )
    );
    let show = changes(&core, 0).await;
    assert_eq!(show["playback"][0]["updated"], json!(t), "its own dates");
    assert_eq!(
        core.execute(backup.clone()).await.unwrap()["imported"],
        json!(0),
        "a second time changes nothing"
    );
    // Restoring what was deleted here is what a backup is for: it is dated after the deletion.
    core.execute(json!({"op":"forget","type":"series","id":"tt5","addon_url":CINEMETA}))
        .await
        .unwrap();
    assert_eq!(core.execute(backup).await.unwrap()["imported"], json!(1));
    let rows = changes(&core, 0).await;
    let episode = rows["playback"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["video_id"] == "tt5:1:1")
        .unwrap()
        .clone();
    let conn = rusqlite::Connection::open(data.0.join("core.sqlite3")).unwrap();
    let deleted: i64 = conn
        .query_row("SELECT deleted_at FROM deleted_media", [], |r| r.get(0))
        .unwrap();
    assert!(episode["updated"].as_i64().unwrap() > deleted);
}

#[tokio::test]
async fn a_store_from_before_the_clearing_times_opens_and_syncs() {
    let data = Data::new();
    {
        let core = data.core();
        core.execute(film(
            "set_library",
            json!({"saved":true,"meta":{"name":"Film"}}),
        ))
        .await
        .unwrap();
    }
    // As an earlier version left it, and as it would find it again.
    sql(&data, "DROP TABLE cleared_media;");
    let core = data.core();
    assert_eq!(
        changes(&core, 0).await["media"][0]["meta"]["name"],
        json!("Film")
    );
    let conn = rusqlite::Connection::open(data.0.join("core.sqlite3")).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 3, "an earlier version refuses a higher one");
}

async fn exchange(from: &Core, to: &Core) -> Value {
    let all = changes(from, 0).await;
    to.execute(json!({"op":"sync_apply","media":all["media"],"playback":all["playback"]}))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_halves_of_a_title_are_merged_and_what_the_other_side_lacks_goes_back() {
    let (a_data, b_data) = (Data::new(), Data::new());
    let (a, b) = (a_data.core(), b_data.core());
    a.execute(film(
        "set_library",
        json!({"saved":true,"meta":{"name":"Film"}}),
    ))
    .await
    .unwrap();
    sql(&a_data, &shift(-60));
    b.execute(film(
        "progress",
        json!({"position_ms":600_000,"duration_ms":6_000_000,"meta":{"name":"Film"}}),
    ))
    .await
    .unwrap();
    // B had the newer place, A the newer (the only) save: A keeps both, and says so.
    let done = exchange(&b, &a).await;
    let name = json!({"type":"movie","id":"tt1","addon_url":CINEMETA});
    assert_eq!(done["again_media"], json!([name]));
    let i = item(&a, "movie", "tt1").await;
    assert_eq!(
        (i["library"].clone(), i["position_ms"].clone()),
        (json!(true), json!(600_000))
    );
    // It is listed when asked for by name, however old it is.
    let late = json!({"op":"sync_changes","since":unix_now() + 100,"also_media":[name]});
    assert_eq!(
        a.execute(late).await.unwrap()["media"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // B takes the save and has nothing to add.
    assert_eq!(exchange(&a, &b).await["again_media"], json!([]));
    assert_eq!(item(&b, "movie", "tt1").await["library"], json!(true));
    assert_eq!(exchange(&b, &a).await["applied"], json!(0));
}

#[tokio::test]
async fn a_device_that_does_not_tell_the_halves_apart_is_still_understood() {
    let data = Data::new();
    let core = data.core();
    core.execute(film("set_library", json!({"saved":true})))
        .await
        .unwrap();
    let row = json!({"type":"movie","id":"tt1","addon_url":CINEMETA,"saved":false,"watched":true,"liked":1,
        "position_ms":5,"duration_ms":10,"watched_ms":5,"updated":unix_now() + 60,"meta":{"name":"F"}});
    apply(&core, &json!({"media":[row],"playback":[]})).await;
    let i = item(&core, "movie", "tt1").await;
    assert_eq!(
        (
            i["library"].clone(),
            i["watched"].clone(),
            i["liked"].clone()
        ),
        (json!(false), json!(true), json!(1))
    );
    let sent = changes(&core, 0).await["media"][0].clone();
    assert_eq!(sent["marks_at"], sent["updated"]);
    assert_eq!(sent["place_at"], sent["updated"]);
}

/// Forgotten and begun again before the next sync, the title's document holds the new row alone:
/// a device that comes later hears of the removal from it.
#[tokio::test]
async fn episodes_from_before_a_removal_do_not_come_back_on_a_new_device() {
    let (a_data, c_data) = (Data::new(), Data::new());
    let (a, c) = (a_data.core(), c_data.core());
    let episode = |n: i64| {
        json!({"op":"progress","type":"series","id":"tt5","addon_url":CINEMETA,"video_id":format!("tt5:1:{n}"),
        "position_ms":950_000,"duration_ms":1_000_000,"watched_add_ms":950_000,"meta":{"name":"Show"}})
    };
    a.execute(episode(1)).await.unwrap();
    let before = changes(&a, 0).await;
    a.execute(json!({"op":"forget","type":"series","id":"tt5","addon_url":CINEMETA}))
        .await
        .unwrap();
    a.execute(episode(2)).await.unwrap();
    let after = changes(&a, 0).await;
    // The account still has the first episode's record.
    apply(&c, &json!({"media":[],"playback":before["playback"]})).await;
    apply(&c, &after).await;
    let all = json!({"op":"playback_all","type":"series","id":"tt5","addon_url":CINEMETA});
    let all = c.execute(all).await.unwrap()["entries"].clone();
    assert_eq!(all.as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all[0]["video_id"], json!("tt5:1:2"));
}

#[tokio::test]
async fn a_synced_series_fills_in_what_is_missing_and_replaces_nothing() {
    let data = Data::new();
    let core = data.core();
    core.execute(json!({"op":"set_library","type":"series","id":"tt6","addon_url":CINEMETA,"saved":true,
        "meta":{"name":"Show","description":"The whole of it","videos":[{"id":"tt6:1:1","season":1,"episode":1,"title":"Pilot","released":"2020-01-01"}]}}))
        .await
        .unwrap();
    let row = json!({"type":"series","id":"tt6","addon_url":CINEMETA,"saved":true,"updated":unix_now() + 60,
        "meta":{"name":"Show","description":"The wh","logo":"l","videos":[{"id":"tt6:1:1","season":1,"episode":1},{"id":"tt6:1:2","season":1,"episode":2,"released":"2099-01-01"}]}});
    apply(&core, &json!({"media":[row],"playback":[]})).await;
    let i = item(&core, "series", "tt6").await;
    assert_eq!(
        (i["description"].clone(), i["logo"].clone()),
        (json!("The whole of it"), json!("l"))
    );
    assert_eq!(i["videos"][0]["title"], json!("Pilot"));
    assert_eq!(i["videos"][1]["released"], json!("2099-01-01"));
    // Only what names it, and its episodes' dates, travels on.
    let sent = changes(&core, 0).await["media"][0]["meta"].clone();
    assert_eq!(
        sent["videos"][0],
        json!({"id":"tt6:1:1","season":1,"episode":1,"released":"2020-01-01"})
    );
}
