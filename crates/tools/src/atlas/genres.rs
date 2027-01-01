//! What a title is: its genres and themes, and how much of it each is.

use std::collections::{BTreeMap, BTreeSet};

use veylo_base::pattern::Pattern;

use super::titles::Title;

/// How many of [`GENRES`] are plain ones.
pub const PLAIN: usize = 20;
/// Plain genres first (`atlas/browse.rs` PLAIN_GENRES counts them), then the themes. Each is a pattern over the
/// English names of a title's genres at Wikidata.
pub const GENRES: [(&str, Option<&str>); 41] = [
    (
        "Action",
        Some(r"\baction\b|martial arts|kung fu|wuxia|ninja|girls with guns|swashbuckler"),
    ),
    (
        "Adventure",
        Some(r"adventure|pirate|treasure hunt|swashbuckler|sword and sorcery|survival film"),
    ),
    ("Animation", Some(r"\banimated\b|\banime\b")),
    ("Biography", Some(r"biograph|biopic")),
    (
        "Comedy",
        Some(r"comed|parody|satir|slapstick|farce|commedia|mockumentary|sitcom"),
    ),
    (
        "Crime",
        Some(r"crime|gangster|mafia|heist|police|detective|hood film|poliziott|noir|prison"),
    ),
    (
        "Documentary",
        Some(r"documentar|docufiction but not pseudo-documentar"),
    ),
    ("Drama", Some(r"drama|tragedy|melodrama")),
    (
        "Family",
        Some(r"family film|family television|children's|fairy tale"),
    ),
    (
        "Fantasy",
        Some(r"fantas|fairy tale|sword and sorcery|magic realist"),
    ),
    (
        "History",
        Some(r"histor|period drama|medieval|sword-and-sandal|\bepic film|jidaigeki"),
    ),
    (
        "Horror",
        Some(r"horror|slasher|splatter|zombie|cannibal|found footage"),
    ),
    (
        "Musical",
        Some(r"musical|opera film|dance film|concert film|rockumentary"),
    ),
    ("Mystery", Some(r"mystery|giallo|detective|whodunit")),
    ("Romance", Some(r"romance|romantic")),
    (
        "Sci-Fi",
        Some(
            r"science fiction|cyberpunk|space opera|dystop|time-travel|alien invasion|kaiju|mecha|steampunk|apocalyptic",
        ),
    ),
    (
        "Sport",
        Some(
            r"\bsport|boxing|football film|basketball|baseball|athletics|racing film|martial arts tournament",
        ),
    ),
    ("Thriller", Some(r"thriller|suspense")),
    (
        "War",
        Some(r"\bwar film|\bwar drama|partisan film|anti-war|euro war|war television"),
    ),
    ("Western", Some(r"western")),
    ("Romantic comedy", Some(r"romantic comedy|screwball")),
    (
        "Gangsters and mafia",
        Some(r"gangster|mafia|hood film|poliziott|yakuza|triad"),
    ),
    ("Superheroes", Some(r"superhero")),
    ("Spies", Some(r"\bspy\b|espionage")),
    ("Heists", Some(r"heist|caper")),
    ("Spaghetti western", Some(r"spaghetti western")),
    ("Christmas", Some(r"christmas")),
    ("Giallo", Some(r"giallo")),
    ("Noir", Some(r"film noir|neo-noir|noir fiction")),
    (
        "Psychological thriller",
        Some(r"psychological (thriller|horror)"),
    ),
    ("Black comedy", Some(r"black comedy")),
    (
        "Horror comedy",
        Some(r"(comedy horror|zombie comedy|horror comedy)"),
    ),
    ("Zombies", Some(r"zombie")),
    ("Vampires", Some(r"vampire")),
    ("Ghosts", Some(r"ghost film|supernatural horror|haunted")),
    ("Time travel", Some(r"time-travel|time travel|time loop")),
    ("End of the world", Some(r"apocalyptic|dystop")),
    ("Disasters", Some(r"disaster")),
    (
        "Martial arts",
        Some(r"martial arts|kung fu|wuxia|ninja|samurai|bruceploitation"),
    ),
    (
        "Coming of age",
        Some(r"coming-of-age|teen film|high school film"),
    ),
    ("Best Picture Oscar", None),
];
/// Said by a title's subjects and categories rather than by its genre.
pub const BY_WORDS: [(&str, &str); 18] = [
    (
        "Gangsters and mafia",
        r"american mafia|sicilian mafia|\bmafia|camorra|yakuza|organized crime|gangsters|ndrangheta",
    ),
    ("Superheroes", r"superhero|marvel cinematic|dc extended"),
    (
        "Spies",
        r"\bspies\b|\bspy\b|espionage|james bond|cia officers",
    ),
    ("Heists", r"heist|bank robber"),
    ("Christmas", r"christmas"),
    ("Zombies", r"zombie"),
    ("Vampires", r"vampire|dracula"),
    ("Ghosts", r"ghosts|haunted"),
    ("Time travel", r"time travel|time loop"),
    (
        "End of the world",
        r"post-apocalyptic|apocalyptic|dystopian",
    ),
    ("Disasters", r"disaster films"),
    ("Martial arts", r"martial arts|kung fu"),
    ("Coming of age", r"coming-of-age|teen (comedy|drama)"),
    ("Romantic comedy", r"romantic comedy"),
    ("Black comedy", r"black comedy"),
    ("Horror comedy", r"comedy horror|horror comedy"),
    ("Psychological thriller", r"psychological thriller"),
    ("Noir", r"film noir|neo-noir"),
];
/// How the plain genres are called in the categories of an article. Editors choose those with more care than
/// Wikidata's genres, which make an adventure of Shutter Island and a horror of Coco: where an article has any, they
/// decide, but for the genres the categories do not always tell.
pub const IN_CATEGORIES: [(&str, &str); 20] = [
    ("Action", r"\baction\b|martial arts|kung fu|swashbuckler"),
    ("Adventure", r"adventure|swashbuckler|pirate"),
    (
        "Animation",
        r"\banimated (\w+ )*(films|television|series)|\banime\b",
    ),
    ("Biography", r"biographical"),
    (
        "Comedy",
        r"comedy|comedies|commedia|parod|slapstick|sitcom but not comedy-drama|comedy drama",
    ),
    (
        "Crime",
        r"\bcrime (comedy|drama|film|television|thriller|action)|gangster|mafia (films|television|comedy)|heist films|police|detective (films|television)|film noir|neo-noir|prison (films|drama)|poliziott|true crime",
    ),
    ("Documentary", r"documentary (films|television)"),
    ("Drama", r"drama|tragedy"),
    ("Family", r"children's|children and family|family films"),
    ("Fantasy", r"\bfantasy|fairy tale|sword and sorcery"),
    ("History", r"historical|costume drama|sword-and-sandal"),
    ("Horror", r"horror|slasher|splatter|zombie|cannibal"),
    (
        "Musical",
        r"\bmusical|dance films|opera films but not space opera films",
    ),
    ("Mystery", r"mystery|detective (films|television)|giallo"),
    (
        "Romance",
        r"romantic|romance (films|television|drama) but not planetary romance",
    ),
    (
        "Sci-Fi",
        r"science fiction|cyberpunk|dystopian|kaiju|space opera",
    ),
    ("Sport", r"sports|boxing|racing films"),
    ("Thriller", r"thriller|giallo"),
    (
        "War",
        r"\bwar( i| ii)? (films|drama|television|epic|adventure|comedy|romance)|anti-war",
    ),
    (
        "Western",
        r"western \(genre\)|spaghetti western|neo-western|westerns\b|western (comedy|drama|horror)",
    ),
];
/// The genres in the box on an Italian article's page, the one that says most first.
pub const IN_BOXES: [(&str, &str); 44] = [
    ("drammatico", "Drama"),
    ("dramma", "Drama"),
    ("commedia", "Comedy"),
    ("comico", "Comedy"),
    ("satirico", "Comedy"),
    ("satira", "Comedy"),
    ("parodistico", "Comedy"),
    ("parodia", "Comedy"),
    ("thriller", "Thriller"),
    ("azione", "Action"),
    ("avventura", "Adventure"),
    ("fantascienza", "Sci-Fi"),
    ("horror", "Horror"),
    ("orrore", "Horror"),
    ("sentimentale", "Romance"),
    ("romantico", "Romance"),
    ("fantastico", "Fantasy"),
    ("fantasy", "Fantasy"),
    ("fiabesco", "Fantasy"),
    ("animazione", "Animation"),
    ("storico", "History"),
    ("in costume", "History"),
    ("epico", "History"),
    ("biblico", "History"),
    ("biografico", "Biography"),
    ("musicale", "Musical"),
    ("musical", "Musical"),
    ("poliziesco", "Crime"),
    ("gangster", "Crime"),
    ("crimine", "Crime"),
    ("noir", "Crime"),
    ("western", "Western"),
    ("guerra", "War"),
    ("bellico", "War"),
    ("giallo", "Mystery"),
    ("documentario", "Documentary"),
    ("spionaggio", "Thriller"),
    ("sportivo", "Sport"),
    ("sport", "Sport"),
    ("famiglia", "Family"),
    ("per ragazzi", "Family"),
    ("commedia drammatica", "Comedy"),
    ("commedia romantica", "Comedy"),
    ("dramma adolescenziale", "Drama"),
];
/// The genres a theme is at home in: a film of none of them has it by the way. Eyes Wide Shut is no Christmas film
/// for that, nor is Corpse Bride one about zombies.
pub const AT_HOME_IN: [(&str, &[&str]); 14] = [
    (
        "Christmas",
        &[
            "Animation",
            "Comedy",
            "Family",
            "Fantasy",
            "Musical",
            "Romance",
        ],
    ),
    ("Zombies", &["Horror"]),
    ("Ghosts", &["Fantasy", "Horror", "Mystery"]),
    ("Vampires", &["Fantasy", "Horror", "Romance"]),
    ("Psychological thriller", &["Horror", "Mystery", "Thriller"]),
    ("Noir", &["Crime", "Mystery", "Thriller"]),
    ("Gangsters and mafia", &["Crime"]),
    ("Heists", &["Comedy", "Crime", "Thriller"]),
    ("Superheroes", &["Action", "Animation", "Sci-Fi"]),
    ("Spies", &["Action", "Thriller"]),
    ("Time travel", &["Comedy", "Fantasy", "Sci-Fi"]),
    ("Martial arts", &["Action"]),
    ("End of the world", &["Action", "Horror", "Sci-Fi"]),
    ("Disasters", &["Action", "Adventure", "Drama", "Thriller"]),
];
/// What a category calls a film from a country.
pub const FROM: [(&str, &str); 28] = [
    ("Italy", r"italian"),
    ("United States", r"american"),
    ("United Kingdom", r"british|english|scottish"),
    ("France", r"french"),
    ("Germany", r"german"),
    ("Spain", r"spanish"),
    ("Japan", r"japanese"),
    ("South Korea", r"south korean"),
    ("India", r"indian"),
    ("China", r"chinese"),
    ("Hong Kong", r"hong kong"),
    ("Canada", r"canadian"),
    ("Australia", r"australian"),
    ("Sweden", r"swedish"),
    ("Denmark", r"danish"),
    ("Belgium", r"belgian"),
    ("Austria", r"austrian"),
    ("Switzerland", r"swiss"),
    ("Poland", r"polish"),
    ("Mexico", r"mexican"),
    ("Brazil", r"brazilian"),
    ("Argentina", r"argentine"),
    ("Ireland", r"irish"),
    ("Netherlands", r"dutch"),
    ("Russia", r"russian"),
    ("Soviet Union", r"soviet"),
    ("Czechoslovakia", r"czechoslovak"),
    ("Turkey", r"turkish"),
];
/// Categories do not always say these.
const ALSO_WIKIDATA: [&str; 3] = ["Animation", "Documentary", "Family"];
/// A Christmas film, not one that only happens at Christmas.
const SET_AT_CHRISTMAS: &str = "set (around|at|during|on) christmas";
/// A theme brings its genre along.
const WITH_IT: [(&str, &str); 8] = [
    ("Romantic comedy", "Comedy"),
    ("Romantic comedy", "Romance"),
    ("Black comedy", "Comedy"),
    ("Horror comedy", "Horror"),
    ("Spaghetti western", "Western"),
    ("Giallo", "Thriller"),
    ("Zombies", "Horror"),
    ("Psychological thriller", "Thriller"),
];

