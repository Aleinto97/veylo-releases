//! The coefficients of a transform (section 5.11.39 and what it asks for in 8.3.2 and 7.12): how many
//! there are, from the last to the first how large each is, then their signs, and what the quantiser
//! makes of them.

use std::cmp::Ordering;

use super::super::kit::widest;
use super::odds::Coefficients;
use super::scan::{order, Way, APART};
use super::sizes::{TX_HIGH, TX_LEAST, TX_MOST, TX_WIDE};
use super::symbol::Symbols;

/// How large each is while they are read, by its place as [`order`] has it: up to 15, and above that
/// up to 3; all zeros between one transform and the next. And the places of those that are not zero.
pub(super) struct Sizes {
    all: Box<[u16; 4096]>,
    found: Box<[u16; 1024]>,
}
impl Default for Sizes {
    fn default() -> Self {
        Self {
            all: Box::new([0; 4096]),
            found: Box::new([0; 1024]),
        }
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

/// What the odds of a coefficient go by, by the ways of a transform and by its shape: a place of it has
/// others beside it that are known already.
const SQUARE: u8 = 0;
const WIDE: u8 = 1;
const HIGH: u8 = 2;
const ACROSS: u8 = 3;
const DOWN: u8 = 4;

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
        let (wide, high) = (
            usize::from(TX_WIDE[of]).min(8) * 4,
            usize::from(TX_HIGH[of]).min(8) * 4,
        );
        let size = usize::from((TX_LEAST[of] + TX_MOST[of] + 1) >> 1);
        let last = self.last(bits, odds, wide * high, size) - 1;
        // (By all of its sides: a long one of 64 goes as a long one, though only 32 x 32 are told.)
        let many = match (self.way, TX_WIDE[of].cmp(&TX_HIGH[of])) {
            (Way::Both, Ordering::Equal) => {
                self.sizes::<SQUARE>(bits, odds, size, last, wide * high)
            }
            (Way::Both, Ordering::Greater) => {
                self.sizes::<WIDE>(bits, odds, size, last, wide * high)
            }
            (Way::Both, Ordering::Less) => self.sizes::<HIGH>(bits, odds, size, last, wide * high),
            (Way::Across, _) => self.sizes::<ACROSS>(bits, odds, size, last, wide * high),
            (Way::Down, _) => self.sizes::<DOWN>(bits, odds, size, last, wide * high),
        };

        // Their signs, from the first one on, and how much larger the largest are.
        let (sizes, found) = (&mut *self.sizes.all, &*self.sizes.found);
        let down = high.trailing_zeros();
        let (mut all, mut first) = (0u32, 0);
        let (mut last_column, mut last_row) = (0, 0);
        let most = 1u32 << (7 + self.depth);
        let kind = usize::from(self.chroma);
        for (at, out) in found[..many.min(1024)].iter().rev().zip(out) {
            let at = usize::from(*at) & 2047;
            let (column, row) = (at / APART, at % APART);
            (last_column, last_row) = (last_column.max(column), last_row.max(row));
            let mut level = u32::from(std::mem::take(&mut sizes[at]) & 255);
            let minus = if at == 0 {
                bits.bool(&mut odds.sign[kind][signs])
            } else {
                bits.bit() == 1
            };
            if level > 14 {
                level = golomb(bits).wrapping_add(14) & 0xf_ffff;
            }
            all = all.saturating_add(level);
            if at == 0 && level > 0 {
                first = 2 - u8::from(minus);
            }
            let mut by = self.quantiser[usize::from(at > 0)];
            if let Some(matrix) = &self.matrix {
                by = (by * matrix.at(column, row) + 16) >> 5;
            }
            let value = (level.wrapping_mul(by) & 0xff_ffff) >> SHIFT[of];
            let value = value.min(most - u32::from(!minus)) as i32;
            let place = (column << down | row) as u32;
            *out = (if minus { -value } else { value } as u32) << 10 | place;
        }
        Read {
            many,
            level: all.min(63) as u8 | first << 6,
            last: [last_column as u8, last_row as u8],
        }
    }
    /// How large they are, from the last one to the first, each by those already known after it. Says
    /// how many are not zero. `size`: of the transform, for the odds, and `room`: how many it may have.
    #[inline(never)]
    fn sizes<const KIND: u8>(
        &mut self,
        bits: &mut Symbols,
        odds: &mut Coefficients,
        size: usize,
        last: usize,
        room: usize,
    ) -> usize {
        widest(
            #[inline(always)]
            || self.each_size::<KIND>(bits, odds, size, last, room),
        )
    }
    #[inline(always)]
    fn each_size<const KIND: u8>(
        &mut self,
        bits: &mut Symbols,
        odds: &mut Coefficients,
        size: usize,
        last: usize,
        room: usize,
    ) -> usize {
        let chroma = usize::from(self.chroma);
        let (base, more) = (
            &mut odds.base[size][chroma],
            &mut odds.more[size.min(3)][chroma],
        );
        let order = order(self.tx, self.way);
        let Sizes { all, found } = &mut *self.sizes;
        // (A copy that stays in registers, for as long as this takes.)
        let mut own = *bits;
        let mut many = 0;
        // One of them, whose first symbol says whether it is more than two.
        macro_rules! one {
            ($at:expr, $three:expr, $level:expr, $further:expr) => {{
                let mut level = $level;
                if level > 2 {
                    let by = ($three + 1 >> 1).min(6) as usize + $further;
                    for _ in 0..4 {
                        let further = own.four(&mut more[by], 4);
                        level += further;
                        if further < 3 {
                            break;
                        }
                    }
                }
                all[$at] = (level | level.min(3) << 8) as u16;
                found[many & 1023] = $at as u16;
                many += usize::from(level > 0);
            }};
        }
        let further = |at: usize| match KIND {
            _ if at == 0 => 0,
            ACROSS if at < APART => 7,
            DOWN if at.is_multiple_of(APART) => 7,
            ACROSS | DOWN => 14,
            _ if at / APART < 2 && at % APART < 2 => 7,
            _ => 14,
        };
        let Some((at, before)) = order.get(..=last).and_then(|order| order.split_last()) else {
            return 0;
        };
        let at = usize::from(*at) & 2047;
        let near =
            usize::from(last > 0) + usize::from(last > room / 8) + usize::from(last > room / 4);
        let level = 1 + own.four(&mut odds.last[size][chroma][near], 3);
        one!(at, 0, level, further(at));

        // (Along the diagonals ten are nearer to the first one than four steps, and those the odds tell
        // apart.)
        let (near, far) = before.split_at(before.len().min(10));
        for at in far.iter().rev() {
            let at = usize::from(*at) & 2047;
            let (three, five) = beside::<KIND>(all, at);
            let (column, row) = (at / APART, at % APART);
            let place = match KIND {
                SQUARE => 21,
                WIDE => {
                    if column < 2 {
                        16
                    } else {
                        21
                    }
                }
                HIGH => {
                    if row < 2 {
                        11
                    } else {
                        21
                    }
                }
                ACROSS => 26 + 5 * column.min(2),
                _ => 26 + 5 * row.min(2),
            };
            let level = own.four(&mut base[((five + 1) >> 1).min(4) as usize + place], 4);
            let further = if KIND < ACROSS { 14 } else { further(at) };
            one!(at, three, level, further);
        }
        for at in near.iter().rev() {
            let at = usize::from(*at) & 2047;
            let (three, five) = beside::<KIND>(all, at);
            let (column, row) = (at / APART, at % APART);
            let by = ((five + 1) >> 1).min(4) as usize;
            let by = match KIND {
                ACROSS => by + 26 + 5 * column.min(2),
                DOWN => by + 26 + 5 * row.min(2),
                _ if at == 0 => 0,
                WIDE if column < 2 => by + 16,
                HIGH if row < 2 => by + 11,
                SQUARE if column + row < 2 => by + 1,
                _ => by + if column + row < 4 { 6 } else { 21 },
            };
            let level = own.four(&mut base[by], 4);
            one!(at, three, level, further(at));
        }
        *bits = own;
        many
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
        out[tx] = if places > 1024 {
            2
        } else if places > 256 {
            1
        } else {
            0
        };
        tx += 1;
    }
    out
};
/// How large those are together that are known beside a place: three of them up to 15 each, and those and
/// two more up to 3 each.
#[inline(always)]
fn beside<const KIND: u8>(all: &[u16; 4096], at: usize) -> (u32, u32) {
    const C: usize = APART;
    let of = |more: usize| u32::from(all[at + more]);
    let two = of(1) + of(C);
    let (three, rest) = match KIND {
        ACROSS => (two + of(2 * C), of(3 * C) + of(4 * C)),
        DOWN => (two + of(2), of(3) + of(4)),
        _ => (two + of(C + 1), of(2 * C) + of(2)),
    };
    (three & 255, (three + rest) >> 8)
}
/// A number without a limit: how many bits it has, and these.
#[cold]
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
