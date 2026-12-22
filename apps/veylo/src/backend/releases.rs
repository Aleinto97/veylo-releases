//! Home's "New digital releases" shelf and Home movie quality filter, powered by keyless
//! BetterPosters (`btttr.cc`) quality-badge availability (4K, 1080p, Dolby Vision, Atmos),
//! probed cleanly via zero-body `HEAD` requests. A verdict is asked for again after 6 hours and
//! stands until the new answer is in.
use super::*;

const FEED_TTL: Duration = Duration::from_secs(45 * 60);
const FEED_CACHE_FILE: &str = "digital-releases-v3.json";
const QUALITY_TTL_SECS: i64 = 6 * 3600;
const QUALITY_CACHE_FILE: &str = "home-quality-v1.json";

static FEED_MEM: OnceLock<Mutex<(std::time::Instant, Vec<Media>)>> = OnceLock::new();
/// Cached per-IMDb-id Home quality verdict: `(checked_at_secs, has_hd_or_4k_digital_release)`.
static QUALITY_MEM: OnceLock<Mutex<HashMap<String, (i64, bool)>>> = OnceLock::new();
type QualityProbe = tokio::sync::watch::Receiver<Option<bool>>;
/// Global in-flight deduplication and concurrency cap across all concurrent Home shelves.
static QUALITY_INFLIGHT: OnceLock<Mutex<HashMap<String, QualityProbe>>> = OnceLock::new();
static QUALITY_SEM: OnceLock<tokio::sync::Semaphore> = OnceLock::new();

pub(super) fn clear_quality_cache() {
    // Clearing in-flight identities also prevents old results from repopulating the cache.
    let mut inflight = QUALITY_INFLIGHT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    inflight.clear();
    if let Some(m) = FEED_MEM.get() {
        if let Ok(mut g) = m.lock() {
            g.1.clear();
        }
    }
    if let Some(b) = BACKEND.get() {
        if let Ok(mut cache) = quality_cache().lock() {
            cache.clear();
        }
        let _ = std::fs::remove_file(b.data_dir.join(QUALITY_CACHE_FILE));
        write_soon(b.data_dir.join(QUALITY_CACHE_FILE), "{}".into());
        let _ = std::fs::remove_file(b.data_dir.join(FEED_CACHE_FILE));
    }
}

fn current_year() -> i32 {
    civil(now_secs()).0 as i32
}

/// Only recent movies (current or prior year, or unknown release year) need a digital/HD release
/// check. Older catalog films and TV series are always kept without network overhead.
pub(crate) fn needs_quality_check(m: &Media, year: i32) -> bool {
    if m.kind != "movie" {
        return false;
    }
    if imdb_of(m).is_none() {
        return false;
    }
    match m.first_year() {
        Some(y) => y >= year - 1,
        None => true,
    }
}

/// Given ETags from BetterPosters' `(poster, poster-q)` and `(poster-n, poster-nq)` `HEAD` probes:
/// - Returns `Some(false)` when at least one pair returned identical non-empty ETags (meaning
///   BetterPosters stamped no `4K / 1080p / Dolby` quality badge onto the poster).
/// - Returns `Some(true)` when both pairs returned distinct valid ETags (a quality badge was drawn).
/// - Returns `None` when network/CDN errors prevented a clear answer (fail-open).
pub(crate) fn bp_etag_has_quality(
    base: Option<&str>,
    base_q: Option<&str>,
    plain: Option<&str>,
    plain_q: Option<&str>,
) -> Option<bool> {
    let same_base = base.zip(base_q).map(|(a, b)| !a.is_empty() && a == b);
    let same_plain = plain.zip(plain_q).map(|(a, b)| !a.is_empty() && a == b);
    if same_base == Some(true) || same_plain == Some(true) {
        return Some(false);
    }
    if same_base == Some(false) && same_plain == Some(false) {
        return Some(true);
    }
    None
}

/// Every verdict kept, however old: an old one still says more about a film than nothing does.
fn read_quality(path: &std::path::Path) -> HashMap<String, (i64, bool)> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn quality_cache() -> &'static Mutex<HashMap<String, (i64, bool)>> {
    QUALITY_MEM
        .get_or_init(|| Mutex::new(read_quality(&backend().data_dir.join(QUALITY_CACHE_FILE))))
}

