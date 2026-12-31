//! What Unicode says of each sign: what it is, how it joins its neighbours, where it stands in a syllable, and which
//! signs are one letter to whoever reads. `examples/signs.rs` makes the table.

use std::ops::Range;

/// Five numbers of four bytes: how many scripts, sorts of signs, pages, signs made of others, and pairs that look
/// at each other. Then all of these: a script is its four letters (small ones: it is read from the right), a sort
/// eight bytes ([`Sign`]), then for each 128 signs which page is theirs, the pages with the sort of each sign, the
/// signs with what they are made of (the uppermost bit: but not the other way round), and the pairs.
static TABLE: &[u8] = include_bytes!("signs.bin");
const PAGE: usize = 128;
const SIGNS: usize = 0x11_0000;

const fn four(at: usize) -> usize {
    u32::from_le_bytes([TABLE[at], TABLE[at + 1], TABLE[at + 2], TABLE[at + 3]]) as usize
}
const fn two(at: usize) -> usize {
    u16::from_le_bytes([TABLE[at], TABLE[at + 1]]) as usize
}
const SCRIPTS: usize = 20;
const SORTS: usize = SCRIPTS + 4 * four(0);
const INDEX: usize = SORTS + 8 * four(4);
const PAGES: usize = INDEX + 2 * SIGNS.div_ceil(PAGE);
const PARTS: usize = PAGES + 2 * PAGE * four(8);
const MIRRORED: usize = PARTS + 12 * four(12);

/// What a sign is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sign {
    kind: u8,
    /// In which order marks on one letter stand (`Canonical_Combining_Class`); a letter has none.
    pub class: u8,
    pub script: Script,
    /// How it joins its neighbours, as `join` names it; 0: nothing is said.
    pub join: u8,
    /// Which part of a syllable it is (`part`), and at which side it stands (`side`).
    pub part: u8,
    pub side: u8,
    pub cluster: Cluster,
    more: u8,
}
/// A script by its place in the table.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Script(pub u8);
impl Script {
    /// Signs nobody has given a meaning, those of all scripts, and marks that belong to whatever they stand on.
    pub const NONE: Self = Self(0);
    pub const ANY: Self = Self(1);
    pub const OF_LETTER: Self = Self(2);

