//! Offline downloads: stream a direct video source into the app's private `downloads/` folder
//! so movies and episodes play smoothly on flights or trains without network access.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use veylo_player::io::FilmFile;

#[derive(Clone, Debug, PartialEq)]
pub struct DownloadEntry {
    pub key: String,
    pub media: Media,
    pub video_id: String,
    pub title: String,
    pub subtitle: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub downloaded_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DownloadState {
    /// Its turn has not come (two run at a time), or its line went away and is tried again soon.
    Waiting,
    Running,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DownloadProgress {
    pub key: String,
    pub media: std::sync::Arc<Media>,
    pub title: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
}
impl DownloadProgress {
    fn of(spec: &DownloadSpec, state: DownloadState) -> Self {
        Self {
            key: spec.key.clone(),
            media: std::sync::Arc::new(spec.media.clone()),
            title: spec.title.clone(),
            downloaded: 0,
            total: None,
            state,
        }
    }
    /// How much of it is here, 0 to 1, while it runs and says how large it is.
    pub fn part(&self) -> Option<f32> {
        let total = self.total.filter(|&n| n > 0)?;
        let runs = self.state == DownloadState::Running;
        runs.then(|| (self.downloaded as f64 / total as f64).clamp(0., 1.) as f32)
    }
    pub fn failed(&self) -> Option<&str> {
        match &self.state {
            DownloadState::Failed(why) => Some(why),
            _ => None,
        }
    }
}

struct ActiveJob {
    progress: DownloadProgress,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    spec: DownloadSpec,
    /// Unique per started job: a cancelled task that is still winding down never touches the
    /// entry (or the `.part` file) of a newer job for the same title.
    generation: u64,
}

static DOWNLOADS_LOCK: Mutex<()> = Mutex::new(());
static DOWNLOADS_CACHE: Mutex<Option<Vec<DownloadEntry>>> = Mutex::new(None);
static DOWNLOADS_REV: AtomicU64 = AtomicU64::new(0);
static DOWNLOAD_NONCE: AtomicU64 = AtomicU64::new(1);
static DOWNLOAD_GENERATION: AtomicU64 = AtomicU64::new(1);
/// Says what the job numbered `generation` is doing.
fn set_state(key: &str, generation: u64, state: DownloadState) {
    if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
        let job = g.as_mut().and_then(|m| m.get_mut(key));
        if let Some(job) = job.filter(|j| j.generation == generation) {
            job.progress.state = state;
        }
    }
}
/// One lock per download key: a job waits here until the previous job for the same title has
/// fully stopped, so two tasks never write the same `.part` file.
static KEY_LOCKS: Mutex<Option<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    Mutex::new(None);

fn key_lock(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let Ok(mut g) = KEY_LOCKS.lock() else {
        return Default::default();
    };
    g.get_or_insert_with(HashMap::new)
        .entry(key.to_owned())
        .or_default()
        .clone()
}

/// A newer job for `key` has replaced the one numbered `generation` (or it was cancelled and a new one started).
fn superseded(key: &str, generation: u64) -> bool {
    ACTIVE_DOWNLOADS
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref()
                .and_then(|m| m.get(key))
                .map(|j| j.generation != generation)
        })
        .unwrap_or(false)
}
static ACTIVE_DOWNLOADS: Mutex<Option<HashMap<String, ActiveJob>>> = Mutex::new(None);
static DOWNLOAD_SLOTS: OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = OnceLock::new();

/// Moves when a download begins, ends, stops or is removed.
pub fn downloads_revision() -> u64 {
    DOWNLOADS_REV.load(Ordering::Relaxed)
}
fn downloads_changed() {
    DOWNLOADS_REV.fetch_add(1, Ordering::Relaxed);
}

fn download_slots() -> std::sync::Arc<tokio::sync::Semaphore> {
    DOWNLOAD_SLOTS
        .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)))
        .clone()
}

pub fn download_key(media_key: &str, video_id: &str) -> String {
    format!("{media_key}|{video_id}")
}

fn downloads_dir() -> PathBuf {
    backend().data_dir.join("downloads")
}
fn downloads_index_path() -> PathBuf {
    backend().data_dir.join("downloads.json")
}

/// The downloads not finished yet, so that they outlive the app (`resume_downloads`).
fn queue_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("downloads-queue.json")
}

/// Keep `jobs` on disk. Holds links and request headers: a private file, never logged. Called with
/// the list locked, so the last write is the last state.
fn save_queue(jobs: &HashMap<String, ActiveJob>) {
    if let Some(dir) = try_data_dir() {
        write_soon(queue_path(&dir), queue_json(jobs.values()).to_string());
    }
}

fn queue_json<'a>(jobs: impl Iterator<Item = &'a ActiveJob>) -> Value {
    let mut jobs: Vec<&ActiveJob> = jobs.collect();
    jobs.sort_by_key(|j| j.spec.order);
    jobs.iter().map(|j| {
        json!({
            "media": media_json(&j.spec.media),
            "video_id": j.spec.video_id,
            "title": j.spec.title,
            "subtitle": j.spec.subtitle,
            "url": j.spec.url,
            "headers": j.spec.headers,
            "filename": j.spec.filename,
            "failed": match &j.progress.state {
                DownloadState::Failed(why) => Some(why),
                DownloadState::Waiting | DownloadState::Running => None,
            },
        })
    })
    .collect()
}

/// The saved downloads, each with why it had failed (`None`: it was under way).
fn read_queue(text: &str) -> Vec<(DownloadSpec, Option<String>)> {
    let Ok(Value::Array(list)) = serde_json::from_str(text) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|e| {
            let media = Media::from_json(&e["media"], "")?;
            let (video_id, url) = (s(e, "video_id"), s(e, "url"));
            if video_id.is_empty() || url.is_empty() {
                return None;
            }
            Some((
                DownloadSpec {
                    key: download_key(&media.key(), &video_id),
                    media,
                    video_id,
                    title: s(e, "title"),
                    subtitle: s(e, "subtitle"),
                    url,
                    headers: serde_json::from_value(e["headers"].clone()).unwrap_or_default(),
                    filename: e["filename"].as_str().map(str::to_owned),
                    order: next_order(),
                    generation: 0,
                },
                e["failed"].as_str().map(str::to_owned),
            ))
        })
        .collect()
}

/// Once per launch, off the UI thread: sweep what nobody will resume, then bring back the downloads
/// the last run did not finish. Those under way go on where they stopped; the failed ones are
/// listed again with their reason, to retry or dismiss.
pub fn resume_downloads() {
    let Some(runtime) = RUNTIME.get() else { return };
    runtime.spawn_blocking(|| {
        sweep_stale_parts();
        let text = std::fs::read_to_string(queue_path(&backend().data_dir)).unwrap_or_default();
        let mut queued = read_queue(&text);
        // The failed ones first: starting a download writes the list as it then stands.
        queued.sort_by_key(|(_, failed)| failed.is_none());
        for (spec, failed) in queued {
            // It finished right before the app went: only the list was not written any more.
            if find_download(&spec.media, &spec.video_id).is_some() {
                continue;
            }
            match failed {
                None => {
                    let _ = start_spec(spec);
                }
                Some(why) => {
                    if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
                        g.get_or_insert_with(HashMap::new)
                            .entry(spec.key.clone())
                            .or_insert_with(|| ActiveJob {
                                progress: DownloadProgress::of(&spec, DownloadState::Failed(why)),
                                cancel_tx: tokio::sync::watch::channel(false).0,
                                spec,
                                generation: 0,
                            });
                    }
                }
            }
        }
    });
}

