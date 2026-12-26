//! Which episodes of the series on the page have been watched, and the counts the season
//! strip shows. Pure state: the store is reached from `app.rs`, which keeps this in step
//! with it (loaded when a series opens and when playback ends, changed on a toggle).
use crate::backend::Episode;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Which store answer a reload may still be: the series followed and how many writes had
/// finished when it was asked for. An answer asked for before a write finished may not have
/// that write in it, so it is dropped (the write's own reload follows).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Ticket {
    generation: u64,
    settled: u64,
}

/// The watched episodes of one series (`key` is the film's `Media::key()`).
///
/// The store is the truth; the page shows it with the marks still on their way to it laid
/// on top, so a toggle shows at once, a failed write falls back to what the store has, and
/// an answer from the store that crossed a write in flight never undoes a newer mark.
#[derive(Default)]
pub(super) struct Seen {
    key: String,
    /// What the store said last, with every write that worked since put in.
    base: HashSet<String>,
    /// Marks whose write has not finished: id -> (watched, write number).
    overlay: HashMap<String, (bool, u64)>,
    /// `base` with `overlay` on top: what the page shows.
    ids: HashSet<String>,
    loaded: bool,
    /// Bumped whenever another series is followed.
    generation: u64,
    /// Writes finished so far (for this series).
    settled: u64,
    /// Writes numbered so far.
    writes: u64,
}
impl Seen {
    /// Start following `key`; what was known about another series is dropped. Returns the
    /// ticket to hand back with the store's answer.
    pub fn begin(&mut self, key: &str) -> Ticket {
        if self.key != key {
            self.key = key.to_owned();
            self.base.clear();
            self.overlay.clear();
            self.ids.clear();
            self.loaded = false;
            self.generation += 1;
            self.settled = 0;
        }
        Ticket {
            generation: self.generation,
            settled: self.settled,
        }
    }
    /// The store's answer. Ignored when it is for another series, or was asked for before a
    /// write finished (it may predate that write).
    pub fn load(&mut self, key: &str, ticket: Ticket, ids: HashSet<String>) -> bool {
        if self.key != key
            || ticket
                != (Ticket {
                    generation: self.generation,
                    settled: self.settled,
                })
        {
            return false;
        }
        self.base = ids;
        self.loaded = true;
        self.merge();
        true
    }
    /// Mark `ids` watched or not, at once; the store is written behind it. Returns the write
    /// number to hand to [`Seen::settle`] with the store's answer.
    pub fn set(&mut self, key: &str, ids: &[String], watched: bool) -> u64 {
        if self.key != key {
            self.begin(key);
        }
        self.writes += 1;
        for id in ids {
            self.overlay.insert(id.clone(), (watched, self.writes));
        }
        self.merge();
        self.writes
    }
    /// The store answered write `write` (marking `ids` `watched`): `ok` puts it in the store's
    /// picture; a failure leaves the store's picture as it was, so the page falls back to it.
    /// Returns false when the write was for a series no longer followed.
    pub fn settle(
        &mut self,
        key: &str,
        write: u64,
        ids: &[String],
        watched: bool,
        ok: bool,
    ) -> bool {
        if self.key != key {
            return false;
        }
        self.settled += 1;
        for id in ids {
            if self.overlay.get(id).is_some_and(|(_, n)| *n == write) {
                self.overlay.remove(id);
            }
            if ok {
                if watched {
                    self.base.insert(id.clone());
                } else {
                    self.base.remove(id);
                }
            }
        }
        self.merge();
        true
    }
    fn merge(&mut self) {
        self.ids = self.base.clone();
        for (id, (watched, _)) in &self.overlay {
            if *watched {
                self.ids.insert(id.clone());
            } else {
                self.ids.remove(id);
            }
        }
    }
    /// The watched set of `key`, once it is known.
    pub fn of(&self, key: &str) -> Option<&HashSet<String>> {
        (self.key == key && self.loaded).then_some(&self.ids)
    }
    pub fn has(&self, key: &str, id: &str) -> bool {
        self.of(key).is_some_and(|s| s.contains(id))
    }
}
/// How many of a season's episodes were watched.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Count {
    pub seen: usize,
    pub total: usize,
}
impl Count {
    pub fn all(self) -> bool {
        self.total > 0 && self.seen >= self.total
    }
    /// 0..=1, for the bar under a season's poster.
    pub fn fraction(self) -> f32 {
        if self.total == 0 {
            0.
        } else {
            self.seen as f32 / self.total as f32
        }
    }
    /// The badge on a season: the episode count, or "3/10" once some were watched.
    pub fn badge(self) -> String {
        if self.seen > 0 {
            format!("{}/{}", self.seen, self.total)
        } else {
            self.total.to_string()
        }
    }
    /// How a screen reader says it.
    pub fn said(self) -> String {
        match (self.seen > 0, self.total == 1) {
            (true, true) => tr!("{} of {} episode watched", self.seen, self.total),
            (true, false) => tr!("{} of {} episodes watched", self.seen, self.total),
            (false, true) => tr!("{} episode", self.total),
            (false, false) => tr!("{} episodes", self.total),
        }
    }
}
/// Per season, how many of its episodes (`(season, video id)`) are in `seen`.
pub(super) fn season_counts<'a>(
    episodes: impl IntoIterator<Item = (i64, &'a str)>,
    seen: &HashSet<String>,
) -> BTreeMap<i64, Count> {
    let mut out: BTreeMap<i64, Count> = BTreeMap::new();
    for (season, id) in episodes {
        let c = out.entry(season).or_default();
        c.total += 1;
        c.seen += usize::from(seen.contains(id));
    }
    out
}
/// The episodes "Mark series watched" covers: the regular seasons, or everything listed when
/// a series has nothing else (specials alone, or a single flat list).
#[derive(Clone, Debug, Default)]
pub(super) struct Regular {
    /// Out by now: what the press marks, and what a watched series has all of.
    pub aired: Vec<String>,
    /// Announced only. Never marked, but cleared with the others.
    pub ahead: Vec<String>,
}
impl Regular {
    pub fn new(episodes: &[Episode], now: i64) -> Self {
        let main = episodes.iter().any(|e| e.season > 0);
        let mut out = Self::default();
        for e in episodes.iter().filter(|e| !main || e.season > 0) {
            if crate::picks_rules::aired(e, now) {
                out.aired.push(e.id.clone());
            } else {
                out.ahead.push(e.id.clone());
            }
        }
        out
    }
    pub fn all_in(&self, seen: &HashSet<String>) -> bool {
        !self.aired.is_empty() && self.aired.iter().all(|id| seen.contains(id))
    }
    /// What a press changes when the series is (`all`) or is not watched: the episodes, and
    /// whether they become watched.
    pub fn press(&self, all: bool) -> (Vec<String>, bool) {
        let mut ids = self.aired.clone();
        if all {
            ids.extend(self.ahead.iter().cloned());
        }
        (ids, !all)
    }
    /// Why there is nothing to mark.
    pub fn nothing(&self) -> &'static str {
        if self.ahead.is_empty() {
            tr!("Episodes are still loading.")
        } else {
            tr!("No episode has aired yet.")
        }
    }
}
/// A person's name as a search: whitespace folded, nothing when there is no name.
pub(super) fn person_query(name: &str) -> Option<String> {
    let q = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!q.is_empty()).then_some(q)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }
    fn episode(season: i64, id: &str, released: &str) -> Episode {
        Episode {
            id: id.into(),
            season,
            number: 1,
            title: String::new(),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: released.into(),
        }
    }
    fn eps() -> Vec<(i64, &'static str)> {
        vec![(1, "a"), (1, "b"), (1, "c"), (2, "d"), (2, "e"), (0, "sp")]
    }
    #[test]
    fn counts_per_season() {
        let c = season_counts(eps(), &set(&["a", "c", "e", "sp", "gone"]));
        assert_eq!(c[&1], Count { seen: 2, total: 3 });
        assert_eq!(c[&2], Count { seen: 1, total: 2 });
        assert_eq!(c[&0], Count { seen: 1, total: 1 });
        assert!(c[&0].all() && !c[&1].all());
    }
    #[test]
    fn badge_and_speech() {
        assert_eq!(Count { seen: 0, total: 10 }.badge(), "10");
        assert_eq!(Count { seen: 3, total: 10 }.badge(), "3/10");
        assert_eq!(
            Count { seen: 3, total: 10 }.said(),
            "3 of 10 episodes watched"
        );
        assert_eq!(Count { seen: 0, total: 1 }.said(), "1 episode");
        assert_eq!(Count { seen: 5, total: 10 }.fraction(), 0.5);
        assert_eq!(Count::default().fraction(), 0.);
        assert!(!Count::default().all());
    }
    #[test]
    fn toggling_changes_one_episode() {
        let mut s = Seen::default();
        let ticket = s.begin("series:tt1");
        assert!(
            s.of("series:tt1").is_none(),
            "unknown until the store answers"
        );
        assert!(s.load("series:tt1", ticket, set(&["a"])));
        assert!(s.has("series:tt1", "a") && !s.has("series:tt1", "b"));
        s.set("series:tt1", &["b".into()], true);
        s.set("series:tt1", &["a".into()], false);
        assert!(!s.has("series:tt1", "a") && s.has("series:tt1", "b"));
    }
    #[test]
    fn an_answer_in_flight_does_not_undo_a_toggle() {
        // The store is asked, then a mark is made before the answer (without it) arrives.
        let mut s = Seen::default();
        let ticket = s.begin("k");
        let w = s.set("k", &["a".into()], true);
        assert!(
            s.load("k", ticket, HashSet::new()),
            "nothing finished yet: the answer is current"
        );
        assert!(
            s.has("k", "a"),
            "the mark on its way stays on top of the store's answer"
        );
        assert!(s.settle("k", w, &["a".into()], true, true));
        assert!(s.has("k", "a"));
        let fresh = s.begin("k");
        assert!(s.load("k", fresh, set(&["a", "b"])));
        assert!(s.has("k", "b"));
    }
    /// Regression: two quick marks; the first write's reload (asked for while the second was
    /// still in flight) used to drop the second mark from the page until its own reload.
    #[test]
    fn a_reload_between_two_writes_keeps_the_second_mark() {
        let mut s = Seen::default();
        let t = s.begin("k");
        assert!(s.load("k", t, HashSet::new()));
        let w1 = s.set("k", &["a".into()], true);
        let w2 = s.set("k", &["b".into()], true);
        s.settle("k", w1, &["a".into()], true, true);
        let reload = s.begin("k");
        // The store has "a" only: "b" is still being written.
        assert!(s.load("k", reload, set(&["a"])));
        assert!(s.has("k", "a") && s.has("k", "b"));
        s.settle("k", w2, &["b".into()], true, true);
        assert!(s.has("k", "b"));
    }
    /// Regression: an answer asked for before a write finished arrives after it: it may lack
    /// the write, so it is dropped rather than shown.
    #[test]
    fn an_answer_older_than_a_finished_write_is_dropped() {
        let mut s = Seen::default();
        let t = s.begin("k");
        assert!(s.load("k", t, HashSet::new()));
        let before = s.begin("k");
        let w = s.set("k", &["a".into()], true);
        s.settle("k", w, &["a".into()], true, true);
        assert!(!s.load("k", before, HashSet::new()));
        assert!(s.has("k", "a"));
    }
    /// Regression: a failed write falls back to the store's picture without touching the
    /// series on the page when it was for another one.
    #[test]
    fn a_failed_write_falls_back_and_never_switches_series() {
        let mut s = Seen::default();
        let t = s.begin("one");
        assert!(s.load("one", t, set(&["x"])));
        let w = s.set("one", &["a".into(), "x".into()], false);
        assert!(!s.has("one", "x"));
        s.settle("one", w, &["a".into(), "x".into()], false, false);
        assert!(
            s.has("one", "x") && !s.has("one", "a"),
            "back to what the store has"
        );
        // A mark on "one", then the viewer opens "two"; the write for "one" then fails.
        let w = s.set("one", &["y".into()], true);
        let t2 = s.begin("two");
        assert!(s.load("two", t2, set(&["b"])));
        assert!(!s.settle("one", w, &["y".into()], true, false));
        assert!(s.has("two", "b"), "the series on the page is left alone");
        assert!(s.of("one").is_none());
    }
    #[test]
    fn a_later_mark_outlives_an_earlier_writes_answer() {
        let mut s = Seen::default();
        let t = s.begin("k");
        assert!(s.load("k", t, HashSet::new()));
        let w1 = s.set("k", &["a".into()], true);
        let w2 = s.set("k", &["a".into()], false);
        s.settle("k", w1, &["a".into()], true, true);
        assert!(
            !s.has("k", "a"),
            "the newer unmark is still on its way and wins"
        );
        s.settle("k", w2, &["a".into()], false, true);
        assert!(!s.has("k", "a"));
    }
    #[test]
    fn another_series_starts_clean() {
        let mut s = Seen::default();
        let t = s.begin("one");
        s.load("one", t, set(&["a"]));
        let t2 = s.begin("two");
        assert!(s.of("one").is_none() && s.of("two").is_none());
        assert!(
            !s.load("one", t2, set(&["a"])),
            "an answer for the series that was left"
        );
        assert!(
            !s.load("two", t, set(&["a"])),
            "an answer asked for the series that was left"
        );
    }
    #[test]
    fn series_pill_covers_regular_seasons() {
        let list = |eps: Vec<(i64, &str)>| -> Vec<Episode> {
            eps.into_iter().map(|(s, id)| episode(s, id, "")).collect()
        };
        let now = 1_800_000_000; // 2027-01-15
        assert_eq!(
            Regular::new(&list(eps()), now).aired,
            ["a", "b", "c", "d", "e"]
        );
        assert_eq!(Regular::new(&list(vec![(0, "sp")]), now).aired, ["sp"]);
        assert!(Regular::new(&[], now).aired.is_empty());
    }
    /// Regression: an announced season was marked too, so its episodes showed as watched on
    /// the day they came out.
    #[test]
    fn episodes_that_have_not_aired_are_not_marked() {
        let now = 1_800_000_000; // 2027-01-15
        let mut list = vec![
            episode(1, "a", "2026-03-01T00:00:00.000Z"),
            episode(1, "b", "2027-01-15"),
            episode(2, "c", "2027-09-01"),
            episode(2, "d", "TBA"),
            episode(0, "sp", "2026-01-01"),
        ];
        let r = Regular::new(&list, now);
        assert_eq!(r.press(false), (vec!["a".into(), "b".into()], true));
        // What has aired makes a watched series, whatever is still to come.
        assert!(r.all_in(&set(&["a", "b"])) && !r.all_in(&set(&["a", "c"])));
        // Clearing takes everything along, also a mark an announced episode has already.
        assert_eq!(r.press(true).0, ["a", "b", "c", "d"]);
        assert!(!r.press(true).1);
        // Nothing out yet: nothing to mark, not even the specials.
        list.drain(..2);
        let r = Regular::new(&list, now);
        assert!(r.aired.is_empty() && !r.all_in(&set(&["c", "d"])));
        assert_eq!(r.nothing(), "No episode has aired yet.");
        assert_eq!(Regular::default().nothing(), "Episodes are still loading.");
    }
    #[test]
    fn people_open_a_search_for_their_name() {
        assert_eq!(
            person_query("  Cate   Blanchett "),
            Some("Cate Blanchett".into())
        );
        assert_eq!(person_query("   "), None);
    }
    /// The store round trip behind the toggle, on an isolated data folder.
    #[test]
    fn marks_persist_through_the_store() {
        let _ = crate::init_test_backend();
        let media = crate::backend::Media::from_json(
            &serde_json::json!({"id": "tt0903747", "type": "series", "name": "Test Series"}),
            "https://v3-cinemeta.strem.io/manifest.json",
        )
        .unwrap();
        let ids = vec!["tt0903747:1:1".to_owned(), "tt0903747:1:2".to_owned()];
        let rt = crate::backend::runtime().unwrap();
        let got = rt.block_on(async {
            crate::backend::set_episodes_watched(&media, ids.clone(), true)
                .await
                .unwrap();
            crate::backend::flush_progress().await;
            let both = crate::backend::watched_episodes(&media).await;
            crate::backend::set_episodes_watched(&media, vec![ids[0].clone()], false)
                .await
                .unwrap();
            crate::backend::flush_progress().await;
            (both, crate::backend::watched_episodes(&media).await)
        });
        assert_eq!(got.0, set(&["tt0903747:1:1", "tt0903747:1:2"]));
        assert_eq!(got.1, set(&["tt0903747:1:2"]));
    }
}
