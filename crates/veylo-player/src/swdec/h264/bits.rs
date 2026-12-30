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
    codes: &'static Codes,
}
impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        let last = data.iter().rposition(|b| *b != 0);
        let end = last.map_or(0, |i| i * 8 + 7 - data[i].trailing_zeros() as usize);
        Self {
            data,
            pos,
            end,
            codes: codes(),
        }
    }
    pub fn data(&self) -> &'a [u8] {
        self.data
    }
    pub fn more(&self) -> bool {
        self.pos < self.end
    }
    /// The bits that come next, the first one highest: 57 at least, and zeros after them.
    #[inline(always)]
    fn ahead(&self) -> u64 {
        let at = self.pos >> 3;
        let bytes = match self.data.get(at..).and_then(|data| data.first_chunk()) {
            Some(bytes) => u64::from_be_bytes(*bytes),
            None => self.last(at),
        };
        bytes << (self.pos & 7)
    }
    #[cold]
    #[inline(never)]
    fn last(&self, at: usize) -> u64 {
        let of = |i: usize| self.data.get(at + i).copied().unwrap_or(0);
        u64::from_be_bytes(std::array::from_fn(of))
    }
    /// The next `n` bits, 25 at most.
    pub fn read(&mut self, n: u32) -> u32 {
        // (In two steps: so none may be asked for.)
        let v = (self.ahead() >> 32) as u32 >> 1 >> (31 - n);
        self.pos += n as usize;
        v
    }
    pub fn flag(&mut self) -> bool {
        self.read(1) == 1
    }
    pub fn ue(&mut self) -> Done<u32> {
        let ahead = self.ahead();
        let zeros = ahead.leading_zeros();
        if zeros > 24 || self.pos > self.end {
            return Err(Damaged);
        }
        self.pos += 2 * zeros as usize + 1;
        Ok(((ahead << zeros) >> (63 - zeros)) as u32 - 1)
    }
    pub fn se(&mut self) -> Done<i32> {
        let v = self.ue()? as i32;
        Ok(if v & 1 == 1 { (v + 1) >> 1 } else { -(v >> 1) })
    }
    /// So many bits are done with, all of which are there.
    #[inline(always)]
    fn on(&mut self, many: u32) -> Done {
        self.pos += many as usize;
        match self.pos <= self.end {
            true => Ok(()),
            false => Err(Damaged),
        }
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
    /// The length and the value of the code that comes first in `ahead`; no length if there is none.
    #[inline(always)]
    fn look(&self, ahead: u64) -> (u32, usize) {
        let (mut length, mut value) = self.first[(ahead >> 56) as usize];
        if length == 255 {
            (length, value) = self.rest[usize::from(value)][(ahead >> 48 & 255) as usize];
        }
        (u32::from(length), usize::from(value))
    }
}

struct Codes {
    count: [Code; 5],
    zeros: Vec<Code>,
    /// Of the averages of chroma, where there are four of them, and where there are eight.
    zeros_of_chroma: [Vec<Code>; 2],
    run: Vec<Code>,
    /// The levels whose code is no longer than 8 bits, by how many bits their suffix has and by those bits: the length
    /// and the level.
    short: [[(u8, i8); 256]; 7],
}
/// What a code of a level stands for, by turns above and below nothing.
fn level(code: i32) -> i32 {
    match code & 1 {
        0 => (code + 2) >> 1,
        _ => (-code - 1) >> 1,
    }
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
            short: std::array::from_fn(|suffix| {
                std::array::from_fn(|bits| {
                    let prefix = (bits as u8).leading_zeros() as usize;
                    // (After 14 zeros they are of another kind; those are longer than this.)
                    let Some(left) = 7usize.checked_sub(prefix + suffix) else {
                        return (0, 0);
                    };
                    let rest = (bits >> left) & ((1 << suffix) - 1);
                    let code = (prefix << suffix | rest) as i32;
                    ((prefix + 1 + suffix) as u8, level(code) as i8)
                })
            }),
        }
    })
}

