//! The bits of MPEG's first formats, one after the other, and codes of several of them.

/// What a stream says cannot be.
#[derive(Debug)]
pub struct Damaged;
pub type Done<T = ()> = Result<T, Damaged>;

/// (Whoever reads many at once does so with a copy of his own: that way all of it stays in registers.)
#[derive(Clone, Copy)]
pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    /// The next ones, from the highest one down, and how many of them are there.
    value: u64,
    left: u32,
}
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut it = Self {
            data,
            at: 0,
            value: 0,
            left: 0,
        };
        it.fill();
        it
    }
    /// So that there are 32 at least. (Behind the end there are zeros.)
    #[inline(always)]
    pub fn fill(&mut self) {
        self.fill_to(32);
    }
    /// So that there are so many at least, 57 at most. (The fewer, the less often there is something to do,
    /// which a processor cannot foresee.)
    #[inline(always)]
    pub fn fill_to(&mut self, n: u32) {
        if self.left >= n {
            return;
        }
        if let Some(next) = self.data.get(self.at..).and_then(|d| d.first_chunk::<8>()) {
            // Whole bytes, as many as there is room for. (What is more of the next one comes again.)
            let bytes = (64 - self.left) / 8;
            self.value |= u64::from_be_bytes(*next) >> self.left;
            self.at += bytes as usize;
            self.left += bytes * 8;
        } else {
            *self = self.filled();
        }
    }
    #[cold]
    #[inline(never)]
    fn filled(mut self) -> Self {
        while self.left <= 56 {
            let byte = self.data.get(self.at).copied().unwrap_or(0);
            self.value |= u64::from(byte) << (56 - self.left);
            self.at += 1;
            self.left += 8;
        }
        self
    }
    /// The next `n`, 1 to 32, of those that are there.
    #[inline(always)]
    pub fn peek(&self, n: u32) -> u32 {
        (self.value >> (64 - n)) as u32
    }
    #[inline(always)]
    pub fn skip(&mut self, n: u32) {
        self.value <<= n;
        self.left = self.left.wrapping_sub(n);
    }
    /// The next `n`, up to 32, of those that are there.
    #[inline(always)]
    pub fn take(&mut self, n: u32) -> u32 {
        // (In two steps, as there may be none at all.)
        let v = (self.value >> 1 >> (63 - n)) as u32;
        self.skip(n);
        v
    }
    /// The next `n`, up to 32.
    pub fn read(&mut self, n: u32) -> u32 {
        self.fill();
        self.take(n)
    }
    pub fn flag(&mut self) -> bool {
        self.read(1) > 0
    }
    /// It read beyond the end.
    pub fn overrun(&self) -> bool {
        self.at * 8 > self.data.len() * 8 + self.left as usize
    }
}

/// What the next bits say: how many of them belong to a code, by all numbers that as many as the longest
/// one may be, and what it stands for. (No bits: there is no such code.)
pub struct Look<const SIZE: usize>([(u8, u8); SIZE]);
impl<const SIZE: usize> Look<SIZE> {
    pub const fn new(codes: &[(u8, u16, u8)]) -> Self {
        let (mut all, long) = ([(0, 0); SIZE], SIZE.trailing_zeros());
        let mut i = 0;
        while i < codes.len() {
            let (bits, code, v) = codes[i];
            let more = long - bits as u32;
            let mut at = (code as usize) << more;
            let end = (code as usize + 1) << more;
            while at < end {
                all[at] = (bits, v);
                at += 1;
            }
            i += 1;
        }
        Self(all)
    }
    #[inline(always)]
    pub fn read(&self, bits: &mut Bits) -> Done<u8> {
        let (long, v) = self.0[bits.peek(SIZE.trailing_zeros()) as usize & (SIZE - 1)];
        bits.skip(u32::from(long));
        if long > 0 {
            Ok(v)
        } else {
            Err(Damaged)
        }
    }
}
