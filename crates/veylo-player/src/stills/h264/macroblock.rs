//! The macroblocks of an I slice (7.3.5): what the bits say, and the samples made of it at once,
//! from neighbours no filter has touched.

use super::bits::{levels, Bits};
use super::tables::*;
use crate::bitstream::h264::{Pps, SliceHeader, Sps, ZIGZAG_4X4, ZIGZAG_8X8};
use crate::stills::cabac::{first_state, Cabac};

/// The bits make no sense: the slice is damaged.
#[derive(Debug)]
pub(super) struct Damaged;
pub(super) type Done<T = ()> = Result<T, Damaged>;

/// What the coefficients are multiplied by: weight and step, by quantiser and place.
pub(super) struct Factors {
    of4: [[[i32; 16]; 6]; 3],
    of8: [[i32; 64]; 6],
}
impl Factors {
    pub fn new(pps: &Pps) -> Self {
        let mut f = Self {
            of4: [[[0; 16]; 6]; 3],
            of8: [[0; 64]; 6],
        };
        for (c, of4) in f.of4.iter_mut().enumerate() {
            let weights = pps.scaling_lists.raster_4x4(c);
            for (m, of4) in of4.iter_mut().enumerate() {
                for (i, v) in of4.iter_mut().enumerate() {
                    let class = match (i / 4 % 2, i % 2) {
                        (0, 0) => 0,
                        (1, 1) => 1,
                        _ => 2,
                    };
                    *v = i32::from(weights[i]) * i32::from(NORM_ADJUST_4X4[m][class]);
                }
            }
        }
        let weights = pps.scaling_lists.raster_8x8(0);
        for (m, of8) in f.of8.iter_mut().enumerate() {
            for (i, v) in of8.iter_mut().enumerate() {
                let (y, x) = (i / 8, i % 8);
                let class = match (y % 4, x % 4) {
                    (0, 0) => 0,
                    (1 | 3, 1 | 3) => 1,
                    (2, 2) => 2,
                    (0, 1 | 3) | (1 | 3, 0) => 3,
                    (0, 2) | (2, 0) => 4,
                    _ => 5,
                };
                *v = i32::from(weights[i]) * i32::from(NORM_ADJUST_8X8[m][class]);
            }
        }
        f
    }
}

/// How a macroblock is predicted.
#[derive(Clone, Copy, Default, PartialEq)]
enum Kind {
    #[default]
    Parts4,
    Parts8,
    Whole,
    Raw,
}
/// What the macroblocks after this one ask about it.
#[derive(Clone, Copy, Default)]
struct Told {
    /// Its slice, 0 while it is not made.
    slice: u16,
    kind: Kind,
    /// Which quarters have luma coefficients, and how much of the chroma (0 to 2).
    luma: u8,
    chroma: u8,
    chroma_mode: u8,
    /// Whether the averages of luma and of each chroma plane were there.
    averages: u8,
}

pub(super) struct Picture {
    /// In macroblocks.
    pub columns: usize,
    pub rows: usize,
    pub planes: [Vec<u16>; 3],
    pub stride: [usize; 3],
    pub depth: [u32; 2],
    told: Vec<Told>,
    /// By 4 x 4 block: how many coefficients (or whether any), and how it was predicted.
    counts: [Vec<u8>; 3],
    modes: Vec<u8>,
    pub slices: u16,
    pub made: usize,
}
impl Picture {
    pub fn new(sps: &Sps) -> Self {
        let columns = sps.pic_width_in_mbs() as usize;
        let rows = sps.frame_height_in_mbs() as usize;
        let n = columns * rows;
        Self {
            columns,
            rows,
            planes: [vec![0; n * 256], vec![0; n * 64], vec![0; n * 64]],
            stride: [columns * 16, columns * 8, columns * 8],
            depth: [
                8 + sps.bit_depth_luma_minus8,
                8 + sps.bit_depth_chroma_minus8,
            ],
            told: vec![Told::default(); n],
            counts: [vec![0; n * 16], vec![0; n * 4], vec![0; n * 4]],
            modes: vec![2; n * 16],
            slices: 0,
            made: 0,
        }
    }
}

