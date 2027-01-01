//! The films and series there are, as the tables tell of them.

use std::collections::{BTreeSet, HashMap};

use veylo_base::error::{Context, Result};
use veylo_base::json::{Map, Value};
use veylo_base::pattern::Pattern;

use super::folder::{item, strings, Folder};
use super::genres::{Said, FROM};
use crate::root;

#[derive(Default, Clone)]
pub struct Title {
    /// Its item at Wikidata, and its number at IMDb.
    pub q: String,
    pub imdb: u32,
    pub is_series: bool,
    /// So many Wikipedias have an article of it.
    pub links: i64,
    pub en: String,
    pub it: String,
    /// What it is called where it is from, if that is another name.
    pub own: String,
    pub year: u16,
    pub until: u16,
    pub minutes: u16,
    /// Of Wikidata, one behind the other.
    pub genres: String,
    /// What it is about, and the categories of its article, one behind the other.
    pub words: String,
    /// What its categories say it is like, and how much each says.
    pub kinds: Vec<(String, f64)>,
    pub categories: Vec<String>,
    /// The genres in the box on its page, the first first.
    pub in_box: Vec<String>,
    /// Who plays in it, in the order its articles name them: the English one's, the Italian one's.
    pub billed_by: [Vec<String>; 2],
    pub aka: Vec<String>,
    pub country: Vec<String>,
    pub lang: Vec<String>,
    pub directors: Vec<String>,
    pub cast: Vec<String>,
    pub writers: Vec<String>,
    pub subject: Vec<String>,
    pub series: Vec<String>,
    pub based: Vec<String>,
    pub oscar: bool,
    pub views: i64,
    pub views_it: i64,

    /// Found out later: the bits of its genres, of those it is the most of, and how much of it each is.
    pub mask: u64,
    pub main: u64,
    pub share: u64,
    /// How well known it is, in the world and in Italy: from nothing to one.
    pub fame: f64,
    pub fame_it: f64,
    pub hidden: bool,
    /// Who is shown with it, and how many of them its articles named.
    pub top: Vec<String>,
    pub billed: usize,
    pub billing: Vec<String>,
}
impl Title {
    pub fn known(&self) -> f64 {
        self.fame.max(self.fame_it)
    }
}

const NONE_OF_THESE: &str = r"porn|hardcore";
const SHORT: &str = "short film|animated short|cartoon short";
const FORMATS: &str = r"talk show|reality|game show|quiz|news (program|broadcast)|newscast|variety show|sports (broadcast|television)|award|beauty pageant|song contest|music festival|telethon|late-night";
/// The same as the box on its Italian article says it. What is only called a television programme has to be called a
/// kind of story too.
const SHOWS: &str = r"talent|reality|game show|talk|infotainment|rotocalco|varietà|contenitore|pubblicità|telegiornale|investigativo|dating|daiting|sportivo|divulga|musicale$";
const STORIES: &str = r"dramm|drama|commedia|comed|comico|sitcom|poliziesc|giallo|thriller|fantas|animat|anime|avventura|crime|horror|soap|sceneggiato|storico";
/// "Part of the series" of a magazine's hundred best, or of everything a studio made.
const LISTS: &str = r"greatest|best films|top \d+|\blist of|feature films?$|original movies";
const BEST_PICTURE: &str = "Q102427";
/// Countries under the names they are looked for by.
const CALLED: [(&str, &str); 11] = [
    ("People's Republic of China", "China"),
    ("Republic of Ireland", "Ireland"),
    ("British Raj", "India"),
    ("British Hong Kong", "Hong Kong"),
    ("West Germany", "Germany"),
    ("Nazi Germany", "Germany"),
    ("Weimar Republic", "Germany"),
    ("German Reich", "Germany"),
    ("Kingdom of Italy", "Italy"),
    ("Empire of Japan", "Japan"),
    ("Francoist Spain", "Spain"),
];

