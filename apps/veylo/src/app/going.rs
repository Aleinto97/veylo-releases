//! Continue watching: what is under way, the series that go on with another episode, and the
//! films somebody slept through to their end; the last one watched first.
use super::*;
use crate::picks_rules::{goes_on, GoesOn};
use std::collections::HashMap;

/// A series left alone for longer than this is not waited for any more (seconds).
const FOLLOWED: i64 = 400 * DAY;
const DAY: i64 = 86_400;
/// An episode that came out this long ago is still a new one: its series comes first again.
const NEW: i64 = 12 * DAY;
/// Series looked up, and how many of them at once.
const SERIES: usize = 40;
const AT_ONCE: usize = 4;
/// A film slept through is asked about for this long.
const SLEPT: i64 = 4 * DAY;

/// The episode a series goes on with.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::app) struct NextUp {
    /// "S1 E6".
    pub tag: String,
    /// Its own picture, if there is one.
    pub picture: String,
    /// When it came out (unix seconds; 0: nobody says).
    out: i64,
    /// When the one before it was watched.
    seen: i64,
}
impl NextUp {
    /// It came out just now, after the last one was watched.
    fn is_new(&self, now: i64) -> bool {
        self.out > self.seen && now - self.out < NEW
    }
}
/// The episode of these that `m` goes on with, if one is out. `watched`: those seen; `seen`: when
/// the last one was.
fn after(
    m: &Media,
    episodes: &[backend::Episode],
    watched: &HashSet<String>,
    seen: i64,
    now: i64,
) -> Option<NextUp> {
    let GoesOn::Play { episode: it, .. } = goes_on(m, episodes, watched, now) else {
        return None;
    };
    let picture = Some(&it.thumbnail).filter(|t| t.starts_with("https://"));
    Some(NextUp {
        tag: it.label(),
        picture: picture.cloned().unwrap_or_default(),
        out: day_of(&it.released).unwrap_or(0),
        seen,
    })
}
/// Whether its catalogue says that a series has ended.
fn is_over(m: &Media) -> bool {
    let status = m.raw["status"].as_str().unwrap_or_default();
    let ends = ["ended", "canceled", "cancelled"];
    ends.iter().any(|e| status.eq_ignore_ascii_case(e))
}
/// The day "2011-05-22T…" names, in unix seconds.
fn day_of(date: &str) -> Option<i64> {
    let mut parts = date.get(..10)?.splitn(3, '-');
    let mut part = || parts.next()?.parse::<i64>().ok();
    let (y, m, d) = (part()?, part()?, part()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days since 1970, years counted from March.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400);
    Some((days + (153 * m + 2) / 5 + d - 719_469) * DAY)
}

