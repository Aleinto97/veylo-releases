//! Korean: letters put together to syllables, or left apart where the typeface can only do that.

use crate::set::plan::{Plan, Wishes};
use crate::set::row::{is, Piece, Row};
use crate::Face;

const NAMES: [&[u8; 4]; 3] = [b"ljmo", b"vjmo", b"tjmo"];

pub fn wish(wishes: &mut Wishes) {
    for name in NAMES {
        wishes.add(name, 0, 1);
    }
}
/// First letters, vowels and last ones (0, 1, 2); those that syllables are made of come first.
fn part(c: char) -> Option<usize> {
    match c as u32 {
        0x1100..=0x115f | 0xa960..=0xa97c => Some(0),
        0x1160..=0x11a7 | 0xd7b0..=0xd7c6 => Some(1),
        0x11a8..=0x11ff | 0xd7cb..=0xd7fb => Some(2),
        _ => None,
    }
}
fn is_counted(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x1112 | 0x1161..=0x1175 | 0x11a8..=0x11c2)
}
fn is_syllable(c: char) -> bool {
    matches!(c as u32, 0xac00..=0xd7a3)
}
fn is_tone(c: char) -> bool {
    matches!(c as u32, 0x302e..=0x302f)
}

/// (In `Piece::part` each letter gets one more than its part.)
pub fn before(row: &mut Row, face: &Face, _plan: &Plan) {
    let letters = std::mem::take(&mut row.pieces);
    let mut out: Vec<Piece> = Vec::with_capacity(letters.len());
    // Where the last syllable begins.
    let mut last: Option<usize> = None;
    let mut at = 0;
    let has = |c: char| face.glyph(c).is_some();
    while at < letters.len() {
        let piece = letters[at];
        if is_tone(piece.c) {
            // A tone stands before its syllable, unless it takes no room.
            let is_flat = face
                .glyph(piece.c)
                .is_some_and(|glyph| face.advance(glyph) == 0.);
            let start = last.filter(|start| *start < out.len());
            out.push(piece);
            match start {
                Some(start) => {
                    row.pieces = out;
                    row.merge(start, row.len());
                    out = std::mem::take(&mut row.pieces);
                    if !is_flat {
                        out[start..].rotate_right(1);
                    }
                }
                None if has('\u{25cc}') => {
                    let mut circle = Piece::new('\u{25cc}', piece.cluster);
                    circle.is &= !is::CONTINUED;
                    let to = if is_flat { out.len() - 1 } else { out.len() };
                    out.insert(to, circle);
                }
                None => {}
            }
            last = None;
            at += 1;
            continue;
        }
        let start = out.len();
        let next = |i: usize| letters.get(at + i).map(|piece| (piece.c, part(piece.c)));
        if let (Some(0), Some((vowel, Some(1)))) = (part(piece.c), next(1)) {
            let end = next(2).filter(|(_, part)| *part == Some(2)).map(|(c, _)| c);
            let many = 2 + usize::from(end.is_some());
            let all = [Some(piece.c), Some(vowel), end];
            let one = if all.iter().flatten().all(|c| is_counted(*c)) {
                let open = super::compose::whole(piece.c, vowel);
                match end {
                    Some(end) => open.and_then(|open| super::compose::whole(open, end)),
                    None => open,
                }
            } else {
                None
            };
            if let Some(one) = one.filter(|one| has(*one)) {
                let mut piece = piece;
                piece.become_sign(one);
                out.push(piece);
            } else {
                for i in 0..many {
                    let mut piece = letters[at + i];
                    piece.part = i as u8 + 1;
                    out.push(piece);
                }
            }
            let cluster = letters[at..at + many]
                .iter()
                .map(|piece| piece.cluster)
                .min();
            for piece in &mut out[start..] {
                piece.cluster = cluster.unwrap_or(piece.cluster);
            }
            last = Some(start);
            at += many;
            continue;
        }
        if is_syllable(piece.c) {
            let is_open = (piece.c as u32 - 0xac00).is_multiple_of(28);
            // An open syllable and a last letter.
            let end = next(1).filter(|(c, part)| is_open && *part == Some(2) && is_counted(*c));
            if let Some(one) = end.and_then(|(end, _)| super::compose::whole(piece.c, end)) {
                if has(one) {
                    let mut piece = piece;
                    piece.become_sign(one);
                    out.push(piece);
                    last = Some(start);
                    at += 2;
                    continue;
                }
            }
            // Apart, where there is no glyph for it, or where an older last letter follows.
            let follows = next(1).is_some_and(|(_, part)| is_open && part == Some(2));
            if !has(piece.c) || follows {
                let parts = apart(piece.c);
                let parts: Vec<char> = parts.into_iter().flatten().collect();
                if parts.iter().all(|c| has(*c)) {
                    for (i, c) in parts.iter().enumerate() {
                        let mut piece = piece;
                        piece.become_sign(*c);
                        piece.part = i as u8 + 1;
                        out.push(piece);
                    }
                    if follows {
                        let mut end = letters[at + 1];
                        end.part = 3;
                        end.cluster = piece.cluster;
                        out.push(end);
                        at += 1;
                    }
                    last = Some(start);
                    at += 1;
                    continue;
                }
            }
            if has(piece.c) {
                last = Some(start);
            }
        }
        out.push(piece);
        at += 1;
    }
    row.pieces = out;
}
fn apart(c: char) -> [Option<char>; 3] {
    let i = c as u32 - 0xac00;
    let last = i % 28;
    [
        char::from_u32(0x1100 + i / 588),
        char::from_u32(0x1161 + i % 588 / 28),
        (last > 0).then(|| char::from_u32(0x11a7 + last)).flatten(),
    ]
}
pub fn masks(row: &mut Row, plan: &Plan) {
    let bits = NAMES.map(|name| plan.bits(name));
    let calt = plan.whole_mask(b"calt");
    for piece in &mut row.pieces {
        // Some typefaces have there what would join letters that are syllables already.
        if part(piece.c).is_some() {
            piece.mask &= !calt;
        }
        if let Some(i) = piece.part.checked_sub(1) {
            piece.mask |= bits[usize::from(i)];
        }
    }
}
