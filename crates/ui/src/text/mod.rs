//! Text: which typefaces there are, what is asked of a text, and how it lies when it is set.

mod ahead;
mod faces;
mod laid;
mod letters;
mod lines;

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

pub use faces::{Fonts, FontsView, Others};
pub use laid::{CCursor, Galley, Glyph, PlacedRow, Row};
pub(crate) use letters::Disc;

use crate::color::Color32;
use crate::math::Align;
use crate::shape::Stroke;

/// Which typefaces: the first one of a family that has a letter draws it.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum FontFamily {
    #[default]
    Proportional,
    /// All letters as wide as each other.
    Monospace,
    Name(Arc<str>),
}
/// Which family, and how large.
#[derive(Clone, PartialEq, Debug)]
pub struct FontId {
    pub size: f32,
    pub family: FontFamily,
}
impl Default for FontId {
    fn default() -> Self {
        Self::proportional(14.)
    }
}
impl FontId {
    pub const fn new(size: f32, family: FontFamily) -> Self {
        Self { size, family }
    }
    pub const fn proportional(size: f32) -> Self {
        Self::new(size, FontFamily::Proportional)
    }
    pub const fn monospace(size: f32) -> Self {
        Self::new(size, FontFamily::Monospace)
    }
}

/// The file of a typeface.
#[derive(Clone)]
pub struct FontData {
    pub(crate) file: veylo_type::file::Data,
    /// How large it is drawn: some draw their letters larger than others.
    pub(crate) scale: f32,
}
impl FontData {
    pub fn from_static(file: &'static [u8]) -> Self {
        Self {
            file: Arc::new(file),
            scale: 1.,
        }
    }
    pub fn from_owned(file: Vec<u8>) -> Self {
        Self {
            file: Arc::new(file),
            scale: 1.,
        }
    }
    fn scaled(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }
}
impl std::fmt::Debug for FontData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FontData({} bytes)", (*self.file).as_ref().len())
    }
}
/// All typefaces there are by name, and which ones a family has.
#[derive(Clone, Debug)]
pub struct FontDefinitions {
    pub font_data: BTreeMap<String, Arc<FontData>>,
    pub families: BTreeMap<FontFamily, Vec<String>>,
}
impl FontDefinitions {
    pub fn empty() -> Self {
        let families = [FontFamily::Proportional, FontFamily::Monospace];
        Self {
            font_data: BTreeMap::new(),
            families: families.map(|family| (family, Vec::new())).into(),
        }
    }
}
/// The typefaces that come along: Latin, Greek and Cyrillic, one of even width, and signs.
impl Default for FontDefinitions {
    fn default() -> Self {
        let mut all = Self::empty();
        let its = [
            (
                "Hack",
                include_bytes!("../../fonts/Hack-Regular.ttf").as_slice(),
                1.,
            ),
            (
                "Ubuntu-Light",
                include_bytes!("../../fonts/Ubuntu-Light.ttf"),
                1.,
            ),
            (
                "NotoEmoji-Regular",
                include_bytes!("../../fonts/NotoEmoji-Regular.ttf"),
                0.81,
            ),
            (
                "emoji-icon-font",
                include_bytes!("../../fonts/emoji-icon-font.ttf"),
                0.9,
            ),
        ];
        for (name, file, scale) in its {
            let data = FontData::from_static(file).scaled(scale);
            all.font_data.insert(name.into(), Arc::new(data));
            for (family, names) in &mut all.families {
                if name != "Hack" || *family == FontFamily::Monospace {
                    names.push(name.into());
                }
            }
        }
        all
    }
}

