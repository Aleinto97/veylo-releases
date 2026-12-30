//! Whether something is found at all, read off a table: one look for a letter, however many patterns are looked for.
//! What a letter leads to is worked out when it is met for the first time, and kept.

use super::read::{Set, Step};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Letters that no part of the patterns tells apart are of one kind.
#[derive(Debug)]
pub(super) struct Kinds {
    plain: [u8; 128],
    /// The first letter of each stretch of the others, and its kind.
    others: Vec<(char, u8)>,
    /// How many there are; the number behind them is the end of a text.
    pub many: usize,
    /// The sets each kind is in, all sets for a kind; and whether its letters are those of a word.
    has: Vec<bool>,
    words: Vec<bool>,
}
impl Kinds {
    fn new(sets: &[Set]) -> Self {
        let mut met: HashMap<Vec<bool>, u8> = HashMap::new();
        let mut this = Self {
            plain: [0; 128],
            others: Vec::new(),
            many: 0,
            has: Vec::new(),
            words: Vec::new(),
        };
        let mut kind = |c: char, this: &mut Self| {
            let word = is_word(c);
            let of: Vec<bool> = (sets.iter().map(|set| set.has(c))).chain([word]).collect();
            let next = met.len();
            *met.entry(of).or_insert_with_key(|of| {
                this.has.extend(&of[..sets.len()]);
                this.words.push(word);
                next.try_into()
                    .expect("a pattern with as many kinds of letters")
            })
        };
        for c in '\0'..='\x7f' {
            this.plain[c as usize] = kind(c, &mut this);
        }
        // Where one of the sets begins or ends, or spaces do.
        let mut edges = vec!['\u{80}'];
        for set in sets {
            let of = set.others.iter().map(|(from, to)| (*from, *to));
            edges.extend(of.flat_map(|(from, to)| [from, super::read::after(to)]));
        }
        if sets.iter().any(|set| set.other_words) {
            let spaces = ('\u{80}'..='\u{3000}').filter(|c| c.is_whitespace());
            edges.extend(spaces.flat_map(|c| [c, super::read::after(c)]));
        }
        edges.sort_unstable();
        edges.dedup();
        for c in edges {
            let kind = kind(c, &mut this);
            this.others.push((c, kind));
        }
        this.many = met.len();
        this
    }
    pub fn of(&self, c: char) -> usize {
        if let Some(kind) = self.plain.get(c as usize) {
            return (*kind).into();
        }
        let row = self.others.partition_point(|(first, _)| *first <= c);
        self.others[row - 1].1.into()
    }
    pub fn is_in(&self, kind: usize, set: usize) -> bool {
        self.has[kind * (self.has.len() / self.many) + set]
    }
}
pub(super) fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Where one may stand in the patterns after some letters: at steps that wait for the next one. (Those a pattern
/// begins with are never named: one stands there always.)
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    steps: Vec<u16>,
    /// One of those a pattern begins with was come to on another way as well.
    again: bool,
    after_word: bool,
    /// The patterns that were found with the last letter.
    found: u64,
}
/// The steps that wait for something, and the patterns that are at their end.
type Reached = (Vec<u16>, u64);
#[derive(Debug, Default)]
struct Known {
    states: Vec<State>,
    rows: HashMap<State, u32>,
    /// What a letter of each kind leads to from where the patterns begin, behind a word and not.
    begun: Vec<Option<Reached>>,
}

#[derive(Debug)]
pub(super) struct Table {
    pub steps: Vec<Step>,
    pub kinds: Kinds,
    /// What is reached from each step that waits when it is past.
    past: Vec<Reached>,
    /// What is reached before any letter; and what is found in nothing at the beginning of a text.
    always: Reached,
    at_start: u64,
    /// For each state and kind the state it leads to: where its row begins, with a mark if something was found.
    next: Box<[AtomicU32]>,
    found: Box<[AtomicU64]>,
    known: Mutex<Known>,
}
const FOUND: u32 = 1 << 31;

