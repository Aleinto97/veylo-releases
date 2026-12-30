//! Reads the tables of a store that SQLite wrote, as Veylo's library was kept until 0.35. It reads and
//! never writes: whoever updates from an old version has such a file, and it stays as it is.
//!
//! What a crash left in the log beside the file (`-wal`) counts as SQLite has it: every change up to
//! the last one that was whole. (Written from SQLite's own description of its file format.)

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Why a file cannot be read.
#[derive(Debug)]
pub(crate) enum Unreadable {
    /// It is not one of SQLite's, or what is in it cannot be.
    Damaged(&'static str),
    Io(std::io::Error),
}
impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Damaged(what) => write!(f, "the old store is damaged: {what}"),
            Self::Io(e) => write!(f, "the old store cannot be read: {e}"),
        }
    }
}
impl std::error::Error for Unreadable {}
impl From<std::io::Error> for Unreadable {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
type Result<T> = std::result::Result<T, Unreadable>;
fn damaged<T>(what: &'static str) -> Result<T> {
    Err(Unreadable::Damaged(what))
}

/// What stands in one place of a row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}
impl Cell {
    pub fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(v) => Some(*v),
            Self::Real(v) => Some(*v as i64),
            Self::Text(v) => v.trim().parse().ok(),
            Self::Null | Self::Blob(_) => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(v) => Some(v),
            _ => None,
        }
    }
    pub fn into_text(self) -> Option<String> {
        match self {
            Self::Text(v) => Some(v),
            Self::Blob(v) => String::from_utf8(v).ok(),
            Self::Integer(v) => Some(v.to_string()),
            Self::Null | Self::Real(_) => None,
        }
    }
}

/// How text is written.
#[derive(Clone, Copy, PartialEq)]
enum Letters {
    Utf8,
    Utf16Le,
    Utf16Be,
}

/// Larger than any row that was ever written: a title's details had 1 MiB at most, an answer kept 8.
const MOST_IN_A_ROW: u64 = 64 << 20;
/// More levels than a tree of 2^32 pages has.
const DEEPEST: usize = 40;

pub(crate) struct Database {
    file: File,
    /// The log, and where the newest whole copy of a page begins in it.
    log: Option<File>,
    newer: HashMap<u32, u64>,
    page: usize,
    /// Of a page so many bytes are the tables'.
    usable: usize,
    pages: u32,
    letters: Letters,
    /// The number Veylo gave the kind of its tables.
    pub version: u32,
    /// Rows that cannot be read are left out, and are no reason to give up.
    pub what_can_be: bool,
    tables: Vec<Table>,
}
/// A place of a row that is wanted: which one, what stands there where the row is older than its column, and
/// whether it holds fractions.
type Place = (usize, Cell, bool);
#[derive(Debug)]
struct Table {
    name: String,
    root: u32,
    columns: Vec<Column>,
}
#[derive(Debug, PartialEq)]
struct Column {
    name: String,
    /// What stands in it where the row is older than the column.
    before: Cell,
    /// It holds fractions: whole ones are written as whole numbers, and are fractions all the same.
    real: bool,
}

fn u16_at(b: &[u8], at: usize) -> Result<usize> {
    match b.get(at..at + 2) {
        Some(b) => Ok(usize::from(u16::from_be_bytes([b[0], b[1]]))),
        None => damaged("a page ends too early"),
    }
}
fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    match b.get(at..at + 4) {
        Some(b) => Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        None => damaged("a page ends too early"),
    }
}
/// A number of up to nine bytes, seven bits in each but the ninth; moves `at` behind it.
fn varint(b: &[u8], at: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for i in 0..9 {
        let Some(byte) = b.get(*at) else {
            return damaged("a number ends too early");
        };
        *at += 1;
        if i == 8 {
            return Ok(v << 8 | u64::from(*byte));
        }
        v = v << 7 | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Ok(v);
        }
    }
    Ok(v)
}

/// The sums SQLite proves its log with, going on from `sum`: over words of four bytes, by twos.
fn sums(mut sum: [u32; 2], bytes: &[u8], big: bool) -> [u32; 2] {
    let word = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    for two in bytes.chunks_exact(8) {
        sum[0] = sum[0].wrapping_add(word(two)).wrapping_add(sum[1]);
        sum[1] = sum[1].wrapping_add(word(&two[4..])).wrapping_add(sum[0]);
    }
    sum
}

