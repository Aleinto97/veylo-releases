//! What a text is about, in 256 numbers, worked out here in microseconds: Picks compares films by
//! them, and films with a mood somebody typed, in English or Italian.
//!
//! The model is a table. Each word it knows has a row of numbers; a text is the sum of its words,
//! brought to length one, and what is about alike points the same way. For the titles of the index
//! (`apps/veylo/src/atlas.rs`) the table also has the end result, made from all that is known of
//! them and not only from the few sentences the app gets. How it learnt all this: `examples/train`.
//!
//! The file (`apps/veylo/assets/gist.bin`, little endian): `GIST`, the version, how many words,
//! titles and main directions; the words' hashes in order, what each word is worth and its row; the
//! titles' IMDb numbers in order and their rows; then the mean of all titles and the directions
//! they differ along the most. A number of a row is one of eight steps, in three bits.
#![forbid(unsafe_code)]

/// Numbers in a row.
pub const D: usize = 256;
/// Bytes a row takes.
pub const ROW: usize = D * 3 / 8;
pub const MAGIC: &[u8; 4] = b"GIST";
pub const VERSION: u32 = 1;
const HEAD: usize = 24;
/// Words of a text that count: no description is longer.
const MOST: usize = 4000;

pub type Row = [f32; D];

/// The words of a text, lower case and without accents: "Perché" and "perche" are one word.
pub fn words(text: &str) -> Vec<String> {
    let mut all = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            fold(c, &mut word);
        } else if !word.is_empty() {
            all.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        all.push(word);
    }
    all
}
fn fold(c: char, out: &mut String) {
    for c in c.to_lowercase() {
        match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' => out.push('i'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => out.push('o'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => out.push('u'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'š' | 'ś' | 'ş' | 'ș' => out.push('s'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'ł' => out.push('l'),
            'ý' => out.push('y'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            c => out.push(c),
        }
    }
}
/// The number a word goes by in the file.
pub fn hash(word: &str) -> u32 {
    stirred(word.as_bytes())
}
fn stirred(bytes: &[u8]) -> u32 {
    // FNV-1a, then stirred.
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
    (h >> 32) as u32
}
/// How near two rows of length one are: 1 the same, 0 nothing in common.
pub fn near(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
/// Brings a row to length one; `false` when it has none.
pub fn unit(row: &mut [f32]) -> bool {
    let length = near(row, row).sqrt();
    if !length.is_finite() || length < 1e-9 {
        return false;
    }
    row.iter_mut().for_each(|x| *x /= length);
    true
}

/// A row as it differs from `middle`, at length one: what all titles have in common says nothing
/// of any of them.
pub fn apart(row: &Row, middle: &[f32]) -> Row {
    let mut apart = *row;
    apart.iter_mut().zip(middle).for_each(|(x, m)| *x -= m);
    unit(&mut apart);
    apart
}

/// The directions the index's titles differ along the most, from their mean.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Space {
    pub mean: Vec<f32>,
    pub along: Vec<Vec<f32>>,
    /// How far titles spread along each.
    pub spread: Vec<f32>,
}

