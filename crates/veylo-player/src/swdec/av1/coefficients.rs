//! The coefficients of a transform (section 5.11.39 and what it asks for in 8.3.2 and 7.12): how many
//! there are, from the last to the first how large each is, then their signs, and what the quantiser
//! makes of them.

use std::cmp::Ordering;

use super::odds::Coefficients;
use super::scan::{order, Way};
use super::sizes::{TX_HIGH, TX_LEAST, TX_MOST, TX_WIDE};
use super::symbol::Symbols;

/// More than any has to a column and to a row, for whoever looks beyond them.
const STRIDE: usize = 32 + 4;
/// How large each is while they are read, column by column: up to 15, and above that up to 3. All zeros
/// between one transform and the next.
pub(super) struct Sizes(Box<[u16; STRIDE * STRIDE]>);
impl Default for Sizes {
    fn default() -> Self {
        Self(Box::new([0; STRIDE * STRIDE]))
    }
}

/// What a transform is read with.
pub(super) struct Residue<'a> {
    pub tx: u8,
    pub way: Way,
    pub chroma: bool,
    /// The quantisers of the first one and of the others, and the matrix that changes them, if one
    /// does.
    pub quantiser: [u32; 2],
    pub matrix: Option<Matrix>,
    pub depth: u32,
    pub sizes: &'a mut Sizes,
}
/// What was read: how many are not zero, what those beside it go by (how large all of them are
/// together, up to 63, and above that the sign of the first one), and the last column and row that have
/// one.
pub(super) struct Read {
    pub many: usize,
    pub level: u8,
    pub last: [u8; 2],
}

