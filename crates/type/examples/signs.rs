//! Makes `src/signs.bin` from what Unicode publishes:
//!
//!   cargo run -p veylo-type --example signs -- <folder>
//!
//! The folder is what `tools/letters/fetch.py` got. How the file is laid out is said where it is read, in
//! `src/signs.rs`; the words there stand in the same order as here.
use std::collections::BTreeMap;
use std::path::Path;

const KINDS: [&str; 30] = [
    "Cn", "Cc", "Cf", "Co", "Cs", "Ll", "Lm", "Lo", "Lt", "Lu", "Mc", "Me", "Mn", "Nd", "Nl", "No",
    "Pc", "Pd", "Pe", "Pf", "Pi", "Po", "Ps", "Sc", "Sk", "Sm", "So", "Zl", "Zp", "Zs",
];
const JOINS: [&str; 8] = ["U", "R", "D", "C", "L", "T", "ALAPH", "DALATH RISH"];
const PARTS: [&str; 37] = [
    "Other",
    "Avagraha",
    "Bindu",
    "Brahmi_Joining_Number",
    "Cantillation_Mark",
    "Consonant",
    "Consonant_Dead",
    "Consonant_Final",
    "Consonant_Head_Letter",
    "Consonant_Initial_Postfixed",
    "Consonant_Killer",
    "Consonant_Medial",
    "Consonant_Placeholder",
    "Consonant_Preceding_Repha",
    "Consonant_Prefixed",
    "Consonant_Subjoined",
    "Consonant_Succeeding_Repha",
    "Consonant_With_Stacker",
    "Gemination_Mark",
    "Invisible_Stacker",
    "Joiner",
    "Modifying_Letter",
    "Non_Joiner",
    "Nukta",
    "Number",
    "Number_Joiner",
    "Pure_Killer",
    "Register_Shifter",
    "Reordering_Killer",
    "Syllable_Modifier",
    "Tone_Letter",
    "Tone_Mark",
    "Virama",
    "Visarga",
    "Vowel",
    "Vowel_Dependent",
    "Vowel_Independent",
];
const SIDES: [&str; 16] = [
    "NA",
    "Right",
    "Left",
    "Visual_Order_Left",
    "Left_And_Right",
    "Top",
    "Bottom",
    "Top_And_Bottom",
    "Top_And_Right",
    "Top_And_Left",
    "Top_And_Left_And_Right",
    "Bottom_And_Right",
    "Bottom_And_Left",
    "Top_And_Bottom_And_Right",
    "Top_And_Bottom_And_Left",
    "Overstruck",
];
const CLUSTERS: [&str; 14] = [
    "Other",
    "CR",
    "LF",
    "Control",
    "Extend",
    "ZWJ",
    "Regional_Indicator",
    "Prepend",
    "SpacingMark",
    "L",
    "V",
    "T",
    "LV",
    "LVT",
];
const LINKS: [&str; 4] = ["None", "Consonant", "Extend", "Linker"];
const LAST: u32 = 0x10_ffff;
const PAGE: usize = 128;