/// The two ways the bits are written.
enum Coded<'a> {
    Arithmetic(Cabac<'a>, Box<[u8; 460]>),
    Lengths(Bits<'a>),
}

/// The kinds of residual blocks, numbered as in the standard.
const LUMA_AVERAGES: usize = 0;
const LUMA_REST: usize = 1;
const LUMA_4X4: usize = 2;
const CHROMA_AVERAGES: usize = 3;
const CHROMA_REST: usize = 4;
const LUMA_8X8: usize = 5;

/// The places (x, y) of the 4 x 4 blocks in the order they are coded.
const PLACES: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (0, 3),
    (1, 3),
    (2, 2),
    (3, 2),
    (2, 3),
    (3, 3),
];

pub(super) struct Slice<'a> {
    pps: &'a Pps,
    factors: &'a Factors,
    pic: &'a mut Picture,
    coded: Coded<'a>,
    id: u16,
    /// The macroblock under way, and which neighbours it may look at: left, above, and above on
    /// either side.
    mb: usize,
    x: usize,
    y: usize,
    left: bool,
    up: bool,
    up_left: bool,
    up_right: bool,
    qp: i32,
    /// The last macroblock changed the quantiser.
    changed: bool,
    now: Told,
}

impl<'a> Slice<'a> {
    pub fn new(
        pps: &'a Pps,
        factors: &'a Factors,
        pic: &'a mut Picture,
        header: &SliceHeader,
        data: &'a [u8],
    ) -> Done<Self> {
        let qp = 26 + pps.pic_init_qp_minus26 + header.slice_qp_delta;
        let more = 6 * (pic.depth[0] as i32 - 8);
        if !(-more..=51).contains(&qp) {
            return Err(Damaged);
        }
        let coded = if pps.entropy_coding_mode_flag {
            let mut states = Box::new([0u8; 460]);
            for (s, [m, n]) in states.iter_mut().zip(FIRST) {
                *s = first_state(i32::from(m), i32::from(n), qp);
            }
            Coded::Arithmetic(Cabac::new(data, header.header_bit_size.div_ceil(8)), states)
        } else {
            Coded::Lengths(Bits::new(data, header.header_bit_size))
        };
        pic.slices = pic.slices.checked_add(1).ok_or(Damaged)?;
        Ok(Self {
            pps,
            factors,
            id: pic.slices,
            pic,
            coded,
            mb: header.first_mb_in_slice as usize,
            x: 0,
            y: 0,
            left: false,
            up: false,
            up_left: false,
            up_right: false,
            qp,
            changed: false,
            now: Told::default(),
        })
    }

    pub fn run(&mut self) -> Done {
        loop {
            if self.mb >= self.pic.told.len() {
                return Err(Damaged);
            }
            let columns = self.pic.columns;
            (self.x, self.y) = (self.mb % columns, self.mb / columns);
            let ours = |mb: usize| self.pic.told[mb].slice == self.id;
            self.left = self.x > 0 && ours(self.mb - 1);
            self.up = self.y > 0 && ours(self.mb - columns);
            self.up_left = self.x > 0 && self.y > 0 && ours(self.mb - columns - 1);
            self.up_right = self.y > 0 && self.x + 1 < columns && ours(self.mb - columns + 1);
            self.macroblock()?;
            self.now.slice = self.id;
            self.pic.told[self.mb] = self.now;
            self.pic.made += 1;
            self.mb += 1;
            let end = match &mut self.coded {
                Coded::Arithmetic(c, _) => {
                    if c.overrun() {
                        return Err(Damaged);
                    }
                    c.terminate()
                }
                Coded::Lengths(b) => !b.more(),
            };
            if end {
                return Ok(());
            }
        }
    }

    fn told(&self, there: bool, back: usize) -> Option<Told> {
        there.then(|| self.pic.told[self.mb - back])
    }
    fn beside(&self) -> [Option<Told>; 2] {
        [
            self.told(self.left, 1),
            self.told(self.up, self.pic.columns),
        ]
    }