/// Why a download stopped when there is something to do about it: every other error is final.
#[derive(Debug)]
enum Stop {
    /// The connection or the host gave out: the same link is worth another try.
    Interrupted(String),
    /// HTTP 401, 403, 404 or 410: most often a link that has expired.
    LinkGone(u16),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Interrupted(why) => f.write_str(why),
            Stop::LinkGone(status) => f.write_str(&tr!(
                "The source\u{2019}s link no longer works (HTTP {status})"
            )),
        }
    }
}
impl std::error::Error for Stop {}

/// Why the file starting with `head` is no video: a playlist (the film is a stream in pieces), or
/// the page or message a host sends instead of the file. No video container starts with text.
fn not_a_video(head: &[u8]) -> Option<&'static str> {
    let text = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let text = text.trim_ascii_start().to_ascii_lowercase();
    let has = |mark: &str| text.windows(mark.len()).any(|w| w == mark.as_bytes());
    if text.starts_with(b"#extm3u") || (text.starts_with(b"<") && has("<mpd")) {
        Some(tr!(
            "This source streams only and can\u{2019}t be downloaded"
        ))
    } else if text.starts_with(b"<") || text.starts_with(b"{") {
        Some(tr!("The source sent a web page instead of the video"))
    } else {
        None
    }
}

fn read_head(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::with_capacity(512);
    std::fs::File::open(path)?
        .take(512)
        .read_to_end(&mut head)?;
    Ok(head)
}

/// Whether the link names a playlist: a stream in pieces, which plays but can't be downloaded.
pub fn streams_only(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let path = path.to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".mpd")
}

/// Left free on the disk by a download: a full disk stops settings and history from being saved.
const KEEP_FREE: u64 = 500 * 1024 * 1024;

/// Whether `needs` more bytes fit in `free` (`None`: the system did not say) and leave [`KEEP_FREE`].
fn check_space(needs: u64, free: Option<u64>) -> Result<()> {
    let gb = |bytes: u64| format!("{:.1} GB", bytes as f64 / 1e9);
    match free {
        Some(free) if needs.saturating_add(KEEP_FREE) > free => Err(anyhow!(tr!(
            "Not enough space: needs {}, {} free",
            gb(needs),
            gb(free)
        ))),
        _ => Ok(()),
    }
}

/// Bytes this user can still write to the disk `dir` is on.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // The fields are 32 bits wide on some targets.
fn free_space(dir: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a valid NUL-terminated path and a buffer of the right type, read only once the call
    // says it filled it.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    Some((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}
#[cfg(windows)]
fn free_space(dir: &std::path::Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated UTF-16 path and one u64 to fill, both alive for the call.
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            windows::core::PCWSTR(path.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
    }
    .ok()?;
    Some(free)
}

/// What the other downloads under way still have to write.
fn promised_bytes(but: &str) -> u64 {
    let Ok(g) = ACTIVE_DOWNLOADS.lock() else {
        return 0;
    };
    g.iter()
        .flat_map(|m| m.values())
        .filter(|j| j.progress.key != but && !matches!(j.progress.state, DownloadState::Failed(_)))
        .filter_map(|j| Some(j.progress.total?.saturating_sub(j.progress.downloaded)))
        .sum()
}

/// A failed write of `part`. One that filled the disk goes, or the disk would stay full.
fn write_failed(e: std::io::Error, part: &std::path::Path) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::StorageFull {
        let _ = std::fs::remove_file(part);
        let _ = std::fs::remove_file(part_meta_path(part));
        return anyhow!(tr!("Not enough space on this device"));
    }
    anyhow!(tr!("Couldn\u{2019}t write the file: {e}"))
}

fn key_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(key.as_bytes());
    hash.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

fn safe_filename(key: &str, url: &str) -> String {
    let hex = key_hash(key);
    let path_part = url.split(['?', '#']).next().unwrap_or("");
    let ext = path_part
        .rsplit('.')
        .next()
        .filter(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "mp4" | "mkv" | "webm" | "m4v" | "mov" | "avi" | "ts"
            )
        })
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| "mkv".into());
    let nonce = DOWNLOAD_NONCE.fetch_add(1, Ordering::Relaxed);
    let ts = now_secs().max(0) as u64;
    format!("{hex}-{ts:x}-{nonce:x}.{ext}")
}

/// Bind each `.part` file to both the title key AND source URL so resuming after a mirror/encode
/// change never appends bytes from a different file onto an incompatible partial download.
fn part_filename(key: &str, url: &str) -> String {
    use sha2::{Digest, Sha256};
    let khex = key_hash(key);
    let uhash = Sha256::digest(url.as_bytes());
    let uhex: String = uhash.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{khex}-{uhex}.part")
}

/// Parse an HTTP `Content-Range: bytes <start>-<end>/<total|*>` header into `(start, end, total)`.
fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range, total_s) = rest.split_once('/')?;
    let (start_s, end_s) = range.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = if total_s.trim() == "*" {
        None
    } else {
        let t = total_s.trim().parse::<u64>().ok()?;
        if t <= end {
            return None;
        }
        Some(t)
    };
    Some((start, end, total))
}

fn part_meta_path(part_path: &std::path::Path) -> PathBuf {
    let mut os = part_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

fn read_part_validator(part_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(part_meta_path(part_path)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v["validator"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn write_part_validator(part_path: &std::path::Path, validator: Option<&str>) {
    let meta = part_meta_path(part_path);
    match validator {
        Some(val) if !val.trim().is_empty() => {
            let _ = write_private_file(
                &meta,
                json!({"validator": val.trim()}).to_string().as_bytes(),
            );
        }
        _ => {
            let _ = std::fs::remove_file(&meta);
        }
    }
}

fn extract_strong_validator(headers: &reqwest::header::HeaderMap) -> Option<String> {
    if let Some(etag) = headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if !etag.is_empty() && !etag.starts_with("W/") && !etag.starts_with("w/") {
            return Some(etag.to_owned());
        }
    }
    headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Validate that a stored download path resolves to a regular (non-symlink) file directly inside `dir`.
fn safe_managed_path(dir: &std::path::Path, stored: &str) -> Option<PathBuf> {
    let raw = std::path::Path::new(stored);
    let candidate = if raw.components().count() == 1 {
        let name = raw.file_name()?;
        dir.join(name)
    } else {
        // Legacy entries store the full path; require exact parent containment with no traversal.
        if raw
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return None;
        }
        let canon_dir = std::fs::canonicalize(dir).ok()?;
        let parent = raw.parent()?;
        let canon_parent = std::fs::canonicalize(parent).ok()?;
        if canon_parent != canon_dir {
            return None;
        }
        dir.join(raw.file_name()?)
    };
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    Some(candidate)
}

/// The downloads index could not be read as JSON (and no usable backup exists): never replaced
/// by an empty list, which would orphan every downloaded file.
#[derive(Debug)]
struct IndexUnreadable;

impl std::fmt::Display for IndexUnreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The downloads list couldn't be read, so it was left unchanged")
    }
}
impl std::error::Error for IndexUnreadable {}

fn index_sidecar(path: &std::path::Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn parse_index_array(text: &str) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

fn entries_from(arr: &[Value], dir: &std::path::Path) -> Vec<DownloadEntry> {
    arr.iter()
        .filter_map(|e| {
            let file = safe_managed_path(dir, &s(e, "path"))?;
            let media = Media::from_json(&e["media"], "")?;
            let bytes = std::fs::metadata(&file)
                .map(|m| m.len())
                .unwrap_or_else(|_| e["bytes"].as_u64().unwrap_or(0));
            Some(DownloadEntry {
                key: s(e, "key"),
                media,
                video_id: s(e, "video_id"),
                title: s(e, "title"),
                subtitle: s(e, "subtitle"),
                path: file,
                bytes,
                downloaded_at: e["downloaded_at"].as_i64().unwrap_or(0),
            })
        })
        .collect()
}

/// The index: a missing file is an empty list; a file that doesn't parse falls back to the last
/// good copy (`downloads.json.bak`); with no usable copy it is an error, never "no downloads".
fn read_index_checked(
    path: &std::path::Path,
    dir: &std::path::Path,
) -> std::result::Result<Vec<DownloadEntry>, IndexUnreadable> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let arr = parse_index_array(&text).or_else(|| {
                std::fs::read_to_string(index_sidecar(path, ".bak"))
                    .ok()
                    .and_then(|t| parse_index_array(&t))
            });
            arr.map(|a| entries_from(&a, dir)).ok_or(IndexUnreadable)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(IndexUnreadable),
    }
}

