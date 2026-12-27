//! What the services add to the pages Search opens (`app/places.rs`): a few lines about a person
//! from the Wikipedia of the interface's language and every title Wikidata credits them with, and
//! what is popular now in a genre, from Cinemeta. Keyless, and never waited for: the index inside
//! the app (`atlas.rs`) has filled the page already.
use super::*;

/// What is said of a person and what else they made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    pub bio: String,
    pub photo: Option<String>,
    /// Titles directed or created, and titles acted in, the best covered first.
    pub directed: Vec<Media>,
    pub acted: Vec<Media>,
}
/// Letters of a biography shown: three or four lines beside a portrait.
const BIO: usize = 420;

/// The first paragraph and the picture of a Wikipedia article (`/page/summary/{title}`), and the
/// Wikidata item it is about.
fn parse_summary(v: &Value) -> (String, Option<String>, Option<String>) {
    if v["type"].as_str() == Some("disambiguation") {
        return Default::default();
    }
    let text = v["extract"].as_str().unwrap_or_default().trim();
    let photo = v["thumbnail"]["source"]
        .as_str()
        .filter(|u| u.starts_with("https://"))
        .map(str::to_owned);
    let item = v["wikibase_item"]
        .as_str()
        .filter(|q| item_number(q).is_some())
        .map(str::to_owned);
    (
        shortened(text.lines().next().unwrap_or(text), BIO),
        photo,
        item,
    )
}
/// `text` up to the last sentence that ends within `most` letters, else cut at a word.
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let cut: String = text.chars().take(most).collect();
    // An initial ("Robert J. Smith") does not end a sentence.
    let end = cut
        .match_indices(". ")
        .map(|(i, _)| i)
        .filter(|i| {
            cut[..*i]
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric())
                .count()
                > 2
        })
        .last()
        .filter(|i| *i > most / 3);
    match end {
        Some(i) => cut[..=i].to_owned(),
        None => {
            let words = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
            format!("{}…", words.trim_end_matches([',', ';', ':']))
        }
    }
}
/// The number of a Wikidata item ("Q3022982").
fn item_number(q: &str) -> Option<u32> {
    q.strip_prefix('Q')
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))?
        .parse()
        .ok()
}
fn article(title: &str) -> String {
    in_address(&title.trim().replace(' ', "_"))
}
/// Words as a part of an address.
pub(super) fn in_address(words: &str) -> String {
    words
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
async fn summary(wiki: &str, title: &str) -> Option<Value> {
    if title.trim().is_empty() {
        return None;
    }
    let url = format!(
        "https://{wiki}.wikipedia.org/api/rest_v1/page/summary/{}",
        article(title)
    );
    get_json(url, vec![]).await
}
/// The item of a person the index does not have, by name: of the items of that name, the first one
/// described as somebody who makes films.
async fn item_named(name: &str) -> Option<u32> {
    let found = get_json(
        "https://www.wikidata.org/w/api.php".into(),
        vec![
            ("action", "wbsearchentities".into()),
            ("search", name.to_owned()),
            ("language", "en".into()),
            ("type", "item".into()),
            ("limit", "7".into()),
            ("format", "json".into()),
        ],
    )
    .await?;
    pick_item(&found)
}
fn pick_item(found: &Value) -> Option<u32> {
    const MAKES_FILMS: [&str; 10] = [
        "actor",
        "actress",
        "director",
        "filmmaker",
        "screenwriter",
        "producer",
        "comedian",
        "showrunner",
        "cinematographer",
        "composer",
    ];
    found["search"].as_array()?.iter().find_map(|e| {
        let about = e["description"].as_str()?.to_lowercase();
        MAKES_FILMS
            .iter()
            .any(|w| about.contains(w))
            .then(|| item_number(e["id"].as_str()?))?
    })
}
/// The Wikipedias to read, the interface's language first.
fn wikis() -> &'static [&'static str] {
    if crate::lang::italian() {
        &["it", "en"]
    } else {
        &["en"]
    }
}
/// The names of an item's articles, the interface's language first.
async fn articles(item: u32) -> Vec<(&'static str, String)> {
    let wikis = wikis();
    let sites: Vec<String> = wikis.iter().map(|w| format!("{w}wiki")).collect();
    let answer = get_json(
        "https://www.wikidata.org/w/api.php".into(),
        vec![
            ("action", "wbgetentities".into()),
            ("ids", format!("Q{item}")),
            ("props", "sitelinks".into()),
            ("sitefilter", sites.join("|")),
            ("format", "json".into()),
        ],
    )
    .await
    .unwrap_or_default();
    let links = &answer["entities"][format!("Q{item}")]["sitelinks"];
    wikis
        .iter()
        .zip(&sites)
        .filter_map(|(w, site)| Some((*w, links[site]["title"].as_str()?.to_owned())))
        .collect()
}
/// Everything with an IMDb id the item directed (`d`), created (`d`) or acted in (`a`), the best
/// covered first; `tv` for a series.
async fn credits(item: u32) -> Option<Value> {
    // Run in the order it is written (the service would begin with every film there is): half a
    // second instead of a minute. Adult films are left out here as they are from the index.
    sparql(format!(
        r#"SELECT ?k ?imdb (SAMPLE(?e) AS ?en) (SAMPLE(?m) AS ?mul) (SAMPLE(?i) AS ?it) (MIN(?d) AS ?date) (SAMPLE(?c) AS ?tv) ?links WHERE {{
  hint:Query hint:optimizer "None".
  {{ ?f wdt:P57 wd:Q{item}. BIND("d" AS ?k) }} UNION {{ ?f wdt:P170 wd:Q{item}. BIND("d" AS ?k) }} UNION {{ ?f wdt:P161 wd:Q{item}. BIND("a" AS ?k) }}
  ?f wdt:P345 ?imdb.
  ?f wikibase:sitelinks ?links.
  FILTER NOT EXISTS {{ ?f wdt:P136 wd:Q185529 }}
  FILTER NOT EXISTS {{ ?f wdt:P31 wd:Q24862 }}
  OPTIONAL {{ ?f rdfs:label ?e FILTER(LANG(?e) = "en") }}
  OPTIONAL {{ ?f rdfs:label ?m FILTER(LANG(?m) = "mul") }}
  OPTIONAL {{ ?f rdfs:label ?i FILTER(LANG(?i) = "it") }}
  OPTIONAL {{ ?f wdt:P577|wdt:P580 ?d }}
  OPTIONAL {{ ?f wdt:P31 ?c. VALUES ?c {{ wd:Q5398426 wd:Q1259759 wd:Q581714 wd:Q117467246 wd:Q63952888 wd:Q1366112 wd:Q15416 wd:Q526877 wd:Q21664088 wd:Q431102 wd:Q113687694 }} }}
}} GROUP BY ?k ?imdb ?links ORDER BY DESC(?links) LIMIT 400"#
    ))
    .await
}
/// The titles directed and the ones acted in, each once.
fn parse_credits(rows: &Value) -> (Vec<Media>, Vec<Media>) {
    let mut lists: [Vec<Media>; 2] = Default::default();
    let mut names = vec![];
    for r in rows.as_array().into_iter().flatten() {
        let imdb = field(r, "imdb");
        if imdb_number(imdb).is_none_or(crate::atlas::left_out) {
            continue;
        }
        let name = [field(r, "en"), field(r, "mul"), field(r, "it")]
            .into_iter()
            .find(|n| !n.is_empty());
        let list = &mut lists[usize::from(field(r, "k") == "a")];
        let Some(name) = name.filter(|_| list.iter().all(|m| m.id != imdb)) else {
            continue;
        };
        names.push((imdb, field(r, "it")));
        let year: String = field(r, "date").chars().take(4).collect();
        let entry = json!({
            "id": imdb,
            "type": if field(r, "tv").is_empty() { "movie" } else { "series" },
            "name": name,
            "releaseInfo": year,
            "poster": format!("https://images.metahub.space/poster/medium/{imdb}/img"),
            "background": format!("https://images.metahub.space/background/medium/{imdb}/img"),
        });
        list.extend(Media::from_json(&entry, CINEMETA));
    }
    learn_all(names);
    let [directed, acted] = lists;
    (directed, acted)
}
/// Whether an article's one line about its subject says they make films.
fn makes_films(v: &Value) -> bool {
    const WORDS: [&str; 14] = [
        "film",
        "actor",
        "actress",
        "director",
        "screenwriter",
        "producer",
        "comedian",
        "attore",
        "attrice",
        "regista",
        "sceneggiat",
        "comico",
        "doppiat",
        "produttore",
    ];
    let said = v["description"].as_str().unwrap_or_default().to_lowercase();
    WORDS.iter().any(|w| said.contains(w))
}
/// Who `name` is, in the interface's language: a biography and a portrait. `item` is their
/// Wikidata number, when the index knows it; the one found otherwise comes back.
pub async fn about_person(name: String, item: Option<u32>) -> (About, Option<u32>) {
    let mut about = About::default();
    let mut item = item;
    let mut take = |v: &Value, item: &mut Option<u32>| {
        let (bio, photo, of) = parse_summary(v);
        about.photo = about.photo.take().or(photo);
        *item = item.or_else(|| item_number(&of?));
        about.bio = bio;
        !about.bio.is_empty()
    };
    // Most articles go by the person's name; the item says whether it is the same person.
    for wiki in wikis() {
        let Some(v) = summary(wiki, &name).await else {
            continue;
        };
        let of = v["wikibase_item"].as_str().and_then(item_number);
        let theirs = match item {
            Some(item) => of == Some(item),
            None => makes_films(&v),
        };
        if theirs && take(&v, &mut item) {
            return (about, item);
        }
    }
    // Several people of that name, or an article that goes by another one.
    let known = match item {
        Some(item) => Some(item),
        None => item_named(&name).await,
    };
    if let Some(known) = known {
        for (wiki, title) in articles(known).await {
            if let Some(v) = summary(wiki, &title).await {
                if take(&v, &mut item) {
                    break;
                }
            }
        }
    }
    (about, item.or(known))
}
/// What else the person made: directed, then acted in.
pub async fn person_credits(item: u32) -> (Vec<Media>, Vec<Media>) {
    credits(item)
        .await
        .map(|rows| parse_credits(&rows))
        .unwrap_or_default()
}

