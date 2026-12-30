//! A picture that some threads read while another one still makes it: its lines come from the top
//! down, a band of them at a time, each once and for good, and whoever needs one that is not there
//! waits for it.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::kit::{by_turns, put, Eights, Kit};
use super::lanes::{fetch, means_of_bytes, I16x8};
use super::rows::Rows;
use super::threads::Board;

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
    fn along<K: Kit, const E: usize, const FEW: bool>(
        kit: K,
        line: &[Self],
        by: &Self::Taps<K>,
        top: i32,
    ) -> Eights<Self, E>;
    /// And one below the other ([`Kit::down`]).
    fn down<'a, K: Kit, const E: usize, const FEW: bool>(
        kit: K,
        before: [&Eights<Self, E>; 7],
        lines: impl Iterator<Item = (&'a Eights<Self, E>, &'a mut Eights<Self, E>)>,
        by: &Self::Taps<K>,
        top: i32,
        second: bool,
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
    fn along<K: Kit, const E: usize, const FEW: bool>(
        kit: K,
        line: &[Self],
        by: &K::Taps,
        _: i32,
    ) -> Eights<Self, E> {
        kit.along::<E, FEW>(line, by)
    }
    #[inline(always)]
    fn down<'a, K: Kit, const E: usize, const FEW: bool>(
        kit: K,
        before: [&Eights<Self, E>; 7],
        lines: impl Iterator<Item = (&'a Eights<Self, E>, &'a mut Eights<Self, E>)>,
        by: &K::Taps,
        _: i32,
        second: bool,
    ) {
        kit.down(before, lines, by, second);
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
    fn along<K: Kit, const E: usize, const FEW: bool>(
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
        let v = kit.blend::<E, FEW>(from, by, top as i16);
        v.map(|v| v.map(|v| v as Self))
    }
    #[inline(always)]
    fn down<'a, K: Kit, const E: usize, const FEW: bool>(
        kit: K,
        before: [&Eights<Self, E>; 7],
        lines: impl Iterator<Item = (&'a Eights<Self, E>, &'a mut Eights<Self, E>)>,
        by: &K::OfNumbers<8>,
        top: i32,
        second: bool,
    ) {
        let of = |line: &Eights<Self, E>| line.map(|v| v.map(|v| v as i16));
        by_turns!(before, lines, of, |all, out| {
            let v = kit.blend::<E, FEW>(all, by, top as i16);
            put(out, &v.map(|v| v.map(|v| v as Self)), second);
        });
    }
    #[inline(always)]
    fn means<const E: usize>(one: &Eights<Self, E>, other: &Eights<Self, E>) -> Eights<Self, E> {
        std::array::from_fn(|e| Self::of_lanes(Self::lanes(&one[e]).mean(Self::lanes(&other[e]))))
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
    /// All of that of one plane.
    pub fn plane(self, c: usize) -> Plane {
        Plane {
            wide: self.wide(c),
            high: self.high(c),
            stride: self.stride(c),
            band: self.band(c),
            halved: self.halved(c),
        }
    }
}
/// A plane as [`Shape`] has it, worked out once for whoever asks for every block.
#[derive(Clone, Copy, Debug)]
pub(super) struct Plane {
    pub wide: usize,
    pub high: usize,
    pub stride: usize,
    pub band: u32,
    pub halved: [u32; 2],
}

/// So many lines of each plane, one after the other. (Those a picture does not have are empty.)
pub(super) type Band<S> = [Vec<S>; 3];

