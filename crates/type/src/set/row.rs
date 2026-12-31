//! The glyphs of a text while it is set: each knows the letter it comes from, what was done to it, and where it goes.

use crate::signs::{self, Sign};

/// What a glyph is to the rules, as they write it: the second byte says which sort of mark.
pub const BASE: u16 = 2;
pub const LIGATURE: u16 = 4;
pub const MARK: u16 = 8;
/// What the rules did to it.
pub const SWAPPED: u16 = 0x10;
pub const LIGATED: u16 = 0x20;
pub const MULTIPLIED: u16 = 0x40;

/// Said of a letter once and for all, in [`Piece::is`].
pub mod is {
    /// A mark, whatever it stands on.
    pub const MARK: u16 = 1;
    /// It says something and is not to be seen.
    pub const UNSEEN: u16 = 2;
    /// Not to be seen, and in the way of rules all the same.
    pub const HIDDEN: u16 = 4;
    pub const JOINER: u16 = 8;
    pub const NON_JOINER: u16 = 0x10;
    /// One letter with what is before it.
    pub const CONTINUED: u16 = 0x20;
    pub const LETTER: u16 = 0x40;
    pub const DIGIT: u16 = 0x80;
    pub const CHOOSER: u16 = 0x100;
    /// A mark without a width of its own.
    pub const MARK_ON: u16 = 0x200;
}

#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub glyph: u16,
    /// Rules for some letters alone find them by these bits.
    pub mask: u32,
    pub c: char,
    /// Where the letter is in the text.
    pub cluster: u32,
    /// See [`BASE`] and the others.
    pub props: u16,
    /// See [`is`].
    pub is: u16,
    /// The order of marks on a letter.
    pub class: u8,
    /// Which ligature it is or belongs to (the upper three bits), whether it is one, and which part of it or how
    /// many parts.
    pub lig: u8,
    /// The syllable: its number and its kind.
    pub syllable: u8,
    /// What a script's own rules make of it.
    pub part: u8,
    pub place: u8,
    /// A space that the typeface lacks: how wide it is, see `compose::Space`.
    pub space: u8,

    pub advance: i32,
    pub dx: i32,
    pub dy: i32,
    /// How far away what it hangs on is, and whether it only joins it.
    pub chain: i16,
    pub is_joined: bool,
}
impl Piece {
    pub fn new(c: char, cluster: u32) -> Self {
        let mut piece = Self {
            glyph: 0,
            mask: 0,
            c,
            cluster,
            props: 0,
            is: 0,
            class: 0,
            lig: 0,
            syllable: 0,
            part: 0,
            place: 0,
            space: 0,
            advance: 0,
            dx: 0,
            dy: 0,
            chain: 0,
            is_joined: false,
        };
        piece.become_sign(c);
        piece
    }
    /// It is another letter from now on.
    pub fn become_sign(&mut self, c: char) {
        let sign = signs::sign(c);
        self.c = c;
        self.class = order(c, &sign);
        self.is = kinds(c, &sign);
    }
    pub fn has(&self, what: u16) -> bool {
        self.is & what != 0
    }
    pub fn is_unseen(&self) -> bool {
        self.has(is::UNSEEN) && self.props & SWAPPED == 0
    }
    pub fn is_mark_glyph(&self) -> bool {
        self.props & MARK != 0
    }
    pub fn lig_id(&self) -> u8 {
        self.lig >> 5
    }
    fn is_lig_base(&self) -> bool {
        self.lig & 0x10 != 0
    }
    /// Which part of the ligature it stands on; 0: the whole, or none.
    pub fn lig_part(&self) -> u8 {
        if self.is_lig_base() {
            0
        } else {
            self.lig & 15
        }
    }
    pub fn lig_parts(&self) -> u8 {
        if self.props & LIGATURE != 0 && self.is_lig_base() {
            self.lig & 15
        } else {
            1
        }
    }
    pub fn be_ligature(&mut self, id: u8, parts: u8) {
        self.lig = id << 5 | 0x10 | parts & 15;
    }
    pub fn be_part(&mut self, id: u8, part: u8) {
        self.lig = id << 5 | part & 15;
    }
}
fn kinds(c: char, sign: &Sign) -> u16 {
    let mut is = 0;
    let mut say = |what: u16, so: bool| {
        if so {
            is |= what;
        }
    };
    say(is::MARK | is::CONTINUED, sign.is_mark());
    say(is::MARK_ON, sign.is_mark_on());
    say(is::LETTER, sign.is_letter());
    say(is::DIGIT, sign.is_digit());
    say(is::CHOOSER, signs::is_chooser(c));
    if signs::is_unseen(c) {
        say(is::UNSEEN, true);
        say(is::JOINER, c == '\u{200d}');
        say(is::NON_JOINER, c == '\u{200c}');
        // Mongolian's choosers, the tags of flags, and what keeps marks apart may be asked for by rules.
        let v = c as u32;
        let is_asked = matches!(v, 0x180b..=0x180d | 0x180f | 0xe0020..=0xe007f | 0x34f);
        say(is::HIDDEN, is_asked);
    }
    is
}
/// The order in which marks are looked for in typefaces, which for some scripts is not Unicode's.
fn order(c: char, sign: &Sign) -> u8 {
    match c {
        // Tibetan, New Tai Lue: under the vowel.
        '\u{1a60}' => return 254,
        '\u{fc6}' => return 254,
        '\u{f39}' => return 127,
        _ => {}
    }
    // Hebrew's points: first shin and sin, then dagesh, then what is under the letter.
    const HEBREW: [u8; 17] = [
        22, 15, 16, 17, 23, 18, 19, 20, 21, 14, 24, 12, 25, 13, 10, 11, 26,
    ];
    match sign.class {
        class @ 10..=26 => HEBREW[usize::from(class - 10)],
        // Arabic: shadda before the vowels.
        27 => 28,
        28 => 29,
        29 => 30,
        30 => 31,
        31 => 32,
        32 => 33,
        33 => 27,
        // Telugu's length marks: before a virama.
        84 => 4,
        91 => 5,
        // Thai: sara u and uu before the others.
        103 => 3,
        // Tibetan: vowels above before the one below.
        129 => 129,
        130 => 132,
        132 => 131,
        class => class,
    }
}

