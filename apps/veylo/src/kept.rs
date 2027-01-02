//! What was downloaded and may be needed again, kept on disk as files named by a hash of the
//! address they came from: the pictures ([`pictures`]) and what the metadata services answered
//! ([`answers`]). A launch shows what the last one showed without fetching it again, and with no
//! connection too. Only names this cache made are ever removed.
//!
//! Each folder is bounded: past its budget the oldest-written files go first. TMDB's addresses
//! name one picture for good and Cinemeta's service says that its pictures are good for as long,
//! so theirs are kept up to [`LONG`]; others answer the same address with a newer picture now and
//! then (BetterPosters, by IMDb id). Where they mark each picture (an `ETag`), it is kept with its
//! mark and they are asked now and then whether it is still the same; the others' are fetched
//! again after [`MAX_AGE`].
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, SystemTime},
};

/// How long a picture from a service that may change it, and does not say so, is trusted.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long a picture is kept whose address changes when it does, or whose service vouches for it.
pub const LONG: Duration = Duration::from_secs(60 * 24 * 3600);
/// Whose pictures are good for [`LONG`].
const LASTING: [&str; 2] = ["https://image.tmdb.org/", "https://images.metahub.space/"];
/// Whether the picture at `url` stays the one it is.
pub fn lasting(url: &str) -> bool {
    LASTING.iter().any(|host| url.starts_with(host))
}
/// Ends the name of a picture kept with its service's mark.
const MARKED: char = 'm';
/// A folder is pruned after this many new files (and once per launch).
const PRUNE_EVERY: u32 = 64;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// One folder of kept downloads.
#[derive(Clone)]
pub struct Kept {
    dir: PathBuf,
    /// Its files end in this; nothing else in the folder is touched.
    ext: &'static str,
    budget: u64,
    writes: Arc<AtomicU32>,
}

/// The artwork inside the app's store. At the sizes the screens fetch (20 to 160 KB a picture)
/// the budget is over a thousand posters and backdrops.
pub fn pictures(store: &Path) -> Kept {
    Kept::new(store.join("art-cache"), "art", 96 * 1024 * 1024)
}
/// What the metadata services said of titles, a few kilobytes each.
pub fn answers(store: &Path) -> Kept {
    Kept::new(store.join("answers"), "said", 16 * 1024 * 1024)
}

/// How long a file is good: its name says whose picture it is.
fn max_age(file_name: &str) -> Duration {
    let stem = file_name.split('.').next().unwrap_or_default();
    if stem.ends_with(['t', MARKED]) {
        LONG
    } else if stem.ends_with('o') {
        MAX_AGE
    } else {
        // An answer: whoever reads it says how old it may be.
        LONG
    }
}

fn age(meta: &fs::Metadata, now: SystemTime) -> Duration {
    meta.modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .unwrap_or_default()
}

