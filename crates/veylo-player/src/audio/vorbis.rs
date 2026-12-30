//! Vorbis I decoder, after the specification of Xiph.Org.
//!
//! The setup of a stream comes with its container: code books, floors (the rough shape of the
//! spectrum), residues (what is left of it) and how the channels share them. A packet is one block,
//! which gives its sound together with the next one: the first packet after a jump is silent.
//!
//! Output is interleaved f32 in the WAV order the [`super::mix::Remixer`] assumes for a channel
//! count.

// Channels, books and lines of several arrays are walked side by side, as the specification does it:
// indexing reads best.
#![allow(clippy::needless_range_loop)]

use std::sync::OnceLock;
use veylo_base::log;

use super::imdct::Imdct;
use crate::{AudioFrame, PlayerError, Result};

/// Why a packet cannot be decoded (logged, then played as silence).
type Res<T> = std::result::Result<T, &'static str>;

/// Numbers in the code books of a stream, all together: a real one has a tenth of this.
const MOST_NUMBERS: usize = 1 << 21;
const PASSES: usize = 8;

// ---------------------------------------------------------------------------
// Bits
// ---------------------------------------------------------------------------

/// Reads from the lowest bit up. Past the end come zeros; `over` tells.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}
impl Bits<'_> {
    /// The next bits, the first one lowest: at least 57 of them are there.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let byte = self.pos >> 3;
        let word = match self.data.get(byte..byte + 8) {
            Some(b) => u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => (0..8).rev().fold(0, |word, i| {
                word << 8 | u64::from(self.data.get(byte + i).copied().unwrap_or(0))
            }),
        };
        word >> (self.pos & 7)
    }
    /// `n` bits, up to 32.
    #[inline(always)]
    fn get(&mut self, n: u32) -> u32 {
        let v = self.peek() & ((1 << n) - 1);
        self.pos += n as usize;
        v as u32
    }
    fn size(&mut self, n: u32) -> usize {
        self.get(n) as usize
    }
    fn flag(&mut self) -> bool {
        self.get(1) != 0
    }
    fn over(&self) -> bool {
        self.pos > self.data.len() * 8
    }
}
/// Bits that hold every number up to `v`.
fn width(v: usize) -> u32 {
    usize::BITS - v.leading_zeros()
}

// ---------------------------------------------------------------------------
// Code books
// ---------------------------------------------------------------------------

/// Codewords up to this length take one look.
const FAST: u32 = 10;

struct Book {
    /// Numbers of an entry.
    dims: usize,
    /// By the next [`FAST`] bits: the entry they begin with, `<< 6` its length, or 0 for a longer
    /// one or none.
    fast: Vec<u32>,
    /// Longer ones in the order of their codes, turned around so that the first bit is the highest;
    /// the length and the entry.
    long: Vec<(u32, u32, u32)>,
    /// The numbers of all entries, one after the other; none in a book that is only read for which
    /// entry comes.
    numbers: Vec<f32>,
}
impl Book {
    fn read(b: &mut Bits, room: &mut usize) -> Res<Self> {
        if b.get(24) != 0x56_4342 {
            return Err("no code book where one must be");
        }
        let (dims, entries) = (b.size(16), b.size(24));
        *room = dims
            .max(1)
            .checked_mul(entries)
            .and_then(|n| room.checked_sub(n))
            .ok_or("code books without end")?;
        let mut lengths = vec![0u32; entries];
        if b.flag() {
            let (mut at, mut length) = (0, b.get(5) + 1);
            while at < entries {
                let many = b.size(width(entries - at));
                lengths
                    .get_mut(at..at + many)
                    .filter(|_| length <= 32)
                    .ok_or("a code book of more entries than it has")?
                    .fill(length);
                at += many;
                length += 1;
            }
        } else {
            let sparse = b.flag();
            for length in &mut lengths {
                if !sparse || b.flag() {
                    *length = b.get(5) + 1;
                }
            }
        }
        let numbers = match b.get(4) {
            0 => Vec::new(),
            kind @ (1 | 2) => {
                let (lowest, step) = (float(b.get(32)), float(b.get(32)));
                let (bits, running) = (b.get(4) + 1, b.flag());
                // Either every number of a book is there, or each of an entry is one of a few.
                let few = if kind == 1 {
                    root(entries, dims)
                } else {
                    entries * dims
                };
                let values: Vec<f32> = (0..few).map(|_| b.get(bits) as f32).collect();
                let mut numbers = Vec::with_capacity(entries * dims);
                for entry in 0..entries {
                    let (mut before, mut rest) = (0., entry);
                    for i in 0..dims {
                        let which = if kind == 1 {
                            rest % few
                        } else {
                            entry * dims + i
                        };
                        rest /= few.max(1);
                        let v = values[which] * step + lowest + before;
                        if running {
                            before = v;
                        }
                        numbers.push(v);
                    }
                }
                numbers
            }
            _ => return Err("a code book of a reserved kind"),
        };
        if b.over() {
            return Err("it ends within a code book");
        }
        let (fast, long) = codes(&lengths)?;
        Ok(Self {
            dims,
            fast,
            long,
            numbers,
        })
    }
    /// The entry that comes next.
    #[inline(always)]
    fn entry(&self, b: &mut Bits) -> Res<usize> {
        let next = b.peek();
        let word = self.fast[(next & ((1 << FAST) - 1)) as usize];
        let (entry, length) = if word != 0 {
            (word >> 6, word & 63)
        } else {
            self.longer(next as u32)?
        };
        b.pos += length as usize;
        if b.over() {
            return Err(END);
        }
        Ok(entry as usize)
    }
    #[cold]
    fn longer(&self, next: u32) -> Res<(u32, u32)> {
        let next = next.reverse_bits();
        let after = self.long.partition_point(|(code, ..)| *code <= next);
        let (code, length, entry) = *after
            .checked_sub(1)
            .and_then(|i| self.long.get(i))
            .ok_or("a code that is none")?;
        if (code ^ next) >> (32 - length) != 0 {
            return Err("a code that is none");
        }
        Ok((entry, length))
    }
    /// The numbers of the entry that comes next.
    #[inline(always)]
    fn numbers(&self, b: &mut Bits) -> Res<&[f32]> {
        let entry = self.entry(b)?;
        let numbers = &self.numbers[entry * self.dims..];
        Ok(&numbers[..self.dims])
    }
}
/// The packet is over, as an encoder may leave it: what is not there is zero.
const END: &str = "it ends too early";