fn read_index(path: &std::path::Path, dir: &std::path::Path) -> Vec<DownloadEntry> {
    read_index_checked(path, dir).unwrap_or_default()
}

/// Write the index, keeping the previous good one as `downloads.json.bak`. An unparsable index
/// is set aside as `downloads.json.corrupt` (once) and is only replaced when `entries` came from
/// somewhere good (the backup); an empty list never replaces a file that could not be read.
fn write_index(path: &std::path::Path, entries: &[DownloadEntry]) -> std::io::Result<()> {
    if let Ok(raw) = std::fs::read(path) {
        let parses = std::str::from_utf8(&raw)
            .ok()
            .and_then(parse_index_array)
            .is_some();
        if parses {
            let _ = write_private_file(&index_sidecar(path, ".bak"), &raw);
        } else {
            let backup_ok = std::fs::read_to_string(index_sidecar(path, ".bak"))
                .ok()
                .and_then(|t| parse_index_array(&t))
                .is_some();
            if entries.is_empty() && !backup_ok {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    IndexUnreadable,
                ));
            }
            let corrupt = index_sidecar(path, ".corrupt");
            if !corrupt.exists() {
                let _ = write_private_file(&corrupt, &raw);
            }
        }
    }
    let arr: Vec<Value> = entries
        .iter()
        .map(|e| {
            let name = e
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| e.path.to_string_lossy().into_owned());
            json!({
                "key": e.key,
                "media": media_json(&e.media),
                "video_id": e.video_id,
                "title": e.title,
                "subtitle": e.subtitle,
                "path": name,
                "bytes": e.bytes,
                "downloaded_at": e.downloaded_at,
            })
        })
        .collect();
    write_private_file(path, Value::Array(arr).to_string().as_bytes())
}

/// Leftovers of interrupted downloads: a `.part` (and its `.part.meta`) not touched for a week
/// will never be resumed, and a `.part.meta` without its `.part` is useless.
fn sweep_stale_parts() {
    sweep_stale_in(
        &downloads_dir(),
        std::time::Duration::from_secs(7 * 24 * 3600),
    );
}

fn sweep_stale_in(dir: &std::path::Path, max_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_part = name.ends_with(".part");
        let is_meta = name.ends_with(".part.meta");
        if !is_part && !is_meta {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > max_age);
        let orphan_meta = is_meta && !path.with_file_name(name.trim_end_matches(".meta")).exists();
        if stale || orphan_meta {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub fn list_downloads() -> Vec<DownloadEntry> {
    let _g = DOWNLOADS_LOCK.lock();
    let dir = downloads_dir();
    if let Ok(mut cache) = DOWNLOADS_CACHE.lock() {
        if let Some(cached) = cache.as_ref() {
            return cached
                .iter()
                .filter(|e| e.path.is_file())
                .cloned()
                .collect();
        }
        // An unreadable index is shown as empty but never cached: once it is fixed it comes back.
        let Ok(mut list) = read_index_checked(&downloads_index_path(), &dir) else {
            dev_log("downloads: the index couldn't be read; left untouched");
            return Vec::new();
        };
        list.sort_by_key(|e| std::cmp::Reverse(e.downloaded_at));
        *cache = Some(list.clone());
        return list;
    }
    let mut list = read_index(&downloads_index_path(), &dir);
    list.sort_by_key(|e| std::cmp::Reverse(e.downloaded_at));
    list
}

/// Whether two titles are one, whichever add-on each was found through: the ids of IMDb and Kitsu
/// mean the same everywhere, another one only to the add-on that gave it.
fn is_same_title(a: &Media, b: &Media) -> bool {
    let shared = a.id.starts_with("tt") || a.id.starts_with("kitsu:");
    a.kind == b.kind && a.id == b.id && (shared || a.addon_url == b.addon_url)
}
pub fn find_download(media: &Media, video_id: &str) -> Option<DownloadEntry> {
    list_downloads()
        .into_iter()
        .find(|e| e.video_id == video_id && is_same_title(&e.media, media) && e.path.is_file())
        // Earlier versions kept a playlist or a web page as a finished film: Play streams instead.
        .filter(|e| read_head(&e.path).is_ok_and(|head| not_a_video(&head).is_none()))
}

/// The downloads not finished yet, in the order they were asked for.
pub fn active_downloads() -> Vec<DownloadProgress> {
    let Ok(g) = ACTIVE_DOWNLOADS.lock() else {
        return Vec::new();
    };
    let mut jobs: Vec<&ActiveJob> = g.iter().flat_map(HashMap::values).collect();
    jobs.sort_by_key(|j| j.spec.order);
    jobs.into_iter().map(|j| j.progress.clone()).collect()
}

pub fn cancel_download(key: &str) {
    let mut part_to_clean = None;
    if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
        if let Some(map) = g.as_mut() {
            // Cancelled or dismissed, the job leaves the list now; its task winds down on its own
            // and (by generation) can no longer touch a job started later for the same title.
            if let Some(job) = map.remove(key) {
                let _ = job.cancel_tx.send(true);
                if matches!(job.progress.state, DownloadState::Failed(_)) {
                    part_to_clean = Some(downloads_dir().join(part_filename(key, &job.spec.url)));
                }
                save_queue(map);
                downloads_changed();
            }
        }
    }
    if let Some(p) = part_to_clean {
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(part_meta_path(&p));
    }
}

/// Retry a failed download, resuming cleanly from its existing `.part` file via HTTP Range.
pub fn retry_download(key: &str) -> Result<()> {
    let spec = {
        let g = ACTIVE_DOWNLOADS
            .lock()
            .map_err(|_| anyhow!("download state busy"))?;
        g.as_ref().and_then(|m| m.get(key)).map(|j| j.spec.clone())
    }
    .context("Download is no longer queued")?;
    start_spec(spec)
}

pub fn remove_download(key: &str) -> Result<()> {
    let _g = DOWNLOADS_LOCK.lock();
    let dir = downloads_dir();
    let mut list = read_index_checked(&downloads_index_path(), &dir)?;
    let target = list.iter().find(|e| e.key == key).map(|e| e.path.clone());
    if let Some(p) = target {
        if let Err(e) = std::fs::remove_file(&p) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e).context(tr!("Couldn't delete the downloaded file"));
            }
        }
    }
    list.retain(|e| e.key != key);
    write_index(&downloads_index_path(), &list)?;
    list.sort_by_key(|e| std::cmp::Reverse(e.downloaded_at));
    if let Ok(mut cache) = DOWNLOADS_CACHE.lock() {
        *cache = Some(list);
    }
    downloads_changed();
    Ok(())
}

/// Start an offline download in the background on the backend Tokio runtime (max 2 concurrent,
/// resumable via HTTP Range + If-Range validator, with automatic preferred-language subtitle caching).
pub fn start_download(
    media: Media,
    video_id: String,
    title: String,
    subtitle: String,
    url: String,
    headers: Vec<(String, String)>,
    filename: Option<String>,
) -> Result<()> {
    start_spec(DownloadSpec {
        key: download_key(&media.key(), &video_id),
        media,
        video_id,
        title,
        subtitle,
        url,
        headers,
        filename,
        order: next_order(),
        generation: 0,
    })
}
/// The place of the next download in the list.
fn next_order() -> u64 {
    static ORDER: AtomicU64 = AtomicU64::new(1);
    ORDER.fetch_add(1, Ordering::Relaxed)
}

