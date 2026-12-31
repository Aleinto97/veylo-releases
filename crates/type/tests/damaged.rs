//! A typeface that is damaged, or was made to do harm: Veylo may show its letters wrong, or not at all, but it goes
//! on, and at once.
//!
//! `VEYLO_TYPEFACES=FOLDER VEYLO_ROUNDS=0..1000` tries those of a folder, each with these damages.

use std::time::{Duration, Instant};

mod look;
use look::look;

/// Numbers that look like chance, and are the same every time.
struct Chance(u64);
impl Chance {
    fn below(&mut self, most: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % most.max(1)
    }
}
/// The tables that a file says it has.
fn tables(file: &[u8]) -> Vec<(usize, usize)> {
    let number = |at: usize| {
        let four = file.get(at..at + 4).and_then(|four| four.try_into().ok());
        u32::from_be_bytes(four.unwrap_or_default()) as usize
    };
    let first = if file.starts_with(b"ttcf") {
        number(12)
    } else {
        0
    };
    let many = number(first + 4) >> 16;
    let each = (0..many).map(|i| first + 12 + 16 * i);
    each.map(|at| (number(at + 8), number(at + 12)))
        .filter(|(from, long)| *long > 0 && from + long <= file.len())
        .collect()
}
fn damage(file: &[u8], tables: &[(usize, usize)], chance: &mut Chance) -> Vec<u8> {
    let mut bytes = file.to_vec();
    match chance.below(12) {
        0 => bytes.truncate(chance.below(file.len())),
        1 => {
            for _ in 0..4 {
                let at = chance.below(400.min(file.len()));
                bytes[at] = chance.below(256) as u8;
            }
        }
        _ => {
            // In the first part of a table there are its numbers of things, and where they are.
            let (from, long) = tables[chance.below(tables.len())];
            let part = if chance.below(3) == 0 {
                long
            } else {
                long.min(300)
            };
            for _ in 0..1 + chance.below(12) {
                let at = from + chance.below(part);
                bytes[at] = match chance.below(4) {
                    0 => 0,
                    1 => 255,
                    2 => bytes[at] ^ (1 << chance.below(8)),
                    _ => chance.below(256) as u8,
                };
            }
        }
    }
    bytes
}

#[test]
fn a_damaged_typeface_does_no_harm() {
    let mut files = vec![
        include_bytes!("../../ui/fonts/Ubuntu-Light.ttf").to_vec(),
        include_bytes!("../../ui/fonts/NotoEmoji-Regular.ttf").to_vec(),
    ];
    let mut names = vec!["Ubuntu-Light".to_owned(), "NotoEmoji-Regular".to_owned()];
    let mut rounds = 0..60;
    if let Some(folder) = std::env::var_os("VEYLO_TYPEFACES") {
        (files, names) = (Vec::new(), Vec::new());
        for file in std::fs::read_dir(folder).unwrap().flatten() {
            names.push(file.file_name().to_string_lossy().into_owned());
            files.push(std::fs::read(file.path()).unwrap());
        }
        let told = std::env::var("VEYLO_ROUNDS").unwrap_or_default();
        let number = |text: &str| text.parse::<u64>().ok();
        let ends = told
            .split_once("..")
            .and_then(|(a, b)| Some(number(a)?..number(b)?));
        rounds = ends.unwrap_or(0..1000);
    }
    for (file, name) in files.iter().zip(&names) {
        let its = tables(file);
        let whole = Instant::now();
        assert!(look(file.clone(), 0) > 0, "{name} itself");
        let whole = whole.elapsed();
        for round in rounds.clone() {
            let mut chance = Chance((round + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let bytes = damage(file, &its, &mut chance);
            let began = Instant::now();
            let looked = std::panic::catch_unwind(|| look(bytes, 0));
            assert!(looked.is_ok(), "{name}, round {round}");
            let took = began.elapsed();
            let most = whole * 20 + Duration::from_secs(5);
            assert!(
                took < most,
                "{name}, round {round}: {took:?}, whole {whole:?}"
            );
        }
    }
}
