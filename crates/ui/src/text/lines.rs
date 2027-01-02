//! Sets a text: which typeface draws which letters, where each of them goes, and where a line ends.

use std::ops::Range;
use std::sync::Arc;

use veylo_type::signs;

use crate::draw;
use crate::math::{pos2, vec2, Align, GuiRounding, Pos2, Rect, Vec2};
use crate::shape::{Mesh, Stroke};
use crate::text::faces::{is_emoji, Fonts, Height};
use crate::text::laid::{Galley, Glyph, PlacedRow, Row};
use crate::text::letters::Drawn;
use crate::text::{LayoutJob, LayoutSection};

/// A letter on its way into a line.
#[derive(Clone, Debug)]
struct Letter {
    c: char,
    /// From the left of the line, in points; it is at a whole pixel.
    x: f32,
    wide: f32,
    height: Height,
    line: f32,
    section: usize,
    /// It is not part of the one before it.
    is_first: bool,
    /// What is drawn for it.
    pieces: Range<usize>,
}
impl Letter {
    fn end(&self) -> f32 {
        self.x + self.wide
    }
}
/// A glyph of a letter: so many pixels from where that begins.
#[derive(Clone, Copy, Debug)]
struct Piece {
    right: i32,
    up: f32,
    drawn: Drawn,
}
/// All between two line breaks of the text.
#[derive(Default, Debug)]
struct Paragraph {
    /// Where the next letter goes, in pixels.
    x: f32,
    letters: Vec<Letter>,
    pieces: Vec<Piece>,
    /// How high it is without any letters.
    empty: f32,
    section: usize,
}
/// A line of the set text.
#[derive(Debug)]
struct Line {
    x: f32,
    size: Vec2,
    letters: Vec<Letter>,
    pieces: Vec<Piece>,
    ends_with_newline: bool,
    section: usize,
}

pub(super) fn set(fonts: &mut Fonts, job: LayoutJob) -> Galley {
    let ppp = fonts.pixels_per_point;
    let mut paragraphs = vec![Paragraph::default()];
    for (i, section) in job.sections.iter().enumerate() {
        add_section(fonts, &job, i, section, &mut paragraphs);
    }
    let mut lines = Vec::new();
    let mut elided = false;
    let many = paragraphs.len();
    for (i, paragraph) in paragraphs.into_iter().enumerate() {
        if lines.len() >= job.wrap.max_rows {
            elided = true;
            break;
        }
        let before = lines.len();
        elided |= break_lines(paragraph, &job, ppp, &mut lines);
        if let Some(last) = lines[before..].last_mut() {
            last.ends_with_newline = i + 1 < many;
        }
    }
    if elided {
        if let Some(last) = lines.last_mut() {
            say_there_is_more(fonts, &job, last);
        }
    }
    if job.halign != Align::LEFT {
        lines.iter_mut().for_each(|line| align(line, &job, ppp));
    }
    placed(lines, job, elided, ppp)
}

