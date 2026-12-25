//! What the metadata services say of titles, kept on disk between launches. A title seen once is
//! told at once the next time, with no connection too; an answer that has grown old is still
//! shown while a newer one is asked for behind it. Everything is asked for compressed, and once:
//! two screens that want the same answer wait for the same request.
use super::*;
use crate::kept::Kept;
use std::sync::Arc;
use veylo_http::packed::{self, Packed};

/// How long an answer is good for, and how long to wait for one.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rule {
    /// It is not asked for again before this.
    pub fresh: Duration,
    /// Until this it is shown while a newer one is on its way.
    pub keep: Duration,
    pub wait: Duration,
}
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const fn rule(fresh: u64, keep: u64, wait: u64) -> Rule {
    Rule {
        fresh: Duration::from_secs(fresh),
        keep: Duration::from_secs(keep),
        wait: Duration::from_secs(wait),
    }
}
/// A title's details: they hardly change (the services themselves say two weeks), but a new
/// film's logo comes in its first days.
pub(super) const TITLE: Rule = rule(4 * DAY, 60 * DAY, 8);
/// A chart, or what airs on a day.
pub(super) const LIST: Rule = rule(HOUR, 3 * DAY, 8);
/// A series that may still be airing, or a new title's rating.
pub(super) const AIRING: Rule = rule(12 * HOUR, 60 * DAY, 12);
/// What airs on a day that is over.
pub(super) const PAST: Rule = rule(2 * DAY, 10 * DAY, 12);
/// Words somebody searched for.
pub(super) const WORDS: Rule = rule(6 * HOUR, 7 * DAY, 9);

/// A service that failed is not asked the same thing again for this long.
const FAILED: Duration = Duration::from_secs(120);
/// The most one answer may be: compressed, and opened.
pub(super) const SENT: usize = 4 * 1024 * 1024;
const OPENED: usize = 16 * 1024 * 1024;
/// Answers kept open in memory: the page on show and the ones around it. The rest is a read of a
/// few kilobytes away.
const OPEN: usize = 24;

pub(super) type Answer = Arc<Value>;
/// How an address is asked: the answer as it was sent, or none when it cannot be had now.
type Asking = std::pin::Pin<Box<dyn Future<Output = Option<Packed>> + Send>>;
pub(super) type Ask = fn(String, Duration) -> Asking;

type InflightMap<T> = OnceLock<Mutex<HashMap<String, Arc<tokio::sync::OnceCell<T>>>>>;
async fn dedup_inflight<T: Clone + Send + Sync + 'static>(
    map: &'static InflightMap<T>,
    key: &str,
    fetch: impl Future<Output = T>,
) -> T {
    let cell = {
        let mut g = map
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        g.entry(key.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
            .clone()
    };
    let val = cell.get_or_init(|| fetch).await.clone();
    if let Ok(mut g) = map.get_or_init(Default::default).lock() {
        if g.get(key).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
            g.remove(key);
        }
    }
    val
}
/// When it was given (none: nobody answered) and what it was.
#[derive(Clone)]
struct Held {
    at: std::time::SystemTime,
    said: Option<Answer>,
}
impl Held {
    fn age(&self) -> Duration {
        self.at.elapsed().unwrap_or_default()
    }
}
static HELD: OnceLock<Mutex<HashMap<String, Held>>> = OnceLock::new();
static ASKING: InflightMap<Option<Answer>> = OnceLock::new();
/// Addresses being asked for again behind an old answer, and when the last try was.
static RENEWED: OnceLock<Mutex<HashMap<String, std::time::Instant>>> = OnceLock::new();
static DISK: OnceLock<Option<Kept>> = OnceLock::new();

