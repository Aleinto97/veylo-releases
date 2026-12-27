//! AES-128-CBC decryption for HLS `#EXT-X-KEY:METHOD=AES-128` segments.
//!
//! A plain FIPS-197 implementation (key expansion, `InvCipher`) with CBC
//! chaining (NIST SP 800-38A) and PKCS#7 unpadding (RFC 5652 §6.3), as
//! RFC 8216 §4.3.2.4 specifies for whole-segment encryption. The S-boxes and
//! GF(2^8) multiplication tables are computed at compile time. No external
//! crates. Keys are never logged or formatted by this module.
//!
//! Decryption has three tiers behind runtime feature detection, all
//! producing bit-identical output:
//!
//! * AArch64 ARMv8 Crypto (`aesd` / `aesimc`), 4 CBC blocks in flight;
//! * x86 / x86_64 AES-NI (`aesdec` / `aesdeclast`), 4 CBC blocks in flight;
//! * a portable software fallback: the equivalent inverse cipher with four
//!   1 KiB inverse T-tables (`TD0..TD3`) over 32-bit columns, 4 blocks
//!   interleaved. In CBC mode the blocks of a ciphertext decrypt
//!   independently (only the final XOR needs the previous ciphertext block),
//!   which is what the interleaving exploits.

use std::fmt;

/// Why a ciphertext could not be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AesError {
    /// The ciphertext is not a whole number of 16-byte blocks.
    Length(usize),
    /// The last block does not end with valid PKCS#7 padding.
    Padding,
}

impl fmt::Display for AesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AesError::Length(n) => write!(f, "{n} bytes is not a multiple of the 16-byte block"),
            AesError::Padding => f.write_str("invalid PKCS#7 padding (wrong key or IV?)"),
        }
    }
}

const BLOCK: usize = 16;
const ROUNDS: usize = 10;

/// Multiplication in GF(2^8) modulo x^8 + x^4 + x^3 + x + 1.
const fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    let mut i = 0;
    while i < 8 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1B;
        }
        b >>= 1;
        i += 1;
    }
    p
}

/// Multiplicative inverse (`a^254`; 0 maps to 0).
const fn ginv(a: u8) -> u8 {
    let mut result = 1u8;
    let mut base = a;
    let mut e = 254u32;
    while e > 0 {
        if e & 1 != 0 {
            result = gmul(result, base);
        }
        base = gmul(base, base);
        e >>= 1;
    }
    if a == 0 {
        0
    } else {
        result
    }
}

const fn make_sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let mut x = 0usize;
    while x < 256 {
        let b = ginv(x as u8);
        s[x] = b ^ b.rotate_left(1) ^ b.rotate_left(2) ^ b.rotate_left(3) ^ b.rotate_left(4) ^ 0x63;
        x += 1;
    }
    s
}

const fn invert(s: &[u8; 256]) -> [u8; 256] {
    let mut inv = [0u8; 256];
    let mut x = 0usize;
    while x < 256 {
        inv[s[x] as usize] = x as u8;
        x += 1;
    }
    inv
}

#[cfg(test)]
const fn mul_table(k: u8) -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut x = 0usize;
    while x < 256 {
        t[x] = gmul(x as u8, k);
        x += 1;
    }
    t
}

const SBOX: [u8; 256] = make_sbox();
const INV_SBOX: [u8; 256] = invert(&SBOX);
#[cfg(test)]
const MUL9: [u8; 256] = mul_table(9);
#[cfg(test)]
const MUL11: [u8; 256] = mul_table(11);
#[cfg(test)]
const MUL13: [u8; 256] = mul_table(13);
#[cfg(test)]
const MUL14: [u8; 256] = mul_table(14);

/// Inverse T-table: the InvSubBytes + InvMixColumns contribution of the byte
/// `x` in row 0 of a column (little-endian column word, row 0 in the low
/// byte).
const fn make_td0() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        let s = INV_SBOX[x];
        t[x] = u32::from_le_bytes([gmul(s, 14), gmul(s, 9), gmul(s, 13), gmul(s, 11)]);
        x += 1;
    }
    t
}

const fn rotate_table(t: &[u32; 256], bits: u32) -> [u32; 256] {
    let mut r = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        r[x] = t[x].rotate_left(bits);
        x += 1;
    }
    r
}

