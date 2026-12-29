//! A picture that some threads read while another one still makes it: its lines come from the top
//! down, a band of them at a time, each once and for good, and whoever needs one that is not there
//! waits for it.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::kit::{by_turns, Eights, Kit};
use super::lanes::{means_of_bytes, I16x8};

/// A sample: one byte, or two where a picture has more than 8 bits.
pub(super) trait Sample: Copy + Default + PartialOrd + Send + Sync + 'static {
    /// It has one byte.
    const SMALL: bool;
    /// Of a number that fits it.
    fn of(v: i32) -> Self;
    fn get(self) -> i32;
    /// Of two, rounded up.
    fn mean(self, other: Self) -> Self;
    /// Eight at once. (Of those with two bytes, 15 bits count.)
    fn lanes(line: &[Self; 8]) -> I16x8;
    /// The way back; those of one byte are cut off at its ends.
    fn of_lanes(v: I16x8) -> [Self; 8];
    /// Moves each sample of `v` by how it lies to the two others in its place, and writes it to `out`:
    /// all of them as long as `out`, and `by` is for less than both up to more than both.
    fn lift<K: Kit>(
        kit: K,
        out: &mut [Self],
        v: &[Self],
        others: [&[Self]; 2],
        by: [i16; 4],
        top: i32,
    );
    /// What samples are weighed with ([`Self::weigh`]), as the processor wants it: made once for all
    /// the lines of a block.
    type Weights<K: Kit, const N: usize>: Copy;
    fn weights<K: Kit, const N: usize>(kit: K, by: &[i16; N]) -> Self::Weights<K, N>;
    /// Sums of `N` samples, each times its weight, divided by `2^down`. The signs of the weights take
    /// turns ([`Kit::of_bytes`]). (15 bits of a sample count, and with one byte `down` is nothing.)
    fn weigh<K: Kit, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<Self, E>; N],
        by: &Self::Weights<K, N>,
        down: u32,
    ) -> Eights<i16, E>;
    /// Eight weights that come to 128 together, made ready likewise ([`Self::along`]).
    type Taps<K: Kit>: Copy + Send;
    fn taps<K: Kit>(kit: K, by: &[i16; 8]) -> Self::Taps<K>;
    /// Sums of eight samples in a row, each times its weight, divided by 128 and rounded: samples of
    /// up to `top` ([`Kit::along`]).
    fn along<K: Kit, const E: usize>(
        kit: K,
        line: &[Self],
        by: &Self::Taps<K>,
        top: i32,
    ) -> Eights<Self, E>;
    /// And one below the other ([`Kit::down`]).
    fn down<'a, K: Kit, const E: usize>(
        kit: K,
        lines: impl Iterator<Item = &'a Eights<Self, E>>,
        by: &Self::Taps<K>,
        top: i32,
        out: impl FnMut(Eights<Self, E>),
    );
    /// The means of two times as many, rounded up. (Of those with two bytes, 14 bits count.)
    fn means<const E: usize>(one: &Eights<Self, E>, other: &Eights<Self, E>) -> Eights<Self, E>;
    /// The sum of two on their way, divided by `2^down` and rounded, as samples of up to `top`. (For
    /// those of one byte `down` is 6 or 7.)
    fn settle<K: Kit, const E: usize>(
        kit: K,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
        top: i32,
    ) -> Eights<Self, E>;
}
impl Sample for u8 {
    const SMALL: bool = true;
    #[inline(always)]
    fn of(v: i32) -> Self {
        v as u8
    }
    #[inline(always)]
    fn get(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        ((u16::from(self) + u16::from(other) + 1) >> 1) as Self
    }
    #[inline(always)]
    fn lanes(line: &[Self; 8]) -> I16x8 {
        I16x8::of_bytes(*line)
    }
    #[inline(always)]
    fn of_lanes(v: I16x8) -> [Self; 8] {
        v.bytes()
    }
    #[inline(always)]
    fn lift<K: Kit>(
        kit: K,
        out: &mut [Self],
        v: &[Self],
        others: [&[Self]; 2],
        by: [i16; 4],
        _: i32,
    ) {
        kit.move_bytes(out, v, others, by.map(|by| by as i8));
    }
    type Weights<K: Kit, const N: usize> = K::OfBytes<N>;
    #[inline(always)]
    fn weights<K: Kit, const N: usize>(kit: K, by: &[i16; N]) -> K::OfBytes<N> {
        kit.of_bytes(by)
    }
    #[inline(always)]
    fn weigh<K: Kit, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<Self, E>; N],
        by: &K::OfBytes<N>,
        _: u32,
    ) -> Eights<i16, E> {
        kit.weigh_bytes(from, by)
    }
    type Taps<K: Kit> = K::Taps;
    #[inline(always)]
    fn taps<K: Kit>(kit: K, by: &[i16; 8]) -> K::Taps {
        kit.taps(by)
    }
    #[inline(always)]
    fn along<K: Kit, const E: usize>(
        kit: K,
        line: &[Self],
        by: &K::Taps,
        _: i32,
    ) -> Eights<Self, E> {
        kit.along(line, by)
    }
    #[inline(always)]
    fn down<'a, K: Kit, const E: usize>(
        kit: K,
        lines: impl Iterator<Item = &'a Eights<Self, E>>,
        by: &K::Taps,
        _: i32,
        out: impl FnMut(Eights<Self, E>),
    ) {
        kit.down(lines, by, out);
    }
    #[inline(always)]
    fn means<const E: usize>(one: &Eights<Self, E>, other: &Eights<Self, E>) -> Eights<Self, E> {
        let mut out = *one;
        for (out, other) in out.iter_mut().zip(other) {
            *out = means_of_bytes(*out, *other);
        }
        out
    }
    #[inline(always)]
    fn settle<K: Kit, const E: usize>(
        kit: K,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
        _: i32,
    ) -> Eights<Self, E> {
        kit.settle_bytes(v, other, down)
    }
}
impl Sample for u16 {
    const SMALL: bool = false;
    #[inline(always)]
    fn of(v: i32) -> Self {
        v as u16
    }
    #[inline(always)]
    fn get(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        ((u32::from(self) + u32::from(other) + 1) >> 1) as Self
    }
    #[inline(always)]
    fn lanes(line: &[Self; 8]) -> I16x8 {
        I16x8::of(line.map(|v| v as i16))
    }
    #[inline(always)]
    fn of_lanes(v: I16x8) -> [Self; 8] {
        v.get().map(|v| v as Self)
    }
    #[inline(always)]
    fn lift<K: Kit>(
        kit: K,
        out: &mut [Self],
        v: &[Self],
        others: [&[Self]; 2],
        by: [i16; 4],
        top: i32,
    ) {
        if let Ok(top) = i16::try_from(top) {
            return kit.move_numbers(out, v, others, by, top);
        }
        for (i, out) in out.iter_mut().enumerate() {
            let sign = |other: Self| i32::from(v[i] > other) - i32::from(v[i] < other);
            let more = match sign(others[0][i]) + sign(others[1][i]) {
                -2 => by[0],
                -1 => by[1],
                0 => 0,
                1 => by[2],
                _ => by[3],
            };
            *out = (i32::from(v[i]) + i32::from(more)).clamp(0, top) as Self;
        }
    }
    type Weights<K: Kit, const N: usize> = K::OfNumbers<N>;
    #[inline(always)]
    fn weights<K: Kit, const N: usize>(kit: K, by: &[i16; N]) -> K::OfNumbers<N> {
        kit.of_numbers(by)
    }
    #[inline(always)]
    fn weigh<K: Kit, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<Self, E>; N],
        by: &K::OfNumbers<N>,
        down: u32,
    ) -> Eights<i16, E> {
        kit.weigh(from.map(|line| line.map(|v| v.map(|v| v as i16))), by, down)
    }
    type Taps<K: Kit> = K::OfNumbers<8>;
    #[inline(always)]
    fn taps<K: Kit>(kit: K, by: &[i16; 8]) -> K::OfNumbers<8> {
        kit.of_numbers(by)
    }
    #[inline(always)]
    fn along<K: Kit, const E: usize>(
        kit: K,
        line: &[Self],
        by: &K::OfNumbers<8>,
        top: i32,
    ) -> Eights<Self, E> {
        let line = &line[..8 * E + 7];
        let from = std::array::from_fn(|k| {
            let from = line[k..k + 8 * E].as_chunks::<8>().0;
            let from: &Eights<Self, E> = from.first_chunk().expect("as many");
            from.map(|v| v.map(|v| v as i16))
        });
        let v = kit.blend(from, by, top as i16);
        v.map(|v| v.map(|v| v as Self))
    }
    #[inline(always)]
    fn down<'a, K: Kit, const E: usize>(
        kit: K,
        lines: impl Iterator<Item = &'a Eights<Self, E>>,
        by: &K::OfNumbers<8>,
        top: i32,
        mut out: impl FnMut(Eights<Self, E>),
    ) {
        let mut lines = lines.map(|line| line.map(|v| v.map(|v| v as i16)));
        by_turns!(lines, |all| {
            let v = kit.blend(all, by, top as i16);
            out(v.map(|v| v.map(|v| v as Self)));
        });
    }
    #[inline(always)]
    fn means<const E: usize>(one: &Eights<Self, E>, other: &Eights<Self, E>) -> Eights<Self, E> {
        std::array::from_fn(|e| {
            let sum = Self::lanes(&one[e]).add(Self::lanes(&other[e]));
            Self::of_lanes(sum.add(I16x8::all(1)).down::<1>())
        })
    }
    #[inline(always)]
    fn settle<K: Kit, const E: usize>(
        kit: K,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
        top: i32,
    ) -> Eights<Self, E> {
        let v = kit.settle(v, other, down, top as i16);
        v.map(|v| v.map(|v| v as Self))
    }
}

