//! Network-independent startup, Stremio addon protocol, and local media state.
//! Stream objects are returned verbatim and cached only in volatile memory.
mod addon;
mod db;
mod history_import;
mod recommendations;
mod subtitle;
mod subtitle_cache;

use addon::Addon;
pub use addon::{is_loopback, normalize as normalize_link};
use anyhow::{anyhow, bail, ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};
use std::{
    borrow::Cow,
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{OnceCell, Semaphore},
    task::JoinSet,
};

/// Bounds one user search: a hostile manifest can otherwise declare thousands of
/// search catalogs and make the whole manifest get copied once per catalog.
const MAX_SEARCH_CATALOGS_PER_ADDON: usize = 32;
const MAX_SEARCH_TASKS: usize = 64;
/// Manifest id of the metadata addon that earlier versions of the app had inside them.
const LOCAL_ADDON_ID: &str = "com.aio.metadata.rs";
/// Cache size accounting and media eviction are whole-table scans; run them at most once per
/// this many persisted responses, and no more often than `PRUNE_INTERVAL`.
const PRUNE_EVERY: u32 = 16;
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);
/// Concurrent add-on requests per lane. Play's streams have turns of their own, enough for
/// every add-on to be asked at once (each is another host); metadata, subtitles and installs
/// never queue behind a Home/Search burst of catalog requests, and the reverse.
const STREAM_REQUESTS: usize = 16;
const INTERACTIVE_REQUESTS: usize = 4;
const BACKGROUND_REQUESTS: usize = 6;
/// How long a series' stored details wait for newer ones before they are told as they are.
const DETAILS_PATIENCE: Duration = Duration::from_millis(2500);
/// A video this short, shown for one that is several times longer, is a clip in its place (a
/// debrid service's notice, a trailer): it says nothing about the film.
const CLIP_MS: i64 = 5 * 60 * 1000;
const CLIP_OF: i64 = 4;
/// Episodes one request may mark: more than the longest daily serial has.
const MAX_VIDEOS: usize = 20_000;
/// A retry needs at least this much of the request deadline left to be worth starting.
const MIN_RETRY_BUDGET: Duration = Duration::from_secs(5);
/// Longest `Retry-After` an interactive retry honours.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3);

/// Why an add-on that has to be configured first is not installed from its plain link.
pub const NEEDS_SETUP: &str = "Addon must be configured first";

/// The subtitles of a list at addresses that whoever wrote it may name: an add-on in the internet
/// points at nothing in the home, nor on this device.
fn nameable(addon: &str, list: &[Value]) -> Vec<Value> {
    let near = |v: &&Value| {
        let to = v["url"].as_str().and_then(|u| url::Url::parse(u).ok());
        let from = url::Url::parse(addon).ok();
        from.zip(to)
            .is_some_and(|(from, to)| veylo_http::may_name(&from, &to))
    };
    list.iter().filter(near).cloned().collect()
}

/// Which network lane a request waits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    /// What Play plays. Retried once like everything the user waits for.
    Streams,
    /// Something the user is waiting on right now: metadata, subtitles, installs.
    /// Transient failures are retried once.
    Interactive,
    /// Catalog rows, search, manifest refresh.
    Background,
}

/// One in-flight network answer shared by every concurrent caller asking for the same URL.
type Flight = Arc<OnceCell<std::result::Result<Arc<Value>, String>>>;

/// Streams kept for a moment: until when, the list, and what it weighed as text.
type KeptStreams = HashMap<String, (Instant, Arc<Value>, usize)>;

/// What a request asks for, on which it depends how its answer is read and kept.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Catalog,
    Details,
}

/// When the response cache was last pruned, and how many responses were stored since.
#[derive(Default)]
struct PruneState {
    writes: u32,
    last: Option<Instant>,
}

/// One catalog query of a search plan.
struct SearchTarget {
    addon: Arc<Addon>,
    kind: String,
    id: String,
    extra: Map<String, Value>,
}

