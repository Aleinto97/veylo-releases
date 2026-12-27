//! What the names of a release say of it: the title, the season and the episode, whether it is an
//! extra, and for how many episodes its size counts. Add-ons may offer two thousand of them, so
//! each name is taken apart once ([`Text`]) and every question is asked of its words.
use super::*;
use std::collections::BTreeSet;

// ------------------------------------------------------------------ words

/// A name in its words, as titles are compared: no case, accents or apostrophes, "&" is "and".
pub(super) struct Text {
    folded: String,
    words: Vec<Word>,
    /// Without a capital letter: how release groups name their files.
    small: bool,
}
/// Where a word stands: among the folded ones, and in the name as it was written.
#[derive(Clone, Copy)]
struct Word {
    from: u32,
    to: u32,
    raw: (u32, u32),
}

impl Text {
    pub fn new(raw: &str) -> Self {
        let mut folded = String::with_capacity(raw.len() + 8);
        let mut words: Vec<Word> = Vec::with_capacity(raw.len() / 5 + 1);
        // Whether the last word goes on with the next letter.
        let mut joined = false;
        let mut letters = raw.char_indices().peekable();
        while let Some((at, mut c)) = letters.next() {
            let mut end = at + c.len_utf8();
            // "AmÃ©lie": two bytes of one letter, each taken for a letter of its own.
            if c == 'Ã' {
                let half = letters.next_if(|(_, l)| ('\u{80}'..='\u{BF}').contains(l));
                if let Some((next, l)) = half {
                    c = char::from_u32(0xC0 | (l as u32 & 0x3F)).unwrap_or(c);
                    end = next + l.len_utf8();
                }
            }
            let mut from = folded.len();
            if c.is_ascii_alphanumeric() {
                folded.push(c.to_ascii_lowercase());
            } else if matches!(c, '\'' | '`' | '\u{2019}') {
                continue;
            } else if c == '&' {
                folded.push_str(" and");
                (from, joined) = (from + 1, false);
            } else if !c.is_ascii() && (c.is_alphanumeric() || is_combining_mark(c)) {
                let mut one = [0; 4];
                match crate::atlas::spelled(c) {
                    Some(plain) => folded.push_str(plain),
                    None => {
                        for l in c.to_lowercase() {
                            let plain = l.encode_utf8(&mut one).nfd();
                            folded.extend(plain.filter(|p| !is_combining_mark(*p)));
                        }
                    }
                }
                if folded.len() == from {
                    continue;
                }
            } else {
                folded.push(c);
                joined = false;
                continue;
            }
            let (to, end) = (folded.len() as u32, end as u32);
            match words.last_mut().filter(|_| joined) {
                Some(w) => (w.to, w.raw.1) = (to, end),
                None => words.push(Word {
                    from: from as u32,
                    to,
                    raw: (at as u32, end),
                }),
            }
            joined = c != '&';
        }
        Self {
            folded,
            words,
            small: !raw.bytes().any(|b| b.is_ascii_uppercase()),
        }
    }
    fn len(&self) -> usize {
        self.words.len()
    }
    fn get(&self, i: usize) -> Option<&str> {
        let w = self.words.get(i)?;
        self.folded.get(w.from as usize..w.to as usize)
    }
    /// Word `i`, "" past the last.
    fn word(&self, i: usize) -> &str {
        self.get(i).unwrap_or_default()
    }
    fn all(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|i| self.word(i))
    }
    /// Where the text goes on after the word before `i`.
    fn after_word_before(&self, i: usize) -> usize {
        i.checked_sub(1)
            .and_then(|b| self.words.get(b))
            .map_or(0, |w| w.to as usize)
    }
    /// What stands between word `i` and the one before it.
    fn gap(&self, i: usize) -> &str {
        let to = (self.words.get(i)).map_or(self.folded.len(), |w| w.from as usize);
        let from = self.after_word_before(i).min(to);
        self.folded.get(from..to).unwrap_or_default()
    }
    /// Whether these words stand at `at`.
    fn says(&self, at: usize, words: &[String]) -> bool {
        at + words.len() <= self.len()
            && (0..words.len()).all(|k| {
                is_word(self.word(at + k), &words[k])
                    || k > 0 && self.counts_alike(at + k, words, k)
            })
    }
    /// The same number, one in figures and one not: "Creed 2" for "Creed II", "Part Two".
    fn counts_alike(&self, i: usize, words: &[String], k: usize) -> bool {
        let last = k + 1 == words.len();
        let want = numeral(&words[k], &words[k - 1], last);
        want.is_some() && want == numeral(self.word(i), self.word(i - 1), last)
    }
    /// Where these words end that begin at `at`: written as they are, or some of them in one, as
    /// releases do with initials and hyphens ("Chicago.PD", "Spiderman").
    fn end_of(&self, at: usize, words: &[String], whole: &str) -> Option<usize> {
        if self.says(at, words) {
            return Some(at + words.len());
        }
        // (Two letters may be the beginning of anything: "The.OC" says at least that it is a name.)
        let named = || at > 0 && self.word(at - 1) == "the";
        let end = self.name_end(at, whole)?;
        (whole.len() >= 4 || whole.len() > 1 && named()).then_some(end)
    }
    fn says_anywhere(&self, words: &[String]) -> bool {
        (0..self.len()).any(|i| self.says(i, words))
    }
    /// As `says`, but for one letter in a long title: "The Good the Bad and the Ungly".
    fn nearly_says(&self, at: usize, words: &[String]) -> bool {
        let mut slips = 0;
        words.len() >= LONG_ALIAS
            && at + words.len() <= self.len()
            && words.iter().enumerate().all(|(k, want)| {
                let got = self.word(at + k);
                slips += usize::from(!is_word(got, want));
                is_word(got, want) || slips == 1 && is_slip(got, want)
            })
    }
    /// Whether an episode's name (its words in one) stands somewhere, however its apostrophes were
    /// written: "We.re.Back", "Were Back".
    fn has_name(&self, name: &str) -> bool {
        !name.is_empty() && (0..self.len()).any(|i| self.name_end(i, name).is_some())
    }
    /// The word after a name (its words in one) that begins at word `i`.
    fn name_end(&self, i: usize, name: &str) -> Option<usize> {
        let mut rest = name;
        for at in i..self.len() {
            rest = rest.strip_prefix(self.word(at))?;
            if rest.is_empty() {
                return Some(at + 1);
            }
        }
        None
    }
    /// Where a name begins at word `i`: after "[site]" and "www.site - ", without its "the".
    fn start(&self, i: usize) -> usize {
        let mut at = self.after_word_before(i);
        loop {
            let closing = |name: &str| match name.chars().next()? {
                '[' => Some(']'),
                '【' => Some('】'),
                '〔' => Some('〕'),
                _ => None,
            };
            let rest = self.folded.get(at..).unwrap_or_default();
            let name = rest.trim_start_matches(|c: char| {
                !matches!(c, '[' | '【' | '〔') && !c.is_alphanumeric()
            });
            at += rest.len() - name.len();
            let tag = match closing(name) {
                Some(end) => name.find(end).map(|at| at + end.len_utf8()),
                None if name.starts_with("www.") => name.find(' '),
                None => None,
            };
            let Some(tag) = tag else { break };
            at += tag;
        }
        self.without_the((self.words).partition_point(|w| (w.from as usize) < at))
    }
    fn without_the(&self, i: usize) -> usize {
        i + usize::from(self.get(i) == Some("the"))
    }
}
/// One letter more, one less or another one, in a word of four or more.
fn is_slip(got: &str, want: &str) -> bool {
    let (got, want) = (got.as_bytes(), want.as_bytes());
    let long = |w: &[u8]| w.len() > 3 && w.iter().all(u8::is_ascii_alphabetic);
    let same = |(a, b): &(&u8, &u8)| a == b;
    let front = got.iter().zip(want).take_while(same).count();
    let back = (got.iter().rev().zip(want.iter().rev()))
        .take_while(same)
        .count();
    long(got) && long(want) && front + back + 1 >= got.len().max(want.len())
}
/// The same word, or one with numbers for letters ("L4 V1t4 E' B3ll4"), or a number told in digits:
/// "7 Samurai", "Ocean's Eleven".
fn is_word(got: &str, want: &str) -> bool {
    let digits = |w: &str| w.bytes().all(|b| b.is_ascii_digit());
    let counted =
        || digits(got) != digits(want) && count(got).is_some() && count(got) == count(want);

    let letter = |(got, want): (u8, u8)| {
        let reads = match got {
            b'0' => "o",
            b'1' => "il",
            b'3' => "e",
            b'4' => "a",
            b'5' => "s",
            b'7' => "t",
            _ => "",
        };
        got == want || reads.as_bytes().contains(&want)
    };
    // "Vol. 2" is "Volume 2".
    let shortened = || {
        let one = |w: &str| match w {
            "vol" | "volume" => 1,
            "pt" | "part" | "parte" => 2,
            _ => 0,
        };
        one(got) > 0 && one(got) == one(want)
    };
    got == want
        || got.len() == want.len()
            && got.bytes().any(|b| b.is_ascii_alphabetic())
            && got.bytes().zip(want.bytes()).all(letter)
        || counted()
        || shortened()
}
/// The number a word stands for that is not the first of its name: "2", "two", "ii". "I", "V" and
/// "X" are other words as well: numbers after one like "Part", the last two also at the end.
fn numeral(word: &str, before: &str, last: bool) -> Option<i64> {
    let roman = || {
        let at = ROMAN.iter().position(|r| *r == word)?;
        let counts = match word {
            "i" => crate::atlas::PARTS.contains(&before),
            "v" | "x" => last || crate::atlas::PARTS.contains(&before),
            _ => true,
        };
        counts.then_some(at as i64 + 1)
    };
    count(word).or_else(roman)
}

fn number(word: &str, most_digits: usize) -> Option<i64> {
    let digits =
        (1..=most_digits).contains(&word.len()) && word.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| word.parse().ok()).flatten()
}
/// The number a word begins with, and what follows it.
fn leading(word: &str, most_digits: usize) -> Option<(i64, &str)> {
    let end = word.bytes().position(|b| !b.is_ascii_digit());
    let (digits, rest) = word.split_at(end.unwrap_or(word.len()));
    Some((number(digits, most_digits)?, rest))
}
pub(super) fn year_of(word: &str) -> Option<i32> {
    let year = number(word, 4).filter(|_| word.len() == 4)? as i32;
    (1900..2100).contains(&year).then_some(year)
}
/// "1977-2019": the films of a collection.
fn is_span_of_years(name: &Text, i: usize) -> bool {
    let two = [i, i + 1].iter().all(|i| year_of(name.word(*i)).is_some());
    two && dash(name, i + 1).is_some()
}
/// "2020-02-27", "2024.05.12"
fn is_date(name: &Text, i: usize) -> bool {
    let two = |i: usize| number(name.word(i), 2).filter(|_| name.word(i).len() == 2);
    year_of(name.word(i)).is_some()
        && two(i + 1).is_some_and(|month| (1..=12).contains(&month))
        && two(i + 2).is_some_and(|day| (1..=31).contains(&day))
}

/// A word that belongs to releases and to no title.
fn is_release_word(word: &str) -> bool {
    matches!(
        word,
        "season"
            | "stagione"
            | "stagioni"
            | "series"
            | "complete"
            | "4k"
            | "8k"
            | "uhd"
            | "fhd"
            | "hd"
            | "fullhd"
            | "ultrahd"
            | "sdr"
            | "hdr10plus"
            | "dv"
            | "dovi"
            | "bluray"
            | "blu"
            | "bd"
            | "bdrip"
            | "brrip"
            | "bdmux"
            | "bdremux"
            | "hdmux"
            | "uhdrip"
            | "remux"
            | "web"
            | "webdl"
            | "webrip"
            | "webmux"
            | "dl"
            | "dlmux"
            | "hdtv"
            | "hdtvrip"
            | "hdrip"
            | "dvdrip"
            | "imax"
            | "ext"
            | "extended"
            | "unrated"
            | "uncut"
            | "remaster"
            | "remastered"
            | "restored"
            | "theatrical"
            | "directors"
            | "dc"
            | "criterion"
            | "proper"
            | "repack"
            | "internal"
            | "hybrid"
            | "multi"
            | "dual"
            | "dubbed"
            | "subbed"
            | "x264"
            | "x265"
            | "h264"
            | "h265"
            | "hevc"
            | "avc"
            | "av1"
            | "10bit"
            | "ac3"
            | "eac3"
            | "aac"
            | "dts"
            | "dtshd"
            | "truehd"
            | "atmos"
            | "ita"
            | "eng"
            | "fre"
            | "french"
            | "ger"
            | "german"
            | "spa"
            | "spanish"
            | "latino"
            | "rus"
            | "jpn"
            | "kor"
            | "us"
            | "uk"
    ) || (word.strip_suffix('p')).is_some_and(|n| n.len() > 2 && number(n, 4).is_some())
        || (word.strip_prefix("hdr")).is_some_and(|n| n.is_empty() || number(n, 4).is_some())
        || is_dolby(word)
        || is_picture_size(word)
        || tells_episode(word)
}
/// "ddp5", "dd51"
fn is_dolby(word: &str) -> bool {
    let after = word.strip_prefix("ddp").or(word.strip_prefix("dd"));
    after.is_some_and(|n| n.is_empty() || number(n, 3).is_some())
}
/// "1920x816"
fn is_picture_size(word: &str) -> bool {
    let sides = word.split_once('x');
    sides.is_some_and(|(w, h)| [w, h].iter().all(|n| n.len() > 2 && number(n, 4).is_some()))
}
/// What may follow a language straight after the title, besides [`is_release_word`].
fn is_audio_or_file_word(word: &str) -> bool {
    matches!(word, "md" | "ld" | "sub" | "subs") || is_video_ending(word)
}
/// How the name of a film's file ends.
fn is_video_ending(word: &str) -> bool {
    matches!(
        word,
        "mkv" | "mp4" | "m4v" | "avi" | "ts" | "m2ts" | "mts" | "mov" | "webm" | "wmv" | "mpg"
    )
}
/// Who a series was made for, or who shows it: "House of the Dragon HBO S01".
fn is_network(word: &str) -> bool {
    matches!(
        word,
        "hbo"
            | "hmax"
            | "nf"
            | "netflix"
            | "amzn"
            | "dsnp"
            | "atvp"
            | "hulu"
            | "bbc"
            | "itv"
            | "sky"
            | "rai"
    )
}
/// A cut of a film at word `i`: "Special Edition", "Versione Pre-Oscar", "Open Matte".
fn is_cut(name: &Text, i: usize) -> bool {
    let kind = |w: &str| matches!(w, "edition" | "edizione" | "version" | "versione" | "cut");
    let cut = |w: &str| {
        matches!(
            w,
            "special" | "final" | "ultimate" | "definitive" | "anniversary" | "collectors"
        )
    };
    let two = |a: &str, b: &str| name.word(i) == a && name.word(i + 1) == b;
    matches!(name.word(i), "version" | "versione" | "openmatte")
        || two("open", "matte")
        || cut(name.word(i)) && kind(name.word(i + 1))
}
/// Where the name after "aka" begins, if one stands at `i`: "Parasite A.K.A. Gisaengchung".
fn after_aka(name: &Text, i: usize) -> Option<usize> {
    let spelled = || {
        ["a", "k", "a"]
            .iter()
            .enumerate()
            .all(|(k, w)| name.word(i + k) == *w)
    };
    match name.word(i) {
        "aka" => Some(i + 1),
        "a" if spelled() => Some(i + 3),
        _ => None,
    }
}

// ------------------------------------------------------------------ seasons and episodes

/// What a name tells of season and episode.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Told {
    /// Both together, and up to which episode: "S01E02", "1x02-03", "Season 1 Episode 2".
    pub episodes: Vec<(i64, i64, i64)>,
    /// Seasons alone, from and to: "S05", "S01-S05", "Stagione 2".
    pub seasons: Vec<(i64, i64)>,
    /// Episodes without their season, from and to: "Ep 01", "E07", "Puntate 3-4".
    pub episode: Option<(i64, i64)>,
    /// The word in front of that is a number: a season ("Gomorra 5 Ep 1"), or the title's end.
    in_front: Option<usize>,
}

