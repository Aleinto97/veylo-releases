//! Local title embeddings (bge-small-en-v1.5). Inference never calls an AI service or exposes
//! provider URLs or credentials. One bounded CPU session is shared by background checks on every platform.
use crate::{
    backend::{self, Media},
    picks_metadata::clean,
};
use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ort::{session::Session, value::Tensor};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
    time::Duration,
};
use tokenizers::{EncodeOptions, Tokenizer};

// Changing the model, input construction or normalization requires a new version.
pub const MODEL_VERSION: &str = "bge-small-en-v1.5-int8-ea104dac-v1";
/// Learned taste vectors live in this embedding space; a new space invalidates them.
pub const SPACE_VERSION: &str = "bge-small-en-v1.5-v1";
pub const DIM: usize = 384;
const MAX_TOKENS: usize = 256;
const HEAD_TOKENS: usize = 32;
const MAX_ENTRIES: usize = 4096;
/// Typed queries kept beside the pinned mood anchors.
const MAX_QUERIES: usize = 256;
/// The store is a file of up to 5 MB, written whole: once nothing new has come for so long, and
/// in a run without an end now and then.
const SAVE_QUIET: Duration = Duration::from_secs(15);
const SAVE_MOST: Duration = Duration::from_secs(120);
/// The model (some 70 MB in memory) goes after so long without work.
const IDLE: Duration = Duration::from_secs(60);
const CACHE_FILE: &str = "picks-embeddings-v1.json";
/// Shared: what is asked for all the time is not copied each time.
pub type Vector = Arc<[f32]>;

