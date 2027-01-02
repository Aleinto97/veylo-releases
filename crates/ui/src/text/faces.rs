//! The typefaces: which of them draws a letter, and what they say of the height of a line. What is set once is kept
//! as long as it is asked for in every frame.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use veylo_type::system::{Place, System};
use veylo_type::Face;

use crate::color::Color32;
use crate::math::GuiRounding;
use crate::picture::{CoverImage, ImageDelta, TextureId};
use crate::quick::{Map, Quick};
use crate::text::ahead::Ahead;
use crate::text::letters::{Disc, Drawn, Letters};
use crate::text::{lines, FontDefinitions, FontFamily, FontId, Galley, LayoutJob};

/// Reads a PNG: how wide and how high it is, and its pixels, not premultiplied. (Some emoji are written so.)
pub type ReadPng = veylo_type::colour::ReadPng;
/// The typefaces of the system: they draw what the app's own have no letter for.
#[derive(Clone)]
pub struct Others {
    pub system: Arc<System>,
    pub read_png: ReadPng,
}

/// An open typeface, and how large it is drawn.
struct Open {
    face: Arc<Face>,
    scale: f32,
    /// It came along with this crate.
    is_ours: bool,
}
#[derive(Default)]
struct Family {
    faces: Vec<u32>,
    /// Which one draws a letter. None: nobody.
    of: Map<char, Option<u32>>,
}
/// How high a line is, in points.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Height {
    pub up: f32,
    pub all: f32,
}
struct Kept {
    last: u64,
    pixels_per_point: f32,
    galley: Arc<Galley>,
}

pub struct Fonts {
    pub(crate) pixels_per_point: f32,
    definitions: FontDefinitions,
    others: Option<Others>,
    open: Vec<Open>,
    by_name: BTreeMap<String, u32>,
    by_place: Map<Place, u32>,
    /// Which typeface of the system has an emoji in colours. None: nobody.
    colours: Map<char, Option<u32>>,
    families: Map<FontFamily, Family>,
    letters: Letters,
    ahead: Ahead,
    kept: Map<u64, Kept>,
    frame: u64,
}
/// What the closures of [`crate::Context::fonts`] are given.
pub type FontsView = Fonts;

