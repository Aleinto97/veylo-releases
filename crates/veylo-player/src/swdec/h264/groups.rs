//! Which macroblocks belong together where those of a picture are dealt out to groups (8.2.2). A slice has only
//! macroblocks of one group, so that what a call loses of a picture lies scattered between what arrived.

use crate::bitstream::h264::{Pps, SliceHeader, Sps};

/// The group of each macroblock of a picture, by its number; `None` where all are of one.
pub(super) fn groups(sps: &Sps, pps: &Pps, header: &SliceHeader) -> Option<Vec<u8>> {
    let many = pps.num_slice_groups_minus1 as usize + 1;
    if many == 1 {
        return None;
    }
    let columns = sps.pic_width_in_mbs() as usize;
    let rows = sps.pic_height_in_map_units_minus1 as usize + 1;
    let units = units(columns, rows, pps, header.slice_group_change_cycle);
    // A unit is a macroblock, but in a frame of a stream that may have fields it is two, one above the other.
    let of = |mb: usize| match (sps.frame_mbs_only_flag || header.field_pic_flag, sps) {
        (true, _) => mb,
        // (Pairs are numbered from top to bottom first.)
        (_, sps) if sps.mb_adaptive_frame_field_flag => mb / 2,
        _ => mb / columns / 2 * columns + mb % columns,
    };
    let twice = 1 + usize::from(!sps.frame_mbs_only_flag && !header.field_pic_flag);
    Some(
        (0..columns * rows * twice)
            .map(|mb| units[of(mb)])
            .collect(),
    )
}

/// The group of each unit, row by row (8.2.2.1 to 8.2.2.7). `cycle`: how often a group has grown.
fn units(columns: usize, rows: usize, pps: &Pps, cycle: u32) -> Vec<u8> {
    let (all, last) = (columns * rows, pps.num_slice_groups_minus1 as u8);
    let many = usize::from(last) + 1;
    let said = |i: usize| pps.slice_groups.get(i).map_or(0, |v| *v as usize);
    // Where a group grows from picture to picture: which way, and how many units it has by now.
    let back = pps.slice_group_change_direction_flag;
    let rate = pps.slice_group_change_rate_minus1 as usize + 1;
    let grown = rate.saturating_mul(cycle as usize).min(all);
    // (Of the two groups the first one is what has grown.)
    let first = if back { all - grown } else { grown };
    let side = |before: bool| u8::from(before == back);
    match pps.slice_group_map_type {
        // Runs, group after group, over and over.
        0 => {
            let runs = (0..many).cycle();
            let runs = runs.flat_map(|group| std::iter::repeat_n(group as u8, said(group) + 1));
            runs.take(all).collect()
        }
        // Scattered like the squares of a chessboard.
        1 => (0..all)
            .map(|i| ((i % columns + i / columns * many / 2) % many) as u8)
            .collect(),
        // Rectangles, the first ones on top of the others, and what is left.
        2 => {
            let mut units = vec![last; all];
            for group in (0..many - 1).rev() {
                let (from, to) = (said(group * 2), said(group * 2 + 1));
                let (left, right) = (from % columns, to % columns);
                let rows = units.chunks_exact_mut(columns).enumerate();
                for (_, row) in rows.filter(|(y, _)| (from / columns..=to / columns).contains(y)) {
                    if let Some(row) = row.get_mut(left..=right) {
                        row.fill(group as u8);
                    }
                }
            }
            units
        }
        // A box that grows from the middle, round and round.
        3 => boxed(columns, rows, back, grown),
        // From one end to the other, row by row or column by column.
        4 => (0..all).map(|i| side(i < first)).collect(),
        5 => (0..all)
            .map(|i| side(i % columns * rows + i / columns < first))
            .collect(),
        // Each for itself.
        _ => (0..all).map(|i| said(i) as u8).collect(),
    }
}

