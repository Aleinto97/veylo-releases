//! The filter over the edges of squares, and of the squares of 4 x 4 within them (section 15): sixteen
//! samples along an edge at once, of luma or of both planes of chroma.

use super::super::kit::widest;
use super::super::lanes::{columns_of, rows_of, I16x8, U8x16};
use super::super::rows::RowsMut;
use super::super::smooth::Row as _;
use super::header::Header;

/// How strongly the edges of a square are smoothed.
#[derive(Clone, Copy)]
struct Limits {
    /// How much the samples at the edge may differ: at that of the square, and within it.
    outer: u8,
    inner: u8,
    /// How much those beside each other on either side may.
    side: u8,
    /// From how much on they say that there is an edge in the film itself.
    rough: u8,
}
/// By level, for one picture (15.4).
pub(super) struct Smooth {
    limits: [Limits; 64],
    simple: bool,
}
impl Smooth {
    pub fn new(header: &Header) -> Self {
        let sharpness = header.sharpness;
        let limits = std::array::from_fn(|level| {
            let level = level as u8;
            let mut side = level;
            if sharpness > 0 {
                side >>= if sharpness > 4 { 2 } else { 1 };
                side = side.min(9 - sharpness);
            }
            let side = side.max(1);
            let rough = match (level, header.key) {
                (0..15, _) => 0,
                (15..40, true) | (15..20, false) => 1,
                (40.., true) | (20..40, false) => 2,
                _ => 3,
            };
            Limits {
                outer: (level + 2) * 2 + side,
                inner: level * 2 + side,
                side,
                rough,
            }
        });
        Self {
            limits,
            simple: header.simple,
        }
    }
    /// Smooths the edges of a square: those to its left and above it, where others are (`there`), and those
    /// within it if `inside` says so. `now`: the lines at hand, `before`: those that end where they begin;
    /// `at`: its place in luma.
    #[inline(never)]
    pub fn square(
        &self,
        planes: &mut [Lines; 3],
        arg2: [usize; 2],
        level: u8,
        inside: bool,
        there: [bool; 2],
    ) {
        widest(
            #[inline(always)]
            || self.square_made(planes, arg2, level, inside, there),
        )
    }
    #[inline(always)]
    fn square_made(
        &self,
        planes: &mut [Lines; 3],
        [x, y]: [usize; 2],
        level: u8,
        inside: bool,
        there: [bool; 2],
    ) {
        if level == 0 {
            return;
        }
        let limits = &self.limits[usize::from(level & 63)];
        let [luma, u, v] = planes;
        if self.simple {
            return simple(luma, [x, y], limits, inside, there);
        }
        match (there[0], inside) {
            (true, false) => luma.upright(x, y, limits),
            (_, true) => luma.all_upright(x, y, limits, there[0]),
            _ => {}
        }
        if there[1] {
            luma.level::<true>(x, y, limits);
        }
        if inside {
            for y in [y + 4, y + 8, y + 12] {
                luma.level::<false>(x, y, limits);
            }
        }
        let (x, y) = (x / 2, y / 2);
        if there[0] {
            both_upright::<true>([u, v], x, y, limits);
        }
        if inside {
            both_upright::<false>([u, v], x + 4, y, limits);
        }
        if there[1] {
            both_level::<true>([u, v], x, y, limits);
        }
        if inside {
            both_level::<false>([u, v], x, y + 4, limits);
        }
    }
}
/// The lines of a plane that are at hand, and those that end where they begin.
pub(super) struct Lines<'a> {
    pub now: &'a mut [u8],
    pub before: &'a mut [u8],
    pub stride: usize,
}
/// Four samples before an edge and four behind it, sixteen times.
type Across = [U8x16; 8];

