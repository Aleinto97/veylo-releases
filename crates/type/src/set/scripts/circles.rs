//! Circles of dots, for signs with nothing to stand on, and for vowels that would look like another one.

use crate::set::row::{is, Piece, Row};
use crate::Face;

/// Puts a circle before what no grammar accepts. `kind`: the kind of such syllables; `what`: what the circle is
/// itself, and where it goes; `first`: signs that stay before it.
pub fn insert(row: &mut Row, face: &Face, kind: u8, what: (u8, u8), first: Option<u8>) {
    let is_broken = |piece: &Piece| piece.syllable & 15 == kind;
    if !row.pieces.iter().any(is_broken) {
        return;
    }
    let Some(glyph) = face.glyph('\u{25cc}') else {
        return;
    };
    let (mut at, mut last) = (0, 0);
    while at < row.len() {
        let its = row.pieces[at];
        if its.syllable == last || !is_broken(&its) {
            at += 1;
            continue;
        }
        last = its.syllable;
        let circle = Piece {
            glyph,
            mask: its.mask,
            syllable: its.syllable,
            part: what.0,
            place: what.1,
            props: crate::set::row::BASE,
            ..Piece::new('\u{25cc}', its.cluster)
        };
        let stays = |piece: &&Piece| piece.syllable == last && Some(piece.part) == first;
        let to = at + row.pieces[at..].iter().take_while(stays).count();
        row.pieces.insert(to, circle);
        at = to + 1;
    }
}

/// Vowels that together look like another vowel: the letters, and what may not follow them.
const APART: [(&str, &str); 35] = [
    (
        "\u{905}",
        "\u{93a}\u{93b}\u{93e}\u{945}\u{946}\u{949}\u{94a}\u{94b}\u{94c}\u{94f}\u{956}\u{957}",
    ),
    ("\u{906}", "\u{93a}\u{945}\u{946}\u{947}\u{948}"),
    ("\u{909}", "\u{941}"),
    ("\u{90f}", "\u{945}\u{946}\u{947}"),
    ("\u{985}", "\u{9be}"),
    ("\u{98b}", "\u{9c3}"),
    ("\u{98c}", "\u{9e2}"),
    ("\u{a05}", "\u{a3e}\u{a48}\u{a4c}"),
    ("\u{a72}", "\u{a3f}\u{a40}\u{a47}"),
    ("\u{a73}", "\u{a41}\u{a42}\u{a4b}"),
    (
        "\u{a85}",
        "\u{abe}\u{ac5}\u{ac7}\u{ac8}\u{ac9}\u{acb}\u{acc}",
    ),
    ("\u{ac5}", "\u{abe}"),
    ("\u{b05}", "\u{b3e}"),
    ("\u{b0f}\u{b13}", "\u{b57}"),
    ("\u{b85}", "\u{bc2}"),
    ("\u{c12}", "\u{c4c}\u{c55}"),
    ("\u{c3f}\u{c46}\u{c4a}", "\u{c55}"),
    ("\u{c89}\u{c8b}", "\u{cbe}"),
    ("\u{c92}", "\u{ccc}"),
    ("\u{d07}\u{d09}", "\u{d57}"),
    ("\u{d0e}", "\u{d46}"),
    ("\u{d12}", "\u{d3e}\u{d57}"),
    ("\u{d85}", "\u{dcf}\u{dd0}\u{dd1}"),
    ("\u{d8b}\u{d8f}\u{d94}", "\u{ddf}"),
    ("\u{d8d}", "\u{dd8}"),
    ("\u{d91}", "\u{dca}\u{dd9}\u{dda}\u{ddc}\u{ddd}\u{dde}"),
    ("\u{11005}", "\u{11038}"),
    ("\u{1100b}", "\u{1103e}"),
    ("\u{1100f}", "\u{11042}"),
    ("\u{11200}", "\u{1122c}\u{11231}\u{11233}"),
    ("\u{1122c}", "\u{11230}\u{11231}"),
    ("\u{112b0}", "\u{112e0}\u{112e5}\u{112e6}\u{112e7}\u{112e8}"),
    ("\u{114aa}", "\u{114b5}\u{114b6}"),
    ("\u{11600}\u{11601}", "\u{11639}\u{1163a}"),
    ("\u{11680}", "\u{116ad}\u{116b4}\u{116b5}"),
];
const MORE: [(char, char); 6] = [
    ('\u{11206}', '\u{1122c}'),
    ('\u{11240}', '\u{1122e}'),
    ('\u{11481}', '\u{114b0}'),
    ('\u{1148b}', '\u{114ba}'),
    ('\u{1148d}', '\u{114ba}'),
    ('\u{11686}', '\u{116b2}'),
];
/// Puts a circle between such vowels, so that nobody reads another word.
pub fn between(row: &mut Row) {
    let are_apart = |a: char, b: char| {
        let is_in = |(first, second): &(&str, &str)| first.contains(a) && second.contains(b);
        APART.iter().any(is_in) || MORE.contains(&(a, b))
    };
    let mut at = 1;
    while at < row.len() {
        // (Devanagari's ra with a virama before the letter i, too.)
        let before = |by: usize| at.checked_sub(by).map(|i| row.pieces[i].c);
        let is_i = row.pieces[at].c == '\u{907}'
            && before(1) == Some('\u{94d}')
            && before(2) == Some('\u{930}');
        if is_i || before(1).is_some_and(|a| are_apart(a, row.pieces[at].c)) {
            let mut circle = Piece::new('\u{25cc}', row.pieces[at].cluster);
            circle.mask = row.pieces[at].mask;
            circle.is &= !is::CONTINUED;
            row.pieces.insert(at, circle);
            at += 1;
        }
        at += 1;
    }
}