fn is_season_name(word: &str) -> bool {
    matches!(
        word,
        "season"
            | "seasons"
            | "stagione"
            | "stagioni"
            | "saison"
            | "saisons"
            | "staffel"
            | "temporada"
            | "temporadas"
            | "sezon"
            | "сезон"
            | "сезоны"
    )
}
fn is_episode_name(word: &str) -> bool {
    matches!(
        word,
        "e" | "ep"
            | "eps"
            | "episode"
            | "episodes"
            | "episodio"
            | "episodi"
            | "puntata"
            | "puntate"
            | "folge"
            | "capitulo"
            | "odcinek"
            | "серия"
            | "серии"
    )
}
/// "2nd", "1a", "5ª", "seconda": a number in front of what it counts.
fn place(word: &str) -> Option<i64> {
    const WORDS: [[&str; 2]; 10] = [
        ["first", "prima"],
        ["second", "seconda"],
        ["third", "terza"],
        ["fourth", "quarta"],
        ["fifth", "quinta"],
        ["sixth", "sesta"],
        ["seventh", "settima"],
        ["eighth", "ottava"],
        ["ninth", "nona"],
        ["tenth", "decima"],
    ];
    match leading(word, 3) {
        Some((n, "" | "st" | "nd" | "rd" | "th" | "a" | "ª")) => Some(n),
        Some(_) => None,
        None => (WORDS.iter().position(|w| w.contains(&word))).map(|i| i as i64 + 1),
    }
}
/// The same, and it cannot be a mere number: "4th", "3a", "terza".
fn ordinal(word: &str) -> Option<i64> {
    place(word).filter(|_| !word.bytes().all(|b| b.is_ascii_digit()))
}
/// "Season 2", "Season Two", "Stagione due".
fn count(word: &str) -> Option<i64> {
    const WORDS: [[&str; 2]; 12] = [
        ["one", "uno"],
        ["two", "due"],
        ["three", "tre"],
        ["four", "quattro"],
        ["five", "cinque"],
        ["six", "sei"],
        ["seven", "sette"],
        ["eight", "otto"],
        ["nine", "nove"],
        ["ten", "dieci"],
        ["eleven", "undici"],
        ["twelve", "dodici"],
    ];
    let spelled = || WORDS.iter().position(|w| w.contains(&word));
    number(word, 2).or_else(|| spelled().map(|i| i as i64 + 1))
}
/// "e01", "ep01", and "e01e02" with its last.
fn episode_tag(word: &str) -> Option<(i64, i64)> {
    let (first, more) = leading(word.strip_prefix("ep").or(word.strip_prefix('e'))?, 4)?;
    let last = match more {
        "" => first,
        // (A version: "E01v2".)
        more if is_version(more) => first,
        more => number(more.strip_prefix('e')?.rsplit('e').next()?, 4)?,
    };
    Some((first, last.max(first)))
}
/// The number of an episode where word `i` is what comes before one: "Ep 01", "Episodio 3". ("e" is
/// Italian for "and": "Stagione 1 e 2".)
fn after_episode_name(name: &Text, i: usize) -> Option<&str> {
    let (word, next) = (name.word(i), name.word(i + 1));
    (is_episode_name(word) && (word != "e" || next.len() > 1)).then_some(next)
}
fn is_version(word: &str) -> bool {
    word.strip_prefix('v')
        .is_some_and(|n| number(n, 1).is_some())
}
/// "01", and "01v2".
fn numbered(word: &str) -> Option<i64> {
    let (n, rest) = leading(word, 3)?;
    (rest.is_empty() || is_version(rest)).then_some(n)
}
/// "1085", of a show that counts all its episodes from the first on. (What is higher is a year.)
fn thousand(word: &str) -> Option<i64> {
    let (n, rest) = leading(word, 4)?;
    ((1000..1900).contains(&n) && (rest.is_empty() || is_version(rest))).then_some(n)
}
/// "1x02", but no "2x264", "5x1" (a sound) and "16x9".
fn cross(word: &str) -> Option<(i64, i64)> {
    short_cross(word).filter(|_| word.len() - word.find('x').unwrap_or(0) > 2)
}
/// "1x2" as well, where nothing else is meant: after a dash, or after the title.
fn short_cross(word: &str) -> Option<(i64, i64)> {
    let (season, rest) = leading(word, 2)?;
    let episode = number(rest.strip_prefix('x')?, 3)?;
    (!is_no_episode(episode)).then_some((season, episode))
}
/// A codec's or a picture's number.
fn is_no_episode(n: i64) -> bool {
    matches!(n, 264 | 265 | 480 | 576 | 720)
}
/// One word with a season or an episode in it.
fn tells_episode(word: &str) -> bool {
    let after_s = word.strip_prefix('s').and_then(|w| leading(w, 2));
    after_s.is_some_and(|(_, rest)| matches!(rest, "" | "e") || episode_tag(rest).is_some())
        || cross(word).is_some()
        || word.len() > 2 && episode_tag(word).is_some()
}

impl Told {
    pub fn of(name: &Text) -> Self {
        let mut out = Self::default();
        let mut i = 0;
        while i < name.len() {
            i = out.take(name, i);
        }
        out
    }
    /// Takes what is told at word `i`, and returns the word after it.
    fn take(&mut self, name: &Text, i: usize) -> usize {
        let (word, next) = (name.word(i), i + 1);
        let before = || i.checked_sub(1).and_then(|b| place(name.word(b)));
        if let Some((season, rest)) = word.strip_prefix('s').and_then(|w| leading(w, 2)) {
            if let Some((first, last)) = episode_tag(rest) {
                return self.episodes(name, season, first, last, next);
            }
            if let Some(first) = rest.strip_prefix('x').and_then(|n| number(n, 3)) {
                return self.episodes(name, season, first, first, next);
            }
            // "S03E.09"
            let first = number(name.word(next), 4).filter(|_| matches!(rest, "e" | "ep"));
            if let Some(first) = first {
                return self.episodes(name, season, first, first, next + 1);
            }
            if rest.is_empty() {
                return self.season(name, season, next);
            }
        } else if let Some((season, first)) =
            cross(word).or_else(|| short_cross(word).filter(|_| dash(name, i) == Some(false)))
        {
            return self.episodes(name, season, first, first, next);
        } else if is_season_name(word) {
            // "4th Season - 08", "Terza stagione": what follows is the episode.
            let ordinal = i.checked_sub(1).and_then(|b| ordinal(name.word(b)));
            if let Some(season) = ordinal.filter(|n| *n < 100) {
                return self.season(name, season, next);
            }
            // "1 сезон 2 серия", "2a stagione 1 puntata": each number is in front.
            let in_front = is_episode_name(name.word(next + 1))
                && number(name.word(next + 2), 3).is_none()
                && before().is_some();
            if let Some(season) = count(name.word(next)).filter(|_| !in_front) {
                return self.season(name, season, next + 1);
            }
            // ("All 5 Seasons")
            let several = matches!(word, "seasons" | "stagioni" | "temporadas" | "saisons");
            let season = before().filter(|n| *n < 100);
            self.seasons
                .extend(season.map(|n| (if several { 1 } else { n }, n)));
        } else if word == "cap" {
            // "[Cap.205]": season 2, episode 5. ("About Red Cap (1977)" is a film.)
            let (told, tagged) = (name.word(next), name.gap(i).contains('['));
            let fits = told.len() == 3 || tagged && year_of(told).is_none();
            if let Some(n) = number(told, 4).filter(|n| *n > 100 && fits) {
                self.episodes.push((n / 100, n % 100, n % 100));
                return next + 1;
            }
        } else if is_episode_name(word) {
            if let Some(n) = after_episode_name(name, i).and_then(numbered) {
                if self.episode.is_none() {
                    let digit = |b: &usize| number(name.word(*b), 2).is_some_and(|n| n > 0);
                    self.in_front = i.checked_sub(1).filter(digit);
                }
                return self.episode(name, n, n, next + 1);
            }
            // "01 серия", "3a puntata"
            let one = matches!(word, "episode" | "episodio" | "puntata" | "серия");
            if let Some(n) = before().filter(|_| one) {
                self.episode.get_or_insert((n, n));
            }
        } else if word == "сер" {
            self.episode = self.episode.or(before().map(|n| (n, n)));
        } else if let Some((first, last)) = episode_tag(word).filter(|_| word.len() > 2) {
            return self.episode(name, first, last, next);
        }
        next
    }
    /// The last episode where word `i` is the end of "E01-05", "E01-E05" or "E01 - E05", or goes on
    /// with the next one ("E01.E02", "1x01+02", "E01 & E02"), and the word after it. (" - 24 Hours"
    /// is a name.)
    fn last(name: &Text, season: Option<i64>, first: i64, i: usize) -> Option<(i64, usize)> {
        let at = i + usize::from(name.word(i) == "and");
        let (word, gap) = (name.word(at), name.gap(at));
        let same = (word.strip_prefix('s'))
            .and_then(|w| leading(w, 2))
            .filter(|(s, _)| Some(*s) == season);
        let tag = same.map_or(word, |(_, rest)| rest);
        let tagged = || episode_tag(tag).map(|(_, end)| end);
        let bare = || number(word, 3);
        let end = match dash(name, at) {
            Some(true) => tagged().or_else(bare)?,
            Some(false) => tagged()?,
            None if gap.trim() == "+" => tagged().or_else(bare)?,
            None if at > i || gap == "." => tagged()?,
            None => return None,
        };
        let on = dash(name, at).is_some() || end == first + 1;
        (on && end > first && end - first <= 300).then_some((end, at + 1))
    }
    /// The same for as many as there are: "S01E01-E02-E03".
    fn all_of(name: &Text, season: Option<i64>, last: i64, i: usize) -> (i64, usize) {
        let (mut last, mut at) = (last, i);
        while let Some((end, next)) = Self::last(name, season, last, at) {
            (last, at) = (end, next);
        }
        (last, at)
    }
    /// Episodes `first` to `last` of a season were told, and word `i` comes next.
    fn episodes(&mut self, name: &Text, season: i64, first: i64, last: i64, i: usize) -> usize {
        let (last, next) = Self::all_of(name, Some(season), last, i);
        self.episodes.push((season, first, last));
        next
    }
    /// And without their season.
    fn episode(&mut self, name: &Text, first: i64, last: i64, i: usize) -> usize {
        // ("Ep 1 - 2 (2021)": with its spaces, but not for a name like " - 24 Hours".)
        let spaced = || {
            let end = number(name.word(i), 2).filter(|_| dash(name, i) == Some(false));
            end.filter(|end| *end == first + 1)
        };
        let (mut end, mut next) = Self::all_of(name, None, last, i);
        if next == i {
            if let Some(second) = spaced() {
                (end, next) = (second, i + 1);
            }
        }
        self.episode.get_or_insert((first, end));
        next
    }
    /// A season was told, and word `i` comes next: its episode, another season, or neither.
    fn season(&mut self, name: &Text, season: i64, i: usize) -> usize {
        let word = name.word(i);
        // "S01 E01", "Season 1, Episode 01"
        if let Some((first, last)) = episode_tag(word) {
            return self.episodes(name, season, first, last, i + 1);
        }
        if let Some(first) = after_episode_name(name, i).and_then(|n| number(n, 4)) {
            // ("S01 Episodes 01-07": all of them.)
            return self.episodes(name, season, first, first, i + 2);
        }
        // "S01-S05", "S1-5E1-62", "Season 1-9", "Seasons 1 to 5"
        let to = usize::from(matches!(word, "to" | "a" | "al" | "до"));
        let (last, dash) = (name.word(i + to), dash(name, i + to));
        let tagged = last.strip_prefix('s');
        if to == 1 || dash == Some(true) || dash.is_some() && tagged.is_some() {
            let end = leading(tagged.unwrap_or(last), 2);
            let end = end.filter(|(_, rest)| rest.is_empty() || rest.starts_with('e'));
            if let Some((end, _)) = end.filter(|(end, _)| *end > season) {
                self.seasons.push((season, end));
                return i + to + 1;
            }
        }
        // "Season 1,2,3,4,5", "Season 1+2+3", "Stagione 1 e 2", "Seasons 1 & 2"
        let mut end = season;
        let mut at = i;
        loop {
            let and = usize::from(matches!(name.word(at), "e" | "and"));
            let next = number(name.word(at + and), 2);
            if next != Some(end + 1) || and == 0 && !name.gap(at).contains([',', '+']) {
                break;
            }
            (end, at) = (end + 1, at + and + 1);
        }
        // "S02 - 01", "S05 01", "s04.12": an episode without its letter.
        let spaced = dash == Some(false) || word.starts_with('0') || name.gap(i) == ".";
        let bits = matches!(name.word(i + 1), "bit" | "bits");
        let bare = numbered(word).filter(|n| number(word, 1).is_none() && !is_no_episode(*n));
        if let Some(first) = bare.filter(|_| spaced && !bits && end == season) {
            return self.episodes(name, season, first, first, i + 1);
        }
        self.seasons.push((season, end));
        at
    }

    fn tells_season(&self) -> bool {
        !self.seasons.is_empty() || !self.episodes.is_empty()
    }
    fn has_season(&self, season: i64) -> bool {
        self.seasons
            .iter()
            .any(|(a, b)| (*a..=*b).contains(&season))
            || self.episodes.iter().any(|(s, ..)| *s == season)
    }
    /// It tells of this season, and of no other.
    fn has_only(&self, season: i64) -> bool {
        self.tells_season()
            && self.seasons.iter().all(|s| *s == (season, season))
            && self.episodes.iter().all(|(s, ..)| *s == season)
    }
}
/// Whether a dash stands before word `i`, and nothing but it.
fn dash(name: &Text, i: usize) -> Option<bool> {
    let gap = name.gap(i);
    (gap.contains(['-', '–', '~'])).then(|| !gap.contains(' '))
}

// ------------------------------------------------------------------ one release

