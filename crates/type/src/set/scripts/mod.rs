//! What scripts want of their own.

mod burmese;
mod circles;
mod grammar;
mod indic;
mod joined;
mod khmer;
mod korean;
pub mod parts;
mod thai;
mod universal;

use crate::file::Numbers;
use crate::set::compose::{self, Ways};
use crate::set::plan::{ask, Pause, Plan, Wishes};
use crate::set::row::Row;
use crate::signs::Script;
use crate::Face;

/// When marks lose their width.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zero {
    Not,
    Early,
    Late,
}
/// How a script is set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Manner {
    Plain,
    /// As its letters stand: all else is somebody else's.
    Bare,
    /// Arabic and Syriac: letters join.
    Joined {
        is_arabic: bool,
    },
    Hebrew,
    Korean,
    Thai,
    Indic(indic::Ways),
    Khmer,
    Burmese,
    /// All others that are written in syllables; in some of them letters join.
    Universal {
        joins: bool,
    },
}
/// These are.
const SYLLABIC: &[u8] = b"TibtMongSinhBuhdHanoTglgTagbLimbTaleBugiKharSyloTfngBaliNkooPhagChamKaliLepcRjngSaurSund\
EgypJavaKthiMteiLanaTavtBatkBrahMandCakmPlrdShrdTakrDuplGranKhojSindMahjManiModiHmngPhlpSiddTirhAhomMultAdlmBhks\
MarcNewaGonmSoyoZanbDogrGongRohgMakaMedfSogoSogdElymNandHmnpWchoChrsDiakKitsYeziCpmnOugrTnsaTotoVithKawiNagmGara\
GukhKraiOnaoSunuTodrTutgBerfSidtTayoTols";
const JOINING: &[u8] = b"AdlmChrsRohgMandManiMongNkooOugrPhagPhlpSogd";
fn is_in(names: &[u8], name: [u8; 4]) -> bool {
    names.chunks_exact(4).any(|its| its == name)
}
impl Manner {
    /// `its`: the script under which the typeface has its rules.
    pub fn of(script: Script, its: Option<[u8; 4]>) -> Self {
        // (One without any script has none that is wrong.)
        let is_its = !matches!(its.as_ref().map(|its| &its[..]), Some(b"DFLT" | b"latn"));
        let ends = its.map(|its| its[3]);
        match &script.name() {
            b"Arab" => Self::Joined { is_arabic: true },
            b"Syrc" if its != Some(*b"DFLT") => Self::Joined { is_arabic: false },
            b"Hebr" => Self::Hebrew,
            b"Hang" => Self::Korean,
            b"Thai" | b"Laoo" => Self::Thai,
            b"Khmr" => Self::Khmer,
            b"Mymr" if is_its && its != Some(*b"mymr") => Self::Burmese,
            b"Beng" | b"Deva" | b"Gujr" | b"Guru" | b"Knda" | b"Mlym" | b"Orya" | b"Taml"
            | b"Telu"
                if is_its =>
            {
                match ends {
                    Some(b'3') => Self::Universal { joins: false },
                    _ => Self::Indic(indic::ways(script.name(), its)),
                }
            }
            name if is_its && is_in(SYLLABIC, *name) => Self::Universal {
                joins: is_in(JOINING, *name),
            },
            _ => Self::Plain,
        }
    }
    /// What it asks of the typeface before what all scripts ask for.
    pub fn wish(self, wishes: &mut Wishes, has: impl Fn(&[u8; 4]) -> bool) {
        match self {
            Self::Joined { is_arabic } => joined::wish(wishes, is_arabic, has(b"rclt")),
            Self::Korean => korean::wish(wishes),
            Self::Indic(_) => indic::wish(wishes),
            Self::Khmer => khmer::wish(wishes),
            Self::Burmese => burmese::wish(wishes),
            Self::Universal { .. } => universal::wish(wishes),
            _ => {}
        }
    }
    pub fn wish_last(self, wishes: &mut Wishes) {
        match self {
            // (Single letters are kept away from it: see `korean::masks`.)
            Self::Korean => wishes.add(b"calt", 0, 1),
            Self::Indic(_) => indic::wish_last(wishes),
            Self::Khmer => khmer::wish_last(wishes),
            _ => {}
        }
    }
    /// Placements that were not made for this script are left alone.
    pub fn places_as(self) -> Option<[u8; 4]> {
        (self == Self::Hebrew).then_some(*b"hebr")
    }
    pub fn before(self, row: &mut Row, face: &Face, plan: &Plan) {
        match self {
            Self::Korean => korean::before(row, face, plan),
            Self::Thai => thai::before(row),
            Self::Indic(_) | Self::Universal { .. } => circles::between(row),
            _ => {}
        }
    }
    pub fn is_composed(self) -> bool {
        self != Self::Korean
    }
    pub fn ways(self, plan: &Plan) -> Ways {
        let has_places = plan.has(b"mark", true);
        Ways {
            parts: match self {
                Self::Indic(_) => indic::parts,
                Self::Khmer => khmer::parts,
                _ => compose::parts,
            },
            whole: match self {
                Self::Hebrew if !has_places => joined::hebrew_whole,
                Self::Indic(_) => indic::whole,
                Self::Khmer | Self::Universal { .. } => whole_letter,
                _ => compose::whole,
            },
            is_quick: !self.is_in_syllables(),
            reorder: match self {
                Self::Hebrew => Some(joined::hebrew_order),
                Self::Joined { is_arabic: true } => Some(joined::arabic_order),
                _ => None,
            },
        }
    }
    pub fn masks(self, row: &mut Row, plan: &Plan) {
        match self {
            Self::Joined { .. } => joined::masks(row, plan),
            Self::Korean => korean::masks(row, plan),
            Self::Indic(_) | Self::Khmer | Self::Burmese => indic::masks(row),
            Self::Universal { joins } => {
                if joins {
                    joined::masks(row, plan);
                }
                universal::masks(row);
            }
            _ => {}
        }
    }
    pub fn step(self, step: u8, row: &mut Row, face: &Face, plan: &Plan) {
        match self {
            Self::Joined { .. } => joined::without_rules(row, face, plan),
            Self::Indic(ways) => indic::step(step, ways, row, face, plan),
            Self::Khmer => khmer::step(step, row, face, plan),
            Self::Burmese => burmese::step(step, row, face),
            Self::Universal { joins } => universal::step(step, joins, row, face, plan),
            _ => {}
        }
    }
    pub fn zero(self) -> Zero {
        match self {
            Self::Bare | Self::Korean | Self::Indic(_) | Self::Khmer => Zero::Not,
            Self::Burmese | Self::Universal { .. } => Zero::Early,
            _ => Zero::Late,
        }
    }
    /// Its signs change places, and rules may want them apart.
    fn is_in_syllables(self) -> bool {
        matches!(
            self,
            Self::Indic(_) | Self::Khmer | Self::Burmese | Self::Universal { .. }
        )
    }
    /// One whose marks and distances are seen to where the typeface says nothing.
    pub fn is_plain(self) -> bool {
        !matches!(self, Self::Bare | Self::Korean | Self::Thai) && !self.is_in_syllables()
    }
}
/// Only letters are put together, not signs that stand beside them.
fn whole_letter(a: char, b: char) -> Option<char> {
    if crate::signs::sign(a).is_mark() {
        return None;
    }
    compose::whole(a, b)
}

