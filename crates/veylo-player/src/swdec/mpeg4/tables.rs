//! The tables of the standard (annex B, 7.4 and 7.6 of ISO/IEC 14496-2).

use super::super::codes::{Look, Runs};

/// Codes of coefficients (tables B-16 and B-17) without their signs, and what each stands for in blocks that
/// need no other picture, and in the others: how many zeros come before the coefficient, 64 more if it is
/// the last one, and how far it is from zero.
pub(super) const RUNS: [(u8, u16, [u8; 2], [u8; 2]); 102] = [
    (2, 2, [0, 1], [0, 1]),
    (3, 6, [0, 2], [1, 1]),
    (4, 15, [0, 3], [0, 2]),
    (4, 14, [1, 1], [2, 1]),
    (4, 7, [64, 1], [64, 1]),
    (5, 13, [0, 4], [3, 1]),
    (5, 12, [0, 5], [4, 1]),
    (5, 11, [2, 1], [5, 1]),
    (6, 21, [0, 6], [0, 3]),
    (6, 20, [1, 2], [1, 2]),
    (6, 19, [0, 7], [6, 1]),
    (6, 18, [0, 8], [7, 1]),
    (6, 17, [3, 1], [8, 1]),
    (6, 16, [4, 1], [9, 1]),
    (6, 15, [65, 1], [65, 1]),
    (6, 14, [66, 1], [66, 1]),
    (6, 13, [5, 1], [67, 1]),
    (6, 12, [64, 2], [68, 1]),
    (7, 23, [0, 9], [0, 4]),
    (7, 22, [1, 3], [10, 1]),
    (7, 21, [2, 2], [11, 1]),
    (7, 20, [7, 1], [12, 1]),
    (7, 19, [69, 1], [69, 1]),
    (7, 18, [6, 1], [70, 1]),
    (7, 17, [67, 1], [71, 1]),
    (7, 16, [68, 1], [72, 1]),
    (8, 31, [0, 10], [0, 5]),
    (8, 30, [0, 11], [1, 3]),
    (8, 29, [0, 12], [2, 2]),
    (8, 28, [1, 4], [13, 1]),
    (8, 27, [3, 2], [14, 1]),
    (8, 26, [73, 1], [73, 1]),
    (8, 25, [8, 1], [74, 1]),
    (8, 24, [9, 1], [75, 1]),
    (8, 23, [10, 1], [76, 1]),
    (8, 22, [64, 3], [77, 1]),
    (8, 21, [70, 1], [78, 1]),
    (8, 20, [71, 1], [79, 1]),
    (8, 19, [72, 1], [80, 1]),
    (9, 37, [0, 13], [0, 6]),
    (9, 36, [0, 14], [0, 7]),
    (9, 35, [0, 15], [3, 2]),
    (9, 34, [4, 2], [4, 2]),
    (9, 33, [0, 16], [15, 1]),
    (9, 32, [1, 5], [16, 1]),
    (9, 31, [1, 6], [17, 1]),
    (9, 30, [2, 3], [18, 1]),
    (9, 29, [3, 3], [19, 1]),
    (9, 28, [5, 2], [20, 1]),
    (9, 27, [6, 2], [21, 1]),
    (9, 26, [7, 2], [22, 1]),
    (9, 25, [11, 1], [64, 2]),
    (9, 24, [12, 1], [81, 1]),
    (9, 23, [64, 4], [82, 1]),
    (9, 22, [65, 2], [83, 1]),
    (9, 21, [74, 1], [84, 1]),
    (9, 20, [75, 1], [85, 1]),
    (9, 19, [76, 1], [86, 1]),
    (9, 18, [77, 1], [87, 1]),
    (9, 17, [78, 1], [88, 1]),
    (10, 33, [0, 17], [0, 8]),
    (10, 32, [0, 18], [0, 9]),
    (10, 15, [0, 19], [1, 4]),
    (10, 14, [0, 20], [2, 3]),
    (10, 13, [1, 7], [3, 3]),
    (10, 12, [2, 4], [5, 2]),
    (10, 11, [3, 4], [6, 2]),
    (10, 10, [4, 3], [7, 2]),
    (10, 9, [8, 2], [8, 2]),
    (10, 8, [5, 3], [9, 2]),
    (10, 7, [13, 1], [89, 1]),
    (10, 6, [64, 5], [90, 1]),
    (10, 5, [65, 3], [91, 1]),
    (10, 4, [66, 2], [92, 1]),
    (11, 39, [80, 1], [96, 1]),
    (11, 38, [79, 1], [95, 1]),
    (11, 37, [68, 2], [94, 1]),
    (11, 36, [67, 2], [93, 1]),
    (11, 35, [9, 2], [24, 1]),
    (11, 34, [1, 8], [23, 1]),
    (11, 33, [0, 24], [1, 5]),
    (11, 32, [0, 23], [0, 12]),
    (11, 7, [0, 21], [0, 10]),
    (11, 6, [0, 22], [0, 11]),
    (11, 5, [64, 6], [64, 3]),
    (11, 4, [64, 7], [65, 2]),
    (12, 95, [84, 1], [104, 1]),
    (12, 94, [83, 1], [103, 1]),
    (12, 93, [82, 1], [102, 1]),
    (12, 92, [81, 1], [101, 1]),
    (12, 91, [70, 2], [100, 1]),
    (12, 90, [69, 2], [99, 1]),
    (12, 89, [64, 8], [98, 1]),
    (12, 88, [14, 1], [97, 1]),
    (12, 87, [7, 3], [26, 1]),
    (12, 86, [2, 5], [25, 1]),
    (12, 85, [1, 10], [10, 2]),
    (12, 84, [6, 3], [6, 3]),
    (12, 83, [1, 9], [5, 3]),
    (12, 82, [0, 27], [4, 3]),
    (12, 81, [0, 26], [2, 4]),
    (12, 80, [0, 25], [1, 6]),
];
/// How far a motion is from the one foreseen, in steps, without its sign (table B-12).
pub(super) const MOTIONS: [(u8, u16, u8); 33] = [
    (1, 1, 0),
    (2, 1, 1),
    (3, 1, 2),
    (4, 1, 3),
    (6, 3, 4),
    (7, 5, 5),
    (7, 4, 6),
    (7, 3, 7),
    (9, 11, 8),
    (9, 10, 9),
    (9, 9, 10),
    (10, 17, 11),
    (10, 16, 12),
    (10, 15, 13),
    (10, 14, 14),
    (10, 13, 15),
    (10, 12, 16),
    (10, 11, 17),
    (10, 10, 18),
    (10, 9, 19),
    (10, 8, 20),
    (10, 7, 21),
    (10, 6, 22),
    (10, 5, 23),
    (10, 4, 24),
    (11, 7, 25),
    (11, 6, 26),
    (11, 5, 27),
    (11, 4, 28),
    (11, 3, 29),
    (11, 2, 30),
    (12, 3, 31),
    (12, 2, 32),
];
/// What a macroblock of a picture that needs no other is (tables B-6 and B-7), times four, and which of its two blocks of
/// chroma have coefficients; 255 is for nothing but to fill.
pub(super) const KINDS_I: [(u8, u16, u8); 9] = [
    (1, 1, 12),
    (3, 1, 13),
    (3, 2, 14),
    (3, 3, 15),
    (4, 1, 16),
    (6, 1, 17),
    (6, 2, 18),
    (6, 3, 19),
    (9, 1, 255),
];
/// What a macroblock of one made from another is (tables B-6 and B-7), times four, and which of its two blocks of
/// chroma have coefficients; 255 is for nothing but to fill.
pub(super) const KINDS_P: [(u8, u16, u8); 21] = [
    (1, 1, 0),
    (4, 3, 1),
    (4, 2, 2),
    (6, 5, 3),
    (3, 3, 4),
    (7, 7, 5),
    (7, 6, 6),
    (9, 5, 7),
    (3, 2, 8),
    (7, 5, 9),
    (7, 4, 10),
    (8, 5, 11),
    (5, 3, 12),
    (8, 4, 13),
    (8, 3, 14),
    (7, 3, 15),
    (6, 4, 16),
    (9, 4, 17),
    (9, 3, 18),
    (9, 2, 19),
    (9, 1, 255),
];
/// Which blocks of luma have coefficients, where no other picture is needed (table B-8); elsewhere it is
/// the other way round.
pub(super) const PATTERNS: [(u8, u16, u8); 16] = [
    (4, 3, 0),
    (5, 5, 1),
    (5, 4, 2),
    (4, 9, 3),
    (5, 3, 4),
    (4, 7, 5),
    (6, 2, 6),
    (4, 11, 7),
    (5, 2, 8),
    (6, 3, 9),
    (4, 5, 10),
    (4, 10, 11),
    (4, 4, 12),
    (4, 8, 13),
    (4, 6, 14),
    (2, 3, 15),
];
/// Two orders of coefficients beside the usual one, which runs aslant: across first, and down first, which
/// is also the one for fields. Row after row: the place of each among those that come.
const ORDERS: [[[u8; 8]; 8]; 3] = [
    [
        [0, 1, 5, 6, 14, 15, 27, 28],
        [2, 4, 7, 13, 16, 26, 29, 42],
        [3, 8, 12, 17, 25, 30, 41, 43],
        [9, 11, 18, 24, 31, 40, 44, 53],
        [10, 19, 23, 32, 39, 45, 52, 54],
        [20, 22, 33, 38, 46, 51, 55, 60],
        [21, 34, 37, 47, 50, 56, 59, 61],
        [35, 36, 48, 49, 57, 58, 62, 63],
    ],
    [
        [0, 1, 2, 3, 10, 11, 12, 13],
        [4, 5, 8, 9, 17, 16, 15, 14],
        [6, 7, 19, 18, 26, 27, 28, 29],
        [20, 21, 24, 25, 30, 31, 32, 33],
        [22, 23, 34, 35, 42, 43, 44, 45],
        [36, 37, 40, 41, 46, 47, 48, 49],
        [38, 39, 50, 51, 56, 57, 58, 59],
        [52, 53, 54, 55, 60, 61, 62, 63],
    ],
    [
        [0, 4, 6, 20, 22, 36, 38, 52],
        [1, 5, 7, 21, 23, 37, 39, 53],
        [2, 8, 19, 24, 34, 40, 50, 54],
        [3, 9, 18, 25, 35, 41, 51, 55],
        [10, 17, 26, 30, 42, 46, 56, 60],
        [11, 16, 27, 31, 43, 47, 57, 61],
        [12, 15, 28, 32, 44, 48, 58, 62],
        [13, 14, 29, 33, 45, 49, 59, 63],
    ],
];
/// Where each coefficient lies, column after column ([`Block`](super::super::cosine::Block)), in each of
/// these orders.
pub(super) static PLACES: [[u8; 64]; 3] = {
    let mut out = [[0; 64]; 3];
    let mut i = 0;
    while i < 192 {
        let (which, v, u) = (i / 64, i / 8 % 8, i % 8);
        out[which][ORDERS[which][v][u] as usize] = (u * 8 + v) as u8;
        i += 1;
    }
    out
};
/// The order, among these, that weights have.
pub(super) const ZIGZAG: [u8; 64] = PLACES[0];
pub(super) const ACROSS: usize = 1;
pub(super) const DOWN: usize = 2;

