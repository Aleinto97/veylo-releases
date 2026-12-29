//! Two predictions of a block become one (7.11.3.9 to 7.11.3.15): their mean, by how far either
//! picture is, along a wedge, by how much they differ, or by how near a neighbour is.

use std::sync::OnceLock;

use super::inter::{apart, more_bits, Between, Made, SIDE};
use super::read::{ACROSS, DOWN, SMOOTH};
use super::sizes::{HIGH, WIDE};

/// How much the first of two counts for each sample of luma, in parts of 64.
pub(super) type Mask = [u8; SIDE * SIDE];

/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart; how wide and
/// how high it is; and the bits of a sample.
pub(super) struct Onto<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub size: [usize; 2],
    pub depth: u32,
}
impl<S: Between> Onto<'_, S> {
    /// Each line, with its number.
    #[inline(always)]
    fn lines(&mut self) -> impl Iterator<Item = (usize, &mut [S])> {
        let [wide, high] = self.size;
        let lines = self.out.chunks_mut(self.stride).take(high);
        lines.map(move |line| &mut line[..wide]).enumerate()
    }
    fn top(&self) -> i32 {
        (1 << self.depth) - 1
    }
    /// Both of a block on its way, the first times one number and the other times another, which come to
    /// `2^down` together.
    #[inline(always)]
    fn sums(&mut self, made: &[Made; 2], down: u32, by: impl Fn(usize, usize) -> [i32; 2]) {
        let down = down + more_bits(self.depth);
        let more = (1 << down >> 1) + (S::MIDDLE << (down - more_bits(self.depth)));
        let top = self.top();
        let apart = apart(self.size[0]);
        for (y, line) in self.lines() {
            let [one, two] = made.each_ref().map(|made| &made[y * apart..][..line.len()]);
            for (x, ((out, one), two)) in line.iter_mut().zip(one).zip(two).enumerate() {
                let by = by(x, y);
                let sum = i32::from(*one) * by[0] + i32::from(*two) * by[1];
                *out = S::of(((sum + more) >> down).clamp(0, top));
            }
        }
    }
    /// Their mean.
    pub fn mean(&mut self, made: &[Made; 2]) {
        self.sums(made, 1, |_, _| [1, 1]);
    }
    /// Weighed in parts of 16.
    pub fn weighed(&mut self, made: &[Made; 2], by: [i32; 2]) {
        self.sums(made, 4, |_, _| by);
    }
    /// By a mask that luma has, of which chroma has every other column or line.
    pub fn masked(&mut self, made: &[Made; 2], mask: &Mask, halved: [u32; 2]) {
        self.sums(made, 6, |x, y| {
            let m = i32::from(coarser(mask, [x, y], halved));
            [m, 64 - m]
        });
    }
    /// A block made from the picture itself, which is there already, and one from another picture.
    pub fn mixed(&mut self, other: &[S], m: impl Fn(usize, usize) -> u8) {
        let apart = apart(self.size[0]);
        for (y, line) in self.lines() {
            let other = &other[y * apart..];
            for (x, (out, other)) in line.iter_mut().zip(other).enumerate() {
                let m = i32::from(m(x, y));
                *out = S::of((m * out.get() + (64 - m) * other.get() + 32) >> 6);
            }
        }
    }
    /// What a neighbour's motion would have made of the first lines, or of the first columns
    /// (`beside`), the less of it the farther from him.
    pub fn overlapped(&mut self, other: &[S], beside: bool) {
        let long = self.size[usize::from(!beside)];
        // (Those of 2 come first, then those of 4, and so on.)
        let weights = &NEAR[long - 2..2 * long - 2];
        self.mixed(other, |x, y| weights[if beside { x } else { y }]);
    }
}
const NEAR: [u8; 62] = [
    45, 64, //
    39, 50, 59, 64, //
    36, 42, 48, 53, 57, 61, 64, 64, //
    34, 37, 40, 43, 46, 49, 52, 54, 56, 58, 60, 61, 64, 64, 64, 64, //
    33, 35, 36, 38, 40, 41, 43, 44, 45, 47, 48, 50, 51, 52, 53, 55, 56, 57, 58, 59, 60, 60, 61, 62,
    64, 64, 64, 64, 64, 64, 64, 64,
];