impl Kept {
    fn new(dir: PathBuf, ext: &'static str, budget: u64) -> Self {
        Self {
            dir,
            ext,
            budget,
            writes: Arc::default(),
        }
    }
    /// File name for `url`: its SHA-256, plus a letter for how long it is good.
    fn name(&self, url: &str) -> String {
        let hash = crate::secrets::sha256(url.as_bytes());
        let hex: String = hash.iter().take(20).map(|b| format!("{b:02x}")).collect();
        let tag = if self.ext != "art" {
            "a"
        } else if lasting(url) {
            "t"
        } else {
            "o"
        };
        format!("{hex}{tag}.{}", self.ext)
    }
    /// What was saved for `url`, if it is young enough. Blocking: call off the UI thread.
    pub fn read(&self, url: &str) -> Option<Vec<u8>> {
        self.read_aged(url).map(|(_, bytes)| bytes)
    }
    /// The same with its age.
    pub fn read_aged(&self, url: &str) -> Option<(Duration, Vec<u8>)> {
        let file_name = self.name(url);
        let path = self.dir.join(&file_name);
        let meta = fs::metadata(&path).ok()?;
        let age = age(&meta, SystemTime::now());
        if age > max_age(&file_name) {
            let _ = fs::remove_file(&path);
            return None;
        }
        let bytes = fs::read(&path).ok().filter(|b| !b.is_empty())?;
        Some((age, bytes))
    }
    /// Whether something is saved for `url`, whatever its age. Blocking, as all here.
    pub fn has(&self, url: &str) -> bool {
        self.marked(url).exists() || self.dir.join(self.name(url)).exists()
    }
    /// Forgets what was saved for `url` (it could not be read).
    pub fn forget(&self, url: &str) {
        let _ = fs::remove_file(self.dir.join(self.name(url)));
        let _ = fs::remove_file(self.marked(url));
    }
    fn marked(&self, url: &str) -> PathBuf {
        let mut name = self.name(url);
        let last = name.find('.').unwrap_or(name.len()) - 1;
        name.replace_range(last..=last, &MARKED.to_string());
        self.dir.join(name)
    }
    /// A picture saved with its service's mark: its age since the service last vouched for it, the
    /// picture and the mark.
    pub fn read_marked(&self, url: &str) -> Option<(Duration, Vec<u8>, String)> {
        let path = self.marked(url);
        let age = age(&fs::metadata(&path).ok()?, SystemTime::now());
        let mut bytes = fs::read(&path).ok().filter(|_| age <= LONG)?;
        // The mark stands behind the picture, its length last.
        let long = usize::from(bytes.pop()?);
        let mark = bytes.split_off(bytes.len().checked_sub(long)?);
        let mark = String::from_utf8(mark).ok()?;
        (!bytes.is_empty()).then_some((age, bytes, mark))
    }
    /// Saves a picture its service may change, with the mark it gave it.
    pub fn write_marked(&self, url: &str, bytes: &[u8], mark: &str) {
        let Ok(long) = u8::try_from(mark.len()) else {
            return self.write(url, bytes);
        };
        self.save(
            &self.marked(url),
            &[bytes, mark.as_bytes(), &[long]].concat(),
        );
        let _ = fs::remove_file(self.dir.join(self.name(url)));
    }
    /// Its service says that the picture saved is still the one.
    pub fn still(&self, url: &str) {
        if let Ok(file) = fs::File::options().write(true).open(self.marked(url)) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    /// Saves what came from `url`. Written beside its place and renamed, so a reader never sees
    /// half a file. Blocking: call off the UI thread. Failures only mean a later fetch.
    pub fn write(&self, url: &str, bytes: &[u8]) {
        self.save(&self.dir.join(self.name(url)), bytes);
        // One that came with a mark is older, and would be shown first.
        let _ = fs::remove_file(self.marked(url));
    }
    fn save(&self, path: &Path, bytes: &[u8]) {
        if bytes.is_empty()
            || bytes.len() as u64 > self.budget / 8
            || fs::create_dir_all(&self.dir).is_err()
        {
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let temp = self.dir.join(format!(
            ".{name}-{:x}-{:x}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        if fs::write(&temp, bytes).is_err() || fs::rename(&temp, path).is_err() {
            let _ = fs::remove_file(&temp);
            return;
        }
        if self.writes.fetch_add(1, Ordering::Relaxed) % PRUNE_EVERY == PRUNE_EVERY - 1 {
            self.prune();
        }
    }
    /// Removes expired files and, past the budget, the oldest-written ones; also temporary files
    /// a crash left behind. Blocking.
    pub fn prune(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut kept: Vec<(Duration, u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let ours = file_name.ends_with(&format!(".{}", self.ext));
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
        if total <= self.budget {
            return;
        }
        // Oldest first.
        kept.sort_by_key(|k| std::cmp::Reverse(k.0));
        for (_, len, path) in kept {
            if total <= self.budget {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aged(kept: &Kept, url: &str, by: Duration) {
        let f = fs::File::options()
            .write(true)
            .open(kept.dir.join(kept.name(url)))
            .unwrap();
        f.set_modified(SystemTime::now() - by).unwrap();
    }

    #[test]
    fn a_saved_picture_reads_back_by_its_address() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = pictures(store.path());
        let url = "https://image.tmdb.org/t/p/w500/abc.jpg";
        assert_eq!(kept.read(url), None);
        kept.write(url, b"jpeg bytes");
        assert_eq!(kept.read(url).as_deref(), Some(&b"jpeg bytes"[..]));
        assert_eq!(kept.read("https://image.tmdb.org/t/p/w300/abc.jpg"), None);
        kept.forget(url);
        assert_eq!(kept.read(url), None);
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(&kept.dir).unwrap().flatten().collect();
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn names_hide_the_address_and_say_how_long_it_is_good() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = pictures(store.path());
        let n = kept.name("https://image.tmdb.org/t/p/w500/abc.jpg");
        assert!(n.ends_with("t.art") && !n.contains("tmdb"), "{n}");
        let cinemeta = kept.name("https://images.metahub.space/poster/medium/tt1/img");
        let other = kept.name("https://pictures.example/tt1.jpg");
        assert!(cinemeta.ends_with("t.art") && other.ends_with("o.art"));
        assert_eq!(max_age(&n), LONG);
        assert_eq!(max_age(&other), MAX_AGE);
        // An answer that names TMDB is not one of its pictures.
        let said = answers(store.path()).name("https://tmdb.elfhosted.com/meta/movie/tt1.json");
        assert!(said.ends_with("a.said"), "{said}");
    }

    #[test]
    fn a_marked_picture_lasts_as_long_as_its_service_says_it_is_the_same() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = pictures(store.path());
        let url = "https://btttr.cc/poster/movie/tt1/auto~gr.png?rs=IM#440";
        // What an older version saved for it gives way.
        kept.write(url, b"before");
        kept.write_marked(url, b"poster", "\"c4c357\"");
        assert_eq!(kept.read(url), None);
        let age = |by: Duration| {
            let file = fs::File::options().write(true).open(kept.marked(url));
            file.unwrap().set_modified(SystemTime::now() - by).unwrap();
        };
        age(MAX_AGE * 2);
        kept.prune();
        let (old, bytes, mark) = kept.read_marked(url).unwrap();
        assert!(old >= MAX_AGE * 2 && bytes == b"poster" && mark == "\"c4c357\"");
        kept.still(url);
        assert!(kept.read_marked(url).unwrap().0 < Duration::from_secs(60));
        age(LONG + Duration::from_secs(60));
        assert!(kept.read_marked(url).is_none());
        kept.prune();
        assert!(!kept.marked(url).exists());
        // Something else in its place is no picture.
        kept.write_marked(url, b"poster", "x");
        fs::write(kept.marked(url), [9u8]).unwrap();
        assert!(kept.read_marked(url).is_none());
        kept.forget(url);
        assert!(!kept.marked(url).exists());
    }

    #[test]
    fn pruning_keeps_the_budget_and_leaves_other_files() {
        let store = veylo_base::temp::folder().unwrap();
        let mut kept = pictures(store.path());
        for i in 0..5 {
            let url = format!("https://example.com/{i}.jpg");
            kept.write(&url, &[0u8; 1000]);
            // The first ones are the oldest.
            aged(&kept, &url, Duration::from_secs(3600 - i * 60));
        }
        fs::write(kept.dir.join("notes.txt"), b"not ours").unwrap();
        kept.budget = 2500;
        kept.prune();
        for i in 0..5 {
            let there = kept.read(&format!("https://example.com/{i}.jpg")).is_some();
            assert_eq!(there, i >= 3, "picture {i}");
        }
        assert!(kept.dir.join("notes.txt").exists());
    }

    #[test]
    fn expired_pictures_are_not_served() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = pictures(store.path());
        let url = "https://pictures.example/tt1.jpg";
        kept.write(url, b"old poster");
        aged(&kept, url, MAX_AGE + Duration::from_secs(60));
        assert_eq!(kept.read(url), None);
        assert!(!kept.dir.join(kept.name(url)).exists());
        // An answer says how old it is.
        let said = answers(store.path());
        said.write(url, b"{}");
        aged(&said, url, MAX_AGE);
        let (age, bytes) = said.read_aged(url).unwrap();
        assert!(age >= MAX_AGE && bytes == b"{}");
    }

    /// Regression: a picture whose service stopped marking it was shown as it was with its mark.
    #[test]
    fn a_newer_picture_without_a_mark_takes_the_place_of_a_marked_one() {
        let store = veylo_base::temp::folder().unwrap();
        let kept = pictures(store.path());
        let url = "https://btttr.cc/poster/movie/tt1/auto~gr.png";
        kept.write_marked(url, b"old", "\"1\"");
        kept.write(url, b"new");
        assert!(kept.read_marked(url).is_none());
        assert_eq!(kept.read(url).as_deref(), Some(&b"new"[..]));
    }
}
