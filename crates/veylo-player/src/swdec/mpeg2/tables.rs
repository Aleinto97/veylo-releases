//! The tables of the standard (annex B, 6.3.11, 7.3 and 7.4.2.2 of H.262), and how codes are looked up.

use super::bits::{Bits, Damaged, Done};

/// How far it is to the next macroblock that is told of (table B.1); nothing: 33, and more to come.
pub(super) const STEPS: [(u8, u16, u8); 34] = [
    (11, 8, 0),
    (1, 1, 1),
    (3, 3, 2),
    (3, 2, 3),
    (4, 3, 4),
    (4, 2, 5),
    (5, 3, 6),
    (5, 2, 7),
    (7, 7, 8),
    (7, 6, 9),
    (8, 11, 10),
    (8, 10, 11),
    (8, 9, 12),
    (8, 8, 13),
    (8, 7, 14),
    (8, 6, 15),
    (10, 23, 16),
    (10, 22, 17),
    (10, 21, 18),
    (10, 20, 19),
    (10, 19, 20),
    (10, 18, 21),
    (11, 35, 22),
    (11, 34, 23),
    (11, 33, 24),
    (11, 32, 25),
    (11, 31, 26),
    (11, 30, 27),
    (11, 29, 28),
    (11, 28, 29),
    (11, 27, 30),
    (11, 26, 31),
    (11, 25, 32),
    (11, 24, 33),
];
/// What a macroblock of a picture of kind I brings: a bit each for a quantiser, motion forward and backward,
/// a pattern, and that it needs no other picture.
pub(super) const KINDS_I: [(u8, u16, u8); 2] = [(1, 1, 16), (2, 1, 17)];
/// What a macroblock of a picture of kind P brings: a bit each for a quantiser, motion forward and backward,
/// a pattern, and that it needs no other picture.
pub(super) const KINDS_P: [(u8, u16, u8); 7] = [
    (1, 1, 10),
    (2, 1, 8),
    (3, 1, 2),
    (5, 3, 16),
    (5, 2, 11),
    (5, 1, 9),
    (6, 1, 17),
];
/// What a macroblock of a picture of kind B brings: a bit each for a quantiser, motion forward and backward,
/// a pattern, and that it needs no other picture.
pub(super) const KINDS_B: [(u8, u16, u8); 11] = [
    (2, 2, 6),
    (2, 3, 14),
    (3, 2, 4),
    (3, 3, 12),
    (4, 2, 2),
    (4, 3, 10),
    (5, 3, 16),
    (5, 2, 15),
    (6, 3, 11),
    (6, 2, 13),
    (6, 1, 17),
];
/// Which blocks of a macroblock have coefficients (table B.9).
pub(super) const PATTERNS: [(u8, u16, u8); 64] = [
    (9, 1, 0),
    (5, 11, 1),
    (5, 9, 2),
    (6, 13, 3),
    (4, 13, 4),
    (7, 23, 5),
    (7, 19, 6),
    (8, 31, 7),
    (4, 12, 8),
    (7, 22, 9),
    (7, 18, 10),
    (8, 30, 11),
    (5, 19, 12),
    (8, 27, 13),
    (8, 23, 14),
    (8, 19, 15),
    (4, 11, 16),
    (7, 21, 17),
    (7, 17, 18),
    (8, 29, 19),
    (5, 17, 20),
    (8, 25, 21),
    (8, 21, 22),
    (8, 17, 23),
    (6, 15, 24),
    (8, 15, 25),
    (8, 13, 26),
    (9, 3, 27),
    (5, 15, 28),
    (8, 11, 29),
    (8, 7, 30),
    (9, 7, 31),
    (4, 10, 32),
    (7, 20, 33),
    (7, 16, 34),
    (8, 28, 35),
    (6, 14, 36),
    (8, 14, 37),
    (8, 12, 38),
    (9, 2, 39),
    (5, 16, 40),
    (8, 24, 41),
    (8, 20, 42),
    (8, 16, 43),
    (5, 14, 44),
    (8, 10, 45),
    (8, 6, 46),
    (9, 6, 47),
    (5, 18, 48),
    (8, 26, 49),
    (8, 22, 50),
    (8, 18, 51),
    (5, 13, 52),
    (8, 9, 53),
    (8, 5, 54),
    (9, 5, 55),
    (5, 12, 56),
    (8, 8, 57),
    (8, 4, 58),
    (9, 4, 59),
    (3, 7, 60),
    (5, 10, 61),
    (5, 8, 62),
    (6, 12, 63),
];
/// How far a motion is from the one before it, in steps (table B.10).
pub(super) const MOTIONS: [(u8, u16, i8); 33] = [
    (11, 25, -16),
    (11, 27, -15),
    (11, 29, -14),
    (11, 31, -13),
    (11, 33, -12),
    (11, 35, -11),
    (10, 19, -10),
    (10, 21, -9),
    (10, 23, -8),
    (8, 7, -7),
    (8, 9, -6),
    (8, 11, -5),
    (7, 7, -4),
    (5, 3, -3),
    (4, 3, -2),
    (3, 3, -1),
    (1, 1, 0),
    (3, 2, 1),
    (4, 2, 2),
    (5, 2, 3),
    (7, 6, 4),
    (8, 10, 5),
    (8, 8, 6),
    (8, 6, 7),
    (10, 22, 8),
    (10, 20, 9),
    (10, 18, 10),
    (11, 34, 11),
    (11, 32, 12),
    (11, 30, 13),
    (11, 28, 14),
    (11, 26, 15),
    (11, 24, 16),
];
/// How many bits the first coefficient of a block of luma takes.
pub(super) const SIZES_OF_LUMA: [(u8, u16, u8); 12] = [
    (3, 4, 0),
    (2, 0, 1),
    (2, 1, 2),
    (3, 5, 3),
    (3, 6, 4),
    (4, 14, 5),
    (5, 30, 6),
    (6, 62, 7),
    (7, 126, 8),
    (8, 254, 9),
    (9, 510, 10),
    (9, 511, 11),
];
/// How many bits the first coefficient of a block of chroma takes.
pub(super) const SIZES_OF_CHROMA: [(u8, u16, u8); 12] = [
    (2, 0, 0),
    (2, 1, 1),
    (2, 2, 2),
    (3, 6, 3),
    (4, 14, 4),
    (5, 30, 5),
    (6, 62, 6),
    (7, 126, 7),
    (8, 254, 8),
    (9, 510, 9),
    (10, 1022, 10),
    (10, 1023, 11),
];
/// Coefficients by table zero (B.14): bits and code without the sign, how many zeros come before, and the number.
/// 64 zeros: the block is over; 65: both are told by themselves.
pub(super) const RUNS_0: [(u8, u16, u8, u8); 113] = [
    (2, 2, 64, 0),
    (2, 3, 0, 1),
    (3, 3, 1, 1),
    (4, 4, 0, 2),
    (4, 5, 2, 1),
    (5, 5, 0, 3),
    (5, 7, 3, 1),
    (5, 6, 4, 1),
    (6, 6, 1, 2),
    (6, 7, 5, 1),
    (6, 5, 6, 1),
    (6, 4, 7, 1),
    (7, 6, 0, 4),
    (7, 4, 2, 2),
    (7, 7, 8, 1),
    (7, 5, 9, 1),
    (6, 1, 65, 0),
    (8, 38, 0, 5),
    (8, 33, 0, 6),
    (8, 37, 1, 3),
    (8, 36, 3, 2),
    (8, 39, 10, 1),
    (8, 35, 11, 1),
    (8, 34, 12, 1),
    (8, 32, 13, 1),
    (10, 10, 0, 7),
    (10, 12, 1, 4),
    (10, 11, 2, 3),
    (10, 15, 4, 2),
    (10, 9, 5, 2),
    (10, 14, 14, 1),
    (10, 13, 15, 1),
    (10, 8, 16, 1),
    (12, 29, 0, 8),
    (12, 24, 0, 9),
    (12, 19, 0, 10),
    (12, 16, 0, 11),
    (12, 27, 1, 5),
    (12, 20, 2, 4),
    (12, 28, 3, 3),
    (12, 18, 4, 3),
    (12, 30, 6, 2),
    (12, 21, 7, 2),
    (12, 17, 8, 2),
    (12, 31, 17, 1),
    (12, 26, 18, 1),
    (12, 25, 19, 1),
    (12, 23, 20, 1),
    (12, 22, 21, 1),
    (13, 26, 0, 12),
    (13, 25, 0, 13),
    (13, 24, 0, 14),
    (13, 23, 0, 15),
    (13, 22, 1, 6),
    (13, 21, 1, 7),
    (13, 20, 2, 5),
    (13, 19, 3, 4),
    (13, 18, 5, 3),
    (13, 17, 9, 2),
    (13, 16, 10, 2),
    (13, 31, 22, 1),
    (13, 30, 23, 1),
    (13, 29, 24, 1),
    (13, 28, 25, 1),
    (13, 27, 26, 1),
    (14, 31, 0, 16),
    (14, 30, 0, 17),
    (14, 29, 0, 18),
    (14, 28, 0, 19),
    (14, 27, 0, 20),
    (14, 26, 0, 21),
    (14, 25, 0, 22),
    (14, 24, 0, 23),
    (14, 23, 0, 24),
    (14, 22, 0, 25),
    (14, 21, 0, 26),
    (14, 20, 0, 27),
    (14, 19, 0, 28),
    (14, 18, 0, 29),
    (14, 17, 0, 30),
    (14, 16, 0, 31),
    (15, 24, 0, 32),
    (15, 23, 0, 33),
    (15, 22, 0, 34),
    (15, 21, 0, 35),
    (15, 20, 0, 36),
    (15, 19, 0, 37),
    (15, 18, 0, 38),
    (15, 17, 0, 39),
    (15, 16, 0, 40),
    (15, 31, 1, 8),
    (15, 30, 1, 9),
    (15, 29, 1, 10),
    (15, 28, 1, 11),
    (15, 27, 1, 12),
    (15, 26, 1, 13),
    (15, 25, 1, 14),
    (16, 19, 1, 15),
    (16, 18, 1, 16),
    (16, 17, 1, 17),
    (16, 16, 1, 18),
    (16, 20, 6, 3),
    (16, 26, 11, 2),
    (16, 25, 12, 2),
    (16, 24, 13, 2),
    (16, 23, 14, 2),
    (16, 22, 15, 2),
    (16, 21, 16, 2),
    (16, 31, 27, 1),
    (16, 30, 28, 1),
    (16, 29, 29, 1),
    (16, 28, 30, 1),
    (16, 27, 31, 1),
];
/// Coefficients by table one (B.15): bits and code without the sign, how many zeros come before, and the number.
/// 64 zeros: the block is over; 65: both are told by themselves.
pub(super) const RUNS_1: [(u8, u16, u8, u8); 113] = [
    (4, 6, 64, 0),
    (2, 2, 0, 1),
    (3, 2, 1, 1),
    (3, 6, 0, 2),
    (5, 5, 2, 1),
    (4, 7, 0, 3),
    (5, 7, 3, 1),
    (6, 6, 4, 1),
    (5, 6, 1, 2),
    (6, 7, 5, 1),
    (7, 6, 6, 1),
    (7, 4, 7, 1),
    (5, 28, 0, 4),
    (7, 7, 2, 2),
    (7, 5, 8, 1),
    (7, 120, 9, 1),
    (6, 1, 65, 0),
    (5, 29, 0, 5),
    (6, 5, 0, 6),
    (7, 121, 1, 3),
    (8, 38, 3, 2),
    (7, 122, 10, 1),
    (8, 33, 11, 1),
    (8, 37, 12, 1),
    (8, 36, 13, 1),
    (6, 4, 0, 7),
    (8, 39, 1, 4),
    (8, 252, 2, 3),
    (8, 253, 4, 2),
    (9, 4, 5, 2),
    (9, 5, 14, 1),
    (9, 7, 15, 1),
    (10, 13, 16, 1),
    (7, 123, 0, 8),
    (7, 124, 0, 9),
    (8, 35, 0, 10),
    (8, 34, 0, 11),
    (8, 32, 1, 5),
    (10, 12, 2, 4),
    (12, 28, 3, 3),
    (12, 18, 4, 3),
    (12, 30, 6, 2),
    (12, 21, 7, 2),
    (12, 17, 8, 2),
    (12, 31, 17, 1),
    (12, 26, 18, 1),
    (12, 25, 19, 1),
    (12, 23, 20, 1),
    (12, 22, 21, 1),
    (8, 250, 0, 12),
    (8, 251, 0, 13),
    (8, 254, 0, 14),
    (8, 255, 0, 15),
    (13, 22, 1, 6),
    (13, 21, 1, 7),
    (13, 20, 2, 5),
    (13, 19, 3, 4),
    (13, 18, 5, 3),
    (13, 17, 9, 2),
    (13, 16, 10, 2),
    (13, 31, 22, 1),
    (13, 30, 23, 1),
    (13, 29, 24, 1),
    (13, 28, 25, 1),
    (13, 27, 26, 1),
    (14, 31, 0, 16),
    (14, 30, 0, 17),
    (14, 29, 0, 18),
    (14, 28, 0, 19),
    (14, 27, 0, 20),
    (14, 26, 0, 21),
    (14, 25, 0, 22),
    (14, 24, 0, 23),
    (14, 23, 0, 24),
    (14, 22, 0, 25),
    (14, 21, 0, 26),
    (14, 20, 0, 27),
    (14, 19, 0, 28),
    (14, 18, 0, 29),
    (14, 17, 0, 30),
    (14, 16, 0, 31),
    (15, 24, 0, 32),
    (15, 23, 0, 33),
    (15, 22, 0, 34),
    (15, 21, 0, 35),
    (15, 20, 0, 36),
    (15, 19, 0, 37),
    (15, 18, 0, 38),
    (15, 17, 0, 39),
    (15, 16, 0, 40),
    (15, 31, 1, 8),
    (15, 30, 1, 9),
    (15, 29, 1, 10),
    (15, 28, 1, 11),
    (15, 27, 1, 12),
    (15, 26, 1, 13),
    (15, 25, 1, 14),
    (16, 19, 1, 15),
    (16, 18, 1, 16),
    (16, 17, 1, 17),
    (16, 16, 1, 18),
    (16, 20, 6, 3),
    (16, 26, 11, 2),
    (16, 25, 12, 2),
    (16, 24, 13, 2),
    (16, 23, 14, 2),
    (16, 22, 15, 2),
    (16, 21, 16, 2),
    (16, 31, 27, 1),
    (16, 30, 28, 1),
    (16, 29, 29, 1),
    (16, 28, 30, 1),
    (16, 27, 31, 1),
];
/// In which place of the order of its block each coefficient comes, row by row: usually, and the other way.
const ORDER: [[[u8; 8]; 8]; 2] = [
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
/// The weights of the coefficients of blocks that need no other picture, where the stream brings none, row
/// by row. (Those of others are all 16.)
const WEIGHTS: [[u8; 8]; 8] = [
    [8, 16, 19, 22, 26, 27, 29, 34],
    [16, 16, 22, 24, 27, 29, 34, 37],
    [19, 22, 26, 27, 29, 34, 34, 38],
    [22, 22, 26, 27, 29, 34, 37, 40],
    [22, 26, 27, 29, 32, 35, 40, 48],
    [26, 27, 29, 32, 35, 40, 48, 58],
    [26, 27, 29, 34, 38, 46, 56, 69],
    [27, 29, 35, 38, 46, 56, 69, 83],
];
/// What a quantiser's number stands for where it is not twice the number.
pub(super) const SCALE: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64,
    72, 80, 88, 96, 104, 112,
];