/// That of luma, or the mean of those that lie where one sample of chroma does.
#[inline(always)]
pub(super) fn coarser(mask: &Mask, [x, y]: [usize; 2], halved: [u32; 2]) -> u8 {
    let at = |x: usize, y: usize| u32::from(mask[y * SIDE + x]);
    match halved {
        [0, 0] => mask[y * SIDE + x],
        [_, 0] => ((at(2 * x, y) + at(2 * x + 1, y) + 1) >> 1) as u8,
        _ => {
            let two = |y: usize| at(2 * x, y) + at(2 * x + 1, y);
            ((two(2 * y) + two(2 * y + 1) + 2) >> 2) as u8
        }
    }
}

/// How much a prediction from the picture itself counts in a block of so many samples, by its mode
/// (7.11.3.13).
pub(super) fn own_share(mode: u8, [wide, high]: [usize; 2]) -> impl Fn(usize, usize) -> u8 {
    const SHARES: [u8; 128] = [
        60, 58, 56, 54, 52, 50, 48, 47, 45, 44, 42, 41, 39, 38, 37, 35, 34, 33, 32, 31, 30, 29, 28,
        27, 26, 25, 24, 23, 22, 22, 21, 20, 19, 19, 18, 18, 17, 16, 16, 15, 15, 14, 14, 13, 13, 12,
        12, 12, 11, 11, 10, 10, 10, 9, 9, 9, 8, 8, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 4,
        4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
        1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    ];
    let step = SIDE / wide.max(high);
    move |x, y| match mode {
        DOWN => SHARES[y * step],
        ACROSS => SHARES[x * step],
        SMOOTH => SHARES[x.min(y) * step],
        _ => 32,
    }
}

/// By how much the two differ (7.11.3.12); `inverse`: the other way round.
pub(super) fn difference(
    mask: &mut Mask,
    made: &[Made; 2],
    [wide, high]: [usize; 2],
    depth: u32,
    inverse: bool,
) {
    let down = depth - 8 + more_bits(depth);
    for y in 0..high {
        let [one, two] = (made.each_ref()).map(|made| &made[y * apart(wide)..][..wide]);
        let out = &mut mask[y * SIDE..][..wide];
        for ((out, one), two) in out.iter_mut().zip(one).zip(two) {
            let far = (i32::from(*one) - i32::from(*two)).unsigned_abs();
            let far = (far + (1 << down >> 1)) >> down;
            let m = (38 + far / 16).min(64) as u8;
            *out = if inverse { 64 - m } else { m };
        }
    }
}