/// What the embedding store may hold. Titles are the bulk and are evicted by recency of use;
/// queries (mood anchors and what was typed) live in a map of their own, so a long run of
/// titles can never push a mood anchor out.
struct Stored {
    vector: Vector,
    used: AtomicU64,
}
/// Logical clock for recency: higher is more recently stored or looked up.
static CLOCK: AtomicU64 = AtomicU64::new(1);
fn tick() -> u64 {
    CLOCK.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
struct Cache {
    map: BTreeMap<String, Stored>,
    queries: BTreeMap<String, Stored>,
}
impl Cache {
    fn is_query(key: &str) -> bool {
        key.contains("-q-")
    }
    fn get(&self, key: &str) -> Option<&Vector> {
        let found = if Self::is_query(key) {
            self.queries.get(key)
        } else {
            self.map.get(key)
        };
        // A lookup counts as use: what Picks keeps asking about is what stays.
        found.map(|s| {
            s.used.store(tick(), Ordering::Relaxed);
            &s.vector
        })
    }
    fn contains_key(&self, key: &str) -> bool {
        if Self::is_query(key) {
            self.queries.contains_key(key)
        } else {
            self.map.contains_key(key)
        }
    }
    fn insert(&mut self, key: String, vector: Vector) {
        let stored = Stored {
            vector,
            used: AtomicU64::new(tick()),
        };
        if Self::is_query(&key) {
            self.queries.insert(key, stored);
            while self.queries.len() > MAX_QUERIES {
                // The mood words stay pinned; only other queries make way for new ones.
                let oldest = self
                    .queries
                    .iter()
                    .filter(|(k, _)| !pinned(k))
                    .min_by_key(|(_, s)| s.used.load(Ordering::Relaxed))
                    .map(|(k, _)| k.clone());
                let Some(oldest) = oldest else { break };
                self.queries.remove(&oldest);
            }
        } else {
            self.map.insert(key, stored);
            while self.map.len() > MAX_ENTRIES {
                let Some(oldest) = self
                    .map
                    .iter()
                    .min_by_key(|(_, s)| s.used.load(Ordering::Relaxed))
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                self.map.remove(&oldest);
            }
        }
    }
    /// Titles and queries, each the least recently used first: what a save writes, taken in a
    /// moment so that nobody waits for the writing.
    fn copy(&self) -> [Vec<(String, Vector)>; 2] {
        [&self.map, &self.queries].map(|map| {
            let mut all: Vec<(u64, &String, &Vector)> = map
                .iter()
                .map(|(k, s)| (s.used.load(Ordering::Relaxed), k, &s.vector))
                .collect();
            all.sort_by_key(|(used, ..)| *used);
            all.into_iter()
                .map(|(_, k, v)| (k.clone(), v.clone()))
                .collect()
        })
    }
}
fn encode([titles, queries]: &[Vec<(String, Vector)>; 2]) -> String {
    let packed = |list: &[(String, Vector)]| -> BTreeMap<String, String> {
        list.iter().map(|(k, v)| (k.clone(), pack(v))).collect()
    };
    let order = |list: &[(String, Vector)]| list.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
    json!({"version": MODEL_VERSION, "entries": packed(titles), "order": order(titles),
        "queries": packed(queries), "query_order": order(queries)})
    .to_string()
}
/// The mood words are pinned: the brain's anchors must survive any amount of titles and typed queries.
fn pinned(key: &str) -> bool {
    static MOODS: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    MOODS
        .get_or_init(|| {
            crate::brain::MOODS
                .iter()
                .map(|(_, phrase)| query_key(phrase))
                .collect()
        })
        .contains(key)
}
/// Unit vectors have components in [-1, 1]; 16 bits keep cosine error far below ranking noise.
pub(crate) fn pack(vector: &[f32]) -> String {
    let bytes: Vec<u8> = vector
        .iter()
        .flat_map(|x| ((x.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes())
        .collect();
    STANDARD.encode(bytes)
}
pub(crate) fn unpack(text: &str) -> Option<Vec<f32>> {
    let bytes = STANDARD.decode(text).ok()?;
    #[allow(unknown_lints, clippy::chunks_exact_to_as_chunks)]
    (bytes.len() == DIM * 2).then(|| {
        bytes
            .chunks_exact(2)
            .map(|c| f32::from(i16::from_le_bytes([c[0], c[1]])) / 32767.0)
            .collect()
    })
}

static CACHE: OnceLock<RwLock<Cache>> = OnceLock::new();
static SAVE_DIRTY: AtomicBool = AtomicBool::new(false);
static SAVE_RUNNING: AtomicBool = AtomicBool::new(false);
static EMBEDDER: Mutex<Option<Result<Embedder, String>>> = Mutex::new(None);
/// When the model last worked, and whether something waits to let it go.
static WORKED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static LETTING_GO: AtomicBool = AtomicBool::new(false);

/// The one ONNX Runtime environment a process may build; sessions hold it too.
static ENVIRONMENT: Mutex<Option<ort::environment::Environment>> = Mutex::new(None);

/// The process's ONNX Runtime environment, loading the bundled runtime on first use.
/// Telemetry stays off: Microsoft's Windows build would otherwise report usage events.
fn environment(runtime: &Path) -> Result<ort::environment::Environment> {
    let mut slot = ENVIRONMENT
        .lock()
        .map_err(|_| anyhow!("ONNX Runtime lock"))?;
    if let Some(environment) = slot.as_ref() {
        return Ok(environment.clone());
    }
    let environment = ort::init_from(runtime)
        .map_err(|e| anyhow!("ONNX Runtime: {e}"))?
        .with_name("Veylo Picks")
        .with_telemetry(false)
        .build()?;
    *slot = Some(environment.clone());
    Ok(environment)
}
static FAILURE: Mutex<Option<String>> = Mutex::new(None);

fn cache() -> &'static RwLock<Cache> {
    CACHE.get_or_init(Default::default)
}

/// The saved embeddings, read once, before the model is first needed: Picks reads vectors (the
/// brain's projection, similarity) long before anything new is embedded.
fn ensure_cache() {
    static LOADED: OnceLock<()> = OnceLock::new();
    LOADED.get_or_init(|| {
        #[cfg(not(test))]
        {
            let loaded = read_cache(&backend::backend_data_dir().join(CACHE_FILE));
            // (Nothing can have come before it: whoever embeds has asked for this first.)
            if let Ok(mut c) = cache().write() {
                *c = loaded;
            }
        }
    });
}

/// bge's instruction for short queries matched against passages (the synopses).
const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
fn query_key(text: &str) -> String {
    format!(
        "{MODEL_VERSION}-q-{}",
        crate::hex(&Sha256::digest(text.trim().to_lowercase().as_bytes()))
    )
}

/// A short description (a mood) in the titles' space, if already embedded.
pub fn query_embedding(text: &str) -> Option<Vector> {
    ensure_cache();
    cache().read().ok()?.get(&query_key(text)).cloned()
}

/// Every title embedding kept, for fitting the brain's projection (queries left out).
pub fn all_embeddings() -> Vec<Vector> {
    ensure_cache();
    cache()
        .read()
        .map(|c| c.map.values().map(|s| s.vector.clone()).collect())
        .unwrap_or_default()
}
/// How many those are.
pub fn embedded() -> usize {
    ensure_cache();
    cache().read().map_or(0, |c| c.map.len())
}

/// The text a title is embedded from. No genres: they are separate taste features, and leaving
/// them out lets the synopsis decide the similarity on its own.
struct Parts {
    head: String,
    synopsis: String,
}
impl Parts {
    fn new(m: &Media) -> Option<Self> {
        let synopsis = clean(&m.description, 4000);
        if synopsis.chars().count() < 30 {
            return None;
        }
        let name = clean(&m.name, 256);
        let year = clean(&m.year, 64);
        let head = if year.is_empty() {
            format!("{name}.")
        } else {
            format!("{name} ({year}).")
        };
        Some(Self { head, synopsis })
    }
    /// Hash only inference input; never put a provider URL, token or raw metadata in this cache.
    /// The line left empty held keywords once: saved embeddings are found by this very text.
    fn key(&self) -> String {
        let input = format!("{}\n{}\n", self.head, self.synopsis);
        format!(
            "{MODEL_VERSION}-{}",
            crate::hex(&Sha256::digest(input.as_bytes()))
        )
    }
}

/// The title's embedding, if computed.
pub fn embedding(m: &Media) -> Option<Vector> {
    ensure_cache();
    let key = text_key(m)?;
    cache().read().ok()?.get(&key).cloned()
}

/// A title's cache key, found by a fast hash of exactly what goes into it: Picks looks titles up
/// all the time, and cleaning and hashing a synopsis with SHA-256 each time cost more than the
/// lookup itself. None when there is too little text.
fn text_key(m: &Media) -> Option<String> {
    use std::hash::{Hash, Hasher};
    static KNOWN: OnceLock<Mutex<std::collections::HashMap<u64, Option<String>>>> = OnceLock::new();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&m.name, &m.year, &m.description).hash(&mut h);
    let print = h.finish();
    let known = KNOWN.get_or_init(Default::default);
    if let Some(key) = known.lock().ok().and_then(|k| k.get(&print).cloned()) {
        return key;
    }
    let key = Parts::new(m).map(|p| p.key());
    if let Ok(mut k) = known.lock() {
        if k.len() > 20_000 {
            k.clear();
        }
        k.insert(print, key.clone());
    }
    key
}
/// Both vectors are unit length, so the dot product is the cosine.
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

#[cfg(test)]
pub(crate) fn cache_test_embedding(media: &Media, vector: impl Into<Vector>) {
    cache()
        .write()
        .unwrap()
        .insert(Parts::new(media).unwrap().key(), vector.into());
}

pub fn failed() -> bool {
    FAILURE.lock().map(|f| f.is_some()).unwrap_or(true)
}

/// ONNX Runtime's native library on this platform.
#[cfg_attr(all(target_os = "android", not(test)), allow(dead_code))]
const RUNTIME_LIBRARY: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

/// Desktop: `picks-ai/` beside the executable (Linux, Windows, a development build on macOS),
/// or in the bundle's Resources inside Veylo.app (tools/build-macos.sh).
#[cfg(not(target_os = "android"))]
#[cfg_attr(test, allow(dead_code))]
fn desktop_assets() -> Result<PathBuf> {
    let exe_dir = std::env::current_exe()?
        .parent()
        .ok_or_else(|| anyhow!("Executable directory"))?
        .to_path_buf();
    let beside = exe_dir.join("picks-ai");
    if cfg!(target_os = "macos") && !beside.is_dir() {
        let bundled = exe_dir.join("../Resources/picks-ai");
        if bundled.is_dir() {
            return Ok(bundled);
        }
    }
    Ok(beside)
}

fn paths() -> Result<(PathBuf, PathBuf)> {
    #[cfg(test)]
    {
        // This pure Rust module is also built from the native client.
        let assets = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(option_env!("VEYLO_MODEL_ROOT").unwrap_or("picks-ai"));
        let dir = std::env::var_os("VEYLO_PICKS_AI_TEST_ASSETS")
            .map(PathBuf::from)
            .unwrap_or_else(|| assets.join("model"));
        let target = if cfg!(all(target_os = "android", target_arch = "arm")) {
            "android-armv7"
        } else if cfg!(target_os = "android") {
            "android-arm64"
        } else if cfg!(windows) {
            "windows-x64"
        } else if cfg!(target_os = "macos") {
            "macos-arm64"
        } else if cfg!(target_arch = "aarch64") {
            "linux-aarch64"
        } else {
            "linux-x64"
        };
        let runtime = if std::env::var_os("VEYLO_PICKS_AI_TEST_ASSETS").is_some() {
            dir.join(RUNTIME_LIBRARY)
        } else {
            assets.join(target).join(RUNTIME_LIBRARY)
        };
        Ok((dir, runtime))
    }
    #[cfg(all(not(test), target_os = "android"))]
    {
        crate::android::picks_ai_paths()
    }
    #[cfg(all(not(test), not(target_os = "android")))]
    {
        let dir = desktop_assets()?;
        Ok((dir.clone(), dir.join("runtime").join(RUNTIME_LIBRARY)))
    }
}

/// Where Android's copy of the model and its runtime goes: a folder named by what they are, which
/// an update that brings the same ones finds again.
#[cfg(any(target_os = "android", test))]
pub fn folder_name() -> String {
    let pins = include_str!("../../../tools/picks-ai/pins.json");
    format!(
        "{FOLDER}{}",
        &crate::hex(&Sha256::digest(pins.as_bytes()))[..12]
    )
}
#[cfg(any(target_os = "android", test))]
const FOLDER: &str = "picks-ai-";
/// Puts these files into `root/name`, those that are not there already.
#[cfg(any(target_os = "android", test))]
pub fn unpack_files(root: &Path, name: &str, files: &[(&str, &[u8])]) -> Result<PathBuf> {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir)?;
    for (name, data) in files {
        let path = dir.join(name);
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(data.len() as u64) {
            let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
            std::io::Write::write_all(&mut tmp, data)?;
            tmp.persist(&path)?;
        }
    }
    Ok(dir)
}
/// Removes the copies that other versions left: each release unpacked its own 60 to 70 MB, and
/// nothing ever took one away.
#[cfg(any(target_os = "android", test))]
pub fn remove_other_folders(root: &Path, name: &str) {
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let found = entry.file_name();
        let found = found.to_string_lossy();
        if found.starts_with(FOLDER) && found != name {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

struct Embedder {
    session: Session,
    tokenizer: Tokenizer,
    cls: i64,
    sep: i64,
}
impl Embedder {
    fn open(dir: &Path, runtime: &Path) -> Result<Self> {
        ensure!(runtime.is_file(), "Bundled ONNX Runtime is missing");
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::{
                core::PCWSTR,
                Win32::System::LibraryLoader::{
                    LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
                },
            };
            // Resolve app-local VC runtime dependencies beside this DLL. Keep the module loaded
            // for the process lifetime, just like ORT's own global runtime handle.
            let wide: Vec<u16> = runtime.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
            }?;
        }
        let environment = environment(runtime)?;
        #[cfg(any(target_os = "android", target_os = "macos"))]
        register_shutdown();
        // The builder's own errors carry the builder; only the message is kept.
        let plain = ort::Error::<()>::from;
        let mut builder = Session::builder(&environment)?
            .with_intra_threads(2)
            .map_err(plain)?
            .with_inter_threads(1)
            .map_err(plain)?;
        #[cfg(target_pointer_width = "32")]
        {
            builder = builder.with_memory_pattern(false).map_err(plain)?;
        }
        let session = builder.commit_from_file(dir.join("model.onnx"))?;
        let tokenizer = tokenizers::from_file(dir.join("tokenizer.json"))
            .map_err(|e| anyhow!("Tokenizer: {e}"))?;
        let special = |token: &str| {
            tokenizer
                .token_to_id(token)
                .map(i64::from)
                .ok_or_else(|| anyhow!("Tokenizer lacks {token}"))
        };
        let (cls, sep) = (special("[CLS]")?, special("[SEP]")?);
        Ok(Self {
            session,
            tokenizer,
            cls,
            sep,
        })
    }
    fn encode(&self, text: &str) -> Result<Vec<i64>> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let encodings = self
            .tokenizer
            .encode(text, &EncodeOptions::no_specials())
            .wait()
            .map_err(|e| anyhow!("Tokenization: {e}"))?;
        Ok(encodings
            .first()
            .map(|e| e.ids().iter().map(|id| i64::from(*id)).collect())
            .unwrap_or_default())
    }
    /// The name keeps its place, and a long synopsis is cut to what the model takes.
    fn input_ids(&self, parts: &Parts) -> Result<Vec<i64>> {
        let head = self.encode(&parts.head)?;
        let synopsis = self.encode(&parts.synopsis)?;
        let head = &head[..head.len().min(HEAD_TOKENS)];
        let room = (MAX_TOKENS - 2).saturating_sub(head.len());
        let mut ids = vec![self.cls];
        ids.extend(head);
        ids.extend(&synopsis[..synopsis.len().min(room)]);
        ids.push(self.sep);
        Ok(ids)
    }
    fn embed(&mut self, parts: &Parts) -> Result<Vec<f32>> {
        let ids = self.input_ids(parts)?;
        self.run(ids)
    }
    /// A short text on its own (a mood), within the token budget.
    fn embed_text(&mut self, text: &str) -> Result<Vec<f32>> {
        let body = self.encode(text)?;
        let mut ids = vec![self.cls];
        ids.extend(&body[..body.len().min(MAX_TOKENS - 2)]);
        ids.push(self.sep);
        self.run(ids)
    }
    fn run(&mut self, ids: Vec<i64>) -> Result<Vec<f32>> {
        let len = ids.len();
        let outputs = self.session.run(ort::inputs![
            "input_ids" => Tensor::from_array(([1, len], ids))?,
            "attention_mask" => Tensor::from_array(([1, len], vec![1i64; len]))?,
            "token_type_ids" => Tensor::from_array(([1, len], vec![0i64; len]))?,
        ])?;
        let (shape, hidden) = outputs["last_hidden_state"].try_extract_tensor::<f32>()?;
        ensure!(
            shape.as_ref() == [1, len as i64, DIM as i64],
            "Unexpected embedding output shape"
        );
        // The first ([CLS]) token is the sentence embedding for bge models.
        unit(&hidden[..DIM])
    }
}

