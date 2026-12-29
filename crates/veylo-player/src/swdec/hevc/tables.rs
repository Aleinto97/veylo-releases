//! Constant tables of ITU-T H.265.

const fn diag<const N: usize>(size: usize) -> [(u8, u8); N] {
    let mut out = [(0u8, 0u8); N];
    let (mut i, mut x, mut y) = (0, 0isize, 0isize);
    while i < N {
        while y >= 0 {
            if (x as usize) < size && (y as usize) < size {
                out[i] = (x as u8, y as u8);
                i += 1;
            }
            y -= 1;
            x += 1;
        }
        y = x;
        x = 0;
    }
    out
}
const DIAG2: [(u8, u8); 4] = diag::<4>(2);
const DIAG4: [(u8, u8); 16] = diag::<16>(4);
const DIAG8: [(u8, u8); 64] = diag::<64>(8);
const fn lines4(down: bool) -> [(u8, u8); 16] {
    let mut out = [(0u8, 0u8); 16];
    let mut i = 0;
    while i < 16 {
        let (a, b) = ((i % 4) as u8, (i / 4) as u8);
        out[i] = if down { (b, a) } else { (a, b) };
        i += 1;
    }
    out
}
/// The places (x, y) in a 4 x 4 sub-block by scan: diagonal, along the rows, down the columns.
pub(super) const SCAN4: [[(u8, u8); 16]; 3] = [DIAG4, lines4(false), lines4(true)];
const ROWS2: [(u8, u8); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];
const COLUMNS2: [(u8, u8); 4] = [(0, 0), (0, 1), (1, 0), (1, 1)];

/// The order of the sub-blocks of a transform of `1 << log2` samples.
#[inline(always)]
pub(super) fn sub_blocks(log2: u32, scan: usize) -> &'static [(u8, u8)] {
    match (log2, scan) {
        (2, _) => &[(0, 0)],
        (3, 0) => &DIAG2,
        (3, 1) => &ROWS2,
        (3, _) => &COLUMNS2,
        (4, _) => &DIAG4,
        _ => &DIAG8,
    }
}
/// The way back: where a place comes in such an order. (Rows of eight.)
const fn back<const N: usize>(scan: &[(u8, u8); N]) -> [u8; 64] {
    let mut out = [0; 64];
    let mut i = 0;
    while i < N {
        out[scan[i].1 as usize * 8 + scan[i].0 as usize] = i as u8;
        i += 1;
    }
    out
}
static DIAG2_BACK: [u8; 64] = back(&DIAG2);
static ROWS2_BACK: [u8; 64] = back(&ROWS2);
static COLUMNS2_BACK: [u8; 64] = back(&COLUMNS2);
static DIAG8_BACK: [u8; 64] = back(&DIAG8);
static SCAN4_BACK: [[u8; 64]; 3] = [back(&SCAN4[0]), back(&SCAN4[1]), back(&SCAN4[2])];
/// When the sub-block at a place comes.
#[inline(always)]
pub(super) fn sub_block_at(log2: u32, scan: usize, x: u32, y: u32) -> usize {
    let table = match (log2, scan) {
        (3, 0) => &DIAG2_BACK,
        (3, 1) => &ROWS2_BACK,
        (3, _) => &COLUMNS2_BACK,
        (4, _) => &SCAN4_BACK[0],
        _ => &DIAG8_BACK,
    };
    usize::from(table[(y as usize & 7) * 8 + (x as usize & 7)])
}
/// When the place in a sub-block comes.
#[inline(always)]
pub(super) fn place_at(scan: usize, x: u32, y: u32) -> usize {
    usize::from(SCAN4_BACK[scan][(y as usize & 3) * 8 + (x as usize & 3)])
}