fn start_spec(mut spec: DownloadSpec) -> Result<()> {
    let runtime = RUNTIME.get().context("Backend not started")?;
    let key = spec.key.clone();
    let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
    let generation = DOWNLOAD_GENERATION.fetch_add(1, Ordering::Relaxed);
    spec.generation = generation;
    {
        let mut g = ACTIVE_DOWNLOADS
            .lock()
            .map_err(|_| anyhow!("download state busy"))?;
        let map = g.get_or_insert_with(HashMap::new);
        if map.values().any(|j| {
            j.spec.video_id == spec.video_id
                && is_same_title(&j.spec.media, &spec.media)
                && !matches!(j.progress.state, DownloadState::Failed(_))
                && !*j.cancel_tx.borrow()
        }) {
            return Ok(());
        }
        map.insert(
            key.clone(),
            ActiveJob {
                progress: DownloadProgress::of(&spec, DownloadState::Waiting),
                cancel_tx,
                spec: spec.clone(),
                generation,
            },
        );
        save_queue(map);
        downloads_changed();
    }
    let dir = downloads_dir();
    let idx = downloads_index_path();
    let slots = download_slots();
    runtime.spawn(async move {
        // Wait for an earlier (cancelled) job of this title to stop writing its `.part` first.
        let key_turn = tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|&c| c) => None,
            g = key_lock(&spec.key).lock_owned() => Some(g),
        };
        let res = if key_turn.is_none() {
            Err(anyhow!(tr!("Cancelled")))
        } else {
            run_with_retries(
                &dir,
                &idx,
                &mut spec,
                cancel_rx.clone(),
                slots,
                &RETRY_AFTER,
            )
            .await
        };
        if *cancel_rx.borrow() && !superseded(&key, generation) {
            let part = dir.join(part_filename(&key, &spec.url));
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(part_meta_path(&part));
        }
        if res.is_ok() {
            let film = SubtitlesFor {
                name: spec.filename.clone(),
                file: Some(FilmFile::local(
                    dir.join(safe_filename(&spec.key, &spec.url)),
                )),
                ..Default::default()
            };
            if let Ok(subs) = online_subtitles(&spec.media.kind, &spec.video_id, &film).await {
                if let Some(best) = subs.first() {
                    let _ = fetch_subtitle(&best.url).await;
                }
            }
        }
        if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
            if let Some(map) = g.as_mut() {
                // Only this job's own entry: a cancelled job's task must never remove (or fail) a
                // newer one started for the same title.
                let mine = map.get(&key).is_some_and(|j| j.generation == generation);
                if mine {
                    match res {
                        Ok(()) => {
                            map.remove(&key);
                        }
                        Err(e) => {
                            if let Some(job) = map.get_mut(&key) {
                                if *job.cancel_tx.borrow() {
                                    map.remove(&key);
                                } else {
                                    job.progress.state = DownloadState::Failed(format!("{e}"));
                                }
                            }
                        }
                    }
                    save_queue(map);
                    downloads_changed();
                }
            }
        }
    });
    Ok(())
}

/// How long to wait before each new try after the connection failed, while nothing arrives.
const RETRY_AFTER: [Duration; 6] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
];
/// New bytes that make a try count as a success, so the waits start over.
const RETRY_PROGRESS: u64 = 1024 * 1024;

/// [`run_download_to`], going on after an interruption (each time from where the file stopped)
/// and once with a fresh link when the old one is gone. A slot is held only while bytes flow.
async fn run_with_retries(
    dir: &std::path::Path,
    index_path: &std::path::Path,
    spec: &mut DownloadSpec,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    slots: std::sync::Arc<tokio::sync::Semaphore>,
    waits: &[Duration],
) -> Result<()> {
    let mut failures = 0;
    let mut farthest = 0;
    let mut renewed = false;
    loop {
        let permit = tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|&c| c) => anyhow::bail!(tr!("Cancelled")),
            p = slots.clone().acquire_owned() => p.ok(),
        };
        set_state(&spec.key, spec.generation, DownloadState::Running);
        let Err(e) = run_download_to(dir, index_path, spec.clone(), cancel_rx.clone()).await else {
            return Ok(());
        };
        drop(permit);
        match e.downcast_ref::<Stop>() {
            Some(Stop::Interrupted(_)) => {}
            Some(Stop::LinkGone(_)) if !renewed => {
                renewed = true;
                if renew_link(dir, spec).await {
                    continue;
                }
                return Err(e);
            }
            _ => return Err(e),
        }
        // Only a file that can go on counts: a host that always starts over from the first byte
        // must not be asked for the same gigabytes for ever.
        let part = dir.join(part_filename(&spec.key, &spec.url));
        let reached = std::fs::metadata(&part).map_or(0, |m| m.len());
        if reached >= farthest + RETRY_PROGRESS && read_part_validator(&part).is_some() {
            failures = 0;
            farthest = reached;
        }
        let Some(wait) = waits.get(failures) else {
            return Err(e);
        };
        failures += 1;
        set_state(&spec.key, spec.generation, DownloadState::Waiting);
        tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|&c| c) => anyhow::bail!(tr!("Cancelled")),
            () = tokio::time::sleep(*wait) => {}
        }
    }
}

/// Ask the add-ons again for the file `spec` was downloading: a link can expire during a long
/// download or while the app was closed. Only the very same file name will do, so the viewer never
/// gets another release than the one they chose.
async fn renew_link(dir: &std::path::Path, spec: &mut DownloadSpec) -> bool {
    let Some(name) = spec.filename.clone().filter(|n| !n.trim().is_empty()) else {
        return false;
    };
    let Ok((found, _)) = sources(&spec.media.kind, &spec.video_id).await else {
        return false;
    };
    let fresh = found
        .into_iter()
        .find(|s| s.kind == SourceKind::Direct && s.filename == name && s.url != spec.url);
    let Some(fresh) = fresh else { return false };
    adopt_link(dir, spec, fresh.url, fresh.headers);
    true
}

/// Go on with another link to the same file. What was downloaded so far moves along; the host's
/// validator decides whether it is still good.
fn adopt_link(
    dir: &std::path::Path,
    spec: &mut DownloadSpec,
    url: String,
    headers: Vec<(String, String)>,
) {
    let old = dir.join(part_filename(&spec.key, &spec.url));
    let new = dir.join(part_filename(&spec.key, &url));
    if std::fs::rename(&old, &new).is_ok() {
        let _ = std::fs::rename(part_meta_path(&old), part_meta_path(&new));
    }
    spec.url = url;
    spec.headers = headers;
    if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
        if let Some(map) = g.as_mut() {
            if let Some(job) = map
                .get_mut(&spec.key)
                .filter(|j| j.generation == spec.generation)
            {
                job.spec = spec.clone();
                save_queue(map);
            }
        }
    }
}

#[derive(Clone)]
struct DownloadSpec {
    key: String,
    media: Media,
    video_id: String,
    title: String,
    subtitle: String,
    url: String,
    headers: Vec<(String, String)>,
    filename: Option<String>,
    /// Its place in the list, which a new try does not change.
    order: u64,
    /// The generation of the job this spec runs for (0 outside a queued job).
    generation: u64,
}

fn dl_same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// One client for every download: connections and TLS sessions are reused, and nothing is built
/// per job. Redirects are followed by hand (`send_download_request`) so each hop is checked.
static DOWNLOAD_HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    veylo_http::client()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(2)
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .expect("download http client")
});