/// The names of one release, each taken apart once.
pub(super) struct Names<'a> {
    /// What the add-on calls it.
    name: &'a str,
    file: &'a str,
    /// The name it goes by: its file's, else the first line about it.
    own: Text,
    folder: &'a str,
    /// The lines an add-on writes about it, and whether each is the torrent's name (or may be).
    lines: Vec<(Text, bool)>,
}
/// (A release's own name may have a slash: "Шерлок / Sherlock / Сезон: 3".)
fn base_name(path: &str) -> &str {
    if path.contains(" / ") {
        return path;
    }
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
impl<'a> Names<'a> {
    pub fn of(s: &'a Source) -> Self {
        let file = base_name(&s.filename);
        let mut folder = &s.filename[..s.filename.len() - file.len()];
        let mut lines = Vec::new();
        for (i, line) in s.description.lines().enumerate() {
            // (Sizes, seeders, flags.)
            let of_the_list = line.contains('💾') || !line.contains(|c: char| c.is_alphanumeric());
            // The file is written under the torrent's name, by some with the folder it is in.
            let path = line.trim().strip_suffix(file).filter(|_| !file.is_empty());
            if let Some(path) = path.filter(|p| p.ends_with(['/', '\\'])) {
                folder = path;
            }
            let torrent = match path {
                Some(path) => !path.is_empty() && !path.ends_with(['/', '\\']),
                None => !file.is_empty() || i == 0,
            };
            if !of_the_list || i == 0 {
                lines.push((Text::new(line), torrent && !of_the_list));
            }
        }
        let first = || s.description.lines().next().unwrap_or_default();
        Self {
            name: &s.name,
            file,
            own: Text::new(if file.is_empty() { first() } else { file }),
            folder: folder.trim_end_matches(['/', '\\']),
            lines,
        }
    }
    fn torrent(&self) -> impl Iterator<Item = &Text> {
        self.lines.iter().filter(|l| l.1).map(|l| &l.0)
    }
    /// The years its own name tells, but for a number that belongs to a title.
    pub fn years(&self, asked: &Asked) -> Vec<i32> {
        let words = 0..self.own.len();
        words
            .filter_map(|i| asked.year_told(&self.own, i))
            .collect()
    }
    /// It is named as an episode (`S01E02`, `1x02`): not a film.
    pub fn is_episode(&self) -> bool {
        let first = self.lines.first().map(|l| &l.0);
        ([&self.own].into_iter().chain(first)).any(|t| !Told::of(t).episodes.is_empty())
    }
}
/// An anime's number: "[Group] Show - 06 (1080p)", "Show_06_[2160p]"; with `thousands` also that of
/// a show that counts so far.
fn bare_number(file: &str, thousands: bool) -> Option<i64> {
    static_re!(
        anime_ep_tag,
        r"(?i)(?:[ _-]-[ _-]|_)(\d{2,4})(?:v\d)?(?:[ _\-\[\(]|$)"
    );
    let name = without_video_ext(file);
    let most = if thousands { 1899 } else { 500 };
    let mut numbers = (anime_ep_tag().captures_iter(name.trim_end()))
        .filter_map(|c| c[1].parse::<i64>().ok())
        .filter(|n| (1..=most).contains(n) && !is_no_episode(*n));
    numbers.next()
}

// ------------------------------------------------------------------ what is asked for

/// The title and the episode asked for, ready to be compared with the names of many releases.
pub(super) struct Asked {
    titles: Vec<Title>,
    /// What a film's title begins with: "Quasi amici - Intouchables", "Star Wars: Episode IV". The
    /// others of a series begin so too: these count with the very year of this one.
    beginnings: Vec<Vec<String>>,
    /// A film's years: a catalogue may have the American one instead of the first.
    years: Vec<i32>,
    /// When the season asked for was on the air: its first year and its last.
    aired: Option<(i32, i32)>,
    /// Every word of a film's titles, and those that may stand among them.
    vocabulary: HashSet<String>,
    /// The first film of several: none of its titles has a number.
    first_film: bool,
    want: Option<(i64, i64)>,
    /// How many episodes each season has, as far as that is known.
    seasons: Vec<(i64, i64)>,
    /// Its numbers may count on from the first season's, as those of anime do.
    counts_on: bool,
    /// An anime catalogue's entry, and which later part of a season it is ("Season 3 Part 2").
    anime: bool,
    part: Option<i64>,
    /// Which number of the season the episode asked for has, in such a part: see [`Self::place_part`].
    part_number: Option<i64>,
    country: String,
    spoken: Option<String>,
    /// The names of the episode asked for.
    own_names: Vec<Name>,
    /// Those of the others, each in one word, by its first letter: a long series has hundreds.
    other_names: HashMap<char, Vec<String>>,
}
/// An episode's name.
struct Name {
    words: Vec<String>,
    /// In one word, to find it however its apostrophes are written.
    whole: String,
    /// It is no other show's by chance: "The Rains of Castamere", not "Pilot".
    tells: bool,
}
struct Title {
    words: Vec<String>,
    /// In one word, for releases that write it so.
    whole: String,
    /// It could be another film's ("Judy" for "Digger", which is not the title on screen), or is
    /// ("The Lion King"): it counts with the year only.
    needs_year: bool,
    /// Another one is known to go by it.
    shared: bool,
}
/// An alias of so many words is no other film's by chance.
const LONG_ALIAS: usize = 3;
/// An episode's name tells where it has more than one word and so many letters.
const TELLING_NAME: usize = 7;

fn title_words(title: &str) -> Vec<String> {
    let text = Text::new(title);
    // ("[REC]" is all in brackets.)
    let from = Some(text.start(0)).filter(|at| *at < text.len());
    let words = from.unwrap_or(0)..text.len();
    words.map(|i| text.word(i).to_owned()).collect()
}
/// What follows the title of a series and belongs to it: "Gomorra - La serie".
const KINDS: [&[&str]; 5] = [
    &["la", "serie", "tv"],
    &["la", "serie"],
    &["serie", "tv"],
    &["the", "series"],
    &["tv", "series"],
];
/// "Gomorra - La serie" goes by "Gomorra" as well.
fn without_kind(words: &[String]) -> Option<&[String]> {
    let ends = |kind: &&&[&str]| {
        let at = words.len().checked_sub(kind.len()).filter(|at| *at > 0);
        at.is_some_and(|at| words[at..].iter().eq(kind.iter()))
    };
    let kind = KINDS.iter().find(ends)?;
    Some(&words[..words.len() - kind.len()])
}
/// "Il Trono di Spade" goes by "Trono di Spade".
fn without_article(words: &[String]) -> Option<&[String]> {
    const ARTICLES: [&str; 14] = [
        "il", "lo", "la", "i", "gli", "le", "un", "una", "el", "los", "las", "les", "der", "das",
    ];
    let (first, rest) = words.split_first()?;
    (rest.len() > 1 && ARTICLES.contains(&first.as_str())).then_some(rest)
}
/// An anime catalogue has an entry for every season, and some for a part of one: "Attack on Titan
/// Season 3 Part 2". The title, the season, and which part it is, if a later one.
fn with_season(words: &[String]) -> Option<(&[String], i64, Option<i64>)> {
    let before = |words: &[String]| words.len().checked_sub(2).filter(|at| *at > 0);
    let mut words = words;
    let mut part = None;
    if let Some(at) = before(words) {
        let which = number(&words[at + 1], 1).filter(|n| *n > 1);
        if matches!(words[at].as_str(), "part" | "cour") && which.is_some() {
            (words, part) = (&words[..at], which);
        }
    }
    let season = before(words).and_then(|at| {
        let season = match [words[at].as_str(), words[at + 1].as_str()] {
            ["season", n] => number(n, 2)?,
            [n, "season"] => leading(n, 2).filter(|(_, rest)| rest.len() == 2)?.0,
            _ => return None,
        };
        Some((&words[..at], season))
    });
    match season {
        Some((title, season)) => Some((title, season, part)),
        None => part.map(|_| (words, 1, part)),
    }
}
const ROMAN: [&str; 10] = ["i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"];
/// "4" for "iv", and "iv" for "4".
fn other_numeral(word: &str) -> Option<String> {
    let roman = ROMAN.iter().position(|r| *r == word);
    let at = number(word, 2).and_then(|n| usize::try_from(n).ok()?.checked_sub(1));
    let digits = || at.and_then(|at| ROMAN.get(at).map(|r| (*r).into()));
    roman.map(|i| (i + 1).to_string()).or_else(digits)
}
fn is_counted(word: &str) -> bool {
    number(word, 2).is_some_and(|n| n > 1)
        || ROMAN[1..8].contains(&word)
        || count(word).is_some_and(|n| n > 1)
}

impl Asked {
    pub fn new(ctx: &AutoplayContext) -> Self {
        let series = ctx.episode_code.is_some();
        let mut want = ctx.episode_code;
        let mut seasons: Vec<(i64, i64)> = (ctx.seasons.iter())
            .map(|(season, episodes)| (*season, *episodes as i64))
            .collect();
        if let Some(((season, _), n)) = want.zip(ctx.pack_episodes) {
            if !seasons.iter().any(|(s, _)| *s == season) {
                seasons.push((season, n as i64));
            }
        }
        let (mut part, mut later) = (None, false);
        let mut titles: Vec<Title> = Vec::new();
        let is_shared = |name: &String| ctx.shared_titles.contains(name);
        let shares = std::cell::Cell::new(false);
        let mut add = |words: &[String], needs_year: bool| {
            if !words.is_empty() && !titles.iter().any(|t| t.words == words) {
                titles.push(Title {
                    words: words.to_vec(),
                    whole: words.concat(),
                    needs_year,
                    shared: shares.get(),
                });
            }
        };
        for (i, name) in ctx.titles.iter().enumerate() {
            let words = title_words(name);
            shares.set(is_shared(name));
            // (Seldom does a series tell its year, and the one on screen is what everyone calls it.)
            let shown = ctx.shown_title.as_ref();
            let on_screen = i == 0 || shown.is_some_and(|t| t.eq_ignore_ascii_case(name));
            let shared = is_shared(name) && !(series && on_screen);
            let needs_year = shared || !series && i > 0 && words.len() < LONG_ALIAS;
            add(&words, needs_year);
            // "Ocean.s.Eleven", "L.attacco.dei.giganti"
            if name.contains(['\'', '\u{2019}']) {
                add(
                    &title_words(&name.replace(['\'', '\u{2019}'], " ")),
                    needs_year,
                );
            }
            if let Some(words) = without_article(&words) {
                add(words, shared || !series);
            }
            // "Città" that has lost its accent, letter and all: "La Citt Incantata".
            let letters = || name.chars().filter(|c| c.is_alphabetic());
            if letters().any(|c| !c.is_ascii()) && letters().all(|c| u32::from(c) < 0x250) {
                let left: String = name.chars().filter(char::is_ascii).collect();
                add(&title_words(&left), shared || !series);
            }
            if series {
                (without_kind(&words).into_iter()).for_each(|w| add(w, shared));
            }
            if let Some((title, season, is_part)) = with_season(&words).filter(|_| ctx.anime) {
                add(title, shared);
                (part, later) = (part.or(is_part), later || season > 1 || is_part.is_some());
                if let Some((asked, _)) = want.as_mut() {
                    let own = seasons.iter_mut().filter(|(s, _)| s == asked);
                    own.for_each(|(s, _)| *s = season);
                    *asked = season;
                }
            }
        }
        let beginning = |t: &String| {
            let (first, _) = t.split_once(" - ").or_else(|| t.split_once(": "))?;
            Some(title_words(first)).filter(|words| !words.is_empty() && !series)
        };
        let beginnings: Vec<Vec<String>> = ctx.titles.iter().filter_map(beginning).collect();
        let others = ctx.other_years.iter().copied();
        let mut years: Vec<i32> = ctx.year.into_iter().chain(others).collect();
        if series {
            // The first of them: later ones are a season's.
            years.sort_unstable();
            years.truncate(1);
        }
        // (Releases go by the year the show began, which such an entry does not have.)
        if later {
            years.clear();
        }
        let began = years.first().copied();
        // (A catalogue may have one date for all of them: The Office's are of 2001.)
        let aired =
            (ctx.aired).filter(|(first, _)| !later && began.is_some_and(|y| *first >= y - 1));
        let first_film = !series && !titles.iter().flat_map(|t| &t.words).any(|w| is_counted(w));
        let mut vocabulary: HashSet<String> = HashSet::new();
        if !series {
            for word in titles.iter().flat_map(|t| &t.words) {
                if is_counted(word) {
                    vocabulary.extend(other_numeral(word));
                    vocabulary.extend(count(word).map(|n| n.to_string()));
                }
                vocabulary.insert(word.clone());
            }
            vocabulary.extend(["the", "part", "parte"].map(str::to_owned));
            if first_film {
                vocabulary.extend(["1", "i", "one", "uno"].map(str::to_owned));
            }
        }
        let within = |all: &[String], some: &[String]| all.windows(some.len()).any(|w| w == some);
        let telling = |w: &[String]| {
            let counts = |w: &String| {
                is_episode_name(w) || is_season_name(w) || w.bytes().all(|b| b.is_ascii_digit())
            };
            w.len() > 1
                && w.iter().map(|w| w.chars().count()).sum::<usize>() >= TELLING_NAME
                && !w.iter().all(counts)
        };
        let own = ctx.episode_titles.iter().map(|t| title_words(t));
        let own = own.filter(|words| !words.is_empty()).map(|words| Name {
            whole: words.concat(),
            tells: telling(&words),
            words,
        });
        let own_names: Vec<Name> = own.collect();
        let others = ctx.other_episodes.iter().map(|t| title_words(t));
        let others = others.filter(|w| {
            let mut same =
                (own_names.iter().map(|n| &n.words)).chain(titles.iter().map(|t| &t.words));
            telling(w) && !same.any(|own| within(own, w))
        });
        let mut other_names: HashMap<char, Vec<String>> = HashMap::new();
        for name in others.map(|w| w.concat()) {
            let same = name
                .chars()
                .next()
                .map(|first| other_names.entry(first).or_default());
            if let Some(same) = same.filter(|same| !same.contains(&name)) {
                same.push(name);
            }
        }
        Self {
            other_names,
            titles,
            beginnings,
            years,
            aired,
            vocabulary,
            first_film,
            want,
            seasons,
            counts_on: ctx.anime || ctx.original_language.as_deref() == Some("japanese"),
            anime: ctx.anime,
            part,
            part_number: None,
            country: ctx.country.clone(),
            spoken: ctx.original_language.clone(),
            own_names,
        }
    }
    fn series(&self) -> bool {
        self.want.is_some()
    }
    /// How many episodes a season has, and how many there are before its first.
    fn count(&self, season: i64) -> Option<i64> {
        let known = self.seasons.iter().find(|(s, _)| *s == season);
        known.map(|(_, n)| *n).filter(|n| *n > 0)
    }
    fn before(&self, season: i64) -> Option<i64> {
        (1..season).map(|s| self.count(s)).sum()
    }
    /// A film's own year. A show's names have the year it began or the season's.
    fn year_fits(&self, got: i32) -> bool {
        let near = |want: &i32| (want - got).abs() <= 1;
        match (self.series(), self.aired) {
            _ if self.years.is_empty() => true,
            (true, Some(_)) => self.years.iter().any(near) || self.is_seasons_year(got),
            (true, None) => self.years.iter().any(|first| got + 1 >= *first),
            (false, _) => self.years.iter().any(near),
        }
    }
    fn is_seasons_year(&self, got: i32) -> bool {
        (self.aired).is_some_and(|(first, last)| (first..=last).contains(&got))
    }
    /// A year that word `i` tells, unless it belongs to a name: "Blade Runner 2049", or an episode's
    /// ("To You, in 2000 Years").
    fn year_told(&self, name: &Text, i: usize) -> Option<i32> {
        let word = name.word(i);
        let year = year_of(word)?;
        let of_title = || {
            self.titles
                .iter()
                .any(|t| t.words.iter().any(|w| w == word))
        };
        let own = self.own_words().any(|own| own == word) || !self.year_fits(year) && of_title();
        (!own).then_some(year)
    }
    /// Whether any of the years from word `from` on fits; `None` without one.
    fn years_fit(&self, name: &Text, from: usize) -> Option<bool> {
        let mut years = (from..name.len()).filter_map(|i| self.year_told(name, i));
        let mut years = years.by_ref().peekable();
        years.peek()?;
        Some(years.any(|y| self.year_fits(y)))
    }

    // -------------------------------------------------------------- the title

    /// Where another of the titles ends that stands at word `at`: "Perfetti Sconosciuti (Perfect
    /// Strangers) 2016".
    fn title_at(&self, name: &Text, at: usize) -> Option<usize> {
        let from = name.without_the(at);
        let slipped = |t: &Title| {
            let said = !self.series() && name.nearly_says(from, &t.words);
            said.then_some(from + t.words.len())
        };
        let end = |t| Self::end_of(name, from, t).or_else(|| slipped(t));
        self.titles.iter().filter_map(end).max()
    }
    /// Where this title ends if it stands at word `at`.
    fn end_of(name: &Text, at: usize, t: &Title) -> Option<usize> {
        name.end_of(at, &t.words, &t.whole)
    }
    /// The word after the title, or all of them, that a name begins with.
    fn after_title(&self, name: &Text) -> Option<usize> {
        let mut at = self.title_at(name, name.start(0))?;
        while let Some(end) = self.title_at(name, at) {
            at = end;
        }
        let kind = KINDS.iter().find(|kind| {
            let words = kind.iter().enumerate();
            self.series() && words.clone().all(|(k, w)| name.word(at + k) == *w)
        });
        Some(at + kind.map_or(0, |kind| kind.len()))
    }
    /// Whether what follows a title at word `at` leaves it that title: a year (the film's) with
    /// something after it, a season or an episode, a release's tag. A longer title is another one
    /// ("The Dark Knight Rises"), and a title alone says nothing: add-ons print the one asked for.
    fn goes_on(&self, name: &Text, mut at: usize, needs_year: bool) -> bool {
        // "Хороший, плохой, злой / The Good, the Bad and the Ugly / Il buono ... [1966, BDRip]"
        if name.gap(at).contains(" / ") && self.years_fit(name, at) == Some(true) {
            return true;
        }
        while let Some(end) = self.title_at(name, at) {
            at = end;
        }
        // A film's release tags may come first, and say the year of another one after all.
        let is_dated = |from: usize| match self.years_fit(name, from) {
            _ if self.series() && !needs_year => true,
            Some(fits) => fits,
            None => !needs_year,
        };
        if after_aka(name, at).is_some() {
            return is_dated(at);
        }
        if self.series() {
            let kind = |k: &&&[&str]| (0..k.len()).all(|i| name.word(at + i) == k[i]);
            at += KINDS.iter().find(kind).map_or(0, |k| k.len());
            at += usize::from(is_network(name.word(at)));
        }
        let Some(next) = name.get(at) else {
            return false;
        };
        // "Il buono, il brutto, il cattivo.mkv": a film's file, where the name is no other film's.
        // (Without an ending it may be the folder of a series.)
        let ends = name.len() == at + 1 && name.gap(at).bytes().all(|b| b == b'.');
        if !self.series() && ends && is_video_ending(next) {
            return is_dated(at);
        }
        if let Some(year) = year_of(next) {
            let one = self.series() || !is_span_of_years(name, at);
            return name.len() > at + 1 && self.year_fits(year) && one;
        }
        // "The Godfather I (1972)"
        if self.first_film && matches!(next, "1" | "i") {
            let year = name.get(at + 1).and_then(year_of);
            return year.is_some_and(|y| !self.years.is_empty() && self.year_fits(y));
        }
        if self.series() {
            // ("3a Stagione", "Terza stagione"; "Sword Art Online II S02E03")
            let after = name.word(at + 1);
            if is_season_name(next)
                || is_episode_name(next)
                || place(next).is_some() && is_season_name(after)
                || Self::roman_season(next).is_some() && tells_episode(after)
                || self.is_own_episode(name, at)
                || self.numbered_season(name, at).is_some()
            {
                return is_dated(at);
            }
            if let Some(own) = self.is_its_country(name, at) {
                return own;
            }
        }
        // ("The Complete Series". Of a film "Series" is more of its name: "The Divergent Series:
        // Insurgent".)
        let tag = name.without_the(at);
        let named = !self.series() && name.word(tag) == "series";
        let release = !named && is_release_word(name.word(tag)) || is_cut(name, tag);
        (release || self.language_then_release(name, at)) && is_dated(at)
    }
    /// "iTALiAN.1080p": a language straight after the title belongs to the release only when
    /// release info follows ("The Italian Job" is not a film called "The").
    fn language_then_release(&self, name: &Text, at: usize) -> bool {
        if !crate::addons::is_language_word(name.word(at)) {
            return false;
        }
        let mut rest = (at..name.len()).map(|i| name.word(i));
        let rest = rest.find(|w| !crate::addons::is_language_word(w));
        rest.is_none_or(|w| match year_of(w) {
            Some(year) => self.year_fits(year),
            None => is_release_word(w) || is_audio_or_file_word(w),
        })
    }
    /// "The Office UK", "The Office (U.S.)", "The.Office.PL.S02": whether the country told at word
    /// `at` is the show's, as another one's version is another show. `None` where none is told.
    fn is_its_country(&self, name: &Text, at: usize) -> Option<bool> {
        let names: &[&str] = match (name.word(at), name.word(at + 1)) {
            ("us" | "usa", _) | ("u", "s") => &["United States", "USA"],
            ("uk", _) | ("u", "k") => &["United Kingdom", "UK"],
            ("au", _) => &["Australia"],
            ("nz", _) => &["New Zealand"],
            ("ca", _) => &["Canada"],
            // (A release's own language follows the season instead.)
            (word, next) if word.len() == 2 && tells_episode(next) => {
                let language = crate::addons::language_called(word)?;
                return self.spoken.as_ref().map(|spoken| spoken == language);
            }
            _ => return None,
        };
        let own = |country: &str| names.iter().any(|name| country.contains(name));
        Some(self.country.is_empty() || own(&self.country))
    }
    /// The number of the episode asked for, or its name, at word `at` after the title: "[Group] Show
    /// - 01v2 (1080p)", "Chernobyl.02 Please.Remain.Calm", "Breaking Bad - Pilot".
    fn is_own_episode(&self, name: &Text, at: usize) -> bool {
        let numbered = || {
            let (first, last) = self.numbers_at(name, at)?;
            Some((first..=last).any(|n| self.is_number(n, false) || self.is_number(n, true)))
        };
        let named = |own: &Name| name.name_end(name.without_the(at), &own.whole).is_some();
        self.series() && (numbered() == Some(true) || self.own_names.iter().any(named))
    }
    fn own_words(&self) -> impl Iterator<Item = &String> {
        self.own_names.iter().flat_map(|n| &n.words)
    }
    /// The episode asked for is named here; `tells`: by a name that no other show has by chance.
    fn has_own_name(&self, name: &Text, tells: bool) -> bool {
        let mut names = self.own_names.iter().filter(|n| n.tells || !tells);
        names.any(|n| name.has_name(&n.whole))
    }
    /// The numbers written at word `at`, after the title: "- 01", "01v2", "(01-28)". One digit has
    /// to stand apart, or the title may end with it.
    fn numbers_at(&self, name: &Text, at: usize) -> Option<(i64, i64)> {
        let (word, gap) = (name.word(at), name.gap(at));
        let first = self.number_of(word).filter(|n| !is_no_episode(*n))?;
        if number(word, 1).is_some() && !gap.contains(" - ") && !gap.contains('#') {
            return None;
        }
        let to = dash(name, at + 1) == Some(true) || name.gap(at + 1).contains('~');
        let end = number(name.word(at + 1), 3).filter(|n| to && *n > first);
        Some((first, end.unwrap_or(first)))
    }
    /// The number of an episode: with four digits where a show counts all of them.
    fn number_of(&self, word: &str) -> Option<i64> {
        numbered(word).or_else(|| thousand(word).filter(|_| self.counts_on))
    }
    /// The name has one of the titles at word `at`; `strict`: and right after it the film's year.
    fn begins_at(&self, name: &Text, at: usize, strict: bool) -> bool {
        let dated = !self.years.is_empty();
        if strict && !dated && !self.series() {
            return false;
        }
        let named = self.titles.iter().any(|t| {
            let needs_year = (t.needs_year || !self.series() && strict) && dated;
            let slipped = || !self.series() && name.nearly_says(at, &t.words);
            Self::end_of(name, at, t).is_some_and(|end| self.goes_on(name, end, needs_year))
                || self.has_year_in_it(name, at, &t.words)
                || slipped() && self.goes_on(name, at + t.words.len(), true)
        });
        let begun = |words: &Vec<String>| {
            let end = at + words.len();
            let year = year_of(name.word(end)).filter(|y| self.years.contains(y));
            let more = name.len() > end + 1 && !is_span_of_years(name, end);
            name.says(at, words) && year.is_some() && more
        };
        named || self.beginnings.iter().any(begun)
    }
    /// "Oppenheimer2023 UHD BluRay 2160p"
    fn has_year_in_it(&self, name: &Text, at: usize, title: &[String]) -> bool {
        let Some((last, rest)) = title.split_last().filter(|_| !self.years.is_empty()) else {
            return false;
        };
        let end = at + rest.len();
        let year = name.word(end).strip_prefix(last.as_str()).and_then(year_of);
        year.is_some_and(|y| self.year_fits(y)) && name.len() > end + 1 && name.says(at, rest)
    }
    /// The name has one of the titles where it begins, at word `from`, or after what some write in
    /// front of it.
    fn begins(&self, name: &Text, from: usize, strict: bool) -> bool {
        let at = name.start(from);
        if self.begins_at(name, at, strict) {
            return true;
        }
        let (first, next) = (name.word(at), at + 1);
        let latin = |i: &usize| {
            let word = name.word(*i);
            word.is_ascii() && word.bytes().any(|b| b.is_ascii_alphabetic())
        };
        let after = if !first.is_ascii() {
            // The title in another alphabet: "寄生虫.Parasite.2019", "Крестный отец (The Godfather) 1972".
            (at..name.len()).find(latin)
        } else if number(first, 2).is_some() && !self.series()
            // Its place in a collection: "01. Star Wars Episode IV A New Hope (1977)".
            || tells_episode(first) && self.series()
            // "S01E01 - Breaking Bad - Pilot"
            || name.small && name.gap(next) == "-"
        // The group that made it: "fulcrum-oppenheimer.2023.2160p".
        {
            Some(next)
        } else {
            // "[S01.E01] Breaking Bad - Pilot", "[REC] 2007"
            Some(from).filter(|from| *from < at)
        };
        after.is_some_and(|at| self.begins_at(name, name.without_the(at), true))
    }
    /// Everything before the film's own year, or before what tells of the release, is out of its
    /// titles, one of them whole: "Il Padrino - The Godfather 1 (1972) AC3". Or the year comes first:
    /// "(2001) La Città Incantata", "[2021] Dune [4K]".
    fn says_nothing_else(&self, name: &Text) -> bool {
        if self.vocabulary.is_empty() || self.years.is_empty() {
            return false;
        }
        let from = name.start(0);
        let is_dated = |i: usize| year_of(name.word(i)).is_some_and(|y| self.year_fits(y));
        let year_first = is_dated(from) || from.checked_sub(1).is_some_and(is_dated);
        let from = from + usize::from(is_dated(from));
        let other = |i: &usize| !self.vocabulary.contains(name.word(*i));
        let Some(end) = (from..name.len()).find(other) else {
            return false;
        };
        let word = name.word(end);
        let ends = match year_of(word) {
            Some(year) => {
                self.year_fits(year) && name.len() > end + 1 && !is_span_of_years(name, end)
            }
            // (Of a film "Series" is more of its name.)
            None => {
                (is_release_word(word) && word != "series" || is_audio_or_file_word(word))
                    && (year_first || self.years_fit(name, end) == Some(true))
            }
        };
        let whole = |t: &Title| {
            (from..end).any(|i| Self::end_of(name, i, t).is_some_and(|last| last <= end))
        };
        ends && self.titles.iter().any(whole)
    }
    /// A translated title may come first: "Kód 3 - Code 3 (2024)", "Код 3 / Code 3 (2025)", "Ying
    /// xiong AKA Hero 2002".
    fn names(&self, name: &Text) -> bool {
        if self.begins(name, 0, false) || self.says_nothing_else(name) {
            return true;
        }
        let mut seen = [false; 2];
        (1..name.len()).any(|i| {
            if let Some(at) = after_aka(name, i) {
                return self.begins(name, at, true);
            }
            let gap = name.gap(i);
            let marks = [
                gap.contains(" - "),
                gap.contains(" / ") || gap.contains(" | "),
            ];
            // (Further on it takes the year as well: a film's name may be a chapter's.)
            let strict = marks.iter().zip(seen).any(|(here, before)| *here && before);
            marks
                .iter()
                .zip(&mut seen)
                .for_each(|(here, seen)| *seen |= *here);
            marks.contains(&true) && self.begins(name, i, strict)
        })
    }
    /// A file that goes by its episode's number and name: "S04E12 - The One with the Embryos",
    /// "HoD.1x05.We.Light.the.Way", or by the show's and the episode's with more in between:
    /// "Demon Slayer: Entertainment District Arc - S03E01 - Sound Hashira Tengen Uzui".
    fn is_its_episode(&self, own: &Text) -> bool {
        let at = own.start(0);
        let tells = |i: usize| {
            let word = own.word(i);
            numbered(word).is_some() || tells_episode(word) || is_episode_name(word)
        };
        let initials = own.word(at).len() < 6 && tells_episode(own.word(at + 1));
        let first = at > 0 || tells(at) || initials || is_date(own, at);
        self.has_own_name(own, true) && (first || self.after_title(own).is_some())
    }
    /// The words between the title and what tells of the episode or the release: "Junior High" in
    /// "Attack on Titan Junior High - 01".
    fn more_title(&self, own: &Text) -> Vec<String> {
        let Some(at) = self.after_title(own).filter(|_| self.series()) else {
            return Vec::new();
        };
        let words = (at..own.len()).map(|i| own.word(i));
        let tells = |w: &&str| {
            is_release_word(w) || is_episode_name(w) || w.bytes().all(|b| b.is_ascii_digit())
        };
        words.take_while(|w| !tells(w)).map(str::to_owned).collect()
    }
    /// The word a file's name begins with, where that is a release's and the word says something.
    fn lead<'t>(&self, own: &'t Text) -> Option<&'t str> {
        let mut from = own.start(0);
        // ("2020-02-27 Winter Journey", "20220506.The new meta")
        let packed = |w: &str| w.len() == 8 && number(w, 8).is_some() && year_of(&w[..4]).is_some();
        let days = match () {
            _ if is_date(own, from) => 3,
            _ if packed(own.word(from)) => 1,
            _ => 0,
        };
        let dated = days > 0;
        from += days;
        let first = own.word(from);
        let says_nothing = first.bytes().all(|b| b.is_ascii_digit())
            || matches!(
                first,
                "video"
                    | "movie"
                    | "film"
                    | "stream"
                    | "index"
                    | "master"
                    | "playlist"
                    | "play"
                    | "media"
            )
            || is_release_word(first)
            || is_episode_name(first)
            || is_season_name(first);
        let of_release = |w: &str| {
            year_of(w).is_some() || is_release_word(w) || self.series() && is_episode_name(w)
        };
        let mut rest = (from + 1..own.len()).map(|i| own.word(i));
        (!says_nothing && (dated || rest.any(of_release))).then_some(first)
    }
    /// Whether a release names the title: its file does, or a line about it.
    pub fn is_named_in(&self, names: &Names) -> bool {
        let own = &names.own;
        if self.titles.is_empty() || self.names(own) || self.is_its_episode(own) {
            return true;
        }
        // No line rescues a file that plainly names a film of another year, or another film
        // ("Judy.BDRemux.1080p" under "Digger (2026)"). Both may be in one: "Kód 3 - Code 3 (2024)".
        let mut lead = None;
        if !names.file.is_empty() && !self.years.is_empty() {
            // (An episode's own name may be a year, and a film's may have a number like one.)
            let tells = |i: &usize| {
                let word = own.word(*i);
                tells_episode(word) || is_episode_name(word)
            };
            let words = (own.start(0)..own.len()).take_while(|i| !tells(i));
            let years = words.skip(1).filter_map(|i| self.year_told(own, i));
            let mut years = years.peekable();
            if years.peek().is_some() && !years.any(|y| self.year_fits(y)) {
                return false;
            }
        }
        if !names.file.is_empty() && (self.series() || !self.years.is_empty()) {
            lead = self.lead(own);
        }
        let more = self.more_title(own);
        (names.lines.iter()).any(|(line, _)| {
            self.names(line)
                && lead.is_none_or(|lead| line.all().any(|w| w == lead))
                && (more.is_empty() || !line.says_anywhere(&more))
        })
    }

    /// Whether a release has the title where it begins, but not the year that would tell which film
    /// of that name it is.
    pub fn lacks_its_year(&self, names: &Names) -> bool {
        let (name, at) = (&names.own, names.own.start(0));
        let end = |t: &Title| Self::end_of(name, at, t);
        let named = |t: &Title| end(t).is_some_and(|end| self.goes_on(name, end, false));
        self.years_fit(name, 0).is_none() && self.titles.iter().any(named)
    }
    /// The names of a release say no more than an add-on needs to list a link: the title that was
    /// asked for or the language of the sound ("Original Audio"), and nothing of a file, a year or an
    /// episode that is another. It is what the add-on takes it for, as nobody else can tell.
    fn says_nothing(&self, names: &Names) -> bool {
        let blank = |file: &Text| (0..file.len()).all(|i| is_blank(file.word(i)));
        if !names.file.is_empty() && !blank(&names.own) {
            return false;
        }
        // (A year is a release's: "Barbie 2023 1080p".)
        let nothing_told = |line: &Text| {
            let dated = (0..line.len()).any(|i| self.year_told(line, i).is_some());
            Told::of(line) == Told::default() && (!dated || self.is_only_title(line))
        };
        let mut lines = names.lines.iter().map(|l| &l.0);
        let Some(first) = lines.next() else {
            return names
                .name
                .lines()
                .all(|line| nothing_told(&Text::new(line)));
        };
        self.is_only_title(first) && lines.all(nothing_told)
    }
    /// Nothing but one of the titles, with its year at most, or what the sound is.
    fn is_only_title(&self, line: &Text) -> bool {
        let at = line.start(0);
        let after = self.title_at(line, at).map(|end| {
            let dated = year_of(line.word(end)).is_some_and(|y| self.year_fits(y));
            end + usize::from(dated)
        });
        let sound = || line.len() > 0 && line.all().all(is_about_sound);
        after == Some(line.len()) || sound()
    }
    /// It goes by a name that is another one's too, and does not say which of them it is.
    fn is_namesake(&self, names: &Names) -> bool {
        let (own, at) = (&names.own, names.own.start(0));
        let mut by = self
            .titles
            .iter()
            .filter(|t| Self::end_of(own, at, t).is_some())
            .peekable();
        let told = |t: &Text| self.years_fit(t, 0) == Some(true);
        self.series()
            && by.peek().is_some()
            && by.all(|t| t.shared)
            && !told(own)
            && !names.torrent().any(told)
            && !(at..own.len()).any(|i| self.is_its_country(own, i) == Some(true))
    }
    /// A season follows the title where a film is asked for: "Perfect Strangers Season 2 Complete".
    fn is_series(&self, name: &Text) -> bool {
        let tells = |at: usize| {
            let mut words = (at..name.len()).map(|i| name.word(i));
            words.any(|w| is_season_name(w) || matches!(w, "series" | "serie"))
                && self.years_fit(name, at) != Some(true)
        };
        self.after_title(name).is_some_and(tells)
    }

    /// Where the words of the titles stand in a label, longest title first: what is left are the
    /// release's tags. A title of several words goes wherever it stands; a single word ("Cam") only
    /// where a name starts (`starts`: the places where one does), so that the same word among the
    /// tags still counts.
    pub fn titles_in(&self, label: &str, starts: &[usize]) -> Vec<std::ops::Range<usize>> {
        let text = Text::new(label);
        let mut taken = vec![false; text.len()];
        let mut out = Vec::new();
        let starts_part = |i: usize| {
            let at = text.words[i].raw.0 as usize;
            let before = i.checked_sub(1).map_or(0, |b| text.words[b].raw.1 as usize);
            let before = &label[before..at];
            i == 0
                || starts.contains(&at)
                || before.contains(['\n', '/', '\\', ']'])
                || before.contains(" - ")
                // An emoji or another mark in front of the name.
                || before.chars().any(|c| !c.is_ascii() && !c.is_alphanumeric())
        };
        let starts_name =
            |i: usize| starts_part(i) || i > 0 && text.word(i - 1) == "the" && starts_part(i - 1);
        let mut titles: Vec<(&[String], &str)> = (self.titles.iter())
            .map(|t| (&t.words[..], &t.whole[..]))
            .chain(self.own_names.iter().map(|n| (&n.words[..], &n.whole[..])))
            .collect();
        titles.sort_by_key(|(words, _)| std::cmp::Reverse(words.len()));
        for (words, whole) in titles {
            let mut i = 0;
            while i < text.len() {
                let here = text.end_of(i, words, whole).map(|end| i..end);
                let free = |here: &std::ops::Range<usize>| !taken[here.clone()].contains(&true);
                let here = here.filter(|here| free(here) && (here.len() > 1 || starts_name(i)));
                if let Some(here) = here {
                    let (first, last) = (text.words[here.start], text.words[here.end - 1]);
                    out.push(first.raw.0 as usize..last.raw.1 as usize);
                    i = here.end;
                    taken[here].fill(true);
                } else {
                    i += 1;
                }
            }
        }
        out.sort_by_key(|r| r.start);
        out
    }

    // -------------------------------------------------------------- the episode

    /// The season some write as a mere number at word `at` after the title, and its episodes:
    /// "Gomorra 5 Ep 1", "[Group] Show 2 - 05", "Overlord IV - 05", "Suburra 3x7".
    fn numbered_season(&self, name: &Text, at: usize) -> Option<(i64, i64, i64)> {
        let word = name.word(at);
        if !self.series() {
            return None;
        }
        if let Some((season, episode)) = short_cross(word) {
            return Some((season, episode, episode));
        }
        let apart = word.starts_with('0') || name.gap(at).contains('-');
        let season = number(word, 2).or_else(|| Self::roman_season(word));
        let season = season.filter(|_| !apart)?;
        let next = name.word(at + 1);
        if is_episode_name(next) {
            let told = Told::of(name);
            let digits = number(word, 2).is_none() || told.in_front == Some(at);
            let (first, last) = told.episode.filter(|_| digits)?;
            return Some((season, first, last));
        }
        let after = numbered(next).filter(|n| !is_no_episode(*n) && number(next, 1).is_none())?;
        (dash(name, at + 1) == Some(false)).then_some((season, after, after))
    }
    /// A season after a title in Roman numerals: "Sword Art Online II".
    fn roman_season(word: &str) -> Option<i64> {
        let at = ROMAN.iter().position(|r| *r == word).filter(|at| *at > 0);
        at.map(|at| at as i64 + 1)
    }
    /// What a name tells, with a season that is a mere number.
    fn told(&self, name: &Text) -> Told {
        let mut told = Told::of(name);
        if !told.tells_season() {
            let after = self.after_title(name);
            if let Some(one) = after.and_then(|at| self.numbered_season(name, at)) {
                told.episode = None;
                told.episodes.push(one);
            }
        }
        told
    }
    /// What a release tells of what was asked for. `pack`: its label has a season's name.
    pub fn read(&self, names: &Names, pack: bool) -> Reading {
        let mut told = self.read_names(names, pack);
        let doubted = matches!(
            told.refused,
            Some(Refused::Title | Refused::Film | Refused::Episode)
        );
        if doubted && self.says_nothing(names) {
            (told.refused, told.unnamed) = (None, true);
        }
        told.namesake = told.refused.is_none() && self.is_namesake(names);
        told
    }
    fn read_names(&self, names: &Names, pack: bool) -> Reading {
        let Some(want) = self.want else {
            let refused = if names.is_episode() || self.is_series(&names.own) {
                Some(Refused::Series)
            } else {
                (!self.is_named_in(names)).then_some(Refused::Title)
            };
            return Reading {
                refused,
                ..Default::default()
            };
        };
        let own = self.told(&names.own);
        let folder = self.told(&Text::new(names.folder));
        let torrent: Vec<Told> = names.torrent().map(|line| self.told(line)).collect();
        let refused = if want.0 != 0 && own.episodes.is_empty() && self.is_extra(names) {
            Some(Refused::Extra)
        } else if self.is_other_episode(names, &own, &folder, &torrent, want) {
            Some(Refused::Episode)
        } else if !pack && self.is_film(names, &own, &folder, &torrent) {
            Some(Refused::Film)
        } else {
            (!self.is_named_in(names)).then_some(Refused::Title)
        };
        let (several, episodes) = self.spread(names, &own, &torrent, want.0);
        Reading {
            refused,
            several,
            episodes,
            ..Default::default()
        }
    }
    /// The second part of a season goes on where the first ended, and no catalogue says where that
    /// was ("Season 3 Part 2" begins with S03E13). What was offered for the episode tells: the number
    /// most of the files have, else the lowest.
    pub fn place_part<'n>(&mut self, offered: impl Iterator<Item = &'n Names<'n>>) {
        let Some((season, want)) = self.want.filter(|_| self.part.is_some()) else {
            return;
        };
        let mut told: std::collections::BTreeMap<i64, usize> = Default::default();
        for names in offered {
            let own = self.told(&names.own);
            let one = |(s, first, last): &(i64, i64, i64)| *s == season && first == last;
            for (_, n, _) in own.episodes.iter().filter(|e| one(e) && e.1 > want) {
                *told.entry(*n).or_default() += 1;
            }
        }
        let most = told
            .iter()
            .max_by_key(|(n, files)| (**files, std::cmp::Reverse(**n)));
        self.part_number = most.map(|(n, _)| *n);
    }
    /// Whether a number is the one of the episode asked for. `season`: its season is told, and it is
    /// this one. Then it counts from its first episode, or on from the show's (anime).
    fn is_number(&self, n: i64, season: bool) -> bool {
        let Some((want_season, want)) = self.want else {
            return false;
        };
        let before = self.before(want_season);
        if let Some(before) = before.filter(|_| !season) {
            return n == before + want;
        }
        if self.part.is_some() {
            let known = self.part_number.filter(|_| season);
            return known.map_or(n > want, |its| n == its);
        }
        let beyond = self.count(want_season).is_some_and(|episodes| n > episodes);
        let on = match before {
            Some(before) => before > 0 && n == before + want,
            // (A catalogue of seasons does not say how many episodes came before.)
            None => self.anime,
        };
        n == want || beyond && on
    }
    fn is_the_one(&self, (season, first, last): &(i64, i64, i64)) -> bool {
        let Some((want_season, want)) = self.want else {
            return false;
        };
        let one = first == last && self.counts_on;
        if want_season != *season {
            // "One.Piece.S01E1085": more than that season has, so it is the show's.
            let beyond = self
                .count(*season)
                .is_some_and(|episodes| *first > episodes);
            return one
                && beyond
                && self.is_number(*first, false)
                && self.before(want_season).is_some();
        }
        if self.part.is_some() {
            return (self.part_number).map_or(*last > want, |its| (*first..=*last).contains(&its));
        }
        (*first..=*last).contains(&want) || one && self.is_number(*first, true)
    }
    /// The number a file goes by without its season: "Ep 01", "Show - 01v2", "01. Pilot".
    fn numbers_in(&self, names: &Names, told: &Told) -> Option<(i64, i64)> {
        let own = &names.own;
        let after_title = || {
            let at = self.after_title(own)?;
            // ("Show (2023) - 01", but "Daily.Show.2024.05.12" is the day it was on the air.)
            let year = usize::from(year_of(own.word(at)).is_some());
            self.numbers_at(own, at + year)
                .filter(|_| !is_date(own, at))
        };
        let in_front = || {
            let at = own.start(0);
            let n = self
                .number_of(own.word(at))
                .filter(|_| self.title_at(own, at).is_none())?;
            (own.len() > at + 1).then_some((n, n))
        };
        let anywhere = || bare_number(names.file, self.counts_on).map(|n| (n, n));
        (told.episode)
            .or_else(after_title)
            .or_else(in_front)
            .or_else(anywhere)
    }
    /// What the file itself tells comes first, then its folder, then the torrent's name.
    fn is_other_episode(
        &self,
        names: &Names,
        own: &Told,
        folder: &Told,
        torrent: &[Told],
        want: (i64, i64),
    ) -> bool {
        if !own.episodes.is_empty() && !own.episodes.iter().any(|e| self.is_the_one(e)) {
            return true;
        }
        // Another episode's name, and not this one's. (Seasons are not divided alike everywhere:
        // the first of the second is a third's in "Money.Heist.S02E01.We.re.Back".)
        let text = &names.own;
        let its_name = self.has_own_name(text, false);
        if !its_name && self.names_another(text) {
            return true;
        }
        if !own.episodes.is_empty() {
            return false;
        }
        let nearest = [own, folder].into_iter().find(|t| t.tells_season());
        let told = || torrent.iter().filter(|t| t.tells_season());
        let other_season = match nearest {
            Some(near) => !near.has_season(want.0),
            None => told().next().is_some() && !told().any(|t| t.has_season(want.0)),
        };
        // "Gomorra Ep 1 (2021)": that year another season was on the air.
        if other_season || nearest.is_none() && self.years_fit(text, 1) == Some(false) {
            return true;
        }
        let Some((first, last)) = self.numbers_in(names, own) else {
            // Not a word of the episode: then the torrent has to be the one's.
            let of_one = |t: &&Told| t.episode.is_some() || !t.episodes.is_empty();
            let is_it = |t: &Told| {
                let number = |(a, b): (i64, i64)| (a..=b).contains(&want.1);
                // ("Shameless S10 S03E05": the add-on's entry for the tenth season, asked for this.)
                let mut seasons = t.seasons.iter().peekable();
                let other =
                    seasons.peek().is_some() && !seasons.any(|(a, b)| (*a..=*b).contains(&want.0));
                !other && t.episodes.iter().any(|e| self.is_the_one(e))
                    || t.episode.is_some_and(number)
            };
            let told = torrent.iter().filter(of_one);
            return match told.clone().next() {
                Some(_) => !told.into_iter().any(is_it),
                None => {
                    !names.file.is_empty() && !own.tells_season() && !its_name && !self.names(text)
                }
            };
        };
        // "201 - The Dundies"
        if first == last && (first / 100, first % 100) == want {
            return false;
        }
        let years = |t: &Text| {
            let years = || t.all().filter_map(year_of);
            let first = |y: i32| self.years.iter().any(|w| (w - y).abs() <= 1);
            years().any(|y| self.is_seasons_year(y)) && !years().any(first)
        };
        let season = match nearest {
            Some(near) => near.has_only(want.0),
            None if told().next().is_some() => told().all(|t| t.has_only(want.0)),
            // "Gomorra Stagione Finale Ep 1 (2021)", "Ep 01 - Live Free or Die"
            None => years(text) || names.torrent().any(years) || self.has_own_name(text, true),
        };
        // ("Season 3 Part 2 - 01": it counts from there.)
        let of_part = |i: usize| {
            let said = matches!(text.word(i), "part" | "cour" | "pt");
            said && self.part.is_some() && numeral(text.word(i + 1), "part", false) == self.part
        };
        let of_part = (0..text.len()).any(of_part);
        let fits = (first..=last).any(|n| match of_part {
            true => n == want.1,
            false => self.is_number(n, season),
        });
        // One number for several seasons may be that of any, unless the file goes by the title and
        // counts on, or by the episode's name.
        let several = !season && (nearest.is_some() || told().next().is_some());
        !fits || several && !its_name && !self.names(text)
    }
    /// It has the name of one of the other episodes.
    fn names_another(&self, text: &Text) -> bool {
        (0..text.len()).any(|i| {
            let first = text.word(i).chars().next();
            let alike = first.and_then(|first| self.other_names.get(&first));
            alike.is_some_and(|names| names.iter().any(|n| text.name_end(i, n).is_some()))
        })
    }
    /// It is obviously a film where an episode is wanted: a year in its name, and no word of a
    /// season, an episode or the day it was on the air.
    fn is_film(&self, names: &Names, own: &Told, folder: &Told, torrent: &[Told]) -> bool {
        let nothing = |t: &Told| *t == Told::default();
        names.own.all().any(|w| year_of(w).is_some())
            && [own, folder].into_iter().chain(torrent).all(nothing)
            && nothing(&Told::of(&Text::new(names.name)))
            && self.numbers_in(names, own).is_none()
            && !(0..names.own.len()).any(|i| is_date(&names.own, i))
            && !self.has_own_name(&names.own, false)
    }
    /// An interview, a webisode, the music, the film: what comes along with a season.
    fn is_extra(&self, names: &Names) -> bool {
        // (Unless that is what it is called: "Extras", "The Christmas Special".)
        let own = |w: &str| {
            let titles = self.titles.iter().map(|t| &t.words);
            titles.flatten().chain(self.own_words()).any(|t| t == w)
        };
        let told = |t: &Text| {
            (0..t.len()).any(|i| is_extra_word(t, i) && !is_added(t, i) && !own(t.word(i)))
        };
        told(&names.own) || told(&Text::new(base_name(names.folder)))
    }
    /// For how many episodes the size of a torrent counts, and whether it says it has several.
    fn spread(
        &self,
        names: &Names,
        own: &Told,
        torrent: &[Told],
        season: i64,
    ) -> (bool, Option<i64>) {
        let tells = |t: &Told| t.tells_season() || t.episode.is_some();
        let mut told: Vec<&Told> = torrent.iter().filter(|t| tells(t)).collect();
        // A torrent's name without a season has them all: "Game of Thrones Complete 4K".
        let all = told.is_empty() && names.torrent().any(|line| self.names(line));
        if told.is_empty() && !all {
            told.push(own);
        }
        let spans = told.iter().flat_map(|t| {
            let tagged = t.episodes.iter().map(|(_, a, b)| b - a + 1);
            tagged.chain(t.episode.map(|(a, b)| b - a + 1))
        });
        if let Some(n) = spans.max().filter(|n| *n > 1) {
            return (true, Some(n));
        }
        let ranges = told.iter().flat_map(|t| &t.seasons);
        let mut seasons: BTreeSet<i64> = ranges.flat_map(|(a, b)| *a..=*b).collect();
        if seasons.is_empty() && !all && !own.episodes.is_empty() {
            // Its file tells the season, nothing tells of the torrent.
            seasons.insert(season);
        }
        let episodes: i64 = if seasons.is_empty() {
            self.seasons.iter().map(|s| s.1).sum()
        } else {
            let known = |s: i64| self.count(s).or(self.count(season));
            let seasons = seasons.into_iter().filter(|s| *s > 0);
            seasons.filter_map(known).sum()
        };
        (false, Some(episodes).filter(|n| *n > 0))
    }
}

