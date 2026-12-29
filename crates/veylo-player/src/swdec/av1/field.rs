//! How things move, by what they did in pictures before (sections 7.9 and 7.19): each picture leaves a
//! motion for every block of 8 x 8, and those of a later one are found where they lead.

use std::ops::Range;

use super::moves::{between, part, projected, Far, Moved};
use crate::bitstream::av1::{Av1FrameHeader, Av1SequenceHeader};

/// What is kept of the motion of a block of 8 x 8: how far it goes, and to which picture (0: none).
/// One number, for many that lie beside each other are the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Kept(u64);
impl Kept {
    /// Of a block: the last of its motions that goes to a picture before this one (`before`), and has
    /// no more than 12 bits.
    pub fn of(moved: &Moved, before: &[bool; 8]) -> Self {
        for i in [1, 0] {
            let (to, far) = (moved.refs[i], moved.far[i]);
            let short = far.iter().all(|v| v.unsigned_abs() < 1 << 12);
            if to > 0 && before[to as usize & 7] && short {
                let [down, across] = far.map(|v| u64::from(v as u16));
                return Self(down | across << 16 | (to as u64) << 32);
            }
        }
        Self::default()
    }
    fn far(self) -> Far {
        [self.0 as i16, (self.0 >> 16) as i16]
    }
    fn to(self) -> usize {
        (self.0 >> 32) as usize & 7
    }
}
/// What a picture leaves: that of each block of 8 x 8.
#[derive(Default)]
pub(super) struct Left {
    rows: usize,
    columns: usize,
    all: Vec<Kept>,
    /// The numbers of the seven pictures it was made from, from place 1 on.
    hints: [u32; 8],
}
impl Left {
    /// One of a picture of so many rows and columns of blocks of 4 x 4.
    pub fn new(header: &Av1FrameHeader) -> Self {
        let (rows, columns) = (header.mi_rows as usize / 2, header.mi_cols as usize / 2);
        Self {
            rows,
            columns,
            all: vec![Kept::default(); rows * columns],
            hints: header.order_hints,
        }
    }
    /// Takes over what a tile has, whose place is told in blocks of 4 x 4.
    pub fn note(&mut self, kept: &[Kept], rows: Range<usize>, columns: Range<usize>) {
        let (first, long) = (columns.start / 2, columns.len() / 2);
        if long == 0 {
            return;
        }
        let lines = self.all.chunks_exact_mut(self.columns.max(1));
        let lines = lines.skip(rows.start / 2);
        for (line, kept) in lines.zip(kept.chunks_exact(long)) {
            line[first..first + long].copy_from_slice(kept);
        }
    }
}

