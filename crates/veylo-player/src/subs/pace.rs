//! Puts subtitles made for another copy of a film in step with this one.
//!
//! There are many copies of a film: one begins with half a second more of a studio's sign, one runs
//! at 25 pictures a second instead of 24. Subtitles are made for one of them and come early, late,
//! or further and further off in the others. But a film mostly brings some of its own, in whatever
//! language, and its index says when their lines are shown. People speak when they speak: laid on
//! those, the lines of the others meet them in one place, and there they belong.

/// How the times of a subtitle file become those of the film.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pace {
    pub rate: f64,
    pub shift: f64,
}

impl Default for Pace {
    /// As they are.
    fn default() -> Self {
        Self {
            rate: 1.0,
            shift: 0.0,
        }
    }
}

impl Pace {
    pub fn at(&self, secs: f64) -> f64 {
        secs * self.rate + self.shift
    }
}

/// How well subtitles fit a film.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub pace: Pace,
    /// The share of their lines that begin when one of the film's own does.
    pub share: f64,
}

/// Pictures a second of a film as it is sold in America, where it was slowed down a little.
const SLOWED: f64 = 24_000.0 / 1001.0;
/// What one copy's time is to another's.
const RATES: [f64; 7] = [
    1.0,
    25.0 / SLOWED,
    SLOWED / 25.0,
    25.0 / 24.0,
    24.0 / 25.0,
    24.0 / SLOWED,
    SLOWED / 24.0,
];
/// Two copies begin at most this far apart.
const REACH: f64 = 90.0;
/// How finely the places are counted in which lines meet.
const CELL: f64 = 0.1;
/// Places looked at for each rate.
const PLACES: usize = 3;
/// Two lines this close begin together: nobody writes them down to the same picture.
const NEAR: f64 = 0.35;
/// With fewer lines nothing can be said.
const FEWEST: usize = 40;
/// So large a share of the lines has to meet, and so many times what would by chance.
const ENOUGH: f64 = 0.4;
const CHANCE: f64 = 1.8;
/// Somebody writes their lines down a little later than another: no reason to move them.
const HABIT: f64 = 0.25;
const NO_WORSE: f64 = 0.15;

/// How `lines` are put in step with a film whose own begin at `film` (both rising, in seconds).
/// `None` where they are not of this film, or of another cut of it, or too few to tell.
pub fn fit(film: &[f64], lines: &[f64]) -> Option<Fit> {
    // (Fifty signs drawn in one moment are no fifty lines.)
    let mut film = film.to_vec();
    film.dedup_by(|next, before| *next - *before < CELL);
    let film = &film[..];
    let span = film.last()? - film.first()?;
    if film.len() < FEWEST || lines.len() < FEWEST || span <= 0.0 {
        return None;
    }
    let meets = |pace: Pace| Fit {
        pace,
        share: share(film, lines, pace),
    };
    let as_is = meets(Pace::default());
    let mut best = as_is;
    let mut votes = vec![0u16; (2.0 * REACH / CELL) as usize + 1];
    for rate in RATES {
        count(film, lines, rate, &mut votes);
        for cell in fullest(&votes) {
            let shift = (cell as f64 + 0.5) * CELL - REACH;
            let mut pace = Pace { rate, shift };
            for _ in 0..2 {
                pace.shift += lag(film, lines, pace);
            }
            let found = meets(pace);
            // Rather one that is as fast as the film.
            let faster = if best.pace.rate == rate { 0.0 } else { 0.02 };
            if found.share > best.share + faster {
                best = found;
            }
        }
    }
    let little = best.pace.rate == 1.0 && best.pace.shift.abs() <= HABIT;
    if little && as_is.share > best.share - NO_WORSE {
        best = as_is;
    }
    // How much of the film's time is near the beginning of a line.
    let near = film.windows(2).map(|w| (w[1] - w[0]).min(2.0 * NEAR));
    let by_chance = (near.sum::<f64>() / span).min(1.0);
    (best.share >= ENOUGH.max(by_chance * CHANCE)).then_some(best)
}

/// Counts how many pairs of lines meet in each place: `rate` given, the film's line comes so much
/// later than the other.
fn count(film: &[f64], lines: &[f64], rate: f64, votes: &mut [u16]) {
    votes.fill(0);
    let mut first = 0;
    for line in lines {
        let at = line * rate;
        first += film[first..].partition_point(|f| *f < at - REACH);
        for f in film[first..].iter().take_while(|f| **f < at + REACH) {
            let cell = ((f - at + REACH) / CELL) as usize;
            if let Some(v) = votes.get_mut(cell) {
                *v = v.saturating_add(1);
            }
        }
    }
}

/// The places most pairs meet in, those beside them counted too.
fn fullest(votes: &[u16]) -> Vec<usize> {
    let around = |i: usize| -> u32 {
        let near = &votes[i.saturating_sub(1)..(i + 2).min(votes.len())];
        near.iter().map(|v| u32::from(*v)).sum()
    };
    let mut found: Vec<usize> = Vec::new();
    for _ in 0..PLACES {
        let free = (0..votes.len()).filter(|i| found.iter().all(|f| f.abs_diff(*i) > 4));
        found.extend(free.max_by_key(|i| around(*i)));
    }
    found
}