fn add_section(
    fonts: &mut Fonts,
    job: &LayoutJob,
    section: usize,
    its: &LayoutSection,
    all: &mut Vec<Paragraph>,
) {
    let format = &its.format;
    let height = fonts.height(&format.font_id);
    let line = format.line_height.unwrap_or(height.all);
    let ppp = fonts.pixels_per_point;
    let mut to = Writer {
        fonts,
        section,
        its,
        height,
        line,
    };
    let text = job.text.get(its.byte_range.clone()).unwrap_or_default();
    let parts = text.split(|c| c == '\n' && job.break_on_newline);
    for (i, part) in parts.enumerate() {
        if i > 0 {
            all.push(Paragraph {
                section,
                ..Paragraph::default()
            });
        }
        let Some(paragraph) = all.last_mut() else {
            return;
        };
        if paragraph.letters.is_empty() {
            paragraph.empty = line;
        }
        if i == 0 {
            paragraph.x += its.leading_space * ppp;
        }
        to.write(part, paragraph);
    }
}
/// Writes a part of a text in one look.
struct Writer<'a> {
    fonts: &'a mut Fonts,
    section: usize,
    its: &'a LayoutSection,
    height: Height,
    line: f32,
}
impl Writer<'_> {
    fn write(&mut self, text: &str, to: &mut Paragraph) {
        // What one typeface draws is set at once.
        let family = &self.its.format.font_id.family;
        let mut runs: Vec<(Option<u32>, Range<usize>)> = Vec::new();
        for cluster in signs::clusters(text) {
            let its = &text[cluster.clone()];
            let first = its.chars().next().unwrap_or_default();
            let face = is_emoji(its)
                .then(|| self.fonts.coloured(first))
                .flatten()
                .or_else(|| self.fonts.face_of(family, first))
                .or_else(|| self.fonts.first_face(family));
            match runs.last_mut() {
                Some((last, range)) if *last == face => range.end = cluster.end,
                _ => runs.push((face, cluster)),
            }
        }
        for (i, (face, range)) in runs.into_iter().enumerate() {
            if let Some(face) = face {
                self.run(face, &text[range], i == 0, to);
            }
        }
    }
    fn run(&mut self, key: u32, text: &str, is_first: bool, to: &mut Paragraph) {
        let format = &self.its.format;
        let (size, family) = (format.font_id.size, &format.font_id.family);
        let ppp = self.fonts.pixels_per_point;
        let unit = self.fonts.unit(key, size);
        let face = self.fonts.face(key).clone();
        let space = face.glyph(' ').map_or(0., |glyph| face.advance(glyph)) * unit;
        let set = face.set(text, is_first);
        to.letters.reserve(text.len());
        to.pieces.reserve(set.len());
        let mut starts: Vec<usize> = set.iter().map(|glyph| glyph.cluster).collect();
        starts.sort_unstable();
        starts.dedup();
        for glyphs in set.chunk_by(|a, b| a.cluster == b.cluster) {
            let start = glyphs[0].cluster;
            let next = starts.partition_point(|its| *its <= start);
            let end = starts.get(next).copied().unwrap_or(text.len());
            let mut letters = text.get(start..end).unwrap_or_default().chars();
            let Some(c) = letters.next() else {
                continue;
            };
            if !to.letters.is_empty() {
                to.x += format.extra_letter_spacing * ppp;
            }
            let from = to.pieces.len();
            let began = to.x;
            let mut at = None;
            for its in glyphs {
                let (key, glyph, dx, dy, wide) = if let Some(spaces) = spaces(c) {
                    (key, face.glyph(' ').unwrap_or(0), 0., 0., spaces * space)
                } else if its.glyph != 0 {
                    let [dx, dy, wide] = [its.dx, its.dy, its.advance].map(|v| v as f32 * unit);
                    (key, its.glyph, dx, dy, wide)
                } else if at.is_none() && !signs::sign(c).is_mark() {
                    // This one does not have it. If nobody does, a box stands for it.
                    let other = self.fonts.face_of(family, c);
                    let Some(key) = other.or_else(|| self.fonts.first_face(family)) else {
                        continue;
                    };
                    let face = self.fonts.face(key).clone();
                    let glyph = face.glyph(c).unwrap_or(0);
                    if glyph == 0 && other.is_some() {
                        // (One that nobody is to see.)
                        continue;
                    }
                    let wide = face.advance(glyph) * self.fonts.unit(key, size);
                    (key, glyph, 0., 0., wide)
                } else {
                    continue;
                };
                let (pixel, drawn) = self.fonts.drawn(key, glyph, c, size, to.x + dx);
                // (In a script that goes to the left, the first one can be a mark that lies on what comes after it.)
                let begins = if dx == 0. {
                    pixel
                } else {
                    (to.x + 0.125).floor() as i32
                };
                let first = *at.get_or_insert(begins);
                if !drawn.is_nothing() {
                    to.pieces.push(Piece {
                        right: pixel - first,
                        up: dy,
                        drawn,
                    });
                }
                to.x += wide;
            }
            let letter =
                |c: char, x: f32, wide: f32, is_first: bool, pieces: Range<usize>| Letter {
                    c,
                    x,
                    wide,
                    height: self.height,
                    line: self.line,
                    section: self.section,
                    is_first,
                    pieces,
                };
            let at = at.unwrap_or_else(|| began.round() as i32);
            let pieces = from..to.pieces.len();
            to.letters.push(letter(
                c,
                at as f32 / ppp,
                (to.x - began) / ppp,
                true,
                pieces.clone(),
            ));
            let end = to.x.round() / ppp;
            to.letters
                .extend(letters.map(|c| letter(c, end, 0., false, pieces.end..pieces.end)));
        }
    }
}

