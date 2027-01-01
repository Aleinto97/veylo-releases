//! What titles are filed under: by the categories of their articles, and by Wikidata.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use veylo_base::error::Result;
use veylo_base::pattern::Pattern;

use crate::atlas::folder::{item, spaced, strings, Folder};

/// A phrase, and the titles it is true of.
pub type Themes = BTreeMap<String, BTreeSet<String>>;

/// Categories that say who made a title, when, where or in which language, not what it is about.
const MAKERS: &str = concat!(
    r"\b(directed|produced|scored|shot|edited|written|based on|screenplays?|studios?|Pictures|",
    r"Entertainment|Productions|debuts|endings|language|original|awards?|winners?|adapted|adaptations?|",
    r"sequels?|remakes?|franchise|Netflix|HBO|BBC|ABC|NBC|CBS|Fox|Disney|compan(?:y|ies)|distributed|",
    r"preserved|Registry|lost|unfinished|black-and-white|colou?r|silent|3D|IMAX|4DX|ScreenX|Dolby|D-Box|",
    r"using|featuring|by|century|\d{3,4}s?|Animation|International|Miramax|Lionsgate|StudioCanal|",
    r"Metro-Goldwyn-Mayer|United Artists|Columbia|Paramount|Universal|Warner|controvers\w+|[Cc]ensored|",
    r"television films|[Cc]inema|compositions|rated|released|Emmy|Oscar|festival|Artists|TriStar|Hallmark|",
    r"Lifetime|Syfy|Channel|Network|Showtime|Amazon|Hulu|Apple|YouTube|CW|MTV|ITV|RAI|Rai|Mediaset|",
    r"Canale)\b",
);
const NATIONS: &str = concat!(
    r"^(?:\w+[ -])?(American|British|English|French|Italian|German|Spanish|Indian|Japanese|Chinese|",
    r"Hong Kong|Canadian|Australian|Mexican|Swedish|Danish|Norwegian|Finnish|Dutch|Belgian|Polish|Czech|",
    r"Czechoslovak|Hungarian|Russian|Soviet|Turkish|Greek|Irish|Scottish|Welsh|Brazilian|Argentine|",
    r"Argentinian|Korean|Israeli|Iranian|Egyptian|Austrian|Swiss|Portuguese|Romanian|Yugoslav|Ukrainian|",
    r"Thai|Filipino|Philippine|Taiwanese|Nigerian|New Zealand|African|European|Asian|Serbian|Croatian|",
    r"Icelandic|Pakistani|Bangladeshi|Vietnamese|Indonesian|Malaysian|Singaporean|Hindi|Tamil|Telugu|",
    r"Malayalam|Kannada|Bengali|Marathi|Punjabi)\b",
);
const SORTS: [&str; 8] = [
    "films",
    "movies",
    "television series",
    "television shows",
    "programs",
    "programmes",
    "fiction",
    "animated series",
];
const ABOUT: [&str; 5] = ["about", "set in", "on", "involving", "with"];

/// The rest of a text behind one of these words and a space, and which of them it was, as it is written there.
fn behind<'t>(text: &'t str, words: &[&str]) -> Option<(&'t str, &'t str)> {
    words.iter().find_map(|word| {
        let (front, rest) = text.split_at_checked(word.len())?;
        let rest = rest.strip_prefix(' ')?;
        front.eq_ignore_ascii_case(word).then_some((front, rest))
    })
}
/// "American films about death" as what sort it is, and what is said of it.
fn about(name: &str) -> Option<(Option<&str>, &str, &str)> {
    let of = |text| {
        let (_, rest) = behind(text, &SORTS)?;
        behind(rest, &ABOUT).filter(|(_, what)| !what.is_empty())
    };
    let is_plain = |letter: char| letter.is_alphanumeric() || matches!(letter, '_' | ' ' | '-');
    let spaces = name
        .match_indices(' ')
        .map(|(at, _)| at)
        .filter(|at| *at > 0);
    let mut sorts = spaces.take_while(|at| name[..*at].chars().all(is_plain));
    let sorted = sorts.find_map(|at| {
        let (verb, what) = of(&name[at + 1..])?;
        Some((Some(&name[..at]), verb, what))
    });
    sorted.or_else(|| of(name).map(|(verb, what)| (None, verb, what)))
}
/// "Heist films" as heist.
fn sort(name: &str) -> Option<&str> {
    let tails = ["films", "movies", "television series", "animated series"];
    let fronts = tails
        .iter()
        .filter_map(|tail| name.strip_suffix(tail)?.strip_suffix(' '));
    let fronts = fronts.map(|front| front.strip_suffix(" (genre)").unwrap_or(front));
    let is_plain =
        |letter: char| letter.is_ascii_alphabetic() || matches!(letter, '\'' | ' ' | '–' | '-');
    let fronts = fronts.filter(|front| !front.is_empty() && front.chars().all(is_plain));
    fronts.min_by_key(|front| front.len())
}
/// A phrase without what stands in brackets.
fn bare(phrase: &str) -> String {
    let (mut out, mut rest) = (String::new(), phrase);
    while let Some((front, inside)) = rest.split_once('(') {
        let Some((_, behind)) = inside.split_once(')') else {
            break;
        };
        out += front;
        rest = behind;
    }
    spaced(&(out + rest))
}

