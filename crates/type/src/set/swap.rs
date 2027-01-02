//! Glyphs that become others (`GSUB`).

use crate::file::Numbers;
use crate::set::row::{is, BASE, LIGATED, LIGATURE, MARK, MULTIPLIED};
use crate::set::rules::{Found, Part, Work};
use crate::set::tables::covered;

pub fn apply(work: &mut Work, kind: u16, part: &[u8], its: &Part) -> Option<()> {
    let glyph = work.piece().glyph;
    let at = its.place(part, glyph)?;
    match kind {
        1 => {
            let glyph = match part.u16(0)? {
                1 => glyph.wrapping_add(part.u16(4)?),
                _ => (at < part.u16(4)?.into()).then(|| part.u16(6 + 2 * at))??,
            };
            work.become_glyph(glyph, 0, 0);
            work.at += 1;
        }
        2 => many(work, part.to16(6 + 2 * at)?)?,
        3 => {
            let set = part.to16(6 + 2 * at)?;
            // Which of them is what the feature is set to, beginning with one.
            let its = (work.piece().mask & work.how.mask) >> work.how.mask.trailing_zeros();
            let which = its
                .checked_sub(1)
                .filter(|i| *i < set.u16(0).unwrap_or(0).into())?;
            work.become_glyph(set.u16(2 + 2 * which as usize)?, 0, 0);
            work.at += 1;
        }
        4 => {
            let set = part.to16(6 + 2 * at)?;
            // There can be hundreds of them for a letter, and most ask for another one next to it than is there.
            let second = work.second();
            return (0..usize::from(set.u16(0)?)).find_map(|i| {
                let rule = set.to16(2 + 2 * i)?;
                let many = usize::from(rule.u16(2)?);
                if many > 1 && second.is_some_and(|glyph| rule.u16(4) != Some(glyph)) {
                    return None;
                }
                if many == 1 {
                    work.become_glyph(rule.u16(0)?, 0, 0);
                    work.at += 1;
                    return Some(());
                }
                let found =
                    work.these(many, |i, piece| rule.u16(2 + 2 * i) == Some(piece.glyph))?;
                ligate(work, &found, rule.u16(0)?);
                Some(())
            });
        }
        8 => {
            let before = part.from(4)?;
            let after = before.from(2 + 2 * usize::from(before.u16(0)?))?;
            let others = after.from(2 + 2 * usize::from(after.u16(0)?))?;
            let is_in = |row: &[u8], i: usize, glyph: u16| {
                let set = row.u16(2 + 2 * i).and_then(|at| part.from(at.into()));
                set.is_some_and(|set| covered(set, glyph).is_some())
            };
            let mut here = work.at;
            for i in 0..before.u16(0)?.into() {
                here = work.next(here, true, true, work.flags, |piece| {
                    is_in(before, i, piece.glyph)
                })?;
            }
            let mut here = work.at;
            for i in 0..after.u16(0)?.into() {
                here = work.next(here, false, true, work.flags, |piece| {
                    is_in(after, i, piece.glyph)
                })?;
            }
            let glyph = (at < others.u16(0)?.into()).then(|| others.u16(2 + 2 * at))??;
            work.become_glyph(glyph, 0, 0);
        }
        _ => return None,
    }
    Some(())
}
/// One glyph becomes several, or none.
fn many(work: &mut Work, rule: &[u8]) -> Option<()> {
    let many = usize::from(rule.u16(0)?);
    match many {
        0 => {
            work.row.delete(work.at);
            return Some(());
        }
        1 => {
            work.become_glyph(rule.u16(2)?, 0, 0);
            work.at += 1;
            return Some(());
        }
        _ => rule.u16(2 * many)?,
    };
    let first = *work.piece();
    // (What stood for several letters is a letter now.)
    let guess = if first.props & LIGATURE != 0 { BASE } else { 0 };
    let more = many - 1;
    if work.row.len() + more > work.row.most {
        return None;
    }
    work.row.work -= more as i64;
    let at = work.at;
    work.row
        .pieces
        .splice(at..at, std::iter::repeat_n(first, more));
    for i in 0..many {
        work.at = at + i;
        if first.lig_id() == 0 {
            work.row.pieces[at + i].be_part(0, i.min(15) as u8);
        }
        work.become_glyph(rule.u16(2 + 2 * i)?, guess, MULTIPLIED);
    }
    work.at = at + many;
    Some(())
}
/// Several glyphs become one. Marks between them, and after them, remember which part they stand on.
pub fn ligate(work: &mut Work, found: &Found, glyph: u16) {
    let (at, many) = (&found.at[..found.many], found.many);
    let is_mark = |i: &usize| work.row.pieces[*i].props & MARK != 0;
    let first = work.row.pieces[at[0]];
    let are_marks = at[1..].iter().all(is_mark);
    let is_base = first.props & BASE != 0 && are_marks;
    let is_mark = first.props & MARK != 0 && are_marks;
    let is_ligature = !is_base && !is_mark;
    work.row.merge(at[0], at[many - 1] + 1);
    let id = if is_ligature {
        work.row.new_ligature()
    } else {
        0
    };
    let (mut last_id, mut last_parts) = (first.lig_id(), first.lig_parts());
    let mut parts = last_parts;
    if is_ligature {
        let piece = &mut work.row.pieces[at[0]];
        piece.be_ligature(id, found.parts);
        if piece.has(is::MARK_ON) {
            // It is no mark any more.
            piece.is = piece.is & !(is::MARK_ON | is::MARK) | is::LETTER;
        }
    }
    work.at = at[0];
    work.become_glyph(glyph, if is_ligature { LIGATURE } else { 0 }, LIGATED);
    let on = |its: u8, parts: u8, last_parts: u8| {
        let its = if its == 0 { last_parts } else { its };
        parts - last_parts + its.min(last_parts)
    };
    // (Each that goes away moves the ones after it.)
    for (gone, i) in at[1..].iter().enumerate() {
        let to = i - gone;
        for piece in &mut work.row.pieces[work.at + 1..to] {
            if is_ligature {
                let part = on(piece.lig_part(), parts, last_parts);
                piece.be_part(id, part);
            }
        }
        let piece = work.row.pieces[to];
        (last_id, last_parts) = (piece.lig_id(), piece.lig_parts());
        parts = parts.saturating_add(last_parts);
        work.row.pieces.remove(to);
        work.at = to - 1;
    }
    work.at += 1;
    if !is_mark && last_id != 0 {
        for piece in &mut work.row.pieces[work.at..] {
            if piece.lig_id() != last_id || piece.lig_part() == 0 {
                break;
            }
            let part = on(piece.lig_part(), parts, last_parts);
            piece.be_part(id, part);
        }
    }
}