/// How large a picture is, and how it is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    /// Samples of luma to a line, and lines.
    pub wide: usize,
    pub high: usize,
    /// Three, or one where there is no colour.
    pub planes: usize,
    /// How often chroma is halved, across and down.
    pub halved: [u32; 2],
    /// Lines of luma to a band, as a power of two.
    pub band: u32,
    /// Places for more samples of luma at the end of a line, where whoever makes the picture writes
    /// beyond its edge.
    pub room: usize,
}
impl Shape {
    /// How often plane `c` is halved.
    #[inline(always)]
    pub fn halved(self, c: usize) -> [u32; 2] {
        if c == 0 {
            [0; 2]
        } else {
            self.halved
        }
    }
    /// Samples to a line of plane `c`.
    #[inline(always)]
    pub fn wide(self, c: usize) -> usize {
        let halved = self.halved(c)[0];
        (self.wide + (1 << halved) - 1) >> halved
    }
    /// Its lines.
    #[inline(always)]
    pub fn high(self, c: usize) -> usize {
        let halved = self.halved(c)[1];
        (self.high + (1 << halved) - 1) >> halved
    }
    /// Samples from one line of it to the next.
    #[inline(always)]
    pub fn stride(self, c: usize) -> usize {
        self.wide(c) + (self.room >> self.halved(c)[0])
    }
    /// Its lines to a band, as a power of two.
    #[inline(always)]
    pub fn band(self, c: usize) -> u32 {
        self.band - self.halved(c)[1]
    }
    pub fn bands(self) -> usize {
        self.high.div_ceil(1 << self.band)
    }
}