/// Reads what categories say a title is like.
pub struct Kinds {
    prefix: Pattern,
    drop: Pattern,
    keep: Pattern,
    set: Pattern,
}
/// What says when, where and in which language: "2010s English-language science fiction action films" and "American
/// science fiction action films" are one.
const PREFIX: &str = concat!(
    r"^(\d{4}s?|\d\d(st|th)-century|[a-z]+-language|(north|south|east|west) (african|korean|german)|",
    r"hong kong|new zealand|latin american|african-american|american|british|english|scottish|welsh|irish|",
    r"french|german|austrian|swiss|belgian|dutch|italian|spanish|portuguese|catalan|basque|greek|turkish|",
    r"swedish|danish|norwegian|finnish|icelandic|polish|czech|czechoslovak|slovak|hungarian|romanian|",
    r"bulgarian|serbian|croatian|bosnian|yugoslav|slovenian|albanian|macedonian|russian|soviet|ukrainian|",
    r"georgian|armenian|estonian|latvian|lithuanian|israeli|iranian|iraqi|lebanese|egyptian|moroccan|",
    r"tunisian|algerian|nigerian|indian|pakistani|bangladeshi|nepalese|chinese|taiwanese|japanese|korean|",
    r"thai|vietnamese|filipino|philippine|indonesian|malaysian|singaporean|australian|canadian|quebec|",
    r"mexican|cuban|brazilian|argentine|chilean|colombian|peruvian|venezuelan|uruguayan|european|african|",
    r"scandinavian)\s+",
);
/// How a film was made, sold and rewarded says nothing of what it is like...
const DROP: &str = concat!(
    r"award|winner|nominat|festival|film registry|network|original (programming|films|series)|",
    r"television series by|(shot|filmed|produced|scored|directed|edited|written|created) (in|at|on|by)|",
    r"with (screenplays|scores|underscores)|distribut|(pictures|studios?|entertainment|productions?|",
    r"cinema|company\)?|channel|media|kids) films|censored|controvers|upcoming|lost films|debut|sequels?$|",
    r"remakes?|based on|adapted|featuring|whose|impacted|postponed|suspended|revived|endings|spin-?offs?|",
    r"video games|manga|stubs|silent|black-and-white",
);
/// ... these words do, and so does where it is set, a little.
const KEEP: &str = concat!(
    r"about |in fiction|in film|in popular culture|comed|commedia|drama|thriller|horror|western|noir|",
    r"roman(ce|tic)|action|adventure|science fiction|fantasy|musical|\bwar\b|crime|mystery|epic|sport|",
    r"biograph|histor|superhero|spy|heist|teen|coming-of-age|christmas|animat|monster|zombie|vampire|",
    r"ghost|slasher|giallo|police|polizi|gangster|mafia|disaster|survival|road|buddy|parod|satir|dystop|",
    r"apocalyptic|time travel|space|martial arts|kung fu|prison|legal|courtroom|politic|psycholog|dance|",
    r"music|anime|sitcom|medical|cyberpunk|nonlinear|twist|philosoph|unreliable|existential|metafict|",
    r"self-reflexive|surreal|dream|found footage|anthology|hyperlink|documentar|supernatural|haunted|",
    r"demon|splatter|serial killer|vigilante|chase|robot|swashbuckl|pirate|seafaring|samurai|sword|",
    r"treasure|espionage|detective|boxing|racing|gothic|fairy|magic|witch|dinosaur|alien|related films|",
    r"feminist|religious|christian|cannibal|neo-|art films|avant-garde|children|family|high school|",
    r"midlife|pregnancy|aviation|business|hood films|girls with guns|puppet|telenovela|new hollywood|",
    r"mad scientist",
);
impl Kinds {
    pub fn new() -> Self {
        Self {
            prefix: Pattern::new(PREFIX),
            drop: Pattern::new(DROP),
            keep: Pattern::new(KEEP),
            set: Pattern::new(r"\bset (?:in|on|at|during) "),
        }
    }
    pub fn of<'c>(&self, categories: impl IntoIterator<Item = &'c str>) -> Vec<(String, f64)> {
        let mut kinds: Vec<(String, f64)> = Vec::new();
        for category in categories {
            let lower = category.to_lowercase();
            let mut kind = &lower[..];
            while let Some(place) = self.prefix.find(kind).and_then(|found| found.range(0)) {
                kind = &kind[place.end..];
            }
            if self.drop.is_match(kind) {
                continue;
            }
            let much = if self.set.is_match(kind) || kind.contains("related films") {
                0.4
            } else if self.keep.is_match(kind) {
                1.
            } else {
                continue;
            };
            match kinds.iter_mut().find(|(known, _)| known == kind) {
                Some((_, known)) => *known = much,
                None => kinds.push((kind.to_owned(), much)),
            }
        }
        kinds
    }
}