type Codes = (Vec<u32>, Vec<(u32, u32, u32)>);
/// The codewords of entries of these lengths (0: none): each gets the lowest one that is free.
fn codes(lengths: &[u32]) -> Res<Codes> {
    let (mut fast, mut long) = (vec![0; 1 << FAST], Vec::new());
    // What is free of all codes is a branch of each length, at most.
    let mut free = [None; 33];
    free[0] = Some(0u32);
    let used = lengths.iter().filter(|length| **length > 0).count();
    for (entry, length) in lengths
        .iter()
        .enumerate()
        .filter(|(_, length)| **length > 0)
    {
        let length = *length;
        let from = (0..=length as usize).rev().find(|n| free[*n].is_some());
        let from = from.ok_or("a code book with more codes than there are")?;
        let code = free[from].take().unwrap_or(0);
        for longer in from + 1..=length as usize {
            free[longer] = Some(code | 1 << (32 - longer));
        }
        if length > FAST {
            long.push((code, length, entry as u32));
            continue;
        }
        // (A book of a single entry: whatever bit comes.)
        let every = if used == 1 { 1 } else { 1 << length };
        let first = if used == 1 {
            0
        } else {
            code.reverse_bits() as usize
        };
        let words = fast.iter_mut().skip(first).step_by(every);
        words.for_each(|word| *word = (entry as u32) << 6 | length);
    }
    long.sort_unstable();
    Ok((fast, long))
}
/// A number as the setup has it: 21 bits and a sign, times a power of two.
fn float(v: u32) -> f32 {
    let size = f64::from(v & 0x1f_ffff) * f64::from((v >> 21 & 0x3ff) as i32 - 788).exp2();
    (if v >> 31 != 0 { -size } else { size }) as f32
}
/// The largest number whose `n`th power is not more than `v`.
fn root(v: usize, n: usize) -> usize {
    let fits = |r: usize| {
        let power = (0..n).try_fold(1usize, |power, _| power.checked_mul(r));
        power.is_some_and(|power| power <= v)
    };
    if n == 0 || v == 0 {
        return 0;
    }
    let mut r = (v as f64).powf(1. / n as f64) as usize + 1;
    while !fits(r) {
        r -= 1;
    }
    r
}

// ---------------------------------------------------------------------------
// Floors: the rough shape of the spectrum
// ---------------------------------------------------------------------------

enum Floor {
    /// The first encoders': the shape of a filter.
    Filter(Filter),
    /// Straight lines from point to point.
    Lines(Lines),
}
struct Filter {
    order: usize,
    rate: f64,
    steps: usize,
    level_bits: u32,
    level: f64,
    books: Vec<usize>,
}
struct Class {
    dims: usize,
    /// Bits of the number that tells the books of its points, and the book it is in.
    bits: u32,
    master: usize,
    books: Vec<Option<usize>>,
}
struct Lines {
    parts: Vec<usize>,
    classes: Vec<Class>,
    /// How far apart two levels are, 1 to 4.
    times: usize,
    /// Where the points are, and the nearest ones on both sides among those before each.
    points: Vec<usize>,
    beside: Vec<(usize, usize)>,
    /// Which one comes next, from left to right.
    order: Vec<usize>,
}
/// What a packet says of a channel's floor.
enum Shape {
    /// Nothing at all: the channel is silent.
    None,
    /// The level, and the filter's angles.
    Filter(u32, Vec<f32>),
    /// The level of each point that is not on the line between those beside it.
    Lines(Vec<Option<usize>>),
}

impl Floor {
    fn read(b: &mut Bits, books: &[Book]) -> Res<Self> {
        let known = |book: usize| {
            if book < books.len() {
                Ok(book)
            } else {
                Err(NO_BOOK)
            }
        };
        match b.get(16) {
            0 => {
                let mut f = Filter {
                    order: b.size(8),
                    rate: f64::from(b.get(16)),
                    steps: b.size(16),
                    level_bits: b.get(6),
                    level: f64::from(b.get(8)),
                    books: Vec::new(),
                };
                for _ in 0..=b.get(4) {
                    let book = known(b.size(8))?;
                    if books[book].numbers.is_empty() {
                        return Err("a floor from a book without numbers");
                    }
                    f.books.push(book);
                }
                if f.order == 0 || f.rate == 0. || f.steps == 0 || !(1..=32).contains(&f.level_bits)
                {
                    return Err("a floor of nothing");
                }
                Ok(Self::Filter(f))
            }
            1 => {
                let parts: Vec<usize> = (0..b.get(5)).map(|_| b.size(4)).collect();
                let mut classes = Vec::new();
                for _ in 0..parts.iter().max().map_or(0, |most| most + 1) {
                    let (dims, bits) = (b.size(3) + 1, b.get(2));
                    let master = if bits > 0 { known(b.size(8))? } else { 0 };
                    let mut own = Vec::new();
                    for _ in 0..1 << bits {
                        own.push(b.size(8).checked_sub(1).map(known).transpose()?);
                    }
                    classes.push(Class {
                        dims,
                        bits,
                        master,
                        books: own,
                    });
                }
                let times = b.size(2) + 1;
                let bits = b.get(4);
                let mut points = vec![0, 1 << bits];
                for class in &parts {
                    points.extend((0..classes[*class].dims).map(|_| b.size(bits)));
                }
                let mut order: Vec<usize> = (0..points.len()).collect();
                order.sort_by_key(|i| points[*i]);
                if order.windows(2).any(|two| points[two[0]] == points[two[1]]) {
                    return Err("two points of a floor in one place");
                }
                let beside = (0..points.len()).map(|i| {
                    let nearest = |more: fn(&usize, &usize) -> bool| {
                        let before = (0..i).filter(|j| more(&points[*j], &points[i]));
                        before
                            .min_by_key(|j| points[*j].abs_diff(points[i]))
                            .unwrap_or(0)
                    };
                    (nearest(usize::lt), nearest(usize::gt))
                });
                Ok(Self::Lines(Lines {
                    beside: beside.collect(),
                    parts,
                    classes,
                    times,
                    points,
                    order,
                }))
            }
            _ => Err("a floor of a reserved kind"),
        }
    }

    fn shape(&self, b: &mut Bits, books: &[Book]) -> Res<Shape> {
        let shape = match self {
            Self::Filter(f) => f.shape(b, books),
            Self::Lines(f) => f.shape(b, books),
        };
        // (A packet that ends here has a silent channel.)
        match shape {
            Err(END) => Ok(Shape::None),
            other => other,
        }
    }
    /// Gives `lines` their shape.
    fn apply(&self, shape: &Shape, lines: &mut [f32]) {
        match (self, shape) {
            (Self::Filter(f), Shape::Filter(level, angles)) => f.apply(*level, angles, lines),
            (Self::Lines(f), Shape::Lines(levels)) => f.apply(levels, lines),
            _ => lines.fill(0.),
        }
    }
}
const NO_BOOK: &str = "a code book that is not there";

