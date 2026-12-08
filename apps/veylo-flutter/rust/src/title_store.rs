//! Disk cache of everything a title page shows (stale-while-revalidate): re-opening a title —
//! even after a restart — paints its final layout from here at once, while the live ops refresh
//! it in the background. One small JSON file per title under <data>/title-cache/.
//!
//! Add-on manifest URLs can carry credentials (debrid keys, configs) in their path, so they never
//! reach the disk: every add-on origin a payload mentions is replaced by a SHA-256 placeholder
//! before writing, and [`read`] puts back only the origins the caller still knows (the title's
//! own add-on and the installed ones). Anything pointing at an origin that is no longer known is
//! left out of the answer.

use crate::backend;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{mpsc, LazyLock};

const MAX_FILES: usize = 1500;
/// Placeholder prefix for a sealed add-on origin; 64 hex digits (its SHA-256) follow.
const ORIGIN_MARK: &str = "veylo-origin:";
const HASH_LEN: usize = 64;
/// Fields whose string value names an add-on.
const ORIGIN_FIELDS: &[&str] = &["addon_url", "manifest_url", "transport_url"];

fn dir() -> PathBuf {
    backend::backend_data_dir().join("title-cache")
}

fn hash(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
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
        purge_foreign(&dir);
        for (seq, first) in (0u64..).zip(receive.iter()) {
            let batch = coalesce(std::iter::once(first).chain(receive.try_iter()));
            write_batch(&dir, batch);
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

/// The part of an add-on URL that identifies it, credentials included: the manifest URL without
/// `/manifest.json`, so resource URLs under the same configured path are sealed too. Only http(s)
/// URLs count; other origins carry nothing secret.
fn origin_base(origin: &str) -> Option<&str> {
    let url = url::Url::parse(origin).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let base = origin.strip_suffix("/manifest.json").unwrap_or(origin);
    let base = base.trim_end_matches('/');
    (base.len() > "https://".len()).then_some(base)
}

/// Every add-on origin `key` and `v` mention, as bases.
fn collect_origins<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if ORIGIN_FIELDS.contains(&k.as_str()) {
                    if let Some(base) = x.as_str().and_then(origin_base) {
                        out.push(base);
                    }
                }
                collect_origins(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_origins(x, out)),
        _ => {}
    }
}

/// The add-on origin inside a title key (`kind|id|addon_url`).
fn key_origin(key: &str) -> Option<&str> {
    key.splitn(3, '|').nth(2).and_then(origin_base)
}

/// Replace every mention of `bases` in `v`'s strings (and object keys) by its placeholder.
fn seal(v: &mut Value, bases: &[(String, String)]) {
    let seal_str = |s: &str| -> Option<String> {
        let mut out: Option<String> = None;
        for (base, mark) in bases {
            let cur = out.as_deref().unwrap_or(s);
            if cur.contains(base.as_str()) {
                out = Some(cur.replace(base.as_str(), mark));
            }
        }
        out
    };
    match v {
        Value::String(s) => {
            if let Some(sealed) = seal_str(s) {
                *s = sealed;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| seal(x, bases)),
        Value::Object(o) => {
            let entries = std::mem::take(o);
            for (k, mut x) in entries {
                seal(&mut x, bases);
                o.insert(seal_str(&k).unwrap_or(k), x);
            }
        }
        _ => {}
    }
}

fn sealing_table(key: &str, v: &Value) -> Vec<(String, String)> {
    let mut found = Vec::new();
    found.extend(key_origin(key));
    collect_origins(v, &mut found);
    // Longest first, so an origin that is a prefix of another never splits it.
    found.sort_by_key(|b| std::cmp::Reverse(b.len()));
    found.dedup();
    found
        .into_iter()
        .map(|b| (b.to_owned(), format!("{ORIGIN_MARK}{}", hash(b))))
        .collect()
}

/// Put sealed origins back. `None` when `s` names an origin `known` does not hold.
fn unseal_str(s: &str, known: &HashMap<String, String>) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find(ORIGIN_MARK) {
        out.push_str(&rest[..at]);
        let tail = &rest[at + ORIGIN_MARK.len()..];
        let h = tail.get(..HASH_LEN)?;
        out.push_str(known.get(h)?);
        rest = &tail[HASH_LEN..];
    }
    out.push_str(rest);
    Some(out)
}

/// Unseal `v` in place. Returns false when `v` mentions an unknown origin outside any list; list
/// entries that do are dropped (a similar title from a removed add-on), so the page never gets a
/// half-restored item.
fn unseal(v: &mut Value, known: &HashMap<String, String>) -> bool {
    match v {
        Value::String(s) => {
            if !s.contains(ORIGIN_MARK) {
                return true;
            }
            match unseal_str(s, known) {
                Some(open) => {
                    *s = open;
                    true
                }
                None => false,
            }
        }
        Value::Array(a) => {
            a.retain_mut(|x| unseal(x, known));
            true
        }
        Value::Object(o) => {
            let entries = std::mem::take(o);
            for (k, mut x) in entries {
                let Some(k) = (if k.contains(ORIGIN_MARK) {
                    unseal_str(&k, known)
                } else {
                    Some(k)
                }) else {
                    return false;
                };
                if !unseal(&mut x, known) {
                    return false;
                }
                o.insert(k, x);
            }
            true
        }
        _ => true,
    }
}

/// Everything stored for `key` (parts: details, scores, art, similar, collection, studios,
/// extras), with add-on origins restored from `key` and `origins` (installed add-on manifest
/// URLs). A part that needs an origin neither names is left out.
pub fn read(key: &str, origins: &[&str]) -> Option<Value> {
    let key_hash = hash(key);
    let doc = read_file(&file(&dir(), &key_hash), &key_hash)?;
    Some(open_doc(doc, key, origins))
}

