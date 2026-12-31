//! Letters as the typeface has them: `é` as one glyph where there is one, or as a letter and its mark, the marks in
//! one order whatever order they were written in.

use crate::set::row::{is, Piece, Row};
use crate::signs;
use crate::Face;

/// What a script does to its own letters.
pub type Parts = fn(char) -> Option<(char, Option<char>)>;
pub type Whole = fn(char, char) -> Option<char>;
/// How letters are taken apart and put together.
#[derive(Clone, Copy)]
pub struct Ways {
    pub parts: Parts,
    pub whole: Whole,
    /// Letters stay as they are written where the typeface has them.
    pub is_quick: bool,
    /// Marks in an order of the script's own.
    pub reorder: Option<fn(&mut Row, usize, usize)>,
}

const FIRST: u32 = 0x1100;
const VOWEL: u32 = 0x1161;
const LAST: u32 = 0x11a7;
const SYLLABLE: u32 = 0xac00;
/// Any letter taken apart; Korean's syllables are counted.
pub fn parts(c: char) -> Option<(char, Option<char>)> {
    let Some(i) = (c as u32).checked_sub(SYLLABLE).filter(|i| *i < 11172) else {
        return signs::parts(c);
    };
    let (a, b) = match i % 28 {
        0 => (FIRST + i / 588, VOWEL + i % 588 / 28),
        last => (SYLLABLE + i - last, LAST + last),
    };
    Some((char::from_u32(a)?, char::from_u32(b)))
}
pub fn whole(a: char, b: char) -> Option<char> {
    let (first, vowel) = (
        (a as u32).wrapping_sub(FIRST),
        (b as u32).wrapping_sub(VOWEL),
    );
    let (syllable, last) = (
        (a as u32).wrapping_sub(SYLLABLE),
        (b as u32).wrapping_sub(LAST),
    );
    if first < 19 && vowel < 21 {
        return char::from_u32(SYLLABLE + (first * 21 + vowel) * 28);
    }
    if syllable < 11172 && syllable.is_multiple_of(28) && (1..28).contains(&last) {
        return char::from_u32(a as u32 + last);
    }
    signs::whole(a, b)
}

/// Spaces that a typeface may lack: how wide each is, in parts of the size, or as something else.
pub mod space {
    pub const NONE: u8 = 0;
    /// Up to 16: so many parts of the size.
    pub const FOUR_EIGHTEENTHS: u8 = 17;
    pub const AS_IT_IS: u8 = 18;
    pub const DIGIT: u8 = 19;
    pub const POINT: u8 = 20;
    pub const NARROW: u8 = 21;
}
fn space(c: char) -> u8 {
    match c {
        ' ' | '\u{a0}' => space::AS_IT_IS,
        '\u{2000}' | '\u{2002}' => 2,
        '\u{2001}' | '\u{2003}' | '\u{3000}' => 1,
        '\u{2004}' => 3,
        '\u{2005}' => 4,
        '\u{2006}' => 6,
        '\u{2007}' => space::DIGIT,
        '\u{2008}' => space::POINT,
        '\u{2009}' => 5,
        '\u{200a}' => 16,
        '\u{202f}' => space::NARROW,
        '\u{205f}' => space::FOUR_EIGHTEENTHS,
        _ => space::NONE,
    }
}

