//! Blocks that turn and stretch as they move (sections 7.11.3.6 to 7.11.3.8): how much, out of the
//! motions of the blocks beside them, and the two steps that is done in.

use super::moves::Far;

/// Where a place goes: across `(of[2] * x + of[3] * y + of[0]) / 2^16`, and down
/// `(of[4] * x + of[5] * y + of[1]) / 2^16`.
pub(super) type Warp = [i32; 6];
/// So much is a sample.
const ONE: i32 = 1 << 16;

/// The same in two steps: first across, which changes from sample to sample and from line to line,
/// then down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shear {
    pub alpha: i32,
    pub beta: i32,
    pub gamma: i32,
    pub delta: i32,
}

/// A number whose product, divided by `2^` the other one, is that divided by `d` (7.11.3.7).
fn divisor(d: i64) -> (i64, u32) {
    /// `2^14` divided by 256 parts between one and two.
    const PARTS: [u16; 257] = {
        let mut out = [0; 257];
        let mut i = 0;
        while i < 257 {
            out[i] = ((1 << 23) / (256 + i as u32)).div_ceil(2) as u16;
            i += 1;
        }
        out
    };
    let long = d.unsigned_abs().max(1).ilog2();
    let rest = d.unsigned_abs() - (u64::from(d != 0) << long);
    let part = match long > 8 {
        true => (rest + (1 << (long - 8) >> 1)) >> (long - 8),
        false => rest << (8 - long),
    };
    let by = i64::from(PARTS[part.min(256) as usize]);
    (if d < 0 { -by } else { by }, long + 14)
}
/// Divided by `2^by`, to the nearest number, halves away from zero. (No product here comes near what
/// 128 bits hold.)
fn rounded(v: i128, by: u32) -> i64 {
    let half = (1i128 << by) >> 1;
    let v = if v < 0 {
        -((-v + half) >> by)
    } else {
        (v + half) >> by
    };
    v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// `None` for one that turns or stretches too much for that.
pub(super) fn shear(warp: &Warp) -> Option<Shear> {
    if warp[2] <= 0 {
        return None;
    }
    let short = |v: i64| v.clamp(-32768, 32767) as i32;
    let (by, down) = divisor(i64::from(warp[2]));
    let whole = |v: i64| rounded(i128::from(v) * i128::from(by), down);
    let gamma = whole(i64::from(warp[4]) << 16);
    let delta =
        i64::from(warp[5]) - whole(i64::from(warp[3]) * i64::from(warp[4])) - i64::from(ONE);
    let coarse = |v: i32| (rounded(i128::from(v), 6) << 6) as i32;
    let it = Shear {
        alpha: coarse(short(i64::from(warp[2]) - i64::from(ONE))),
        beta: coarse(short(i64::from(warp[3]))),
        gamma: coarse(short(gamma)),
        delta: coarse(short(delta)),
    };
    let across = 4 * it.alpha.abs() + 7 * it.beta.abs();
    let down = 4 * it.gamma.abs() + 4 * it.delta.abs();
    (across < ONE && down < ONE).then_some(it)
}

/// The middle of a block beside this one, and where its motion takes it, in eighths of a sample: down,
/// across, down, across.
pub(super) type Sample = [i32; 4];
/// What fits the motions of its neighbours best (7.11.3.8). `middle`: that of the block, down and
/// across, in samples.
pub(super) fn fitted(samples: &[Sample], middle: [i32; 2], far: Far) -> Option<Warp> {
    let product = |a: i32, b: i32| i64::from(((a * b) >> 2) + (a + b));
    let (mut a, mut x, mut y) = ([[0i64; 2]; 2], [0i64; 2], [0i64; 2]);
    let from = middle.map(|v| v * 8);
    let to = [from[0] + i32::from(far[0]), from[1] + i32::from(far[1])];
    for s in samples {
        let (sy, sx) = (s[0] - from[0], s[1] - from[1]);
        let (dy, dx) = (s[2] - to[0], s[3] - to[1]);
        if (sx - dx).abs() < 256 && (sy - dy).abs() < 256 {
            a[0][0] += product(sx, sx) + 8;
            a[0][1] += product(sx, sy) + 4;
            a[1][1] += product(sy, sy) + 8;
            x[0] += product(sx, dx) + 8;
            x[1] += product(sy, dx) + 4;
            y[0] += product(sx, dy) + 4;
            y[1] += product(sy, dy) + 8;
        }
    }
    let det = a[0][0] * a[1][1] - a[0][1] * a[0][1];
    if det == 0 {
        return None;
    }
    let (mut by, down) = divisor(det);
    let down = if down < 16 {
        by <<= 16 - down;
        0
    } else {
        down - 16
    };
    let whole = |v: i64| rounded(i128::from(v) * i128::from(by), down);
    let most = (1i64 << 13) - 1;
    let apart = |v: i64| whole(v).clamp(-most, most) as i32;
    let along = |v: i64| {
        let one = i64::from(ONE);
        whole(v).clamp(one - most, one + most) as i32
    };
    let of = [
        along(a[1][1] * x[0] - a[0][1] * x[1]),
        apart(-a[0][1] * x[0] + a[0][0] * x[1]),
        apart(a[1][1] * y[0] - a[0][1] * y[1]),
        along(-a[0][1] * y[0] + a[0][0] * y[1]),
    ];
    let [down, across] = middle.map(i64::from);
    let rest = |far: i16, x: i64, y: i64| {
        let v = (i64::from(far) << 13) - (across * x + down * y);
        v.clamp(-(1 << 23), (1 << 23) - 1) as i32
    };
    let one = |v: i32| i64::from(v) - i64::from(ONE);
    Some([
        rest(far[1], one(of[0]), i64::from(of[1])),
        rest(far[0], i64::from(of[2]), one(of[3])),
        of[0],
        of[1],
        of[2],
        of[3],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_divides_as_told() {
        for d in [1i64, 2, 3, 255, 256, 257, 65536, 70000, 1 << 40, -5, -70000] {
            let (by, down) = divisor(d);
            for v in [0i64, 1 << 20, 12_345_678, -(1 << 30)] {
                let (made, right) = (rounded(i128::from(v) * i128::from(by), down), v / d);
                let off = (made - right).unsigned_abs();
                assert!(
                    off <= right.unsigned_abs() / 256 + 1,
                    "{v} / {d}: {made}, {right}"
                );
            }
        }
    }
    /// Neighbours that all move alike make next to no warp (a division is only nearly right), and those
    /// that turn make that one.
    #[test]
    fn a_warp_is_that_of_the_neighbours() {
        let middle = [131, 259];
        let sample = |down: i32, across: i32, warp: &dyn Fn(i32, i32) -> [i32; 2]| {
            let (y, x) = ((middle[0] + down) * 8, (middle[1] + across) * 8);
            let [ty, tx] = warp(y, x);
            [y, x, ty, tx]
        };
        let around = [(-20, 0), (-20, 16), (0, -20), (16, -20)];
        let still = around.map(|(down, across)| sample(down, across, &|y, x| [y + 24, x - 40]));
        let near = |v: i32, right: i32| (v - right).abs() < ONE / 128;
        let warp = fitted(&still, middle, [24, -40]).unwrap();
        assert!(near(warp[2], ONE) && near(warp[5], ONE), "{warp:?}");
        assert_eq!(warp[3..5], [0, 0]);
        // (Its middle moves as the block does.)
        let [y, x] = middle;
        assert_eq!(warp[2] * x + warp[0], ONE * x - (40 << 13));
        assert_eq!(warp[5] * y + warp[1], ONE * y + (24 << 13));
        assert!(shear(&warp).is_some());
        let turned = around.map(|(down, across)| {
            sample(down, across, &|y, x| {
                let (y0, x0) = (middle[0] * 8, middle[1] * 8);
                [y + (x - x0) / 32, x - (y - y0) / 32]
            })
        });
        let warp = fitted(&turned, middle, [0, 0]).unwrap();
        assert!(
            near(warp[3], -ONE / 32) && near(warp[4], ONE / 32),
            "{warp:?}"
        );
        assert!(near(warp[2], ONE) && near(warp[5], ONE), "{warp:?}");
        assert!(shear(&warp).is_some());
        assert_eq!(shear(&[0, 0, ONE, ONE / 4, 0, ONE]), None);
        assert_eq!(fitted(&[], middle, [0, 0]), None);
    }
}