/// Where each coefficient lies, column after column ([`Block`](super::super::cosine::Block)).
pub(super) const PLACES: [[u8; 64]; 2] = {
    let mut out = [[0; 64]; 2];
    let mut i = 0;
    while i < 128 {
        let (which, v, u) = (i / 64, i / 8 % 8, i % 8);
        out[which][ORDER[which][v][u] as usize] = (u * 8 + v) as u8;
        i += 1;
    }
    out
};
/// The weights column after column.
pub(super) const OWN_WEIGHTS: [u8; 64] = {
    let mut out = [0; 64];
    let mut i = 0;
    while i < 64 {
        out[i % 8 * 8 + i / 8] = WEIGHTS[i / 8][i % 8];
        i += 1;
    }
    out
};

/// What the next bits say: how many of them belong to a code, by all numbers that as many as the longest
/// one may be, and what it stands for. (No bits: there is no such code.)
pub(super) struct Look<const SIZE: usize>([(u8, u8); SIZE]);
impl<const SIZE: usize> Look<SIZE> {
    const fn new(codes: &[(u8, u16, u8)]) -> Self {
        let (mut all, long) = ([(0, 0); SIZE], SIZE.trailing_zeros());
        let mut i = 0;
        while i < codes.len() {
            let (bits, code, v) = codes[i];
            let more = long - bits as u32;
            let mut at = (code as usize) << more;
            let end = (code as usize + 1) << more;
            while at < end {
                all[at] = (bits, v);
                at += 1;
            }
            i += 1;
        }
        Self(all)
    }
    #[inline(always)]
    pub fn read(&self, bits: &mut Bits) -> Done<u8> {
        let (long, v) = self.0[bits.peek(SIZE.trailing_zeros()) as usize & (SIZE - 1)];
        bits.skip(u32::from(long));
        if long > 0 {
            Ok(v)
        } else {
            Err(Damaged)
        }
    }
}
pub(super) static STEP: Look<2048> = Look::new(&STEPS);
/// By the kind of the picture: whole by itself, from one before, from both sides.
pub(super) static KIND: [Look<64>; 3] = [
    Look::new(&KINDS_I),
    Look::new(&KINDS_P),
    Look::new(&KINDS_B),
];
pub(super) static PATTERN: Look<512> = Look::new(&PATTERNS);
/// 16 more than the motion.
pub(super) static MOTION: Look<2048> = Look::new(&{
    let mut all = [(0, 0, 0); 33];
    let mut i = 0;
    while i < 33 {
        all[i] = (MOTIONS[i].0, MOTIONS[i].1, (MOTIONS[i].2 + 16) as u8);
        i += 1;
    }
    all
});
/// Of luma, and of chroma.
pub(super) static SIZE: [Look<1024>; 2] = [Look::new(&SIZES_OF_LUMA), Look::new(&SIZES_OF_CHROMA)];