fn main() {
    let from = std::env::args().nth(1).expect("the folder with the tables");
    let read = |name: &str| {
        let path = Path::new(&from).join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let number = |text: &str| u32::from_str_radix(text.trim(), 16).unwrap();
    // `0041..005A ; Latin # L& ...`
    let rows = |text: &str| -> Vec<(u32, u32, Vec<String>)> {
        let lines = text
            .lines()
            .map(|line| line.split('#').next().unwrap_or(""));
        let rows = lines.filter(|line| line.contains(';')).map(|line| {
            let mut fields = line.split(';').map(str::trim);
            let place = fields.next().unwrap();
            let (first, last) = place.split_once("..").unwrap_or((place, place));
            (
                number(first),
                number(last),
                fields.map(str::to_owned).collect(),
            )
        });
        rows.collect()
    };
    let place = |of: &[&str], name: &str| {
        let place = of.iter().position(|its| *its == name);
        place.unwrap_or_else(|| panic!("{name} is new")) as u8
    };

    let mut signs = vec![[0_u8; 8]; LAST as usize + 1];
    let mut set =
        |rows: Vec<(u32, u32, Vec<String>)>, at: usize, of: &dyn Fn(&[String]) -> Option<u8>| {
            for (first, last, fields) in rows {
                if let Some(value) = of(&fields) {
                    for sign in &mut signs[first as usize..=last as usize] {
                        sign[at] = value;
                    }
                }
            }
        };
    // Scripts by the four letters everybody knows them by; those without one come first.
    let names = read("PropertyValueAliases.txt");
    let mut scripts: BTreeMap<&str, &str> = BTreeMap::new();
    for line in names.lines().filter(|line| line.starts_with("sc ;")) {
        let fields: Vec<_> = line.split(['#', ';']).map(str::trim).collect();
        scripts.insert(fields[2], fields[1]);
    }
    let of = rows(&read("Scripts.txt"));
    let mut used: Vec<&str> = of.iter().map(|row| scripts[row.2[0].as_str()]).collect();
    used.sort_unstable();
    used.dedup();
    used.retain(|its| !["Zyyy", "Zinh", "Zzzz"].contains(its));
    let used: Vec<&str> = ["Zzzz", "Zyyy", "Zinh"].into_iter().chain(used).collect();
    set(of, 2, &|fields| {
        Some(place(&used, scripts[fields[0].as_str()]))
    });
    set(rows(&read("IndicSyllabicCategory.txt")), 4, &|fields| {
        Some(place(&PARTS, &fields[0]))
    });
    set(rows(&read("IndicPositionalCategory.txt")), 5, &|fields| {
        Some(place(&SIDES, &fields[0]))
    });
    set(rows(&read("GraphemeBreakProperty.txt")), 6, &|fields| {
        Some(place(&CLUSTERS, &fields[0]))
    });
    set(rows(&read("ArabicShaping.txt")), 3, &|fields| {
        let group = ["ALAPH", "DALATH RISH"].contains(&fields[2].as_str());
        Some(place(&JOINS, &fields[if group { 2 } else { 1 }]) + 1)
    });
    // (In the last byte: how it links consonants, pictures, and letters with a picture by themselves.)
    let links = rows(&read("DerivedCoreProperties.txt"));
    let links = links.into_iter().filter(|row| row.2[0] == "InCB").collect();
    set(links, 7, &|fields| Some(place(&LINKS, &fields[1])));
    for (first, last, fields) in rows(&read("emoji-data.txt")) {
        let bit = match fields[0].as_str() {
            "Extended_Pictographic" => 4,
            "Emoji_Presentation" => 8,
            _ => continue,
        };
        for sign in &mut signs[first as usize..=last as usize] {
            sign[7] |= bit;
        }
    }

    let data = read("UnicodeData.txt");
    let mut parts: Vec<[u32; 3]> = Vec::new();
    let mut to_left = vec![[0_u32; 2]; used.len()];
    let mut first = None;
    for line in data.lines() {
        let fields: Vec<&str> = line.split(';').collect();
        let sign = number(fields[0]);
        let from = first.take().unwrap_or(sign);
        if fields[1].ends_with("First>") {
            first = Some(sign);
            continue;
        }
        for sign in from..=sign {
            let its = &mut signs[sign as usize];
            its[0] = place(&KINDS, fields[2]);
            its[1] = fields[3].parse().unwrap();
            if fields[2].starts_with('L') {
                to_left[usize::from(its[2])][usize::from(["R", "AL"].contains(&fields[4]))] += 1;
            }
        }
        if !fields[5].is_empty() && !fields[5].starts_with('<') {
            let mut of = fields[5].split(' ').map(number);
            parts.push([sign, of.next().unwrap(), of.next().unwrap_or(0)]);
        }
    }
    // Pairs that are written as two signs although there is one.
    let mut left_out: Vec<u32> = rows(&read("CompositionExclusions.txt"))
        .iter()
        .map(|row| row.0)
        .collect();
    let alone = read("CompositionExclusions.txt");
    let alone = alone
        .lines()
        .filter_map(|line| line.split('#').next())
        .map(str::trim);
    left_out.extend(alone.filter(|line| !line.is_empty()).map(number));
    let is_mark = |sign: u32| signs[sign as usize][1] != 0;
    let parts = parts.into_iter().map(|[sign, a, b]| {
        let is_out = b == 0 || left_out.contains(&sign) || is_mark(sign) || is_mark(a);
        [sign | u32::from(is_out) << 31, a, b]
    });
    let parts: Vec<_> = parts.collect();
    let mirrored = rows(&read("BidiMirroring.txt"));
    let many_mirrored = mirrored.len();

    let mut all: Vec<[u8; 8]> = signs.clone();
    all.sort_unstable();
    all.dedup();
    let mut pages: Vec<Vec<u8>> = Vec::new();
    let mut index = Vec::new();
    for page in signs.chunks(PAGE) {
        let row = |sign: &[u8; 8]| all.binary_search(sign).unwrap() as u16;
        let page: Vec<u8> = page
            .iter()
            .flat_map(|sign| row(sign).to_le_bytes())
            .collect();
        let at = pages
            .iter()
            .position(|its| *its == page)
            .unwrap_or_else(|| {
                pages.push(page);
                pages.len() - 1
            });
        index.extend((at as u16).to_le_bytes());
    }
    let mut out = Vec::new();
    for many in [
        used.len(),
        all.len(),
        pages.len(),
        parts.len(),
        mirrored.len(),
    ] {
        out.extend((many as u32).to_le_bytes());
    }
    for (name, to_left) in used.iter().zip(&to_left) {
        let mut name = *name.as_bytes().first_chunk::<4>().unwrap();
        // (Read from the right: in small letters. Old Hungarian is written both ways.)
        if to_left[1] > to_left[0] && name != *b"Hung" {
            name.make_ascii_lowercase();
        }
        out.extend(name);
    }
    out.extend(all.iter().flatten());
    out.extend(index);
    out.extend(pages.iter().flatten());
    out.extend(parts.iter().flatten().flat_map(|v| v.to_le_bytes()));
    let mirrored = mirrored.iter().flat_map(|row| [row.0, number(&row.2[0])]);
    out.extend(mirrored.flat_map(u32::to_le_bytes));
    let to = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/signs.bin");
    std::fs::write(to, &out).unwrap();
    println!(
        "{} scripts, {} sorts of signs, {} pages, {} made of others, {} mirrored: {} bytes",
        used.len(),
        all.len(),
        pages.len(),
        parts.len(),
        many_mirrored,
        out.len()
    );
}