#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}
struct Inner {
    db: Mutex<rusqlite::Connection>,
    client: reqwest::Client,
    stream_turns: Semaphore,
    interactive: Semaphore,
    background: Semaphore,
    streams: Mutex<KeptStreams>,
    subtitles: subtitle_cache::SubtitleCache,
    /// Parsed installed manifests, dropped whenever the addons table changes.
    addons: Mutex<Option<Vec<Addon>>>,
    /// Paces `prune_cache`.
    prune: Mutex<PruneState>,
    /// Network fetches in progress, by resource URL (single flight).
    flights: Mutex<HashMap<String, Flight>>,
}
impl Core {
    /// Creates/migrates local storage synchronously. No network requests occur here.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        Ok(Self {
            inner: Arc::new(Inner {
                db: Mutex::new(db::open(&data_dir)?),
                client: addon::client()?,
                stream_turns: Semaphore::new(STREAM_REQUESTS),
                interactive: Semaphore::new(INTERACTIVE_REQUESTS),
                background: Semaphore::new(BACKGROUND_REQUESTS),
                streams: Mutex::new(HashMap::new()),
                subtitles: subtitle_cache::SubtitleCache::new(&data_dir),
                addons: Mutex::new(None),
                prune: Mutex::new(PruneState::default()),
                flights: Mutex::new(HashMap::new()),
            }),
        })
    }
    fn with_db<T>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> Result<T>) -> Result<T> {
        // A panic in one request must not brick storage for the rest of the process: every
        // statement group runs in its own transaction, so the connection itself stays consistent.
        let mut db = self.inner.db.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut db)
    }
    /// Puts another store in this one's place (`between` moves the files in `data_dir`, while
    /// none of them is open) and goes on with that one.
    pub fn reopen(
        &self,
        data_dir: impl AsRef<Path>,
        between: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.with_db(|db| {
            *db = rusqlite::Connection::open_in_memory()?;
            let moved = between();
            // Whether they moved or not, there is a store to go on with.
            *db = db::open(data_dir.as_ref())?;
            self.addons_changed();
            if let Ok(mut streams) = self.inner.streams.lock() {
                streams.clear();
            }
            moved
        })
    }
    /// Storage work from async code: SQLite (and waiting for its lock behind a long transaction)
    /// runs on the blocking pool, never on an async worker, which on a 2-core TV would stall
    /// every other request and the media relay with it.
    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Core, &mut rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let core = self.clone();
        blocking(move || core.with_db(|db| f(&core, db))).await
    }
    fn installed(&self) -> Result<Vec<Addon>> {
        // Fast path without the storage lock: writers clear the cache after changing the table,
        // so a list read here is never older than the last completed addon write.
        if let Some(cached) = self.inner.addons.lock().ok().and_then(|a| a.clone()) {
            return Ok(cached);
        }
        // Fill the cache under the storage lock; every write to the addons table clears it under
        // the same lock, so a reader never stores a list older than the table.
        self.with_db(|db| {
            if let Some(cached) = self.inner.addons.lock().ok().and_then(|a| a.clone()) {
                return Ok(cached);
            }
            let addons = read_installed(db)?;
            if let Ok(mut cache) = self.inner.addons.lock() {
                *cache = Some(addons.clone());
            }
            Ok(addons)
        })
    }
    /// Forget the parsed manifests after any write to the addons table.
    fn addons_changed(&self) {
        if let Ok(mut cache) = self.inner.addons.lock() {
            *cache = None;
        }
    }
    /// The sync service's clock says `unix_secs` now: a change is stamped with that time where
    /// this device's own clock is far off, or it would lose to an older one made elsewhere.
    pub fn set_server_time(unix_secs: i64) {
        db::set_server_time(unix_secs);
    }
    /// The time a change made now is stamped with (unix seconds).
    pub fn now() -> i64 {
        db::now()
    }
    /// Delete the cached responses of one addon: keys are its base path, a resource, then (for
    /// an addon whose manifest URL has a query) that same query. Other addons on the same host,
    /// or the same path with another query, keep theirs.
    fn purge_addon_responses(&self, manifest_url: &str) -> Result<usize> {
        let mut base = url::Url::parse(manifest_url).map_err(|_| anyhow!("Invalid addon URL"))?;
        let query = base.query().map(|q| format!("?{q}")).unwrap_or_default();
        base.set_query(None);
        base.set_fragment(None);
        let prefix = base
            .as_str()
            .strip_suffix("manifest.json")
            .context("Expected manifest.json URL")?
            .to_owned();
        self.with_db(|db| {
            let mut removed = 0;
            for resource in ["catalog", "meta", "stream", "subtitles"] {
                let start = format!("{prefix}{resource}/");
                removed += db.execute(
                    "DELETE FROM cache WHERE substr(key,1,length(?1))=?1
                     AND (CASE WHEN ?2='' THEN instr(key,'?')=0 ELSE substr(key,-length(?2))=?2 END)",
                    params![start, query],
                )?;
            }
            Ok(removed)
        })
    }
    /// Whether this is the metadata add-on that earlier versions of the app ran inside themselves,
    /// on a port of this device. Nothing serves it any more and the port may be another app's by
    /// now: such a registration only says where old history came from and is never asked.
    fn is_embedded(a: &Addon) -> bool {
        a.manifest["id"] == LOCAL_ADDON_ID
            && url::Url::parse(&a.url).is_ok_and(|url| is_loopback(&url))
    }
    /// Installed addons that may be queried.
    fn active(&self) -> Result<Vec<Addon>> {
        let mut installed = self.installed()?;
        installed.retain(|a| !Self::is_embedded(a));
        Ok(installed)
    }
    /// The same without those a request leaves out (`skip`: the hosts they are on).
    fn active_for(&self, req: &Value) -> Result<Vec<Addon>> {
        let skip: Vec<&str> = (req["skip"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .collect();
        let mut active = self.active()?;
        active.retain(|a| {
            let url = url::Url::parse(&a.url).ok();
            let host = url.as_ref().and_then(|u| u.host_str());
            host.is_none_or(|h| !skip.contains(&h))
        });
        Ok(active)
    }
    fn get_addon(&self, url: &str) -> Result<Addon> {
        // This normalization does not grant consent; only an installed URL is accepted.
        let url = addon::normalize(url, true)?;
        let found = self
            .installed()?
            .into_iter()
            .find(|a| a.url == url)
            .context("Addon is not installed")?;
        ensure!(
            !Self::is_embedded(&found),
            "The embedded metadata addon is not running"
        );
        Ok(found)
    }
    fn lane(&self, lane: Lane) -> &Semaphore {
        match lane {
            Lane::Streams => &self.inner.stream_turns,
            Lane::Interactive => &self.inner.interactive,
            Lane::Background => &self.inner.background,
        }
    }
    /// One add-on request in its lane. The whole request (redirects and body) has one deadline,
    /// so a slow add-on never holds a permit for long; an interactive request that failed
    /// transiently (connect error, timeout, 502/503/504) is retried once after a short jittered
    /// pause, or the server's `Retry-After` up to 3 s, with its permit released meanwhile.
    async fn fetch(
        &self,
        url: &str,
        allow_http: bool,
        ttl: i64,
        cap: i64,
        lane: Lane,
    ) -> Result<addon::Fetched> {
        let (result, first) = self.attempt(url, allow_http, ttl, cap, lane, None).await?;
        let Err(error) = &result else { return result };
        let Some(transient) = error
            .downcast_ref::<addon::Transient>()
            .filter(|_| lane != Lane::Background)
        else {
            return result;
        };
        let pause = transient
            .retry_after
            .map(|after| after.min(MAX_RETRY_AFTER))
            .unwrap_or_else(jitter);
        if first.elapsed() + pause + MIN_RETRY_BUDGET > addon::REQUEST_DEADLINE {
            return result;
        }
        tokio::time::sleep(pause).await;
        self.attempt(url, allow_http, ttl, cap, lane, Some(first))
            .await?
            .0
    }
    /// One try under the lane's permit, within what is left of the deadline that started with
    /// the first try (time spent waiting for a permit does not count against the add-on).
    async fn attempt(
        &self,
        url: &str,
        allow_http: bool,
        ttl: i64,
        cap: i64,
        lane: Lane,
        first: Option<Instant>,
    ) -> Result<(Result<addon::Fetched>, Instant)> {
        let _permit = self
            .lane(lane)
            .acquire()
            .await
            .context("Network scheduler closed")?;
        let first = first.unwrap_or_else(Instant::now);
        let budget = addon::REQUEST_DEADLINE.saturating_sub(first.elapsed());
        let result = addon::fetch(&self.inner.client, url, allow_http, ttl, cap, budget).await;
        Ok((result, first))
    }
    async fn install(&self, url: &str, allow_http: bool) -> Result<Value> {
        let url = addon::normalize(url, allow_http)?;
        let fetched = self
            .fetch(&url, allow_http, 3600, 86400, Lane::Interactive)
            .await?;
        let manifest = addon::validate_manifest(fetched.body)?;
        // It answers nothing until its own page has made a link with somebody's choices in it.
        ensure!(
            manifest["behaviorHints"]["configurationRequired"] != true,
            NEEDS_SETUP
        );
        let (stored_url, stored_manifest) = (url.clone(), manifest.to_string());
        self.db(move |core, db| {
            db.execute(
                "INSERT INTO addons(url,manifest,allow_http,generation) VALUES(?1,?2,?3,lower(hex(randomblob(16))))
                 ON CONFLICT(url) DO UPDATE SET manifest=excluded.manifest,allow_http=excluded.allow_http,generation=excluded.generation",
                params![stored_url,stored_manifest,allow_http],
            )?;
            core.addons_changed();
            Ok(())
        })
        .await?;
        Ok(Addon {
            url,
            manifest: manifest.into(),
            allow_http,
            generation: String::new(),
        }
        .descriptor())
    }
    /// Requests use an `op` discriminator. No DB guard is held across await.
    pub async fn execute(&self, request: Value) -> Result<Value> {
        ensure!(request.is_object(), "Request must be an object");
        match text(&request, "op")? {
            "install_addon" => {
                self.install(
                    text(&request, "url")?,
                    boolean(&request, "allow_http", false)?,
                )
                .await
            }
            "refresh_addons" => self.refresh(&request).await,
            "catalog" => self.catalog_request(&request).await,
            "meta" => self.meta_request(&request).await,
            "streams" => self.streams(&request).await,
            "streams_targets" => self.streams_targets(&request).await,
            "subtitles" => self.subtitles(&request).await,
            "subtitle_file" => self.subtitle_file(&request).await,
            "search" => self.search(&request, |_| {}).await,
            // Everything else is local storage, history and recommendation work: synchronous
            // SQLite and CPU, run on the blocking pool so async workers stay free.
            _ => {
                let core = self.clone();
                blocking(move || core.execute_local(request)).await
            }
        }
    }
    /// The operations that never touch the network.
    fn execute_local(&self, request: Value) -> Result<Value> {
        match text(&request, "op")? {
            "addons" => Ok(
                json!({"addons":self.installed()?.iter().map(Addon::descriptor).collect::<Vec<_>>()}),
            ),
            "remove_addon" => {
                let url = addon::normalize(text(&request, "url")?, true)?;
                let removed = self.with_db(|db| {
                    let removed = db.execute("DELETE FROM addons WHERE url=?1", [&url])? > 0;
                    self.addons_changed();
                    Ok(removed)
                })?;
                self.inner
                    .streams
                    .lock()
                    .map_err(|_| anyhow!("Stream lock poisoned"))?
                    .clear();
                // Cached responses are keyed by the addon's (possibly secret-bearing) URL. The
                // addon is already gone: a failed purge leaves them to normal eviction.
                if removed {
                    let _ = self.purge_addon_responses(&url);
                }
                Ok(json!({"removed":removed}))
            }
            // Catalog titles fetched outside the add-on path (curated charts, release feeds) join the
            // same local index add-on catalogs feed, so recommendations work before any history exists.
            "index_metas" => {
                let addon = addon::normalize(text(&request, "addon_url")?, true)?;
                let kind = request["type"].as_str().unwrap_or("movie").to_owned();
                let body = json!({"metas": request["metas"].clone()});
                self.with_db(|db| db::cache_metas(db, &body, &kind, &addon))?;
                Ok(json!({"indexed": body["metas"].as_array().map_or(0, Vec::len)}))
            }
            "clear_subtitle_cache" => {
                self.inner.subtitles.clear()?;
                self.inner.subtitles.stats()
            }
            "library" => {
                let items = self
                    .with_db(|db| db::library(db))?
                    .into_iter()
                    .map(db::Media::into_value)
                    .collect::<Vec<_>>();
                Ok(json!({"items":items}))
            }
            "playback" => self.playback(&request),
            "playback_all" => self.playback_all(&request),
            "watched_videos" => self.watched_videos(&request),
            "item" => {
                // One title as the store has it (saved, watched, liked, progress), or null.
                let kind = text(&request, "type")?;
                let id = text(&request, "id")?;
                let addon = addon::normalize(text(&request, "addon_url")?, true)?;
                let key = db::identity(kind, id, &addon);
                let item = self.with_db(|db| db::media_item(db, &key))?;
                Ok(json!({ "item": item.map(|m| m.value()) }))
            }
            "history" => self.history(&request),
            "set_library" | "progress" | "mark_watched" | "mark_videos" | "feedback" | "leave"
            | "forget" => self.mutate(&request),
            // Sync between a person's devices (the app's account): what changed here, and another's changes.
            "sync_changes" => self.with_db(|db| db::sync_changes(db, &request)),
            "sync_apply" => self.with_db(|db| db::sync_apply(db, &request)),
            // A backup of your history, or another service's export: it only adds.
            "import_history" => self.with_db(|db| history_import::import_history(db, &request)),
            "recommendations" => Ok(recommendations::recommend(
                &self.with_db(|db| db::personal_media(db))?,
                limit(&request)?,
                request["exclude_liked"].as_bool().unwrap_or(false),
            )),
            // The other titles of one's collection, where its add-on names one.
            "franchise" => {
                let kind = text(&request, "type")?;
                let id = text(&request, "id")?;
                let addon = addon::normalize(text(&request, "addon_url")?, true)?;
                let key = db::identity(kind, id, &addon);
                let found = self.with_db(|db| db::franchise(db, &key))?;
                let (name, titles) = found.unwrap_or_default();
                let metas: Vec<Value> = titles.into_iter().map(db::Media::into_value).collect();
                Ok(json!({"name":name,"metas":metas}))
            }
            "diagnostics" => self.diagnostics(),
            _ => bail!("Unknown operation"),
        }
    }
    async fn refresh_addon(&self, a: &Addon) -> Result<Value> {
        let fetched = self
            .fetch(&a.url, a.allow_http, 3600, 86400, Lane::Background)
            .await?;
        let manifest = addon::validate_manifest(fetched.body)?;
        let (url, stored, generation) = (a.url.clone(), manifest.to_string(), a.generation.clone());
        let updated = self
            .db(move |core, db| {
                let updated = db.execute(
                    "UPDATE addons SET manifest=?2,generation=lower(hex(randomblob(16))) WHERE url=?1 AND generation=?3",
                    params![url, stored, generation],
                )? > 0;
                core.addons_changed();
                Ok(updated)
            })
            .await?;
        ensure!(
            updated,
            "Addon changed or was removed during refresh; stale response ignored"
        );
        let mut refreshed = a.clone();
        refreshed.manifest = manifest.into();
        Ok(refreshed.descriptor())
    }
    async fn refresh(&self, req: &Value) -> Result<Value> {
        let mut jobs = JoinSet::new();
        for (i, a) in self.active_for(req)?.into_iter().enumerate() {
            let core = self.clone();
            jobs.spawn(async move {
                let result = core.refresh_addon(&a).await;
                (
                    i,
                    match result {
                        Ok(v) => json!({"addon":v}),
                        Err(e) => {
                            json!({"addon":a.descriptor(),"error":addon::redact(e.to_string())})
                        }
                    },
                )
            });
        }
        let results = collect(&mut jobs).await?;
        Ok(
            json!({"results":results,"addons":self.installed()?.iter().map(Addon::descriptor).collect::<Vec<_>>()}),
        )
    }
    async fn catalog_request(&self, req: &Value) -> Result<Value> {
        let a = self.get_addon(text(req, "addon_url")?)?;
        self.catalog(
            &a,
            text(req, "type")?,
            text(req, "id")?,
            &extras(req)?,
            boolean(req, "force", false)?,
        )
        .await
    }
    async fn catalog(
        &self,
        a: &Addon,
        kind: &str,
        id: &str,
        extras: &Map<String, Value>,
        force: bool,
    ) -> Result<Value> {
        let catalog = a
            .catalog(kind, id)
            .context("Catalog not declared by addon")?;
        addon::validate_extras(catalog, extras)?;
        let url = addon::endpoint(&a.url, "catalog", kind, id, extras)?;
        self.cached_resource(a, &url, kind, Asked::Catalog, force, Lane::Background)
            .await
    }
    /// A title's details, from its add-on; where that one was removed (or set up again, which
    /// gives it another link) from any other that knows the id, else as they were stored.
    async fn meta_request(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        let own = self.get_addon(text(req, "addon_url")?);
        let a = match own {
            Ok(a) => {
                ensure!(
                    a.supports("meta", kind, id),
                    "Addon does not support this metadata identity"
                );
                a
            }
            Err(gone) => {
                let other = self
                    .active()?
                    .into_iter()
                    .find(|a| a.names_ids("meta") && a.supports("meta", kind, id));
                match other {
                    Some(a) => a,
                    None => return self.stored_details(req, kind, id, gone).await,
                }
            }
        };
        let url = addon::endpoint(&a.url, "meta", kind, id, &Map::new())?;
        let force = boolean(req, "force", false)?;
        // Asked for many titles at once by something nobody waits for, they take no turn from
        // the page that is being opened.
        let lane = if boolean(req, "background", false)? {
            Lane::Background
        } else {
            Lane::Interactive
        };
        self.cached_resource(&a, &url, kind, Asked::Details, force, lane)
            .await
    }
    async fn stored_details(
        &self,
        req: &Value,
        kind: &str,
        id: &str,
        gone: anyhow::Error,
    ) -> Result<Value> {
        let addon = addon::normalize(text(req, "addon_url")?, true)?;
        let key = db::identity(kind, id, &addon);
        let stored = self.db(move |_, db| db::media_item(db, &key)).await?;
        match stored.filter(|m| m.meta["name"].is_string()) {
            Some(m) => Ok(json!({"meta":m.meta,"cached":true,"stale":true})),
            None => Err(gone),
        }
    }
    async fn cached_resource(
        &self,
        a: &Addon,
        url: &str,
        kind: &str,
        asked: Asked,
        force: bool,
        lane: Lane,
    ) -> Result<Value> {
        let key = url.to_owned();
        let stored: Option<(String, i64)> = self
            .db(move |_, db| {
                Ok(db
                    .query_row("SELECT body,expires FROM cache WHERE key=?1", [key], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?)
            })
            .await?;
        let cached =
            stored.and_then(|(s, e)| serde_json::from_str::<Value>(&s).ok().map(|v| (v, e)));
        if !force {
            if let Some((v, e)) = &cached {
                if *e > db::now() {
                    let mut v = v.clone();
                    v["cached"] = json!(true);
                    return Ok(v);
                }
            }
        }
        // Details kept from before are told, and asked for again behind. A film's hardly change:
        // its own are told at once. A series' wait a moment, for an episode may have come out
        // since; on a line that has gone silent the ones kept are better than none.
        if let Some((mut v, _)) = cached.clone().filter(|_| asked == Asked::Details && !force) {
            v["cached"] = json!(true);
            let film = kind == "movie";
            let lane = if film { Lane::Background } else { lane };
            let (core, a, url) = (self.clone(), a.clone(), url.to_owned());
            let kind = kind.to_owned();
            let newer = tokio::spawn(async move {
                let ask = core.fetch_resource(&a, &url, &kind, asked, lane, cached);
                core.single_flight(format!("resource:{url}"), ask).await
            });
            if film {
                return Ok(v);
            }
            return match tokio::time::timeout(DETAILS_PATIENCE, newer).await {
                Ok(Ok(answer)) => answer.map(unshared),
                _ => {
                    v["stale"] = json!(true);
                    Ok(v)
                }
            };
        }
        // Concurrent callers for the same URL (a Home row and its prefetch, two screens asking
        // for one title) share one network request and its stored result.
        self.single_flight(
            format!("resource:{url}"),
            self.fetch_resource(a, url, kind, asked, lane, cached),
        )
        .await
        .map(unshared)
    }
    async fn fetch_resource(
        &self,
        a: &Addon,
        url: &str,
        kind: &str,
        asked: Asked,
        lane: Lane,
        cached: Option<(Value, i64)>,
    ) -> Result<Arc<Value>> {
        let default_ttl = match asked {
            Asked::Catalog => 900,
            Asked::Details => 21600,
        };
        let fetched = match self
            .fetch(url, a.allow_http, default_ttl, 86400, lane)
            .await
        {
            Ok(f) => f,
            Err(e) => return stale_or_error(cached, e).map(Arc::new),
        };
        let mut body = fetched.body;
        if asked == Asked::Catalog {
            // (Nothing found is an empty list, no list, or the null some serializers write.)
            if body["metas"].is_null() {
                body["metas"] = json!([]);
            }
            if !body["metas"].is_array() {
                return stale_or_error(cached, anyhow!("Addon metas must be an array"))
                    .map(Arc::new);
            }
        } else if !body.get("meta").is_some_and(Value::is_object) {
            return stale_or_error(cached, anyhow!("Addon did not return metadata")).map(Arc::new);
        }
        // Preserve inline metadata streams in fresh responses, never in persistent caches.
        let has_inline_streams = db::contains_streams(&body);
        let (key, kind, addon_url) = (url.to_owned(), kind.to_owned(), a.url.clone());
        let (persist, must_revalidate, ttl) =
            (fetched.persist, fetched.must_revalidate, fetched.ttl);
        let mut body = self.db(move |core, db| {
            let mut persistent = Cow::Borrowed(&body);
            if has_inline_streams {
                db::strip_streams(persistent.to_mut());
            }
            if persist {
                // Dropping inline streams would change exclusive playback semantics, and `no-cache`
                // must never be served stale without revalidation. Keep only sanitized metadata index.
                if has_inline_streams || must_revalidate {
                    db.execute("DELETE FROM cache WHERE key=?1", [&key])?;
                } else {
                    db.execute(
                        "INSERT INTO cache(key,body,expires,updated) VALUES(?1,?2,?3,?4)
                         ON CONFLICT(key) DO UPDATE SET body=excluded.body,expires=excluded.expires,updated=excluded.updated",
                        params![key, persistent.to_string(), db::now() + ttl, db::now()],
                    )?;
                }
                db::cache_metas(db, &persistent, &kind, &addon_url)?;
                if core.prune_due() {
                    prune_cache(db)?;
                }
            } else {
                db.execute("DELETE FROM cache WHERE key=?1", [&key])?;
            }
            drop(persistent);
            Ok(body)
        })
        .await?;
        body["cached"] = json!(false);
        Ok(Arc::new(body))
    }
    /// Runs `work` once for every concurrent caller asking with the same `key`; callers that
    /// arrive while it runs get its answer. A finished answer is not kept: the next caller after
    /// it fetches (or reads its cache) again.
    async fn single_flight(
        &self,
        key: String,
        work: impl std::future::Future<Output = Result<Arc<Value>>>,
    ) -> Result<Arc<Value>> {
        let flight: Flight = {
            let mut flights = self
                .inner
                .flights
                .lock()
                .map_err(|_| anyhow!("Request state lock poisoned"))?;
            flights.entry(key.clone()).or_default().clone()
        };
        let answer = flight
            .get_or_init(|| async { work.await.map_err(|e| addon::redact(e.to_string())) })
            .await
            .clone();
        if let Ok(mut flights) = self.inner.flights.lock() {
            if flights
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, &flight))
            {
                flights.remove(&key);
            }
        }
        answer.map_err(|e| anyhow!(e))
    }
    /// Whether this stored response should also prune the cache: at most once per
    /// `PRUNE_EVERY` stored responses and `PRUNE_INTERVAL`, and never while Home is loading its
    /// first shelves, which would wait for it.
    fn prune_due(&self) -> bool {
        let Ok(mut state) = self.inner.prune.lock() else {
            return false;
        };
        state.writes = state.writes.saturating_add(1);
        let last = *state.last.get_or_insert_with(Instant::now);
        let due = state.writes >= PRUNE_EVERY && last.elapsed() >= PRUNE_INTERVAL;
        if due {
            state.writes = 0;
            state.last = Some(Instant::now());
        }
        due
    }
    fn matching(&self, req: &Value, resource: &str, kind: &str, id: &str) -> Result<Vec<Addon>> {
        let addons = if let Some(url) = req.get("addon_url") {
            vec![self.get_addon(url.as_str().context("addon_url must be a string")?)?]
        } else {
            self.active()?
        };
        Ok(addons
            .into_iter()
            .filter(|a| a.supports(resource, kind, id))
            .collect())
    }
    async fn streams_targets(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        let targets = self
            .matching(req, "stream", kind, id)?
            .into_iter()
            .map(|a| json!({"addon_name": a.name(), "addon_url": a.url}))
            .collect::<Vec<_>>();
        Ok(json!({"targets": targets}))
    }
    async fn streams(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        // An optional addon_url narrows this to one addon (resolved and
        // normalized by `matching`): the UI fans out one call per addon so
        // results stream in instead of waiting for the slowest addon.
        let force = req["force"] == true;
        let mut jobs = JoinSet::new();
        for (i, a) in self
            .matching(req, "stream", kind, id)?
            .into_iter()
            .enumerate()
        {
            let url = addon::endpoint(&a.url, "stream", kind, id, &Map::new())?;
            let core = self.clone();
            jobs.spawn(async move {
                let result=core.stream_resource(&a,&url,force).await;
                let group=match result {
                    Ok(v)=>json!({"addon_url":a.url,"addon_name":a.name(),"streams":unshared(v)}),
                    Err(e)=>json!({"addon_url":a.url,"addon_name":a.name(),"streams":[],"error":addon::redact(e.to_string())}),
                };
                (i,group)
            });
        }
        Ok(json!({"groups":collect(&mut jobs).await?}))
    }
    async fn stream_resource(&self, a: &Addon, url: &str, force: bool) -> Result<Arc<Value>> {
        if !force {
            let mut cache = self
                .inner
                .streams
                .lock()
                .map_err(|_| anyhow!("Stream lock poisoned"))?;
            cache.retain(|_, (until, _, _)| *until > Instant::now());
            if let Some((_, v, _)) = cache.get(url) {
                return Ok(v.clone());
            }
        }
        // Play and a background prefetch of the same title share one request.
        self.single_flight(format!("streams:{url}"), self.fetch_streams(a, url))
            .await
    }
    /// An add-on's list, kept for as long as it may be within the memory it is given.
    async fn fetch_streams(&self, a: &Addon, url: &str) -> Result<Arc<Value>> {
        const MAX_BYTES: usize = 16 * 1024 * 1024;
        let mut fetched = self
            .fetch(url, a.allow_http, 60, 180, Lane::Streams)
            .await?;
        // Nothing found: an empty list, no list, or null.
        let streams = Some(fetched.body["streams"].take()).filter(|s| !s.is_null());
        let streams = Arc::new(streams.unwrap_or_else(|| json!([])));
        ensure!(streams.is_array(), "Addon streams must be an array");
        if fetched.persist && fetched.ttl > 0 && fetched.size <= MAX_BYTES {
            let mut cache = self
                .inner
                .streams
                .lock()
                .map_err(|_| anyhow!("Stream lock poisoned"))?;
            cache.retain(|_, (until, _, _)| *until > Instant::now());
            let kept: usize = cache.values().map(|(_, _, size)| size).sum();
            if cache.len() >= 64 || kept + fetched.size > MAX_BYTES {
                cache.clear();
            }
            let until = Instant::now() + Duration::from_secs(fetched.ttl as u64);
            cache.insert(url.to_owned(), (until, streams.clone(), fetched.size));
        }
        Ok(streams)
    }
    async fn subtitles(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        let extra = extras(req)?;
        let mut jobs = JoinSet::new();
        for (i, a) in self
            .matching(req, "subtitles", kind, id)?
            .into_iter()
            .enumerate()
        {
            let url = addon::endpoint(&a.url, "subtitles", kind, id, &extra)?;
            let core = self.clone();
            jobs.spawn(async move {
                let v=match core.fetch(&url,a.allow_http,0,0,Lane::Interactive).await {
                    Ok(f)=>match f.body.get("subtitles").filter(|v| !v.is_null()) {
                        None=>json!({"subtitles":[]}),
                        Some(Value::Array(list))=>json!({"subtitles":nameable(&a.url,list)}),
                        _=>json!({"subtitles":[],"error":"Addon subtitles must be an array","addon_url":a.url}),
                    },
                    Err(e)=>json!({"subtitles":[],"error":addon::redact(e.to_string()),"addon_url":a.url}),
                };
                (i,v)
            });
        }
        let groups = collect(&mut jobs).await?;
        let subtitles = groups
            .iter()
            .filter_map(|g| g["subtitles"].as_array())
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        let errors = groups
            .iter()
            .filter(|g| g.get("error").is_some())
            .cloned()
            .collect::<Vec<_>>();
        Ok(json!({"subtitles":subtitles,"errors":errors}))
    }
    /// The catalogs one search queries: bounded per addon and overall, with the
    /// request extras validated once.
    fn search_plan(&self, req: &Value) -> Result<Vec<SearchTarget>> {
        let query = text(req, "query")?.trim();
        ensure!(!query.is_empty(), "Search query is empty");
        let mut base = extras(req)?;
        base.insert("search".into(), json!(query));
        let mut plan = Vec::new();
        'addons: for a in self.active_for(req)? {
            // One immutable copy per addon: the manifest is large and untrusted.
            let addon = Arc::new(a);
            let mut catalogs = 0;
            for c in addon.manifest["catalogs"].as_array().into_iter().flatten() {
                if !addon::searchable(c) {
                    continue;
                }
                let (Some(kind), Some(id)) = (c["type"].as_str(), c["id"].as_str()) else {
                    continue;
                };
                if plan.len() >= MAX_SEARCH_TASKS {
                    break 'addons;
                }
                if catalogs >= MAX_SEARCH_CATALOGS_PER_ADDON {
                    break; // this addon is capped; the remaining addons still search
                }
                if addon::validate_extras(c, &base).is_err() {
                    continue;
                }
                catalogs += 1;
                plan.push(SearchTarget {
                    addon: Arc::clone(&addon),
                    kind: kind.to_owned(),
                    id: id.to_owned(),
                    extra: base.clone(),
                });
            }
        }
        Ok(plan)
    }
    /// Asks every add-on with a searchable catalogue at once; `each` hears of every answer as it
    /// comes, so that one slow add-on holds nobody else's titles back. Dropping the future drops
    /// the requests. (`skip`: hosts that are not asked.)
    pub async fn search(&self, req: &Value, each: impl Fn(&Value)) -> Result<Value> {
        let mut jobs = JoinSet::new();
        for (i, target) in self.search_plan(req)?.into_iter().enumerate() {
            let core = self.clone();
            jobs.spawn(async move {
                let SearchTarget { addon: a, kind, id, extra } = target;
                let result=core.catalog(&a,&kind,&id,&extra,false).await;
                let mut group=json!({"addon_name":a.name(),"addon_url":a.url,"catalog_id":id,"type":kind,"metas":[]});
                match result {
                    Ok(mut v)=>{
                        group["metas"]=v["metas"].take();
                        group["cached"]=v["cached"].take();
                        if let Some(e)=v.get("error") {group["error"]=e.clone();}
                        if let Some(stale)=v.get("stale") {group["stale"]=stale.clone();}
                    },
                    Err(e)=>group["error"]=json!(addon::redact(e.to_string())),
                }
                (i,group)
            });
        }
        let mut groups = Vec::new();
        while let Some(done) = jobs.join_next().await {
            let (i, group): (usize, Value) = done.context("Addon worker failed")?;
            each(&group);
            groups.push((i, group));
        }
        groups.sort_by_key(|(i, _)| *i);
        let groups: Vec<Value> = groups.into_iter().map(|(_, group)| group).collect();
        Ok(json!({"groups":groups}))
    }
    fn playback(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        let addon = addon::normalize(text(req, "addon_url")?, true)?;
        let video = text(req, "video_id")?;
        let key = db::identity(kind, id, &addon);
        self.with_db(|db| {
            let state = db.query_row(
                &format!("SELECT {} FROM playback WHERE media_key=?1 AND video_id=?2",db::VIDEO_COLUMNS),
                params![key,video],
                db::video_value,
            ).optional()?;
            Ok(state.unwrap_or_else(|| json!({"video_id":video,"position_ms":0,"duration_ms":0,"watched_ms":0,"watched":false,"again":false})))
        })
    }
    /// All per-episode playback entries for one title (scoped by addon_url when provided).
    fn playback_all(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?.to_owned();
        let id = text(req, "id")?.to_owned();
        let scoped_key = match req
            .get("addon_url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(url) => Some(db::identity(&kind, &id, &addon::normalize(url, true)?)),
            None => None,
        };
        self.with_db(|db| {
            let columns = db::VIDEO_COLUMNS;
            let entries = if let Some(key) = scoped_key {
                let mut q = db.prepare_cached(&format!(
                    "SELECT {columns} FROM playback WHERE media_key=?1 AND (watched<>0 OR position_ms>0 OR watched_ms>0)",
                ))?;
                let rows = q
                    .query_map([key], db::video_value)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            } else {
                let mut q = db.prepare_cached(&format!(
                    "SELECT {columns} FROM playback
                     WHERE media_key IN (SELECT key FROM media WHERE type=?1 AND raw_id=?2)
                       AND (watched<>0 OR position_ms>0 OR watched_ms>0)",
                ))?;
                let rows = q
                    .query_map(params![kind, id], db::video_value)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            Ok(json!({ "entries": entries }))
        })
    }
    /// Videos of a title marked watched (by hand, or by measured playback), scoped by addon_url when provided.
    fn watched_videos(&self, req: &Value) -> Result<Value> {
        let kind = text(req, "type")?.to_owned();
        let id = text(req, "id")?.to_owned();
        let scoped_key = match req
            .get("addon_url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(url) => Some(db::identity(&kind, &id, &addon::normalize(url, true)?)),
            None => None,
        };
        self.with_db(|db| {
            let ids = if let Some(key) = scoped_key {
                let mut q = db.prepare_cached(
                    "SELECT video_id FROM playback WHERE media_key=?1 AND watched<>0",
                )?;
                let rows = q
                    .query_map([key], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            } else {
                let mut q = db.prepare_cached(
                    "SELECT p.video_id FROM playback p JOIN media m ON m.key=p.media_key
                     WHERE m.type=?1 AND m.raw_id=?2 AND p.watched<>0",
                )?;
                let rows = q
                    .query_map(params![kind, id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            Ok(json!({ "video_ids": ids }))
        })
    }
    /// Everything watched or started, latest first, with when it was last seen (unix seconds).
    fn history(&self, req: &Value) -> Result<Value> {
        let limit = req["limit"].as_u64().unwrap_or(600).clamp(1, 1_000_000) as i64;
        let rows = self.with_db(|db| db::history(db, limit))?;
        let items: Vec<Value> = rows
            .into_iter()
            .map(|(media, seen, played)| {
                let mut item = media.into_value();
                item["seen"] = json!(seen);
                item["played"] = json!(played);
                item
            })
            .collect();
        Ok(json!({ "items": items }))
    }
    fn mutate(&self, req: &Value) -> Result<Value> {
        let op = text(req, "op")?;
        let kind = text(req, "type")?;
        let id = text(req, "id")?;
        let addon = addon::normalize(text(req, "addon_url")?, true)?;
        let empty_meta = json!({});
        let meta = req.get("meta").unwrap_or(&empty_meta);
        ensure!(meta.is_object(), "meta must be an object");
        self.with_db(|db| {
            let tx=db.transaction()?;
            let key=db::upsert_meta(&tx,kind,id,&addon,meta)?;
            // Keep any prior deletion tombstone as a permanent lower bound against older episode
            // playback from other devices, and ensure new local user mutations strictly post-date it.
            let deleted_at: Option<i64> = tx
                .query_row("SELECT deleted_at FROM deleted_media WHERE key=?1", [&key], |r| r.get(0))
                .optional()?;
            let had_history=db::title_state(&tx,&key)?.0;
            let ts = db::change_time(db::last_change(&tx,&key)?).max(deleted_at.map_or(0, |t| t.saturating_add(1)));
            // Each half of a title that changes (its marks, or the place in it) is stamped by
            // itself: the other one keeps its time, and wins or loses on another device by that.
            db::settle_times(&tx,&key)?;
            let mut kept=false;
            match op {
                "set_library"=>{
                    tx.execute("UPDATE media SET saved=?2,updated=?3,marks_at=?3 WHERE key=?1",params![key,boolean(req,"saved",false)?,ts])?;
                },
                "mark_watched"=>{
                    let watched=boolean(req,"watched",true)?;
                    if !watched {
                        // A film watched through is unmarked to watch again: timestamp the reset so
                        // other devices receive the unmark in sync_changes.
                        unmark_video(&tx,&key,id,ts,false)?;
                        // (A mark without a time is from when four fifths were enough for one.)
                        tx.execute(
                            "UPDATE media SET place_at=?2,position_ms=CASE WHEN duration_ms>0
                               AND position_ms*10>=duration_ms*(CASE WHEN watched_at IS NULL THEN 8 ELSE 9 END) THEN 0 ELSE position_ms END,
                               watched_ms=(SELECT COALESCE(SUM(watched_ms),0) FROM playback WHERE media_key=?1) WHERE key=?1",
                            params![key,ts],
                        )?;
                    }
                    tx.execute("UPDATE media SET watched=?2,updated=?3,marks_at=?3,watched_at=?3 WHERE key=?1",params![key,watched,ts])?;
                },
                "mark_videos"=>{
                    // Episodes you say you watched (or not), without touching where you are.
                    let watched=boolean(req,"watched",true)?;
                    let videos=req["video_ids"].as_array().context("video_ids must be an array")?;
                    ensure!(videos.len()<=MAX_VIDEOS,"Too many videos");
                    for v in videos {
                        let v=v.as_str().filter(|v| !v.is_empty() && v.len()<=512).context("Invalid video id")?;
                        if watched {
                            tx.prepare_cached(
                                "INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,updated,watched,mark_at,place_at) VALUES(?1,?2,0,0,0,?3,1,?3,0)
                                 ON CONFLICT(media_key,video_id) DO UPDATE SET watched=1,mark_at=excluded.mark_at,
                                   place_at=COALESCE(playback.place_at,playback.updated),updated=excluded.updated",
                            )?.execute(params![key,v,ts])?;
                        } else {
                            unmark_video(&tx,&key,v,ts,true)?;
                            // The episode the title stands at: at its end it starts over.
                            tx.prepare_cached(
                                "UPDATE media SET position_ms=0,place_at=?3 WHERE key=?1 AND video_id=?2 AND position_ms>0
                                   AND EXISTS (SELECT 1 FROM playback WHERE media_key=?1 AND video_id=?2 AND position_ms=0)",
                            )?.execute(params![key,v,ts])?;
                        }
                    }
                    // The title's measured total follows its episodes.
                    tx.execute("UPDATE media SET watched_ms=(SELECT COALESCE(SUM(watched_ms),0) FROM playback WHERE media_key=?1),updated=?2 WHERE key=?1",params![key,ts])?;
                },
                "forget" if tx.query_row("SELECT saved<>0 OR liked<>0 FROM media WHERE key=?1",[&key],|r|r.get::<_,bool>(0))? => {
                    // A saved or liked title stays: only where you left it, what you watched and its
                    // marks go. The cleared rows are newer than what they replace, so sync_changes
                    // carries the clearing to other devices.
                    kept=true;
                    tx.execute("UPDATE playback SET position_ms=0,duration_ms=0,watched_ms=0,watched=0,updated=?2,mark_at=?2,place_at=?2 WHERE media_key=?1",params![key,ts])?;
                    tx.execute(
                        "UPDATE media SET watched=0,position_ms=0,duration_ms=0,watched_ms=0,video_id=NULL,updated=?2,marks_at=?2,place_at=?2,watched_at=?2 WHERE key=?1",
                        params![key,ts],
                    )?;
                },
                "leave"=>{
                    // Off Continue watching: the place in what is under way goes, and nothing else.
                    // What was watched stays watched, the film itself too.
                    tx.execute(
                        "UPDATE playback SET position_ms=0,duration_ms=0,watched_ms=0,mark_at=COALESCE(mark_at,updated),place_at=?2,updated=?2
                         WHERE media_key=?1 AND video_id=(SELECT COALESCE(video_id,raw_id) FROM media WHERE key=?1)",
                        params![key,ts],
                    )?;
                    tx.execute(
                        "UPDATE media SET position_ms=0,duration_ms=0,updated=?2,place_at=?2,
                           watched_ms=(SELECT COALESCE(SUM(watched_ms),0) FROM playback WHERE media_key=?1) WHERE key=?1",
                        params![key,ts],
                    )?;
                },
                "forget"=>{
                    // Stop tracking a title: record a tombstone so older playback from another device cannot resurrect it.
                    tx.execute(
                        "INSERT INTO deleted_media(key,deleted_at) VALUES(?1,?2)
                         ON CONFLICT(key) DO UPDATE SET deleted_at=MAX(deleted_media.deleted_at,excluded.deleted_at)",
                        params![key,ts],
                    )?;
                    tx.execute("DELETE FROM playback WHERE media_key=?1",params![key])?;
                    tx.execute("DELETE FROM media WHERE key=?1",params![key])?;
                },
                "feedback"=>{
                    let value=req["value"].as_i64().context("Feedback value must be -1, 0, or 1")?;
                    ensure!((-1..=1).contains(&value),"Feedback value must be -1, 0, or 1");
                    tx.execute("UPDATE media SET liked=?2,updated=?3,marks_at=?3 WHERE key=?1",params![key,value,ts])?;
                },
                "progress"=>{
                    let position=nonnegative(req,"position_ms",None)?;
                    let duration=nonnegative(req,"duration_ms",None)?;
                    let watched=nonnegative(req,"watched_ms",Some(0))?;
                    // Measured playback since the player's previous report, added to what is stored,
                    // so a film watched over several sessions adds up.
                    let added=nonnegative(req,"watched_add_ms",Some(0))?;
                    let video=if req.get("video_id").is_some() { text(req,"video_id")? } else { id };
                    // Where the credits begin, when somebody knows: the video is over from there.
                    let credits=nonnegative(req,"credits_ms",Some(0))?;
                    let over_from=(credits*2>=duration && credits<duration).then_some(credits).filter(|c| *c>0);
                    let position=if over_from.is_some_and(|c| position>=c) { duration } else { position };
                    let known:i64=tx.query_row(
                        "SELECT duration_ms FROM playback WHERE media_key=?1 AND video_id=?2",
                        params![key,video],|r|r.get(0)).optional()?.unwrap_or(0);
                    if duration>0 && duration<=CLIP_MS && known>=duration*CLIP_OF {
                        tx.commit()?;
                        return Ok(json!({"ignored":true}));
                    }
                    // A report with position 0 / unknown duration (a player that has not loaded yet)
                    // must not erase a stored non-zero value; only an explicit `reset` may.
                    let reset=boolean(req,"reset",false)?;
                    // Cumulative measured playback per video, never inferred from seeking.
                    tx.execute(
                        "INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,updated,mark_at,place_at) VALUES(?1,?2,?3,?4,?5,?6,0,?6)
                         ON CONFLICT(media_key,video_id) DO UPDATE SET
                         position_ms=CASE WHEN excluded.position_ms=0 AND NOT ?7 THEN playback.position_ms ELSE excluded.position_ms END,
                         duration_ms=CASE WHEN excluded.duration_ms=0 AND NOT ?7 THEN playback.duration_ms ELSE excluded.duration_ms END,
                         watched_ms=MAX(playback.watched_ms,excluded.watched_ms),
                         mark_at=COALESCE(playback.mark_at,playback.updated),place_at=excluded.place_at,updated=excluded.updated",
                        params![key,video,position,duration,watched,ts,reset],
                    )?;
                    let (position,duration):(i64,i64)=tx.query_row(
                        "SELECT position_ms,duration_ms FROM playback WHERE media_key=?1 AND video_id=?2",
                        params![key,video],|r|Ok((r.get(0)?,r.get(1)?)))?;
                    if added>0 {
                        tx.execute(
                            "UPDATE playback SET watched_ms=CASE WHEN MAX(duration_ms,?4)>0 THEN MIN(watched_ms+?3,MAX(duration_ms,?4)) ELSE watched_ms+?3 END WHERE media_key=?1 AND video_id=?2",
                            params![key,video,added,duration],
                        )?;
                    }
                    // Watched is: at its end (its credits, or nine tenths of it), with four fifths of
                    // what comes before that really played, never jumped over. Use retained measured
                    // time, including when the incoming report omits it or comes from a fresh player
                    // session with a smaller counter.
                    tx.execute(
                        "UPDATE playback SET watched=1,mark_at=?4 WHERE media_key=?1 AND video_id=?2 AND watched=0
                           AND duration_ms>0 AND watched_ms*5>=COALESCE(?3,duration_ms)*4 AND position_ms*10>=duration_ms*9",
                        params![key,video,over_from,ts],
                    )?;
                    let total:i64=tx.query_row("SELECT COALESCE(SUM(watched_ms),0) FROM playback WHERE media_key=?1",[&key],|r|r.get(0))?;
                    tx.execute(
                        "UPDATE media SET position_ms=?2,duration_ms=?3,watched_ms=?4,video_id=?5,updated=?6,place_at=?6 WHERE key=?1",
                        params![key,position,duration,total,video,ts],
                    )?;
                    if kind=="movie" && tx.query_row("SELECT watched FROM playback WHERE media_key=?1 AND video_id=?2",params![key,video],|r|r.get::<_,bool>(0))? {
                        tx.execute("UPDATE media SET watched=1,watched_at=?2,marks_at=?2 WHERE key=?1 AND watched=0",params![key,ts])?;
                    }
                },
                _=>unreachable!(),
            }
            if op!="forget" && had_history && !db::title_state(&tx,&key)?.0 {
                db::record_cleared(&tx,&key,ts)?;
            }
            tx.commit()?;
            if op=="forget" { return Ok(json!({"forgotten":key,"kept":kept,"updated":ts})); }
            // The player reports every ten seconds and reads no answer: a series' whole episode
            // list is not parsed and copied for it.
            if boolean(req,"quiet",false)? { return Ok(json!({"updated":ts})); }
            let item=db::media_item(db,&key)?.context("History item missing")?;
            Ok(json!({"item":item.value()}))
        })
    }
    fn diagnostics(&self) -> Result<Value> {
        let mut result = self.with_db(|db| {
            let count = |table: &str| -> Result<i64> {
                Ok(db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)
            };
            Ok(json!({
                "schema_version":3,"addons":count("addons")?,"cache_entries":count("cache")?,
                "items":count("media")?,"playback_entries":count("playback")?,
                "network_concurrency":STREAM_REQUESTS+INTERACTIVE_REQUESTS+BACKGROUND_REQUESTS,
                "network_lanes":{"streams":STREAM_REQUESTS,"interactive":INTERACTIVE_REQUESTS,"background":BACKGROUND_REQUESTS},
                "stream_urls_persisted":false
            }))
        })?;
        result["memory_stream_entries"] = json!(self
            .inner
            .streams
            .lock()
            .map_err(|_| anyhow!("Stream lock poisoned"))?
            .len());
        Ok(result)
    }

    /// Downloads one subtitle document for the player and returns its parsed cues.
    ///
    /// VLC keeps downloaded subtitle files and reuses them; here the raw file is
    /// cached under the app data directory for the same reason, while the parsed
    /// cues are what the Compose caption consumes. Parsing itself lives in
    /// `subtitle.rs` so the Android layer never duplicates subtitle format logic.
    async fn subtitle_file(&self, req: &Value) -> Result<Value> {
        let url = text(req, "url")?.trim().to_owned();
        let parsed = url::Url::parse(&url).context("Invalid subtitle URL")?;
        let allow_http = boolean(req, "allow_http", false)?;
        addon::validate_transport(&parsed, allow_http)?;
        // The subtitle's declared language picks the legacy code page of a non-Unicode file.
        let lang = req
            .get("lang")
            .and_then(Value::as_str)
            .filter(|l| !l.is_empty() && l.len() <= 64)
            .map(str::to_owned);
        // Parse a cache hit once; an unreadable cached file is dropped and refetched.
        // ASS/SSA subtitles are passed verbatim to libmpv, so they are cached without cue parsing.
        // File reads and parsing run on the blocking pool.
        let cached = {
            let (core, url, lang) = (self.clone(), url.clone(), lang.clone());
            blocking(move || {
                let hit = core
                    .inner
                    .subtitles
                    .read_with_policy(&url, allow_http)
                    .and_then(|(bytes, path)| {
                        if subtitle::is_ass(&bytes) {
                            return Some((bytes, path, Vec::new(), true));
                        }
                        match subtitle::parse_for_lang(&bytes, lang.as_deref()) {
                            Ok(cues) if !cues.is_empty() => Some((bytes, path, cues, false)),
                            _ => {
                                core.inner.subtitles.remove(&url);
                                None
                            }
                        }
                    });
                Ok(hit)
            })
            .await?
        };
        let from_cache = cached.is_some();
        let (bytes, existing_path, cacheable, expiry, used_http, cues, ass) = match cached {
            Some((bytes, path, cues, ass)) => (bytes, Some(path), true, None, false, cues, ass),
            None => {
                let (bytes, path, cacheable, expiry, used_http) = match self
                    .download_subtitle(&url, allow_http)
                    .await
                {
                    Ok((bytes, cacheable, expiry, http)) => (bytes, None, cacheable, expiry, http),
                    // Out of reach (a flight, the server down): the copy kept from before,
                    // such as the one fetched along with a download, however old it is.
                    Err(error) => match self.inner.subtitles.read_stale(&url, allow_http) {
                        Some((bytes, path)) => (bytes, Some(path), true, None, false),
                        None => return Err(error),
                    },
                };
                let lang = lang.clone();
                blocking(move || {
                    // Kept as Unicode when its declared language told how to read it: the player
                    // that opens the file only has the bytes to go by.
                    let bytes = match subtitle::recoded(&bytes, lang.as_deref()) {
                        Some(text) if path.is_none() => text.into_bytes(),
                        _ => bytes,
                    };
                    if subtitle::is_ass(&bytes) {
                        Ok((bytes, path, cacheable, expiry, used_http, Vec::new(), true))
                    } else {
                        let cues = subtitle::parse_for_lang(&bytes, lang.as_deref())?;
                        Ok((bytes, path, cacheable, expiry, used_http, cues, false))
                    }
                })
                .await?
            }
        };
        ensure!(ass || !cues.is_empty(), "Subtitle has no readable cues");
        // On a hit keep its original deadline: reading must not refresh it.
        // no-store never leaves a file; no-cache gets an already-expired
        // marker but its path remains available for the user's export action.
        // The disk copy is best effort: a cache that cannot be written right now (Windows
        // sharing violation, antivirus, a full disk) still returns the subtitle, uncached.
        let (path, bytes) = if let Some(path) = existing_path {
            (Some(path.to_string_lossy().into_owned()), bytes)
        } else {
            let (core, url) = (self.clone(), url.clone());
            blocking(move || {
                let path = if cacheable {
                    match core
                        .inner
                        .subtitles
                        .store_with_policy(&url, &bytes, expiry, used_http)
                    {
                        Ok(path) => Some(path.to_string_lossy().into_owned()),
                        Err(error) => {
                            // The cache path names no URL; the error chain is the store's own.
                            eprintln!("veylo-core: subtitle cache write skipped: {error:#}");
                            core.inner.subtitles.remove(&url);
                            None
                        }
                    }
                } else {
                    core.inner.subtitles.remove(&url);
                    None
                };
                Ok((path, bytes))
            })
            .await?
        };
        let raw_ass = (ass && path.is_none())
            .then(|| subtitle::decode_bytes_for_lang(&bytes, lang.as_deref()));
        Ok(json!({
            "url": url,
            "count": cues.len(),
            "cached": from_cache,
            "cache_path": path,
            "raw_ass": raw_ass,
            "cues": cues.iter().map(|cue| json!({
                "start_ms": cue.start_ms,
                "end_ms": cue.end_ms,
                "text": cue.text,
            })).collect::<Vec<_>>(),
        }))
    }

    async fn download_subtitle(
        &self,
        url: &str,
        allow_http: bool,
    ) -> Result<(Vec<u8>, bool, Option<std::time::SystemTime>, bool)> {
        let _permit = self
            .lane(Lane::Interactive)
            .acquire()
            .await
            .context("Network scheduler closed")?;
        // One deadline for every redirect hop and the body, like add-on requests.
        tokio::time::timeout(
            addon::REQUEST_DEADLINE,
            self.download_subtitle_hops(url, allow_http),
        )
        .await
        .map_err(|_| anyhow!("Subtitle download failed: timed out"))?
    }
    async fn download_subtitle_hops(
        &self,
        url: &str,
        allow_http: bool,
    ) -> Result<(Vec<u8>, bool, Option<std::time::SystemTime>, bool)> {
        let mut target = url::Url::parse(url).context("Invalid subtitle URL")?;
        let mut cacheable = true;
        let mut used_http = false;
        let mut expiry = None;
        for redirects in 0..=3 {
            // A redirect is a separate network request and must not bypass
            // scoped consent, redirect to loopback, or inject URL credentials.
            addon::validate_transport(&target, allow_http)?;
            used_http |= target.scheme() == "http" && !is_loopback(&target);
            let sent_at = std::time::SystemTime::now();
            let mut response = self
                .inner
                .client
                .get(target.clone())
                .header(reqwest::header::USER_AGENT, "Veylo/1.0")
                .header(reqwest::header::ACCEPT, "*/*")
                .send()
                .await
                // The reqwest error chain carries the (token-bearing) subtitle URL; keep only its kind.
                .map_err(|e| anyhow!("Subtitle download failed: {}", describe_http_error(&e)))?;
            let received_at = std::time::SystemTime::now();
            let (may_store, hop_expiry) =
                subtitle_freshness(response.headers(), sent_at, received_at);
            cacheable &= may_store;
            let hop_expiry = Some(effective_subtitle_expiry(
                response.status().is_redirection(),
                hop_expiry,
                response.headers(),
                sent_at,
                received_at,
            ));
            expiry = match (expiry, hop_expiry) {
                (Some(a), Some(b)) => Some(std::cmp::min(a, b)),
                (None, value) | (value, None) => value,
            };
            if response.status().is_redirection() {
                ensure!(redirects < 3, "Too many subtitle redirects");
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .context("Invalid subtitle redirect")?;
                let next = target
                    .join(location)
                    .map_err(|_| anyhow!("Invalid subtitle redirect"))?;
                ensure!(
                    veylo_http::may_follow(&target, &next),
                    "Subtitle redirects to a place it may not name"
                );
                target = next;
                continue;
            }
            ensure!(
                response.status().is_success(),
                "Subtitle download failed: HTTP {}",
                response.status()
            );
            if let Some(length) = response.content_length() {
                ensure!(length <= subtitle::LIMIT as u64, "subtitle too large");
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|e| {
                anyhow!("Subtitle download interrupted: {}", describe_http_error(&e))
            })? {
                ensure!(
                    body.len() + chunk.len() <= subtitle::LIMIT,
                    "subtitle too large"
                );
                body.extend_from_slice(&chunk);
            }
            ensure!(!body.is_empty(), "Empty subtitle response");
            return Ok((body, cacheable, expiry, used_http));
        }
        bail!("Too many subtitle redirects")
    }
}
// No freshness on a redirect cannot establish that its destination is still
// correct. For final responses without explicit freshness, cap our local
// heuristic at one hour rather than refreshing it on every cache hit.
fn effective_subtitle_expiry(
    redirect: bool,
    expiry: Option<std::time::SystemTime>,
    headers: &reqwest::header::HeaderMap,
    sent_at: std::time::SystemTime,
    now: std::time::SystemTime,
) -> std::time::SystemTime {
    if let Some(expiry) = expiry {
        return expiry;
    }
    if redirect {
        return now;
    }
    // Apply the same Date/Age/response-delay calculation used for max-age,
    // with a bounded one-hour heuristic lifetime when no lifetime is supplied.
    let mut heuristic = headers.clone();
    heuristic.insert(
        reqwest::header::CACHE_CONTROL,
        reqwest::header::HeaderValue::from_static("max-age=3600"),
    );
    subtitle_freshness(&heuristic, sent_at, now)
        .1
        .unwrap_or(now)
}
/// Returns whether bytes may be stored and their absolute freshness deadline.
/// `None` means no explicit deadline; an unparseable freshness instruction is
/// immediately stale. `no-cache` can be stored for export, but never reused.
fn subtitle_freshness(
    headers: &reqwest::header::HeaderMap,
    sent_at: std::time::SystemTime,
    now: std::time::SystemTime,
) -> (bool, Option<std::time::SystemTime>) {
    use reqwest::header::{AGE, CACHE_CONTROL, DATE, EXPIRES};
    let mut may_store = true;
    let mut force_stale = false;
    let mut max_age: Option<u64> = None;
    for value in headers.get_all(CACHE_CONTROL).iter() {
        let Ok(value) = value.to_str() else {
            force_stale = true;
            continue;
        };
        for part in value.split(',') {
            let (name, value) = part.trim().split_once('=').unwrap_or((part.trim(), ""));
            if name.trim().eq_ignore_ascii_case("no-store") {
                may_store = false;
            }
            if name.trim().eq_ignore_ascii_case("no-cache") {
                force_stale = true;
            }
            if name.trim().eq_ignore_ascii_case("max-age") {
                match value.trim().trim_matches('"').parse::<u64>() {
                    Ok(seconds) => max_age = Some(max_age.map_or(seconds, |old| old.min(seconds))),
                    Err(_) => force_stale = true,
                }
            }
        }
    }
    let parse_single_date =
        |header: reqwest::header::HeaderName| -> Result<Option<std::time::SystemTime>, ()> {
            let all = headers.get_all(header);
            let mut values = all.iter();
            let Some(value) = values.next() else {
                return Ok(None);
            };
            if values.next().is_some() {
                return Err(());
            }
            Ok(Some(
                httpdate::parse_http_date(value.to_str().map_err(|_| ())?).map_err(|_| ())?,
            ))
        };
    let date = parse_single_date(DATE);
    let expires = parse_single_date(EXPIRES);
    let mut age_secs = 0u64;
    for value in headers.get_all(AGE).iter() {
        match value
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            Some(age) => age_secs = age_secs.max(age),
            None => force_stale = true,
        }
    }
    if date.is_err() || expires.is_err() {
        force_stale = true;
    }
    if force_stale {
        return (may_store, Some(now));
    }
    let date = date.ok().flatten().unwrap_or(now);
    let apparent_age = now.duration_since(date).unwrap_or_default().as_secs();
    let response_delay = now.duration_since(sent_at).unwrap_or_default().as_secs();
    let current_age = age_secs.saturating_add(response_delay).max(apparent_age);
    let lifetime = max_age.or_else(|| {
        expires
            .ok()
            .flatten()
            .map(|e| e.duration_since(date).unwrap_or_default().as_secs())
    });
    let deadline = lifetime.map(|seconds| {
        now.checked_add(Duration::from_secs(seconds.saturating_sub(current_age)))
            .unwrap_or(now)
    });
    (may_store, deadline)
}
/// Titles only the catalogues know that are kept, for Picks and Search.
const MAX_TITLES: i64 = 10_000;
/// Keeps at most 500 resource responses, 64 MiB of raw cache bodies and 10k catalog rows.
/// One transaction, so a crash never leaves the three limits half applied.
fn prune_cache(db: &mut rusqlite::Connection) -> Result<()> {
    // Counted from an index first: a store within its limits is not read at all.
    let titles: i64 = db.query_row("SELECT COUNT(*) FROM media", [], |r| r.get(0))?;
    let tx = db.transaction()?;
    tx.execute("DELETE FROM cache WHERE key IN (SELECT key FROM cache ORDER BY updated DESC,key LIMIT -1 OFFSET 500)",[])?;
    tx.execute("DELETE FROM cache WHERE key IN (
        SELECT key FROM (SELECT key,SUM(octet_length(body)) OVER (ORDER BY updated DESC,key) AS bytes FROM cache)
        WHERE bytes>67108864)",[])?;
    if titles <= MAX_TITLES + MAX_TITLES / 20 {
        tx.commit()?;
        return Ok(());
    }
    // Saved/history/feedback/episode-activity rows are never removed by catalog eviction.
    tx.execute("DELETE FROM media WHERE saved=0 AND watched=0 AND position_ms=0 AND watched_ms=0 AND liked=0
        AND NOT EXISTS (SELECT 1 FROM playback p WHERE p.media_key=media.key AND (p.watched<>0 OR p.position_ms>0 OR p.watched_ms>0))
        AND key IN (
        SELECT key FROM media WHERE saved=0 AND watched=0 AND position_ms=0 AND watched_ms=0 AND liked=0
        AND NOT EXISTS (SELECT 1 FROM playback p WHERE p.media_key=media.key AND (p.watched<>0 OR p.position_ms>0 OR p.watched_ms>0))
        ORDER BY updated DESC,key LIMIT -1 OFFSET ?1)",[MAX_TITLES])?;
    tx.commit()?;
    Ok(())
}
/// Runs synchronous storage/CPU work on the blocking pool. A panic inside becomes an error for
/// this one request instead of taking down the caller's task.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work).await.map_err(|e| {
        if e.is_panic() {
            anyhow!("Storage task panicked")
        } else {
            anyhow!("Storage task cancelled")
        }
    })?
}
/// A retry pause of 250–600 ms, spread so retries from many callers do not arrive together.
fn jitter() -> Duration {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64);
    let mut x = SEQUENCE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed) ^ nanos;
    // SplitMix64 finalizer.
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    Duration::from_millis(250 + x % 351)
}
/// A URL-free description of a transport failure; never `Display`/`source()` of the error itself.
fn describe_http_error(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else if e.is_redirect() {
        "bad redirect"
    } else if e.is_body() || e.is_decode() {
        "bad response body"
    } else {
        "request failed"
    }
}
/// An answer for one asker: its own when nobody else holds it, else a copy.
fn unshared(answer: Arc<Value>) -> Value {
    Arc::try_unwrap(answer).unwrap_or_else(|shared| (*shared).clone())
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    let s = v
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("Missing string field: {key}"))?;
    ensure!(
        !s.is_empty() && s.len() <= 16384,
        "Invalid string field: {key}"
    );
    Ok(s)
}
fn boolean(v: &Value, key: &str, default: bool) -> Result<bool> {
    v.get(key)
        .map(|v| {
            v.as_bool()
                .with_context(|| format!("{key} must be boolean"))
        })
        .unwrap_or(Ok(default))
}
fn extras(v: &Value) -> Result<Map<String, Value>> {
    match v.get("extra") {
        None => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        _ => bail!("extra must be an object"),
    }
}
fn read_installed(db: &rusqlite::Connection) -> Result<Vec<Addon>> {
    let mut s =
        db.prepare("SELECT url,manifest,allow_http,generation FROM addons ORDER BY rowid")?;
    let items = s.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, bool>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut addons = Vec::new();
    for item in items {
        let (url, manifest, allow_http, generation) = item?;
        addons.push(Addon {
            url,
            manifest: std::sync::Arc::new(serde_json::from_str(&manifest)?),
            allow_http,
            generation,
        });
    }
    Ok(addons)
}

