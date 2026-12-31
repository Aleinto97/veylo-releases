//! Letters that join (Arabic, Syriac), and Hebrew's points.

use crate::set::compose;
use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::Row;
use crate::set::scripts::{JOINERS, NOTHING};
use crate::signs::{join, sign};
use crate::Face;

/// The shapes a letter has: alone, at the end of what is joined, in it, at its beginning. Syriac's alaph has more.
const SHAPES: [&[u8; 4]; 7] = [
    b"isol", b"fina", b"fin2", b"fin3", b"medi", b"med2", b"init",
];
const ALONE: u8 = 0;
const END: u8 = 1;
const END_2: u8 = 2;
const END_3: u8 = 3;
const MIDDLE: u8 = 4;
const MIDDLE_2: u8 = 5;
const START: u8 = 6;
const NONE: u8 = 7;

pub fn wish(wishes: &mut Wishes, is_arabic: bool, has_rclt: bool) {
    wishes.enable(b"ccmp", JOINERS);
    wishes.enable(b"locl", JOINERS);
    wishes.pause(NOTHING);
    for name in SHAPES {
        let is_syriac = matches!(name, b"fin2" | b"fin3" | b"med2");
        let or_else = if is_arabic && !is_syriac {
            ask::ELSE
        } else {
            0
        };
        wishes.add(name, JOINERS | or_else, 1);
        wishes.pause(NOTHING);
    }
    wishes.pause(NOTHING);
    wishes.enable(b"rlig", JOINERS | ask::ELSE);
    if is_arabic {
        wishes.pause(Pause::Step(0));
    }
    wishes.enable(b"calt", JOINERS);
    // (Arabic's own typefaces count on what stands around being seen to first.)
    if !has_rclt {
        wishes.pause(NOTHING);
        wishes.enable(b"rclt", JOINERS);
    }
    for name in [b"liga", b"clig", b"mset"] {
        wishes.enable(name, JOINERS);
    }
}
/// Which shape each letter has, in `Piece::part`.
pub fn shapes(row: &mut Row) {
    /// What stood before.
    #[derive(Clone, Copy, PartialEq)]
    enum Before {
        Nothing,
        /// It joins nothing after it.
        Closed,
        /// It waits for one to join.
        Open,
        OpenJoined,
        Alaph,
        AlaphAlone,
        Dalath,
    }
    let mut before = (Before::Nothing, None::<usize>);
    for i in 0..row.len() {
        let its = sign(row.pieces[i].c);
        row.pieces[i].part = NONE;
        let how = match its.join {
            0 if its.is_mark_on() || its.is_told() => join::THROUGH,
            0 => join::NOT,
            how => how,
        };
        let (state, last) = before;
        let mut say = |shape: u8| {
            if let Some(last) = last {
                row.pieces[last].part = shape;
            }
        };
        let (shape, next) = match how {
            join::THROUGH => continue,
            join::NOT => (NONE, Before::Nothing),
            join::LEFT => (ALONE, Before::Open),
            how => {
                let is_joined = matches!(state, Before::Open | Before::OpenJoined);
                match state {
                    Before::Open => say(START),
                    Before::OpenJoined => say(MIDDLE),
                    Before::Alaph => say(MIDDLE_2),
                    Before::AlaphAlone => say(ALONE),
                    _ => {}
                }
                let is_alaph = how == join::ALAPH;
                let shape = match state {
                    _ if is_joined => END,
                    Before::Nothing => ALONE,
                    Before::Dalath if is_alaph => END_3,
                    _ if is_alaph => END_2,
                    _ => ALONE,
                };
                let next = match how {
                    join::RIGHT => Before::Closed,
                    join::DALATH => Before::Dalath,
                    join::ALAPH if is_joined => Before::Alaph,
                    join::ALAPH if state == Before::Nothing => Before::Closed,
                    join::ALAPH => Before::AlaphAlone,
                    _ if is_joined => Before::OpenJoined,
                    _ => Before::Open,
                };
                (shape, next)
            }
        };
        row.pieces[i].part = shape;
        before = (next, Some(i));
    }
    // Mongolian's choosers go with the letter before them.
    for i in 1..row.len() {
        if matches!(row.pieces[i].c, '\u{180b}'..='\u{180d}' | '\u{180f}') {
            row.pieces[i].part = row.pieces[i - 1].part;
        }
    }
}
pub fn masks(row: &mut Row, plan: &Plan) {
    shapes(row);
    let bits = SHAPES.map(|name| plan.bits(name));
    for piece in &mut row.pieces {
        piece.mask |= bits.get(usize::from(piece.part)).copied().unwrap_or(0);
    }
}

