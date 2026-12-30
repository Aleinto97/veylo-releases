//! What a viewer did with a title: when it counts as watched, where it goes on, and what of that
//! survives when two devices did something with it at the same time.
use super::{each, Data};
use crate::Core;
use veylo_base::json;
use veylo_base::json::Value;

const CINEMETA: &str = "https://v3-cinemeta.strem.io/manifest.json";

async fn item(core: &Core, kind: &str, id: &str) -> Value {
    core.execute(json!({"op":"item","type":kind,"id":id,"addon_url":CINEMETA}))
        .await
        .unwrap()["item"]
        .clone()
}
async fn run(core: &Core, v: Value) -> Value {
    core.execute(v).await.unwrap()
}

/// a film left with 18 % to go is not "watched".
#[veylo_base::async_test]
async fn left_with_a_fifth_to_go_is_not_watched() {
    let d = Data::new();
    let c = d.core();
    run(&c, json!({"op":"progress","type":"movie","id":"tt1","addon_url":CINEMETA,"video_id":"tt1",
        "position_ms":8_200_000,"duration_ms":10_000_000,"watched_add_ms":8_200_000,"meta":{"name":"Film"}})).await;
    let i = item(&c, "movie", "tt1").await;
    assert_eq!(i["watched"], json!(false), "82 % counts as watched: {i}");
}

/// the history list says whether the last episode was finished.
#[veylo_base::async_test]
async fn history_says_whether_the_episode_was_finished() {
    let d = Data::new();
    let c = d.core();
    run(&c, json!({"op":"progress","type":"series","id":"tt2","addon_url":CINEMETA,"video_id":"tt2:1:1",
        "position_ms":950_000,"duration_ms":1_000_000,"watched_add_ms":950_000,"meta":{"name":"Show"}})).await;
    let i = item(&c, "series", "tt2").await;
    assert_eq!(i["video_watched"], json!(true), "library: {i}");
    let h = run(&c, json!({"op":"history"})).await;
    assert_eq!(
        h["items"][0]["video_watched"],
        json!(true),
        "history: {}",
        h["items"][0]
    );
}

/// taking a series off Continue watching keeps the episodes that were watched.
#[veylo_base::async_test]
async fn off_continue_watching_keeps_watched_episodes() {
    let d = Data::new();
    let c = d.core();
    run(
        &c,
        json!({"op":"mark_videos","type":"series","id":"tt3","addon_url":CINEMETA,"watched":true,
        "video_ids":["tt3:1:1","tt3:1:2","tt3:1:3"],"meta":{"name":"Show"}}),
    )
    .await;
    run(
        &c,
        json!({"op":"progress","type":"series","id":"tt3","addon_url":CINEMETA,"video_id":"tt3:1:4",
        "position_ms":400_000,"duration_ms":1_000_000,"watched_add_ms":400_000,"meta":{}}),
    )
    .await;
    // What `App::not_going_on` runs for a series under way.
    run(
        &c,
        json!({"op":"leave","type":"series","id":"tt3","addon_url":CINEMETA}),
    )
    .await;
    let w = run(
        &c,
        json!({"op":"watched_videos","type":"series","id":"tt3","addon_url":CINEMETA}),
    )
    .await;
    assert_eq!(
        w["video_ids"].as_array().map(Vec::len),
        Some(3),
        "left: {w}"
    );
    let i = item(&c, "series", "tt3").await;
    assert_eq!(
        (i["position_ms"].clone(), i["video_id"].clone()),
        (json!(0), json!("tt3:1:4"))
    );
}

/// a film marked unwatched starts over.
#[veylo_base::async_test]
async fn unmarking_a_film_forgets_its_end() {
    let d = Data::new();
    let c = d.core();
    run(&c, json!({"op":"progress","type":"movie","id":"tt4","addon_url":CINEMETA,"video_id":"tt4",
        "position_ms":9_400_000,"duration_ms":10_000_000,"watched_add_ms":9_400_000,"meta":{"name":"Film"}})).await;
    run(&c, json!({"op":"mark_watched","type":"movie","id":"tt4","addon_url":CINEMETA,"watched":false,"meta":{}})).await;
    let i = item(&c, "movie", "tt4").await;
    assert_eq!(i["watched"], json!(false));
    assert_eq!(
        i["position_ms"],
        json!(0),
        "still stands in its credits: {i}"
    );
}

