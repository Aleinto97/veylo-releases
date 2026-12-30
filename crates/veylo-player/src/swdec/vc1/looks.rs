//! The codes of the tables, ready to be read by.

use std::sync::LazyLock;

use super::super::codes::Codes;
use super::header::Parts;
use super::tables::*;

/// A coefficient, and what comes before it.
#[derive(Clone, Copy, Default)]
pub(super) struct Run {
    pub v: i8,
    /// How many zeros, and 64 more if it is the last one.
    pub zeros: u8,
    /// How many bits say so. (None: these are not enough, or it is said in another way.)
    pub bits: u8,
}
/// Codes of coefficients.
pub(super) struct Runs {
    /// The short ones, which are nearly all that come, by the next ten bits.
    pub short: Box<[Run; 1024]>,
    /// What all of them stand for: how many zeros, times 256, and the coefficient as a byte with its sign.
    pub codes: Codes,
    /// How far from zero one is at most behind so many zeros: one that others come after, and the last one.
    pub most: [&'static [u8]; 2],
    /// Behind how many zeros one is at most that is so far from zero.
    pub farthest: [Vec<u8>; 2],
}
/// The code that says that the next ones say it in another way.
pub(super) const OTHERWISE: u16 = u16::MAX;
/// How many bits the longest code of a coefficient has, its sign with it.
pub(super) const LONGEST: u32 = 16;
impl Runs {
    fn new(set: &Set) -> Self {
        let mut codes = vec![(set.codes[0], OTHERWISE)];
        let mut next = set.codes[1..].iter();
        let farthest = [0, 1].map(|last| {
            let mut farthest = vec![0; 256];
            for (zeros, most) in set.most[last].iter().enumerate() {
                for v in 1..=*most {
                    farthest[usize::from(v)] = zeros as u8;
                    let code = *next.next().expect("one for each");
                    let zeros = (zeros | last << 6) as u16;
                    // (With the bit behind it, which is its sign.)
                    codes.push((code << 1, zeros << 8 | u16::from(v)));
                    codes.push((code << 1 | 1, zeros << 8 | u16::from(v.wrapping_neg())));
                }
            }
            farthest
        });
        let codes = Codes::new(10, codes);
        let mut short = Box::new([Run::default(); 1024]);
        for (run, code) in short.iter_mut().zip(codes.short()) {
            if let Some((v, bits)) = code.filter(|(v, _)| *v != OTHERWISE) {
                let (zeros, v) = ((v >> 8) as u8, v as u8 as i8);
                *run = Run { v, zeros, bits };
            }
        }
        Self {
            short,
            codes,
            most: set.most,
            farthest,
        }
    }
}

/// How the first block of a macroblock with coefficients is transformed, and which of its parts have any (a
/// bit for each quarter); and whether the others are told by themselves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shape {
    pub parts: Parts,
    pub some: u8,
    pub apart: bool,
}
/// The quarters of a block, by a bit for each: above and below, left and right.
pub(super) const ALL: u8 = 0b1111;
const ABOVE: u8 = 0b0011;
const BELOW: u8 = 0b1100;
const LEFT: u8 = 0b0101;
const RIGHT: u8 = 0b1010;
/// What tables 54 to 56 have, and 62 to 64: the kinds of blocks one after the other.
const SHAPES: [(Parts, u8); 8] = [
    (Parts::Whole, ALL),
    (Parts::Halves, BELOW),
    (Parts::Halves, ABOVE),
    (Parts::Halves, ALL),
    (Parts::Beside, RIGHT),
    (Parts::Beside, LEFT),
    (Parts::Beside, ALL),
    // (Which of its quarters have any comes later.)
    (Parts::Fours, 0),
];
/// Codes of the shape of a whole macroblock (tables 54, 55 and 56): first those where each block has its own.
const OF_ALL: [[u32; 16]; 3] = [
    [
        0b1_11,
        0b1_101110,
        0b1_1011111,
        0b1_00,
        0b1_10110,
        0b1_10101,
        0b1_01,
        0b1_100,
        0b1_10100,
        0b1_1011110001,
        0b1_101111001,
        0b1_101111011,
        0b1_101111000000,
        0b1_101111000001,
        0b1_10111100001,
        0b1_101111010,
    ],
    [
        0b1_110,
        0b1_0110,
        0b1_0011,
        0b1_0111,
        0b1_1111,
        0b1_1110,
        0b1_000,
        0b1_010,
        0b1_10,
        0b1_0010100,
        0b1_0010001,
        0b1_001011,
        0b1_001001,
        0b1_00100001,
        0b1_0010101,
        0b1_00100000,
    ],
    [
        0b1_110,
        0b1_000,
        0b1_1110,
        0b1_00101,
        0b1_010,
        0b1_011,
        0b1_0011,
        0b1_1111,
        0b1_10,
        0b1_0010000001,
        0b1_00100001,
        0b1_001001,
        0b1_00100000001,
        0b1_001000001,
        0b1_0010001,
        0b1_00100000000,
    ],
];
/// And of a single block (62, 63 and 64).
const OF_ONE: [[u32; 8]; 3] = [
    [
        0b1_11, 0b1_10001, 0b1_10000, 0b1_00, 0b1_10010, 0b1_10011, 0b1_01, 0b1_101,
    ],
    [
        0b1_11, 0b1_1000, 0b1_1001, 0b1_011, 0b1_000, 0b1_001, 0b1_101, 0b1_010,
    ],
    [
        0b1_01, 0b1_100, 0b1_1011, 0b1_1010, 0b1_110, 0b1_111, 0b1_000, 0b1_001,
    ],
];
/// Which quarters have coefficients (65, 66 and 67), from 1 on: the upper left one counts eight, and the
/// lower right one.
const QUARTERS: [[u32; 15]; 3] = [
    [
        0b1_01110, 0b1_01100, 0b1_00111, 0b1_01011, 0b1_01001, 0b1_011010, 0b1_0010, 0b1_01010,
        0b1_011011, 0b1_01000, 0b1_0000, 0b1_00110, 0b1_0001, 0b1_01111, 0b1_1,
    ],
    [
        0b1_1110, 0b1_000, 0b1_1000, 0b1_1111, 0b1_1010, 0b1_00100, 0b1_10111, 0b1_1101, 0b1_00101,
        0b1_1001, 0b1_11001, 0b1_0011, 0b1_11000, 0b1_10110, 0b1_01,
    ],
    [
        0b1_101, 0b1_110, 0b1_0010, 0b1_010, 0b1_1000, 0b1_00000, 0b1_11100, 0b1_011, 0b1_00001,
        0b1_0011, 0b1_11101, 0b1_0001, 0b1_10011, 0b1_10010, 0b1_1111,
    ],
];
impl Shape {
    pub fn of(v: u16) -> Self {
        let (parts, some) = SHAPES[usize::from(v & 7)];
        Self {
            parts,
            some,
            apart: v < 8,
        }
    }
}

