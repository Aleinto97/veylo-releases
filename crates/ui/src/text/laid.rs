//! A set text: its lines, where each letter is, and how one goes from letter to letter.

use std::ops::Range;
use std::sync::Arc;

use crate::color::Color32;
use crate::math::{pos2, vec2, Pos2, Rangef, Rect, Vec2};
use crate::shape::Mesh;
use crate::text::LayoutJob;

#[derive(Clone, PartialEq, Debug)]
pub struct Glyph {
    pub chr: char,
    /// From the left of the line; and where the letters stand on, from its top.
    pub pos: Pos2,
    pub advance_width: f32,
    /// Its first corner in what is drawn.
    pub(crate) first: usize,
}
/// A line.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    /// One for each letter of the text.
    pub glyphs: Vec<Glyph>,
    pub size: Vec2,
    /// What is drawn of it, from its corner. Where in the picture of the letters is said in points of that.
    pub mesh: Mesh,
    pub(crate) mesh_bounds: Rect,
    /// Which corners are of letters, and which of those have colours of their own.
    pub(crate) letters: Range<usize>,
    pub(crate) coloured: Vec<Range<usize>>,
}
impl Row {
    pub fn height(&self) -> f32 {
        self.size.y
    }
    /// Before which letter a place this far from the left is.
    fn column(&self, x: f32) -> usize {
        let is_right_of = |glyph: &Glyph| x < glyph.pos.x + 0.5 * glyph.advance_width;
        self.glyphs
            .iter()
            .position(is_right_of)
            .unwrap_or(self.glyphs.len())
    }
    fn x_of(&self, column: usize) -> f32 {
        self.glyphs
            .get(column)
            .map_or(self.size.x, |glyph| glyph.pos.x)
    }
}
#[derive(Clone, PartialEq, Debug)]
pub struct PlacedRow {
    pub pos: Pos2,
    pub row: Arc<Row>,
    /// The text has a line break here.
    pub ends_with_newline: bool,
}
impl std::ops::Deref for PlacedRow {
    type Target = Row;
    fn deref(&self) -> &Row {
        &self.row
    }
}
impl PlacedRow {
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.pos, self.size)
    }
    fn letters_and_break(&self) -> usize {
        self.glyphs.len() + usize::from(self.ends_with_newline)
    }
}
/// Between two letters of a text: so many are before it.
#[derive(Clone, Copy, Default, Debug)]
pub struct CCursor {
    pub index: usize,
    /// Where a line ends within a word, it is at the beginning of the next one and not at the end of this.
    pub prefer_next_row: bool,
}
impl CCursor {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            prefer_next_row: false,
        }
    }
}
impl PartialEq for CCursor {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}
impl Eq for CCursor {}

#[derive(Clone, PartialEq, Debug)]
pub struct Galley {
    pub job: Arc<LayoutJob>,
    pub rows: Vec<PlacedRow>,
    /// Something was left out.
    pub elided: bool,
    /// All lines; from zero, or around it for a text set to the middle.
    pub rect: Rect,
    /// All that is drawn.
    pub mesh_bounds: Rect,
}
impl Galley {
    pub fn text(&self) -> &str {
        &self.job.text
    }
    pub fn is_empty(&self) -> bool {
        self.job.is_empty()
    }
    pub fn size(&self) -> Vec2 {
        self.rect.size()
    }
    /// Letters with colours of their own are in it: emoji, for one.
    pub(crate) fn has_colours(&self) -> bool {
        self.rows.iter().any(|row| !row.coloured.is_empty())
    }
    pub(crate) fn scale(&mut self, by: f32) {
        self.rect = self.rect * by;
        self.mesh_bounds = self.mesh_bounds * by;
        for row in &mut self.rows {
            row.pos *= by;
            let row = Arc::make_mut(&mut row.row);
            row.size *= by;
            row.mesh_bounds = row.mesh_bounds * by;
            row.mesh.vertices.iter_mut().for_each(|v| v.pos *= by);
        }
    }

