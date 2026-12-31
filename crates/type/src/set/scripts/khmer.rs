//! Khmer: consonants under others, one of which goes before them, and vowels around.

use std::sync::OnceLock;

use crate::set::compose;
use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::Row;
use crate::set::scripts::grammar::Grammar;
use crate::set::scripts::indic::syllables;
use crate::set::scripts::parts::indic as sign;
use crate::set::scripts::{circles, BOTH};
use crate::Face;

pub fn wish(wishes: &mut Wishes) {
    wishes.pause(Pause::Step(0));
    wishes.pause(Pause::Step(1));
    wishes.enable(b"locl", ask::SYLLABLE);
    wishes.enable(b"ccmp", ask::SYLLABLE);
    for name in [b"pref", b"blwf", b"abvf", b"pstf", b"cfar"] {
        wishes.add(name, BOTH | ask::SYLLABLE, 1);
    }
    wishes.pause(Pause::Step(3));
    for name in [b"pres", b"abvs", b"blws", b"psts"] {
        wishes.enable(name, BOTH);
    }
}
pub fn wish_last(wishes: &mut Wishes) {
    wishes.enable(b"clig", 0);
    wishes.disable(b"liga");
}
/// Vowels that stand at two sides of the letter: the part to the left first.
pub fn parts(c: char) -> Option<(char, Option<char>)> {
    match c {
        '\u{17be}'..='\u{17c0}' | '\u{17c4}' | '\u{17c5}' => Some(('\u{17c1}', Some(c))),
        c => compose::parts(c),
    }
}

const SYLLABLES: [(&str, &str); 7] = [
    ("j", "ZWJ | ZWNJ"),
    ("cn", "(C | Ra | V) (j? Robatic)?"),
    ("xs", "(j* Xgroup)*"),
    ("matra", "VPre? xs VBlw? xs (j? VAbv)? xs VPst?"),
    ("tail", "xs matra xs (H (C | Ra | V))? Ygroup*"),
    ("whole", "(cn | Placeholder | Circle) broken"),
    ("broken", "Robatic? (H cn)* (H | tail)"),
];
const BROKEN: u8 = 1;
fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| Grammar::new(sign::ALL, &SYLLABLES, 2))
}
pub fn step(step: u8, row: &mut Row, face: &Face, plan: &Plan) {
    match step {
        0 => grammar().split(row),
        1 => {
            circles::insert(row, face, BROKEN, (sign::Circle, 0), Some(sign::Repha));
            for [from, to] in syllables(row) {
                if row.pieces[from].syllable & 15 <= BROKEN {
                    order(row, plan, from, to);
                }
            }
        }
        _ => row.pieces.iter_mut().for_each(|piece| piece.syllable = 0),
    }
}
fn order(row: &mut Row, plan: &Plan, from: usize, to: usize) {
    let [before, below, above, after, far] =
        [b"pref", b"blwf", b"abvf", b"pstf", b"cfar"].map(|name| plan.bits(name));
    for piece in &mut row.pieces[from + 1..to] {
        piece.mask |= below | above | after;
    }
    let mut under = 0;
    for i in from + 1..to {
        let part = row.pieces[i].part;
        if part == sign::H && under <= 2 && i + 1 < to {
            under += 1;
            if row.pieces[i + 1].part == sign::Ra {
                // An `r` under the letter is written around it, and comes first.
                for piece in &mut row.pieces[i..i + 2] {
                    piece.mask |= before;
                }
                row.merge(from, i + 2);
                row.pieces[from..i + 2].rotate_right(2);
                for piece in &mut row.pieces[i + 2..to] {
                    piece.mask |= far;
                }
                under = 2;
            }
        } else if part == sign::VPre {
            row.merge(from, i + 1);
            row.pieces[from..=i].rotate_right(1);
        }
    }
}