/// A video is not watched after all: its measured time goes, and so does the place in it where
/// that was its end (it is unmarked to be watched again). `keep`: leave a dated record where
/// there was none, so that the unmark reaches the other devices.
fn unmark_video(
    tx: &rusqlite::Connection,
    key: &str,
    video: &str,
    ts: i64,
    keep: bool,
) -> Result<()> {
    if keep {
        tx.prepare_cached(
            "INSERT OR IGNORE INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,updated,watched,mark_at,place_at)
             VALUES(?1,?2,0,0,0,?3,0,?3,0)",
        )?
        .execute(params![key, video, ts])?;
    }
    // (A mark without a time is from when four fifths were enough for one.)
    tx.prepare_cached(
        "UPDATE playback SET position_ms=CASE WHEN duration_ms>0
             AND position_ms*10>=duration_ms*(CASE WHEN mark_at IS NULL THEN 8 ELSE 9 END) THEN 0 ELSE position_ms END,
           watched=0,watched_ms=0,mark_at=?3,place_at=?3,updated=?3 WHERE media_key=?1 AND video_id=?2",
    )?
    .execute(params![key, video, ts])?;
    Ok(())
}
fn nonnegative(v: &Value, key: &str, default: Option<i64>) -> Result<i64> {
    let n = v
        .get(key)
        .and_then(Value::as_i64)
        .or_else(|| if v.get(key).is_none() { default } else { None })
        .with_context(|| format!("{key} must be a nonnegative integer"))?;
    ensure!(
        (0..=31_536_000_000i64).contains(&n),
        "{key} is out of range"
    );
    Ok(n)
}
fn limit(v: &Value) -> Result<usize> {
    Ok(match v.get("limit") {
        None => 24,
        Some(n) => n
            .as_u64()
            .context("limit must be a nonnegative integer")?
            .min(100) as usize,
    })
}
fn stale_or_error(cached: Option<(Value, i64)>, error: anyhow::Error) -> Result<Value> {
    if let Some((mut v, _)) = cached {
        v["cached"] = json!(true);
        v["stale"] = json!(true);
        v["error"] = json!(addon::redact(error.to_string()));
        Ok(v)
    } else {
        Err(anyhow!(addon::redact(error.to_string())))
    }
}
async fn collect(jobs: &mut JoinSet<(usize, Value)>) -> Result<Vec<Value>> {
    let mut results = Vec::new();
    while let Some(v) = jobs.join_next().await {
        results.push(v.context("Addon worker failed")?);
    }
    results.sort_by_key(|(i, _)| *i);
    Ok(results.into_iter().map(|(_, v)| v).collect())
}

