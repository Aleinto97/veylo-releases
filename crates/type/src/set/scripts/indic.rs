//! Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu, Kannada and Malayalam.
//!
//! A syllable is written in another order than it is read in: a vowel's sign may stand before the consonants it is
//! read after, and a first `r` over the last one. What the typeface's rules make of the consonants decides where
//! each goes, so the signs are put in order twice: before those rules, and after.

use std::sync::OnceLock;

use crate::set::compose;
use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::{Piece, Row, LIGATED, MULTIPLIED, SWAPPED};
use crate::set::rules::Rules;
use crate::set::scripts::grammar::Grammar;
use crate::set::scripts::parts::indic::{self as sign, place};
use crate::set::scripts::parts::{indic::is_consonant, of_india};
use crate::set::scripts::{circles, BOTH, NOTHING};
use crate::Face;

/// Where the `r` that is read first goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reph {
    AfterMain,
    BeforeSub,
    AfterSub,
    BeforePost,
    AfterPost,
}
/// How a syllable says that its first `r` is such a one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    /// It has a virama.
    Virama,
    /// And a joiner after that.
    Joiner,
    /// It is a sign of its own.
    Itself,
}
/// A script's own ways.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ways {
    name: [u8; 4],
    virama: char,
    reph: Reph,
    by: By,
    /// What is written under the letter is only so after it, not before.
    only_after: bool,
    /// As typefaces were made before 2005.
    is_old: bool,
}
/// `its`: the name under which the typeface has the script.
pub fn ways(name: [u8; 4], its: Option<[u8; 4]>) -> Ways {
    let (virama, reph, by, only_after) = match &name {
        b"Beng" => ('\u{9cd}', Reph::AfterSub, By::Virama, false),
        b"Guru" => ('\u{a4d}', Reph::BeforeSub, By::Virama, false),
        b"Gujr" => ('\u{acd}', Reph::BeforePost, By::Virama, false),
        b"Orya" => ('\u{b4d}', Reph::AfterMain, By::Virama, false),
        b"Taml" => ('\u{bcd}', Reph::AfterPost, By::Virama, false),
        b"Telu" => ('\u{c4d}', Reph::AfterPost, By::Joiner, true),
        b"Knda" => ('\u{ccd}', Reph::AfterPost, By::Virama, true),
        b"Mlym" => ('\u{d4d}', Reph::AfterMain, By::Itself, false),
        _ => ('\u{94d}', Reph::BeforePost, By::Virama, false),
    };
    Ways {
        name,
        virama,
        reph,
        by,
        only_after,
        is_old: its.is_none_or(|its| its[3] != b'2'),
    }
}

/// The features that make one form after the other, and those that are for all of the syllable's end.
const FORMS: [(&[u8; 4], bool); 11] = [
    (b"nukt", true),
    (b"akhn", true),
    (b"rphf", false),
    (b"rkrf", true),
    (b"pref", false),
    (b"blwf", false),
    (b"abvf", false),
    (b"half", false),
    (b"pstf", false),
    (b"vatu", true),
    (b"cjct", true),
];
const LAST: [(&[u8; 4], bool); 6] = [
    (b"init", false),
    (b"pres", true),
    (b"abvs", true),
    (b"blws", true),
    (b"psts", true),
    (b"haln", true),
];
pub fn wish(wishes: &mut Wishes) {
    wishes.pause(Pause::Step(0));
    wishes.enable(b"locl", ask::SYLLABLE);
    wishes.enable(b"ccmp", ask::SYLLABLE);
    wishes.pause(Pause::Step(1));
    let all = |for_all: bool| if for_all { ask::ALL } else { 0 };
    for (name, for_all) in FORMS {
        wishes.add(name, BOTH | ask::SYLLABLE | all(for_all), 1);
        wishes.pause(NOTHING);
    }
    wishes.pause(Pause::Step(2));
    for (name, for_all) in LAST {
        wishes.add(name, BOTH | ask::SYLLABLE | all(for_all), 1);
    }
}
pub fn wish_last(wishes: &mut Wishes) {
    wishes.disable(b"liga");
    wishes.pause(Pause::Step(3));
}

