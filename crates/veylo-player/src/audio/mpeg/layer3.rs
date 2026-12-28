//! Layer III: two granules (one at the low rates) of 576 lines for each channel, in Huffman codes
//! whose bits may lie in the frames before.

use std::ops::Range;
use std::sync::OnceLock;

use super::synthesis::Slot;
use super::tables::{Words, BANDS, BOOK_OF, MORE_BITS, PAIRS, QUADS};
use super::{Bits, Header, Res, CHANNELS};
use crate::audio::imdct::add_product;

/// Lines of a granule: 18 of each of the filter bank's 32 bands.
const LINES: usize = 576;
const SLOTS: usize = 18;
/// Bytes a frame may reach back at most.
const REACH: usize = 511;
/// The largest value there is: 15 and thirteen bits more.
const LARGEST: usize = 15 + 8191;
/// Bands of a granule at most: 13 for each window of a short block.
const MOST_BANDS: usize = 39;

type Lines = [f32; LINES];

// ---------------------------------------------------------------------------
// Constant tables
// ---------------------------------------------------------------------------

/// Codewords up to this length take one look.
const FAST: u32 = 9;

/// A Huffman code ready to be read.
struct Code {
    /// By the next [`FAST`] bits: what they stand for and `<< 4` its length, or 0 for a longer one.
    fast: Vec<u16>,
    /// Where each codeword begins among all numbers of 32 bits.
    starts: Vec<u32>,
    words: Words,
}
impl Code {
    fn new(words: Words) -> Self {
        let mut fast = vec![0; 1 << FAST];
        let mut starts = Vec::with_capacity(words.len());
        let mut at = 0u64;
        for (value, length) in words {
            starts.push(at as u32);
            let end = at + (1 << (32 - length));
            if u32::from(*length) <= FAST {
                let word = u16::from(*value) << 4 | u16::from(*length);
                fast[(at >> (32 - FAST)) as usize..(end >> (32 - FAST)) as usize].fill(word);
            }
            at = end;
        }
        Self {
            fast,
            starts,
            words,
        }
    }
    /// What `next` begins with, and how many bits of it that is.
    #[inline(always)]
    fn read(&self, next: u64) -> (u8, u32) {
        let word = self.fast[(next >> (64 - FAST)) as usize];
        if word != 0 {
            return ((word >> 4) as u8, u32::from(word & 15));
        }
        let next = (next >> 32) as u32;
        let after = self.starts.partition_point(|start| *start <= next);
        let (value, length) = self.words[after - 1];
        (value, u32::from(length))
    }
}