/// a saved series taken off Continue watching has no last episode.
#[veylo_base::async_test]
async fn a_forgotten_saved_series_has_no_last_episode() {
    let d = Data::new();
    let c = d.core();
    run(&c, json!({"op":"set_library","type":"series","id":"tt5","addon_url":CINEMETA,"saved":true,"meta":{"name":"Show"}})).await;
    run(
        &c,
        json!({"op":"progress","type":"series","id":"tt5","addon_url":CINEMETA,"video_id":"tt5:2:3",
        "position_ms":400_000,"duration_ms":1_000_000,"watched_add_ms":400_000,"meta":{}}),
    )
    .await;
    // As the app does: the item it holds (with the state keys) goes back in as `meta` at the last report.
    let held = item(&c, "series", "tt5").await;
    run(
        &c,
        json!({"op":"progress","type":"series","id":"tt5","addon_url":CINEMETA,"video_id":"tt5:2:3",
        "position_ms":450_000,"duration_ms":1_000_000,"watched_add_ms":50_000,"meta":held}),
    )
    .await;
    run(
        &c,
        json!({"op":"forget","type":"series","id":"tt5","addon_url":CINEMETA}),
    )
    .await;
    let i = item(&c, "series", "tt5").await;
    assert_eq!(i["library"], json!(true));
    assert!(
        i["video_id"].is_null(),
        "still names an episode: {}",
        i["video_id"]
    );
}

/// a save on one device and a place on another both survive a first sync.
#[veylo_base::async_test]
async fn a_save_survives_playback_on_another_device() {
    let (ad, bd) = (Data::new(), Data::new());
    let (a, b) = (ad.core(), bd.core());
    run(&a, json!({"op":"set_library","type":"movie","id":"tt6","addon_url":CINEMETA,"saved":true,"meta":{"name":"Film"}})).await;
    run(
        &a,
        json!({"op":"feedback","type":"movie","id":"tt6","addon_url":CINEMETA,"value":1}),
    )
    .await;
    each(&a, |title| title.updated -= 86400, |_| {});
    run(&b, json!({"op":"progress","type":"movie","id":"tt6","addon_url":CINEMETA,"video_id":"tt6",
        "position_ms":600_000,"duration_ms":10_000_000,"watched_add_ms":600_000,"meta":{"name":"Film"}})).await;
    let from_b = run(&b, json!({"op":"sync_changes","since":0})).await;
    run(
        &a,
        json!({"op":"sync_apply","media":from_b["media"],"playback":from_b["playback"]}),
    )
    .await;
    let from_a = run(&a, json!({"op":"sync_changes","since":0})).await;
    run(
        &b,
        json!({"op":"sync_apply","media":from_a["media"],"playback":from_a["playback"]}),
    )
    .await;
    for (name, core) in [("A", &a), ("B", &b)] {
        let i = item(core, "movie", "tt6").await;
        assert_eq!(
            (
                i["library"].clone(),
                i["liked"].clone(),
                i["position_ms"].clone()
            ),
            (json!(true), json!(1), json!(600_000)),
            "device {name}: {i}"
        );
    }
}

/// a very long series can be marked watched.
#[veylo_base::async_test]
async fn a_long_series_can_be_marked_watched() {
    let d = Data::new();
    let c = d.core();
    let ids: Vec<String> = (1..=2100).map(|n| format!("tt7:1:{n}")).collect();
    let r = c.execute(json!({"op":"mark_videos","type":"series","id":"tt7","addon_url":CINEMETA,"watched":true,
        "video_ids":ids,"meta":{"name":"Soap"}})).await;
    assert!(r.is_ok(), "{:?}", r.err());
}