pub fn parts(c: char) -> Option<(char, Option<char>)> {
    match c {
        // Letters that only look as if they were made of others.
        '\u{931}' | '\u{9dc}' | '\u{9dd}' | '\u{b94}' => None,
        c => compose::parts(c),
    }
}
pub fn whole(a: char, b: char) -> Option<char> {
    match (a, b) {
        (a, _) if crate::signs::sign(a).is_mark() => None,
        ('\u{9af}', '\u{9bc}') => Some('\u{9df}'),
        _ => compose::whole(a, b),
    }
}

const SYLLABLES: [(&str, &str); 15] = [
    ("n", "(ZWNJ? RS)? (N N?)?"),
    ("z", "ZWJ | ZWNJ"),
    ("reph", "Ra H | Repha"),
    ("sm", "SM | SMPst"),
    ("cn", "(C | Ra) ZWJ? n"),
    ("matra", "z* (M | sm? MPst) N? H?"),
    ("tail", "(z? sm sm? ZWNJ?)? A*"),
    ("halant", "z? H (ZWJ N?)?"),
    ("end", "halant | H ZWNJ | matra*"),
    ("rest", "(halant cn)* CM? end tail"),
    ("consonant", "(Repha | CS)? cn rest"),
    ("vowel", "reph? V n (ZWJ | rest)"),
    ("alone", "((Repha | CS)? Placeholder | reph? Circle) n rest"),
    ("symbol", "Symbol N? tail | SMPst"),
    ("broken", "reph? n rest"),
];
const SYMBOL: u8 = 3;
const BROKEN: u8 = 4;
fn grammar() -> &'static Grammar {
    static GRAMMAR: OnceLock<Grammar> = OnceLock::new();
    GRAMMAR.get_or_init(|| Grammar::new(sign::ALL, &SYLLABLES, 5))
}
pub fn masks(row: &mut Row) {
    for piece in &mut row.pieces {
        (piece.part, piece.place) = of_india(piece.c);
    }
}
pub fn step(step: u8, ways: Ways, row: &mut Row, face: &Face, plan: &Plan) {
    match step {
        0 => grammar().split(row),
        1 => first_order(ways, row, face, plan),
        2 => {
            let virama = face.glyph(ways.virama);
            for [from, to] in syllables(row) {
                last_order(ways, row, plan, from, to, virama);
            }
        }
        _ => row.pieces.iter_mut().for_each(|piece| piece.syllable = 0),
    }
}
/// Where syllables begin and end.
pub fn syllables(row: &Row) -> Vec<[usize; 2]> {
    let mut at = 0;
    let next = |its: &[Piece]| {
        let from = at;
        at += its.len();
        [from, at]
    };
    row.pieces
        .chunk_by(|a, b| a.syllable == b.syllable)
        .map(next)
        .collect()
}

/// What a sign is while it is still itself.
fn is_now(piece: &Piece, what: u8) -> bool {
    piece.props & LIGATED == 0 && piece.part == what
}
fn is_joiner(piece: &Piece) -> bool {
    is_now(piece, sign::ZWJ) || is_now(piece, sign::ZWNJ)
}
fn is_base(piece: &Piece) -> bool {
    piece.props & LIGATED == 0 && is_consonant(piece.part)
}
fn is_matra(piece: &Piece) -> bool {
    matches!(piece.part, sign::M | sign::MPst)
}
/// It became one with others, and nothing came of it after that.
fn is_one(piece: &Piece) -> bool {
    piece.props & (LIGATED | MULTIPLIED) == LIGATED
}

/// Whether a form of the typeface would take these glyphs.
struct Would<'a> {
    rules: Option<Rules<'a>>,
    plan: &'a Plan,
    /// Without looking at what stands around.
    is_alone: bool,
}
impl Would<'_> {
    fn take(&self, name: &[u8; 4], glyphs: &[u16]) -> bool {
        let Some(rules) = self.rules else {
            return false;
        };
        let mut stage = self.plan.stage_of(name).iter();
        stage.any(|how| rules.would(how.index, glyphs, self.is_alone))
    }
}

