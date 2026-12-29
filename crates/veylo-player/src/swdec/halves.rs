//! Blocks that lie between the samples of another picture in halves, as MPEG's first formats take them
//! (7.6.4 of H.262): in the middle between two samples, two lines, or four samples.

use super::lanes::U8x16;
use super::rows::{Rows, RowsMut};

/// Writes a block of `high` lines, `W` samples (8 or 16) to each, whose lines lie `stride` apart.
/// `from`: what it is taken from, whose lines lie `apart`: of `W` samples each, or `L`, which is one more,
/// where it lies between two (`across`); and one line more than it has where it lies between lines
/// (`down`). `second`: what is left is the mean of it and of what was there.
#[inline(always)]
pub(super) fn between<const W: usize, const L: usize>(
    (from, apart): (&[u8], usize),
    [across, down]: [bool; 2],
    (out, stride): (&mut [u8], usize),
    high: usize,
    second: bool,
) {
    let way = match (second, across, down) {
        (false, false, false) => way::<W, L, 0, false>,
        (false, true, false) => way::<W, L, 1, false>,
        (false, false, true) => way::<W, L, 2, false>,
        (false, true, true) => way::<W, L, 3, false>,
        (true, false, false) => way::<W, L, 0, true>,
        (true, true, false) => way::<W, L, 1, true>,
        (true, false, true) => way::<W, L, 2, true>,
        (true, true, true) => way::<W, L, 3, true>,
    };
    way(from, apart, out, stride, high);
}
/// `HOW`: 1 between samples, 2 between lines, 3 both.
#[inline(never)]
fn way<const W: usize, const L: usize, const HOW: u32, const SECOND: bool>(
    from: &[u8],
    apart: usize,
    out: &mut [u8],
    stride: usize,
    high: usize,
) {
    let put = |out: &mut [u8; W], v: U8x16| {
        let v = if SECOND { v.mean_8(load(out)) } else { v };
        out.copy_from_slice(&v.get()[..W]);
    };
    let out = RowsMut::<u8, W>::new(out, stride, high);
    match HOW {
        0 => {
            for (line, out) in Rows::<u8, W>::new(from, apart, high).onto(out) {
                put(out, load(line));
            }
        }
        1 => {
            for (line, out) in Rows::<u8, L>::new(from, apart, high).onto(out) {
                put(out, load(line).mean_8(load(&line[1..])));
            }
        }
        2 => {
            let mut lines = Rows::<u8, W>::new(from, apart, high + 1);
            let mut above = lines.next().map(|line| load(line));
            for (line, out) in lines.onto(out) {
                let line = load(line);
                if let Some(above) = above.replace(line) {
                    put(out, line.mean_8(above));
                }
            }
        }
        _ => {
            let mut lines = Rows::<u8, L>::new(from, apart, high + 1);
            let sums = |line: &[u8; L]| load(line).wide_sums(load(&line[1..]));
            let mut above = lines.next().map(sums);
            for (line, out) in lines.onto(out) {
                let sums = sums(line);
                let Some([low, high]) = above.replace(sums) else {
                    break;
                };
                let low = low.add(sums[0]).rounded_bytes::<2>();
                let high = match W {
                    8 => low,
                    _ => high.add(sums[1]).rounded_bytes::<2>(),
                };
                put(out, U8x16::halves([&low, &high]));
            }
        }
    }
}
/// Sixteen samples, or eight of which each stands twice.
#[inline(always)]
fn load(line: &[u8]) -> U8x16 {
    if let Some(all) = line.first_chunk::<16>() {
        return U8x16::of(*all);
    }
    let half = line.first_chunk::<8>().expect("eight at least");
    U8x16::halves([half, half])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Blocks are those of the standard's words, wherever they lie.
    #[test]
    fn samples_lie_in_the_middle() {
        let mut rng = Rng(3);
        fn check<const W: usize, const L: usize>(rng: &mut Rng) {
            for round in 0..400 {
                let from: Vec<u8> = (0..20 * 17).map(|_| rng.next() as u8).collect();
                let was: Vec<u8> = (0..24 * 16).map(|_| rng.next() as u8).collect();
                let [across, down] = [round & 1, round >> 1 & 1];
                let (second, high) = (round & 4 > 0, [4, 8, 16][round % 3]);
                let mut out = was.clone();
                let part = [across > 0, down > 0];
                between::<W, L>((&from, 20), part, (&mut out, 24), high, second);
                for (i, out) in out.iter().enumerate() {
                    let (x, y) = (i % 24, i / 24);
                    let right = if x < W && y < high {
                        let at = |x: usize, y: usize| u32::from(from[y * 20 + x]);
                        // (Two samples counted twice each are rounded like one sum of two.)
                        let sum = at(x, y) + at(x + across, y) + at(x, y + down);
                        let made = (sum + at(x + across, y + down) + 2) >> 2;
                        match second {
                            true => (made + u32::from(was[i]) + 1) >> 1,
                            false => made,
                        }
                    } else {
                        was[i].into()
                    };
                    assert_eq!(u32::from(*out), right, "{W} {part:?} {second}: {x} {y}");
                }
            }
        }
        check::<16, 17>(&mut rng);
        check::<8, 9>(&mut rng);
    }
}
