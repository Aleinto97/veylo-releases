//! Genres and themes to browse: the tiles of Search, what is on each one's page, and the words
//! that ask for one ("commedia italiana", "thriller anni 90", "korean horror").
use super::*;
use std::ops::RangeInclusive;

/// How many of the index's facets are plain genres, the ones a catalog's entry carries; the
/// themes come after them.
pub(super) const PLAIN_GENRES: usize = 20;

/// A tile of Search.
#[derive(Debug, PartialEq)]
pub(crate) struct Theme {
    /// Its English name (`say` it).
    pub name: &'static str,
    /// All of these genres and themes.
    genres: &'static [&'static str],
    country: Option<&'static str>,
    /// The film whose picture the tile wears.
    pub picture: &'static str,
}
macro_rules! theme {
    ($name:literal, $picture:literal, [$($genre:literal),*] $(, $country:literal)?) => {
        Theme {
            name: word!($name),
            genres: &[$($genre),*],
            country: { let c: &[&'static str] = &[$($country)?]; if c.is_empty() { None } else { Some(c[0]) } },
            picture: $picture,
        }
    };
}
/// The tiles, in the order they are shown; Italian comedy stands first for who reads Italian
/// (see [`themes`]).
static THEMES: [Theme; 44] = [
    theme!("Italian comedy", "tt0052216", ["Comedy"], "Italy"),
    theme!("Action", "tt1392190", ["Action"]),
    theme!("Comedy", "tt2278388", ["Comedy"]),
    theme!("Thriller", "tt0114369", ["Thriller"]),
    theme!("Crime", "tt0099685", ["Crime"]),
    theme!("Sci-Fi", "tt0816692", ["Sci-Fi"]),
    theme!("Horror", "tt0081505", ["Horror"]),
    theme!("Drama", "tt0111161", ["Drama"]),
    theme!("Romantic comedy", "tt0125439", ["Romantic comedy"]),
    theme!("Romance", "tt0112471", ["Romance"]),
    theme!("Adventure", "tt0082971", ["Adventure"]),
    theme!("Fantasy", "tt0120737", ["Fantasy"]),
    theme!("Animation", "tt0245429", ["Animation"]),
    theme!("Family", "tt0083866", ["Family"]),
    theme!("Mystery", "tt0482571", ["Mystery"]),
    theme!("Italian cinema", "tt2358891", [], "Italy"),
    theme!("Gangsters and mafia", "tt0068646", ["Gangsters and mafia"]),
    theme!("Superheroes", "tt0468569", ["Superheroes"]),
    theme!("Spies", "tt1074638", ["Spies"]),
    theme!("Heists", "tt0240772", ["Heists"]),
    theme!("War", "tt0120815", ["War"]),
    theme!("Western", "tt0060196", ["Western"]),
    theme!("Spaghetti western", "tt0064116", ["Spaghetti western"]),
    theme!("History", "tt0172495", ["History"]),
    theme!("Biography", "tt15398776", ["Biography"]),
    theme!("Christmas", "tt0099785", ["Christmas"]),
    theme!("Musical", "tt3783958", ["Musical"]),
    theme!("Sport", "tt0075148", ["Sport"]),
    theme!("Documentary", "tt0390521", ["Documentary"]),
    theme!("Giallo", "tt0076786", ["Giallo"]),
    theme!("Noir", "tt0033870", ["Noir"]),
    theme!(
        "Psychological thriller",
        "tt0102926",
        ["Psychological thriller"]
    ),
    theme!("Black comedy", "tt0109830", ["Black comedy"]),
    theme!("Horror comedy", "tt0365748", ["Horror comedy"]),
    theme!("Zombies", "tt0289043", ["Zombies"]),
    theme!("Vampires", "tt0103874", ["Vampires"]),
    theme!("Ghosts", "tt0087332", ["Ghosts"]),
    theme!("Time travel", "tt0088763", ["Time travel"]),
    theme!("End of the world", "tt1392214", ["End of the world"]),
    theme!("Disasters", "tt0120338", ["Disasters"]),
    theme!("Martial arts", "tt0190332", ["Martial arts"]),
    theme!("Coming of age", "tt5726616", ["Coming of age"]),
    theme!("Korean cinema", "tt6751668", [], "South Korea"),
    theme!("Best Picture Oscar", "tt0097576", ["Best Picture Oscar"]),
];
/// The tiles in the order for the interface's language.
pub(crate) fn themes() -> impl Iterator<Item = &'static Theme> {
    // English puts its own first row first.
    let (italian, rest) = THEMES.split_at(1);
    let (first, last) = if crate::lang::italian() {
        (italian, rest)
    } else {
        (rest, italian)
    };
    first.iter().chain(last)
}
/// The tiles whose name (in either language) the words typed so far begin, best first.
pub(crate) fn themes_for(query: &str) -> Vec<&'static Theme> {
    let typed = fold(query);
    if typed.chars().count() < 3 {
        return vec![];
    }
    let mut hits: Vec<(usize, &'static Theme)> = themes()
        .filter_map(|t| {
            let near = [fold(t.name), fold(crate::lang::italian_of(t.name))]
                .iter()
                .filter_map(|name| {
                    if name.starts_with(&typed) {
                        Some(0)
                    } else {
                        typed
                            .split(' ')
                            .all(|w| name.split(' ').any(|n| n.starts_with(w)))
                            .then_some(1)
                    }
                })
                .min()?;
            Some((near, t))
        })
        .collect();
    hits.sort_by_key(|(near, _)| *near);
    hits.into_iter().map(|(_, t)| t).take(6).collect()
}

/// What a page of Search browses: a tile's genre, or what the words asked for.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Browse {
    /// The page's name, in the interface's language.
    pub name: String,
    mask: u64,
    country: u8,
    years: Option<RangeInclusive<u16>>,
    /// Films or series alone, when the words said which.
    series: Option<bool>,
    /// Only what all of these had a hand in.
    with: Vec<Person>,
    /// The genre Cinemeta lists by this name, for what is popular there today.
    pub live: Option<&'static str>,
}
/// Titles on a shelf, and the fewest that make one.
const SHELF: usize = 40;
const LEAST: usize = 5;

