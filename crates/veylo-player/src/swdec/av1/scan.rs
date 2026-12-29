//! The orders the coefficients of a transform come in (sections 5.11.41 and 9.3.1): along its
//! diagonals, or row by row, or column by column. Places are numbered column by column here, for the
//! rows are worked out eight at once: with room for 64 in each, whatever a transform has.

use super::sizes::{TX_16_64, TX_64, TX_64_16};

/// Places of a transform of 1024, 512, 256 and so on.
type Order<const N: usize> = [u16; N];
/// How far one column lies from the next.
pub(super) const APART: usize = 64;

/// Along the diagonals: of a square one down one and up the next, of a high one always down, of a wide
/// one always up.
const fn diagonal<const N: usize>(wide: usize, high: usize) -> Order<N> {
    let mut out = [0; N];
    let (mut i, mut d) = (0, 0);
    while d < wide + high - 1 {
        let down = if wide == high {
            d % 2 == 1
        } else {
            high > wide
        };
        // The rows this diagonal has.
        let first = if d < wide { 0 } else { d - wide + 1 };
        let last = if d < high { d } else { high - 1 };
        let mut k = 0;
        while first + k <= last {
            let row = if down { first + k } else { last - k };
            out[i] = ((d - row) * APART + row) as u16;
            i += 1;
            k += 1;
        }
        d += 1;
    }
    out
}
const fn row_by_row<const N: usize>(wide: usize) -> Order<N> {
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        out[i] = (i % wide * APART + i / wide) as u16;
        i += 1;
    }
    out
}
const fn in_order<const N: usize>(high: usize) -> Order<N> {
    let mut out = [0; N];
    let mut i = 0;
    while i < N {
        out[i] = (i / high * APART + i % high) as u16;
        i += 1;
    }
    out
}

/// Which way a transform goes: both, only across, or only down (`get_tx_class`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    Both,
    Across,
    Down,
}

/// The order of a transform (of which at most 32 columns and rows have coefficients).
pub(super) fn order(tx: u8, way: Way) -> &'static [u16] {
    macro_rules! of {
        ($of:expr => $($tx:literal: $wide:literal x $high:literal,)+) => {
            match $of {
                $($tx => {
                    const N: usize = $wide * $high;
                    static BOTH: Order<N> = diagonal::<N>($wide, $high);
                    static ROWS: Order<N> = row_by_row::<N>($wide);
                    static COLUMNS: Order<N> = in_order::<N>($high);
                    match way {
                        Way::Both => &BOTH,
                        Way::Down => &ROWS,
                        Way::Across => &COLUMNS,
                    }
                })+
                _ => &[],
            }
        };
    }
    let of = match tx {
        TX_16_64 => 9,
        TX_64_16 => 10,
        TX_64 | 11 | 12 => 3,
        _ => tx,
    };
    of! { of =>
        0: 4 x 4,
        1: 8 x 8,
        2: 16 x 16,
        3: 32 x 32,
        5: 4 x 8,
        6: 8 x 4,
        7: 8 x 16,
        8: 16 x 8,
        9: 16 x 32,
        10: 32 x 16,
        13: 4 x 16,
        14: 16 x 4,
        15: 8 x 32,
        16: 32 x 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swdec::av1::sizes::{TX_HIGH, TX_WIDE};

    #[test]
    fn orders_have_every_place_once() {
        for tx in 0..19 {
            let of = usize::from(tx);
            let high = usize::from(TX_HIGH[of].min(8)) * 4;
            let many = usize::from(TX_WIDE[of].min(8)) * 4 * high;
            for way in [Way::Both, Way::Across, Way::Down] {
                let mut places = order(tx, way).to_vec();
                places.sort();
                let all = (0..many).map(|i| i / high * APART + i % high);
                assert!(places.iter().map(|v| usize::from(*v)).eq(all), "{tx}");
            }
        }
    }
    /// The first ones as the standard's tables have them, row by row there.
    #[test]
    fn orders_are_those_of_the_book() {
        let there = |tx: u8, way: Way, right: &[u16]| {
            let wide = u16::from(TX_WIDE[usize::from(tx)]) * 4;
            let own: Vec<u16> = order(tx, way)[..right.len()]
                .iter()
                .map(|at| at % 64 * wide + at / 64)
                .collect();
            assert_eq!(own, right, "{tx}");
        };
        let eight = [0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5];
        there(1, Way::Both, &eight);
        there(
            5,
            Way::Both,
            &[0, 1, 4, 2, 5, 8, 3, 6, 9, 12, 7, 10, 13, 16],
        );
        there(
            6,
            Way::Both,
            &[0, 8, 1, 16, 9, 2, 24, 17, 10, 3, 25, 18, 11, 4],
        );
        there(1, Way::Across, &[0, 8, 16, 24, 32, 40, 48, 56, 1, 9]);
        there(1, Way::Down, &[0, 1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