/// So many lines of each plane, one after the other. (Those a picture does not have are empty.)
pub(super) type Band<S> = [Vec<S>; 3];

/// Bands nobody needs any more, for the pictures to come: new memory takes the system longer than it
/// takes us to write to it.
pub(super) struct Shelf<S>(Mutex<Vec<Band<S>>>);
impl<S> Default for Shelf<S> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}
impl<S: Sample> Shelf<S> {
    /// (What is in it is nobody's.)
    pub fn take(&self, shape: Shape) -> Band<S> {
        let long = |c: usize| match c < shape.planes {
            true => shape.stride(c) << shape.band(c),
            false => 0,
        };
        let mut shelf = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(band) = shelf.pop() {
            if (0..3).all(|c| band[c].len() == long(c)) {
                return band;
            }
        }
        drop(shelf);
        [0, 1, 2].map(|c| vec![S::default(); long(c)])
    }
    /// (All of them: there are never more than were in use at once. Given back and asked for again on
    /// other threads, they would take more.)
    fn put(&self, bands: impl Iterator<Item = Band<S>>) {
        let mut shelf = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        shelf.extend(bands);
    }
}

/// `N`: what is noted of a stretch of the picture, for those made from it.
pub(super) struct Frame<S: Sample, N> {
    pub shape: Shape,
    /// One of its own among all pictures of the stream.
    pub number: u32,
    bands: Vec<OnceLock<Band<S>>>,
    notes: Vec<OnceLock<N>>,
    shelf: Arc<Shelf<S>>,
}
impl<S: Sample, N> Frame<S, N> {
    /// `notes`: how many stretches there are that something is noted of.
    pub fn new(shape: Shape, number: u32, notes: usize, shelf: &Arc<Shelf<S>>) -> Self {
        Self {
            shape,
            number,
            bands: (0..shape.bands()).map(|_| OnceLock::new()).collect(),
            notes: (0..notes).map(|_| OnceLock::new()).collect(),
            shelf: Arc::clone(shelf),
        }
    }
    /// Gives it whatever it still lacks: nobody may wait for what never comes.
    pub fn fill(&self, depth: [u32; 2], none: impl Fn() -> N) {
        for note in &self.notes {
            note.get_or_init(&none);
        }
        for band in &self.bands {
            band.get_or_init(|| {
                let mut band = self.shelf.take(self.shape);
                for (c, plane) in band.iter_mut().enumerate() {
                    plane.fill(S::of(1 << (depth[usize::from(c > 0)] - 1)));
                }
                band
            });
        }
    }
    pub fn give(&self, band: usize, lines: Band<S>) {
        if let Some(place) = self.bands.get(band) {
            let _ = place.set(lines);
        }
    }
    pub fn give_note(&self, at: usize, note: N) {
        if let Some(place) = self.notes.get(at) {
            let _ = place.set(note);
        }
    }
    /// What is noted of a stretch, as soon as it is.
    pub fn note(&self, at: usize) -> &N {
        self.notes[at].wait()
    }
    /// Until all of it is there.
    pub fn wait(&self) {
        // (They come in their order.)
        if let Some(last) = self.bands.last() {
            last.wait();
        }
    }
    /// All of it is there.
    pub fn whole(&self) -> bool {
        self.bands.last().is_none_or(|band| band.get().is_some())
    }

