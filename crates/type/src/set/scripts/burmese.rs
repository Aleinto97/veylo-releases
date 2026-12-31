//! Burmese, and the other languages of its script.

use std::sync::OnceLock;

use crate::set::plan::{ask, Pause, Wishes};
use crate::set::row::Row;
use crate::set::scripts::grammar::Grammar;
use crate::set::scripts::indic::syllables;
use crate::set::scripts::parts::indic::{self as sign, is_consonant, place};
use crate::set::scripts::{circles, JOINERS, NOTHING};
use crate::Face;

pub fn wish(wishes: &mut Wishes) {
    wishes.pause(Pause::Step(0));
    wishes.enable(b"locl", ask::SYLLABLE);
    wishes.enable(b"ccmp", ask::SYLLABLE);
    wishes.pause(Pause::Step(1));
    for name in [b"rphf", b"pref", b"blwf", b"pstf"] {
        wishes.enable(name, JOINERS | ask::SYLLABLE);
        wishes.pause(NOTHING);
    }
    wishes.pause(Pause::Step(3));
    for name in [b"pres", b"abvs", b"blws", b"psts"] {
        wishes.enable(name, JOINERS);
    }
}

const SYLLABLES: [(&str, &str); 12] = [
    ("j", "ZWJ | ZWNJ"),
    ("sm", "SM | SMPst"),
    ("k", "Ra As H"),
    ("c", "C | Ra"),
    ("medial", "MY? As? MR? ((MW MH? ML? | MH ML? | ML) As?)?"),
    ("main", "(VPre VS?)* VAbv* VBlw* A* (N As?)?"),
    ("post", "VPst MH? ML? As* VAbv* A* (N As?)?"),
    ("tone", "PT A* N? As?"),
    ("rest", "As* medial main post* (tone | sm)* j?"),
    ("tail", "(H (c | V) VS?)* (H | rest)"),
    ("whole", "(k | CS)? (c | V | Placeholder | Circle) VS? tail"),
    ("broken", "j | SMPst | k? VS? tail"),
];
const BROKEN: u8 = 1;
fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| Grammar::new(sign::ALL, &SYLLABLES, 2))
}
pub fn step(step: u8, row: &mut Row, face: &Face) {
    match step {
        0 => {
            grammar().split(row);
            // (A joiner alone is not broken.)
            for [from, to] in syllables(row) {
                let its = row.pieces[from];
                let is_alone = matches!(its.part, sign::ZWJ | sign::ZWNJ | sign::SMPst);
                if to == from + 1 && is_alone && its.syllable & 15 == BROKEN {
                    row.pieces[from].syllable += 1;
                }
            }
        }
        1 => {
            circles::insert(row, face, BROKEN, (sign::Circle, 0), None);
            for [from, to] in syllables(row) {
                if row.pieces[from].syllable & 15 <= BROKEN {
                    order(row, from, to);
                }
            }
        }
        _ => row.pieces.iter_mut().for_each(|piece| piece.syllable = 0),
    }
}
fn order(row: &mut Row, from: usize, to: usize) {
    let pieces = &mut row.pieces[from..to];
    // A first consonant that goes over the next one.
    let is_kinzi =
        pieces.len() >= 3 && [0, 1, 2].map(|i| pieces[i].part) == [sign::Ra, sign::As, sign::H];
    let first = if is_kinzi { 3 } else { 0 };
    let base = pieces[first..]
        .iter()
        .position(|piece| is_consonant(piece.part));
    let base = base.map_or(if is_kinzi { 0 } else { first }, |base| first + base);
    let mut last = place::AFTER_MAIN;
    for i in 0..pieces.len() {
        let part = pieces[i].part;
        pieces[i].place = if i < first {
            place::AFTER_MAIN
        } else if i < base {
            place::BEFORE
        } else if i == base.max(first) {
            place::BASE
        } else {
            match part {
                sign::MR => place::BEFORE,
                sign::VPre => place::BEFORE_MATRA,
                sign::VS => pieces[i - 1].place,
                sign::A if last == place::BELOW => place::BEFORE_SUB,
                sign::VBlw if last <= place::BELOW && last != place::AFTER_SUB => {
                    last = place::BELOW;
                    last
                }
                _ => {
                    if last == place::BELOW {
                        last = place::AFTER_SUB;
                    }
                    last
                }
            }
        };
    }
    sort(row, from, to);
    // Several vowels to the left: the last one that was read comes first.
    let is_left = |i: &usize| row.pieces[*i].place == place::BEFORE_MATRA;
    let (first, last) = ((from..to).find(is_left), (from..to).rev().find(is_left));
    if let (Some(first), Some(last)) = (first, last) {
        if first < last {
            row.pieces[first..=last].reverse();
            let mut start = first;
            for i in first..=last {
                if row.pieces[i].part == sign::VPre {
                    row.pieces[start..=i].reverse();
                    start = i + 1;
                }
            }
        }
    }
}
/// By their places, each moved before those that go behind it, with which it is one cluster then.
fn sort(row: &mut Row, from: usize, to: usize) {
    for i in from + 1..to {
        let its = row.pieces[i].place;
        let before = row.pieces[from..i].iter().rev();
        let new = i - before.take_while(|piece| piece.place > its).count();
        if new < i {
            row.merge(new, i + 1);
            row.pieces[new..=i].rotate_right(1);
        }
    }
}