/// Where the first shape of each letter is in the older part of Unicode that has them one by one: alone, at the
/// end, and of those that join both ways at the beginning and in the middle.
const OLD: [(u32, u32, u32); 24] = [
    (0x622, 0x625, 0xfe81),
    (0x626, 0x626, 0xfe89),
    (0x627, 0x627, 0xfe8d),
    (0x628, 0x628, 0xfe8f),
    (0x629, 0x629, 0xfe93),
    (0x62a, 0x62e, 0xfe95),
    (0x62f, 0x632, 0xfea9),
    (0x633, 0x63a, 0xfeb1),
    (0x641, 0x647, 0xfed1),
    (0x648, 0x649, 0xfeed),
    (0x64a, 0x64a, 0xfef1),
    (0x67e, 0x67e, 0xfb56),
    (0x679, 0x679, 0xfb66),
    (0x686, 0x686, 0xfb7a),
    (0x688, 0x688, 0xfb88),
    (0x698, 0x698, 0xfb8a),
    (0x691, 0x691, 0xfb8c),
    (0x6a9, 0x6a9, 0xfb8e),
    (0x6af, 0x6af, 0xfb92),
    (0x6ba, 0x6ba, 0xfb9e),
    (0x6c1, 0x6c1, 0xfba6),
    (0x6be, 0x6be, 0xfbaa),
    (0x6d2, 0x6d2, 0xfbae),
    (0x6cc, 0x6cc, 0xfbfc),
];
fn old_shape(c: char, shape: u8) -> Option<char> {
    let by = match shape {
        END => 1,
        START => 2,
        MIDDLE => 3,
        _ => return None,
    };
    let v = c as u32;
    let (from, _, first) = OLD
        .into_iter()
        .find(|(from, to, _)| (*from..=*to).contains(&v))?;
    let shapes = |c: u32| match char::from_u32(c).map(|c| sign(c).join) {
        Some(join::BOTH) => 4,
        _ => 2,
    };
    let before: u32 = (from..v).map(shapes).sum();
    char::from_u32(first + before + by).filter(|_| by < shapes(v))
}
/// A typeface without rules for Arabic may still have the shapes.
pub fn without_rules(row: &mut Row, face: &Face, plan: &Plan) {
    if [b"init", b"medi", b"fina"]
        .iter()
        .any(|name| plan.has(name, false))
    {
        return;
    }
    for piece in &mut row.pieces {
        if let Some(glyph) = old_shape(piece.c, piece.part).and_then(|c| face.glyph(c)) {
            piece.glyph = glyph;
        }
    }
    // Lam and alef are always one.
    let mut i = 0;
    while i + 1 < row.len() {
        let (lam, alef) = (row.pieces[i], row.pieces[i + 1]);
        let first = match alef.c {
            '\u{622}' => 0xfef5,
            '\u{623}' => 0xfef7,
            '\u{625}' => 0xfef9,
            '\u{627}' => 0xfefb,
            _ => 0,
        };
        if lam.c == '\u{644}' && first != 0 {
            let both = char::from_u32(first + u32::from(lam.part == MIDDLE));
            if let Some(glyph) = both.and_then(|c| face.glyph(c)) {
                row.merge(i, i + 2);
                row.pieces.remove(i + 1);
                row.pieces[i].glyph = glyph;
            }
        }
        i += 1;
    }
}