/// How many spaces wide some signs are, whatever the typeface says of them.
fn spaces(c: char) -> Option<f32> {
    match c {
        '\t' => Some(4.),
        '\u{2009}' | '\u{202f}' => Some(0.5),
        _ => None,
    }
}

/// Signs between which a line can end wherever it wants to.
fn is_eastern(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{2b740}'..='\u{2b81f}' | '\u{3040}'..='\u{30ff}')
}
/// Signs that never begin one.
fn never_begins(c: char) -> bool {
    "!)]｝〕〉》」』】〙〗〟'\"｠»ヽヾーァィゥェォッャュョヮヵヶぁぃぅぇぉっゃゅょゎゕゖㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿ々〻‐゠–〜?!‼⁇⁈⁉・、:;,。.！％），．：；？］”’…"
        .contains(c)
}
/// Whether a line can end after this letter without anybody minding.
fn ends_word(letters: &[Letter], i: usize) -> bool {
    let c = letters[i].c;
    let next = letters.get(i + 1).map(|next| next.c);
    if c.is_whitespace() {
        !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
    } else if is_eastern(c) {
        next.is_none_or(|next| !never_begins(next))
    } else {
        !c.is_ascii_punctuation() && next.is_some_and(is_eastern)
    }
}
/// After which letter a line ends that began with `from` and has no room for `over` any more, and whether it is a
/// good place.
fn end_of_line(
    letters: &[Letter],
    from: usize,
    over: usize,
    anywhere: bool,
) -> Option<(usize, bool)> {
    let last = |is: &dyn Fn(usize) -> bool| (from..over).rev().find(|i| is(*i));
    let whole = || last(&|i| letters.get(i + 1).is_none_or(|next| next.is_first));
    if anywhere {
        return whole().map(|i| (i, true));
    }
    last(&|i| ends_word(letters, i))
        .map(|i| (i, true))
        .or_else(|| last(&|i| letters[i].c == '-').map(|i| (i, false)))
        .or_else(|| last(&|i| letters[i].c.is_ascii_punctuation()).map(|i| (i, false)))
        .or_else(|| whole().map(|i| (i, false)))
}
/// Makes lines of a paragraph, as many as there may be. Whether something is left out.
fn break_lines(its: Paragraph, job: &LayoutJob, ppp: f32, lines: &mut Vec<Line>) -> bool {
    let wide = its.x / ppp;
    let whole = Line {
        x: 0.,
        size: vec2(wide, 0.),
        letters: Vec::new(),
        pieces: Vec::new(),
        ends_with_newline: false,
        section: its.section,
    };
    if its.letters.is_empty() {
        lines.push(Line {
            size: vec2(0., its.empty),
            ..whole
        });
        return false;
    }
    if wide <= job.wide() {
        lines.push(Line {
            letters: its.letters,
            pieces: its.pieces,
            ..whole
        });
        return false;
    }
    let letters = &its.letters;
    // The letters from here to there, and what is left of the line where they begin.
    let part = |range: Range<usize>, left: f32| {
        let its_letters = letters[range].iter().cloned();
        let mut line = Line {
            letters: Vec::with_capacity(its_letters.len()),
            ..Line {
                size: Vec2::ZERO,
                pieces: Vec::new(),
                letters: Vec::new(),
                ..whole
            }
        };
        for mut letter in its_letters {
            let from = line.pieces.len();
            line.pieces
                .extend_from_slice(&its.pieces[letter.pieces.clone()]);
            letter.pieces = from..line.pieces.len();
            letter.x -= left;
            line.size.x = letter.end();
            line.section = letter.section;
            line.letters.push(letter);
        }
        line
    };
    let mut from = 0;
    let mut left = 0.;
    // Something stands before the first letter.
    let mut before = letters[0].x;
    for (i, letter) in letters.iter().enumerate() {
        if lines.len() >= job.wrap.max_rows {
            return true;
        }
        if letter.end() - left <= job.wide() {
            continue;
        }
        let end = end_of_line(letters, from, i, job.wrap.break_anywhere);
        if before > 0. && !end.is_some_and(|(_, is_good)| is_good) {
            // Its first word goes to the next line as a whole.
            lines.push(part(0..0, 0.));
            left += before;
            before = 0.;
        } else if let Some((end, _)) = end {
            lines.push(part(from..end + 1, left));
            from = end + 1;
            left = letters[from].x;
            before = 0.;
        }
    }
    if from == letters.len() {
        return false;
    }
    if lines.len() >= job.wrap.max_rows {
        return true;
    }
    let first = letters[from].x;
    lines.push(Line {
        x: first - left,
        ..part(from..letters.len(), first)
    });
    false
}
/// The last line ends with `…`, in place of as many letters as it takes.
fn say_there_is_more(fonts: &mut Fonts, job: &LayoutJob, line: &mut Line) {
    let Some(c) = job.wrap.overflow_character else {
        return;
    };
    let ppp = fonts.pixels_per_point;
    let mut section = line
        .letters
        .last()
        .map_or(line.section, |last| last.section);
    loop {
        let format = &job.sections[section].format;
        let (family, size) = (&format.font_id.family, format.font_id.size);
        let height = fonts.height(&format.font_id);
        let Some(key) = fonts
            .face_of(family, c)
            .or_else(|| fonts.first_face(family))
        else {
            return;
        };
        let face = fonts.face(key).clone();
        let glyph = face.glyph(c).unwrap_or(0);
        let wide = face.advance(glyph) * fonts.unit(key, size) / ppp;
        let x = line
            .letters
            .last()
            .map_or(0., |last| last.end() + format.extra_letter_spacing);
        if x + wide <= job.wide() || line.letters.is_empty() {
            let (pixel, drawn) = fonts.drawn(key, glyph, c, size, x * ppp);
            let from = line.pieces.len();
            line.pieces.push(Piece {
                right: 0,
                up: 0.,
                drawn,
            });
            line.letters.push(Letter {
                c,
                x: pixel as f32 / ppp,
                wide,
                height,
                line: format.line_height.unwrap_or(height.all),
                section,
                is_first: true,
                pieces: from..from + 1,
            });
            line.size.x = pixel as f32 / ppp + wide;
            return;
        }
        // (Marks go with their letter.)
        while let Some(last) = line.letters.pop() {
            line.pieces.truncate(last.pieces.start);
            section = last.section;
            if last.is_first {
                break;
            }
        }
    }
}
/// Puts a line in the middle or to the right of where the text is. Spaces around it do not count.
fn align(line: &mut Line, job: &LayoutJob, ppp: f32) {
    let is_space = |letter: &Letter| letter.c.is_whitespace();
    let Some(first) = line
        .letters
        .iter()
        .position(|letter| !is_space(letter))
        .or(Some(0))
    else {
        return;
    };
    let last = match job.keep_trailing_whitespace {
        true => None,
        false => line.letters.iter().rposition(|letter| !is_space(letter)),
    };
    let last = last.unwrap_or(line.letters.len().saturating_sub(1));
    let (Some(from), Some(to)) = (line.letters.get(first), line.letters.get(last)) else {
        return;
    };
    let (left, wide) = (from.x, to.end() - from.x);
    line.x = (-wide * job.halign.to_factor()).round_to_pixels(ppp);
    for letter in &mut line.letters {
        letter.x = (letter.x - left).round_to_pixels(ppp);
    }
    line.size.x = wide;
}