/// Words that are looked for, large or small; those behind "but not" are taken out of the text before.
pub struct Said {
    pattern: Pattern,
    not: Vec<&'static str>,
}
impl Said {
    pub fn new(words: &'static str) -> Self {
        let (words, not) = words.split_once(" but not ").unwrap_or((words, ""));
        Self {
            pattern: Pattern::new(&format!("(?i){words}")),
            not: not.split('|').filter(|not| !not.is_empty()).collect(),
        }
    }
    pub fn is_in(&self, text: &str) -> bool {
        if self.not.is_empty() {
            return self.pattern.is_match(text);
        }
        let plain = self
            .not
            .iter()
            .fold(text.to_lowercase(), |text, not| text.replace(not, "\u{1}"));
        self.pattern.is_match(&plain)
    }
}

/// All that is looked for, read once.
pub struct Genres {
    genres: Vec<(&'static str, Option<Said>)>,
    by_words: BTreeMap<&'static str, Said>,
    in_categories: BTreeMap<&'static str, Said>,
    at_christmas: Said,
    half_comedy: Said,
    half_or_satire: Said,
    whole_comedy: Said,
}
type Names = BTreeSet<&'static str>;
impl Genres {
    pub fn new() -> Self {
        let all = |table: &[(&'static str, &'static str)]| {
            let all = table.iter().map(|(name, words)| (*name, Said::new(words)));
            all.collect::<BTreeMap<_, _>>()
        };
        Self {
            genres: GENRES
                .iter()
                .map(|(name, words)| (*name, words.map(Said::new)))
                .collect(),
            by_words: all(&BY_WORDS),
            in_categories: all(&IN_CATEGORIES),
            at_christmas: Said::new(SET_AT_CHRISTMAS),
            half_comedy: Said::new("comedy[- ]drama"),
            half_or_satire: Said::new("comedy[- ]drama|satirical"),
            whole_comedy: Said::new("comedy|parody but not comedy drama"),
        }
    }
    /// The bits of a title's genres and themes, of the ones that are the most of what it is, and how much of it each
    /// is.
    pub fn facets(&self, title: &Title) -> (u64, u64, u64) {
        let is_plain = |name: &&str| self.in_categories.contains_key(*name);
        let said =
            |said: &Option<Said>| said.as_ref().is_some_and(|said| said.is_in(&title.genres));
        let by_genre: Names = self
            .genres
            .iter()
            .filter(|(_, words)| said(words))
            .map(|(name, _)| *name)
            .collect();
        let in_words = self
            .by_words
            .iter()
            .filter(|(_, words)| words.is_in(&title.words));
        let by_words: Names = in_words.map(|(name, _)| *name).collect();
        let kinds: Vec<&str> = title.kinds.iter().map(|(kind, _)| &**kind).collect();
        let kinds_text = kinds.join(" | ");
        let in_categories = self
            .in_categories
            .iter()
            .filter(|(_, words)| words.is_in(&kinds_text));
        let mut by_category: Names = in_categories.map(|(name, _)| *name).collect();
        let mut by_box: Vec<&str> = Vec::new();
        for genre in &title.in_box {
            let known = IN_BOXES.iter().find(|(name, _)| name == genre);
            by_box.extend(
                known
                    .map(|(_, genre)| *genre)
                    .filter(|genre| !by_box.contains(genre)),
            );
        }
        let mut plain: Names = by_genre.iter().copied().filter(is_plain).collect();
        let also = |plain: &Names| -> Names {
            plain
                .iter()
                .copied()
                .filter(|name| ALSO_WIKIDATA.contains(name))
                .collect()
        };
        if !by_category.is_empty() {
            // A comedy-drama is a comedy when it is called one elsewhere too.
            if plain.contains("Comedy")
                && self.half_or_satire.is_in(&kinds_text)
                && self.whole_comedy.is_in(&title.genres)
            {
                by_category.insert("Comedy");
            }
            plain = &by_category | &also(&plain);
        } else if !by_box.is_empty() {
            plain = also(&plain);
        }
        plain.extend(&by_box);
        // A documentary is called one by more than a slip in Wikidata.
        if !by_box.is_empty()
            && !by_box.contains(&"Documentary")
            && !by_category.contains("Documentary")
        {
            plain.remove("Documentary");
        }
        let themes = by_genre.iter().copied().filter(|name| !is_plain(name));
        let mut has: Names = plain
            .iter()
            .chain(&by_words)
            .copied()
            .chain(themes)
            .collect();
        if title.oscar {
            has.insert("Best Picture Oscar");
        }
        if has.contains("Comedy") && has.contains("Horror") {
            has.insert("Horror comedy");
        }

        // How much of it each genre is, by its place in the box and by how many categories name it; a comedy-drama is
        // half a comedy.
        let count = |said: &Said| kinds.iter().filter(|kind| said.is_in(kind)).count() as f64;
        let mut named: BTreeMap<&str, f64> = self
            .in_categories
            .iter()
            .map(|(name, said)| (*name, count(said)))
            .collect();
        *named.entry("Comedy").or_default() += 0.5 * count(&self.half_comedy);
        let most = named.values().copied().fold(0., f64::max);
        let mut share: BTreeMap<&str, f64> = BTreeMap::new();
        for name in &plain {
            let mut told = Vec::new();
            if !by_box.is_empty() {
                let place = by_box.iter().position(|one| one == name);
                told.push(place.map_or(0., |place| [1., 0.7, 0.45, 0.3][place.min(3)]));
            }
            if most > 0. {
                told.push(named[name] / most);
            }
            let much = match told.len() {
                0 if plain.len() <= 2 => 1.,
                0 => 0.5,
                many => told.iter().sum::<f64>() / many as f64,
            };
            share.insert(name, much);
        }
        let of = |share: &BTreeMap<&str, f64>, name: &str| share.get(name).copied().unwrap_or(0.);
        // A theme is what it is about when its genre says so, or more than one category does: Rocky is an "American
        // Christmas film" too.
        for name in has.iter().filter(|name| !is_plain(name)) {
            let words = self.by_words.get(name);
            let times = words.map_or(0, |words| {
                let times = title.categories.iter();
                times
                    .filter(|one| words.is_in(one) && !self.at_christmas.is_in(one))
                    .count()
            });
            let homes = AT_HOME_IN.iter().find(|(theme, _)| theme == name);
            let at_home =
                homes.is_none_or(|(_, homes)| homes.iter().any(|home| of(&share, home) >= 0.4));
            let by_genre = by_genre.contains(name) && (times > 0 || title.categories.is_empty());
            let told = words.is_none() || times >= 2 || by_genre;
            share.insert(name, if told && at_home { 1. } else { 0. });
        }
        // A film that is as much a comedy as a romance is a romantic comedy, whoever forgot to say so.
        let both = of(&share, "Comedy").min(of(&share, "Romance"));
        if both >= 0.5 && !has.contains("Horror") && !has.contains("Action") {
            has.insert("Romantic comedy");
            share.insert("Romantic comedy", 1.);
        }
        // Lady and the Tramp is called one too, but it is a cartoon to everybody.
        if of(&share, "Animation") >= 0.5 {
            share.insert("Romantic comedy", 0.);
        }
        let both = of(&share, "Comedy").min(of(&share, "Horror"));
        share.insert("Horror comedy", of(&share, "Horror comedy").max(both));
        for (theme, genre) in WITH_IT {
            if has.contains(theme) {
                has.insert(genre);
            }
        }
        // Four steps for a genre, yes or no for a theme (atlas.rs `share`).
        let (mut all, mut main, mut steps) = (0, 0, 0);
        for (at, (name, _)) in GENRES
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| has.contains(name))
        {
            all |= 1 << at;
            let much = of(&share, name);
            if much >= 0.5 {
                main |= 1 << at;
            }
            if at < PLAIN {
                steps |= ((much * 4.) as u64).min(3) << (2 * at);
            } else if much >= 0.5 {
                steps |= 1 << (PLAIN + at);
            }
        }
        (all, main, steps)
    }
}
/// The bit of a genre, by its name.
pub fn bit(name: &str) -> u64 {
    GENRES
        .iter()
        .position(|(genre, _)| *genre == name)
        .map_or(0, |at| 1 << at)
}
pub fn names(mask: u64) -> Vec<&'static str> {
    let genres = GENRES.iter().enumerate();
    genres
        .filter(|(at, _)| mask >> at & 1 == 1)
        .map(|(_, (name, _))| *name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facets(
        genres: &str,
        categories: &[&str],
        in_box: &[&str],
    ) -> (Vec<&'static str>, Vec<&'static str>) {
        let title = Title {
            genres: genres.into(),
            words: categories.join(" | "),
            kinds: super::super::titles::Kinds::new().of(categories.iter().copied()),
            categories: categories.iter().map(ToString::to_string).collect(),
            in_box: in_box.iter().map(ToString::to_string).collect(),
            ..Title::default()
        };
        let (all, main, _) = Genres::new().facets(&title);
        (names(all), names(main))
    }

    #[test]
    fn editors_know_better_than_wikidata() {
        let (all, main) = facets(
            "drama film | horror film",
            &["American drama films", "1999 films"],
            &[],
        );
        assert_eq!((all, main), (vec!["Drama"], vec!["Drama"]));
        let (all, _) = facets("pseudo-documentary film", &[], &[]);
        assert!(all.is_empty());
        let (_, main) = facets("drama film", &[], &["commedia", "drammatico"]);
        assert_eq!(main, ["Comedy", "Drama"]);
    }
    #[test]
    fn a_comedy_and_a_romance_is_both() {
        let (all, main) = facets("comedy film | romance film", &[], &[]);
        assert_eq!(all, ["Comedy", "Romance", "Romantic comedy"]);
        assert_eq!(all, main);
        let (_, main) = facets("comedy drama", &["2001 comedy-drama films"], &[]);
        assert_eq!(main, ["Drama"]);
    }
    #[test]
    fn a_theme_is_what_it_is_about() {
        let rocky = ["American sports drama films", "American Christmas films"];
        let (all, main) = facets("drama film", &rocky, &[]);
        assert!(all.contains(&"Christmas") && !main.contains(&"Christmas"));
        let home = [
            "American Christmas comedy films",
            "1990s Christmas films",
            "American children's films",
        ];
        let (_, main) = facets("comedy film | christmas film", &home, &[]);
        assert!(main.contains(&"Christmas"), "{main:?}");
    }
}