impl Residue<'_> {
    /// Reads them, for it is known that there are some. `signs`: what those around say of the first
    /// one's. `out`: each that is not zero, its place in the lower ten bits.
    pub fn read(
        &mut self,
        bits: &mut Symbols,
        odds: &mut Coefficients,
        signs: usize,
        out: &mut [u32; 1024],
    ) -> Read {
        let of = usize::from(self.tx);
        let (wide, high) = (usize::from(TX_WIDE[of]).min(8) * 4, usize::from(TX_HIGH[of]).min(8) * 4);
        let down = high.trailing_zeros();
        // (By all of its sides: a long one of 64 goes as a long one, though only 32 x 32 are told.)
        let shape = TX_WIDE[of].cmp(&TX_HIGH[of]);
        let size = usize::from((TX_LEAST[of] + TX_MOST[of] + 1) >> 1);
        let kind = usize::from(self.chroma);
        let last = self.last(bits, odds, wide * high, size) - 1;
        let order = order(self.tx, self.way);

        // How large they are, by those already known after them.
        let sizes = &mut *self.sizes.0;
        let beside: [usize; 5] = match self.way {
            Way::Both => [STRIDE, 1, STRIDE + 1, 2 * STRIDE, 2],
            Way::Across => [STRIDE, 1, 2 * STRIDE, 3 * STRIDE, 4 * STRIDE],
            Way::Down => [STRIDE, 1, 2, 3, 4],
        };
        let (base, more) = (&mut odds.base[size][kind], &mut odds.more[size.min(3)][kind]);
        let mut many = 0;
        for c in (0..=last).rev() {
            let place = usize::from(order[c]) & 1023;
            let (column, row) = (place >> down, place & (high - 1));
            let at = column * STRIDE + row;
            let there = |k: usize| sizes[(at + beside[k]) % (STRIDE * STRIDE)];
            let three = there(0) + there(1) + there(2);
            let mut level = if c == last {
                let near = [0, wide * high / 8, wide * high / 4];
                let near = near.iter().filter(|most| c > **most).count();
                1 + bits.symbol(&mut odds.last[size][kind][near], 3)
            } else {
                let five = three + there(3) + there(4);
                let by = usize::from(five >> 8).div_ceil(2).min(4);
                let by = match self.way {
                    Way::Both if place == 0 => 0,
                    Way::Both => by + usize::from(offset(shape, column, row)),
                    Way::Across => by + 26 + 5 * column.min(2),
                    Way::Down => by + 26 + 5 * row.min(2),
                };
                bits.symbol(&mut base[by], 4)
            };
            if level > 2 {
                let by = usize::from(three & 255).div_ceil(2).min(6);
                let by = by
                    + match self.way {
                        _ if place == 0 => 0,
                        Way::Both if row < 2 && column < 2 => 7,
                        Way::Across if column == 0 => 7,
                        Way::Down if row == 0 => 7,
                        _ => 14,
                    };
                for _ in 0..4 {
                    let further = bits.symbol(&mut more[by], 4);
                    level += further;
                    if further < 3 {
                        break;
                    }
                }
            }
            if level > 0 {
                sizes[at] = (level | level.min(3) << 8) as u16;
                out[many] = place as u32;
                many += 1;
            }
        }

        // Their signs, from the first one on, and how much larger the largest are.
        out[..many].reverse();
        let (mut all, mut first) = (0u32, 0);
        let (mut last_column, mut last_row) = (0, 0);
        let most = 1u32 << (7 + self.depth);
        for out in &mut out[..many] {
            let place = *out as usize;
            let (column, row) = (place >> down, place & (high - 1));
            (last_column, last_row) = (last_column.max(column), last_row.max(row));
            let at = column * STRIDE + row;
            let mut level = u32::from(std::mem::take(&mut sizes[at]) & 255);
            let minus = if place == 0 {
                bits.bool(&mut odds.sign[kind][signs])
            } else {
                bits.bit() == 1
            };
            if level > 14 {
                level = golomb(bits).wrapping_add(14);
            }
            level &= 0xf_ffff;
            all = all.saturating_add(level);
            if place == 0 && level > 0 {
                first = 2 - u8::from(minus);
            }
            let mut by = self.quantiser[usize::from(place > 0)];
            if let Some(matrix) = &self.matrix {
                by = (by * matrix.at(column, row) + 16) >> 5;
            }
            let value = (level.wrapping_mul(by) & 0xff_ffff) >> SHIFT[of];
            let value = value.min(most - u32::from(!minus)) as i32;
            *out = (if minus { -value } else { value } as u32) << 10 | place as u32;
        }
        Read {
            many,
            level: all.min(63) as u8 | first << 6,
            last: [last_column as u8, last_row as u8],
        }
    }
    /// How many there are up to the last one.
    fn last(
        &self,
        bits: &mut Symbols,
        odds: &mut Coefficients,
        places: usize,
        size: usize,
    ) -> usize {
        let kind = usize::from(self.chroma);
        let one = usize::from(self.way != Way::Both);
        let power = match places {
            16 => bits.symbol(&mut odds.end_16[kind][one], 5),
            32 => bits.symbol(&mut odds.end_32[kind][one], 6),
            64 => bits.symbol(&mut odds.end_64[kind][one], 7),
            128 => bits.symbol(&mut odds.end_128[kind][one], 8),
            256 => bits.symbol(&mut odds.end_256[kind][one], 9),
            512 => bits.symbol(&mut odds.end_512[kind], 10),
            _ => bits.symbol(&mut odds.end_1024[kind], 11),
        };
        if power < 2 {
            return power + 1;
        }
        // Between a power of two and the next: the highest bit goes by odds, the others do not.
        let below = power as u32 - 1;
        let upper = bits.bool(&mut odds.end_more[size][kind][power - 2]);
        let rest = bits.bits(below - 1) as usize;
        (1 << below) + 1 + (usize::from(upper) << (below - 1)) + rest
    }
}
/// By how much the largest transforms divide what the quantiser makes.
const SHIFT: [u32; 19] = {
    let mut out = [0; 19];
    let mut tx = 0;
    while tx < 19 {
        let places = TX_WIDE[tx] as usize * TX_HIGH[tx] as usize * 16;
        out[tx] = if places > 1024 { 2 } else if places > 256 { 1 } else { 0 };
        tx += 1;
    }
    out
};
/// What the place of a coefficient adds to what those beside it say. `shape`: how wide the transform is
/// against its height.
#[inline(always)]
fn offset(shape: Ordering, column: usize, row: usize) -> u8 {
    let near = match shape {
        Ordering::Greater => (column < 2).then_some(16),
        Ordering::Less => (row < 2).then_some(11),
        Ordering::Equal => (column + row < 2).then_some(1),
    };
    near.unwrap_or(if column + row < 4 { 6 } else { 21 })
}
/// A number without a limit: how many bits it has, and these.
fn golomb(bits: &mut Symbols) -> u32 {
    let mut more = 0;
    // (More than 20 no stream may have.)
    while more < 20 && bits.bit() == 0 {
        more += 1;
    }
    (0..more).fold(1u32, |v, _| v << 1 | bits.bit())
}