/// Signs that nobody sees.
fn is_unseen(c: char) -> bool {
    matches!(c, '\r' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206f}' | '\u{feff}')
}
/// Signs that the typefaces that come along draw, and that are not to be seen: one that no text should have, and
/// places where they put a sign of their maker.
fn is_ignored(c: char) -> bool {
    matches!(
        c,
        '\u{534d}' | '\u{5350}' | '\u{e0ff}' | '\u{effd}' | '\u{f0ff}' | '\u{f200}'
    )
}
/// Whether these letters, of which one sign is made, are to be seen as an emoji, in colours: some always are, others
/// where a mark after them says so, and none where another one says that it is a letter.
pub(super) fn is_emoji(letters: &str) -> bool {
    /// Those that are without a mark, from one to another (Unicode's `Emoji_Presentation`).
    #[rustfmt::skip]
    const ALWAYS: &[(u32, u32)] = &[
        (0x231a, 0x231b), (0x23e9, 0x23ec), (0x23f0, 0x23f0), (0x23f3, 0x23f3), (0x25fd, 0x25fe), (0x2614, 0x2615),
        (0x2648, 0x2653), (0x267f, 0x267f), (0x2693, 0x2693), (0x26a1, 0x26a1), (0x26aa, 0x26ab), (0x26bd, 0x26be),
        (0x26c4, 0x26c5), (0x26ce, 0x26ce), (0x26d4, 0x26d4), (0x26ea, 0x26ea), (0x26f2, 0x26f3), (0x26f5, 0x26f5),
        (0x26fa, 0x26fa), (0x26fd, 0x26fd), (0x2705, 0x2705), (0x270a, 0x270b), (0x2728, 0x2728), (0x274c, 0x274c),
        (0x274e, 0x274e), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27b0, 0x27b0), (0x27bf, 0x27bf),
        (0x2b1b, 0x2b1c), (0x2b50, 0x2b50), (0x2b55, 0x2b55), (0x1f004, 0x1f004), (0x1f0cf, 0x1f0cf),
        (0x1f18e, 0x1f18e), (0x1f191, 0x1f19a), (0x1f1e6, 0x1f1ff), (0x1f201, 0x1f201), (0x1f21a, 0x1f21a),
        (0x1f22f, 0x1f22f), (0x1f232, 0x1f236), (0x1f238, 0x1f23a), (0x1f250, 0x1f251), (0x1f300, 0x1f320),
        (0x1f32d, 0x1f335), (0x1f337, 0x1f37c), (0x1f37e, 0x1f393), (0x1f3a0, 0x1f3ca), (0x1f3cf, 0x1f3d3),
        (0x1f3e0, 0x1f3f0), (0x1f3f4, 0x1f3f4), (0x1f3f8, 0x1f43e), (0x1f440, 0x1f440), (0x1f442, 0x1f4fc),
        (0x1f4ff, 0x1f53d), (0x1f54b, 0x1f54e), (0x1f550, 0x1f567), (0x1f57a, 0x1f57a), (0x1f595, 0x1f596),
        (0x1f5a4, 0x1f5a4), (0x1f5fb, 0x1f64f), (0x1f680, 0x1f6c5), (0x1f6cc, 0x1f6cc), (0x1f6d0, 0x1f6d2),
        (0x1f6d5, 0x1f6d8), (0x1f6dc, 0x1f6df), (0x1f6eb, 0x1f6ec), (0x1f6f4, 0x1f6fc), (0x1f7e0, 0x1f7eb),
        (0x1f7f0, 0x1f7f0), (0x1f90c, 0x1f93a), (0x1f93c, 0x1f945), (0x1f947, 0x1f9ff), (0x1fa70, 0x1faff),
    ];
    let mut letters = letters.chars();
    let Some(first) = letters.next().filter(|first| *first >= '\u{203c}') else {
        return false;
    };
    match letters.next() {
        Some('\u{fe0f}') => true,
        Some('\u{fe0e}') => false,
        _ => {
            let at = ALWAYS.partition_point(|(_, last)| *last < first as u32);
            ALWAYS
                .get(at)
                .is_some_and(|(from, _)| *from <= first as u32)
        }
    }
}
impl Fonts {
    /// `side`: the largest picture that the graphics take.
    pub fn new(side: usize, definitions: FontDefinitions) -> Self {
        Self {
            pixels_per_point: 1.,
            definitions,
            others: None,
            open: Vec::new(),
            by_name: BTreeMap::new(),
            by_place: Map::default(),
            colours: Map::default(),
            families: Map::default(),
            letters: Letters::new(side),
            ahead: Ahead::default(),
            kept: Map::default(),
            frame: 0,
        }
    }
    #[must_use]
    pub fn with_others(mut self, others: Option<Others>) -> Self {
        self.others = others;
        self
    }
    /// A frame begins: what the last one did not ask for goes.
    pub(crate) fn begin(&mut self, side: usize, pixels_per_point: f32) {
        if self.letters.full() > 0.8 {
            self.letters = Letters::new(side);
            self.kept.clear();
        }
        self.pixels_per_point = pixels_per_point;
        let last = self.frame;
        self.kept.retain(|_, its| its.last == last);
        self.frame += 1;
    }
    pub(crate) fn take_changes(&mut self) -> [(TextureId, Option<ImageDelta>); 2] {
        self.letters.take_changes()
    }
    pub(crate) fn discs(&self) -> &[Disc] {
        self.letters.discs()
    }
    /// The picture of all letters but those that have colours of their own.
    pub fn image(&self) -> CoverImage {
        self.letters.image()
    }
    pub fn font_image_resolution(&self) -> [usize; 2] {
        self.letters.sizes()[0]
    }
    /// How large the pictures of the letters are: of all, and of those that have colours of their own.
    pub(crate) fn sizes(&self) -> [[usize; 2]; 2] {
        self.letters.sizes()
    }
    /// How much of the largest picture of letters there can be is taken.
    pub fn font_atlas_fill_ratio(&self) -> f32 {
        self.letters.full()
    }