async fn head_etag(http: &reqwest::Client, url: String) -> Option<String> {
    let resp = http
        .head(url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.headers()
        .get(reqwest::header::ETAG)?
        .to_str()
        .ok()
        .map(str::to_owned)
}

async fn bp_quality_check(http: &reqwest::Client, imdb: &str) -> Option<bool> {
    // Short-circuit after the first pair (2 HEADs): if poster == poster-q ETag, no quality badge
    // exists so we skip the second pair completely (cuts HEAD traffic ~40% on in-cinema films).
    let (u1, u2) = (
        format!("{BP_BASE}/poster/imdb/poster-default/{imdb}.jpg"),
        format!("{BP_BASE}/poster-q/imdb/poster-default/{imdb}.jpg"),
    );
    let (e1, e2) = tokio::join!(head_etag(http, u1), head_etag(http, u2));
    if let Some(false) = bp_etag_has_quality(e1.as_deref(), e2.as_deref(), None, None) {
        return Some(false);
    }
    let (u3, u4) = (
        format!("{BP_BASE}/poster-n/imdb/poster-default/{imdb}.jpg"),
        format!("{BP_BASE}/poster-nq/imdb/poster-default/{imdb}.jpg"),
    );
    let (e3, e4) = tokio::join!(head_etag(http, u3), head_etag(http, u4));
    bp_etag_has_quality(e1.as_deref(), e2.as_deref(), e3.as_deref(), e4.as_deref())
}

fn schedule_quality_probe(runtime: &Runtime, imdb: String) -> QualityProbe {
    let inflight = QUALITY_INFLIGHT.get_or_init(Default::default);
    let mut jobs = inflight.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(job) = jobs.get(&imdb) {
        return job.clone();
    }
    // Another shelf might have filled the cache since this caller collected its misses.
    let cached = quality_cache().lock().ok().and_then(|cache| {
        let &(at, verdict) = cache.get(&imdb)?;
        (now_secs() - at < QUALITY_TTL_SECS).then_some(verdict)
    });
    let (sender, receiver) = tokio::sync::watch::channel(cached);
    if cached.is_some() {
        return receiver;
    }
    jobs.insert(imdb.clone(), receiver.clone());
    let identity = receiver.clone();
    runtime.spawn(async move {
        let sem = QUALITY_SEM.get_or_init(|| tokio::sync::Semaphore::new(6));
        let verdict = {
            let _permit = sem
                .acquire()
                .await
                .expect("quality semaphore is never closed");
            bp_quality_check(&backend().http, &imdb).await
        };
        let mut jobs = inflight.lock().unwrap_or_else(|e| e.into_inner());
        if jobs
            .get(&imdb)
            .is_some_and(|job| identity.same_channel(job))
        {
            if let Some(verdict) = verdict {
                if let Ok(mut cache) = quality_cache().lock() {
                    cache_insert(&mut cache, 600, imdb.clone(), (now_secs(), verdict));
                    if let Ok(text) = serde_json::to_string(&*cache) {
                        write_soon(backend().data_dir.join(QUALITY_CACHE_FILE), text);
                    }
                }
            }
            sender.send_replace(verdict);
            jobs.remove(&imdb);
        }
    });
    receiver
}

const QUALITY_WAIT: Duration = Duration::from_millis(800);
const QUALITY_WAIT_LIMIT: usize = 12;
/// How long "New digital releases" waits for its proof. It loads on its own: no other shelf
/// waits for it.
const RELEASES_WAIT: Duration = Duration::from_secs(8);

async fn wait_for_quality(
    known: &mut HashMap<String, bool>,
    probes: &mut [(String, QualityProbe)],
    deadline: tokio::time::Instant,
) {
    for (_, probe) in probes.iter_mut() {
        if tokio::time::timeout_at(deadline, probe.changed())
            .await
            .is_err()
        {
            break;
        }
    }
    // Include any later probe that completed even if an earlier one hit the deadline.
    known.extend(
        probes
            .iter()
            .filter_map(|(id, probe)| Some((id.clone(), (*probe.borrow())?))),
    );
}

/// Whether a shelf lists films nobody could vouch for.
#[derive(Clone, Copy, PartialEq)]
enum Unproven {
    /// The charts: only a film known to lack a digital release is hidden, and the shelf hardly
    /// waits for the answers.
    Shown,
    /// "New digital releases": the shelf says the films are out, so it waits for the proof and
    /// leaves out what has none.
    Hidden,
}

/// Hide recent movies known to lack a digital HD/4K release. Unknown titles pass through
/// while BetterPosters verdicts are collected for the next request.
pub async fn filter_home_quality(items: Vec<Media>) -> Vec<Media> {
    let deadline = tokio::time::Instant::now() + QUALITY_WAIT;
    filter_quality(items, Unproven::Shown, deadline).await
}

async fn filter_quality(
    items: Vec<Media>,
    unproven: Unproven,
    deadline: tokio::time::Instant,
) -> Vec<Media> {
    if !better_posters_on() || items.is_empty() {
        return items;
    }
    filter_with(
        items,
        (current_year(), now_secs()),
        unproven,
        deadline,
        |id| quality_cache().lock().ok()?.get(id).copied(),
        |id| Some(schedule_quality_probe(RUNTIME.get()?, id)),
    )
    .await
}

/// [`filter_quality`] by the verdicts `cached` knows and `probe` asks for.
async fn filter_with(
    items: Vec<Media>,
    (year, now): (i32, i64),
    unproven: Unproven,
    deadline: tokio::time::Instant,
    cached: impl Fn(&str) -> Option<(i64, bool)>,
    probe: impl Fn(String) -> Option<QualityProbe>,
) -> Vec<Media> {
    let strict = unproven == Unproven::Hidden;
    let candidates: Vec<_> = items
        .iter()
        .map(|m| needs_quality_check(m, year).then(|| imdb_of(m)).flatten())
        .collect();
    let mut known = HashMap::new();
    let mut probes = Vec::new();
    let mut asked = HashSet::new();
    for id in candidates.iter().flatten() {
        let verdict = cached(id);
        if let Some((_, verdict)) = verdict {
            // An old verdict stands until its film is checked again.
            known.insert(id.clone(), verdict);
        }
        if verdict.is_some_and(|(at, _)| now - at < QUALITY_TTL_SECS)
            || asked.len() >= 40
            || !asked.insert(id)
        {
            continue;
        }
        let Some(probe) = probe(id.clone()) else {
            continue;
        };
        if strict || (verdict.is_none() && probes.len() < QUALITY_WAIT_LIMIT) {
            probes.push((id.clone(), probe));
        }
    }
    // A chart nothing is known about passes through at once.
    if strict || !known.is_empty() {
        wait_for_quality(&mut known, &mut probes, deadline).await;
    }
    items
        .into_iter()
        .zip(candidates)
        .filter_map(|(item, id)| {
            id.is_none_or(|id| known.get(&id).copied().unwrap_or(!strict))
                .then_some(item)
        })
        .collect()
}

/// The feed as it last loaded, if it is younger than `max_age`.
fn read_disk_feed(max_age: Duration) -> Option<Vec<Media>> {
    let path = backend().data_dir.join(FEED_CACHE_FILE);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.modified().ok()?.elapsed().ok()? >= max_age {
        return None;
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let list: Vec<Media> = v
        .as_array()?
        .iter()
        .filter_map(|item| Media::from_json(item, CINEMETA))
        .collect();
    (!list.is_empty()).then_some(list)
}

fn write_disk_feed(items: &[Media]) {
    let payload: Vec<&Value> = items.iter().map(|m| &m.raw).collect();
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = write_private_file(&backend().data_dir.join(FEED_CACHE_FILE), text.as_bytes());
    }
}

/// Filter a list of catalog movies to recent releases (current or prior year), deduplicated.
pub(crate) fn filter_recent_movies(items: Vec<Media>, year: i32, limit: usize) -> Vec<Media> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|m| m.kind == "movie" && valid_imdb(&m.id))
        .filter(|m| {
            m.first_year()
                .is_some_and(|y| y >= year - 1 && y <= year + 1)
        })
        .filter(|m| seen.insert(m.id.clone()))
        .take(limit)
        .collect()
}