/// How a part of a text looks.
#[derive(Clone, PartialEq, Debug)]
pub struct TextFormat {
    pub font_id: FontId,
    /// Between two letters, in points.
    pub extra_letter_spacing: f32,
    /// None: as high as the typeface says.
    pub line_height: Option<f32>,
    pub color: Color32,
    pub italics: bool,
    pub underline: Stroke,
    /// Where it stands in a line with something larger.
    pub valign: Align,
}
impl Default for TextFormat {
    fn default() -> Self {
        Self {
            font_id: FontId::default(),
            extra_letter_spacing: 0.,
            line_height: None,
            color: Color32::GRAY,
            italics: false,
            underline: Stroke::NONE,
            valign: Align::BOTTOM,
        }
    }
}
impl TextFormat {
    pub fn simple(font_id: FontId, color: Color32) -> Self {
        Self {
            font_id,
            color,
            ..Self::default()
        }
    }
}
/// Which part of a text looks how.
#[derive(Clone, PartialEq, Debug)]
pub struct LayoutSection {
    /// Free before it, in points.
    pub leading_space: f32,
    /// Which bytes of the text.
    pub byte_range: Range<usize>,
    pub format: TextFormat,
}
/// What becomes of a text that is wider than its place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextWrapMode {
    Extend,
    Wrap,
    Truncate,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TextWrapping {
    pub max_width: f32,
    /// What does not go into so many lines is left out.
    pub max_rows: usize,
    /// Also within a word.
    pub break_anywhere: bool,
    /// It stands for what is left out.
    pub overflow_character: Option<char>,
}
impl Default for TextWrapping {
    fn default() -> Self {
        Self {
            max_width: f32::INFINITY,
            max_rows: usize::MAX,
            break_anywhere: false,
            overflow_character: Some('…'),
        }
    }
}
impl TextWrapping {
    pub fn from_wrap_mode_and_width(mode: TextWrapMode, max_width: f32) -> Self {
        let all = Self::default();
        match mode {
            TextWrapMode::Extend => all,
            TextWrapMode::Wrap => Self { max_width, ..all },
            TextWrapMode::Truncate => Self {
                max_width,
                max_rows: 1,
                break_anywhere: true,
                ..all
            },
        }
    }
}
/// A text that is to be set.
#[derive(Clone, PartialEq, Debug)]
pub struct LayoutJob {
    pub text: String,
    /// They follow each other without a gap, from the beginning to the end.
    pub sections: Vec<LayoutSection>,
    pub wrap: TextWrapping,
    pub first_row_min_height: f32,
    /// A `\n` begins a new line.
    pub break_on_newline: bool,
    pub halign: Align,
    /// Spaces at the end of a line count as wide as they are.
    pub keep_trailing_whitespace: bool,
}
impl Default for LayoutJob {
    fn default() -> Self {
        Self {
            text: String::new(),
            sections: Vec::new(),
            wrap: TextWrapping::default(),
            first_row_min_height: 0.,
            break_on_newline: true,
            halign: Align::LEFT,
            keep_trailing_whitespace: false,
        }
    }
}
impl LayoutJob {
    /// All of a text in one look.
    pub fn single_section(text: String, format: TextFormat) -> Self {
        let section = LayoutSection {
            leading_space: 0.,
            byte_range: 0..text.len(),
            format,
        };
        Self {
            sections: vec![section],
            text,
            ..Self::default()
        }
    }
    pub fn simple(text: String, font_id: FontId, color: Color32, wrap_width: f32) -> Self {
        let mut job = Self::single_section(text, TextFormat::simple(font_id, color));
        job.wrap.max_width = wrap_width;
        job
    }
    pub fn simple_singleline(text: String, font_id: FontId, color: Color32) -> Self {
        let mut job = Self::single_section(text, TextFormat::simple(font_id, color));
        job.break_on_newline = false;
        job
    }
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }
    /// More of it at the end.
    pub fn append(&mut self, text: &str, leading_space: f32, format: TextFormat) {
        let start = self.text.len();
        self.text += text;
        let byte_range = start..self.text.len();
        match self.sections.last_mut() {
            Some(last) if leading_space == 0. && last.format == format => {
                last.byte_range.end = byte_range.end
            }
            _ => self.sections.push(LayoutSection {
                leading_space,
                byte_range,
                format,
            }),
        }
    }
    /// (Widths go to whole parts of a point, so half a point too much is none.)
    pub(crate) fn wide(&self) -> f32 {
        self.wrap.max_width + 0.5
    }
}
