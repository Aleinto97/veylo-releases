//! How fast the line is, so that Play chooses a film that fits it.
//!
//! Nobody knows it better than the reader of a film that plays: what it sees is kept, and on a
//! device that stays in its place for the next evenings too. As long as nothing has played, the
//! first source that answers Play's check is read a little longer ([`LineCheck`]).
use super::*;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Once};

/// What a line was is worth something for so long.
const REMEMBERED: i64 = 14 * 24 * 3600;
/// Written down again only when it differs by so much, and at most so often.
const CHANGED: f64 = 0.15;
const WRITE_EVERY: Duration = Duration::from_secs(600);

fn line_path() -> PathBuf {
    backend().data_dir.join("line.json")
}
/// A phone is on another line tomorrow, or in five minutes.
fn stays_put() -> bool {
    !cfg!(target_os = "android") || crate::is_tv()
}

/// The line in Mbit/s: as measured in the last minutes, else as it was the last evenings.
pub fn connection_mbps() -> Option<f64> {
    static READ: Once = Once::new();
    let proxy = &BACKEND.get()?.proxy;
    READ.call_once(|| {
        let known = std::fs::read(line_path()).ok().filter(|_| stays_put());
        let known = known.and_then(|t| serde_json::from_slice::<Value>(&t).ok());
        if let Some(mbps) = known.and_then(|v| remembered(&v, now_secs())) {
            proxy.recall_bandwidth(mbps);
        }
    });
    proxy.usual_mbps()
}
fn remembered(saved: &Value, now: i64) -> Option<f64> {
    let age = now - saved["at"].as_i64()?;
    let mbps = saved["mbps"].as_f64().filter(|m| *m > 0.5)?;
    (0..REMEMBERED).contains(&age).then_some(mbps)
}
/// The line as measured in the last minutes.
pub(super) fn measured_mbps() -> Option<f64> {
    BACKEND.get().and_then(|b| b.proxy.estimated_mbps())
}

/// What the reader of a film sees of the line, in bytes a second (0: nothing yet). `url`: where the
/// film comes from; a server at home says nothing about the line.
pub fn note_line(url: &str, per_sec: u64) {
    static WRITTEN: Mutex<Option<(f64, std::time::Instant)>> = Mutex::new(None);
    let home = url::Url::parse(url).map_or(true, |u| is_local_host(&u));
    if home || per_sec == 0 {
        return;
    }
    let Some(backend) = BACKEND.get() else { return };
    let mbps = per_sec as f64 * 8. / 1e6;
    backend.proxy.settle_bandwidth(mbps);
    let Ok(mut written) = WRITTEN.lock() else {
        return;
    };
    let same = written
        .is_some_and(|(was, at)| at.elapsed() < WRITE_EVERY || (was - mbps).abs() < CHANGED * mbps);
    if !same && stays_put() {
        *written = Some((mbps, std::time::Instant::now()));
        let mbps = (mbps * 10.).round() / 10.;
        let text = json!({"mbps": mbps, "at": now_secs()}).to_string();
        let _ = write_private_file(&line_path(), text.as_bytes());
    }
}

/// The one time a press of Play measures the line: with the first link that answers, which is read
/// on for a moment.
#[derive(Debug, Default)]
pub(super) struct LineCheck(AtomicU8);
const WANTED: u8 = 1;
const UNDER_WAY: u8 = 2;

impl LineCheck {
    /// One to be made if `needed`.
    pub fn new(needed: bool) -> Arc<Self> {
        Arc::new(Self(AtomicU8::new(if needed { WANTED } else { 0 })))
    }
    pub fn is_wanted(&self) -> bool {
        self.0.load(Relaxed) == WANTED
    }
    pub fn is_under_way(&self) -> bool {
        self.0.load(Relaxed) == UNDER_WAY
    }
    /// Its bytes come now, if nobody else's do. Dropped without [`LineCheck::done`] (the link
    /// broke off, Play had enough) it is another's turn.
    pub fn begin(self: &Arc<Self>) -> Option<Measuring> {
        let ours = (self.0).compare_exchange(WANTED, UNDER_WAY, Relaxed, Relaxed);
        ours.is_ok().then(|| Measuring(self.clone()))
    }
    pub fn done(&self) {
        self.0.store(0, Relaxed);
    }
}
/// See [`LineCheck::begin`].
pub(super) struct Measuring(Arc<LineCheck>);
impl Drop for Measuring {
    fn drop(&mut self) {
        let _ = (self.0 .0).compare_exchange(UNDER_WAY, WANTED, Relaxed, Relaxed);
    }
}

