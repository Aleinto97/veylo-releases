//! Looks for what is described by a pattern: `r"\bVEYLO-[A-Za-z0-9_-]{16,}\b"`.
//!
//! A pattern has letters, sets of them (`[a-z]`, `[^\s]`, `\d \w \s .`), groups that are told of (`(…)`) or only
//! hold together (`(?:…)`), choices (`a|b`), how often something may come (`* + ? {2} {2,} {2,5}`), and `^`, `$`
//! and `\b` for the beginning, the end and the edge of a word; `(?i)` in front: large and small letters are the
//! same. That, `\d`, `\w` and `\b` go for plain letters only. However it is written, a text is gone through once
//! and no more: a line that somebody else wrote cannot make it slow.

mod read;
mod table;
mod walk;

use read::{Reader, Step};
use std::borrow::Cow;
use std::ops::Range;
use table::Table;
use walk::Walk;

/// A pattern that was read.
#[derive(Debug)]
pub struct Pattern {
    table: Table,
    begins: Vec<bool>,
    /// How many places are kept: two for the whole, and two for each group.
    places: usize,
}
/// Where the whole was found, and each group.
pub struct Found<'t> {
    text: &'t str,
    places: Vec<usize>,
}

impl Pattern {
    /// Reads a pattern. It is written into the program, and a mistake in it ends the program.
    pub fn new(pattern: &str) -> Self {
        let read = Reader::read(pattern);
        // (A few hundred states are more than what comes by leads to.)
        let table = Table::new(read.steps, &read.sets, 256);
        Self {
            places: 2 * (read.groups + 1),
            begins: begins(&table),
            table,
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.is_found(text, 0)
    }
    /// The first place where it is found: of what begins there, what the pattern names first.
    pub fn find<'t>(&self, text: &'t str) -> Option<Found<'t>> {
        self.find_from(text, 0)
    }
    /// All places, one behind the other.
    pub fn find_all<'p, 't: 'p>(&'p self, text: &'t str) -> impl Iterator<Item = Found<'t>> + 'p {
        let mut from = 0;
        let mut last_end = None;
        std::iter::from_fn(move || loop {
            let found = self.find_from(text, from)?;
            let whole = found.range(0)?;
            from = whole.end;
            if whole.is_empty() {
                // (Nothing was found there: on from the next letter, and not where the last one ended.)
                from += text[from..].chars().next().map_or(1, char::len_utf8);
                if last_end == Some(whole.end) {
                    if from > text.len() {
                        return None;
                    }
                    continue;
                }
            }
            last_end = Some(whole.end);
            return Some(found);
        })
    }
    /// The text with something else in each place. (`$1` in what a [`With`] is stands for the first group.)
    pub fn replace_all<'t>(&self, text: &'t str, with: impl With) -> Cow<'t, str> {
        let mut out = String::new();
        let mut from = 0;
        for found in self.find_all(text) {
            let whole = found.range(0).unwrap_or_default();
            out.push_str(&text[from..whole.start]);
            with.put(&found, &mut out);
            from = whole.end;
        }
        if from == 0 && out.is_empty() {
            return Cow::Borrowed(text);
        }
        out.push_str(&text[from..]);
        Cow::Owned(out)
    }

    fn find_from<'t>(&self, text: &'t str, from: usize) -> Option<Found<'t>> {
        let near = (from <= text.len()).then(|| self.table.first(text, from))??;
        let walk = Walk {
            table: &self.table,
            text,
            begins: &self.begins,
            places: self.places,
        };
        let places = walk.find(near)?;
        Some(Found { text, places })
    }
    fn is_found(&self, text: &str, from: usize) -> bool {
        let mut is_found = false;
        self.table.go::<false>(text, from, |_, _| {
            is_found = true;
            false
        });
        is_found
    }
}
/// The kinds of letters something that is found may begin with; none if it may be nothing.
fn begins(table: &Table) -> Vec<bool> {
    let kinds = &table.kinds;
    let mut begins = vec![false; kinds.many];
    let (mut left, mut seen) = (vec![0], vec![false; table.steps.len()]);
    while let Some(step) = left.pop() {
        if std::mem::replace(&mut seen[step], true) {
            continue;
        }
        match table.steps[step] {
            Step::Done => return Vec::new(),
            Step::One(set) => {
                let all = begins.iter_mut().enumerate();
                all.for_each(|(kind, begins)| *begins |= kinds.is_in(kind, set));
            }
            Step::Either(one, two) => left.extend([one, two]),
            Step::Go(to) => left.push(to),
            Step::Keep(_) | Step::First | Step::Last | Step::Edge => left.push(step + 1),
        }
    }
    begins
}

