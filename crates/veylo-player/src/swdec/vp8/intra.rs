//! Squares made from the samples around them (section 12).

use super::read::*;

/// What stands above the first line of a picture, and to the left of its first column.
pub(super) const ABOVE: u8 = 127;
pub(super) const BESIDE: u8 = 129;

/// A whole square of `N` a side, from the first sample of `out` on. `above`: the samples over it;
/// `corner`: the one before these; `there`: whether there are any to the left, and above.
pub(super) fn whole<const N: usize>(
    mode: u8,
    out: &mut [u8],
    stride: usize,
    above: &[u8; N],
    corner: u8,
    left: &[u8; N],
    there: [bool; 2],
) {
    let lines = out.chunks_mut(stride).take(N);
    match mode {
        DOWN => lines.for_each(|line| line[..N].copy_from_slice(above)),
        ACROSS => lines
            .zip(left)
            .for_each(|(line, left)| line[..N].fill(*left)),
        TRUE => {
            for (line, left) in lines.zip(left) {
                let more = i16::from(*left) - i16::from(corner);
                for (out, above) in line[..N].iter_mut().zip(above) {
                    *out = (i16::from(*above) + more).clamp(0, 255) as u8;
                }
            }
        }
        _ => {
            let sum = |of: &[u8; N]| of.iter().map(|v| u32::from(*v)).sum::<u32>();
            let many = N as u32;
            let mean = match there {
                [true, true] => (sum(left) + sum(above) + many) / (2 * many),
                [true, false] => (sum(left) + many / 2) / many,
                [false, true] => (sum(above) + many / 2) / many,
                _ => 128,
            };
            lines.for_each(|line| line[..N].fill(mean as u8));
        }
    }
}

/// A square of 4 x 4. `around`: the four samples to its left, from the lowest on, the one at the corner,
/// and the eight above it and to the right of these.
pub(super) fn four(mode: u8, out: &mut [u8], stride: usize, around: &[u8; 13]) {
    let e = |i: usize| u32::from(around[i.min(12)]);
    let two = |i: usize| ((e(i) + e(i + 1) + 1) >> 1) as u8;
    // (Around place `i`, twice.)
    let three = |i: usize| ((e(i - 1) + 2 * e(i) + e(i + 1) + 2) >> 2) as u8;
    let lines: [[u8; 4]; 4] = match mode {
        FOUR_TRUE => {
            let line = |y: usize| {
                [5, 6, 7, 8].map(|x| {
                    let v = around[3 - y] as i32 + around[x] as i32 - around[4] as i32;
                    v.clamp(0, 255) as u8
                })
            };
            [line(0), line(1), line(2), line(3)]
        }
        FOUR_DOWN => [[5, 6, 7, 8].map(three); 4],
        FOUR_ACROSS => {
            // (Below the lowest one there is itself again.)
            let last = ((e(1) + 3 * e(0) + 2) >> 2) as u8;
            [[three(3); 4], [three(2); 4], [three(1); 4], [last; 4]]
        }
        DOWN_LEFT => {
            // (And to the right of the last one, too.)
            let last = ((e(11) + 3 * e(12) + 2) >> 2) as u8;
            let v = [6, 7, 8, 9, 10, 11].map(three);
            [
                [v[0], v[1], v[2], v[3]],
                [v[1], v[2], v[3], v[4]],
                [v[2], v[3], v[4], v[5]],
                [v[3], v[4], v[5], last],
            ]
        }
        DOWN_RIGHT => {
            let v = [1, 2, 3, 4, 5, 6, 7].map(three);
            [
                [v[3], v[4], v[5], v[6]],
                [v[2], v[3], v[4], v[5]],
                [v[1], v[2], v[3], v[4]],
                [v[0], v[1], v[2], v[3]],
            ]
        }
        RIGHT_OF_DOWN => {
            let first = [4, 5, 6, 7].map(two);
            let second = [4, 5, 6, 7].map(three);
            [
                first,
                second,
                [three(3), first[0], first[1], first[2]],
                [three(2), second[0], second[1], second[2]],
            ]
        }
        LEFT_OF_DOWN => {
            let first = [5, 6, 7, 8].map(two);
            let second = [6, 7, 8, 9].map(three);
            [
                first,
                second,
                [first[1], first[2], first[3], three(10)],
                [second[1], second[2], second[3], three(11)],
            ]
        }
        BELOW_ACROSS => [
            [two(3), three(4), three(5), three(6)],
            [two(2), three(3), two(3), three(4)],
            [two(1), three(2), two(2), three(3)],
            [two(0), three(1), two(1), three(2)],
        ],
        ABOVE_ACROSS => {
            let last = around[0];
            let near = ((e(1) + 3 * e(0) + 2) >> 2) as u8;
            [
                [two(2), three(2), two(1), three(1)],
                [two(1), three(1), two(0), near],
                [two(0), near, last, last],
                [last; 4],
            ]
        }
        _ => {
            let sum: u32 = [0, 1, 2, 3, 5, 6, 7, 8].map(e).iter().sum();
            [[((sum + 4) >> 3) as u8; 4]; 4]
        }
    };
    for (out, line) in out.chunks_mut(stride).zip(lines) {
        out[..4].copy_from_slice(&line);
    }
}
