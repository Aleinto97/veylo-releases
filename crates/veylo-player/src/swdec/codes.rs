//! The bits of the older formats, one after the other, and codes of several of them.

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
    /// How many went by so far.
    pub fn place(&self) -> usize {
        self.at * 8 - self.left as usize
    }
    /// It read beyond the end.
    pub fn overrun(&self) -> bool {
        self.at * 8 > self.data.len() * 8 + self.left as usize
    }
    /// It read so far beyond the end that these can not be zeros that whoever parted the stream took for
    /// those before the next start code.
    pub fn lost(&self) -> bool {
        self.place() > (self.data.len() + 8) * 8
    }
}

/// What the next bits say: how many of them belong to a code, by all numbers that as many as the longest
/// one may be, and what it stands for. (No bits: there is no such code.)
pub struct Look<const SIZE: usize>([(u8, u8); SIZE]);
impl<const SIZE: usize> Look<SIZE> {
    /// (Those of no bits are none.)
    pub const fn new(codes: &[(u8, u16, u8)]) -> Self {
        let (mut all, long) = ([(0, 0); SIZE], SIZE.trailing_zeros());
        let mut i = 0;
        while i < codes.len() {
            let (bits, code, v) = codes[i];
            let more = long - bits as u32;
            let mut at = (code as usize) << more;
            let end = (code as usize + 1) << more;
            while at < end && bits > 0 {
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

/// A coefficient and what comes before it.
#[derive(Clone, Copy)]
pub struct Run {
    /// Of the code, its sign with it. (None: there is no such code.)
    pub bits: u8,
    /// How many are zero before it, and whatever else a table says with that.
    pub zeros: u8,
    /// All ones where it is below zero.
    pub sign: i8,
    /// How far it is from zero.
    pub v: u8,
}
/// Codes of coefficients by the next `LONG` bits, as many as the longest of them may have with its sign: by
/// the first ten of them, or, where all are zero but for the last ones that `REST` has numbers for, by
/// these.
pub struct Runs<const LONG: u32, const REST: usize> {
    first: [Run; 1024],
    rest: [Run; REST],
}
impl<const LONG: u32, const REST: usize> Runs<LONG, REST> {
    /// Of codes without signs, zeros before the coefficient, and how far it is from zero. Those with as many
    /// zeros as `plain`, or more, stand for something else, and have no sign.
    pub const fn new(codes: &[(u8, u16, u8, u8)], plain: u8) -> Self {
        let none = Run {
            bits: 0,
            zeros: plain,
            sign: 0,
            v: 0,
        };
        let mut all = Self {
            first: [none; 1024],
            rest: [none; REST],
        };
        let mut i = 0;
        while i < codes.len() * 2 {
            let (bits, code, zeros, v) = codes[i / 2];
            let less = i % 2;
            i += 1;
            let (bits, code) = match zeros < plain {
                true => (bits as u32 + 1, (code as usize) << 1 | less),
                false => (bits as u32, code as usize),
            };
            let run = Run {
                bits: bits as u8,
                zeros,
                sign: if less == 1 { -1 } else { 0 },
                v,
            };
            let mut at = code << (LONG - bits);
            let end = (code + 1) << (LONG - bits);
            while at < end {
                if at >= REST {
                    assert!(bits <= 10);
                    all.first[at >> (LONG - 10)] = run;
                } else {
                    all.rest[at] = run;
                }
                at += 1;
            }
        }
        all
    }
    /// What the next bits say.
    #[inline(always)]
    pub fn next(&self, bits: &Bits) -> Run {
        let next = bits.peek(LONG) as usize;
        match next >> REST.trailing_zeros() {
            0 => self.rest[next & (REST - 1)],
            _ => self.first[next >> (LONG - 10) & 1023],
        }
    }
}

/// Codes of any length by the next bits: by the first of them, and where a code is longer by as many more
/// again. (Made when they are first wanted: written out they would lie in the program for good.)
pub struct Codes {
    first: u32,
    all: Vec<Code>,
}
#[derive(Clone, Copy, Default)]
struct Code {
    /// What it stands for; or where those lie that begin like this.
    v: u16,
    /// How many bits it has here. (None: there is no such code.)
    bits: u8,
    /// How many more tell which of those it is.
    more: u8,
}
impl Codes {
    /// Of codes written as numbers, a one and behind it their bits, and what they stand for: by the first
    /// `first` bits.
    pub fn new(first: u32, codes: impl IntoIterator<Item = (u32, u16)>) -> Self {
        let codes: Vec<_> = codes.into_iter().collect();
        let mut all = vec![Code::default(); 1 << first];
        Self::grow(&mut all, 0, first, &codes);
        Self { first, all }
    }
    /// Those whose place is in the table that begins at `at` and is for so many bits.
    fn grow(all: &mut Vec<Code>, at: usize, wide: u32, codes: &[(u32, u16)]) {
        let mut longer = std::collections::BTreeMap::<u32, Vec<(u32, u16)>>::new();
        for &(code, v) in codes {
            let bits = code.ilog2();
            let own = code - (1 << bits);
            if let Some(less) = bits.checked_sub(wide + 1) {
                let less = less + 1;
                let rest = own & ((1 << less) - 1) | 1 << less;
                longer.entry(own >> less).or_default().push((rest, v));
                continue;
            }
            let more = wide - bits;
            let bits = bits as u8;
            all[at + ((own as usize) << more)..][..1 << more].fill(Code { v, bits, more: 0 });
        }
        for (first, codes) in longer {
            let most = codes.iter().map(|(code, _)| code.ilog2()).max();
            let more = most.unwrap_or(1).min(8);
            let place = all.len();
            all.resize(place + (1 << more), Code::default());
            all[at + first as usize] = Code {
                v: u16::try_from(place).expect("a short table"),
                bits: wide as u8,
                more: more as u8,
            };
            Self::grow(all, place, more, &codes);
        }
    }
    /// What the codes stand for that the first `first` bits tell, and how many bits these have.
    pub fn short(&self) -> impl Iterator<Item = Option<(u16, u8)>> + '_ {
        self.all[..1 << self.first].iter().map(|code| {
            let whole = code.more == 0 && code.bits > 0;
            whole.then_some((code.v, code.bits))
        })
    }
    /// (Of the bits that are there: as many as the longest code has.)
    #[inline(always)]
    pub fn read(&self, bits: &mut Bits) -> Done<u16> {
        let mut code = self.all[bits.peek(self.first) as usize];
        while code.more > 0 {
            bits.skip(code.bits.into());
            let next = bits.peek(code.more.into()) as usize;
            code = self.all[usize::from(code.v) + next];
        }
        bits.skip(code.bits.into());
        match code.bits {
            0 => Err(Damaged),
            _ => Ok(code.v),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codes are found by their bits, however many they have; others are none.
    #[test]
    fn a_code_is_what_its_bits_say() {
        let codes = [
            0b10,
            0b110,
            0b1_111_0101_0110_0111_1000_1,
            0b1_111_0101_1,
            0b1_1100,
        ];
        let table = Codes::new(4, codes.into_iter().zip(1..));
        for (code, v) in codes.into_iter().zip(1..) {
            let long = code.ilog2();
            let data = ((code - (1 << long)) << (32 - long) | 0x55).to_be_bytes();
            let mut bits = Bits::new(&data);
            assert_eq!(table.read(&mut bits).ok(), Some(v));
            assert_eq!(bits.place(), long as usize);
        }
        for none in [[0xD0, 0], [0xF5, 0x67], [0xFF, 0]] {
            assert!(table.read(&mut Bits::new(&none)).is_err());
        }
    }
}