impl Table {
    /// Of several patterns: all their steps, one pattern behind the other. It keeps no more than `most` states:
    /// what is met beyond them is worked out each time.
    pub fn new(steps: Vec<Step>, sets: &[Set], most: usize) -> Self {
        let kinds = Kinds::new(sets);
        let wide = kinds.many + 1;
        // The pattern each step belongs to.
        let of: Vec<usize> = (steps.iter())
            .scan(0, |of, step| {
                let this = *of;
                *of += usize::from(matches!(step, Step::Done));
                Some(this)
            })
            .collect();
        assert!(of.last().is_some_and(|last| *last < 64) && steps.len() < 1 << 16);
        // (The first three states: at the beginning of a text, and in it behind a letter of a word or not.)
        let begins = |at_start: bool| {
            let first = (0..steps.len()).filter(|i| *i == 0 || of[*i] != of[*i - 1]);
            join(first.map(|step| reached(&steps, &of, step, at_start)))
        };
        let past = (steps.iter().enumerate())
            .map(|(i, step)| match step {
                Step::One(_) | Step::Edge | Step::Last => reached(&steps, &of, i + 1, false),
                _ => Reached::default(),
            })
            .collect();
        let (always, start) = (begins(false), begins(true));
        let next = std::iter::repeat_with(AtomicU32::default);
        let found = std::iter::repeat_with(AtomicU64::default);
        let mut this = Self {
            next: next.take(most * wide).collect(),
            found: found.take(most).collect(),
            known: Mutex::default(),
            at_start: start.1,
            steps,
            kinds,
            past,
            always,
        };
        let begins = [
            (start, false),
            Default::default(),
            (Reached::default(), true),
        ];
        let begins = begins.map(|(reached, after_word)| this.state(reached, after_word));
        // (Row 0 is none: a 0 in the table means nothing is known.)
        this.known = Mutex::new(Known {
            rows: begins.iter().cloned().zip(1..).collect(),
            states: [begins[1].clone()].into_iter().chain(begins).collect(),
            begun: vec![None; 2 * wide],
        });
        this
    }
    fn state(&self, (mut steps, found): Reached, after_word: bool) -> State {
        let all = steps.len();
        steps.retain(|step| self.always.0.binary_search(step).is_err());
        State {
            again: steps.len() < all,
            steps,
            after_word,
            found,
        }
    }
    /// What a letter of a kind leads to from some steps; the kind behind the last one is the end of the text.
    fn lead(&self, steps: &[u16], after_word: bool, kind: usize) -> Reached {
        let is_end = kind == self.kinds.many;
        let is_word = !is_end && self.kinds.words[kind];
        let mut all = Reached::default();
        let mut left = steps.to_vec();
        let mut i = 0;
        while let Some(step) = left.get(i).map(|step| usize::from(*step)) {
            i += 1;
            let (steps, found) = &self.past[step];
            match self.steps[step] {
                Step::One(set) if !is_end && self.kinds.is_in(kind, set) => {
                    all.0.extend(steps);
                    all.1 |= found;
                }
                // (Still in front of the letter.)
                Step::Edge if after_word != is_word => {
                    let new = steps.iter().filter(|step| !left.contains(step));
                    let new: Vec<u16> = new.copied().collect();
                    left.extend(new);
                    all.1 |= found;
                }
                Step::Last if is_end => {
                    let new = steps.iter().filter(|step| !left.contains(step));
                    let new: Vec<u16> = new.copied().collect();
                    left.extend(new);
                    all.1 |= found;
                }
                _ => {}
            }
        }
        all
    }
    fn step(&self, begun: &mut [Option<Reached>], from: &State, kind: usize) -> State {
        let begun = &mut begun[2 * kind + usize::from(from.after_word)];
        let begun = begun.get_or_insert_with(|| self.lead(&self.always.0, from.after_word, kind));
        let own = self.lead(&from.steps, from.after_word, kind);
        let is_word = self.kinds.words.get(kind).is_some_and(|word| *word);
        self.state(join([begun.clone(), own]), is_word)
    }

