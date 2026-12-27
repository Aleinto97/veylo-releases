//! What the dark room tells who comes back to a film: after some days its last moments, and after
//! falling asleep all of the stretch they may have missed, to say where it goes on. Rules only;
//! the pictures are laid out by `view/prints.rs`.
use crate::backend::{Print, Trail};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const MINUTE: i64 = 60_000;

/// What the pictures are there for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// They are told on the way to the film.
    Tell,
    /// The viewer may have fallen asleep: the film goes on, and offers to go back to one.
    Offer,
    /// They fell asleep. The film waits until they said where it goes on.
    Ask,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Recall {
    pub how: How,
    /// Seconds since the film was left.
    pub away: i64,
    /// In the order they fall. The film goes on from the last one...
    pub prints: Vec<Print>,
    /// ... unless they are of the episode before it.
    pub before: bool,
}

/// Away for this long, the viewer is told where they were: two evenings later, not the next one.
const DAYS: i64 = 40 * HOUR;
/// The same before the next episode of a series.
const BETWEEN: i64 = 4 * DAY;
/// Nobody asks what was slept through before this, nor after that.
const WOKEN: i64 = 2 * HOUR;
const FORGOTTEN: i64 = 14 * DAY;
/// So much of a film nobody touched anything in, late at night, may have been slept through.
const LONG: i64 = 30 * MINUTE;
/// The moments told, how far back they go, and the most to choose from.
const MOMENTS: usize = 4;
const BACK: i64 = 20 * MINUTE;
const CHOICE: usize = 8;

