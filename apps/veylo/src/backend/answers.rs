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
    /// How long the newer one is waited for before the old one is shown: nobody hears of an
    /// answer that comes later than that, and a chart of the day should be of the day.
    pub patience: Duration,
}
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const fn rule(fresh: u64, keep: u64, wait: u64) -> Rule {
    Rule {
        fresh: Duration::from_secs(fresh),
        keep: Duration::from_secs(keep),
        wait: Duration::from_secs(wait),
        patience: Duration::ZERO,
    }
}
/// A title's details: they hardly change (the services themselves say two weeks), but a new
/// film's logo comes in its first days.
pub(super) const TITLE: Rule = rule(4 * DAY, 60 * DAY, 8);
/// A chart, or what airs on a day.
pub(super) const LIST: Rule = Rule {
    patience: Duration::from_millis(2500),
    ..rule(HOUR, 3 * DAY, 8)
};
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

/// What an address says, once it has been asked. (The map's lock is never held while waiting.)
type Coming = task::watch::Receiver<Option<Option<Answer>>>;
static ASKING: OnceLock<Mutex<HashMap<String, Coming>>> = OnceLock::new();
/// One request for everybody who wants `url` now. It goes on by itself: whoever gives up only
/// stops waiting, and the others, and the disk, have the answer when it comes.
/// `since`: when whoever wants it began to look for it.
fn begin(
    url: &str,
    since: std::time::SystemTime,
    fetch: impl Future<Output = Option<Answer>> + Send + 'static,
) -> Option<Coming> {
    let mut all = ASKING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(coming) = all.get(url) {
        return Some(coming.clone());
    }
    // It came while they looked on the disk. (It is held before it is no longer asked for.)
    if let Some(held) = held(url).filter(|held| held.at > since) {
        return Some(task::watch::channel(Some(held.said)).1);
    }
    let runtime = RUNTIME.get()?;
    let (tell, coming) = task::watch::channel(None);
    all.insert(url.to_owned(), coming.clone());
    // Out of the map whatever happens to the request, a panic included.
    struct Asked(String);
    impl Drop for Asked {
        fn drop(&mut self) {
            if let Ok(mut all) = ASKING.get_or_init(Default::default).lock() {
                all.remove(&self.0);
            }
        }
    }
    let asked = Asked(url.to_owned());
    runtime.spawn(async move {
        let said = fetch.await;
        drop(asked);
        tell.send_replace(Some(said));
    });
    Some(coming)
}
async fn said(coming: Option<Coming>) -> Option<Answer> {
    coming?.wait_until(Clone::clone).await.ok()?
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
pub(super) async fn sent(request: veylo_http::RequestBuilder, wait: Duration) -> Option<Packed> {
    let response = packed::ask(request).timeout(wait).send().await.ok()?;
    packed::read(response.error_for_status().ok()?, SENT).await
}
/// Whether an answer says anything. A service that has a title's number but nothing of it yet,
/// or is refused by its own source for a moment, answers with an empty one: that is nobody
/// answering, not something to keep for days.
type Says = fn(&Value) -> bool;
pub(super) fn anything(_: &Value) -> bool {
    true
}
/// What `url` answers (JSON): kept, or asked for now.
pub(super) async fn answer(url: String, rule: Rule) -> Option<Answer> {
    answer_by(url, rule, plainly, anything).await
}
/// [`answer`], when it says something.
pub(super) async fn answer_that(url: String, rule: Rule, says: Says) -> Option<Answer> {
    answer_by(url, rule, plainly, says).await
}
/// [`answer`], asking in another way.
pub(super) async fn answer_by(url: String, rule: Rule, way: Ask, says: Says) -> Option<Answer> {
    let since = std::time::SystemTime::now();
    let old = match held(&url) {
        Some(h) => match h.said.clone() {
            Some(v) if h.age() < rule.keep => Some((h.age(), v)),
            None if h.age() < FAILED => return None,
            _ => None,
        },
        None => {
            let kept = kept(&url).await.filter(|(age, _)| *age < rule.keep);
            let kept = kept.filter(|(_, v)| says(v));
            if let Some((age, v)) = &kept {
                hold(&url, std::time::SystemTime::now() - *age, Some(v.clone()));
            }
            kept
        }
    };
    match old {
        Some((age, v)) if age < rule.fresh => Some(v),
        Some((_, v)) => {
            if !renews(&url) {
                return Some(v);
            }
            let newer = begin(&url, since, ask(url.clone(), rule, way, says));
            if rule.patience.is_zero() {
                return Some(v);
            }
            let newer = task::timeout(rule.patience, said(newer)).await;
            newer.ok().flatten().or(Some(v))
        }
        None => said(begin(&url, since, ask(url.clone(), rule, way, says))).await,
    }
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
    if packed::is_overgrown(&text) {
        return None;
    }
    let said: Value = veylo_base::json::from_slice(&text).ok()?;
    (said.is_object() || said.is_array()).then(|| Arc::new(said))
}
async fn ask(url: String, rule: Rule, way: Ask, says: Says) -> Option<Answer> {
    let to = url.clone();
    let said = on_runtime(async move {
        let sent = way(to.clone(), rule.wait).await?;
        let keep = move || {
            let bytes = sent.as_sent().to_vec();
            let said = open(bytes).filter(|v| says(v))?;
            if let Some(disk) = disk() {
                disk.write(&to, sent.as_sent());
            }
            Some(said)
        };
        task::spawn_blocking(keep).await.ok().flatten()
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
/// Whether a newer answer is to be asked for behind the one there is: not again so soon.
fn renews(url: &str) -> bool {
    let Ok(mut all) = RENEWED.get_or_init(Default::default).lock() else {
        return false;
    };
    all.retain(|_, at| at.elapsed() < FAILED);
    if all.contains_key(url) {
        return false;
    }
    all.insert(url.to_owned(), std::time::Instant::now());
    true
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
            let (a, b) = task::all_of!(answer(url.clone(), TITLE), answer(url.clone(), TITLE));
            assert_eq!(a.unwrap()["meta"]["name"], "Il sorpasso");
            assert!(b.is_some());
            assert_eq!(
                asked.load(Ordering::SeqCst),
                1,
                "both waited for one request"
            );
            // As after a launch: nothing is held, the disk has it.
            HELD.get().unwrap().lock().unwrap().remove(&url);
            assert!(kept(&url).await.is_some());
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
                task::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(answer(url.clone(), TITLE).await.unwrap()["rating"], "7.8");
            // Not asked again and again behind it.
            answer(url.clone(), NOW).await;
            answer(url.clone(), NOW).await;
            task::sleep(Duration::from_millis(80)).await;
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
            assert!(kept(&url).await.is_none());
        });
    }
    #[test]
    fn who_gives_up_waiting_does_not_stop_the_request() {
        let (url, asked) = service(vec![r#"{"meta":{"name":"Amarcord"}}"#]);
        run(async {
            let mut hurried = Box::pin(answer(url.clone(), TITLE));
            let asks = std::future::poll_fn(|cx| hurried.as_mut().poll(cx).map(|_| ()).into());
            let asks: std::task::Poll<()> = asks.await;
            assert!(asks.is_pending());
            drop(hurried);
            let patient = answer(url.clone(), TITLE).await;
            assert_eq!(patient.unwrap()["meta"]["name"], "Amarcord");
            assert_eq!(asked.load(Ordering::SeqCst), 1, "one request for both");
        });
    }
    /// Somebody else's answer came after one had looked for it and before one could ask.
    #[test]
    fn an_answer_that_just_came_is_not_asked_for_again() {
        let (url, asked) = service(vec![r#"{"rating":"8.1"}"#]);
        run(async {
            let before = std::time::SystemTime::now();
            answer(url.clone(), TITLE).await.unwrap();
            let fetch = |url: &String| ask(url.clone(), TITLE, plainly, anything);
            let just = said(begin(&url, before, fetch(&url))).await;
            assert_eq!(just.unwrap()["rating"], "8.1");
            assert_eq!(asked.load(Ordering::SeqCst), 1);
            // Whoever knows that one already wants another.
            let now = std::time::SystemTime::now();
            said(begin(&url, now, fetch(&url))).await;
            assert_eq!(asked.load(Ordering::SeqCst), 2);
        });
    }
    #[test]
    fn an_answer_that_says_nothing_is_no_answer() {
        let (url, asked) = service(vec![r#"{"meta":{}}"#, r#"{"meta":{"name":"X"}}"#]);
        let named: Says = |v| v["meta"]["name"].is_string();
        run(async {
            assert!(answer_that(url.clone(), TITLE, named).await.is_none());
            assert!(kept(&url).await.is_none(), "nor kept for days");
            HELD.get().unwrap().lock().unwrap().remove(&url);
            let later = answer_that(url.clone(), TITLE, named).await;
            assert_eq!(later.unwrap()["meta"]["name"], "X");
            assert_eq!(asked.load(Ordering::SeqCst), 2);
        });
    }
    #[test]
    fn a_chart_of_the_day_waits_a_moment_for_the_day_s_own() {
        let (url, _) = service(vec![r#"{"metas":["old"]}"#, r#"{"metas":["new"]}"#]);
        let today = Rule {
            patience: Duration::from_secs(3),
            ..NOW
        };
        run(async {
            assert_eq!(answer(url.clone(), today).await.unwrap()["metas"][0], "old");
            assert_eq!(answer(url.clone(), today).await.unwrap()["metas"][0], "new");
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