/// By the categories of their articles.
pub fn filed(folder: &Folder, titles: &HashSet<String>, into: &mut Themes) -> Result<()> {
    let mut who: HashMap<String, Vec<String>> = HashMap::new();
    for kind in ["film", "tv"] {
        for (q, names) in folder
            .json(&format!("cats_{kind}"))?
            .iter()
            .filter(|(q, _)| titles.contains(*q))
        {
            for name in strings(Some(names)) {
                who.entry(name).or_default().push(q.clone());
            }
        }
    }
    let (makers, nations) = (Pattern::new(MAKERS), Pattern::new(NATIONS));
    // ("Films", but for where a name begins with it, is of somebody's company.)
    let company = Pattern::new(r"\bFilms\b");
    for (name, titles) in who {
        let is_company = company
            .find_all(&name)
            .any(|found| found.range(0).is_some_and(|place| place.start > 0));
        if is_company || makers.is_match(&name) {
            continue;
        }
        let mut add = |phrase: &str| {
            into.entry(bare(phrase))
                .or_default()
                .extend(titles.iter().cloned())
        };
        if let Some((sort, verb, what)) = about(&name) {
            add(&format!("{verb} {what}"));
            if let Some(sort) = sort.filter(|sort| !nations.is_match(sort)) {
                add(&format!("{sort} films {verb} {what}"));
            }
        } else if let Some(sort) = sort(&name) {
            if sort.split_whitespace().count() <= 4 && !nations.is_match(sort) {
                add(sort);
            }
        }
    }
    Ok(())
}
/// By what Wikidata says a title is about, of which genre, and where and when it plays, in both languages.
pub fn subjects(folder: &Folder, titles: &HashSet<String>, into: &mut Themes) -> Result<()> {
    let names = folder.json("labels")?;
    for name in ["subject", "genre", "place", "period"] {
        for kind in ["film", "tv"] {
            for row in folder.rows(&format!("{kind}_{name}"))? {
                let [q, value, ..] = &row[..] else { continue };
                let q = item(q);
                if !titles.contains(q) {
                    continue;
                }
                for name in strings(names.get(item(value)))
                    .iter()
                    .filter(|name| !name.is_empty())
                {
                    into.entry(bare(name)).or_default().insert(q.to_owned());
                }
            }
        }
    }
    Ok(())
}

/// The beginnings of the longer words.
pub fn stems(text: &str) -> HashSet<String> {
    let text = text.to_lowercase();
    let is_letter = |letter: char| letter.is_alphanumeric() && !letter.is_numeric();
    let words = text
        .split(|letter| !is_letter(letter))
        .filter(|word| word.chars().count() >= 4);
    words.map(|word| word.chars().take(5).collect()).collect()
}
/// Words of the questions that say nothing of their topic.
pub const PLAIN: &str = "film films about with from that this they their them what when where which someone people person story \
    something another cannot great world life young family over into back come comes gone goes after each \
    other must have dangers modern epic land night della delle degli nella nello qualcuno persone storia \
    mondo vita giovane famiglia grande";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_say_what_films_are_about() {
        assert_eq!(
            about("American films about death"),
            Some((Some("American"), "about", "death"))
        );
        assert_eq!(about("Films set in Rome"), Some((None, "set in", "Rome")));
        assert_eq!(
            about("Crime Films With a twist"),
            Some((Some("Crime"), "With", "a twist"))
        );
        assert_eq!(about("Films shot in Rome"), None);
        assert_eq!(
            (sort("Heist films"), sort("Western (genre) films")),
            (Some("Heist"), Some("Western"))
        );
        assert_eq!(
            (sort("Animated television series"), sort("1969 films")),
            (Some("Animated"), None)
        );
        assert_eq!(bare("about love (emotion) and (war"), "about love and (war");
    }
    #[test]
    fn who_made_it_is_no_theme() {
        let folder = veylo_base::temp::folder().unwrap();
        let here = Folder::new(folder.path());
        let cats = r#"{"Q1": ["Universal Pictures films", "Toho Films films", "Films about sharks",
            "American thriller films", "Shark films"], "Q2": ["Shark films"]}"#;
        here.keep("cats_film.json", cats).unwrap();
        let mut themes = Themes::new();
        filed(&here, &HashSet::from(["Q1".to_owned()]), &mut themes).unwrap();
        assert_eq!(themes.keys().collect::<Vec<_>>(), ["Shark", "about sharks"]);
        assert!(themes["Shark"].len() == 1);
    }
    #[test]
    fn stems_are_of_the_longer_words() {
        let stems = stems("The Città of God, 1984");
        assert_eq!(stems, HashSet::from(["città".to_owned()]));
    }
}