/// A word of a file's name that says nothing of what is in it: "master.m3u8", "video.mp4".
fn is_blank(word: &str) -> bool {
    matches!(
        word,
        "video"
            | "movie"
            | "film"
            | "stream"
            | "index"
            | "master"
            | "main"
            | "playlist"
            | "manifest"
            | "play"
            | "media"
            | "hls"
            | "dash"
            | "m3u8"
            | "mpd"
    ) || is_video_ending(word)
        || is_release_word(word) && !tells_episode(word)
}
/// A word of a link's sound, or of who may hear it: "Original Audio [FREE]", "Áudio Português",
/// "Türkçe Ses", "Audio Castellano + Subs".
fn is_about_sound(word: &str) -> bool {
    matches!(
        word,
        "audio"
            | "original"
            | "originale"
            | "sound"
            | "ses"
            | "dub"
            | "dubbed"
            | "dublado"
            | "doblado"
            | "doppiato"
            | "sub"
            | "subs"
            | "subbed"
            | "subtitles"
            | "legendado"
            | "subtitulado"
            | "and"
            | "free"
            | "trial"
            | "portugues"
            | "turkce"
            | "espanol"
            | "deutsch"
            | "polski"
    ) || crate::addons::is_language_word(word)
}
/// What word `i` of a name says is none of the episodes: "Extras", "OVA", "NCOP1", "Movie".
fn is_extra_word(name: &Text, i: usize) -> bool {
    let word = name.word(i);
    // An opening without its names, a special: "OP01", "SP1".
    let clip = || {
        let after = ["ncop", "nced", "op", "ed", "sp", "pv"]
            .iter()
            .find_map(|c| word.strip_prefix(c));
        after.and_then(numbered).is_some_and(|n| n < 100)
    };
    match word {
        "extra" | "extras" | "interview" | "interviews" | "webisode" | "webisodes" | "minisode"
        | "minisodes" | "minsodes" | "soundtrack" | "soundtracks" | "ost" | "blooper"
        | "bloopers" | "featurette" | "featurettes" | "bonus" | "ova" | "ovas" | "oad" | "oads"
        | "oav" | "oavs" | "ncop" | "nced" | "creditless" | "specials" => true,
        "special" => name.word(i + 1) != "edition",
        "movie" | "movies" | "film" | "films" => i > 0,
        "op" => name.word(i + 1) == "ed",
        "inside" => name.word(i + 1) == "the" && name.word(i + 2).starts_with("episode"),
        _ => clip(),
    }
}
/// It comes with the rest: "S01-S04 + OVA", "Complete with Extras".
fn is_added(name: &Text, i: usize) -> bool {
    let before = i.checked_sub(1).map_or("", |b| name.word(b));
    name.gap(i).contains(['+', '&', ','])
        || matches!(
            before,
            "and" | "with" | "plus" | "e" | "con" | "incl" | "including"
        )
}