/// `grown` units around the middle are of group 0, the others of group 1 (8.2.2.4). `back`: against the clock.
fn boxed(columns: usize, rows: usize, back: bool, grown: usize) -> Vec<u8> {
    let mut units = vec![1; columns * rows];
    let back = i32::from(back);
    let (mut x, mut y) = ((columns as i32 - back) / 2, (rows as i32 - back) / 2);
    let (mut left, mut top, mut right, mut bottom) = (x, y, x, y);
    // Which way it goes on.
    let (mut dx, mut dy) = (back - 1, back);
    let mut left_over = grown;
    while left_over > 0 {
        let unit = &mut units[y as usize * columns + x as usize];
        left_over -= usize::from(*unit == 1);
        *unit = 0;
        // At a corner of the box it turns, and the box is one wider on that side.
        if dx == -1 && x == left {
            left = (left - 1).max(0);
            x = left;
            (dx, dy) = (0, 2 * back - 1);
        } else if dx == 1 && x == right {
            right = (right + 1).min(columns as i32 - 1);
            x = right;
            (dx, dy) = (0, 1 - 2 * back);
        } else if dy == -1 && y == top {
            top = (top - 1).max(0);
            y = top;
            (dx, dy) = (1 - 2 * back, 0);
        } else if dy == 1 && y == bottom {
            bottom = (bottom + 1).min(rows as i32 - 1);
            y = bottom;
            (dx, dy) = (2 * back - 1, 0);
        } else {
            (x, y) = (x + dx, y + dy);
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(kind: u32, many: u32, said: &[u32], grown: (bool, u32, u32)) -> String {
        let pps = Pps {
            num_slice_groups_minus1: many - 1,
            slice_group_map_type: kind,
            slice_group_change_direction_flag: grown.0,
            slice_group_change_rate_minus1: grown.1 - 1,
            slice_groups: said.to_vec(),
            ..Pps::default()
        };
        let units = units(6, 4, &pps, grown.2);
        let rows = units
            .chunks(6)
            .map(|row| row.iter().map(|g| char::from(b'0' + g.min(&9))));
        rows.map(|row| row.collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// (Worked out by hand from the pictures of 6.3 and the rules of 8.2.2.)
    #[test]
    fn macroblocks_are_dealt_out_as_the_stream_says() {
        let no = (false, 1, 0);
        assert_eq!(map(0, 3, &[1, 0, 3], no), "001222 200122 220012 222001");
        assert_eq!(map(1, 2, &[], no), "010101 101010 010101 101010");
        assert_eq!(map(1, 3, &[], no), "012012 120120 012012 120120");
        assert_eq!(map(1, 4, &[], no), "012301 230123 012301 230123");
        // Two rectangles that overlap: 7 to 15 and 14 to 22.
        assert_eq!(
            map(2, 3, &[7, 15, 14, 22], no),
            "222222 200022 200012 221112"
        );
        assert_eq!(map(3, 2, &[], (false, 1, 0)), "111111 111111 111111 111111");
        assert_eq!(map(3, 2, &[], (false, 1, 1)), "111111 111111 111011 111111");
        assert_eq!(map(3, 2, &[], (false, 2, 2)), "111111 110011 110011 111111");
        assert_eq!(map(3, 2, &[], (false, 7, 1)), "111111 110001 110001 111101");
        assert_eq!(map(3, 2, &[], (true, 1, 1)), "111111 110111 111111 111111");
        assert_eq!(map(3, 2, &[], (true, 3, 1)), "111111 110111 110011 111111");
        assert_eq!(map(3, 2, &[], (true, 9, 9)), "000000 000000 000000 000000");
        assert_eq!(map(4, 2, &[], (false, 4, 2)), "000000 001111 111111 111111");
        assert_eq!(map(4, 2, &[], (true, 4, 2)), "111111 111111 111100 000000");
        assert_eq!(map(5, 2, &[], (false, 5, 1)), "001111 011111 011111 011111");
        assert_eq!(map(5, 2, &[], (true, 5, 1)), "111110 111110 111110 111100");
        let own: Vec<u32> = (0..24).map(|i| i % 5).collect();
        assert_eq!(map(6, 5, &own, no), "012340 123401 234012 340123");
    }

    /// Whatever a damaged stream says, every macroblock has a group.
    #[test]
    fn a_damaged_map_is_a_map() {
        for kind in 0..=6 {
            for said in [&[][..], &[u32::MAX - 1; 30], &[23, 0, 99, 5, 3, 1]] {
                for grown in [
                    (false, u32::MAX, u32::MAX),
                    (true, u32::MAX, 1),
                    (true, 1, 23),
                ] {
                    assert_eq!(map(kind, 8, said, grown).len(), 27);
                }
            }
        }
    }
}
