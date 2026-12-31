//! What is asked of a typeface that may be damaged, by the test beside this and by `fuzz/`.

use std::sync::Arc;

use veylo_type::{fit, ink, Face};

/// A text of each way of setting: its own rules for joining, for order, for marks, for both directions.
const TEXTS: [&str; 14] = [
    "Affine Wafer fi To e\u{301}\u{323} 1/2",
    "السَّلامُ عليكم",
    "שָׁלוֹם",
    "क्षत्रिय र्कि",
    "শ্রীমান্‌",
    "ကြွယ်မြို့",
    "ស្ត្រីខ្មែរ",
    "ภาษาไทยน้ำ",
    "བོད་སྐད་",
    "한국어 \u{1112}\u{1161}\u{11ab}",
    "漢字かな",
    "ꦧꦱꦗꦮ",
    "👩‍👩‍👧🇮🇹👍🏽",
    "Ελλάδα Привет",
];

/// Everything Veylo does with a typeface; how many pictures of glyphs came of it.
pub fn look(bytes: Vec<u8>, index: u32) -> usize {
    let Some(face) = Face::read(Arc::new(bytes), index) else {
        return 0;
    };
    let scale = 32. / face.units();
    let _ = (face.measures(), face.name(1), face.letters().len());
    let mut glyphs = Vec::new();
    for text in TEXTS {
        glyphs.extend(face.set(text, true).iter().map(|its| its.glyph));
    }
    glyphs.sort_unstable();
    glyphs.dedup();
    let mut seen = 0;
    for glyph in glyphs {
        let _ = face.advance(glyph);
        if let Some(mut outline) = face.outline(glyph) {
            let fitted = fit::fit(&outline, face.units(), scale);
            outline.change(|x, y| (x * scale, y * scale));
            let drawn = [ink::fill(&outline), ink::fill(&fitted)];
            seen += drawn.iter().flatten().count();
        }
        let png = |_: &[u8]| Some((2, 2, vec![[9, 9, 9, 200]; 4]));
        seen += usize::from(face.paint(glyph, 32., png).is_some());
    }
    seen
}
