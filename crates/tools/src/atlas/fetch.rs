//! Fetches what the index is made of into a folder. Everything is public and free to use: Wikidata (CC0) through two
//! query services; Wikipedia's page views and which article its readers go to next (both CC0); and of its articles the
//! categories, the genres and leading players in the box on a film's page, and the plots, which stay in the folder (the
//! model inside the app compares them). Every step keeps what it got: run it again to go on from where it stopped,
//! delete a file to have it fetched anew. The services are asked slowly and wait when they say so; the whole takes
//! about three hours.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Map, Value};
use veylo_base::{dates, ensure};

use super::folder::{item, strings, Folder, Quoted};
use super::wiki::{text_of, Wiki};
use crate::web::Web;

const AGENT: &str = "VeyloCatalogueBuilder/1.0 (+https://github.com/Aleinto97/veylo-releases)";
/// After so many seconds each it is asked again.
const PAUSES: [u64; 11] = [4, 7, 10, 13, 16, 20, 20, 30, 30, 60, 60];
/// Whole tables; 600 s of query time an hour.
const QLEVER: &str = "https://qlever.dev/api/wikidata";
/// A few hundred items at a time.
const WDQS: &str = "https://query.wikidata.org/sparql";
const PREFIXES: &str = "PREFIX wd: <http://www.wikidata.org/entity/>
PREFIX wdt: <http://www.wikidata.org/prop/direct/>
PREFIX wikibase: <http://wikiba.se/ontology#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX schema: <http://schema.org/>
";
/// What counts as a film and as a series (feature films of every make; series, miniseries, anime).
const FILMS: &str =
    "Q11424 Q24869 Q202866 Q29168811 Q20650540 Q506240 Q93204 Q226730 Q229390 Q28968511 Q17517379";
const SERIES: &str =
    "Q5398426 Q1259759 Q581714 Q117467246 Q63952888 Q1366112 Q15416 Q526877 Q11086742 Q21664088 Q431102 Q113687694";
/// Properties of a title, by the names of their tables.
const PROPERTIES: [(&str, &str); 17] = [
    ("class", "P31"),
    ("orig", "P1476"),
    ("end", "P582"),
    ("genre", "P136"),
    ("country", "P495"),
    ("director", "P57"),
    ("creator", "P170"),
    ("writer", "P58"),
    ("cast", "P161"),
    ("subject", "P921"),
    ("series", "P179"),
    ("award", "P166"),
    ("based", "P144"),
    ("minutes", "P2047"),
    ("lang", "P364"),
    // (What only the model's lesson wants: where and when it plays.)
    ("place", "P840"),
    ("period", "P2408"),
];
const PEOPLE: usize = 30_000;
/// An Italian title counts for its people as if this many more Wikipedias had it.
const AT_HOME: i64 = 8;
const DAYS: &str = "60";
const CLICKS: &str = "https://dumps.wikimedia.org/other/clickstream";

