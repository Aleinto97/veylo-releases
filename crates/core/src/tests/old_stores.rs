//! Stores of releases that kept them with SQLite, taken over. Each was written by the core of such a release,
//! and what 0.35, the last one of them, answers about it lies beside it (`said.json`).
use super::Data;
use crate::store::Store;
use crate::takeover::{take_over, Wanted};
use crate::Core;
use std::path::{Path, PathBuf};
use veylo_base::json;
use veylo_base::json::Value;

const CINEMETA: &str = "https://v3-cinemeta.strem.io/manifest.json";

fn stores() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tests/stores")
}
/// The files of an old store, and what they are.
fn files(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let all = std::fs::read_dir(folder).unwrap().flatten();
    let all = all.map(|file| (file.file_name().into_string().unwrap(), file.path()));
    let mut files: Vec<_> = all
        .filter(|(name, _)| name.starts_with("core.sqlite3"))
        .map(|(name, path)| (name, std::fs::read(path).unwrap()))
        .collect();
    files.sort();
    files
}
/// Puts them where the app has its data.
fn put(folder: &Path, data: &Data) {
    for (name, all) in files(folder) {
        std::fs::write(data.0.join(name), all).unwrap();
    }
}
/// The same a minute later. (Windows' clock stands still for a sixtieth of a second: the test would be over.)
fn put_later(folder: &Path, data: &Data) {
    put(folder, data);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    for (name, _) in files(folder) {
        let file = std::fs::File::options().write(true).open(data.0.join(name));
        file.unwrap().set_modified(later).unwrap();
    }
}
async fn ask(core: &Core, request: Value) -> Value {
    core.execute(request).await.unwrap()
}
async fn item(core: &Core, kind: &str, id: &str) -> Value {
    let request = json!({"op":"item","type":kind,"id":id,"addon_url":CINEMETA});
    ask(core, request).await["item"].clone()
}
/// What is answered about a store, as `said.json` has it.
async fn about(core: &Core, op: &str) -> Value {
    let mut answer = ask(core, json!({"op":op,"since":0})).await;
    // (This one is only the time.)
    answer.as_object_mut().unwrap().remove("now");
    answer
}

#[veylo_base::async_test]
async fn an_old_store_is_taken_over_as_it_was() {
    let mut seen = 0;
    for folder in std::fs::read_dir(stores()).unwrap().flatten() {
        let folder = folder.path();
        let Ok(said) = std::fs::read(folder.join("said.json")) else {
            continue;
        };
        seen += 1;
        let said: Value = json::from_slice(&said).unwrap();
        let data = Data::new();
        put(&folder, &data);
        for round in 0..2 {
            let core = data.core();
            for (op, said) in said.as_object().unwrap() {
                let is = about(&core, op).await;
                assert_eq!(
                    is,
                    *said,
                    "{}: {op}, opened {round} times",
                    folder.display()
                );
            }
        }
        assert_eq!(
            files(&folder),
            files(&data.0),
            "the old file stays as it is"
        );
        // Where there is no room for all of it, everything that is yours is there the same.
        let begin = |store: &mut Store| take_over(store, &folder, Wanted::Yours).map(|_| ());
        let store = Store::in_memory(begin).unwrap();
        for op in ["library", "history"] {
            let items = match op {
                "library" => crate::db::library(&store).into_iter().collect(),
                _ => crate::db::history(&store, 600)
                    .into_iter()
                    .map(|(media, _, _)| media)
                    .collect::<Vec<_>>(),
            };
            let said = said[op]["items"].as_array().unwrap().iter().cloned();
            let said = said.map(|mut item| {
                let known = item.as_object_mut().unwrap();
                known.retain(|name, _| name != "seen" && name != "played");
                item
            });
            let is = items.into_iter().map(crate::db::Media::into_value);
            assert_eq!(
                is.collect::<Vec<_>>(),
                said.collect::<Vec<_>>(),
                "{}: {op}",
                folder.display()
            );
        }
    }
    assert!(seen >= 1);
}