struct Tables {
    pairs: Vec<Code>,
    quads: Code,
    /// `x^(4/3)`.
    power: Vec<f32>,
    /// `2^(n/4)`, from [`QUIETEST`] on.
    gain: Vec<f32>,
    /// The transform of 18 lines, in two halves, and that of 6.
    even: [[f32; 9]; 9],
    odd: [[f32; 9]; 9],
    short: [[f32; 6]; 6],
    /// How a block fades in and how it fades out, by its kind, and what the long transform leaves
    /// to be done.
    fade: [[[f32; 18]; 2]; 4],
    window: [f32; 12],
    /// What the lines at either side of the border between two bands have of each other.
    alias: [(f32, f32); 8],
}
/// Which wave slot `i` of a long block's first half is, with which sign, and which one, with the
/// other sign, that of its second half: from the middle on and back again; back and on to it.
fn half(i: usize) -> (usize, f64, usize) {
    if i < 9 {
        (9 + i, 1., 8 - i)
    } else {
        (26 - i, -1., i - 9)
    }
}
/// (The lowest gain a stream can ask for is -338.)
const QUIETEST: i32 = -340;

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        use std::f64::consts::PI;
        // The sine of the `i`th of `n` steps from 0 to a half turn.
        let sine = |i: usize, n: usize| ((i as f64 + 0.5) * PI / n as f64).sin();
        let whole: [[f64; 18]; 2] = [
            std::array::from_fn(|i| sine(i, 36)),
            std::array::from_fn(|i| sine(18 + i, 36)),
        ];
        // Beside a short block: nothing, a short fade, everything.
        let steep = |i: usize, from: usize| match i {
            0..6 => 0.,
            6..12 => sine(i - 6 + from, 12),
            _ => 1.,
        };
        let steep_in = std::array::from_fn(|i| steep(i, 0));
        let steep_out = std::array::from_fn(|i| steep(17 - i, 0));
        Tables {
            pairs: PAIRS.iter().map(|words| Code::new(words)).collect(),
            quads: Code::new(&QUADS),
            power: (0..=LARGEST)
                .map(|x| (x as f64).powf(4. / 3.) as f32)
                .collect(),
            gain: (QUIETEST..=48)
                .map(|n| (f64::from(n) / 4.).exp2() as f32)
                .collect(),
            even: std::array::from_fn(|n| {
                std::array::from_fn(|m| (((2 * n + 1) * m) as f64 * PI / 18.).cos() as f32)
            }),
            odd: std::array::from_fn(|n| {
                std::array::from_fn(|m| {
                    (((2 * n + 1) * (2 * m + 1)) as f64 * PI / 36.).cos() as f32
                })
            }),
            short: std::array::from_fn(|n| {
                std::array::from_fn(|k| {
                    (((2 * n + 1) * (2 * k + 1)) as f64 * PI / 24.).cos() as f32
                })
            }),
            fade: [whole, [whole[0], steep_out], whole, [steep_in, whole[1]]].map(|[one, two]| {
                let rest = |n: usize| 0.5 / ((2 * n + 1) as f64 * PI / 72.).cos();
                [
                    std::array::from_fn(|i| (one[i] * rest(half(i).0) * half(i).1) as f32),
                    std::array::from_fn(|i| (-two[i] * rest(half(i).2)) as f32),
                ]
            }),
            window: std::array::from_fn(|i| sine(i, 12) as f32),
            alias: [0.6, 0.535, 0.33, 0.185, 0.095, 0.041, 0.0142, 0.0037f64].map(|c| {
                let whole = c.hypot(1.);
                ((1. / whole) as f32, (c / whole) as f32)
            }),
        }
    })
}

// ---------------------------------------------------------------------------
// Side information
// ---------------------------------------------------------------------------

/// One long block, or three short ones that share a granule.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Shape {
    #[default]
    Long,
    /// Short ones, but long ones in the lowest bands.
    Mixed,
    Short,
}
/// What the frame says of one granule of one channel.
#[derive(Clone, Copy, Debug, Default)]
struct Granule {
    /// Bits.
    length: usize,
    /// Which code the lines are in up to where; after that come groups of four in another one.
    codes: [(usize, usize); 3],
    other_quads: bool,
    level: i32,
    /// How many bits its scalefactors have, in a code of its own.
    sizes: u32,
    shape: Shape,
    /// How it fades in and out: 0 long, 1 before short ones, 3 after them; and how many of the
    /// filter bank's lowest bands fade as a long one all the same.
    fade: usize,
    plain: usize,
    /// How much quieter each short block is.
    windows: [i32; 3],
    treble: bool,
    coarse: bool,
}
struct Side {
    /// How many bytes before this frame its lines begin.
    back: usize,
    /// Which quarters of the scalefactors the second granule takes from the first one.
    shared: [u32; CHANNELS],
    granules: [[Granule; CHANNELS]; 2],
}
impl Side {
    fn read(h: &Header, b: &mut Bits) -> Res<Self> {
        let (channels, old) = (usize::from(h.channels), h.low == 0);
        let back = b.get(if old { 9 } else { 8 }) as usize;
        b.get(match (old, channels) {
            (true, 1) => 5,
            (true, _) => 3,
            (_, n) => n as u32,
        });
        let mut side = Self {
            back,
            shared: [0; CHANNELS],
            granules: Default::default(),
        };
        if old {
            side.shared[..channels].fill_with(|| b.get(4));
        }
        for granule in &mut side.granules[..2 - h.low.min(1)] {
            for g in &mut granule[..channels] {
                *g = Granule::read(h, b)?;
            }
        }
        if b.over() {
            return Err("it ends within its head");
        }
        Ok(side)
    }
}
impl Granule {
    fn read(h: &Header, b: &mut Bits) -> Res<Self> {
        let mut g = Self {
            length: b.get(12) as usize,
            ..Self::default()
        };
        let lines = b.get(9) as usize * 2;
        if lines > LINES {
            return Err("more lines than there are");
        }
        g.level = b.get(8) as i32;
        g.sizes = b.get(if h.low == 0 { 4 } else { 9 });
        let widths = &BANDS[h.low * 3 + h.rate].0;
        let first =
            |bands: usize| -> usize { widths.iter().take(bands).map(|w| usize::from(*w)).sum() };
        if b.get(1) != 0 {
            g.fade = b.get(2) as usize;
            let mixed = b.get(1) != 0;
            if mixed {
                g.plain = first(mixed_bands(h)) / SLOTS;
            }
            g.shape = match (g.fade, mixed) {
                (0, _) => return Err("a block of a reserved kind"),
                (2, true) => Shape::Mixed,
                (2, false) => Shape::Short,
                _ => Shape::Long,
            };
            let (one, two) = (b.get(5) as usize, b.get(5) as usize);
            g.windows = [(); 3].map(|()| b.get(3) as i32);
            // The first code reaches over a third of the bands: nine of them are 36 short lines.
            let ends = if g.fade == 2 {
                first(6).max(36)
            } else {
                first(8)
            };
            g.codes = [(ends, one), (LINES, two), (LINES, 0)];
        } else {
            let codes = [(); 3].map(|()| b.get(5) as usize);
            let one = b.get(4) as usize + 1;
            let two = one + b.get(3) as usize + 1;
            g.codes = [
                (first(one), codes[0]),
                (first(two), codes[1]),
                (LINES, codes[2]),
            ];
        }
        for (end, _) in &mut g.codes {
            *end = lines.min(*end);
        }
        g.treble = h.low == 0 && b.get(1) != 0;
        g.coarse = b.get(1) != 0;
        g.other_quads = b.get(1) != 0;
        Ok(g)
    }
}