/// The titles with a number at IMDb that enough Wikipedias cover, Italian ones with fewer.
fn titles(classes: &str, links: u32, links_at_home: u32) -> String {
    let kinds: Vec<String> = classes
        .split(' ')
        .map(|class| format!("wd:{class}"))
        .collect();
    let base = format!(
        "VALUES ?c {{ {} }} ?f wdt:P31 ?c; wdt:P345 ?i; wikibase:sitelinks ?n.",
        kinds.join(" ")
    );
    format!(
        "{{ {{ SELECT DISTINCT ?f WHERE {{ {base} FILTER(?n >= {links}) }} }} UNION \
         {{ SELECT DISTINCT ?f WHERE {{ {base} ?f wdt:P495 wd:Q38 FILTER(?n >= {links_at_home}) }} }} }}"
    )
}
/// What each table asks for.
fn patterns() -> Vec<(String, String)> {
    let mut all = vec![
        (
            "id".to_owned(),
            "?f wdt:P345 ?x; wikibase:sitelinks ?s".to_owned(),
        ),
        ("date".to_owned(), "?f wdt:P577|wdt:P580 ?x".to_owned()),
    ];
    for lang in ["en", "it", "mul"] {
        all.push((
            lang.into(),
            format!("?f rdfs:label ?x FILTER(LANG(?x) = \"{lang}\")"),
        ));
    }
    for lang in ["en", "it"] {
        all.push((
            format!("aka_{lang}"),
            format!("?f skos:altLabel ?x FILTER(LANG(?x) = \"{lang}\")"),
        ));
        let article = format!("<https://{lang}.wikipedia.org/>; schema:name ?x");
        all.push((
            format!("{lang}wiki"),
            format!("?a schema:about ?f; schema:isPartOf {article}"),
        ));
    }
    all.extend(
        PROPERTIES.map(|(name, property)| (name.to_owned(), format!("?f wdt:{property} ?x"))),
    );
    all
}
fn tables(folder: &Folder, web: &Web) -> Result<()> {
    for (kind, chosen) in [("film", titles(FILMS, 7, 2)), ("tv", titles(SERIES, 5, 1))] {
        for (name, pattern) in patterns() {
            let file = format!("{kind}_{name}.tsv");
            if folder.has(&file) {
                continue;
            }
            let columns = if name == "id" { "?f ?x ?s" } else { "?f ?x" };
            let query =
                format!("{PREFIXES}SELECT DISTINCT {columns} WHERE {{ {chosen} {pattern} }}");
            let table = web.ask(
                QLEVER,
                &[("query", &query)],
                Some("text/tab-separated-values"),
                &PAUSES,
            )?;
            let table = String::from_utf8(table)?.replace("http://www.wikidata.org/entity/", "");
            println!("{file} {}", table.lines().count().saturating_sub(1));
            folder.keep(&file, table)?;
            pause(4000);
        }
    }
    Ok(())
}
fn pause(milliseconds: u64) {
    std::thread::sleep(Duration::from_millis(milliseconds));
}
/// The year and the month it is.
fn today() -> (i64, u32) {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let (year, month, _) = dates::day_of((since.as_secs() / 86_400) as i64);
    (year, month)
}

/// The titles worth having, of all those: the better covered, more of Italy's and the new.
fn pick(folder: &Folder) -> Result<()> {
    let recent_from = today().0 - 7;
    for (kind, links, at_home, recent) in [("film", 12, 4, 8), ("tv", 9, 2, 9)] {
        let countries = folder.items(&format!("{kind}_country"))?;
        let dates = folder.many(&format!("{kind}_date"))?;
        let is_recent = |date: &String| {
            let year = date.get(..4).and_then(|year| year.parse::<i64>().ok());
            year.is_some_and(|year| year >= recent_from)
        };
        let mut chosen: Vec<String> = super::titles::numbers(folder, kind)?
            .into_iter()
            .filter(|(q, (_, many))| {
                *many >= links
                    || *many >= at_home && countries.get(q).iter().any(|country| country == "Q38")
                    || *many >= recent && dates.get(q).iter().any(is_recent)
            })
            .map(|(q, _)| q)
            .collect();
        chosen.sort_unstable();
        folder.keep(&format!("pick_{kind}.json"), json::to_string(&chosen))?;
        println!("{kind} {} titles", chosen.len());
    }
    Ok(())
}