const CTX_4X4: [u8; 16] = [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8, 8];
/// The significance context by the sub-blocks to the right and below, and by place (y * 4 + x).
const NEAR: [[u8; 16]; 4] = [
    [2, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 2, 2, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 1, 0, 0, 2, 1, 0, 0, 2, 1, 0, 0, 2, 1, 0, 0],
    [2; 16],
];
/// Both by scan and by when a place comes in it: first the four of [`NEAR`], then that of 4 x 4.
pub(super) static SIG_CTX: [[[u8; 16]; 5]; 3] = {
    let mut out = [[[0; 16]; 5]; 3];
    let mut scan = 0;
    while scan < 3 {
        let mut i = 0;
        while i < 16 {
            let (x, y) = SCAN4[scan][i];
            let at = y as usize * 4 + x as usize;
            let mut near = 0;
            while near < 4 {
                out[scan][near][i] = NEAR[near][at];
                near += 1;
            }
            out[scan][4][i] = CTX_4X4[at];
            i += 1;
        }
        scan += 1;
    }
    out
};

/// When each 4 x 4 block of a coding tree block of 64 x 64 comes: its place halved again and again.
pub(super) static ORDER: [[u8; 16]; 16] = {
    let mut out = [[0; 16]; 16];
    let mut y = 0;
    while y < 16 {
        let mut x = 0;
        while x < 16 {
            let mut bit = 0;
            while bit < 4 {
                out[y][x] |= ((x >> bit & 1) << (2 * bit) | (y >> bit & 1) << (2 * bit + 1)) as u8;
                bit += 1;
            }
            x += 1;
        }
        y += 1;
    }
    out
};

/// intraPredAngle by mode (0 planar, 1 DC).
pub(super) const ANGLE: [i8; 35] = [
    0, 0, 32, 26, 21, 17, 13, 9, 5, 2, 0, -2, -5, -9, -13, -17, -21, -26, -32, -26, -21, -17, -13,
    -9, -5, -2, 0, 2, 5, 9, 13, 17, 21, 26, 32,
];
/// invAngle of the modes 11 to 25.
pub(super) const INVERSE_ANGLE: [i16; 15] = [
    -4096, -1638, -910, -630, -482, -390, -315, -256, -315, -390, -482, -630, -910, -1638, -4096,
];
/// The mode of chroma that has half the columns of luma and all of its rows (table 8-3).
pub(super) const MODE_422: [u8; 35] = [
    0, 1, 2, 2, 2, 2, 3, 5, 7, 8, 10, 12, 13, 15, 17, 18, 19, 20, 21, 22, 23, 23, 24, 24, 25, 25,
    26, 27, 27, 28, 28, 29, 29, 30, 31,
];

/// The chroma quantiser of 4:2:0 (table 8-10).
pub(super) fn chroma_qp(qpi: i32) -> i32 {
    const T: [i8; 14] = [29, 30, 31, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37, 37];
    match qpi {
        ..30 => qpi,
        30..44 => i32::from(T[(qpi - 30) as usize]),
        _ => qpi - 6,
    }
}
pub(super) const LEVEL_SCALE: [i32; 6] = [40, 45, 51, 57, 64, 72];

/// From how large a step on an edge is none of ours, by quantiser (table 8-12).
pub(super) const BETA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
    20, 22, 24, 26, 28, 30, 32, 34, 36, 38, 40, 42, 44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64,
];
/// How far a sample at an edge may be moved.
pub(super) const TC: [u8; 54] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3,
    3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 22, 24,
];

/// Between two samples of luma, by quarters.
pub(super) const LUMA: [[i16; 8]; 4] = [
    [0, 0, 0, 64, 0, 0, 0, 0],
    [-1, 4, -10, 58, 17, -5, 1, 0],
    [-1, 4, -11, 40, 40, -11, 4, -1],
    [0, 1, -5, 17, 58, -10, 4, -1],
];
/// Between two of chroma, by eighths.
pub(super) const CHROMA: [[i16; 4]; 8] = [
    [0, 64, 0, 0],
    [-2, 58, 10, -2],
    [-4, 54, 16, -2],
    [-6, 46, 28, -4],
    [-4, 36, 36, -4],
    [-4, 28, 46, -6],
    [-2, 16, 54, -4],
    [-2, 10, 58, -2],
];