/// Why a release is not what was asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refused {
    /// It has another title, or none.
    Title,
    /// An episode, where a film is asked for.
    Series,
    /// A film, where an episode is.
    Film,
    /// Another episode, or another season's.
    Episode,
    /// No episode at all, but what came along with them.
    Extra,
}
/// What a release tells of what was asked for.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Reading {
    pub refused: Option<Refused>,
    /// Nothing says that it is it, nor that it is not: see [`Asked::says_nothing`].
    pub unnamed: bool,
    /// Another series has this name too, and nothing says which of them it is.
    pub namesake: bool,
    /// Its name is that of several episodes.
    pub several: bool,
    /// For how many episodes the size of the whole counts, where that is known.
    pub episodes: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A release as add-ons offer it: its file, and what they write about it.
    fn release(file: &str, about: &str) -> Source {
        let hints = json!({ "filename": file });
        source_of(
            "Test",
            &json!({"title": about, "url": "https://x/y", "behaviorHints": hints}),
        )
    }
    fn read(ctx: &AutoplayContext, file: &str, about: &str) -> Reading {
        let s = release(file, about);
        Asked::new(ctx).read(&Names::of(&s), s.pack)
    }
    #[track_caller]
    fn takes(ctx: &AutoplayContext, releases: &[(&str, &str)]) {
        for (file, about) in releases {
            let told = read(ctx, file, about);
            assert_eq!(told.refused, None, "{file} | {about}");
        }
    }
    #[track_caller]
    fn refuses(ctx: &AutoplayContext, why: Refused, releases: &[(&str, &str)]) {
        for (file, about) in releases {
            let told = read(ctx, file, about);
            assert_eq!(told.refused, Some(why), "{file} | {about}");
        }
    }
    fn film(titles: &[&str], year: i32, other_year: Option<i32>) -> AutoplayContext {
        AutoplayContext {
            titles: titles.iter().map(|t| t.to_string()).collect(),
            year: Some(year),
            other_years: other_year.into_iter().collect(),
            strict_title: true,
            ..Default::default()
        }
    }
    /// An episode of a series whose seasons have so many episodes, on the air in these years.
    fn show(
        titles: &[&str],
        want: (i64, i64),
        name: &str,
        seasons: &[(usize, i32)],
        country: &str,
    ) -> AutoplayContext {
        let mut ctx = film(titles, seasons[0].1, None);
        let mut episodes = Vec::new();
        for (i, (count, year)) in seasons.iter().enumerate() {
            for number in 1..=*count as i64 {
                let one = (i as i64 + 1, number) == want;
                episodes.push(Episode {
                    season: i as i64 + 1,
                    number,
                    title: if one {
                        name.to_owned()
                    } else {
                        format!("Episode {number}")
                    },
                    released: format!("{year}-03-01T00:00:00.000Z"),
                    original_title: String::new(),
                    id: String::new(),
                    thumbnail: String::new(),
                    overview: String::new(),
                });
            }
        }
        ctx.episode_code = Some(want);
        ctx.country = country.into();
        ctx.original_language = Some("english".into());
        ctx.add_episodes(&episodes, want);
        ctx
    }
    fn breaking_bad(want: (i64, i64), name: &str) -> AutoplayContext {
        let seasons = [(7, 2008), (13, 2009), (13, 2010), (13, 2011), (16, 2012)];
        show(&["Breaking Bad"], want, name, &seasons, "United States")
    }
    fn gomorrah(want: (i64, i64)) -> AutoplayContext {
        let seasons = [(12, 2014), (12, 2016), (12, 2017), (12, 2019), (10, 2021)];
        show(
            &["Gomorrah", "Gomorra - La serie"],
            want,
            "My Life",
            &seasons,
            "Italy",
        )
    }

    #[test]
    fn a_name_tells_its_season_and_episode() {
        let told = |name: &str| Told::of(&Text::new(name));
        for (name, episode) in [
            ("Show.S01E02.1080p", (1, 2, 2)),
            ("Show.S01E02v2.1080p", (1, 2, 2)),
            ("Show - 1x02-03 - Name", (1, 2, 3)),
            ("Show S01E01-E05", (1, 1, 5)),
            ("Show S01 Episodes 01-07", (1, 1, 7)),
            ("Show.Season.1.Episode.02.Pilot", (1, 2, 2)),
            ("Show S02 - 01 [1080p]", (2, 1, 1)),
            ("Show S02 - 01~12 [1080p]", (2, 1, 12)),
            ("Show S05 01", (5, 1, 1)),
            ("Friends.s04.12.1997.BDRip", (4, 12, 12)),
            ("Show [Cap.205]", (2, 5, 5)),
        ] {
            assert_eq!(told(name).episodes, [episode], "{name}");
        }
        for (name, seasons) in [
            ("Show S01-S05 1080p", (1, 5)),
            ("Show (S1-10E1-234 of 234)", (1, 10)),
            ("Show Seasons 1 to 3 Complete", (1, 3)),
            ("Show Season 1,2,3 720p", (1, 3)),
            ("Show (Season 1+2+3+4 {Part 1})", (1, 4)),
            ("Show Season Two", (2, 2)),
            ("Show Seconda Stagione Completa", (2, 2)),
            ("Show - 5a Stagione", (5, 5)),
            ("Show 2nd Season", (2, 2)),
            ("Show All 5 Seasons", (1, 5)),
            ("Show.S01.10.bit.x265", (1, 1)),
            ("Show S01 264", (1, 1)),
        ] {
            assert_eq!(told(name).seasons, [seasons], "{name}");
            assert!(told(name).episodes.is_empty(), "{name}");
        }
        for (name, episode) in [
            ("Ep 01 - Pilot", (1, 1)),
            ("Show Ep 1 - 2 (2021)", (1, 2)),
            ("Show - 3a puntata", (3, 3)),
            ("Show (01 сер.)", (1, 1)),
        ] {
            assert_eq!(told(name).episode, Some(episode), "{name}");
        }
        let both = told("Show 1 сезон 2 серия");
        assert_eq!((both.seasons, both.episode), (vec![(1, 1)], Some((2, 2))));
        assert_eq!(told("Movie.2019.2160p.DDP5.1.x265"), Told::default());
    }

    #[test]
    fn a_film_goes_by_its_first_year_too() {
        // (Cinemeta has the year of the American premiere.)
        let ctx = film(
            &["Cinema Paradiso", "Nuovo Cinema Paradiso"],
            1990,
            Some(1988),
        );
        takes(
            &ctx,
            &[
                (
                    "Nuovo.Cinema.Paradiso.1988.iTALiAN.1080p.BluRay.x264.mkv",
                    "",
                ),
                (
                    "Cinema.Paradiso.1988.Directors.Cut.2160p.UHD.BluRay.mkv",
                    "",
                ),
                ("Cinema Paradiso (1990) 1080p.mkv", ""),
            ],
        );
        let one = film(&["Cinema Paradiso", "Nuovo Cinema Paradiso"], 1990, None);
        refuses(
            &one,
            Refused::Title,
            &[("Nuovo.Cinema.Paradiso.1988.1080p.BluRay.x264.mkv", "")],
        );
    }

    #[test]
    fn a_film_is_found_however_its_name_is_written() {
        let titles = ["The Godfather", "Il Padrino"];
        takes(
            &film(&titles, 1972, None),
            &[
                ("Il Padrino 1 - The Godfather AC3 5.1 ITA.ENG 1080p H265 (1972) Sp33dy.mkv", ""),
                ("01_The_Godfather_1972_BDRipAI_1080p.mkv", ""),
                ("Крестный отец (The Godfather) 1972.mkv", ""),
                ("Крёстный отец / The Godfather / Il padrino (Коппола) [1972, BDRip 1080p]", ""),
                ("【高清影视之家发布 www.site.com】教父[中文字幕].The.Godfather.1972.BluRay.2160p", ""),
            ],
        );
        refuses(
            &film(&titles, 1972, None),
            Refused::Title,
            &[
                (
                    "Il Padrino 3 - The Godfather AC3 5.1 ITA.ENG 1080p H265 (1990).mkv",
                    "",
                ),
                ("The.Godfather.Part.II.1974.1080p.BluRay.mkv", ""),
                ("03_The_Godfather_1990_BDRipAI_1080p.mkv", ""),
                // Its tags come first, and the year after them is another film's.
                ("The.Godfather.REMASTERED.1990.1080p.BluRay.mkv", ""),
            ],
        );
        takes(
            &film(&["Life Is Beautiful", "La vita è bella"], 1997, None),
            &[
                (
                    "L4 V1t4 E' B3ll4 1080p H264 Ita Ac3 DTS 5.1 Sub Ita Eng.mkv",
                    "",
                ),
                (
                    "La vita è bella - Life is beautiful - VERSIONE PRE-OSCAR (1997 Ita) [1080p]",
                    "",
                ),
            ],
        );
        takes(
            &film(&["Spirited Away", "La città incantata"], 2003, Some(2001)),
            &[
                (
                    "Spirited.Away.A.K.A.Sen.to.Chihiro.no.kamikakushi.2001.1080p.BluRay.mkv",
                    "",
                ),
                (
                    "Spirited.Away: La Citt Incantata 2001 BluRay 1080p Ita Eng X265",
                    "",
                ),
                (
                    "[Group]_Spirited_Away_(1920x1038_Blu-ray_FLAC)_[92372194].mkv",
                    "",
                ),
                (
                    "千と千尋の神隠し.Spirited.Away.2001.BluRay.1080p.HEVC.mkv",
                    "",
                ),
            ],
        );
        takes(
            &film(&["Oppenheimer"], 2023, None),
            &[
                ("Oppenheimer2023 UHD BluRay 2160p DV HEVC HDR10+ x265", ""),
                ("fulcrum-oppenheimer.2023.2160p.uhd.remux.mkv", ""),
                ("www.Site.com   -Oppenheimer2023 1080p x265", ""),
            ],
        );
        takes(
            &film(&["Hero"], 2004, Some(2002)),
            &[
                (
                    "Hero - Special Edition Miramax (2002) 1080p H265 ita eng AC3 5.1.mkv",
                    "",
                ),
                ("Ying xiong AKA Hero 2002 Directors Cut.mkv", ""),
            ],
        );
        refuses(
            &film(&["Star Wars"], 1977, None),
            Refused::Title,
            &[("Star.Wars.1977-2019.2160p.UHD.BluRay.x265", "")],
        );
        takes(
            &film(&["[REC]"], 2007, None),
            &[("REC.2007.1080p.BluRay.mkv", "")],
        );
        refuses(
            &film(&["[REC]"], 2007, None),
            Refused::Title,
            &[("Something.Else.2007.1080p.BluRay.mkv", "")],
        );
    }

    #[test]
    fn a_slip_in_a_films_name_does_not_hide_it() {
        let titles = [
            "The Good, the Bad and the Ugly",
            "Il buono, il brutto, il cattivo",
        ];
        let ugly = film(&titles, 1966, None);
        takes(
            &ugly,
            &[
                (
                    "The.Good.the.Bad.and.the.Ungly.1966.EXTENDED.2160p.WEBDL.x265.mkv",
                    "",
                ),
                (
                    "The.Good.The.Bad.and.The.Ugly.EXT.1966.Bluray.1080p.x264.mkv",
                    "",
                ),
                (
                    "03 The Good The Bad And The Ugly - Restored 1966 1080p.mp4",
                    "",
                ),
            ],
        );
        refuses(
            &ugly,
            Refused::Title,
            &[
                // Two slips are another name, and one alone says nothing without the year.
                ("The.Good.the.Bat.and.the.Ungly.1966.1080p.mkv", ""),
                ("The.Good.the.Bad.and.the.Ungly.1080p.BluRay.mkv", ""),
                ("The.Good.the.Bad.and.the.Ungly.2008.1080p.BluRay.mkv", ""),
            ],
        );
        // One letter makes a short title another one.
        refuses(
            &film(&["The Ring"], 2002, None),
            Refused::Title,
            &[("The.King.2002.1080p.BluRay.mkv", "")],
        );
        takes(
            &film(&["Amélie", "Il favoloso mondo di Amélie"], 2001, None),
            &[
                ("Il Favoloso Mondo di AmÃ©lie (2001) Ita Ac3 1080p", ""),
                ("Il.Favoloso.Mondo.di.Amelie.HDmux.1080p.x264.ITA.mkv", ""),
                ("Amelie.2001.1080p.BluRay.mkv", ""),
            ],
        );
        takes(
            &film(&["Seven Samurai", "I sette samurai"], 1954, None),
            &[
                ("7_samurai_1954.mkv", ""),
                ("I.7.Samurai.1954.iTALiAN.1080p.mkv", ""),
                (
                    "Seven.Samurai.1954.Restored.(Criterion).Bluray.1080p.mkv",
                    "",
                ),
            ],
        );
    }

    #[test]
    fn a_film_with_a_namesake_takes_the_year() {
        let mut ctx = film(&["Dune"], 2021, None);
        ctx.shared_titles = vec!["Dune".into()];
        takes(
            &ctx,
            &[
                ("Dune.2021.1080p.BluRay.x264.mkv", ""),
                ("Dune.Part.One.2021.2160p.UHD.BluRay.mkv", ""),
                ("[2021] Dune [4K.2160p.HEVC.10bit.HMAX.Ita.sub].mkv", ""),
                ("Dune BD1080.mkv", "Dune (2021) [BluRay 1080p][Castellano]"),
            ],
        );
        let undated = [
            ("Dune [BluRay 1080p][AC3 5.1 Castellano].mkv", ""),
            ("Dune.1080p.BluRay.x264.mkv", ""),
        ];
        refuses(&ctx, Refused::Title, &undated);
        // (Its length may still tell that it is this one, unlike a sequel's or an older one's.)
        let lacks = |file: &str| {
            let s = release(file, "");
            Asked::new(&ctx).lacks_its_year(&Names::of(&s))
        };
        assert!(undated.iter().all(|(file, _)| lacks(file)));
        assert!(!lacks("Dune.1984.1080p.BluRay.x264.mkv"));
        assert!(!lacks("Dune.Prophecy.1080p.WEB.mkv"));
        assert!(!lacks("Children.of.Dune.1080p.WEB.mkv"));
        // Everyone calls a series what is on the screen.
        let mut ctx = show(
            &["Shameless"],
            (3, 5),
            "",
            &[(12, 2011); 3],
            "United States",
        );
        ctx.shared_titles = vec!["Shameless".into()];
        takes(&ctx, &[("Shameless.S03E05.1080p.BluRay.mkv", "")]);
    }

    #[test]
    fn a_series_is_no_film() {
        refuses(
            &film(&["Perfect Strangers"], 2016, None),
            Refused::Series,
            &[
                ("Perfect Strangers Season 2 Complete WEB x264", ""),
                ("Perfect Strangers (Complete TV series in MP4 format.)", ""),
                ("Perfect.Strangers.S02E01.1080p.mkv", ""),
            ],
        );
        takes(
            &film(&["Open Season 2"], 2008, None),
            &[("Open.Season.2.2008.1080p.BluRay.mkv", "")],
        );
        // Some who name anime call a film a first season.
        takes(
            &film(&["Your Name.", "Kimi no Na wa"], 2016, None),
            &[(
                "[Group] Kimi no Na Wa. S01 (Your Name.) 2016 [BD 2160p].mkv",
                "",
            )],
        );
    }

    #[test]
    fn a_name_that_is_anothers_too_takes_the_year() {
        let titles = ["The Fast and the Furious", "Fast and Furious"];
        let mut ctx = film(&titles, 2001, None);
        ctx.shared_titles = vec!["Fast and Furious".into()];
        takes(
            &ctx,
            &[
                ("The.Fast.and.the.Furious.1080p.BluRay.mkv", ""),
                ("Fast.and.Furious.2001.iTALiAN.1080p.BluRay.mkv", ""),
                ("Fast & Furious (2001) 1080p H265.mkv", ""),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                ("Fast.and.Furious.1080p.BluRay.mkv", ""),
                ("Fast.and.Furious.2009.1080p.BluRay.mkv", ""),
            ],
        );
        let titles = ["Castlevania: Nocturne", "Castlevania"];
        let mut ctx = show(&titles, (1, 1), "", &[(8, 2023)], "United States");
        ctx.shared_titles = vec!["Castlevania".into()];
        takes(
            &ctx,
            &[
                ("Castlevania.Nocturne.S01E01.1080p.mkv", ""),
                ("Castlevania (2023) S01E01 1080p.mkv", ""),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                ("Castlevania.S01E01.1080p.mkv", ""),
                ("Castlevania.Episode.01.1080p.mkv", ""),
                ("Castlevania.2017.S01E01.1080p.mkv", ""),
            ],
        );
    }

    #[test]
    fn apostrophes_are_written_in_every_way() {
        for file in [
            "Oceans.Eleven.2001.1080p.mkv",
            "Ocean's Eleven (2001) 1080p.mkv",
            "Ocean.s.Eleven.2001.1080p.mkv",
            "Ocean’s 11 (2001) 1080p.mkv",
        ] {
            takes(&film(&["Ocean's Eleven"], 2001, None), &[(file, "")]);
        }
        let titles = ["Attack on Titan", "L'attacco dei giganti"];
        let ctx = show(&titles, (1, 1), "", &[(25, 2013)], "Japan");
        takes(
            &ctx,
            &[
                ("L'attacco.dei.giganti.S01E01.1080p.mkv", ""),
                ("L.Attacco.Dei.Giganti.S01E01.1080p.mkv", ""),
            ],
        );
    }

    #[test]
    fn a_film_goes_by_what_its_title_begins_with() {
        let titles = ["The Intouchables", "Quasi amici - Intouchables"];
        let ctx = film(&titles, 2011, None);
        takes(
            &ctx,
            &[
                ("Quasi amici (2011) 1080p H265 ITA FRE.mkv", ""),
                ("Quasi.Amici.Intouchables.2011.1080p.BluRay.mkv", ""),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                // Not without its very year: the others of a series begin so too.
                ("Quasi amici 1080p ITA.mkv", ""),
                ("Quasi amici (2012) 1080p ITA.mkv", ""),
            ],
        );
    }

    #[test]
    fn a_file_plays_only_as_the_episode_it_is() {
        let first = breaking_bad((1, 1), "Pilot");
        let pack = "Breaking Bad [S01-05] (2008-2013) BDRip-HEVC 1080p";
        takes(
            &first,
            &[
                ("Breaking.Bad.S01E01.1080p.BluRay.mkv", ""),
                ("[S01.E01] Breaking Bad - Pilot.mp4", ""),
                (
                    "Ep 01 - Pilot - Questione di Chimica.mkv",
                    "Breaking Bad S01 Complete - 1080p",
                ),
                ("01. Pilot.mkv", "Breaking Bad [S01] (2008) BDRip 1080p"),
                ("101 Pilot.mkv", pack),
                ("Breaking.Bad.S01-S05.COMPLETE.1080p.BluRay.x265", ""),
                ("master.m3u8", "Breaking Bad S01E01\nWeb"),
            ],
        );
        refuses(
            &first,
            Refused::Episode,
            &[
                (
                    "Breaking.Bad.S01E04.1080p.BluRay.mkv",
                    "Breaking Bad S01E01 1080p",
                ),
                // The first of any season.
                ("01. Live Free or Die.mkv", pack),
                // The first of the fifth.
                (
                    "Ep 01 - Live Free or Die.mkv",
                    "Breaking Bad S05 Complete 1080p",
                ),
                // Nothing says which one it is.
                (
                    "00002.m2ts",
                    "Breaking Bad S01 UHD BluRay 2160p HEVC DTS-HD MA 5.1",
                ),
                ("file_2", pack),
                // One of a season, without a file's name.
                ("", "Breaking.Bad.S01E05.1080p.BluRay"),
                // An entry for another season, asked for this episode.
                ("80da52722ee7de7a.mp4", "Breaking Bad S2 S01E01"),
            ],
        );
        refuses(
            &first,
            Refused::Extra,
            &[
                (
                    "Breaking Bad - S01 Extra - Screen Tests.m4v",
                    "Breaking Bad Season 1 (2160p)",
                ),
                ("Breaking.Bad.S01.BONUS.VOSTFR.1080p.BluRay.x264", ""),
            ],
        );
        refuses(
            &first,
            Refused::Title,
            &[(
                "Talking Bad S01E01 HDTV x264.mp4",
                "Breaking Bad Season 1,2,3,4,5+Extras 720p Bluray",
            )],
        );
        let fifth = breaking_bad((5, 1), "Live Free or Die");
        takes(
            &fifth,
            &[
                ("Ep 01 - Live Free or Die - Vivi Libero o Muori.mkv", ""),
                ("501 Live Free or Die.mkv", pack),
                ("S05E01 - Live Free or Die.mkv", ""),
            ],
        );
    }

    #[test]
    fn an_episode_goes_by_its_name_in_either_language() {
        // The interface is in Italian: the names of the episodes are too, and files have either.
        let seasons = [(10, 2011), (10, 2012), (10, 2013)];
        let titles = ["Game of Thrones", "Il Trono di Spade"];
        let mut ctx = show(
            &titles,
            (3, 9),
            "Le piogge di Castamere",
            &seasons,
            "United States",
        );
        ctx.episode_titles.push("The Rains of Castamere".into());
        ctx.other_episodes.push("La guardia della notte".into());
        takes(
            &ctx,
            &[
                ("S03E09 - The Rains of Castamere.mkv", ""),
                ("3x09. Le piogge di Castamere.mkv", ""),
                (
                    "Trono.Di.Spade.S03E09.Le.Piogge.Di.Castamere.BDMux.1080p.mkv",
                    "",
                ),
            ],
        );
        refuses(
            &ctx,
            Refused::Episode,
            &[(
                "Il.Trono.di.Spade.S03E09.La.guardia.della.notte.1080p.mkv",
                "",
            )],
        );
        // Which show this is nobody says.
        refuses(&ctx, Refused::Title, &[("S03E09.mkv", "")]);
    }

    #[test]
    fn a_shows_name_may_come_with_its_network_or_in_initials() {
        let titles = ["House of the Dragon"];
        let ctx = show(
            &titles,
            (1, 5),
            "We Light the Way",
            &[(10, 2022), (8, 2024)],
            "United States",
        );
        takes(
            &ctx,
            &[
                ("House Of The Dragon HBO S01 EP05 1080p BluRay x265.mkv", ""),
                ("HoD.1x05.We.Light.the.Way.2160p.BluRay.UHD.DV.Remux.mkv", ""),
                (
                    "Дом Дракона / House of the Dragon / Сезон: 1 / Серии: 1-10 из 10 [2022, WEB-DL 1080p]",
                    "",
                ),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                // Initials alone may be any show's.
                ("HoD.1x05.2160p.BluRay.mkv", ""),
                ("House of the Dead HBO S01E05.mkv", ""),
            ],
        );
    }

    #[test]
    fn a_season_is_told_by_a_number_or_by_its_year() {
        let last = "Gomorra Stagione Finale Ep 1 - 2 (2021) FullHD 1080p.H264 Ita AC3 5.1";
        let file = "Gomorra 5 Ep 1 (2021) FullHD 1080p.H264 Ita AC3 5.1 Sub Ita.mkv";
        takes(
            &gomorrah((5, 1)),
            &[
                (file, last),
                (file, ""),
                ("Gomorra Stagione Finale Ep 1 (2021) 1080p.mkv", ""),
                ("Gomorra Ep 01 1080p.mkv", last),
                ("Gomorra.La.Serie.S05E01.1080p.mkv", ""),
            ],
        );
        refuses(
            &gomorrah((1, 1)),
            Refused::Episode,
            &[
                (file, last),
                ("Gomorra Ep 1 (2021) 1080p.mkv", last),
                ("Gomorra 2 - 01.mkv", ""),
            ],
        );
        takes(&gomorrah((1, 1)), &[("Gomorra Ep 01 (2014) 1080p.mkv", "")]);
        assert_eq!(read(&gomorrah((5, 1)), file, last).episodes, Some(2));
    }

    #[test]
    fn another_countrys_version_is_another_show() {
        let seasons = [(6, 2005), (22, 2005)];
        let ctx = show(
            &["The Office"],
            (2, 1),
            "The Dundies",
            &seasons,
            "United States",
        );
        takes(
            &ctx,
            &[
                ("The.Office.US.S02E01.1080p.BluRay.mkv", ""),
                ("The.Office.U.S.S02E01.The.Dundies.1080p.mkv", ""),
                ("The Office (US) (2005) S02E01 1080p.mkv", ""),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                (
                    "The.Office.UK.S02E01.1080p.WEBRip.x265.mp4",
                    "The.Office.UK.S02.1080p",
                ),
                ("The.Office.PL.S02E01.1080p.mkv", ""),
                ("The.Office.2001.S02E01.1080p.mkv", ""),
                ("the.office.movers.s02e01.1080p.web.h264.mkv", ""),
            ],
        );
    }

    #[test]
    fn a_featurette_or_a_spin_off_is_no_episode() {
        let ctx = show(
            &["Chernobyl"],
            (1, 2),
            "Please Remain Calm",
            &[(5, 2019)],
            "United Kingdom",
        );
        takes(
            &ctx,
            &[
                (
                    "Chernobyl.02 Please.Remain.Calm.2019.ITA.ENG.UHDrip.HDR.HEVC.2160p.mkv",
                    "",
                ),
                (".S01E02.Please.Remain.Calm.1080.mp4", "chernobyl_202407"),
                (
                    "#02 Something.mkv",
                    "Чернобыль / Chernobyl [S01] (2019) BDRip-HEVC 1080p",
                ),
            ],
        );
        refuses(
            &ctx,
            Refused::Title,
            &[
                (
                    "Elements of Chernobyl Episode 2 Please Remain Calm.mkv",
                    "Chernobyl (2019) Season 01 S01 + Featurettes (2160p Bluray)",
                ),
                (
                    "2020-02-27__Winter_Journey_Across_Chernobyl_Part_1.webm",
                    "Chernobyl S01E02 (English subs)",
                ),
                (
                    "20200227.Winter_Journey_Across_Chernobyl_Part_1.webm",
                    "Chernobyl S01E02 (English subs)",
                ),
            ],
        );
        refuses(
            &ctx,
            Refused::Extra,
            &[(
                "Inside.The.Episodes-E02.Please.Remain.Calm-GrymEmpire.mkv",
                "",
            )],
        );
        let ctx = show(
            &["Stranger Things"],
            (1, 1),
            "",
            &[(8, 2016)],
            "United States",
        );
        refuses(
            &ctx,
            Refused::Title,
            &[(
                "Stranger Things - Tales from '85 - S01E01.mkv",
                "Stranger Things Tales from 85 S01 1080p",
            )],
        );
    }

    #[test]
    fn anime_counts_from_the_first_season_on() {
        let seasons = [(25, 2013), (12, 2017), (22, 2018)];
        let titles = ["Attack on Titan", "Shingeki no Kyojin"];
        let all = "[Anime Time] Attack On Titan (S01-S04+OVA+Movies+Junior High) [BD] [1080p]";
        let first = show(&titles, (1, 1), "", &seasons, "Japan");
        takes(
            &first,
            &[
                (
                    "[SubsPlease] Shingeki no Kyojin - 01v2 (1080p) [F02B9CEE].mkv",
                    "",
                ),
                ("[Anime Time] Attack on Titan - 01.mkv", all),
                (all, ""),
            ],
        );
        refuses(
            &first,
            Refused::Extra,
            &[
                (
                    "[FFF] Shingeki no Kyojin - OP01 [BD][1080p-FLAC].mkv",
                    "[FFF] Shingeki no Kyojin",
                ),
                (
                    "[Lycan] Attack on Titan - SP01 - Name [1080p].mp4",
                    "Attack on Titan - S1, S2, OVA",
                ),
                ("[Anime Time] Attack on Titan OAD - 01.mkv", all),
                ("Shingeki no kyojin S1 - S4 OP ED [FLAC]", ""),
            ],
        );
        let spin_off = "[Anime Time] Attack on Titan Junior High - 01.mkv";
        assert_ne!(read(&first, spin_off, all).refused, None);
        let mut second = show(&titles, (2, 1), "Beast Titan", &seasons, "Japan");
        second.original_language = Some("japanese".into());
        takes(
            &second,
            &[
                ("[HorribleSubs] Shingeki no Kyojin S2 - 26 [1080p].mkv", ""),
                ("[Group] Shingeki no Kyojin - 26 (BD 1080p).mkv", ""),
                ("[Judas] Shingeki no Kyojin S2 - 01.mkv", ""),
            ],
        );
        refuses(
            &second,
            Refused::Episode,
            &[("[Group] Shingeki no Kyojin - 01 (1080p).mkv", "")],
        );
        // Only theirs do: "S02E14" of any other show is its season's fourteenth.
        let seasons = [(13, 2017), (9, 2018)];
        let heist = show(&["Money Heist"], (2, 1), "", &seasons, "Spain");
        let part = "Money Heist MULTI 2017\nMoney.Heist.Part.4/Money.Heist.S02E14.TKO.1080p.mkv";
        refuses(
            &heist,
            Refused::Episode,
            &[("Money.Heist.S02E14.TKO.1080p.mkv", part)],
        );
        // Nor are seasons divided alike everywhere: this is the first of the third.
        let mut heist = heist;
        heist.other_episodes.push("We're Back".into());
        for name in ["We.re.Back", "Were.Back", "We're Back"] {
            let file = format!("Money.Heist.S02E01.{name}.MULTi.1080p.NF.WEB.mkv");
            refuses(&heist, Refused::Episode, &[(&file, "")]);
        }
        takes(&heist, &[("Money.Heist.S02E01.1080p.NF.WEB.mkv", "")]);
    }

    #[test]
    fn an_anime_catalogue_has_an_entry_for_a_season() {
        let entry = |title: &str, episodes: usize| {
            let mut ctx = film(&[title], 2017, None);
            ctx.episode_code = Some((1, 1));
            ctx.pack_episodes = Some(episodes);
            ctx.anime = true;
            ctx
        };
        let second = entry("Attack on Titan Season 2", 12);
        takes(
            &second,
            &[
                (
                    "Attack on Titan (2013) - S02E01 - Beast Titan (1080p BluRay x265).mkv",
                    "",
                ),
                ("[Group] Attack on Titan S2 - 01.mkv", ""),
                ("[Group] Attack on Titan - 26.mkv", ""),
                ("Attack.on.Titan.S02.1080p.BluRay.x265", ""),
            ],
        );
        refuses(
            &second,
            Refused::Episode,
            &[
                ("Attack.on.Titan.S01E01.1080p.BluRay.mkv", ""),
                ("Attack on Titan S2 - 02.mkv", ""),
            ],
        );
        refuses(
            &second,
            Refused::Extra,
            &[("Attack on Titan Season 2 Movie - Roar of Awakening.mkv", "")],
        );
        // The second part goes on where the first ended.
        let part = entry("Attack on Titan Season 3 Part 2", 10);
        takes(&part, &[("Attack.on.Titan.S03E13.1080p.mkv", "")]);
        refuses(
            &part,
            Refused::Episode,
            &[("Attack.on.Titan.S02E13.1080p.mkv", "")],
        );
    }

    #[test]
    fn a_packs_size_is_split_among_all_it_has() {
        let ctx = breaking_bad((1, 1), "Pilot");
        let episodes = |file: &str, about: &str| read(&ctx, file, about).episodes;
        assert_eq!(
            episodes("Breaking.Bad.S01-S05.1080p.BluRay.REMUX", ""),
            Some(62)
        );
        assert_eq!(episodes("Breaking.Bad.S01-S03.1080p", ""), Some(33));
        assert_eq!(episodes("Breaking.Bad.S01.1080p", ""), Some(7));
        let file = "Breaking.Bad.Season.1.Episode.01.Pilot.REMUX.mkv";
        assert_eq!(
            episodes(file, "Breaking Bad S01-S05 COMPLETE 1080p REMUX"),
            Some(62)
        );
        assert_eq!(episodes(file, ""), Some(7));
        assert_eq!(
            episodes("Breaking.Bad.S01E01.mkv", "Breaking Bad Complete 1080p"),
            Some(62)
        );
        assert_eq!(
            episodes("Breaking.Bad.S01E01.mkv", "Breaking Bad S01E01-04 1080p"),
            Some(4)
        );
    }

    #[test]
    fn a_link_that_names_nothing_is_what_the_add_on_says_it_is() {
        let nameless = |ctx: &AutoplayContext, file: &str, about: &str| {
            let told = read(ctx, file, about);
            assert!(told.refused.is_none() || !told.unnamed);
            told.unnamed
        };
        let film = film(&["Oppenheimer"], 2023, None);
        let first = breaking_bad((1, 1), "Pilot");
        // (What web add-ons write.)
        for about in [
            "Original Audio\nREAL DEBRID - Notorrent",
            "Audio Latino [FREE TRIAL] \nVidPlay - Notorrent",
            "Áudio Português\nVidPlay",
            "Türkçe Ses\nVidPlay",
            "",
        ] {
            assert!(
                nameless(&film, "", about) && nameless(&first, "", about),
                "{about}"
            );
        }
        assert!(nameless(
            &film,
            "",
            "Oppenheimer (2023)\n💾 1.2 GB 🔗 SuperVideo"
        ));
        assert!(nameless(&film, "master.m3u8", "Oppenheimer\nBingr · HLS"));
        assert!(nameless(&first, "index.m3u8", "Breaking Bad\nBingr · HLS"));
        for (file, about) in [
            ("", "Judy.BDRemux.1080p"),
            ("", "Judy"),
            ("", "OTHER VERSION"),
            ("", "Original Audio\nBarbie 2023 1080p"),
            ("", "Oppenheimer (1981)"),
            ("Judy.mkv", "Original Audio"),
            ("00002.m2ts", "Oppenheimer"),
        ] {
            assert!(!nameless(&film, file, about), "{file} | {about}");
            assert_eq!(read(&film, file, about).refused, Some(Refused::Title));
        }
        // An episode, and which one is not said.
        assert!(!nameless(&first, "", "Breaking Bad S01E04"));
    }

    #[test]
    fn a_films_file_may_be_called_by_its_title_alone() {
        let titles = [
            "The Good, the Bad and the Ugly",
            "Il buono, il brutto, il cattivo",
        ];
        takes(
            &film(&titles, 1966, None),
            &[
                ("Il buono, Il brutto, il cattivo.mkv", ""),
                ("[Group] The Good, the Bad and the Ugly.mkv", ""),
            ],
        );
        takes(
            &film(&["Your Name.", "Kimi no Na wa."], 2016, None),
            &[("Kimi no Na wa..mkv", "")],
        );
        let mut dune = film(&["Dune"], 2021, None);
        dune.shared_titles = vec!["Dune".into()];
        refuses(&dune, Refused::Title, &[("Dune.mkv", "")]);
        // A folder of the sitcom.
        let ctx = film(&["Perfect Strangers"], 2016, None);
        assert!(read(&ctx, "", "Perfect Strangers").unnamed);
        refuses(&ctx, Refused::Title, &[("Perfect Strangers 720", "")]);
    }

    #[test]
    fn a_sequels_number_may_be_written_in_any_way() {
        for (title, year, files) in [
            (
                "Creed II",
                2018,
                ["Creed.2.2018.1080p.mkv", "Creed.Two.2018.1080p.mkv"],
            ),
            (
                "Rocky IV",
                1985,
                ["Rocky.4.1985.1080p.mkv", "Rocky.IV.1985.1080p.mkv"],
            ),
            (
                "Rocky V",
                1990,
                ["Rocky.5.1990.1080p.mkv", "Rocky.V.1990.1080p.mkv"],
            ),
            (
                "The Godfather Part II",
                1974,
                [
                    "The.Godfather.Part.2.1974.1080p.mkv",
                    "The.Godfather.Pt.II.1974.1080p.mkv",
                ],
            ),
            (
                "Harry Potter and the Deathly Hallows: Part 2",
                2011,
                [
                    "Harry.Potter.and.the.Deathly.Hallows.Part.II.2011.1080p.mkv",
                    "Harry.Potter.and.the.Deathly.Hallows.Part.Two.2011.1080p.mkv",
                ],
            ),
            (
                "Kill Bill: Vol. 2",
                2004,
                [
                    "Kill.Bill.Volume.2.2004.1080p.mkv",
                    "Kill.Bill.Vol.II.2004.1080p.mkv",
                ],
            ),
        ] {
            takes(&film(&[title], year, None), &files.map(|f| (f, "")));
        }
        refuses(
            &film(&["Rocky II"], 1979, None),
            Refused::Title,
            &[
                ("Rocky.III.1979.1080p.mkv", ""),
                ("Rocky.3.1979.1080p.mkv", ""),
            ],
        );
        // Letters that are none.
        refuses(
            &film(&["American History X"], 1998, None),
            Refused::Title,
            &[("American.History.1998.1080p.mkv", "")],
        );
        refuses(
            &film(&["I, Robot"], 2004, None),
            Refused::Title,
            &[("1.Robot.2004.1080p.mkv", "")],
        );
    }

    #[test]
    fn a_season_may_be_a_roman_numeral_or_a_place() {
        let seasons = [(25, 2012), (24, 2014), (24, 2018), (23, 2020)];
        let sword = |want| show(&["Sword Art Online"], want, "", &seasons, "Japan");
        takes(
            &sword((2, 3)),
            &[
                ("[Group] Sword Art Online II - 03 [1080p].mkv", ""),
                ("Sword.Art.Online.II.S02E03.1080p.mkv", ""),
                (
                    "[Erai-raws] Sword Art Online 2nd Season - 03 [1080p].mkv",
                    "",
                ),
            ],
        );
        refuses(
            &sword((1, 3)),
            Refused::Episode,
            &[
                ("[Group] Sword Art Online II - 03 [1080p].mkv", ""),
                (
                    "[Erai-raws] Sword Art Online 2nd Season - 03 [1080p].mkv",
                    "",
                ),
            ],
        );
        takes(
            &sword((4, 8)),
            &[
                (
                    "[Erai-raws] Sword Art Online 4th Season - 08 [1080p][Multiple Subtitle].mkv",
                    "",
                ),
                ("Sword.Art.Online.4th.Season.1080p.WEB", ""),
            ],
        );
        takes(
            &gomorrah((3, 7)),
            &[
                ("Gomorra 3a Stagione - 07 - 1080p.mkv", ""),
                ("Gomorra - Terza stagione - Ep 07 1080p.mkv", ""),
                ("Gomorra 3a Stagione Completa 1080p ITA", ""),
                ("Gomorra 3x7 1080p.mkv", ""),
                ("Gomorra - 3x7.mkv", ""),
            ],
        );
        refuses(
            &gomorrah((2, 7)),
            Refused::Episode,
            &[
                ("Gomorra - Terza stagione - Ep 07 1080p.mkv", ""),
                ("Gomorra 3x7 1080p.mkv", ""),
            ],
        );
    }

    #[test]
    fn a_title_may_be_written_in_one_word() {
        let police = show(
            &["Chicago P.D."],
            (1, 2),
            "",
            &[(15, 2014)],
            "United States",
        );
        takes(
            &police,
            &[
                ("Chicago.PD.S01E02.1080p.WEB.h264-GRP.mkv", ""),
                ("Chicago.P.D.S01E02.1080p.WEB.h264-GRP.mkv", ""),
            ],
        );
        refuses(
            &police,
            Refused::Title,
            &[("Chicago.Fire.S01E02.1080p.mkv", "")],
        );
        takes(
            &show(&["The O.C."], (1, 2), "", &[(27, 2003)], "United States"),
            &[("The.OC.S01E02.1080p.mkv", "")],
        );
        takes(
            &show(&["M*A*S*H"], (1, 2), "", &[(24, 1972)], "United States"),
            &[("MASH.S01E02.1080p.mkv", "")],
        );
        takes(
            &film(&["Spider-Man: No Way Home"], 2021, None),
            &[("Spiderman.No.Way.Home.2021.1080p.mkv", "")],
        );
        takes(
            &film(&["L.A. Confidential"], 1997, None),
            &[("LA.Confidential.1997.1080p.mkv", "")],
        );
    }

    #[test]
    fn a_long_show_counts_its_episodes_past_a_thousand() {
        // (One Piece: the twenty-first season has the episodes from 951 on.)
        let mut ctx = show(&["One Piece"], (21, 135), "", &[(48, 1999); 21], "Japan");
        ctx.original_language = Some("japanese".into());
        let mut seasons = vec![(1, 48)];
        seasons.extend((2..=20).map(|s| (s, 47)));
        seasons.push((20, 9));
        seasons.push((21, 197));
        ctx.seasons = seasons;
        let before: usize = ctx
            .seasons
            .iter()
            .filter(|(s, _)| *s < 21)
            .map(|(_, n)| n)
            .sum();
        assert_eq!(before, 950);
        // (One count a season.)
        ctx.seasons.retain(|(s, n)| !(*s == 20 && *n == 9));
        ctx.seasons
            .iter_mut()
            .filter(|(s, _)| *s == 20)
            .for_each(|(_, n)| *n = 56);
        takes(
            &ctx,
            &[
                ("[SubsPlease] One Piece - 1085 (1080p) [F02B9CEE].mkv", ""),
                ("One.Piece.S01E1085.1080p.CR.WEB-DL.mkv", ""),
                ("One.Piece.E1085.1080p.WEB.mkv", ""),
                ("One.Piece.S21E135.1080p.WEB.mkv", ""),
            ],
        );
        refuses(
            &ctx,
            Refused::Episode,
            &[
                ("[SubsPlease] One Piece - 1086 (1080p) [F02B9CEE].mkv", ""),
                ("One.Piece.S01E1086.1080p.CR.WEB-DL.mkv", ""),
                ("One.Piece.S01E07.1080p.mkv", ""),
            ],
        );
    }

    #[test]
    fn numbers_and_letters_of_a_title_are_its_own() {
        takes(
            &film(&["Blade Runner 2049"], 2017, None),
            &[(
                "Blade Runner 2049 4K2160.www.site.com.mkv",
                "Blade Runner 2049 [BDremux 1080p][DTS-HD 5.1]",
            )],
        );
        takes(
            &show(
                &["Jo Nesbø's Detective Hole"],
                (1, 2),
                "",
                &[(9, 2026)],
                "Norway",
            ),
            &[("Jo.Nesbos.Detective.Hole.S01E02.1080p.mkv", "")],
        );
        takes(
            &film(&["Lux Æterna"], 2019, None),
            &[("Lux.Aeterna.2019.1080p.mkv", "")],
        );
        let told = |name: &str| Told::of(&Text::new(name));
        let and = told("Suburra Stagione 1 e 2 1080p ITA");
        assert_eq!((and.seasons, and.episode), (vec![(1, 2)], None));
        for (name, last) in [
            ("X.S01E01.E02.1080p", 2),
            ("X.1x01+02.1080p", 2),
            ("X S01E01 & E02", 2),
            ("X.S01E01-E02-E03", 3),
            ("X.S01E01.5.1", 1),
        ] {
            assert_eq!(told(name).episodes, [(1, 1, last)], "{name}");
        }
        assert_eq!(told("Suburra - 1x2.mkv").episodes, [(1, 2, 2)]);
        assert_eq!(told("About Red Cap (1977)"), Told::default());
        assert_eq!(told("Film.2020.DTS.5x1.1080p"), Told::default());
        refuses(
            &film(&["Divergent"], 2014, None),
            Refused::Title,
            &[("The.Divergent.Series.Insurgent.2015.1080p.mkv", "")],
        );
    }

    #[test]
    fn a_name_two_shows_have_counts_in_either_language() {
        let titles = ["Avatar: The Last Airbender", "Avatar - La leggenda di Aang"];
        let mut ctx = show(&titles, (1, 2), "", &[(8, 2024)], "United States");
        ctx.shared_titles = titles.map(str::to_owned).to_vec();
        ctx.shown_title = Some(titles[1].into());
        let english = "Avatar.The.Last.Airbender.S01E02.1080p.WEB.mkv";
        let italian = "Avatar.La.leggenda.di.Aang.S01E02.iTA.1080p.WEB.mkv";
        for file in [english, italian] {
            let told = read(&ctx, file, "");
            assert_eq!((told.refused, told.namesake), (None, true), "{file}");
        }
        // Its year tells it from the cartoon, or that it is that one.
        let dated = read(&ctx, "Avatar.The.Last.Airbender.2024.S01E02.1080p.mkv", "");
        assert_eq!((dated.refused, dated.namesake), (None, false));
        let cartoon = [("Avatar.The.Last.Airbender.2005.S01E02.1080p.mkv", "")];
        refuses(&ctx, Refused::Title, &cartoon);
    }

    #[test]
    fn what_is_offered_tells_where_a_part_of_a_season_begins() {
        let mut ctx = film(&["Attack on Titan Season 3 Part 2"], 2019, None);
        ctx.episode_code = Some((1, 1));
        ctx.pack_episodes = Some(10);
        ctx.anime = true;
        let offered: Vec<Source> = (13..=22)
            .map(|n| release(&format!("Attack.on.Titan.S03E{n}.1080p.mkv"), ""))
            .collect();
        let accepted = |offered: &[Source]| {
            let mut asked = Asked::new(&ctx);
            let names: Vec<Names> = offered.iter().map(Names::of).collect();
            asked.place_part(names.iter());
            let fits = |n: &&Names| asked.read(n, false).refused.is_none();
            let kept = names.iter().filter(fits).map(|n| n.file.to_owned());
            kept.collect::<Vec<_>>()
        };
        assert_eq!(accepted(&offered), ["Attack.on.Titan.S03E13.1080p.mkv"]);
        // Most of what an add-on offers for an episode is that one.
        let mut mixed = offered.clone();
        mixed.extend((0..3).map(|_| release("[Group] Attack on Titan S3 - 14.mkv", "")));
        assert!(accepted(&mixed).iter().all(|f| f.contains("14")));
        // The first part's are none of them, but some count from where the part begins.
        let first = [
            release("Attack.on.Titan.S03E01.1080p.mkv", ""),
            release("[Group] Attack on Titan S3 - 01.mkv", ""),
            release("[Group] Attack on Titan Season 3 Part 2 - 01.mkv", ""),
        ];
        assert_eq!(
            accepted(&first),
            ["[Group] Attack on Titan Season 3 Part 2 - 01.mkv"]
        );
    }
}