/// A label without the note some editors put after it: "Belfast (film 2021)".
pub struct Tidy(Pattern);
impl Tidy {
    pub fn new() -> Self {
        Self(Pattern::new(
            r"(?i)\s*\((?:film|serie|series|TV|miniserie|programma|movie|television)[^)]*\)$",
        ))
    }
    pub fn name(&self, name: &str) -> String {
        self.0.replace_all(name, "").trim().to_owned()
    }
}

/// The names of items, in English.
pub struct Labels(Map<String, Value>);
impl Labels {
    pub fn read(folder: &Folder) -> Result<Self> {
        folder.json("labels").map(Self)
    }
    pub fn name(&self, item: &str) -> &str {
        let names = self.0.get(item).and_then(Value::as_array);
        names
            .and_then(|names| names.first()?.as_str())
            .unwrap_or_default()
    }
    fn names(&self, items: &[String]) -> Vec<String> {
        items
            .iter()
            .map(|item| self.name(item).to_owned())
            .collect()
    }
}
/// Those the app does not list at all (`apps/veylo/src/atlas.rs`).
pub fn never() -> Result<BTreeSet<u32>> {
    let source = std::fs::read_to_string(root()?.join("apps/veylo/src/atlas.rs"))?;
    let list = source
        .split_once("const NEVER: ")
        .and_then(|(_, rest)| rest.split_once("= [")?.1.split(']').next());
    let list = list.context("atlas.rs does not say whom never to list")?;
    Ok(list
        .split(',')
        .filter_map(|number| number.trim().parse().ok())
        .collect())
}