    /// The four letters it is known by, the first one large.
    pub fn name(self) -> [u8; 4] {
        let at = SCRIPTS + 4 * usize::from(self.0);
        let mut name = [TABLE[at], TABLE[at + 1], TABLE[at + 2], TABLE[at + 3]];
        name[0].make_ascii_uppercase();
        name
    }
    pub fn is_from_right(self) -> bool {
        TABLE[SCRIPTS + 4 * usize::from(self.0)].is_ascii_lowercase()
    }
    /// The script of a text: that of its first letter that has one.
    pub fn of(text: impl IntoIterator<Item = char>) -> Self {
        let scripts = text.into_iter().map(|c| sign(c).script);
        scripts
            .into_iter()
            .find(|script| script.0 > 2)
            .unwrap_or(Self::NONE)
    }
}
/// How signs next to each other are one letter to the reader (`Grapheme_Cluster_Break`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Cluster {
    Other,
    Cr,
    Lf,
    Control,
    Extend,
    Joiner,
    Flag,
    Before,
    Beside,
    First,
    Vowel,
    Last,
    FirstVowel,
    Syllable,
}
impl Cluster {
    const ALL: [Self; 14] = [
        Self::Other,
        Self::Cr,
        Self::Lf,
        Self::Control,
        Self::Extend,
        Self::Joiner,
        Self::Flag,
        Self::Before,
        Self::Beside,
        Self::First,
        Self::Vowel,
        Self::Last,
        Self::FirstVowel,
        Self::Syllable,
    ];
}
/// How letters join (`Joining_Type`), of Syriac also two groups that differ.
pub mod join {
    pub const NOT: u8 = 1;
    /// With the one before it alone.
    pub const RIGHT: u8 = 2;
    pub const BOTH: u8 = 3;
    /// It makes others join, and has no shape of its own for it.
    pub const CAUSES: u8 = 4;
    pub const LEFT: u8 = 5;
    /// It is not there for others.
    pub const THROUGH: u8 = 6;
    pub const ALAPH: u8 = 7;
    pub const DALATH: u8 = 8;
}
/// Parts of a syllable (`Indic_Syllabic_Category`), in the order of the table.
pub mod part {
    pub const OTHER: u8 = 0;
    pub const AVAGRAHA: u8 = 1;
    pub const BINDU: u8 = 2;
    pub const JOINING_NUMBER: u8 = 3;
    pub const CANTILLATION: u8 = 4;
    pub const CONSONANT: u8 = 5;
    pub const DEAD: u8 = 6;
    pub const FINAL: u8 = 7;
    pub const HEAD: u8 = 8;
    pub const INITIAL_POSTFIXED: u8 = 9;
    pub const CONSONANT_KILLER: u8 = 10;
    pub const MEDIAL: u8 = 11;
    pub const PLACEHOLDER: u8 = 12;
    pub const PRECEDING_REPHA: u8 = 13;
    pub const PREFIXED: u8 = 14;
    pub const SUBJOINED: u8 = 15;
    pub const SUCCEEDING_REPHA: u8 = 16;
    pub const WITH_STACKER: u8 = 17;
    pub const GEMINATION: u8 = 18;
    pub const STACKER: u8 = 19;
    pub const JOINER: u8 = 20;
    pub const MODIFYING: u8 = 21;
    pub const NON_JOINER: u8 = 22;
    pub const NUKTA: u8 = 23;
    pub const NUMBER: u8 = 24;
    pub const NUMBER_JOINER: u8 = 25;
    pub const PURE_KILLER: u8 = 26;
    pub const REGISTER: u8 = 27;
    pub const REORDERING_KILLER: u8 = 28;
    pub const MODIFIER: u8 = 29;
    pub const TONE_LETTER: u8 = 30;
    pub const TONE: u8 = 31;
    pub const VIRAMA: u8 = 32;
    pub const VISARGA: u8 = 33;
    pub const VOWEL: u8 = 34;
    pub const VOWEL_SIGN: u8 = 35;
    pub const VOWEL_LETTER: u8 = 36;
}
/// Where a sign stands beside its letter (`Indic_Positional_Category`).
pub mod side {
    pub const NONE: u8 = 0;
    pub const RIGHT: u8 = 1;
    pub const LEFT: u8 = 2;
    pub const LEFT_AS_SEEN: u8 = 3;
    pub const LEFT_RIGHT: u8 = 4;
    pub const TOP: u8 = 5;
    pub const BOTTOM: u8 = 6;
    pub const TOP_BOTTOM: u8 = 7;
    pub const TOP_RIGHT: u8 = 8;
    pub const TOP_LEFT: u8 = 9;
    pub const TOP_LEFT_RIGHT: u8 = 10;
    pub const BOTTOM_RIGHT: u8 = 11;
    pub const BOTTOM_LEFT: u8 = 12;
    pub const TOP_BOTTOM_RIGHT: u8 = 13;
    pub const TOP_BOTTOM_LEFT: u8 = 14;
    pub const OVER: u8 = 15;
}

