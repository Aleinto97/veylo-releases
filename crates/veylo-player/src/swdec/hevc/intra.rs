//! The prediction of a block from the samples around it (8.4.4.2).

use super::super::bands::Sample;
use super::tables::{ANGLE, INVERSE_ANGLE};

/// The samples around a block of up to 32 x 32, from the lowest one on the left (0) over the corner
/// (`2 * n`) to the farthest one on the right (`4 * n`), and a few more for whoever reads ahead.
pub(super) type Around<S> = [S; 129 + 15];

/// Which of them are there: how many below the block on the left, beside it, above it and beyond that
/// on the right, and whether there is the corner.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct There {
    pub below: usize,
    pub left: usize,
    pub corner: bool,
    pub up: usize,
    pub right: usize,
}

/// How the edges of a prediction are treated.
#[derive(Clone, Copy, Debug)]
pub(super) struct Manner {
    /// The neighbours are smoothed first, where the mode wants it.
    pub smooth: bool,
    /// Those of a large flat block as well, more strongly.
    pub strong: bool,
    /// What lies along an edge is led over to what is beyond it.
    pub lead: bool,
    pub depth: u32,
}

/// Gives the samples that are not there the value of the one before them, and the first ones that of
/// the first there is (8.4.4.2.2).
pub(super) fn complete<S: Sample>(r: &mut Around<S>, n: usize, there: There, depth: u32) {
    let There {
        below,
        left,
        corner,
        up,
        right,
    } = there;
    if below == n && left == n && corner && up == n && right == n {
        return;
    }
    // The stretches that are there, in their order: [from, to).
    let stretches = [
        (n - below, n),
        (2 * n - left, 2 * n),
        (2 * n, 2 * n + usize::from(corner)),
        (2 * n + 1, 2 * n + 1 + up),
        (3 * n + 1, 3 * n + 1 + right),
    ];
    let mut some = stretches.into_iter().filter(|(from, to)| from < to);
    let Some((first, mut end)) = some.next() else {
        r[..=4 * n].fill(S::of(1 << (depth - 1)));
        return;
    };
    let value = r[first];
    r[..first].fill(value);
    for (from, to) in some {
        let value = r[end - 1];
        r[end..from].fill(value);
        end = to;
    }
    let value = r[end - 1];
    r[end..=4 * n].fill(value);
}

/// The neighbours smoothed before use (8.4.4.2.3).
fn smooth<S: Sample>(r: &mut Around<S>, n: usize, strong: bool, depth: u32) {
    if strong && n == 32 {
        let at = |i: usize| r[i].get();
        let (low, corner, right) = (at(0), at(2 * n), at(4 * n));
        let flat = |end: i32, middle: i32| (corner + end - 2 * middle).abs() < 1 << (depth - 5);
        if flat(right, at(3 * n)) && flat(low, at(n)) {
            for i in 1..64 {
                let k = i as i32;
                r[64 - i] = S::of(((64 - k) * corner + k * low + 32) >> 6);
                r[64 + i] = S::of(((64 - k) * corner + k * right + 32) >> 6);
            }
            return;
        }
    }
    let old = *r;
    for (out, v) in r[1..4 * n].iter_mut().zip(old.array_windows()) {
        let [a, b, c] = v.map(|v: S| v.get() as u32);
        *out = S::of(((a + 2 * b + c + 2) >> 2) as i32);
    }
}

/// Makes a block of `N` x `N` in `out` from the samples around it.
pub(super) fn predict<S: Sample>(
    out: &mut [S],
    stride: usize,
    n: usize,
    r: &mut Around<S>,
    mode: u8,
    manner: Manner,
) {
    if manner.smooth && mode != 1 && n != 4 {
        let far = (i32::from(mode) - 26)
            .abs()
            .min((i32::from(mode) - 10).abs());
        let least = match n {
            8 => 7,
            16 => 1,
            _ => 0,
        };
        // (Planar, mode 0, is far from both.)
        if far > least {
            smooth(r, n, manner.strong, manner.depth);
        }
    }
    match n {
        4 => predict_of::<S, 4>(out, stride, r, mode, manner),
        8 => predict_of::<S, 8>(out, stride, r, mode, manner),
        16 => predict_of::<S, 16>(out, stride, r, mode, manner),
        _ => predict_of::<S, 32>(out, stride, r, mode, manner),
    }
}

