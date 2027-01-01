//! The arithmetic decoder H.264 (9.3.1.2) and HEVC (9.3.4.3) share.

use std::hint::select_unpredictable as either;

/// What the bits are kept in: as many as the processor takes at once, for a television's takes three
/// steps for each on wider numbers.
#[cfg(target_pointer_width = "64")]
type Word = u64;
#[cfg(not(target_pointer_width = "64"))]
type Word = u32;
/// How many bytes are read at a time, and how few bits ahead of the 9 it compares with it goes on
/// with.
const STEP: usize = size_of::<Word>() / 2;
const LOW: i32 = 8;
/// How many bypass bins are looked at together.
pub(crate) const AHEAD: u32 = STEP as u32 * 4;

/// 2^34 divided by each number, rounded up.
static INVERSE: [u32; 512] = {
    let mut inverse = [0; 512];
    let mut i = 256;
    while i < 512 {
        inverse[i] = (1u64 << 34).div_ceil(i as u64) as u32;
        i += 1;
    }
    inverse
};

/// A context's state at the start: how far it leans and, in the last bit, to which symbol.
pub(crate) fn first_state(slope: i32, offset: i32, qp: i32) -> u8 {
    let pre = (((slope * qp.clamp(0, 51)) >> 4) + offset).clamp(1, 126);
    if pre <= 63 {
        ((63 - pre) << 1) as u8
    } else {
        (((pre - 64) << 1) | 1) as u8
    }
}

#[rustfmt::skip]
const LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240], [128, 167, 197, 227], [128, 158, 187, 216], [123, 150, 178, 205], [116, 142, 169, 195],
    [111, 135, 160, 185], [105, 128, 152, 175], [100, 122, 144, 166], [95, 116, 137, 158], [90, 110, 130, 150],
    [85, 104, 123, 142], [81, 99, 117, 135], [77, 94, 111, 128], [73, 89, 105, 122], [69, 85, 100, 116],
    [66, 80, 95, 110], [62, 76, 90, 104], [59, 72, 86, 99], [56, 69, 81, 94], [53, 65, 77, 89],
    [51, 62, 73, 85], [48, 59, 69, 80], [46, 56, 66, 76], [43, 53, 63, 72], [41, 50, 59, 69],
    [39, 48, 56, 65], [37, 45, 54, 62], [35, 43, 51, 59], [33, 41, 48, 56], [32, 39, 46, 53],
    [30, 37, 43, 50], [29, 35, 41, 48], [27, 33, 39, 45], [26, 31, 37, 43], [24, 30, 35, 41],
    [23, 28, 33, 39], [22, 27, 32, 37], [21, 26, 30, 35], [20, 24, 29, 33], [19, 23, 27, 31],
    [18, 22, 26, 30], [17, 21, 25, 28], [16, 20, 23, 27], [15, 19, 22, 25], [14, 18, 21, 24],
    [14, 17, 20, 23], [13, 16, 19, 22], [12, 15, 18, 21], [12, 14, 17, 20], [11, 14, 16, 19],
    [11, 13, 15, 18], [10, 12, 15, 17], [10, 12, 14, 16], [9, 11, 13, 15], [9, 11, 12, 14],
    [8, 10, 12, 14], [8, 9, 11, 13], [7, 9, 11, 12], [7, 9, 10, 12], [7, 8, 10, 11],
    [6, 8, 9, 11], [6, 7, 9, 10], [6, 7, 8, 9], [2, 2, 2, 2],
];

const TRANS_LPS: [u8; 64] = [
    0, 0, 1, 2, 2, 4, 4, 5, 6, 7, 8, 9, 9, 11, 11, 12, 13, 13, 15, 15, 16, 16, 18, 18, 19, 19, 21,
    21, 22, 22, 23, 24, 24, 25, 26, 26, 27, 27, 28, 29, 29, 30, 30, 30, 31, 32, 32, 33, 33, 33, 34,
    34, 35, 35, 35, 36, 36, 36, 37, 37, 37, 38, 38, 63,
];

