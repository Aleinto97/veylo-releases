//! The small store the CI UI walk (tools/ci/ui-walk.sh) starts the app on, committed as
//! `tests/fixtures/review-store/core.sqlite3`.
//!
//! It is what the app makes on a first launch (the public Cinemeta and Kitsu catalogues the core
//! installs by default) plus one saved film, so the Library tab has a poster to open. Nothing
//! private: no add-on of anyone's, no keys, no history, no account. Because it is committed, every
//! later version of the core has to open (migrate) it, as it has to open a real user's older store.
//! To make it again (after a deliberate store format break), through the same core the app uses:
//!
//!   VEYLO_SEED_OUT=<empty folder> cargo test --test review_store -- --ignored write_review_store
use rustmedia_core::Core;
use serde_json::{json, Value};
use std::path::Path;

const CINEMETA: &str = "https://v3-cinemeta.strem.io/manifest.json";

fn run<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(f)
}

/// A public film's public catalogue fields: what Cinemeta itself serves for it.
fn saved_film() -> Value {
    json!({
        "op": "set_library", "type": "movie", "id": "tt2543164", "addon_url": CINEMETA, "saved": true,
        "meta": {
            "id": "tt2543164", "imdb_id": "tt2543164", "type": "movie", "name": "Arrival",
            "releaseInfo": "2016", "year": "2016", "imdbRating": "7.9", "runtime": "116 min",
            "genres": ["Drama", "Mystery", "Sci-Fi"],
            "poster": "https://images.metahub.space/poster/small/tt2543164/img",
            "background": "https://images.metahub.space/background/medium/tt2543164/img",
            "logo": "https://images.metahub.space/logo/medium/tt2543164/img"
        }
    })
}

fn seed(dir: &Path) -> Core {
    let core = Core::open(dir).expect("open the store");
    run(core.execute(saved_film())).expect("save the film");
    core
}

#[test]
fn seed_store_holds_the_defaults_and_one_saved_film() {
    let dir = tempfile::tempdir().unwrap();
    let core = seed(dir.path());
    let library = run(core.execute(json!({"op": "library"}))).unwrap();
    let items = library["items"].as_array().expect("library items");
    assert_eq!(items.len(), 1, "{library}");
    assert_eq!(items[0]["id"], "tt2543164");
    let addons = run(core.execute(json!({"op": "addons"}))).unwrap();
    let text = addons.to_string();
    assert!(text.contains("v3-cinemeta.strem.io"), "{text}");
    // Only the public default catalogues: no configured (keyed) add-on can be in the seed.
    for url in addons_urls(&addons) {
        assert!(
            url == CINEMETA || url == "https://anime-kitsu.strem.fun/manifest.json",
            "unexpected add-on in the seed store: {url}"
        );
    }
    drop(core);
    // Nothing but the core's own files.
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(
            name.starts_with("core.sqlite3") || entry.path().is_dir(),
            "unexpected file {name}"
        );
    }
}

#[test]
fn committed_seed_store_opens_and_holds_one_saved_film() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review-store");
    let dir = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(&fixture)
        .expect("tests/fixtures/review-store")
        .flatten()
    {
        std::fs::copy(entry.path(), dir.path().join(entry.file_name())).unwrap();
    }
    // Opening migrates it to the current format, as a launch would.
    let core = Core::open(dir.path()).expect("the committed seed store opens");
    let library = run(core.execute(json!({"op": "library"}))).unwrap();
    let items = library["items"].as_array().expect("library items");
    assert_eq!(items.len(), 1, "{library}");
    assert_eq!(items[0]["id"], "tt2543164");
    let addons = run(core.execute(json!({"op": "addons"}))).unwrap();
    for url in addons_urls(&addons) {
        assert!(
            url == CINEMETA || url == "https://anime-kitsu.strem.fun/manifest.json",
            "unexpected add-on in the committed seed store: {url}"
        );
    }
}

fn addons_urls(v: &Value) -> Vec<String> {
    let list = v.get("addons").unwrap_or(v);
    let urls: Vec<String> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            a.get("manifest_url")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(!urls.is_empty(), "no add-on URLs found in {v}");
    urls
}

#[test]
#[ignore = "writes a new seed store into VEYLO_SEED_OUT (to refresh tests/fixtures/review-store)"]
fn write_review_store() {
    let out = std::env::var_os("VEYLO_SEED_OUT").expect("VEYLO_SEED_OUT: an empty folder");
    let out = Path::new(&out);
    std::fs::create_dir_all(out).unwrap();
    assert!(
        std::fs::read_dir(out).unwrap().next().is_none(),
        "{} is not empty: the seed is only written into a new folder",
        out.display()
    );
    let core = seed(out);
    // Fold the write-ahead log into the database so a plain copy of the folder is complete.
    drop(core);
    println!("seed store written to {}", out.display());
}