// ---------------------------------------------------------------------------
// Bands and their levels
// ---------------------------------------------------------------------------

/// Bands of a long block that come before the short ones in a mixed granule.
fn mixed_bands(h: &Header) -> usize {
    if h.low == 0 {
        8
    } else {
        6
    }
}

/// The bands of a granule in the order of the stream.
struct Layout {
    /// The lines of each, and which short block they are of; what comes after the last one, too.
    bands: Vec<(Range<usize>, Option<usize>)>,
    /// Where each line of the stream goes: the three short blocks take turns.
    places: Vec<u16>,
    /// Bands of the filter bank that a long block is in.
    long: usize,
}
impl Layout {
    fn new(h: &Header, shape: Shape) -> Self {
        let (long, short) = &BANDS[h.low * 3 + h.rate];
        let long_bands = match shape {
            Shape::Long => long.len(),
            Shape::Mixed => mixed_bands(h),
            Shape::Short => 0,
        };
        let (mut bands, mut places, mut at) = (Vec::new(), Vec::new(), 0);
        for width in &long[..long_bands] {
            bands.push((at..at + usize::from(*width), None));
            at += usize::from(*width);
        }
        places.extend(0..at as u16);
        let from = at;
        let mut before = 0;
        for width in short {
            let width = usize::from(*width);
            for window in 0..3 {
                // (After the long ones, the short ones go on from where they would have been.)
                if 3 * before < from || at == LINES {
                    continue;
                }
                bands.push((at..at + width, Some(window)));
                places.extend((before..before + width).map(|i| (3 * i + window) as u16));
                at += width;
            }
            before += width;
        }
        Self {
            bands,
            places,
            long: if from == LINES { 32 } else { from / SLOTS },
        }
    }
}