/// The four 1 KiB inverse T-tables (rows 0..=3 of a column).
static TD0: [u32; 256] = make_td0();
static TD1: [u32; 256] = rotate_table(&make_td0(), 8);
static TD2: [u32; 256] = rotate_table(&make_td0(), 16);
static TD3: [u32; 256] = rotate_table(&make_td0(), 24);

/// An expanded AES-128 key (11 round keys).
#[derive(Clone)]
pub struct Aes128 {
    #[cfg_attr(
        not(any(
            target_arch = "aarch64",
            target_arch = "x86",
            target_arch = "x86_64",
            test
        )),
        allow(dead_code)
    )]
    round_keys: [[u8; BLOCK]; ROUNDS + 1],
    /// Equivalent-inverse-cipher key words (little-endian columns): the
    /// round keys, with InvMixColumns applied to rounds 1..=9.
    dec_words: [u32; 4 * (ROUNDS + 1)],
}

impl fmt::Debug for Aes128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Aes128(..)")
    }
}

impl Aes128 {
    /// FIPS-197 §5.2 key expansion.
    pub fn new(key: &[u8; 16]) -> Self {
        let mut w = [[0u8; 4]; 4 * (ROUNDS + 1)];
        for (i, word) in w.iter_mut().take(4).enumerate() {
            word.copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        let mut rcon = 1u8;
        for i in 4..w.len() {
            let mut t = w[i - 1];
            if i % 4 == 0 {
                t.rotate_left(1);
                for b in &mut t {
                    *b = SBOX[*b as usize];
                }
                t[0] ^= rcon;
                rcon = gmul(rcon, 2);
            }
            for k in 0..4 {
                w[i][k] = w[i - 4][k] ^ t[k];
            }
        }
        let mut round_keys = [[0u8; BLOCK]; ROUNDS + 1];
        for (r, rk) in round_keys.iter_mut().enumerate() {
            for c in 0..4 {
                rk[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
            }
        }
        let mut dec_words = [0u32; 4 * (ROUNDS + 1)];
        for (i, word) in dec_words.iter_mut().enumerate() {
            let w = u32::from_le_bytes(w[i]);
            let round = i / 4;
            *word = if round == 0 || round == ROUNDS {
                w
            } else {
                // InvMixColumns of the key word.
                TD0[usize::from(SBOX[(w & 0xFF) as usize])]
                    ^ TD1[usize::from(SBOX[((w >> 8) & 0xFF) as usize])]
                    ^ TD2[usize::from(SBOX[((w >> 16) & 0xFF) as usize])]
                    ^ TD3[usize::from(SBOX[(w >> 24) as usize])]
            };
        }
        Self {
            round_keys,
            dec_words,
        }
    }

    #[cfg(test)]
    fn add_round_key(state: &mut [u8; BLOCK], rk: &[u8; BLOCK]) {
        for (s, k) in state.iter_mut().zip(rk) {
            *s ^= k;
        }
    }

    #[cfg(test)]
    /// FIPS-197 §5.3 `InvCipher` of one block, in place (table based).
    pub fn decrypt_block(&self, state: &mut [u8; BLOCK]) {
        let mut cols = [0u32; 4];
        for (c, ch) in cols.iter_mut().zip(state.chunks_exact(4)) {
            *c = u32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
        }
        let out = self.td_decrypt_cols([cols])[0];
        for (ch, c) in state.chunks_exact_mut(4).zip(out) {
            ch.copy_from_slice(&c.to_le_bytes());
        }
    }

    /// Equivalent inverse cipher over `N` independent blocks at once
    /// (interleaved so the table loads of different blocks overlap).
    #[inline(always)]
    fn td_decrypt_cols<const N: usize>(&self, mut s: [[u32; 4]; N]) -> [[u32; 4]; N] {
        let k = &self.dec_words;
        for st in s.iter_mut() {
            for c in 0..4 {
                st[c] ^= k[4 * ROUNDS + c];
            }
        }
        for round in (1..ROUNDS).rev() {
            let rk = &k[4 * round..4 * round + 4];
            for st in s.iter_mut() {
                let [s0, s1, s2, s3] = *st;
                // InvShiftRows picks row r of column c from column c - r.
                st[0] = TD0[(s0 & 0xFF) as usize]
                    ^ TD1[((s3 >> 8) & 0xFF) as usize]
                    ^ TD2[((s2 >> 16) & 0xFF) as usize]
                    ^ TD3[(s1 >> 24) as usize]
                    ^ rk[0];
                st[1] = TD0[(s1 & 0xFF) as usize]
                    ^ TD1[((s0 >> 8) & 0xFF) as usize]
                    ^ TD2[((s3 >> 16) & 0xFF) as usize]
                    ^ TD3[(s2 >> 24) as usize]
                    ^ rk[1];
                st[2] = TD0[(s2 & 0xFF) as usize]
                    ^ TD1[((s1 >> 8) & 0xFF) as usize]
                    ^ TD2[((s0 >> 16) & 0xFF) as usize]
                    ^ TD3[(s3 >> 24) as usize]
                    ^ rk[2];
                st[3] = TD0[(s3 & 0xFF) as usize]
                    ^ TD1[((s2 >> 8) & 0xFF) as usize]
                    ^ TD2[((s1 >> 16) & 0xFF) as usize]
                    ^ TD3[(s0 >> 24) as usize]
                    ^ rk[3];
            }
        }
        for st in s.iter_mut() {
            let [s0, s1, s2, s3] = *st;
            let inv = |a: u32, b: u32, c: u32, d: u32| -> u32 {
                u32::from(INV_SBOX[(a & 0xFF) as usize])
                    | u32::from(INV_SBOX[((b >> 8) & 0xFF) as usize]) << 8
                    | u32::from(INV_SBOX[((c >> 16) & 0xFF) as usize]) << 16
                    | u32::from(INV_SBOX[(d >> 24) as usize]) << 24
            };
            st[0] = inv(s0, s3, s2, s1) ^ k[0];
            st[1] = inv(s1, s0, s3, s2) ^ k[1];
            st[2] = inv(s2, s1, s0, s3) ^ k[2];
            st[3] = inv(s3, s2, s1, s0) ^ k[3];
        }
        s
    }

    /// Reference byte-wise `InvCipher` (the straight FIPS-197 transcription
    /// the fast paths are checked against).
    #[cfg(test)]
    pub fn decrypt_block_reference(&self, state: &mut [u8; BLOCK]) {
        Self::add_round_key(state, &self.round_keys[ROUNDS]);
        for round in (0..ROUNDS).rev() {
            let old = *state;
            for c in 0..4 {
                for r in 0..4 {
                    state[r + 4 * c] = INV_SBOX[old[r + 4 * ((c + 4 - r) % 4)] as usize];
                }
            }
            Self::add_round_key(state, &self.round_keys[round]);
            if round > 0 {
                for col in state.chunks_exact_mut(4) {
                    let [a0, a1, a2, a3] = [col[0], col[1], col[2], col[3]].map(usize::from);
                    col[0] = MUL14[a0] ^ MUL11[a1] ^ MUL13[a2] ^ MUL9[a3];
                    col[1] = MUL9[a0] ^ MUL14[a1] ^ MUL11[a2] ^ MUL13[a3];
                    col[2] = MUL13[a0] ^ MUL9[a1] ^ MUL14[a2] ^ MUL11[a3];
                    col[3] = MUL11[a0] ^ MUL13[a1] ^ MUL9[a2] ^ MUL14[a3];
                }
            }
        }
    }

    /// FIPS-197 §5.1 `Cipher` of one block, in place (tests build
    /// encrypted segments with it).
    #[cfg(test)]
    pub fn encrypt_block(&self, state: &mut [u8; BLOCK]) {
        Self::add_round_key(state, &self.round_keys[0]);
        for (round, rk) in self.round_keys.iter().enumerate().skip(1) {
            let old = *state;
            for c in 0..4 {
                for r in 0..4 {
                    state[r + 4 * c] = SBOX[old[r + 4 * ((c + r) % 4)] as usize];
                }
            }
            if round < ROUNDS {
                for col in state.chunks_exact_mut(4) {
                    let [a0, a1, a2, a3] = [col[0], col[1], col[2], col[3]];
                    col[0] = gmul(a0, 2) ^ gmul(a1, 3) ^ a2 ^ a3;
                    col[1] = a0 ^ gmul(a1, 2) ^ gmul(a2, 3) ^ a3;
                    col[2] = a0 ^ a1 ^ gmul(a2, 2) ^ gmul(a3, 3);
                    col[3] = gmul(a0, 3) ^ a1 ^ a2 ^ gmul(a3, 2);
                }
            }
            Self::add_round_key(state, rk);
        }
    }
}

/// Which implementation decrypts the blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Portable inverse T-tables.
    Table,
    /// ARMv8 Crypto extensions.
    #[cfg(target_arch = "aarch64")]
    ArmCrypto,
    /// x86 AES-NI.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    AesNi,
}

/// The fastest tier this CPU supports (detection is cached by `std`).
fn best_tier() -> Tier {
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("aes") {
            return Tier::ArmCrypto;
        }
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("aes") && std::arch::is_x86_feature_detected!("sse2")
        {
            return Tier::AesNi;
        }
    }
    Tier::Table
}