/// an import keeps a watchlist out of the watched films.
#[veylo_base::async_test]
async fn an_episode_finished_here_stays_finished_when_opened_later_elsewhere() {
    // Finished on A yesterday, opened for a minute on B today.
    let (ad, bd) = (Data::new(), Data::new());
    let (a, b) = (ad.core(), bd.core());
    run(
        &a,
        json!({"op":"mark_videos","type":"series","id":"tt8","addon_url":CINEMETA,"watched":true,
        "video_ids":["tt8:1:1"],"meta":{"name":"Show"}}),
    )
    .await;
    each(
        &a,
        |title| title.updated -= 86400,
        |video| video.updated -= 86400,
    );
    run(&b, json!({"op":"progress","type":"series","id":"tt8","addon_url":CINEMETA,"video_id":"tt8:1:1",
        "position_ms":60_000,"duration_ms":1_000_000,"watched_add_ms":60_000,"meta":{"name":"Show"}})).await;
    let from_b = run(&b, json!({"op":"sync_changes","since":0})).await;
    run(
        &a,
        json!({"op":"sync_apply","media":from_b["media"],"playback":from_b["playback"]}),
    )
    .await;
    let w = run(
        &a,
        json!({"op":"watched_videos","type":"series","id":"tt8","addon_url":CINEMETA}),
    )
    .await;
    assert_eq!(
        w["video_ids"].as_array().map(Vec::len),
        Some(1),
        "after the sync: {w}"
    );
}

/// a clip of 20 s shown in the film's place leaves its record alone.
#[veylo_base::async_test]
async fn a_short_clip_does_not_finish_the_film() {
    let d = Data::new();
    let c = d.core();
    run(&c, json!({"op":"progress","type":"movie","id":"tt9","addon_url":CINEMETA,"video_id":"tt9",
        "position_ms":3_900_000,"duration_ms":7_200_000,"watched_add_ms":3_900_000,"meta":{"name":"Film"}})).await;
    run(
        &c,
        json!({"op":"progress","type":"movie","id":"tt9","addon_url":CINEMETA,"video_id":"tt9",
        "position_ms":20_000,"duration_ms":20_000,"watched_add_ms":20_000,"meta":{}}),
    )
    .await;
    let i = item(&c, "movie", "tt9").await;
    assert_eq!(
        (i["watched"].clone(), i["position_ms"].clone()),
        (json!(false), json!(3_900_000)),
        "{i}"
    );
}

fn report(id: &str, position: i64, played: i64) -> Value {
    json!({"op":"progress","type":"movie","id":id,"addon_url":CINEMETA,"video_id":id,
        "position_ms":position,"duration_ms":10_000_000,"watched_add_ms":played,"meta":{"name":"Film"}})
}

/// A film seen before, begun again and left half way, goes on from there; its mark stays.
#[veylo_base::async_test]
async fn a_second_viewing_goes_on_like_the_first() {
    let d = Data::new();
    let c = d.core();
    run(&c, report("tt1", 9_500_000, 9_500_000)).await;
    let i = item(&c, "movie", "tt1").await;
    assert_eq!(
        (i["watched"].clone(), i["again"].is_null()),
        (json!(true), true),
        "{i}"
    );
    run(&c, report("tt1", 3_000_000, 3_000_000)).await;
    let i = item(&c, "movie", "tt1").await;
    assert_eq!(
        (i["watched"].clone(), i["again"].clone()),
        (json!(true), json!(true)),
        "{i}"
    );
    let video =
        json!({"op":"playback","type":"movie","id":"tt1","addon_url":CINEMETA,"video_id":"tt1"});
    assert_eq!(run(&c, video.clone()).await["again"], json!(true));
    // Its end again: over again.
    run(&c, report("tt1", 9_600_000, 6_000_000)).await;
    assert!(item(&c, "movie", "tt1").await["again"].is_null());
    assert_eq!(run(&c, video).await["again"], json!(false));
}

