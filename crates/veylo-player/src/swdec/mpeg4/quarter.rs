//! Blocks that lie between the samples of another picture in quarters (7.6.2.2 of ISO/IEC 14496-2).
//!
//! The samples half-way between two come from eight around them; what lies beyond the block itself is not
//! looked at: there, its own samples come once more, the other way round. Those a quarter of the way lie in
//! the middle between a half and the nearer whole one. All of that is done across first, and then down.

use super::super::halves::{between, Blend};
use super::super::lanes::{I16x8, Tap, U8x16, Weighed};
use super::super::rows::{Rows, RowsMut};

/// Writes a block of `N` lines, `N` samples (16 or 8) to each, whose lines lie `stride` apart. `from`: what
/// it is taken from, whose lines lie `apart`: `L` samples to each, one more than it has, and one line more.
/// `[across, down]`: how many quarters it lies between two of them.
#[inline(always)]
pub(super) fn quarters<const N: usize, const L: usize>(
    (from, apart): (&[u8], usize),
    [across, down]: [u32; 2],
    (out, stride): (&mut [u8], usize),
    blend: Blend,
) {
    if [across, down] == [0; 2] {
        return between::<N, L>((from, apart), [false; 2], (out, stride), N, blend);
    }
    let way = match blend {
        Blend::Put => way::<N, L, false, false>,
        Blend::PutDown => way::<N, L, true, false>,
        Blend::Mean => way::<N, L, false, true>,
    };
    way(from, apart, [across, down], out, stride);
}
/// `DOWN`: what lies in the middle is rounded down; `SECOND`: what is left is the mean of it and of what was
/// there.
#[inline(never)]
fn way<const N: usize, const L: usize, const DOWN: bool, const SECOND: bool>(
    from: &[u8],
    apart: usize,
    [across, down]: [u32; 2],
    out: &mut [u8],
    stride: usize,
) {
    let taps = [-1, 3, -6, 20, 20, -6, 3, -1].map(Tap::of);
    let halves = |from: [Weighed; 8]| {
        let less = I16x8::all(if DOWN { 1 } else { 0 });
        if N == 8 {
            let sums = Weighed::sums_half(from, &taps).sub(less);
            return U8x16::of(I16x8::settled::<5>([sums, sums]));
        }
        let sums = Weighed::sums(from, &taps).map(|sums| sums.sub(less));
        U8x16::of(I16x8::settled::<5>(sums))
    };
    let middle = |a: U8x16, b: U8x16| if DOWN { a.mean_down_8(b) } else { a.mean_8(b) };
    let many = N + usize::from(down > 0);
    let mut lines = [U8x16::all(0); 17];
    for (line, from) in lines.iter_mut().zip(Rows::<u8, L>::new(from, apart, many)) {
        if across == 0 {
            *line = load(from);
            continue;
        }
        // (The first three and the last three once more, the other way round.)
        let half = if N == 8 {
            let mut all = [0; 16];
            all[3..12].copy_from_slice(&from[..9]);
            (all[0], all[1], all[2]) = (from[2], from[1], from[0]);
            (all[12], all[13], all[14]) = (from[8], from[7], from[6]);
            halves(Weighed::places_half(&all))
        } else {
            let mut all = [0; 24];
            all[3..20].copy_from_slice(&from[..17]);
            (all[0], all[1], all[2]) = (from[2], from[1], from[0]);
            (all[20], all[21], all[22]) = (from[16], from[15], from[14]);
            halves(Weighed::places(&all))
        };
        *line = match across {
            1 => middle(half, load(from)),
            3 => middle(half, load(&from[1..])),
            _ => half,
        };
    }
    let put = |out: &mut [u8; N], v: U8x16| {
        let v = if SECOND { v.mean_8(load(out)) } else { v };
        out.copy_from_slice(&v.get()[..N]);
    };
    let out = RowsMut::<u8, N>::new(out, stride, N);
    if down == 0 {
        for (out, line) in out.zip(lines) {
            put(out, line);
        }
        return;
    }
    let ready = lines.map(|line| Weighed::of(line.get()));
    for (y, out) in out.enumerate() {
        let half = halves(std::array::from_fn(|k| {
            let at = y + k;
            // (Likewise, above and below.)
            ready[match at {
                0..3 => 2 - at,
                _ if at - 3 > N => 2 * N + 1 - (at - 3),
                _ => at - 3,
            }]
        }));
        let v = match down {
            1 => middle(half, lines[y]),
            3 => middle(half, lines[y + 1]),
            _ => half,
        };
        put(out, v);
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
