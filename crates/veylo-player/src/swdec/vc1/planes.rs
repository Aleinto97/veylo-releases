//! What a picture says of all its macroblocks at once, a bit for each (7.2 and 8.7).

use super::super::codes::{Bits, Codes, Damaged, Done};

/// A bit for each macroblock.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Plane {
    /// There is none.
    #[default]
    None,
    /// Each macroblock has its own with it.
    Apart,
    Told(Vec<u8>),
}
impl Plane {
    /// The one of macroblock `at`: told here, or by itself.
    #[inline(always)]
    pub fn of(&self, at: usize, bits: &mut Bits) -> bool {
        match self {
            Self::None => false,
            Self::Apart => bits.flag(),
            Self::Told(all) => all.get(at).is_some_and(|bit| *bit > 0),
        }
    }
    /// `[wide, high]`: how many macroblocks there are.
    pub fn read(bits: &mut Bits, [wide, high]: [usize; 2]) -> Done<Self> {
        let turned = bits.flag();
        // Each differs from what those before it make expect.
        let (mut apart, mut all) = (false, vec![0; wide * high]);
        match bits.read(1) {
            1 => match bits.flag() {
                false => pairs(bits, &mut all),
                true => sixes(bits, &mut all, wide)?,
            },
            _ => match bits.read(2) {
                0b10 => lines(bits, &mut all, wide),
                0b11 => columns(bits, &mut all, wide, wide),
                0b01 => {
                    apart = true;
                    pairs(bits, &mut all);
                }
                _ => match bits.flag() {
                    false => return Ok(Self::Apart),
                    true => {
                        apart = true;
                        sixes(bits, &mut all, wide)?;
                    }
                },
            },
        }
        if apart {
            for at in 0..all.len() {
                let left = (at % wide > 0).then(|| all[at - 1]);
                let above = at.checked_sub(wide).map(|at| all[at]);
                all[at] ^= match (left, above) {
                    (Some(left), Some(above)) if left == above => left,
                    (Some(one), None) | (None, Some(one)) => one,
                    _ => u8::from(turned),
                };
            }
        } else if turned {
            for bit in &mut all {
                *bit ^= 1;
            }
        }
        match bits.lost() {
            true => Err(Damaged),
            false => Ok(Self::Told(all)),
        }
    }
}
/// Two after the other have one code. (8.7.3.2)
fn pairs(bits: &mut Bits, all: &mut [u8]) {
    let (first, rest) = all.split_at_mut(all.len() % 2);
    for bit in first {
        *bit = bits.read(1) as u8;
    }
    for pair in rest.chunks_exact_mut(2) {
        let two = match bits.flag() {
            false => 0,
            true => match bits.flag() {
                true => 0b11,
                false => 1 + bits.read(1) as u8,
            },
        };
        (pair[0], pair[1]) = (two & 1, two >> 1);
    }
}
/// Six have one, two beside each other and three below, or the other way round; what is left at the left and
/// at the top is told by columns and lines. (8.7.3.4)
fn sixes(bits: &mut Bits, all: &mut [u8], wide: usize) -> Done {
    let high = all.len() / wide.max(1);
    let upright = high % 3 == 0 && wide % 3 > 0;
    let [across, down] = if upright { [2, 3] } else { [3, 2] };
    let [left, top] = [wide % across, high % down];
    for y in (top..high).step_by(down) {
        for x in (left..wide).step_by(across) {
            bits.fill();
            let six = six(bits)?;
            for i in 0..6 {
                all[(y + i / across) * wide + x + i % across] = (six >> i & 1) as u8;
            }
        }
    }
    columns(bits, all, wide, left);
    if top > 0 {
        lines(bits, &mut all[left..wide], wide - left);
    }
    Ok(())
}
/// Six bits (table 81). Where none, one or two are set there is a code for each; where four or more are, that
/// of those that are not, behind another one; where three are, five of them come as they are.
fn six(bits: &mut Bits) -> Done<u16> {
    // (Two bits by their place among all pairs.)
    static FEW: std::sync::LazyLock<Codes> = std::sync::LazyLock::new(|| {
        let two = (0..6).flat_map(|i| (0..i).map(move |k| 1 << i | 1 << k));
        let mut two: Vec<u16> = two.collect();
        two.sort_unstable();
        let one = (0..6).map(|i| (0b1_0010 + i, 1 << i));
        let two = two
            .into_iter()
            .zip(0b1_0000_0000..)
            .map(|(v, code)| (code, v));
        Codes::new(8, std::iter::once((0b11, 0)).chain(one).chain(two))
    });
    match bits.peek(5) {
        0b00010 => {
            bits.skip(5);
            let five = bits.take(5) as u16;
            match five.count_ones() {
                2 => Ok(five | 1 << 5),
                3 => Ok(five),
                _ => Err(Damaged),
            }
        }
        0b00011 => {
            bits.skip(5);
            Ok(FEW.read(bits)? ^ 63)
        }
        _ => FEW.read(bits),
    }
}
/// A bit for each line: whether any is set there; then come all of them. (8.7.3.6)
fn lines(bits: &mut Bits, all: &mut [u8], wide: usize) {
    for line in all.chunks_mut(wide.max(1)) {
        if bits.flag() {
            for bit in line {
                *bit = bits.read(1) as u8;
            }
        }
    }
}
/// The same for the first `many` columns.
fn columns(bits: &mut Bits, all: &mut [u8], wide: usize, many: usize) {
    for x in 0..many {
        if bits.flag() {
            for bit in all[x..].iter_mut().step_by(wide) {
                *bit = bits.read(1) as u8;
            }
        }
    }
}