    /// Line `y` of plane `c`.
    pub fn line(&self, c: usize, y: usize) -> &[S] {
        let (stride, band) = (self.shape.stride(c), self.shape.band(c));
        let line = y & ((1 << band) - 1);
        &self.bands[y >> band].wait()[c][line * stride..][..self.shape.wide(c)]
    }
    /// Hands over `many` lines of plane `c` from line `y` on, each with its number; beyond an edge,
    /// that of the edge.
    #[inline(always)]
    fn each_line<'a>(
        &'a self,
        c: usize,
        y: i32,
        many: usize,
        mut with: impl FnMut(usize, &'a [S]),
    ) {
        let (wide, band) = (self.shape.wide(c), self.shape.band(c));
        let stride = self.shape.stride(c);
        let last = self.shape.high(c) as i32 - 1;
        let mut i = 0;
        while i < many {
            let at = y + i as i32;
            let inside = at.clamp(0, last);
            let line = inside as usize & ((1 << band) - 1);
            // How many of them follow in the same band.
            let left = match inside == at {
                true => ((1 << band) - line).min((last - inside + 1) as usize),
                false => 1,
            };
            let plane = &self.bands[inside as usize >> band].wait()[c][line * stride..];
            for line in plane.chunks_exact(stride).take(left.min(many - i)) {
                with(i, &line[..wide]);
                i += 1;
            }
        }
    }
    /// The samples from a place on, `W` to each line of `out`; beyond an edge, those of the edge.
    #[inline]
    pub fn copy<const W: usize>(&self, c: usize, at: (i32, i32), out: &mut [[S; W]]) {
        let (x, y) = at;
        let inside = usize::try_from(x).ok();
        self.each_line(c, y, out.len(), |i, line| {
            let samples = inside.and_then(|x| line.get(x..)?.first_chunk::<W>());
            if let Some(samples) = samples {
                out[i] = *samples;
            } else {
                let last = line.len() as i32 - 1;
                for (x, out) in (x..).zip(&mut out[i]) {
                    *out = line[x.clamp(0, last) as usize];
                }
            }
        });
    }
    /// Writes them to `out`, whose lines lie `stride` samples apart, `W` to each of so many.
    #[inline]
    pub fn copy_to<const W: usize>(
        &self,
        c: usize,
        (x, y): (i32, i32),
        many: usize,
        out: &mut [S],
        stride: usize,
    ) {
        let inside = usize::try_from(x).ok();
        let mut lines = out.chunks_mut(stride);
        self.each_line(c, y, many, |_, line| {
            let Some(out) = lines.next().and_then(|line| line.first_chunk_mut::<W>()) else {
                return;
            };
            let samples = inside.and_then(|x| line.get(x..)?.first_chunk::<W>());
            if let Some(samples) = samples {
                *out = *samples;
            } else {
                let last = line.len() as i32 - 1;
                for (x, out) in (x..).zip(out) {
                    *out = line[x.clamp(0, last) as usize];
                }
            }
        });
    }
    /// The same `many` lines as they lie there, or, where an edge is near, made in `own`. (To read
    /// what was just written takes a processor longer than to read from the picture.)
    #[inline]
    pub fn lines<'a, const W: usize>(
        &'a self,
        c: usize,
        (x, y): (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> Lines<'a, S> {
        let stride = self.shape.stride(c);
        let inside = usize::try_from(x).ok().zip(usize::try_from(y).ok());
        let inside =
            inside.filter(|(x, y)| x + W <= self.shape.wide(c) && y + many <= self.shape.high(c));
        let Some((x, y)) = inside else {
            self.at_an_edge::<W>(c, (x, y), &mut own[..many * W]);
            return Lines {
                first: &own[..many * W],
                here: many,
                bands: &[],
                band: 0,
                many,
                stride: W,
                c,
                x: 0,
            };
        };
        let band = self.shape.band(c);
        let line = y & ((1 << band) - 1);
        let at = y >> band;
        Lines {
            first: &self.bands[at].wait()[c][line * stride..],
            here: (1 << band) - line,
            bands: &self.bands[at + 1..],
            band: 1 << band,
            many,
            stride,
            c,
            x,
        }
    }
    #[cold]
    #[inline(never)]
    fn at_an_edge<const W: usize>(&self, c: usize, at: (i32, i32), own: &mut [S]) {
        self.copy(c, at, own.as_chunks_mut::<W>().0);
    }
}