/// How much coarser each coefficient is than the quantiser says, in parts of 32: one of fifteen
/// matrices, of luma or of chroma, for one size of transforms.
#[derive(Clone, Copy)]
pub(super) struct Matrix {
    /// Where that of a square transform begins and that of a wide one, both the largest there are.
    square: &'static [u8; 528],
    oblong: &'static [u8; 512],
    wide: usize,
    high: usize,
}
/// Of each of them that of 32 x 32, up to its diagonal, for it is the same on either side, and that of
/// 32 x 16 (9.5.3; the smaller ones are parts of these).
static MATRICES: &[u8; 15 * 2 * (528 + 512)] = include_bytes!("matrices.bin");
impl Matrix {
    /// `None` for level 15, which changes nothing.
    pub fn new(level: u8, chroma: bool, tx: u8) -> Option<Self> {
        let of = usize::from(tx);
        let first = (usize::from(level) * 2 + usize::from(chroma)) * (528 + 512);
        let own = MATRICES.get(first..)?;
        Some(Self {
            square: own.first_chunk()?,
            oblong: own[528..].first_chunk()?,
            wide: usize::from(TX_WIDE[of]).min(8) * 4,
            high: usize::from(TX_HIGH[of]).min(8) * 4,
        })
    }
    fn at(&self, column: usize, row: usize) -> u32 {
        // A smaller one has every other place, or every fourth, from the middle of them on.
        let of = |at: usize, step: usize| at * step + step.div_ceil(2) - 1;
        let (wide, high) = (self.wide, self.high);
        u32::from(if wide == high {
            let [a, b] = [column, row].map(|at| of(at, 32 / wide));
            let (low, high) = (a.min(b), a.max(b));
            self.square[high * (high + 1) / 2 + low]
        } else if wide > high {
            self.oblong[of(row, 16 / high) * 32 + of(column, 32 / wide)]
        } else {
            self.oblong[of(column, 16 / wide) * 32 + of(row, 32 / high)]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Some of the numbers the standard has.
    #[test]
    fn matrices_are_those_of_the_book() {
        let all = |level, chroma, tx: u8| {
            let matrix = Matrix::new(level, chroma, tx).unwrap();
            let mut out = Vec::new();
            for row in 0..matrix.high {
                out.extend((0..matrix.wide).map(|column| matrix.at(column, row)));
            }
            out
        };
        assert_eq!(all(3, false, 0), FOUR);
        assert_eq!(all(3, true, 6), EIGHT_FOUR);
        assert!(Matrix::new(15, false, 0).is_none());
    }
    const FOUR: [u32; 16] = [
        32, 37, 58, 81, 37, 54, 72, 91, 58, 72, 102, 121, 81, 91, 121, 156,
    ];
    const EIGHT_FOUR: [u32; 32] = [
        31, 36, 46, 45, 49, 54, 59, 63, 47, 47, 52, 53, 55, 58, 61, 65, 53, 50, 55, 63, 71, 77, 81,
        80, 63, 59, 61, 70, 77, 86, 94, 95,
    ];
}