/// What Unicode says of a sign.
pub fn sign(c: char) -> Sign {
    let v = c as usize;
    let page = two(INDEX + 2 * (v / PAGE));
    let sort = two(PAGES + 2 * (page * PAGE + v % PAGE));
    let at = SORTS + 8 * sort;
    let [kind, class, script, join, part, side, cluster, more] = *TABLE[at..]
        .first_chunk()
        .expect("a sort of signs has eight bytes");
    Sign {
        kind,
        class,
        script: Script(script),
        join,
        part,
        side,
        cluster: Cluster::ALL[usize::from(cluster)],
        more,
    }
}
impl Sign {
    pub fn is_letter(self) -> bool {
        (5..=9).contains(&self.kind)
    }
    /// One without a small and a large shape (`Lo`).
    pub fn is_other_letter(self) -> bool {
        self.kind == 7
    }
    /// A mark that stands on, under or beside a letter.
    pub fn is_mark(self) -> bool {
        (10..=12).contains(&self.kind)
    }
    /// One without a width of its own.
    pub fn is_mark_on(self) -> bool {
        self.kind == 12
    }
    pub fn is_digit(self) -> bool {
        self.kind == 13
    }
    pub fn is_space(self) -> bool {
        self.kind == 29
    }
    /// There is nothing to see of it: spaces, ends of lines, and what is told of others.
    pub fn is_blank(self) -> bool {
        matches!(self.kind, 1 | 2 | 27..=29)
    }
    pub fn is_unknown(self) -> bool {
        self.kind == 0
    }
    pub fn is_symbol(self) -> bool {
        (23..=26).contains(&self.kind)
    }
    /// It says how others are shown, and is not shown itself (`Cf`).
    pub fn is_told(self) -> bool {
        self.kind == 2
    }
    pub fn is_picture(self) -> bool {
        self.more & 4 != 0
    }
    /// A picture in colours unless something else is said.
    pub fn is_coloured(self) -> bool {
        self.more & 8 != 0
    }
}
/// Signs that say something and are not to be seen.
pub fn is_unseen(c: char) -> bool {
    matches!(c as u32,
        0xad | 0x34f | 0x61c | 0x17b4..=0x17b5 | 0x180b..=0x180f | 0x200b..=0x200f | 0x202a..=0x202e
        | 0x2060..=0x206f | 0xfe00..=0xfe0f | 0xfeff | 0xfff0..=0xfff8 | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}
/// A sign that chooses how the one before it looks.
pub fn is_chooser(c: char) -> bool {
    matches!(c as u32, 0x180b..=0x180d | 0x180f | 0xfe00..=0xfe0f | 0xe0100..=0xe01ef)
}

fn row(at: usize, wide: usize, many: usize, v: u32) -> Option<usize> {
    let place = |i: usize| at + 4 * wide * i;
    let its = |i: usize| four(place(i)) & 0x7fff_ffff;
    let i = crate::letters::first(many, |i| its(i) >= v as usize)?;
    (its(i) == v as usize).then(|| place(i))
}
fn letter(at: usize) -> Option<char> {
    char::from_u32(four(at) as u32).filter(|c| *c != '\0')
}
/// The two signs that one is made of; the second may be missing. (Of Korean, whose syllables are counted, not
/// listed, nothing is said here.)
pub fn parts(c: char) -> Option<(char, Option<char>)> {
    let at = row(PARTS, 3, four(12), c as u32)?;
    Some((letter(at + 4)?, letter(at + 8)))
}
/// The sign that two others are.
pub fn whole(a: char, b: char) -> Option<char> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static WHOLES: OnceLock<HashMap<[u32; 2], char>> = OnceLock::new();
    let wholes = WHOLES.get_or_init(|| {
        let rows = (0..four(12)).map(|i| PARTS + 12 * i);
        let rows = rows.filter(|at| four(*at) >> 31 == 0);
        let rows =
            rows.filter_map(|at| Some(([four(at + 4) as u32, four(at + 8) as u32], letter(at)?)));
        rows.collect()
    });
    wholes.get(&[a as u32, b as u32]).copied()
}
/// The other one of a pair: what opens a bracket looks to the other side in a line that is read from the right.
pub fn mirrored(c: char) -> Option<char> {
    let at = row(MIRRORED, 2, four(16), c as u32)?;
    letter(at + 4)
}

