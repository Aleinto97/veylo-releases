//! Which old page a text in Latin letters was written for. Its bytes do not say, and most of them are letters in
//! every page: `è` in one is `č` in another. But a language has its own pairs of letters, and read with the wrong
//! page they are pairs nobody writes.

use super::charset::Charset;

/// How many pairs of letters cost what in each language (`examples/tongues.rs` counts them). For each: its two
/// letters, a bit for each of [`PAGES`] it was written in, how many letters it has beside the plain ones, these, and
/// what each letter costs behind each other one: the edge of a word is the first, a letter it does not have the last.
static TONGUES: &[u8] = include_bytes!("tongues.bin");
/// The pages of `TONGUES`, and what it costs to take one that is not the usual.
pub const PAGES: [(Charset, u32); 8] = [
    (Charset::Windows1252, 0),
    (Charset::Windows1250, 2),
    (Charset::Iso2, 2),
    (Charset::Windows1254, 2),
    (Charset::Windows1257, 2),
    (Charset::Iso13, 2),
    (Charset::Iso4, 4),
    (Charset::Windows1258, 4),
];
/// The costs in the table are so many times what is meant.
const FINE: u32 = 16;

/// What a byte of a page is: a letter by its number in a language, the edge of a word, or one of the others.
const EDGE: u8 = 0;
/// Quotes and the like, which stand beside words.
const USUAL: u8 = 253;
const ODD: u8 = 254;
const NOTHING: u8 = 255;

struct Tongue {
    pages: u8,
    letters: &'static [u8],
    costs: &'static [u8],
    wide: usize,
}
fn tongues() -> impl Iterator<Item = Tongue> {
    let mut left = TONGUES;
    std::iter::from_fn(move || {
        let (head, rest) = left.split_first_chunk::<4>()?;
        let many = usize::from(head[3]);
        let wide = 1 + 26 + many + 1;
        let (letters, rest) = rest.split_at_checked(2 * many)?;
        let (costs, rest) = rest.split_at_checked(wide * wide)?;
        left = rest;
        Some(Tongue {
            pages: head[2],
            letters,
            costs,
            wide,
        })
    })
}
impl Tongue {
    /// What each byte is in a page.
    fn classes(&self, page: &[char; 128]) -> [u8; 256] {
        let mut classes = [EDGE; 256];
        for b in b'a'..=b'z' {
            classes[usize::from(b)] = b - b'a' + 1;
        }
        for (class, c) in classes[128..].iter_mut().zip(page) {
            let letter = || {
                let many = self.letters.len() / 2;
                let is_it = |i: &usize| u32::from(super::two(self.letters, *i)) == *c as u32;
                (27 + (0..many).find(is_it).unwrap_or(many)) as u8
            };
            *class = match c {
                '\u{fffd}' | '\u{80}'..='\u{9f}' => NOTHING,
                '‘' | '’' | '‚' | '“' | '”' | '„' | '‹' | '›' | '«' | '»' | '´' => {
                    USUAL
                }
                '–' | '—' | '…' | '\u{a0}' | '¿' | '¡' | '°' | 'º' | 'ª' | '€' => {
                    USUAL
                }
                'ƒ' | 'ˆ' => ODD,
                c if c.is_ascii_lowercase() => *c as u8 - b'a' + 1,
                c if c.is_alphabetic() || super::is_mark(*c) => letter(),
                _ => ODD,
            };
        }
        classes
    }
    /// What the pairs of some words cost.
    fn cost(&self, classes: &[u8; 256], pairs: &[(u16, u32)]) -> u64 {
        let costs = pairs.iter().map(|(pair, many)| {
            let [first, second] = pair.to_be_bytes().map(|b| classes[usize::from(b)]);
            let (is_sign, was_sign) = (second >= USUAL, first >= USUAL);
            let at = |class: u8, is_sign| if is_sign { 0 } else { usize::from(class) };
            let mut cost = match second {
                USUAL => 4 * FINE,
                ODD => 9 * FINE,
                NOTHING => 14 * FINE,
                _ => self.costs[at(first, was_sign) * self.wide + usize::from(second)].into(),
            };
            // (Beside a letter, and most of all between two, there is hardly ever a sign.)
            if is_sign && first != EDGE && !was_sign {
                cost += 2 * FINE;
            }
            if was_sign && second != EDGE && !is_sign {
                cost += 3 * FINE;
            }
            u64::from(cost) * u64::from(*many)
        });
        costs.sum()
    }
}