fn disk() -> Option<Kept> {
    DISK.get_or_init(|| {
        let kept = crate::kept::answers(&try_data_dir()?);
        // Expired and surplus files go once per launch, off the startup path.
        let (runtime, old) = (RUNTIME.get()?, kept.clone());
        runtime.spawn_blocking(move || old.prune());
        Some(kept)
    })
    .clone()
}
fn held(url: &str) -> Option<Held> {
    HELD.get()?.lock().ok()?.get(url).cloned()
}
fn hold(url: &str, at: std::time::SystemTime, said: Option<Answer>) {
    if let Ok(mut all) = HELD.get_or_init(Default::default).lock() {
        // A failure weighs nothing; what was said longest ago goes first.
        while all.values().filter(|h| h.said.is_some()).count() >= OPEN {
            let oldest = all
                .iter()
                .filter(|(_, h)| h.said.is_some())
                .min_by_key(|(_, h)| h.at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => all.remove(&k),
                None => break,
            };
        }
        all.retain(|_, h| h.said.is_some() || h.age() < FAILED);
        all.insert(url.to_owned(), Held { at, said });
    }
}

fn plainly(url: String, wait: Duration) -> Asking {
    Box::pin(async move { sent(backend().http.get(url), wait).await })
}
/// The answer to a request of ours, compressed on the way.
pub(super) async fn sent(request: reqwest::RequestBuilder, wait: Duration) -> Option<Packed> {
    let response = packed::ask(request).timeout(wait).send().await.ok()?;
    packed::read(response.error_for_status().ok()?, SENT).await
}
/// What `url` answers (JSON): kept, or asked for now.
pub(super) async fn answer(url: String, rule: Rule) -> Option<Answer> {
    answer_by(url, rule, plainly).await
}
/// [`answer`], asking in another way.
pub(super) async fn answer_by(url: String, rule: Rule, way: Ask) -> Option<Answer> {
    if let Some(h) = held(&url) {
        match h.said.clone() {
            Some(v) if h.age() < rule.keep => {
                if h.age() >= rule.fresh {
                    renew(&url, rule, way);
                }
                return Some(v);
            }
            None if h.age() < FAILED => return None,
            _ => {}
        }
    }
    let key = url.clone();
    dedup_inflight(&ASKING, &key, async move {
        if let Some((age, v)) = kept(&url).await.filter(|(age, _)| *age < rule.keep) {
            let at = std::time::SystemTime::now() - age;
            hold(&url, at, Some(v.clone()));
            if age >= rule.fresh {
                renew(&url, rule, way);
            }
            return Some(v);
        }
        ask(url, rule, way).await
    })
    .await
}
/// Whether an answer is here already, however old: what is shown at once.
pub(super) async fn known(url: &str, rule: Rule) -> bool {
    held(url).is_some_and(|h| h.said.is_some() && h.age() < rule.keep)
        || kept(url).await.is_some_and(|(age, _)| age < rule.keep)
}
/// The answer on disk, and its age.
async fn kept(url: &str) -> Option<(Duration, Answer)> {
    let (disk, url) = (disk()?, url.to_owned());
    let read = move || {
        let (age, bytes) = disk.read_aged(&url)?;
        let said = open(bytes);
        if said.is_none() {
            disk.forget(&url);
        }
        Some((age, said?))
    };
    RUNTIME.get()?.spawn_blocking(read).await.ok().flatten()
}
pub(super) fn open(bytes: Vec<u8>) -> Option<Answer> {
    let text = Packed::from_kept(bytes).open(OPENED)?;
    let said: Value = serde_json::from_slice(&text).ok()?;
    (said.is_object() || said.is_array()).then(|| Arc::new(said))
}
async fn ask(url: String, rule: Rule, way: Ask) -> Option<Answer> {
    let to = url.clone();
    let said = on_runtime(async move {
        let sent = way(to.clone(), rule.wait).await?;
        let keep = move || {
            let bytes = sent.as_sent().to_vec();
            let said = open(bytes)?;
            if let Some(disk) = disk() {
                disk.write(&to, sent.as_sent());
            }
            Some(said)
        };
        tokio::task::spawn_blocking(keep).await.ok().flatten()
    })
    .await
    .ok()
    .flatten();
    // Nobody answered: what was said before stays, else the failure is remembered for a while.
    if said.is_some() || held(&url).is_none_or(|h| h.said.is_none()) {
        hold(&url, std::time::SystemTime::now(), said.clone());
    }
    said
}
/// Ask for a newer answer behind the one being shown.
fn renew(url: &str, rule: Rule, way: Ask) {
    let Ok(mut all) = RENEWED.get_or_init(Default::default).lock() else {
        return;
    };
    all.retain(|_, at| at.elapsed() < FAILED);
    if all.contains_key(url) {
        return;
    }
    all.insert(url.to_owned(), std::time::Instant::now());
    let url = url.to_owned();
    if let Some(runtime) = RUNTIME.get() {
        runtime.spawn(ask(url, rule, way));
    }
}
/// The language on screen changed: what is held open is let go (the files are named by address,
/// and each language has its own).
pub(super) fn let_go() {
    if let Some(Ok(mut all)) = HELD.get().map(|c| c.lock()) {
        all.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A service on this computer that counts how often it is asked, and answers in turn.
    fn service(answers: Vec<&'static str>) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/title.json", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = [0; 2048];
                let n = stream.read(&mut head).unwrap_or(0);
                assert!(String::from_utf8_lossy(&head[..n])
                    .to_lowercase()
                    .contains("accept-encoding: gzip"));
                let turn = count.fetch_add(1, Ordering::SeqCst);
                let body = answers.get(turn).copied().unwrap_or_default();
                let status = if body.is_empty() {
                    "503 Busy"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (at, asked)
    }
    fn run<T>(f: impl Future<Output = T>) -> T {
        crate::init_test_backend();
        runtime().unwrap().block_on(f)
    }
    const NOW: Rule = rule(0, DAY, 5);

    #[test]
    fn an_answer_is_asked_for_once_and_outlives_the_memory() {
        let (url, asked) = service(vec![r#"{"meta":{"name":"Il sorpasso"}}"#]);
        run(async {
            let (a, b) = tokio::join!(answer(url.clone(), TITLE), answer(url.clone(), TITLE));
            assert_eq!(a.unwrap()["meta"]["name"], "Il sorpasso");
            assert!(b.is_some());
            assert_eq!(
                asked.load(Ordering::SeqCst),
                1,
                "both waited for one request"
            );
            // As after a launch: nothing is held, the disk has it.
            HELD.get().unwrap().lock().unwrap().remove(&url);
            assert!(known(&url, TITLE).await);
            let again = answer(url.clone(), TITLE).await.unwrap();
            assert_eq!(again["meta"]["name"], "Il sorpasso");
            assert_eq!(asked.load(Ordering::SeqCst), 1);
        });
    }
    #[test]
    fn an_old_answer_is_shown_while_a_newer_one_is_asked_for() {
        let (url, asked) = service(vec![r#"{"rating":"7.5"}"#, r#"{"rating":"7.8"}"#]);
        run(async {
            assert_eq!(answer(url.clone(), NOW).await.unwrap()["rating"], "7.5");
            // Old at once by this rule: still told without waiting.
            assert_eq!(answer(url.clone(), NOW).await.unwrap()["rating"], "7.5");
            for _ in 0..200 {
                if asked.load(Ordering::SeqCst) == 2
                    && held(&url).is_some_and(|h| h.said.unwrap()["rating"] == "7.8")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(answer(url.clone(), TITLE).await.unwrap()["rating"], "7.8");
            // Not asked again and again behind it.
            answer(url.clone(), NOW).await;
            answer(url.clone(), NOW).await;
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert_eq!(asked.load(Ordering::SeqCst), 2);
        });
    }
    #[test]
    fn a_service_that_is_down_is_left_alone_for_a_while() {
        let (url, asked) = service(vec!["", "{}"]);
        run(async {
            assert!(answer(url.clone(), TITLE).await.is_none());
            assert!(answer(url.clone(), TITLE).await.is_none());
            assert_eq!(asked.load(Ordering::SeqCst), 1);
            assert!(!known(&url, TITLE).await);
        });
    }
    #[test]
    fn only_a_few_answers_stay_open() {
        crate::init_test_backend();
        for i in 0..OPEN + 10 {
            let at = std::time::SystemTime::now() - Duration::from_secs(1000 - i as u64);
            hold(&format!("test://{i}"), at, Some(Arc::new(json!({}))));
        }
        let all = HELD.get().unwrap().lock().unwrap();
        assert!(all.len() <= OPEN + 4, "{}", all.len());
        assert!(!all.contains_key("test://0"));
    }
}