fn unit(vector: &[f32]) -> Result<Vec<f32>> {
    ensure!(
        vector.len() == DIM && vector.iter().all(|x| x.is_finite()),
        "Invalid embedding"
    );
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    ensure!(norm > 0.0, "Empty embedding");
    Ok(vector.iter().map(|x| x / norm).collect())
}

/// The environment lives in a Rust static, which is not dropped at process exit. On Android and
/// macOS the native library's C++ static destructors can then destroy a mutex before the
/// environment releases it ("mutex lock failed", an abort at every exit). Register after dlopen,
/// so cleanup runs before those destructors.
#[cfg(any(target_os = "android", target_os = "macos"))]
fn register_shutdown() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        extern "C" fn shutdown() {
            if let Ok(mut state) = EMBEDDER.lock() {
                // Block queued workers from creating another session during process shutdown.
                let embedder = state.replace(Err("Local inference is shutting down".into()));
                drop(embedder);
                // With the session gone this is the environment's last handle: dropping it
                // releases the native environment while the runtime is still intact.
                if let Ok(mut environment) = ENVIRONMENT.lock() {
                    drop(environment.take());
                }
            }
        }
        unsafe { libc::atexit(shutdown) };
    });
}

/// The store as it is saved, each vector unpacked as it is read: the text is a third larger than
/// what it says, and is not to stand in memory three times over.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Saved {
    version: String,
    entries: BTreeMap<String, Packed>,
    order: Vec<String>,
    queries: BTreeMap<String, Packed>,
    query_order: Vec<String>,
}
/// (`None`: a vector that is none.)
struct Packed(Option<Vector>);
impl<'de> serde::Deserialize<'de> for Packed {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Text;
        impl serde::de::Visitor<'_> for Text {
            type Value = Packed;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a packed vector")
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Packed, E> {
                Ok(Packed(unpack(text).map(Into::into)))
            }
        }
        from.deserialize_str(Text)
    }
}
fn read_cache(path: &Path) -> Cache {
    let text = std::fs::read(path).unwrap_or_default();
    let saved: Saved = serde_json::from_slice(&text).unwrap_or_default();
    if saved.version != MODEL_VERSION {
        return Cache::default();
    }
    let mut entries = saved.entries;
    // Earlier files kept queries among the titles: they move to their own map.
    entries.extend(saved.queries);
    let mut cache = Cache::default();
    // Saved recency first (least recent first); entries without it follow in key order.
    for key in saved.order.into_iter().chain(saved.query_order) {
        if let Some(Packed(Some(vector))) = entries.remove(&key) {
            cache.insert(key, vector);
        }
    }
    for (key, vector) in entries {
        if let Packed(Some(vector)) = vector {
            cache.insert(key, vector);
        }
    }
    cache
}

