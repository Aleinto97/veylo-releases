//! The arithmetic decoder (9.2): one yes or no after the other, each with its own odds.

/// Reads the bits of one part of a picture. (Whoever reads many at once does so with a copy of his
/// own: that way all of it stays in registers.)
#[derive(Clone, Copy)]
pub(super) struct Bools<'a> {
    data: &'a [u8],
    at: usize,
    /// What is left of the number that was sent, from its highest bit on, and how many bits of it.
    value: u64,
    bits: u32,
    /// The range of the standard less one: from 127 to 254.
    range: u32,
}
impl<'a> Bools<'a> {
    /// `None` if there is nothing, or not what begins every part.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let mut it = Self {
            data,
            at: 0,
            value: 0,
            bits: 0,
            range: 254,
        };
        (!data.is_empty() && !it.read(128)).then_some(it)
    }
    #[cold]
    #[inline(never)]
    fn filled(mut self) -> Self {
        if let Some(next) = self.data.get(self.at..).and_then(|d| d.first_chunk::<8>()) {
            // Whole bytes, as many as there is room for. (What is more of the next one comes again.)
            let bytes = (64 - self.bits) / 8;
            self.value |= u64::from_be_bytes(*next) >> self.bits;
            self.at += bytes as usize;
            self.bits += bytes * 8;
            return self;
        }
        while self.bits <= 56 {
            // (Behind the end there are zeros.)
            let byte = self.data.get(self.at).copied().unwrap_or(0);
            self.value |= u64::from(byte) << (56 - self.bits);
            self.at += 1;
            self.bits += 8;
        }
        self
    }
    /// Whether it read far beyond the end: what came of it means nothing.
    pub fn overrun(&self) -> bool {
        self.at > self.data.len() + 16
    }
    /// One of which `odds` in 256 are for no.
    #[inline(always)]
    pub fn read(&mut self, odds: u8) -> bool {
        // (Eight are looked at.)
        if self.bits < 8 {
            *self = self.filled();
        }
        // The part of a no, times 256: `1 + (range * odds >> 8)`.
        let product = self.range * u32::from(odds) | 0xff;
        let part = product + 1;
        let border = u64::from(part) << 48;
        // What is left of the range goes back up to eight bits. (Every step here is one the next
        // symbol waits for: there are as few as can be.)
        if self.value >= border {
            let left = self.range - (product >> 8);
            let zeros = left.leading_zeros();
            self.range = ((left << zeros) - 1) >> 24;
            self.value = (self.value - border) << (zeros - 24);
            self.bits -= zeros - 24;
            true
        } else {
            let zeros = part.leading_zeros();
            self.range = (product << zeros) >> 24;
            self.value <<= zeros - 16;
            self.bits -= zeros - 16;
            false
        }
    }
    /// A number of `bits` bits, each as likely as not.
    pub fn number(&mut self, bits: u32) -> u32 {
        (0..bits).fold(0, |v, _| v << 1 | u32::from(self.read(128)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The other way round, as the format's encoders do it (with carries as they come).
    fn written(bools: &[(bool, u8)]) -> Vec<u8> {
        let (mut low, mut range) = (vec![0u8; bools.len() / 2 + 16], 255u32);
        let mut at = 0usize; // the bit the range begins at
        let mut add = |at: usize, v: u32| {
            // `v` has eight bits, from bit `at` on.
            let mut v = v << (16 - at % 8);
            for i in (0..3).rev() {
                let place = at / 8 + i;
                let sum = u32::from(low[place]) + (v & 255);
                low[place] = sum as u8;
                v = (v >> 8) + (sum >> 8);
            }
            let mut place = at / 8;
            while v > 0 {
                place -= 1;
                let sum = u32::from(low[place]) + v;
                low[place] = sum as u8;
                v = sum >> 8;
            }
        };
        for (yes, odds) in std::iter::once(&(false, 128)).chain(bools) {
            let split = 1 + (((range - 1) * u32::from(*odds)) >> 8);
            if *yes {
                add(at, split);
                range -= split;
            } else {
                range = split;
            }
            let up = (range as u8).leading_zeros();
            range <<= up;
            at += up as usize;
        }
        low.truncate(at / 8 + 2);
        low
    }

    #[test]
    fn what_was_written_is_read() {
        let mut rng = Rng(3);
        for long in [1, 7, 60, 3000] {
            let bools: Vec<(bool, u8)> = (0..long)
                .map(|_| {
                    let odds = 1 + rng.below(255) as u8;
                    (rng.below(256) >= usize::from(odds), odds)
                })
                .collect();
            let data = written(&bools);
            let mut read = Bools::new(&data).expect("begins with a no");
            for (i, (yes, odds)) in bools.iter().enumerate() {
                assert_eq!(read.read(*odds), *yes, "{i} of {long}");
            }
            assert!(!read.overrun());
            for _ in 0..500 {
                read.read(1);
            }
            assert!(read.overrun());
        }
        assert!(Bools::new(&[]).is_none());
        assert!(Bools::new(&[0xff]).is_none());
    }
}
