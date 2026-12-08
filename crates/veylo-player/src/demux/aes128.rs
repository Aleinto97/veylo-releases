//! AES-128-CBC decryption for HLS `#EXT-X-KEY:METHOD=AES-128` segments.
//!
//! A plain FIPS-197 implementation (key expansion, `InvCipher`) with CBC
//! chaining (NIST SP 800-38A) and PKCS#7 unpadding (RFC 5652 §6.3), as
//! RFC 8216 §4.3.2.4 specifies for whole-segment encryption. The S-boxes and
//! GF(2^8) multiplication tables are computed at compile time. No external
//! crates. Keys are never logged or formatted by this module.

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
const MUL9: [u8; 256] = mul_table(9);
const MUL11: [u8; 256] = mul_table(11);
const MUL13: [u8; 256] = mul_table(13);
const MUL14: [u8; 256] = mul_table(14);

/// An expanded AES-128 key (11 round keys).
#[derive(Clone)]
pub struct Aes128 {
    round_keys: [[u8; BLOCK]; ROUNDS + 1],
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
        Self { round_keys }
    }

    fn add_round_key(state: &mut [u8; BLOCK], rk: &[u8; BLOCK]) {
        for (s, k) in state.iter_mut().zip(rk) {
            *s ^= k;
        }
    }

    /// FIPS-197 §5.3 `InvCipher` of one block, in place.
    pub fn decrypt_block(&self, state: &mut [u8; BLOCK]) {
        Self::add_round_key(state, &self.round_keys[ROUNDS]);
        for round in (0..ROUNDS).rev() {
            // InvShiftRows + InvSubBytes. State byte (row r, column c) is at r + 4c.
            let old = *state;
            for c in 0..4 {
                for r in 0..4 {
                    state[r + 4 * c] = INV_SBOX[old[r + 4 * ((c + 4 - r) % 4)] as usize];
                }
            }
            Self::add_round_key(state, &self.round_keys[round]);
            if round > 0 {
                // InvMixColumns.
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

/// CBC-decrypts whole blocks in place (no unpadding).
pub fn cbc_decrypt_blocks(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) -> Result<(), AesError> {
    if data.len() % BLOCK != 0 {
        return Err(AesError::Length(data.len()));
    }
    let aes = Aes128::new(key);
    let mut prev = *iv;
    for chunk in data.chunks_exact_mut(BLOCK) {
        let mut block = [0u8; BLOCK];
        block.copy_from_slice(chunk);
        let cipher = block;
        aes.decrypt_block(&mut block);
        for (b, p) in block.iter_mut().zip(&prev) {
            *b ^= p;
        }
        chunk.copy_from_slice(&block);
        prev = cipher;
    }
    Ok(())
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
pub fn cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], mut data: Vec<u8>) -> Result<Vec<u8>, AesError> {
    cbc_decrypt_blocks(key, iv, &mut data)?;
    let len = pkcs7_unpadded_len(&data)?;
    data.truncate(len);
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
}