/// The whole file is written each time, which is costly on flash: one write covers a run of titles
/// embedded one after the other. A failed save must not disable inference.
fn save_soon(path: PathBuf) {
    SAVE_DIRTY.store(true, Ordering::Release);
    if SAVE_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || loop {
        let since = std::time::Instant::now();
        loop {
            SAVE_DIRTY.store(false, Ordering::Release);
            std::thread::sleep(SAVE_QUIET);
            if !SAVE_DIRTY.load(Ordering::Acquire) || since.elapsed() >= SAVE_MOST {
                break;
            }
        }
        SAVE_DIRTY.store(false, Ordering::Release);
        // (Taken first, written out after: an embedding that is ready does not wait for that.)
        let copy = cache().read().map(|c| c.copy());
        if let Ok(copy) = copy {
            let _ = backend::write_private_file(&path, encode(&copy).as_bytes());
        }
        if !SAVE_DIRTY.load(Ordering::Acquire) {
            SAVE_RUNNING.store(false, Ordering::Release);
            if !SAVE_DIRTY.load(Ordering::Acquire) || SAVE_RUNNING.swap(true, Ordering::AcqRel) {
                break;
            }
        }
    });
}

/// Serialize inference off the UI executor, on the one shared session. A failed runtime is
/// reported to the UI and retried on the next app launch.
async fn with_embedder<T: Send + 'static>(
    work: impl FnOnce(&mut Embedder, PathBuf) -> Result<T> + Send + 'static,
) -> Result<T> {
    backend::on_runtime(async move {
        tokio::task::spawn_blocking(move || -> Result<T> {
            let mut state = EMBEDDER.lock().map_err(|_| anyhow!("Embedder lock"))?;
            let dir = backend::backend_data_dir();
            if state.is_none() {
                // The earlier classifier's score cache and the keywords once fetched for titles
                // are of no further use.
                for old in ["picks-traits-v1.json", "picks-metadata-v1.json"] {
                    let _ = std::fs::remove_file(dir.join(old));
                }
                ensure_cache();
                *state = Some(
                    paths()
                        .and_then(|(dir, runtime)| Embedder::open(&dir, &runtime))
                        .map_err(|e| e.to_string()),
                );
            }
            if let Ok(mut worked) = WORKED.lock() {
                *worked = Some(std::time::Instant::now());
            }
            let embedder = match state.as_mut().unwrap() {
                Ok(embedder) => embedder,
                // Only an unusable runtime is reported to the UI; one bad title is skipped.
                Err(error) => {
                    if let Ok(mut failure) = FAILURE.lock() {
                        *failure = Some(error.clone());
                    }
                    return Err(anyhow!(error.clone()));
                }
            };
            let done = work(embedder, dir.join(CACHE_FILE));
            drop(state);
            let_go_soon();
            done
        })
        .await
        .map_err(|_| anyhow!("Inference worker stopped"))?
    })
    .await?
}
/// Lets the model go (its runtime stays): some 70 MB nobody needs between two batches, least of
/// all while a film plays. One that could not be opened stays known as that.
fn let_go() {
    if let Ok(mut state) = EMBEDDER.lock() {
        if matches!(*state, Some(Ok(_))) {
            *state = None;
        }
    }
}
fn let_go_soon() {
    if LETTING_GO.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(IDLE);
        let idle = WORKED
            .lock()
            .map(|w| w.is_none_or(|at| at.elapsed() >= IDLE));
        if idle.unwrap_or(true) {
            LETTING_GO.store(false, Ordering::Release);
            let_go();
            break;
        }
    });
}