/// The page some bytes were most likely written for; the usual one where nothing tells.
pub fn page_of(bytes: &[u8]) -> Charset {
    // How often each pair of bytes comes, in the words that are the same in every page, and in the others.
    let mut pairs = [vec![0u32; 1 << 16], vec![0u32; 1 << 16]];
    let is_letter = |b: &u8| b.is_ascii_alphabetic() || *b >= 0x80;
    for word in bytes
        .split(|b| !is_letter(b))
        .filter(|word| !word.is_empty())
    {
        let pairs = &mut pairs[usize::from(!word.is_ascii())];
        let mut before = 0;
        for b in word.iter().map(u8::to_ascii_lowercase).chain([0]) {
            pairs[usize::from(u16::from_be_bytes([before, b]))] += 1;
            before = b;
        }
    }
    let [plain, telling] = pairs.map(|pairs| -> Vec<(u16, u32)> {
        let all = pairs
            .into_iter()
            .zip(0..=u16::MAX)
            .map(|(many, pair)| (pair, many));
        all.filter(|(_, many)| *many > 0).collect()
    });
    if telling.is_empty() {
        return Charset::Windows1252;
    }
    let pages = PAGES.map(|(page, _)| {
        let mut letters = ['\u{fffd}'; 128];
        for (b, letter) in (0x80..=0xff).zip(&mut letters) {
            // (Small and large ones are the same.)
            let small = page.decode(&[b]).chars().next().map(char::to_lowercase);
            *letter = small.and_then(|mut small| small.next()).unwrap_or(*letter);
        }
        letters
    });
    let mut costs = Vec::new();
    for tongue in tongues() {
        let usual = tongue.cost(&tongue.classes(&pages[0]), &plain);
        for (i, page) in pages.iter().enumerate() {
            if tongue.pages >> i & 1 == 1 {
                let telling = tongue.cost(&tongue.classes(page), &telling);
                costs.push((usual, telling + u64::from(PAGES[i].1 * FINE), i));
            }
        }
    }
    // What the plain words are written in says much, but no more than so much: a film in English may have the
    // names of somewhere else in it.
    let least = costs.iter().map(|(usual, ..)| *usual).min().unwrap_or(0);
    let most = u64::from(10 * FINE);
    let best = costs
        .iter()
        .min_by_key(|(usual, telling, _)| (usual - least).min(most) + telling);
    best.map_or(Charset::Windows1252, |(.., page)| PAGES[*page].0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_told_by_the_language() {
        for (page, text) in [
            (
                Charset::Windows1250,
                "Příliš žluťoučký kůň úpěl ďábelské ódy",
            ),
            (Charset::Iso2, "Zażółć gęślą jaźń, święty Mikołaju"),
            (Charset::Windows1254, "Günaydın, çok teşekkürler"),
            (Charset::Windows1257, "Šiandien labai gražus oras, ačiū"),
            (Charset::Windows1252, "Perché è così, più o meno? Non lo so"),
            (Charset::Windows1252, "¿Dónde estabas? Mañana será otro día"),
        ] {
            let bytes = page.encode(text).unwrap();
            assert_eq!(page_of(&bytes).decode(&bytes), text);
        }
        assert_eq!(page_of(b"plain letters"), Charset::Windows1252);
        assert_eq!(page_of(b""), Charset::Windows1252);
        assert_eq!(page_of(&[0x81; 9]), Charset::Windows1252);
    }
    /// The names of somewhere else in a film that is in English are read as they are written there.
    #[test]
    fn a_few_names_in_an_english_film_are_read_right() {
        let line = "Where have you been all day? I was waiting for you at the station. ";
        for (page, name) in [
            (Charset::Windows1250, "Antonín Dvořák, Leoš Janáček"),
            (Charset::Windows1254, "Recep Tayyip Erdoğan, Beşiktaş"),
            (
                Charset::Windows1252,
                "Søren Kierkegaard, André, Señor Núñez",
            ),
        ] {
            let text = line.repeat(200) + name;
            let bytes = page.encode(&text).unwrap();
            assert_eq!(page_of(&bytes).decode(&bytes), text);
        }
    }
}