/// A host on this device or in its home network.
pub(super) fn is_local_host(url: &url::Url) -> bool {
    veylo_http::place_of(url) != veylo_http::Place::Public
}

/// A redirect may not downgrade HTTPS to plain HTTP, nor send a download that started on a public
/// HTTPS host to this device or the local network.
fn check_download_redirect(origin: &url::Url, next: &url::Url) -> Result<()> {
    anyhow::ensure!(
        matches!(next.scheme(), "http" | "https"),
        tr!("Download redirected to an unsupported address")
    );
    anyhow::ensure!(
        next.username().is_empty() && next.password().is_none(),
        tr!("Download redirected to an unsupported address")
    );
    if origin.scheme() == "https" {
        anyhow::ensure!(
            next.scheme() == "https",
            tr!("Download redirect left HTTPS")
        );
        anyhow::ensure!(
            is_local_host(origin) || !is_local_host(next),
            tr!("Download redirected to a local address")
        );
    }
    Ok(())
}

/// Follow up to 5 redirects while stripping request headers whenever a redirect leaves the origin.
async fn send_download_request(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    resume_from: u64,
    if_range: Option<&str>,
) -> Result<reqwest::Response> {
    let origin = url::Url::parse(url).context(tr!("Invalid download URL"))?;
    let mut current = origin.clone();
    for _ in 0..=5 {
        let mut req = client.get(current.clone());
        if dl_same_origin(&origin, &current) {
            for (k, v) in headers {
                req = req.header(k, v);
            }
        }
        if resume_from > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
            if let Some(val) = if_range {
                req = req.header(reqwest::header::IF_RANGE, val);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|_| Stop::Interrupted(tr!("Could not reach the download source").into()))?;
        if resp.status().is_redirection() {
            if let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                let next = current.join(loc).context(tr!("Invalid redirect URL"))?;
                check_download_redirect(&origin, &next)?;
                // A debrid service's clip in the film's place: while it is still fetching the file
                // it is asked again, like a host that does not answer.
                if let Some(notice) = rustmedia_media_proxy::debrid_status_clip(&next) {
                    let why = no_source_message(Some(notice));
                    anyhow::ensure!(notice == "downloading", why);
                    return Err(Stop::Interrupted(why.into()).into());
                }
                current = next;
                continue;
            }
        }
        return Ok(resp);
    }
    anyhow::bail!(tr!("Too many redirects"))
}

async fn run_download_to(
    dir: &std::path::Path,
    index_path: &std::path::Path,
    spec: DownloadSpec,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let DownloadSpec {
        key,
        media,
        video_id,
        title,
        subtitle,
        url,
        headers,
        generation,
        ..
    } = spec;
    let cleanup_part = |part: &std::path::Path| {
        if !superseded(&key, generation) {
            let _ = std::fs::remove_file(part);
            let _ = std::fs::remove_file(part_meta_path(part));
        }
    };
    std::fs::create_dir_all(dir)?;
    let final_path = dir.join(safe_filename(&key, &url));
    let part_path = dir.join(part_filename(&key, &url));
    let stored_validator = read_part_validator(&part_path);
    // Only attempt resume when we have BOTH an existing partial file AND a stored strong validator.
    let existing = if stored_validator.is_some() {
        std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    let client = &*DOWNLOAD_HTTP;
    let mut resp = tokio::select! {
        biased;
        _ = cancel_rx.wait_for(|&c| c) => anyhow::bail!(tr!("Cancelled")),
        r = send_download_request(client, &url, &headers, existing, stored_validator.as_deref()) => r?,
    };
    // Verify Content-Range starts at `existing` and covers through EOF on 206 so a server returning
    // a different object or partial slice never corrupts `.part`.
    let content_range = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range);
    let (resumed, mut written, range_total) =
        if existing > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            // Require a known total and an end offset reaching EOF (`end + 1 == total`) so a bounded
            // `206` slice with an unknown total (`/*`) can never be published as a complete file.
            // The object must be the one the partial file came from: its validator (ETag, else
            // Last-Modified) has to equal the stored one, even though If-Range asked for that.
            let same_object =
                extract_strong_validator(resp.headers()).as_deref() == stored_validator.as_deref();
            let valid_resume = same_object
                && match content_range {
                    Some((start, end, Some(total))) => {
                        start == existing && end.checked_add(1) == Some(total)
                    }
                    _ => false,
                };
            if valid_resume {
                let total = content_range.and_then(|(_, _, t)| t);
                (true, existing, total)
            } else {
                // Mismatched range or partial slice; restart cleanly from byte 0.
                resp = tokio::select! {
                    biased;
                    _ = cancel_rx.wait_for(|&c| c) => anyhow::bail!(tr!("Cancelled")),
                    r = send_download_request(client, &url, &headers, 0, None) => r?,
                };
                (false, 0u64, None)
            }
        } else if existing > 0 && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            resp = tokio::select! {
                biased;
                _ = cancel_rx.wait_for(|&c| c) => anyhow::bail!(tr!("Cancelled")),
                r = send_download_request(client, &url, &headers, 0, None) => r?,
            };
            (false, 0u64, None)
        } else {
            (false, 0u64, None)
        };
    match resp.status().as_u16() {
        status @ (401 | 403 | 404 | 410) => return Err(Stop::LinkGone(status).into()),
        status @ (408 | 429 | 500..=599) => {
            let why = tr!("The download source is not answering (HTTP {status})");
            return Err(Stop::Interrupted(why).into());
        }
        status if resp.status().is_client_error() => {
            anyhow::bail!(tr!("Download failed (HTTP {status})"))
        }
        _ => {}
    }
    // Fresh requests must receive a full 200 OK body, never a partial 206 slice.
    if !resumed && resp.status() != reqwest::StatusCode::OK {
        anyhow::bail!(tr!(
            "Download source returned partial or unexpected status (HTTP {})",
            resp.status().as_u16()
        ));
    }
    let validator = extract_strong_validator(resp.headers());
    let total = range_total.or_else(|| {
        resp.content_length().map(|len| {
            if resumed {
                len.saturating_add(existing)
            } else {
                len
            }
        })
    });
    if let Some(total) = total {
        // A new start gives back what the old partial file holds.
        let reused = if resumed {
            0
        } else {
            std::fs::metadata(&part_path).map_or(0, |m| m.len())
        };
        let free = free_space(dir).map(|free| {
            free.saturating_add(reused)
                .saturating_sub(promised_bytes(&key))
        });
        check_space(total.saturating_sub(written), free)?;
    }
    if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
        if let Some(job) = g
            .as_mut()
            .and_then(|m| m.get_mut(&key))
            .filter(|j| j.generation == generation)
        {
            job.progress.downloaded = written;
            job.progress.total = total;
        }
    }
    let mut file = if resumed {
        tokio::fs::OpenOptions::new()
            .write(true)
            .append(true)
            .open(&part_path)
            .await?
    } else {
        // Invalidate the old sidecar, truncate `.part`, then record the new validator so a crash
        // between steps can never pair old bytes with the new object's validator.
        write_part_validator(&part_path, None);
        let f = tokio::fs::File::create(&part_path).await?;
        write_part_validator(&part_path, validator.as_deref());
        f
    };
    use tokio::io::AsyncWriteExt;
    let mut last_update = std::time::Instant::now();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel_rx.wait_for(|&c| c) => {
                drop(file);
                cleanup_part(&part_path);
                anyhow::bail!(tr!("Cancelled"));
            }
            c = resp.chunk() => c.map_err(|_| Stop::Interrupted(tr!("Connection interrupted").into()))?,
        };
        let Some(chunk) = next else { break };
        if let Err(e) = file.write_all(&chunk).await {
            return Err(write_failed(e, &part_path));
        }
        written = written.saturating_add(chunk.len() as u64);
        if last_update.elapsed() >= Duration::from_millis(250) {
            last_update = std::time::Instant::now();
            if let Ok(mut g) = ACTIVE_DOWNLOADS.lock() {
                if let Some(job) = g
                    .as_mut()
                    .and_then(|m| m.get_mut(&key))
                    .filter(|j| j.generation == generation)
                {
                    job.progress.downloaded = written;
                }
            }
        }
    }
    // The bytes are on disk before the file takes its final name and the index points at it.
    let kept = match file.flush().await {
        Ok(()) => file.sync_all().await,
        Err(e) => Err(e),
    };
    drop(file);
    kept.map_err(|e| write_failed(e, &part_path))?;
    if *cancel_rx.borrow() {
        cleanup_part(&part_path);
        anyhow::bail!(tr!("Cancelled"));
    }
    anyhow::ensure!(written > 0, tr!("Download returned no data"));
    if let Some(expected) = total {
        anyhow::ensure!(
            written == expected,
            tr!("Download size mismatch ({written}/{expected} bytes)")
        );
        // Counted on disk too: a second Veylo on this folder may have written to it as well.
        let on_disk = std::fs::metadata(&part_path)?.len();
        if on_disk != expected {
            cleanup_part(&part_path);
            anyhow::bail!(tr!("Download size mismatch ({on_disk}/{expected} bytes)"));
        }
    }
    if let Some(why) = not_a_video(&read_head(&part_path)?) {
        cleanup_part(&part_path);
        anyhow::bail!(why);
    }
    let _g = DOWNLOADS_LOCK.lock();
    // An unreadable index is never replaced by a list holding only this download: the finished
    // `.part` stays where it is until the index can be read again.
    let mut list = read_index_checked(index_path, dir)?;
    let old_path = list.iter().find(|e| e.key == key).map(|e| e.path.clone());
    std::fs::rename(&part_path, &final_path)?;
    list.retain(|e| e.key != key);
    list.push(DownloadEntry {
        key,
        media,
        video_id,
        title,
        subtitle,
        path: final_path.clone(),
        bytes: written,
        downloaded_at: now_secs(),
    });
    if let Err(e) = write_index(index_path, &list) {
        let _ = std::fs::rename(&final_path, &part_path);
        return Err(e).context(tr!("Couldn't save the downloads index"));
    }
    let _ = std::fs::remove_file(part_meta_path(&part_path));
    if let Some(old) = old_path {
        if old != final_path {
            let _ = std::fs::remove_file(old);
        }
    }
    if BACKEND.get().is_some() && index_path == downloads_index_path() {
        list.sort_by_key(|e| std::cmp::Reverse(e.downloaded_at));
        if let Ok(mut cache) = DOWNLOADS_CACHE.lock() {
            *cache = Some(list);
        }
        downloads_changed();
    }
    Ok(())
}

