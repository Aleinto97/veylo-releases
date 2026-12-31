//! A part of a text that somebody has chosen, by the pointer or by keys; and where words begin and end.

use crate::input::{Key, Modifiers};
use crate::math::Pos2;
use crate::painter::Painter;
use crate::style::Visuals;
use crate::text::{CCursor, Galley};

/// From where it was begun to where the cursor is; or the cursor alone.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Chosen {
    /// Where the cursor is.
    pub at: CCursor,
    pub from: CCursor,
    /// How far to the right it was when it began to go up or down.
    x: Option<f32>,
}
/// How much a press takes at once: by how many clicks in a row it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Step {
    Letter,
    Word,
    Paragraph,
}
impl Step {
    pub fn of(clicks: u32) -> Self {
        match clicks {
            0 | 1 => Self::Letter,
            2 => Self::Word,
            _ => Self::Paragraph,
        }
    }
}
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
/// Where the next word ends. (A cursor also stops before each sign between two words.)
fn next_stop(text: &[char], from: usize) -> usize {
    let is_stop = |i: &usize| {
        let (before, c) = (text[i - 1], text[*i]);
        let is_within = matches!(c, '\'' | '’')
            && is_word(before)
            && text.get(i + 1).is_some_and(|c| is_word(*c));
        !is_word(c) && !(c.is_whitespace() && before.is_whitespace()) && !is_within
    };
    (from + 1..text.len()).find(is_stop).unwrap_or(text.len())
}
pub(crate) fn word_after(text: &str, from: usize) -> usize {
    let text: Vec<char> = text.chars().collect();
    next_stop(&text, from)
}
pub(crate) fn word_before(text: &str, from: usize) -> usize {
    let mut text: Vec<char> = text.chars().collect();
    text.reverse();
    let many = text.len();
    many - next_stop(&text, many - from.min(many))
}
/// The word at a place, or the paragraph.
fn around(text: &str, at: usize, step: Step) -> [usize; 2] {
    let text: Vec<char> = text.chars().collect();
    let run = |is_in: &dyn Fn(char) -> bool| {
        let end = (at..text.len())
            .find(|i| !is_in(text[*i]))
            .unwrap_or(text.len());
        let start = (0..at.min(text.len()))
            .rev()
            .find(|i| !is_in(text[*i]))
            .map_or(0, |i| i + 1);
        [start, end]
    };
    match step {
        Step::Letter => [at, at],
        Step::Paragraph => run(&|c| c != '\n'),
        Step::Word => {
            // (Beside a word is on it.)
            let near = [
                text.get(at),
                at.checked_sub(1).and_then(|before| text.get(before)),
            ];
            match near.into_iter().flatten().any(|c| is_word(*c)) {
                true => run(&|c| is_word(c) || matches!(c, '\'' | '’')),
                false => [at, (at + 1).min(text.len())],
            }
        }
    }
}
impl Chosen {
    pub fn one(at: CCursor) -> Self {
        Self {
            at,
            from: at,
            x: None,
        }
    }
    pub(crate) fn two(from: usize, to: usize) -> Self {
        Self {
            from: CCursor::new(from),
            at: CCursor::new(to),
            x: None,
        }
    }
    pub(crate) fn step(text: &str, at: CCursor, step: Step) -> Self {
        match step {
            Step::Letter => Self::one(at),
            _ => {
                let [from, to] = around(text, at.index, step);
                Self::two(from, to)
            }
        }
    }
    /// What was chosen first stays chosen, and the rest up to a place, as whole words or paragraphs.
    pub(crate) fn up_to(self, text: &str, to: CCursor, step: Step) -> Self {
        let [first, last] = self.sorted();
        let there = Self::step(text, to, step);
        let [start, end] = there.sorted();
        if step == Step::Letter && self.is_empty() {
            Self { at: to, ..self }
        } else if to.index < first.index {
            Self::two(last.index, start.index)
        } else if to.index > last.index {
            Self::two(first.index, end.index)
        } else {
            self
        }
    }
    pub fn is_empty(&self) -> bool {
        self.at == self.from
    }
    pub(crate) fn sorted(&self) -> [CCursor; 2] {
        if self.at.index < self.from.index {
            [self.at, self.from]
        } else {
            [self.from, self.at]
        }
    }
    pub(crate) fn text<'a>(&self, of: &'a str) -> &'a str {
        let [from, to] = self.sorted().map(|cursor| byte(of, cursor.index));
        &of[from..to]
    }
    /// Both are places that this text has.
    pub(crate) fn within(mut self, galley: &Galley) -> Self {
        let end = galley.end().index;
        for cursor in [&mut self.at, &mut self.from] {
            cursor.index = cursor.index.min(end);
        }
        self
    }
    /// A key that moves the cursor, or chooses. Whether it was one.
    pub(crate) fn key(&mut self, galley: &Galley, key: Key, held: Modifiers) -> bool {
        let text = galley.text();
        if held.command && key == Key::A {
            *self = Self::two(0, galley.end().index);
            return true;
        }
        let as_on_mac = cfg!(target_os = "macos") && held.ctrl && !held.shift;
        let key = match key {
            Key::A if as_on_mac => Key::Home,
            Key::E if as_on_mac => Key::End,
            Key::P if as_on_mac => Key::ArrowUp,
            Key::N if as_on_mac => Key::ArrowDown,
            Key::B if as_on_mac => Key::ArrowLeft,
            Key::F if as_on_mac => Key::ArrowRight,
            Key::ArrowLeft | Key::ArrowRight if held.is_none() && !self.is_empty() => {
                // To where what was chosen begins or ends.
                let [first, last] = self.sorted();
                *self = Self::one(if key == Key::ArrowLeft { first } else { last });
                return true;
            }
            key => key,
        };
        let held = if as_on_mac { Modifiers::NONE } else { held };
        let by_word = held.alt || held.ctrl;
        let at = self.at;
        let start = CCursor::default();
        let word = |index: usize| CCursor {
            index,
            prefer_next_row: true,
        };
        let (at, x) = match key {
            Key::ArrowLeft if by_word => (word(word_before(text, at.index)), None),
            Key::ArrowRight if by_word => (word(word_after(text, at.index)), None),
            Key::ArrowLeft if held.mac_cmd => (galley.begin_of_row(at), None),
            Key::ArrowRight if held.mac_cmd => (galley.end_of_row(at), None),
            Key::ArrowLeft => (galley.left_of(at), None),
            Key::ArrowRight => (galley.right_of(at), None),
            Key::ArrowUp if held.command => (start, None),
            Key::ArrowDown if held.command => (galley.end(), None),
            Key::ArrowUp => galley.beside(at, -1, self.x),
            Key::ArrowDown => galley.beside(at, 1, self.x),
            Key::Home if held.ctrl => (start, None),
            Key::End if held.ctrl => (galley.end(), None),
            Key::Home => (galley.begin_of_row(at), None),
            Key::End => (galley.end_of_row(at), None),
            _ => return false,
        };
        self.at = at;
        self.x = x;
        if !held.shift {
            self.from = at;
        }
        true
    }
    /// Draws what lies behind it, and gives its letters their colour.
    pub(crate) fn paint(&self, galley: &mut Galley, painter: &Painter, at: Pos2, looks: &Visuals) {
        let [from, to] = self.sorted();
        if !self.is_empty() {
            for rect in galley.between(from, to) {
                painter.rect_filled(rect.translate(at.to_vec2()), 0., looks.selection.bg_fill);
            }
            galley.color_between(from, to, looks.selection.stroke.color);
        }
    }
}
/// Which byte of a text a letter begins at.
pub(crate) fn byte(text: &str, letter: usize) -> usize {
    text.char_indices()
        .nth(letter)
        .map_or(text.len(), |(byte, _)| byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_goes_from_word_to_word() {
        let text = "don't stop,  città!";
        let mut stops = vec![0];
        while stops[stops.len() - 1] < text.chars().count() {
            stops.push(word_after(text, stops[stops.len() - 1]));
        }
        assert_eq!(stops, [0, 5, 10, 11, 18, 19]);
        assert_eq!(word_before(text, 19), 18.min(word_before(text, 19)));
        assert_eq!(word_before(text, 18), 13);
        assert_eq!(word_before(text, 5), 0);
    }
    #[test]
    fn clicks_take_a_word_or_a_paragraph() {
        let text = "one two\nthree";
        let taken = |at: usize, step| {
            Chosen::step(text, CCursor::new(at), step)
                .text(text)
                .to_owned()
        };
        assert_eq!(taken(4, Step::Word), "two");
        assert_eq!(taken(7, Step::Word), "two");
        assert_eq!(taken(5, Step::Paragraph), "one two");
        assert_eq!(taken(9, Step::Paragraph), "three");
        let word = Chosen::step(text, CCursor::new(5), Step::Word);
        assert_eq!(
            word.up_to(text, CCursor::new(1), Step::Word).text(text),
            "one two"
        );
        assert_eq!(
            word.up_to(text, CCursor::new(10), Step::Word).text(text),
            "two\nthree"
        );
    }
}