/// How much later the film's lines begin that these meet: of half of them less, of half more.
fn lag(film: &[f64], lines: &[f64], pace: Pace) -> f64 {
    let mut lags: Vec<f64> = (lines.iter())
        .filter_map(|line| nearest(film, pace.at(*line)))
        .filter(|lag| lag.abs() <= NEAR)
        .collect();
    lags.sort_by(f64::total_cmp);
    lags.get(lags.len() / 2).copied().unwrap_or(0.0)
}

fn share(film: &[f64], lines: &[f64], pace: Pace) -> f64 {
    let meets = |line: &&f64| nearest(film, pace.at(**line)).is_some_and(|lag| lag.abs() <= NEAR);
    lines.iter().filter(meets).count() as f64 / lines.len().max(1) as f64
}

/// How much later than `at` the film's nearest line begins.
fn nearest(film: &[f64], at: f64) -> Option<f64> {
    let after = film.partition_point(|f| *f < at);
    let near = [after.checked_sub(1), Some(after)].into_iter().flatten();
    near.filter_map(|i| film.get(i))
        .map(|f| f - at)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look like chance and are the same every time, from 0 to 1.
    fn chance(seed: u64) -> impl FnMut() -> f64 {
        let mut state = seed | 1;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        }
    }
    /// The lines of a film of two hours: now somebody answers, now nobody speaks for a while.
    fn film(seed: u64) -> Vec<f64> {
        let mut next = chance(seed);
        let mut at = 40.0;
        std::iter::from_fn(move || {
            at += if next() < 0.06 {
                20.0 + next() * 60.0
            } else {
                1.3 + next() * 4.5
            };
            (at < 7000.0).then_some(at)
        })
        .collect()
    }
    /// The same lines written down by somebody else, for another copy: `pace` leads back. Some are
    /// left out, some cut in two, none begins at quite the same moment.
    fn others(film: &[f64], pace: Pace, seed: u64) -> Vec<f64> {
        let mut next = chance(seed);
        let mut lines = Vec::new();
        for at in film {
            let what = next();
            let theirs = |at: f64| (at - pace.shift) / pace.rate;
            if what > 0.2 {
                lines.push(theirs(at + (next() - 0.5) * 0.3));
            }
            if what > 0.8 {
                lines.push(theirs(at + 0.9 + next()));
            }
        }
        lines.retain(|t| *t > 0.0);
        lines.sort_by(f64::total_cmp);
        lines
    }
    fn close(found: Option<Fit>, want: Pace) {
        let found = found.expect("they fit");
        let off = |secs: f64| (found.pace.at(secs) - want.at(secs)).abs();
        assert!(off(0.0) < 0.12 && off(7000.0) < 0.3, "{found:?} {want:?}");
        assert!(found.share > 0.6, "{found:?}");
    }

    #[test]
    fn lines_made_for_another_copy_are_put_in_step() {
        let film = film(7);
        assert!(film.len() > 1000, "{}", film.len());
        for (rate, shift) in [
            (1.0, 0.6),
            (1.0, -1.7),
            (1.0, 42.4),
            (1.0, -80.0),
            (25.0 / SLOWED, 0.7),
            (SLOWED / 25.0, 1.6),
            (25.0 / 24.0, -12.0),
            (24.0 / SLOWED, -2.1),
        ] {
            let pace = Pace { rate, shift };
            close(fit(&film, &others(&film, pace, 11)), pace);
        }
    }
    #[test]
    fn those_in_step_are_left_alone() {
        let film = film(3);
        let late = Pace {
            rate: 1.0,
            shift: -0.15,
        };
        for pace in [Pace::default(), late] {
            let found = fit(&film, &others(&film, pace, 5)).unwrap();
            assert_eq!(found.pace, Pace::default());
        }
    }
    #[test]
    fn those_of_another_film_do_not_fit() {
        for seed in 20..32 {
            let (ours, theirs) = (film(seed), film(seed + 100));
            assert_eq!(fit(&ours, &others(&theirs, Pace::default(), 1)), None);
        }
        // Nor can anything be said with a few.
        let ours = film(7);
        assert_eq!(fit(&ours, &ours[..30]), None);
        assert_eq!(fit(&ours[..30], &ours), None);
        assert_eq!(fit(&[], &ours), None);
        assert_eq!(fit(&[5.0; 100], &ours), None);
    }

    /// Regression: with hundreds of signs beside its dialogue any match looked like chance.
    #[test]
    fn signs_drawn_by_the_hundred_do_not_hide_the_dialogue() {
        let film: Vec<f64> = film(7).into_iter().take(400).collect();
        let pace = Pace {
            rate: 1.0,
            shift: 2.3,
        };
        let lines = others(&film, pace, 11);
        let mut crowded = film.clone();
        for at in film.iter().step_by(10) {
            crowded.extend([*at; 40]);
        }
        crowded.sort_by(f64::total_cmp);
        close(fit(&crowded, &lines), pace);
    }
}
