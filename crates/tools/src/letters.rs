//! Fetches what the tables of `crates/base/src/letters/` and of `crates/type/src/signs.rs` are made from.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Value};

use crate::web::Web;
use crate::Words;

pub const HOW: &str = "<folder> [tables]   what the tables of letters are made from; then
    cargo run --release -p veylo-base --example letters -- <folder>
    cargo run --release -p veylo-base --example tongues -- <folder>/texts <folder>/UnicodeData.txt
    cargo run --release -p veylo-type --example signs -- <folder>       (this one needs `tables` alone)
    Unicode's own, WHATWG's indexes, and in 33 languages the beginnings of articles of its Wikipedia, in which only
    pairs of letters are counted. Wikipedia lets nobody hurry: that takes an hour. What is there already stays.";

const LANGUAGES: &str = "en fr de es pt it nl da no sv fi is ca eu gl ga id sq cy cs sk hu pl hr bs sl ro tr az lt lv et vi";
/// So many bytes of a language are enough.
const ENOUGH: usize = 110_000;
const UNICODE: &str = "https://www.unicode.org/Public/UCD/latest/ucd/";
const TABLES: &str =
    "UnicodeData BidiBrackets BidiMirroring extracted/DerivedBidiClass Scripts ArabicShaping \
    IndicSyllabicCategory IndicPositionalCategory auxiliary/GraphemeBreakProperty emoji/emoji-data \
    DerivedCoreProperties CompositionExclusions PropertyValueAliases";
const INDEXES: &str = "https://encoding.spec.whatwg.org/index-";
const PAGES: &str = "windows-1250 windows-1251 windows-1252 windows-1253 windows-1254 windows-1255 windows-1256 \
    windows-1257 windows-1258 iso-8859-2 iso-8859-4 iso-8859-13 jis0208 euc-kr gb18030 gb18030-ranges big5";
const PAUSES: [u64; 4] = [5, 70, 70, 300];

/// The beginnings of articles anybody could have opened, a line for each.
fn texts(web: &Web, language: &str) -> Result<String> {
    let question =
        "action=query&format=json&generator=random&grnnamespace=0&grnlimit=20&prop=extracts\
                    &exintro=1&explaintext=1&exlimit=max";
    let url = format!("https://{language}.wikipedia.org/w/api.php?{question}");
    let mut all = String::new();
    while all.len() < ENOUGH {
        let answer: Value = json::from_slice(&web.get(&url, &PAUSES)?)
            .ok()
            .context("no answer")?;
        let pages = answer.pointer("/query/pages").and_then(Value::as_object);
        for page in pages.into_iter().flat_map(|pages| pages.values()) {
            let text = page
                .get("extract")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.chars().count() > 120 {
                all += &text;
                all.push('\n');
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    Ok(all)
}
pub fn fetch(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let folder = words.path()?;
    let only_tables = words.rest() == ["tables"];
    std::fs::create_dir_all(folder.join("texts"))?;
    let web = Web::new("letter-counts/1.0");
    let keep =
        |path: &Path, is: &[u8]| -> Result<()> { Ok(std::fs::File::create(path)?.write_all(is)?) };
    let tables = TABLES.split_whitespace();
    let tables = tables.map(|path| {
        let name = path.rsplit('/').next().unwrap_or(path);
        (format!("{name}.txt"), format!("{UNICODE}{path}.txt"))
    });
    let pages = PAGES.split_whitespace();
    let pages = pages.map(|page| (format!("index-{page}.txt"), format!("{INDEXES}{page}.txt")));
    for (name, url) in tables.chain(pages) {
        let path = folder.join(name);
        if !path.exists() {
            keep(&path, &web.get(&url, &PAUSES)?)?;
        }
    }
    for language in LANGUAGES.split_whitespace().filter(|_| !only_tables) {
        let path = folder.join("texts").join(format!("{language}.txt"));
        if !path.exists() {
            keep(&path, texts(&web, language)?.as_bytes())?;
            println!("{language}");
        }
    }
    Ok(())
}