/// Where the film goes on, as far as it is known before it opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next<'a> {
    /// In this video, at this place (ms).
    Here(&'a str, i64),
    /// With the episode after this one, from its beginning.
    After(&'a str),
}

/// What is told of `trail` before the film goes on with `next`. `now` in unix seconds; `hour`:
/// the hour it was when the film was left, where that can be told.
pub fn recall(trail: &Trail, next: Next, now: i64, hour: Option<u32>) -> Option<Recall> {
    let away = now - trail.seen;
    if trail.seen <= 0 || away < 0 {
        return None;
    }
    let late = hour.is_some_and(|h| !(6..21).contains(&h));
    let told = |how, prints: Vec<Print>, least: usize| {
        (prints.len() >= least).then_some(Recall {
            how,
            away,
            prints,
            before: matches!(next, Next::After(_)),
        })
    };
    // It is the film left here, not one that went on elsewhere since.
    let here = match next {
        Next::Here(video, at) => {
            video == trail.video && (trail.asleep || (-20_000..=300_000).contains(&(at - trail.at)))
        }
        Next::After(video) => video == trail.video,
    };
    if !here {
        return None;
    }
    if (WOKEN..FORGOTTEN).contains(&away) && (trail.asleep || late && trail.alone >= LONG) {
        let how = if trail.asleep { How::Ask } else { How::Offer };
        if let Some(r) = told(how, stretch(&trail.prints), 3) {
            return Some(Recall { before: false, ..r });
        }
    }
    match next {
        // (Slept through to its end, and nobody asks any more: it starts over.)
        Next::Here(video, at) if away >= DAYS && !starts_over(&trail.prints, video, at) => {
            told(How::Tell, last(&trail.prints, video, at), 2)
        }
        Next::After(video) if away >= BETWEEN => {
            told(How::Tell, last(&trail.prints, video, i64::MAX), 3)
        }
        _ => None,
    }
}

/// Whether Play begins `video` anew when it was left at `at`.
fn starts_over(prints: &[Print], video: &str, at: i64) -> bool {
    let of = prints.iter().rev().find(|p| p.video == video && p.of > 0);
    of.is_some_and(|p| at > 0 && crate::player::start_position(at, p.of, false) == 0.)
}
/// The last moments of `video` before `at`.
fn last(prints: &[Print], video: &str, at: i64) -> Vec<Print> {
    let of = |p: &&Print| p.video == video && p.at <= at.saturating_add(2000) && !credits(p);
    let mut it: Vec<Print> = prints.iter().filter(of).cloned().collect();
    let end = it.last().map_or(0, |p| p.at);
    it.retain(|p| p.at >= end - BACK);
    it.split_off(it.len().saturating_sub(MOMENTS))
}
/// The credits remind nobody of anything.
fn credits(p: &Print) -> bool {
    p.of > 0 && p.at as f64 > p.of as f64 * 0.94
}

/// The stretch nobody touched anything in, evenly, from the moment somebody was still there.
fn stretch(prints: &[Print]) -> Vec<Print> {
    let mut start = prints.len().saturating_sub(1);
    while start > 0 && prints[start - 1].alone < prints[start].alone {
        start -= 1;
    }
    let all: Vec<&Print> = prints[start..].iter().filter(|p| !credits(p)).collect();
    let (Some(first), Some(last)) = (all.first(), all.last()) else {
        return vec![];
    };
    if all.len() <= CHOICE {
        return all.into_iter().cloned().collect();
    }
    let whole = (last.alone - first.alone) as f64;
    let mut picked: Vec<usize> = vec![];
    for i in 0..CHOICE {
        let goal = first.alone as f64 + whole * i as f64 / (CHOICE - 1) as f64;
        // In order and none twice, with enough left for those after it.
        let from = picked.last().map_or(0, |p| p + 1);
        let to = all.len() - (CHOICE - 1 - i);
        let far = |p: &usize| (all[*p].alone as f64 - goal).abs();
        picked.extend((from..to).min_by(|a, b| far(a).total_cmp(&far(b))));
    }
    picked.into_iter().map(|i| all[i].clone()).collect()
}

impl Recall {
    /// What stands under the film's title.
    pub fn line(&self) -> String {
        match self.how {
            How::Tell => ago(self.away),
            _ => tr!("What\u{2019}s the last thing you remember?").into(),
        }
    }
}

/// How long ago that was, as one says it.
fn ago(secs: i64) -> String {
    let days = (secs + DAY / 2) / DAY;
    match days {
        ..=2 => tr!("Two days ago\u{2026}").into(),
        3 => tr!("Three days ago\u{2026}").into(),
        4 => tr!("Four days ago\u{2026}").into(),
        5 => tr!("Five days ago\u{2026}").into(),
        6 => tr!("Six days ago\u{2026}").into(),
        7..=10 => tr!("A week ago\u{2026}").into(),
        11..=17 => tr!("Two weeks ago\u{2026}").into(),
        18..=25 => tr!("Three weeks ago\u{2026}").into(),
        26..=45 => tr!("A month ago\u{2026}").into(),
        46..=330 => {
            let months = (days + 15) / 30;
            tr!("{months} months ago\u{2026}")
        }
        331..=550 => tr!("A year ago\u{2026}").into(),
        _ => {
            let years = (days + 180) / 365;
            tr!("{years} years ago\u{2026}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    fn print(video: &str, minute: i64, alone: i64) -> Print {
        Print {
            video: video.into(),
            at: minute * MINUTE,
            of: 120 * MINUTE,
            alone: alone * MINUTE,
            ..Print::default()
        }
    }
    fn trail(prints: Vec<Print>, away: i64) -> Trail {
        let last = prints.last().cloned().unwrap_or_default();
        Trail {
            video: last.video,
            at: last.at + 40_000,
            alone: last.alone,
            seen: NOW - away,
            prints,
            ..Trail::default()
        }
    }
    fn minutes(r: &Recall) -> Vec<i64> {
        r.prints.iter().map(|p| p.at / MINUTE).collect()
    }

    #[test]
    fn who_comes_back_after_some_days_is_told_the_last_moments() {
        let prints: Vec<Print> = (30..=40).step_by(2).map(|m| print("tt1", m, 0)).collect();
        let t = |away| trail(prints.clone(), away);
        let next = Next::Here("tt1", 40 * MINUTE + 45_000);
        assert_eq!(
            recall(&t(DAY), next, NOW, Some(21)),
            None,
            "the next evening"
        );
        let r = recall(&t(3 * DAY), next, NOW, Some(21)).unwrap();
        assert_eq!((r.how, minutes(&r)), (How::Tell, vec![34, 36, 38, 40]));
        assert_eq!(r.line(), "Three days ago\u{2026}");
        // Watched on another device since, or another episode.
        let on = Next::Here("tt1", 60 * MINUTE);
        assert_eq!(recall(&t(3 * DAY), on, NOW, None), None);
        assert_eq!(recall(&t(3 * DAY), Next::Here("tt2", 0), NOW, None), None);
        // One moment tells nothing.
        let one = trail(vec![print("tt1", 5, 0)], 3 * DAY);
        assert_eq!(
            recall(&one, Next::Here("tt1", 5 * MINUTE + 40_000), NOW, None),
            None
        );
        // What was seen half an hour before that in the film is another story.
        let far = trail(
            vec![print("tt1", 5, 0), print("tt1", 50, 0), print("tt1", 52, 0)],
            3 * DAY,
        );
        let r = recall(&far, Next::Here("tt1", 52 * MINUTE + 40_000), NOW, None).unwrap();
        assert_eq!(minutes(&r), [50, 52]);
    }

    #[test]
    fn the_next_episode_begins_with_how_the_last_one_ended() {
        let prints: Vec<Print> = (106..=118).step_by(2).map(|m| print("e4", m, 0)).collect();
        let week = trail(prints.clone(), 7 * DAY);
        let r = recall(&week, Next::After("e4"), NOW, None).unwrap();
        assert!(r.before);
        assert_eq!(minutes(&r), [106, 108, 110, 112], "not its credits");
        assert_eq!(r.line(), "A week ago\u{2026}");
        let soon = trail(prints, 2 * DAY);
        assert_eq!(recall(&soon, Next::After("e4"), NOW, None), None);
    }

    #[test]
    fn who_fell_asleep_is_asked_and_who_may_have_is_offered() {
        // Two episodes and a half with nobody there.
        let mut prints = vec![print("e1", 20, 0)];
        prints.extend((1..=9).map(|i| print("e1", 20 + 10 * i, 10 * i)));
        prints.extend((1..=5).map(|i| print("e2", 10 * i, 100 + 10 * i)));
        let mut t = trail(prints, 9 * HOUR);
        t.asleep = true;
        let next = Next::Here("e2", 50 * MINUTE + 40_000);
        let r = recall(&t, next, NOW, Some(23)).unwrap();
        assert_eq!((r.how, r.prints.len()), (How::Ask, CHOICE));
        assert_eq!((r.prints[0].alone, r.prints[7].at), (0, 50 * MINUTE));
        let gaps = r
            .prints
            .windows(2)
            .map(|w| (w[1].alone - w[0].alone) / MINUTE);
        assert!(
            gaps.clone().all(|g| (10..=30).contains(&g)),
            "{:?}",
            gaps.collect::<Vec<_>>()
        );
        assert_eq!(r.line(), "What\u{2019}s the last thing you remember?");
        // Also when all of it was slept through, and the episode after it is next.
        let after = recall(&t, Next::After("e2"), NOW, None).unwrap();
        assert!(after.how == How::Ask && !after.before);
        // A nap is no night, and after weeks nobody knows.
        t.seen = NOW - HOUR;
        assert_eq!(recall(&t, next, NOW, None), None);
        t.seen = NOW - 20 * DAY;
        assert_eq!(recall(&t, next, NOW, None).unwrap().how, How::Tell);
        // Left by hand, late, after an hour and a half untouched.
        (t.asleep, t.seen) = (false, NOW - 20 * HOUR);
        let r = recall(&t, next, NOW, Some(0)).unwrap();
        assert_eq!((r.how, r.prints.len()), (How::Offer, CHOICE));
        assert_eq!(recall(&t, next, NOW, Some(17)), None, "in the afternoon");
        assert_eq!(recall(&t, next, NOW, None), None, "nobody knows when");
        t.alone = 20 * MINUTE;
        assert_eq!(recall(&t, next, NOW, Some(0)), None, "they were there");
    }

    /// Regression: a film slept through to its end, played again after two weeks, was told by its
    /// last scenes, which nobody had seen, and went on from there.
    #[test]
    fn a_film_slept_through_to_its_end_starts_over_once_nobody_asks() {
        let prints = (100..=112).step_by(2).map(|m| Print {
            of: 120 * MINUTE,
            ..print("tt1", m, m - 90)
        });
        let mut t = trail(prints.collect(), 20 * DAY);
        t.asleep = true;
        assert_eq!(recall(&t, Next::Here("tt1", 120 * MINUTE), NOW, None), None);
        // Asked in time, it is; and one left in the middle is told as ever.
        t.seen = NOW - DAY;
        let asked = recall(&t, Next::Here("tt1", 120 * MINUTE), NOW, None).unwrap();
        assert_eq!(asked.how, How::Ask);
        (t.seen, t.at) = (NOW - 20 * DAY, 60 * MINUTE);
        t.prints = (50..=60).step_by(2).map(|m| print("tt1", m, 0)).collect();
        assert!(recall(&t, Next::Here("tt1", 60 * MINUTE), NOW, None).is_some());
    }
    #[test]
    fn time_gone_by_is_said_as_one_says_it() {
        let said = |hours: i64| ago(hours * HOUR);
        assert_eq!(said(46), "Two days ago\u{2026}");
        assert_eq!(said(24 * 8), "A week ago\u{2026}");
        assert_eq!(said(24 * 30), "A month ago\u{2026}");
        assert_eq!(said(24 * 92), "3 months ago\u{2026}");
        assert_eq!(said(24 * 400), "A year ago\u{2026}");
        assert_eq!(said(24 * 800), "2 years ago\u{2026}");
    }
}