/// Some lines of a picture, one below the other.
pub(super) struct Lines<'a, S> {
    /// The first of them and those after it in the same band, from their beginning on, and how many
    /// lines that are; and the bands with the others, each of so many.
    first: &'a [S],
    here: usize,
    bands: &'a [OnceLock<Band<S>>],
    band: usize,
    many: usize,
    stride: usize,
    /// The plane, and the first sample.
    c: usize,
    x: usize,
}
impl<'a, S: Sample> Lines<'a, S> {
    /// Hands them over one after the other, `W` samples of each.
    #[inline(always)]
    pub fn each<const W: usize>(&self, mut with: impl FnMut(&'a [S; W])) {
        let (mut lines, mut here, mut left) = (self.first, self.here, self.many);
        let mut bands = self.bands.iter();
        // (One loop for all bands: what is handed over is part of it, then, whatever it is made of.)
        loop {
            // (All lines of a band are as long: what is checked of one holds for all.)
            for line in lines.chunks_exact(self.stride).take(left.min(here)) {
                with(line[self.x..].first_chunk().expect("inside the picture"));
            }
            if left <= here {
                return;
            }
            left -= here;
            let Some(band) = bands.next() else { return };
            (lines, here) = (&band.wait()[self.c], self.band);
        }
    }
}
impl<S: Sample, N> Drop for Frame<S, N> {
    fn drop(&mut self) {
        self.shelf
            .put(self.bands.drain(..).filter_map(OnceLock::into_inner));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of a picture are the right ones, whichever band they are in; beyond an edge there
    /// is that of the edge.
    #[test]
    fn lines_are_where_they_belong() {
        let value = |c: usize, x: usize, y: usize| (c * 7919 + y * 101 + x) as u16;
        for (wide, high, halved, room) in [
            (50, 70, [1, 1], 0),
            (48, 33, [1, 0], 16),
            (41, 32, [0, 0], 7),
        ] {
            let shape = Shape {
                wide,
                high,
                planes: 3,
                halved,
                band: 4,
                room,
            };
            let shelf = Arc::default();
            let frame = Frame::<u16, ()>::new(shape, 1, 0, &shelf);
            for i in 0..shape.bands() {
                let mut band = shelf.take(shape);
                for (c, plane) in band.iter_mut().enumerate() {
                    let first = i << shape.band(c);
                    for (y, line) in plane.chunks_exact_mut(shape.stride(c)).enumerate() {
                        for (x, v) in line.iter_mut().enumerate() {
                            *v = value(c, x, first + y);
                        }
                    }
                }
                frame.give(i, band);
            }
            assert!(frame.whole());
            for c in 0..3 {
                let last = [shape.wide(c) as i32 - 1, shape.high(c) as i32 - 1];
                for (x, y) in (-24..60).flat_map(|x| (-24..80).map(move |y| (x, y))) {
                    let right = |i: usize, k: usize| {
                        let x = (x + i as i32).clamp(0, last[0]) as usize;
                        value(c, x, (y + k as i32).clamp(0, last[1]) as usize)
                    };
                    let right = |lines: &[&[u16; 13]]| {
                        let mut all = lines.iter().enumerate();
                        all.all(|(k, line)| (0..13).all(|i| line[i] == right(i, k)))
                    };
                    let (mut own, mut copy) = ([0; 13 * 23], [[0; 13]; 23]);
                    let mut lines = Vec::new();
                    let there = frame.lines::<13>(c, (x, y), 23, &mut own);
                    there.each::<13>(|line| lines.push(line));
                    assert!(
                        lines.len() == 23 && right(&lines),
                        "{shape:?} {c}: {x}, {y}"
                    );
                    frame.copy(c, (x, y), &mut copy);
                    let copy: Vec<_> = copy.iter().collect();
                    assert!(right(&copy), "{shape:?} {c}: {x}, {y}, copied");
                }
            }
        }
    }

    /// What a picture leaves goes to the next one of its size, and never to one of another.
    #[test]
    fn bands_are_used_again() {
        let shape = |wide: usize| Shape {
            wide,
            high: 64,
            planes: 1,
            halved: [1, 1],
            band: 4,
            room: 0,
        };
        let shelf: Arc<Shelf<u8>> = Arc::default();
        let kept = |shelf: &Shelf<u8>| shelf.0.lock().unwrap().len();
        let frame = Frame::<u8, u8>::new(shape(32), 1, 2, &shelf);
        frame.fill([8; 2], || 7);
        assert!(frame.whole() && *frame.note(1) == 7 && frame.line(0, 63) == [128; 32]);
        drop(frame);
        assert_eq!(kept(&shelf), 4);
        assert_eq!(shelf.take(shape(32))[0].len(), 32 * 16);
        assert_eq!(kept(&shelf), 3);
        assert_eq!(shelf.take(shape(40))[0].len(), 40 * 16);
        assert_eq!(kept(&shelf), 0);
    }
}