/// A text in the making.
#[derive(Default, Debug)]
pub struct Row {
    pub pieces: Vec<Piece>,
    /// Read from the right. (The letters stand as they are read until the end.)
    pub from_right: bool,
    pub ligatures: u8,
    /// How much more may be done for this text. Whatever a typeface asks for, it ends.
    pub work: i64,
    /// So many glyphs it may become.
    pub most: usize,
}
impl Row {
    pub fn len(&self) -> usize {
        self.pieces.len()
    }
    pub fn new_ligature(&mut self) -> u8 {
        self.ligatures = self.ligatures % 7 + 1;
        self.ligatures
    }
    /// All of these are one cluster from now on, with whatever was in one with the first or the last.
    pub fn merge(&mut self, from: usize, to: usize) {
        let (mut from, mut to) = (from, to.min(self.len()));
        if to < from + 2 {
            return;
        }
        let pieces = &mut self.pieces;
        let least = pieces[from..to].iter().map(|piece| piece.cluster).min();
        let Some(cluster) = least else { return };
        if cluster != pieces[to - 1].cluster {
            while to < pieces.len() && pieces[to - 1].cluster == pieces[to].cluster {
                to += 1;
            }
        }
        if cluster != pieces[from].cluster {
            while from > 0 && pieces[from - 1].cluster == pieces[from].cluster {
                from -= 1;
            }
        }
        for piece in &mut pieces[from..to] {
            piece.cluster = cluster;
        }
    }
    /// Takes one away; its place in the text belongs to a neighbour then.
    pub fn delete(&mut self, at: usize) {
        let cluster = self.pieces[at].cluster;
        let is_shared = self
            .pieces
            .get(at + 1)
            .is_some_and(|next| next.cluster == cluster);
        if !is_shared {
            if let Some(before) = at.checked_sub(1) {
                let old = self.pieces[before].cluster;
                if cluster < old {
                    let its = self.pieces[..at].iter_mut().rev();
                    for piece in its.take_while(|piece| piece.cluster == old) {
                        piece.cluster = cluster;
                    }
                }
            } else {
                self.merge(at, at + 2);
            }
        }
        self.pieces.remove(at);
    }
    /// The first letters of what is one letter to the reader, and where each ends.
    pub fn letters(&self) -> Vec<[usize; 2]> {
        let starts = |i: &usize| *i == 0 || !self.pieces[*i].has(is::CONTINUED);
        let starts: Vec<usize> = (0..self.len()).filter(starts).collect();
        let ends = starts.iter().skip(1).copied().chain([self.len()]);
        starts
            .iter()
            .copied()
            .zip(ends)
            .map(|(from, to)| [from, to])
            .collect()
    }
}