/// Gives every letter its glyph, and leaves the marks in order.
pub fn compose(row: &mut Row, face: &Face, ways: &Ways) {
    let letters = std::mem::take(&mut row.pieces);
    let mut out = Apart {
        face,
        ways,
        done: Vec::with_capacity(letters.len()),
    };
    let mut at = 0;
    let mut has_marks = false;
    while at < letters.len() {
        let marks = letters[at + 1..]
            .iter()
            .take_while(|piece| piece.has(is::MARK));
        let end = at + 1 + marks.count();
        let is_quick = ways.is_quick && end == at + 1;
        has_marks |= end > at + 1;
        while at < end {
            // A sign after it that chooses how it looks.
            let next = letters
                .get(at + 1)
                .filter(|next| at + 1 < end && next.has(is::CHOOSER));
            if let Some(next) = next {
                match face.glyph_chosen(letters[at].c, next.c) {
                    Some(own) => {
                        let glyph = own.or_else(|| face.glyph(letters[at].c)).unwrap_or(0);
                        out.done.push(Piece {
                            glyph,
                            ..letters[at]
                        });
                    }
                    // (Rules may know what to do with it.)
                    None => {
                        out.add_as_is(letters[at]);
                        out.add_as_is(*next);
                    }
                }
                at += 2;
                while at < end && letters[at].has(is::CHOOSER) {
                    out.add_as_is(letters[at]);
                    at += 1;
                }
                continue;
            }
            out.add(letters[at], is_quick);
            at += 1;
        }
    }
    row.pieces = out.done;
    if !has_marks {
        return;
    }
    in_order(row, ways);
    together(row, face, ways);
}
struct Apart<'a> {
    face: &'a Face,
    ways: &'a Ways,
    done: Vec<Piece>,
}
impl Apart<'_> {
    fn add_as_is(&mut self, piece: Piece) {
        let glyph = self.face.glyph(piece.c).unwrap_or(0);
        self.done.push(Piece { glyph, ..piece });
    }
    fn add(&mut self, piece: Piece, is_quick: bool) {
        let glyph = self.face.glyph(piece.c);
        if let Some(glyph) = glyph.filter(|_| is_quick) {
            self.done.push(Piece { glyph, ..piece });
            return;
        }
        if self.apart(piece, piece.c, is_quick, 0) {
            return;
        }
        let mut piece = piece;
        piece.glyph = glyph.unwrap_or(0);
        if glyph.is_none() {
            let kind = space(piece.c);
            if kind != space::NONE {
                if let Some(glyph) = self.face.glyph(' ') {
                    (piece.glyph, piece.space) = (glyph, kind);
                }
            } else if piece.c == '\u{2011}' {
                // A hyphen that is not broken after looks like any other.
                piece.glyph = self.face.glyph('\u{2010}').unwrap_or(0);
            }
        }
        self.done.push(piece);
    }
    /// The parts of a letter, where the typeface has them.
    fn apart(&mut self, piece: Piece, c: char, is_quick: bool, deep: u32) -> bool {
        let Some((a, b)) = (self.ways.parts)(c).filter(|_| deep < 8) else {
            return false;
        };
        let second = match b {
            Some(b) => match self.face.glyph(b) {
                Some(glyph) => Some((b, glyph)),
                None => return false,
            },
            None => None,
        };
        let first = self.face.glyph(a);
        let add = |out: &mut Self, c: char, glyph: u16| {
            let mut part = piece;
            part.become_sign(c);
            part.glyph = glyph;
            out.done.push(part);
        };
        match first {
            Some(glyph) if is_quick => add(self, a, glyph),
            _ if self.apart(piece, a, is_quick, deep + 1) => {}
            Some(glyph) => add(self, a, glyph),
            None => return false,
        }
        if let Some((b, glyph)) = second {
            add(self, b, glyph);
        }
        true
    }
}
/// Marks on one letter in the order of their classes.
fn in_order(row: &mut Row, ways: &Ways) {
    let mut at = 0;
    while at < row.len() {
        if row.pieces[at].class == 0 {
            at += 1;
            continue;
        }
        let marks = row.pieces[at..].iter().take_while(|piece| piece.class != 0);
        let end = at + marks.count();
        // (More than these are no letter.)
        if end - at <= 32 {
            for i in at + 1..end {
                let class = row.pieces[i].class;
                let before = row.pieces[at..i].iter().rev();
                let to = i - before.take_while(|piece| piece.class > class).count();
                if to < i {
                    row.merge(to, i + 1);
                    row.pieces[to..=i].rotate_right(1);
                }
            }
            if let Some(reorder) = ways.reorder {
                reorder(row, at, end);
            }
        }
        at = end;
    }
    // What keeps two marks apart has nothing to do where they would not have met.
    for i in 1..row.len().saturating_sub(1) {
        if row.pieces[i].c == '\u{34f}' {
            let (before, after) = (row.pieces[i - 1].class, row.pieces[i + 1].class);
            if after == 0 || before <= after {
                row.pieces[i].is &= !is::HIDDEN;
            }
        }
    }
}
/// Letters and marks for which there is one glyph.
fn together(row: &mut Row, face: &Face, ways: &Ways) {
    let mut starter = 0;
    let mut at = 1;
    while at < row.len() {
        let (before, piece) = (row.pieces[at - 1], row.pieces[at]);
        let is_free = starter == at - 1 || before.class < piece.class;
        let whole = (piece.has(is::MARK) && is_free)
            .then(|| (ways.whole)(row.pieces[starter].c, piece.c))
            .flatten();
        if let Some((c, glyph)) = whole.and_then(|c| Some((c, face.glyph(c)?))) {
            row.merge(starter, at + 1);
            row.pieces.remove(at);
            let its = &mut row.pieces[starter];
            its.become_sign(c);
            its.glyph = glyph;
            continue;
        }
        if piece.class == 0 {
            starter = at;
        }
        at += 1;
    }
}
/// Spaces that are only as wide as they should be.
pub fn widen(row: &mut Row, face: &Face) {
    let units = face.units() as i32;
    for piece in &mut row.pieces {
        let first = |of: &str| {
            of.chars()
                .find_map(|c| Some(face.advance(face.glyph(c)?) as i32))
        };
        piece.advance = match piece.space {
            space::NONE | space::AS_IT_IS => continue,
            space::FOUR_EIGHTEENTHS => units * 4 / 18,
            space::DIGIT => first("0123456789").unwrap_or(piece.advance),
            space::POINT => first(".,").unwrap_or(piece.advance),
            space::NARROW => piece.advance / 2,
            part => (units + i32::from(part) / 2) / i32::from(part),
        };
    }
}
