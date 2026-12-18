//! The Opus range decoder (RFC 6716 section 4.1, `ec_dec` in the reference
//! implementation): symbols are read from the front of the buffer, raw bits
//! from the back. Reads past either end yield zeros, as the RFC requires,
//! so no input can make it fail; a `decode_uint` value out of range is
//! clamped (the reference only flags it).

/// Bits per input symbol.
const SYM_BITS: u32 = 8;
/// Total bits in the state registers.
const CODE_BITS: u32 = 32;
const SYM_MAX: u32 = (1 << SYM_BITS) - 1;
const CODE_TOP: u32 = 1 << (CODE_BITS - 1);
const CODE_BOT: u32 = CODE_TOP >> SYM_BITS;
const CODE_EXTRA: u32 = (CODE_BITS - 2) % SYM_BITS + 1;
/// Bits of a `decode_uint` value that are range coded; the rest are raw.
const UINT_BITS: u32 = 8;
/// Bits of the raw-bit window.
const WINDOW_SIZE: u32 = 32;
/// Fractional bit resolution of [`RangeDecoder::tell_frac`] (1/8 bit).
pub(crate) const BITRES: u32 = 3;

/// `EC_ILOG`: bits needed to represent `x` (0 for 0).
#[inline]
pub(crate) fn ilog(x: u32) -> i32 {
    (32 - x.leading_zeros()) as i32
}

/// Range decoder over one Opus frame (or a part of it).
#[derive(Clone)]
pub(crate) struct RangeDecoder<'a> {
    buf: &'a [u8],
    /// Usable bytes of `buf` (shrinks when trailing bytes belong to
    /// something else, e.g. a redundant CELT frame).
    storage: u32,
    /// Bytes read from the end (raw bits).
    end_offs: u32,
    end_window: u32,
    nend_bits: u32,
    /// Bits used so far, as `tell` counts them.
    nbits_total: i32,
    /// Bytes read from the front.
    offs: u32,
    rng: u32,
    val: u32,
    ext: u32,
    rem: u32,
}

impl std::fmt::Debug for RangeDecoder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeDecoder")
            .field("storage", &self.storage)
            .field("tell", &self.tell())
            .field("rng", &self.rng)
            .finish()
    }
}