/// Somebody goes back to 0.35 for a while and comes again: what was done there counts, and so does what was done
/// here before; of two things done to the same, the later one.
#[veylo_base::async_test]
async fn what_an_older_version_did_meanwhile_comes_over() {
    let data = Data::new();
    put(&stores().join("went-on/before"), &data);
    {
        let core = data.core();
        for (op, id, with) in [
            ("set_library", "tt7", json!({"saved":true})),
            ("feedback", "tt3", json!({"value":1})),
            ("set_library", "tt5", json!({"saved":false})),
            ("feedback", "tt5", json!({"value":-1})),
        ] {
            let mut request = json!({"op":op,"type":"movie","id":id,"addon_url":CINEMETA});
            let fields = with.as_object().unwrap().clone();
            request.as_object_mut().unwrap().extend(fields);
            ask(&core, request).await;
        }
        ask(
            &core,
            json!({"op":"remove_addon","url":"https://anime-kitsu.strem.fun/manifest.json"}),
        )
        .await;
        // All of it an hour after the old store was taken over: long before the older version was used again.
        let old = 1_760_000_000;
        core.with_db(|db| {
            let mut change = db.change();
            for key in change.tables().titles.keys().cloned().collect::<Vec<_>>() {
                let title = change.title(&key).unwrap();
                for at in [Some(&mut title.updated), title.marks_at.as_mut()] {
                    if let Some(at) = at.filter(|at| **at > old + 100) {
                        *at = old + 3600;
                    }
                }
            }
            change.commit()
        })
        .unwrap();
    }
    put_later(&stores().join("went-on/after"), &data);
    for _ in 0..2 {
        let core = data.core();
        let library = about(&core, "library").await;
        let library = library["items"].as_array().unwrap();
        let known: Vec<&str> = library.iter().filter_map(|i| i["id"].as_str()).collect();
        // (tt2 was forgotten there, and nothing is left of what was done with tt5.)
        assert_eq!(known, ["tt6", "tt4", "tt3", "tt7", "tt1"]);
        assert_eq!(item(&core, "movie", "tt1").await["library"], true);
        assert_eq!(item(&core, "movie", "tt7").await["library"], true);
        assert_eq!(item(&core, "movie", "tt6").await["library"], true);
        assert_eq!(item(&core, "movie", "tt2").await, Value::Null);
        // Liked here, played on there: both.
        let both = item(&core, "movie", "tt3").await;
        assert_eq!(
            (&both["liked"], &both["position_ms"]),
            (&json!(1), &json!(500_000))
        );
        // Both took marks off or gave them: the later ones count.
        let later = item(&core, "movie", "tt5").await;
        assert_eq!(
            (&later["library"], &later["liked"]),
            (&json!(false), &json!(0))
        );
        let watched = json!({"op":"watched_videos","type":"series","id":"tt4"});
        let watched = ask(&core, watched).await;
        assert_eq!(watched["video_ids"], json!(["tt4:1:1", "tt4:1:2"]));
        let addons = ask(&core, json!({"op":"addons"})).await;
        let addons = addons["addons"].as_array().unwrap().clone();
        let names: Vec<&str> = addons.iter().filter_map(|a| a["name"].as_str()).collect();
        assert_eq!(names, ["Cinemeta", "stays", "new"]);
    }
}
/// The same old file with another date, as a copy of all the data has it, is no reason to look at it again.
#[veylo_base::async_test]
async fn a_copy_of_the_data_brings_nothing_back() {
    let data = Data::new();
    put(&stores().join("went-on/before"), &data);
    let goes = "http://127.0.0.1:47811/goes/manifest.json";
    ask(&data.core(), json!({"op":"remove_addon","url":goes})).await;
    put_later(&stores().join("went-on/before"), &data);
    let addons = ask(&data.core(), json!({"op":"addons"})).await;
    assert_eq!(addons["addons"].as_array().unwrap().len(), 3);
}
/// A store that lost something finds it in the old file again.
#[veylo_base::async_test]
async fn what_damage_took_is_looked_for_in_the_old_file() {
    let data = Data::new();
    put(&stores().join("went-on/before"), &data);
    drop(data.core());
    let path = data.0.join("core.store");
    let mut store = std::fs::read(&path).unwrap();
    // (The piece with the titles is not the first one: that one has the add-ons.)
    let at = store
        .windows(4)
        .enumerate()
        .filter(|(_, w)| w == b"\xf5VyP");
    let second = at.map(|(i, _)| i).nth(1).unwrap();
    store[second + 40] ^= 1;
    std::fs::write(&path, store).unwrap();
    let core = data.core();
    assert_eq!(item(&core, "movie", "tt1").await["name"], "Title tt1");
    assert_eq!(item(&core, "movie", "tt3").await["position_ms"], 100_000);
    assert_eq!(
        about(&core, "library").await["items"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
}
/// Of an old store that is damaged everything is there that can still be read, and Veylo starts.
#[veylo_base::async_test]
async fn what_can_be_read_of_a_damaged_old_store_is_taken_over() {
    let folder = stores().join("0.26.0");
    let said: Value = json::from_slice(&std::fs::read(folder.join("said.json")).unwrap()).unwrap();
    let said = said["library"]["items"].as_array().unwrap();
    let whole = std::fs::read(folder.join("core.sqlite3")).unwrap();
    let (mut some, mut all) = (0, 0);
    for page in 1..whole.len() / 4096 {
        let data = Data::new();
        let mut there = whole.clone();
        there[page * 4096..][..4096].fill(0xff);
        std::fs::write(data.0.join("core.sqlite3"), &there).unwrap();
        let core = data.core();
        let library = about(&core, "library").await;
        let library = library["items"].as_array().unwrap();
        for item in library {
            let was = said.iter().find(|was| was["id"] == item["id"]);
            let was = was.unwrap_or_else(|| panic!("{item} was never there"));
            assert_eq!(item["library"], was["library"], "page {page}");
            // (What is said of it may stand in the page that is lost.)
            let name = &item["name"];
            assert!(
                name.is_null() || *name == was["name"],
                "page {page}: {name}"
            );
        }
        some += usize::from(!library.is_empty() && library.len() < said.len());
        all += usize::from(library.len() == said.len());
        let now = files(&data.0);
        assert!(now.len() == 1 && now[0].1 == there, "it stays as it is");
    }
    assert!(some > 0 && all > 0, "{some} {all}");
}