/// Embed a title; one that is embedded never runs again. (Whoever calls it has asked what is
/// missing first, which reads the store: see [`missing`].)
async fn embed(m: &Media) -> Result<()> {
    let Some(parts) = Parts::new(m) else {
        return Ok(());
    };
    let id = parts.key();
    with_embedder(move |embedder, cache_path| {
        if cache()
            .read()
            .map_err(|_| anyhow!("Embedding cache lock"))?
            .contains_key(&id)
        {
            return Ok(());
        }
        let vector: Vector = embedder.embed(&parts)?.into();
        cache()
            .write()
            .map_err(|_| anyhow!("Embedding cache lock"))?
            .insert(id, vector);
        save_soon(cache_path);
        Ok(())
    })
    .await
}

/// The titles with a text to embed and no embedding of it yet: each once, at most `most`.
pub fn missing<'a>(
    titles: impl IntoIterator<Item = &'a Arc<Media>>,
    most: usize,
) -> Vec<Arc<Media>> {
    ensure_cache();
    let mut asked = std::collections::HashSet::new();
    titles
        .into_iter()
        .filter(|m| {
            text_key(m).is_some_and(|key| {
                !cache().read().is_ok_and(|c| c.contains_key(&key)) && asked.insert(key)
            })
        })
        .take(most)
        .cloned()
        .collect()
}