/// What is one letter to whoever reads, and never broken: a letter with its marks, a flag, a family of pictures
/// (Unicode's extended grapheme clusters, UAX #29).
pub fn clusters(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut signs = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (from, first) = signs.next()?;
        if first.is_ascii()
            && signs
                .peek()
                .is_none_or(|(_, next)| next.is_ascii() && *next != '\n')
        {
            return Some(from..from + 1);
        }
        let mut before = sign(first);
        // How many flags' letters stand here; whether a picture waits for another, or a link for a consonant.
        let mut flags = usize::from(before.cluster == Cluster::Flag);
        let mut is_picture = before.is_picture();
        let mut has_link = before.more & 3 == 3;
        while let Some((_, next)) = signs.peek() {
            use Cluster::*;
            let its = sign(*next);
            let stays = match (before.cluster, its.cluster) {
                (Cr, Lf) => true,
                (Cr | Lf | Control, _) | (_, Cr | Lf | Control) => false,
                (First, First | Vowel | FirstVowel | Syllable) => true,
                (FirstVowel | Vowel, Vowel | Last) | (Syllable | Last, Last) => true,
                (_, Extend | Joiner | Beside) | (Before, _) => true,
                (Joiner, _) if is_picture && its.is_picture() => true,
                (Flag, Flag) => flags % 2 == 1,
                _ => has_link && its.more & 3 == 1,
            };
            if !stays {
                break;
            }
            flags = if its.cluster == Flag { flags + 1 } else { 0 };
            is_picture = its.is_picture() || is_picture && matches!(its.cluster, Extend | Joiner);
            has_link = its.more & 3 == 3 || has_link && its.more & 3 == 2;
            before = its;
            signs.next();
        }
        Some(from..signs.peek().map_or(text.len(), |(at, _)| *at))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_are_what_they_are() {
        let name = |c| sign(c).script.name();
        assert_eq!(
            (name('a'), name('я'), name('ह')),
            (*b"Latn", *b"Cyrl", *b"Deva")
        );
        assert_eq!(
            (name('!'), sign('\u{301}').script),
            (*b"Zyyy", Script::OF_LETTER)
        );
        assert!(sign('م').script.is_from_right() && !sign('क').script.is_from_right());
        assert!(sign('\u{301}').is_mark() && sign('\u{301}').class == 230);
        assert!(sign('5').is_digit() && sign(' ').is_space() && sign('é').is_letter());
        assert_eq!(
            (sign('ب').join, sign('ا').join, sign('ـ').join),
            (join::BOTH, join::RIGHT, join::CAUSES)
        );
        assert_eq!(
            (sign('ि').part, sign('ि').side),
            (part::VOWEL_SIGN, side::LEFT)
        );
        assert!(sign('😀').is_coloured() && sign('❤').is_picture() && !sign('❤').is_coloured());
        assert_eq!(Script::of("  \u{301}!?שלום".chars()).name(), *b"Hebr");
        assert_eq!(Script::of("12.5".chars()), Script::NONE);
    }
    #[test]
    fn signs_are_taken_apart_and_put_together() {
        assert_eq!(parts('é'), Some(('e', Some('\u{301}'))));
        assert_eq!(whole('e', '\u{301}'), Some('é'));
        // The sign for Ångström is only another way to write Å.
        assert_eq!(parts('\u{212b}'), Some(('Å', None)));
        assert_eq!((whole('q', '\u{301}'), parts('q')), (None, None));
        // Two signs that are never written as one.
        assert_eq!(parts('\u{958}'), Some(('\u{915}', Some('\u{93c}'))));
        assert_eq!(whole('\u{915}', '\u{93c}'), None);
        assert_eq!(
            (mirrored('('), mirrored('»'), mirrored('a')),
            (Some(')'), Some('«'), None)
        );
    }
    #[test]
    fn what_is_one_letter_stays_one() {
        let split = |text: &str| {
            let parts: Vec<_> = clusters(text).map(|at| text[at].to_owned()).collect();
            parts.join("|")
        };
        assert_eq!(split("ab c"), "a|b| |c");
        assert_eq!(split("e\u{301}\r\nx"), "e\u{301}|\r\n|x");
        assert_eq!(
            split("👨\u{200d}👩\u{200d}👧!🇮🇹🇫🇷🇩"),
            "👨\u{200d}👩\u{200d}👧|!|🇮🇹|🇫🇷|🇩"
        );
        assert_eq!(split("각하क्षि"), "각|하|क्षि");
        assert_eq!(split("1\u{fe0f}\u{20e3}👍🏽👍"), "1\u{fe0f}\u{20e3}|👍🏽|👍");
        assert_eq!(split(""), "");
    }
}