/// Up to 64 patterns that are looked for in one go: it takes no longer than to look for one.
#[derive(Debug)]
pub struct Patterns(Table);
impl Patterns {
    pub fn new(patterns: &[&str]) -> Self {
        Self::with_room(patterns, 2048)
    }
    fn with_room(patterns: &[&str], states: usize) -> Self {
        let (mut steps, mut sets) = (Vec::new(), Vec::new());
        for pattern in patterns {
            let read = Reader::read(pattern);
            let by = steps.len();
            let numbers: Vec<usize> = (read.sets.into_iter())
                .map(|set| {
                    let number = sets.iter().position(|one| *one == set);
                    number.unwrap_or_else(|| {
                        sets.push(set);
                        sets.len() - 1
                    })
                })
                .collect();
            steps.extend(read.steps.into_iter().map(|step| match step {
                Step::One(set) => Step::One(numbers[set]),
                Step::Either(one, two) => Step::Either(one + by, two + by),
                Step::Go(to) => Step::Go(to + by),
                step => step,
            }));
        }
        Self(Table::new(steps, &sets, states))
    }
    /// Those that are found in a text, a bit for each, the first one's the lowest.
    pub fn which(&self, text: &str) -> u64 {
        let mut which = 0;
        self.0.go::<false>(text, 0, |found, _| {
            which |= found;
            true
        });
        which
    }
}

impl<'t> Found<'t> {
    /// Where a group stands; the whole is number 0.
    pub fn range(&self, group: usize) -> Option<Range<usize>> {
        let (from, to) = (
            *self.places.get(2 * group)?,
            *self.places.get(2 * group + 1)?,
        );
        (from != usize::MAX && to != usize::MAX).then_some(from..to)
    }
    pub fn get(&self, group: usize) -> Option<&'t str> {
        self.range(group).map(|range| &self.text[range])
    }
    /// The text in front of what was found.
    pub fn before(&self) -> &'t str {
        &self.text[..self.range(0).unwrap_or_default().start]
    }
}
/// What a group holds: nothing where it was not needed.
impl std::ops::Index<usize> for Found<'_> {
    type Output = str;
    fn index(&self, group: usize) -> &str {
        self.get(group).unwrap_or_default()
    }
}