fn keep(folder: &Folder, name: &str, all: &Map<String, Value>) -> Result<()> {
    folder.keep(
        &format!("{name}.json"),
        json::to_string(&Value::Object(all.clone())),
    )
}
fn answer(text: &[u8]) -> Result<Value> {
    json::from_slice(text)
        .ok()
        .context("an answer that cannot be read")
}
/// English and Italian names of the genres, countries, classes, awards and subjects.
fn labels(folder: &Folder, web: &Web) -> Result<()> {
    let mut have = folder.json("labels")?;
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for kind in ["film", "tv"] {
        for name in [
            "genre", "country", "class", "award", "series", "subject", "based", "place", "period",
        ] {
            let table = folder.items(&format!("{kind}_{name}"))?;
            let mut here: HashMap<&String, usize> = HashMap::new();
            table
                .items
                .iter()
                .flat_map(|q| table.get(q))
                .for_each(|one| *here.entry(one).or_default() += 1);
            let least = if matches!(name, "subject" | "based" | "place" | "period") {
                3
            } else {
                1
            };
            for (one, many) in here.into_iter().filter(|(_, many)| *many >= least) {
                *count.entry(one.clone()).or_default() += many;
            }
        }
    }
    let mut todo: Vec<(String, usize)> = count
        .into_iter()
        .filter(|(q, _)| !have.contains_key(q))
        .collect();
    todo.sort_by_key(|(_, many)| std::cmp::Reverse(*many));
    for some in todo.chunks(50) {
        let ids: Vec<&str> = some.iter().map(|(q, _)| &**q).collect();
        let query = [
            ("action", "wbgetentities"),
            ("ids", &ids.join("|")),
            ("props", "labels"),
            ("languages", "en|it|mul"),
            ("format", "json"),
        ];
        let said =
            answer(&web.ask("https://www.wikidata.org/w/api.php", &query, None, &PAUSES)?)?;
        for (q, entity) in said
            .get("entities")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Map::iter)
        {
            let name = |lang: &str| {
                let name = entity
                    .pointer(&format!("/labels/{lang}/value"))
                    .and_then(Value::as_str);
                name.unwrap_or_default()
            };
            let en = if name("en").is_empty() {
                name("mul")
            } else {
                name("en")
            };
            have.insert(q.clone(), json::json!([en, name("it")]));
        }
        pause(250);
    }
    println!("{} labels", have.len());
    keep(folder, "labels", &have)
}