impl Theme {
    pub(crate) fn browse(&self) -> Browse {
        let a = atlas();
        Browse {
            name: crate::lang::say(self.name).to_owned(),
            mask: a.mask(self.genres),
            country: self.country.map_or(0, |c| a.country_mark(c)),
            years: None,
            series: None,
            with: vec![],
            live: match self.genres {
                [one] if self.country.is_none() => live(one),
                _ => None,
            },
        }
    }
    /// The picture behind the tile's name.
    pub(crate) fn backdrop(&self) -> String {
        format!(
            "https://images.metahub.space/background/medium/{}/img",
            self.picture
        )
    }
}
/// The genre as Cinemeta's popular list takes it.
fn live(genre: &str) -> Option<&'static str> {
    const LISTED: [&str; 18] = [
        "Action",
        "Adventure",
        "Animation",
        "Biography",
        "Comedy",
        "Crime",
        "Documentary",
        "Drama",
        "Family",
        "Fantasy",
        "History",
        "Horror",
        "Mystery",
        "Romance",
        "Sci-Fi",
        "Sport",
        "Thriller",
        "War",
    ];
    LISTED.into_iter().find(|g| *g == genre)
}
impl Browse {
    fn has(&self, t: Title) -> bool {
        let a = atlas();
        a.genres_of(t) & self.mask == self.mask
            // A trace of a genre is not what somebody opens its page for.
            && a.has_some_of_each(t, self.mask)
            && !a.is(t, HIDDEN)
            && (self.country == 0 || a.made_in(t, self.country))
            && self
                .years
                .as_ref()
                .is_none_or(|y| y.contains(&a.year_of(t)))
            && self.series.is_none_or(|s| a.is(t, SERIES) == s)
            && self.with.iter().all(|p| a.people_of(t).0.any(|o| o == *p))
    }
    /// Who the words named beside the genre, or together.
    pub(crate) fn people(&self) -> &[Person] {
        &self.with
    }
    /// One person and nothing else: what they are asked for by their name alone.
    pub(crate) fn only_a_person(&self) -> bool {
        let nothing = self.mask == 0 && self.country == 0 && self.years.is_none();
        self.with.len() == 1 && nothing && self.series != Some(true)
    }
    /// The best known titles of it: films, unless series were asked for or there are hardly any
    /// films.
    pub(crate) fn best(&self) -> Vec<Title> {
        let a = atlas();
        let mut all: Vec<Title> = a.all().filter(|t| self.has(*t)).collect();
        if self.series.is_none() && all.iter().filter(|t| !a.is(**t, SERIES)).count() >= LEAST {
            all.retain(|t| !a.is(*t, SERIES));
        }
        self.sort(&mut all);
        all.truncate(SHELF);
        all
    }
    /// The best known first, those that are most of all of this genre before those that are a
    /// little of it too. Italian titles for who reads Italian go by how Italy knows them.
    fn sort(&self, titles: &mut [Title]) {
        let a = atlas();
        let at_home = crate::lang::italian() && self.country == a.country_mark("Italy");
        let this_year = this_year();
        let standing = |t: Title| {
            let known = if at_home {
                a.known_in_italy(t)
            } else {
                a.known(t)
            };
            let share = a.share_of(t, self.mask);
            // What has just come out is read about more than it will be.
            let year = a.year_of(t);
            let new = match self.years {
                None if year >= this_year => 0.15,
                None if year + 1 == this_year => 0.06,
                _ => 0.,
            };
            // Among somebody's films there is no such crowd: the best known first.
            let weight = if self.with.is_empty() { 0.17 } else { 0.05 };
            known + weight * share - new
        };
        let mut placed: Vec<(f32, Title)> = titles.iter().map(|t| (standing(*t), *t)).collect();
        placed.sort_by(|x, y| y.0.total_cmp(&x.0));
        for (slot, (_, t)) in titles.iter_mut().zip(placed) {
            *slot = t;
        }
    }
    /// The tile that opens this very page, when there is one.
    pub(crate) fn theme(&self) -> Option<&'static Theme> {
        themes().find(|t| {
            let b = t.browse();
            (b.mask, b.country) == (self.mask, self.country)
                && self.years.is_none()
                && self.series.is_none()
                && self.with.is_empty()
        })
    }
    /// The page's shelves: the best known, the newest, the decades, the series and, for who reads
    /// Italian, the Italian ones. Names are said in the interface's language.
    pub(crate) fn shelves(&self, this_year: u16) -> Vec<(String, Vec<Title>)> {
        let a = atlas();
        let mut all: Vec<Title> = a.all().filter(|t| self.has(*t)).collect();
        self.sort(&mut all);
        let (films, series): (Vec<Title>, Vec<Title>) =
            all.iter().partition(|t| !a.is(**t, SERIES));
        let mut out: Vec<(String, Vec<Title>)> = vec![];
        let mut shelf = |name: String, titles: Vec<Title>| {
            if titles.len() >= LEAST || (out.is_empty() && !titles.is_empty()) {
                out.push((name, titles));
            }
        };
        let from = |list: &[Title], keep: &dyn Fn(Title) -> bool| -> Vec<Title> {
            list.iter()
                .copied()
                .filter(|t| keep(*t))
                .take(SHELF)
                .collect()
        };
        let year = |t: Title| a.year_of(t);
        // What is new has a shelf of its own, or this month's premieres would lead every page.
        let settled = |t: Title| self.years.is_some() || year(t) < this_year;
        shelf(tr!("Best known").into(), from(&films, &settled));
        if self.years.is_none() {
            shelf(
                tr!("New").into(),
                from(&films, &|t| year(t) + 2 >= this_year),
            );
        }
        let italy = a.country_mark("Italy");
        if crate::lang::italian() && self.country == 0 {
            shelf(
                tr!("Italian films").into(),
                from(&films, &|t| a.made_in(t, italy)),
            );
        }
        shelf(tr!("Series").into(), from(&series, &|_| true));
        if self.years.is_none() {
            for decade in (1960..=this_year / 10 * 10).rev().step_by(10) {
                let name = if decade >= 2000 {
                    tr!("The {decade}s")
                } else {
                    let short = decade - 1900;
                    tr!("The {short}s")
                };
                shelf(
                    name,
                    from(&films, &|t| (decade..decade + 10).contains(&year(t))),
                );
            }
            shelf(
                tr!("Classics").into(),
                from(&films, &|t| (1..1960).contains(&year(t))),
            );
        }
        out
    }
}

