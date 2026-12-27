//! Bounded app-private subtitle files. Only filenames owned by this cache are removed.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BYTE_BUDGET: u64 = 64 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
const TEMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Write beside the destination and replace it atomically. A concurrent export
/// that already opened the old file retains its complete inode, while a new
/// open sees the complete replacement. Temp names are private cache names.
fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(
        ".tmp-{:08x}-{:016x}",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = TempFile(PathBuf::from(name));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp.0)?;
    file.write_all(bytes)?;
    drop(file);
    rename_with_retry(&temp.0, path)?;
    Ok(())
}

/// Windows refuses to replace a file another process (antivirus, indexer, a player still
/// reading the previous subtitle) has open without delete sharing; that clears within
/// moments, so retry briefly there. Elsewhere a rename failure is final.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let attempts = if cfg!(windows) { 5 } else { 1 };
    let mut attempt = 1;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error)
                if attempt < attempts && error.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                std::thread::sleep(Duration::from_millis(20 * attempt));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Marks a cache hit as recently used. Windows needs write access to change file times, so the
/// file is opened for writing (no truncation) first, read-only only as a fallback.
fn touch(path: &Path) {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .or_else(|_| fs::File::open(path));
    if let Ok(file) = file {
        let _ = file.set_times(fs::FileTimes::new().set_modified(SystemTime::now()));
    }
}

