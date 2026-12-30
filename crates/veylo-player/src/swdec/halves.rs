//! Blocks that lie between the samples of another picture in halves, as MPEG's first formats take them
//! (7.6.4 of H.262): in the middle between two samples, two lines, or four samples.

use super::lanes::{I16x8, U8x16};
use super::rows::{Rows, RowsMut};

/// What becomes of a block.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Blend {
    /// It is written to its place.
    Put,
    /// So it is, and what lies in the middle between two numbers was rounded down on the way, not up.
    PutDown,
    /// What is left is the mean of it and of what was there.
    Mean,
}
/// Writes a block of `high` lines, `W` samples (8 or 16) to each, whose lines lie `stride` apart.
/// `from`: what it is taken from, whose lines lie `apart`: of `W` samples each, or `L`, which is one more,
/// where it lies between two (`across`); and one line more than it has where it lies between lines
/// (`down`).
#[inline(always)]
pub(super) fn between<const W: usize, const L: usize>(
    (from, apart): (&[u8], usize),
    [across, down]: [bool; 2],
    (out, stride): (&mut [u8], usize),
    high: usize,
    blend: Blend,
) {
    let way = match (blend, across, down) {
        // (Nothing is rounded.)
        (Blend::Put | Blend::PutDown, false, false) => way::<W, L, 0, false, false>,
        (Blend::Put, true, false) => way::<W, L, 1, false, false>,
        (Blend::Put, false, true) => way::<W, L, 2, false, false>,
        (Blend::Put, true, true) => way::<W, L, 3, false, false>,
        (Blend::PutDown, true, false) => way::<W, L, 1, true, false>,
        (Blend::PutDown, false, true) => way::<W, L, 2, true, false>,
        (Blend::PutDown, true, true) => way::<W, L, 3, true, false>,
        (Blend::Mean, false, false) => way::<W, L, 0, false, true>,
        (Blend::Mean, true, false) => way::<W, L, 1, false, true>,
        (Blend::Mean, false, true) => way::<W, L, 2, false, true>,
        (Blend::Mean, true, true) => way::<W, L, 3, false, true>,
    };
    way(from, apart, out, stride, high);
}
/// `PLACE`: 1 between samples, 2 between lines, 3 both. `DOWN`: what is in the middle is rounded down;
/// `SECOND`: what is left is the mean of it and of what was there.
#[inline(never)]
fn way<const W: usize, const L: usize, const PLACE: u32, const DOWN: bool, const SECOND: bool>(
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
    let middle = |a: U8x16, b: U8x16| if DOWN { a.mean_down_8(b) } else { a.mean_8(b) };
    let out = RowsMut::<u8, W>::new(out, stride, high);
    match PLACE {
        0 => {
            for (line, out) in Rows::<u8, W>::new(from, apart, high).onto(out) {
                put(out, load(line));
            }
        }
        1 => {
            for (line, out) in Rows::<u8, L>::new(from, apart, high).onto(out) {
                put(out, middle(load(line), load(&line[1..])));
            }
        }
        2 => {
            let mut lines = Rows::<u8, W>::new(from, apart, high + 1);
            let mut above = lines.next().map(|line| load(line));
            for (line, out) in lines.onto(out) {
                let line = load(line);
                if let Some(above) = above.replace(line) {
                    put(out, middle(line, above));
                }
            }
        }
        _ => {
            let mut lines = Rows::<u8, L>::new(from, apart, high + 1);
            let sums = |line: &[u8; L]| load(line).wide_sums(load(&line[1..]));
            let less = I16x8::all(1);
            let quarter = |a: I16x8, b: I16x8| {
                let sum = a.add(b);
                let sum = if DOWN { sum.sub(less) } else { sum };
                sum.rounded_bytes::<2>()
            };
            let mut above = lines.next().map(sums);
            for (line, out) in lines.onto(out) {
                let sums = sums(line);
                let Some(all) = above.replace(sums) else {
                    break;
                };
                let low = quarter(all[0], sums[0]);
                let high = match W {
                    8 => low,
                    _ => quarter(all[1], sums[1]),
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
                let blend = [Blend::Put, Blend::PutDown, Blend::Mean][round / 4 % 3];
                let high = [4, 8, 16][round % 3];
                let mut out = was.clone();
                let part = [across > 0, down > 0];
                between::<W, L>((&from, 20), part, (&mut out, 24), high, blend);
                for (i, out) in out.iter().enumerate() {
                    let (x, y) = (i % 24, i / 24);
                    let right = if x < W && y < high {
                        let at = |x: usize, y: usize| u32::from(from[y * 20 + x]);
                        // (Two samples counted twice each are rounded like one sum of two.)
                        let sum = at(x, y) + at(x + across, y) + at(x, y + down);
                        let more = if blend == Blend::PutDown { 1 } else { 2 };
                        let made = (sum + at(x + across, y + down) + more) >> 2;
                        match blend {
                            Blend::Mean => (made + u32::from(was[i]) + 1) >> 1,
                            _ => made,
                        }
                    } else {
                        was[i].into()
                    };
                    assert_eq!(u32::from(*out), right, "{W} {part:?}: {x} {y}");
                }
            }
        }
        check::<16, 17>(&mut rng);
        check::<8, 9>(&mut rng);
    }
}