/// Words of a query that ask for a genre or a theme, in either language, as [`fold`] leaves them.
/// The longer ones are looked for first.
const GENRE_WORDS: &[(&str, &str)] = &[
    ("viaggi nel tempo", "Time travel"),
    ("viaggio nel tempo", "Time travel"),
    ("fine del mondo", "End of the world"),
    ("end of the world", "End of the world"),
    ("coming of age", "Coming of age"),
    ("prima guerra mondiale", "War"),
    ("seconda guerra mondiale", "War"),
    ("guerra mondiale", "War"),
    ("second world war", "War"),
    ("first world war", "War"),
    ("world war", "War"),
    ("black comedy", "Black comedy"),
    ("dark comedy", "Black comedy"),
    ("commedia nera", "Black comedy"),
    ("commedie nere", "Black comedy"),
    ("humor nero", "Black comedy"),
    ("time travel", "Time travel"),
    ("arti marziali", "Martial arts"),
    ("martial arts", "Martial arts"),
    ("kung fu", "Martial arts"),
    ("spaghetti western", "Spaghetti western"),
    ("western all italiana", "Spaghetti western"),
    ("cartoni animati", "Animation"),
    ("film noir", "Noir"),
    ("commedia romantica", "Romantic comedy"),
    ("commedie romantiche", "Romantic comedy"),
    ("romantic comedy", "Romantic comedy"),
    ("romantic comedies", "Romantic comedy"),
    ("thriller psicologico", "Psychological thriller"),
    ("thriller psicologici", "Psychological thriller"),
    ("psychological thriller", "Psychological thriller"),
    ("psychological thrillers", "Psychological thriller"),
    ("premio oscar", "Best Picture Oscar"),
    ("cartone animato", "Animation"),
    ("sci fi", "Sci-Fi"),
    ("science fiction", "Sci-Fi"),
    ("commedia", "Comedy"),
    ("commedie", "Comedy"),
    ("comico", "Comedy"),
    ("comici", "Comedy"),
    ("comica", "Comedy"),
    ("comiche", "Comedy"),
    ("comedy", "Comedy"),
    ("comedies", "Comedy"),
    ("divertente", "Comedy"),
    ("divertenti", "Comedy"),
    ("ridere", "Comedy"),
    ("azione", "Action"),
    ("action", "Action"),
    ("avventura", "Adventure"),
    ("avventure", "Adventure"),
    ("adventure", "Adventure"),
    ("animazione", "Animation"),
    ("animati", "Animation"),
    ("cartoni", "Animation"),
    ("cartoon", "Animation"),
    ("cartoons", "Animation"),
    ("animated", "Animation"),
    ("animation", "Animation"),
    ("biografico", "Biography"),
    ("biografici", "Biography"),
    ("biopic", "Biography"),
    ("biography", "Biography"),
    ("crime", "Crime"),
    ("poliziesco", "Crime"),
    ("polizieschi", "Crime"),
    ("poliziesche", "Crime"),
    ("documentario", "Documentary"),
    ("documentari", "Documentary"),
    ("documentary", "Documentary"),
    ("documentaries", "Documentary"),
    ("drammatico", "Drama"),
    ("drammatici", "Drama"),
    ("drammatica", "Drama"),
    ("drammatiche", "Drama"),
    ("dramma", "Drama"),
    ("drama", "Drama"),
    ("dramas", "Drama"),
    ("famiglia", "Family"),
    ("famiglie", "Family"),
    ("bambini", "Family"),
    ("ragazzi", "Family"),
    ("family", "Family"),
    ("kids", "Family"),
    ("fantasy", "Fantasy"),
    ("fantastico", "Fantasy"),
    ("fantascienza", "Sci-Fi"),
    ("fantascientifico", "Sci-Fi"),
    ("fantascientifici", "Sci-Fi"),
    ("scifi", "Sci-Fi"),
    ("guerra", "War"),
    ("war", "War"),
    ("horror", "Horror"),
    ("paura", "Horror"),
    ("mistero", "Mystery"),
    ("misteri", "Mystery"),
    ("mystery", "Mystery"),
    ("musical", "Musical"),
    ("musicals", "Musical"),
    ("musicale", "Musical"),
    ("musicali", "Musical"),
    ("romantico", "Romance"),
    ("romantici", "Romance"),
    ("romantica", "Romance"),
    ("romantiche", "Romance"),
    ("romantic", "Romance"),
    ("romance", "Romance"),
    ("amore", "Romance"),
    ("sentimentale", "Romance"),
    ("sentimentali", "Romance"),
    ("sportivo", "Sport"),
    ("sportivi", "Sport"),
    ("sport", "Sport"),
    ("sports", "Sport"),
    ("storico", "History"),
    ("storici", "History"),
    ("storica", "History"),
    ("storiche", "History"),
    ("historical", "History"),
    ("history", "History"),
    ("thriller", "Thriller"),
    ("thrillers", "Thriller"),
    ("western", "Western"),
    ("westerns", "Western"),
    ("giallo", "Giallo"),
    ("gialli", "Giallo"),
    ("noir", "Noir"),
    ("zombie", "Zombies"),
    ("zombi", "Zombies"),
    ("zombies", "Zombies"),
    ("vampiri", "Vampires"),
    ("vampiro", "Vampires"),
    ("vampire", "Vampires"),
    ("vampires", "Vampires"),
    ("fantasmi", "Ghosts"),
    ("ghosts", "Ghosts"),
    ("mafia", "Gangsters and mafia"),
    ("gangster", "Gangsters and mafia"),
    ("gangsters", "Gangsters and mafia"),
    ("supereroi", "Superheroes"),
    ("superhero", "Superheroes"),
    ("superheroes", "Superheroes"),
    ("spie", "Spies"),
    ("spionaggio", "Spies"),
    ("spy", "Spies"),
    ("spies", "Spies"),
    ("rapine", "Heists"),
    ("rapina", "Heists"),
    ("heist", "Heists"),
    ("natale", "Christmas"),
    ("natalizi", "Christmas"),
    ("natalizio", "Christmas"),
    ("natalizia", "Christmas"),
    ("natalizie", "Christmas"),
    ("christmas", "Christmas"),
    ("psicologico", "Psychological thriller"),
    ("psicologici", "Psychological thriller"),
    ("psychological", "Psychological thriller"),
    ("catastrofico", "Disasters"),
    ("catastrofici", "Disasters"),
    ("disaster", "Disasters"),
    ("apocalittico", "End of the world"),
    ("apocalittici", "End of the world"),
    ("apocalyptic", "End of the world"),
    ("distopico", "End of the world"),
    ("distopici", "End of the world"),
    ("dystopian", "End of the world"),
    ("oscar", "Best Picture Oscar"),
    ("oscars", "Best Picture Oscar"),
];
pub(super) const COUNTRY_WORDS: &[(&str, &str)] = &[
    ("italiano", "Italy"),
    ("italiana", "Italy"),
    ("italiani", "Italy"),
    ("italiane", "Italy"),
    ("italian", "Italy"),
    ("americano", "United States"),
    ("americana", "United States"),
    ("americani", "United States"),
    ("americane", "United States"),
    ("american", "United States"),
    ("inglese", "United Kingdom"),
    ("inglesi", "United Kingdom"),
    ("britannico", "United Kingdom"),
    ("british", "United Kingdom"),
    ("francese", "France"),
    ("francesi", "France"),
    ("french", "France"),
    ("spagnolo", "Spain"),
    ("spagnola", "Spain"),
    ("spagnoli", "Spain"),
    ("spagnole", "Spain"),
    ("spanish", "Spain"),
    ("tedesco", "Germany"),
    ("tedesca", "Germany"),
    ("tedeschi", "Germany"),
    ("german", "Germany"),
    ("giapponese", "Japan"),
    ("giapponesi", "Japan"),
    ("japanese", "Japan"),
    ("coreano", "South Korea"),
    ("coreana", "South Korea"),
    ("coreani", "South Korea"),
    ("coreane", "South Korea"),
    ("korean", "South Korea"),
    ("cinese", "China"),
    ("cinesi", "China"),
    ("chinese", "China"),
    ("indiano", "India"),
    ("indiani", "India"),
    ("indian", "India"),
    ("bollywood", "India"),
    ("svedese", "Sweden"),
    ("danese", "Denmark"),
    ("danish", "Denmark"),
    ("turco", "Turkey"),
    ("turche", "Turkey"),
];
/// What a film can be about, told by the genre nearest to it, when "film" or "serie" stands
/// beside it; alone, each is a title's word as often as not.
const ABOUT_WORDS: &[(&str, &str)] = &[
    ("alieni", "Sci-Fi"),
    ("aliens", "Sci-Fi"),
    ("extraterrestri", "Sci-Fi"),
    ("spazio", "Sci-Fi"),
    ("space", "Sci-Fi"),
    ("robot", "Sci-Fi"),
    ("robots", "Sci-Fi"),
    ("magia", "Fantasy"),
    ("magic", "Fantasy"),
    ("maghi", "Fantasy"),
    ("streghe", "Fantasy"),
    ("draghi", "Fantasy"),
    ("mostri", "Horror"),
    ("monsters", "Horror"),
    ("carcere", "Crime"),
    ("prigione", "Crime"),
    ("prison", "Crime"),
    ("medioevo", "History"),
    ("medievali", "History"),
    ("gladiatori", "History"),
    ("nazisti", "War"),
    ("vietnam", "War"),
    ("calcio", "Sport"),
    ("football", "Sport"),
    ("boxe", "Sport"),
    ("boxing", "Sport"),
    ("pugilato", "Sport"),
    ("ballo", "Musical"),
    ("musica", "Musical"),
    ("music", "Musical"),
    ("adolescenti", "Coming of age"),
    ("teen", "Coming of age"),
    ("marvel", "Superheroes"),
    ("dc", "Superheroes"),
];
/// Words between the others that ask for nothing.
pub(super) const FILLERS: &[&str] = &[
    "di",
    "da",
    "del",
    "dei",
    "degli",
    "delle",
    "della",
    "dello",
    "d",
    "per",
    "con",
    "e",
    "i",
    "gli",
    "le",
    "il",
    "lo",
    "la",
    "l",
    "un",
    "una",
    "su",
    "sul",
    "sullo",
    "sulla",
    "sui",
    "sugli",
    "sulle",
    "all",
    "alla",
    "allo",
    "in",
    "tra",
    "fra",
    "che",
    "the",
    "a",
    "an",
    "of",
    "from",
    "and",
    "with",
    "by",
    "about",
    "for",
    "cinema",
    "tv",
    "migliori",
    "migliore",
    "best",
    "top",
    "belli",
    "bei",
    "bello",
    "famosi",
    "famose",
    "tutti",
    "tutte",
    "all",
    "regista",
    "regia",
    "diretti",
    "diretto",
    "diretta",
    "dirette",
    "directed",
    "attore",
    "attrice",
    "attori",
    "starring",
    "interpretati",
    "genere",
    "tipo",
    "guerre",
    "mondiali",
];
const NEW_WORDS: &[&str] = &[
    "nuovo", "nuova", "nuovi", "nuove", "recente", "recenti", "ultimo", "ultimi", "ultima",
    "ultime", "novita", "uscite", "new", "newest", "latest", "recent", "releases",
];