/// Marks that belong to a letter more than others do, and stand next to it (Unicode's report 53).
pub fn arabic_order(row: &mut Row, from: usize, to: usize) {
    let is_nearer = |c: char| {
        matches!(c as u32,
            0x654..=0x655 | 0x658 | 0x6dc | 0x6e3 | 0x6e7..=0x6e8 | 0x8ca..=0x8cb | 0x8cd..=0x8cf | 0x8d3 | 0x8f3)
    };
    let mut from = from;
    let mut i = from;
    for (class, new) in [(220, 25), (230, 26)] {
        while i < to && row.pieces[i].class < class {
            i += 1;
        }
        let its = row.pieces[i..to].iter();
        let many = its
            .take_while(|piece| piece.class == class && is_nearer(piece.c))
            .count();
        if many == 0 {
            continue;
        }
        row.merge(from, i + many);
        row.pieces[from..i + many].rotate_right(many);
        for piece in &mut row.pieces[from..from + many] {
            piece.class = new;
        }
        from += many;
        i += many;
    }
}
/// A meteg goes before a hiriq or sheva that follows a patah or qamats.
pub fn hebrew_order(row: &mut Row, from: usize, to: usize) {
    for i in from + 2..to {
        let [a, b, c] = [2, 1, 0].map(|before| row.pieces[i - before].class);
        if matches!((a, b, c), (20 | 21, 22 | 23, 25 | 220)) {
            row.merge(i - 1, i + 1);
            row.pieces.swap(i - 1, i);
            break;
        }
    }
}
/// Hebrew letters with their points as one glyph, for typefaces that cannot place points.
pub fn hebrew_whole(a: char, b: char) -> Option<char> {
    if let Some(whole) = compose::whole(a, b) {
        return Some(whole);
    }
    const WITH_DAGESH: &str = "\u{fb30}\u{fb31}\u{fb32}\u{fb33}\u{fb34}\u{fb35}\u{fb36}\0\u{fb38}\u{fb39}\u{fb3a}\u{fb3b}\u{fb3c}\0\u{fb3e}\0\u{fb40}\u{fb41}\0\u{fb43}\u{fb44}\0\u{fb46}\u{fb47}\u{fb48}\u{fb49}\u{fb4a}";
    match (a, b) {
        ('\u{5d9}', '\u{5b4}') => Some('\u{fb1d}'),
        ('\u{5f2}' | '\u{5d0}', '\u{5b7}') => Some(if a == '\u{5d0}' {
            '\u{fb2e}'
        } else {
            '\u{fb1f}'
        }),
        ('\u{5d0}', '\u{5b8}') => Some('\u{fb2f}'),
        ('\u{5d5}', '\u{5b9}') => Some('\u{fb4b}'),
        ('\u{5d0}'..='\u{5ea}', '\u{5bc}') => {
            let i = a as usize - 0x5d0;
            WITH_DAGESH.chars().nth(i).filter(|c| *c != '\0')
        }
        ('\u{fb2a}', '\u{5bc}') => Some('\u{fb2c}'),
        ('\u{fb2b}', '\u{5bc}') => Some('\u{fb2d}'),
        ('\u{5d1}', '\u{5bf}') => Some('\u{fb4c}'),
        ('\u{5db}', '\u{5bf}') => Some('\u{fb4d}'),
        ('\u{5e4}', '\u{5bf}') => Some('\u{fb4e}'),
        ('\u{5e9}', '\u{5c1}') => Some('\u{fb2a}'),
        ('\u{5e9}', '\u{5c2}') => Some('\u{fb2b}'),
        ('\u{fb49}', '\u{5c1}') => Some('\u{fb2c}'),
        ('\u{fb49}', '\u{5c2}') => Some('\u{fb2d}'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::set::row::Piece;

    fn shapes_of(text: &str) -> Vec<u8> {
        let pieces = text.char_indices().map(|(at, c)| Piece::new(c, at as u32));
        let mut row = Row {
            pieces: pieces.collect(),
            ..Row::default()
        };
        shapes(&mut row);
        row.pieces.iter().map(|piece| piece.part).collect()
    }
    #[test]
    fn letters_know_where_they_stand() {
        // Beh, alef: alef joins nothing after it.
        assert_eq!(shapes_of("\u{628}\u{627}\u{628}"), [START, END, ALONE]);
        assert_eq!(shapes_of("\u{628}\u{628}\u{628}"), [START, MIDDLE, END]);
        // A vowel over it changes nothing, a space ends the word, a joiner is joined to.
        assert_eq!(
            shapes_of("\u{628}\u{64e}\u{628} \u{628}"),
            [START, NONE, END, NONE, ALONE]
        );
        assert_eq!(shapes_of("\u{628}\u{200d}"), [START, END]);
        // Syriac's alaph after a letter that does not join, and after dalath.
        assert_eq!(shapes_of("\u{71d}\u{710}"), [START, END]);
        assert_eq!(shapes_of("\u{715}\u{710}"), [ALONE, END_3]);
    }
    #[test]
    fn older_shapes_are_found() {
        assert_eq!(old_shape('\u{628}', START), Some('\u{fe91}'));
        assert_eq!(old_shape('\u{627}', END), Some('\u{fe8e}'));
        assert_eq!(old_shape('\u{627}', START), None);
        assert_eq!(old_shape('\u{64a}', MIDDLE), Some('\u{fef4}'));
        assert_eq!(old_shape('\u{647}', MIDDLE), Some('\u{feec}'));
        assert_eq!(old_shape('\u{6af}', END), Some('\u{fb93}'));
        assert_eq!(hebrew_whole('\u{5e9}', '\u{5c1}'), Some('\u{fb2a}'));
        assert_eq!(hebrew_whole('\u{5d1}', '\u{5bc}'), Some('\u{fb31}'));
    }
}
