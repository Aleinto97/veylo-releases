//! Reads a pattern: into steps, one behind the other, and the sets of letters they ask for.

#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    /// A letter of the set of this number.
    One(usize),
    /// Goes on at both, rather at the first.
    Either(usize, usize),
    Go(usize),
    /// Keeps this place.
    Keep(usize),
    First,
    Last,
    Edge,
    Done,
}
/// Letters, by whether they are plain ones or others.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Set {
    pub plain: u128,
    pub others: Vec<(char, char)>,
    /// All others that are no space, or all of them.
    pub other_words: bool,
    any_other: bool,
}
impl Set {
    fn add(&mut self, from: char, to: char) {
        for c in from..=to.min('\x7f') {
            self.plain |= 1 << (c as u32);
        }
        if to > '\x7f' {
            self.others.push((from.max('\u{80}'), to));
        }
    }
    pub fn has(&self, c: char) -> bool {
        if c.is_ascii() {
            return self.plain >> (c as u32) & 1 == 1;
        }
        self.any_other
            || self.other_words && !c.is_whitespace()
            || self
                .others
                .iter()
                .any(|(from, to)| (*from..=*to).contains(&c))
    }
    /// All that is in another one, too.
    fn join(&mut self, other: &Self) {
        self.plain |= other.plain;
        self.others.extend(&other.others);
        self.other_words |= other.other_words;
        self.any_other |= other.any_other;
    }
    /// What `\d` and the like name.
    fn named(name: char) -> Option<Self> {
        let mut set = Self::default();
        match name {
            'd' => set.add('0', '9'),
            'w' => [('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]
                .into_iter()
                .for_each(|(from, to)| set.add(from, to)),
            's' => {
                ['\t', '\n', '\x0b', '\x0c', '\r', ' ']
                    .into_iter()
                    .for_each(|c| set.add(c, c));
                let all = '\u{80}'..='\u{3000}';
                all.filter(|c| c.is_whitespace())
                    .for_each(|c| set.others.push((c, c)));
            }
            _ => return None,
        }
        Some(set)
    }
    /// All letters that are not in it.
    fn others(self) -> Self {
        let mut set = Self {
            plain: !self.plain,
            ..Self::default()
        };
        if self.others.is_empty() {
            set.any_other = true;
        } else if self.others.iter().all(|(c, _)| c.is_whitespace()) {
            set.other_words = true;
        } else {
            let mut from = '\u{80}';
            let mut others = self.others;
            others.sort_unstable();
            for (first, last) in others {
                if first > from {
                    set.others.push((from, before(first)));
                }
                from = from.max(after(last));
            }
            set.others.push((from, char::MAX));
        }
        set
    }
    fn of_any_size(mut self) -> Self {
        for c in 'a'..='z' {
            let (small, large) = (1 << (c as u32), 1 << (c.to_ascii_uppercase() as u32));
            if self.plain & (small | large) != 0 {
                self.plain |= small | large;
            }
        }
        self
    }
}
pub(super) fn before(c: char) -> char {
    char::from_u32(c as u32 - 1).unwrap_or('\u{d7ff}')
}
pub(super) fn after(c: char) -> char {
    char::from_u32(c as u32 + 1).unwrap_or(if c == char::MAX { c } else { '\u{e000}' })
}

/// Reads what somebody wrote into the program: a mistake in it is one of the program.
pub(super) struct Reader<'p> {
    left: std::iter::Peekable<std::str::Chars<'p>>,
    whole: &'p str,
    pub steps: Vec<Step>,
    pub sets: Vec<Set>,
    pub groups: usize,
    any_size: bool,
}
impl<'p> Reader<'p> {
    /// All of a pattern.
    pub fn read(pattern: &'p str) -> Self {
        let plain = pattern.strip_prefix("(?i)");
        let mut reader = Self {
            left: plain.unwrap_or(pattern).chars().peekable(),
            whole: pattern,
            steps: Vec::new(),
            sets: Vec::new(),
            groups: 0,
            any_size: plain.is_some(),
        };
        reader.choices();
        if reader.left.next().is_some() {
            reader.wrong("an end of no group");
        }
        reader.steps.push(Step::Done);
        reader
    }
    fn wrong(&self, what: &str) -> ! {
        panic!("{what} in the pattern {}", self.whole)
    }
    fn next(&mut self) -> char {
        match self.left.next() {
            Some(c) => c,
            None => self.wrong("an early end"),
        }
    }
    fn is_next(&mut self, c: char) -> bool {
        self.left.next_if_eq(&c).is_some()
    }
    fn choices(&mut self) {
        let from = self.steps.len();
        self.parts();
        if !self.is_next('|') {
            return;
        }
        // (The first choice, and a way to the others in front of it.)
        self.insert(from, Step::Either(from + 1, self.steps.len() + 2));
        let end = self.steps.len();
        self.steps.push(Step::Go(0));
        self.choices();
        self.steps[end] = Step::Go(self.steps.len());
    }
    /// Puts a step between others, which move on by one.
    fn insert(&mut self, at: usize, step: Step) {
        for step in &mut self.steps[at..] {
            match step {
                Step::Either(one, two) => (*one, *two) = (*one + 1, *two + 1),
                Step::Go(to) => *to += 1,
                _ => {}
            }
        }
        self.steps.insert(at, step);
    }
    fn parts(&mut self) {
        while let Some(c) = self.left.next_if(|c| !matches!(c, '|' | ')')) {
            let from = self.steps.len();
            self.part(c);
            self.how_often(from);
        }
    }
    fn part(&mut self, c: char) {
        let set = match c {
            '(' => {
                let place = if self.is_next('?') {
                    if self.next() != ':' {
                        self.wrong("a group of an unknown kind");
                    }
                    None
                } else {
                    self.groups += 1;
                    Some(2 * self.groups)
                };
                self.steps.extend(place.map(Step::Keep));
                self.choices();
                if !self.is_next(')') {
                    self.wrong("a group without its end");
                }
                self.steps.extend(place.map(|place| Step::Keep(place + 1)));
                return;
            }
            '^' => return self.steps.push(Step::First),
            '$' => return self.steps.push(Step::Last),
            '[' => self.set(),
            '.' => {
                let mut line = Set::default();
                line.add('\n', '\n');
                line.others()
            }
            '\\' => match self.next() {
                'b' => return self.steps.push(Step::Edge),
                c => self.told(c),
            },
            '*' | '+' | '?' | '{' => self.wrong("a number of nothing"),
            c => {
                let mut set = Set::default();
                set.add(c, c);
                set
            }
        };
        let set = if self.any_size {
            set.of_any_size()
        } else {
            set
        };
        let number = self.sets.iter().position(|one| *one == set);
        self.steps
            .push(Step::One(number.unwrap_or(self.sets.len())));
        if number.is_none() {
            self.sets.push(set);
        }
    }
    /// What stands behind a backslash, but for `\b`.
    fn told(&mut self, c: char) -> Set {
        if let Some(set) = Set::named(c) {
            return set;
        }
        if let Some(set) = Set::named(c.to_ascii_lowercase()).filter(|_| c.is_ascii_uppercase()) {
            return set.others();
        }
        let c = self.told_letter(c);
        let mut set = Set::default();
        set.add(c, c);
        set
    }
    fn told_letter(&mut self, c: char) -> char {
        match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'x' => {
                let digits = [self.next(), self.next()].map(|c| c.to_digit(16));
                match digits {
                    [Some(a), Some(b)] => char::from((a * 16 + b) as u8),
                    _ => self.wrong("a letter by a number that is none"),
                }
            }
            c if c.is_ascii_alphanumeric() => self.wrong("an unknown letter behind a backslash"),
            c => c,
        }
    }
    fn set(&mut self) -> Set {
        let not = self.is_next('^');
        let mut set = Set::default();
        let mut first = true;
        loop {
            // (A bracket in front is a letter of it.)
            let is_first = std::mem::take(&mut first);
            let from = match self.next() {
                ']' if !is_first => break,
                '\\' => {
                    let c = self.next();
                    if let Some(named) = Set::named(c) {
                        set.join(&named);
                        continue;
                    }
                    self.told_letter(c)
                }
                c => c,
            };
            // (A stroke at the end is one, and between two letters all from one to the other.)
            let mut ahead = self.left.clone();
            let mut to = from;
            if ahead.next() == Some('-') && ahead.next().is_some_and(|c| c != ']') {
                self.next();
                to = match self.next() {
                    '\\' => {
                        let c = self.next();
                        self.told_letter(c)
                    }
                    c => c,
                };
                if to < from {
                    self.wrong("a set that goes backwards");
                }
            }
            set.add(from, to);
        }
        if self.any_size {
            set = set.of_any_size();
        }
        if not {
            set.others()
        } else {
            set
        }
    }
    /// How often what begins at `from` may come: it is written down so many times.
    fn how_often(&mut self, from: usize) {
        let (least, most) = match self.left.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                self.next();
                let least = self.number();
                let most = if self.is_next(',') {
                    let more = self.left.peek().is_some_and(char::is_ascii_digit);
                    more.then(|| self.number())
                } else {
                    Some(least)
                };
                if self.left.peek() != Some(&'}') || most.is_some_and(|most| most < least) {
                    self.wrong("a number of times that is none");
                }
                (least, most)
            }
            _ => return,
        };
        self.next();
        let one: Vec<Step> = self.steps.drain(from..).collect();
        for _ in 0..least {
            self.again(&one, from);
        }
        match most {
            Some(most) => {
                // Each one more only behind the one before it.
                let ways: Vec<usize> = (least..most)
                    .map(|_| {
                        let way = self.steps.len();
                        self.steps.push(Step::Either(way + 1, 0));
                        self.again(&one, from);
                        way
                    })
                    .collect();
                let end = self.steps.len();
                for way in ways {
                    self.steps[way] = Step::Either(way + 1, end);
                }
            }
            None => {
                let way = self.steps.len();
                self.steps.push(Step::Either(way + 1, 0));
                self.again(&one, from);
                self.steps.push(Step::Go(way));
                self.steps[way] = Step::Either(way + 1, self.steps.len());
            }
        }
    }
    fn number(&mut self) -> usize {
        let mut number = 0;
        while let Some(c) = self.left.next_if(char::is_ascii_digit) {
            number = number * 10 + (c as usize - '0' as usize);
        }
        number
    }
    /// Steps that stood at `from`, once more at the end.
    fn again(&mut self, one: &[Step], from: usize) {
        let by = self.steps.len() - from;
        self.steps.extend(one.iter().map(|step| match step {
            Step::Either(one, two) => Step::Either(one + by, two + by),
            Step::Go(to) => Step::Go(to + by),
            step => *step,
        }));
    }
}