/// Where they lead in the picture at hand: the motion, and over how many pictures it went (0: none
/// does).
#[derive(Default)]
pub(super) struct Field {
    columns: usize,
    all: Vec<(Far, u8)>,
}
impl Field {
    /// (By blocks of 8 x 8.)
    #[inline(always)]
    pub fn at(&self, row: usize, column: usize) -> Option<(Far, u8)> {
        let there = self.all.get(row * self.columns + column).copied();
        there.filter(|(_, steps)| *steps > 0)
    }
    /// `left`: what each of the seven pictures left, as far as it is there.
    pub fn new(
        header: &Av1FrameHeader,
        sequence: &Av1SequenceHeader,
        left: [Option<&Left>; 7],
    ) -> Self {
        let (rows, columns) = (header.mi_rows as usize / 2, header.mi_cols as usize / 2);
        let mut it = Self {
            columns,
            all: vec![([0; 2], 0); rows * columns],
        };
        let hint = |i: usize| header.order_hints[i];
        let after = |i: usize| between(sequence, hint(i), header.order_hint) > 0;
        let mut follow = |i: usize, back: bool| -> bool {
            let of = left[i - 1].filter(|of| (of.rows, of.columns) == (rows, columns));
            let Some(of) = of else {
                return false;
            };
            let to_here = between(sequence, hint(i), header.order_hint);
            it.follow(of, sequence, hint(i), to_here, back);
            true
        };
        // The last picture, unless what it was made for is the golden one of this; then those that
        // come after this one, three in all; and the last but one.
        let last_for = left[0].map(|left| left.hints[7]);
        if last_for.is_some_and(|of| of != hint(4)) {
            follow(1, true);
        }
        let mut more = 1;
        for i in [5, 6] {
            if after(i) && follow(i, false) {
                more -= 1;
            }
        }
        if more >= 0 && after(7) && follow(7, false) {
            more -= 1;
        }
        if more >= 0 {
            follow(2, true);
        }
        it
    }
    /// The motions of one picture (7.9.2). `back`: they are followed backwards.
    fn follow(
        &mut self,
        of: &Left,
        sequence: &Av1SequenceHeader,
        hint: u32,
        to_here: i32,
        back: bool,
    ) {
        let columns = self.columns;
        if to_here.abs() > 31 || columns == 0 {
            return;
        }
        let sign = if back { -1 } else { 1 };
        // Over how many pictures each went, and what comes of it here.
        let mut ways = of.hints.map(|other| {
            let steps = between(sequence, hint, other);
            (1..=31)
                .contains(&steps)
                .then(|| (steps as u8, part(to_here * sign, steps)))
        });
        ways[0] = None;
        // (Whole blocks of 8 x 8, towards zero.)
        let whole = |v: i16| sign * i32::from(v / 64);
        for (row, line) in of.all.chunks_exact(columns).enumerate() {
            let mut from = 0;
            while let Some(kept) = line.get(from) {
                let first = from;
                from += 1;
                while line.get(from) == Some(kept) {
                    from += 1;
                }
                let Some((steps, by)) = ways[kept.to()] else {
                    continue;
                };
                let [down, across] = projected(kept.far(), by).map(whole);
                // None leaves its row of blocks of 64 x 64, nor does it go farther to a side than into
                // the next of them (7.9.4).
                let to = row as i32 + down;
                if to >> 3 != row as i32 >> 3 || to >= of.rows as i32 {
                    continue;
                }
                let out = &mut self.all[to as usize * columns..][..columns];
                let (mut at, end) = (first as i32, from as i32);
                while at < end {
                    let block = at & !7;
                    let next = end.min(block + 8);
                    let least = (at + across).max(block - 8).max(0);
                    let most = (next + across).min(block + 16).min(columns as i32);
                    if least < most {
                        out[least as usize..most as usize].fill((kept.far(), steps));
                    }
                    at = next;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequence() -> Av1SequenceHeader {
        Av1SequenceHeader {
            enable_order_hint: true,
            order_hint_bits: 7,
            ..Default::default()
        }
    }
    /// A block that moved to the right between two pictures is found further to the right in the next
    /// one, and one that moves too far is not.
    #[test]
    fn motions_go_on() {
        let header = |hint: u32, others: [u32; 8]| Av1FrameHeader {
            frame_type: 1,
            mi_rows: 16,
            mi_cols: 32,
            order_hint: hint,
            order_hints: others,
            ..Default::default()
        };
        // Pictures 1 and 2 before it, and the one at hand is number 3.
        let mut left = Left::new(&header(2, [0, 1, 1, 1, 1, 1, 1, 1]));
        let mut all = vec![Kept::default(); 8 * 16];
        let before = [false, true, true, true, true, true, true, true];
        let mut put = |row: usize, column: usize, far: Far| {
            let moved = Moved {
                refs: [1, -1],
                far: [far, [0; 2]],
                ..Moved::default()
            };
            all[row * 16 + column] = Kept::of(&moved, &before);
        };
        // (One block of 8 x 8 is 64 eighths of a sample.)
        put(3, 4, [0, -128]);
        put(3, 9, [0, -2000]);
        put(5, 2, [0, 0]);
        put(0, 2, [70, 0]);
        left.note(&all, 0..16, 0..32);
        let own = header(3, [0, 2, 1, 1, 9, 1, 1, 1]);
        let mut all = [None; 7];
        all[0] = Some(&left);
        let field = Field::new(&own, &sequence(), all);
        let found: Vec<_> = (0..8)
            .flat_map(|row| (0..16).map(move |column| (row, column)))
            .filter_map(|(row, column)| Some(((row, column), field.at(row, column)?)))
            .collect();
        assert_eq!(found, [((3, 6), ([0, -128], 1)), ((5, 2), ([0, 0], 1))]);
    }
}