    #[inline(always)]
    fn bin(&mut self, ctx: usize) -> bool {
        match &mut self.coded {
            Coded::Arithmetic(c, states) => c.bin(&mut states[ctx]),
            Coded::Lengths(_) => false,
        }
    }
    fn arithmetic(&self) -> bool {
        matches!(self.coded, Coded::Arithmetic(..))
    }

    fn macroblock(&mut self) -> Done {
        self.now = Told::default();
        let kind = self.read_kind()?;
        if kind == 25 {
            return self.raw();
        }
        let whole = (kind > 0).then(|| (kind - 1) & 3);
        if whole.is_some() {
            self.now.kind = Kind::Whole;
            self.now.luma = if kind >= 13 { 15 } else { 0 };
            self.now.chroma = ((kind - 1) >> 2) as u8 % 3;
            self.fill_modes(0, 0, 4, 2);
        } else if self.pps.transform_8x8_mode_flag {
            let eight = if self.arithmetic() {
                let near = self.beside().into_iter().flatten();
                let ctx = near.filter(|t| t.kind == Kind::Parts8).count();
                self.bin(399 + ctx)
            } else {
                self.flag()
            };
            if eight {
                self.now.kind = Kind::Parts8;
            }
        }
        let mut modes = [0u8; 16];
        match self.now.kind {
            Kind::Parts4 => {
                for (i, (bx, by)) in PLACES.into_iter().enumerate() {
                    modes[i] = self.read_mode(bx, by, 1)?;
                }
            }
            Kind::Parts8 => {
                for (i, mode) in modes.iter_mut().take(4).enumerate() {
                    *mode = self.read_mode(i % 2 * 2, i / 2 * 2, 2)?;
                }
            }
            _ => {}
        }
        self.now.chroma_mode = self.read_chroma_mode()?;
        if whole.is_none() {
            self.read_pattern()?;
        }
        if whole.is_some() || self.now.luma != 0 || self.now.chroma != 0 {
            self.read_quantiser()?;
        } else {
            self.changed = false;
        }
        self.luma(whole, &modes)?;
        self.chroma()
    }

    fn flag(&mut self) -> bool {
        match &mut self.coded {
            Coded::Lengths(b) => b.flag(),
            Coded::Arithmetic(..) => false,
        }
    }

    /// 0: in parts; 1 to 24: whole, with its mode and what has coefficients; 25: raw samples.
    fn read_kind(&mut self) -> Done<u32> {
        if let Coded::Lengths(b) = &mut self.coded {
            let v = b.ue()?;
            return if v <= 25 { Ok(v) } else { Err(Damaged) };
        }
        let near = self.beside().into_iter().flatten();
        let ctx = near
            .filter(|t| matches!(t.kind, Kind::Whole | Kind::Raw))
            .count();
        if !self.bin(3 + ctx) {
            return Ok(0);
        }
        if let Coded::Arithmetic(c, _) = &mut self.coded {
            if c.terminate() {
                return Ok(25);
            }
        }
        let mut kind = 1 + 12 * u32::from(self.bin(6));
        if self.bin(7) {
            kind += 4 + 4 * u32::from(self.bin(8));
        }
        kind += 2 * u32::from(self.bin(9));
        Ok(kind + u32::from(self.bin(10)))
    }

    fn fill_modes(&mut self, bx: usize, by: usize, n: usize, mode: u8) {
        let across = self.pic.columns * 4;
        for y in by..by + n {
            let at = (self.y * 4 + y) * across + self.x * 4 + bx;
            self.pic.modes[at..at + n].fill(mode);
        }
    }
    /// The mode of a part of `n` x `n` blocks (8.3.1.1).
    fn read_mode(&mut self, bx: usize, by: usize, n: usize) -> Done<u8> {
        let across = self.pic.columns * 4;
        let at = (self.y * 4 + by) * across + self.x * 4 + bx;
        let there = (bx > 0 || self.left) && (by > 0 || self.up);
        let likely = if there {
            self.pic.modes[at - 1].min(self.pic.modes[at - across])
        } else {
            2
        };
        let (same, rest) = match &mut self.coded {
            Coded::Lengths(b) => match b.flag() {
                true => (true, 0),
                false => (false, b.read(3) as u8),
            },
            Coded::Arithmetic(c, states) => match c.bin(&mut states[68]) {
                true => (true, 0),
                false => {
                    let mut bit = || u8::from(c.bin(&mut states[69]));
                    (false, bit() | bit() << 1 | bit() << 2)
                }
            },
        };
        let mode = if same {
            likely
        } else {
            rest + u8::from(rest >= likely)
        };
        self.fill_modes(bx, by, n, mode);
        Ok(mode)
    }