/// The numbers of a table at IMDb, and how many Wikipedias have each, by item: of two the first number counts, and the
/// last count.
pub fn numbers(folder: &Folder, kind: &str) -> Result<HashMap<String, (u32, i64)>> {
    let is_one = Pattern::new(r#"^"tt(\d{5,9})"$"#);
    let mut numbers = HashMap::new();
    for row in folder.rows(&format!("{kind}_id"))? {
        let [q, number, links] = &row[..] else {
            continue;
        };
        let Some(found) = is_one.find(number) else {
            continue;
        };
        let links = links.parse().unwrap_or(0);
        let number = found[1].parse().context("a number")?;
        numbers
            .entry(item(q).to_owned())
            .or_insert((number, links))
            .1 = links;
    }
    Ok(numbers)
}
/// The titles of a kind, `film` or `tv`, that were picked.
pub fn load(folder: &Folder, kind: &str, labels: &Labels) -> Result<Vec<Title>> {
    let is_series = kind == "tv";
    let table = |name: &str| format!("{kind}_{name}");
    let numbers = numbers(folder, kind)?;
    let texts = |name: &str| folder.texts(&table(name));
    let items = |name: &str| folder.items(&table(name));
    let json = |name: &str| folder.json(name);
    let (en, it, mul, own) = (texts("en")?, texts("it")?, texts("mul")?, texts("orig")?);
    let (genre, country, class) = (items("genre")?, items("country")?, items("class")?);
    let (director, creator, cast) = (items("director")?, items("creator")?, items("cast")?);
    let (subject, series, award) = (items("subject")?, items("series")?, items("award")?);
    let (based, writer, lang) = (items("based")?, items("writer")?, items("lang")?);
    let (date, end) = (folder.many(&table("date"))?, folder.many(&table("end"))?);
    let minutes = folder.many(&table("minutes"))?;
    let (views_en, views_it) = (
        json(&format!("views_{kind}_en"))?,
        json(&format!("views_{kind}_it"))?,
    );
    let cats = json(&format!("cats_{kind}"))?;
    let (box_it, box_en) = (
        json(&format!("box_{kind}_it"))?,
        json(&format!("box_{kind}_en"))?,
    );
    let (aka_it, aka_en) = (texts("aka_it")?, texts("aka_en")?);
    let mut picked = folder.list(&format!("pick_{kind}"))?;
    if picked.is_empty() {
        picked = numbers.keys().cloned().collect();
    }
    picked.sort_unstable();
    picked.dedup();

    let says = [
        NONE_OF_THESE,
        SHORT,
        FORMATS,
        SHOWS,
        STORIES,
        LISTS,
        "animat|anime",
        "documentar",
    ];
    let [out_altogether, short, formats, shows, stories, lists, animated, documentary] =
        says.map(Said::new);
    let (tidy, kinds, never) = (Tidy::new(), Kinds::new(), never()?);
    let is_year = Pattern::new(r"^(?:18|19|20)\d\d-");
    let years = |values: &[String]| -> Vec<u16> {
        let years = values.iter().filter(|value| is_year.is_match(value));
        let mut years: Vec<u16> = years.filter_map(|value| value[..4].parse().ok()).collect();
        years.sort_unstable();
        years
    };
    let first = |all: &[String]| all.first().cloned().unwrap_or_default();
    let count =
        |views: &Map<String, Value>, q: &str| views.get(q).and_then(Value::as_i64).unwrap_or(0);

    let mut titles = Vec::new();
    for q in picked {
        let Some((imdb, links)) = numbers.get(&q).filter(|(imdb, _)| !never.contains(imdb)) else {
            continue;
        };
        let genres = labels.names(genre.get(&q)).join(" | ");
        let classes = labels.names(class.get(&q)).join(" | ");
        let categories = strings(cats.get(&q));
        if out_altogether.is_in(&genres) || short.is_in(&classes) {
            continue;
        }
        let (told_it, told_en) = (strings(box_it.get(&q)), strings(box_en.get(&q)));
        let told = |box_: &[String], what: &str| -> Vec<String> {
            box_.iter()
                .filter_map(|line| line.strip_prefix(what))
                .map(str::to_owned)
                .collect()
        };
        let in_box: Vec<String> = told(&told_it, "g:")
            .iter()
            .flat_map(|genres| genres.split(','))
            .map(|genre| genre.trim().to_owned())
            .collect();
        if is_series {
            let of_format = formats.is_in(&format!("{genres} | {classes}"));
            if of_format || in_box.first().is_some_and(|first| shows.is_in(first)) {
                continue;
            }
            let says = format!("{genres} | {}", in_box.join(" | "));
            if classes == "television program" && !stories.is_in(&says) {
                continue;
            }
        }
        let mut names = [en.get(&q), mul.get(&q), own.get(&q)].into_iter();
        let english = tidy.name(&first(
            names.find(|names| !names.is_empty()).unwrap_or_default(),
        ));
        if english.is_empty() || english.len() > 200 {
            continue;
        }
        let italian = tidy.name(&first(it.get(&q)));
        let lower = [english.to_lowercase(), italian.to_lowercase()];
        let mut original = own.get(&q).iter().map(|name| tidy.name(name));
        let original = original
            .find(|name| !lower.contains(&name.to_lowercase()))
            .unwrap_or_default();
        let mut words = labels.names(subject.get(&q));
        words.extend_from_slice(&categories);
        let (begun, ended) = (years(date.get(&q)), years(end.get(&q)));
        // Some are in seconds or hours; those are left out.
        let long = minutes
            .get(&q)
            .iter()
            .map(|minutes| minutes.trim_matches('"').parse().unwrap_or(0.));
        let long = long
            .filter(|long: &f64| 1. < *long && *long <= 600.)
            .map(f64::round_ties_even)
            .next();
        let mut from: Vec<String> = Vec::new();
        for name in labels.names(country.get(&q)) {
            let called = CALLED.iter().find(|(known, _)| *known == name);
            let name = called.map_or(name, |(_, called)| (*called).to_owned());
            if !from.contains(&name) {
                from.push(name);
            }
        }
        // A series is its creator's before it is that of whoever directed an episode.
        let directors = match (is_series, creator.get(&q), director.get(&q)) {
            (true, [], directors) => &directors[..directors.len().min(2)],
            (true, creators, _) => creators,
            (false, _, directors) => directors,
        };
        let mut aka = aka_it.get(&q).to_vec();
        aka.extend_from_slice(aka_en.get(&q));
        let in_series = series
            .get(&q)
            .iter()
            .filter(|one| !lists.is_in(labels.name(one)));
        let also = |said: &Said, name: &str| {
            if said.is_in(&classes) {
                format!(" | {name}")
            } else {
                String::new()
            }
        };
        titles.push(Title {
            imdb: *imdb,
            is_series,
            links: *links,
            it: if italian == english || italian.len() > 200 {
                String::new()
            } else {
                italian
            },
            en: english,
            own: if original.len() <= 200 {
                original
            } else {
                String::new()
            },
            year: begun.first().copied().unwrap_or(0),
            until: ended.last().copied().unwrap_or(0),
            minutes: long.unwrap_or(0.) as u16,
            genres: genres.clone()
                + &also(&animated, "animated")
                + &also(&documentary, "documentary"),
            words: words.join(" | "),
            kinds: kinds.of(categories.iter().map(String::as_str)),
            categories,
            in_box,
            billed_by: [told(&told_en, "a:"), told(&told_it, "a:")],
            aka,
            country: from,
            lang: lang.get(&q).to_vec(),
            directors: directors.to_vec(),
            cast: cast.get(&q).to_vec(),
            writers: writer.get(&q).to_vec(),
            subject: subject.get(&q).to_vec(),
            series: in_series.cloned().collect(),
            based: based.get(&q).to_vec(),
            oscar: award.get(&q).iter().any(|award| award == BEST_PICTURE),
            views: count(&views_en, &q),
            views_it: count(&views_it, &q),
            q,
            ..Title::default()
        });
    }
    Ok(titles)
}

/// Which country a film is from: of a co-production's, the ones its article's categories put it under, or else the
/// ones whose language it speaks. An American film with Italian money is no Italian film.
pub fn homes(titles: &mut [Title]) {
    let mut spoken: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for title in titles.iter() {
        if let [country] = &title.country[..] {
            let spoken = spoken.entry(country.clone()).or_default();
            title
                .lang
                .iter()
                .for_each(|lang| *spoken.entry(lang.clone()).or_default() += 1);
        }
    }
    let is_own = |country: &str, lang: &String| {
        spoken.get(country).is_some_and(|spoken| {
            let all: usize = spoken.values().sum();
            spoken.get(lang).is_some_and(|many| many * 10 >= all)
        })
    };
    let year = Pattern::new(r"^\d{4}s? ");
    let from =
        FROM.map(|(country, called)| (country, Pattern::new(&format!(r"(?:^|\|)(?:{called}) "))));
    for title in titles.iter_mut().filter(|title| title.country.len() > 1) {
        // "1972 American films", "Italian crime drama films"; not "1972 Italian-language films".
        let said = title
            .categories
            .iter()
            .map(|category| year.replace_all(category, "").to_lowercase());
        let said = said.collect::<Vec<_>>().join("|");
        let is_under = |country: &&String| {
            let called = from.iter().find(|(name, _)| name == country);
            called.is_some_and(|(_, called)| called.is_match(&said))
        };
        let under: Vec<String> = title.country.iter().filter(is_under).cloned().collect();
        if !under.is_empty() {
            title.country = under;
        } else if !title.lang.is_empty() {
            let here = title
                .country
                .iter()
                .filter(|country| title.lang.iter().any(|lang| is_own(country, lang)));
            let here: Vec<String> = here.cloned().collect();
            title.country = if here.is_empty() {
                vec![title.country.swap_remove(0)]
            } else {
                here
            };
        }
    }
}

/// Counts as parts of the largest, on a logarithmic scale.
pub fn scale(most: Option<i64>) -> impl Fn(i64) -> f64 {
    let top = (most.unwrap_or(1) as f64).ln_1p();
    let top = if top == 0. { 1. } else { top };
    move |count| (count as f64).ln_1p() / top
}
/// How well known each is: the world's (English readers, and how many languages have it) and Italy's.
pub fn fame(titles: &mut [Title]) {
    let christmas = super::genres::bit("Christmas");
    let links = scale(titles.iter().map(|title| title.links).max());
    let en = scale(titles.iter().map(|title| title.views).max());
    let it = scale(titles.iter().map(|title| title.views_it).max());
    for title in titles {
        // The views are of two months; a Christmas film is not that famous in July.
        let season = if title.mask & christmas != 0 {
            0.12
        } else {
            0.
        };
        let links = links(title.links);
        title.fame = 0.5 * links + 0.5 * (en(title.views) - season).max(0.);
        title.fame_it = 0.3 * links + 0.7 * (it(title.views_it) - season).max(0.);
    }
}

/// Not for a shelf, and never like anything else: found by its whole name only. What says so in a title's genres and
/// categories, unless it is better known than the number beside it (many a famous film is called erotic too); who made
/// it; or its number (Cousins in Love, Bilitis, Laura, Pretty Baby, Beau-pere, Nene, In the Realm of the Senses,
/// Salo).
const ADULT: [(&str, f64); 4] = [
    (
        r"commedia sexy|softcore|pink films?\b|hentai|unsimulated|pornographic",
        9.,
    ),
    (
        concat!(
            r"erotic|sexploitation|nunsploitation|nazi exploitation|women in prison|\becchi\b|\bbdsm\b",
            " but not erotic comedy film stubs"
        ),
        0.6,
    ),
    ("erotic comedy film stubs", 0.5),
    ("nazi (antisemitic )?propaganda films", 9.),
];
const ADULT_MAKERS: [&str; 12] = [
    "Andrew Blake",
    "David Hamilton",
    "Gerard Damiano",
    "Jean Rollin",
    "Jesús Franco",
    "Joe D'Amato",
    "Just Jaeckin",
    "Radley Metzger",
    "Rocco Siffredi",
    "Russ Meyer",
    "Tinto Brass",
    "Walerian Borowczyk",
];
/// The last one is the Klan's praise (The Birth of a Nation).
const BY_NAME_ONLY: [u32; 9] = [81614, 75753, 79449, 78111, 82054, 76445, 74102, 73650, 4972];
pub fn hide(titles: &mut [Title], who: &Map<String, Value>) {
    let adult = ADULT.map(|(words, least)| (Said::new(words), least));
    let sex_comedy = Said::new("sex comed");
    for title in titles {
        let (said, known) = (format!("{} | {}", title.genres, title.words), title.known());
        let makes = |director: &String| {
            let name = who.get(director).and_then(|who| who.get("en")?.as_str());
            name.is_some_and(|name| ADULT_MAKERS.contains(&name))
        };
        title.hidden = BY_NAME_ONLY.contains(&title.imdb)
            || adult
                .iter()
                .any(|(words, least)| known < *least && words.is_in(&said))
            || known < 0.6 && sex_comedy.is_in(&title.genres)
            || title.directors.iter().any(makes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_say_what_a_film_is_like() {
        let kinds = Kinds::new();
        let said = kinds.of([
            "2010s English-language science fiction action films",
            "American science fiction action films",
            "Films set in Rome",
            "Films shot in Almería",
            "Films directed by Sergio Leone",
            "1969 films",
        ]);
        let wanted = [
            ("science fiction action films".to_owned(), 1.),
            ("films set in rome".to_owned(), 0.4),
        ];
        assert_eq!(said, wanted);
    }
    #[test]
    fn notes_behind_a_name_go() {
        let tidy = Tidy::new();
        assert_eq!(tidy.name("Belfast (film 2021)"), "Belfast");
        assert_eq!(tidy.name("Dune (Part Two)"), "Dune (Part Two)");
        assert_eq!(
            tidy.name("Lost (serie televisiva) "),
            "Lost (serie televisiva)"
        );
    }
    #[test]
    fn a_film_is_from_where_its_article_says() {
        let title = |country: &[&str], lang: &[&str], categories: &[&str]| {
            let all = |all: &[&str]| all.iter().map(ToString::to_string).collect();
            Title {
                country: all(country),
                lang: all(lang),
                categories: all(categories),
                ..Title::default()
            }
        };
        let mut titles = [
            title(&["Italy"], &["it"], &[]),
            title(
                &["Italy", "United States"],
                &["en"],
                &["1972 American films", "1972 Italian-language films"],
            ),
            title(&["France", "Italy"], &["it"], &[]),
            title(&["France", "Spain"], &["xx"], &[]),
        ];
        homes(&mut titles);
        assert_eq!(titles[1].country, ["United States"]);
        assert_eq!(titles[2].country, ["Italy"]);
        assert_eq!(titles[3].country, ["France"]);
    }
    #[test]
    fn the_app_says_whom_never_to_list() {
        assert!(!never().unwrap().is_empty());
    }
}