fn first_order(ways: Ways, row: &mut Row, face: &Face, plan: &Plan) {
    let would = Would {
        rules: face.rules(false),
        plan,
        is_alone: ways.is_old && ways.name != *b"Mlym",
    };
    // A consonant that has a form for standing under another one, or after it, goes there.
    if let Some(virama) = face.glyph(ways.virama) {
        for piece in row
            .pieces
            .iter_mut()
            .filter(|piece| piece.place == place::BASE)
        {
            let pairs = [[virama, piece.glyph], [piece.glyph, virama]];
            let has = |name: &[u8; 4]| pairs.iter().any(|pair| would.take(name, pair));
            piece.place = if has(b"blwf") || has(b"vatu") {
                place::BELOW
            } else if has(b"pstf") || has(b"pref") {
                place::POST
            } else {
                place::BASE
            };
        }
    }
    circles::insert(
        row,
        face,
        BROKEN,
        (sign::Circle, place::END),
        Some(sign::Repha),
    );
    for [from, to] in syllables(row) {
        if row.pieces[from].syllable & 15 < SYMBOL || row.pieces[from].syllable & 15 == BROKEN {
            order_one(ways, row, plan, &would, from, to);
        }
    }
}
fn order_one(ways: Ways, row: &mut Row, plan: &Plan, would: &Would, from: usize, to: usize) {
    let is_kannada = ways.name == *b"Knda";
    let has = |row: &Row, i: usize, what: u8| i < to && is_now(&row.pieces[i], what);
    // Kannada: an `r` with a joiner after its virama keeps its shape.
    if is_kannada
        && has(row, from, sign::Ra)
        && has(row, from + 1, sign::H)
        && has(row, from + 2, sign::ZWJ)
    {
        row.merge(from + 1, from + 3);
        row.pieces.swap(from + 1, from + 2);
    }

    // The consonant that all others stand around: the last one that has no form for standing elsewhere.
    let (mut base, mut has_reph, mut limit) = (to, false, from);
    let is_reph = match ways.by {
        By::Itself => row.pieces[from].part == sign::Repha,
        _ if plan.bits(b"rphf") == 0 || from + 3 > to => false,
        By::Virama => {
            let pair = [row.pieces[from].glyph, row.pieces[from + 1].glyph];
            !is_joiner(&row.pieces[from + 2]) && would.take(b"rphf", &pair)
        }
        By::Joiner => {
            let three = [0, 1, 2].map(|i| row.pieces[from + i].glyph);
            let is_told = row.pieces[from + 2].part == sign::ZWJ;
            is_told && (would.take(b"rphf", &three[..2]) || would.take(b"rphf", &three))
        }
    };
    if is_reph {
        limit += if ways.by == By::Itself { 1 } else { 2 };
        while limit < to && is_joiner(&row.pieces[limit]) {
            limit += 1;
        }
        (base, has_reph) = (from, true);
    }
    let mut has_below = false;
    for i in (limit.min(to - 1)..to).rev() {
        let piece = &row.pieces[i];
        if is_base(piece) {
            base = i;
            let is_elsewhere =
                piece.place == place::BELOW || piece.place == place::POST && !has_below;
            if !is_elsewhere {
                break;
            }
            has_below |= piece.place == place::BELOW;
        } else if from < i && piece.part == sign::ZWJ && row.pieces[i - 1].part == sign::H {
            // (What is asked to stay a half of a letter ends it.)
            break;
        }
    }
    if has_reph && base == from && limit - base <= 2 {
        has_reph = false;
    }

    let pieces = &mut row.pieces;
    for piece in &mut pieces[from..base] {
        piece.place = piece.place.min(place::BEFORE);
    }
    if base < to {
        pieces[base].place = place::BASE;
    }
    if has_reph {
        pieces[from].place = place::REPH;
    }
    if ways.is_old {
        // The first virama after the base goes behind the last consonant.
        if let Some(first) = (base + 1..to).find(|i| pieces[*i].part == sign::H) {
            let ends = |piece: &Piece| is_base(piece) || is_kannada && piece.part == sign::H;
            let last = (first + 1..to).rev().find(|i| ends(&pieces[*i]));
            if let Some(last) = last.filter(|last| pieces[*last].part != sign::H) {
                pieces[first..=last].rotate_left(1);
            }
        }
    }
    // Small signs go with what is before them.
    let mut last = place::START;
    for i in from..to {
        let piece = pieces[i];
        if matches!(
            piece.part,
            sign::ZWJ | sign::ZWNJ | sign::N | sign::RS | sign::CM | sign::H
        ) {
            let mut its = last;
            if piece.part == sign::H && its == place::BEFORE_MATRA {
                // A virama does not go to the left with a vowel's sign.
                let before = (from..i).rev().map(|i| pieces[i].place);
                its = before
                    .into_iter()
                    .find(|its| *its != place::BEFORE_MATRA)
                    .unwrap_or(its);
            }
            pieces[i].place = its;
        } else if piece.place != place::MODIFIER {
            if piece.part == sign::MPst && i > from && pieces[i - 1].part == sign::SM {
                pieces[i - 1].place = piece.place;
            }
            last = piece.place;
        }
    }
    // After the base, everything goes with the next consonant.
    let mut last = base;
    for i in base + 1..to {
        if is_base(&pieces[i]) {
            let its = pieces[i].place;
            for piece in &mut pieces[last + 1..i] {
                if piece.place < place::MODIFIER {
                    piece.place = its;
                }
            }
            last = i;
        } else if is_matra(&pieces[i]) {
            last = i;
        }
    }

    // Now in order.
    let mut order: Vec<usize> = (from..to).collect();
    order.sort_by_key(|i| pieces[*i].place);
    let old = pieces[from..to].to_vec();
    for (new, i) in order.iter().enumerate() {
        pieces[from + new] = old[i - from];
    }
    base = (from..to)
        .find(|i| pieces[*i].place == place::BASE)
        .unwrap_or(to);
    // Several signs to the left: the last one that was read comes first.
    let is_left = |i: &usize| pieces[*i].place == place::BEFORE_MATRA;
    let first = (from..base).find(is_left);
    let last = (from..base).rev().find(is_left);
    if let (Some(first), Some(last)) = (first, last) {
        if first < last {
            turn_left(row, &mut order, from, first, last);
        }
    }
    join_clusters(row, &order, ways.is_old, from, base, to);

    // Which forms each of them may take.
    let [reph, half, below, above, after, before] =
        [b"rphf", b"half", b"blwf", b"abvf", b"pstf", b"pref"].map(|name| plan.bits(name));
    let is_reph = |piece: &&mut Piece| piece.place == place::REPH;
    row.pieces[from..to]
        .iter_mut()
        .take_while(is_reph)
        .for_each(|piece| piece.mask |= reph);
    let is_below = !ways.is_old && !ways.only_after;
    for piece in &mut row.pieces[from..base] {
        piece.mask |= half | if is_below { below } else { 0 };
    }
    for piece in row.pieces[from..to].iter_mut().skip(base + 1 - from) {
        piece.mask |= below | above | after;
    }
    if ways.is_old && ways.name == *b"Deva" {
        // An `r` before the base may go under it, unless a joiner says otherwise.
        for i in from..base.saturating_sub(1) {
            let is_r = row.pieces[i].part == sign::Ra && row.pieces[i + 1].part == sign::H;
            if is_r && (i + 2 == base || row.pieces[i + 2].part != sign::ZWJ) {
                row.pieces[i].mask |= below;
                row.pieces[i + 1].mask |= below;
            }
        }
    }
    if before != 0 {
        // A consonant that goes before the base although it is read after it.
        let is_it =
            |i: &usize| would.take(b"pref", &[row.pieces[*i].glyph, row.pieces[*i + 1].glyph]);
        if let Some(i) = (base + 1..to.saturating_sub(1)).find(is_it) {
            row.pieces[i].mask |= before;
            row.pieces[i + 1].mask |= before;
        }
    }
    // A non-joiner leaves the letters before it whole.
    for i in from + 1..to {
        if is_now(&row.pieces[i], sign::ZWNJ) {
            for piece in row.pieces[from..i].iter_mut().rev() {
                piece.mask &= !half;
                if is_base(piece) {
                    break;
                }
            }
        }
    }
}
/// Signs to the left of the base, in the order they stand: the other way round than they are read, but what belongs
/// to one of them stays behind it.
fn turn_left(row: &mut Row, order: &mut [usize], from: usize, first: usize, last: usize) {
    let mut turn = |row: &mut Row, a: usize, b: usize| {
        row.pieces[a..=b].reverse();
        order[a - from..=b - from].reverse();
    };
    turn(row, first, last);
    let mut start = first;
    for i in first..=last {
        if is_matra(&row.pieces[i]) {
            turn(row, start, i);
            start = i + 1;
        }
    }
}
/// What changed places is one cluster with what it went over. (`order`: where each was.)
fn join_clusters(
    row: &mut Row,
    order: &[usize],
    is_old: bool,
    from: usize,
    base: usize,
    to: usize,
) {
    if is_old || to - from > 127 {
        row.merge(base, to);
        return;
    }
    let mut is_done = vec![false; to - from];
    for i in base..to {
        if is_done[i - from] {
            continue;
        }
        let (mut least, mut most) = (i, i);
        let mut at = order[i - from];
        while at != i && !is_done[at - from] {
            (least, most) = (least.min(at), most.max(at));
            is_done[at - from] = true;
            at = order[at - from];
        }
        row.merge(least.max(base), most + 1);
    }
}

