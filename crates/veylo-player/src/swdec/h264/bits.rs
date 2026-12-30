//! The bits of a slice, and the coefficients written in variable-length codes (9.2).

use super::tables::*;
use std::sync::OnceLock;

/// What a slice says cannot be.
#[derive(Debug)]
pub(super) struct Damaged;
pub(super) type Done<T = ()> = Result<T, Damaged>;

pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    /// Where the data ends: before the last 1 and the zeros after it.
    end: usize,
}
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        let last = data.iter().rposition(|b| *b != 0);
        let end = last.map_or(0, |i| i * 8 + 7 - data[i].trailing_zeros() as usize);
        Self { data, pos, end }
    }
    pub fn data(&self) -> &'a [u8] {
        self.data
    }
    pub fn more(&self) -> bool {
        self.pos < self.end
    }
    fn peek(&self) -> u32 {
        let at = self.pos >> 3;
        let bytes = match self.data.get(at..at + 5) {
            Some(b) => b.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b)),
            None => (0..5).fold(0, |v, i| {
                (v << 8) | u64::from(self.data.get(at + i).copied().unwrap_or(0))
            }),
        };
        (bytes >> (8 - (self.pos & 7))) as u32
    }
    /// The next `n` bits, 25 at most.
    pub fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek() >> (32 - n);
        self.pos += n as usize;
        v
    }
    pub fn flag(&mut self) -> bool {
        self.read(1) == 1
    }
    pub fn ue(&mut self) -> Done<u32> {
        let zeros = self.peek().leading_zeros();
        if zeros > 24 || self.pos > self.end {
            return Err(Damaged);
        }
        self.pos += zeros as usize;
        Ok(self.read(zeros + 1) - 1)
    }
    pub fn se(&mut self) -> Done<i32> {
        let v = self.ue()? as i32;
        Ok(if v & 1 == 1 { (v + 1) >> 1 } else { -(v >> 1) })
    }
    /// On to the next whole byte, whose place it gives.
    pub fn byte(&mut self) -> usize {
        self.pos = (self.pos + 7) & !7;
        self.pos >> 3
    }
    pub fn go_to_byte(&mut self, at: usize) {
        self.pos = at * 8;
    }
}

/// A prefix code of at most 16 bits, by its first eight and then by the rest.
struct Code {
    /// Length and value; no length: no such code; 255: on with the table `value`.
    first: [(u8, u8); 256],
    rest: Vec<[(u8, u8); 256]>,
}
impl Code {
    fn new(codes: impl Iterator<Item = (u8, u16, u8)>) -> Self {
        let mut c = Self {
            first: [(0, 0); 256],
            rest: vec![],
        };
        for (length, code, value) in codes {
            let (table, code, more) = if length <= 8 {
                (&mut c.first, code, 8 - length)
            } else {
                let prefix = usize::from(code >> (length - 8));
                if c.first[prefix].0 != 255 {
                    c.first[prefix] = (255, c.rest.len() as u8);
                    c.rest.push([(0, 0); 256]);
                }
                let at = usize::from(c.first[prefix].1);
                (
                    &mut c.rest[at],
                    code & ((1 << (length - 8)) - 1),
                    16 - length,
                )
            };
            let from = usize::from(code) << more;
            table[from..from + (1 << more)].fill((length, value));
        }
        c
    }
    #[inline]
    fn read(&self, bits: &mut Bits) -> Done<u8> {
        let next = bits.peek();
        let (mut length, mut value) = self.first[(next >> 24) as usize];
        if length == 255 {
            (length, value) = self.rest[usize::from(value)][(next >> 16 & 255) as usize];
        }
        bits.pos += usize::from(length);
        if length == 0 || bits.pos > bits.end {
            return Err(Damaged);
        }
        Ok(value)
    }
}