const fn turned(rows: [[u8; 8]; 8]) -> [u8; 64] {
    let mut out = [0; 64];
    let mut i = 0;
    while i < 64 {
        out[i % 8 * 8 + i / 8] = rows[i / 8][i % 8];
        i += 1;
    }
    out
}
/// The weights of the coefficients of blocks that need no other picture, where the stream brings none; and
/// those of others.
pub(super) const OWN_WEIGHTS: [u8; 64] = turned([
    [8, 17, 18, 19, 21, 23, 25, 27],
    [17, 18, 19, 21, 23, 25, 27, 28],
    [20, 21, 22, 23, 24, 26, 28, 30],
    [21, 22, 23, 24, 26, 28, 30, 32],
    [22, 23, 24, 26, 28, 30, 32, 35],
    [23, 24, 26, 28, 30, 32, 35, 38],
    [25, 26, 28, 30, 32, 35, 38, 41],
    [27, 28, 30, 32, 35, 38, 41, 45],
]);
pub(super) const WEIGHTS: [u8; 64] = turned([
    [16, 17, 18, 19, 20, 21, 22, 23],
    [17, 18, 19, 20, 21, 22, 23, 24],
    [18, 19, 20, 21, 22, 23, 24, 25],
    [19, 20, 21, 22, 23, 24, 26, 27],
    [20, 21, 22, 23, 25, 26, 27, 28],
    [21, 22, 23, 24, 26, 27, 28, 30],
    [22, 23, 24, 26, 27, 28, 30, 31],
    [23, 24, 25, 27, 28, 30, 31, 33],
]);
/// What a first coefficient of luma and one of chroma are multiplied with, by the quantiser.
pub(super) static SCALES: [[u8; 32]; 2] = {
    let mut out = [[8; 32]; 2];
    let mut q = 5;
    while q < 32 {
        let v = q as u8;
        out[0][q] = match q {
            ..9 => 2 * v,
            9..25 => v + 8,
            _ => 2 * v - 16,
        };
        out[1][q] = match q {
            ..25 => (v + 13) / 2,
            _ => v - 6,
        };
        q += 1;
    }
    out
};