/// How the bytes of one answer come. A connection begins slowly and sends twice as much with every
/// round: how much that is in a while says nothing about the line until it is full.
///
/// But over a long way the rounds come one by one, with a pause after each, and what belongs to one
/// comes as fast as the line lets it. Where there are no pauses the line is full, or the server
/// spreads its rounds out: then more comes from one moment to the next.
#[derive(Default)]
pub(super) struct Burst {
    /// When a piece came (seconds from the first byte on), and how many bytes it was.
    came: Vec<(f64, u64)>,
    bytes: u64,
}
/// Mbit/s with which every film can be played: more need not be known.
const PLENTY: f64 = 50.;
/// On a full line the last third of the time brings no more than this many times the one before.
const FULL: f64 = 1.7;
const EVEN: f64 = 1.25;
/// Nothing for so long (seconds), and for so many times as long as usually passes between two
/// pieces, is a pause.
const PAUSE: f64 = 0.01;
const LONGER: f64 = 5.;
/// A round of so many bytes tells how fast they follow each other.
const ROUND: u64 = 64 << 10;
/// Without a pause for so long the rounds have run together.
const LONG: f64 = 0.18;
const SLOW: f64 = 4.;
const SLOW_AFTER: f64 = 0.7;

impl Burst {
    pub fn add(&mut self, at: Duration, bytes: u64) {
        self.came.push((at.as_secs_f64(), bytes));
        self.bytes += bytes;
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    /// What came at the end of this time, and how long that took, if it was no longer more and more.
    fn steadily(&self, from: f64, now: f64) -> Option<(f64, f64)> {
        let third = (now - from) / 3.;
        let between = |a: f64, b: f64| {
            let ours = self.came.iter().filter(|c| c.0 > a && c.0 <= b);
            ours.map(|c| c.1 as f64).sum::<f64>()
        };
        let (before, last) = (
            between(from + third, now - third),
            between(now - third, now),
        );
        let full = last > 0. && last <= before * FULL && self.bytes >= 24 << 10;
        let plenty = last * 8. / 1e6 >= PLENTY * third && self.bytes >= 256 << 10;
        // Two thirds tell more than one, unless it was only just getting there.
        let told = if last <= before * EVEN {
            (before + last, 2. * third)
        } else {
            (last, third)
        };
        (full || plenty).then_some(told)
    }
    /// The line's speed, `after` so long: the bytes and the time that tell it. `None` while that
    /// cannot be said.
    pub fn line(&self, after: Duration) -> Option<(u64, Duration)> {
        let mut gaps: Vec<f64> = (self.came.windows(2)).map(|w| w[1].0 - w[0].0).collect();
        gaps.sort_by(f64::total_cmp);
        let usual = *gaps.get(gaps.len() / 2)?;
        let pause = PAUSE.max(usual * LONGER);
        let rounds: Vec<_> = self.came.chunk_by(|a, b| b.0 - a.0 <= pause).collect();
        let (from, now) = (rounds.last()?.first()?.0, after.as_secs_f64());
        let one_by_one = now - from < LONG;
        // (The first piece of a round was on its way before its time begins.)
        let round = |r: &&[(f64, u64)]| {
            let bytes = r[1..].iter().map(|c| c.1).sum::<u64>();
            let secs = r.last()?.0 - r[0].0;
            (bytes >= ROUND && secs > 0.).then_some((bytes as f64, secs))
        };
        let largest = rounds.iter().filter_map(round);
        let largest = largest.max_by(|a, b| a.0.total_cmp(&b.0));
        let (bytes, secs) = match largest.filter(|_| one_by_one) {
            Some(told) => told,
            // A slow line stumbles now and then, and none of its rounds is that large.
            None if one_by_one && now < SLOW_AFTER => return None,
            None if one_by_one => self.steadily(0., now)?,
            None => self.steadily(from, now)?,
        };
        let secs = secs.max(1e-3);
        // So slow a line looks like one to the other end of the world, until it was given time.
        let slow = bytes * 8. / secs / 1e6 < SLOW;
        (!slow || now >= SLOW_AFTER).then(|| (bytes as u64, Duration::from_secs_f64(secs)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_measured_once_and_by_whoever_gets_to_it() {
        let check = LineCheck::new(true);
        let first = check.begin().unwrap();
        assert!(check.is_under_way() && check.begin().is_none());
        drop(first);
        assert!(check.is_wanted(), "it broke off: another's turn");
        let second = check.begin().unwrap();
        check.done();
        drop(second);
        assert!(!check.is_wanted() && !check.is_under_way() && check.begin().is_none());
        assert!(LineCheck::new(false).begin().is_none());
    }
    #[test]
    fn a_line_is_remembered_for_two_weeks() {
        let saved = json!({"mbps": 48.2, "at": 1_000_000});
        assert_eq!(remembered(&saved, 1_000_000 + 3600), Some(48.2));
        assert_eq!(remembered(&saved, 1_000_000 + REMEMBERED), None);
        assert_eq!(remembered(&saved, 999_000), None, "a clock set back");
        assert_eq!(remembered(&json!({"mbps": 0, "at": 1}), 2), None);
        assert_eq!(remembered(&json!({}), 2), None);
    }

    /// What comes over a line of so many Mbit/s, `rtt` ms away, in rounds that double until it is
    /// full; `spread`: the server sends each evenly over its round. As soon as it is known, or
    /// after 720 ms: what it is taken for.
    fn taken_for(mbps: f64, rtt: f64, spread: bool) -> Option<f64> {
        let (mut burst, mut window, mut at) = (Burst::default(), 14_600., 0.);
        let round = rtt / 1000.;
        let line = mbps * 1e6 / 8.;
        let told = |burst: &Burst, at: f64| {
            let (bytes, time) = burst.line(Duration::from_secs_f64(at))?;
            Some(bytes as f64 * 8. / time.as_secs_f64() / 1e6)
        };
        while burst.bytes() < 1536 << 10 && at < 0.72 {
            let now: f64 = f64::min(window, line * round);
            let long = if spread { round } else { now / line };
            // In pieces of about a TLS record.
            let pieces = (now / 8192.).ceil().max(1.);
            for i in 0..pieces as u32 {
                let when = at + long * f64::from(i + 1) / pieces;
                burst.add(Duration::from_secs_f64(when), (now / pieces) as u64);
            }
            (window, at) = (window * 2., at + round);
            if let Some(found) = told(&burst, at).filter(|_| at >= 0.36) {
                return Some(found);
            }
        }
        told(&burst, at)
    }
    #[test]
    fn a_line_is_told_from_a_connection_that_is_getting_up_to_it() {
        for spread in [false, true] {
            for mbps in [1.5, 5., 9., 20.] {
                for rtt in [10., 25., 50., 80.] {
                    let found = taken_for(mbps, rtt, spread);
                    let right = found.is_some_and(|f| (mbps * 0.6..=mbps * 1.4).contains(&f));
                    assert!(right, "{mbps} Mbit/s, {rtt} ms away, {spread}: {found:?}");
                }
            }
            // Fast ones are never taken for slow ones, however far away.
            for mbps in [60., 100., 300.] {
                for rtt in [10., 25., 50., 80., 150., 250.] {
                    let found = taken_for(mbps, rtt, spread);
                    let right = found.is_none_or(|f| f > 40.);
                    assert!(right, "{mbps} Mbit/s, {rtt} ms away, {spread}: {found:?}");
                }
            }
        }
        // A slow line that stumbles every now and then.
        for mbps in [2., 6., 12.] {
            let (mut burst, mut at) = (Burst::default(), 0.);
            for i in 0.. {
                at += 4096. * 8. / (mbps * 1e6) + if i % 9 == 8 { 0.03 } else { 0. };
                if at > 0.72 {
                    break;
                }
                burst.add(Duration::from_secs_f64(at), 4096);
            }
            let (bytes, time) = burst.line(Duration::from_millis(720)).unwrap();
            let found = bytes as f64 * 8. / time.as_secs_f64() / 1e6;
            assert!(
                (mbps * 0.35..=mbps * 1.2).contains(&found),
                "{mbps}: {found}"
            );
        }
        let nothing = Burst::default();
        assert_eq!(nothing.line(Duration::from_millis(400)), None);
    }
}