/// The ways a wedge lies: level, upright, and slanted by so many degrees.
const LEVEL: u8 = 0;
const UPRIGHT: u8 = 1;
const BY_27: u8 = 2;
const BY_63: u8 = 3;
const BY_117: u8 = 4;
const BY_153: u8 = 5;
/// The sixteen wedges of blocks that are higher than wide, wider than high, and square: which way they
/// lie, and where their middle is, in eighths across and down.
const WEDGES: [[(u8, usize, usize); 16]; 3] = {
    const fn all(four: [(u8, usize, usize); 4]) -> [(u8, usize, usize); 16] {
        [
            (BY_27, 4, 4),
            (BY_63, 4, 4),
            (BY_117, 4, 4),
            (BY_153, 4, 4),
            four[0],
            four[1],
            four[2],
            four[3],
            (BY_27, 4, 2),
            (BY_27, 4, 6),
            (BY_153, 4, 2),
            (BY_153, 4, 6),
            (BY_63, 2, 4),
            (BY_63, 6, 4),
            (BY_117, 2, 4),
            (BY_117, 6, 4),
        ]
    }
    [
        all([(LEVEL, 4, 2), (LEVEL, 4, 4), (LEVEL, 4, 6), (UPRIGHT, 4, 4)]),
        all([(UPRIGHT, 2, 4), (UPRIGHT, 4, 4), (UPRIGHT, 6, 4), (LEVEL, 4, 4)]),
        all([(LEVEL, 4, 2), (LEVEL, 4, 6), (UPRIGHT, 2, 4), (UPRIGHT, 6, 4)]),
    ]
};
/// Each way in a square of 64 x 64, its middle in the middle, of which every wedge is a part.
type Square = [[u8; 64]; 64];
fn squares() -> &'static [Square; 6] {
    static ALL: OnceLock<Box<[Square; 6]>> = OnceLock::new();
    ALL.get_or_init(|| {
        // Around the middle; before it there is nothing, and all of it after it.
        const STEEP_ODD: [u8; 8] = [1, 2, 6, 18, 37, 53, 60, 63];
        const STEEP_EVEN: [u8; 8] = [1, 4, 11, 27, 46, 58, 62, 63];
        const EDGE: [u8; 8] = [0, 2, 7, 21, 43, 57, 62, 64];
        let line = |of: &[u8; 8], at: i32| match at - 28 {
            i @ 0..8 => of[i as usize],
            i if i < 0 => 0,
            _ => 64,
        };
        let mut all = Box::new([[[0; 64]; 64]; 6]);
        for i in 0..64 {
            for j in 0..64 {
                let shift = 16 - (i as i32 + 1) / 2;
                let of = if i % 2 == 0 { &STEEP_EVEN } else { &STEEP_ODD };
                let steep = line(of, j as i32 - shift);
                let edge = line(&EDGE, j as i32);
                all[usize::from(UPRIGHT)][i][j] = edge;
                all[usize::from(LEVEL)][j][i] = edge;
                all[usize::from(BY_63)][i][j] = steep;
                all[usize::from(BY_27)][j][i] = steep;
                all[usize::from(BY_117)][i][63 - j] = 64 - steep;
                all[usize::from(BY_153)][63 - j][i] = 64 - steep;
            }
        }
        all
    })
}
/// Along one of sixteen wedges of a block (7.11.3.11); `other`: its sides are changed.
pub(super) fn wedge(mask: &mut Mask, size: u8, which: u8, other: bool) {
    let of = usize::from(size);
    let (wide, high) = (usize::from(WIDE[of]) * 4, usize::from(HIGH[of]) * 4);
    let shape = match wide.cmp(&high) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Greater => 1,
        _ => 2,
    };
    let (way, x, y) = WEDGES[shape][usize::from(which & 15)];
    let square = &squares()[usize::from(way)];
    let (x, y) = (32 - (x * wide >> 3), 32 - (y * high >> 3));
    // The side that has more of the first line and column is the first one.
    let first: u32 = square[y][x..x + wide].iter().map(|v| u32::from(*v)).sum();
    let below: u32 = square[y + 1..y + high].iter().map(|line| u32::from(line[x])).sum();
    let many = (wide + high - 1) as u32;
    let turned = (first + below + many / 2) / many < 32;
    for (out, line) in mask.chunks_exact_mut(SIDE).zip(&square[y..y + high]) {
        for (out, v) in out.iter_mut().zip(&line[x..x + wide]) {
            *out = if turned == other { *v } else { 64 - *v };
        }
    }
}