/// One test at a time on the shared test store's downloads, starting from an empty list.
#[cfg(test)]
pub(crate) fn downloads_test_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    *DOWNLOADS_CACHE.lock().unwrap() = None;
    let _ = std::fs::remove_file(downloads_index_path());
    let _ = std::fs::remove_file(index_sidecar(&downloads_index_path(), ".bak"));
    turn
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// What a test server says to one request.
    type Answer = Box<dyn Fn(&str) -> Vec<u8> + Send>;

    /// Answers one connection after the other with `answer(request)`, then closes it.
    fn serve(answers: Vec<Answer>) -> (std::net::SocketAddr, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for answer in answers {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                let _ = sock.write_all(&answer(&request));
                // Closed at once, Windows may reset the connection and the answer is lost with
                // it: wait until the other side has it all.
                let _ = sock.shutdown(std::net::Shutdown::Write);
                let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                while matches!(sock.read(&mut buf), Ok(n) if n > 0) {}
                asked.push(request);
            }
            asked
        });
        (addr, server)
    }

    /// The answer to `request` for `film` from its Range on, cut off after `sends` bytes.
    fn film_answer(film: &[u8], request: &str, sends: usize) -> Vec<u8> {
        let from = request
            .split("range: bytes=")
            .nth(1)
            .and_then(|r| r.split('-').next())
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        let (status, range) = if from > 0 {
            let end = film.len() - 1;
            let range = format!("Content-Range: bytes {from}-{end}/{}\r\n", film.len());
            ("206 Partial Content", range)
        } else {
            ("200 OK", String::new())
        };
        let rest = &film[from..];
        let mut out = format!(
            "HTTP/1.1 {status}\r\nETag: \"v1\"\r\n{range}Content-Length: {}\r\nConnection: close\r\n\r\n",
            rest.len()
        )
        .into_bytes();
        out.extend_from_slice(&rest[..sends.min(rest.len())]);
        out
    }

    fn spec_for(id: &str, url: String) -> DownloadSpec {
        let media = Media::from_json(
            &json!({"id": id, "type": "movie", "name": "Film"}),
            "https://catalog.invalid/manifest.json",
        )
        .unwrap();
        DownloadSpec {
            key: download_key(&media.key(), id),
            media,
            video_id: id.into(),
            title: "Film".into(),
            subtitle: "2020".into(),
            url,
            headers: vec![("X-Test".into(), "1".into())],
            filename: Some("Film.2020.mkv".into()),
            order: 0,
            generation: 0,
        }
    }

    fn quick(
        dir: &std::path::Path,
        spec: &mut DownloadSpec,
        waits: &[Duration],
    ) -> Result<Vec<DownloadEntry>> {
        let files = dir.join("files");
        let idx = dir.join("downloads.json");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let done = rt.block_on(run_with_retries(&files, &idx, spec, rx, slots, waits));
        done.map(|()| read_index(&idx, &files))
    }

    fn files_in(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir.join("files")).map_or(0, |d| d.count())
    }

    #[test]
    fn a_playlist_or_a_web_page_is_never_kept_as_a_film() {
        for (body, says) in [
            (&b"#EXTM3U\n#EXT-X-TARGETDURATION:6\n"[..], "streams only"),
            (
                b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\n<MPD type=\"static\">",
                "streams only",
            ),
            (b"\n<!DOCTYPE html><title>Sorry</title>", "web page"),
            (b"{\"error\":\"not found\"}", "web page"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (addr, server) = serve(vec![Box::new(|_: &str| film_answer(body, "", 9999))]);
            let mut spec = spec_for("tt1", format!("http://{addr}/watch"));
            let e = quick(dir.path(), &mut spec, &[]).unwrap_err().to_string();
            assert!(e.contains(says), "{e}");
            assert_eq!(files_in(dir.path()), 0, "nothing stays on the disk");
            server.join().unwrap();
        }
        // The first bytes of real containers.
        for head in [
            &b"\x1A\x45\xDF\xA3\x01"[..],
            b"\0\0\0\x20ftypisom",
            b"G@\0\x10",
            b"RIFF\0\0\0\0AVI ",
        ] {
            assert_eq!(not_a_video(head), None);
        }
    }

    #[test]
    fn a_dropped_connection_goes_on_by_itself() {
        let film: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let (a, b) = (film.clone(), film.clone());
        let (addr, server) = serve(vec![
            Box::new(move |r| film_answer(&a, r, 20_000)),
            Box::new(|_| b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n".to_vec()),
            Box::new(move |r| film_answer(&b, r, usize::MAX)),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec_for("tt1", format!("http://{addr}/film.mkv"));
        let soon = [Duration::from_millis(5); 2];
        let list = quick(dir.path(), &mut spec, &soon).unwrap();
        assert_eq!(std::fs::read(&list[0].path).unwrap(), film);
        let asked = server.join().unwrap();
        assert!(asked[2].contains("range: bytes=20000-"), "{}", asked[2]);
        // Nobody answers any more: the last wait passes and the reason is given.
        let e = quick(dir.path(), &mut spec, &soon).unwrap_err();
        assert_eq!(e.to_string(), "Could not reach the download source");
    }

    /// A debrid service that has yet to fetch the file leads to a clip of its own.
    #[test]
    fn a_notice_is_never_kept_as_the_film() {
        let film: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let to = |clip: &str| {
            let to = format!("HTTP/1.1 302 Found\r\nLocation: /videos/{clip}.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            Box::new(move |_: &str| to.clone().into_bytes()) as Answer
        };
        let (a, b) = (film.clone(), film.clone());
        let (addr, server) = serve(vec![
            Box::new(move |r| film_answer(&a, r, 20_000)),
            to("downloading_v2"),
            Box::new(move |r| film_answer(&b, r, usize::MAX)),
            to("failed_access_v2"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec_for("tt1", format!("http://{addr}/film.mkv"));
        let soon = [Duration::from_millis(5); 2];
        let list = quick(dir.path(), &mut spec, &soon).unwrap();
        assert_eq!(std::fs::read(&list[0].path).unwrap(), film);
        let e = quick(dir.path(), &mut spec, &soon).unwrap_err().to_string();
        assert!(e.contains("could not provide the file"), "{e}");
        let asked = server.join().unwrap();
        assert!(asked[2].contains("range: bytes=20000-"), "{}", asked[2]);
    }

    #[test]
    fn a_fresh_link_goes_on_with_the_same_file() {
        let film: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let f = film.clone();
        let (addr, server) = serve(vec![
            Box::new(|_| b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()),
            Box::new(move |r| film_answer(&f, r, usize::MAX)),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        // No file name to find it again by: the reason is given at once.
        let mut spec = spec_for("tt1", format!("http://{addr}/old.mkv"));
        spec.filename = None;
        let part = files.join(part_filename(&spec.key, &spec.url));
        std::fs::write(&part, &film[..30_000]).unwrap();
        write_part_validator(&part, Some("\"v1\""));
        let e = quick(dir.path(), &mut spec, &[]).unwrap_err().to_string();
        assert!(e.contains("no longer works (HTTP 403)"), "{e}");
        assert!(part.exists(), "what arrived is kept for a retry");
        adopt_link(&files, &mut spec, format!("http://{addr}/new.mkv"), vec![]);
        let list = quick(dir.path(), &mut spec, &[]).unwrap();
        assert_eq!(std::fs::read(&list[0].path).unwrap(), film);
        assert!(server.join().unwrap()[1].contains("range: bytes=30000-"));
    }

    #[test]
    fn a_download_that_does_not_fit_is_refused_before_it_starts() {
        assert!(check_space(5_000_000_000, Some(6_000_000_000)).is_ok());
        assert!(check_space(5_000_000_000, None).is_ok());
        let e = check_space(5_000_000_000, Some(5_100_000_000)).unwrap_err();
        assert_eq!(e.to_string(), "Not enough space: needs 5.0 GB, 5.1 GB free");
        let (addr, server) = serve(vec![Box::new(|_| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 900000000000000000\r\n\r\nvideo".to_vec()
        })]);
        let dir = tempfile::tempdir().unwrap();
        let mut spec = spec_for("tt1", format!("http://{addr}/film.mkv"));
        let e = quick(dir.path(), &mut spec, &[]).unwrap_err().to_string();
        assert!(e.starts_with("Not enough space"), "{e}");
        assert_eq!(files_in(dir.path()), 0);
        server.join().unwrap();
        // A disk that filled up all the same is given back.
        let part = dir.path().join("x.part");
        std::fs::write(&part, b"video").unwrap();
        write_failed(std::io::ErrorKind::StorageFull.into(), &part);
        assert!(!part.exists());
    }

    #[test]
    fn unfinished_downloads_come_back_after_a_restart() {
        crate::init_test_backend();
        let _turn = downloads_test_turn();
        let film: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let f = film.clone();
        let (addr, server) = serve(vec![Box::new(move |r| film_answer(&f, r, usize::MAX))]);
        let job = |id: &str, state: DownloadState| {
            let spec = spec_for(id, format!("http://{addr}/{id}.mkv"));
            let part = downloads_dir().join(part_filename(&spec.key, &spec.url));
            std::fs::create_dir_all(downloads_dir()).unwrap();
            std::fs::write(&part, &film[..30_000]).unwrap();
            write_part_validator(&part, Some("\"v1\""));
            let job = ActiveJob {
                progress: DownloadProgress::of(&spec, state),
                cancel_tx: tokio::sync::watch::channel(false).0,
                spec,
                generation: 1,
            };
            (job, part)
        };
        // What the last run left: one download under way, one that had failed.
        let (running, _) = job("restart:1", DownloadState::Running);
        let (failed, failed_part) = job("restart:2", DownloadState::Failed("Why".into()));
        let queue = queue_path(&backend().data_dir);
        std::fs::write(
            &queue,
            queue_json([&running, &failed].into_iter()).to_string(),
        )
        .unwrap();
        resume_downloads();
        let listed = |key: &str| active_downloads().into_iter().find(|d| d.key == key);
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while find_download(&running.spec.media, "restart:1").is_none()
            || listed(&running.spec.key).is_some()
            || listed(&failed.spec.key).is_none()
        {
            assert!(std::time::Instant::now() < until, "not brought back");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(server.join().unwrap()[0].contains("range: bytes=30000-"));
        let row = listed(&failed.spec.key).unwrap();
        assert_eq!(row.state, DownloadState::Failed("Why".into()));
        // Dismissed: the row, its file and its place in the queue go.
        cancel_download(&failed.spec.key);
        assert!(listed(&failed.spec.key).is_none() && !failed_part.exists());
        flush_writes();
        let left = read_queue(&std::fs::read_to_string(&queue).unwrap());
        assert!(!left.iter().any(|(s, _)| s.video_id.starts_with("restart")));
        // A web page an earlier version kept as a film is not played.
        let entry = find_download(&running.spec.media, "restart:1").unwrap();
        // The same film, opened from another add-on's shelf.
        let elsewhere = Media {
            addon_url: "https://another.invalid/manifest.json".into(),
            ..running.spec.media.clone()
        };
        let shared = elsewhere.id.starts_with("tt");
        assert_eq!(find_download(&elsewhere, "restart:1").is_some(), shared);
        std::fs::write(&entry.path, b"<!doctype html>").unwrap();
        assert!(find_download(&running.spec.media, "restart:1").is_none());
    }

    #[test]
    fn offline_download_streams_to_disk_and_updates_index() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = vec![0x42u8; 32_768];
        let expected = payload.clone();
        let srv = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            let hdr = format!("HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
            let _ = sock.write_all(hdr.as_bytes());
            let _ = sock.write_all(&payload);
        });
        let dir = std::env::temp_dir().join(format!("veylo-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files_dir = dir.join("files");
        let idx = dir.join("downloads.json");
        let media = Media::from_json(
            &json!({"id":"tt1375666","type":"movie","name":"Inception"}),
            CINEMETA,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (_tx, rx) = tokio::sync::watch::channel(false);
            run_download_to(
                &files_dir,
                &idx,
                DownloadSpec {
                    key: download_key(&media.key(), "tt1375666"),
                    media: media.clone(),
                    video_id: "tt1375666".into(),
                    title: "Inception".into(),
                    subtitle: "1080p".into(),
                    url: format!("http://{addr}/inception.mkv"),
                    headers: vec![],
                    filename: Some("Inception.2010.1080p.mkv".into()),
                    order: 0,
                    generation: 0,
                },
                rx,
            )
            .await
            .unwrap();
        });
        let _ = srv.join();
        let list = read_index(&idx, &files_dir);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Inception");
        assert_eq!(list[0].bytes, 32_768);
        assert_eq!(std::fs::read(&list[0].path).unwrap(), expected);
        // Paths outside the managed directory must be rejected by read_index.
        let outside = dir.join("outside.mkv");
        std::fs::write(&outside, b"secret").unwrap();
        assert!(safe_managed_path(&files_dir, &outside.to_string_lossy()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sample_entry(dir: &std::path::Path) -> DownloadEntry {
        let media = Media::from_json(
            &json!({"id":"tt1375666","type":"movie","name":"Inception"}),
            CINEMETA,
        )
        .unwrap();
        let path = dir.join("film.mkv");
        std::fs::write(&path, b"video").unwrap();
        DownloadEntry {
            key: download_key(&media.key(), "tt1375666"),
            media,
            video_id: "tt1375666".into(),
            title: "Inception".into(),
            subtitle: "1080p".into(),
            path,
            bytes: 5,
            downloaded_at: 1,
        }
    }

    #[test]
    fn unparsable_index_is_never_replaced_by_an_empty_list() {
        let dir = std::env::temp_dir().join(format!("veylo-dl-index-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = dir.join("files");
        std::fs::create_dir_all(&files).unwrap();
        let idx = dir.join("downloads.json");
        let entry = sample_entry(&files);
        // A good index, then a second write keeps the first as the backup.
        write_index(&idx, std::slice::from_ref(&entry)).unwrap();
        write_index(&idx, std::slice::from_ref(&entry)).unwrap();
        assert!(index_sidecar(&idx, ".bak").exists());
        // Corrupt the index: reading falls back to the backup instead of reporting no downloads.
        std::fs::write(&idx, b"{ not json").unwrap();
        assert_eq!(read_index_checked(&idx, &files).unwrap().len(), 1);
        // No backup and an unparsable index: an error, and an empty write is refused untouched.
        std::fs::remove_file(index_sidecar(&idx, ".bak")).unwrap();
        assert!(read_index_checked(&idx, &files).is_err());
        assert!(write_index(&idx, &[]).is_err());
        assert_eq!(std::fs::read(&idx).unwrap(), b"{ not json");
        // A missing index is simply empty.
        std::fs::remove_file(&idx).unwrap();
        assert!(read_index_checked(&idx, &files).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_removes_only_stale_parts_and_orphan_meta() {
        let dir = std::env::temp_dir().join(format!("veylo-dl-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.part"), b"x").unwrap();
        std::fs::write(dir.join("a.part.meta"), b"{}").unwrap();
        std::fs::write(dir.join("b.part.meta"), b"{}").unwrap();
        std::fs::write(dir.join("film.mkv"), b"video").unwrap();
        // Nothing is a week old: only the meta without its part goes.
        sweep_stale_in(&dir, std::time::Duration::from_secs(7 * 24 * 3600));
        assert!(dir.join("a.part").exists() && dir.join("a.part.meta").exists());
        assert!(!dir.join("b.part.meta").exists());
        // With a zero max age every part is stale; finished files are never touched.
        std::thread::sleep(std::time::Duration::from_millis(20));
        sweep_stale_in(&dir, std::time::Duration::from_millis(1));
        assert!(!dir.join("a.part").exists() && !dir.join("a.part.meta").exists());
        assert!(dir.join("film.mkv").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stopping_job_never_touches_a_newer_one() {
        let key = "series|tt1|gen-test".to_owned();
        let (tx, _rx) = tokio::sync::watch::channel(false);
        let media =
            Media::from_json(&json!({"id":"tt1","type":"movie","name":"A"}), CINEMETA).unwrap();
        let spec = DownloadSpec {
            key: key.clone(),
            media,
            video_id: "v".into(),
            title: "A".into(),
            subtitle: String::new(),
            url: "https://x.invalid/a.mkv".into(),
            headers: vec![],
            filename: None,
            order: 0,
            generation: 7,
        };
        ACTIVE_DOWNLOADS
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(
                key.clone(),
                ActiveJob {
                    progress: DownloadProgress::of(&spec, DownloadState::Running),
                    cancel_tx: tx,
                    spec,
                    generation: 7,
                },
            );
        assert!(
            superseded(&key, 6),
            "an older generation is superseded by the one in the list"
        );
        assert!(!superseded(&key, 7));
        assert!(!superseded("nobody", 1));
        cancel_download(&key);
        assert!(
            !active_downloads().iter().any(|d| d.key == key),
            "a cancelled job leaves the list at once"
        );
    }

    #[test]
    fn redirects_never_downgrade_https_or_reach_local_hosts() {
        let url = |s: &str| url::Url::parse(s).unwrap();
        let public = url("https://cdn.example.com/film.mkv");
        assert!(
            check_download_redirect(&public, &url("https://edge.example.net/film.mkv")).is_ok()
        );
        for bad in [
            "http://edge.example.net/film.mkv",
            "https://127.0.0.1/film.mkv",
            "https://localhost:8080/film.mkv",
            "https://192.168.1.20/film.mkv",
            "https://10.0.0.5/film.mkv",
            "https://[::1]/film.mkv",
            "https://[fd00::1]/film.mkv",
            "https://[::ffff:192.168.0.1]/film.mkv",
            "https://nas.local/film.mkv",
            "file:///etc/passwd",
        ] {
            assert!(
                check_download_redirect(&public, &url(bad)).is_err(),
                "{bad}"
            );
        }
        // A download that starts on the local network (a home media server) may stay there.
        let lan = url("https://192.168.1.20/film.mkv");
        assert!(check_download_redirect(&lan, &url("https://192.168.1.21/film.mkv")).is_ok());
        // Plain HTTP sources were already plain: their redirects are not a downgrade.
        let plain = url("http://cdn.example.com/film.mkv");
        assert!(check_download_redirect(&plain, &url("http://edge.example.net/film.mkv")).is_ok());
    }

    #[test]
    fn offline_download_resumes_existing_part_via_http_range() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
        let expected = payload.clone();
        let srv = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(
                req.contains("range: bytes=4096-") || req.contains("Range: bytes=4096-"),
                "expected Range header: {req}"
            );
            assert!(
                req.to_ascii_lowercase().contains("if-range: \"etag-v1\""),
                "expected If-Range header: {req}"
            );
            let rest = &payload[4096..];
            let hdr = format!(
                "HTTP/1.1 206 Partial Content\r\nETag: \"etag-v1\"\r\nContent-Range: bytes 4096-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len() - 1, payload.len(), rest.len()
            );
            let _ = sock.write_all(hdr.as_bytes());
            let _ = sock.write_all(rest);
        });
        let dir = std::env::temp_dir().join(format!("veylo-dl-resume-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files_dir = dir.join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let idx = dir.join("downloads.json");
        let media = Media::from_json(
            &json!({"id":"tt1375666","type":"movie","name":"Inception"}),
            CINEMETA,
        )
        .unwrap();
        let key = download_key(&media.key(), "tt1375666");
        let url = format!("http://{addr}/inception.mkv");
        let part_path = files_dir.join(part_filename(&key, &url));
        std::fs::write(&part_path, &expected[..4096]).unwrap();
        write_part_validator(&part_path, Some("\"etag-v1\""));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (_tx, rx) = tokio::sync::watch::channel(false);
            run_download_to(
                &files_dir,
                &idx,
                DownloadSpec {
                    key,
                    media: media.clone(),
                    video_id: "tt1375666".into(),
                    title: "Inception".into(),
                    subtitle: "1080p".into(),
                    url,
                    headers: vec![],
                    filename: None,
                    order: 0,
                    generation: 0,
                },
                rx,
            )
            .await
            .unwrap();
        });
        let _ = srv.join();
        let list = read_index(&idx, &files_dir);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].bytes, expected.len() as u64);
        assert_eq!(std::fs::read(&list[0].path).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