impl Database {
    /// Opens a store as it was left. There is none: `None`.
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut head = [0; 100];
        let there = read_up_to(&mut file, &mut head)?;
        let mut beside = path.as_os_str().to_owned();
        beside.push("-wal");
        let log = match File::open(PathBuf::from(beside)) {
            Ok(log) => Some(log),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut it = Self {
            file,
            log: None,
            newer: HashMap::new(),
            page: 0,
            usable: 0,
            pages: 0,
            letters: Letters::Utf8,
            version: 0,
            what_can_be: false,
            tables: Vec::new(),
        };
        // (All of a young store may still be in its log.)
        if there == head.len() {
            it.page = page_size(&head)?;
            let long = it.file.metadata()?.len() / it.page as u64;
            it.pages = u32::try_from(long).unwrap_or(u32::MAX);
        }
        if let Some(log) = log {
            it.read_log(log)?;
        }
        if it.pages == 0 {
            // (Nothing was ever written to it.)
            return Ok(None);
        }
        let first = it.read_page(1)?;
        let size = page_size(&first)?;
        if size != it.page {
            return damaged("two sizes of a page");
        }
        it.usable = it.page - usize::from(first[20]);
        if it.usable < 480 {
            return damaged("the size of a page");
        }
        it.letters = match u32_at(&first, 56)? {
            0 | 1 => Letters::Utf8,
            2 => Letters::Utf16Le,
            3 => Letters::Utf16Be,
            _ => return damaged("how text is written"),
        };
        it.version = u32_at(&first, 60)?;
        it.tables = it.read_tables()?;
        Ok(Some(it))
    }

    /// Finds the newest whole copy of each page in the log: of all that was written up to the last
    /// change that was finished.
    fn read_log(&mut self, mut log: File) -> Result<()> {
        let mut head = [0; 32];
        if read_up_to(&mut log, &mut head)? < head.len() {
            return Ok(());
        }
        let magic = u32_at(&head, 0)?;
        let page = u32_at(&head, 8)? as usize;
        let known = matches!(magic, 0x377f_0682 | 0x377f_0683) && u32_at(&head, 4)? == 3_007_000;
        if !known || !page.is_power_of_two() || !(512..=65536).contains(&page) {
            return Ok(());
        }
        if self.page != 0 && self.page != page {
            return damaged("two sizes of a page");
        }
        let big = magic & 1 == 1;
        let mut sum = sums([0; 2], &head[..24], big);
        if sum != [u32_at(&head, 24)?, u32_at(&head, 28)?] {
            return Ok(());
        }
        let salt = head[16..24].to_vec();
        let mut frame = vec![0; 24 + page];
        let (mut at, mut whole) = (32u64, HashMap::new());
        let mut begun: Vec<(u32, u64)> = Vec::new();
        let mut reader = std::io::BufReader::with_capacity(1 << 16, &mut log);
        while read_up_to(&mut reader, &mut frame)? == frame.len() {
            sum = sums(sum, &frame[..8], big);
            sum = sums(sum, &frame[24..], big);
            let right = sum == [u32_at(&frame, 16)?, u32_at(&frame, 20)?];
            if !right || frame[8..16] != salt[..] {
                // (What follows is from before the log was begun anew, or was torn.)
                break;
            }
            begun.push((u32_at(&frame, 0)?, at + 24));
            let pages = u32_at(&frame, 4)?;
            if pages > 0 {
                whole.extend(begun.drain(..));
                self.pages = pages;
                self.page = page;
            }
            at += frame.len() as u64;
        }
        whole.retain(|number, _| *number <= self.pages);
        self.newer = whole;
        self.log = Some(log);
        Ok(())
    }

