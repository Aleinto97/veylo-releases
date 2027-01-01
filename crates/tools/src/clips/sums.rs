//! What the tests know of a clip: the sum of its pictures as another decoder has them.

/// How a picture is laid out: three planes one behind the other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub wide: usize,
    pub high: usize,
    /// Chroma has half as much in a line, and half the lines.
    pub halved: [bool; 2],
    pub bits: u32,
}
impl Shape {
    /// By ffmpeg's name for it.
    pub fn of(format: &str, wide: usize, high: usize) -> Option<Self> {
        let (planes, bits) = match format.strip_suffix("le") {
            Some(format) => format.split_at(format.find('p')? + 1),
            None => (format, "8"),
        };
        let halved = match planes {
            "yuv420p" => [true, true],
            "yuv422p" => [true, false],
            "yuv444p" => [false, false],
            _ => return None,
        };
        let bits = bits.parse().ok()?;
        Some(Self {
            wide,
            high,
            halved,
            bits,
        })
    }
    fn chroma(self) -> (usize, usize) {
        let half = |side: usize, is: bool| if is { side.div_ceil(2) } else { side };
        (
            half(self.wide, self.halved[0]),
            half(self.high, self.halved[1]),
        )
    }
    /// How many bytes one takes.
    pub fn long(self) -> usize {
        let (wide, high) = self.chroma();
        (self.wide * self.high + 2 * wide * high) * if self.bits > 8 { 2 } else { 1 }
    }
}

/// Three planes as ours go to the screen, chroma in pairs: a line of it lies between two where there are more, and a
/// sample beside every other one, with half of its neighbours; and what has more than eight bits fills its two bytes
/// from above.
pub fn packed(picture: &[u8], shape: Shape) -> Vec<u8> {
    let Shape {
        wide,
        high,
        halved,
        bits,
    } = shape;
    let samples: Vec<u32> = match bits {
        8 => picture.iter().map(|byte| u32::from(*byte)).collect(),
        _ => picture
            .chunks_exact(2)
            .map(|two| u16::from_le_bytes([two[0], two[1]]).into())
            .collect(),
    };
    let (luma, chroma) = samples.split_at(wide * high);
    let (w, h) = shape.chroma();
    let line = |plane: usize, x: usize, y: usize| {
        let of = |y: usize| chroma[plane * w * h + y.min(h - 1) * w + x];
        if halved[1] {
            of(y)
        } else {
            (of(2 * y) + of(2 * y + 1) + 1) >> 1
        }
    };
    let sample = |plane: usize, x: usize, y: usize| {
        if halved[0] {
            return line(plane, x, y);
        }
        let of = |x: usize| line(plane, x.min(w - 1), y);
        (of((2 * x).saturating_sub(1)) + 2 * of(2 * x) + of(2 * x + 1) + 2) >> 2
    };
    let mut out = luma.to_vec();
    for y in 0..high.div_ceil(2) {
        for x in 0..wide.div_ceil(2) {
            out.extend([sample(0, x, y), sample(1, x, y)]);
        }
    }
    match bits {
        8 => out.iter().map(|v| *v as u8).collect(),
        _ => out
            .iter()
            .flat_map(|v| ((v << (16 - bits)) as u16).to_le_bytes())
            .collect(),
    }
}
/// Fowler's, Noll's and Vo's, in 64 bits.
pub fn sum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |sum, byte| {
        (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_become_pairs() {
        let shape = Shape::of("yuv420p", 3, 3).unwrap();
        assert_eq!(shape.long(), 9 + 8);
        let picture: Vec<u8> = (0..17).collect();
        let pairs = [9, 13, 10, 14, 11, 15, 12, 16];
        assert_eq!(packed(&picture, shape)[9..], pairs);
        let deep = Shape::of("yuv420p10le", 2, 2).unwrap();
        assert_eq!((deep.bits, deep.long()), (10, 12));
        assert_eq!(
            packed(&[1, 0, 2, 0, 3, 0, 4, 0, 255, 3, 0, 2], deep)[8..],
            [0xc0, 0xff, 0, 0x80]
        );
        let full = Shape::of("yuv444p", 2, 2).unwrap();
        // (A line between two, and a sample with half of its neighbours.)
        assert_eq!(
            packed(&[0, 0, 0, 0, 10, 20, 30, 41, 1, 1, 1, 1], full)[4..],
            [23, 1]
        );
        assert_eq!(Shape::of("gray", 2, 2), None);
    }
    #[test]
    fn sums_are_what_everybody_has() {
        assert_eq!(
            (sum(b""), sum(b"a")),
            (0xcbf2_9ce4_8422_2325, 0xaf63_dc4c_8601_ec8c)
        );
    }
}