/// What is put in the place of something that was found.
pub trait With {
    fn put(&self, found: &Found<'_>, out: &mut String);
}
/// A text, in which `$1` is the first group.
impl With for &str {
    fn put(&self, found: &Found<'_>, out: &mut String) {
        let mut parts = self.split('$');
        out.push_str(parts.next().unwrap_or_default());
        for part in parts {
            let digit = part.chars().next().and_then(|c| c.to_digit(10));
            match digit {
                Some(group) => {
                    out.push_str(found.get(group as usize).unwrap_or_default());
                    out.push_str(&part[1..]);
                }
                None => {
                    out.push('$');
                    out.push_str(part);
                }
            }
        }
    }
}
impl<F: Fn(&Found<'_>) -> String> With for F {
    fn put(&self, found: &Found<'_>, out: &mut String) {
        out.push_str(&self(found));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate::crc_from;

    /// Every pattern Veylo has, and some more.
    const PATTERNS: [&str; 45] = [
        r"&(?:#([xX][0-9a-fA-F]{1,8}|[0-9]{1,10})|(nbsp|quot|apos|lt|gt|amp));",
        r"(?i)\bweb[ ._-]?dl\b",
        r"(?i)\bblu[ ._-]?ray\b",
        r"^\s*(\d{1,2}):(\d{2})(?::(\d{2}))?\s*$",
        r"(\d+(?:[.,]\d+)?)\s*([a-z]*)",
        r"(?i)(?:https?|stremio|veylo|wss?|ftp)://[^\s\x22<>]+",
        r"(?i)\bmagnet:\?[^\s\x22'<>]+",
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b",
        r"\bVEYLO-[A-Za-z0-9_-]{16,}\b",
        r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b",
        r"/(?:home|Users)/[^/\s\x22'<>]+",
        r"(?i)[A-Z]:[/\\]{1,2}Users[/\\]{1,2}[^/\\\s\x22'<>]+",
        r"(?i)\b(real-?debrid|all-?debrid|premiumize|torbox|put\.?io)(?:[=|:]|%3D|%7C)+[^\s|&/\x22'<>]+",
        r"(byte index \d+[^`]*|when slicing )`[^`]*(?:`(?:\[\.\.\.\])?|$)",
        r"(?i)[\x22']?\b(set-cookie|cookie)[\x22']?\s*[:=]\s*[\x22']?[^\r\n\x22']+",
        r"(?i)\(\s*[\x22'](authorization|cookie|x-api-key|api[_-]?key|token)[\x22']\s*,\s*(?:[\x22'][^\x22']*[\x22']|[A-Za-z_]+)",
        r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}",
        r"(?i)[\x22']?(x[_-]api[_-]key|api[_-]?key|token|secret|refresh[_-]?token|refresh|sig|apikey)[\x22']?\s*[:=]\s*[\x22']?[^\s&,\x22'\}]+",
        r"\b[0-9a-fA-F]{32,}\b",
        r"[A-Za-z0-9+/_-]{40,}={0,2}",
        r#"(?i)\b[a-z][a-z0-9+.\-]*://[^\s"'<>()\[\]{}]+"#,
        r"\?[^\s?#]*=[^\s#]*",
        r"\b[A-Za-z0-9_\-]{32,}(\.[A-Za-z0-9_\-]{8,}){0,2}\b",
        r"a*",
        r"(a|ab)(c|bcd)(d*)",
        r"(a+)(b+)?",
        r"x{0}y|",
        r"[^a]b",
        r"[\]a-c-]+",
        r".b.",
        r"^a|b$",
        r"(?i)é?K",
        r"\S+\s\W",
        r"\D{2}",
        r"(a|b)*c",
        r"((a)|b)+",
        r"a{2,3}a",
        r"(?:ab?){2}",
        r"[à-ü]+",
        r"[^\d]é",
        "^",
        r"^$|\ba",
        "$",
        r"\b",
        r"(?:^|a)\b(?:b|$)",
    ];
    /// Texts made of the pieces all this is about.
    fn texts() -> impl Iterator<Item = String> {
        let pieces = [
            "a",
            "b",
            "c",
            "d",
            "ab",
            "é",
            "ü",
            " ",
            "\n",
            "x",
            "y",
            "0",
            "12",
            ":",
            "34",
            ".",
            ",",
            "web",
            "WEB-DL",
            "dl",
            "-",
            "_",
            "blu ray",
            "https://a.b/c?d=e",
            "token",
            "=",
            "\"",
            "'",
            "abcdefgh",
            "Bearer ",
            "eyJabcdefgh.abcdefgh.abcdefgh",
            "VEYLO-0123456789abcdef",
            "me@home.example",
            "/home/me/x",
            "C:\\Users\\me",
            "realdebrid=",
            "|",
            "&amp;",
            "&#x41;",
            "&#65;",
            "when slicing `x`[...]",
            "Cookie: a=b; c=d",
            "(\"token\", \"x\")",
            "0123456789abcdef0123456789abcdef",
            "k",
            "K",
            "日本",
            "`",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz012",
            "==",
            "?",
            "#",
            "]",
            "\u{a0}",
            "\u{2003}",
        ];
        let mut dice = 7u64;
        let mut below = move |most: usize| {
            dice = dice
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            (dice >> 33) as usize % most
        };
        std::iter::repeat_with(move || {
            let many = below(9);
            (0..many).map(|_| pieces[below(pieces.len())]).collect()
        })
    }
    /// For each pattern a sum over what was found and what came of it when both were compared with the library that
    /// was here before.
    const PROOFS: [u32; 45] = [
        0xf6f0_5906,
        0x60dd_0029,
        0xe595_c8e4,
        0xb95a_2bd8,
        0xae79_a17c,
        0x57a8_074b,
        0x1789_aa0b,
        0x87aa_1668,
        0x5c0d_2ef6,
        0xf987_0c32,
        0xca4a_3b4b,
        0xa36a_0e9c,
        0xae13_61b9,
        0x107c_72d0,
        0x94b6_ec5a,
        0xb4bb_51eb,
        0x8f5c_ce7e,
        0x79c3_c29b,
        0x9277_fd9b,
        0xb3e2_1c24,
        0xf272_98f3,
        0x37c5_ba6b,
        0x8f46_ae38,
        0xcd2a_1692,
        0x6ee6_786a,
        0x9f17_ab0c,
        0x2ab7_3274,
        0x1aa5_7197,
        0xd7e4_02b2,
        0xcd5c_cdc5,
        0x2cff_882b,
        0x1741_0ecf,
        0xd671_6466,
        0x45eb_e798,
        0xcf73_09c6,
        0x3c13_c51f,
        0x3799_6664,
        0xf40f_94c7,
        0xf2cf_df56,
        0xecaa_305f,
        0x66b9_785d,
        0xe8cf_b16a,
        0x1347_beac,
        0x9c71_0ce6,
        0x8e78_30c4,
    ];
    #[test]
    fn what_is_found_is_what_was_always_found() {
        let mut texts = texts();
        for (pattern, proof) in PATTERNS.into_iter().zip(PROOFS) {
            let one = Pattern::new(pattern);
            let mut sum = 0;
            for text in texts.by_ref().take(1500) {
                let groups = |found: Found| (0..one.places / 2).map(|i| found.range(i)).collect();
                let found: Vec<Vec<Option<Range<usize>>>> =
                    one.find_all(&text).map(groups).collect();
                assert_eq!(one.is_match(&text), !found.is_empty());
                sum = crc_from(sum, format!("{found:?}").as_bytes());
                sum = crc_from(sum, one.replace_all(&text, "<$1>").as_bytes());
            }
            assert_eq!(sum, proof, "{pattern}");
        }
    }
    #[test]
    fn many_are_found_in_one_go() {
        let single = PATTERNS.map(Pattern::new);
        let all = Patterns::new(&PATTERNS);
        // (Most of what it meets there is no room for.)
        let narrow = Patterns::with_room(&PATTERNS, 40);
        let mut found = 0;
        for text in texts().take(4000) {
            let which = all.which(&text);
            for (i, one) in single.iter().enumerate() {
                let is_found = which >> i & 1 == 1;
                assert_eq!(is_found, one.is_match(&text), "{} in {text:?}", PATTERNS[i]);
                found += usize::from(is_found);
            }
            assert_eq!(narrow.which(&text), which, "{text:?}");
        }
        assert!(found > 40_000, "{found}");
    }
    #[test]
    fn something_else_is_put_in_its_place() {
        let pattern = Pattern::new(r"(\w+)@(\w+)");
        assert_eq!(
            pattern.replace_all("a@b, c@d.", "$2 at $1$"),
            "b at a$, d at c$."
        );
        assert!(matches!(
            pattern.replace_all("nothing", "x"),
            Cow::Borrowed(_)
        ));
        let long = |found: &Found<'_>| found[0].len().to_string();
        assert_eq!(pattern.replace_all("a@b and ab@cd", long), "3 and 5");
        let found = Pattern::new("(a)|(b)").find("xb").unwrap();
        assert_eq!(
            (found.get(1), found.get(2), found.range(0)),
            (None, Some("b"), Some(1..2))
        );
    }
    /// What makes others go back and forth without end takes no longer here than anything else.
    #[test]
    fn no_text_makes_it_slow() {
        let began = std::time::Instant::now();
        let text = "a".repeat(20_000);
        assert!(!Pattern::new(r"^(a|a)*b").is_match(&text));
        assert!(!Pattern::new(r"(?:a*a*)*\n").is_match(&text));
        assert!(began.elapsed().as_secs() < 20);
    }
}