    fn read_chroma_mode(&mut self) -> Done<u8> {
        if let Coded::Lengths(b) = &mut self.coded {
            let v = b.ue()?;
            return if v <= 3 { Ok(v as u8) } else { Err(Damaged) };
        }
        let near = self.beside().into_iter().flatten();
        let ctx = near.filter(|t| t.chroma_mode != 0).count();
        let mut v = 0;
        if self.bin(64 + ctx) {
            v = 1;
            while v < 3 && self.bin(67) {
                v += 1;
            }
        }
        Ok(v)
    }

    /// Which parts have coefficients (7.3.5, 9.3.3.1.1.4).
    fn read_pattern(&mut self) -> Done {
        if let Coded::Lengths(b) = &mut self.coded {
            let v = CBP_INTRA_CHROMA.get(b.ue()? as usize).ok_or(Damaged)?;
            (self.now.luma, self.now.chroma) = (v & 15, v >> 4);
            return Ok(());
        }
        let near = self.beside();
        // A raw one has everything; what is not there counts as if it had.
        let bare = |t: Option<Told>, part: u8| {
            t.is_some_and(|t| t.kind != Kind::Raw && t.luma >> part & 1 == 0)
        };
        for i in 0..4u8 {
            let own = self.now.luma;
            let a = if i & 1 == 1 {
                own >> (i - 1) & 1 == 0
            } else {
                bare(near[0], i + 1)
            };
            let b = if i & 2 == 2 {
                own >> (i - 2) & 1 == 0
            } else {
                bare(near[1], i + 2)
            };
            if self.bin(73 + usize::from(a) + 2 * usize::from(b)) {
                self.now.luma |= 1 << i;
            }
        }
        let has = |t: Option<Told>, least: u8| {
            usize::from(t.is_some_and(|t| t.kind == Kind::Raw || t.chroma >= least))
        };
        if self.bin(77 + has(near[0], 1) + 2 * has(near[1], 1)) {
            let more = self.bin(81 + has(near[0], 2) + 2 * has(near[1], 2));
            self.now.chroma = 1 + u8::from(more);
        }
        Ok(())
    }

    fn read_quantiser(&mut self) -> Done {
        let delta = match &mut self.coded {
            Coded::Lengths(b) => b.se()?,
            Coded::Arithmetic(c, states) => {
                let mut v = 0;
                let mut ctx = 60 + usize::from(self.changed);
                while c.bin(&mut states[ctx]) {
                    ctx = if v == 0 { 62 } else { 63 };
                    v += 1;
                    if v > 200 {
                        return Err(Damaged);
                    }
                }
                if v & 1 == 1 {
                    (v + 1) >> 1
                } else {
                    -(v >> 1)
                }
            }
        };
        self.changed = delta != 0;
        let more = 6 * (self.pic.depth[0] as i32 - 8);
        if delta.abs() > 26 + more {
            return Err(Damaged);
        }
        self.qp = (self.qp + delta + 52 + 2 * more).rem_euclid(52 + more) - more;
        Ok(())
    }