impl Filter {
    fn shape(&self, b: &mut Bits, books: &[Book]) -> Res<Shape> {
        let level = b.get(self.level_bits);
        if level == 0 {
            return Ok(Shape::None);
        }
        let book = *self
            .books
            .get(b.size(width(self.books.len())))
            .ok_or(NO_BOOK)?;
        let (mut angles, mut last) = (Vec::with_capacity(self.order), 0.);
        while angles.len() < self.order {
            angles.extend(books[book].numbers(b)?.iter().map(|v| v + last));
            last = angles.last().copied().unwrap_or(0.);
        }
        angles.truncate(self.order);
        Ok(Shape::Filter(level, angles))
    }
    fn apply(&self, level: u32, angles: &[f32], lines: &mut [f32]) {
        /// How high the ear hears a frequency.
        fn bark(hz: f64) -> f64 {
            13.1 * (0.00074 * hz).atan() + 2.24 * (0.000_000_018_5 * hz * hz).atan() + 0.0001 * hz
        }
        let cosines: Vec<f64> = angles.iter().map(|a| 2. * f64::from(*a).cos()).collect();
        let loud = f64::from(level) * self.level / (2f64.powi(self.level_bits as i32) - 1.);
        let (count, steps) = (lines.len() as f64, self.steps as f64);
        let (mut before, mut gain) = (None, 0.);
        for (i, line) in lines.iter_mut().enumerate() {
            let step = bark(self.rate * i as f64 / (2. * count)) * steps / bark(0.5 * self.rate);
            let step = step.floor().min(steps - 1.);
            if before != Some(step) {
                before = Some(step);
                let w = 2. * (std::f64::consts::PI * step / steps).cos();
                let (mut p, mut q) = (1., 1.);
                for pair in cosines.chunks(2) {
                    q *= pair[0] - w;
                    p *= pair.get(1).map_or(1., |c| c - w);
                }
                // (Twice its cosine: a quarter of the squares.)
                let (p, q) = if self.order % 2 == 1 {
                    (p * p * (1. - w * w / 4.), q * q / 4.)
                } else {
                    (p * p * (2. - w) / 4., q * q * (2. + w) / 4.)
                };
                gain = (0.115_129_25 * (loud / (p + q).sqrt() - self.level)).exp() as f32;
            }
            *line *= gain;
        }
    }
}

impl Lines {
    fn shape(&self, b: &mut Bits, books: &[Book]) -> Res<Shape> {
        if !b.flag() {
            return Ok(Shape::None);
        }
        let range = [256, 128, 86, 64][self.times - 1];
        let mut told = Vec::with_capacity(self.points.len());
        told.extend([(); 2].map(|()| b.size(width(range - 1))));
        for class in &self.parts {
            let class = &self.classes[*class];
            let mut which = match class.bits {
                0 => 0,
                _ => books[class.master].entry(b)?,
            };
            for _ in 0..class.dims {
                let book = class.books[which & (class.books.len() - 1)];
                which >>= class.bits;
                told.push(book.map_or(Ok(0), |book| books[book].entry(b))?);
            }
        }
        if b.over() {
            return Err(END);
        }
        // Each point is told as how far it is from the line between the two beside it.
        let mut levels: Vec<usize> = told[..2].iter().map(|v| (*v).min(range - 1)).collect();
        let mut turns = vec![true; told.len()];
        for i in 2..told.len() {
            let (low, high) = self.beside[i];
            let place = |i: usize| (self.points[i], levels[i]);
            let line = between(place(low), place(high), self.points[i]);
            let (above, below, v) = (range - line, line, told[i]);
            turns[i] = v > 0;
            if v > 0 {
                (turns[low], turns[high]) = (true, true);
            }
            let room = 2 * above.min(below);
            let level = match v {
                _ if v >= room && above > below => v,
                _ if v >= room => (line + above).saturating_sub(v + 1),
                _ if v % 2 == 1 => line - v.div_ceil(2),
                _ => line + v / 2,
            };
            levels.push(level.min(range - 1));
        }
        let each = levels.into_iter().zip(turns);
        Ok(Shape::Lines(
            each.map(|(v, turn)| turn.then_some(v * self.times))
                .collect(),
        ))
    }
    fn apply(&self, levels: &[Option<usize>], lines: &mut [f32]) {
        let steps = steps();
        // (Points whose level is on the line between others are none.)
        let mut points = self
            .order
            .iter()
            .filter_map(|i| Some((self.points[*i], levels[*i]?)));
        let (mut x, mut y) = points.next().unwrap_or((0, 0));
        let mut rest = lines;
        for (end, to) in points {
            // From one to the next, rounded as every decoder does it: so far with each line, and
            // one more whenever what is left over comes to a whole one.
            let (wide, high) = (end - x, y.abs_diff(to));
            let (each, more) = (high / wide, high % wide);
            let (part, after) = rest.split_at_mut(wide.min(rest.len()));
            let (mut level, mut over) = (y, 0);
            for line in part {
                *line *= steps[level & 255];
                over += more;
                let whole = usize::from(over >= wide);
                over -= whole * wide;
                let by = each + whole;
                level = if to < y {
                    level.wrapping_sub(by)
                } else {
                    level + by
                };
            }
            (x, y, rest) = (end, to, after);
        }
        rest.iter_mut().for_each(|line| *line *= steps[y & 255]);
    }
}
/// The level at `x` of the line from one point to another.
fn between((x0, y0): (usize, usize), (x1, y1): (usize, usize), x: usize) -> usize {
    let by = y0.abs_diff(y1) * (x - x0) / (x1 - x0);
    if y1 < y0 {
        y0 - by
    } else {
        y0 + by
    }
}
/// The 256 levels of a floor, a little more than half a dB apart.
fn steps() -> &'static [f32; 256] {
    static STEPS: OnceLock<[f32; 256]> = OnceLock::new();
    STEPS.get_or_init(|| {
        std::array::from_fn(|i| 10f64.powf((i as f64 - 255.) * 0.546_875 / 20.) as f32)
    })
}

// ---------------------------------------------------------------------------
// Residues: what is left of the spectrum
// ---------------------------------------------------------------------------

