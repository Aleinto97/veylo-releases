//! The tables `atlas fetch` keeps in a folder: rows of an item of Wikidata's and what it has, and answers in JSON.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Value};
use veylo_base::pattern::Pattern;

/// Items and what each has, in the order they stand in the table.
pub struct Table<T> {
    pub items: Vec<String>,
    has: HashMap<String, Vec<T>>,
}
impl<T> Table<T> {
    fn of(rows: impl IntoIterator<Item = (String, T)>) -> Self {
        let mut table = Self {
            items: Vec::new(),
            has: HashMap::new(),
        };
        for (item, value) in rows {
            let all = table.has.entry(item.clone()).or_insert_with(|| {
                table.items.push(item);
                Vec::new()
            });
            all.push(value);
        }
        table
    }
    pub fn get(&self, item: &str) -> &[T] {
        self.has.get(item).map_or(&[], Vec::as_slice)
    }
}

pub struct Folder(PathBuf);
impl Folder {
    pub fn new(path: &Path) -> Self {
        Self(path.to_owned())
    }
    pub fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    pub fn has(&self, name: &str) -> bool {
        self.at(name).exists()
    }
    /// All of a file, or nothing where it is not there.
    pub fn text(&self, name: &str) -> Result<String> {
        match std::fs::read_to_string(self.at(name)) {
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            read => read.with_context(|| name.to_owned()),
        }
    }
    pub fn keep(&self, name: &str, text: impl AsRef<[u8]>) -> Result<()> {
        std::fs::write(self.at(name), text).with_context(|| name.to_owned())
    }
    /// The rows of a table, without its head.
    pub fn rows(&self, name: &str) -> Result<Vec<Vec<String>>> {
        let text = self.text(&format!("{name}.tsv"))?;
        if text.is_empty() {
            eprintln!("missing table {name}");
        }
        let rows = text.split('\n').skip(1).filter(|row| !row.is_empty());
        Ok(rows
            .map(|row| row.split('\t').map(str::to_owned).collect())
            .collect())
    }
    pub fn many(&self, name: &str) -> Result<Table<String>> {
        let rows = self.rows(name)?.into_iter().filter(|row| row.len() > 1);
        Ok(Table::of(rows.map(|mut row| {
            (item(&row[0]).to_owned(), row.swap_remove(1))
        })))
    }
    /// What is another item.
    pub fn items(&self, name: &str) -> Result<Table<String>> {
        let many = self.rows(name)?.into_iter().filter(|row| row.len() > 1);
        let items = many.filter(|row| row[1].starts_with("<Q"));
        Ok(Table::of(items.map(|row| {
            (item(&row[0]).to_owned(), item(&row[1]).to_owned())
        })))
    }
    /// What is a text, in any language.
    pub fn texts(&self, name: &str) -> Result<Table<String>> {
        let quoted = Quoted::new();
        let many = self.rows(name)?.into_iter().filter(|row| row.len() > 1);
        let texts = many.map(|row| (item(&row[0]).to_owned(), quoted.text(&row[1])));
        Ok(Table::of(texts.filter(|(_, text)| !text.is_empty())))
    }
    /// An object, which has nothing where it is not there.
    pub fn json(&self, name: &str) -> Result<json::Map<String, Value>> {
        let text = self.text(&format!("{name}.json"))?;
        if text.is_empty() {
            return Ok(json::Map::new());
        }
        let value: Value = json::from_str(&text)
            .ok()
            .with_context(|| format!("{name}.json"))?;
        value
            .as_object()
            .cloned()
            .with_context(|| format!("{name}.json: no object"))
    }
    /// A list of names.
    pub fn list(&self, name: &str) -> Result<Vec<String>> {
        let text = self.text(&format!("{name}.json"))?;
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let value: Value = json::from_str(&text)
            .ok()
            .with_context(|| format!("{name}.json"))?;
        Ok(strings(Some(&value)))
    }
}
pub fn strings(value: Option<&Value>) -> Vec<String> {
    let all = value.and_then(Value::as_array).into_iter().flatten();
    all.filter_map(Value::as_str).map(str::to_owned).collect()
}
/// `<Q42>` as `Q42`.
pub fn item(text: &str) -> &str {
    text.trim_matches(['<', '>'])
}
/// Reads `"a text"@en`.
pub struct Quoted(Pattern);
impl Quoted {
    pub fn new() -> Self {
        Self(Pattern::new(r#"^"([^\n]*)"(?:@[\w-]+)?$"#))
    }
    /// What stands between the quotes.
    pub fn plain(&self, value: &str) -> Option<String> {
        Some(self.0.find(value)?[1].replace("\\\"", "\""))
    }
    /// The same as one line.
    pub fn text(&self, value: &str) -> String {
        let text = self.plain(value).unwrap_or_default();
        spaced(&text.replace("\\n", " ").replace("\\\\", "\\"))
    }
}
/// With one space wherever there is any.
pub fn spaced(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_read() {
        let folder = veylo_base::temp::folder().unwrap();
        let here = Folder::new(folder.path());
        here.keep(
            "a.tsv",
            "?f\t?x\n<Q1>\t\"One \\\"1\\\"\"@en\n<Q2>\t<Q3>\n<Q1>\t\"Uno\"@it\n",
        )
        .unwrap();
        let many = here.many("a").unwrap();
        assert_eq!(
            (many.items.len(), many.get("Q1").len(), many.get("Q9").len()),
            (2, 2, 0)
        );
        assert_eq!(here.texts("a").unwrap().get("Q1"), ["One \"1\"", "Uno"]);
        assert_eq!(here.items("a").unwrap().get("Q2"), ["Q3"]);
        assert!(here.rows("b").unwrap().is_empty() && here.json("b").unwrap().is_empty());
        here.keep("c.json", r#"["x", "y"]"#).unwrap();
        assert_eq!(here.list("c").unwrap(), ["x", "y"]);
    }
}