pub(super) struct Tables {
    pub own: [Runs; 4],
    pub others: [Runs; 4],
    pub firsts: [Codes; 4],
    pub motions: [Codes; 4],
    pub motions_from_one: [Codes; 4],
    pub motions_from_two: [Codes; 8],
    pub blocks_of_own: Codes,
    pub blocks: [Codes; 4],
    pub blocks_of_fields: [Codes; 8],
    pub kinds_mixed: [Codes; 8],
    pub kinds: [Codes; 8],
    pub kinds_woven_mixed: [Codes; 4],
    pub kinds_woven: [Codes; 4],
    pub which_of_four: [Codes; 4],
    pub which_of_two: [Codes; 4],
    /// By the quantiser of the picture: small ones, those in the middle, and large ones.
    pub shapes: [Codes; 3],
    pub shapes_of_one: [Codes; 3],
    pub quarters: [Codes; 3],
}
/// Codes that stand for their places, from `from` on.
fn places<const N: usize, const M: usize>(
    first: u32,
    from: u16,
    codes: &[[u32; N]; M],
) -> [Codes; M] {
    std::array::from_fn(|i| Codes::new(first, codes[i].into_iter().zip(from..)))
}
pub(super) static TABLES: LazyLock<Tables> = LazyLock::new(|| Tables {
    own: std::array::from_fn(|i| Runs::new(&OWN[i])),
    others: std::array::from_fn(|i| Runs::new(&OTHERS[i])),
    firsts: places(8, 0, &FIRSTS),
    motions: places(8, 0, &MOTIONS),
    motions_from_one: places(8, 0, &MOTIONS_FROM_ONE),
    motions_from_two: places(8, 0, &MOTIONS_FROM_TWO),
    blocks_of_own: Codes::new(8, BLOCKS_OF_OWN.into_iter().zip(0..)),
    blocks: places(8, 0, &BLOCKS),
    blocks_of_fields: places(8, 1, &BLOCKS_OF_FIELDS),
    kinds_mixed: places(6, 0, &KINDS_MIXED),
    kinds: places(6, 0, &KINDS),
    kinds_woven_mixed: places(8, 0, &KINDS_WOVEN_MIXED),
    // (The last one is what it is there, too.)
    kinds_woven: std::array::from_fn(|i| {
        let codes = KINDS_WOVEN[i].into_iter().zip((0..8).chain([14]));
        Codes::new(8, codes)
    }),
    which_of_four: places(6, 0, &WHICH_OF_FOUR),
    which_of_two: places(4, 0, &WHICH_OF_TWO),
    shapes: places(8, 0, &OF_ALL),
    shapes_of_one: places(5, 0, &OF_ONE),
    quarters: std::array::from_fn(|i| {
        // (Here the upper left one is the lowest bit.)
        let turned = (1u8..16).map(|v| u16::from(v.reverse_bits() >> 4));
        Codes::new(6, QUARTERS[i].into_iter().zip(turned))
    }),
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swdec::codes::Bits;

    /// Every string of bits begins with one code, and with one only, but for a few that some tables leave out.
    #[test]
    fn codes_are_whole() {
        let sum = |codes: &[u32]| {
            codes
                .iter()
                .map(|c| 0.5f64.powi(c.ilog2() as i32))
                .sum::<f64>()
        };
        let whole = |codes: &[u32]| {
            for (i, one) in codes.iter().enumerate() {
                for other in &codes[..i] {
                    let (long, short) = (one.max(other), one.min(other));
                    assert_ne!(long >> (long.ilog2() - short.ilog2()), *short);
                }
            }
            sum(codes)
        };
        for codes in OF_ALL.iter().map(|c| &c[..]) {
            assert_eq!(whole(codes), 1.0);
        }
        for codes in OF_ONE
            .iter()
            .map(|c| &c[..])
            .chain(QUARTERS.iter().map(|c| &c[..]))
        {
            assert_eq!(whole(codes), 1.0, "{codes:x?}");
        }
        for (set, i) in OWN.iter().chain(&OTHERS).zip(0..) {
            let long = set.codes.iter().map(|code| code.ilog2()).max();
            assert!(long.is_some_and(|long| long + 1 <= LONGEST));
            let least = if i % 4 == 2 { 0.998 } else { 1.0 };
            assert!((least..=1.0).contains(&whole(set.codes)));
            assert_eq!(
                set.codes.len(),
                1 + set
                    .most
                    .iter()
                    .flat_map(|m| m.iter())
                    .map(|v| usize::from(*v))
                    .sum::<usize>()
            );
        }
        for codes in FIRSTS
            .iter()
            .map(|c| &c[..])
            .chain(MOTIONS.iter().map(|c| &c[..]))
        {
            assert!((whole(codes) - 1.0).abs() < 1e-3);
        }
    }
    /// A coefficient comes with its sign, and with what comes before it.
    #[test]
    fn runs_are_found() {
        // (Of high rate, with nothing before it: 0b00 is a one, 0b011 a two, and 0b10111 one after a zero.)
        let runs = &TABLES.own[0];
        let mut bits = Bits::new(&[0b0010_1100, 0b1101_1110, 0]);
        let mut next = || {
            let v = runs.codes.read(&mut bits).unwrap();
            (v >> 8, v as u8 as i8)
        };
        let codes = OWN[0].codes;
        assert_eq!([codes[1], codes[2]], [0b1_00, 0b1_011]);
        assert_eq!([next(), next()], [(0, -1), (0, 2)]);
        assert_eq!(runs.most[0][0], 56);
        assert_eq!(runs.farthest[0][1], 14);
    }
}
