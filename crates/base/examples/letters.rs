//! Makes the tables of `src/letters/` from what Unicode and WHATWG publish:
//!
//!   cargo run -p veylo-base --example letters -- <folder>
//!
//! The folder is what `tools/letters/fetch.py` got: `UnicodeData.txt`, `DerivedBidiClass.txt` and
//! `BidiBrackets.txt`, and the `index-*.txt` of https://encoding.spec.whatwg.org/. How each table is laid out is
//! said where it is read.
use std::collections::BTreeMap;
use std::path::Path;

fn main() {
    let from = std::env::args().nth(1).expect("the folder with the tables");
    let from = Path::new(&from);
    let read = |name: &str| {
        let path = from.join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let to = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/letters");
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(to.join(name), bytes).unwrap();
        println!("{name}: {} bytes", bytes.len());
    };
    let number = |text: &str| u32::from_str_radix(text.trim(), 16).unwrap();

    // Letters taken apart, and marks.
    let data = read("UnicodeData.txt");
    let mut marks: Vec<u32> = Vec::new();
    let mut parts: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for line in data.lines() {
        let fields: Vec<&str> = line.split(';').collect();
        let letter = number(fields[0]);
        if fields[2].starts_with('M') {
            marks.push(letter);
        }
        // (What stands behind a word in brackets only looks alike.)
        if !fields[5].is_empty() && !fields[5].starts_with('<') {
            parts.insert(letter, fields[5].split(' ').map(number).collect());
        }
    }
    fn whole(letter: u32, parts: &BTreeMap<u32, Vec<u32>>) -> Vec<u32> {
        match parts.get(&letter) {
            Some(all) => all.iter().flat_map(|part| whole(*part, parts)).collect(),
            None => vec![letter],
        }
    }
    let is_mark = |letter: &u32| marks.binary_search(letter).is_ok();
    let mut bare = Vec::new();
    for letter in parts.keys().filter(|letter| !is_mark(letter)) {
        let mut all = whole(*letter, &parts);
        all.retain(|part| !is_mark(part));
        // (Three letters of one script have more than one part, all of it letters: they stay whole.)
        if let [one] = all[..] {
            bare.extend(letter.to_le_bytes());
            bare.extend(one.to_le_bytes());
        }
    }
    write("bare.bin", &bare);
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for mark in marks {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == mark => *last = mark,
            _ => ranges.push((mark, mark)),
        }
    }
    let ranges: Vec<u8> = ranges
        .iter()
        .flat_map(|(a, b)| [a.to_le_bytes(), b.to_le_bytes()].concat())
        .collect();
    write("marks.bin", &ranges);

    // Which way letters are read.
    const WAYS: [&str; 23] = [
        "L", "R", "AL", "EN", "ES", "ET", "AN", "CS", "NSM", "BN", "B", "S", "WS", "ON", "LRE",
        "LRO", "RLE", "RLO", "PDF", "LRI", "RLI", "FSI", "PDI",
    ];
    let long = [
        "Left_To_Right",
        "Right_To_Left",
        "Arabic_Letter",
        "European_Terminator",
    ];
    let way = |name: &str| {
        let name = name.trim();
        let of_long = [0, 1, 2, 5];
        let at = long
            .iter()
            .position(|long| *long == name)
            .map(|i| of_long[i]);
        at.or_else(|| WAYS.iter().position(|way| *way == name))
            .unwrap_or_else(|| panic!("{name}")) as u8
    };
    let mut ways = vec![0u8; 0x11_0000];
    let ways_told = read("DerivedBidiClass.txt");
    // (First what is said of letters there are not yet, then those there are.)
    for there in [false, true] {
        for line in ways_told.lines() {
            let line = match there {
                false => match line.strip_prefix("# @missing: ") {
                    Some(line) => line,
                    None => continue,
                },
                true => line.split('#').next().unwrap(),
            };
            let Some((range, name)) = line.split_once(';') else {
                continue;
            };
            let (first, last) = range.trim().split_once("..").unwrap_or((range, range));
            ways[number(first) as usize..=number(last) as usize].fill(way(name));
        }
    }
    let mut runs: Vec<u8> = Vec::new();
    for (i, way) in ways.iter().enumerate() {
        if i == 0 || ways[i - 1] != *way {
            runs.extend((i as u32 | u32::from(*way) << 24).to_le_bytes());
        }
    }
    write("ways.bin", &runs);
    let mut brackets = Vec::new();
    for line in read("BidiBrackets.txt").lines() {
        let fields: Vec<&str> = line
            .split('#')
            .next()
            .unwrap()
            .split(';')
            .map(str::trim)
            .collect();
        if let [one, other, "o"] = fields[..] {
            brackets.extend((number(one) as u16).to_le_bytes());
            brackets.extend((number(other) as u16).to_le_bytes());
        }
    }
    write("brackets.bin", &brackets);

    // How letters were written before Unicode.
    let index = |name: &str| -> Vec<(usize, u32)> {
        let text = read(&format!("index-{name}.txt"));
        let lines = text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty());
        lines
            .map(|line| {
                let mut fields = line.split_whitespace();
                let at = fields.next().unwrap().parse().unwrap();
                (at, number(fields.next().unwrap().trim_start_matches("0x")))
            })
            .collect()
    };
    let mut pages = Vec::new();
    for name in [
        "windows-1250",
        "windows-1251",
        "windows-1252",
        "windows-1253",
        "windows-1254",
        "windows-1255",
        "windows-1256",
        "windows-1257",
        "windows-1258",
        "iso-8859-2",
        "iso-8859-4",
        "iso-8859-13",
    ] {
        let mut page = [0u16; 128];
        index(name)
            .into_iter()
            .for_each(|(at, letter)| page[at] = letter as u16);
        pages.extend(page.iter().flat_map(|letter| letter.to_le_bytes()));
    }
    write("pages.bin", &pages);
    for (name, long) in [
        ("jis0208", 11_280),
        ("euc-kr", 23_940),
        ("gb18030", 23_940),
        ("big5", 19_782),
    ] {
        let mut table = vec![0u16; long];
        // (Of Big5 some are beyond the first 65,536: all of those in the third such lot.)
        let mut beyond = vec![0u8; if name == "big5" { long.div_ceil(8) } else { 0 }];
        for (at, letter) in index(name) {
            table[at] = letter as u16;
            if letter > 0xffff {
                assert_eq!(letter >> 16, 2);
                beyond[at / 8] |= 1 << (at % 8);
            }
        }
        let table: Vec<u8> = table
            .iter()
            .flat_map(|letter| letter.to_le_bytes())
            .chain(beyond)
            .collect();
        write(&format!("{name}.bin"), &table);
    }
    let ranges: Vec<u8> = index("gb18030-ranges")
        .iter()
        .flat_map(|(at, letter)| [(*at as u32).to_le_bytes(), letter.to_le_bytes()].concat())
        .collect();
    write("gb18030-ranges.bin", &ranges);
}
