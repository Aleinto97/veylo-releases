//! The arithmetic decoder H.264 (9.3.1.2) and HEVC (9.3.4.3) share.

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

const fn next_states() -> [u8; 256] {
    let mut next = [0u8; 256];
    let mut s = 0;
    while s < 128 {
        let state = s >> 1;
        let m = s & 1;
        let nm = if state < 62 { state + 1 } else { state };
        next[s] = ((nm << 1) | m) as u8;
        let nl = TRANS_LPS[state] as usize;
        let m2 = if state == 0 { 1 - m } else { m };
        next[128 + s] = ((nl << 1) | m2) as u8;
        s += 1;
    }
    next
}
/// The next state after the more probable symbol, and from 128 on after the less probable one.
static NEXT: [u8; 256] = next_states();

#[derive(Clone, Copy)]
pub(crate) struct Cabac<'a> {
    data: &'a [u8],
    pos: usize,
    value: Word,
    range: u32,
    /// Bits in `value` below the 9 of the offset register.
    bits: i32,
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
        let next = match self.data.get(self.pos..self.pos + STEP) {
            Some(b) => b.iter().fold(0, |v, b| (v << 8) | Word::from(*b)),
            None => (0..STEP).fold(0, |v, i| {
                let byte = self.data.get(self.pos + i).copied().unwrap_or(0);
                (v << 8) | Word::from(byte)
            }),
        };
        self.value = (self.value << (STEP * 8)) | next;
        self.pos += STEP;
        self.bits += STEP as i32 * 8;
    }

    /// It has read well past the end of its data: the slice is damaged.
    pub fn overrun(&self) -> bool {
        self.pos > self.data.len() + 8
    }

    #[inline(always)]
    pub fn bin(&mut self, ctx: &mut u8) -> bool {
        if self.bits < LOW {
            self.refill();
        }
        let s = usize::from(*ctx & 127);
        let lps = u32::from(LPS[s >> 1][((self.range >> 6) & 3) as usize]);
        let mps = self.range - lps;
        let scaled = Word::from(mps) << self.bits;
        // Without a branch: which of the two it is cannot be guessed, by the processor either.
        let less = u32::from(self.value >= scaled);
        self.value -= scaled & Word::from(less).wrapping_neg();
        let range = mps ^ ((mps ^ lps) & less.wrapping_neg());
        let shift = range.leading_zeros() - 23;
        self.range = range << shift;
        self.bits -= shift as i32;
        *ctx = NEXT[s | (less as usize) << 7];
        s as u32 & 1 != less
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

    #[inline]
    pub fn bypass_bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | u32::from(self.bypass()))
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
