//! How things move, by what they did in pictures before (sections 7.9 and 7.19): each picture leaves a
//! motion for every block of 8 x 8, and those of a later one are found where they lead.

use super::moves::{between, projected, Far, Moved};
use crate::bitstream::av1::{Av1FrameHeader, Av1SequenceHeader};

/// What a picture leaves: of each block of 8 x 8 its motion, and from which picture (0: none).
#[derive(Default)]
pub(super) struct Left {
    rows: usize,
    columns: usize,
    all: Vec<(Far, u8)>,
    /// The numbers of the seven pictures it was made from, from place 1 on.
    hints: [u32; 8],
    /// It was made of itself alone.
    intra: bool,
}
impl Left {
    /// One of a picture of so many rows and columns of blocks of 4 x 4.
    pub fn new(header: &Av1FrameHeader) -> Self {
        let (rows, columns) = (header.mi_rows as usize / 2, header.mi_cols as usize / 2);
        Self {
            rows,
            columns,
            all: vec![([0; 2], 0); rows * columns],
            hints: header.order_hints,
            intra: header.is_intra(),
        }
    }
    /// Notes those of a tile, whose blocks of 4 x 4 `moves` has row by row. `before`: which of the
    /// pictures come before this one.
    pub fn note(
        &mut self,
        moves: &[Moved],
        rows: std::ops::Range<usize>,
        columns: std::ops::Range<usize>,
        before: &[bool; 8],
    ) {
        if self.intra || columns.is_empty() {
            return;
        }
        // (The lower right one of each four. No motion of more than 12 bits stays.)
        let odd = moves.chunks_exact(columns.len()).skip(1).step_by(2);
        for (row, line) in (rows.start / 2..).zip(odd) {
            let Some(out) = self.all.get_mut(row * self.columns + columns.start / 2..) else {
                return;
            };
            for (out, moved) in out.iter_mut().zip(line.iter().skip(1).step_by(2)) {
                let own = moved.refs.into_iter().zip(moved.far);
                let last = own.rev().find(|(from, far)| {
                    let of = usize::try_from(*from).unwrap_or(0) & 7;
                    before[of] && far.iter().all(|v| v.unsigned_abs() < 1 << 12)
                });
                *out = last.map_or(([0; 2], 0), |(from, far)| (far, from as u8));
            }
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
            let of = left[i - 1].filter(|of| !of.intra && (of.rows, of.columns) == (rows, columns));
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
        if to_here.abs() > 31 {
            return;
        }
        let steps = of.hints.map(|other| between(sequence, hint, other));
        let sign = if back { -1 } else { 1 };
        let (rows, columns) = (of.rows as i32, of.columns as i32);
        // Where a place comes to lie, if that is near enough (7.9.4).
        let place = |at: i32, far: i16, all: i32, most: i32| {
            let far = i32::from(far);
            let at_most = at & !7;
            let to = at + sign * (far.signum() * (far.abs() >> 6));
            let near = at_most - most..at_most + 8 + most;
            ((0..all).contains(&to) && near.contains(&to)).then_some(to as usize)
        };
        for (i, (far, from)) in of.all.iter().enumerate() {
            let steps = steps[usize::from(*from) & 7];
            if *from == 0 || !(1..=31).contains(&steps) {
                continue;
            }
            let here = projected(*far, to_here * sign, steps);
            let (row, column) = (i as i32 / columns, i as i32 % columns);
            let to = place(row, here[0], rows, 0).zip(place(column, here[1], columns, 8));
            if let Some((row, column)) = to {
                self.all[row * self.columns + column] = (*far, steps as u8);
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
        let mut moves = vec![Moved::default(); 16 * 32];
        let mut put = |row: usize, column: usize, far: Far| {
            let at = (2 * row + 1) * 32 + 2 * column + 1;
            (moves[at].refs, moves[at].far[0]) = ([1, -1], far);
        };
        // (One block of 8 x 8 is 64 eighths of a sample.)
        put(3, 4, [0, -128]);
        put(3, 9, [0, -2000]);
        put(5, 2, [0, 0]);
        put(0, 2, [70, 0]);
        left.note(&moves, 0..16, 0..32, &[false, true, true, true, true, true, true, true]);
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
