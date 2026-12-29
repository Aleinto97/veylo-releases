//! Two predictions of a block become one (7.11.3.9 to 7.11.3.15): their mean, by how far either
//! picture is, along a wedge, by how much they differ, or by how near a neighbour is.

use std::sync::OnceLock;

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
use super::super::kit::Best;
use super::super::kit::{go, Found, Kit, Usual};
use super::super::rows::{Rows, RowsMut};
use super::inter::{apart, more_bits, tiles, tiles_mut, Between, Made, SIDE};
use super::read::{ACROSS, DOWN, SMOOTH};
use super::sizes::{HIGH, WIDE};

/// How much the first of two counts for each sample of a block, in parts of 64. The lines follow each
/// other as [`apart`] says.
pub(super) type Mask = [u8; SIDE * SIDE];

/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart; how wide and
/// how high it is; and the bits of a sample. What lies to its right may be written to.
pub(super) struct Onto<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub size: [usize; 2],
    pub depth: u32,
    pub found: Found,
}
/// How two blocks on their way are mixed.
#[derive(Clone, Copy)]
enum By<'a> {
    Half,
    /// Weights that come to 16.
    Weights([i16; 2]),
    Mask(&'a Mask),
}
impl<S: Between> Onto<'_, S> {
    /// Calls a function for each strip of 8, 16, 32 or 64 samples, whichever hold the block.
    #[inline(always)]
    fn both(&mut self, made: &[Made; 2], by: By) {
        let [wide, high] = self.size;
        let (apart, found) = (apart(wide), self.found);
        let top = ((1i32 << self.depth) - 1) as i16;
        let mut x = 0;
        while x < wide {
            macro_rules! strip {
                ($w:literal, $e:literal) => {{
                    let made = made.each_ref().map(|made| &made[x..]);
                    let to = (&mut self.out[x..], self.stride, top);
                    let by = match by {
                        By::Mask(mask) => Strip::Mask(&mask[x..]),
                        By::Weights(by) => Strip::Weights(by),
                        By::Half => Strip::Half,
                    };
                    // (No loop ends here: this returns from a function of its own.)
                    if S::SMALL || more_bits(self.depth) == 4 {
                        strip::<S, $w, $e, 4, 5, 10>(found, made, apart, high, by, to);
                    } else {
                        strip::<S, $w, $e, 2, 3, 8>(found, made, apart, high, by, to);
                    }
                    x += $w;
                }};
            }
            match wide - x {
                64.. => strip!(64, 2),
                32.. => strip!(32, 2),
                9.. => strip!(16, 2),
                _ => strip!(8, 1),
            }
        }
    }
    /// Their mean.
    pub fn mean(&mut self, made: &[Made; 2]) {
        self.both(made, By::Half);
    }
    /// Weighed in parts of 16.
    pub fn weighed(&mut self, made: &[Made; 2], by: [i32; 2]) {
        self.both(made, By::Weights(by.map(|by| by as i16)));
    }
    /// By a mask.
    pub fn masked(&mut self, made: &[Made; 2], mask: &Mask) {
        self.both(made, By::Mask(mask));
    }
    /// A block made from the picture itself, which is there already, and one from another picture;
    /// `line` says how much the first counts in each, for eight samples at a time.
    pub fn mixed<'a>(&mut self, other: &[S], mut line: impl FnMut(usize) -> &'a [u8]) {
        let [wide, high] = self.size;
        let apart = apart(wide);
        let lines = other.chunks(apart).zip(self.out.chunks_mut(self.stride));
        for (y, (other, out)) in lines.take(high).enumerate() {
            let (other, out) = (&other[..apart], &mut out[..apart]);
            let line = &line(y)[..apart];
            if S::SMALL {
                let each = out.iter_mut().zip(other).zip(line);
                for ((out, other), m) in each {
                    let (a, b, m) = (out.get() as u16, other.get() as u16, u16::from(*m));
                    *out = S::of(i32::from((m * a + (64 - m) * b + 32) >> 6));
                }
            } else {
                let each = out.iter_mut().zip(other).zip(line);
                for ((out, other), m) in each {
                    let (a, b, m) = (out.get() as u32, other.get() as u32, u32::from(*m));
                    *out = S::of(((m * a + (64 - m) * b + 32) >> 6) as i32);
                }
            }
        }
    }
    /// What a neighbour's motion would have made of the first lines, or of the first columns
    /// (`beside`), the less of it the farther from him.
    pub fn overlapped(&mut self, other: &[S], beside: bool) {
        let [wide, high] = self.size;
        // (Those of 2 come first, then those of 4, and so on. What is beyond them stays as it is.)
        let mut line = [64; SIDE];
        if beside {
            line[..wide].copy_from_slice(&NEAR[wide - 2..2 * wide - 2]);
            return self.mixed(other, |_| &line);
        }
        let weights = &NEAR[high - 2..2 * high - 2];
        let mut lines = [[64; 64]; 32];
        for (line, by) in lines.iter_mut().zip(weights) {
            line[..wide].fill(*by);
        }
        self.mixed(other, |y| &lines[y]);
    }
}
/// The same as [`By`], from the first sample of a strip on.
#[derive(Clone, Copy)]
enum Strip<'a> {
    Half,
    Weights([i16; 2]),
    Mask(&'a [u8]),
}
/// `W` samples of each line of both, `E` times eight at a time.
#[inline(always)]
fn strip<
    S: Between,
    const W: usize,
    const E: usize,
    const UP: i32,
    const HALF: i32,
    const PARTS: i32,