/// The lines go below each other, and what is drawn of them is made.
fn placed(lines: Vec<Line>, job: LayoutJob, elided: bool, ppp: f32) -> Galley {
    let mut all = Galley {
        rows: Vec::with_capacity(lines.len()),
        elided,
        rect: Rect::ZERO,
        mesh_bounds: Rect::NOTHING,
        job: job.into(),
    };
    let mut y = 0_f32;
    let mut least = all.job.first_row_min_height;
    for line in lines {
        let highest = line.letters.iter().map(|letter| letter.line);
        let high = highest
            .fold(least.max(line.size.y), f32::max)
            .round_to_pixels(ppp);
        least = 0.;
        let row = row(&line, &all.job, high, ppp);
        let pos = pos2(line.x, y);
        all.rect |= Rect::from_min_size(pos, vec2(line.size.x, high));
        all.mesh_bounds |= row.mesh_bounds.translate(pos.to_vec2());
        all.rows.push(PlacedRow {
            pos,
            row: Arc::new(row),
            ends_with_newline: line.ends_with_newline,
        });
        y = (y + high).round_to_pixels(ppp);
    }
    // (Unless a word was wider than there was room, the text is no wider than it was told to be.)
    let most = all.job.wrap.max_width;
    let is_far_over = all.rect.width() > most + 1.;
    all.rect = all.rect.round_ui();
    if !is_far_over {
        all.rect.max.x = all.rect.max.x.min(all.rect.min.x + most).floor_ui();
    }
    all
}
fn row(line: &Line, job: &LayoutJob, high: f32, ppp: f32) -> Row {
    let mut mesh = Mesh::default();
    let mut coloured: Vec<Range<usize>> = Vec::new();
    let mut glyphs = Vec::with_capacity(line.letters.len());
    mesh.vertices.reserve(4 * line.pieces.len());
    mesh.indices.reserve(6 * line.pieces.len());
    for letter in &line.letters {
        let format = &job.sections[letter.section].format;
        let Height { up, all } = letter.height;
        let free = format.valign.to_factor() * (high - letter.line) + 0.5 * (letter.line - all);
        let pos = pos2(letter.x, (up + free).round_to_pixels(ppp));
        glyphs.push(Glyph {
            chr: letter.c,
            pos,
            advance_width: letter.wide,
            first: mesh.vertices.len(),
        });
        for piece in &line.pieces[letter.pieces.clone()] {
            let Drawn { from, size, .. } = piece.drawn;
            let (offset, its) = piece.drawn.place(ppp);
            let by = vec2(piece.right as f32 / ppp, -piece.up / ppp);
            let rect = Rect::from_min_size((pos + offset + by).round_to_pixels(ppp), its);
            let uv = Rect::from_min_size(
                pos2(from[0].into(), from[1].into()),
                vec2(size[0].into(), size[1].into()),
            );
            let lean = vec2(
                if format.italics {
                    0.25 * rect.height()
                } else {
                    0.
                },
                0.,
            );
            let corners = [
                rect.left_top() + lean,
                rect.right_top() + lean,
                rect.left_bottom(),
                rect.right_bottom(),
            ];
            let first = mesh.vertices.len();
            mesh.add_box(corners, uv, format.color);
            if piece.drawn.is_coloured {
                coloured.push(first..mesh.vertices.len());
            }
        }
    }
    let letters = 0..mesh.vertices.len();
    underline(line, &glyphs, job, ppp, &mut mesh);
    Row {
        mesh_bounds: mesh.calc_bounds(),
        size: vec2(line.size.x, high).round_ui(),
        glyphs,
        mesh,
        letters,
        coloured,
    }
}
fn underline(line: &Line, glyphs: &[Glyph], job: &LayoutJob, ppp: f32, mesh: &mut Mesh) {
    if job
        .sections
        .iter()
        .all(|section| section.format.underline.is_empty())
    {
        return;
    }
    let mut lines: Vec<(Stroke, Pos2, f32)> = Vec::new();
    let mut goes_on = false;
    for (letter, glyph) in line.letters.iter().zip(glyphs) {
        let stroke = job.sections[letter.section].format.underline;
        let y = glyph.pos.y - letter.height.up + letter.height.all;
        let y = draw::sharp(y, stroke.width, ppp);
        match lines.last_mut() {
            Some((same, from, to)) if goes_on && *same == stroke && from.y == y => {
                *to = letter.end()
            }
            _ if !stroke.is_empty() => lines.push((stroke, pos2(letter.x, y), letter.end())),
            _ => {}
        }
        goes_on = !stroke.is_empty();
    }
    for (stroke, from, to) in lines {
        draw::flat_line(mesh, [from, pos2(to, from.y)], 1. / ppp, stroke);
    }
}