impl<'a> RangeDecoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        let storage = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut d = Self {
            buf,
            storage,
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            nbits_total: (CODE_BITS + 1 - ((CODE_BITS - CODE_EXTRA) / SYM_BITS) * SYM_BITS) as i32,
            offs: 0,
            rng: 1 << CODE_EXTRA,
            val: 0,
            ext: 0,
            rem: 0,
        };
        d.rem = d.read_byte();
        d.val = d.rng - 1 - (d.rem >> (SYM_BITS - CODE_EXTRA));
        d.normalize();
        d
    }

    #[inline]
    fn read_byte(&mut self) -> u32 {
        if self.offs < self.storage {
            let b = self.buf[self.offs as usize];
            self.offs += 1;
            u32::from(b)
        } else {
            0
        }
    }

    #[inline]
    fn read_byte_from_end(&mut self) -> u32 {
        if self.end_offs < self.storage {
            self.end_offs += 1;
            u32::from(self.buf[(self.storage - self.end_offs) as usize])
        } else {
            0
        }
    }

    #[inline]
    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.nbits_total += SYM_BITS as i32;
            self.rng <<= SYM_BITS;
            let mut sym = self.rem;
            self.rem = self.read_byte();
            sym = ((sym << SYM_BITS) | self.rem) >> (SYM_BITS - CODE_EXTRA);
            self.val = ((self.val << SYM_BITS).wrapping_add(SYM_MAX & !sym)) & (CODE_TOP - 1);
        }
    }

    /// `ec_decode`: the cumulative frequency of the next symbol, out of
    /// `ft` (`ft >= 1`). Follow with [`Self::update`].
    #[inline]
    pub fn decode(&mut self, ft: u32) -> u32 {
        let ft = ft.max(1);
        self.ext = self.rng / ft;
        let s = self.val / self.ext.max(1);
        ft - (s + 1).min(ft)
    }

    /// `ec_decode_bin`: [`Self::decode`] with `ft = 1 << bits`.
    #[inline]
    pub fn decode_bin(&mut self, bits: u32) -> u32 {
        self.ext = self.rng >> bits;
        let s = self.val / self.ext.max(1);
        (1u32 << bits) - (s + 1).min(1u32 << bits)
    }

    /// `ec_dec_update`: consume the symbol `[fl, fh)` of `ft`.
    #[inline]
    pub fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let s = self.ext.wrapping_mul(ft.wrapping_sub(fh));
        self.val = self.val.wrapping_sub(s);
        self.rng = if fl > 0 {
            self.ext.wrapping_mul(fh.wrapping_sub(fl))
        } else {
            self.rng.wrapping_sub(s)
        };
        self.normalize();
    }

    /// `ec_dec_bit_logp`: a bit whose probability of being one is
    /// `1 / (1 << logp)`.
    #[inline]
    pub fn decode_bit_logp(&mut self, logp: u32) -> bool {
        let r = self.rng;
        let d = self.val;
        let s = r >> logp;
        let ret = d < s;
        if !ret {
            self.val = d - s;
        }
        self.rng = if ret { s } else { r - s };
        self.normalize();
        ret
    }

    /// `ec_dec_icdf`: a symbol from an inverse CDF table of `1 << ftb`
    /// (the table's last entry must be 0).
    #[inline]
    pub fn decode_icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        let mut s = self.rng;
        let d = self.val;
        let r = s >> ftb;
        let mut ret = 0usize;
        let mut t;
        loop {
            t = s;
            // A well-formed table ends in 0, which stops the loop; a
            // malformed one is treated as if it did.
            let v = icdf.get(ret).copied().unwrap_or(0);
            s = r.wrapping_mul(u32::from(v));
            if d >= s || ret + 1 >= icdf.len() {
                if d < s {
                    s = 0;
                }
                break;
            }
            ret += 1;
        }
        self.val = d - s;
        self.rng = t - s;
        self.normalize();
        ret
    }

    /// `ec_dec_uint`: a uniform integer in `0..ft` (`ft >= 2`; smaller
    /// values return 0 without reading).
    pub fn decode_uint(&mut self, ft: u32) -> u32 {
        if ft <= 1 {
            return 0;
        }
        let ft1 = ft - 1;
        let mut ftb = ilog(ft1) as u32;
        if ftb > UINT_BITS {
            ftb -= UINT_BITS;
            let ftop = (ft1 >> ftb) + 1;
            let s = self.decode(ftop);
            self.update(s, s + 1, ftop);
            let t = (s << ftb) | self.decode_bits(ftb);
            if t <= ft1 {
                return t;
            }
            ft1
        } else {
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            s
        }
    }

    /// `ec_dec_bits`: `bits` (0..=25) raw bits from the end of the buffer.
    pub fn decode_bits(&mut self, bits: u32) -> u32 {
        if bits == 0 {
            return 0;
        }
        let bits = bits.min(25);
        let mut window = self.end_window;
        let mut available = self.nend_bits;
        if available < bits {
            loop {
                window |= self.read_byte_from_end() << available;
                available += SYM_BITS;
                if available > WINDOW_SIZE - SYM_BITS {
                    break;
                }
            }
        }
        let ret = window & ((1u32 << bits) - 1);
        window >>= bits;
        available -= bits;
        self.end_window = window;
        self.nend_bits = available;
        self.nbits_total += bits as i32;
        ret
    }

    /// `ec_tell`: bits used so far, rounded up.
    #[inline]
    pub fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng)
    }

    /// `ec_tell_frac`: bits used so far in 1/8 bits, rounded up.
    pub fn tell_frac(&self) -> u32 {
        const CORRECTION: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];
        let nbits = (self.nbits_total as u32) << BITRES;
        let mut l = ilog(self.rng);
        let r = self.rng >> (l - 16).max(0);
        let mut b = ((r >> 12).wrapping_sub(8) & 7) as usize;
        if r > CORRECTION[b] {
            b += 1;
        }
        l = (l << 3) + b as i32;
        nbits.wrapping_sub(l as u32)
    }

    /// Bytes this decoder may use.
    #[inline]
    pub fn storage(&self) -> u32 {
        self.storage
    }

    /// Give up the last `bytes` bytes (they hold something else, like a
    /// redundant CELT frame).
    pub fn shrink_storage(&mut self, bytes: u32) {
        self.storage = self.storage.saturating_sub(bytes);
    }

    /// Count everything up to `total_bits` as read (a silent CELT frame:
    /// `dec->nbits_total += tell - ec_tell(dec)`).
    pub fn pretend_used(&mut self, total_bits: i32) {
        self.nbits_total += total_bits - self.tell();
    }

    /// The final range state (`OPUS_GET_FINAL_RANGE`), for testing.
    #[inline]
    pub fn rng(&self) -> u32 {
        self.rng
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_decoder_has_used_one_bit() {
        let d = RangeDecoder::new(&[0x55, 0xaa, 0x0f]);
        assert_eq!(d.tell(), 1);
        assert_eq!(d.tell_frac(), 8);
    }

    #[test]
    fn empty_and_garbage_input_never_panic() {
        for buf in [&[][..], &[0xff; 3][..], &[0u8; 40][..]] {
            let mut d = RangeDecoder::new(buf);
            for i in 0..2_000u32 {
                let _ = d.decode_bit_logp(i % 15 + 1);
                let _ = d.decode_icdf(&[200, 100, 0], 8);
                let _ = d.decode_uint(i % 5000 + 2);
                let _ = d.decode_bits(i % 26);
                let ft = i % 300 + 1;
                let s = d.decode(ft);
                d.update(s, s + 1, ft);
                let _ = d.tell_frac();
            }
            assert!(d.tell() > 0);
        }
        // Malformed tables (no terminating zero) do not read out of bounds.
        let mut d = RangeDecoder::new(&[0x00]);
        assert!(d.decode_icdf(&[255, 254], 8) <= 1);
        assert_eq!(d.decode_icdf(&[], 8), 0);
    }

    #[test]
    fn raw_bits_come_from_the_end() {
        let mut d = RangeDecoder::new(&[0, 0, 0b1010_0101]);
        assert_eq!(d.decode_bits(4), 0b0101);
        assert_eq!(d.decode_bits(4), 0b1010);
    }
}