/// Distances between pairs, as older typefaces write them (`kern`). (Apple's are in `apple.rs`.)
pub fn kern(row: &mut Row, table: &[u8], mask: u32) {
    let (many, mut at) = (table.u16(2).unwrap_or(0), 4);
    for _ in 0..many.min(64) {
        let Some(part) = table.from(at) else { return };
        let (Some(long), Some(flags)) = (part.u16(2), part.u16(4)) else {
            return;
        };
        // (Upright text, and least distances, are of no use here.)
        let kind = flags >> 8;
        let pairs = part.from(6).filter(|_| flags & 7 == 1);
        let of = |a: u16, b: u16| -> Option<i16> {
            let pairs = pairs?;
            match kind {
                0 => {
                    let key = u32::from(a) << 16 | u32::from(b);
                    let many = usize::from(pairs.u16(0)?);
                    let its = |i: usize| pairs.u32(8 + 6 * i);
                    let i = crate::letters::first(many, |i| its(i).is_some_and(|its| its >= key))?;
                    (its(i)? == key).then(|| pairs.i16(12 + 6 * i))?
                }
                2 => {
                    // Sorts of glyphs, each written as how far into the table its row is.
                    let sort = |at: usize, glyph: u16| {
                        let sorts = part.from(at)?;
                        let i = glyph
                            .checked_sub(sorts.u16(0)?)
                            .filter(|i| *i < sorts.u16(2).unwrap_or(0));
                        i.map_or(Some(0), |i| sorts.u16(4 + 2 * usize::from(i)))
                    };
                    let left = usize::from(sort(pairs.u16(2)?.into(), a)?);
                    let right = usize::from(sort(pairs.u16(4)?.into(), b)?);
                    part.i16(left.max(pairs.u16(6)?.into()) + right)
                }
                _ => None,
            }
        };
        let mut last: Option<usize> = None;
        for i in 0..row.len() {
            let piece = row.pieces[i];
            if piece.is_mark_glyph() || piece.is_unseen() {
                continue;
            }
            let before = last.replace(i).filter(|_| piece.mask & mask != 0);
            let Some(before) = before else { continue };
            // (As they stand.)
            let (left, right) = if row.from_right {
                (i, before)
            } else {
                (before, i)
            };
            let by = of(row.pieces[left].glyph, row.pieces[right].glyph);
            let by = i32::from(by.unwrap_or(0));
            let half = by >> 1;
            row.pieces[left].advance += half;
            row.pieces[right].advance += by - half;
            row.pieces[right].dx += by - half;
        }
        let long = long as usize;
        // (One that is longer than its length can say is the last one.)
        at = if long == 0 { table.len() } else { at + long };
    }
}