impl Lines<'_> {
    /// The edge at `x` alone, sixteen lines of it.
    #[inline(always)]
    fn upright(&mut self, x: usize, y: usize, limits: &Limits) {
        let from = y * self.stride + x - 4;
        let lines = RowsMut::<u8, 8>::new(&mut self.now[from..], self.stride, 16);
        let lines: [&mut [u8; 8]; 16] = { lines }.some::<16>().expect("as many");
        let mut all = columns_of(std::array::from_fn(|i| *lines[i]));
        if smooth::<true>(&mut all, limits) {
            for (line, new) in lines.into_iter().zip(rows_of(all)) {
                *line = new;
            }
        }
    }
    /// And those within a square as well, which are turned but once for all four: from four samples before
    /// it to four behind it (there is room for these).
    #[inline(always)]
    fn all_upright(&mut self, x: usize, y: usize, limits: &Limits, first: bool) {
        let from = y * self.stride + x - if first { 4 } else { 0 };
        let lines = RowsMut::<u8, 24>::new(&mut self.now[from..], self.stride, 16);
        let mut lines: [&mut [u8; 24]; 16] = { lines }.some::<16>().expect("as many");
        let mut all = [U8x16::all(0); 24];
        for (i, eight) in all.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            *eight = columns_of(std::array::from_fn(|y| {
                *lines[y][i * 8..].first_chunk().expect("eight")
            }));
        }
        let mut changed = [false; 4];
        // (Where nothing is to the left there are no four before it.)
        let edges = if first { 0..4 } else { 0..3 };
        for (i, changed) in edges.zip(&mut changed) {
            let around = all[i * 4..][..8].first_chunk_mut().expect("eight");
            *changed = match first && i == 0 {
                true => smooth::<true>(around, limits),
                false => smooth::<false>(around, limits),
            };
        }
        for (i, eight) in all.as_chunks::<8>().0.iter().enumerate() {
            // (An edge lies in the middle of each eight, and one before and behind it.)
            let near = [i * 2, (i * 2 + 1).min(3), (i * 2).saturating_sub(1)];
            if near.iter().any(|edge| changed.get(*edge) == Some(&true)) {
                for (line, new) in lines.iter_mut().zip(rows_of(*eight)) {
                    *line[i * 8..].first_chunk_mut().expect("eight") = new;
                }
            }
        }
    }
    /// The eight lines around an edge above line `y`, of `N` samples each.
    #[inline(always)]
    fn around<const N: usize>(&mut self, x: usize, y: usize) -> [&mut [u8; N]; 8] {
        let stride = self.stride;
        if y > 0 {
            let from = (y - 4) * stride + x;
            let lines = RowsMut::<u8, N>::new(&mut self.now[from..], stride, 8);
            return { lines }.some::<8>().expect("as many");
        }
        let from = self.before.len() - 4 * stride + x;
        let above = RowsMut::<u8, N>::new(&mut self.before[from..], stride, 4);
        let below = RowsMut::<u8, N>::new(&mut self.now[x..], stride, 4);
        let [a, b, c, d] = { above }.some::<4>().expect("as many");
        let [e, f, g, h] = { below }.some::<4>().expect("as many");
        [a, b, c, d, e, f, g, h]
    }
    #[inline(always)]
    fn level<const OUTER: bool>(&mut self, x: usize, y: usize, limits: &Limits) {
        let lines = self.around::<16>(x, y);
        let mut all: Across = std::array::from_fn(|i| U8x16::of(*lines[i]));
        if smooth::<OUTER>(&mut all, limits) {
            for (line, new) in lines.into_iter().zip(all) {
                *line = new.get();
            }
        }
    }
}
/// The same for both planes of chroma, eight lines of each.
#[inline(always)]
fn both_upright<const OUTER: bool>(planes: [&mut Lines; 2], x: usize, y: usize, limits: &Limits) {
    let [u, v] = planes.map(|plane| {
        let from = y * plane.stride + x - 4;
        let lines = RowsMut::<u8, 8>::new(&mut plane.now[from..], plane.stride, 8);
        { lines }.some::<8>().expect("as many")
    });
    let mut all = columns_of(std::array::from_fn(|i| match i {
        0..8 => *u[i],
        _ => *v[i - 8],
    }));
    if smooth::<OUTER>(&mut all, limits) {
        for (line, new) in u.into_iter().chain(v).zip(rows_of(all)) {
            *line = new;
        }
    }
}
#[inline(always)]
fn both_level<const OUTER: bool>(planes: [&mut Lines; 2], x: usize, y: usize, limits: &Limits) {
    let [u, v] = planes.map(|plane| plane.around::<8>(x, y));
    let mut all: Across = std::array::from_fn(|i| U8x16::halves([&*u[i], &*v[i]]));
    if smooth::<OUTER>(&mut all, limits) {
        for ((u, v), new) in u.into_iter().zip(v).zip(all) {
            let new = new.get();
            u.copy_from_slice(&new[..8]);
            v.copy_from_slice(&new[8..]);
        }
    }
}