/// After the forms were made: signs to the left of what there is now, and the first `r` to its place.
fn last_order(ways: Ways, row: &mut Row, plan: &Plan, from: usize, to: usize, virama: Option<u16>) {
    let [before, initial] = [b"pref", b"init"].map(|name| plan.bits(name));
    let is_malayalam = ways.name == *b"Mlym";
    let has_no_half = is_malayalam || ways.name == *b"Taml";
    // A virama that came out of a ligature again is one.
    for piece in &mut row.pieces[from..to] {
        let is_both = piece.props & (LIGATED | MULTIPLIED) == LIGATED | MULTIPLIED;
        if Some(piece.glyph) == virama && is_both {
            piece.part = sign::H;
            piece.props &= !(LIGATED | MULTIPLIED);
        }
    }
    let is_virama = |piece: &Piece| is_now(piece, sign::H);

    // Where the base is now.
    let mut is_before = before != 0;
    let found = (from..to).find(|i| row.pieces[*i].place >= place::BASE);
    let mut base = found.unwrap_or(to);
    if found.is_some() {
        if is_before {
            let its = (base + 1..to).find(|i| row.pieces[*i].mask & before != 0);
            let is_made = |piece: &Piece| piece.props & SWAPPED != 0 && is_one(piece);
            if let Some(i) = its.filter(|i| !is_made(&row.pieces[*i])) {
                // It did not get a form for going before the base: it is the base.
                base = i;
                while base < to && is_virama(&row.pieces[base]) {
                    base += 1;
                }
                if base < to {
                    row.pieces[base].place = place::BASE;
                }
                is_before = false;
            }
        }
        if is_malayalam {
            // Consonants under it that did not get a form for that are the base in turn.
            let mut i = base + 1;
            while i < to {
                while i < to && is_joiner(&row.pieces[i]) {
                    i += 1;
                }
                if i == to || !is_virama(&row.pieces[i]) {
                    break;
                }
                i += 1;
                while i < to && is_joiner(&row.pieces[i]) {
                    i += 1;
                }
                if i < to && is_base(&row.pieces[i]) && row.pieces[i].place == place::BELOW {
                    base = i;
                    row.pieces[i].place = place::BASE;
                }
                i += 1;
            }
        }
        if from < base && base < to && row.pieces[base].place > place::BASE {
            base -= 1;
        }
    }
    if base == to && from < base && is_now(&row.pieces[base - 1], sign::ZWJ) {
        base -= 1;
    }
    while from < base
        && base < to
        && (is_now(&row.pieces[base], sign::N) || is_virama(&row.pieces[base]))
    {
        base -= 1;
    }

    // Vowels' signs to the left go up to the last half of a letter.
    if from + 1 < to && from < base {
        let mut new = if base == to { base - 2 } else { base - 1 };
        if !has_no_half {
            loop {
                let ends = |i: &usize| {
                    let piece = &row.pieces[*i];
                    piece.props & LIGATED == 0 && (is_matra(piece) || piece.part == sign::H)
                };
                new = (from + 1..=new).rev().find(ends).unwrap_or(from);
                let piece = &row.pieces[new];
                if !is_virama(piece) || piece.place == place::BEFORE_MATRA {
                    new = from;
                } else if new + 1 < to && row.pieces[new + 1].part == sign::ZWJ && new > from {
                    // (Not that one: a joiner keeps it with what follows.)
                    new -= 1;
                    continue;
                }
                break;
            }
        }
        if from < new && row.pieces[new].place != place::BEFORE_MATRA {
            for i in (from + 1..=new).rev() {
                if row.pieces[i - 1].place == place::BEFORE_MATRA {
                    let old = i - 1;
                    if old < base && base <= new {
                        base -= 1;
                    }
                    row.pieces[old..=new].rotate_left(1);
                    row.merge(new, to.min(base + 1));
                    new -= 1;
                }
            }
        } else if let Some(i) = (from..base).find(|i| row.pieces[*i].place == place::BEFORE_MATRA) {
            row.merge(i, to.min(base + 1));
        }
    }

    // The first `r`.
    let first = &row.pieces[from];
    if from + 1 < to && first.place == place::REPH && (first.part == sign::Repha) != is_one(first) {
        let new = reph_place(ways, row, from, base, to);
        row.merge(from, new + 1);
        row.pieces[from..=new].rotate_left(1);
        if from < base && base <= new {
            base -= 1;
        }
    }

    // What goes before the base although it is read after it.
    if is_before && base + 1 < to {
        let its = (base + 1..to).find(|i| row.pieces[*i].mask & before != 0);
        if let Some(old) = its.filter(|i| is_one(&row.pieces[*i])) {
            let mut new = base;
            if !has_no_half {
                let ends = |piece: &Piece| {
                    piece.props & LIGATED == 0 && (is_matra(piece) || piece.part == sign::H)
                };
                while new > from && !ends(&row.pieces[new - 1]) {
                    new -= 1;
                }
            }
            if new > from
                && is_virama(&row.pieces[new - 1])
                && new < to
                && is_joiner(&row.pieces[new])
            {
                new += 1;
            }
            row.merge(new, old + 1);
            row.pieces[new..=old].rotate_right(1);
        }
    }

    // A sign to the left at the beginning of a word has a form of its own.
    if row.pieces[from].place == place::BEFORE_MATRA {
        let before = from
            .checked_sub(1)
            .map(|i| crate::signs::sign(row.pieces[i].c));
        let goes_on = before.is_some_and(|its| its.is_letter() || its.is_mark() || its.is_told());
        if !goes_on {
            row.pieces[from].mask |= initial;
        }
    }
}
fn reph_place(ways: Ways, row: &Row, from: usize, base: usize, to: usize) -> usize {
    let is_virama = |i: &usize| is_now(&row.pieces[*i], sign::H);
    // Behind the first virama that is left, and the joiner after it.
    let after_virama = || {
        let its = (from + 1..base).find(is_virama)?;
        let is_joined = its + 1 < base && is_joiner(&row.pieces[its + 1]);
        Some(its + usize::from(is_joined))
    };
    if let Some(its) = after_virama() {
        return its;
    }
    let up_to = |ends: &dyn Fn(u8) -> bool| {
        let its = (base + 1..to)
            .take_while(|i| !ends(row.pieces[*i].place))
            .last();
        its.unwrap_or(base)
    };
    if ways.reph == Reph::AfterMain && base < to {
        return up_to(&|its| its > place::AFTER_MAIN);
    }
    if ways.reph == Reph::AfterSub && base < to {
        return up_to(&|its| matches!(its, place::POST | place::AFTER_POST | place::MODIFIER));
    }
    // At the end, before what is over the whole syllable.
    let is_last = |i: &usize| row.pieces[*i].place != place::MODIFIER;
    let mut new = (from + 1..to).rev().find(is_last).unwrap_or(from);
    if is_virama(&new) {
        // A virama at the end belongs to the consonant: the `r` goes before the signs of vowels.
        let matras = row.pieces.get(base + 1..new).unwrap_or_default();
        new -= matras.iter().filter(|piece| is_matra(piece)).count();
    }
    new
}
