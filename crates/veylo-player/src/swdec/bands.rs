//! A picture that some threads read while another one still makes it: its lines come from the top
//! down, a band of them at a time, each once and for good, and whoever needs one that is not there
//! waits for it.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::lanes::{moved, moved_bytes, I16x8, Pair, Times};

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
    /// Moves each sample of `v` by how it lies to the two others in its place, and writes it to `out`
    /// ([`moved`]): all of them as long as `out`, and `by` is for less than both up to more than both.
    fn lift(out: &mut [Self], v: &[Self], others: [&[Self]; 2], by: [i16; 4], top: i32);
    /// What samples are weighed with ([`Self::weigh`]), as the processor wants it: made once for all
    /// the lines of a block.
    type Weights<const N: usize>: Copy;
    fn weights<const N: usize>(by: &[i16; N]) -> Self::Weights<N>;
    /// `E` times eight sums of `N` samples, each times its weight, divided by `2^down`. The weights
    /// take turns, as those of any filter between two samples do: the two in the middle are not below
    /// zero, those beside them not above it, and so on. (15 bits of a sample count, and with one
    /// byte `down` is nothing.)
    fn weigh<const N: usize, const E: usize>(
        from: [&[[Self; 8]; E]; N],
        by: &Self::Weights<N>,
        down: u32,
    ) -> [I16x8; E];
    /// Sums on their way, divided by `2^down` and rounded, as samples of up to `top`. (For those of
    /// one byte `down` is 6 or 7.)
    fn settled(v: I16x8, down: u32, top: i32) -> [Self; 8];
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
    #[inline(never)]
    fn lift(out: &mut [Self], v: &[Self], others: [&[Self]; 2], by: [i16; 4], _: i32) {
        let by = by.map(|by| by as i8);
        in_steps::<Self, 16>(out, v, others, |v, a, b| moved_bytes(v, [a, b], by));
    }
    type Weights<const N: usize> = [Times; N];
    #[inline(always)]
    fn weights<const N: usize>(by: &[i16; N]) -> [Times; N] {
        by.map(|by| Times::of(by.unsigned_abs() as u8))
    }
    #[inline(always)]
    fn weigh<const N: usize, const E: usize>(
        from: [&[[Self; 8]; E]; N],
        by: &[Times; N],
        _: u32,
    ) -> [I16x8; E] {
        // (16 bits hold any such sum.)
        let mut sums = [I16x8::all(0); E];
        for k in 0..N {
            let (more, by) = ((k % 2 == 1) == (k < N / 2), by[k]);
            if E == 2 {
                let mut both = [0; 16];
                both[..8].copy_from_slice(&from[k][0]);
                both[8..].copy_from_slice(&from[k][1]);
                let old = [sums[0], sums[1]];
                let new = match more {
                    true => I16x8::add_bytes_twice(old, both, by),
                    false => I16x8::sub_bytes_twice(old, both, by),
                };
                (sums[0], sums[1]) = (new[0], new[1]);
                continue;
            }
            for (sum, from) in sums.iter_mut().zip(from[k]) {
                *sum = match more {
                    true => sum.add_bytes(*from, by),
                    false => sum.sub_bytes(*from, by),
                };
            }
        }
        sums
    }
    #[inline(always)]
    fn settled(v: I16x8, down: u32, _: i32) -> [Self; 8] {
        match down {
            6 => v.rounded_bytes::<6>(),
            _ => v.rounded_bytes::<7>(),
        }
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
    #[inline(never)]
    fn lift(out: &mut [Self], v: &[Self], others: [&[Self]; 2], by: [i16; 4], top: i32) {
        if top > 0x7fff {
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
            return;
        }
        in_steps::<Self, 8>(out, v, others, |v, a, b| {
            let others = [Self::lanes(&a), Self::lanes(&b)];
            Self::of_lanes(moved(Self::lanes(&v), others, by, top as i16))
        });
    }
    type Weights<const N: usize> = Pairs<N>;
    #[inline(always)]
    fn weights<const N: usize>(by: &[i16; N]) -> Pairs<N> {
        Pairs::of(by)
    }
    #[inline(always)]
    fn weigh<const N: usize, const E: usize>(
        from: [&[[Self; 8]; E]; N],
        by: &Pairs<N>,
        down: u32,
    ) -> [I16x8; E] {
        std::array::from_fn(|i| by.weigh(from.map(|line| Self::lanes(&line[i])), down))
    }
    #[inline(always)]
    fn settled(v: I16x8, down: u32, top: i32) -> [Self; 8] {
        let v = v.rounded(down);
        Self::of_lanes(v.within(I16x8::all(0), I16x8::all(top as i16)))
    }
}
/// `L` samples of three lines after the other become as many of `out`; the last ones with what is
/// left.
#[inline(always)]
fn in_steps<S: Sample, const L: usize>(
    out: &mut [S],
    v: &[S],
    others: [&[S]; 2],
    of: impl Fn([S; L], [S; L], [S; L]) -> [S; L],
) {
    let (steps, rest) = out.as_chunks_mut::<L>();
    let from = [v, others[0], others[1]].map(|line| line.as_chunks::<L>());
    let [v, a, b] = from.map(|(steps, _)| steps);
    for (((out, v), a), b) in steps.iter_mut().zip(v).zip(a).zip(b) {
        *out = of(*v, *a, *b);
    }
    if !rest.is_empty() {
        let [v, a, b] = from.map(|(_, rest)| {
            let mut all = [S::default(); L];
            for (all, v) in all.iter_mut().zip(rest) {
                *all = *v;
            }
            all
        });
        for (out, v) in rest.iter_mut().zip(of(v, a, b)) {
            *out = v;
        }
    }
}
/// Weights of `N` numbers, two by two: an even number of them, up to eight.
#[derive(Clone, Copy)]
pub(super) struct Pairs<const N: usize>([Pair; 4]);
impl<const N: usize> Pairs<N> {
    #[inline(always)]
    pub fn of(by: &[i16; N]) -> Self {
        Self(std::array::from_fn(|i| {
            Pair::of(match i * 2 < N {
                true => [by[i * 2], by[i * 2 + 1]],
                false => [0; 2],
            })
        }))
    }
    /// Eight sums of `N` numbers, each times its weight, divided by `2^down`.
    #[inline(always)]
    pub fn weigh(&self, from: [I16x8; N], down: u32) -> I16x8 {
        let mut sums = from[0].products(from[1], self.0[0]);
        for k in (2..N).step_by(2) {
            sums = from[k].more_products(from[k + 1], self.0[k / 2], sums);
        }
        let [low, high] = sums.map(|sum| sum.down(down));
        low.narrow(high)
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
    /// Its lines to a band, as a power of two.
    #[inline(always)]
    fn band(self, c: usize) -> u32 {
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
            true => shape.wide(c) << shape.band(c),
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
    fn put(&self, bands: impl Iterator<Item = Band<S>>, most: usize) {
        let mut shelf = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let room = most.saturating_sub(shelf.len());
        shelf.extend(bands.take(room));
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
        let (wide, band) = (self.shape.wide(c), self.shape.band(c));
        let line = y & ((1 << band) - 1);
        &self.bands[y >> band].wait()[c][line * wide..][..wide]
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
            let plane = &self.bands[inside as usize >> band].wait()[c][line * wide..];
            for line in plane.chunks_exact(wide).take(left.min(many - i)) {
                with(i, line);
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
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> Lines<'a, S> {
        let (x, y) = at;
        let (wide, high) = (self.shape.wide(c), self.shape.high(c));
        let mut parts = [(&[][..], 0); PARTS];
        let inside = usize::try_from(x).ok().zip(usize::try_from(y).ok());
        let inside = inside.filter(|(x, y)| x + W <= wide && y + many <= high);
        let Some((x, y)) = inside else {
            let (lines, _) = own.as_chunks_mut::<W>();
            self.copy(c, at, &mut lines[..many]);
            parts[0] = (own, many);
            return Lines { parts, stride: W };
        };
        let band = self.shape.band(c);
        let (mut y, mut left) = (y, many);
        for part in &mut parts {
            let line = y & ((1 << band) - 1);
            let here = left.min((1 << band) - line);
            *part = (&self.bands[y >> band].wait()[c][line * wide + x..], here);
            (y, left) = (y + here, left - here);
            if left == 0 {
                break;
            }
        }
        Lines {
            parts,
            stride: wide,
        }
    }
}
/// How many bands the lines for a block may lie in: 71 of them, eight to a band at least.
const PARTS: usize = 10;

/// Some lines of a picture, one below the other.
pub(super) struct Lines<'a, S> {
    /// Those in one band: from the first sample of the first one on, and how many they are.
    parts: [(&'a [S], usize); PARTS],
    stride: usize,
}
impl<'a, S: Sample> Lines<'a, S> {
    /// Hands them over one after the other, `W` samples of each.
    #[inline(always)]
    pub fn each<const W: usize>(&self, mut with: impl FnMut(&'a [S; W])) {
        for (samples, many) in &self.parts {
            if *many == 0 {
                return;
            }
            for line in samples.chunks(self.stride).take(*many) {
                if let Some(line) = line.first_chunk() {
                    with(line);
                }
            }
        }
    }
}
impl<S: Sample, N> Drop for Frame<S, N> {
    fn drop(&mut self) {
        // As many as three pictures have.
        let most = 3 * self.bands.len();
        let bands = self.bands.drain(..).filter_map(OnceLock::into_inner);
        self.shelf.put(bands, most);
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
        for (wide, high, halved) in [(50, 70, [1, 1]), (48, 33, [1, 0]), (41, 32, [0, 0])] {
            let shape = Shape {
                wide,
                high,
                planes: 3,
                halved,
                band: 4,
            };
            let shelf = Arc::default();
            let frame = Frame::<u16, ()>::new(shape, 1, 0, &shelf);
            for i in 0..shape.bands() {
                let mut band = shelf.take(shape);
                for (c, plane) in band.iter_mut().enumerate() {
                    let first = i << shape.band(c);
                    for (y, line) in plane.chunks_exact_mut(shape.wide(c)).enumerate() {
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
