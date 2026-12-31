//! Thai and Lao: a vowel that is written as one sign and stands in two places.

use crate::set::row::{is, Row};

pub fn before(row: &mut Row) {
    let mut at = 0;
    while at < row.len() {
        // Its ring goes over the letter, under what is there already, and its stroke stays behind it.
        let v = row.pieces[at].c as u32;
        if v & !0x80 != 0xe33 {
            at += 1;
            continue;
        }
        let ring = char::from_u32(v - 0xe33 + 0xe4d);
        let stroke = char::from_u32(v - 1);
        let (Some(ring), Some(stroke)) = (ring, stroke) else {
            return;
        };
        let is_above = |v: u32| matches!(v & !0x80, 0xe34..=0xe37 | 0xe3b | 0xe47..=0xe4e | 0xe31);
        let above = row.pieces[..at]
            .iter()
            .rev()
            .take_while(|piece| is_above(piece.c as u32))
            .count();
        let mut piece = row.pieces[at];
        piece.become_sign(ring);
        piece.is |= is::CONTINUED;
        row.pieces[at].become_sign(stroke);
        let to = at - above;
        row.pieces.insert(to, piece);
        if above > 0 {
            row.merge(to, at + 2);
        } else if to > 0 {
            row.merge(to - 1, at + 2);
        }
        at += 2;
    }
}