/// How much either picture counts, in parts of 16, by how many pictures it is away (7.11.3.15).
pub(super) fn by_distance(away: [i32; 2]) -> [i32; 2] {
    const SHARES: [[i32; 2]; 4] = [[9, 7], [11, 5], [12, 4], [13, 3]];
    const STEPS: [[i32; 2]; 3] = [[2, 3], [2, 5], [2, 7]];
    let [one, other] = away.map(|v| v.abs().min(31));
    // (The nearer one counts more: that is the first if it is not the farther one.)
    let order = usize::from(other <= one);
    let i = if one == 0 || other == 0 {
        3
    } else {
        let far = |[a, b]: &[i32; 2]| {
            let by = [[*a, *b], [*b, *a]][order];
            match order {
                1 => other * by[0] > one * by[1],
                _ => other * by[0] < one * by[1],
            }
        };
        STEPS.iter().position(far).unwrap_or(3)
    };
    [SHARES[i][order], SHARES[i][1 - order]]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The masks the standard makes (7.11.3.11), step by step.
    #[test]
    fn wedges_are_those_of_the_book() {
        let odd: Vec<i32> = [vec![0; 28], vec![1, 2, 6, 18, 37, 53, 60, 63], vec![64; 28]].concat();
        let even: Vec<i32> = [vec![0; 28], vec![1, 4, 11, 27, 46, 58, 62, 63], vec![64; 28]].concat();
        let upright: Vec<i32> = [vec![0; 29], vec![2, 7, 21, 43, 57, 62], vec![64; 29]].concat();
        let mut master = vec![vec![vec![0i32; 64]; 64]; 6];
        for j in 0..64i32 {
            let mut shift = 16;
            for i in (0..64).step_by(2) {
                let at = |shift: i32| (j - shift).clamp(0, 63) as usize;
                master[3][i][j as usize] = even[at(shift)];
                shift -= 1;
                master[3][i + 1][j as usize] = odd[at(shift)];
                master[1][i][j as usize] = upright[j as usize];
                master[1][i + 1][j as usize] = upright[j as usize];
            }
        }
        for i in 0..64 {
            for j in 0..64 {
                let m = master[3][i][j];
                master[2][j][i] = m;
                master[4][i][63 - j] = 64 - m;
                master[5][63 - j][i] = 64 - m;
                master[0][j][i] = master[1][i][j];
            }
        }
        for size in [3u8, 4, 5, 6, 7, 8, 9, 18, 19] {
            let of = usize::from(size);
            let (w, h) = (usize::from(WIDE[of]) * 4, usize::from(HIGH[of]) * 4);
            let shape = if h > w { 0 } else { 2 - usize::from(h < w) };
            for which in 0..16 {
                let (dir, x, y) = WEDGES[shape][which];
                let (x, y) = (32 - ((x * w) >> 3), 32 - ((y * h) >> 3));
                let of = &master[usize::from(dir)];
                let mut sum = 0;
                (0..w).for_each(|i| sum += of[y][x + i]);
                (1..h).for_each(|i| sum += of[y + i][x]);
                let many = (w + h - 1) as i32;
                let flip = (sum + many / 2) / many < 32;
                for sign in [false, true] {
                    let mut mask = [0; SIDE * SIDE];
                    wedge(&mut mask, size, which as u8, sign);
                    for i in 0..h {
                        for j in 0..w {
                            let m = of[y + i][x + j];
                            let right = if sign == flip { m } else { 64 - m };
                            let own = i32::from(mask[i * SIDE + j]);
                            assert_eq!(own, right, "size {size}, wedge {which}, {sign}");
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn the_nearer_picture_counts_more() {
        // (`Quant_Dist_Lookup` and `Quant_Dist_Weight`, gone through by hand.)
        assert_eq!(by_distance([1, 1]), [7, 9]);
        assert_eq!(by_distance([1, 2]), [11, 5]);
        assert_eq!(by_distance([2, 1]), [5, 11]);
        assert_eq!(by_distance([0, 4]), [13, 3]);
        assert_eq!(by_distance([4, 0]), [3, 13]);
        for a in 0..40 {
            for b in 0..40 {
                let [one, other] = by_distance([a, b]);
                assert_eq!(one + other, 16);
                assert!(a == b || (a.min(31) < b.min(31)) <= (one > other), "{a}, {b}");
            }
        }
    }
}
