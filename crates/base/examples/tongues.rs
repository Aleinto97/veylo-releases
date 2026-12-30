//! Counts the pairs of letters of each language for `src/letters/tongue.rs`:
//!
//!   cargo run --release -p veylo-base --example tongues -- <folder> <UnicodeData.txt>
//!
//! The folder holds a text in each language, `cs.txt` and so on, a hundred kilobytes or more: the beginnings of
//! articles of its Wikipedia, as `tools/letters/fetch.py` gets them. Only how often letters stand side by side
//! comes from them.
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use veylo_base::letters::charset::Charset::{self, *};
use veylo_base::letters::tongue::PAGES;

const WESTERN: &[Charset] = &[Windows1252];
const CENTRAL: &[Charset] = &[Windows1250, Iso2];
const TURKISH: &[Charset] = &[Windows1254];
const BALTIC: &[Charset] = &[Windows1257, Iso13, Iso4];
const VIETNAMESE: &[Charset] = &[Windows1258];
const LANGUAGES: [(&str, &[Charset]); 33] = [
    ("en", WESTERN),
    ("fr", WESTERN),
    ("de", WESTERN),
    ("es", WESTERN),
    ("pt", WESTERN),
    ("it", WESTERN),
    ("nl", WESTERN),
    ("da", WESTERN),
    ("no", WESTERN),
    ("sv", WESTERN),
    ("fi", WESTERN),
    ("is", WESTERN),
    ("ca", WESTERN),
    ("eu", WESTERN),
    ("gl", WESTERN),
    ("ga", WESTERN),
    ("id", WESTERN),
    ("sq", WESTERN),
    ("cy", WESTERN),
    ("cs", CENTRAL),
    ("sk", CENTRAL),
    ("hu", CENTRAL),
    ("pl", CENTRAL),
    ("hr", CENTRAL),
    ("bs", CENTRAL),
    ("sl", CENTRAL),
    ("ro", CENTRAL),
    ("tr", TURKISH),
    ("az", TURKISH),
    ("lt", BALTIC),
    ("lv", BALTIC),
    ("et", BALTIC),
    ("vi", VIETNAMESE),
];

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [folder, unicode] = &words[..] else {
        panic!("a folder with texts, and UnicodeData.txt");
    };
    let apart = apart(&std::fs::read_to_string(unicode).unwrap());
    let mut out = Vec::new();
    for (name, pages) in LANGUAGES {
        let path = Path::new(folder).join(format!("{name}.txt"));
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if text.is_empty() {
            println!("{name}: no text");
            continue;
        }
        let is_there: HashMap<char, bool> = (0x80..=0xff)
            .flat_map(|b| pages[0].decode(&[b]).chars().collect::<Vec<_>>())
            .map(|c| (c, true))
            .collect();
        let has = |c: char| c.is_ascii() || is_there.contains_key(&c);
        let mut words: Vec<Vec<char>> = Vec::new();
        // (`1º` is no word; and a large `i` with a dot is a small one with one.)
        let is_letter = |c: char| c.is_alphabetic() && !matches!(c, 'ª' | 'º');
        for word in text.split(|c| !is_letter(c)).filter(|w| !w.is_empty()) {
            let small = word.to_lowercase().replace('\u{307}', "");
            let letters = small.chars().map(|c| as_written(c, &apart, has));
            // (A word with a letter its pages do not have is one of somewhere else.)
            words.extend(letters.collect::<Option<Vec<_>>>().map(|all| all.concat()));
        }
        let mut many: BTreeMap<char, u32> = BTreeMap::new();
        words
            .iter()
            .flatten()
            .for_each(|c| *many.entry(*c).or_default() += 1);
        let sum: u32 = many.values().sum();
        let own: Vec<char> = many
            .into_iter()
            .filter(|(c, many)| !c.is_ascii() && many * 10_000 > sum)
            .map(|(c, _)| c)
            .collect();
        let wide = 1 + 26 + own.len() + 1;
        let class = |c: &char| match c {
            'a'..='z' => *c as usize - 'a' as usize + 1,
            c => 27 + own.iter().position(|own| own == c).unwrap_or(own.len()),
        };
        let mut pairs = vec![0f64; wide * wide];
        let mut single = vec![0f64; wide];
        for word in &words {
            let mut before = 0;
            for this in word.iter().map(class).chain([0]) {
                pairs[before * wide + this] += 1.;
                single[this] += 1.;
                before = this;
            }
        }
        out.extend(name.bytes());
        out.push(
            (0..8)
                .filter(|i| pages.contains(&PAGES[*i].0))
                .map(|i| 1 << i)
                .sum(),
        );
        out.push(own.len() as u8);
        own.iter()
            .for_each(|c| out.extend((*c as u16).to_le_bytes()));
        let total: f64 = single.iter().sum();
        for row in pairs.chunks(wide) {
            let sum: f64 = row.iter().sum();
            for (this, pairs) in row.iter().enumerate() {
                // How often it comes at all counts as much as eight pairs.
                let alone = (single[this] + 0.3) / (total + 0.3 * wide as f64);
                let share = (pairs + 8. * alone) / (sum + 8.);
                // A pair of its own letters that never came is still likelier than a letter it does not have.
                let cost = (-share.ln() * 16.).min(180.);
                out.push(if this == wide - 1 {
                    240
                } else {
                    cost.round() as u8
                });
            }
        }
        println!(
            "{name}: {} words, {}",
            words.len(),
            own.iter().collect::<String>()
        );
    }
    let to = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/letters/tongues.bin");
    std::fs::write(to, &out).unwrap();
    println!("tongues.bin: {} bytes", out.len());
}
/// Letters with a mark, each as the letter before it and the mark.
fn apart(unicode: &str) -> HashMap<char, (char, char)> {
    let number = |text: &str| u32::from_str_radix(text, 16).ok().and_then(char::from_u32);
    let lines = unicode.lines().filter_map(|line| {
        let fields: Vec<&str> = line.split(';').collect();
        let (first, second) = fields[5].split_once(' ')?;
        Some((number(fields[0])?, (number(first)?, number(second)?)))
    });
    lines.collect()
}
/// A letter as it was written where a page has no sign for it: the Romanians' with the mark they had then, the
/// Vietnamese with its tone behind it.
fn as_written(
    c: char,
    apart: &HashMap<char, (char, char)>,
    has: impl Fn(char) -> bool,
) -> Option<Vec<char>> {
    let c = match c {
        'ș' => 'ş',
        'ț' => 'ţ',
        c => c,
    };
    if has(c) {
        return Some(vec![c]);
    }
    let (first, mark) = *apart.get(&c)?;
    if has(first) && has(mark) {
        return Some(vec![first, mark]);
    }
    // (`ậ` is `ạ` with a roof; it was written as `â` with a dot.)
    let (letter, tone) = *apart.get(&first)?;
    let with_roof = apart.iter().find(|(_, parts)| **parts == (letter, mark));
    let (whole, _) = with_roof.filter(|(whole, _)| has(**whole) && has(tone))?;
    Some(vec![*whole, tone])
}