fn predict_of<S: Sample, const N: usize>(
    out: &mut [S],
    stride: usize,
    r: &Around<S>,
    mode: u8,
    manner: Manner,
) {
    let lines = out.chunks_mut(stride).take(N);
    let left = |i: usize| r[2 * N - 1 - i].get();
    let above: &[S; N] = r[2 * N + 1..].first_chunk().expect("there are as many");
    let corner = r[2 * N].get();
    let top = (1 << manner.depth) - 1;
    match mode {
        0 => {
            let (right, low) = (r[3 * N + 1].get(), r[N - 1].get());
            for (j, line) in lines.enumerate() {
                let Some(line) = line.first_chunk_mut::<N>() else {
                    return;
                };
                let (l, j) = (left(j), j as i32);
                // (Up to 12 bits of sample and 6 of weight: 16 bits do not hold all four.)
                for i in 0..N {
                    let along = (N - 1 - i) as i32 * l + (i + 1) as i32 * right;
                    let down = (N as i32 - 1 - j) * above[i].get() + (j + 1) * low;
                    line[i] = S::of((along + down + N as i32) >> (N.ilog2() + 1));
                }
            }
        }
        1 => {
            let sum: i32 = (0..N).map(|i| above[i].get() + left(i)).sum();
            let dc = (sum + N as i32) >> (N.ilog2() + 1);
            let lead = manner.lead && N < 32;
            for (j, line) in lines.enumerate() {
                let line = &mut line[..N];
                line.fill(S::of(dc));
                if !lead {
                    continue;
                }
                if j == 0 {
                    for (v, a) in line.iter_mut().zip(above) {
                        *v = S::of((a.get() + 3 * dc + 2) >> 2);
                    }
                    line[0] = S::of((left(0) + 2 * dc + above[0].get() + 2) >> 2);
                } else {
                    line[0] = S::of((left(j) + 3 * dc + 2) >> 2);
                }
            }
        }
        _ => {
            let angle = i32::from(ANGLE[usize::from(mode)]);
            let down = mode >= 18;
            // The edge the angle starts from, with the corner at 32; before it the other edge, as
            // seen along the angle.
            let mut edge = [S::default(); 32 + 65 + 15];
            if down {
                edge[32..=32 + 2 * N].copy_from_slice(&r[2 * N..=4 * N]);
            } else {
                for (k, v) in edge[32..=32 + 2 * N].iter_mut().enumerate() {
                    *v = r[2 * N - k];
                }
            }
            let last = (N as i32 * angle) >> 5;
            if last < -1 {
                let inverse = i32::from(INVERSE_ANGLE[usize::from(mode) - 11]);
                for k in last..0 {
                    let t = ((k * inverse + 128) >> 8) as usize;
                    edge[(32 + k) as usize] = if down { r[2 * N - t] } else { r[2 * N + t] };
                }
            }
            let line_of = |a: usize| -> [S; N] {
                let place = (a as i32 + 1) * angle;
                let part = (place & 31) as u32;
                let from = (33 + (place >> 5)) as usize;
                let mut made = [S::default(); N];
                if part == 0 {
                    made.copy_from_slice(&edge[from..from + N]);
                    return made;
                }
                let near: &[S] = &edge[from..=from + N];
                for i in 0..N {
                    let (a, b) = (near[i].get() as u32, near[i + 1].get() as u32);
                    made[i] = S::of((((32 - part) * a + part * b + 16) >> 5) as i32);
                }
                made
            };
            if down {
                for (a, line) in lines.enumerate() {
                    line[..N].copy_from_slice(&line_of(a));
                    // Straight down, the edge on the left still shines through a little.
                    if mode == 26 && manner.lead && N < 32 {
                        let v = above[0].get() + ((left(a) - corner) >> 1);
                        line[0] = S::of(v.clamp(0, top));
                    }
                }
            } else {
                let mut turned = turned(&std::array::from_fn(line_of));
                let mut first = turned[0];
                if mode == 10 && manner.lead && N < 32 {
                    for (v, a) in first.iter_mut().zip(above) {
                        *v = S::of((v.get() + ((a.get() - corner) >> 1)).clamp(0, top));
                    }
                }
                turned[0] = first;
                for (line, made) in lines.zip(&turned) {
                    line[..N].copy_from_slice(made);
                }
            }
        }
    }
}

/// Rows for columns, four at a time.
#[inline(always)]
fn turned<S: Sample, const N: usize>(c: &[[S; N]; N]) -> [[S; N]; N] {
    let mut out = [[S::default(); N]; N];
    for y in (0..N).step_by(4) {
        for x in (0..N).step_by(4) {
            for i in 0..4 {
                for k in 0..4 {
                    out[x + k][y + i] = c[y + i][x + k];
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is not there takes the value before it, wherever the holes are.
    #[test]
    fn holes_take_the_value_before_them() {
        for n in [4, 8, 16, 32] {
            for some in 0..32u32 {
                let part = |bit: u32| if some >> bit & 1 == 1 { n } else { 0 };
                let there = There {
                    below: part(0),
                    left: part(1),
                    corner: some & 4 > 0,
                    up: part(3),
                    right: part(4) / 2,
                };
                let is = |i: usize| match i {
                    i if i < n => i >= n - there.below,
                    i if i < 2 * n => i >= 2 * n - there.left,
                    i if i == 2 * n => there.corner,
                    i if i <= 3 * n => i <= 2 * n + there.up,
                    i => i <= 3 * n + there.right,
                };
                let first: Around<u16> = std::array::from_fn(|i| i as u16);
                let mut want = first;
                if let Some(known) = (0..=4 * n).find(|i| is(*i)) {
                    want[..known].fill(first[known]);
                    for i in known..=4 * n {
                        want[i] = if is(i) { first[i] } else { want[i - 1] };
                    }
                } else {
                    want[..=4 * n].fill(512);
                }
                let mut made = first;
                complete(&mut made, n, there, 10);
                assert_eq!(made[..=4 * n], want[..=4 * n], "{n} {there:?}");
            }
        }
    }
}