/// Kinds of macroblocks: in a picture that needs no other one, and in others.
pub(super) static KIND: [Look<512>; 2] = [Look::new(&KINDS_I), Look::new(&KINDS_P)];
pub(super) static PATTERN: Look<64> = Look::new(&PATTERNS);
/// How far a motion is from the one foreseen, without its sign: by the next seven bits, or, where the first
/// five are zero, by the seven after these.
pub(super) static MOTION: [Look<128>; 2] = {
    let none = (0, 0, 0);
    let (mut short, mut long) = ([none; 33], [none; 33]);
    let mut i = 0;
    while i < 33 {
        let (bits, code, v) = MOTIONS[i];
        if bits > 5 && code >> (bits - 5) == 0 {
            // (Their first five bits are left out.)
            long[i] = (bits - 5, code, v);
        } else {
            short[i] = (bits, code, v);
        }
        i += 1;
    }
    [Look::new(&short), Look::new(&long)]
};

/// There is no code for this coefficient: it is told in another way.
pub(super) const APART: u8 = 128;
/// It is the last one of its block.
pub(super) const LAST: u8 = 64;
const fn runs(which: usize) -> Runs<13, 512> {
    let mut all = [(7, 3, APART, 0); 103];
    let mut i = 0;
    while i < 102 {
        let (bits, code, own, other) = RUNS[i];
        let [zeros, v] = [own, other][which];
        all[i] = (bits, code, zeros, v);
        i += 1;
    }
    Runs::new(&all, APART)
}
/// The coefficients of blocks that need no other picture, and those of others.
pub(super) static RUN: [Runs<13, 512>; 2] = [runs(0), runs(1)];
/// The farthest from zero that a coefficient is after so many zeros (64 more for the last one) for which
/// there is a code; and the most zeros before a coefficient that far.
pub(super) static FARTHEST: [[u8; 128]; 2] = {
    let mut out = [[0; 128]; 2];
    let mut i = 0;
    while i < 204 {
        let (_, _, own, other) = RUNS[i / 2];
        let [zeros, v] = [own, other][i % 2];
        if out[i % 2][zeros as usize] < v {
            out[i % 2][zeros as usize] = v;
        }
        i += 1;
    }
    out
};
pub(super) static LONGEST: [[[u8; 32]; 2]; 2] = {
    let mut out = [[[0; 32]; 2]; 2];
    let mut i = 0;
    while i < 204 {
        let (_, _, own, other) = RUNS[i / 2];
        let [zeros, v] = [own, other][i % 2];
        let (last, zeros) = (zeros / LAST, zeros % LAST);
        if out[i % 2][last as usize][v as usize] < zeros {
            out[i % 2][last as usize][v as usize] = zeros;
        }
        i += 1;
    }
    out
};
