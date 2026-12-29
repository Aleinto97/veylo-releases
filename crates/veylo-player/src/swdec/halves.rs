//! Blocks that lie between the samples of another picture in halves, as MPEG's first formats take them
//! (7.6.4 of H.262): in the middle between two samples, two lines, or four samples.

use super::bands::Lines;
use super::lanes::U8x16;
use super::rows::RowsMut;

/// Writes a block, `W` samples (8 or 16) to a line, to the lines of `out`. `lines`: those it is taken
/// from, of `W` samples each, or `L`, which is one more, where it lies between two (`across`); and one
/// line more than it has where it lies between lines (`down`). `second`: what is left is the mean of it
/// and of what was there.
#[inline(always)]
pub(super) fn between<const W: usize, const L: usize>(
    lines: Lines<u8>,
    [across, down]: [bool; 2],
    out: RowsMut<u8, W>,
    second: bool,
) {
    match second {
        true => made::<W, L, true>(lines, [across, down], out),
        false => made::<W, L, false>(lines, [across, down], out),
    }
}
#[inline(never)]
fn made<const W: usize, const L: usize, const SECOND: bool>(
    lines: Lines<u8>,
    [across, down]: [bool; 2],
    mut out: RowsMut<u8, W>,
) {
    let mut put = |v: U8x16| {
        if let Some(out) = out.next() {
            let v = if SECOND { v.mean_8(load(out)) } else { v };
            out.copy_from_slice(&v.get()[..W]);
        }
    };
    match (across, down) {
        (false, false) => lines.each::<W>(|line| put(load(line))),
        (true, false) => lines.each::<L>(|line| put(load(line).mean_8(load(&line[1..])))),
        (false, true) => {
            let mut above = None;
            lines.each::<W>(|line| {
                let line = load(line);
                if let Some(above) = above.replace(line) {
                    put(line.mean_8(above));
                }
            });
        }
        (true, true) => {
            let mut above = None;
            lines.each::<L>(|line| {
                let sums = load(line).wide_sums(load(&line[1..]));
                if let Some([low, high]) = above.replace(sums) {
                    let low = low.add(sums[0]).rounded_bytes::<2>();
                    let high = match W {
                        8 => low,
                        _ => high.add(sums[1]).rounded_bytes::<2>(),
                    };
                    put(U8x16::halves([&low, &high]));
                }
            });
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
                between::<W, L>(
                    Lines::of(&from, 20, high + down),
                    [across > 0, down > 0],
                    RowsMut::new(&mut out, 24, high),
                    second,
                );
                for (i, out) in out.iter().enumerate() {
                    let (x, y) = (i % 24, i / 24);
                    let right = if x < W && y < high {
                        let at = |x: usize, y: usize| u32::from(from[y * 20 + x]);
                        let sum = at(x, y) + at(x + across, y) + at(x, y + down);
                        let made = (sum + at(x + across, y + down) + 2) >> 2;
                        // (Two samples counted twice each are rounded like one sum of two.)
                        match second {
                            true => (made + u32::from(was[i]) + 1) >> 1,
                            false => made,
                        }
                    } else {
                        was[i].into()
                    };
                    assert_eq!(
                        u32::from(*out),
                        right,
                        "{W} {across} {down} {second}: {x} {y}"
                    );
                }
            }
        }
        check::<16, 17>(&mut rng);
        check::<8, 9>(&mut rng);
    }
}
