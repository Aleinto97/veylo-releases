//! Blocks taken from other pictures (7.11.3.3 to 7.11.3.5): from between their samples, turned and
//! stretched, or from a picture of another size.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::super::bands::{Frame, Lines, Sample};
use super::filters::{BETWEEN, WARPED};
use super::warp::{Shear, Warp};

/// The most samples a block has across and down, and the lines and the samples to each that are read
/// for a strip of one. (Of the samples one more than are needed.)
pub(super) const SIDE: usize = 128;
const LINES: usize = SIDE + 7;
const LONG: usize = 64 + 8;

/// Room to work in, kept from one block to the next: what is in it is nobody's.
pub(super) struct Work<S> {
    own: [S; LINES * LONG],
    /// Lines already worked out across, of a block that needs both ways.
    half: [i16; LINES * 64],
    /// The same for one from a picture of another size, which may have twice as many.
    more: Vec<i32>,
}
impl<S: Sample> Default for Work<S> {
    fn default() -> Self {
        Self {
            own: [S::default(); LINES * LONG],
            half: [0; LINES * 64],
            more: Vec::new(),
        }
    }
}

/// A block on its way, one of two that are to be mixed: with 4 more bits than the samples have (with 2
/// where they have 12), and with less by [`Keep::LESS`] where 16 bits would not hold it.
pub(super) type Made = [i16; SIDE * SIDE];

/// Where the lines of a block go once they are worked out.
pub(super) trait End<S: Sample> {
    type One: Copy;
    /// It is mixed with another one.
    const KEPT: bool;
    /// `W` places of line `y` from `x` on.
    fn line<const W: usize>(&mut self, x: usize, y: usize) -> &mut [Self::One; W];
    fn of(&self, v: i32) -> Self::One;
    /// Of a sample as it is there. `up`: how many more bits it gets.
    fn whole(&self, v: S, up: u32) -> Self::One;
}
/// To the picture: from the first sample of `out` on, whose lines lie `stride` apart.
pub(super) struct Put<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    /// The largest sample.
    pub top: i32,
}
impl<S: Sample> End<S> for Put<'_, S> {
    type One = S;
    const KEPT: bool = false;
    #[inline(always)]
    fn line<const W: usize>(&mut self, x: usize, y: usize) -> &mut [S; W] {
        let line = &mut self.out[y * self.stride + x..];
        line.first_chunk_mut().expect("as many")
    }
    #[inline(always)]
    fn of(&self, v: i32) -> S {
        S::of(v.max(0).min(self.top))
    }
    #[inline(always)]
    fn whole(&self, v: S, _: u32) -> S {
        v
    }
}
/// To where it waits for the other one.
pub(super) struct Keep<'a>(pub &'a mut Made);
impl Keep<'_> {
    pub const fn less<S: Sample>() -> i32 {
        if S::SMALL {
            0
        } else {
            8192
        }
    }
}
impl<S: Sample> End<S> for Keep<'_> {
    type One = i16;
    const KEPT: bool = true;
    #[inline(always)]
    fn line<const W: usize>(&mut self, x: usize, y: usize) -> &mut [i16; W] {
        let line = &mut self.0[y * SIDE + x..];
        line.first_chunk_mut().expect("as many")
    }
    #[inline(always)]
    fn of(&self, v: i32) -> i16 {
        (v - Keep::less::<S>()) as i16
    }
    #[inline(always)]
    fn whole(&self, v: S, up: u32) -> i16 {
        ((v.get() << up) - Keep::less::<S>()) as i16
    }
}

/// How many bits more a block on its way has than samples of so many.
pub(super) fn more_bits(depth: u32) -> u32 {
    if depth == 12 {
        2
    } else {
        4
    }
}
/// The filter that a block takes in one direction, by the one it asks for and how long it is there.
pub(super) fn filter_of(asked: u8, long: usize) -> u8 {
    match asked {
        0 | 2 if long <= 4 => 4,
        1 if long <= 4 => 5,
        _ => asked.min(3),
    }
}