    /// Samples that stand in the stream as they are.
    fn raw(&mut self) -> Done {
        self.now = Told {
            kind: Kind::Raw,
            luma: 15,
            chroma: 2,
            averages: 7,
            ..Told::default()
        };
        self.fill_modes(0, 0, 4, 2);
        self.changed = false;
        let (data, start) = match &mut self.coded {
            Coded::Arithmetic(c, _) => (c.data(), c.byte_pos()),
            Coded::Lengths(b) => {
                let at = b.byte();
                (b.data(), at)
            }
        };
        let mut bit = start * 8;
        for c in 0..3 {
            let (n, bits) = match c {
                0 => (16, self.pic.depth[0]),
                _ => (8, self.pic.depth[1]),
            };
            let stride = self.pic.stride[c];
            let at = self.y * n * stride + self.x * n;
            for r in 0..n {
                for v in &mut self.pic.planes[c][at + r * stride..][..n] {
                    let mut read = 0u16;
                    for _ in 0..bits {
                        let byte = data.get(bit >> 3).ok_or(Damaged)?;
                        read = read << 1 | u16::from(byte >> (7 - (bit & 7)) & 1);
                        bit += 1;
                    }
                    *v = read;
                }
            }
            self.note_all(c, 16);
        }
        let end = bit.div_ceil(8);
        match &mut self.coded {
            Coded::Arithmetic(c, _) => *c = Cabac::new(data, end),
            Coded::Lengths(b) => b.go_to_byte(end),
        }
        Ok(())
    }

    /// Where the counts of a macroblock's blocks begin in plane `c`, and how many to a row.
    fn counts_at(&self, c: usize) -> (usize, usize) {
        let n = if c == 0 { 4 } else { 2 };
        let across = self.pic.columns * n;
        (self.y * n * across + self.x * n, across)
    }
    fn note_all(&mut self, c: usize, count: u8) {
        let n = if c == 0 { 4 } else { 2 };
        let (at, across) = self.counts_at(c);
        for r in 0..n {
            self.pic.counts[c][at + r * across..][..n].fill(count);
        }
    }
    /// The counts to the left of a block and above it, where those are to be seen.
    fn counts_near(&self, c: usize, bx: usize, by: usize) -> [Option<u8>; 2] {
        let (at, across) = self.counts_at(c);
        let at = at + by * across + bx;
        let counts = &self.pic.counts[c];
        [
            (bx > 0 || self.left).then(|| counts[at - 1]),
            (by > 0 || self.up).then(|| counts[at - across]),
        ]
    }

    /// Reads one block of coefficients into `out`, in scanning order. `flag`: the context of its
    /// first bin, from what its neighbours have. Returns how many are not 0.
    fn block(
        &mut self,
        kind: usize,
        near: [Option<u8>; 2],
        most: usize,
        out: &mut [i32; 64],
    ) -> Done<u8> {
        match &mut self.coded {
            Coded::Lengths(bits) => {
                let near = (kind != CHROMA_AVERAGES).then_some(match near {
                    [Some(a), Some(b)] => (a + b + 1) >> 1,
                    [a, b] => a.or(b).unwrap_or(0),
                });
                let mut read = [0i32; 16];
                let count = levels(bits, near, most, &mut read)?;
                out[..16].copy_from_slice(&read);
                Ok(count)
            }
            Coded::Arithmetic(c, states) => {
                const OFFSET: [usize; 6] = [0, 15, 29, 44, 47, 0];
                const LEVEL: [usize; 6] = [227, 237, 247, 257, 266, 426];
                out[..most].fill(0);
                if kind != LUMA_8X8 {
                    // What cannot be seen counts as having some.
                    let [a, b] = near.map(|n| usize::from(n.is_none_or(|n| n > 0)));
                    if !c.bin(&mut states[85 + kind * 4 + a + 2 * b]) {
                        return Ok(0);
                    }
                }
                let mut at = [0u8; 64];
                let mut count = 0;
                let mut i = 0;
                while i + 1 < most {
                    let (some, last) = match kind {
                        LUMA_8X8 => (
                            402 + usize::from(SIG_COEFF_8X8_FRAME[i]),
                            417 + usize::from(LAST_COEFF_8X8[i]),
                        ),
                        CHROMA_AVERAGES => (105 + 44 + i.min(2), 166 + 44 + i.min(2)),
                        _ => (105 + OFFSET[kind] + i, 166 + OFFSET[kind] + i),
                    };
                    if c.bin(&mut states[some]) {
                        at[count] = i as u8;
                        count += 1;
                        if c.bin(&mut states[last]) {
                            break;
                        }
                    }
                    i += 1;
                }
                if i + 1 == most {
                    at[count] = i as u8;
                    count += 1;
                }
                let base = LEVEL[kind];
                let (mut ones, mut above) = (0usize, 0usize);
                for at in at[..count].iter().rev() {
                    let ctx = if above > 0 { 0 } else { (1 + ones).min(4) };
                    let mut v = 1i32;
                    if c.bin(&mut states[base + ctx]) {
                        let most = 4 - usize::from(kind == CHROMA_AVERAGES);
                        let ctx = base + 5 + above.min(most);
                        v = 2;
                        while v < 15 && c.bin(&mut states[ctx]) {
                            v += 1;
                        }
                        if v == 15 {
                            let mut k = 0;
                            while c.bypass() {
                                v += 1 << k;
                                k += 1;
                                if k > 20 {
                                    return Err(Damaged);
                                }
                            }
                            v += c.bypass_bits(k) as i32;
                        }
                        above += 1;
                    } else {
                        ones += 1;
                    }
                    out[usize::from(*at)] = if c.bypass() { -v } else { v };
                }
                Ok(count as u8)
            }
        }
    }