impl App {
    /// The library changed: looks up what the series in it go on with. Most know their episodes
    /// already; the details of the others come from the same place as the title page's.
    pub(in crate::app) fn follow(&mut self) {
        self.follows += 1;
        let (id, now) = (self.follows, backend::now_secs());
        let mut names = HashSet::new();
        // (The history says when; whether the last episode was finished the library does.)
        let series: Vec<(Film, i64)> = (self.viewing_history.iter())
            .filter(|s| is_episodic(&s.media.kind) && now - s.at < FOLLOWED)
            .filter(|s| names.insert((s.media.kind.as_str(), s.media.id.as_str())))
            .filter_map(|s| Some((self.kept(&s.media.kind, &s.media.id)?.clone(), s.at)))
            .filter(|(m, _)| m.video_watched && m.liked >= 0)
            .take(SERIES)
            .collect();
        if series.is_empty() {
            self.next_up = HashMap::new();
            return;
        }
        let jobs = self.jobs.clone();
        self.jobs.run(async move {
            let mut found = HashMap::new();
            let mut open = vec![];
            for (m, seen) in series {
                let episodes = backend::known_episodes(&m);
                let watched = backend::watched_episodes(&m).await;
                match after(&m, &episodes, &watched, seen, now) {
                    Some(next) => drop(found.insert(m.key(), next)),
                    // No more of it will come.
                    None if is_over(&m) && !episodes.is_empty() => {}
                    None => open.push((m, watched, seen)),
                }
            }
            if open.is_empty() {
                return Msg::NextUp(id, found);
            }
            jobs.post(Msg::NextUp(id, found.clone()));
            let gate = Arc::new(tokio::sync::Semaphore::new(AT_ONCE));
            let mut asked = tokio::task::JoinSet::new();
            for (m, watched, seen) in open {
                let gate = gate.clone();
                asked.spawn(async move {
                    let _turn = gate.acquire().await.ok()?;
                    let meta = backend::title_meta(&m).await.ok()?;
                    Some((m.key(), after(&m, &meta.episodes, &watched, seen, now)?))
                });
            }
            while let Some(one) = asked.join_next().await {
                found.extend(one.ok().flatten());
            }
            Msg::NextUp(id, found)
        });
    }
    /// The episode `m` goes on with, unless one of it is under way or it was put aside.
    pub(in crate::app) fn next_up(&self, m: &Media) -> Option<&NextUp> {
        let next = self.next_up.get(&m.key())?;
        (!backend::in_progress(m) && m.video_watched && !backend::is_aside(m)).then_some(next)
    }
    /// What Continue watching holds.
    pub(in crate::app) fn going(&self) -> Films {
        let now = backend::now_secs();
        let seen: HashMap<String, i64> = (self.viewing_history.iter().rev())
            .map(|s| (s.media.key(), s.at))
            .collect();
        let when = |m: &Media| -> Option<i64> {
            let at = seen.get(&m.key()).copied().unwrap_or(0);
            if m.liked < 0 {
                None
            } else if backend::in_progress(m) || slept_through(m, now) {
                Some(at)
            } else {
                let next = self.next_up(m)?;
                Some(if next.is_new(now) {
                    next.out.max(at)
                } else {
                    at
                })
            }
        };
        let mut going: Vec<(i64, Film)> = (self.library.iter())
            .filter_map(|m| Some((when(m)?, m.clone())))
            .collect();
        going.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        going.into_iter().map(|(_, m)| m).collect()
    }
    /// How its card goes on: "S2 E5 · 23 min left", "S1 E6 · Next episode".
    pub(in crate::app) fn goes_on(&self, m: &Media) -> String {
        let now = backend::now_secs();
        if slept_through(m, now) {
            return tr!("Fell asleep?").into();
        }
        match self.next_up(m) {
            Some(next) if next.is_new(now) => format!("{} · {}", next.tag, tr!("New episode")),
            Some(next) => format!("{} · {}", next.tag, tr!("Next episode")),
            None => view::discovery::continue_subtitle(m),
        }
    }
    /// Takes `m` off Continue watching: the card goes, and the place in what is under way. What was
    /// watched of a series, or of a film seen before, stays watched. A film or a series nothing of
    /// which was finished leaves no history behind.
    pub(in crate::app) fn not_going_on(&mut self, m: &Film) {
        let known = self.known(m);
        let going = backend::in_progress(&known);
        if going && !(known.watched || known.video_watched || known.seen_videos > 0) {
            return self.forget_title(m);
        }
        backend::trail_forget(&known);
        if is_episodic(&known.kind) {
            backend::set_aside(&known);
        }
        if going {
            self.stands_nowhere(&known);
            self.jobs.run(async move {
                Msg::Forgotten(backend::leave(&known).await.is_ok())
            });
        }
        self.programme = None;
        self.tv.channels.rebuild();
    }
    /// On screen at once: `m` is not under way any more.
    fn stands_nowhere(&mut self, m: &Film) {
        let mut left = (**m).clone();
        (left.position_ms, left.duration_ms, left.again) = (0, 0, false);
        let left = Arc::new(left);
        let mut library: Films = self.library.to_vec();
        for f in library.iter_mut().filter(|f| same(f, m)) {
            *f = left.clone();
        }
        self.library = library.into();
        if let Some(kept) = self.lookup.get_mut(&m.kind).and_then(|k| k.get_mut(&m.id)) {
            *kept = left;
        }
    }
}
/// It ran to its end, a few days ago at most, with nobody there.
pub(in crate::app) fn slept_through(m: &Media, now: i64) -> bool {
    let over = m.watched && m.kind == "movie" || is_episodic(&m.kind) && m.video_watched;
    let video = m.last_video_id.as_deref().unwrap_or(&m.id);
    let asleep = |t: backend::Trail| t.asleep && t.video == video && now - t.seen < SLEPT;
    over && backend::trail_of(m).is_some_and(asleep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(last: &str) -> Media {
        let v = serde_json::json!({
            "id": "tt9", "type": "series", "name": "S", "video_id": last, "video_watched": true,
        });
        Media::from_json(&v, "x").unwrap()
    }
    fn episode(season: i64, number: i64, released: &str) -> backend::Episode {
        backend::Episode {
            id: format!("tt9:{season}:{number}"),
            season,
            number,
            title: String::new(),
            original_title: String::new(),
            thumbnail: format!("https://pictures.example/{season}/{number}.jpg"),
            overview: String::new(),
            released: released.into(),
        }
    }

    #[test]
    fn a_day_is_read_from_its_date() {
        assert_eq!(day_of("1970-01-01"), Some(0));
        assert_eq!(day_of("2000-02-29T20:00:00.000Z"), Some(951_782_400));
        assert_eq!(day_of("2026-12-26"), Some(1_798_243_200));
        assert_eq!(day_of("2026-13-01"), None);
        assert_eq!(day_of("soon"), None);
        // The day before the first of March, in a year that is no leap year.
        assert_eq!(
            day_of("2027-02-28").unwrap() + DAY,
            day_of("2027-03-01").unwrap()
        );
    }

    #[test]
    fn a_series_goes_on_with_the_next_episode_that_is_out() {
        let now = day_of("2026-12-26").unwrap();
        let list = [
            episode(0, 1, "2020-01-01"),
            episode(1, 1, "2026-10-01T00:00:00.000Z"),
            episode(1, 2, "2026-10-08"),
            episode(2, 1, "2026-12-20"),
            episode(2, 2, "2026-12-27"),
        ];
        let next = |last: &str, seen: &str| {
            let watched = HashSet::from([last.to_owned()]);
            after(&series(last), &list, &watched, day_of(seen).unwrap(), now)
        };
        let e2 = next("tt9:1:1", "2026-10-02").unwrap();
        assert_eq!((e2.tag.as_str(), e2.is_new(now)), ("S1 E2", false));
        assert!(e2.picture.ends_with("/1/2.jpg"));
        // Another season began after the last one was seen.
        let s2 = next("tt9:1:2", "2026-10-09").unwrap();
        assert_eq!((s2.tag.as_str(), s2.is_new(now)), ("S2 E1", true));
        // Seen late: it is only the next one.
        assert!(!next("tt9:1:2", "2026-12-25").unwrap().is_new(now));
        // Everything that is out was seen: tomorrow's is not yet.
        let all: HashSet<String> = ["1:1", "1:2", "2:1"].map(|e| format!("tt9:{e}")).into();
        let seen = day_of("2026-12-25").unwrap();
        assert_eq!(after(&series("tt9:2:1"), &list, &all, seen, now), None);
        // After a special it goes on where the seasons were left.
        let some: HashSet<String> = ["0:1", "1:1"].map(|e| format!("tt9:{e}")).into();
        let on = after(&series("tt9:0:1"), &list, &some, seen, now).unwrap();
        assert_eq!(on.tag, "S1 E2");
    }
}