    fn read_page(&mut self, number: u32) -> Result<Vec<u8>> {
        if number == 0 || number > self.pages {
            return damaged("a page that is not there");
        }
        let mut page = vec![0; self.page];
        let newer = self.newer.get(&number).copied();
        let (file, at) = match (newer, &mut self.log) {
            (Some(at), Some(log)) => (log, at),
            _ => (&mut self.file, u64::from(number - 1) * self.page as u64),
        };
        file.seek(SeekFrom::Start(at))?;
        if read_up_to(file, &mut page)? < page.len() {
            return damaged("a page ends too early");
        }
        Ok(page)
    }

    /// The tables there are, from the first one, which lists them.
    fn read_tables(&mut self) -> Result<Vec<Table>> {
        let mut tables = Vec::new();
        let mut rows = Vec::new();
        let places: Vec<_> = (0..5).map(|i| (i, Cell::Null, false)).collect();
        self.walk(1, &places, &mut |row| rows.push(row))?;
        for row in rows {
            let [kind, name, _, root, words] = &row[..] else {
                return damaged("the list of its tables");
            };
            if kind.text() != Some("table") {
                continue;
            }
            let (Some(name), Some(words)) = (name.text(), words.text()) else {
                continue;
            };
            let root = root.integer().and_then(|root| u32::try_from(root).ok());
            tables.push(Table {
                name: name.to_owned(),
                root: root.unwrap_or(0),
                columns: columns(words),
            });
        }
        Ok(tables)
    }

    /// Hands over every row of a table: what stands in each of `columns`, nothing where there is no such
    /// column. A table that is not there has none.
    pub fn rows(
        &mut self,
        table: &str,
        columns: &[&str],
        mut with: impl FnMut(Vec<Cell>),
    ) -> Result<()> {
        let Some(found) = self.tables.iter().find(|t| t.name == table) else {
            return Ok(());
        };
        let root = found.root;
        // Which place of a row each one has.
        let places: Vec<Place> = columns
            .iter()
            .map(|name| {
                let mut all = found.columns.iter().enumerate();
                match all.find(|(_, column)| column.name.eq_ignore_ascii_case(name)) {
                    Some((i, column)) => (i, column.before.clone(), column.real),
                    None => (usize::MAX, Cell::Null, false),
                }
            })
            .collect();
        self.walk(root, &places, &mut with)
    }

