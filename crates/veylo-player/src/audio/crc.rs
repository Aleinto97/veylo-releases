//! The 16-bit checksum (x^16 + x^15 + x^2 + 1) that AC-3, FLAC and MPEG audio put on their frames.

/// `TABLE[n][b]`: what a byte `b` and `n` zeros after it come to. With all of them eight bytes are
/// done at once: a film's FLAC is a hundred megabytes in three minutes.
static TABLE: [[u16; 256]; 8] = {
    let mut table = [[0; 256]; 8];
    let mut b = 0;
    while b < 256 {
        let mut c = (b as u16) << 8;
        let mut bit = 0;
        while bit < 64 {
            c = c << 1 ^ if c & 0x8000 != 0 { 0x8005 } else { 0 };
            bit += 1;
            if bit % 8 == 0 {
                table[bit / 8 - 1][b] = c;
            }
        }
        b += 1;
    }
    table
};

/// The checksum of `data`, `before` being that of what came before it.
pub(super) fn crc16(before: u16, data: &[u8]) -> u16 {
    let (eights, rest) = data.as_chunks::<8>();
    let c = eights.iter().fold(before, |c, b| {
        let [high, low] = c.to_be_bytes();
        let b = [b[0] ^ high, b[1] ^ low, b[2], b[3], b[4], b[5], b[6], b[7]];
        (0..8).fold(0, |c, i| c ^ TABLE[7 - i][usize::from(b[i])])
    });
    rest.iter()
        .fold(c, |c, b| c << 8 ^ TABLE[0][usize::from((c >> 8) as u8 ^ b)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_one_of_the_standards() {
        assert_eq!(crc16(0, b"123456789"), 0xfee8);
        assert_eq!(crc16(0xffff, b"123456789"), 0xaee7);
        let bit_by_bit = |data: &[u8]| {
            data.iter().fold(0u16, |c, b| {
                (0..8).fold(c ^ u16::from(*b) << 8, |c, _| {
                    c << 1 ^ if c & 0x8000 != 0 { 0x8005 } else { 0 }
                })
            })
        };
        let data: Vec<u8> = (0..100u32).map(|i| ((i * i * 37) >> 3) as u8).collect();
        for n in 0..data.len() {
            assert_eq!(crc16(0, &data[..n]), bit_by_bit(&data[..n]), "{n} bytes");
            let (one, two) = data.split_at(n);
            assert_eq!(
                crc16(crc16(0, one), two),
                bit_by_bit(&data),
                "in two at {n}"
            );
        }
    }
}
