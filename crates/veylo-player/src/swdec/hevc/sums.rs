//! Whether pictures are the right ones, by the sums many streams bring of their own (D.3.20): all
//! public test streams do, and whoever makes one can ask for them.

use super::super::bands::Sample;
use crate::bitstream::rbsp_from_ebsp;

/// The sums of the planes of a picture, as its stream tells them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Sums {
    kind: u8,
    planes: Vec<Vec<u8>>,
}

/// Those in a suffix SEI unit, without its header.
pub(super) fn told(ebsp: &[u8], planes: usize) -> Option<Sums> {
    let rbsp = rbsp_from_ebsp(ebsp);
    let mut at = 0;
    let mut number = || {
        let mut v = 0usize;
        loop {
            let byte = *rbsp.get(at)?;
            at += 1;
            v += usize::from(byte);
            if byte != 255 {
                return Some((v, at));
            }
        }
    };
    let (kind, _) = number()?;
    let (size, start) = number()?;
    let body = rbsp.get(start..start + size)?;
    let (method, sums) = body.split_first().filter(|_| kind == 132)?;
    let each = match method {
        0 => 16,
        1 => 2,
        _ => 4,
    };
    let planes: Vec<Vec<u8>> = sums
        .chunks_exact(each)
        .take(planes)
        .map(Vec::from)
        .collect();
    Some(Sums {
        kind: *method,
        planes,
    })
}

/// The sums of the same kind of what was made: `line` gives a line of a plane.
pub(super) fn made<'a, S: Sample>(
    of: &Sums,
    sizes: &[(usize, u32)],
    line: impl Fn(usize, usize) -> &'a [S],
) -> Sums {
    let plane = |c: usize, high: usize, depth: u32| -> Vec<u8> {
        let mut bytes = Vec::new();
        for y in 0..high {
            for v in line(c, y) {
                bytes.push(v.get() as u8);
                if depth > 8 {
                    bytes.push((v.get() >> 8) as u8);
                }
            }
        }
        match of.kind {
            0 => md5(&bytes).to_vec(),
            1 => crc(&bytes).to_be_bytes().to_vec(),
            _ => {
                let each = if depth > 8 { 2 } else { 1 };
                checksum(&bytes, line(c, 0).len() * each, each)
                    .to_be_bytes()
                    .to_vec()
            }
        }
    };
    let planes = sizes.iter().enumerate();
    Sums {
        kind: of.kind,
        planes: planes
            .map(|(c, (high, depth))| plane(c, *high, *depth))
            .collect(),
    }
}

fn crc(bytes: &[u8]) -> u16 {
    bytes.iter().chain(&[0, 0]).fold(0xffff, |crc, byte| {
        (0..8).rev().fold(crc, |crc: u16, bit| {
            let turned = (crc << 1) | u16::from(byte >> bit & 1);
            turned ^ (crc >> 15) * 0x1021
        })
    })
}
fn checksum(bytes: &[u8], stride: usize, each: usize) -> u32 {
    let mut sum = 0u32;
    for (y, line) in bytes.chunks_exact(stride).enumerate() {
        for (x, v) in line.chunks_exact(each).enumerate() {
            let mask = (x ^ y ^ (x >> 8) ^ (y >> 8)) as u8;
            sum = v
                .iter()
                .fold(sum, |sum, v| sum.wrapping_add(u32::from(v ^ mask)));
        }
    }
    sum
}
/// RFC 1321. (It guards nothing here: it only tells one picture from another.)
fn md5(bytes: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let sines: [u32; 64] =
        std::array::from_fn(|i| (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32);
    let mut all = bytes.to_vec();
    all.push(0x80);
    all.resize(all.len().next_multiple_of(64), 0);
    if bytes.len() % 64 > 55 {
        all.resize(all.len() + 64, 0);
    }
    let end = all.len();
    all[end - 8..].copy_from_slice(&(bytes.len() as u64 * 8).to_le_bytes());
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in all.as_chunks::<64>().0 {
        let words: Vec<u32> = block
            .as_chunks::<4>()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(sines[i])
                .wrapping_add(words[g]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4]));
        }
        for (state, v) in state.iter_mut().zip([a, b, c, d]) {
            *state = state.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    for (out, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *out = v.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_are_those_of_the_standards() {
        let hex = |sum: [u8; 16]| sum.map(|b| format!("{b:02x}")).concat();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hex(md5(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        let digits = "1234567890".repeat(8);
        assert_eq!(
            hex(md5(digits.as_bytes())),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
        assert_eq!(checksum(&[1, 2, 3, 4], 2, 1), 1 + 3 + 2 + 4);
    }
}