/// CBC-decrypts whole blocks in place (no unpadding).
pub fn cbc_decrypt_blocks(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) -> Result<(), AesError> {
    cbc_decrypt_blocks_with(best_tier(), key, iv, data)
}

fn cbc_decrypt_blocks_with(
    tier: Tier,
    key: &[u8; 16],
    iv: &[u8; 16],
    data: &mut [u8],
) -> Result<(), AesError> {
    if !data.len().is_multiple_of(BLOCK) {
        return Err(AesError::Length(data.len()));
    }
    if data.is_empty() {
        return Ok(());
    }
    let aes = Aes128::new(key);
    match tier {
        Tier::Table => cbc_decrypt_table(&aes, iv, data),
        #[cfg(target_arch = "aarch64")]
        // SAFETY: `Tier::ArmCrypto` is only chosen after the `aes` feature was detected
        // (or by tests that check it first).
        Tier::ArmCrypto => unsafe { arm::cbc_decrypt(&aes, iv, data) },
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        // SAFETY: `Tier::AesNi` is only chosen after `aes` + `sse2` were detected
        // (or by tests that check them first).
        Tier::AesNi => unsafe { x86::cbc_decrypt(&aes, iv, data) },
    }
    Ok(())
}

/// Software tier: 4 blocks per step with the inverse T-tables.
fn cbc_decrypt_table(aes: &Aes128, iv: &[u8; 16], data: &mut [u8]) {
    #[inline(always)]
    fn load(b: &[u8]) -> [u32; 4] {
        [
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        ]
    }
    #[inline(always)]
    fn store(b: &mut [u8], w: [u32; 4]) {
        for (dst, v) in b.chunks_exact_mut(4).zip(w) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
    let mut prev = load(iv);
    let mut quads = data.chunks_exact_mut(4 * BLOCK);
    for quad in quads.by_ref() {
        let c = [
            load(&quad[..16]),
            load(&quad[16..32]),
            load(&quad[32..48]),
            load(&quad[48..]),
        ];
        let mut p = aes.td_decrypt_cols(c);
        let chain = [prev, c[0], c[1], c[2]];
        for (i, blk) in p.iter_mut().enumerate() {
            for (w, x) in blk.iter_mut().zip(chain[i]) {
                *w ^= x;
            }
            store(&mut quad[16 * i..16 * i + 16], *blk);
        }
        prev = c[3];
    }
    for chunk in quads.into_remainder().chunks_exact_mut(BLOCK) {
        let c = load(chunk);
        let mut p = aes.td_decrypt_cols([c])[0];
        for (w, x) in p.iter_mut().zip(prev) {
            *w ^= x;
        }
        store(chunk, p);
        prev = c;
    }
}

#[cfg(target_arch = "aarch64")]
mod arm {
    use super::{Aes128, BLOCK, ROUNDS};
    use std::arch::aarch64::*;

    /// # Safety
    /// The CPU must support the ARMv8 `aes` extension; `data` is a whole
    /// number of blocks.
    #[target_feature(enable = "aes")]
    pub unsafe fn cbc_decrypt(aes: &Aes128, iv: &[u8; 16], data: &mut [u8]) {
        // Equivalent inverse cipher keys: `aesd` XORs the key before the
        // inverse rounds, so rounds 1..=9 take InvMixColumns(rk).
        let mut dk = [vdupq_n_u8(0); ROUNDS + 1];
        for (r, k) in dk.iter_mut().enumerate() {
            let rk = vld1q_u8(aes.round_keys[r].as_ptr());
            *k = if r == 0 || r == ROUNDS {
                rk
            } else {
                vaesimcq_u8(rk)
            };
        }
        let last = dk[0];
        #[target_feature(enable = "aes")]
        #[inline]
        unsafe fn one(
            dk: &[uint8x16_t; ROUNDS + 1],
            last: uint8x16_t,
            c: uint8x16_t,
        ) -> uint8x16_t {
            let mut s = vaesdq_u8(c, dk[ROUNDS]);
            for r in (1..ROUNDS).rev() {
                s = vaesimcq_u8(s);
                s = vaesdq_u8(s, dk[r]);
            }
            veorq_u8(s, last)
        }
        let mut prev = vld1q_u8(iv.as_ptr());
        let mut p = data.as_mut_ptr();
        let mut left = data.len() / BLOCK;
        while left >= 4 {
            let c0 = vld1q_u8(p);
            let c1 = vld1q_u8(p.add(16));
            let c2 = vld1q_u8(p.add(32));
            let c3 = vld1q_u8(p.add(48));
            let (mut s0, mut s1, mut s2, mut s3) = (
                vaesdq_u8(c0, dk[ROUNDS]),
                vaesdq_u8(c1, dk[ROUNDS]),
                vaesdq_u8(c2, dk[ROUNDS]),
                vaesdq_u8(c3, dk[ROUNDS]),
            );
            for r in (1..ROUNDS).rev() {
                let k = dk[r];
                s0 = vaesdq_u8(vaesimcq_u8(s0), k);
                s1 = vaesdq_u8(vaesimcq_u8(s1), k);
                s2 = vaesdq_u8(vaesimcq_u8(s2), k);
                s3 = vaesdq_u8(vaesimcq_u8(s3), k);
            }
            // Final AddRoundKey(rk0) folded with the CBC XOR of the
            // previous ciphertext block.
            vst1q_u8(p, veorq_u8(veorq_u8(s0, last), prev));
            vst1q_u8(p.add(16), veorq_u8(veorq_u8(s1, last), c0));
            vst1q_u8(p.add(32), veorq_u8(veorq_u8(s2, last), c1));
            vst1q_u8(p.add(48), veorq_u8(veorq_u8(s3, last), c2));
            prev = c3;
            p = p.add(4 * BLOCK);
            left -= 4;
        }
        while left > 0 {
            let c = vld1q_u8(p);
            vst1q_u8(p, veorq_u8(one(&dk, last, c), prev));
            prev = c;
            p = p.add(BLOCK);
            left -= 1;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86 {
    use super::{Aes128, BLOCK, ROUNDS};
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    /// # Safety
    /// The CPU must support `aes` and `sse2`; `data` is a whole number of
    /// blocks.
    #[target_feature(enable = "aes,sse2")]
    pub unsafe fn cbc_decrypt(aes: &Aes128, iv: &[u8; 16], data: &mut [u8]) {
        // Equivalent inverse cipher keys: InvMixColumns(rk) for rounds 1..=9.
        let mut dk = [_mm_setzero_si128(); ROUNDS + 1];
        for (r, k) in dk.iter_mut().enumerate() {
            let rk = _mm_loadu_si128(aes.round_keys[r].as_ptr().cast());
            *k = if r == 0 || r == ROUNDS {
                rk
            } else {
                _mm_aesimc_si128(rk)
            };
        }
        let mut prev = _mm_loadu_si128(iv.as_ptr().cast());
        let mut p = data.as_mut_ptr();
        let mut left = data.len() / BLOCK;
        while left >= 4 {
            let c0 = _mm_loadu_si128(p.cast());
            let c1 = _mm_loadu_si128(p.add(16).cast());
            let c2 = _mm_loadu_si128(p.add(32).cast());
            let c3 = _mm_loadu_si128(p.add(48).cast());
            let k = dk[ROUNDS];
            let (mut s0, mut s1, mut s2, mut s3) = (
                _mm_xor_si128(c0, k),
                _mm_xor_si128(c1, k),
                _mm_xor_si128(c2, k),
                _mm_xor_si128(c3, k),
            );
            for r in (1..ROUNDS).rev() {
                let k = dk[r];
                s0 = _mm_aesdec_si128(s0, k);
                s1 = _mm_aesdec_si128(s1, k);
                s2 = _mm_aesdec_si128(s2, k);
                s3 = _mm_aesdec_si128(s3, k);
            }
            let k = dk[0];
            s0 = _mm_aesdeclast_si128(s0, k);
            s1 = _mm_aesdeclast_si128(s1, k);
            s2 = _mm_aesdeclast_si128(s2, k);
            s3 = _mm_aesdeclast_si128(s3, k);
            _mm_storeu_si128(p.cast(), _mm_xor_si128(s0, prev));
            _mm_storeu_si128(p.add(16).cast(), _mm_xor_si128(s1, c0));
            _mm_storeu_si128(p.add(32).cast(), _mm_xor_si128(s2, c1));
            _mm_storeu_si128(p.add(48).cast(), _mm_xor_si128(s3, c2));
            prev = c3;
            p = p.add(4 * BLOCK);
            left -= 4;
        }
        while left > 0 {
            let c = _mm_loadu_si128(p.cast());
            let mut s = _mm_xor_si128(c, dk[ROUNDS]);
            for r in (1..ROUNDS).rev() {
                s = _mm_aesdec_si128(s, dk[r]);
            }
            s = _mm_aesdeclast_si128(s, dk[0]);
            _mm_storeu_si128(p.cast(), _mm_xor_si128(s, prev));
            prev = c;
            p = p.add(BLOCK);
            left -= 1;
        }
    }
}

/// Length of `data` without its PKCS#7 padding.
pub fn pkcs7_unpadded_len(data: &[u8]) -> Result<usize, AesError> {
    let &n = data.last().ok_or(AesError::Padding)?;
    let n = usize::from(n);
    if n == 0 || n > BLOCK || n > data.len() {
        return Err(AesError::Padding);
    }
    if data[data.len() - n..].iter().any(|&b| usize::from(b) != n) {
        return Err(AesError::Padding);
    }
    Ok(data.len() - n)
}

/// AES-128-CBC decryption with PKCS#7 unpadding, reusing `data`'s buffer.
#[cfg(test)]
pub fn cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], mut data: Vec<u8>) -> Result<Vec<u8>, AesError> {
    cbc_decrypt_blocks(key, iv, &mut data)?;
    let len = pkcs7_unpadded_len(&data)?;
    data.truncate(len);
    Ok(data)
}

/// Whether `data` begins like a segment: MPEG-TS, a box of an MP4, a tag, or
/// frames of sound. (Its key was the right one then.)
fn looks_like_a_segment(data: &[u8]) -> bool {
    let ts = data.first() == Some(&0x47) && data.get(188).is_none_or(|b| *b == 0x47);
    let boxes: [&[u8; 4]; 7] = [
        b"ftyp", b"styp", b"moov", b"moof", b"sidx", b"emsg", b"prft",
    ];
    let mp4 = data
        .get(4..8)
        .is_some_and(|t| boxes.iter().any(|b| t == *b));
    let sound = data.starts_with(b"ID3")
        || data.starts_with(&[0x0B, 0x77])
        || data.first() == Some(&0xFF) && data.get(1).is_some_and(|b| b & 0xE0 == 0xE0);
    ts || mp4 || sound || data.starts_with(b"WEBVTT")
}

/// [`cbc_decrypt`] of a segment, which some programs do not pad: transport
/// packets often fill the last block anyway.
pub fn cbc_decrypt_segment(
    key: &[u8; 16],
    iv: &[u8; 16],
    mut data: Vec<u8>,
) -> Result<Vec<u8>, AesError> {
    cbc_decrypt_blocks(key, iv, &mut data)?;
    match pkcs7_unpadded_len(&data) {
        Ok(len) => data.truncate(len),
        Err(_) if looks_like_a_segment(&data) => {}
        Err(e) => return Err(e),
    }
    Ok(data)
}

/// AES-128-CBC encryption with PKCS#7 padding (for tests).
#[cfg(test)]
pub fn cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let aes = Aes128::new(key);
    let pad = BLOCK - data.len() % BLOCK;
    let mut out = data.to_vec();
    out.extend(std::iter::repeat_n(pad as u8, pad));
    let mut prev = *iv;
    for chunk in out.chunks_exact_mut(BLOCK) {
        let mut block = [0u8; BLOCK];
        for ((b, c), p) in block.iter_mut().zip(chunk.iter()).zip(&prev) {
            *b = c ^ p;
        }
        aes.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev = block;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn arr(s: &str) -> [u8; 16] {
        hex(s).try_into().unwrap()
    }

    #[test]
    fn sbox_known_entries() {
        assert_eq!(SBOX[0x00], 0x63);
        assert_eq!(SBOX[0x01], 0x7C);
        assert_eq!(SBOX[0x53], 0xED);
        assert_eq!(SBOX[0xFF], 0x16);
        assert_eq!(INV_SBOX[0x63], 0x00);
        assert_eq!(INV_SBOX[0xED], 0x53);
    }

    #[test]
    fn fips197_key_expansion() {
        // FIPS-197 Appendix A.1: w[40..44].
        let aes = Aes128::new(&arr("2b7e151628aed2a6abf7158809cf4f3c"));
        assert_eq!(
            aes.round_keys[10].to_vec(),
            hex("d014f9a8 c9ee2589 e13f0cc8 b6630ca6")
        );
        assert_eq!(
            aes.round_keys[1].to_vec(),
            hex("a0fafe17 88542cb1 23a33939 2a6c7605")
        );
    }

    #[test]
    fn fips197_block_vectors() {
        // Appendix B and Appendix C.1.
        for (key, plain, cipher) in [
            (
                "2b7e151628aed2a6abf7158809cf4f3c",
                "3243f6a8885a308d313198a2e0370734",
                "3925841d02dc09fbdc118597196a0b32",
            ),
            (
                "000102030405060708090a0b0c0d0e0f",
                "00112233445566778899aabbccddeeff",
                "69c4e0d86a7b0430d8cdb78070b4c55a",
            ),
        ] {
            let aes = Aes128::new(&arr(key));
            let mut b = arr(cipher);
            aes.decrypt_block(&mut b);
            assert_eq!(b, arr(plain), "decrypt {cipher}");
            aes.encrypt_block(&mut b);
            assert_eq!(b, arr(cipher), "encrypt {plain}");
        }
    }

    #[test]
    fn sp800_38a_cbc_aes128_decrypt() {
        // NIST SP 800-38A F.2.2 CBC-AES128.Decrypt.
        let key = arr("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = arr("000102030405060708090a0b0c0d0e0f");
        let mut data = hex(
            "7649abac8119b246cee98e9b12e9197d 5086cb9b507219ee95db113a917678b2
             73bed6b8e3c1743b7116e69e22229516 3ff1caa1681fac09120eca307586e1a7",
        );
        cbc_decrypt_blocks(&key, &iv, &mut data).unwrap();
        assert_eq!(
            data,
            hex(
                "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
                 30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710"
            )
        );
        let mut odd = vec![0u8; 17];
        assert_eq!(
            cbc_decrypt_blocks(&key, &iv, &mut odd),
            Err(AesError::Length(17))
        );
    }

    #[test]
    fn pkcs7_unpadding_edge_cases() {
        let mut full = vec![7u8; 16];
        full[15] = 16;
        assert_eq!(pkcs7_unpadded_len(&full), Err(AesError::Padding));
        assert_eq!(
            pkcs7_unpadded_len(&[16u8; 16]),
            Ok(0),
            "whole padding block"
        );
        assert_eq!(pkcs7_unpadded_len(&[9, 9, 9, 1]), Ok(3));
        assert_eq!(pkcs7_unpadded_len(&[1, 2, 3, 3, 3]), Ok(2));
        assert_eq!(pkcs7_unpadded_len(&[1, 2, 2, 3, 3]), Err(AesError::Padding));
        assert_eq!(pkcs7_unpadded_len(&[0]), Err(AesError::Padding), "zero");
        assert_eq!(
            pkcs7_unpadded_len(&[17u8; 32]),
            Err(AesError::Padding),
            "> block"
        );
        assert_eq!(
            pkcs7_unpadded_len(&[3, 3]),
            Err(AesError::Padding),
            "> data"
        );
        assert_eq!(pkcs7_unpadded_len(&[]), Err(AesError::Padding));
    }

    #[test]
    fn cbc_roundtrip_all_lengths() {
        let key = arr("000102030405060708090a0b0c0d0e0f");
        let iv = arr("0f0e0d0c0b0a09080706050403020100");
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 1000] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let enc = cbc_encrypt(&key, &iv, &plain);
            assert_eq!(enc.len(), (len / 16 + 1) * 16);
            assert_eq!(cbc_decrypt(&key, &iv, enc.clone()).unwrap(), plain, "{len}");
            // A wrong key fails the padding check (almost surely).
            let mut wrong = key;
            wrong[0] ^= 1;
            if len == 1000 {
                assert_eq!(cbc_decrypt(&wrong, &iv, enc), Err(AesError::Padding));
            }
        }
    }

    /// Tiers this CPU can run (the table tier always).
    fn tiers() -> Vec<Tier> {
        let mut v = vec![Tier::Table];
        let best = best_tier();
        if best != Tier::Table {
            v.push(best);
        }
        v
    }

    /// Deterministic pseudo-random bytes.
    fn noise(len: usize, mut seed: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) as u8
            })
            .collect()
    }

    #[test]
    fn table_block_matches_reference_inverse_cipher() {
        for k in 0..32u64 {
            let key: [u8; 16] = noise(16, k).try_into().unwrap();
            let aes = Aes128::new(&key);
            for b in 0..32u64 {
                let blk: [u8; 16] = noise(16, 1000 * k + b).try_into().unwrap();
                let (mut fast, mut slow) = (blk, blk);
                aes.decrypt_block(&mut fast);
                aes.decrypt_block_reference(&mut slow);
                assert_eq!(fast, slow);
            }
        }
    }

    #[test]
    fn every_tier_matches_sp800_38a() {
        let key = arr("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = arr("000102030405060708090a0b0c0d0e0f");
        let cipher = hex(
            "7649abac8119b246cee98e9b12e9197d 5086cb9b507219ee95db113a917678b2
             73bed6b8e3c1743b7116e69e22229516 3ff1caa1681fac09120eca307586e1a7",
        );
        let plain = hex(
            "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
             30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710",
        );
        for tier in tiers() {
            let mut data = cipher.clone();
            cbc_decrypt_blocks_with(tier, &key, &iv, &mut data).unwrap();
            assert_eq!(data, plain, "{tier:?}");
            // One block at a time (the single-block tails).
            for n in 1..=4 {
                let mut part = cipher[..16 * n].to_vec();
                cbc_decrypt_blocks_with(tier, &key, &iv, &mut part).unwrap();
                assert_eq!(part, plain[..16 * n], "{tier:?} {n} blocks");
            }
        }
    }

    #[test]
    fn tiers_agree_on_aligned_and_unaligned_buffers() {
        let key: [u8; 16] = noise(16, 77).try_into().unwrap();
        let iv: [u8; 16] = noise(16, 78).try_into().unwrap();
        // Lengths around the 4-block step and multi-KiB runs.
        let mut lens: Vec<usize> = (0..=17).collect();
        lens.extend([63, 64, 65, 255, 256, 257, 1024, 4099]);
        for blocks in lens {
            let plain = noise(blocks * 16, blocks as u64 + 5);
            // Encrypt with the independent reference encryptor (no padding).
            let aes = Aes128::new(&key);
            let mut enc = plain.clone();
            let mut prev = iv;
            for chunk in enc.chunks_exact_mut(16) {
                let mut b = [0u8; 16];
                for ((o, c), p) in b.iter_mut().zip(chunk.iter()).zip(&prev) {
                    *o = c ^ p;
                }
                aes.encrypt_block(&mut b);
                chunk.copy_from_slice(&b);
                prev = b;
            }
            for offset in 0..4 {
                for tier in tiers() {
                    // `offset` bytes of slack in front: misaligned data pointer.
                    let mut backing = vec![0xA5u8; offset + enc.len()];
                    backing[offset..].copy_from_slice(&enc);
                    cbc_decrypt_blocks_with(tier, &key, &iv, &mut backing[offset..]).unwrap();
                    assert_eq!(
                        &backing[offset..],
                        &plain[..],
                        "{tier:?} {blocks} blocks +{offset}"
                    );
                    assert!(backing[..offset].iter().all(|&b| b == 0xA5), "front guard");
                }
            }
        }
    }

    #[test]
    fn hardware_tier_equals_table_tier_on_a_large_buffer() {
        let key: [u8; 16] = noise(16, 9).try_into().unwrap();
        let iv: [u8; 16] = noise(16, 10).try_into().unwrap();
        let cipher = noise(256 * 1024, 11);
        let mut a = cipher.clone();
        let mut b = cipher;
        cbc_decrypt_blocks_with(Tier::Table, &key, &iv, &mut a).unwrap();
        cbc_decrypt_blocks_with(best_tier(), &key, &iv, &mut b).unwrap();
        assert_eq!(a, b);
    }
}
