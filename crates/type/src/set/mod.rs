//! Text set in a typeface: letters become the glyphs that its rules make of them, and each goes where it belongs.
//! What Unicode and OpenType ask of whoever does this is followed for every script; nothing outside of this crate
//! is needed for it.

mod apple;
mod compose;
mod place;
mod plan;
mod row;
mod rules;
#[doc(hidden)]
pub mod scripts;
mod swap;
mod tables;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::{is, Piece, Row, BASE, MARK};
use crate::set::rules::{Lookups, Rules};
use crate::set::scripts::{Manner, Zero};
use crate::set::tables::Sorts;
use crate::signs::{self, Script};
use crate::Face;

/// One glyph of a set text, in the typeface's own units.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Set {
    pub glyph: u16,
    /// Where the letter it belongs to begins in the text.
    pub cluster: usize,
    pub advance: i32,
    pub dx: i32,
    /// Up is up.
    pub dy: i32,
}

/// What is kept of the rules of a typeface.
#[derive(Default)]
pub struct Kept {
    lookups: [OnceLock<Lookups>; 2],
    plans: Mutex<HashMap<(Script, bool), Arc<Way>>>,
    /// What each glyph is to the rules, and the glyphs of the letters that are written most.
    props: OnceLock<Box<[u16]>>,
    quick: OnceLock<Box<[Option<u16>; QUICK]>>,
}
impl Kept {
    pub(crate) fn quick(&self, look: impl Fn(char) -> Option<u16>) -> &[Option<u16>; QUICK] {
        self.quick.get_or_init(|| {
            Box::new(std::array::from_fn(|c| {
                char::from_u32(c as u32).and_then(&look)
            }))
        })
    }
}
/// Latin, with what the languages of Europe add to it.
const QUICK: usize = 0x180;
/// How a script is set in this typeface.
struct Way {
    plan: Plan,
    manner: Manner,
    /// The glyphs are swapped as Apple writes it.
    is_apples: bool,
    /// What there is of Apple's older distances, if they are what counts.
    older: Option<apple::Older>,
    /// The distances of `kern` count, as others write it.
    kerns: bool,
    places: Places,
    zero: Zero,
}
/// By which rules glyphs are placed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Places {
    /// `GPOS`.
    Rules,
    /// Apple's.
    Apples,
    /// There are none.
    Not,
}