/// What follows from a state: all of it is fetched at once, before the range is known, for each bin
/// needs it. (Where a shift of so many bits takes ten steps, each part is fetched by itself.)
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct State {
    /// By two bits of the range: that of the less probable symbol made 9 bits wide again, and above
    /// those by how many bits it was moved for that.
    #[cfg(target_pointer_width = "64")]
    after: u64,
    #[cfg(not(target_pointer_width = "64"))]
    after: [u16; 4],
    /// The same range as it is.
    #[cfg(target_pointer_width = "64")]
    less: u32,
    #[cfg(not(target_pointer_width = "64"))]
    less: [u8; 4],
    /// The next state after the more probable symbol, and above it that after the less probable one.
    next: u16,
}
impl State {
    #[cfg(target_pointer_width = "64")]
    const fn new(after: [u16; 4], less: [u8; 4], next: u16) -> Self {
        let [a, b, c, d] = after;
        Self {
            after: a as u64 | (b as u64) << 16 | (c as u64) << 32 | (d as u64) << 48,
            less: u32::from_le_bytes(less),
            next,
        }
    }
    #[cfg(not(target_pointer_width = "64"))]
    const fn new(after: [u16; 4], less: [u8; 4], next: u16) -> Self {
        Self { after, less, next }
    }
    /// The range of the less probable symbol by the range there is, and what `after` says of it.
    #[cfg(target_pointer_width = "64")]
    #[inline(always)]
    fn for_range(&self, range: u32) -> (u32, u32) {
        let step = range >> 3 & 0x18;
        let after = (self.after >> (2 * step)) as u32;
        (self.less >> step & 0xff, after & 0xffff)
    }
    #[cfg(not(target_pointer_width = "64"))]
    #[inline(always)]
    fn for_range(&self, range: u32) -> (u32, u32) {
        let at = (range >> 6 & 3) as usize;
        (u32::from(self.less[at]), u32::from(self.after[at]))
    }
    /// One of two.
    #[inline(always)]
    fn either(which: bool, one: &Self, other: &Self) -> Self {
        #[cfg(target_pointer_width = "64")]
        return Self {
            after: either(which, one.after, other.after),
            less: either(which, one.less, other.less),
            next: either(which, one.next, other.next),
        };
        #[cfg(not(target_pointer_width = "64"))]
        *either(which, one, other)
    }
}
/// (Those from 128 on do not exist: with them no number of 8 bits lies outside.)
static STATES: [State; 256] = {
    let mut states = [State::new([0; 4], [0; 4], 0); 256];
    let mut s = 0;
    while s < 128 {
        let (state, symbol) = (s >> 1, (s & 1) as u16);
        let (mut after, mut i) = ([0; 4], 0);
        while i < 4 {
            let range = LPS[state][i] as u16;
            let shift = range.leading_zeros() as u16 - 7;
            after[i] = (shift << 9) | (range << shift);
            i += 1;
        }
        let more = if state < 62 { state + 1 } else { state };
        let turned = if state == 0 { 1 - symbol } else { symbol };
        let less = (TRANS_LPS[state] as u16) << 1 | turned;
        let next = less << 8 | (more as u16) << 1 | symbol;
        states[s] = State::new(after, LPS[state], next);
        s += 1;
    }
    states
};

#[derive(Clone, Copy)]
pub(crate) struct Cabac<'a> {
    data: &'a [u8],
    pos: usize,
    value: Word,
    range: u32,
    /// Bits in `value` below the 9 of the offset register.
    bits: i32,
}

/// The bytes from `pos` on, and zeros after the last one.
#[cold]
#[inline(never)]
fn last_bytes(data: &[u8], pos: usize) -> Word {
    (0..STEP).fold(0, |v, i| {
        (v << 8) | Word::from(data.get(pos + i).copied().unwrap_or(0))
    })
}

impl<'a> Cabac<'a> {
    pub fn new(data: &'a [u8], start: usize) -> Self {
        let mut c = Self {
            data,
            pos: start.min(data.len()),
            value: 0,
            range: 510,
            bits: -9,
        };
        while c.bits < LOW {
            c.refill();
        }
        c
    }

    #[inline(always)]
    fn refill(&mut self) {
        let next = match self
            .data
            .get(self.pos..)
            .and_then(|d| d.first_chunk::<STEP>())
        {
            Some(b) => b.iter().fold(0, |v, b| (v << 8) | Word::from(*b)),
            None => last_bytes(self.data, self.pos),
        };
        self.value = (self.value << (STEP * 8)) | next;
        self.pos += STEP;
        self.bits += STEP as i32 * 8;
    }

    /// It has read well past the end of its data: the slice is damaged.
    pub fn overrun(&self) -> bool {
        self.pos > self.data.len() + 8
    }