fn open_doc(mut doc: Value, key: &str, origins: &[&str]) -> Value {
    let known: HashMap<String, String> = key_origin(key)
        .into_iter()
        .chain(origins.iter().filter_map(|o| origin_base(o)))
        .map(|b| (hash(b), b.to_owned()))
        .collect();
    if let Value::Object(parts) = &mut doc {
        parts.retain(|_, part| unseal(part, &known));
    }
    doc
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

fn write_batch(dir: &std::path::Path, batch: Batch) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    for (key, parts) in batch {
        let key_hash = hash(&key);
        let path = file(dir, &key_hash);
        let mut doc = read_file(&path, &key_hash).unwrap_or_else(|| json!({ "key": key_hash }));
        for (part, mut value) in parts {
            strip(&mut value);
            let table = sealing_table(&key, &value);
            seal(&mut value, &table);
            doc[part] = value;
        }
        doc["at"] = json!(backend::now_secs());
        let _ = backend::write_private_file(&path, doc.to_string().as_bytes());
    }
}

/// Files from older versions (unsealed add-on URLs, Rust-version-dependent names) and
/// interrupted writes: anything that is not `<sha256>.json`.
fn purge_foreign(d: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(d) else { return };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .is_some_and(|stem| {
                stem.len() == HASH_LEN && stem.bytes().all(|b| b.is_ascii_hexdigit())
            });
        if !ours && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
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

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "veylo-title-store-{:016x}",
            getrandom::u64().unwrap(),
        ));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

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
    fn hash_is_stable_sha256() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash("series|tt1|https://a.example/manifest.json").len(),
            HASH_LEN
        );
    }

    #[test]
    fn subsequent_batches_preserve_earlier_parts_and_strip_raw() {
        let dir = temp_dir();
        let key = "series|tt1234567|https://addon.example/manifest.json";
        write_batch(
            &dir,
            coalesce([Update {
                key: key.into(),
                part: "details",
                value: json!({"name": "Title", "raw": {"videos": []}}),
            }]),
        );
        write_batch(
            &dir,
            coalesce([Update {
                key: key.into(),
                part: "scores",
                value: json!({"score": 8}),
            }]),
        );
        let key_hash = hash(key);
        let doc = read_file(&file(&dir, &key_hash), &key_hash);
        std::fs::remove_dir_all(&dir).unwrap();
        let doc = open_doc(doc.unwrap(), key, &[]);
        assert_eq!(doc["details"], json!({"name": "Title"}));
        assert_eq!(doc["scores"], json!({"score": 8}));
    }

    #[test]
    fn addon_urls_and_tokens_never_reach_the_disk_and_come_back_on_read() {
        let dir = temp_dir();
        let own = "https://addon.example/rd_key=SECRET-OWN-123/manifest.json";
        let other = "https://other.example/token=SECRET-OTHER-456/manifest.json";
        let removed = "https://gone.example/SECRET-GONE-789/manifest.json";
        let key = format!("series|tt1234567|{own}");
        let details = json!({
            "stored": { "key": key, "addon_url": own, "name": "Title" },
            "meta": { "logo": "https://addon.example/rd_key=SECRET-OWN-123/logo/tt1.png" },
        });
        let similar = json!({ "items": [
            { "key": format!("movie|tt1|{other}"), "addon_url": other, "name": "Kept" },
            { "key": format!("movie|tt2|{removed}"), "addon_url": removed, "name": "Dropped" },
        ]});
        write_batch(
            &dir,
            coalesce([
                Update {
                    key: key.clone(),
                    part: "details",
                    value: details.clone(),
                },
                Update {
                    key: key.clone(),
                    part: "similar",
                    value: similar,
                },
            ]),
        );
        let key_hash = hash(&key);
        let path = file(&dir, &key_hash);
        let on_disk = std::fs::read_to_string(&path).unwrap();
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777
        };
        let doc = read_file(&path, &key_hash).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        for secret in ["SECRET", "addon.example", "other.example", "gone.example"] {
            assert!(
                !on_disk.contains(secret),
                "{secret} reached the disk: {on_disk}"
            );
        }
        #[cfg(unix)]
        assert_eq!(mode, 0o600);

        let doc = open_doc(doc, &key, &[other]);
        assert_eq!(doc["details"], details);
        assert_eq!(doc["similar"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(doc["similar"]["items"][0]["addon_url"], other);
        assert_eq!(
            doc["similar"]["items"][0]["key"],
            format!("movie|tt1|{other}")
        );
    }

    #[test]
    fn unknown_origin_outside_a_list_drops_the_part() {
        let other = "https://other.example/secret/manifest.json";
        let key = "movie|tt1|https://addon.example/manifest.json";
        let mut value = json!({ "addon_url": other });
        let table = sealing_table(key, &value);
        seal(&mut value, &table);
        let doc = json!({ "key": hash(key), "studios": value, "scores": { "score": 1 } });
        let doc = open_doc(doc, key, &[]);
        assert!(doc.get("studios").is_none());
        assert_eq!(doc["scores"]["score"], 1);
    }

    #[test]
    fn purge_removes_legacy_and_temporary_files() {
        let dir = temp_dir();
        let ours = dir.join(format!("{}.json", hash("x")));
        let legacy = dir.join("0123456789abcdef.json");
        let tmp = dir.join(".abc.json.1.2.tmp");
        for p in [&ours, &legacy, &tmp] {
            std::fs::write(p, "{}").unwrap();
        }
        purge_foreign(&dir);
        let left = (ours.exists(), legacy.exists(), tmp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(left, (true, false, false));
    }
}
