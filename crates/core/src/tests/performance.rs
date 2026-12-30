//! How long the store takes for what the app asks most. Only told, never judged: see the core's README.
use super::{change, Data};
use crate::store::Title;
use std::{hint::black_box, time::Instant};
use veylo_base::json;

#[veylo_base::async_test]
#[ignore = "tells times; run it by name with --ignored --nocapture"]
async fn what_the_app_asks_most() {
    const ROWS: usize = 6000;
    const PROGRESS: usize = 100;
    const REFRESHES: usize = 8;
    let data = Data::new();
    let core = data.core();
    change(&core, |change| {
        for i in 0..ROWS {
            let id = format!("tt{}", 100_000 + i);
            let meta = json!({"id":id,"type":"movie","name":format!("Title {i}"),
                "genres":["Drama",format!("Genre {}",i%12)],"director":[format!("Director {}",i%50)],
                "cast":[format!("Actor {}",i%60)],"description":"Local benchmark metadata. ".repeat(30),
                "poster":format!("https://example.test/{i}.jpg")});
            let title = Title {
                kind: "movie".into(),
                id: id.clone(),
                addon: "https://example.test/manifest.json".into(),
                saved: i == 0,
                liked: if i == 1 { -1 } else { 0 },
                updated: i as i64,
                ..Title::default()
            };
            let key = json!(["movie", id, ""]).to_string();
            change.put_title(&key, title, Some(&meta.to_string()), None);
        }
    });
    let progress = json!({"op":"progress","type":"movie","id":"tt100000",
        "addon_url":"https://example.test/manifest.json","position_ms":1000,"duration_ms":1_000_000});
    // (What is made ready for the first time is not counted.)
    core.execute(progress.clone()).await.unwrap();
    let started = Instant::now();
    for i in 0..PROGRESS {
        let mut req = progress.clone();
        req["position_ms"] = json!(1000 + i);
        if i % 2 == 0 {
            req["meta"] = json!({});
        }
        let result = core.execute(req).await.unwrap();
        assert_eq!(result["item"]["position_ms"], json!(1000 + i));
        black_box(result);
    }
    let each = started.elapsed().as_secs_f64() * 1e6 / PROGRESS as f64;
    println!("BENCH rows={ROWS} us_per_progress={each:.1}");
    let started = Instant::now();
    for _ in 0..REFRESHES {
        let library = core.execute(json!({"op":"library"})).await.unwrap();
        let recommendations = json!({"op":"recommendations","limit":20});
        let recommendations = core.execute(recommendations).await.unwrap();
        black_box((&library, &recommendations));
    }
    let each = started.elapsed().as_secs_f64() * 1e3 / REFRESHES as f64;
    println!("BENCH rows={ROWS} ms_per_refresh={each:.1}");
}

/// Somebody who watched much: what is said of each title is looked at for Picks.
#[veylo_base::async_test]
#[ignore = "tells times; run it by name with --ignored --nocapture"]
async fn picks_for_somebody_who_watched_much() {
    let data = Data::new();
    let core = data.core();
    change(&core, |change| {
        for i in 0..1200 {
            let id = format!("tt{}", 8_000_000 + i);
            let meta = json!({"id":id,"type":"movie","name":format!("Title {i}"),
                "genres":["Drama","Comedy"],"director":["Director One"],"cast":["Actor One","Actor Two"]});
            let title = Title {
                kind: "movie".into(),
                id: id.clone(),
                addon: "https://fixture.invalid/manifest.json".into(),
                saved: i < 400,
                updated: i,
                ..Title::default()
            };
            let key = json!(["movie", id, ""]).to_string();
            change.put_title(&key, title, Some(&meta.to_string()), None);
        }
    });
    let mut times = Vec::new();
    for _ in 0..3 {
        let start = Instant::now();
        let picks = json!({"op":"recommendations","limit":20});
        let result = core.execute(picks).await.unwrap();
        assert_eq!(result["metas"].as_array().unwrap().len(), 20);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        black_box(result);
    }
    times.sort_by(f64::total_cmp);
    println!("BENCH rows=1200 saved=400 ms_for_picks={:.1}", times[1]);
}
