//! All other scripts that are written in syllables, from Tibetan to Javanese, in the way Microsoft's universal
//! engine laid down, so that typefaces can count on it.

use std::sync::OnceLock;

use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::{Row, LIGATED, SWAPPED};
use crate::set::scripts::grammar::Grammar;
use crate::set::scripts::indic::syllables;
use crate::set::scripts::parts::{of_others, other as sign};
use crate::set::scripts::{circles, JOINERS, NOTHING};
use crate::Face;

/// The shapes of syllables in a word: alone, at the beginning, in it, at the end.
const SHAPES: [&[u8; 4]; 4] = [b"isol", b"init", b"medi", b"fina"];

pub fn wish(wishes: &mut Wishes) {
    wishes.pause(Pause::Step(0));
    for name in [b"locl", b"ccmp", b"nukt"] {
        wishes.enable(name, ask::SYLLABLE);
    }
    wishes.enable(b"akhn", JOINERS | ask::SYLLABLE);
    wishes.pause(Pause::Step(1));
    wishes.add(b"rphf", JOINERS | ask::SYLLABLE, 1);
    wishes.pause(Pause::Step(2));
    wishes.pause(Pause::Step(1));
    wishes.enable(b"pref", JOINERS | ask::SYLLABLE);
    wishes.pause(Pause::Step(3));
    for name in [
        b"rkrf", b"abvf", b"blwf", b"half", b"pstf", b"vatu", b"cjct",
    ] {
        wishes.enable(name, JOINERS | ask::SYLLABLE);
    }
    wishes.pause(Pause::Step(4));
    wishes.pause(Pause::Step(5));
    for name in SHAPES {
        wishes.add(name, 0, 1);
    }
    wishes.pause(NOTHING);
    for name in [b"abvs", b"blws", b"haln", b"pres", b"psts"] {
        wishes.enable(name, JOINERS);
    }
}

