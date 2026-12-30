//! The arithmetic decoder of VP8 (section 7) and VP9 (9.2): one yes or no after the other, each with
//! its own odds.

/// Reads the bits of one part of a picture. (Whoever reads many at once does so with a copy of his
/// own: that way all of it stays in registers.)
#[derive(Clone, Copy)]
pub(super) struct Bools<'a> {
    data: &'a [u8],
    at: usize,
    /// What is left of the number that was sent, from its highest bit on, and how many bits of it.
    value: u64,
    bits: u32,
    /// What is left of the range, not yet brought back up to eight bits: nor is the number.
    range: u32,
}
impl<'a> Bools<'a> {
    /// (Whatever is there: behind the end there are zeros.)
    pub fn of(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            value: 0,
            bits: 0,
            range: 255,
        }
    }
    /// As VP9 has it: `None` if there is nothing, or not what begins every part.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let mut it = Self::of(data);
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
        // (Eight are looked at, after up to seven have gone.)
        if self.bits < 15 {
            *self = self.filled();
        }
        let up = self.range.leading_zeros() - 24;
        self.bits -= up;
        self.value <<= up;
        // The part of a no: `1 + ((range << up) - 1) * odds / 256`. (Every step from one range to the
        // next is one the next symbol waits for: so the product, which takes longest, is begun before
        // it is known how far up that goes.)
        let odds = u32::from(odds);
        let part = (((self.range * odds) << up) + (256 - odds)) >> 8;
        let border = u64::from(part) << 56;
        if self.value >= border {
            self.value -= border;
            self.range = (self.range << up) - part;
            true
        } else {
            self.range = part;
            false
        }
    }
    /// The same as a number, without a jump: for what is no question, but a part of something. (A
    /// processor guesses where a jump leads, and a symbol is what cannot be guessed.)
    #[inline(always)]
    pub fn bit(&mut self, odds: u8) -> usize {
        if self.bits < 15 {
            *self = self.filled();
        }
        let up = self.range.leading_zeros() - 24;
        self.bits -= up;
        self.value <<= up;
        let odds = u32::from(odds);
        let part = (((self.range * odds) << up) + (256 - odds)) >> 8;
        let border = u64::from(part) << 56;
        let yes = self.value >= border;
        // (All ones for a yes.)
        let all = u64::from(yes).wrapping_neg();
        self.value -= border & all;
        let rest = (self.range << up) - part;
        self.range = part ^ ((part ^ rest) & all as u32);
        usize::from(yes)
    }
    /// A number of `bits` bits, each as likely as not.
    pub fn number(&mut self, bits: u32) -> u32 {
        (0..bits).fold(0, |v, _| v << 1 | self.bit(128) as u32)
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
                let made = match i % 3 {
                    0 => read.bit(*odds) == 1,
                    _ => read.read(*odds),
                };
                assert_eq!(made, *yes, "{i} of {long}");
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