/// The marker's URL line: a SHA-256 of the URL, so a token-bearing subtitle URL never rests on
/// disk while a colliding file stem can still be told apart.
fn url_marker(url: &str) -> String {
    let digest = sha256(url.as_bytes());
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// FIPS 180-4 SHA-256 (the core has no hashing dependency; subtitle URLs are short).
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (state, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *state = state.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub(crate) struct SubtitleCache {
    directory: PathBuf,
    budget: u64,
    max_age: Duration,
    lock: Mutex<()>,
}
impl SubtitleCache {
    pub fn new(root: &Path) -> Self {
        Self {
            directory: root.join("subtitles"),
            budget: BYTE_BUDGET,
            max_age: MAX_AGE,
            lock: Mutex::new(()),
        }
    }
    fn stem(url: &str) -> String {
        let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        format!("{hash:016x}")
    }
    fn owned(path: &Path) -> bool {
        path.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("srt" | "vtt" | "ass" | "txt")
            )
    }
    fn metadata_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(".expiry");
        PathBuf::from(name)
    }
    fn remove_entry(path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        match fs::remove_file(Self::metadata_path(path)) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
    fn entries(&self) -> Result<Vec<(PathBuf, u64, SystemTime)>> {
        if !self.directory.exists() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        // One unreadable or locked file (Windows sharing violations, antivirus scans) is skipped,
        // never a reason to fail the whole cache operation.
        for entry in fs::read_dir(&self.directory)? {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            if !Self::owned(&path) {
                // A crash can leave a temporary replacement. Do not remove a
                // recent file another Core instance might still be writing.
                if let Some((name, id)) = path.to_str().and_then(|s| s.rsplit_once(".tmp-")) {
                    let safe_id = id.split_once('-').is_some_and(|(pid, seq)| {
                        pid.len() == 8
                            && seq.len() == 16
                            && pid
                                .bytes()
                                .chain(seq.bytes())
                                .all(|b| b.is_ascii_hexdigit())
                    });
                    let stale =
                        entry
                            .metadata()
                            .and_then(|meta| meta.modified())
                            .is_ok_and(|modified| {
                                modified.elapsed().unwrap_or_default() > TEMP_MAX_AGE
                            });
                    if safe_id && Self::owned(Path::new(name)) && stale {
                        let _ = fs::remove_file(&path);
                    }
                }
                // Clean only our own orphaned expiry files after interrupted deletion.
                if let Some(name) = path.to_str().and_then(|s| s.strip_suffix(".expiry")) {
                    let source = Path::new(name);
                    if Self::owned(source) && !source.exists() {
                        let _ = fs::remove_file(&path);
                    }
                }
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let metadata_size = fs::metadata(Self::metadata_path(&entry.path()))
                .map(|m| m.len())
                .unwrap_or(0);
            entries.push((
                entry.path(),
                meta.len().saturating_add(metadata_size),
                modified,
            ));
        }
        Ok(entries)
    }
    /// Marker format: `<unix expiry | never>[:http]\n<url line>`. The stem is only a 64-bit hash
    /// of the URL, so the URL line (`sha256:<hex>` of the URL; older markers hold the URL itself)
    /// rejects a colliding one; `:http` records whether the fetch touched plain HTTP so callers
    /// with `allow_http == false` never reuse it. Legacy markers without a URL line parse as
    /// `None`: never reusable.
    fn parse_marker(marker: &str) -> Option<(Option<u64>, bool, &str)> {
        let (head, url) = marker.split_once('\n')?;
        let (when, used_http) = match head.strip_suffix(":http") {
            Some(w) => (w, true),
            None => (head, false),
        };
        let expires = if when == "never" {
            None
        } else {
            Some(when.parse::<u64>().ok()?)
        };
        Some((expires, used_http, url))
    }
    fn is_fresh(expires: Option<u64>) -> bool {
        expires.is_none_or(|expires| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .is_some_and(|now| now.as_secs() < expires)
        })
    }
    fn is_fresh_marker(path: &Path) -> bool {
        fs::read_to_string(Self::metadata_path(path))
            .ok()
            .and_then(|marker| Self::parse_marker(&marker).map(|(expires, _, _)| expires))
            .is_some_and(Self::is_fresh)
    }
    /// Removes expired entries, then the least valuable ones until `available` bytes remain.
    /// A file that cannot be removed right now (open elsewhere on Windows) is skipped and still
    /// counted; the next prune retries it.
    fn prune(&self, available: u64, protected: Option<&Path>) -> Result<()> {
        let mut entries = Vec::new();
        let mut total = 0u64;
        for (path, size, modified) in self.entries()? {
            if protected == Some(path.as_path()) {
                continue;
            }
            if modified.elapsed().unwrap_or_default() > self.max_age
                && Self::remove_entry(&path).is_ok()
            {
                continue;
            }
            total = total.saturating_add(size);
            let fresh = Self::is_fresh_marker(&path);
            entries.push((path, size, modified, fresh));
        }
        // Evict expired or unmarked entries before fresh reusable ones, oldest-first within each group.
        entries.sort_by_key(|e| (e.3, e.2));
        for (path, size, _, _) in entries {
            if total <= available {
                break;
            }
            if Self::remove_entry(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
        Ok(())
    }
    #[allow(dead_code)]
    pub fn read(&self, url: &str) -> Option<(Vec<u8>, PathBuf)> {
        self.read_with_policy(url, true)
    }
    pub fn read_with_policy(&self, url: &str, allow_http: bool) -> Option<(Vec<u8>, PathBuf)> {
        self.read_kept(url, allow_http, true)
    }
    /// The copy kept of this subtitle whatever its age: for when it cannot be asked for again.
    pub fn read_stale(&self, url: &str, allow_http: bool) -> Option<(Vec<u8>, PathBuf)> {
        self.read_kept(url, allow_http, false)
    }
    fn read_kept(&self, url: &str, allow_http: bool, fresh: bool) -> Option<(Vec<u8>, PathBuf)> {
        // No prune here: freshness is checked per file below, and the budget is
        // enforced by store()/stats(). A lookup must not scan the directory.
        let _lock = self.lock.lock().ok()?;
        let stem = Self::stem(url);
        for extension in ["vtt", "srt", "ass", "txt"] {
            let path = self.directory.join(format!("{stem}.{extension}"));
            // Legacy entries and interrupted writes have no trustworthy
            // freshness metadata. Keep them eligible for quota/clear, but
            // never reuse them as a network response.
            let Ok(marker) = fs::read_to_string(Self::metadata_path(&path)) else {
                continue;
            };
            // The stored URL must be this URL: a hash collision is a miss, not another
            // URL's subtitle. An entry fetched over HTTP must not satisfy an HTTPS-only caller.
            let Some((expires, used_http, stored_url)) = Self::parse_marker(&marker) else {
                continue;
            };
            let hashed = url_marker(url);
            let legacy = stored_url == url;
            if (stored_url != hashed && !legacy)
                || (used_http && !allow_http)
                || (fresh && !Self::is_fresh(expires))
            {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            // The age limit prune() applies, checked for this one file only.
            if meta
                .modified()
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > self.max_age)
            {
                let _ = Self::remove_entry(&path);
                continue;
            }
            if meta.len() == 0 || meta.len() > super::subtitle::LIMIT as u64 {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if legacy {
                // Upgrade an older marker so the raw (possibly token-bearing) URL leaves the disk.
                let (head, _) = marker.split_once('\n').unwrap_or((&marker, ""));
                let _ = fs::write(Self::metadata_path(&path), format!("{head}\n{hashed}"));
            }
            touch(&path);
            return Some((bytes, path));
        }
        None
    }
    pub fn remove(&self, url: &str) {
        let Ok(_lock) = self.lock.lock() else {
            return;
        };
        for ext in ["vtt", "srt", "ass", "txt"] {
            let path = self.directory.join(format!("{}.{ext}", Self::stem(url)));
            let _ = Self::remove_entry(&path);
        }
    }
    #[allow(dead_code)]
    pub fn store(&self, url: &str, bytes: &[u8], expiry: Option<SystemTime>) -> Result<PathBuf> {
        self.store_with_policy(url, bytes, expiry, false)
    }
    pub fn store_with_policy(
        &self,
        url: &str,
        bytes: &[u8],
        expiry: Option<SystemTime>,
        used_http: bool,
    ) -> Result<PathBuf> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= super::subtitle::LIMIT,
            "Subtitle file too large"
        );
        ensure!(
            bytes.len() as u64 <= self.budget,
            "Subtitle cache budget exceeded"
        );
        let _lock = self
            .lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Subtitle cache lock poisoned"))?;
        fs::create_dir_all(&self.directory).context("Subtitle cache directory")?;
        // UTF-8 WebVTT may begin with a BOM; export the original bytes under
        // the correct extension even when the parser tolerates leading space.
        let content = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        let first = content
            .iter()
            .position(|byte| !byte.is_ascii_whitespace())
            .unwrap_or(content.len());
        let extension = if content[first..].starts_with(b"WEBVTT") {
            "vtt"
        } else if content[first..].starts_with(b"[Script Info]") {
            "ass"
        } else {
            "srt"
        };
        let stem = Self::stem(url);
        let path = self.directory.join(format!("{stem}.{extension}"));
        let when = match expiry {
            Some(time) => time
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .to_string(),
            None => "never".to_owned(),
        };
        let scope = if used_http { ":http" } else { "" };
        let marker = format!("{when}{scope}\n{}", url_marker(url));
        let needed = (bytes.len() as u64).saturating_add(marker.len() as u64);
        ensure!(needed <= self.budget, "Subtitle cache budget exceeded");
        // Best effort: an entry that cannot be evicted right now must not block storing this one.
        let _ = self.prune(self.budget - needed, Some(&path));
        // Invalidate first so interrupted writes cannot reuse stale metadata.
        match fs::remove_file(Self::metadata_path(&path)) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        replace_file(&path, bytes).context("Subtitle cache write")?;
        fs::write(Self::metadata_path(&path), marker).context("Subtitle cache expiry write")?;
        // Remove a legacy wrong-extension file only after the replacement exists.
        for old in ["vtt", "srt", "ass", "txt"] {
            if old != extension {
                let _ = Self::remove_entry(&self.directory.join(format!("{stem}.{old}")));
            }
        }
        Ok(path)
    }
    pub fn stats(&self) -> Result<Value> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Subtitle cache lock poisoned"))?;
        self.prune(self.budget, None)?;
        let entries = self.entries()?;
        Ok(
            json!({"files":entries.len(),"bytes":entries.iter().map(|e|e.1).sum::<u64>(),
            "max_bytes":self.budget,"max_age_days":self.max_age.as_secs()/86400}),
        )
    }
    pub fn clear(&self) -> Result<()> {
        let _lock = self
            .lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Subtitle cache lock poisoned"))?;
        // Remove everything that can be removed; report the first failure afterwards.
        let mut first_error = None;
        for (path, _, _) in self.entries()? {
            if let Err(error) = Self::remove_entry(&path) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct Data(PathBuf);
    impl Drop for Data {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn fixture() -> (Data, SubtitleCache) {
        let root = std::env::temp_dir().join(format!(
            "veylo-subtitle-cache-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(!root.exists());
        fs::create_dir_all(&root).unwrap();
        let mut cache = SubtitleCache::new(&root);
        // Two 10-byte entries with their 77-byte markers fit; a third does not.
        cache.budget = 200;
        cache.max_age = Duration::from_secs(30);
        (Data(root), cache)
    }
    #[test]
    fn byte_budget_evicts_oldest_and_clear_preserves_unowned_files() {
        let (_data, cache) = fixture();
        let old = cache
            .store("https://fixture/old", b"1234567890", None)
            .unwrap();
        fs::File::open(old)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(10)),
            )
            .unwrap();
        cache
            .store("https://fixture/recent", b"1234567890", None)
            .unwrap();
        cache
            .store("https://fixture/new", b"1234567890", None)
            .unwrap();
        assert!(cache.read("https://fixture/old").is_none());
        assert!(cache.read("https://fixture/recent").is_some());
        // Each entry is its file plus its marker (`never\nsha256:<64 hex>`).
        assert_eq!(
            cache.stats().unwrap()["bytes"],
            (10 + 6 + 71 + 10 + 6 + 71) as u64
        );
        fs::write(cache.directory.join("user-notes.txt"), b"keep").unwrap();
        cache.clear().unwrap();
        assert_eq!(cache.stats().unwrap()["files"], 0);
        assert!(cache.directory.join("user-notes.txt").exists());
    }
    #[test]
    fn bom_webvtt_has_correct_extension_and_replaces_legacy_entry() {
        let (_data, cache) = fixture();
        let url = "https://fixture/bom";
        let legacy = cache.store(url, b"old srt", None).unwrap();
        assert_eq!(legacy.extension().unwrap(), "srt");
        let content = b"\xef\xbb\xbfWEBVTT";
        let path = cache.store(url, content, None).unwrap();
        assert_eq!(path.extension().unwrap(), "vtt");
        assert_eq!(cache.read(url).unwrap().0, content);
        assert!(!legacy.exists());
    }
    #[test]
    fn replacing_a_file_preserves_an_already_open_export() {
        use std::io::Read;
        let (_data, cache) = fixture();
        let url = "https://fixture/replace";
        let path = cache.store(url, b"old file", None).unwrap();
        let mut opened = fs::File::open(&path).unwrap();
        cache.store(url, b"new file", None).unwrap();
        let mut old = Vec::new();
        opened.read_to_end(&mut old).unwrap();
        assert_eq!(old, b"old file");
        assert_eq!(fs::read(path).unwrap(), b"new file");
    }

    #[test]
    fn freshness_deadline_does_not_move_on_access_and_legacy_is_not_reused() {
        let (_data, cache) = fixture();
        let url = "https://fixture/deadline";
        let path = cache
            .store(
                url,
                b"subtitle",
                Some(SystemTime::now() + Duration::from_secs(3600)),
            )
            .unwrap();
        assert!(cache.read(url).is_some());
        fs::write(SubtitleCache::metadata_path(&path), format!("1\n{url}")).unwrap();
        assert!(cache.read(url).is_none());
        assert!(
            path.exists(),
            "stale file remains available for immediate export"
        );
        fs::remove_file(SubtitleCache::metadata_path(&path)).unwrap();
        assert!(
            cache.read(url).is_none(),
            "legacy files lack trusted expiry"
        );
        cache.clear().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        let hex = |digest: [u8; 32]| {
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            hex(sha256(&[b'a'; 1000])),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn marker_never_stores_the_raw_url_and_legacy_markers_are_upgraded() {
        let (_data, cache) = fixture();
        let url = "https://fixture/sub.srt?token=SECRET_TOKEN";
        let path = cache.store(url, b"subtitle", None).unwrap();
        let marker = fs::read_to_string(SubtitleCache::metadata_path(&path)).unwrap();
        assert!(!marker.contains("SECRET_TOKEN"), "{marker}");
        assert_eq!(marker, format!("never\n{}", url_marker(url)));
        assert!(cache.read(url).is_some());
        // An entry written before hashing is still reused once, then rewritten hashed.
        fs::write(SubtitleCache::metadata_path(&path), format!("never\n{url}")).unwrap();
        assert!(cache.read(url).is_some());
        let marker = fs::read_to_string(SubtitleCache::metadata_path(&path)).unwrap();
        assert!(!marker.contains("SECRET_TOKEN"), "{marker}");
        assert!(cache.read(url).is_some());
    }

    #[test]
    fn a_hash_colliding_url_is_a_miss() {
        let (_data, cache) = fixture();
        let url = "https://fixture/real";
        let path = cache.store(url, b"subtitle", None).unwrap();
        assert!(cache.read(url).is_some());
        // Simulate another URL that hashes to the same stem: same file, different stored URL.
        fs::write(
            SubtitleCache::metadata_path(&path),
            "never\nhttps://fixture/other",
        )
        .unwrap();
        assert!(cache.read(url).is_none());
    }

    #[test]
    fn http_fetched_entry_is_not_reused_when_http_consent_is_off() {
        let (_data, cache) = fixture();
        let url = "https://fixture/redirected-to-http";
        cache
            .store_with_policy(url, b"subtitle", None, true)
            .unwrap();
        assert!(cache.read_with_policy(url, true).is_some());
        assert!(cache.read_with_policy(url, false).is_none());
    }

    #[test]
    fn expired_files_are_not_reused() {
        let (_data, cache) = fixture();
        let path = cache
            .store("https://fixture/expired", b"subtitle", None)
            .unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(60)),
            )
            .unwrap();
        assert!(cache.read("https://fixture/expired").is_none());
        assert!(!path.exists());
    }
}