/// Marked by hand while it stood half way, a film is over; unmarked, the place is there again.
#[veylo_base::async_test]
async fn a_mark_by_hand_ends_what_was_under_way_until_it_is_taken_off() {
    let d = Data::new();
    let c = d.core();
    let mark = |watched: bool| json!({"op":"mark_watched","type":"movie","id":"tt1","addon_url":CINEMETA,"watched":watched});
    run(&c, report("tt1", 5_000_000, 5_000_000)).await;
    let i = run(&c, mark(true)).await["item"].clone();
    assert_eq!(
        (i["watched"].clone(), i["again"].is_null()),
        (json!(true), true)
    );
    let i = run(&c, mark(false)).await["item"].clone();
    assert_eq!(
        (i["watched"].clone(), i["position_ms"].clone()),
        (json!(false), json!(5_000_000))
    );
    // A like given while it is watched again does not take it for finished.
    run(&c, mark(true)).await;
    run(&c, report("tt1", 6_000_000, 1_000_000)).await;
    run(
        &c,
        json!({"op":"feedback","type":"movie","id":"tt1","addon_url":CINEMETA,"value":1}),
    )
    .await;
    assert_eq!(item(&c, "movie", "tt1").await["again"], json!(true));
}

/// What earlier versions left behind has one time for everything: nothing old turns up as under
/// way because of the new rule.
#[veylo_base::async_test]
async fn old_marks_without_a_time_stay_what_they_were() {
    let d = Data::new();
    let c = d.core();
    run(&c, report("tt1", 8_500_000, 8_500_000)).await;
    each(
        &c,
        |title| {
            title.watched = true;
            (title.marks_at, title.place_at, title.watched_at) = (None, None, None);
        },
        |video| (video.watched, video.mark_at, video.place_at) = (true, None, None),
    );
    assert!(item(&c, "movie", "tt1").await["again"].is_null());
    // Unmarked to be watched again, it starts over: four fifths was an end then.
    run(
        &c,
        json!({"op":"mark_watched","type":"movie","id":"tt1","addon_url":CINEMETA,"watched":false}),
    )
    .await;
    assert_eq!(item(&c, "movie", "tt1").await["position_ms"], json!(0));
}

/// A film seen before that is taken off Continue watching stays seen.
#[veylo_base::async_test]
async fn leaving_a_second_viewing_keeps_the_mark() {
    let d = Data::new();
    let c = d.core();
    run(&c, report("tt1", 9_500_000, 9_500_000)).await;
    run(&c, report("tt1", 3_000_000, 3_000_000)).await;
    let i = run(
        &c,
        json!({"op":"leave","type":"movie","id":"tt1","addon_url":CINEMETA}),
    )
    .await["item"]
        .clone();
    assert_eq!(
        (
            i["watched"].clone(),
            i["position_ms"].clone(),
            i["again"].is_null()
        ),
        (json!(true), json!(0), true)
    );
}

/// The history says what is under way and what is over, and leaves the episode lists out.
#[veylo_base::async_test]
async fn the_history_carries_no_episode_lists() {
    let d = Data::new();
    let c = d.core();
    run(
        &c,
        json!({"op":"progress","type":"series","id":"tt2","addon_url":CINEMETA,"video_id":"tt2:1:1",
        "position_ms":400_000,"duration_ms":1_000_000,"watched_add_ms":400_000,
        "meta":{"name":"Show","videos":[{"id":"tt2:1:1","season":1,"episode":1}]}}),
    )
    .await;
    let h = run(&c, json!({"op":"history"})).await;
    assert_eq!(h["items"][0]["name"], json!("Show"));
    assert!(h["items"][0]["videos"].is_null() && h["items"][0]["seen"].as_i64().unwrap() > 0);
    let l = run(&c, json!({"op":"library"})).await;
    assert_eq!(l["items"][0]["videos"][0]["id"], json!("tt2:1:1"));
}

/// A store that cannot be read is put aside, and the app starts with an empty one.
#[veylo_base::async_test]
async fn a_damaged_store_is_put_aside() {
    let d = Data::new();
    let what = b"not a store, but long enough to be read as one".repeat(40);
    std::fs::write(d.0.join("core.store"), what).unwrap();
    let c = d.core();
    run(&c, report("tt1", 1_000_000, 1_000_000)).await;
    assert_eq!(
        item(&c, "movie", "tt1").await["position_ms"],
        json!(1_000_000)
    );
    let aside = std::fs::read_dir(&d.0)
        .unwrap()
        .filter_map(Result::ok)
        .any(|f| f.file_name().to_string_lossy().starts_with("core.damaged-"));
    assert!(aside, "kept for a repair");
}