impl Face {
    /// The glyphs of a text of one script, from left to right as they stand. `is_first`, `is_last`: whether it
    /// begins or ends a text.
    pub fn set(&self, text: &str, is_first: bool) -> Vec<Set> {
        let mut pieces = Vec::with_capacity(text.len());
        pieces.extend(text.char_indices().map(|(at, c)| Piece::new(c, at as u32)));
        let mut row = Row {
            pieces,
            work: 16384.max(64 * text.len() as i64) * 16,
            most: 1024.max(64 * text.len()),
            ..Row::default()
        };
        if row.len() == 0 {
            return Vec::new();
        }
        let script = Script::of(text.chars());
        row.from_right = script.is_from_right();
        let way = self.way(script, row.from_right);
        one_letter(&mut row);
        if is_first && row.pieces[0].has(is::MARK) && self.glyph('\u{25cc}').is_some() {
            // A mark alone stands on a circle of dots.
            let mut circle = Piece::new('\u{25cc}', row.pieces[0].cluster);
            circle.is |= row.pieces[0].is & is::CONTINUED;
            row.pieces.insert(0, circle);
        }
        for piece in &mut row.pieces {
            piece.mask = way.plan.mask;
        }
        let letters = row.letters();
        for [from, to] in letters {
            row.merge(from, to);
        }
        self.swap(&mut row, &way);
        self.place(&mut row, &way);
        self.hide(&mut row);
        if row.from_right {
            row.pieces.reverse();
        }
        let set = |piece: &Piece| Set {
            glyph: piece.glyph,
            cluster: piece.cluster as usize,
            advance: piece.advance,
            dx: piece.dx,
            dy: piece.dy,
        };
        row.pieces.iter().map(set).collect()
    }
    fn way(&self, script: Script, from_right: bool) -> Arc<Way> {
        let mut plans = self.kept.plans.lock().unwrap_or_else(|e| e.into_inner());
        let way = plans.entry((script, from_right));
        way.or_insert_with(|| Arc::new(self.new_way(script, from_right)))
            .clone()
    }
    fn new_way(&self, script: Script, from_right: bool) -> Way {
        let tables = [self.table(b"GSUB"), self.table(b"GPOS")];
        let names = plan::names(script.name());
        let own = Manner::of(script, plan::script(tables[0], &names));
        // (Apple's rules see to a script's ways by themselves.)
        let is_apples = self.table(b"morx").is_some();
        let manner = if is_apples && own != Manner::Plain {
            Manner::Bare
        } else {
            own
        };
        let mut wishes = Wishes::default();
        wishes.enable(b"rvrn", 0);
        wishes.pause(Pause::Nothing);
        for name in if from_right {
            [b"rtla", b"rtlm"]
        } else {
            [b"ltra", b"ltrm"]
        } {
            let ask = if name == b"rtlm" { 0 } else { ask::ALL };
            wishes.add(name, ask, 1);
        }
        for name in [b"frac", b"numr", b"dnom"] {
            wishes.add(name, 0, 1);
        }
        manner.wish(&mut wishes, |name| {
            let has = |table: Option<&[u8]>| {
                Plan::new([table, None], &names, only(name)).has(name, false)
            };
            has(tables[0])
        });
        for name in [b"abvm", b"blwm", b"ccmp", b"locl", b"rlig"] {
            wishes.enable(name, 0);
        }
        for name in [b"mark", b"mkmk"] {
            wishes.enable(name, ask::JOINERS | ask::NON_JOINERS);
        }
        for name in [b"calt", b"clig", b"curs", b"dist", b"liga", b"rclt"] {
            wishes.enable(name, 0);
        }
        wishes.enable(b"kern", ask::ELSE);
        manner.wish_last(&mut wishes);
        let plan = Plan::new(tables, &names, wishes);
        // (Hebrew placements that were not made for Hebrew are none.)
        let is_its = manner
            .places_as()
            .is_none_or(|name| plan.script[1] == Some(name));
        let has_places = tables[1].is_some() && is_its;
        let has_swaps = !is_apples && tables[0].is_some();
        let places = if self.table(b"kerx").is_some() && !(has_places && has_swaps) {
            Places::Apples
        } else if has_places {
            Places::Rules
        } else {
            Places::Not
        };
        let has_none = places == Places::Not || places == Places::Rules && !plan.has(b"kern", true);
        let older = self.table(b"kern").filter(|_| has_none);
        let older = older.and_then(apple::look_older);
        Way {
            zero: if places == Places::Apples || older.is_some_and(|its| its.has_machine) {
                Zero::Not
            } else {
                own.zero()
            },
            plan,
            manner,
            is_apples,
            kerns: has_none && older.is_none() && manner.is_plain(),
            older,
            places,
        }
    }
    pub(crate) fn rules(&self, is_place: bool) -> Option<Rules<'_>> {
        let table = self.table(if is_place { b"GPOS" } else { b"GSUB" })?;
        let lookups =
            self.kept.lookups[usize::from(is_place)].get_or_init(|| rules::lookups(Some(table)));
        Some(Rules::new(table, is_place, lookups, self.many()))
    }
    /// See [`Sorts::props`]. (Of a typeface of very many glyphs few are ever used: there they are looked up.)
    fn props(&self, sorts: Sorts<'_>) -> &[u16] {
        self.kept.props.get_or_init(|| {
            let many = if self.many() <= 8192 { self.many() } else { 0 };
            (0..many).map(|glyph| sorts.props(glyph)).collect()
        })
    }
    fn swap(&self, row: &mut Row, way: &Way) {
        way.manner.before(row, self, &way.plan);
        if row.from_right {
            // What opens a bracket looks to the other side.
            let mask = way.plan.bits(b"rtlm");
            for piece in &mut row.pieces {
                match signs::mirrored(piece.c).filter(|other| self.glyph(*other).is_some()) {
                    Some(other) => piece.c = other,
                    None => piece.mask |= mask,
                }
            }
        }
        if way.manner.is_composed() {
            compose::compose(row, self, &way.manner.ways(&way.plan));
        } else {
            for piece in &mut row.pieces {
                piece.glyph = self.glyph(piece.c).unwrap_or(0);
            }
        }
        fractions(row, &way.plan);
        way.manner.masks(row, &way.plan);
        let sorts = Sorts::read(self.table(b"GDEF"));
        let props = self.props(sorts);
        for piece in &mut row.pieces {
            // Where the typeface does not say what is a mark, Unicode does.
            piece.props = match sorts.are_known() {
                true => match props.get(usize::from(piece.glyph)) {
                    Some(props) => *props,
                    None => sorts.props(piece.glyph),
                },
                false if piece.has(is::MARK_ON) && !piece.has(is::UNSEEN) => MARK,
                false => BASE,
            };
        }
        if way.is_apples {
            apple::swap(row, self.table(b"morx").unwrap_or_default(), sorts);
            return;
        }
        let rules = self.rules(false);
        for (hows, pause) in &way.plan.swaps {
            if let Some(rules) = rules {
                for how in hows {
                    rules::apply(row, rules, sorts, *how);
                }
            }
            if let Pause::Step(step) = pause {
                way.manner.step(*step, row, self, &way.plan);
            }
        }
    }
    fn place(&self, row: &mut Row, way: &Way) {
        for piece in &mut row.pieces {
            (piece.advance, piece.dx, piece.dy) = (self.advance(piece.glyph) as i32, 0, 0);
        }
        compose::widen(row, self);
        let is_free = way.places == Places::Not;
        let goes_across = way.older.is_some_and(|its| its.goes_across);
        let hangs_over = is_free && !row.from_right && !way.is_apples && !goes_across;
        if way.zero == Zero::Early {
            flatten(row, hangs_over);
        }
        if way.places == Places::Apples {
            let table = self.table(b"kerx").unwrap_or_default();
            apple::place(
                row,
                table,
                self.table(b"ankr"),
                way.plan.whole_mask(b"kern"),
            );
        }
        if way.places == Places::Rules {
            let sorts = Sorts::read(self.table(b"GDEF"));
            if let Some(rules) = self.rules(true) {
                for how in &way.plan.places {
                    rules::apply(row, rules, sorts, *how);
                }
            }
        }
        let kern = self.table(b"kern").unwrap_or_default();
        if way.older.is_some() {
            apple::place_older(row, kern, way.plan.whole_mask(b"kern"));
        } else if way.kerns {
            scripts::kern(row, kern, way.plan.whole_mask(b"kern"));
        }
        if way.zero == Zero::Late {
            flatten(row, hangs_over);
        }
        for piece in row.pieces.iter_mut().filter(|piece| piece.is_unseen()) {
            (piece.advance, piece.dx) = (0, 0);
        }
        place::settle(row);
        if is_free && way.manner.is_plain() && !goes_across {
            scripts::marks(row, self);
        }
    }
    /// What is not to be seen becomes a space without a width.
    fn hide(&self, row: &mut Row) {
        let space = self.glyph(' ');
        for piece in row.pieces.iter_mut().filter(|piece| piece.is_unseen()) {
            piece.glyph = space.unwrap_or(0);
        }
        if space.is_none() {
            for at in (0..row.len()).rev() {
                if row.pieces[at].is_unseen() {
                    row.delete(at);
                }
            }
        }
    }
}
/// The wish for one feature alone, to ask whether it is there.
fn only(name: &[u8; 4]) -> Wishes {
    let mut wishes = Wishes::default();
    wishes.enable(name, 0);
    wishes
}
/// Signs that go on with the letter before them although they are no marks: skins, families, flags.
fn one_letter(row: &mut Row) {
    let mut is_open_flag = false;
    for at in 0..row.len() {
        let c = row.pieces[at].c;
        let v = c as u32;
        let is_flag = matches!(v, 0x1f1e6..=0x1f1ff);
        let goes_on = match v {
            ..0x80 => false,
            0x1f3fb..=0x1f3ff | 0xff9e..=0xff9f | 0xe0020..=0xe007f | 0x200d => true,
            _ if is_flag => is_open_flag,
            _ => at > 0 && row.pieces[at - 1].c == '\u{200d}' && signs::sign(c).is_picture(),
        };
        is_open_flag = is_flag && !goes_on;
        if goes_on {
            row.pieces[at].is |= is::CONTINUED;
        }
    }
}
/// Digits on both sides of a fraction's stroke.
fn fractions(row: &mut Row, plan: &Plan) {
    let [whole, above, below] = [b"frac", b"numr", b"dnom"].map(|name| plan.bits(name));
    if whole == 0 && (above == 0 || below == 0) {
        return;
    }
    let (first, second) = if row.from_right {
        (below, above)
    } else {
        (above, below)
    };
    let mut at = 0;
    while at < row.len() {
        if row.pieces[at].c != '\u{2044}' {
            at += 1;
            continue;
        }
        let is_digit = |piece: &&Piece| piece.has(is::DIGIT);
        let from = at - row.pieces[..at].iter().rev().take_while(is_digit).count();
        let to = at + 1 + row.pieces[at + 1..].iter().take_while(is_digit).count();
        if from < at && to > at + 1 {
            for (i, piece) in row.pieces.iter_mut().enumerate().take(to).skip(from) {
                piece.mask |= whole
                    | match i.cmp(&at) {
                        std::cmp::Ordering::Less => first,
                        std::cmp::Ordering::Equal => 0,
                        std::cmp::Ordering::Greater => second,
                    };
            }
        }
        at = to;
    }
}
/// Marks take no room of their own.
fn flatten(row: &mut Row, hangs_over: bool) {
    for piece in row.pieces.iter_mut().filter(|piece| piece.is_mark_glyph()) {
        if hangs_over {
            piece.dx -= piece.advance;
        }
        piece.advance = 0;
    }
}
