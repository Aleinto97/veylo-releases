//! The order coefficients come in, and which of those before each say how likely it is.

use super::tables::*;

/// One place of the order.
#[derive(Clone, Copy)]
pub(super) struct Place {
    /// Its number in the block, column by column: so the rows are worked out eight at once.
    pub at: u16,
    /// Two before it, beside and above it.
    pub near: [u16; 2],
    /// Eight times its band: with what is around it the place of its odds.
    pub band: u8,
    /// The last column (in the lower four bits) and the last row that something may be in up to here;
    /// of the largest blocks the half of it.
    pub reach: u8,
}
/// The orders of one size: the usual one, by rows and by columns.
pub(super) static PLACES_4: [[Place; 16]; 3] = orders(&SCANS_4, 4);
pub(super) static PLACES_8: [[Place; 64]; 3] = orders(&SCANS_8, 8);
pub(super) static PLACES_16: [[Place; 256]; 3] = orders(&SCANS_16, 16);
pub(super) static PLACES_32: [[Place; 1024]; 1] = [places(&SCAN_32, 32, 0)];

const fn orders<const N: usize>(scans: &[[u16; N]; 3], wide: u16) -> [[Place; N]; 3] {
    [
        places(&scans[0], wide, 0),
        places(&scans[1], wide, 1),
        places(&scans[2], wide, 2),
    ]
}
const fn places<const N: usize>(scan: &[u16; N], wide: u16, kind: usize) -> [Place; N] {
    let none = Place {
        at: 0,
        near: [0; 2],
        band: 0,
        reach: 0,
    };
    let mut out = [none; N];
    let mut c = 0;
    let (mut last_row, mut last_column) = (0, 0);
    while c < N {
        let (row, column) = (scan[c] / wide, scan[c] % wide);
        if row > last_row {
            last_row = row;
        }
        if column > last_column {
            last_column = column;
        }
        let half = if wide == 32 { 2 } else { 1 };
        let at = column * wide + row;
        let near = if c == 0 {
            [0; 2]
        } else if row > 0 && column > 0 {
            // By columns only the one above counts, by rows only the one beside it.
            match kind {
                0 => [at - 1, at - wide],
                1 => [at - wide; 2],
                _ => [at - 1; 2],
            }
        } else if row > 0 {
            [at - 1; 2]
        } else {
            [at - wide; 2]
        };
        out[c] = Place {
            at,
            near,
            band: 8 * if N == 16 { BANDS_4[c] } else { band(c) },
            reach: ((last_column / half) | ((last_row / half) << 4)) as u8,
        };
        c += 1;
    }
    out
}

/// The band of each place of 4 x 4, and of one of a larger block.
const BANDS_4: [u8; 16] = [0, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5, 5, 5];
const fn band(c: usize) -> u8 {
    match c {
        0 => 0,
        1..=2 => 1,
        3..=5 => 2,
        6..=9 => 3,
        10..=20 => 4,
        _ => 5,
    }
}

/// The odds of coefficients larger than one, by those that one is larger than one.
pub(super) static LARGER: [[u8; 8]; 256] = {
    let mut out = [[0; 8]; 256];
    let mut odds = 1;
    while odds < 256 {
        let x = (odds - 1) / 2;
        let mut i = 0;
        while i < 8 {
            out[odds][i] = if odds % 2 == 1 {
                PARETO[x][i]
            } else {
                ((PARETO[x][i] as u16 + PARETO[x + 1][i] as u16) >> 1) as u8
            };
            i += 1;
        }
        odds += 1;
    }
    out
};