    fn family(&mut self, name: &FontFamily) -> &mut Family {
        // (Asked for with every letter of a new text.)
        if !self.families.contains_key(name) {
            let mut family = Family::default();
            let names = self
                .definitions
                .families
                .get(name)
                .cloned()
                .unwrap_or_default();
            for name in names {
                family.faces.extend(self.open_by_name(&name));
            }
            self.families.insert(name.clone(), family);
        }
        self.families.get_mut(name).expect("it was put there")
    }
    fn open_by_name(&mut self, name: &str) -> Option<u32> {
        if let Some(key) = self.by_name.get(name) {
            return Some(*key);
        }
        let data = self.definitions.font_data.get(name)?;
        let Some(face) = Face::read(data.file.clone(), 0) else {
            veylo_base::log::error!("{name} is no typeface");
            return None;
        };
        let key = self.open.len() as u32;
        self.open.push(Open {
            face: Arc::new(face),
            scale: data.scale,
            is_ours: [
                "Hack",
                "Ubuntu-Light",
                "NotoEmoji-Regular",
                "emoji-icon-font",
            ]
            .contains(&name),
        });
        self.by_name.insert(name.to_owned(), key);
        Some(key)
    }
    /// Which typeface draws a letter: the first of the family that has it, or one of the system's.
    pub(super) fn face_of(&mut self, name: &FontFamily, c: char) -> Option<u32> {
        if let Some(known) = self.families.get(name).and_then(|its| its.of.get(&c)) {
            return *known;
        }
        let c_or_space = if matches!(c, '\t' | '\u{2009}' | '\u{202f}') {
            ' '
        } else {
            c
        };
        let faces = self.family(name).faces.clone();
        let has = |key: &u32| {
            let its = &self.open[*key as usize];
            !(its.is_ours && is_ignored(c))
                && (is_unseen(c) || its.face.glyph(c_or_space).is_some())
        };
        let found = faces.into_iter().find(has).or_else(|| {
            let is_even = *name == FontFamily::Monospace;
            let (place, face) = self.others.as_ref()?.system.with(c_or_space, is_even)?;
            let key = self.open_of_system(place, face);
            let family = self.families.get_mut(name)?;
            if !family.faces.contains(&key) {
                family.faces.push(key);
            }
            Some(key)
        });
        self.family(name).of.insert(c, found);
        found
    }
    /// The typeface of the system that has a letter in colours. (The app's own have one for most of them, too: without.)
    pub(super) fn coloured(&mut self, c: char) -> Option<u32> {
        if let Some(known) = self.colours.get(&c) {
            return *known;
        }
        let others = self.others.as_ref();
        let found = others.and_then(|others| others.system.with(c, false));
        let found =
            found.filter(|(_, face)| face.glyph(c).is_some_and(|its| face.is_coloured(its)));
        let found = found.map(|(place, face)| self.open_of_system(place, face));
        self.colours.insert(c, found);
        found
    }
    fn open_of_system(&mut self, place: Place, face: Arc<Face>) -> u32 {
        *self.by_place.entry(place).or_insert_with(|| {
            self.open.push(Open {
                face,
                scale: 1.,
                is_ours: false,
            });
            self.open.len() as u32 - 1
        })
    }
    /// The one that draws the box for a letter that nobody has.
    pub(super) fn first_face(&mut self, name: &FontFamily) -> Option<u32> {
        self.family(name).faces.first().copied()
    }
    pub(super) fn face(&self, key: u32) -> &Arc<Face> {
        &self.open[key as usize].face
    }
    /// How many pixels a unit of a typeface is, in a text of this size.
    pub(super) fn unit(&self, key: u32, size: f32) -> f32 {
        let its = &self.open[key as usize];
        size * its.scale * self.pixels_per_point / its.face.units()
    }
    /// How high a line of this size is: as its first typeface says.
    pub(super) fn height(&mut self, font: &FontId) -> Height {
        let Some(key) = self.first_face(&font.family) else {
            let up = (0.8 * font.size).round_ui();
            return Height {
                up,
                all: (1.2 * font.size).round_ui().max(up),
            };
        };
        let its = &self.open[key as usize];
        let scale = font.size * its.scale / its.face.units();
        let measures = its.face.measures();
        let [up, down, gap] =
            [measures.up, measures.down, measures.gap].map(|v| (v * scale).round_ui());
        Height {
            up,
            all: up - down + gap,
        }
    }
    /// Draws a glyph if it is not there yet: at which pixel it is, and where in the picture of the letters.
    pub(super) fn drawn(
        &mut self,
        key: u32,
        glyph: u16,
        letter: char,
        size: f32,
        at: f32,
    ) -> (i32, Drawn) {
        let its = &self.open[key as usize];
        let size = size * its.scale * self.pixels_per_point;
        let read = self.others.as_ref().map(|others| others.read_png);
        self.letters
            .glyph((key, &its.face), glyph, letter, size, at, read, &self.ahead)
    }
    /// Which letters of the app's own typefaces were drawn until now, for [`Self::letters_ahead`] of the next start.
    pub fn letters_drawn(&self) -> String {
        let name = |key: u32| {
            let its = self.by_name.iter().find(|(_, known)| **known == key);
            its.map(|(name, _)| name.clone())
        };
        self.ahead.written(self.letters.order(), name)
    }
    /// How many that are.
    pub fn letters_many(&self) -> usize {
        self.letters.order().len()
    }
    /// What draws the letters of the last time, before anybody asks for them: on a thread of its own.
    pub fn letters_ahead(&mut self, said: &str) -> Box<dyn FnOnce() + Send> {
        let mut ahead = std::mem::take(&mut self.ahead);
        let job = ahead.begin(said, |name| {
            let key = self.open_by_name(name)?;
            Some((key, Arc::clone(&self.open[key as usize].face)))
        });
        self.ahead = ahead;
        job
    }