struct Codes {
    count: [Code; 5],
    zeros: Vec<Code>,
    /// Of the averages of chroma, where there are four of them, and where there are eight.
    zeros_of_chroma: [Vec<Code>; 2],
    run: Vec<Code>,
}
fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        let plain = |t: &[&[(u8, u16)]]| {
            t.iter()
                .map(|list| {
                    let list = list.iter().enumerate();
                    Code::new(list.map(|(i, &(length, code))| (length, code, i as u8)))
                })
                .collect()
        };
        Codes {
            count: [
                Code::new(COEFF_TOKEN_0.iter().copied()),
                Code::new(COEFF_TOKEN_2.iter().copied()),
                Code::new(COEFF_TOKEN_4.iter().copied()),
                Code::new(COEFF_TOKEN_CHROMA_DC_420.iter().copied()),
                Code::new(COEFF_TOKEN_CHROMA_DC_422.iter().copied()),
            ],
            zeros: plain(&TOTAL_ZEROS_4X4),
            zeros_of_chroma: [
                plain(&TOTAL_ZEROS_CHROMA_DC_420),
                plain(&TOTAL_ZEROS_CHROMA_DC_422),
            ],
            run: plain(&RUN_BEFORE),
        }
    })
}

/// One block of at most `most` levels, in scanning order, and how many are not 0. `near`: how many
/// its neighbours have on average; none for the chroma averages.
pub(super) fn levels(
    bits: &mut Bits,
    near: Option<u8>,
    most: usize,
    out: &mut [i32; 16],
) -> Done<u8> {
    let codes = codes();
    let token = match near {
        Some(8..) => match bits.read(6) {
            3 => 0,
            v => (((v >> 2) + 1) * 4 + (v & 3)) as u8,
        },
        Some(4..) => codes.count[2].read(bits)?,
        Some(2..) => codes.count[1].read(bits)?,
        Some(_) => codes.count[0].read(bits)?,
        None => codes.count[3 + usize::from(most == 8)].read(bits)?,
    };
    let (count, ones) = (usize::from(token >> 2), usize::from(token & 3));
    *out = [0; 16];
    if count == 0 {
        return Ok(0);
    }
    if count > most || ones > count {
        return Err(Damaged);
    }
    let mut value = [0i32; 16];
    for v in &mut value[..ones] {
        *v = if bits.flag() { -1 } else { 1 };
    }
    let mut suffix = u32::from(count > 10 && ones < 3);
    for (i, value) in value[..count].iter_mut().enumerate().skip(ones) {
        let prefix = bits.peek().leading_zeros();
        if prefix > 24 || bits.pos > bits.end {
            return Err(Damaged);
        }
        bits.pos += prefix as usize + 1;
        let size = match prefix {
            14 if suffix == 0 => 4,
            15.. => prefix - 3,
            _ => suffix,
        };
        let mut code = (prefix.min(15) << suffix) as i32 + bits.read(size) as i32;
        if prefix >= 15 && suffix == 0 {
            code += 15;
        }
        if prefix >= 16 {
            code += (1 << (prefix - 3)) - 4096;
        }
        if i == ones && ones < 3 {
            code += 2;
        }
        *value = if code & 1 == 0 {
            (code + 2) >> 1
        } else {
            (-code - 1) >> 1
        };
        suffix = suffix.max(1);
        if value.unsigned_abs() > 3 << (suffix - 1) && suffix < 6 {
            suffix += 1;
        }
    }
    let mut zeros = 0;
    if count < most {
        let table = if near.is_some() {
            &codes.zeros
        } else {
            &codes.zeros_of_chroma[usize::from(most == 8)]
        };
        zeros = usize::from(table[count - 1].read(bits)?);
    }
    if zeros + count > most {
        return Err(Damaged);
    }
    // From the highest place down.
    let mut at = zeros + count;
    for (i, v) in value[..count].iter().enumerate() {
        at -= 1;
        out[at] = *v;
        if zeros > 0 && i + 1 < count {
            let run = usize::from(codes.run[zeros.min(7) - 1].read(bits)?);
            zeros = zeros.checked_sub(run).ok_or(Damaged)?;
            at -= run;
        }
    }
    Ok(count as u8)
}
