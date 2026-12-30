//! How far macroblocks go: how that is read (8.3.5.2 and 10.3.5.4.2 of SMPTE ST 421), and what is foreseen of
//! it in pictures that have no fields (8.3.5.3 and 8.4.5).

use super::super::codes::{Bits, Codes, Done};

pub(super) type Far = [i16; 2];

/// How far a motion is from the one foreseen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Step {
    pub far: Far,
    /// It is none: the block needs no other picture.
    pub own: bool,
    /// It has coefficients.
    pub more: bool,
    /// Of two fields it leads to the one that fewer of its neighbours lead to.
    pub other: bool,
}
/// A number of so many bits, the last of which is its sign, and so much more.
#[inline(always)]
fn signed(bits: &mut Bits, many: u32, more: i32) -> i16 {
    let v = bits.read(many) as i32;
    let far = (v >> 1) + more;
    (if v & 1 > 0 { -far } else { far }) as i16
}
/// In pictures that have no fields. `half`: in halves of a sample.
pub(super) fn step(bits: &mut Bits, codes: &Codes, reach: [u32; 2], half: bool) -> Done<Step> {
    bits.fill();
    let number = codes.read(bits)? + 1;
    let (number, more) = (number % 37, number >= 37);
    let less = u32::from(half);
    let far = match number {
        0 => [0; 2],
        35 => reach.map(|reach| bits.read(reach - less) as i16),
        36 => {
            return Ok(Step {
                own: true,
                more,
                ..Step::default()
            })
        }
        _ => [number % 6, number / 6].map(|size| match size {
            0 => 0,
            5 => signed(bits, 8 - less, 31),
            size => signed(bits, u32::from(size) + 1, (1 << size) - 1),
        }),
    };
    Ok(Step {
        far: if half { far.map(|v| v * 2) } else { far },
        more,
        ..Step::default()
    })
}
/// In pictures with fields, where it says nothing of the field it leads to. `farther`: it may be longer than
/// usual, across and down.
pub(super) fn step_from_one(
    bits: &mut Bits,
    codes: &Codes,
    reach: [u32; 2],
    farther: [bool; 2],
) -> Done<Far> {
    bits.fill();
    let number = codes.read(bits)?;
    if number == 71 {
        return Ok(reach.map(|reach| bits.read(reach) as i16));
    }
    let number = u32::from(number) + 1;
    let [across, down] = [number % 9, number / 9];
    Ok([
        sized(bits, across, farther[0]),
        sized(bits, down, farther[1]),
    ])
}
#[inline(always)]
fn sized(bits: &mut Bits, size: u32, farther: bool) -> i16 {
    match (size, farther) {
        (0, _) => 0,
        (size, true) => signed(bits, size + 1, (1 << size) - 1),
        (size, false) => signed(bits, size, 1 << (size - 1)),
    }
}
/// And where it does.
pub(super) fn step_from_two(
    bits: &mut Bits,
    codes: &Codes,
    reach: [u32; 2],
    farther: [bool; 2],
) -> Done<Step> {
    bits.fill();
    let number = codes.read(bits)?;
    if number == 125 {
        let [across, down] = reach.map(|reach| bits.read(reach) as i32);
        return Ok(Step {
            far: [across as i16, ((down + (down & 1)) >> 1) as i16],
            other: down & 1 > 0,
            ..Step::default()
        });
    }
    let number = u32::from(number) + 1;
    let (across, down) = (number % 9, number / 9);
    let across = sized(bits, across, farther[0]);
    Ok(Step {
        far: [across, sized(bits, down >> 1, farther[1])],
        other: down & 1 > 0,
        ..Step::default()
    })
}