/// The levels of a block, from the last one to the first, and which places they have in scanning order.
#[derive(Default)]
pub(super) struct Levels {
    pub value: [i32; 16],
    pub at: [u8; 16],
}
/// How many levels a block has of at most `most`, and how many of the first ones are 1 or -1: up to three.
/// `near`: how many its neighbours have on average; none for the chroma averages.
#[inline(always)]
pub(super) fn how_many(bits: &mut Bits, near: Option<u32>, most: usize) -> Done<[usize; 2]> {
    let (codes, ahead) = (bits.codes, bits.ahead());
    let (length, token) = match near {
        Some(8..) => match (ahead >> 58) as usize {
            3 => (6, 0),
            v => (6, ((v >> 2) + 1) * 4 + (v & 3)),
        },
        Some(4..) => codes.count[2].look(ahead),
        Some(2..) => codes.count[1].look(ahead),
        Some(_) => codes.count[0].look(ahead),
        None => codes.count[3 + usize::from(most == 8)].look(ahead),
    };
    let (count, ones) = (token >> 2, token & 3);
    if length == 0 || count > most || ones > count {
        return Err(Damaged);
    }
    bits.on(length).map(|()| [count, ones])
}
/// Those levels, of which there are some. `chroma`: they are averages of it.
pub(super) fn levels(
    bits: &mut Bits,
    [count, ones]: [usize; 2],
    (most, chroma): (usize, bool),
    out: &mut Levels,
) -> Done {
    let codes = bits.codes;
    // (Of what is ahead so many bits are done with.)
    let (mut ahead, mut used) = (bits.ahead(), 0);
    // Of the first ones there is only the sign.
    for (i, value) in out.value[..3].iter_mut().enumerate() {
        *value = 1 - 2 * (ahead >> (63 - i) & 1) as i32;
    }
    ahead <<= ones;
    used += ones as u32;
    let mut suffix = usize::from(count > 10 && ones < 3);
    for (i, value) in out.value[..count].iter_mut().enumerate().skip(ones) {
        // (No code but the very longest has more than 28.)
        if used > 28 {
            bits.on(used)?;
            (ahead, used) = (bits.ahead(), 0);
        }
        let (mut length, short) = codes.short[suffix][(ahead >> 56) as usize];
        *value = i32::from(short);
        if length == 0 {
            let prefix = ahead.leading_zeros();
            if prefix > 24 {
                return Err(Damaged);
            }
            if prefix > 15 {
                bits.on(used)?;
                (ahead, used) = (bits.ahead(), 0);
            }
            let size = match prefix {
                14 if suffix == 0 => 4,
                15.. => prefix - 3,
                _ => suffix as u32,
            };
            let rest = (ahead << prefix << 1 >> 1 >> (63 - size)) as i32;
            let mut code = (prefix.min(15) << suffix) as i32 + rest;
            if prefix >= 15 && suffix == 0 {
                code += 15;
            }
            if prefix >= 16 {
                code += (1 << (prefix - 3)) - 4096;
            }
            *value = level(code);
            length = (prefix + 1 + size) as u8;
        }
        ahead <<= length;
        used += u32::from(length);
        if i == ones && ones < 3 {
            // (It is not one: that would have been told with the others.)
            *value += value.signum();
        }
        // (The first one makes it one at least.)
        const MORE: [u32; 7] = [3, 3, 6, 12, 24, 48, u32::MAX];
        suffix = suffix.max(1) + usize::from(value.unsigned_abs() > MORE[suffix]);
        suffix = suffix.min(6);
    }
    bits.on(used)?;
    (ahead, used) = (bits.ahead(), 0);
    let mut zeros = 0;
    if count < most {
        let table = match chroma {
            false => &codes.zeros,
            true => &codes.zeros_of_chroma[usize::from(most == 8)],
        };
        let (length, value) = table.get(count - 1).ok_or(Damaged)?.look(ahead);
        if length == 0 {
            return Err(Damaged);
        }
        (zeros, used) = (value, length);
        ahead <<= length;
    }
    if zeros + count > most {
        return Err(Damaged);
    }
    // From the highest place down. (All that is said of how many zeros lie between them fits what is ahead.)
    let mut at = zeros + count - 1;
    out.at[0] = at as u8;
    for place in &mut out.at[1..count] {
        if zeros > 0 {
            let (length, run) = codes.run[zeros.min(7) - 1].look(ahead);
            if length == 0 || run > zeros {
                return Err(Damaged);
            }
            ahead <<= length;
            used += length;
            zeros -= run;
            at -= run;
        }
        at -= 1;
        *place = at as u8;
    }
    bits.on(used)
}