#[cfg(test)]
mod subtitle_freshness_tests {
    use super::{effective_subtitle_expiry, subtitle_freshness};
    use reqwest::header::{HeaderMap, HeaderValue, AGE, CACHE_CONTROL, DATE, EXPIRES};
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn unspecified_redirect_is_immediately_stale_and_final_has_absolute_cap() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let headers = HeaderMap::new();
        assert_eq!(
            effective_subtitle_expiry(true, None, &headers, now, now),
            now
        );
        assert_eq!(
            effective_subtitle_expiry(false, None, &headers, now, now),
            now + Duration::from_secs(3600)
        );
        let explicit = now + Duration::from_secs(20);
        assert_eq!(
            effective_subtitle_expiry(true, Some(explicit), &headers, now, now),
            explicit
        );
    }

    #[test]
    fn heuristic_subtracts_age_date_and_request_delay() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut headers = HeaderMap::new();
        headers.insert(AGE, HeaderValue::from_static("7200"));
        assert_eq!(
            effective_subtitle_expiry(false, None, &headers, now, now),
            now
        );
        headers.insert(AGE, HeaderValue::from_static("20"));
        assert_eq!(
            effective_subtitle_expiry(false, None, &headers, now - Duration::from_secs(5), now),
            now + Duration::from_secs(3575)
        );
        headers.remove(AGE);
        headers.insert(
            DATE,
            HeaderValue::from_str(&httpdate::fmt_http_date(now - Duration::from_secs(120)))
                .unwrap(),
        );
        assert_eq!(
            effective_subtitle_expiry(false, None, &headers, now, now),
            now + Duration::from_secs(3480)
        );
    }

    #[test]
    fn max_age_respects_date_age_and_response_delay() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut headers = HeaderMap::new();
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("max-age=60"));
        headers.insert(
            DATE,
            HeaderValue::from_str(&httpdate::fmt_http_date(now - Duration::from_secs(10))).unwrap(),
        );
        headers.insert(AGE, HeaderValue::from_static("20"));
        let (store, expires) = subtitle_freshness(&headers, now - Duration::from_secs(5), now);
        assert!(store);
        assert_eq!(expires, Some(now + Duration::from_secs(35)));
    }

    #[test]
    fn expires_and_invalid_directives_do_not_exceed_server_freshness() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut headers = HeaderMap::new();
        headers.insert(
            DATE,
            HeaderValue::from_str(&httpdate::fmt_http_date(now - Duration::from_secs(10))).unwrap(),
        );
        headers.insert(
            EXPIRES,
            HeaderValue::from_str(&httpdate::fmt_http_date(now + Duration::from_secs(20))).unwrap(),
        );
        assert_eq!(
            subtitle_freshness(&headers, now, now).1,
            Some(now + Duration::from_secs(20))
        );
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("max-age=invalid"));
        assert_eq!(subtitle_freshness(&headers, now, now).1, Some(now));
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        assert!(!subtitle_freshness(&headers, now, now).0);
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        assert_eq!(subtitle_freshness(&headers, now, now), (true, Some(now)));
    }
}