/// What a query of WDQS answered: rows of values by their names.
fn ask_wikidata(web: &Web, query: &str) -> Result<Vec<Value>> {
    let query = format!("{PREFIXES}{query}");
    let said = answer(&web.ask(
        WDQS,
        &[("query", &query)],
        Some("application/sparql-results+json"),
        &PAUSES,
    )?)?;
    let rows = said.pointer("/results/bindings").and_then(Value::as_array);
    rows.cloned().context("an answer without rows")
}
fn value<'r>(row: &'r Value, name: &str) -> &'r str {
    row.pointer(&format!("/{name}/value"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}
/// The end of an address: which item it is, or which file.
fn last(address: &str) -> &str {
    address.rsplit('/').next().unwrap_or_default()
}
const ABOUT_PEOPLE: &str = r#"SELECT ?p ?links (SAMPLE(?e) AS ?en) (SAMPLE(?m) AS ?mul) (SAMPLE(?i) AS ?it)
 (SAMPLE(?im) AS ?image) (SAMPLE(?g) AS ?gender) (MIN(?b) AS ?born) (GROUP_CONCAT(DISTINCT ?j; separator=" ") AS ?jobs)
 (SAMPLE(?ew) AS ?enwiki) (SAMPLE(?iw) AS ?itwiki) WHERE {
 VALUES ?p { THESE } ?p wikibase:sitelinks ?links.
 OPTIONAL { ?p rdfs:label ?e FILTER(LANG(?e) = "en") } OPTIONAL { ?p rdfs:label ?m FILTER(LANG(?m) = "mul") }
 OPTIONAL { ?p rdfs:label ?i FILTER(LANG(?i) = "it") } OPTIONAL { ?p wdt:P18 ?im } OPTIONAL { ?p wdt:P21 ?g }
 OPTIONAL { ?p wdt:P569 ?b } OPTIONAL { ?p wdt:P106 ?j }
 OPTIONAL { ?ea schema:about ?p; schema:isPartOf <https://en.wikipedia.org/>; schema:name ?ew }
 OPTIONAL { ?ia schema:about ?p; schema:isPartOf <https://it.wikipedia.org/>; schema:name ?iw }
} GROUP BY ?p ?links"#;
fn these(query: &str, items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|q| format!("wd:{q}")).collect();
    query.replace("THESE", &items.join(" "))
}
/// Who directed, created or played in the titles, the ones behind the best covered first.
fn people(folder: &Folder, web: &Web) -> Result<()> {
    let mut chosen: HashSet<String> = folder.list("pick_film")?.into_iter().collect();
    chosen.extend(folder.list("pick_tv")?);
    let (mut weight, mut links) = (
        BTreeMap::<String, f64>::new(),
        HashMap::<String, i64>::new(),
    );
    for kind in ["film", "tv"] {
        for row in folder.rows(&format!("{kind}_id"))? {
            if let [q, _, many] = &row[..] {
                links.insert(item(q).to_owned(), many.parse().unwrap_or(1));
            }
        }
        let countries = folder.items(&format!("{kind}_country"))?;
        for q in countries
            .items
            .iter()
            .filter(|q| countries.get(q).iter().any(|country| country == "Q38"))
        {
            *links.entry(q.clone()).or_insert(1) += AT_HOME;
        }
        for (name, share) in [("director", 1.), ("creator", 1.), ("cast", 0.5)] {
            let table = folder.items(&format!("{kind}_{name}"))?;
            for q in table.items.iter().filter(|q| chosen.contains(*q)) {
                let links = links.get(q).copied().unwrap_or(1) as f64;
                table
                    .get(q)
                    .iter()
                    .for_each(|one| *weight.entry(one.clone()).or_default() += share * links);
            }
        }
    }
    let mut have = folder.json("who_all")?;
    let mut order: Vec<(String, f64)> = weight.into_iter().collect();
    order.sort_by(|(_, one), (_, two)| two.total_cmp(one));
    order.truncate(PEOPLE);
    let todo: Vec<String> = order
        .into_iter()
        .map(|(q, _)| q)
        .filter(|q| !have.contains_key(q))
        .collect();
    for (at, some) in todo.chunks(250).enumerate() {
        for row in ask_wikidata(web, &these(ABOUT_PEOPLE, some))? {
            let text = |name: &str| value(&row, name);
            let jobs: Vec<&str> = text("jobs").split_whitespace().map(last).collect();
            let about = json::json!({
                "links": text("links").parse::<i64>().unwrap_or(0),
                "en": if text("en").is_empty() { text("mul") } else { text("en") },
                "it": text("it"),
                "image": last(text("image")),
                "gender": last(text("gender")),
                "born": text("born").get(..4).unwrap_or_default(),
                "jobs": jobs,
                "enwiki": text("enwiki"),
                "itwiki": text("itwiki"),
            });
            have.insert(last(text("p")).to_owned(), about);
        }
        keep(folder, "who_all", &have)?;
        println!("people {} of {}", 250 * at + some.len(), todo.len());
        pause(1200);
    }
    Ok(())
}
/// What else the people are called: stage names, the names they were born with, short ones.
fn other_names(folder: &Folder, web: &Web) -> Result<()> {
    const QUERY: &str = r#"SELECT ?p ?x WHERE { VALUES ?p { THESE }
 ?p skos:altLabel ?x FILTER(LANG(?x) IN ("en", "it", "mul")) }"#;
    let mut have = folder.json("who_aka")?;
    let who = folder.json("who_all")?;
    let todo: Vec<String> = who
        .keys()
        .filter(|q| !have.contains_key(*q))
        .cloned()
        .collect();
    for (at, some) in todo.chunks(400).enumerate() {
        let mut names: BTreeMap<&str, Vec<String>> =
            some.iter().map(|q| (&**q, Vec::new())).collect();
        let rows = ask_wikidata(web, &these(QUERY, some))?;
        for row in &rows {
            let name = value(row, "x").to_owned();
            if let Some(known) = names
                .get_mut(last(value(row, "p")))
                .filter(|known| !known.contains(&name))
            {
                known.push(name);
            }
        }
        for (q, names) in names {
            have.insert(q.to_owned(), json::json!(names));
        }
        keep(folder, "who_aka", &have)?;
        println!("other names {} of {}", 400 * at + some.len(), todo.len());
        pause(1200);
    }
    Ok(())
}

/// The names of articles of a Wikipedia, each with its item, of a kind: `film`, `tv` or `who`.
pub fn articles(folder: &Folder, kind: &str, wiki: &str) -> Result<BTreeMap<String, String>> {
    if kind == "who" {
        let who = folder.json("who_all")?;
        let wiki = format!("{wiki}wiki");
        let named = who
            .iter()
            .filter_map(|(q, who)| Some((who.get(&wiki)?.as_str()?.to_owned(), q.clone())));
        return Ok(named.filter(|(name, _)| !name.is_empty()).collect());
    }
    let chosen: HashSet<String> = folder.list(&format!("pick_{kind}"))?.into_iter().collect();
    let quoted = Quoted::new();
    let mut names = BTreeMap::new();
    for row in folder.rows(&format!("{kind}_{wiki}wiki"))? {
        if let [q, name, ..] = &row[..] {
            let q = item(q);
            if let Some(name) = quoted.plain(name).filter(|_| chosen.contains(q)) {
                names.insert(name, q.to_owned());
            }
        }
    }
    Ok(names)
}
/// What is asked of a Wikipedia, and what is taken from each page of its answer.
pub struct Asks<'a> {
    pub wiki: &'a str,
    /// Where it is kept.
    pub file: &'a str,
    pub names: &'a BTreeMap<String, String>,
    pub property: &'a [(&'a str, &'a str)],
    /// So many ask at a time.
    pub lanes: usize,
}
pub const TEXT: &[(&str, &str)] = &[
    ("prop", "revisions"),
    ("rvprop", "content"),
    ("rvslots", "main"),
];
/// Asks a Wikipedia for a property of its articles, fifty at a time.
pub fn wikipedia(
    folder: &Folder,
    web: &Web,
    asks: &Asks<'_>,
    take: impl Fn(&Value) -> Vec<Value> + Sync,
) -> Result<()> {
    let Asks {
        wiki,
        file,
        names,
        property,
        lanes,
    } = asks;
    let have = folder.json(file)?;
    let todo: Vec<&String> = names
        .iter()
        .filter(|(_, q)| !have.contains_key(*q))
        .map(|(name, _)| name)
        .collect();
    let batches: Vec<&[&String]> = todo.chunks(50).collect();
    let (have, next, done) = (Mutex::new(have), AtomicUsize::new(0), AtomicUsize::new(0));
    let lane = || -> Result<()> {
        while let Some(batch) = batches.get(next.fetch_add(1, Ordering::Relaxed)) {
            let got = one_batch(web, wiki, property, batch, &take)?;
            let mut have = have.lock().unwrap_or_else(|held| held.into_inner());
            for (name, values) in got {
                if let Some(q) = names.get(&name) {
                    have.insert(q.clone(), Value::Array(values));
                }
            }
            let done = done.fetch_add(1, Ordering::Relaxed) + 1;
            if done % 50 == 0 || done == batches.len() {
                keep(folder, file, &have)?;
                println!("{file} {done} of {}", batches.len());
            }
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        let lanes: Vec<_> = (0..*lanes).map(|_| scope.spawn(lane)).collect();
        lanes.into_iter().try_for_each(|lane| {
            lane.join()
                .unwrap_or_else(|_| veylo_base::bail!("{file}: a lane fell over"))
        })
    })
}
fn one_batch(
    web: &Web,
    wiki: &str,
    property: &[(&str, &str)],
    batch: &[&String],
    take: impl Fn(&Value) -> Vec<Value>,
) -> Result<HashMap<String, Vec<Value>>> {
    let mut got: HashMap<String, Vec<Value>> = batch
        .iter()
        .map(|name| ((*name).clone(), Vec::new()))
        .collect();
    let names: Vec<&str> = batch.iter().map(|name| name.as_str()).collect();
    let names = names.join("|");
    let mut more: Vec<(String, String)> = Vec::new();
    for _ in 0..20 {
        let mut query = vec![
            ("action", "query"),
            ("format", "json"),
            ("formatversion", "2"),
            ("titles", &names),
        ];
        query.extend(property);
        query.extend(more.iter().map(|(name, value)| (&**name, &**value)));
        let said = answer(&web.ask(
            &format!("https://{wiki}.wikipedia.org/w/api.php"),
            &query,
            None,
            &PAUSES,
        )?)?;
        let list = |at: &str| {
            said.pointer(at)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let text = |value: &Value, name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let renamed = list("/query/normalized").into_iter();
        let renamed: HashMap<String, String> = renamed
            .map(|one| (text(&one, "to"), text(&one, "from")))
            .collect();
        for page in list("/query/pages") {
            let title = text(&page, "title");
            let name = renamed.get(&title).cloned().unwrap_or(title);
            got.entry(name).or_default().extend(take(&page));
        }
        let next = said.get("continue").and_then(Value::as_object);
        more = next
            .into_iter()
            .flat_map(Map::iter)
            .map(|(name, value)| {
                let value = value
                    .as_str()
                    .map_or_else(|| json::to_string(value), str::to_owned);
                (name.clone(), value)
            })
            .collect();
        if more.is_empty() {
            break;
        }
    }
    Ok(got)
}

/// How often the titles and the people are read about, and the categories the titles are in.
fn fame_and_kin(folder: &Folder, web: &Web) -> Result<()> {
    for kind in ["film", "tv", "who"] {
        for wiki in ["it", "en"] {
            let file = format!("views_{kind}_{wiki}");
            let names = articles(folder, kind, wiki)?;
            let property = [("prop", "pageviews"), ("pvipdays", DAYS)];
            let asks = Asks {
                wiki,
                file: &file,
                names: &names,
                property: &property,
                lanes: 6,
            };
            wikipedia(folder, web, &asks, |page| {
                let views = page.get("pageviews").and_then(Value::as_object);
                let views =
                    views.map(|views| views.values().filter_map(Value::as_i64).sum::<i64>());
                views.map(|views| json::json!(views)).into_iter().collect()
            })?;
            let mut views = folder.json(&file)?;
            for views in views.values_mut() {
                if let Some(all) = views.as_array() {
                    *views = json::json!(all.iter().filter_map(Value::as_i64).sum::<i64>());
                }
            }
            keep(folder, &file, &views)?;
        }
        if kind != "who" {
            let (file, names) = (format!("cats_{kind}"), articles(folder, kind, "en")?);
            let property = [
                ("prop", "categories"),
                ("clshow", "!hidden"),
                ("cllimit", "max"),
            ];
            let asks = Asks {
                wiki: "en",
                file: &file,
                names: &names,
                property: &property,
                lanes: 3,
            };
            wikipedia(folder, web, &asks, |page| {
                let all = page
                    .get("categories")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten();
                let names = all.filter_map(|one| one.get("title")?.as_str()?.split_once(':'));
                names.map(|(_, name)| json::json!(name)).collect()
            })?;
        }
    }
    Ok(())
}
fn boxes(folder: &Folder, web: &Web, reads: &Wiki) -> Result<()> {
    for kind in ["film", "tv"] {
        for wiki in ["it", "en"] {
            let (file, names) = (format!("box_{kind}_{wiki}"), articles(folder, kind, wiki)?);
            let property = [TEXT, &[("rvsection", "0")]].concat();
            let asks = Asks {
                wiki,
                file: &file,
                names: &names,
                property: &property,
                lanes: 3,
            };
            wikipedia(folder, web, &asks, |page| {
                reads
                    .boxed(text_of(page))
                    .into_iter()
                    .map(Value::String)
                    .collect()
            })?;
        }
    }
    Ok(())
}
/// What happens in them: in Italian, only what the English article does not tell.
fn stories(folder: &Folder, web: &Web, reads: &Wiki) -> Result<()> {
    for kind in ["film", "tv"] {
        for wiki in ["en", "it"] {
            let (file, mut names) = (format!("plot_{kind}_{wiki}"), articles(folder, kind, wiki)?);
            if wiki == "it" {
                let told = folder.json(&format!("plot_{kind}_en"))?;
                names.retain(|_, q| strings(told.get(q)).is_empty());
            }
            let asks = Asks {
                wiki,
                file: &file,
                names: &names,
                property: TEXT,
                lanes: 3,
            };
            let story = |page: &Value| {
                reads
                    .story(text_of(page))
                    .map(Value::String)
                    .into_iter()
                    .collect()
            };
            wikipedia(folder, web, &asks, story)?;
        }
    }
    Ok(())
}

/// How many readers went from one title's article to another's in the last month Wikimedia has counted (its
/// clickstream, CC0; nothing under ten): what people look at next.
fn paths_taken(folder: &Folder, web: &Web) -> Result<()> {
    let (year, month) = today();
    for wiki in ["it", "en"] {
        let file = format!("clicks_{wiki}.tsv");
        if folder.has(&file) {
            continue;
        }
        let mut names = BTreeMap::new();
        for kind in ["film", "tv"] {
            let articles = articles(folder, kind, wiki)?;
            names.extend(
                articles
                    .into_iter()
                    .map(|(name, q)| (name.replace(' ', "_"), q)),
            );
        }
        for back in 1..4 {
            let (year, month) = if month > back {
                (year, month - back)
            } else {
                (year - 1, month + 12 - back)
            };
            let url = format!(
                "{CLICKS}/{year}-{month:02}/clickstream-{wiki}wiki-{year}-{month:02}.tsv.gz"
            );
            let Ok(mut packed) = web.open(&url) else {
                continue;
            };
            // (Two gigabytes, unpacked: they come and go.)
            let mut gzip = Command::new("gzip")
                .arg("-dc")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let (to, from) = (gzip.stdin.take(), gzip.stdout.take());
            let (mut to, from) = (to.context("gzip")?, from.context("gzip")?);
            let mut pairs: BTreeMap<(&str, &str), u64> = BTreeMap::new();
            std::thread::scope(|scope| -> Result<()> {
                let sent = scope.spawn(move || std::io::copy(&mut packed, &mut to).map(|_| ()));
                for line in BufReader::new(from).lines() {
                    let line = line?;
                    let mut parts = line.split('\t');
                    let (came, went, many) = (parts.next(), parts.next(), parts.nth(1));
                    let item = |name: Option<&str>| name.and_then(|name| names.get(name));
                    if let (Some(came), Some(went)) = (item(came), item(went)) {
                        let many: u64 = many.and_then(|many| many.parse().ok()).unwrap_or(0);
                        *pairs.entry((came, went)).or_default() += many;
                    }
                }
                sent.join().ok().context("gzip")??;
                Ok(())
            })?;
            ensure!(gzip.wait()?.success(), "{url}: it cannot be unpacked");
            let rows = pairs
                .iter()
                .map(|((came, went), many)| format!("{came}\t{went}\t{many}\n"));
            folder.keep(
                &file,
                "from\tto\tcount\n".to_owned() + &rows.collect::<String>(),
            )?;
            println!("{file} {year}-{month:02} {} paths", pairs.len());
            break;
        }
    }
    Ok(())
}

pub fn web() -> Web {
    Web::new(AGENT)
}
pub fn all(folder: &Folder) -> Result<()> {
    let (web, reads) = (web(), Wiki::new());
    let steps: [(&str, &dyn Fn() -> Result<()>); 9] = [
        ("tables", &|| tables(folder, &web)),
        ("pick", &|| pick(folder)),
        ("labels", &|| labels(folder, &web)),
        ("people", &|| people(folder, &web)),
        ("other names", &|| other_names(folder, &web)),
        ("fame and kin", &|| fame_and_kin(folder, &web)),
        ("boxes", &|| boxes(folder, &web, &reads)),
        ("stories", &|| stories(folder, &web, &reads)),
        ("paths taken", &|| paths_taken(folder, &web)),
    ];
    for (name, step) in steps {
        println!("{name}");
        step()?;
    }
    Ok(())
}
