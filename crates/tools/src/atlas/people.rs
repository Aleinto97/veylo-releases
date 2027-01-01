//! Who directed the titles or played in them.

use std::collections::{HashMap, HashSet};

use veylo_base::error::Result;
use veylo_base::json::{Map, Value};
use veylo_base::pattern::Pattern;

use super::folder::{strings, Folder};
use super::titles::{scale, Tidy, Title};

/// So many are in the index.
const MOST: usize = 17_000;
/// So many are told of with a title.
const CAST: usize = 12;
pub const ACTS: u8 = 1;
pub const DIRECTS: u8 = 2;
pub const WOMAN: u8 = 4;
/// What those do who play: actors, of film, of television, of the stage, with their voice alone, and comedians.
const PLAYS: [&str; 8] = [
    "Q33999",
    "Q10800557",
    "Q10798782",
    "Q2405480",
    "Q2259451",
    "Q245068",
    "Q948329",
    "Q11481802",
];
const WOMEN: [&str; 2] = ["Q6581072", "Q1052281"];

pub struct Person {
    pub q: String,
    pub name: String,
    /// The name of a portrait's file.
    pub image: String,
    pub born: u16,
    pub flags: u8,
    pub fame: f64,
    pub fame_it: f64,
    pub aka: Vec<String>,
}
fn says<'w>(who: &'w Map<String, Value>, person: &str, what: &str) -> &'w str {
    let said = who.get(person).and_then(|who| who.get(what)?.as_str());
    said.unwrap_or_default()
}

/// Puts who plays in each title in the order its articles name them, the leads first; the ones only Wikidata knows of
/// come after them.
pub fn billing(who: &Map<String, Value>, titles: &mut [Title]) {
    let by_article = ["enwiki", "itwiki"].map(|wiki| {
        let named = who.keys().map(|person| (says(who, person, wiki), person));
        named
            .filter(|(name, _)| !name.is_empty())
            .collect::<HashMap<&str, &String>>()
    });
    let note = Pattern::new(r"\s*\([^\n]*\)$");
    for title in titles {
        let mut by_name = HashMap::new();
        for person in &title.cast {
            let names = [says(who, person, "en"), says(who, person, "it")];
            by_name.extend(
                names
                    .into_iter()
                    .filter(|name| !name.is_empty())
                    .map(|name| (name, person)),
            );
        }
        let mut places: Vec<(&String, Vec<usize>)> = Vec::new();
        for (by_article, billed) in by_article.iter().zip(&title.billed_by) {
            for (place, name) in billed.iter().enumerate() {
                let bare = note.replace_all(name, "");
                let person = by_article.get(&**name).or_else(|| by_name.get(&*bare));
                let Some(person) = person else { continue };
                match places.iter_mut().find(|(known, _)| known == person) {
                    Some((_, places)) => places.push(place),
                    None => places.push((person, vec![place])),
                }
            }
        }
        // Named by one of two articles, somebody is likely lower than there; and who is named again and again plays in
        // each part of it.
        let lists = title
            .billed_by
            .iter()
            .filter(|billed| !billed.is_empty())
            .count() as f64;
        let low = |places: &[usize]| {
            (places.iter().sum::<usize>() as f64 + 6. * (lists - places.len() as f64))
                / lists.max(1.)
        };
        places.sort_by(|(_, one), (_, two)| low(one).total_cmp(&low(two)));
        let order: Vec<String> = places.iter().map(|(person, _)| (*person).clone()).collect();
        let rest: Vec<String> = title
            .cast
            .iter()
            .filter(|person| !order.contains(person))
            .cloned()
            .collect();
        title.cast = order.iter().cloned().chain(rest).collect();
        title.billing = order;
    }
}

/// `%C3%A9` as `é`.
fn decoded(file: &str) -> String {
    let (mut out, mut at) = (Vec::new(), 0);
    let bytes = file.as_bytes();
    while at < bytes.len() {
        let hex = file.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
        let byte = hex.filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()));
        match byte.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Default)]
