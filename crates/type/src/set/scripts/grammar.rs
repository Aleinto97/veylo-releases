//! Syllables, told apart by small grammars: a rule is a row of names of signs, with `( | )` for one of several, `?`
//! for one that may be missing, `*` for any number, `+` for at least one.

use std::collections::HashMap;

use crate::set::row::Row;

#[derive(Clone)]
enum Say {
    Is(u8),
    All(Vec<Say>),
    Any(Vec<Say>),
    May(Box<Say>),
    Many(Box<Say>),
}
/// As many signs as a syllable may have; the rest is another one.
const LONG: usize = 127;

impl Say {
    /// The places that can be reached from some places, each a bit.
    fn after(&self, from: u128, signs: &[u8]) -> u128 {
        match self {
            Self::Is(sign) => {
                let mut left = from;
                let mut to = 0;
                while left != 0 {
                    let at = left.trailing_zeros() as usize;
                    left &= left - 1;
                    if signs.get(at) == Some(sign) {
                        to |= 1 << (at + 1);
                    }
                }
                to
            }
            Self::All(all) => all.iter().fold(from, |from, its| match from {
                0 => 0,
                from => its.after(from, signs),
            }),
            Self::Any(any) => any.iter().fold(0, |to, its| to | its.after(from, signs)),
            Self::May(its) => from | its.after(from, signs),
            Self::Many(its) => {
                let (mut all, mut new) = (from, from);
                while new != 0 {
                    new = its.after(new, signs) & !all;
                    all |= new;
                }
                all
            }
        }
    }
}

/// The kinds of syllables a script has, in the order in which they are tried; the longest one counts.
pub struct Grammar(Vec<Say>);
impl Grammar {
    /// `signs`: the names of the signs by their numbers. `rules` may name those before them; the last `many` are the
    /// kinds of syllables. What none of them fits is one more kind, of one sign.
    pub fn new(signs: &[&str], rules: &[(&str, &str)], many: usize) -> Self {
        let mut texts: HashMap<&str, &str> = HashMap::new();
        for (name, rule) in rules {
            texts.insert(name, rule);
        }
        let read = |(_, rule): &(&str, &str)| {
            Reader {
                signs,
                texts: &texts,
                rest: rule,
            }
            .any()
        };
        Self(rules[rules.len() - many..].iter().map(read).collect())
    }
    /// The kind and the length of the syllable that begins here.
    fn first(&self, signs: &[u8]) -> (u8, usize) {
        let signs = &signs[..signs.len().min(LONG)];
        let mut best = (self.0.len() as u8, 0);
        for (kind, rule) in self.0.iter().enumerate() {
            let long = 127 - (rule.after(1, signs) | 1).leading_zeros() as usize;
            if long > best.1 {
                best = (kind as u8, long);
            }
        }
        (best.0, best.1.max(1))
    }
    /// Gives each sign the number and the kind of its syllable.
    pub fn split(&self, row: &mut Row) {
        let signs: Vec<u8> = row.pieces.iter().map(|piece| piece.part).collect();
        let (mut at, mut number) = (0, 1);
        while at < signs.len() {
            let (kind, long) = self.first(&signs[at..]);
            for piece in &mut row.pieces[at..at + long] {
                piece.syllable = number << 4 | kind;
            }
            at += long;
            number = number % 15 + 1;
        }
    }
}
struct Reader<'a> {
    signs: &'a [&'a str],
    texts: &'a HashMap<&'a str, &'a str>,
    rest: &'a str,
}
impl Reader<'_> {
    fn next_is(&mut self, sign: char) -> bool {
        self.rest = self.rest.trim_start();
        let rest = self.rest.strip_prefix(sign);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }
    fn any(&mut self) -> Say {
        let mut any = vec![self.all()];
        while self.next_is('|') {
            any.push(self.all());
        }
        match any.len() {
            1 => any.remove(0),
            _ => Say::Any(any),
        }
    }
    fn all(&mut self) -> Say {
        let mut all = Vec::new();
        loop {
            let one = if self.next_is('(') {
                let inside = self.any();
                assert!(self.next_is(')'), "what is opened is closed: {}", self.rest);
                inside
            } else {
                let end = self
                    .rest
                    .find(|c: char| !c.is_alphanumeric())
                    .unwrap_or(self.rest.len());
                let (name, rest) = self.rest.split_at(end);
                if name.is_empty() {
                    return Say::All(all);
                }
                self.rest = rest;
                match self.signs.iter().position(|sign| *sign == name) {
                    Some(sign) => Say::Is(sign as u8),
                    None => {
                        let text = self.texts.get(name).unwrap_or_else(|| panic!("no {name}"));
                        Reader {
                            rest: text,
                            ..*self
                        }
                        .any()
                    }
                }
            };
            let one = if self.next_is('?') {
                Say::May(one.into())
            } else if self.next_is('*') {
                Say::Many(one.into())
            } else if self.next_is('+') {
                Say::All(vec![one.clone(), Say::Many(one.into())])
            } else {
                one
            };
            all.push(one);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::set::row::Piece;

    #[test]
    fn the_longest_syllable_counts() {
        let rules = [
            ("tail", "h? v*"),
            ("whole", "(r h)? c tail"),
            ("broken", "(r h)? tail"),
        ];
        let grammar = Grammar::new(&["x", "c", "v", "h", "r"], &rules, 2);
        let split = |signs: &[u8]| {
            let piece = |sign: &u8| Piece {
                part: *sign,
                ..Piece::new('a', 0)
            };
            let mut row = Row {
                pieces: signs.iter().map(piece).collect(),
                ..Row::default()
            };
            grammar.split(&mut row);
            row.pieces
                .iter()
                .map(|piece| (piece.syllable >> 4, piece.syllable & 15))
                .collect::<Vec<_>>()
        };
        // r h c v v | c h | v (nothing to stand on) | x
        assert_eq!(
            split(&[4, 3, 1, 2, 2, 1, 3, 2, 0]),
            [
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (1, 0),
                (2, 0),
                (2, 0),
                (2, 0),
                (3, 2)
            ]
        );
        assert_eq!(split(&[3, 2, 4]), [(1, 1), (1, 1), (2, 2)]);
        // Longer than any syllable.
        let many = split(&[&[1][..], &[2; 200]].concat());
        assert_eq!((many[126], many[127]), ((1, 0), (2, 1)));
    }
}