/// Nothing is embedded in the background while something plays: the processor is the player's,
/// and so is the memory the model takes.
static HOLD: AtomicBool = AtomicBool::new(false);
pub fn hold(on: bool) {
    if HOLD.swap(on, Ordering::Relaxed) != on && on {
        std::thread::spawn(let_go);
    }
}
async fn unless_held() {
    while HOLD.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Embed what is missing among `titles`, behind the screen: one at a time with as long a rest
/// after each, once Home has settled, and only so many. The next call goes on from there. Says how
/// many it did.
pub async fn warm(titles: Vec<Arc<Media>>, most: usize) -> usize {
    let mut done = 0;
    let titles = tokio::task::spawn_blocking(move || missing(&titles, most)).await;
    for m in titles.unwrap_or_default() {
        unless_held().await;
        if failed() {
            break;
        }
        let started = std::time::Instant::now();
        done += usize::from(embed(&m).await.is_ok());
        tokio::time::sleep(started.elapsed().min(Duration::from_secs(3))).await;
    }
    done
}
/// The same for the words of the moods, once ever.
pub async fn warm_moods() {
    for (_, phrase) in crate::brain::MOODS {
        unless_held().await;
        if failed() || embed_query(phrase).await.is_err() {
            break;
        }
    }
}
/// The titles among these that somebody waits for the answer about, at most `most`, one right
/// after the other.
pub async fn embed_now(titles: Vec<Arc<Media>>, most: usize) {
    let titles = tokio::task::spawn_blocking(move || missing(&titles, most)).await;
    for m in titles.unwrap_or_default() {
        let _ = embed(&m).await;
    }
}

/// Embed a short description (a mood word or what you typed) as a search query.
pub async fn embed_query(text: &str) -> Result<Vector> {
    // (The store is read from the disk the first time.)
    let words = text.to_owned();
    let known = tokio::task::spawn_blocking(move || query_embedding(&words)).await;
    if let Some(v) = known.ok().flatten() {
        return Ok(v);
    }
    let clean = clean(text, 300);
    ensure!(!clean.is_empty(), "Nothing to embed");
    let id = query_key(text);
    with_embedder(move |embedder, cache_path| {
        if let Some(v) = cache()
            .read()
            .map_err(|_| anyhow!("Embedding cache lock"))?
            .get(&id)
        {
            return Ok(v.clone());
        }
        let vector: Vector = embedder
            .embed_text(&format!("{QUERY_PREFIX}{clean}"))?
            .into();
        cache()
            .write()
            .map_err(|_| anyhow!("Embedding cache lock"))?
            .insert(id, vector.clone());
        save_soon(cache_path);
        Ok(vector)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(name: &str, year: &str, synopsis: &str) -> Media {
        Media::from_json(&json!({"id": format!("test:{name}"), "type": "series", "name": name, "releaseInfo": year, "description": synopsis}), "fixture").unwrap()
    }
    #[test]
    fn bundled_model_places_similar_titles_closer() {
        let (dir, runtime) = paths().unwrap();
        let mut embedder = Embedder::open(&dir, &runtime).unwrap();
        let mut embed = |m: &Media| embedder.embed(&Parts::new(m).unwrap()).unwrap();
        let dark = embed(&fixture("Love, Death & Robots", "2019–2025", "Terrifying creatures, wicked surprises and dark comedy converge in this NSFW anthology of animated stories presented by Tim Miller and David Fincher."));
        let similar = embed(&fixture("Castlevania", "2017–2021", "A vampire hunter fights to save a besieged city from an army of otherworldly creatures controlled by Dracula."));
        let light = embed(&fixture("Bob's Burgers", "2011–", "Bob follows a third-generation restaurateur as he runs Bob's Burgers with the help of his wife and their three kids. Bob and his quirky family have big ideas about burgers, but fall short on service and sophistication."));
        assert!((cosine(&dark, &dark) - 1.0).abs() < 1e-4);
        let (near, far) = (cosine(&dark, &similar), cosine(&dark, &light));
        println!("dark~similar {near:.3}, dark~light {far:.3}");
        assert!(
            near > far,
            "Dark animation {near} should sit closer than a family sitcom {far}"
        );
        let politics = embed(&fixture("Senate", "2020", "The senate votes in an election to replace the prime minister amid a political scandal."));
        let party = embed(&fixture("Bachelor", "2009", "A group of friends get drunk at a bachelor party, wake up with no memory, and retrace their steps through hilarious disasters."));
        let comedy = embed(&fixture("Reunion", "2012", "Old friends hold a chaotic wedding weekend where every plan falls apart in hilarious ways."));
        assert!(cosine(&party, &comedy) > cosine(&party, &politics));
    }
    #[test]
    fn long_synopses_keep_the_name_within_the_token_budget() {
        let (dir, runtime) = paths().unwrap();
        let mut embedder = Embedder::open(&dir, &runtime).unwrap();
        let m = fixture(
            "Input budget fixture",
            "2020",
            &"Long synopsis. ".repeat(2000),
        );
        let parts = Parts::new(&m).unwrap();
        let ids = embedder.input_ids(&parts).unwrap();
        assert!(ids.len() <= MAX_TOKENS);
        let decoded = embedder
            .tokenizer
            .decode(
                &ids.iter().map(|i| *i as u32).collect::<Vec<_>>(),
                &tokenizers::DecodeOptions::keep_specials(),
            )
            .unwrap();
        assert!(decoded.contains("input budget fixture"));
        assert_eq!(embedder.embed(&parts).unwrap().len(), DIM);
        let mut empty = m.clone();
        empty.description.clear();
        assert!(Parts::new(&empty).is_none());
    }
    /// Part of making the index inside the app (`tools/atlas/build.py`): which titles' stories are
    /// the nearest to each one's, as the model tells. `VEYLO_STORIES` is a folder with
    /// `stories.json` (a title's key and its plot); `near.tsv` is written beside it, a line for
    /// each title: its key, then the nearest others with how near they are.
    #[test]
    #[ignore]
    fn stories_side_by_side() {
        let folder = PathBuf::from(std::env::var("VEYLO_STORIES").unwrap());
        let text = std::fs::read_to_string(folder.join("stories.json")).unwrap();
        let stories: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
        let stories: Vec<(String, String)> = stories.into_iter().collect();
        // What was told before is kept (`stories.vec`, in the order of `stories.ids`), so only new
        // titles take time.
        let (kept, ids) = (folder.join("stories.vec"), folder.join("stories.ids"));
        let read = std::fs::read(&kept).unwrap_or_default();
        let known = std::fs::read_to_string(&ids).unwrap_or_default();
        let mut told: BTreeMap<String, Vec<f32>> = known
            .lines()
            .zip(read.chunks_exact(DIM * 4))
            .map(|(id, bytes)| {
                let number = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                (id.to_owned(), bytes.chunks_exact(4).map(number).collect())
            })
            .collect();
        let new: Vec<&(String, String)> = stories
            .iter()
            .filter(|(id, _)| !told.contains_key(id))
            .collect();
        if !new.is_empty() {
            let (dir, runtime) = paths().unwrap();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let done: Mutex<Vec<(String, Vec<f32>)>> = Mutex::default();
            std::thread::scope(|s| {
                for _ in 0..3 {
                    s.spawn(|| {
                        let mut embedder = Embedder::open(&dir, &runtime).unwrap();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some((id, story)) = new.get(i) else {
                                break;
                            };
                            let words = embedder.encode(story).unwrap();
                            // As much as the model takes at a time, three times; a rest of a few
                            // words says little.
                            let mut sum = vec![0f32; DIM];
                            for (n, part) in words.chunks(MAX_TOKENS - 2).take(3).enumerate() {
                                if n > 0 && part.len() < 60 {
                                    break;
                                }
                                let mut ids = vec![embedder.cls];
                                ids.extend(part);
                                ids.push(embedder.sep);
                                let weight = part.len() as f32;
                                let v = embedder.run(ids).unwrap();
                                sum.iter_mut().zip(v).for_each(|(s, x)| *s += weight * x);
                            }
                            done.lock().unwrap().push((id.clone(), unit(&sum).unwrap()));
                            if i % 1000 == 0 {
                                eprintln!("{i} of {}", new.len());
                            }
                        }
                    });
                }
            });
            told.extend(done.into_inner().unwrap());
            let bytes: Vec<u8> = told
                .values()
                .flatten()
                .flat_map(|x| x.to_le_bytes())
                .collect();
            std::fs::write(&kept, bytes).unwrap();
            let names: Vec<&str> = told.keys().map(String::as_str).collect();
            std::fs::write(&ids, names.join("\n")).unwrap();
        }
        let stories: Vec<String> = stories.into_iter().map(|(id, _)| id).collect();
        let mut vectors: Vec<Vec<f32>> = stories.iter().map(|id| told[id].clone()).collect();
        drop(told);
        // What every story has in common says nothing: the mean goes, and the few directions
        // along which they differ the most (how long a text is, a film or a series).
        let count = vectors.len() as f32;
        let mut mean = vec![0f32; DIM];
        for v in &vectors {
            mean.iter_mut().zip(v).for_each(|(m, x)| *m += x / count);
        }
        for v in &mut vectors {
            v.iter_mut().zip(&mean).for_each(|(x, m)| *x -= m);
        }
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        for round in 0..2 {
            let mut along = unit(&vectors[round * 7 + 1]).unwrap();
            for _ in 0..30 {
                let mut sum = vec![0f32; DIM];
                for v in &vectors {
                    let far = dot(v, &along);
                    sum.iter_mut().zip(v).for_each(|(s, x)| *s += far * x);
                }
                along = unit(&sum).unwrap();
            }
            for v in &mut vectors {
                let far = dot(v, &along);
                v.iter_mut().zip(&along).for_each(|(x, a)| *x -= far * a);
            }
        }
        for v in &mut vectors {
            *v = unit(v).unwrap();
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let lines: Mutex<Vec<(usize, String)>> = Mutex::default();
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(v) = vectors.get(i) else { break };
                    let mut near: Vec<(f32, usize)> = vectors
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(j, o)| (dot(v, o), j))
                        .collect();
                    near.select_nth_unstable_by(120, |a, b| b.0.total_cmp(&a.0));
                    near.truncate(120);
                    near.sort_by(|a, b| b.0.total_cmp(&a.0));
                    let near: Vec<String> = near
                        .iter()
                        .map(|(s, j)| format!("{}:{s:.3}", stories[*j]))
                        .collect();
                    let line = format!("{}\t{}\n", stories[i], near.join(" "));
                    lines.lock().unwrap().push((i, line));
                });
            }
        });
        let mut lines = lines.into_inner().unwrap();
        lines.sort();
        let text: String = lines.into_iter().map(|l| l.1).collect();
        std::fs::write(folder.join("near.tsv"), text).unwrap();
    }
    /// Regression: only the first 32 catalogue titles were ever embedded, so a mood moved
    /// those and left the rest where they were.
    #[test]
    fn each_warm_up_goes_on_from_the_last() {
        let synopsis = "A synopsis long enough to be embedded for this very title.";
        let title = |i: usize| Arc::new(fixture(&format!("Warm {i}"), "2020", synopsis));
        let mut titles: Vec<Arc<Media>> = (0..70).map(title).collect();
        titles.insert(1, titles[0].clone());
        titles.insert(0, Arc::new(fixture("Warm without a synopsis", "2020", "")));
        let names = |v: &[Arc<Media>]| v.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
        let expect =
            |of: std::ops::Range<usize>| of.map(|i| format!("Warm {i}")).collect::<Vec<_>>();
        for (from, to) in [(0, 32), (32, 64), (64, 70)] {
            let next = missing(&titles, 32);
            assert_eq!(names(&next), expect(from..to));
            for m in &next {
                cache_test_embedding(m, unit(&[1.0; DIM]).unwrap());
            }
        }
        assert!(missing(&titles, 32).is_empty());
    }
    #[test]
    fn packed_vectors_round_trip_and_bad_ones_are_rejected() {
        let vector = unit(
            &(0..DIM)
                .map(|i| (i as f32 * 0.37).sin())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let restored = unpack(&pack(&vector)).unwrap();
        assert!(cosine(&vector, &restored) > 0.99999);
        assert!(unpack("AAAA").is_none() && unpack("not base64!").is_none());
        assert!(
            unit(&vec![0.0; DIM]).is_err()
                && unit(&vec![f32::NAN; DIM]).is_err()
                && unit(&[1.0]).is_err()
        );
    }
    #[test]
    fn cache_evicts_the_oldest_entry_and_keeps_order_across_save() {
        let mut cache = Cache::default();
        let vector: Vector = unit(&[1.0; DIM]).unwrap().into();
        for i in 0..=MAX_ENTRIES {
            cache.insert(format!("k{i:05}"), vector.clone());
        }
        assert!(!cache.contains_key("k00000") && cache.contains_key(&format!("k{MAX_ENTRIES:05}")));
        let path =
            std::env::temp_dir().join(format!("veylo-embeddings-{}.json", std::process::id()));
        std::fs::write(&path, encode(&cache.copy())).unwrap();
        let mut loaded = read_cache(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(loaded.map.len(), MAX_ENTRIES);
        loaded.insert("new".into(), vector);
        assert!(!loaded.contains_key("k00001") && loaded.contains_key("k00002"));
    }
    #[test]
    fn mood_anchors_stay_pinned_while_titles_and_typed_queries_come_and_go() {
        let vector: Vector = unit(&[1.0; DIM]).unwrap().into();
        let mood = query_key(crate::brain::MOODS[0].1);
        let typed = |i: usize| format!("{MODEL_VERSION}-q-typed{i:05}");
        let mut cache = Cache::default();
        cache.insert(mood.clone(), vector.clone());
        for i in 0..MAX_ENTRIES + 50 {
            cache.insert(format!("k{i:05}"), vector.clone());
        }
        assert!(
            cache.contains_key(&mood),
            "a flood of titles must not evict a mood anchor"
        );
        assert_eq!(cache.map.len(), MAX_ENTRIES);
        // Typed queries have their own bound, and never push the mood out either.
        for i in 0..MAX_QUERIES + 20 {
            cache.insert(typed(i), vector.clone());
        }
        assert!(cache.contains_key(&mood) && cache.queries.len() == MAX_QUERIES);
        assert!(!cache.contains_key(&typed(0)) && cache.contains_key(&typed(MAX_QUERIES + 19)));
        // The anchors come back from the file with the titles.
        let path = std::env::temp_dir().join(format!(
            "veylo-embeddings-pinned-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, encode(&cache.copy())).unwrap();
        let loaded = read_cache(&path);
        std::fs::remove_file(path).unwrap();
        assert!(
            loaded.contains_key(&mood)
                && loaded.map.len() == MAX_ENTRIES
                && loaded.queries.len() == MAX_QUERIES
        );
    }
    #[test]
    fn titles_looked_up_recently_outlive_older_ones() {
        let mut cache = Cache::default();
        let vector: Vector = unit(&[1.0; DIM]).unwrap().into();
        for i in 0..MAX_ENTRIES {
            cache.insert(format!("k{i:05}"), vector.clone());
        }
        assert!(cache.get("k00000").is_some(), "a lookup counts as use");
        cache.insert("fresh".into(), vector.clone());
        assert!(
            cache.contains_key("k00000")
                && !cache.contains_key("k00001")
                && cache.contains_key("fresh")
        );
        // The recency survives a save and load.
        let path =
            std::env::temp_dir().join(format!("veylo-embeddings-lru-{}.json", std::process::id()));
        std::fs::write(&path, encode(&cache.copy())).unwrap();
        let mut loaded = read_cache(&path);
        std::fs::remove_file(path).unwrap();
        loaded.insert("another".into(), vector);
        assert!(loaded.contains_key("k00000") && !loaded.contains_key("k00002"));
    }
    #[test]
    fn cache_key_depends_on_model_and_input() {
        let key = |synopsis: &str| {
            Parts::new(&fixture("Same", "2020", synopsis))
                .unwrap()
                .key()
        };
        assert_ne!(
            key("one synopsis that is long enough"),
            key("another synopsis that is long enough")
        );
        // What installed versions saved is found again under the same key.
        assert_eq!(
            key("one synopsis that is long enough"),
            format!(
                "{MODEL_VERSION}-{}",
                crate::hex(&Sha256::digest(
                    b"Same (2020).\none synopsis that is long enough\n"
                ))
            )
        );
    }

    /// Regression: on Android every release unpacked a copy of the model of its own, 60 to 70 MB,
    /// and none was ever removed: a television that took them all held over a gigabyte of them.
    #[test]
    fn only_the_copy_of_the_model_in_use_stays() {
        let root = tempfile::tempdir().unwrap();
        for old in ["picks-ai-0.24.0", "picks-ai-0.25.1"] {
            std::fs::create_dir(root.path().join(old)).unwrap();
            std::fs::write(root.path().join(old).join("model.onnx"), b"old").unwrap();
        }
        std::fs::write(root.path().join("settings.json"), b"{}").unwrap();
        let name = folder_name();
        let files: [(&str, &[u8]); 2] = [("model.onnx", b"model"), ("runtime.so", b"runtime")];
        let dir = unpack_files(root.path(), &name, &files).unwrap();
        remove_other_folders(root.path(), &name);
        let left = std::fs::read_dir(root.path()).unwrap().flatten();
        let mut left: Vec<String> = left.map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [name.clone(), "settings.json".into()]);
        // The next version finds them there: nothing is written again.
        let when = || {
            std::fs::metadata(dir.join("model.onnx"))
                .unwrap()
                .modified()
                .unwrap()
        };
        let before = when();
        unpack_files(root.path(), &name, &files).unwrap();
        assert_eq!(before, when());
        assert_eq!(std::fs::read(dir.join("runtime.so")).unwrap(), b"runtime");
    }
    /// Regression: the ranking embedded 48 titles in one go, also while a film opened or played.
    #[test]
    fn nothing_is_embedded_while_a_film_plays() {
        let titles: Vec<Arc<Media>> = (0..3)
            .map(|i| {
                Arc::new(fixture(
                    &format!("Held {i}"),
                    "2020",
                    "A synopsis long enough to be embedded.",
                ))
            })
            .collect();
        hold(true);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let warmed = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(200), warm(titles.clone(), 3)).await
        });
        hold(false);
        assert!(warmed.is_err(), "it waits");
        assert_eq!(missing(&titles, 3).len(), 3);
    }
}