/// Marks of a typeface that does not say where they go: over the middle of their letter, or under it.
pub fn marks(row: &mut Row, face: &Face) {
    use crate::outline::around;
    let box_of = |glyph: u16| {
        let outline = face.outline(glyph)?;
        around(outline.points.iter().map(|p| (p.x, p.y)))
    };
    let gap = (face.units() / 16.) as i32;
    let letters = row.letters();
    for [from, to] in letters {
        if to < from + 2 {
            continue;
        }
        let Some([left, bottom, right, top]) = box_of(row.pieces[from].glyph) else {
            continue;
        };
        let (mut low, mut high) = (bottom as i32, top as i32);
        let width = row.pieces[from].advance;
        let mut gone = if row.from_right { 0 } else { -width };
        for piece in &mut row.pieces[from + 1..to] {
            if piece.class == 0 {
                gone -= piece.advance;
                continue;
            }
            let Some([l, b, r, t]) = box_of(piece.glyph).map(|its| its.map(|v| v as i32)) else {
                continue;
            };
            let is_below =
                matches!(piece.class, 3..=26 | 30 | 33 | 129..=132 | 200..=204 | 218..=222 | 240);
            let dy = if is_below {
                let dy = low - gap - t;
                low = b + dy;
                dy
            } else {
                let dy = high + gap - b;
                high = t + dy;
                dy
            };
            piece.dx = gone + (left as i32 + right as i32) / 2 - (l + r) / 2;
            piece.dy = dy;
            piece.advance = 0;
        }
    }
}

const JOINERS: u8 = ask::JOINERS;
const BOTH: u8 = ask::JOINERS | ask::NON_JOINERS;
const NOTHING: Pause = Pause::Nothing;
