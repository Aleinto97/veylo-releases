//! How long it takes to set text that is new: `words <typeface.ttf> [times]` sets the same words again and again, each
//! time with another number before them, as large as a page has them.

use std::time::Instant;

use egui::text::Fonts;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId};

const WORDS: &str = "Skips intros and recaps the first time they play; a button lets you undo. \
    L'audio preferito, così com'è: \"Perché no?\" 1080p, 24 fps, 5.1 channels. \
    Office affairs fjord waffle fluffy efficient AVATAR Tokyo.";

fn main() {
    let mut words = std::env::args().skip(1);
    let file = words.next().expect("which typeface?");
    let times: usize = words.next().map_or(2000, |n| n.parse().expect("a number"));
    let mut all = FontDefinitions::default();
    let file = std::fs::read(file).expect("the typeface is there");
    all.font_data
        .insert("Its".into(), FontData::from_owned(file).into());
    let family = all.families.get_mut(&FontFamily::Proportional);
    family.expect("it is there").insert(0, "Its".into());
    let mut fonts = Fonts::new(4096, all);
    let mut letters = 0;
    let begin = Instant::now();
    for i in 0..times {
        let text = format!("{i} {WORDS}");
        letters += text.chars().count();
        let galley = fonts.layout(text, FontId::proportional(15.), Color32::WHITE, 480.);
        assert!(galley.rows.len() > 2);
    }
    let each = begin.elapsed().as_nanos() as f64 / letters as f64;
    println!("{letters} letters, {each:.0} ns each");
}