    /// Goes through the tree of a table, whose rows are all in its leaves.
    fn walk(&mut self, root: u32, places: &[Place], with: &mut dyn FnMut(Vec<Cell>)) -> Result<()> {
        // The pages still to be seen, the next one last, each with how deep it lies.
        let mut left = vec![(root, 0)];
        let mut seen = 0u64;
        while let Some((number, deep)) = left.pop() {
            seen += 1;
            if deep > DEEPEST || seen > u64::from(self.pages) {
                return damaged("a tree that goes round in circles");
            }
            if let Err(e) = self.walk_page(number, deep, &mut left, places, with) {
                if !self.what_can_be {
                    return Err(e);
                }
            }
        }
        Ok(())
    }
    fn walk_page(
        &mut self,
        number: u32,
        deep: usize,
        left: &mut Vec<(u32, usize)>,
        places: &[Place],
        with: &mut dyn FnMut(Vec<Cell>),
    ) -> Result<()> {
        let page = self.read_page(number)?;
        let head = if number == 1 { 100 } else { 0 };
        let cells = u16_at(&page, head + 3)?;
        match page.get(head) {
            Some(0x0d) => {
                for i in 0..cells {
                    let at = u16_at(&page, head + 8 + 2 * i);
                    let row = at.and_then(|at| self.row(&page, at, places));
                    match row {
                        Ok(row) => with(row),
                        Err(_) if self.what_can_be => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            Some(0x05) => {
                let last = u32_at(&page, head + 8)?;
                left.push((last, deep + 1));
                for i in (0..cells).rev() {
                    let at = u16_at(&page, head + 12 + 2 * i)?;
                    left.push((u32_at(&page, at)?, deep + 1));
                }
            }
            _ => return damaged("a page of another kind"),
        }
        Ok(())
    }

    /// The row whose cell begins at `at` of a leaf: what stands in some places of it.
    fn row(&mut self, page: &[u8], mut at: usize, places: &[Place]) -> Result<Vec<Cell>> {
        let long = varint(page, &mut at)?;
        let _number = varint(page, &mut at)?;
        if long > MOST_IN_A_ROW {
            return damaged("a row that is too long");
        }
        let long = long as usize;
        // So much of it may stand in the page itself, and the rest in pages of its own.
        let most = self.usable - 35;
        let here = if long <= most {
            long
        } else {
            let least = (self.usable - 12) * 32 / 255 - 23;
            let some = least + (long - least) % (self.usable - 4);
            if some <= most {
                some
            } else {
                least
            }
        };
        let Some(own) = page.get(at..at + here) else {
            return damaged("a row ends too early");
        };
        if here == long {
            return self.cells(own, places);
        }
        let mut row = Vec::with_capacity(long);
        row.extend_from_slice(own);
        let mut next = u32_at(page, at + here)?;
        while row.len() < long {
            let more = self.read_page(next)?;
            next = u32_at(&more, 0)?;
            let some = (long - row.len()).min(self.usable - 4);
            row.extend_from_slice(&more[4..4 + some]);
        }
        self.cells(&row, places)
    }

    /// What stands in those places of a row: first it says what kind each cell is of, then come the cells.
    fn cells(&self, row: &[u8], places: &[Place]) -> Result<Vec<Cell>> {
        let mut at = 0;
        let head = varint(row, &mut at)?;
        let Some(head) = usize::try_from(head).ok().filter(|head| *head <= row.len()) else {
            return damaged("a row ends too early");
        };
        let mut cells: Vec<Cell> = places.iter().map(|(_, before, _)| before.clone()).collect();
        let (mut from, mut number) = (head, 0);
        while at < head {
            let kind = varint(&row[..head], &mut at)?;
            let long = match kind {
                0 | 8 | 9 => 0,
                1..=4 => kind as usize,
                5 => 6,
                6 | 7 => 8,
                10 | 11 => return damaged("a cell of no kind"),
                _ => usize::try_from((kind - 12) / 2).unwrap_or(usize::MAX),
            };
            let bytes = from.checked_add(long).and_then(|end| row.get(from..end));
            let Some(bytes) = bytes else {
                return damaged("a row ends too early");
            };
            from += long;
            number += 1;
            let Some(i) = places.iter().position(|(place, ..)| *place == number - 1) else {
                continue;
            };
            cells[i] = match kind {
                0 => Cell::Null,
                1..=6 => {
                    let first = if bytes[0] & 0x80 == 0 { 0 } else { -1 };
                    Cell::Integer(bytes.iter().fold(first, |v, b| v << 8 | i64::from(*b)))
                }
                7 => {
                    let bits = bytes.iter().fold(0, |v, b| v << 8 | u64::from(*b));
                    Cell::Real(f64::from_bits(bits))
                }
                8 | 9 => Cell::Integer(kind as i64 - 8),
                _ if kind % 2 == 0 => Cell::Blob(bytes.to_vec()),
                _ => Cell::Text(self.text(bytes)),
            };
            if let (Cell::Integer(v), true) = (&cells[i], places[i].2) {
                cells[i] = Cell::Real(*v as f64);
            }
        }
        Ok(cells)
    }
    fn text(&self, bytes: &[u8]) -> String {
        let twos = |of: fn([u8; 2]) -> u16| {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|b| of([b[0], b[1]])).collect();
            String::from_utf16_lossy(&units)
        };
        match self.letters {
            Letters::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Letters::Utf16Le => twos(u16::from_le_bytes),
            Letters::Utf16Be => twos(u16::from_be_bytes),
        }
    }
}

/// How large the pages of a file are, by its first bytes.
fn page_size(head: &[u8]) -> Result<usize> {
    if !head.starts_with(b"SQLite format 3\0") {
        return damaged("it is not one");
    }
    let page = match u16_at(head, 16)? {
        1 => 65536,
        page => page,
    };
    match page.is_power_of_two() && page >= 512 {
        true => Ok(page),
        false => damaged("the size of a page"),
    }
}

/// Fills `out` as far as there is something to read.
fn read_up_to(from: &mut impl Read, out: &mut [u8]) -> std::io::Result<usize> {
    let mut there = 0;
    while there < out.len() {
        match from.read(&mut out[there..]) {
            Ok(0) => break,
            Ok(some) => there += some,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(there)
}

/// The columns of a table by the words it was made with, and what each is where a row does not have it.
fn columns(words: &str) -> Vec<Column> {
    let (Some(from), Some(to)) = (words.find('('), words.rfind(')')) else {
        return Vec::new();
    };
    let mut columns = Vec::new();
    for part in parts(words.get(from + 1..to).unwrap_or_default()) {
        let tokens = tokens(part);
        let Some(name) = tokens.first() else {
            continue;
        };
        // (What is said of the table and not of a column. None of ours has such a name.)
        let of_table = ["primary", "foreign", "unique", "check", "constraint"];
        if of_table.iter().any(|word| name.eq_ignore_ascii_case(word)) {
            continue;
        }
        let default = tokens
            .iter()
            .position(|t| t.eq_ignore_ascii_case("default"));
        let before = match default.and_then(|i| tokens.get(i + 1)) {
            Some(text) if text.starts_with('\'') => {
                Cell::Text(text.trim_matches('\'').replace("''", "'"))
            }
            Some(number) => number.parse().map_or(Cell::Null, Cell::Integer),
            None => Cell::Null,
        };
        let real = ["real", "float", "double"];
        let kind = tokens.get(1).copied().unwrap_or_default();
        columns.push(Column {
            name: unquoted(name),
            before,
            real: real.iter().any(|word| kind.eq_ignore_ascii_case(word)),
        });
    }
    columns
}
/// What stands between commas, but for those inside of brackets and of text.
fn parts(words: &str) -> Vec<&str> {
    let (mut parts, mut from, mut deep, mut quote) = (Vec::new(), 0, 0, None);
    for (i, c) in words.char_indices() {
        match (quote, c) {
            (Some(end), _) if c == end => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '[') => quote = Some(']'),
            (None, '(') => deep += 1,
            (None, ')') => deep -= 1,
            (None, ',') if deep == 0 => {
                parts.push(&words[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&words[from..]);
    parts
}
/// Words, and pieces of text in one with their quotes.
fn tokens(part: &str) -> Vec<&str> {
    let (mut tokens, mut from, mut quote) = (Vec::new(), None, None);
    for (i, c) in part.char_indices() {
        match (quote, c) {
            (Some(end), _) => {
                if c == end {
                    quote = None;
                }
            }
            (None, '\'' | '"' | '`') => {
                quote = Some(c);
                from.get_or_insert(i);
            }
            (None, _) if c.is_whitespace() || c == '(' || c == ')' => {
                if let Some(from) = from.take() {
                    tokens.push(&part[from..i]);
                }
            }
            _ => {
                from.get_or_insert(i);
            }
        }
    }
    if let Some(from) = from {
        tokens.push(&part[from..]);
    }
    tokens
}
fn unquoted(name: &str) -> String {
    let inner = name.strip_prefix(['"', '`', '[']);
    let inner = inner.and_then(|name| name.strip_suffix(['"', '`', ']']));
    inner.unwrap_or(name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::Dice;
    use crate::tests::Data;

    /// What SQLite itself wrote, of odd kinds; beside each is what it read there again. (Many more by hand:
    /// VEYLO_ODD is another folder of them.)
    fn odd() -> PathBuf {
        let here = || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/store/odd");
        std::env::var_os("VEYLO_ODD").map_or_else(here, PathBuf::from)
    }
    const COLUMNS: [&str; 5] = ["key", "body", "number", "part", "later"];
    fn rows(path: &Path) -> Vec<Vec<Cell>> {
        let mut rows = Vec::new();
        let mut db = Database::open(path).unwrap().expect("a store");
        assert_eq!(db.version, 3);
        db.rows("things", &COLUMNS, |row| rows.push(row)).unwrap();
        rows
    }

    /// Pages of several sizes, rows on many pages, text of each kind, all of it still in the log or some of it,
    /// a log begun anew, a change that was never finished, a column that came later.
    #[test]
    fn rows_are_those_sqlite_reads() {
        let mut seen = 0;
        for said in std::fs::read_dir(odd()).unwrap().flatten() {
            let path = said.path();
            if path.extension().is_none_or(|kind| kind != "json") {
                continue;
            }
            seen += 1;
            let said = std::fs::read(&path).unwrap();
            let said: Vec<Vec<veylo_base::json::Value>> =
                veylo_base::json::from_slice(&said).unwrap();
            let cell = |said: &veylo_base::json::Value| match said {
                veylo_base::json::Value::Null => Cell::Null,
                veylo_base::json::Value::String(text) => Cell::Text(text.clone()),
                veylo_base::json::Value::Number(number) => Cell::Integer(number.as_i64().unwrap()),
                said => match (said["real"].as_str(), said["blob"].as_str()) {
                    (Some(real), _) => Cell::Real(real.parse().unwrap()),
                    (_, Some(blob)) => {
                        let byte = |i: usize| u8::from_str_radix(&blob[i..i + 2], 16).unwrap();
                        Cell::Blob((0..blob.len()).step_by(2).map(byte).collect())
                    }
                    _ => panic!("{said}"),
                },
            };
            let said: Vec<Vec<Cell>> = said
                .iter()
                .map(|row| row.iter().map(cell).collect())
                .collect();
            assert!(said.len() > 5);
            let path = path.with_extension("sqlite3");
            assert_eq!(rows(&path), said, "{}", path.display());
        }
        assert!(seen >= 3);
    }

    /// Cut or damaged anywhere, a store is read as far as it goes or refused; nothing panics, and nothing takes
    /// more room than there is.
    #[test]
    fn damage_does_no_harm() {
        let mut dice = Dice(9);
        let read = |name: &str| std::fs::read(odd().join(name)).unwrap();
        let (file, log) = (read("unfinished.sqlite3"), read("unfinished.sqlite3-wal"));
        let data = Data::new();
        let (path, beside) = (data.0.join("core.sqlite3"), data.0.join("core.sqlite3-wal"));
        for round in 0..crate::store::tests::rounds(600) {
            let (mut file, mut log) = (file.clone(), log.clone());
            for _ in 0..=dice.below(4) {
                let of = if round % 2 == 0 { &mut file } else { &mut log };
                match dice.below(3) {
                    0 => of.truncate(dice.below(of.len() + 1)),
                    _ if of.is_empty() => {}
                    1 => {
                        // (Mostly where the numbers of a page are.)
                        let page = dice.below(of.len()) & !1023;
                        let at = (page + dice.below(64)).min(of.len() - 1);
                        of[at] = dice.below(256) as u8;
                    }
                    _ => {
                        let at = dice.below(of.len());
                        of[at] ^= 1 << dice.below(8);
                    }
                }
            }
            std::fs::write(&path, &file).unwrap();
            std::fs::write(&beside, &log).unwrap();
            if let Ok(Some(mut db)) = Database::open(&path) {
                db.what_can_be = dice.below(2) == 0;
                let _ = db.rows("things", &COLUMNS, |_| {});
            }
        }
    }

    #[test]
    fn columns_are_told_by_the_words_of_a_table() {
        let of = columns(
            "CREATE TABLE \"x\"(key TEXT PRIMARY KEY, \"two words\" TEXT DEFAULT 'it''s, so',
               n INTEGER NOT NULL DEFAULT (5), m REAL, PRIMARY KEY(a,b), CONSTRAINT c CHECK (n > 1))",
        );
        let named = |name: &str, before: Cell| Column {
            name: name.to_owned(),
            before,
            real: name == "m",
        };
        assert_eq!(
            of,
            [
                named("key", Cell::Null),
                named("two words", Cell::Text("it's, so".into())),
                named("n", Cell::Integer(5)),
                named("m", Cell::Null),
            ]
        );
        assert!(columns("nothing").is_empty());
    }
    #[test]
    fn no_store_is_none() {
        let data = Data::new();
        let path = data.0.join("core.sqlite3");
        assert!(Database::open(&path).unwrap().is_none());
        std::fs::write(&path, "").unwrap();
        assert!(Database::open(&path).unwrap().is_none());
        std::fs::write(&path, "something else, longer than it".repeat(9)).unwrap();
        assert!(matches!(Database::open(&path), Err(Unreadable::Damaged(_))));
    }
}