/// The one in the middle.
#[inline(always)]
pub(super) fn middle(a: i16, b: i16, c: i16) -> i16 {
    a.min(b).max(a.max(b).min(c))
}
pub(super) fn middle_of(all: [Far; 3]) -> Far {
    [0, 1].map(|i| middle(all[0][i], all[1][i], all[2][i]))
}
/// What some motions are together: the middle of three, the mean of the two in the middle of four, and that of
/// two.
pub(super) fn together(all: &[Far]) -> Far {
    [0, 1].map(|i| match *all {
        [a, b, c, d] => {
            let v = [a, b, c, d].map(|v| i32::from(v[i]));
            let ends = v.iter().min().expect("four") + v.iter().max().expect("four");
            ((v.iter().sum::<i32>() - ends) / 2) as i16
        }
        [a, b, c] => middle(a[i], b[i], c[i]),
        [a, b] => ((i32::from(a[i]) + i32::from(b[i])) / 2) as i16,
        _ => 0,
    })
}
/// A motion of a number of bits: what does not fit begins again at the other end.
#[inline(always)]
pub(super) fn turned(v: i32, bits: u32) -> i16 {
    let less = 32 - bits;
    (v << less >> less) as i16
}

/// What is foreseen of a motion by those above it, above it and to the right (or the left, at the end of a
/// line), and beside it; none where nothing is there.
#[inline(always)]
pub(super) fn foreseen([a, b, c]: [Option<Far>; 3]) -> Far {
    match (a, b, c) {
        (Some(a), None, None) => a,
        (Some(_), ..) => middle_of([a, b, c].map(Option::unwrap_or_default)),
        (None, _, c) => c.unwrap_or_default(),
    }
}
/// A motion that leads out of the picture ends at its edge: so much of the block that is `size` wide and that
/// lies at `at` is still in it that it has one sample at least. `to`: where the last ones are. (All in
/// quarters.)
#[inline(always)]
pub(super) fn pulled_back(far: Far, at: [usize; 2], size: i32, to: [usize; 2]) -> Far {
    [0, 1].map(|i| {
        let at = at[i] as i32;
        let least = 4 - size * 4 - at;
        i32::from(far[i]).clamp(least, (to[i] as i32 - 4 - at).max(least)) as i16
    })
}
/// The motion foreseen, or, where it is more than so far from that above it or that beside it, whichever of
/// these the stream says (8.3.5.3.5).
#[inline(always)]
pub(super) fn chosen(bits: &mut Bits, far: Far, near: [Option<Far>; 2], most: i32) -> Far {
    let [Some(above), Some(beside)] = near else {
        return far;
    };
    let away = |near: Far| -> i32 {
        let away = |i: usize| (i32::from(far[i]) - i32::from(near[i])).abs();
        away(0) + away(1)
    };
    if away(above) <= most && away(beside) <= most {
        return far;
    }
    if bits.flag() {
        above
    } else {
        beside
    }
}
/// How far chroma goes where luma goes so far: half of it, rather to a half than to a quarter.
#[inline(always)]
pub(super) fn of_chroma(v: i16) -> i32 {
    (i32::from(v) + i32::from(v & 3 == 3)) >> 1
}
/// Never to a quarter, but to the nearer half or whole one to nothing.
#[inline(always)]
pub(super) fn to_halves(v: i32) -> i32 {
    v - (v & 1) * v.signum()
}
/// Of a motion the two parts of it on either side of a picture that lies between two others, at `place` of
/// 256: to the one before it and to the one after it (figures 69 and 150).
#[inline(always)]
pub(super) fn parted(far: Far, place: i32, half: bool) -> [Far; 2] {
    [place, place - 256].map(|by| {
        far.map(|v| {
            let v = i32::from(v) * by;
            match half {
                true => (((v + 255) >> 9) * 2) as i16,
                false => ((v + 128) >> 8) as i16,
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motions_are_put_together() {
        assert_eq!(middle(3, -7, 5), 3);
        assert_eq!(together(&[[1, 9], [4, -9], [7, 0], [2, 1]]), [3, 0]);
        assert_eq!(together(&[[-1, 9], [-2, -9]]), [-1, 0]);
        assert_eq!(together(&[[1, 9], [4, -9], [7, 0]]), [4, 0]);
        assert_eq!(turned(256, 9), -256);
        assert_eq!(turned(-257, 9), 255);
        assert_eq!(
            [-3, -2, -1, 0, 1, 2, 3].map(to_halves),
            [-2, -2, 0, 0, 0, 2, 2]
        );
        assert_eq!([-5, -1, 3, 7, 5].map(of_chroma), [-2, 0, 2, 4, 2]);
    }
}