    fn luma(&mut self, whole: Option<u32>, modes: &[u8; 16]) -> Done {
        let qp = self.qp + 6 * (self.pic.depth[0] as i32 - 8);
        let (scale, up) = ((qp % 6) as usize, qp / 6);
        let factors = self.factors;
        let stride = self.pic.stride[0];
        let corner = self.y * 16 * stride + self.x * 16;
        let mut read = [0i32; 64];
        let mut averages = [0i32; 16];
        if let Some(mode) = whole {
            self.predict_whole(0, mode);
            let near = if self.arithmetic() {
                self.beside().map(|t| t.map(|t| t.averages & 1))
            } else {
                self.counts_near(0, 0, 0)
            };
            let count = self.block(LUMA_AVERAGES, near, 16, &mut read)?;
            if count > 0 {
                self.now.averages |= 1;
                for (v, at) in read.iter().zip(ZIGZAG_4X4) {
                    averages[at] = *v;
                }
                hadamard(&mut averages);
                let by = factors.of4[0][scale][0];
                for v in &mut averages {
                    *v = if up >= 6 {
                        (*v * by) << (up - 6)
                    } else {
                        (*v * by + (1 << (5 - up))) >> (6 - up)
                    };
                }
            }
        }
        let (counts, across) = self.counts_at(0);
        if self.now.kind == Kind::Parts8 {
            for (i, mode) in modes.iter().take(4).enumerate() {
                let (bx, by) = (i % 2 * 2, i / 2 * 2);
                self.predict_part(bx, by, 8, *mode);
                let mut c = [0i32; 64];
                let mut some = 0;
                if self.now.luma >> i & 1 == 1 {
                    if self.arithmetic() {
                        some = self.block(LUMA_8X8, [None; 2], 64, &mut read)?.min(16);
                        for (v, at) in read.iter().zip(ZIGZAG_8X8) {
                            c[at] = *v;
                        }
                        for y in 0..2 {
                            // The block is coded: its neighbours count it as having some.
                            let at = counts + (by + y) * across + bx;
                            self.pic.counts[0][at..at + 2].fill(1);
                        }
                    } else {
                        // Four blocks, each every fourth coefficient of it.
                        for part in 0..4 {
                            let (px, py) = (bx + part % 2, by + part / 2);
                            let near = self.counts_near(0, px, py);
                            let count = self.block(LUMA_4X4, near, 16, &mut read)?;
                            self.pic.counts[0][counts + py * across + px] = count;
                            some |= count;
                            for (k, v) in read[..16].iter().enumerate() {
                                c[ZIGZAG_8X8[k * 4 + part]] = *v;
                            }
                        }
                    }
                } else {
                    for y in 0..2 {
                        let at = counts + (by + y) * across + bx;
                        self.pic.counts[0][at..at + 2].fill(0);
                    }
                }
                if some > 0 {
                    for (v, by) in c.iter_mut().zip(&factors.of8[scale]) {
                        *v = if up >= 6 {
                            (*v * by) << (up - 6)
                        } else {
                            (*v * by + (1 << (5 - up))) >> (6 - up)
                        };
                    }
                    let at = corner + by * 4 * stride + bx * 4;
                    add_8x8(&mut self.pic.planes[0][at..], stride, &c, self.pic.depth[0]);
                }
            }
            return Ok(());
        }
        for (i, (bx, by)) in PLACES.into_iter().enumerate() {
            if whole.is_none() {
                self.predict_part(bx, by, 4, modes[i]);
            }
            let mut count = 0;
            let mut c = [0i32; 16];
            if self.now.luma >> (i / 4) & 1 == 1 {
                let near = self.counts_near(0, bx, by);
                let from = usize::from(whole.is_some());
                let kind = if whole.is_some() { LUMA_REST } else { LUMA_4X4 };
                count = self.block(kind, near, 16 - from, &mut read)?;
                if count > 0 {
                    spread(&read, from, &factors.of4[0][scale], up, &mut c);
                }
            }
            self.pic.counts[0][counts + by * across + bx] = count;
            c[0] += averages[by * 4 + bx];
            if count > 0 || c[0] != 0 {
                let at = corner + by * 4 * stride + bx * 4;
                add_4x4(&mut self.pic.planes[0][at..], stride, &c, self.pic.depth[0]);
            }
        }
        Ok(())
    }