const SYLLABLES: [(&str, &str); 26] = [
    ("h", "H | HVM | IS | Sk"),
    ("mods", "CMAbv* CMBlw* ((h B | SUB) CMAbv* CMBlw*)*"),
    ("medials", "MPre? MAbv? MBlw? MPst?"),
    ("vowels", "VPre* VAbv* VBlw* VPst* | H"),
    ("signs", "HVM? VMPre* VMAbv* VMBlw* VMPst*"),
    ("finals", "FAbv* FBlw* FPst*"),
    ("ends", "FMAbv* FMBlw* | FMPst?"),
    ("start", "(R | CS)? (B | GB)"),
    ("middle", "mods medials vowels signs (Sk B)*"),
    ("tail", "middle finals ends"),
    ("joined", "(HN N)* HN"),
    ("numbers", "(HN N)+"),
    ("symbols", "SMAbv+ SMBlw* | SMBlw+"),
    ("killed", "mods (IS | RK)"),
    ("any", "tail | middle Sk | symbols | killed"),
    ("glyphs", "SB* G HR? HM? SE*"),
    ("killedsyllable", "start killed ZWNJ?"),
    ("sakotsyllable", "start middle Sk ZWNJ?"),
    ("syllable", "start tail ZWNJ?"),
    ("numberjoined", "N joined ZWNJ?"),
    ("number", "N numbers? ZWNJ?"),
    ("symbol", "(O | GB | SB) any? ZWNJ?"),
    ("hieroglyphs", "(glyphs (J glyphs?)* | SB+) ZWNJ?"),
    ("none", "FMPst"),
    ("broken", "R? (any | joined | numbers) ZWNJ?"),
    ("other", "WJ"),
];
const NUMBER_JOINED: u8 = 3;
const NUMBER: u8 = 4;
const HIEROGLYPHS: u8 = 6;
const NONE: u8 = 7;
const BROKEN: u8 = 8;
fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| Grammar::new(sign::ALL, &SYLLABLES, 10))
}
pub fn masks(row: &mut Row) {
    for piece in &mut row.pieces {
        piece.part = of_others(piece.c);
    }
}
pub fn step(step: u8, joins: bool, row: &mut Row, face: &Face, plan: &Plan) {
    let reph = plan.bits(b"rphf");
    match step {
        0 => {
            split(row);
            for [from, to] in syllables(row) {
                // A first `r` that may go over the letter: a sign of its own, or up to three.
                let many = if row.pieces[from].part == sign::R {
                    1
                } else {
                    3.min(to - from)
                };
                for piece in &mut row.pieces[from..from + many] {
                    piece.mask |= reph;
                }
            }
            if !joins {
                shapes(row, plan);
            }
        }
        1 => row
            .pieces
            .iter_mut()
            .for_each(|piece| piece.props &= !SWAPPED),
        2 if reph != 0 => {
            for [from, to] in syllables(row) {
                let mut its = row.pieces[from..to]
                    .iter_mut()
                    .take_while(|piece| piece.mask & reph != 0);
                if let Some(piece) = its.find(|piece| piece.props & SWAPPED != 0) {
                    piece.part = sign::R;
                }
            }
        }
        3 => {
            // What got a form for going before the letter goes there as a vowel would.
            for [from, to] in syllables(row) {
                let mut its = row.pieces[from..to].iter_mut();
                if let Some(piece) = its.find(|piece| piece.props & SWAPPED != 0) {
                    piece.part = sign::VPre;
                }
            }
        }
        4 => {
            circles::insert(row, face, BROKEN, (sign::B, 0), Some(sign::R));
            for [from, to] in syllables(row) {
                order(row, from, to);
            }
        }
        5 => row.pieces.iter_mut().for_each(|piece| piece.syllable = 0),
        _ => {}
    }
}
/// Syllables, without what is not to be seen: that goes with what is before it. And a non-joiner counts only before
/// a mark.
fn split(row: &mut Row) {
    let all = std::mem::take(&mut row.pieces);
    let is_there = |i: usize| {
        let its = &all[i];
        if its.part == sign::CGJ {
            return false;
        }
        if its.part == sign::ZWNJ {
            let next = all[i + 1..].iter().find(|next| next.part != sign::CGJ);
            return !next.is_some_and(|next| next.has(crate::set::row::is::MARK));
        }
        true
    };
    let there: Vec<usize> = (0..all.len()).filter(|i| is_there(*i)).collect();
    let mut some = Row {
        pieces: there.iter().map(|i| all[*i]).collect(),
        ..Row::default()
    };
    grammar().split(&mut some);
    row.pieces = all;
    let mut last = 0;
    let mut next = there.iter().zip(&some.pieces).peekable();
    for (i, piece) in row.pieces.iter_mut().enumerate() {
        if let Some((_, its)) = next.next_if(|(at, _)| **at == i) {
            last = its.syllable;
        }
        piece.syllable = last;
    }
}
/// Where each syllable stands in its word.
fn shapes(row: &mut Row, plan: &Plan) {
    let bits = SHAPES.map(|name| plan.bits(name));
    let all = bits.iter().fold(0, |all, bits| all | bits);
    if all == 0 {
        return;
    }
    // The last syllable, and whether it was joined to one before it.
    let mut last: Option<([usize; 2], bool)> = None;
    for [from, to] in syllables(row) {
        if matches!(row.pieces[from].syllable & 15, HIEROGLYPHS | NONE | 9..) {
            last = None;
            continue;
        }
        let mut say = |[from, to]: [usize; 2], shape: usize| {
            for piece in &mut row.pieces[from..to] {
                piece.mask = piece.mask & !all | bits[shape];
            }
        };
        if let Some((its, is_joined)) = last {
            say(its, if is_joined { 2 } else { 1 });
        }
        say([from, to], if last.is_some() { 3 } else { 0 });
        last = Some(([from, to], last.is_some()));
    }
}
fn order(row: &mut Row, from: usize, to: usize) {
    if matches!(
        row.pieces[from].syllable & 15,
        NUMBER_JOINED | NUMBER | HIEROGLYPHS | NONE | 9..
    ) {
        return;
    }
    let is_halant = |row: &Row, i: usize| {
        let piece = &row.pieces[i];
        matches!(piece.part, sign::H | sign::HVM | sign::IS) && piece.props & LIGATED == 0
    };
    // The first `r` goes behind the letter, before what is after it.
    if row.pieces[from].part == sign::R && to - from > 1 {
        let is_after = |i: &usize| {
            let part = row.pieces[*i].part;
            matches!(part, sign::FAbv..=sign::MPre | sign::VAbv..=sign::VMPre | sign::FMAbv..=sign::FMPst)
                || is_halant(row, *i)
        };
        let new = (from + 1..to).find(is_after).map_or(to - 1, |i| i - 1);
        row.merge(from, new + 1);
        row.pieces[from..=new].rotate_left(1);
    }
    // Vowels to the left go before the letter, or before what follows the last virama.
    let mut start = from;
    for i in from..to {
        let piece = row.pieces[i];
        if is_halant(row, i) {
            start = i + 1;
        } else if matches!(piece.part, sign::VPre | sign::VMPre)
            && piece.lig_part() == 0
            && start < i
        {
            row.merge(start, i + 1);
            row.pieces[start..=i].rotate_right(1);
        }
    }
}