>(
    found: Found,
    made: [&[i16]; 2],
    apart: usize,
    high: usize,
    by: Strip,
    to: (&mut [S], usize, i16),
) {
    let from = (made, apart, high);
    match by {
        Strip::Half => {
            go!(
                found,
                S::BEST[1],
                mean_usual / mean_best::<S, W, E, HALF>(from, to)
            )
        }
        Strip::Weights(by) => {
            go!(
                found,
                S::BEST[1],
                weighed_usual / weighed_best::<S, W, E, UP>(from, by, to)
            )
        }
        Strip::Mask(mask) => {
            go!(
                found,
                S::BEST[1],
                masked_usual / masked_best::<S, W, E, PARTS>(from, mask, to)
            )
        }
    }
}
/// Works every `E` times eight of a strip of both blocks out by `$one`, of the two, their number, and
/// that of the line.
macro_rules! each_tile {
    ($made:expr, $to:expr, |$y:ident, $i:ident, $a:ident, $b:ident| $one:expr) => {{
        let (([one, two], apart, high), (out, stride, _)) = ($made, $to);
        let one = Rows::<i16, W>::new(one, apart, high);
        let two = Rows::<i16, W>::new(two, apart, high);
        let both = one.onto(RowsMut::<S, W>::new(out, stride, high));
        for ($y, ((one, out), two)) in both.zip(two).enumerate() {
            let both = tiles::<i16, W, E>(one).iter().zip(tiles::<i16, W, E>(two));
            for ($i, (out, ($a, $b))) in tiles_mut::<S, W, E>(out).iter_mut().zip(both).enumerate() {
                *out = $one;
            }
        }
    }};
}
type Two<'a> = ([&'a [i16]; 2], usize, usize);
type To<'a, S> = (&'a mut [S], usize, i16);
#[inline(always)]
fn mean<S: Between, K: Kit, const W: usize, const E: usize, const BY: i32>(
    kit: K,
    made: Two,
    to: To<S>,
) {
    let top = to.2;
    each_tile!(made, to, |_y, _i, a, b| S::settled::<K, E, BY>(
        kit,
        kit.sum(a, b),
        top
    ));
}
#[inline(always)]
fn weighed<S: Between, K: Kit, const W: usize, const E: usize, const UP: i32>(
    kit: K,
    made: Two,
    by: [i16; 2],
    to: To<S>,
) {
    let (top, by) = (to.2, kit.of_numbers(&by));
    each_tile!(made, to, |_y, _i, a, b| {
        let rows = [kit.row(a, a), kit.row(a, b)];
        S::second::<K, 2, E, UP, false, true>(kit, rows, &by, top)
    });
}
#[inline(always)]
fn masked<S: Between, K: Kit, const W: usize, const E: usize, const BY: i32>(
    kit: K,
    made: Two,
    mask: &[u8],
    to: To<S>,
) {
    let (top, apart) = (to.2, made.1);
    each_tile!(made, to, |y, i, a, b| {
        let by = mask[y * apart + i * 8 * E..][..8 * E]
            .as_chunks()
            .0
            .as_chunks()
            .0;
        S::moved::<K, E>(kit, kit.mixed::<E, BY>(a, b, &by[0]), top)
    });
}
/// Each of them the usual way, and the best.
macro_rules! two_ways {
    ($($usual:ident, $best:ident: $of:ident::<$last:ident>($($by:ident: $type:ty)?);)+) => {$(
        #[inline(never)]
        fn $usual<S: Between, const W: usize, const E: usize, const $last: i32>(
            made: Two,
            $($by: $type,)?
            to: To<S>,
        ) {
            $of::<S, Usual, W, E, $last>(Usual, made, $($by,)? to);
        }
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        #[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
        #[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
        #[inline(never)]
        fn $best<S: Between, const W: usize, const E: usize, const $last: i32>(
            kit: Best,
            made: Two,
            $($by: $type,)?
            to: To<S>,
        ) {
            $of::<S, Best, W, E, $last>(kit, made, $($by,)? to);
        }
    )+};
}
two_ways! {
    mean_usual, mean_best: mean::<BY>();
    weighed_usual, weighed_best: weighed::<UP>(by: [i16; 2]);
    masked_usual, masked_best: masked::<BY>(mask: &[u8]);
}

const NEAR: [u8; 62] = [
    45, 64, //
    39, 50, 59, 64, //
    36, 42, 48, 53, 57, 61, 64, 64, //
    34, 37, 40, 43, 46, 49, 52, 54, 56, 58, 60, 61, 64, 64, 64, 64, //
    33, 35, 36, 38, 40, 41, 43, 44, 45, 47, 48, 50, 51, 52, 53, 55, 56, 57, 58, 59, 60, 60, 61, 62,
    64, 64, 64, 64, 64, 64, 64, 64,
];