    fn chroma(&mut self) -> Done {
        // The modes are numbered otherwise than luma's.
        let mode = [2, 1, 0, 3][usize::from(self.now.chroma_mode)];
        self.predict_whole(1, mode);
        self.predict_whole(2, mode);
        let mut averages = [[0i32; 4]; 2];
        let mut read = [0i32; 64];
        let more = 6 * (self.pic.depth[1] as i32 - 8);
        let quantiser = |offset: i32, qp: i32| {
            let i = (qp + offset).clamp(-more, 51);
            more + if i < 0 {
                i
            } else {
                i32::from(CHROMA_QP[i as usize])
            }
        };
        let qp = [
            quantiser(self.pps.chroma_qp_index_offset, self.qp),
            quantiser(self.pps.second_chroma_qp_index_offset, self.qp),
        ];
        if self.now.chroma > 0 {
            for c in 0..2 {
                let near = self.beside().map(|t| t.map(|t| t.averages >> (c + 1) & 1));
                if self.block(CHROMA_AVERAGES, near, 4, &mut read)? > 0 {
                    self.now.averages |= 2 << c;
                    let [p, q, r, s] = [read[0], read[1], read[2], read[3]];
                    let by = self.factors.of4[c + 1][(qp[c] % 6) as usize][0];
                    averages[c] = [p + q + r + s, p - q + r - s, p + q - r - s, p - q - r + s]
                        .map(|v| ((v * by) << (qp[c] / 6)) >> 5);
                }
            }
        }
        for c in 0..2 {
            let (counts, across) = self.counts_at(c + 1);
            let stride = self.pic.stride[c + 1];
            let corner = self.y * 8 * stride + self.x * 8;
            for (i, average) in averages[c].into_iter().enumerate() {
                let (bx, by) = (i % 2, i / 2);
                let mut count = 0;
                let mut block = [0i32; 16];
                if self.now.chroma == 2 {
                    let near = self.counts_near(c + 1, bx, by);
                    count = self.block(CHROMA_REST, near, 15, &mut read)?;
                    if count > 0 {
                        let factors = &self.factors.of4[c + 1][(qp[c] % 6) as usize];
                        spread(&read, 1, factors, qp[c] / 6, &mut block);
                    }
                }
                self.pic.counts[c + 1][counts + by * across + bx] = count;
                block[0] = average;
                if count > 0 || block[0] != 0 {
                    let at = corner + by * 4 * stride + bx * 4;
                    let plane = &mut self.pic.planes[c + 1][at..];
                    add_4x4(plane, stride, &block, self.pic.depth[1]);
                }
            }
        }
        Ok(())
    }
}

