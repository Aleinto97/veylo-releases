//! The filter over the edges of blocks and of transforms (7.14): a row of superblocks after the other,
//! once all of it is made: first its upright edges, then the level ones.

use super::super::bands::Sample;

/// What is to be done with four samples along an edge: the level in the lower six bits (0: nothing),
/// and above them how far: over 4 samples (0), over 8, or 6 in chroma (1), or over 14 (2).
type Kind = u8;

/// What lies on one side of an edge: how long its transform is towards it (0 for 4 samples, 1 for 8, 2
/// for more), and how strongly its edges are smoothed.
#[derive(Clone, Copy, Debug, Default)]
struct Side {
    long: u8,
    levels: [u8; 2],
}
/// Those of one row of superblocks, by units of 4 x 4 samples of a plane.
#[derive(Default)]
pub(super) struct Edges {
    /// Of each plane the upright ones and the level ones: those every unit begins with, line by line.
    kinds: [[Vec<Kind>; 2]; 3],
    /// How many units there are in a line, and on the picture, for luma and for chroma.
    stride: [usize; 2],
    wide: [usize; 2],
    /// What lies above each column and to the left of each line.
    above: [Vec<Side>; 2],
    left: [[Side; 32]; 2],
}
/// A transform, or many of one size that have no edges between them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Outline {
    /// It is of chroma.
    pub chroma: bool,
    /// Where it lies in the row of superblocks, and its size, in units.
    pub at: [usize; 2],
    pub size: [usize; 2],
    /// How long one is, across and down, in units.
    pub tx: [usize; 2],
    /// Its left edge and its upper one are smoothed.
    pub edges: [bool; 2],
    /// Upright ones of luma, level ones, and those of either chroma plane.
    pub levels: [u8; 4],
}
impl Edges {
    /// Makes ready for a picture. `wide`: its samples to a line, of luma; `room`: units that blocks may
    /// lie in beyond it.
    pub fn begin(&mut self, wide: usize, halved: u32) {
        for (c, above) in self.above.iter_mut().enumerate() {
            let halved = if c > 0 { halved } else { 0 };
            self.wide[c] = wide.div_ceil(4 << halved);
            self.stride[c] = self.wide[c] + 32;
            above.clear();
            above.resize(self.stride[c], Side::default());
        }
    }
    /// And for a row of superblocks of so many lines of units of luma.
    pub fn row(&mut self, lines: usize) {
        for (c, kinds) in self.kinds.iter_mut().enumerate() {
            for kinds in kinds {
                kinds.clear();
                kinds.resize(self.stride[usize::from(c > 0)] * lines, 0);
            }
        }
        self.left = Default::default();
    }
    /// Adds the edges of a transform (7.14.2).
    pub fn add(&mut self, of: &Outline) {
        let ([x, y], [wide, high], c) = (of.at, of.size, usize::from(of.chroma));
        let stride = self.stride[c];
        let most = if of.chroma { 1 } else { 2 };
        let long = |units: usize| (units.ilog2() as u8).min(most);
        let levels = |edge: usize| match of.chroma {
            true => [of.levels[2], of.levels[3]],
            false => [of.levels[edge]; 2],
        };
        // The level is that of this side, or, if there is none, of the other one.
        let kind = |own: Side, other: Side, i: usize| {
            let level = if own.levels[i] > 0 {
                own.levels[i]
            } else {
                other.levels[i]
            };
            match level {
                0 => 0,
                level => level | own.long.min(other.long) << 6,
            }
        };
        let planes = if of.chroma { 1..3 } else { 0..1 };
        let own = Side {
            long: long(of.tx[0]),
            levels: levels(0),
        };
        for (i, left) in self.left[c][y..y + high].iter_mut().enumerate() {
            if of.edges[0] {
                for plane in planes.clone() {
                    let which = usize::from(plane == 2);
                    self.kinds[plane][0][(y + i) * stride + x] = kind(own, *left, which);
                }
            }
            *left = own;
        }
        let own = Side {
            long: long(of.tx[1]),
            levels: levels(1),
        };
        for (i, above) in self.above[c][x..x + wide].iter_mut().enumerate() {
            if of.edges[1] {
                for plane in planes.clone() {
                    let which = usize::from(plane == 2);
                    self.kinds[plane][1][y * stride + x + i] = kind(own, *above, which);
                }
            }
            *above = own;
        }
    }
}