/// A coefficient and what comes before it.
#[derive(Clone, Copy)]
pub(super) struct Run {
    /// Of the code, its sign with it. (None: there is no such code.)
    pub bits: u8,
    /// How many are zero before it; or [`OVER`], or one more: both are told by themselves then.
    pub zeros: u8,
    /// All ones where it is below zero.
    pub sign: i8,
    /// How far it is from zero.
    pub v: u8,
}
/// The block is over.
pub(super) const OVER: u8 = 64;
/// The coefficients by the next 17 bits: where there is a one among the first six, by the first ten of
/// them, else by the last eleven.
pub(super) struct Runs {
    first: [Run; 1024],
    rest: [Run; 2048],
}
impl Runs {
    const fn new(codes: &[(u8, u16, u8, u8)]) -> Self {
        let none = Run {
            bits: 0,
            zeros: OVER,
            sign: 0,
            v: 0,
        };
        let mut all = Self {
            first: [none; 1024],
            rest: [none; 2048],
        };
        let mut i = 0;
        while i < codes.len() * 2 {
            let (bits, code, zeros, v) = codes[i / 2];
            let less = i % 2;
            i += 1;
            // (Codes that stand for no coefficient have no sign.)
            let (bits, code) = match zeros < OVER {
                true => (bits as u32 + 1, (code as usize) << 1 | less),
                false => (bits as u32, code as usize),
            };
            let run = Run {
                bits: bits as u8,
                zeros,
                sign: if less == 1 { -1 } else { 0 },
                v,
            };
            let mut at = code << (17 - bits);
            let end = (code + 1) << (17 - bits);
            while at < end {
                if at >> 11 > 0 {
                    assert!(bits <= 10);
                    all.first[at >> 7] = run;
                } else {
                    all.rest[at] = run;
                }
                at += 1;
            }
        }
        all
    }
    #[inline(always)]
    pub fn of(&self, next: u32) -> Run {
        match next >> 11 {
            0 => self.rest[next as usize & 2047],
            _ => self.first[next as usize >> 7 & 1023],
        }
    }
}
pub(super) static RUNS: [Runs; 2] = [Runs::new(&RUNS_0), Runs::new(&RUNS_1)];
