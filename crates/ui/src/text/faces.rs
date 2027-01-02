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
            let key = *self.by_place.entry(place).or_insert_with(|| {
                self.open.push(Open {
                    face,
                    scale: 1.,
                    is_ours: false,
                });
                self.open.len() as u32 - 1
            });
            let family = self.families.get_mut(name)?;
            if !family.faces.contains(&key) {
                family.faces.push(key);
            }
            Some(key)
        });
        self.family(name).of.insert(c, found);
        found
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