/// The films and the series of a genre popular now, as Cinemeta ranks them.
pub async fn popular_in(genre: &str) -> (Vec<Media>, Vec<Media>) {
    let ask = |kind: &str| {
        exec(
            json!({"op":"catalog","addon_url":CINEMETA,"type":kind,"id":"top","extra":{"genre":genre}}),
        )
    };
    let (films, series) = tokio::join!(ask("movie"), ask("series"));
    let list = |v: Result<Value>| -> Vec<Media> {
        v.map(|v| metas(&v, CINEMETA))
            .unwrap_or_default()
            .into_iter()
            .map(crate::picks_rules::tidy)
            .filter(|m| !imdb_number(&m.id).is_some_and(crate::atlas::left_out))
            .take(40)
            .collect()
    };
    (list(films), list(series))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_gives_a_few_lines_a_portrait_and_the_item() {
        let v = json!({
            "type": "standard",
            "extract": "Denis Villeneuve is a Canadian filmmaker.\nMore.",
            "thumbnail": {"source": "https://upload.wikimedia.org/dv.jpg"},
            "wikibase_item": "Q3022982"
        });
        let (bio, photo, item) = parse_summary(&v);
        assert_eq!(bio, "Denis Villeneuve is a Canadian filmmaker.");
        assert_eq!(
            photo.as_deref(),
            Some("https://upload.wikimedia.org/dv.jpg")
        );
        assert_eq!(item.as_deref(), Some("Q3022982"));
        // A page that lists several people of the name says nothing about this one.
        let several = json!({"type": "disambiguation", "extract": "Chris Evans may refer to:"});
        assert_eq!(parse_summary(&several), Default::default());
        assert_eq!(item_number("Q42; DROP"), None);
    }
    #[test]
    fn an_article_is_about_somebody_who_makes_films() {
        let about = |line: &str| json!({"description": line});
        for yes in [
            "Italian film director (born 1970)",
            "attrice italiana",
            "regista e sceneggiatore",
        ] {
            assert!(makes_films(&about(yes)), "{yes}");
        }
        for no in ["British radio presenter", "comune italiano", ""] {
            assert!(!makes_films(&about(no)), "{no}");
        }
    }
    #[test]
    fn a_long_biography_ends_with_a_sentence() {
        let text = "Robert J. Downey è un attore. Ha vinto un Oscar nel 2024. Poi altre cose ancora da dire";
        assert_eq!(
            shortened(text, 70),
            "Robert J. Downey è un attore. Ha vinto un Oscar nel 2024."
        );
        assert_eq!(shortened("uno due tre quattro", 10), "uno due…");
        assert_eq!(shortened("breve", 12), "breve");
    }
    #[test]
    fn of_the_items_of_a_name_the_one_who_makes_films() {
        let found = json!({"search": [
            {"id": "Q1", "description": "British radio presenter"},
            {"id": "Q2"},
            {"id": "Q178348", "description": "American actor (born 1981)"},
        ]});
        assert_eq!(pick_item(&found), Some(178_348));
        assert_eq!(pick_item(&json!({"search": []})), None);
    }
    #[test]
    fn credits_are_listed_once_by_what_was_done() {
        let row = |k: &str, imdb: &str, en: &str, date: &str, tv: &str| {
            let mut r = json!({"k": {"value": k}, "imdb": {"value": imdb}, "en": {"value": en},
                "date": {"value": date}, "links": {"value": "40"}});
            if !tv.is_empty() {
                r["tv"] = json!({"value": tv});
            }
            r
        };
        let series = "http://www.wikidata.org/entity/Q5398426";
        let rows = json!([
            row(
                "d",
                "tt2358891",
                "The Great Beauty",
                "2013-05-21T00:00:00Z",
                ""
            ),
            row(
                "d",
                "tt2358891",
                "The Great Beauty",
                "2013-05-21T00:00:00Z",
                ""
            ),
            row("d", "tt3655448", "The Young Pope", "", series),
            row(
                "a",
                "tt2358891",
                "The Great Beauty",
                "2013-05-21T00:00:00Z",
                ""
            ),
            row("a", "tt1/../x", "Not an id", "2013", ""),
        ]);
        let (directed, acted) = parse_credits(&rows);
        let said: Vec<(&str, &str, &str)> = directed
            .iter()
            .map(|m| (m.id.as_str(), m.kind.as_str(), m.year.as_str()))
            .collect();
        assert_eq!(
            said,
            [("tt2358891", "movie", "2013"), ("tt3655448", "series", "")]
        );
        assert_eq!(acted.len(), 1);
        assert_eq!(acted[0].addon_url, CINEMETA);
    }
    /// Asks the real services: `VEYLO_DX_DATA=$(mktemp -d) cargo test -p veylo live_people -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_people_in_italian() {
        assert!(
            std::env::var_os("VEYLO_DX_DATA").is_some(),
            "point VEYLO_DX_DATA at an empty folder"
        );
        init().unwrap();
        crate::lang::set(Some("it"));
        let (directed, acted) = futures_lite(person_credits(374_678));
        println!("directed {} acted {}", directed.len(), acted.len());
        let names = [
            ("Leonardo DiCaprio", Some(38_111)),
            ("Paolo Sorrentino", Some(374_678)),
            ("Chris Evans", Some(178_348)),
            ("Alba Rohrwacher", None),
            ("Nobody Of This Name At All", None),
        ];
        for (name, item) in names {
            let since = std::time::Instant::now();
            let (about, found) = futures_lite(about_person(name.to_owned(), item));
            let bio: String = about.bio.chars().take(90).collect();
            println!("{name}: {found:?} {:?} {bio}", since.elapsed());
        }
        let (films, series) = futures_lite(popular_in("Comedy"));
        println!("popular: {} films, {} series", films.len(), series.len());
    }
    fn futures_lite<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }
}
