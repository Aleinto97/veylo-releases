//! How long each add-on takes to say what it has.
//!
//! Once Play has checked a file that hardly anything can beat, it only waits for those that may
//! still come in time. One that took four seconds on each of the last evenings will not be there
//! within two and a half, and that time is the viewer's.
use super::*;

/// The last answers of an add-on are remembered, so many of them, for so long.
const REMEMBERED: usize = 5;
const FOR: i64 = 30 * 24 * 3600;
const MOST: usize = 64;
/// Sooner than this nobody was asked: the core had the answer.
const AT_HAND: Duration = Duration::from_millis(30);
/// It may be so much faster than usual ...
const LUCKY: f64 = 0.75;
/// ... and is not expected any more once it takes so much longer.
const LATE: f64 = 2.5;
const LATE_LEAST: Duration = Duration::from_millis(600);

#[derive(Clone, Debug, Default, PartialEq)]
struct Pace {
    /// Milliseconds, the newest last.
    took: Vec<u32>,
    at: i64,
}
impl Pace {
    fn usual(&self) -> Option<Duration> {
        let mut took = self.took.clone();
        took.sort_unstable();
        let middle = took.get(took.len() / 2)?;
        Some(Duration::from_millis(u64::from(*middle)))
    }
}
/// By a sum of the add-on's link, which may hold a key.
type Paces = HashMap<String, Pace>;
static PACES: Mutex<Option<Paces>> = Mutex::new(None);

fn path() -> Option<PathBuf> {
    Some(BACKEND.get()?.data_dir.join("addon-pace.json"))
}
fn sum(url: &str) -> String {
    let mut sum = crate::secrets::Sum::new();
    sum.update(url.as_bytes());
    crate::hex(&sum.finalize())[..16].to_owned()
}
fn read(text: &[u8], now: i64) -> Option<Paces> {
    let saved = veylo_base::json::from_slice::<Value>(text).ok()?;
    let each = saved.as_object()?.iter().filter_map(|(key, its)| {
        let at = its["at"].as_i64().filter(|at| now - at < FOR)?;
        let took = its["took"].as_array()?.iter();
        let took = took.filter_map(|ms| u32::try_from(ms.as_u64()?).ok());
        let took = took.take(REMEMBERED).collect();
        Some((key.clone(), Pace { took, at }))
    });
    Some(each.collect())
}
fn written(paces: &Paces) -> String {
    let each = paces
        .iter()
        .map(|(key, its)| (key.clone(), json!({"took": its.took, "at": its.at})));
    Value::Object(each.collect()).to_string()
}
fn with<T>(what: impl FnOnce(&mut Paces) -> T) -> Option<T> {
    let mut paces = PACES.lock().ok()?;
    let paces = paces.get_or_insert_with(|| {
        let saved = path().and_then(|path| std::fs::read(path).ok());
        saved
            .and_then(|text| read(&text, now_secs()))
            .unwrap_or_default()
    });
    Some(what(paces))
}

/// This add-on answered, or had not yet, after so long.
pub(super) fn took(url: &str, time: Duration) {
    if time < AT_HAND {
        return;
    }
    let text = with(|paces| {
        let key = sum(url);
        if paces.len() >= MOST && !paces.contains_key(&key) {
            let oldest = paces.iter().min_by_key(|(_, its)| its.at);
            let oldest = oldest.map(|(key, _)| key.clone());
            oldest.and_then(|key| paces.remove(&key));
        }
        let its = paces.entry(key).or_default();
        its.took
            .push(u32::try_from(time.as_millis()).unwrap_or(u32::MAX));
        let old = its.took.len().saturating_sub(REMEMBERED);
        its.took.drain(..old);
        its.at = now_secs();
        written(paces)
    });
    if let Some((path, text)) = path().zip(text) {
        write_soon(path, text);
    }
}
/// How long to wait for it, `most` at most, from when it was asked on: not at all where it will
/// not be there by then.
pub(super) fn patience(url: &str, most: Duration) -> Duration {
    let usual = with(|paces| paces.get(&sum(url)).and_then(Pace::usual)).flatten();
    usual.map_or(most, |usual| patient(usual, most))
}
fn patient(usual: Duration, most: Duration) -> Duration {
    if usual.mul_f64(LUCKY) > most {
        return Duration::ZERO;
    }
    most.min(usual.mul_f64(LATE).max(usual + LATE_LEAST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_will_not_be_there_in_time_is_not_waited_for() {
        let ms = Duration::from_millis;
        let most = ms(2500);
        assert_eq!(patient(ms(4000), most), Duration::ZERO);
        assert_eq!(patient(ms(3000), most), most, "with some luck it is");
        assert_eq!(patient(ms(1200), most), most);
        assert_eq!(patient(ms(600), most), ms(1500));
        assert_eq!(patient(ms(100), most), ms(700));
        assert_eq!(patience("https://nobody.invalid/key", most), most);
    }
    #[test]
    fn the_last_answers_tell_how_long_it_takes() {
        crate::init_test_backend();
        let url = "https://pace.invalid/secret-key/manifest.json";
        let seconds = |s: u64| Duration::from_secs(s);
        for s in [1, 9, 4, 5, 4, 6] {
            took(url, seconds(s));
        }
        // (What the core had at hand says nothing.)
        took(url, Duration::from_millis(3));
        assert_eq!(patience(url, seconds(3)), Duration::ZERO);
        assert_eq!(patience(url, seconds(4)), seconds(4));
        let paces = with(|paces| paces.clone()).unwrap();
        let its = &paces[&sum(url)];
        assert_eq!(its.took, [9000, 4000, 5000, 4000, 6000]);
        let text = written(&paces);
        assert!(!text.contains("secret-key") && !text.contains("pace.invalid"));
        assert_eq!(read(text.as_bytes(), its.at), Some(paces.clone()));
        let later = read(text.as_bytes(), its.at + FOR).unwrap();
        assert!(!later.contains_key(&sum(url)));
        assert_eq!(read(b"{\"a\":3}", 0), Some(Paces::new()));
        assert_eq!(read(b"what", 0), None);
    }
}
