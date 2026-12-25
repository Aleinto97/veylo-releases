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
            && !a.is(t, HIDDEN)
            && (self.country == 0 || a.made_in(t, self.country))
            && self
                .years
                .as_ref()
                .is_none_or(|y| y.contains(&a.year_of(t)))
            && self.series.is_none_or(|s| a.is(t, SERIES) == s)
    }
    /// The best known titles of it.
    pub(crate) fn best(&self) -> Vec<Title> {
        let a = atlas();
        let mut all: Vec<Title> = a.all().filter(|t| self.has(*t)).collect();
        self.sort(&mut all);
        all.truncate(SHELF);
        all
    }
    /// The best known first. Italian titles for who reads Italian go by how Italy knows them.
    fn sort(&self, titles: &mut [Title]) {
        let a = atlas();
        let at_home = crate::lang::italian() && self.country == a.country_mark("Italy");
        let known = |t: Title| {
            if at_home {
                a.known_in_italy(t)
            } else {
                a.known(t)
            }
        };
        titles.sort_by(|x, y| known(*y).total_cmp(&known(*x)));
    }
    /// The tile that opens this very page, when there is one.
    pub(crate) fn theme(&self) -> Option<&'static Theme> {
        themes().find(|t| {
            let b = t.browse();
            (b.mask, b.country) == (self.mask, self.country)
                && self.years.is_none()
                && self.series.is_none()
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
            for decade in [2010u16, 2000, 1990, 1980, 1970, 1960] {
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
    ("guerra mondiale", "War"),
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
    ("bambini", "Family"),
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
    ("romantico", "Romance"),
    ("romantici", "Romance"),
    ("romantica", "Romance"),
    ("romantiche", "Romance"),
    ("romantic", "Romance"),
    ("romance", "Romance"),
    ("amore", "Romance"),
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
const COUNTRY_WORDS: &[(&str, &str)] = &[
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
/// Words between the others that ask for nothing.
const FILLERS: &[&str] = &[
    "di", "da", "del", "dei", "degli", "delle", "per", "con", "e", "i", "gli", "le", "il", "la",
    "un", "una", "the", "a", "of", "from", "and", "in", "cinema", "migliori", "best", "top",
    "belli", "nuovi", "nuove", "famosi", "tutti",
];

/// What the words ask for when they name a genre, a country or a decade and nothing else:
/// "commedia italiana anni 80", "film horror coreani", "french comedies". `None` for a title.
pub(crate) fn asked(query: &str) -> Option<Browse> {
    let a = atlas();
    let mut rest = format!(" {} ", fold(query));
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
    let mut decade_next = false;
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
        } else if matches!(w, "film" | "films" | "movie" | "movies") {
            series = Some(false);
        } else if matches!(w, "serie" | "series" | "fiction") {
            series = Some(true);
        } else if let Some(y) = w.parse().ok().filter(|y| (1900..2100).contains(y)) {
            years = Some(y..=y);
        } else if matches!(w, "anni" | "years") {
            decade_next = true;
        } else if !FILLERS.contains(&w) {
            return None;
        }
    }
    // A country or a year alone is a title as often as not ("1917"); with a genre or "film" beside
    // it, it asks. A decade always does.
    let decade_said = years.as_ref().is_some_and(|y| y.start() != y.end());
    let narrowed = country.is_some() || years.is_some();
    if genres.is_empty() && !decade_said && !(narrowed && series.is_some()) {
        return None;
    }
    let alone = country.is_none() && years.is_none() && series.is_none();
    let mut page = Browse {
        name: String::new(),
        mask: a.mask(&genres),
        country: country.map_or(0, |c| a.country_mark(c)),
        years,
        series,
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
fn said_years(years: &RangeInclusive<u16>) -> String {
    let from = *years.start();
    if from == *years.end() {
        return from.to_string();
    }
    let decade = if from >= 2000 { from } else { from - 1900 };
    tr!("the {decade}s")
}
/// "80", "1980" and "2010" are decades, and so are "ottanta" and "eighties".
fn decade(figures: &str) -> Option<u16> {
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