    /// Whether the next symbol is the less probable one of a state.
    #[inline(always)]
    fn is_less(&mut self, state: &State) -> bool {
        if self.bits < LOW {
            self.refill();
        }
        // Without a branch: which of the two it is cannot be guessed, by the processor either. What
        // the range becomes is worked out for both meanwhile, for the next one waits for it.
        let (range_of_less, after) = state.for_range(self.range);
        let mps = self.range - range_of_less;
        let scaled = Word::from(mps) << self.bits;
        let less = self.value >= scaled;
        let short = u32::from(mps < 256);
        self.value -= either(less, scaled, 0);
        self.range = either(less, after & 511, mps << short);
        self.bits -= either(less, after >> 9, short) as i32;
        less
    }
    #[inline(always)]
    pub fn bin(&mut self, ctx: &mut u8) -> bool {
        let state = &STATES[usize::from(*ctx)];
        let less = self.is_less(state);
        let likely = *ctx & 1 == 1;
        *ctx = (state.next >> (u32::from(less) << 3)) as u8;
        likely != less
    }
    /// `many` bins of one context, 32 at most, the first one in the highest place. (What follows from
    /// either of its next states is fetched while the bin is worked out, so none waits for it.)
    #[inline(always)]
    pub fn bins(&mut self, ctx: &mut u8, many: u32) -> u32 {
        let mut now = u16::from(*ctx);
        let mut state = STATES[usize::from(*ctx)];
        let mut out = 0;
        for _ in 0..many {
            let [more, less] = state.next.to_le_bytes().map(|s| &STATES[usize::from(s)]);
            let next = state.next;
            let is_less = self.is_less(&state);
            out = out << 1 | (u32::from(now & 1) ^ u32::from(is_less));
            now = next >> (u32::from(is_less) << 3) & 0xff;
            state = State::either(is_less, less, more);
        }
        *ctx = now as u8;
        out
    }

    #[inline(always)]
    pub fn bypass(&mut self) -> bool {
        if self.bits < LOW {
            self.refill();
        }
        self.bits -= 1;
        let scaled = Word::from(self.range) << self.bits;
        let one = self.value >= scaled;
        self.value -= scaled & Word::from(one).wrapping_neg();
        one
    }

    /// The next `n` of them, the first one in the highest bit.
    #[inline]
    pub fn bypass_bits(&mut self, mut n: u32) -> u32 {
        let mut v = 0;
        while n > AHEAD {
            let ahead = self.ahead();
            self.skip(ahead, AHEAD);
            v = (v << AHEAD) | (ahead & ((1 << AHEAD) - 1));
            n -= AHEAD;
        }
        if n > 0 {
            let ahead = self.ahead();
            self.skip(ahead, n);
            v = (v << n) | ((ahead >> (AHEAD - n)) & ((1 << n) - 1));
        }
        v
    }

    /// The next [`AHEAD`] bypass bins, which are not taken yet: [`Self::skip`] does that. (All of them
    /// are one division: how often the range goes into what is there. Where a damaged slice begins
    /// with more than the range, there is a one above them.)
    #[inline(always)]
    pub fn ahead(&mut self) -> u32 {
        if self.bits < AHEAD as i32 {
            self.refill();
        }
        // (The value has 64 bits where a processor does.)
        #[allow(clippy::unnecessary_cast)]
        let there = (self.value >> (self.bits - AHEAD as i32)) as u32;
        // (Below 2^25, and the range below 2^9: 34 bits of the inverse give the exact number.)
        ((u64::from(there) * u64::from(INVERSE[(self.range & 511) as usize])) >> 34) as u32
    }
    /// Takes the first `n` of the bins that are `ahead`.
    #[inline(always)]
    pub fn skip(&mut self, ahead: u32, n: u32) {
        self.bits -= n as i32;
        self.value -= Word::from((ahead >> (AHEAD - n)) * self.range) << self.bits;
    }
    /// Makes the bypass bins that follow plain bits (cabac_bypass_alignment).
    pub fn align(&mut self) {
        self.range = 256;
    }

    pub fn terminate(&mut self) -> bool {
        if self.bits < LOW {
            self.refill();
        }
        self.range -= 2;
        let scaled = Word::from(self.range) << self.bits;
        if self.value >= scaled {
            return true;
        }
        if self.range < 256 {
            self.range <<= 1;
            self.bits -= 1;
        }
        false
    }

    /// Where the bytes go on after a terminating bin of 1: the last bit read for it is a 1, and
    /// zeros fill the byte.
    pub fn byte_pos(&self) -> usize {
        self.pos - (self.bits.max(0) >> 3) as usize
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }
}