/// The coefficients from place `from` on, multiplied and put where they belong (8.5.12.1).
fn spread(read: &[i32; 64], from: usize, factors: &[i32; 16], up: i32, out: &mut [i32; 16]) {
    for (v, at) in read.iter().zip(&ZIGZAG_4X4[from..]) {
        let v = v * factors[*at];
        out[*at] = if up >= 4 {
            v << (up - 4)
        } else {
            (v + (1 << (3 - up))) >> (4 - up)
        };
    }
}

/// The sixteen averages of a whole macroblock (8.5.10).
fn hadamard(c: &mut [i32; 16]) {
    let turn = |a: i32, b: i32, c: i32, d: i32| {
        let (e, f, g, h) = (a + b, a - b, c + d, c - d);
        [e + g, e - g, f - h, f + h]
    };
    for r in 0..4 {
        let row = turn(c[r * 4], c[r * 4 + 1], c[r * 4 + 2], c[r * 4 + 3]);
        c[r * 4..r * 4 + 4].copy_from_slice(&row);
    }
    for x in 0..4 {
        let column = turn(c[x], c[4 + x], c[8 + x], c[12 + x]);
        for (r, v) in column.into_iter().enumerate() {
            c[r * 4 + x] = v;
        }
    }
}

fn add_4x4(out: &mut [u16], stride: usize, c: &[i32; 16], depth: u32) {
    let pass = |a: i32, b: i32, c: i32, d: i32| {
        let (e, f) = (a + c, a - c);
        let (g, h) = ((b >> 1) - d, b + (d >> 1));
        [e + h, f + g, f - g, e - h]
    };
    let mut t = [0i32; 16];
    for r in 0..4 {
        let row = pass(c[r * 4], c[r * 4 + 1], c[r * 4 + 2], c[r * 4 + 3]);
        t[r * 4..r * 4 + 4].copy_from_slice(&row);
    }
    let top = (1 << depth) - 1;
    for x in 0..4 {
        let column = pass(t[x], t[4 + x], t[8 + x], t[12 + x]);
        for (r, v) in column.into_iter().enumerate() {
            let o = &mut out[r * stride + x];
            *o = (i32::from(*o) + ((v + 32) >> 6)).clamp(0, top) as u16;
        }
    }
}

fn add_8x8(out: &mut [u16], stride: usize, c: &[i32; 64], depth: u32) {
    let pass = |d: [i32; 8]| {
        let (a, b) = (d[0] + d[4], d[0] - d[4]);
        let (e, f) = ((d[2] >> 1) - d[6], d[2] + (d[6] >> 1));
        let even = [a + f, b + e, b - e, a - f];
        let p = d[5] - d[3] - d[7] - (d[7] >> 1);
        let q = d[1] + d[7] - d[3] - (d[3] >> 1);
        let r = d[7] - d[1] + d[5] + (d[5] >> 1);
        let s = d[3] + d[5] + d[1] + (d[1] >> 1);
        let odd = [s - (p >> 2), (q >> 2) - r, q + (r >> 2), p + (s >> 2)];
        [
            even[0] + odd[0],
            even[1] + odd[1],
            even[2] + odd[2],
            even[3] + odd[3],
            even[3] - odd[3],
            even[2] - odd[2],
            even[1] - odd[1],
            even[0] - odd[0],
        ]
    };
    let mut t = [0i32; 64];
    for r in 0..8 {
        let mut row = [0; 8];
        row.copy_from_slice(&c[r * 8..r * 8 + 8]);
        t[r * 8..r * 8 + 8].copy_from_slice(&pass(row));
    }
    let top = (1 << depth) - 1;
    for x in 0..8 {
        let column = pass(std::array::from_fn(|r| t[r * 8 + x]));
        for (r, v) in column.into_iter().enumerate() {
            let o = &mut out[r * stride + x];
            *o = (i32::from(*o) + ((v + 32) >> 6)).clamp(0, top) as u16;
        }
    }
}

include!("intra.rs");