/// Whether anything changed.
#[inline(always)]
fn smooth<const OUTER: bool>(all: &mut Across, limits: &Limits) -> bool {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *all;
    let limit = if OUTER { limits.outer } else { limits.inner };
    let near = p1.apart(p0).max_8(q1.apart(q0));
    let far = p3.apart(p2).max_8(p2.apart(p1));
    let far = far.max_8(q3.apart(q2)).max_8(q2.apart(q1)).max_8(near);
    let step = p0.apart(q0).step(p1.apart(q1));
    let on = far.up_to(U8x16::all(limits.side));
    let on = on.and_8(step.up_to(U8x16::all(limit)));
    if !on.any() {
        return false;
    }
    let rough = on.and_not(near.up_to(U8x16::all(limits.rough)));
    if !OUTER {
        [all[2], all[3], all[4], all[5]] = U8x16::narrow([p1, p0, q0, q1], on, rough, 8);
        return true;
    }
    // Where it is rough the two inner ones alone change; elsewhere three on either side, by so many 128ths
    // of about twice the step: 27, 18 and 9.
    let made = U8x16::narrow([p1, p0, q0, q1], rough, rough, 8);
    let [a, b, c, d] = [p1, p0, q0, q1].map(U8x16::around_half);
    let inner = c.sub_signed(b);
    let by = a.sub_signed(d);
    let by = by.add_signed(inner).add_signed(inner).add_signed(inner);
    let by = by.and_8(on.and_not(rough));
    // (As numbers from 0 on, 128 more than they are.)
    let [low, high] = by.around_half().wide();
    let parts = |times: i16| {
        let more = I16x8::all(128 * 128 + 63 - 128 * times);
        let half = |v: I16x8| {
            v.mul(I16x8::all(times))
                .add(more)
                .down_unsigned::<7>()
                .bytes()
        };
        U8x16::halves([&half(low), &half(high)]).around_half()
    };
    let change = |before: U8x16, behind: U8x16, times: i16| {
        let by = parts(times);
        let before = before.around_half().add_signed(by).around_half();
        let behind = behind.around_half().sub_signed(by).around_half();
        (before, behind)
    };
    (all[3], all[4]) = change(made[1], made[2], 27);
    (all[2], all[5]) = change(p1, q1, 18);
    (all[1], all[6]) = change(p2, q2, 9);
    true
}