/// The odd rows of the inverse transforms, by size: what the butterflies multiply by.
pub(super) const ODD8: [[i16; 4]; 4] = [
    [89, 75, 50, 18],
    [75, -18, -89, -50],
    [50, -89, 18, 75],
    [18, -50, 75, -89],
];
pub(super) const ODD16: [[i16; 8]; 8] = [
    [90, 87, 80, 70, 57, 43, 25, 9],
    [87, 57, 9, -43, -80, -90, -70, -25],
    [80, 9, -70, -87, -25, 57, 90, 43],
    [70, -43, -87, 9, 90, 25, -80, -57],
    [57, -80, -25, 90, -9, -87, 43, 70],
    [43, -90, 57, 25, -87, 70, 9, -80],
    [25, -70, 90, -80, 43, 9, -57, 87],
    [9, -25, 43, -57, 70, -80, 87, -90],
];
#[rustfmt::skip]
pub(super) const ODD32: [[i16; 16]; 16] = [
    [90, 90, 88, 85, 82, 78, 73, 67, 61, 54, 46, 38, 31, 22, 13, 4],
    [90, 82, 67, 46, 22, -4, -31, -54, -73, -85, -90, -88, -78, -61, -38, -13],
    [88, 67, 31, -13, -54, -82, -90, -78, -46, -4, 38, 73, 90, 85, 61, 22],
    [85, 46, -13, -67, -90, -73, -22, 38, 82, 88, 54, -4, -61, -90, -78, -31],
    [82, 22, -54, -90, -61, 13, 78, 85, 31, -46, -90, -67, 4, 73, 88, 38],
    [78, -4, -82, -73, 13, 85, 67, -22, -88, -61, 31, 90, 54, -38, -90, -46],
    [73, -31, -90, -22, 78, 67, -38, -90, -13, 82, 61, -46, -88, -4, 85, 54],
    [67, -54, -78, 38, 85, -22, -90, 4, 90, 13, -88, -31, 82, 46, -73, -61],
    [61, -73, -46, 82, 31, -88, -13, 90, -4, -90, 22, 85, -38, -78, 54, 67],
    [54, -85, -4, 88, -46, -61, 82, 13, -90, 38, 67, -78, -22, 90, -31, -73],
    [46, -90, 38, 54, -90, 31, 61, -88, 22, 67, -85, 13, 73, -82, 4, 78],
    [38, -88, 73, -4, -67, 90, -46, -31, 85, -78, 13, 61, -90, 54, 22, -82],
    [31, -78, 90, -61, 4, 54, -88, 82, -38, -22, 73, -90, 67, -13, -46, 85],
    [22, -61, 85, -90, 73, -38, -4, 46, -78, 90, -82, 54, -13, -31, 67, -88],
    [13, -38, 61, -78, 88, -90, 85, -73, 54, -31, 4, 22, -46, 67, -82, 90],
    [4, -13, 22, -31, 38, -46, 54, -61, 67, -73, 78, -82, 85, -88, 90, -90],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_comes_when_its_scan_says() {
        for (scan, places) in SCAN4.iter().enumerate() {
            for (i, (x, y)) in places.iter().enumerate() {
                assert_eq!(place_at(scan, u32::from(*x), u32::from(*y)), i);
            }
            for log2 in 3..6 {
                if scan > 0 && log2 > 3 {
                    continue;
                }
                for (i, (x, y)) in sub_blocks(log2, scan).iter().enumerate() {
                    let at = sub_block_at(log2, scan, u32::from(*x), u32::from(*y));
                    assert_eq!(at, i, "{log2} {scan}");
                }
            }
        }
        assert_eq!((ORDER[0][1], ORDER[1][0], ORDER[15][15]), (1, 2, 255));
        assert_eq!(ORDER[2][5], 0b01_10_01);
    }
}