struct Works {
    weight: f64,
    directed: usize,
    acted: usize,
}
/// Who directed or played in the titles, the best known first.
pub fn load(folder: &Folder, who: &Map<String, Value>, titles: &[Title]) -> Result<Vec<Person>> {
    let views = [folder.json("views_who_en")?, folder.json("views_who_it")?];
    let others = folder.json("who_aka")?;
    let links = |person: &str| who.get(person).and_then(|who| who.get("links")?.as_i64());
    let all = who
        .values()
        .map(|who| who.get("links").and_then(Value::as_i64).unwrap_or(0));
    let of_links = scale(all.max());
    let count = |value: &Value| value.as_i64().unwrap_or(0);
    let of_views = [0, 1].map(|wiki| scale(views[wiki].values().map(count).max()));
    let seen = |person: &str, wiki: usize| {
        let views = views[wiki].get(person).map(count);
        views.map_or(0., |views| of_views[wiki](views))
    };

    let (mut order, mut works) = (Vec::new(), HashMap::<&str, Works>::new());
    for title in titles {
        let directors = title.directors.iter().map(|person| (person, true));
        let all = directors.chain(title.cast.iter().map(|person| (person, false)));
        for (person, directs) in all {
            let works = works.entry(person).or_insert_with(|| {
                order.push(person);
                Works::default()
            });
            if directs {
                works.weight += title.fame;
                works.directed += 1;
            } else {
                works.weight += 0.5 * title.fame;
                works.acted += 1;
            }
        }
    }
    let tidy = Tidy::new();
    let mut people = Vec::new();
    for q in order {
        let Works {
            weight,
            directed,
            acted,
        } = works[&**q];
        let name = [says(who, q, "en"), says(who, q, "it")]
            .into_iter()
            .find(|name| !name.is_empty());
        let Some(name) = name.filter(|name| name.len() <= 120) else {
            continue;
        };
        let Some(links) = links(q).filter(|links| *links >= 3) else {
            continue;
        };
        let jobs = strings(who.get(q).and_then(|who| who.get("jobs")));
        let plays = jobs.iter().any(|job| PLAYS.contains(&&**job));
        // A director seen for a moment in a few films is a director.
        let few = (directed as f64 / 4.).max(2.);
        let acts = acted > 0 && (directed == 0 || plays && acted as f64 >= few);
        // Politicians and athletes who appear as themselves are not looked for here.
        if directed == 0 && !jobs.is_empty() && !plays && acted < 6 {
            continue;
        }
        let born = says(who, q, "born");
        let is_year = ["18", "19", "20"]
            .iter()
            .any(|century| born.starts_with(century))
            && born.len() == 4;
        let is_woman = WOMEN.contains(&says(who, q, "gender"));
        let (links, works) = (of_links(links), 0.25 * (weight / 12.).min(1.));
        let person = Person {
            name: tidy.name(name),
            image: decoded(says(who, q, "image")),
            born: born.parse().ok().filter(|_| is_year).unwrap_or(0),
            flags: if acts { ACTS } else { 0 }
                | if directed > 0 { DIRECTS } else { 0 }
                | if is_woman { WOMAN } else { 0 },
            fame: 0.35 * links + 0.4 * seen(q, 0) + works,
            fame_it: 0.2 * links + 0.55 * seen(q, 1) + works,
            aka: strings(others.get(q)),
            q: q.clone(),
        };
        people.push((
            person.fame.max(person.fame_it) + 0.1 * weight.min(1.),
            person,
        ));
    }
    people.sort_by(|(one, _), (two, _)| two.total_cmp(one));
    people.truncate(MOST);
    Ok(people.into_iter().map(|(_, person)| person).collect())
}
/// Who is shown with each title: those its articles name, and after them the best known.
pub fn top(titles: &mut [Title], people: &[Person]) {
    let known: HashMap<&str, f64> = people
        .iter()
        .map(|one| (&*one.q, one.fame.max(one.fame_it)))
        .collect();
    for title in titles {
        let billed = title
            .billing
            .iter()
            .filter(|person| known.contains_key(&***person));
        let mut top: Vec<String> = billed.take(CAST).cloned().collect();
        title.billed = top.len();
        let named: HashSet<&String> = top.iter().collect();
        let rest = title
            .cast
            .iter()
            .filter(|person| known.contains_key(&***person) && !named.contains(person));
        let mut rest: Vec<String> = rest.cloned().collect();
        rest.sort_by(|one, two| known[&**two].total_cmp(&known[&**one]));
        top.extend(rest);
        top.truncate(CAST);
        title.top = top;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_base::json::json;

    #[test]
    fn the_leads_come_first() {
        let who = json!({
            "Q1": {"en": "Ann", "it": "Anna", "enwiki": "Ann (actress)", "itwiki": ""},
            "Q2": {"en": "Bob", "it": "", "enwiki": "Bob", "itwiki": "Bob"},
            "Q3": {"en": "Cy", "it": "", "enwiki": "", "itwiki": ""},
        });
        let all = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        let mut titles = [Title {
            cast: all(&["Q3", "Q1", "Q2"]),
            billed_by: [
                all(&["Ann (actress)", "Bob", "Nobody"]),
                all(&["Bob", "Anna (attrice)"]),
            ],
            ..Title::default()
        }];
        billing(who.as_object().unwrap(), &mut titles);
        assert_eq!(titles[0].billing, ["Q1", "Q2"]);
        assert_eq!(titles[0].cast, ["Q1", "Q2", "Q3"]);
        assert_eq!(decoded("Anthony%20Hopkins%C3%A9%2"), "Anthony Hopkinsé%2");
    }
}
