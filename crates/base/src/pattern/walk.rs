//! Where something is found, and each of its groups: one way through a pattern after the other, the better ones
//! first; and where that would take too long, all of them at once.

use super::read::Step;
use super::table::{is_word, Table};
use std::ops::Range;

/// Ways that stand somewhere, the better ones first.
struct Ways {
    /// The step each stands at, and the places it kept, as many for each.
    steps: Vec<usize>,
    places: Vec<usize>,
    /// Steps somebody stands at already, by when that was.
    seen: Vec<usize>,
}
/// What is still to be gone into: a step, or a place as it was before the steps in front of this were gone into.
enum Left {
    Step(usize),
    Back(usize, usize),
}
/// The same with the letter that comes next.
enum Way {
    Step(usize, usize),
    Back(usize, usize),
}
/// So many letters behind the first end of something it is looked for one way after the other; and so many steps
/// in front of as many letters may be marked.
const FAR: usize = 48;
const MARKS: usize = 1 << 14;
pub(super) struct Walk<'a> {
    pub table: &'a Table,
    pub text: &'a str,
    /// The kinds of letters something that is found may begin with; none of them if it may be nothing.
    pub begins: &'a [bool],
    /// How many places are kept.
    pub places: usize,
}

impl Walk<'_> {
    /// The first place where the pattern is found, which begins and ends somewhere in `near`, or ends later.
    pub fn find(&self, near: Range<usize>) -> Option<Vec<usize>> {
        match self.one_by_one(&near) {
            Ok(found) => Some(found),
            Err(()) => self.all_at_once(near.start),
        }
    }
    /// `Err`: it goes on too far.
    fn one_by_one(&self, near: &Range<usize>) -> Result<Vec<usize>, ()> {
        let steps = &self.table.steps;
        let kinds = &self.table.kinds;
        let end = near.end + FAR;
        // (No way is gone twice from a step in front of the same letter: it would end as it did.)
        let mut gone = [0u64; MARKS / 64];
        let gone = gone
            .get_mut(..=(end - near.start) * steps.len() / 64)
            .ok_or(())?;
        let mut places = vec![usize::MAX; self.places];
        let mut left = Vec::with_capacity(16);
        for (i, _) in self.text[near.start..]
            .char_indices()
            .chain([(self.text.len() - near.start, ' ')])
        {
            let begin = near.start + i;
            left.push(Way::Step(0, begin));
            while let Some(way) = left.pop() {
                let (step, at) = match way {
                    Way::Step(step, at) => (step, at),
                    Way::Back(place, was) => {
                        places[place] = was;
                        continue;
                    }
                };
                if at >= end {
                    return Err(());
                }
                let mark = (at - near.start) * steps.len() + step;
                if gone[mark / 64] >> (mark % 64) & 1 == 1 {
                    continue;
                }
                gone[mark / 64] |= 1 << (mark % 64);
                let next = match steps[step] {
                    Step::Done => {
                        (places[0], places[1]) = (begin, at);
                        return Ok(places);
                    }
                    Step::One(set) => {
                        let letter = self.text[at..].chars().next();
                        letter
                            .filter(|c| kinds.is_in(kinds.of(*c), set))
                            .map(|c| (step + 1, at + c.len_utf8()))
                    }
                    Step::Either(one, two) => {
                        left.push(Way::Step(two, at));
                        Some((one, at))
                    }
                    Step::Go(to) => Some((to, at)),
                    Step::Keep(place) => {
                        left.push(Way::Back(place, places[place]));
                        places[place] = at;
                        Some((step + 1, at))
                    }
                    Step::First => (at == 0).then_some((step + 1, at)),
                    Step::Last => (at == self.text.len()).then_some((step + 1, at)),
                    Step::Edge => self.is_edge(at).then_some((step + 1, at)),
                };
                left.extend(next.map(|(step, at)| Way::Step(step, at)));
            }
        }
        Err(())
    }
    /// Whether a word begins or ends at a place.
    fn is_edge(&self, at: usize) -> bool {
        let is_word_at = |at: usize| {
            let letter = self.text.as_bytes().get(at);
            letter.is_some_and(|b| is_word((*b).into()))
        };
        at.checked_sub(1).is_some_and(is_word_at) != is_word_at(at)
    }
    fn all_at_once(&self, from: usize) -> Option<Vec<usize>> {
        let kinds = &self.table.kinds;
        let new = || Ways {
            steps: Vec::new(),
            places: Vec::new(),
            seen: vec![usize::MAX; self.table.steps.len()],
        };
        let (mut now, mut next) = (new(), new());
        let (mut left, mut kept) = (Vec::new(), vec![usize::MAX; self.places]);
        let mut found = None;
        let mut letters = self.text[from..].char_indices();
        loop {
            let (at, kind, length) = match letters.next() {
                Some((i, c)) => (from + i, kinds.of(c), c.len_utf8()),
                None => (self.text.len(), kinds.many, 0),
            };
            // A new way begins at every letter, after all that began before it, until something is found.
            if found.is_none() && self.begins.get(kind).is_none_or(|begins| *begins) {
                kept.fill(usize::MAX);
                kept[0] = at;
                self.enter(&mut now, &mut left, 0, &mut kept, at);
            } else if now.steps.is_empty() {
                if found.is_some() || length == 0 {
                    break;
                }
                continue;
            }
            let ways = now.steps.iter().zip(now.places.chunks_exact(self.places));
            for (step, places) in ways {
                match self.table.steps[*step] {
                    Step::One(set) if length > 0 && kinds.is_in(kind, set) => {
                        kept.copy_from_slice(places);
                        self.enter(&mut next, &mut left, step + 1, &mut kept, at + length);
                    }
                    Step::Done => {
                        found = Some(places.to_vec());
                        // (All that come after it are worse.)
                        break;
                    }
                    _ => {}
                }
            }
            if length == 0 {
                break;
            }
            now.steps.clear();
            now.places.clear();
            std::mem::swap(&mut now, &mut next);
        }
        found
    }
    /// Goes on from a step as far as no letter is needed; `at` is the place in the text.
    fn enter(
        &self,
        ways: &mut Ways,
        left: &mut Vec<Left>,
        step: usize,
        places: &mut [usize],
        at: usize,
    ) {
        left.push(Left::Step(step));
        while let Some(one) = left.pop() {
            let step = match one {
                Left::Step(step) => step,
                Left::Back(place, was) => {
                    places[place] = was;
                    continue;
                }
            };
            if std::mem::replace(&mut ways.seen[step], at) == at {
                continue;
            }
            let goes_on = match self.table.steps[step] {
                Step::One(_) | Step::Done => {
                    ways.steps.push(step);
                    ways.places.extend_from_slice(places);
                    if let (Step::Done, Some(end)) = (
                        self.table.steps[step],
                        ways.places.iter_mut().nth_back(places.len() - 2),
                    ) {
                        *end = at;
                    }
                    false
                }
                Step::Either(one, two) => {
                    left.extend([Left::Step(two), Left::Step(one)]);
                    false
                }
                Step::Go(to) => {
                    left.push(Left::Step(to));
                    false
                }
                Step::Keep(place) => {
                    left.push(Left::Back(place, places[place]));
                    places[place] = at;
                    true
                }
                Step::First => at == 0,
                Step::Last => at == self.text.len(),
                Step::Edge => self.is_edge(at),
            };
            if goes_on {
                left.push(Left::Step(step + 1));
            }
        }
    }
}
