//! Downloaded artwork kept on disk, so a launch shows the posters it showed last time without
//! fetching them again. The files are the bytes the image service sent (JPEG, PNG, WebP), named
//! by a hash of the address they came from; only names this cache made are ever removed.
//!
//! Bounded by [`BUDGET`] bytes: the oldest-written files go first. TMDB's addresses name one
//! picture for good, so its files are kept up to [`TMDB_MAX_AGE`]; other services answer the
//! same address with a newer picture now and then (Cinemeta, BetterPosters by IMDb id), so
//! theirs are fetched again after [`MAX_AGE`].
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

/// Bytes kept on disk: at the sizes the screens fetch (40 to 160 KB a picture) about a
/// thousand posters and backdrops.
pub const BUDGET: u64 = 96 * 1024 * 1024;
/// How long a picture from a service that may change it is trusted.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long a TMDB picture is kept (its address changes when the picture does).
pub const TMDB_MAX_AGE: Duration = Duration::from_secs(60 * 24 * 3600);
/// The cache is pruned after this many new files (and once per launch).
const PRUNE_EVERY: u32 = 64;
/// Files this cache writes end in this; nothing else in the folder is touched.
const EXT: &str = "art";

static WRITES: AtomicU32 = AtomicU32::new(0);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// The artwork folder inside the app's store.
pub fn dir_in(store: &Path) -> PathBuf {
    store.join("art-cache")
}

/// File name for `url`: its SHA-256, plus a mark for TMDB (kept longer).
fn name(url: &str) -> String {
    let hash = Sha256::digest(url.as_bytes());
    let hex: String = hash.iter().take(20).map(|b| format!("{b:02x}")).collect();
    let tag = if url.starts_with("https://image.tmdb.org/") {
        "t"
    } else {
        "o"
    };
    format!("{hex}{tag}.{EXT}")
}

fn max_age(file_name: &str) -> Duration {
    if file_name.ends_with(&format!("t.{EXT}")) {
        TMDB_MAX_AGE
    } else {
        MAX_AGE
    }
}

fn age(meta: &fs::Metadata, now: SystemTime) -> Duration {
    meta.modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .unwrap_or_default()
}

/// The picture saved for `url`, if there is one young enough. Blocking: call off the UI thread.
pub fn read(dir: &Path, url: &str) -> Option<Vec<u8>> {
    let file_name = name(url);
    let path = dir.join(&file_name);
    let meta = fs::metadata(&path).ok()?;
    if age(&meta, SystemTime::now()) > max_age(&file_name) {
        let _ = fs::remove_file(&path);
        return None;
    }
    fs::read(&path).ok().filter(|b| !b.is_empty())
}

/// Forgets the picture saved for `url` (it did not decode).
pub fn forget(dir: &Path, url: &str) {
    let _ = fs::remove_file(dir.join(name(url)));
}

/// Saves the picture fetched from `url`. Written beside its place and renamed, so a reader never
/// sees half a file. Blocking: call off the UI thread. Failures only mean a later fetch.
pub fn write(dir: &Path, url: &str, bytes: &[u8]) {
    if bytes.is_empty() || bytes.len() as u64 > BUDGET / 8 || fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join(name(url));
    let temp = dir.join(format!(
        ".{}-{:x}-{:x}.tmp",
        name(url),
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::write(&temp, bytes).is_err() || fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return;
    }
    if WRITES.fetch_add(1, Ordering::Relaxed) % PRUNE_EVERY == PRUNE_EVERY - 1 {
        prune(dir, BUDGET);
    }
}

/// Removes expired files and, past `budget` bytes, the oldest-written ones; also temporary
/// files a crash left behind. Blocking.
pub fn prune(dir: &Path, budget: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept: Vec<(Duration, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let ours = file_name.ends_with(&format!(".{EXT}"));
        let temp = file_name.starts_with('.') && file_name.ends_with(".tmp");
        if !ours && !temp {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let age = age(&meta, now);
        let expired = if temp {
            age > Duration::from_secs(3600)
        } else {
            age > max_age(file_name)
        };
        if expired {
            let _ = fs::remove_file(entry.path());
        } else if ours {
            kept.push((age, meta.len(), entry.path()));
        }
    }
    let mut total: u64 = kept.iter().map(|k| k.1).sum();
    if total <= budget {
        return;
    }
    // Oldest first.
    kept.sort_by_key(|k| std::cmp::Reverse(k.0));
    for (_, len, path) in kept {
        if total <= budget {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_picture_reads_back_by_its_address() {
        let store = tempfile::tempdir().unwrap();
        let dir = dir_in(store.path());
        let url = "https://image.tmdb.org/t/p/w500/abc.jpg";
        assert_eq!(read(&dir, url), None);
        write(&dir, url, b"jpeg bytes");
        assert_eq!(read(&dir, url).as_deref(), Some(&b"jpeg bytes"[..]));
        assert_eq!(read(&dir, "https://image.tmdb.org/t/p/w300/abc.jpg"), None);
        forget(&dir, url);
        assert_eq!(read(&dir, url), None);
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn names_hide_the_address_and_mark_tmdb() {
        let n = name("https://image.tmdb.org/t/p/w500/abc.jpg");
        assert!(n.ends_with("t.art") && !n.contains("tmdb"), "{n}");
        assert!(name("https://images.metahub.space/poster/medium/tt1/img").ends_with("o.art"));
        assert_eq!(max_age(&n), TMDB_MAX_AGE);
        assert_eq!(max_age("abco.art"), MAX_AGE);
    }

    #[test]
    fn pruning_keeps_the_budget_and_leaves_other_files() {
        let store = tempfile::tempdir().unwrap();
        let dir = dir_in(store.path());
        let old = SystemTime::now() - Duration::from_secs(3600);
        for i in 0..5 {
            let url = format!("https://example.com/{i}.jpg");
            write(&dir, &url, &[0u8; 1000]);
            // The first ones are the oldest.
            let f = fs::File::options()
                .write(true)
                .open(dir.join(name(&url)))
                .unwrap();
            f.set_modified(old + Duration::from_secs(i * 60)).unwrap();
        }
        fs::write(dir.join("notes.txt"), b"not ours").unwrap();
        prune(&dir, 2500);
        for i in 0..5 {
            let there = read(&dir, &format!("https://example.com/{i}.jpg")).is_some();
            assert_eq!(there, i >= 3, "picture {i}");
        }
        assert!(dir.join("notes.txt").exists());
    }

    #[test]
    fn expired_pictures_are_not_served() {
        let store = tempfile::tempdir().unwrap();
        let dir = dir_in(store.path());
        let url = "https://images.metahub.space/poster/medium/tt1/img";
        write(&dir, url, b"old poster");
        let f = fs::File::options()
            .write(true)
            .open(dir.join(name(url)))
            .unwrap();
        f.set_modified(SystemTime::now() - MAX_AGE - Duration::from_secs(60))
            .unwrap();
        assert_eq!(read(&dir, url), None);
        assert!(!dir.join(name(url)).exists());
    }
}