    pub fn row_height(&mut self, font: &FontId) -> f32 {
        self.height(font).all
    }
    /// Whether anybody draws this letter.
    pub fn has_glyph(&mut self, font: &FontId, c: char) -> bool {
        self.face_of(&font.family, c).is_some()
    }
    pub fn has_glyphs(&mut self, font: &FontId, text: &str) -> bool {
        text.chars().all(|c| self.has_glyph(font, c))
    }
    /// Sets a text, or finds how it was set in the last frame.
    pub fn layout_job(&mut self, mut job: LayoutJob) -> Arc<Galley> {
        if job.wrap.max_width.is_finite() {
            job.wrap.max_width = job.wrap.max_width.round();
        }
        let key = key(&job);
        if let Some(its) = self.kept.get_mut(&key) {
            if *its.galley.job == job && its.pixels_per_point == self.pixels_per_point {
                its.last = self.frame;
                return its.galley.clone();
            }
        }
        let kept = Kept {
            last: self.frame,
            pixels_per_point: self.pixels_per_point,
            galley: Arc::new(lines::set(self, job)),
        };
        let galley = kept.galley.clone();
        self.kept.insert(key, kept);
        galley
    }
    pub fn layout(&mut self, text: String, font: FontId, color: Color32, wide: f32) -> Arc<Galley> {
        self.layout_job(LayoutJob::simple(text, font, color, wide))
    }
    pub fn layout_no_wrap(&mut self, text: String, font: FontId, color: Color32) -> Arc<Galley> {
        self.layout(text, font, color, f32::INFINITY)
    }
}
/// A number for a text and how it is to be set. (Two that have the same are compared.)
fn key(job: &LayoutJob) -> u64 {
    let mut key = Quick::default();
    job.text.hash(&mut key);
    job.wrap.max_width.to_bits().hash(&mut key);
    job.wrap.max_rows.hash(&mut key);
    for section in &job.sections {
        let format = &section.format;
        section.byte_range.hash(&mut key);
        format.font_id.family.hash(&mut key);
        format.font_id.size.to_bits().hash(&mut key);
        format.color.hash(&mut key);
        format.extra_letter_spacing.to_bits().hash(&mut key);
        section.leading_space.to_bits().hash(&mut key);
    }
    key.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_emoji_is_told_from_a_letter() {
        let always = ["👋", "🎬", "🍿", "⭐", "🇮🇹", "👩‍🚀", "🫠", "⌚"];
        assert!(always.into_iter().all(is_emoji));
        assert!(is_emoji("⚙\u{fe0f}") && is_emoji("❤\u{fe0f}"));
        let never = [
            "a",
            "1",
            "1\u{fe0f}\u{20e3}",
            "è",
            "★",
            "⚙",
            "❤",
            "…",
            "中",
            "⭐\u{fe0e}",
            "",
        ];
        assert!(!never.into_iter().any(is_emoji));
    }
}