fn this_year() -> u16 {
    (1970. + crate::backend::now_secs() as f64 / 31_556_952.) as u16
}
/// The genre or the country a word with a slip in it was meant to be: "comedia", "trhiller". One
/// that names have is no slip: "ragazza" is not "ragazzi", nor "hollywood" "bollywood".
fn mended(word: &str) -> Option<&'static str> {
    let genres = GENRE_WORDS.iter().chain(ABOUT_WORDS).map(|(w, _)| *w);
    let countries = COUNTRY_WORDS.iter().map(|(w, _)| *w);
    let meant = genres.chain(countries).find(|w| heard::one_slip(word, w))?;
    (!find::is_a_names(word)).then_some(meant)
}
/// The people the words left over name; `true` beside a word that asks for nothing.
fn people_in(left: &[(&str, bool)]) -> Vec<Person> {
    let Some(first) = left.iter().position(|w| !w.1) else {
        return vec![];
    };
    let last = left.iter().rposition(|w| !w.1).unwrap_or(first);
    let from = |at: usize| -> String {
        let words: Vec<&str> = left[at..=last].iter().map(|w| w.0).collect();
        words.join(" ")
    };
    let known = |p: Person| atlas().known_person(p) >= 0.25;
    // The little word before it may be the name's: "di caprio", "de sica".
    let mut said = vec![from(first)];
    if first > 0 {
        said.push(from(first - 1));
    }
    let one = [false, true].into_iter().find_map(|forgiving| {
        said.iter().find_map(|words| {
            let who = who::called(words, forgiving);
            who.into_iter().map(|w| w.1).find(|p| known(*p))
        })
    });
    one.map_or_else(|| who::together(&said[0]), |p| vec![p])
}