    /// Behind the last letter.
    pub fn end(&self) -> CCursor {
        CCursor {
            index: self.rows.iter().map(PlacedRow::letters_and_break).sum(),
            prefer_next_row: true,
        }
    }
    /// In which line it is, and before which letter there.
    fn place(&self, cursor: CCursor) -> (usize, usize) {
        let mut first = 0;
        for (i, row) in self.rows.iter().enumerate() {
            let many = row.glyphs.len();
            if let Some(column) = cursor
                .index
                .checked_sub(first)
                .filter(|column| *column <= many)
            {
                let is_next = cursor.prefer_next_row && !row.ends_with_newline && column == many;
                if !is_next || i + 1 == self.rows.len() {
                    return (i, column);
                }
            }
            first += row.letters_and_break();
        }
        let last = self.rows.len().saturating_sub(1);
        (last, self.rows.last().map_or(0, |row| row.glyphs.len()))
    }
    fn cursor(&self, row: usize, column: usize) -> CCursor {
        let Some(its) = self.rows.get(row) else {
            return self.end();
        };
        let before: usize = self.rows[..row]
            .iter()
            .map(PlacedRow::letters_and_break)
            .sum();
        CCursor {
            index: before + column.min(its.glyphs.len()),
            prefer_next_row: column < its.glyphs.len(),
        }
    }
    /// The line, without any width, that stands where somebody writes.
    pub fn pos_from_cursor(&self, cursor: CCursor) -> Rect {
        let (row, column) = self.place(cursor);
        let Some(row) = self.rows.get(row) else {
            return Rect::ZERO;
        };
        let x = row.pos.x + row.x_of(column);
        Rect::from_x_y_ranges(Rangef::point(x), row.rect().y_range())
    }
    /// The nearest place between two letters.
    pub fn cursor_from_pos(&self, at: Vec2) -> CCursor {
        /// So far above and below it is the beginning and the end.
        const FAR: f32 = 5.;
        let (Some(first), Some(last)) = (self.rows.first(), self.rows.last()) else {
            return CCursor::default();
        };
        if at.y < first.rect().top() - FAR {
            return CCursor::default();
        }
        if at.y > last.rect().bottom() + FAR {
            return self.end();
        }
        let far = |row: &PlacedRow| {
            let Rangef { min, max } = row.rect().y_range();
            (min - at.y).max(at.y - max).max(0.)
        };
        let rows = self.rows.iter().enumerate();
        let nearest = rows.min_by(|(_, a), (_, b)| far(a).total_cmp(&far(b)));
        nearest.map_or_else(CCursor::default, |(i, row)| {
            self.cursor(i, row.column(at.x - row.pos.x))
        })
    }
    pub(crate) fn left_of(&self, cursor: CCursor) -> CCursor {
        CCursor {
            index: cursor.index.saturating_sub(1),
            prefer_next_row: true,
        }
    }
    pub(crate) fn right_of(&self, cursor: CCursor) -> CCursor {
        CCursor {
            index: (cursor.index + 1).min(self.end().index),
            prefer_next_row: true,
        }
    }
    /// So many lines further down (or up), as near as can be to `x`: where it was when somebody began to go so.
    pub(crate) fn beside(
        &self,
        cursor: CCursor,
        lines: isize,
        x: Option<f32>,
    ) -> (CCursor, Option<f32>) {
        let (row, _) = self.place(cursor);
        let x = x.unwrap_or_else(|| self.pos_from_cursor(cursor).left());
        match row.checked_add_signed(lines) {
            None => (CCursor::default(), None),
            Some(row) => match self.rows.get(row) {
                None => (self.end(), None),
                Some(its) => (self.cursor(row, its.column(x - its.pos.x)), Some(x)),
            },
        }
    }
    pub(crate) fn begin_of_row(&self, cursor: CCursor) -> CCursor {
        self.cursor(self.place(cursor).0, 0)
    }
    pub(crate) fn end_of_row(&self, cursor: CCursor) -> CCursor {
        self.cursor(self.place(cursor).0, usize::MAX)
    }
    /// Another colour for all letters between two places.
    pub(crate) fn color_between(&mut self, from: CCursor, to: CCursor, color: Color32) {
        let ((first, left), (last, right)) = (self.place(from), self.place(to));
        for (i, row) in self.rows.iter_mut().enumerate().take(last + 1).skip(first) {
            let row = Arc::make_mut(&mut row.row);
            let corner = |column: usize| {
                row.glyphs
                    .get(column)
                    .map_or(row.letters.end, |glyph| glyph.first)
            };
            let start = if i == first {
                corner(left)
            } else {
                row.letters.start
            };
            let end = if i == last {
                corner(right)
            } else {
                row.letters.end
            };
            row.mesh.vertices[start..end.max(start)]
                .iter_mut()
                .for_each(|its| its.color = color);
        }
    }
    /// What lies between two places, line by line.
    pub(crate) fn between(&self, from: CCursor, to: CCursor) -> Vec<Rect> {
        let ((first, left), (last, right)) = (self.place(from), self.place(to));
        let rows = self.rows.iter().enumerate().take(last + 1).skip(first);
        rows.map(|(i, row)| {
            let x = |column: usize| row.pos.x + row.x_of(column);
            let left = if i == first { x(left) } else { row.pos.x };
            let right = match i == last {
                true => x(right),
                // (The line break is chosen too: that is seen by a little more.)
                false => {
                    row.rect().right()
                        + if row.ends_with_newline {
                            row.height() / 2.
                        } else {
                            0.
                        }
                }
            };
            let high = vec2(0., row.height());
            Rect::from_min_max(pos2(left, row.pos.y), pos2(right, row.pos.y) + high)
        })
        .collect()
    }
}
