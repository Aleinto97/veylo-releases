//! Disk cache of everything a title page shows (stale-while-revalidate): re-opening a title —
//! even after a restart — paints its final layout from here at once, while the live ops refresh
//! it in the background. One small JSON file per title under <data>/title-cache/.

use crate::backend;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{mpsc, LazyLock};

const MAX_FILES: usize = 1500;

fn dir() -> PathBuf {
    backend::backend_data_dir().join("title-cache")
}

fn hash(key: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn file(dir: &std::path::Path, key_hash: &str) -> PathBuf {
    dir.join(format!("{key_hash}.json"))
}

struct Update {
    key: String,
    part: &'static str,
    value: Value,
}

type Batch = HashMap<String, HashMap<&'static str, Value>>;

static WRITER: LazyLock<mpsc::Sender<Update>> = LazyLock::new(|| {
    let (send, receive) = mpsc::channel::<Update>();
    std::thread::spawn(move || {
        let dir = dir();
        for (seq, first) in (0u64..).zip(receive.iter()) {
            let batch = coalesce(std::iter::once(first).chain(receive.try_iter()));
            write_batch(&dir, batch, seq);
            if seq.is_multiple_of(64) {
                prune(&dir);
            }
        }
    });
    send
});

fn coalesce(updates: impl IntoIterator<Item = Update>) -> Batch {
    let mut batch = Batch::new();
    for Update { key, part, value } in updates {
        batch.entry(key).or_default().insert(part, value);
    }
    batch
}

/// Add-on payloads can carry their whole response (`raw`); the page never needs it on disk.
fn strip(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.remove("raw");
            o.values_mut().for_each(strip);
        }
        Value::Array(a) => a.iter_mut().for_each(strip),
        _ => {}
    }
}

/// Everything stored for `key` (parts: details, scores, more, studios, extras).
pub fn read(key: &str) -> Option<Value> {
    let key_hash = hash(key);
    read_file(&file(&dir(), &key_hash), &key_hash)
}

fn read_file(path: &std::path::Path, key_hash: &str) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    (doc["key"].as_str() == Some(key_hash)).then_some(doc)
}

/// Queue a title page part for the writer, which merges queued parts into one replace per title.
pub fn put(key: &str, part: &'static str, value: &Value) {
    let _ = WRITER.send(Update {
        key: key.to_owned(),
        part,
        value: value.clone(),
    });
}

fn write_batch(dir: &std::path::Path, batch: Batch, seq: u64) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    for (key, parts) in batch {
        let key_hash = hash(&key);
        let path = file(dir, &key_hash);
        let mut doc = read_file(&path, &key_hash).unwrap_or_else(|| json!({ "key": key_hash }));
        for (part, mut value) in parts {
            strip(&mut value);
            doc[part] = value;
        }
        doc["at"] = json!(backend::now_secs());
        let tmp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
        if std::fs::write(&tmp, doc.to_string())
            .and_then(|()| std::fs::rename(&tmp, &path))
            .is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn prune(d: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(d) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= MAX_FILES {
        return;
    }
    files.sort();
    for (_, p) in files.iter().take(files.len() - MAX_FILES + 100) {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_latest_value_per_title_and_part() {
        let update = |key: &str, part, value| Update {
            key: key.into(),
            part,
            value: json!(value),
        };
        let batch = coalesce([
            update("first", "details", 1),
            update("first", "scores", 2),
            update("second", "details", 3),
            update("first", "details", 4),
        ]);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch["first"].len(), 2);
        assert_eq!(batch["first"]["details"], 4);
        assert_eq!(batch["first"]["scores"], 2);
        assert_eq!(batch["second"]["details"], 3);
    }

    #[test]
    fn subsequent_batches_preserve_earlier_parts_and_strip_raw() {
        let dir = std::env::temp_dir().join(format!(
            "veylo-title-store-{:016x}",
            getrandom::u64().unwrap(),
        ));
        std::fs::create_dir(&dir).unwrap();
        let key = "series|tt1234567|https://addon.example/manifest.json";
        write_batch(
            &dir,
            coalesce([Update {
                key: key.into(),
                part: "details",
                value: json!({"name": "Title", "raw": {"videos": []}}),
            }]),
            0,
        );
        write_batch(
            &dir,
            coalesce([Update {
                key: key.into(),
                part: "scores",
                value: json!({"score": 8}),
            }]),
            1,
        );
        let key_hash = hash(key);
        let doc = read_file(&file(&dir, &key_hash), &key_hash);
        std::fs::remove_dir_all(&dir).unwrap();
        let doc = doc.unwrap();
        assert_eq!(doc["details"], json!({"name": "Title"}));
        assert_eq!(doc["scores"], json!({"score": 8}));
    }
}