struct Residue {
    /// 0: the numbers of an entry lie apart; 1: side by side; 2: so, and the channels take turns.
    kind: u32,
    begin: usize,
    end: usize,
    part: usize,
    classes: usize,
    class_book: usize,
    /// By the class of a part and the pass.
    books: Vec<[Option<usize>; PASSES]>,
}
impl Residue {
    fn read(b: &mut Bits, books: &[Book]) -> Res<Self> {
        let mut r = Self {
            kind: b.get(16),
            begin: b.size(24),
            end: b.size(24),
            part: b.size(24) + 1,
            classes: b.size(6) + 1,
            class_book: b.size(8),
            books: Vec::new(),
        };
        if r.kind > 2 {
            return Err("a residue of a reserved kind");
        }
        let passes: Vec<u32> = (0..r.classes)
            .map(|_| b.get(3) | if b.flag() { b.get(5) << 3 } else { 0 })
            .collect();
        for passes in passes {
            let mut own = [None; PASSES];
            for (pass, book) in own.iter_mut().enumerate() {
                if passes >> pass & 1 != 0 {
                    let which = b.size(8);
                    if books.get(which).is_none_or(|book| book.numbers.is_empty()) {
                        return Err("a residue from a book without numbers");
                    }
                    *book = Some(which);
                }
            }
            r.books.push(own);
        }
        // (So that a part's class is always one there is.)
        let fits = |book: &Book| book.dims > 0;
        if !books.get(r.class_book).is_some_and(fits) {
            return Err(NO_BOOK);
        }
        Ok(r)
    }