/// The model, as the file holds it. The default knows nothing.
#[derive(Clone, Copy, Default)]
pub struct Gist<'a> {
    /// The largest worth of a word; `worths` are parts of it.
    top: f32,
    hashes: &'a [u8],
    worths: &'a [u8],
    rows: &'a [u8],
    numbers: &'a [u8],
    titles: &'a [u8],
    space: &'a [u8],
}
impl<'a> Gist<'a> {
    /// `None` when `file` is not such a file, or not whole.
    pub fn open(file: &'a [u8]) -> Option<Self> {
        let head = |i: usize| word(file, i);
        if file.get(..4)? != MAGIC || head(1)? != VERSION {
            return None;
        }
        let count = |i: usize| usize::try_from(head(i)?).ok();
        let (words, titles, along) = (count(2)?, count(3)?, count(4)?);
        let top = f32::from_bits(head(5)?);
        let mut rest = file.get(HEAD..)?;
        let mut take = |each: usize, n: usize| -> Option<&'a [u8]> {
            let (part, after) = rest.split_at_checked(each.checked_mul(n)?)?;
            rest = after;
            Some(part)
        };
        let gist = Self {
            top,
            hashes: take(4, words)?,
            worths: take(2, words)?,
            rows: take(ROW, words)?,
            numbers: take(4, titles)?,
            titles: take(ROW, titles)?,
            space: take(4, along.checked_mul(D + 1)?.checked_add(D)?)?,
        };
        (rest.is_empty() && top.is_finite()).then_some(gist)
    }
    /// How many words and titles it knows.
    pub fn len(&self) -> (usize, usize) {
        (self.hashes.len() / 4, self.numbers.len() / 4)
    }
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }
    /// A number of this very model's own: the rows of another say nothing beside its rows. (No
    /// training ends in the same mean of all titles as another one.)
    pub fn print(&self) -> u32 {
        stirred(self.space)
    }
    fn place(sorted: &[u8], wanted: u32) -> Option<usize> {
        let (mut from, mut to) = (0, sorted.len() / 4);
        while from < to {
            let middle = usize::midpoint(from, to);
            match word(sorted, middle)?.cmp(&wanted) {
                std::cmp::Ordering::Less => from = middle + 1,
                std::cmp::Ordering::Greater => to = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }
    /// The word's place in the table. An unknown form of a known word counts as that one: "rapinate"
    /// as "rapinata".
    fn find(&self, w: &str) -> Option<usize> {
        let known = |w: &str| Self::place(self.hashes, hash(w));
        if let Some(i) = known(w) {
            return Some(i);
        }
        if w.len() < 6 || !w.is_ascii() || w.bytes().any(|b| b.is_ascii_digit()) {
            return None;
        }
        for cut in 0..=2 {
            let begins = &w[..w.len() - cut];
            for end in ["", "a", "e", "i", "o", "s"] {
                let other = format!("{begins}{end}");
                if let Some(i) = known(&other) {
                    return Some(i);
                }
            }
        }
        None
    }
    /// The words of `text` the model knows, each once: its place in the table, and how much of its
    /// row the text holds.
    fn known(&self, text: &str) -> Vec<(usize, f32)> {
        let mut places: Vec<usize> = words(text)
            .iter()
            .take(MOST)
            .filter_map(|w| self.find(w))
            .collect();
        places.sort_unstable();
        let much = |same: &[usize]| {
            let i = same[0];
            let part = &self.worths[i * 2..i * 2 + 2];
            let worth = f32::from(u16::from_le_bytes([part[0], part[1]])) / 65535. * self.top;
            // (Twice the word is not twice the meaning.)
            (i, worth * (same.len() as f32).sqrt())
        };
        places.chunk_by(|a, b| a == b).map(much).collect()
    }
    /// What `text` is about, at length one. `None` when it holds no word the model knows.
    pub fn read(&self, text: &str) -> Option<Row> {
        let mut sum = [0f32; D];
        for (i, much) in self.known(text) {
            add(&mut sum, &self.rows[i * ROW..][..ROW], much);
        }
        unit(&mut sum).then_some(sum)
    }
    /// The same, word by word: `read` is their sum.
    pub fn parts(&self, text: &str) -> Vec<Row> {
        let part = |(i, much): (usize, f32)| {
            let mut row = [0f32; D];
            add(&mut row, &self.rows[i * ROW..][..ROW], much);
            row
        };
        self.known(text).into_iter().map(part).collect()
    }
    /// What a title of the index is about, by its IMDb number.
    pub fn title(&self, imdb: u32) -> Option<Row> {
        self.title_at(Self::place(self.numbers, imdb)?)
    }
    fn title_at(&self, i: usize) -> Option<Row> {
        let mut row = [0f32; D];
        add(&mut row, self.titles.get(i * ROW..)?.get(..ROW)?, 1.);
        unit(&mut row).then_some(row)
    }
    /// Every title of the index by its IMDb number, and how near it is to `row`, seen from
    /// `middle`.
    pub fn nearness<'b>(
        &'b self,
        row: &'b Row,
        middle: &'b [f32],
    ) -> impl Iterator<Item = (u32, f32)> + 'b {
        let one = |i| {
            Some((
                word(self.numbers, i)?,
                near(&apart(&self.title_at(i)?, middle), row),
            ))
        };
        (0..self.len().1).filter_map(one)
    }
    pub fn space(&self) -> Space {
        let all: Vec<f32> = (0..self.space.len() / 4)
            .filter_map(|i| word(self.space, i).map(f32::from_bits))
            .collect();
        // (The directions, each after its spread; the mean stands last.)
        let (along, mean) = all.split_at(all.len().saturating_sub(D));
        Space {
            mean: mean.to_vec(),
            spread: along.chunks_exact(D + 1).map(|a| a[0]).collect(),
            along: along.chunks_exact(D + 1).map(|a| a[1..].to_vec()).collect(),
        }
    }
}
fn word(bytes: &[u8], i: usize) -> Option<u32> {
    let b = bytes.get(i.checked_mul(4)?..)?.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*b))
}
/// Adds `much` of a packed row: the steps stand for -3.5, -2.5, ... 3.5.
fn add(sum: &mut Row, packed: &[u8], much: f32) {
    for (eight, p) in sum.chunks_exact_mut(8).zip(packed.chunks_exact(3)) {
        let mut bits = u32::from_le_bytes([p[0], p[1], p[2], 0]);
        for x in eight {
            *x += much * ((bits & 7) as f32 - 3.5);
            bits >>= 3;
        }
    }
}
/// Packs steps of 0 to 7.
pub fn pack(steps: &[u8; D]) -> [u8; ROW] {
    let mut row = [0u8; ROW];
    for (p, eight) in row.chunks_exact_mut(3).zip(steps.chunks_exact(8)) {
        let mut bits = 0u32;
        for (i, s) in eight.iter().enumerate() {
            bits |= u32::from(*s & 7) << (3 * i);
        }
        p.copy_from_slice(&bits.to_le_bytes()[..3]);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of these words (each a row that is high in its own eighth) and one title.
    fn file(words: &[(&str, u16)]) -> Vec<u8> {
        let mut all: Vec<(u32, u16, [u8; ROW])> = words
            .iter()
            .enumerate()
            .map(|(n, (w, worth))| {
                let mut steps = [3u8; D];
                steps[n * 32..][..32].fill(7);
                (hash(w), *worth, pack(&steps))
            })
            .collect();
        all.sort_unstable_by_key(|w| w.0);
        let mut f = MAGIC.to_vec();
        for n in [VERSION, words.len() as u32, 1, 1, 2f32.to_bits()] {
            f.extend(n.to_le_bytes());
        }
        all.iter().for_each(|w| f.extend(w.0.to_le_bytes()));
        all.iter().for_each(|w| f.extend(w.1.to_le_bytes()));
        all.iter().for_each(|w| f.extend(w.2));
        f.extend(816_692u32.to_le_bytes());
        f.extend(pack(&[7; D]));
        (0..=2 * D).for_each(|n| f.extend((n as f32).to_le_bytes()));
        f
    }

    #[test]
    fn words_are_the_same_however_they_are_written() {
        assert_eq!(
            words("Perché l'ETÀ d’oro?"),
            ["perche", "l", "eta", "d", "oro"]
        );
        assert_eq!(words("Æon—Flux (1995)"), ["aeon", "flux", "1995"]);
        assert!(words(" …  ").is_empty());
    }

    #[test]
    fn a_text_is_the_sum_of_its_words() {
        let f = file(&[("robot", 40_000), ("sea", 40_000), ("the", 400)]);
        let g = Gist::open(&f).unwrap();
        assert_eq!(g.len(), (3, 1));
        let (robot, sea) = (g.read("robot").unwrap(), g.read("Sea").unwrap());
        assert!((near(&robot, &robot) - 1.).abs() < 1e-5);
        assert!(near(&robot, &sea) < 0.1);
        let both = g.read("a robot by the sea").unwrap();
        assert!((near(&both, &robot) - near(&both, &sea)).abs() < 1e-4);
        assert_eq!(both, g.read("The sea. A robot by").unwrap());
        // A word that says little hardly turns it; one that is said twice counts a little more.
        assert!(near(&g.read("the the the robot").unwrap(), &robot) > 0.99);
        let more = g.read("robot robot sea").unwrap();
        assert!(near(&more, &robot) > near(&more, &sea) + 0.1);
        // A form it has not met counts as the one it knows.
        assert_eq!(g.read("robots"), g.read("robot"));
        assert_eq!(g.read("Unknown 12345"), None);
        assert_eq!(g.read(""), None);
    }

    #[test]
    fn a_title_is_found_by_its_number() {
        let f = file(&[("sea", 9)]);
        let g = Gist::open(&f).unwrap();
        assert!((g.title(816_692).unwrap()[0] - 1. / (D as f32).sqrt()).abs() < 1e-6);
        assert_eq!(g.title(816_691), None);
        let along: Row = [1. / (D as f32).sqrt(); D];
        let near = |middle: &[f32]| g.nearness(&along, middle).collect::<Vec<_>>();
        let all = near(&[0.; D]);
        assert!(all.len() == 1 && all[0].0 == 816_692 && (all[0].1 - 1.).abs() < 1e-5);
        // From beyond it, it lies the other way.
        assert!((near(&[1.; D])[0].1 + 1.).abs() < 1e-5);
        let space = g.space();
        assert_eq!((space.spread[0], space.along[0][0]), (0., 1.));
        assert_eq!((space.along[0].len(), space.mean.len()), (D, D));
        assert_eq!(space.mean[D - 1], 2. * D as f32);
    }

    #[test]
    fn a_damaged_file_is_none() {
        let f = file(&[("robot", 1), ("sea", 2)]);
        for n in 0..f.len() {
            assert!(Gist::open(&f[..n]).is_none(), "{n} bytes of it");
        }
        for at in 0..HEAD {
            let mut f = f.clone();
            f[at] ^= 0xff;
            if let Some(g) = Gist::open(&f) {
                // (Only the worth of the words can be another without anybody noticing.)
                assert!(at >= 20);
                let _ = (g.read("robot sea"), g.title(1), g.space());
            }
        }
        let long = [f, vec![0]].concat();
        assert!(Gist::open(&long).is_none());
        // Nothing is what one that is not there knows.
        let none = Gist::default();
        assert_eq!((none.read("robot"), none.title(1)), (None, None));
        assert_eq!(none.space(), Space::default());
    }

    #[test]
    fn another_model_has_another_number() {
        let f = file(&[("robot", 1)]);
        let mut other = f.clone();
        *other.last_mut().unwrap() ^= 1;
        let print = |f: &[u8]| Gist::open(f).unwrap().print();
        assert_eq!(print(&f), print(&f.clone()));
        assert_ne!(print(&f), print(&other));
    }

    #[test]
    fn eight_numbers_fit_in_three_bytes() {
        let mut steps = [0u8; D];
        (0..D).for_each(|i| steps[i] = (i * 5 % 8) as u8);
        let mut row = [0f32; D];
        add(&mut row, &pack(&steps), 2.);
        for (x, s) in row.iter().zip(steps) {
            assert_eq!(*x, 2. * (f32::from(s) - 3.5));
        }
    }
}