/// Bands nobody needs any more, for the pictures to come: new memory takes the system longer than it
/// takes us to write to it. They are cleared before: the processor's cache has long forgotten them,
/// and whoever writes to them here and there would wait for each piece to be read first, whereas zeros
/// one after the other take their places without that. (A small processor is 6 % faster for it.)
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
        while let Some(mut band) = shelf.pop() {
            if (0..3).all(|c| band[c].len() == long(c)) {
                drop(shelf);
                for plane in &mut band {
                    plane.fill(S::default());
                }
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
    planes: [Plane; 3],
    /// One of its own among all pictures of the stream.
    pub number: u32,
    bands: Vec<OnceLock<Band<S>>>,
    notes: Vec<OnceLock<N>>,
    shelf: Arc<Shelf<S>>,
    /// Where those who wait for a band find something to do.
    board: Option<Arc<Board>>,
}
impl<S: Sample, N> Frame<S, N> {
    /// `notes`: how many stretches there are that something is noted of.
    pub fn new(shape: Shape, number: u32, notes: usize, shelf: &Arc<Shelf<S>>) -> Self {
        Self {
            shape,
            planes: [0, 1, 2].map(|c| shape.plane(c)),
            number,
            bands: (0..shape.bands()).map(|_| OnceLock::new()).collect(),
            notes: (0..notes).map(|_| OnceLock::new()).collect(),
            shelf: Arc::clone(shelf),
            board: None,
        }
    }
    /// It is made by a work of a board that has its number.
    pub fn on(mut self, board: &Arc<Board>) -> Self {
        self.board = Some(Arc::clone(board));
        self
    }
    /// One of its bands, as soon as it is there.
    #[inline(always)]
    fn band(&self, i: usize) -> &Band<S> {
        match self.bands[i].get() {
            Some(band) => band,
            None => self.late(i),
        }
    }
    #[cold]
    #[inline(never)]
    fn late(&self, i: usize) -> &Band<S> {
        if let Some(board) = &self.board {
            board.until(self.number, || self.bands[i].get().is_some());
        }
        self.bands[i].wait()
    }
    /// All down to that line of luma is there.
    pub fn there(&self, line: usize) -> bool {
        // (They come in their order.)
        let band = (line >> self.shape.band).min(self.bands.len().saturating_sub(1));
        self.bands.get(band).is_none_or(|band| band.get().is_some())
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

    /// All samples of its three planes, chroma at half the size of luma whatever it has, of a picture that
    /// is whole. `none`: what stands in for chroma where there is none. (Each band goes as soon as it is
    /// taken over: a picture in 4K has 25 MB of them.)
    pub fn planes(mut self, none: u16) -> [Vec<u16>; 3] {
        let shape = self.shape;
        let half = [shape.wide.div_ceil(2), shape.high.div_ceil(2)];
        let mut luma = Vec::with_capacity(shape.wide * shape.high);
        let mut chroma = [0, 1].map(|_| vec![none; half[0] * half[1]]);
        // Where chroma has more samples than that, the first of two counts, or of four.
        let [across, down] = shape.halved.map(|halved| 1usize << (1 - halved));
        for (i, band) in std::mem::take(&mut self.bands).into_iter().enumerate() {
            let band = band.into_inner().unwrap_or_default();
            // (Each line with its number.)
            let lines = |c: usize| {
                let lines = band[c].chunks_exact(shape.stride(c).max(1));
                (i << shape.band(c)..shape.high(c))
                    .zip(lines.map(move |line| &line[..shape.wide(c)]))
            };
            for (_, line) in lines(0) {
                luma.extend(line.iter().map(|v| v.get() as u16));
            }
            for (c, plane) in chroma.iter_mut().enumerate().take(shape.planes - 1) {
                for (y, line) in lines(c + 1).filter(|(y, _)| y % down == 0) {
                    let out = plane[y / down * half[0]..].iter_mut();
                    for (out, v) in out.zip(line.iter().step_by(across)) {
                        *out = v.get() as u16;
                    }
                }
            }
        }
        let [u, v] = chroma;
        [luma, u, v]
    }
    /// Line `y` of plane `c`.
    pub fn line(&self, c: usize, y: usize) -> &[S] {
        let (stride, band) = (self.shape.stride(c), self.shape.band(c));
        let line = y & ((1 << band) - 1);
        &self.band(y >> band)[c][line * stride..][..self.shape.wide(c)]
    }
    /// The same with what lies beyond its last sample.
    pub fn line_with_room(&self, c: usize, y: usize) -> &[S] {
        let (stride, band) = (self.shape.stride(c), self.shape.band(c));
        let line = y & ((1 << band) - 1);
        &self.band(y >> band)[c][line * stride..][..stride]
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
            let plane = &self.band(inside as usize >> band)[c][line * stride..];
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
        self.each_line(c, y, out.len(), |i, line| {
            out[i] = some_of(line, x);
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
        let mut lines = out.chunks_mut(stride);
        self.each_line(c, y, many, |_, line| {
            if let Some(out) = lines.next().and_then(|line| line.first_chunk_mut()) {
                *out = some_of::<S, W>(line, x);
            }
        });
    }
    /// The same `many` lines as they lie there, or, where an edge is near, made in `own`. (To read
    /// what was just written takes a processor longer than to read from the picture.)
    #[inline(always)]
    pub fn lines<'a, const W: usize>(
        &'a self,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> Lines<'a, S> {
        let plane = self.planes[c];
        let mut lines = Lines {
            parts: [(many, &[]), (0, &[]), (0, &[])],
            stride: W,
        };
        // (More lines than two bands have might lie in more than three.)
        let there = plane.inside::<W>(at, many);
        let Some((x, y)) = there.filter(|_| many <= 2 << plane.band) else {
            lines.parts[0].1 = self.made::<W>(c, at, many, own);
            return lines;
        };
        let (band, line) = (y >> plane.band, y & ((1 << plane.band) - 1));
        lines.stride = plane.stride;
        lines.parts[0].1 = &self.band(band)[c][line * plane.stride + x..];
        let here = (1 << plane.band) - line;
        if many > here {
            lines.parts[0].0 = here;
            self.others(c, band + 1, x, many - here, &mut lines);
        }
        lines
    }
    /// So many lines of a plane, from sample `x` on, that lie in band `first` and in the next one.
    /// (All of them now: so whoever goes through the lines need not wait on the way.)
    #[inline(never)]
    fn others<'a>(
        &'a self,
        c: usize,
        first: usize,
        x: usize,
        many: usize,
        lines: &mut Lines<'a, S>,
    ) {
        let (high, mut left) = (1 << self.planes[c].band, many);
        for (part, i) in lines.parts[1..].iter_mut().zip(first..) {
            if left > 0 {
                *part = (left.min(high), &self.band(i)[c][x..]);
                left -= part.0;
            }
        }
    }
    /// Has the memory bring so many samples of so many lines from a place on, if they are there: whoever
    /// wants them comes soon.
    #[inline(always)]
    pub fn fetch(&self, c: usize, (x, y): (i32, i32), [wide, high]: [usize; 2]) {
        let plane = self.planes[c];
        let (x, y) = (x.max(0) as usize, y.max(0) as usize);
        let (mut line, end) = (y, (y + high).min(plane.high));
        let each = 64 / size_of::<S>();
        while line < end {
            let Some(band) = self.bands[line >> plane.band].get() else {
                return;
            };
            let first = line & ((1 << plane.band) - 1);
            let many = ((1 << plane.band) - first).min(end - line);
            let from = &band[c][first * plane.stride..];
            for i in 0..many {
                let line = &from[i * plane.stride..];
                let mut at = x;
                while at < x + wide {
                    if let Some(sample) = line.get(at) {
                        fetch(sample);
                    }
                    at += each;
                }
            }
            line += many;
        }
    }
    /// The same in one piece: made in `own` also where they lie in more than one band.
    #[inline(always)]
    pub fn in_one<'a, const W: usize>(
        &'a self,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> Lines<'a, S> {
        let plane = self.planes[c];
        let mut lines = Lines {
            parts: [(many, &[]), (0, &[]), (0, &[])],
            stride: W,
        };
        let line = at.1 as usize & ((1 << plane.band) - 1);
        let there = plane.inside::<W>(at, many);
        if let Some((x, y)) = there.filter(|_| line + many <= 1 << plane.band) {
            let band = self.band(y >> plane.band);
            lines.parts[0].1 = &band[c][line * plane.stride + x..];
            lines.stride = plane.stride;
        } else {
            lines.parts[0].1 = self.made::<W>(c, at, many, own);
        }
        lines
    }
    #[cold]
    #[inline(never)]
    fn made<'a, const W: usize>(
        &self,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> &'a [S] {
        let own = &mut own[..many * W];
        self.copy(c, at, own.as_chunks_mut::<W>().0);
        own
    }
    /// The same `many` lines of a picture, or of one of its fields, which has every other line from the
    /// first one on (0) or from the second one (1), and whose lines are counted by themselves. In one
    /// piece: made in `own` where an edge is near or they lie in more than one band. And how far it is from
    /// one of them to the next.
    #[inline(always)]
    pub fn of_field<'a, const W: usize>(
        &'a self,
        field: Option<usize>,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> (&'a [S], usize) {
        let (plane, from) = self.field(field, c);
        match self.as_it_is::<W>((c, plane, from), at, many) {
            Some(there) => there,
            None => (self.made_of_field::<W>((c, plane, from), at, many, own), W),
        }
    }
    /// A plane, or one of its fields, and where its first line begins.
    #[inline(always)]
    fn field(&self, field: Option<usize>, c: usize) -> (Plane, usize) {
        let whole = self.planes[c];
        match field {
            None => (whole, 0),
            Some(first) => (
                Plane {
                    high: whole.high / 2,
                    stride: whole.stride * 2,
                    band: whole.band - 1,
                    ..whole
                },
                first * whole.stride,
            ),
        }
    }
    #[inline(always)]
    fn as_it_is<const W: usize>(
        &self,
        (c, plane, from): (usize, Plane, usize),
        at: (i32, i32),
        many: usize,
    ) -> Option<(&[S], usize)> {
        let line = at.1 as usize & ((1 << plane.band) - 1);
        let there = plane.inside::<W>(at, many);
        let (x, y) = there.filter(|_| line + many <= 1 << plane.band)?;
        let band = self.band(y >> plane.band);
        Some((&band[c][line * plane.stride + from + x..], plane.stride))
    }
    /// The same for whoever wants something else beyond the edges: `line` says for each line that is not
    /// there as it is, of a field by itself, which one it is of the whole picture.
    #[inline(always)]
    pub fn of_field_by<'a, const W: usize>(
        &'a self,
        field: Option<usize>,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
        line: impl Fn(i32) -> usize,
    ) -> (&'a [S], usize) {
        let (plane, from) = self.field(field, c);
        if let Some(there) = self.as_it_is::<W>((c, plane, from), at, many) {
            return there;
        }
        let own = &mut own[..many * W];
        for (out, y) in own.as_chunks_mut::<W>().0.iter_mut().zip(at.1..) {
            *out = some_of(self.line(c, line(y)), at.0);
        }
        (own, W)
    }
    #[inline(never)]
    fn made_of_field<'a, const W: usize>(
        &self,
        (c, plane, from): (usize, Plane, usize),
        (x, y): (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> &'a [S] {
        let own = &mut own[..many * W];
        let last = plane.high as i32 - 1;
        let mut left = own.as_chunks_mut::<W>().0;
        let mut y = y;
        while !left.is_empty() {
            if y < 0 || y > last {
                // Beyond an edge it is one again and again: that of the whole picture, for its fields, too.
                let all = self.planes[c].high;
                let line = some_of(self.line(c, if y < 0 { 0 } else { all.max(1) - 1 }), x);
                let here = if y < 0 {
                    y.unsigned_abs() as usize
                } else {
                    many
                };
                let (now, rest) = left.split_at_mut(here.min(left.len()));
                now.fill(line);
                y += now.len() as i32;
                left = rest;
                continue;
            }
            let line = y as usize & ((1 << plane.band) - 1);
            // As many as follow each other there.
            let here = ((1 << plane.band) - line).min((last - y + 1) as usize);
            let (now, rest) = left.split_at_mut(here.min(left.len()));
            let band = y as usize >> plane.band;
            y += now.len() as i32;
            left = rest;
            let lines = &self.band(band)[c][line * plane.stride + from..];
            match usize::try_from(x).ok().filter(|x| x + W <= plane.wide) {
                Some(x) => {
                    let lines = Rows::<S, W>::new(&lines[x..], plane.stride, now.len());
                    for (out, line) in now.iter_mut().zip(lines) {
                        *out = *line;
                    }
                }
                None => {
                    for (out, line) in now.iter_mut().zip(lines.chunks(plane.stride)) {
                        *out = some_of(&line[..plane.wide], x);
                    }
                }
            }
        }
        own
    }
}
impl Plane {
    /// The place, if so many lines from there on, `W` samples of each, lie in the picture.
    #[inline(always)]
    fn inside<const W: usize>(&self, (x, y): (i32, i32), many: usize) -> Option<(usize, usize)> {
        // (What lies before the first one is far beyond the last one here.)
        let (x, y) = (x as u32 as usize, y as u32 as usize);
        let fits = |at: usize, many: usize, all: usize| at < all && many <= all - at;
        (fits(x, W, self.wide) && fits(y, many, self.high)).then_some((x, y))
    }
}

/// `W` samples of a line from `x` on; beyond its ends, those of the ends.
#[inline(always)]
fn some_of<S: Sample, const W: usize>(line: &[S], x: i32) -> [S; W] {
    let from = usize::try_from(x).ok();
    if let Some(samples) = from.and_then(|x| line.get(x..)?.first_chunk()) {
        return *samples;
    }
    let (Some(first), Some(last)) = (line.first(), line.last()) else {
        return [S::default(); W];
    };
    // So many lie before the line, and so many in it.
    let before = (-i64::from(x)).clamp(0, W as i64) as usize;
    let mut out = [*first; W];
    let inside = line.get(from.unwrap_or(0)..).unwrap_or_default();
    let (there, after) = out[before..].split_at_mut(inside.len().min(W - before));
    there.copy_from_slice(&inside[..there.len()]);
    after.fill(*last);
    out
}

/// Some lines of a picture, one below the other.
pub(super) struct Lines<'a, S> {
    /// They lie in up to three bands: how many there are in each, and these from the first sample on.
    parts: [(usize, &'a [S]); 3],
    stride: usize,
}
impl<'a, S: Sample> Lines<'a, S> {
    /// So many of a block that lies in one piece.
    pub fn of(all: &'a [S], stride: usize, many: usize) -> Self {
        Self {
            parts: [(many, all), (0, &[]), (0, &[])],
            stride,
        }
    }
    /// Those of the first band, which are all if they lie in one, from the first sample on; and how
    /// far it is from one line to the next.
    #[inline(always)]
    pub fn first(&self) -> (&'a [S], usize) {
        (self.parts[0].1, self.stride)
    }
    /// Those of each band, `W` samples of each line, and which one is the first.
    #[inline(always)]
    pub fn parts<const W: usize>(&self) -> impl Iterator<Item = (usize, Rows<'a, S, W>)> {
        let (mut first, stride) = (0, self.stride);
        let parts = self.parts.into_iter().take_while(|(many, _)| *many > 0);
        parts.map(move |(many, part)| {
            let from = first;
            first += many;
            (from, Rows::new(part, stride, many))
        })
    }
    /// Hands them over one after the other.
    #[inline(always)]
    pub fn each<const W: usize>(&self, mut with: impl FnMut(&'a [S; W])) {
        for (_, lines) in self.parts::<W>() {
            for line in lines {
                with(line);
            }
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
            (48, 64, [1, 1], 16),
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
                    // The same in one piece, and the fields of it, where it has as many lines in both.
                    let fields = if last[1] % 2 == 1 { 2 } else { 0 };
                    for field in std::iter::once(None).chain((0..fields).map(Some)) {
                        let (there, apart) = frame.of_field::<13>(field, c, (x, y), 9, &mut own);
                        for (k, line) in there.chunks(apart).take(9).enumerate() {
                            // (Beyond an edge both have the line of the whole picture.)
                            let y = match field {
                                None => y + k as i32,
                                Some(first) => (y + k as i32) * 2 + first as i32,
                            };
                            let y = y.clamp(0, last[1]) as usize;
                            let right = |i: usize| (x + i as i32).clamp(0, last[0]) as usize;
                            let right = (0..13).all(|i| line[i] == value(c, right(i), y));
                            assert!(right, "{shape:?} {c}: {x}, {y}, field {field:?}");
                        }
                        assert!(there.len() >= 8 * apart + 13);
                    }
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