    /// Adds what the packet has for the channels that are not silent, each its own `lines`.
    fn add(&self, b: &mut Bits, books: &[Book], lines: &mut [Vec<f32>], used: &[bool]) -> Res<()> {
        let count = lines.first().map_or(0, Vec::len);
        let done = if self.kind == 2 {
            if !used.contains(&true) {
                return Ok(());
            }
            let many = lines.len();
            let mut all = vec![0.; count * many];
            let done = self.vectors(b, books, std::slice::from_mut(&mut all), &[true]);
            if let [left, right] = lines {
                let both = left.iter_mut().zip(right).zip(all.as_chunks::<2>().0);
                both.for_each(|((l, r), v)| (*l, *r) = (v[0], v[1]));
            } else {
                for (c, lines) in lines.iter_mut().enumerate() {
                    let own = all.iter().skip(c).step_by(many);
                    lines.iter_mut().zip(own).for_each(|(line, v)| *line = *v);
                }
            }
            done
        } else {
            self.vectors(b, books, lines, used)
        };
        // (An encoder may leave out what is zero at the end.)
        match done {
            Err(END) => Ok(()),
            other => other,
        }
    }
    fn vectors(
        &self,
        b: &mut Bits,
        books: &[Book],
        all: &mut [Vec<f32>],
        used: &[bool],
    ) -> Res<()> {
        let count = all.first().map_or(0, Vec::len);
        let (begin, end) = (self.begin.min(count), self.end.min(count));
        let parts = end.saturating_sub(begin) / self.part;
        let class_book = &books[self.class_book];
        let mut classes = vec![vec![0u8; parts + class_book.dims]; all.len()];
        for pass in 0..PASSES {
            for first in (0..parts).step_by(class_book.dims) {
                if pass == 0 {
                    // One number has the classes of several parts.
                    for (classes, _) in classes.iter_mut().zip(used).filter(|(_, used)| **used) {
                        let mut which = class_book.entry(b)?;
                        for class in classes[first..first + class_book.dims].iter_mut().rev() {
                            *class = (which % self.classes) as u8;
                            which /= self.classes;
                        }
                    }
                }
                for part in first..parts.min(first + class_book.dims) {
                    for c in (0..all.len()).filter(|c| used[*c]) {
                        let Some(book) = self.books[usize::from(classes[c][part])][pass] else {
                            continue;
                        };
                        let to = &mut all[c][begin + part * self.part..][..self.part];
                        self.part(b, &books[book], to)?;
                    }
                }
            }
        }
        Ok(())
    }
    #[inline(always)]
    fn part(&self, b: &mut Bits, book: &Book, to: &mut [f32]) -> Res<()> {
        /// (Entries of a size known beforehand: the compiler adds them in one go.)
        fn side_by_side<const N: usize>(b: &mut Bits, book: &Book, to: &mut [f32]) -> Res<()> {
            let entries = book.numbers.as_chunks::<N>().0;
            for to in to.as_chunks_mut::<N>().0 {
                let numbers = entries[book.entry(b)?];
                (0..N).for_each(|i| to[i] += numbers[i]);
            }
            Ok(())
        }
        if self.kind == 0 {
            let apart = to.len() / book.dims;
            for i in 0..apart {
                let to = to[i..].iter_mut().step_by(apart);
                to.zip(book.numbers(b)?).for_each(|(to, v)| *to += v);
            }
            return Ok(());
        }
        match book.dims {
            1 => side_by_side::<1>(b, book, to),
            2 if to.len() % 2 == 0 => side_by_side::<2>(b, book, to),
            4 if to.len() % 4 == 0 => side_by_side::<4>(b, book, to),
            8 if to.len() % 8 == 0 => side_by_side::<8>(b, book, to),
            _ => {
                for to in to.chunks_mut(book.dims) {
                    to.iter_mut()
                        .zip(book.numbers(b)?)
                        .for_each(|(to, v)| *to += v);
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------

/// How the channels share floors and residues.
struct Mapping {
    /// Pairs of channels that hold a value and how the other one differs.
    pairs: Vec<(usize, usize)>,
    /// Which of the following each channel has; then the floor and the residue of each.
    parts: Vec<usize>,
    each: Vec<(usize, usize)>,
}
struct Setup {
    channels: usize,
    rate: u32,
    /// Lines of a short and of a long block: half of their samples.
    lines: [usize; 2],
    books: Vec<Book>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    /// Whether its block is long, and its mapping.
    modes: Vec<(bool, usize)>,
}
impl Setup {
    fn read(first: &[u8], setup: &[u8]) -> Res<Self> {
        let mut b = Bits {
            data: first,
            pos: 56,
        };
        let version = b.get(32);
        let (channels, rate) = (b.size(8), b.get(32));
        b.pos += 96;
        let lines = [(); 2].map(|()| (1usize << b.get(4)) / 2);
        let sizes = 32..=4096;
        if version != 0 || channels == 0 || rate == 0 || !b.flag() || b.over() {
            return Err("its first header is damaged");
        }
        if lines[0] > lines[1] || !lines.iter().all(|n| sizes.contains(n)) {
            return Err("blocks of a size that there is not");
        }
        let mut b = Bits {
            data: setup,
            pos: 56,
        };
        let mut room = MOST_NUMBERS;
        let books: Vec<Book> = (0..=b.get(8))
            .map(|_| Book::read(&mut b, &mut room))
            .collect::<Res<_>>()?;
        if (0..=b.get(6)).any(|_| b.get(16) != 0) {
            return Err("a transform that there is not");
        }
        let floors: Vec<Floor> = (0..=b.get(6))
            .map(|_| Floor::read(&mut b, &books))
            .collect::<Res<_>>()?;
        let residues: Vec<Residue> = (0..=b.get(6))
            .map(|_| Residue::read(&mut b, &books))
            .collect::<Res<_>>()?;
        let mut mappings = Vec::new();
        for _ in 0..=b.get(6) {
            if b.get(16) != 0 {
                return Err("a mapping of a reserved kind");
            }
            let many = if b.flag() { b.size(4) + 1 } else { 1 };
            let mut pairs = Vec::new();
            if b.flag() {
                let bits = width(channels - 1);
                for _ in 0..=b.get(8) {
                    let pair = (b.size(bits), b.size(bits));
                    if pair.0 == pair.1 || pair.0.max(pair.1) >= channels {
                        return Err("two channels that are none");
                    }
                    pairs.push(pair);
                }
            }
            if b.get(2) != 0 {
                return Err("a mapping of a reserved kind");
            }
            let mut parts = vec![0; channels];
            if many > 1 {
                parts.fill_with(|| b.size(4));
            }
            let each: Vec<(usize, usize)> = (0..many)
                .map(|_| {
                    b.get(8);
                    (b.size(8), b.size(8))
                })
                .collect();
            let known = |(floor, residue): &(usize, usize)| {
                *floor < floors.len() && *residue < residues.len()
            };
            if !each.iter().all(known) || parts.iter().any(|part| *part >= many) {
                return Err("a mapping to what is not there");
            }
            mappings.push(Mapping { pairs, parts, each });
        }
        let mut modes = Vec::new();
        for _ in 0..=b.get(6) {
            let (long, reserved, mapping) = (b.flag(), b.get(32), b.size(8));
            if reserved != 0 || mapping >= mappings.len() {
                return Err("a mode that there is not");
            }
            modes.push((long, mapping));
        }
        if !b.flag() || b.over() {
            return Err("its setup ends too early");
        }
        Ok(Self {
            channels,
            rate,
            lines,
            books,
            floors,
            residues,
            mappings,
            modes,
        })
    }

    /// The lines of a block, into those of each channel, which are zero.
    fn spectrum(&self, b: &mut Bits, mapping: &Mapping, lines: &mut [Vec<f32>]) -> Res<()> {
        let floor = |c: usize| &self.floors[mapping.each[mapping.parts[c]].0];
        let shapes = (0..self.channels).map(|c| floor(c).shape(b, &self.books));
        let shapes: Vec<Shape> = shapes.collect::<Res<_>>()?;
        let mut used: Vec<bool> = shapes.iter().map(|s| !matches!(s, Shape::None)).collect();
        for (one, two) in &mapping.pairs {
            let either = used[*one] || used[*two];
            (used[*one], used[*two]) = (either, either);
        }
        for (part, (_, residue)) in mapping.each.iter().enumerate() {
            // (All channels, most of the time: then they stay where they are.)
            let residue = &self.residues[*residue];
            if mapping.each.len() == 1 {
                residue.add(b, &self.books, lines, &used)?;
                continue;
            }
            let own = |c: &usize| mapping.parts[*c] == part;
            let own: Vec<usize> = (0..self.channels).filter(own).collect();
            let used: Vec<bool> = own.iter().map(|c| used[*c]).collect();
            let mut each: Vec<_> = own.iter().map(|c| std::mem::take(&mut lines[*c])).collect();
            let done = residue.add(b, &self.books, &mut each, &used);
            own.iter().zip(each).for_each(|(c, each)| lines[*c] = each);
            done?;
        }
        for (one, two) in mapping.pairs.iter().rev() {
            if let Ok([size, angle]) = lines.get_disjoint_mut([*one, *two]) {
                let both = size.iter_mut().zip(angle);
                both.for_each(|(m, a)| (*m, *a) = apart(*m, *a));
            }
        }
        for (c, lines) in lines.iter_mut().enumerate() {
            floor(c).apply(&shapes[c], lines);
        }
        Ok(())
    }
}

/// The first and the last of a stream's three headers, out of what a container keeps: Matroska
/// their lengths and all three, others all three one after the other, or only these two.
fn headers(extra: &[u8]) -> Option<(&[u8], &[u8])> {
    let is = |p: &[u8], kind: u8| p.len() > 7 && p[0] == kind && &p[1..7] == b"vorbis";
    if !is(extra, 1) {
        // How many there are but one; then their lengths, in bytes that add up while they are 255.
        let (count, mut rest) = extra.split_first()?;
        let mut lengths = Vec::new();
        for _ in 0..*count {
            let more = rest.iter().position(|b| *b != 255)?;
            lengths.push(255 * more + usize::from(rest[more]));
            rest = &rest[more + 1..];
        }
        let mut packets = Vec::new();
        for length in lengths {
            let (packet, after) = rest.split_at_checked(length)?;
            packets.push(packet);
            rest = after;
        }
        packets.push(rest);
        let find = |kind| packets.iter().copied().find(|p| is(p, kind));
        return Some((find(1)?, find(5)?));
    }
    // (The first one is always as long as this.)
    let (first, rest) = extra.split_at_checked(30)?;
    let at = rest.windows(7).position(|w| w == b"\x05vorbis")?;
    Some((first, &rest[at..]))
}

/// Which channel of a stream goes where, by how many there are: the front ones come left, middle,
/// right in it, and the one for the bass last.
fn order(channels: usize) -> &'static [usize] {
    match channels {
        3 => &[0, 2, 1],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 5, 3, 4],
        7 => &[0, 2, 1, 6, 5, 3, 4],
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => &[],
    }
}

pub struct VorbisDecoder {
    setup: Setup,
    transforms: [Imdct; 2],
    /// How a short and a long block fade in.
    fades: [Vec<f32>; 2],
    /// The half of the last block that waits for the next one, of each channel; none after a jump.
    waiting: Vec<Vec<f32>>,
    /// The packet at hand: the lines of each channel, then one channel's block and its sound.
    lines: Vec<Vec<f32>>,
    wave: Vec<f32>,
    sound: Vec<f32>,
    muted: bool,
}
impl VorbisDecoder {
    pub fn new(extra: &[u8]) -> Result<Self> {
        let damaged = |what: &str| PlayerError::Audio(format!("Vorbis: {what}"));
        let (first, setup) = headers(extra).ok_or_else(|| damaged("its headers are not there"))?;
        let setup = Setup::read(first, setup).map_err(damaged)?;
        let fade = |lines: usize| -> Vec<f32> {
            let half = std::f64::consts::FRAC_PI_2;
            let sine = |i: usize| ((i as f64 + 0.5) / lines as f64 * half).sin();
            (0..lines)
                .map(|i| (half * sine(i) * sine(i)).sin() as f32)
                .collect()
        };
        Ok(Self {
            transforms: setup.lines.map(|lines| Imdct::new(2 * lines)),
            fades: setup.lines.map(fade),
            waiting: Vec::new(),
            lines: vec![Vec::new(); setup.channels],
            wave: Vec::new(),
            sound: Vec::new(),
            muted: false,
            setup,
        })
    }

    /// The sound of a packet: none of the first one after the beginning or a jump.
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Res<Vec<AudioFrame>> {
        let s = &self.setup;
        let mut b = Bits { data, pos: 0 };
        if b.flag() {
            return Err("it is no packet of sound");
        }
        let mode = b.size(width(s.modes.len() - 1));
        let (long, mapping) = *s.modes.get(mode).ok_or("a mode that there is not")?;
        if long {
            // Which blocks are beside it: the one before is known, and the one after will be.
            b.get(2);
        }
        let count = s.lines[usize::from(long)];
        let silent = |lines: &mut Vec<f32>| {
            lines.clear();
            lines.resize(count, 0.);
        };
        self.lines.iter_mut().for_each(silent);
        let done = s.spectrum(&mut b, &s.mappings[mapping], &mut self.lines);
        self.muted = done.is_err();
        if let Err(what) = done {
            log::warn!("audio: Vorbis packet at {pts:.3}s muted: {what}");
            self.lines.iter_mut().for_each(silent);
        }

        let ready = !self.waiting.is_empty();
        let frames = if ready {
            (self.waiting[0].len() + count) / 2
        } else {
            0
        };
        let mut samples = vec![0f32; frames * s.channels];
        self.waiting.resize(s.channels, Vec::new());
        let places = order(s.channels);
        self.sound.resize(frames, 0.);
        for (c, (lines, waiting)) in self.lines.iter().zip(&mut self.waiting).enumerate() {
            self.wave.resize(count, 0.);
            self.transforms[usize::from(long)].half(lines, &mut self.wave);
            if ready {
                // The shorter one of two blocks says how long the fade between them is.
                let short = waiting.len().min(count) == s.lines[0];
                let fade = &self.fades[usize::from(!short)];
                overlap(waiting, &self.wave, fade, &mut self.sound);
                // (Damage can come out as no number at all, which the filters after us would keep.)
                let known = |v: &mut f32| *v = if v.is_finite() { *v } else { 0. };
                self.sound.iter_mut().for_each(known);
                let place = places.iter().position(|p| *p == c).unwrap_or(c);
                let each = samples.chunks_exact_mut(s.channels);
                each.zip(&self.sound).for_each(|(to, v)| to[place] = *v);
            }
            std::mem::swap(waiting, &mut self.wave);
        }
        if frames == 0 {
            return Ok(Vec::new());
        }
        Ok(vec![AudioFrame {
            pts_secs: pts,
            sample_rate: s.rate,
            channels: s.channels as u16,
            samples,
        }])
    }

    /// Whether the last packet gave silence in place of its sound.
    pub fn concealed(&self) -> bool {
        self.muted
    }
    /// After a jump.
    pub fn reset(&mut self) {
        self.waiting.clear();
    }
}

/// Two channels out of the larger one of them and how the other one differs.
#[inline(always)]
fn apart(m: f32, a: f32) -> (f32, f32) {
    match (m > 0., a > 0.) {
        (true, true) => (m, m - a),
        (true, false) => (m + a, m),
        (false, true) => (m, m + a),
        (false, false) => (m - a, m),
    }
}

/// The sound from the middle of one block to the middle of the next: the half of each around its
/// middle is there, and the rest of a block is these waves once more, backwards.
fn overlap(before: &[f32], next: &[f32], fade: &[f32], sound: &mut [f32]) {
    let (a, b, m) = (before.len() / 2, next.len() / 2, fade.len() / 2);
    // What only one of them has, on both sides of the fade.
    let (alone, before) = before[a..].split_at(a - m);
    let (sound, rest) = sound.split_at_mut(a + m);
    let (first, sound) = sound.split_at_mut(a - m);
    first.iter_mut().zip(alone).for_each(|(s, v)| *s = -v);
    rest.iter_mut().zip(&next[m..b]).for_each(|(s, v)| *s = -v);
    let next = &next[..m];
    let (low, high) = fade.split_at(m);
    let (one, two) = sound.split_at_mut(m);
    let sides = low.iter().zip(high.iter().rev());
    let waves = next.iter().rev().zip(before);
    for (s, ((n, w), (rise, fall))) in one.iter_mut().zip(waves.zip(sides)) {
        *s = n * rise - w * fall;
    }
    let sides = high.iter().zip(low.iter().rev());
    let waves = next.iter().zip(before.iter().rev());
    for (s, ((n, w), (rise, fall))) in two.iter_mut().zip(waves.zip(sides)) {
        *s = -(n * rise) - w * fall;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bits, the way an encoder writes them.
    #[derive(Clone, Default)]
    struct Out {
        bytes: Vec<u8>,
        bits: usize,
    }
    impl Out {
        /// Numbers and the bits of each.
        fn put(&mut self, all: &[(u32, u32)]) -> &mut Self {
            for (v, n) in all {
                for i in 0..*n {
                    if self.bits.is_multiple_of(8) {
                        self.bytes.push(0);
                    }
                    *self.bytes.last_mut().unwrap() |= ((v >> i & 1) as u8) << (self.bits % 8);
                    self.bits += 1;
                }
            }
            self
        }
        fn header(kind: u8) -> Self {
            let mut bytes = vec![kind];
            bytes.extend(b"vorbis");
            Self { bytes, bits: 56 }
        }
    }
    /// A number the way a setup has it.
    fn packed(v: f64) -> u32 {
        768 << 21 | (v * f64::from(1 << 20)).round() as u32
    }

    /// Two channels at 44.1 kHz in blocks of 256 and 2048 samples, as bare as a stream can be.
    #[derive(Clone, Copy)]
    struct Made {
        filter: bool,
        kind: u32,
        pair: bool,
    }
    impl Made {
        fn headers(self) -> Vec<u8> {
            let mut first = Out::header(1);
            first.put(&[
                (0, 32),
                (2, 8),
                (44_100, 32),
                (0, 32),
                (0, 32),
                (0, 32),
                (8, 4),
                (11, 4),
                (1, 1),
            ]);
            let mut out = Out::header(5);
            out.put(&[(2, 8)]);
            let book = [(0x56_4342, 24)];
            // Yes or no; then two numbers, zero or a one and a zero; then two angles, the second
            // told from the first.
            out.put(&book)
                .put(&[(1, 16), (2, 24), (0, 2), (0, 5), (0, 5), (0, 4)]);
            out.put(&book)
                .put(&[(2, 16), (2, 24), (0, 2), (0, 5), (0, 5), (2, 4)]);
            out.put(&[(0, 32), (packed(1.), 32), (0, 4), (0, 1), (0b0100, 4)]);
            out.put(&book)
                .put(&[(2, 16), (1, 24), (0, 2), (0, 5), (2, 4)]);
            out.put(&[
                (0, 32),
                (packed(std::f64::consts::FRAC_PI_3), 32),
                (0, 4),
                (1, 1),
                (3, 2),
            ]);
            out.put(&[(0, 6), (0, 16), (0, 6), (u32::from(!self.filter), 16)]);
            if self.filter {
                // Of these two angles the filter is flat: 30 dB for its 15 levels.
                out.put(&[
                    (2, 8),
                    (44_100, 16),
                    (256, 16),
                    (4, 6),
                    (30, 8),
                    (0, 4),
                    (2, 8),
                ]);
            } else {
                // A line from one end to the other.
                out.put(&[(0, 5), (0, 2), (10, 4)]);
            }
            let end = if self.kind == 2 { 2048 } else { 1024 };
            out.put(&[
                (0, 6),
                (self.kind, 16),
                (0, 24),
                (end, 24),
                (7, 24),
                (1, 6),
                (0, 8),
            ]);
            out.put(&[(0, 4), (1, 4), (1, 8)]);
            out.put(&[(0, 6), (0, 16), (0, 1), (u32::from(self.pair), 1)]);
            if self.pair {
                out.put(&[(0, 8), (0, 1), (1, 1)]);
            }
            out.put(&[(0, 2), (0, 24)]);
            out.put(&[
                (1, 6),
                (0, 1),
                (0, 32),
                (0, 8),
                (1, 1),
                (0, 32),
                (0, 8),
                (1, 1),
            ]);
            [first.bytes, out.bytes].concat()
        }
        /// A block with a one at the places given, of those the residue has, in each channel.
        fn packet(self, long: bool, level: u32, ones: [&[u32]; 2]) -> Vec<u8> {
            let mut out = Out::default();
            out.put(&[(0, 1), (u32::from(long), 1), (3, if long { 2 } else { 0 })]);
            for ones in ones {
                match (self.filter, ones.is_empty()) {
                    (true, true) => out.put(&[(0, 4)]),
                    (true, false) => out.put(&[(level, 4), (0, 1), (0, 1)]),
                    (false, true) => out.put(&[(0, 1)]),
                    (false, false) => out.put(&[(1, 1), (level, 8), (level, 8)]),
                };
            }
            let lines = if long { 1024 } else { 128 };
            let both = self.kind == 2;
            for part in (0..if both { 2 * lines } else { lines }).step_by(8) {
                let own = |c: usize| !both && (self.pair || !ones[c].is_empty()) || both && c == 0;
                let here = |c: usize, i: u32| ones[c].contains(&(part + i));
                let some = |c: usize| (0..8).any(|i| here(c, i));
                (0..2).filter(|c| own(*c)).for_each(|c| {
                    out.put(&[(u32::from(some(c)), 1)]);
                });
                for c in (0..2).filter(|c| own(*c) && some(*c)) {
                    // The first number of each entry, in one of two orders.
                    let apart = if self.kind == 0 { 1 } else { 2 };
                    (0..4).for_each(|i| {
                        out.put(&[(u32::from(here(c, i * apart)), 1)]);
                    });
                }
            }
            out.bytes
        }
        /// How strong both channels are, once everything runs.
        fn power(self, long: bool, level: u32, ones: [&[u32]; 2]) -> [f64; 2] {
            let mut dec = VorbisDecoder::new(&self.headers()).unwrap();
            let packet = self.packet(long, level, ones);
            assert!(dec.decode(&packet, 0.).unwrap().is_empty());
            let mut sound = Vec::new();
            for _ in 0..12 {
                let frames = dec.decode(&packet, 0.).unwrap();
                assert!(!dec.concealed());
                assert_eq!((frames[0].sample_rate, frames[0].channels), (44_100, 2));
                assert_eq!(frames[0].samples.len(), if long { 2048 } else { 256 });
                sound.extend(frames[0].samples.clone());
            }
            [0, 1].map(|c| {
                let one = sound.iter().skip(c).step_by(2);
                2. * one.map(|s| f64::from(*s).powi(2)).sum::<f64>() / sound.len() as f64
            })
        }
    }
    fn near(what: &str, is: f64, wanted: f64) {
        let apart = (is - wanted).abs();
        assert!(
            apart <= 0.01 * wanted.max(1e-9),
            "{what}: {is}, not {wanted}"
        );
    }

    #[test]
    fn a_line_comes_out_as_strong_as_it_is() {
        for (filter, kind) in [(false, 0), (false, 1), (false, 2), (true, 1)] {
            let made = Made {
                filter,
                kind,
                pair: false,
            };
            let full = if filter { 15 } else { 255 };
            // (The channels take turns in the third kind: this is line 9 of the first one.)
            let one: &[u32] = if kind == 0 { &[17] } else { &[18] };
            for long in [false, true] {
                let what = format!("floor {filter}, residue {kind}, long {long}");
                let other: &[u32] = if kind == 2 { one } else { &[] };
                let [left, right] = made.power(long, full, [one, other]);
                near(&what, left, 0.5);
                assert_eq!(right, 0., "{what}");
                // A third less of its 30 dB; twenty steps of a little more than half a dB.
                let (level, db) = if filter {
                    (10, 10.)
                } else {
                    (235, 20. * 0.546_875)
                };
                let [left, _] = made.power(long, level, [one, other]);
                near(&what, left, 0.5 * 10f64.powf(-db / 10.));
            }
        }
    }

    #[test]
    fn two_channels_that_go_together_are_told_apart() {
        let made = Made {
            filter: false,
            kind: 1,
            pair: true,
        };
        // A line that both say is the left one's; where only the first does, both have it, and where
        // only the second does, the right one.
        let [left, right] = made.power(true, 255, [&[40], &[40]]);
        near("left alone", left, 0.5);
        near("not right", right, 0.);
        let [left, right] = made.power(true, 255, [&[40], &[60]]);
        near("left with one", left, 0.5);
        near("right with two", right, 1.);
        assert_eq!(apart(3., 1.), (3., 2.));
        assert_eq!(apart(3., -1.), (2., 3.));
        assert_eq!(apart(-3., 1.), (-3., -2.));
        assert_eq!(apart(-3., -1.), (-2., -3.));
    }

    #[test]
    fn blocks_of_both_sizes_follow_each_other() {
        let made = Made {
            filter: false,
            kind: 1,
            pair: false,
        };
        let mut dec = VorbisDecoder::new(&made.headers()).unwrap();
        let (short, long) = (
            made.packet(false, 255, [&[], &[]]),
            made.packet(true, 255, [&[], &[]]),
        );
        let mut lengths = Vec::new();
        for packet in [&short, &short, &long, &long, &short] {
            let frames = dec.decode(packet, 0.).unwrap();
            lengths.push(frames.first().map_or(0, |f| f.samples.len() / 2));
        }
        assert_eq!(lengths, [0, 128, 576, 1024, 576]);
        // After a jump nothing is left to go on from.
        dec.reset();
        assert!(dec.decode(&short, 0.).unwrap().is_empty());
        assert!(dec.decode(&[1], 0.).is_err());
    }

    #[test]
    fn codes_are_the_ones_of_the_specification() {
        let lengths = [2, 4, 4, 4, 4, 2, 3, 3, 0];
        let (fast, long) = codes(&lengths).unwrap();
        assert!(long.is_empty());
        for (entry, code) in ["00", "0100", "0101", "0110", "0111", "10", "110", "111"]
            .iter()
            .enumerate()
        {
            let bits = code
                .bytes()
                .rev()
                .fold(0, |v, b| v << 1 | usize::from(b == b'1'));
            assert_eq!(
                fast[bits],
                (entry as u32) << 6 | code.len() as u32,
                "{code}"
            );
        }
        assert!(codes(&[1, 1, 1]).is_err());
        assert!(codes(&[1]).unwrap().0.iter().all(|word| *word == 1));
        // Long ones are found by where they lie.
        let mut lengths = vec![12; 4095];
        lengths.extend([13, 13]);
        let (fast, long) = codes(&lengths).unwrap();
        let book = Book {
            dims: 0,
            fast,
            long,
            numbers: Vec::new(),
        };
        for entry in [0u32, 1, 2047, 4094] {
            let word = (entry.reverse_bits() >> 20).to_le_bytes();
            assert_eq!(
                book.entry(&mut Bits {
                    data: &word,
                    pos: 0
                }),
                Ok(entry as usize)
            );
        }
        let last = [0xff, 0xff];
        assert_eq!(
            book.entry(&mut Bits {
                data: &last,
                pos: 0
            }),
            Ok(4096)
        );
        assert_eq!(
            book.entry(&mut Bits {
                data: &last,
                pos: 8
            }),
            Err(END)
        );
    }

    #[test]
    fn numbers_of_the_setup_are_read() {
        assert_eq!(float(packed(1.)), 1.);
        assert_eq!(float(packed(0.375) | 1 << 31), -0.375);
        let roots = [
            (8, 3),
            (9, 3),
            (26, 3),
            (27, 3),
            (1, 9),
            (6561, 8),
            (100, 0),
            (0, 2),
        ];
        assert_eq!(roots.map(|(v, n)| root(v, n)), [2, 2, 2, 3, 1, 3, 0, 0]);
        assert_eq!([0, 1, 2, 7, 8].map(width), [0, 1, 2, 3, 4]);
        assert!((steps()[0] - 1.064_986_3e-7).abs() < 1e-13 && steps()[255] == 1.);
    }

    #[test]
    fn headers_are_found_in_every_wrapping() {
        let mut first = b"\x01vorbis".to_vec();
        first.resize(30, 0);
        let comment = [b"\x03vorbis".to_vec(), vec![b'x'; 300]].concat();
        let setup = b"\x05vorbis-setup".to_vec();
        let want = Some((&first[..], &setup[..]));
        let laced = [&[2, 30, 255, 52], &first[..], &comment, &setup].concat();
        assert_eq!(headers(&laced), want);
        assert_eq!(headers(&[&first[..], &comment, &setup].concat()), want);
        assert_eq!(headers(&[&first[..], &setup].concat()), want);
        assert_eq!(headers(&laced[..200]), None);
        assert_eq!(headers(&[]), None);
    }

    #[test]
    fn damage_is_an_error_or_silence() {
        for filter in [false, true] {
            let made = Made {
                filter,
                kind: 2,
                pair: true,
            };
            let headers = made.headers();
            let packet = made.packet(
                true,
                if filter { 15 } else { 255 },
                [&[18, 300], &[18, 300]],
            );
            let play = |dec: &mut VorbisDecoder, packet: &[u8]| {
                for _ in 0..2 {
                    let frames = dec.decode(packet, 0.).unwrap_or_default();
                    assert!(frames
                        .iter()
                        .flat_map(|f| &f.samples)
                        .all(|s| s.is_finite()));
                }
            };
            crate::robust::hammer("vorbis headers", &headers, |headers| {
                let Ok(mut dec) = VorbisDecoder::new(&headers) else {
                    return false;
                };
                play(&mut dec, &packet);
                true
            });
            let mut dec = VorbisDecoder::new(&headers).unwrap();
            crate::robust::hammer("vorbis packets", &packet, |packet| {
                play(&mut dec, &packet);
                true
            });
        }
        // A block that cannot be read has its time all the same.
        let made = Made {
            filter: false,
            kind: 1,
            pair: false,
        };
        let mut dec = VorbisDecoder::new(&made.headers()).unwrap();
        dec.setup.floors.clear();
        dec.setup.floors.push(Floor::Lines(Lines {
            parts: vec![0],
            classes: vec![Class {
                dims: 1,
                bits: 0,
                master: 0,
                books: vec![Some(0)],
            }],
            times: 1,
            points: vec![0, 1024, 512],
            beside: vec![(0, 0), (0, 0), (0, 1)],
            order: vec![0, 2, 1],
        }));
        dec.setup.books[0].fast.fill(0);
        let packet = made.packet(true, 255, [&[18], &[]]);
        assert!(dec.decode(&packet, 0.).unwrap().is_empty() && dec.concealed());
        assert_eq!(dec.decode(&packet, 0.).unwrap()[0].samples, vec![0.; 2048]);
    }
}
