//! Pictures that were made less wide than they are shown, and are as wide as they should be before they
//! are restored (7.16).

use super::super::bands::Sample;

/// How a plane grows across.
#[derive(Clone, Copy, Debug)]
pub(super) struct Wider {
    /// Its samples to a line as it was made, up to the end of its last block, and as it is to be.
    from: usize,
    to: usize,
    /// How far it is from one sample to the next, in parts of `2^14` of one there, and where the first
    /// one lies.
    step: i32,
    first: i32,
}
impl Wider {
    /// `from` and `to`: the samples of a line; `there`: up to the end of the last block.
    pub fn new(from: usize, to: usize, there: usize) -> Self {
        let (small, large) = (from as i64, to as i64);
        let step = ((small << 14) + large / 2) / large;
        let off = large * step - (small << 14);
        let first = (-((large - small) << 13) + large / 2) / large + 128 - off / 2;
        Self {
            from: there,
            to,
            step: step as i32,
            first: (first & 0x3fff) as i32 - (1 << 14),
        }
    }
    pub fn line<S: Sample>(&self, line: &[S], out: &mut [S], top: i32) {
        let last = self.from as i32 - 1;
        let mut place = self.first;
        for out in &mut out[..self.to] {
            let filter = &FILTERS[(place >> 8 & 63) as usize];
            let first = (place >> 14) - 3;
            let mut sum = 64;
            for (k, by) in (0..).zip(filter) {
                sum += line[(first + k).clamp(0, last) as usize].get() * i32::from(*by);
            }
            *out = S::of((sum >> 7).clamp(0, top));
            place += self.step;
        }
    }
}
/// How much each of eight samples counts, in parts of 128, for every 64th between the two in the
/// middle.
#[rustfmt::skip]
static FILTERS: [[i16; 8]; 64] =
    [[0, 0, 0, 128, 0, 0, 0, 0], [0, 0, -1, 128, 2, -1, 0, 0], [0, 1, -3, 127, 4, -2, 1, 0], [0, 1,
    -4, 127, 6, -3, 1, 0], [0, 2, -6, 126, 8, -3, 1, 0], [0, 2, -7, 125, 11, -4, 1, 0], [-1, 2, -8,
    125, 13, -5, 2, 0], [-1, 3, -9, 124, 15, -6, 2, 0], [-1, 3, -10, 123, 18, -6, 2, -1], [-1, 3,
    -11, 122, 20, -7, 3, -1], [-1, 4, -12, 121, 22, -8, 3, -1], [-1, 4, -13, 120, 25, -9, 3, -1],
    [-1, 4, -14, 118, 28, -9, 3, -1], [-1, 4, -15, 117, 30, -10, 4, -1], [-1, 5, -16, 116, 32, -11,
    4, -1], [-1, 5, -16, 114, 35, -12, 4, -1], [-1, 5, -17, 112, 38, -12, 4, -1], [-1, 5, -18, 111,
    40, -13, 5, -1], [-1, 5, -18, 109, 43, -14, 5, -1], [-1, 6, -19, 107, 45, -14, 5, -1], [-1, 6,
    -19, 105, 48, -15, 5, -1], [-1, 6, -19, 103, 51, -16, 5, -1], [-1, 6, -20, 101, 53, -16, 6,
    -1], [-1, 6, -20, 99, 56, -17, 6, -1], [-1, 6, -20, 97, 58, -17, 6, -1], [-1, 6, -20, 95, 61,
    -18, 6, -1], [-2, 7, -20, 93, 64, -18, 6, -2], [-2, 7, -20, 91, 66, -19, 6, -1], [-2, 7, -20,
    88, 69, -19, 6, -1], [-2, 7, -20, 86, 71, -19, 6, -1], [-2, 7, -20, 84, 74, -20, 7, -2], [-2,
    7, -20, 81, 76, -20, 7, -1], [-2, 7, -20, 79, 79, -20, 7, -2], [-1, 7, -20, 76, 81, -20, 7,
    -2], [-2, 7, -20, 74, 84, -20, 7, -2], [-1, 6, -19, 71, 86, -20, 7, -2], [-1, 6, -19, 69, 88,
    -20, 7, -2], [-1, 6, -19, 66, 91, -20, 7, -2], [-2, 6, -18, 64, 93, -20, 7, -2], [-1, 6, -18,
    61, 95, -20, 6, -1], [-1, 6, -17, 58, 97, -20, 6, -1], [-1, 6, -17, 56, 99, -20, 6, -1], [-1,
    6, -16, 53, 101, -20, 6, -1], [-1, 5, -16, 51, 103, -19, 6, -1], [-1, 5, -15, 48, 105, -19, 6,
    -1], [-1, 5, -14, 45, 107, -19, 6, -1], [-1, 5, -14, 43, 109, -18, 5, -1], [-1, 5, -13, 40,
    111, -18, 5, -1], [-1, 4, -12, 38, 112, -17, 5, -1], [-1, 4, -12, 35, 114, -16, 5, -1], [-1, 4,
    -11, 32, 116, -16, 5, -1], [-1, 4, -10, 30, 117, -15, 4, -1], [-1, 3, -9, 28, 118, -14, 4, -1],
    [-1, 3, -9, 25, 120, -13, 4, -1], [-1, 3, -8, 22, 121, -12, 4, -1], [-1, 3, -7, 20, 122, -11,
    3, -1], [-1, 2, -6, 18, 123, -10, 3, -1], [0, 2, -6, 15, 124, -9, 3, -1], [0, 2, -5, 13, 125,
    -8, 2, -1], [0, 1, -4, 11, 125, -7, 2, 0], [0, 1, -3, 8, 126, -6, 2, 0], [0, 1, -3, 6, 127, -4,
    1, 0], [0, 1, -2, 4, 127, -3, 1, 0], [0, 0, -1, 2, 128, -1, 0, 0]];