/// Luma's mask for chroma, which has every other column or line: the mean of those that lie where one
/// of its samples does.
pub(super) fn coarser(
    out: &mut Mask,
    mask: &Mask,
    [wide, high]: [usize; 2],
    [halved, halved_down]: [u32; 2],
) {
    let (from, to) = (apart(wide), apart(wide >> halved));
    let (wide, high) = (wide >> halved, high >> halved_down);
    if halved == 0 {
        out[..to * high].copy_from_slice(&mask[..to * high]);
        return;
    }
    let lines = mask.chunks_exact(from << halved_down).take(high);
    for (out, lines) in out.chunks_exact_mut(to).zip(lines) {
        let one = lines[..2 * wide].as_chunks::<2>().0;
        let other = lines[(from << halved_down) - from..][..2 * wide]
            .as_chunks::<2>()
            .0;
        for ((out, a), b) in out.iter_mut().zip(one).zip(other) {
            // (Of a single line twice: the same mean.)
            let sum = u16::from(a[0]) + u16::from(a[1]) + u16::from(b[0]) + u16::from(b[1]);
            *out = ((sum + 2) >> 2) as u8;
        }
    }
}

/// How much a prediction from the picture itself counts in a block of so many samples, by its mode
/// (7.11.3.13).
pub(super) fn own_share(mask: &mut Mask, mode: u8, [wide, high]: [usize; 2]) {
    const SHARES: [u8; 128] = [
        60, 58, 56, 54, 52, 50, 48, 47, 45, 44, 42, 41, 39, 38, 37, 35, 34, 33, 32, 31, 30, 29, 28,
        27, 26, 25, 24, 23, 22, 22, 21, 20, 19, 19, 18, 18, 17, 16, 16, 15, 15, 14, 14, 13, 13, 12,
        12, 12, 11, 11, 10, 10, 10, 9, 9, 9, 8, 8, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5,
        4, 4, 4, 4, 4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
        2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    ];
    let step = SIDE / wide.max(high);
    let mut each = [0; 32];
    for (i, share) in each.iter_mut().enumerate().take(wide.max(high)) {
        *share = SHARES[i * step];
    }
    for (y, line) in mask.chunks_exact_mut(apart(wide)).take(high).enumerate() {
        let line = &mut line[..wide];
        match mode {
            DOWN => line.fill(each[y]),
            ACROSS => line.copy_from_slice(&each[..wide]),
            SMOOTH => {
                line.copy_from_slice(&each[..wide]);
                if y < wide {
                    line[y..].fill(each[y]);
                }
            }
            _ => line.fill(32),
        }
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
    let apart = apart(wide);
    let lines = made[0].chunks_exact(apart).zip(made[1].chunks_exact(apart));
    for (out, (one, two)) in mask.chunks_exact_mut(apart).zip(lines).take(high) {
        for ((out, one), two) in out.iter_mut().zip(one).zip(two) {
            // (16 bits hold it: neither is far from what samples can be.)
            let far = one.abs_diff(*two);
            let far = (far + (1 << down >> 1)) >> down;
            let m = (38 + (far >> 4)).min(64) as u8;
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
        all([
            (UPRIGHT, 2, 4),
            (UPRIGHT, 4, 4),
            (UPRIGHT, 6, 4),
            (LEVEL, 4, 4),
        ]),
        all([
            (LEVEL, 4, 2),
            (LEVEL, 4, 6),
            (UPRIGHT, 2, 4),
            (UPRIGHT, 6, 4),
        ]),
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
    let (x, y) = (32 - ((x * wide) >> 3), 32 - ((y * high) >> 3));
    // The side that has more of the first line and column is the first one.
    let first: u32 = square[y][x..x + wide].iter().map(|v| u32::from(*v)).sum();
    let below: u32 = square[y + 1..y + high]
        .iter()
        .map(|line| u32::from(line[x]))
        .sum();
    let many = (wide + high - 1) as u32;
    let turned = (first + below + many / 2) / many < 32;
    for (out, line) in mask.chunks_exact_mut(wide).zip(&square[y..y + high]) {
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
// (As the standard writes its loops.)
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;

    /// The masks the standard makes (7.11.3.11), step by step.
    #[test]
    fn wedges_are_those_of_the_book() {
        let odd: Vec<i32> = [vec![0; 28], vec![1, 2, 6, 18, 37, 53, 60, 63], vec![64; 28]].concat();
        let even: Vec<i32> = [
            vec![0; 28],
            vec![1, 4, 11, 27, 46, 58, 62, 63],
            vec![64; 28],
        ]
        .concat();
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
                            let own = i32::from(mask[i * w + j]);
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
                assert!(
                    a == b || (a.min(31) < b.min(31)) <= (one > other),
                    "{a}, {b}"
                );
            }
        }
    }
}