/// What the words ask for when they name a genre, a country, a decade, or people beside any of
/// them or together, and nothing else: "commedia italiana anni 80", "film horror coreani", "french
/// comedies", "film con brad pitt", "bud spencer e terence hill". `None` for a title. People are
/// looked for only with `people`: not when the words are a title's or somebody's name already, and
/// then there is no slip in them either (`named`).
pub(crate) fn asked(query: &str, people: bool, named: bool) -> Option<Browse> {
    let typed = fold(query);
    read(&typed, people).or_else(|| {
        if named {
            return None;
        }
        // Not a word of it is a name's: one may have a slip in it.
        let mut changed = false;
        let words: Vec<&str> = typed
            .split(' ')
            .map(|w| {
                let known = GENRE_WORDS
                    .iter()
                    .chain(COUNTRY_WORDS)
                    .any(|(k, _)| *k == w);
                let meant = (!known && !FILLERS.contains(&w))
                    .then(|| mended(w))
                    .flatten();
                changed |= meant.is_some();
                meant.unwrap_or(w)
            })
            .collect();
        changed.then(|| read(&words.join(" "), people)).flatten()
    })
}
fn read(typed: &str, people: bool) -> Option<Browse> {
    let a = atlas();
    let mut rest = format!(" {typed} ");
    let mut genres: Vec<&'static str> = vec![];
    // Runs of words first ("guerra mondiale" before "guerra"): the table is in that order.
    for (words, genre) in GENRE_WORDS {
        let whole = format!(" {words} ");
        if let Some(at) = rest.find(&whole) {
            rest.replace_range(at..at + whole.len(), " ");
            if !genres.contains(genre) {
                genres.push(genre);
            }
        }
    }
    let (mut country, mut years, mut series) = (None, None, None);
    let (mut decade_next, mut new) = (false, 0);
    let mut left: Vec<(&str, bool)> = vec![];
    for w in rest.split_whitespace() {
        // "80s", "1980s", "eighties", and any of them after "anni".
        if decade_next || w.ends_with('s') {
            if let Some(d) = decade(w.trim_end_matches('s')) {
                years = Some(d..=d + 9);
                decade_next = false;
                continue;
            }
        }
        if let Some((_, c)) = COUNTRY_WORDS.iter().find(|(k, _)| *k == w) {
            country = Some(*c);
        } else if w == "anime" {
            genres.push("Animation");
            country = Some("Japan");
        } else if matches!(w, "film" | "films" | "movie" | "movies") {
            series = Some(false);
        } else if matches!(w, "serie" | "series" | "fiction" | "telefilm" | "shows") {
            series = Some(true);
        } else if let Some(y) = w.parse().ok().filter(|y| (1900..2100).contains(y)) {
            years = Some(y..=y);
        } else if matches!(w, "anni" | "years") {
            decade_next = true;
        } else if NEW_WORDS.contains(&w) {
            new += 1;
        } else {
            left.push((w, FILLERS.contains(&w)));
        }
    }
    if series.is_some() && genres.is_empty() {
        left.retain(|(w, _)| {
            let genre = ABOUT_WORDS.iter().find(|(k, _)| k == w);
            genres.extend(genre.map(|(_, g)| *g));
            genre.is_none()
        });
    }
    let kind = !genres.is_empty() || series.is_some() || country.is_some() || years.is_some();
    let with = match left.iter().any(|(_, little)| !little) {
        false => vec![],
        true if !people => return None,
        true if kind || new > 0 => people_in(&left),
        // Without a kind of film beside them, only several names together ask for anything.
        true => who::together(typed),
    };
    if with.is_empty() && left.iter().any(|(_, little)| !little) {
        return None;
    }
    if new > 0 && years.is_none() {
        years = Some(this_year() - 1..=this_year());
    }
    // A country or a year alone is a title as often as not ("1917"); with a genre or "film" beside
    // it, it asks. A decade always does, and so do "serie tv" and two people together.
    let decade_said = years.as_ref().is_some_and(|y| y.start() != y.end()) && new != 1;
    let narrowed = country.is_some() || years.is_some() || !with.is_empty();
    let asks = !genres.is_empty()
        || decade_said
        || (narrowed && series.is_some())
        || (years.is_some() && !with.is_empty())
        || series == Some(true)
        || with.len() > 1;
    if !asks {
        return None;
    }
    let alone = country.is_none() && years.is_none() && series.is_none() && with.is_empty();
    let mut page = Browse {
        name: String::new(),
        mask: a.mask(&genres),
        country: country.map_or(0, |c| a.country_mark(c)),
        years,
        series,
        with,
        live: match genres.as_slice() {
            [one] if alone => live(one),
            _ => None,
        },
    };
    page.name = page.theme().map_or_else(
        || {
            let mut name: Vec<String> = genres
                .iter()
                .map(|g| crate::lang::say(g).to_owned())
                .collect();
            name.extend(country.map(|c| crate::lang::say(c).to_owned()));
            name.extend(page.years.as_ref().map(said_years));
            name.extend((!page.with.is_empty()).then(|| names(&page.with)));
            if series == Some(true) {
                name.push(tr!("Series").to_owned());
            }
            let name = name.join(" · ");
            let mut letters = name.chars();
            letters
                .next()
                .map(|c| c.to_uppercase().chain(letters).collect())
                .unwrap_or_default()
        },
        |t| crate::lang::say(t.name).to_owned(),
    );
    Some(page)
}
/// "Bud Spencer and Terence Hill".
fn names(people: &[Person]) -> String {
    let said: Vec<&str> = people.iter().map(|p| p.name()).collect();
    match said.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, others)) => {
            let others = others.join(", ");
            tr!("{others} and {last}")
        }
        None => String::new(),
    }
}
fn said_years(years: &RangeInclusive<u16>) -> String {
    let from = *years.start();
    if from == *years.end() {
        return from.to_string();
    }
    if years.end() - from == 1 {
        return tr!("New").to_owned();
    }
    let decade = if from >= 2000 { from } else { from - 1900 };
    tr!("the {decade}s")
}
/// "80", "1980" and "2010" are decades, and so are "ottanta" and "eighties".
pub(super) fn decade(figures: &str) -> Option<u16> {
    let spelled = match figures {
        "venti" | "twentie" => 1920,
        "trenta" | "thirtie" => 1930,
        "quaranta" | "fortie" => 1940,
        "cinquanta" | "fiftie" => 1950,
        "sessanta" | "sixtie" => 1960,
        "settanta" | "seventie" => 1970,
        "ottanta" | "eightie" => 1980,
        "novanta" | "ninetie" => 1990,
        "duemila" => 2000,
        _ => 0,
    };
    if spelled != 0 {
        return Some(spelled);
    }
    let n: u16 = figures.parse().ok()?;
    let year = match (figures.len(), n) {
        (2, 20..=99) => 1900 + n,
        (2, 0..=19) => 2000 + n,
        (4, 1900..=2099) => n,
        _ => return None,
    };
    (year % 10 == 0).then_some(year)
}