/// Where the samples of a block lie that others are made of.
pub(super) enum Source<'a, S: Sample> {
    Frame(&'a Frame<S, ()>),
    /// The picture at hand, up to the block: each line of it, as far as it goes to the right.
    Own(&'a dyn Fn(usize) -> &'a [S], [usize; 2]),
}
/// Where a block is taken from.
pub(super) struct From<'a, S: Sample> {
    pub source: Source<'a, S>,
    /// The plane, and the bits of its samples.
    pub c: usize,
    pub depth: u32,
    /// Its first sample, in parts of 1024, across and down, and how far it is from one to the next.
    pub at: [i32; 2],
    pub step: [i32; 2],
    /// Which filters lie between samples, across and down ([`BETWEEN`]).
    pub between: [u8; 2],
    pub size: [usize; 2],
}
impl<S: Sample> From<'_, S> {
    /// Works the block out.
    pub fn make(&self, work: &mut Work<S>, end: &mut impl End<S>) {
        if self.step != [1024; 2] {
            return self.scaled(work, end);
        }
        let mut x = 0;
        while x < self.size[0] {
            macro_rules! strip {
                ($w:literal) => {{
                    self.strip::<$w, { $w + 8 }, _>(x, work, end);
                    x += $w;
                }};
            }
            match self.size[0] - x {
                64.. => strip!(64),
                32.. => strip!(32),
                9.. => strip!(16),
                _ => strip!(8),
            }
        }
    }
    /// So many lines of `W` samples from a place on: as they lie there, or made in `own`.
    #[inline(always)]
    fn lines<'a, const W: usize>(
        &'a self,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> Lines<'a, S> {
        match &self.source {
            Source::Frame(frame) => frame.lines::<W>(self.c, at, many, own),
            Source::Own(line, [wide, high]) => {
                for (y, out) in own.chunks_exact_mut(W).take(many).enumerate() {
                    let y = (at.1 + y as i32).clamp(0, *high as i32 - 1) as usize;
                    let line = line(y);
                    for (x, out) in out.iter_mut().enumerate() {
                        *out = line[(at.0 + x as i32).clamp(0, *wide as i32 - 1) as usize];
                    }
                }
                Lines::of(&own[..many * W], W, many)
            }
        }
    }
    /// `W` samples wide, for which `L` are read.
    #[inline(never)]
    fn strip<const W: usize, const L: usize, E: End<S>>(
        &self,
        x: usize,
        work: &mut Work<S>,
        end: &mut E,
    ) {
        let part = self.at.map(|at| (at >> 6 & 15) as usize);
        let at = (((self.at[0] >> 10) + x as i32), self.at[1] >> 10);
        let high = self.size[1];
        let [across, down] = [0, 1].map(|i| {
            let set = &BETWEEN[usize::from(self.between[i]).min(5)];
            set[part[i]].map(i32::from)
        });
        let up = more_bits(self.depth);
        // What the first of two ways divides by, and either of them alone.
        let first = 6 - up;
        let half = |by: u32| 1 << by >> 1;
        let Work { own, half: rows, .. } = work;
        let sum = |line: &[S], by: &[i32; 8]| -> i32 {
            let line: &[S; 8] = line.first_chunk().expect("as many");
            (0..8).map(|t| by[t] * line[t].get()).sum()
        };
        match part {
            [0, 0] => {
                let mut y = 0;
                self.lines::<W>(at, high, own).each::<W>(|line| {
                    let made = line.map(|v| end.whole(v, up));
                    *end.line::<W>(x, y) = made;
                    y += 1;
                });
            }
            [_, 0] => {
                let (more, by) = match E::KEPT {
                    true => (half(first), first),
                    false => (half(first) + 32, 6),
                };
                let mut y = 0;
                self.lines::<L>((at.0 - 3, at.1), high, own).each::<L>(|line| {
                    let made: [_; W] = std::array::from_fn(|i| {
                        end.of((sum(&line[i..], &across) + more) >> by)
                    });
                    *end.line::<W>(x, y) = made;
                    y += 1;
                });
            }
            [0, _] => {
                let by = if E::KEPT { first } else { 6 };
                let lines = self.lines::<W>((at.0, at.1 - 3), high + 7, own);
                let none = [S::default(); W];
                let mut window = [&none; 8];
                let mut there = 0;
                lines.each::<W>(|line| {
                    window.rotate_left(1);
                    window[7] = line;
                    there += 1;
                    if there >= 8 {
                        let made: [_; W] = std::array::from_fn(|i| {
                            let sum: i32 = (0..8).map(|t| down[t] * window[t][i].get()).sum();
                            end.of((sum + half(by)) >> by)
                        });
                        *end.line::<W>(x, there - 8) = made;
                    }
                });
            }
            _ => {
                let mut there = rows.chunks_exact_mut(W);
                let lines = self.lines::<L>((at.0 - 3, at.1 - 3), high + 7, own);
                lines.each::<L>(|line| {
                    if let Some(out) = there.next() {
                        for (i, out) in out.iter_mut().enumerate() {
                            *out = ((sum(&line[i..], &across) + half(first)) >> first) as i16;
                        }
                    }
                });
                let by = if E::KEPT { 6 } else { 12 - first };
                let rows = &rows.as_chunks::<W>().0[..high + 7];
                for (y, window) in rows.array_windows::<8>().enumerate() {
                    let made: [_; W] = std::array::from_fn(|i| {
                        let sum: i32 = (0..8).map(|t| down[t] * i32::from(window[t][i])).sum();
                        end.of((sum + half(by)) >> by)
                    });
                    *end.line::<W>(x, y) = made;
                }
            }
        }
    }
    /// From a picture of another size: each sample has a place of its own between those there. (One
    /// after the other: few films change their size, and those only for a moment.)
    #[cold]
    fn scaled<E: End<S>>(&self, work: &mut Work<S>, end: &mut E) {
        let ([x, y], [step_x, step_y], [wide, high]) = (self.at, self.step, self.size);
        let sets = self.between.map(|set| &BETWEEN[usize::from(set).min(5)]);
        let first = 6 - more_bits(self.depth);
        let by = if E::KEPT { 6 } else { 12 - first };
        let many = (((high as i32 - 1) * step_y + 1023 + (y & 1023)) >> 10) as usize + 8;
        work.more.clear();
        work.more.resize(many * wide, 0);
        for (r, out) in work.more.chunks_exact_mut(wide).enumerate() {
            let mut place = x;
            for out in out {
                // (Few lines are asked for twice; none is far from the last.)
                let filter = &sets[0][(place >> 6 & 15) as usize];
                let from = ((place >> 10) - 3, (y >> 10) + r as i32 - 3);
                let mut own = [S::default(); 8];
                let line = self.lines::<8>(from, 1, &mut own);
                let line = &line.first().0[..8];
                let sum: i32 = (line.iter().zip(filter))
                    .map(|(v, by)| v.get() * i32::from(*by))
                    .sum();
                *out = (sum + (1 << first >> 1)) >> first;
                place += step_x;
            }
        }
        for r in 0..high {
            let place = (y & 1023) + step_y * r as i32;
            let filter = &sets[1][(place >> 6 & 15) as usize];
            let rows = &work.more[(place >> 10) as usize * wide..];
            for c in 0..wide {
                let sum: i32 = (0..8)
                    .map(|t| rows[t * wide + c] * i32::from(filter[t]))
                    .sum();
                let v = end.of((sum + (1 << by >> 1)) >> by);
                end.line::<1>(c, r)[0] = v;
            }
        }
    }
    /// From where a warp leads each eight by eight samples (7.11.3.5). `first`: the first sample of the
    /// block in its plane.
    pub fn warped<E: End<S>>(
        &self,
        work: &mut Work<S>,
        (warp, shear): (&Warp, &Shear),
        first: [usize; 2],
        halved: [u32; 2],
        end: &mut E,
    ) {
        let up = more_bits(self.depth);
        // (Weights of 128, where the others here have 64.)
        let round = 7 - up;
        let by = if E::KEPT { 7 } else { 14 - round };
        for y in (0..self.size[1]).step_by(8) {
            for x in (0..self.size[0]).step_by(8) {
                let from = |first: usize, at: usize, half: u32| ((first + at + 4) << half) as i64;
                let (from_x, from_y) = (from(first[0], x, halved[0]), from(first[1], y, halved[1]));
                let to = |a: i32, b: i32, c: i32| {
                    i64::from(a) * from_x + i64::from(b) * from_y + i64::from(c)
                };
                let to_x = to(warp[2], warp[3], warp[0]) >> halved[0];
                let to_y = to(warp[4], warp[5], warp[1]) >> halved[1];
                // (Whoever leads nowhere near the picture sees its edge, wherever that is.)
                let whole = |v: i64| (v >> 16).clamp(-(1 << 20), 1 << 20) as i32;
                let part = |v: i64| (v & 0xffff) as i32;
                let (at, part) = ((whole(to_x), whole(to_y)), [part(to_x), part(to_y)]);
                let filter = |at: i32| &WARPED[(((at + 512) >> 10) + 64).clamp(0, 192) as usize];
                let mut rows = [[0i32; 8]; 15];
                let mut r = 0;
                let lines = self.lines::<16>((at.0 - 7, at.1 - 7), 15, &mut work.own);
                lines.each::<16>(|line| {
                    let start = part[0] + shear.beta * (r - 7) - 4 * shear.alpha;
                    for (i, out) in rows[r as usize].iter_mut().enumerate() {
                        let filter = filter(start + shear.alpha * i as i32);
                        let sum: i32 = (0..8)
                            .map(|t| i32::from(filter[t]) * line[i + t].get())
                            .sum();
                        *out = (sum + (1 << round >> 1)) >> round;
                    }
                    r += 1;
                });
                for r in 0..8 {
                    let start = part[1] + shear.delta * (r as i32 - 4) - 4 * shear.gamma;
                    let made: [_; 8] = std::array::from_fn(|i| {
                        let filter = filter(start + shear.gamma * i as i32);
                        let sum: i32 = (0..8)
                            .map(|t| i32::from(filter[t]) * rows[r + t][i])
                            .sum();
                        end.of((sum + (1 << by >> 1)) >> by)
                    });
                    *end.line::<8>(x, y + r) = made;
                }
            }
        }
    }
}
