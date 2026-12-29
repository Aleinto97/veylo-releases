//! Symbols out of the bits of a tile (section 8.2). Each may have some values, whose odds are kept as
//! [`super::tables`] says; they follow what comes.

use super::super::lanes::{first_chosen, followed, four_followed, parts_of_range};

/// What each part of the range is at least, up to the last one.
static LEAST: [u16; 32] = {
    let (mut all, mut i) = ([0; 32], 0);
    while i < 15 {
        all[i] = 4 * (15 - i as u16);
        i += 1;
    }
    all
};
/// How much the odds of a symbol of `n` values follow it, the less the oftener it was used.
#[inline(always)]
fn rate(n: usize, count: u16) -> u32 {
    3 + n.ilog2().min(2) + u32::from(count >> 4)
}

/// The bits of a tile.
#[derive(Clone, Copy)]
pub(super) struct Symbols<'a> {
    rest: &'a [u8],
    /// Every bit turned around: in the upper 16 the value that the standard compares, and what
    /// follows it.
    window: u64,
    /// How many bits are there after those 16: less than none until more are read.
    ahead: i32,
    /// How many of all that were read came after the end.
    over: i32,
    /// From 32768 on, below 65536.
    range: u32,
    /// The odds follow what comes.
    follow: bool,
}
impl<'a> Symbols<'a> {
    pub fn new(data: &'a [u8], follow: bool) -> Self {
        let mut it = Self {
            rest: data,
            window: 0,
            ahead: -15,
            over: 0,
            range: 1 << 15,
            follow,
        };
        it.fill();
        it
    }
    /// More was asked for than there is: the tile is damaged. (The last symbol may look at 14 bits
    /// beyond the end.)
    pub fn overrun(&self) -> bool {
        self.ahead - self.over < -14
    }
    /// What is left of the bits is what a tile ends with: a one, and nothing but zeros after it
    /// (8.2.4).
    #[cfg(test)]
    pub fn ended(&self, data: &[u8]) -> bool {
        let left = 8 * self.rest.len() as i64 + i64::from(self.ahead - self.over);
        let at = 8 * data.len() as i64 - left - 15;
        let bit = |i: i64| data[i as usize / 8] >> (7 - i % 8) & 1;
        let end = 8 * data.len() as i64;
        (0..end).contains(&at) && bit(at) == 1 && (at + 1..end).all(|i| bit(i) == 0)
    }
    /// Reads whole bytes, as many as there is room for.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(bytes) = self.rest.first_chunk::<8>() {
            // (Of the last byte there may be a part already. It comes again next time, the same.)
            self.window |= !u64::from_be_bytes(*bytes) >> (16 + self.ahead);
            let many = (48 - self.ahead) >> 3;
            self.rest = &self.rest[many as usize..];
            self.ahead += 8 * many;
        } else {
            *self = self.filled();
        }
    }
    /// The same near the end: what comes after it are zeros, or ones as they are kept here.
    #[cold]
    #[inline(never)]
    fn filled(mut self) -> Self {
        while self.ahead <= 40 {
            let byte = self.rest.split_off_first();
            self.over += if byte.is_none() { 8 } else { 0 };
            let byte = !byte.copied().unwrap_or(0);
            self.window |= u64::from(byte) << (40 - self.ahead);
            self.ahead += 8;
        }
        self
    }
    /// What is below `cur` goes, and what is left of the range takes all of its bits again.
    #[inline(always)]
    fn take(&mut self, cur: u32, range: u32) {
        // (It is never nothing; and older processors of PCs have to be told so.)
        let more = u32::from(cfg!(all(
            target_arch = "x86_64",
            not(target_feature = "lzcnt")
        )));
        let up = (range | more).leading_zeros() - 16;
        self.window = (self.window - (u64::from(cur) << 48)) << up;
        self.range = range << up;
        self.ahead -= up as i32;
        if self.ahead < 0 {
            self.fill();
        }
    }
    /// A symbol of `n` values. (Whatever it is, the same is done for it: no processor can guess it.)
    #[inline(always)]
    pub fn symbol<const L: usize>(&mut self, odds: &mut [u16; L], n: usize) -> usize {
        let odds = &mut odds[..];
        if L == 4 {
            return self.four(odds.first_chunk_mut().expect("four"), n);
        }
        if L == 8 {
            return self.eight(odds.first_chunk_mut().expect("eight"), n);
        }
        self.sixteen(odds.first_chunk_mut().expect("sixteen"), n)
    }
    /// One of four, or of three.
    #[inline(always)]
    pub fn four(&mut self, odds: &mut [u16; 4], n: usize) -> usize {
        let value = (self.window >> 48) as u32;
        let range = self.range >> 8;
        let [a, b, c, count] = *odds;
        let least = 4 * n as u32;
        let part = |odds: u16, least: u32| ((range * (u32::from(odds) >> 6)) >> 1) + least;
        let (a, b, c) = (part(a, least - 4), part(b, least - 8), part(c, least - 12));
        let (one, two, three) = (value < a, value < b, value < c);
        let i = usize::from(one) + usize::from(two) + usize::from(three);
        let (cur, prev) = if one { (b, a) } else { (a, self.range) };
        let (cur, prev) = if two { (c, b) } else { (cur, prev) };
        let (cur, prev) = if three { (0, c) } else { (cur, prev) };
        self.take(cur, prev - cur);
        if self.follow {
            *odds = four_followed(odds, i, 1 + n as u32 + u32::from(count >> 4));
            odds[3] = count + 1 - (count >> 5);
        }
        i
    }
    /// One of eight at most.
    #[inline(never)]
    fn eight(&mut self, odds: &mut [u16; 8], n: usize) -> usize {
        let count = std::mem::take(&mut odds[7]);
        let least = LEAST[16 - n..].first_chunk().expect("eight");
        let value = (self.window >> 48) as u16;
        let (parts, above) = parts_of_range(odds, self.range as u16, value, least);
        let i = first_chosen(above);
        self.took(i, parts);
        if self.follow {
            *odds = followed(odds, above, rate(n, count));
        }
        odds[7] = count + u16::from(self.follow) * (1 - (count >> 5));
        i
    }
    /// One of sixteen at most.
    #[inline(never)]
    fn sixteen(&mut self, odds: &mut [u16; 16], n: usize) -> usize {
        let count = std::mem::take(&mut odds[15]);
        let least = LEAST[16 - n..].as_chunks::<8>().0;
        let value = (self.window >> 48) as u16;
        let range = self.range as u16;
        let ([low, high], _) = odds.as_chunks_mut::<8>() else {
            return 0;
        };
        let (parts, above) = parts_of_range(low, range, value, &least[0]);
        let (more, beyond) = parts_of_range(high, range, value, &least[1]);
        let mut i = first_chosen(above);
        if i < 8 {
            self.took(i, parts);
        } else {
            i = first_chosen(beyond);
            let prev = if i == 0 { parts[7] } else { more[(i - 1) & 7] };
            let cur = if i < 8 { more[i & 7] } else { 0 };
            self.take(cur.into(), u32::from(prev) - u32::from(cur));
            i += 8;
        }
        if self.follow {
            let rate = rate(n, count);
            *low = followed(low, above, rate);
            *high = followed(high, beyond, rate);
        }
        odds[15] = count + u16::from(self.follow) * (1 - (count >> 5));
        i
    }
    /// The symbol whose part of the range follows `i` others.
    #[inline(always)]
    fn took(&mut self, i: usize, parts: [u16; 8]) {
        let mut all = [0; 16];
        all[0] = self.range as u16;
        all[1..9].copy_from_slice(&parts);
        let (prev, cur) = (u32::from(all[i & 7]), u32::from(all[(i & 7) + 1]));
        self.take(cur, prev - cur);
    }
    /// A symbol of two.
    #[inline(always)]
    pub fn bool(&mut self, odds: &mut [u16; 2]) -> bool {
        let [own, count] = *odds;
        let one = self.once(own);
        if self.follow {
            let rate = 4 + u32::from(count >> 4);
            let (up, down) = (own + ((32768 - own) >> rate), own - (own >> rate));
            *odds = [if one { up } else { down }, count + 1 - (count >> 5)];
        }
        one
    }
    /// One of two whose odds are worked out and do not follow what comes.
    #[inline(always)]
    pub fn once(&mut self, odds: u16) -> bool {
        let value = (self.window >> 48) as u32;
        let cur = (((self.range >> 8) * (u32::from(odds) >> 6)) >> 1) + 4;
        let one = value < cur;
        let (cur, range) = if one {
            (0, cur)
        } else {
            (cur, self.range - cur)
        };
        self.take(cur, range);
        one
    }
    /// A bit that is as likely 0 as 1.
    #[inline(always)]
    pub fn bit(&mut self) -> u32 {
        let value = (self.window >> 48) as u32;
        let cur = ((self.range >> 8) << 7) + 4;
        let one = value < cur;
        let (cur, range) = if one {
            (0, cur)
        } else {
            (cur, self.range - cur)
        };
        self.take(cur, range);
        u32::from(one)
    }
    /// So many of them, the highest first.
    #[inline]
    pub fn bits(&mut self, many: u32) -> u32 {
        (0..many).fold(0, |v, _| v << 1 | self.bit())
    }
    /// A number below `n`, each as likely as any other (4.10.10).
    pub fn below(&mut self, n: u32) -> u32 {
        let long = n.ilog2() + 1;
        let short = (1 << long) - n;
        let v = self.bits(long - 1);
        if v < short {
            v
        } else {
            (v << 1) - short + self.bit()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The decoder as the standard tells it, bit by bit.
    struct Book<'a> {
        data: &'a [u8],
        at: usize,
        value: u32,
        range: u32,
        left: i64,
    }
    impl<'a> Book<'a> {
        fn new(data: &'a [u8]) -> Self {
            let mut it = Self {
                data,
                at: 0,
                value: 0,
                range: 1 << 15,
                left: 8 * data.len() as i64 - 15,
            };
            let many = (8 * data.len()).min(15);
            it.value = ((1 << 15) - 1) ^ (it.read(many as u32) << (15 - many));
            it
        }
        fn read(&mut self, many: u32) -> u32 {
            (0..many).fold(0, |v, _| {
                let bit = self.data[self.at / 8] >> (7 - self.at % 8) & 1;
                self.at += 1;
                v << 1 | u32::from(bit)
            })
        }
        /// `cdf`: rising, the last value 32768, and after it how often it was used.
        fn symbol(&mut self, cdf: &mut [u32], follow: bool) -> usize {
            let n = cdf.len() - 1;
            let (mut cur, mut symbol) = (self.range, 0);
            let mut prev;
            loop {
                prev = cur;
                let f = (1 << 15) - cdf[symbol];
                cur = ((self.range >> 8) * (f >> 6)) >> 1;
                cur += 4 * (n - symbol - 1) as u32;
                if self.value >= cur {
                    break;
                }
                symbol += 1;
            }
            self.range = prev - cur;
            self.value -= cur;
            let bits = 15 - self.range.ilog2();
            self.range <<= bits;
            let many = bits.min(self.left.max(0) as u32);
            let new = self.read(many) << (bits - many);
            self.value = new ^ (((self.value + 1) << bits) - 1);
            self.left -= i64::from(bits);
            if follow {
                let count = cdf[n];
                let rate = 3 + u32::from(count > 15) + u32::from(count > 31) + n.ilog2().min(2);
                let mut tmp = 0;
                for (i, cdf) in cdf[..n - 1].iter_mut().enumerate() {
                    if i == symbol {
                        tmp = 1 << 15;
                    }
                    if tmp < *cdf {
                        *cdf -= (*cdf - tmp) >> rate;
                    } else {
                        *cdf += (tmp - *cdf) >> rate;
                    }
                }
                cdf[n] += u32::from(count < 32);
            }
            symbol
        }
    }

    #[test]
    fn symbols_are_those_of_the_book() {
        let mut rng = Rng(11);
        for round in 0..400 {
            let long = rng.below(80);
            let data: Vec<u8> = (0..long).map(|_| rng.next() as u8).collect();
            let follow = round % 4 != 0;
            let (mut ours, mut book) = (Symbols::new(&data, follow), Book::new(&data));
            // Odds of symbols with two to sixteen values, some of them hardly ever.
            let mut all: Vec<(usize, [u16; 16], Vec<u32>)> = (0..5)
                .map(|_| {
                    let n = 2 + rng.below(15);
                    let mut cdf: Vec<u32> = (1..n).map(|_| 1 + rng.below(32767) as u32).collect();
                    cdf.sort();
                    let mut own = [0; 16];
                    for (own, v) in own.iter_mut().zip(&cdf) {
                        *own = (32768 - v) as u16;
                    }
                    cdf.extend([32768, 0]);
                    (n, own, cdf)
                })
                .collect();
            for _ in 0..200 {
                let (n, own, cdf) = &mut all[rng.below(5)];
                let symbol = match *n {
                    2 => {
                        let mut two = [own[0], own[15]];
                        let one = ours.bool(&mut two);
                        [own[0], own[15]] = two;
                        usize::from(one)
                    }
                    3 | 4 => {
                        let mut four = [own[0], own[1], own[2], own[15]];
                        let symbol = ours.symbol(&mut four, *n);
                        [own[0], own[1], own[2], own[15]] = four;
                        symbol
                    }
                    5..=8 => {
                        let mut eight: [u16; 8] = std::array::from_fn(|i| own[i]);
                        eight[7] = own[15];
                        let symbol = ours.symbol(&mut eight, *n);
                        own[..7].copy_from_slice(&eight[..7]);
                        own[15] = eight[7];
                        symbol
                    }
                    n => ours.symbol(own, n),
                };
                assert_eq!(symbol, book.symbol(cdf, follow), "of {n}");
                assert!((0..*n - 1).all(|i| u32::from(own[i]) == 32768 - cdf[i]));
                assert_eq!(u32::from(own[15]), cdf[*n]);
                let half = &mut [1 << 14, 1 << 15, 0];
                assert_eq!(ours.bit(), book.symbol(half, false) as u32);
                assert_eq!(ours.overrun(), book.left < -14, "{} left", book.left);
            }
        }
    }
    /// Numbers below another one are as likely as each other, and all there.
    #[test]
    fn numbers_stay_below() {
        let mut rng = Rng(3);
        for n in 1..40 {
            let data: Vec<u8> = (0..400).map(|_| rng.next() as u8).collect();
            let mut bits = Symbols::new(&data, false);
            let mut seen = vec![0; n];
            (0..400).for_each(|_| seen[bits.below(n as u32) as usize] += 1);
            assert!(seen.iter().all(|seen| *seen > 0), "{n}: {seen:?}");
        }
    }
}