/// Keep this feed for the launches (and reloads) of the next while.
fn remember_feed(items: Vec<Media>) {
    write_disk_feed(&items);
    if let Ok(mut guard) = FEED_MEM
        .get_or_init(|| Mutex::new((std::time::Instant::now(), Vec::new())))
        .lock()
    {
        *guard = (std::time::Instant::now(), items);
    }
}

/// Home's "New digital releases" shelf: recent HD/4K movies from BetterPosters / Cinemeta,
/// each with a digital quality badge to prove it. The feed is cached for 45 minutes.
pub async fn new_digital_releases() -> Vec<Media> {
    let deadline = tokio::time::Instant::now() + RELEASES_WAIT;
    let proven = |items: Vec<Media>| async move {
        let mut shelf = filter_quality(items, Unproven::Hidden, deadline).await;
        shelf.truncate(20);
        shelf
    };
    let cached = FEED_MEM.get().and_then(|lock| {
        let guard = lock.lock().ok()?;
        (guard.0.elapsed() < FEED_TTL && !guard.1.is_empty()).then(|| guard.1.clone())
    });
    if let Some(items) = cached.or_else(|| {
        let disk = read_disk_feed(FEED_TTL)?;
        if let Ok(mut guard) = FEED_MEM
            .get_or_init(|| Mutex::new((std::time::Instant::now(), Vec::new())))
            .lock()
        {
            *guard = (std::time::Instant::now(), disk.clone());
        }
        Some(disk)
    }) {
        return proven(items).await;
    }

    let year = current_year();
    if better_posters_on() {
        if let Some(v) = bp_get("catalog/movie/trakt-trending.json".into()).await {
            let items = filter_recent_movies(bp_titles(&v, CINEMETA), year, 30);
            let shelf = proven(items.clone()).await;
            if !shelf.is_empty() {
                remember_feed(items);
                return shelf;
            }
        }
        // BetterPosters can't be reached: the last feed, by what is known of its films.
        let shelf = proven(read_disk_feed(Duration::MAX).unwrap_or_default()).await;
        if !shelf.is_empty() {
            return shelf;
        }
    }
    let Ok(v) = exec(json!({"op":"catalog","addon_url":CINEMETA,"type":"movie","id":"top"})).await
    else {
        return Vec::new();
    };
    let items = filter_recent_movies(metas(&v, CINEMETA), year, 30);
    let shelf = proven(items.clone()).await;
    if !shelf.is_empty() {
        remember_feed(items);
    }
    shelf
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEAR: i32 = 2026;
    const NOW: i64 = 1_000_000;
    fn movie(id: &str) -> Media {
        Media::from_json(
            &json!({"id": id, "type": "movie", "name": id, "releaseInfo": YEAR.to_string()}),
            CINEMETA,
        )
        .unwrap()
    }
    /// A probe that answers `verdict` after `delay` (never, without one).
    fn answers(verdict: bool, delay: Option<Duration>) -> QualityProbe {
        let (sender, probe) = tokio::sync::watch::channel(None);
        tokio::spawn(async move {
            match delay {
                Some(delay) => tokio::time::sleep(delay).await,
                None => std::future::pending().await,
            }
            sender.send_replace(Some(verdict));
        });
        probe
    }
    async fn shelf(
        ids: &[&str],
        unproven: Unproven,
        wait: Duration,
        cached: &[(&str, (i64, bool))],
        probe: impl Fn(&str) -> QualityProbe,
    ) -> Vec<String> {
        let cached: HashMap<&str, (i64, bool)> = cached.iter().copied().collect();
        filter_with(
            ids.iter().map(|id| movie(id)).collect(),
            (YEAR, NOW),
            unproven,
            tokio::time::Instant::now() + wait,
            |id| cached.get(id).copied(),
            |id| Some(probe(&id)),
        )
        .await
        .into_iter()
        .map(|m| m.id)
        .collect()
    }

    #[tokio::test]
    async fn new_digital_releases_waits_for_proof_and_a_cold_chart_does_not() {
        let (cinema, out) = ("tt1000001", "tt1000002");
        let probe = |id: &str| answers(id == out, Some(Duration::from_millis(50)));
        let long = Duration::from_secs(20);
        let strict = shelf(&[cinema, out], Unproven::Hidden, long, &[], probe).await;
        assert_eq!(strict, [out], "nothing known yet: the shelf waits");
        let slow = |_: &str| answers(true, None);
        let chart = tokio::time::timeout(
            Duration::from_millis(500),
            shelf(&[cinema, out], Unproven::Shown, long, &[], slow),
        )
        .await
        .expect("a cold chart must not wait for a probe");
        assert_eq!(chart, [cinema, out]);
        // No answer in time is no proof.
        let late = Duration::from_millis(15);
        let none = shelf(&[cinema], Unproven::Hidden, late, &[], slow).await;
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn an_old_verdict_stands_until_the_film_is_checked_again() {
        let (cinema, out, new) = ("tt1000001", "tt1000002", "tt1000003");
        let old = NOW - 3 * QUALITY_TTL_SECS;
        let cached = [(cinema, (old, false)), (out, (old, true))];
        let asked = Mutex::new(Vec::new());
        let silent = |id: &str| {
            asked.lock().unwrap().push(id.to_owned());
            answers(true, None)
        };
        let late = Duration::from_millis(15);
        for unproven in [Unproven::Shown, Unproven::Hidden] {
            let got = shelf(&[cinema, out], unproven, late, &cached, silent).await;
            assert_eq!(got, [out]);
        }
        assert_eq!(*asked.lock().unwrap(), [cinema, out, cinema, out]);
        // The new answer replaces the old one: the film came out since.
        let now_out = |_: &str| answers(true, Some(Duration::from_millis(5)));
        let long = Duration::from_secs(20);
        let got = shelf(&[cinema, out], Unproven::Hidden, long, &cached, now_out).await;
        assert_eq!(got, [cinema, out]);
        // A chart waits for the films it knows nothing of, within its short deadline.
        let quick = |id: &str| answers(false, (id == new).then_some(Duration::from_millis(5)));
        let short = Duration::from_millis(200);
        let got = shelf(&[out, new], Unproven::Shown, short, &cached, quick).await;
        assert_eq!(got, [out]);
        // Checked recently: not asked again.
        asked.lock().unwrap().clear();
        let fresh = [(out, (NOW - 60, true))];
        let got = shelf(&[out], Unproven::Hidden, late, &fresh, silent).await;
        assert!(got == [out] && asked.lock().unwrap().is_empty());
    }

    #[test]
    fn verdicts_from_an_earlier_day_are_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(QUALITY_CACHE_FILE);
        std::fs::write(&path, r#"{"tt1000001":[1000,false]}"#).unwrap();
        assert_eq!(read_quality(&path)["tt1000001"], (1000, false));
        std::fs::write(&path, "not json").unwrap();
        assert!(read_quality(&path).is_empty());
    }

    #[test]
    fn filters_recent_movies_and_deduplicates() {
        let mk = |id: &str, year: &str| {
            Media::from_json(
                &json!({"id": id, "type": "movie", "name": id, "releaseInfo": year}),
                CINEMETA,
            )
            .unwrap()
        };
        let list = vec![
            mk("tt1000001", "2026"),
            mk("tt1000001", "2026"),
            mk("tt1000002", "2025"),
            mk("tt1000003", "1999"),
        ];
        let out = filter_recent_movies(list, 2026, 10);
        assert_eq!(
            out.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["tt1000001", "tt1000002"]
        );
    }

    #[test]
    fn better_posters_etag_detects_missing_quality_badges() {
        assert_eq!(
            bp_etag_has_quality(Some("a"), Some("b"), Some("c"), Some("d")),
            Some(true)
        );
        assert_eq!(
            bp_etag_has_quality(Some("a"), Some("a"), Some("c"), Some("d")),
            Some(false)
        );
        assert_eq!(
            bp_etag_has_quality(Some("a"), Some("b"), Some("c"), Some("c")),
            Some(false)
        );
        assert_eq!(
            bp_etag_has_quality(Some("a"), Some("a"), Some("c"), Some("c")),
            Some(false)
        );
        assert_eq!(bp_etag_has_quality(None, None, Some("c"), Some("d")), None);
    }

    #[test]
    fn quality_check_targets_only_recent_imdb_movies() {
        let recent = Media::from_json(
            &json!({"id":"tt1","type":"movie","name":"New","releaseInfo":"2026"}),
            CINEMETA,
        )
        .unwrap();
        let classic = Media::from_json(
            &json!({"id":"tt2","type":"movie","name":"Old","releaseInfo":"2010"}),
            CINEMETA,
        )
        .unwrap();
        let series = Media::from_json(
            &json!({"id":"tt3","type":"series","name":"Show","releaseInfo":"2026"}),
            CINEMETA,
        )
        .unwrap();
        assert!(needs_quality_check(&recent, 2026));
        assert!(!needs_quality_check(&classic, 2026));
        assert!(!needs_quality_check(&series, 2026));
    }
}