    /// Whether something is found from a place on; and if so, between which places something begins that is.
    pub fn first(&self, text: &str, from: usize) -> Option<Range<usize>> {
        let mut first = None;
        self.go::<true>(text, from, |_, near| {
            first = Some(near);
            false
        });
        first
    }
    /// Goes through a text from a place on, and says which patterns were found with each letter, until it is told
    /// that this will do; and (`NEAR`) the last place at which nothing had begun that was not over, and where it is.
    pub fn go<const NEAR: bool>(
        &self,
        text: &str,
        from: usize,
        mut goes_on: impl FnMut(u64, Range<usize>) -> bool,
    ) {
        let in_nothing = if from == 0 {
            self.at_start
        } else {
            self.always.1
        };
        if in_nothing != 0 && !goes_on(in_nothing, from..from) {
            return;
        }
        let bytes = text.as_bytes();
        let wide = self.kinds.many + 1;
        let begin = match from.checked_sub(1).map(|i| is_word(bytes[i].into())) {
            None => 1,
            Some(false) => 2,
            Some(true) => 3,
        };
        // (Row 0 is that of a state there was no room for, which is held here then.)
        let (mut row, mut other) = (begin * wide, None);
        // (In the states of rows 2 and 3 nothing has begun.)
        let nothing = |row: usize| row.wrapping_sub(2 * wide) <= wide;
        let (mut at, mut near) = (from, from);
        loop {
            // As long as all is known and nothing found.
            while let Some(b) = bytes.get(at).filter(|b| **b < 0x80) {
                let kind = usize::from(self.kinds.plain[usize::from(*b)]);
                let next = self.next[row + kind].load(Ordering::Relaxed);
                if next.wrapping_sub(1) >= FOUND - 1 {
                    break;
                }
                row = next as usize;
                at += 1;
                if NEAR && nothing(row) {
                    near = at;
                }
            }
            let letter = text[at..].chars().next();
            let kind = letter.map_or(self.kinds.many, |c| self.kinds.of(c));
            at += letter.map_or(0, char::len_utf8);
            let mut next = self.next[row + kind].load(Ordering::Relaxed);
            if next == 0 {
                match self.learn(row, other.take(), kind) {
                    Ok(known) => next = known,
                    Err(state) => {
                        if state.found != 0 && !goes_on(state.found, near..at) {
                            return;
                        }
                        (row, other) = (0, Some(state));
                    }
                }
            }
            if next != 0 {
                row = (next & !FOUND) as usize;
                if next & FOUND != 0 {
                    fence(Ordering::Acquire);
                    if !goes_on(self.found[row / wide].load(Ordering::Relaxed), near..at) {
                        return;
                    }
                }
                if NEAR && nothing(row) {
                    near = at;
                }
            }
            if letter.is_none() {
                return;
            }
        }
    }
    /// What a letter leads to that was not met before in this state. `Err`: to one more than there is room for.
    #[cold]
    fn learn(&self, row: usize, other: Option<State>, kind: usize) -> Result<u32, State> {
        let wide = self.kinds.many + 1;
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let known = &mut *known;
        let from = other.as_ref().unwrap_or(&known.states[row / wide]);
        let state = self.step(&mut known.begun, from, kind);
        let mark = if state.found == 0 { 0 } else { FOUND };
        let number = match known.rows.get(&state) {
            Some(number) => *number,
            None if known.states.len() == self.found.len() => return Err(state),
            None => {
                let number = known.states.len();
                self.found[number].store(state.found, Ordering::Relaxed);
                known.states.push(state.clone());
                known.rows.insert(state, number as u32);
                number as u32
            }
        };
        let next = (number * wide as u32) | mark;
        if other.is_none() {
            self.next[row + kind].store(next, Ordering::Release);
        }
        Ok(next)
    }
}
/// The steps that wait for something, from one on, as far as no letter is needed.
fn reached(steps: &[Step], of: &[usize], from: usize, at_start: bool) -> Reached {
    let mut reached = Reached::default();
    let (mut left, mut seen) = (vec![from], Vec::new());
    while let Some(i) = left.pop() {
        if seen.contains(&i) {
            continue;
        }
        seen.push(i);
        match steps[i] {
            Step::One(_) | Step::Edge | Step::Last => reached.0.push(i as u16),
            Step::Either(one, two) => left.extend([one, two]),
            Step::Go(to) => left.push(to),
            Step::Keep(_) => left.push(i + 1),
            Step::First if at_start => left.push(i + 1),
            Step::First => {}
            Step::Done => reached.1 |= 1 << of[i],
        }
    }
    reached
}
/// All that is reached one way or the other, in order.
fn join(all: impl IntoIterator<Item = Reached>) -> Reached {
    let mut joined = Reached::default();
    for (steps, found) in all {
        joined.0.extend(steps);
        joined.1 |= found;
    }
    joined.0.sort_unstable();
    joined.0.dedup();
    joined
}