/// How much each band is lowered, in the order of [`Layout::bands`].
struct Scales {
    each: [u8; MOST_BANDS],
    /// Where the right one of two channels has nothing in a band, its number is the direction that
    /// the left one's sound comes from: up to which one it is that.
    directions: [u8; MOST_BANDS],
    /// The bands above get a little more.
    treble: bool,
}
impl Default for Scales {
    fn default() -> Self {
        Self {
            each: [0; MOST_BANDS],
            directions: [7; MOST_BANDS],
            treble: false,
        }
    }
}
impl Scales {
    /// `direction`: they may tell where the sound comes from (only the low rates care here).
    fn read(&mut self, h: &Header, b: &mut Bits, g: &Granule, shared: u32, direction: bool) {
        /// Bits of the lower and of the upper bands.
        #[rustfmt::skip]
        const SIZES: [(u32, u32); 16] = [
            (0, 0), (0, 1), (0, 2), (0, 3), (3, 0), (1, 1), (1, 2), (1, 3),
            (2, 1), (2, 2), (2, 3), (3, 1), (3, 2), (3, 3), (4, 2), (4, 3),
        ];
        /// At the low rates: how many bands have the first size, the second and so on; for a long
        /// block, for a mixed and for short ones.
        const COUNTS: [[[usize; 4]; 3]; 6] = [
            [[6, 5, 5, 5], [6, 9, 9, 9], [9, 9, 9, 9]],
            [[6, 5, 7, 3], [6, 9, 12, 6], [9, 9, 12, 6]],
            [[11, 10, 0, 0], [15, 18, 0, 0], [18, 18, 0, 0]],
            [[7, 7, 7, 0], [6, 15, 12, 0], [12, 12, 12, 0]],
            [[6, 6, 6, 3], [6, 12, 9, 6], [12, 9, 9, 6]],
            [[8, 8, 5, 0], [6, 18, 9, 0], [15, 12, 9, 0]],
        ];
        self.treble = g.treble;
        let (counts, sizes) = if h.low == 0 {
            let (one, two) = SIZES[g.sizes as usize];
            match g.shape {
                Shape::Long => ([6, 5, 5, 5], [one, one, two, two]),
                Shape::Mixed => ([17, 18, 0, 0], [one, two, 0, 0]),
                Shape::Short => ([18, 18, 0, 0], [one, two, 0, 0]),
            }
        } else {
            let n = if direction { g.sizes >> 1 } else { g.sizes };
            let (kind, sizes) = match (direction, n) {
                (false, 0..400) => (0, [(n >> 4) / 5, (n >> 4) % 5, n >> 2 & 3, n & 3]),
                (false, 400..500) => {
                    let n = n - 400;
                    (1, [(n >> 2) / 5, (n >> 2) % 5, n & 3, 0])
                }
                (false, _) => {
                    self.treble = true;
                    (2, [(n - 500) / 3, (n - 500) % 3, 0, 0])
                }
                (true, 0..180) => (3, [n / 36, n % 36 / 6, n % 6, 0]),
                (true, 180..244) => {
                    let n = n - 180;
                    (4, [n >> 4 & 3, n >> 2 & 3, n & 3, 0])
                }
                (true, _) => (5, [(n - 244) / 3, (n - 244) % 3, 0, 0]),
            };
            (COUNTS[kind][g.shape as usize], sizes)
        };
        let mut at = 0;
        for (part, (count, size)) in counts.into_iter().zip(sizes).enumerate() {
            if shared & 8 >> part == 0 {
                self.each[at..at + count].fill_with(|| b.get(size) as u8);
                if h.low > 0 {
                    // The highest one says "none".
                    let last = if size > 0 { (1 << size) - 1 } else { 1 };
                    self.directions[at..at + count].fill(last);
                }
            }
            at += count;
        }
        // The last bands have none.
        self.each[at..].fill(0);
    }
    /// What the lines of band `i` are multiplied with.
    fn gain(&self, t: &Tables, g: &Granule, i: usize, window: Option<usize>) -> f32 {
        const TREBLE: [i32; 22] = [
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
        ];
        let mut lower = i32::from(self.each[i]);
        let mut quarters = g.level - 210;
        match window {
            Some(window) => quarters -= 8 * g.windows[window],
            None if self.treble => lower += TREBLE[i],
            None => {}
        }
        quarters -= lower << if g.coarse { 2 } else { 1 };
        t.gain[(quarters - QUIETEST) as usize]
    }
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/// The lines of a granule, not yet at their level, from where `b` stands up to `end`. Returns how
/// many there are before nothing but zeros.
fn read_lines(t: &Tables, b: &mut Bits, end: usize, g: &Granule, lines: &mut Lines) -> usize {
    let mut n = 0;
    for (to, code) in g.codes {
        if matches!(code, 0 | 4 | 14) {
            n = n.max(to);
            continue;
        }
        let (words, more) = (
            &t.pairs[usize::from(BOOK_OF[code])],
            u32::from(MORE_BITS[code]),
        );
        while n < to {
            // (Both values together never take more than 47 bits.)
            let next = b.peek();
            let (pair, mut used) = words.read(next);
            let mut value = |v: u8| {
                let mut v = usize::from(v);
                if v == 15 && more > 0 {
                    v += (next << used >> (64 - more)) as usize;
                    used += more;
                }
                // (Its sign follows, unless it is 0: without a branch, which nobody could foresee.)
                let sign = (next << used >> 63) as u32;
                used += u32::from(v != 0);
                f32::from_bits(t.power[v].to_bits() | sign << 31)
            };
            let two = [value(pair >> 4), value(pair & 15)];
            b.pos += used as usize;
            if b.pos > end {
                return n;
            }
            lines[n..n + 2].copy_from_slice(&two);
            n += 2;
        }
    }
    while n + 4 <= LINES && b.pos < end {
        let next = b.peek();
        let (set, mut used) = if g.other_quads {
            (15 - (next >> 60) as u8, 4)
        } else {
            t.quads.read(next)
        };
        let mut four = [0.; 4];
        for (i, v) in four.iter_mut().enumerate() {
            if set & 8 >> i != 0 {
                *v = if next << used >> 63 != 0 { -1. } else { 1. };
                used += 1;
            }
        }
        b.pos += used as usize;
        // (What does not fit was no group of four, but there to fill.)
        if b.pos > end {
            break;
        }
        lines[n..n + 4].copy_from_slice(&four);
        n += 4;
    }
    n
}

/// Left and right out of what the frame says they have in common.
fn part(h: &Header, layout: &Layout, scales: &Scales, g: &Granule, lines: &mut [Lines; CHANNELS]) {
    let Some(how) = h.joint else {
        return;
    };
    let [left, right] = lines;
    let middle = |l: &mut f32, r: &mut f32| {
        let (sum, apart) = (*l + *r, *l - *r);
        (*l, *r) = (
            sum * std::f32::consts::FRAC_1_SQRT_2,
            apart * std::f32::consts::FRAC_1_SQRT_2,
        );
    };
    if how & 1 == 0 {
        if how & 2 != 0 {
            left.iter_mut().zip(right).for_each(|(l, r)| middle(l, r));
        }
        return;
    }
    // Above the last line the right one has, it is the left one, louder or quieter.
    let places = |i: usize| {
        layout.places[layout.bands[i].0.clone()]
            .iter()
            .map(|p| usize::from(*p))
    };
    let count = layout.bands.len();
    let mut over = [true; 3];
    let mut alone = [false; MOST_BANDS];
    for i in (0..count).rev() {
        let empty = places(i).all(|p| right[p] == 0.);
        alone[i] = match layout.bands[i].1 {
            Some(window) => {
                over[window] &= empty;
                over[window]
            }
            None => {
                over = [over == [true; 3] && empty; 3];
                over[0]
            }
        };
    }
    let sides = |i: usize| {
        if !alone[i] {
            return None;
        }
        // The last band goes where the one before it does, or to the middle.
        let windows = if layout.bands[i].1.is_some() { 3 } else { 1 };
        let from = if i + windows >= count { i - windows } else { i };
        let direction = match (alone[from], h.low) {
            (true, _) => scales.each[from],
            (_, 0) => 3,
            _ => 0,
        };
        if direction >= scales.directions[from] {
            return None;
        }
        Some(if h.low == 0 {
            let turn = f64::from(direction) * std::f64::consts::PI / 12.;
            let (l, r) = turn.sin_cos();
            (l / (l + r), r / (l + r))
        } else {
            // Two or four of these steps are a half.
            let steps = f64::from(direction.div_ceil(2)) / if g.sizes & 1 != 0 { 2. } else { 4. };
            let less = (-steps).exp2();
            if direction % 2 == 0 {
                (1., less)
            } else {
                (less, 1.)
            }
        })
    };
    for i in 0..count {
        let sides = sides(i);
        for p in places(i) {
            if let Some((l, r)) = sides {
                right[p] = left[p] * r as f32;
                left[p] *= l as f32;
            } else if how & 2 != 0 {
                middle(&mut left[p], &mut right[p]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

/// What a block leaves for the next one to fade over: each of the 18 slots of each band.
type Tail = [Slot; SLOTS];

/// The lines of a granule become the slots of the filter bank.
fn blocks(
    t: &Tables,
    g: &Granule,
    long: usize,
    lines: &mut Lines,
    tail: &mut Tail,
    out: &mut [Slot],
) {
    let last = lines.iter().rposition(|v| *v != 0.).map_or(0, |i| i + 1);
    // Each border's lines are in both bands beside it, so that one band more has something.
    for band in 1..long.min(last.div_ceil(SLOTS) + 1) {
        let (below, above) = lines[(band - 1) * SLOTS..][..2 * SLOTS].split_at_mut(SLOTS);
        for (i, (own, other)) in t.alias.iter().enumerate() {
            let (b, a) = (below[SLOTS - 1 - i], above[i]);
            below[SLOTS - 1 - i] = b * own + a * other;
            above[i] = a * own - b * other;
        }
    }
    let used = (last.div_ceil(SLOTS) + 1).min(32);
    let long = long.min(used);
    // The sums of two lines each make waves of half as many cosines, once a factor of their own is
    // taken away again: `cos(a) + cos(b) = 2 cos((a - b) / 2) cos((a + b) / 2)`.
    let mut pairs = [[0f32; 32]; SLOTS];
    for (band, lines) in lines.chunks_exact(SLOTS).enumerate().take(long) {
        pairs[0][band] = lines[0];
        for k in 1..SLOTS {
            pairs[k][band] = lines[k - 1] + lines[k];
        }
    }
    let mut waves = [[0f32; 32]; SLOTS];
    // (Eight bands at a time: so many the processor holds at once.)
    for from in (0..long).step_by(8) {
        for n in 0..SLOTS / 2 {
            let (mut even, mut odd) = ([0f32; 8], [0f32; 8]);
            for m in 0..SLOTS / 2 {
                for i in 0..8 {
                    even[i] = add_product(even[i], t.even[n][m], pairs[2 * m][from + i]);
                    odd[i] = add_product(odd[i], t.odd[n][m], pairs[2 * m + 1][from + i]);
                }
            }
            for i in 0..8 {
                waves[n][from + i] = even[i] + odd[i];
                waves[SLOTS - 1 - n][from + i] = even[i] - odd[i];
            }
        }
    }
    let plain = g.plain.min(long);
    for (bands, [fade_in, fade_out]) in [(0..plain, &t.fade[0]), (plain..long, &t.fade[g.fade])] {
        for i in 0..SLOTS {
            let (first, _, second) = half(i);
            for band in bands.clone() {
                out[i][band] = tail[i][band] + fade_in[i] * waves[first][band];
                tail[i][band] = fade_out[i] * waves[second][band];
            }
        }
    }
    for band in long..used {
        // Three short blocks, a third of a granule apart, the first one after a third of it.
        let mut sound = [0f32; 36];
        for window in 0..3 {
            let waves = t.short.map(|cosines| {
                let lines = lines[band * SLOTS + window..].iter().step_by(3);
                cosines
                    .iter()
                    .zip(lines)
                    .map(|(c, line)| c * line)
                    .sum::<f32>()
            });
            for (i, w) in t.window.iter().enumerate() {
                let wave = match i {
                    0..3 => waves[3 + i],
                    3..9 => -waves[8 - i],
                    _ => -waves[i - 9],
                };
                sound[6 + 6 * window + i] += w * wave;
            }
        }
        for i in 0..SLOTS {
            out[i][band] = tail[i][band] + sound[i];
            tail[i][band] = sound[SLOTS + i];
        }
    }
    for i in 0..SLOTS {
        out[i][used..].copy_from_slice(&tail[i][used..]);
        tail[i][used..].fill(0.);
    }
    // Every other band runs backwards.
    for slot in out.iter_mut().skip(1).step_by(2) {
        slot.iter_mut().skip(1).step_by(2).for_each(|v| *v = -*v);
    }
}

/// What the frames before leave for the next one.
pub(super) struct Memory {
    /// The bytes it may reach back to.
    kept: Vec<u8>,
    tails: [Tail; CHANNELS],
    /// By shape, for the rate that came last.
    layouts: Option<((usize, usize), [Layout; 3])>,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            kept: Vec::new(),
            tails: [[[0.; 32]; SLOTS]; CHANNELS],
            layouts: None,
        }
    }
}
impl Memory {
    /// The frame whose head `b` has just read, into 18 slots for each granule. Returns whether any
    /// of it was there: all of it may lie in frames that were not seen.
    pub(super) fn frame(
        &mut self,
        h: &Header,
        b: &mut Bits,
        slots: &mut [Vec<Slot>; CHANNELS],
    ) -> Res<bool> {
        let t = tables();
        let channels = usize::from(h.channels);
        let rate = (h.low, h.rate);
        if self.layouts.as_ref().is_some_and(|(of, _)| *of != rate) {
            self.layouts = None;
        }
        let shapes = [Shape::Long, Shape::Mixed, Shape::Short];
        let each = || (rate, shapes.map(|shape| Layout::new(h, shape)));
        let (_, layouts) = self.layouts.get_or_insert_with(each);
        let side = Side::read(h, b);
        let fresh = b.data.get(b.pos / 8..).unwrap_or_default();
        let back = side.as_ref().map_or(0, |side| side.back);
        let missing = back.saturating_sub(self.kept.len());
        self.kept.drain(..self.kept.len() + missing - back);
        self.kept.extend_from_slice(fresh);
        let bits = self.kept.len() * 8;

        let mut trouble = side.as_ref().err().copied();
        let mut heard = false;
        let none = [[Granule::default(); CHANNELS]; 2];
        let granules = side.as_ref().map_or(&none, |side| &side.granules);
        let shared = side.as_ref().map_or([0; CHANNELS], |side| side.shared);
        // (Before the first byte there is: bits that are missing.)
        let mut at = -(missing as isize * 8);
        let mut scales: [Option<Scales>; CHANNELS] = [None, None];
        for (i, granule) in granules.iter().enumerate().take(h.samples / LINES) {
            let mut lines = [[0.; LINES]; CHANNELS];
            for c in 0..channels {
                let (g, from) = (&granule[c], at);
                at += g.length as isize;
                let shared = if i > 0 && g.shape == Shape::Long {
                    shared[c]
                } else {
                    0
                };
                let before = scales[c].take();
                if trouble.is_some() || from < 0 || shared != 0 && before.is_none() {
                    continue;
                }
                if at > bits as isize {
                    trouble = Some("it ends too early");
                    continue;
                }
                let mut b = Bits {
                    data: &self.kept,
                    pos: from as usize,
                };
                let direction = c == 1 && h.low > 0 && h.joint.is_some_and(|how| how & 1 != 0);
                let mut own = before.unwrap_or_default();
                own.read(h, &mut b, g, shared, direction);
                let mut raw = [0.; LINES];
                let end = read_lines(t, &mut b, at as usize, g, &mut raw);
                let layout = &layouts[g.shape as usize];
                for (n, (band, window)) in layout.bands.iter().enumerate() {
                    if band.start >= end {
                        break;
                    }
                    let gain = own.gain(t, g, n, *window);
                    let places = &layout.places[band.clone()];
                    for (v, place) in raw[band.clone()].iter().zip(places) {
                        lines[c][usize::from(*place)] = v * gain;
                    }
                }
                scales[c] = Some(own);
                heard = true;
            }
            let right = &granule[channels - 1];
            if let (2, Some(scales)) = (channels, &scales[1]) {
                part(h, &layouts[right.shape as usize], scales, right, &mut lines);
            }
            for c in 0..channels {
                let long = layouts[granule[c].shape as usize].long;
                let out = &mut slots[c][i * SLOTS..][..SLOTS];
                blocks(t, &granule[c], long, &mut lines[c], &mut self.tails[c], out);
            }
        }
        self.kept.drain(..self.kept.len().saturating_sub(REACH));
        trouble.map_or(Ok(heard), Err)
    }
}