/// The simple filter (15.2): over luma alone, and over the two samples next to an edge.
fn simple(luma: &mut Lines, [x, y]: [usize; 2], limits: &Limits, inside: bool, there: [bool; 2]) {
    let one = |all: &mut Across, limit: u8| {
        let [_, _, p1, p0, q0, q1, ..] = *all;
        let step = p0.apart(q0).step(p1.apart(q1));
        let on = step.up_to(U8x16::all(limit));
        [all[2], all[3], all[4], all[5]] = U8x16::narrow([p1, p0, q0, q1], on, on, 8);
    };
    let upright = |luma: &mut Lines, x: usize, limit: u8| {
        let from = y * luma.stride + x - 4;
        let lines = RowsMut::<u8, 8>::new(&mut luma.now[from..], luma.stride, 16);
        let lines = { lines }.some::<16>().expect("as many");
        let mut all = columns_of(std::array::from_fn(|i| *lines[i]));
        one(&mut all, limit);
        for (line, new) in lines.into_iter().zip(rows_of(all)) {
            *line = new;
        }
    };
    if there[0] {
        upright(luma, x, limits.outer);
    }
    if inside {
        for x in [x + 4, x + 8, x + 12] {
            upright(luma, x, limits.inner);
        }
    }
    let level = |luma: &mut Lines, y: usize, limit: u8| {
        let lines = luma.around::<16>(x, y);
        let mut all: Across = std::array::from_fn(|i| U8x16::of(*lines[i]));
        one(&mut all, limit);
        for (line, new) in lines.into_iter().zip(all) {
            *line = new.get();
        }
    };
    if there[1] {
        level(luma, y, limits.outer);
    }
    if inside {
        for y in [y + 4, y + 8, y + 12] {
            level(luma, y, limits.inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    fn c(v: i32) -> i32 {
        v.clamp(-128, 127)
    }
    /// The filter as the standard tells it, for one line across an edge.
    fn book(s: &mut [i32; 8], outer: bool, limit: i32, side: i32, rough: i32) {
        let [p3, p2, p1, p0, q0, q1, q2, q3] = *s;
        let apart = |a: i32, b: i32| (a - b).abs();
        let on = apart(p0, q0) * 2 + apart(p1, q1) / 2 <= limit
            && [(p3, p2), (p2, p1), (p1, p0), (q3, q2), (q2, q1), (q1, q0)]
                .iter()
                .all(|(a, b)| apart(*a, *b) <= side);
        if !on {
            return;
        }
        let rough = apart(p1, p0) > rough || apart(q1, q0) > rough;
        let [p2, p1, p0, q0, q1, q2] = [p2, p1, p0, q0, q1, q2].map(|v| v - 128);
        let back = |v: i32| c(v) + 128;
        let adjust = |s: &mut [i32; 8], taps: bool| {
            let a = c(if taps { c(p1 - q1) } else { 0 } + 3 * (q0 - p0));
            let (b, a) = (c(a + 3) >> 3, c(a + 4) >> 3);
            (s[4], s[3]) = (back(q0 - a), back(p0 + b));
            a
        };
        if !outer {
            let a = (adjust(s, rough) + 1) >> 1;
            if !rough {
                (s[5], s[2]) = (back(q1 - a), back(p1 + a));
            }
        } else if rough {
            adjust(s, true);
        } else {
            let w = c(c(p1 - q1) + 3 * (q0 - p0));
            for (i, times) in [27, 18, 9].into_iter().enumerate() {
                let a = c((times * w + 63) >> 7);
                let (p, q) = ([p0, p1, p2][i], [q0, q1, q2][i]);
                (s[4 + i], s[3 - i]) = (back(q - a), back(p + a));
            }
        }
    }
    #[test]
    fn edges_are_smoothed_as_the_book_says() {
        let mut rng = Rng(5);
        for round in 0..4000 {
            let limits = Limits {
                outer: 1 + rng.below(190) as u8,
                inner: 1 + rng.below(190) as u8,
                side: 1 + rng.below(63) as u8,
                rough: rng.below(4) as u8,
            };
            let (middle, wide) = (rng.below(256) as i32, 1 + rng.below(40));
            let mut lines = [[0i32; 8]; 16];
            for v in lines.iter_mut().flatten() {
                *v = (middle + rng.below(wide) as i32).min(255);
            }
            let mut all: Across =
                std::array::from_fn(|k| U8x16::of(std::array::from_fn(|i| lines[i][k] as u8)));
            let outer = round % 2 == 0;
            match outer {
                true => smooth::<true>(&mut all, &limits),
                false => smooth::<false>(&mut all, &limits),
            };
            for (i, line) in lines.iter_mut().enumerate() {
                let limit = if outer { limits.outer } else { limits.inner };
                let before = *line;
                book(
                    line,
                    outer,
                    limit.into(),
                    limits.side.into(),
                    limits.rough.into(),
                );
                let made = all.map(|v| i32::from(v.get()[i]));
                assert_eq!(made, *line, "{outer} of {before:?} with {}", limits.rough);
            }
        }
    }
}
