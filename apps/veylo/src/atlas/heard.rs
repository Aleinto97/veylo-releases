//! Words as they sound, and with a slip in them: what is read when nothing is called what was typed.
//!
//! A word is compared by its sound ("sofia loren", "cristofer nolan") and with a slip or two in it
//! ("harry poter"); little words may be too many ("scemo e più scemo"), two words may be one ("leo
//! di caprio"), and in the end one may be wrong altogether ("squid geim").
use super::find::*;
use super::*;

/// A word written the way it sounds, as simply as it can be: "sophia" is "sofia", "christopher"
/// "kristofer", "eastwood" "istvud", and "gionni" and "johnny" are both "joni". Both what is typed
/// and the names are written so, only to be compared.
pub(super) fn sound(word: &str) -> String {
    // "Ocean's Eleven" is said as "ocean 11" is.
    spoken(if word.len() > 2 { figure(word) } else { word })
}
/// The same with a number in words left in words.
fn spoken(word: &str) -> String {
    let w: Vec<char> = word.chars().collect();
    let at = |i: usize| w.get(i).copied().unwrap_or(' ');
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < w.len() {
        let mut one = [0; 4];
        let (said, used): (&str, usize) = match (w[i], at(i + 1), at(i + 2)) {
            ('s', 'c', 'h') => ("s", 3),
            ('s', 'h', _) => ("s", 2),
            ('t', 'c', 'h') => ("k", 3),
            ('c', 'h' | 'k' | 'q', _) => ("k", 2),
            ('c' | 'q', ..) => ("k", 1),
            ('p', 'h', _) => ("f", 2),
            ('t', 'h', _) => ("t", 2),
            ('g', 'h', _) => ("g", 2),
            ('d', 'j', _) | ('g', 'i', 'a' | 'o' | 'u') => ("j", 2),
            ('g', 'g', 'e' | 'i' | 'y') => ("j", 2),
            ('g', 'e' | 'i' | 'y', _) => ("j", 1),
            ('e', 'a', 'u') => ("o", 3),
            ('a', 'u' | 'w', _) => ("o", 2),
            ('e', 'e' | 'a', _) | ('i', 'e', _) => ("i", 2),
            ('o', 'o' | 'u', _) => ("u", 2),
            ('w', ..) => ("v", 1),
            ('y', ..) => ("i", 1),
            ('z', ..) => ("s", 1),
            ('x', ..) => ("ks", 1),
            ('h', ..) => ("", 1),
            (c, ..) => (c.encode_utf8(&mut one), 1),
        };
        for c in said.chars() {
            if !out.ends_with(c) {
                out.push(c);
            }
        }
        i += used;
    }
    out
}
/// Which letters there are, a bit for each; the ones outside a to z share the last.
pub(super) fn letters(sound: &str) -> u32 {
    sound.chars().fold(0, |bits, c| {
        bits | 1
            << match c {
                'a'..='z' => c as u32 - 'a' as u32,
                _ => 26,
            }
    })
}
/// How the words of the names read as one word typed: nothing, or in hundredths what it costs,
/// with [`PART`] when it is only the beginning of the word.
type Reading = Vec<u8>;
const NOT: u8 = u8::MAX;
const PART: u8 = 0x80;
/// A word typed, as it is looked for by its sound.
pub(super) struct Typed<'a> {
    word: &'a str,
    reading: Reading,
    /// The name may lack it.
    little: bool,
}
impl<'a> Typed<'a> {
    /// `alone`, the only word typed: one that exists is what was meant, or something that sounds
    /// the same ("nemo" is not Franco Nero).
    pub(super) fn new(word: &'a str, alone: bool, words: &Words) -> Self {
        let count = word.chars().count();
        // A number says as much in one figure as in words.
        let figures = word.bytes().all(|c| c.is_ascii_digit());
        let heard = sound(word);
        let (typed, has) = (heard.chars().collect::<Vec<char>>(), letters(&heard));
        let known = || (0..words.letters.len()).any(|i| words.written.get(i) == word);
        // As long as it is written and as it sounds, both.
        let most = match typed.len() + count {
            0..=7 => 0,
            _ if alone && known() => 0,
            8..=14 => 1,
            _ => 2,
        };
        let read = |i: usize| -> u8 {
            let written = words.written.get(i);
            if let Some(rest) = written.strip_prefix(word) {
                return if rest.is_empty() { 0 } else { PART };
            }
            // Two letters are written as they are meant.
            if count < 3 && !figures || (has & !words.letters[i]).count_ones() > most as u32 {
                return NOT;
            }
            let sounds = words.sounds.get(i);
            match sounds.strip_prefix(heard.as_str()) {
                Some("") => return 25,
                // A few letters begin too much.
                Some(_) if typed.len() >= 4 => return 30 | PART,
                _ => {}
            }
            if most == 0 {
                return NOT;
            }
            let other: Vec<char> = sounds.chars().collect();
            let Some((slips, part)) = slips(&typed, &other, most) else {
                return NOT;
            };
            // Hardly anybody gets the first letter wrong, and a slip is more in a short word.
            let first = if typed.first() == other.first() {
                0
            } else {
                25
            };
            let cost = 20 + (160 * slips / typed.len()).min(60) as u8 + first;
            cost | if part { PART } else { 0 }
        };
        let mut reading: Reading = (0..words.letters.len()).map(read).collect();
        // "Se7en" and "sevn" are meant for the number as it is written.
        if count >= 4 && !figures {
            for i in words.numbers.iter().map(|i| *i as usize) {
                let own: Vec<char> = spoken(words.written.get(i)).chars().collect();
                if reading[i] == NOT && slips(&typed, &own, 1) == Some((1, false)) {
                    reading[i] = 20 + (160 / typed.len()).min(60) as u8;
                }
            }
        }
        Self {
            reading,
            little: LITTLE.contains(&word),
            word,
        }
    }
}
/// How near a name is to the words read by their sound, and which of its words each one is.
pub(super) struct Near {
    pub score: f32,
    /// What reading them so took off it.
    pub cost: f32,
    /// They are the whole name, or, of a person's, the whole surname.
    pub whole: bool,
    words: [u8; WORDS],
}
/// The most words typed that are read so; no name anybody looks for by its sound has more.
const WORDS: usize = 10;
/// The words of `line` for the ones typed, `without` one of them.
pub(super) fn near_line(
    line: &[u32],
    typed: &[&Typed],
    without: Option<usize>,
    surname: bool,
) -> Option<Near> {
    let mut near = Near {
        score: 0.,
        cost: 0.,
        whole: false,
        words: [u8::MAX; WORDS],
    };
    let (mut used, mut cost) = (0u32, 0.);
    let (mut first, mut last) = (None, None);
    let (mut running, mut in_order, mut whole) = (true, true, true);
    for (n, t) in typed
        .iter()
        .enumerate()
        .filter(|(n, _)| Some(*n) != without)
    {
        let mut best: Option<(f32, usize, bool)> = None;
        for (i, w) in line.iter().enumerate().take(32) {
            let r = t.reading[*w as usize];
            if r == NOT || used >> i & 1 == 1 {
                continue;
            }
            let back = if last.is_some_and(|l| i < l) { 0.3 } else { 0. };
            let c = f32::from(r & !PART) / 100. + back;
            if best.is_none_or(|b| c < b.0) {
                best = Some((c, i, r & PART == 0));
            }
        }
        let Some((c, i, all)) = best else {
            if t.little {
                cost += 0.1;
                continue;
            }
            return None;
        };
        used |= 1 << i;
        near.words[n] = i as u8;
        cost += c;
        whole &= all;
        if let Some(l) = last {
            running &= i == l + 1;
            in_order &= i > l;
        }
        first = first.or(Some(i));
        last = Some(i);
    }
    let (first, last) = (first?, last?);
    let begins = |i: usize| {
        let article = |w: u32| ARTICLES.contains(&lists().words.written.get(w as usize));
        i == 0 || (i == 1 && article(line[0]))
    };
    let to_the_end = last + 1 == line.len();
    let base = if running && begins(first) {
        match (whole, to_the_end) {
            (true, true) => 2.9,
            (true, false) => 2.,
            _ => 1.8,
        }
    } else if surname && running && to_the_end {
        if whole {
            2.4
        } else {
            1.7
        }
    } else if in_order {
        1.2
    } else {
        1.
    };
    (near.score, near.cost) = (base - cost, cost);
    near.whole = running && whole && to_the_end && (surname || begins(first));
    Some(near)
}
/// What answers the words by their sound, and what the best of it reads them as. None when nobody
/// wants it any more.
pub(super) fn look_near(
    typed: &str,
    wanted: &dyn Fn() -> bool,
) -> Option<(Hits, Option<String>)> {
    let words: Vec<&str> = typed.split(' ').take(WORDS).collect();
    // Reading a word is the slow part: each is read once.
    let read_one = |w| wanted().then(|| Typed::new(w, words.len() == 1, &lists().words));
    let read: Vec<Typed> = words.iter().map(|w| read_one(w)).collect::<Option<_>>()?;
    let all: Vec<&Typed> = read.iter().collect();
    let whole = heard(&all, None);
    if whole.0.best() > 0. {
        // One word is easily like another: it takes more than that to be somebody's.
        let enough = words.len() > 1 || whole.0.best() >= 2.5;
        return Some(if enough { whole } else { Default::default() });
    }
    // A name in two words that is written in one: "leo di caprio".
    let pairs = (1..words.len()).filter_map(|n| {
        if !wanted() {
            return None;
        }
        let joined = [words[n - 1], words[n]].concat();
        let joined = Typed::new(&joined, false, &lists().words);
        let mut all = all.clone();
        all.splice(n - 1..=n, [&joined]);
        Some(heard(&all, None)).filter(|(hits, _)| hits.best() > 0.)
    });
    let best = pairs.max_by(|x, y| x.0.best().total_cmp(&y.0.best()));
    if best.is_some() {
        return best.filter(|_| wanted());
    }
    // One of the words may be nobody's: the others, when few names have them, still say enough
    // ("squid geim").
    let meant: Vec<usize> = (0..words.len())
        .filter(|n| !LITTLE.contains(&words[*n]))
        .collect();
    if meant.len() < 2 {
        return Some(Default::default());
    }
    let best = meant
        .into_iter()
        .filter(|_| wanted())
        .map(|n| heard(&all, Some(n)))
        .filter(|(hits, _)| hits.all <= 25)
        .max_by(|x, y| x.0.best().total_cmp(&y.0.best()))
        .filter(|(hits, _)| hits.best() >= 1.8);
    wanted().then(|| best.unwrap_or_default())
}
/// The names that sound like these words, `without` one of them (then the others have to be
/// written right), and the words as the best of them has them.
fn heard(read: &[&Typed], without: Option<usize>) -> (Hits, Option<String>) {
    let (a, lists) = (atlas(), lists());
    // A word nothing sounds like is nobody's.
    let lost = |t: &Typed| !t.little && t.reading.iter().all(|r| *r == NOT);
    let answers = |(n, t): (usize, &&Typed)| Some(n) == without || !lost(t);
    if read.iter().all(|t| t.little) || !read.iter().enumerate().all(answers) {
        return Default::default();
    }
    let (less, most) = if without.is_some() {
        (0.9, 0.1)
    } else {
        (0., f32::MAX)
    };
    let mut best: Option<(f32, String)> = None;
    let mut entire = false;
    let mut of = |names: &Names, people: bool| {
        let mut hits = vec![];
        for i in 0..names.whose.len() {
            let line = names.words_of(i);
            let near = near_line(line, read, without, people);
            let Some(near) = near.filter(|n| n.cost <= most) else {
                continue;
            };
            let whose = names.whose[i];
            let fame = if people {
                person_fame(whose)
            } else if a.is(Title(whose), HIDDEN) {
                continue;
            } else {
                title_fame(whose)
            };
            let score = near.score - less + fame;
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, said(read, line, &near)));
                entire = near.whole && without.is_none();
            }
            hits.push((score, whose));
        }
        once(hits.into_iter())
    };
    let mut hits = Hits {
        titles: of(&lists.titles, false),
        people: of(&lists.people, true),
        near: 0.,
        all: 0,
        entire: false,
    };
    hits.entire = entire;
    hits.all = hits.titles.len() + hits.people.len();
    let mut hits = hits.sorted();
    // What is much farther than the best is not what was meant.
    let least = (hits.best() - 1.2).max(1.2);
    hits.titles.retain(|h| h.0 >= least);
    hits.people.retain(|h| h.0 >= least);
    (hits, best.map(|b| b.1))
}
/// The words typed with each one the name spells otherwise as the name has it.
fn said(typed: &[&Typed], line: &[u32], near: &Near) -> String {
    let words = &lists().words;
    let mut out: Vec<&str> = vec![];
    for (t, at) in typed.iter().zip(near.words) {
        match line.get(usize::from(at)) {
            Some(w) if t.reading[*w as usize] & !PART != 0 => {
                out.push(words.written.get(*w as usize));
            }
            Some(_) => out.push(t.word),
            None => {}
        }
    }
    out.join(" ")
}
/// `typed` is `word` with one slip in it (two words of six letters or more).
pub(super) fn one_slip(typed: &str, word: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (typed.chars().collect(), word.chars().collect());
    a.len() >= 6 && b.len() >= 6 && slips(&a, &b, 1) == Some((1, false))
}
/// How many letters were missed, added, changed or swapped between `typed` and `word`, or, when
/// that is less, the beginning of `word` (then `true`); `None` for more than `most`.
fn slips(typed: &[char], word: &[char], most: usize) -> Option<(usize, bool)> {
    let (n, m) = (typed.len(), word.len().min(typed.len() + most));
    let mut before: Vec<usize> = vec![];
    let mut last: Vec<usize> = (0..=m).collect();
    for i in 1..=n {
        let mut row = vec![i; m + 1];
        for j in 1..=m {
            let same = usize::from(typed[i - 1] != word[j - 1]);
            row[j] = (last[j] + 1).min(row[j - 1] + 1).min(last[j - 1] + same);
            if i > 1 && j > 1 && typed[i - 1] == word[j - 2] && typed[i - 2] == word[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        if row.iter().min().is_none_or(|least| *least > most) {
            return None;
        }
        before = std::mem::replace(&mut last, row);
    }
    let whole = (m == word.len()).then(|| last[m]);
    let part = last.into_iter().min().filter(|s| *s <= most)?;
    // The whole word, if it is no farther than a beginning of it.
    Some((part, whole != Some(part)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_heard_the_way_they_are_said() {
        for (a, b) in [
            ("sofia", "sophia"),
            ("cristofer", "christopher"),
            ("gionni", "johnny"),
            ("giulia", "julia"),
            ("giurassic", "jurassic"),
            ("istwood", "eastwood"),
            ("friman", "freeman"),
            ("rives", "reeves"),
            ("spilberg", "spielberg"),
            ("kubrik", "kubrick"),
            ("svarzeneger", "schwarzenegger"),
            ("scorzese", "scorsese"),
            ("silvester", "sylvester"),
            ("lorence", "lawrence"),
            ("poter", "potter"),
            ("jon", "john"),
            ("jango", "django"),
            ("11", "eleven"),
        ] {
            assert_eq!(sound(a), sound(b), "{a} {b}");
        }
        assert_ne!(sound("matrix"), sound("matrigna"));
    }

    #[test]
    fn slips_are_counted_against_a_word_or_the_beginning_of_it() {
        let of = |a: &str, b: &str, most| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            slips(&a, &b, most)
        };
        let two_swapped = of("leonrado", "leonardo", 2);
        assert_eq!(two_swapped, Some((1, false)));
        assert_eq!(of("sorentino", "sorrentino", 2), Some((1, false)));
        assert_eq!(of("padrono", "padrino", 1), Some((1, false)), "one changed");
        assert_eq!(of("tarantno", "tarantino", 2), Some((1, false)));
        assert_eq!(
            of("scorses", "scorsese", 1),
            Some((0, true)),
            "typed in part"
        );
        assert_eq!(of("matrix", "inception", 2), None);
    }
}