/// How strongly edges are smoothed, by level.
pub(super) struct Smooth {
    /// How far neighbours may differ for an edge to be one of coding: next to each other, and across
    /// the edge; and from where on they are rough.
    limits: [[i32; 3]; 64],
    depth: u32,
}
impl Smooth {
    pub fn new(sharpness: u8, depth: u32) -> Self {
        let less = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let sharpness = i32::from(sharpness);
        let limits = std::array::from_fn(|level| {
            let level = level as i32;
            let mut limit = level >> less;
            if sharpness > 0 {
                limit = limit.min(9 - sharpness);
            }
            let limit = limit.max(1);
            [limit, 2 * (level + 2) + limit, level >> 4].map(|v| v << (depth - 8))
        });
        Self { limits, depth }
    }
    /// Smooths plane `c` of a row of superblocks. `lines`: from its first line on, which lies `first`
    /// samples in, for the lines above it change, too; `high`: how many lines of units there are.
    pub fn row<S: Sample>(
        &self,
        edges: &Edges,
        c: usize,
        lines: &mut [S],
        first: usize,
        stride: usize,
        high: usize,
    ) {
        let of = usize::from(c > 0);
        let (wide, units) = (edges.wide[of], edges.stride[of]);
        for (way, kinds) in edges.kinds[c].iter().enumerate() {
            // From one sample across the edge to the next, and from one along it to the next.
            let (across, along) = if way == 0 { (1, stride) } else { (stride, 1) };
            for (y, kinds) in kinds.chunks_exact(units).take(high).enumerate() {
                for (x, kind) in kinds[..wide].iter().enumerate() {
                    if *kind == 0 {
                        continue;
                    }
                    let at = first + y * 4 * stride + x * 4;
                    for i in 0..4 {
                        self.one(lines, at + i * along, across, *kind, c > 0);
                    }
                }
            }
        }
    }
    /// One line of samples across an edge (7.14.6).
    fn one<S: Sample>(&self, all: &mut [S], at: usize, step: usize, kind: Kind, chroma: bool) {
        let [limit, across, rough] = self.limits[usize::from(kind & 63)];
        let reach = kind >> 6;
        let q = |i: usize| all[at + i * step].get();
        let p = |i: usize| all[at - (i + 1) * step].get();
        let far = |a: i32, b: i32| (a - b).abs();
        let near = far(p(1), p(0)).max(far(q(1), q(0)));
        let mut most = near;
        if reach > 0 {
            most = most.max(far(p(2), p(1))).max(far(q(2), q(1)));
            if !chroma {
                most = most.max(far(p(3), p(2))).max(far(q(3), q(2)));
            }
        }
        if most > limit || 2 * far(p(0), q(0)) + far(p(1), q(1)) / 2 > across {
            return;
        }
        let one = 1 << (self.depth - 8);
        let flat = |range: std::ops::Range<usize>| {
            range.fold(0, |v, i| v.max(far(p(i), p(0))).max(far(q(i), q(0)))) <= one
        };
        // How many samples on either side are changed.
        let many = match (reach, chroma) {
            (0, _) => 0,
            (_, true) if flat(1..3) => 2,
            (_, true) => 0,
            _ if !flat(1..4) => 0,
            (2, _) if flat(4..7) => 6,
            _ => 3,
        };
        if many == 0 {
            // The narrow one.
            let half = 128 << (self.depth - 8);
            let cut = |v: i32| v.clamp(-half, half - 1);
            let [p1, p0, q0, q1] = [p(1), p(0), q(0), q(1)].map(|v| v - half);
            let is_rough = near > rough;
            let by = if is_rough { cut(p1 - q1) } else { 0 };
            let by = cut(by + 3 * (q0 - p0));
            let (ahead, back) = (cut(by + 4) >> 3, cut(by + 3) >> 3);
            let mut put = |at: usize, v: i32| all[at] = S::of(cut(v) + half);
            put(at, q0 - ahead);
            put(at - step, p0 + back);
            if !is_rough {
                let outer = (ahead + 1) >> 1;
                put(at + step, q1 - outer);
                put(at - 2 * step, p1 + outer);
            }
            return;
        }
        // Means of those around each: the middle one, and in two cases those next to it, count twice.
        let n = many as i32;
        let twice = if many == 3 { 0 } else { 1 };
        let down = if many == 6 { 4 } else { 3 };
        let sample = |i: i32| if i < 0 { p((-1 - i) as usize) } else { q(i as usize) };
        let mut made = [0; 12];
        for (i, made) in (-n..n).zip(&mut made) {
            let sum: i32 = (-n..=n)
                .map(|j| {
                    let v = sample((i + j).clamp(-n - 1, n));
                    if j.abs() <= twice {
                        2 * v
                    } else {
                        v
                    }
                })
                .sum();
            *made = (sum + (1 << down >> 1)) >> down;
        }
        for (i, made) in made[..2 * many].iter().enumerate() {
            all[at + i * step - many * step] = S::of(*made);
        }
    }
}
