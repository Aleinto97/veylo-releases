//! The lines of a picture, made of those of its parts.

use super::{Colors, Frame, Part};
use crate::swdec::pictures::colors::{to_rgb, widen, Kind};
use crate::swdec::pictures::Rows;

/// Makes lines of the picture of those of its parts.
pub(super) struct Lines {
    wide: usize,
    /// Each part as wide as the picture.
    whole: [Vec<u8>; 4],
    sums: Vec<u16>,
    out: Vec<u8>,
}
impl Lines {
    pub fn new(frame: &Frame) -> Self {
        // (Where a part is made wider, up to three samples come out past the edge.)
        let room = frame.wide.next_multiple_of(16) + 16;
        Self {
            wide: frame.wide,
            whole: std::array::from_fn(|_| vec![0; room]),
            sums: vec![0; room],
            out: vec![0; frame.wide * 3],
        }
    }
    /// Gives the lines of a row of squares. The last one of them needs the first of the next row, and waits for it.
    pub fn give(&mut self, frame: &mut Frame, row: usize, is_last: bool, out: &mut impl Rows) {
        let high = 8 * frame.most[1];
        let from = (row * high).saturating_sub(1);
        let to = if is_last {
            frame.high
        } else {
            (row + 1) * high - 1
        };
        for y in from..to.min(frame.high) {
            for (part, whole) in frame.parts.iter().zip(&mut self.whole) {
                part.line(frame, row, y, &mut self.sums, whole);
            }
            self.paint(frame.colors);
            out.row(&self.out);
        }
        for part in &mut frame.parts {
            let stride = part.blocks * 8;
            let last = part.lines.len() - stride;
            part.lines.copy_within(last.., 0);
        }
    }
    fn paint(&mut self, colors: Colors) {
        let [a, b, c, d] = self.whole.each_ref().map(|whole| &whole[..self.wide]);
        match colors {
            Colors::Grey => {
                for (out, a) in self.out.chunks_exact_mut(3).zip(a) {
                    out.fill(*a);
                }
            }
            Colors::Rgb => interleave([a, b, c], &mut self.out),
            Colors::Ycc => to_rgb(Kind::Whole, [a, b, c], &mut self.out),
            Colors::Cmyk { leave } => {
                interleave([a, b, c], &mut self.out);
                over_black(d, leave, &mut self.out);
            }
            Colors::Ycck => {
                to_rgb(Kind::Whole, [a, b, c], &mut self.out);
                // (What comes out of this is what the inks cover.)
                self.out.iter_mut().for_each(|v| *v = 255 - *v);
                over_black(d, true, &mut self.out);
            }
        }
    }
}
fn interleave([a, b, c]: [&[u8]; 3], out: &mut [u8]) {
    for (((out, a), b), c) in out.chunks_exact_mut(3).zip(a).zip(b).zip(c) {
        out.copy_from_slice(&[*a, *b, *c]);
    }
}
/// What is left of the paper where there is black as well.
fn over_black(black: &[u8], leave: bool, out: &mut [u8]) {
    let kept = |v: u8| if leave { v } else { 255 - v };
    for (out, black) in out.chunks_exact_mut(3).zip(black) {
        for v in out {
            *v = ((u32::from(kept(*v)) * u32::from(kept(*black)) + 127) / 255) as u8;
        }
    }
}
impl Part {
    /// A line of it as wide as the picture: between its samples the others are made of the nearest ones, of which the
    /// nearer one counts three times.
    fn line(&self, frame: &Frame, row: usize, y: usize, sums: &mut [u16], out: &mut [u8]) {
        let (stride, [wide, high]) = (self.blocks * 8, frame.size_of(self));
        // Where a line of the part lies among those at work: the first is the last of the row above.
        let top = row * 8 * self.share[1];
        let line = |y: usize| {
            let at = (y.min(high - 1) + 1 - top) * stride;
            &self.lines[at..at + wide]
        };
        let [across, down] = [0, 1].map(|i| frame.most[i] / self.share[i]);
        let is_even = (0..2).all(|i| frame.most[i].is_multiple_of(self.share[i]));
        if !is_even || across > 2 || down > 2 {
            // (Hardly anybody makes such ones: the nearest sample will do.)
            let near = line(y * self.share[1] / frame.most[1]);
            for (x, out) in out[..frame.wide].iter_mut().enumerate() {
                *out = near[(x * self.share[0] / frame.most[0]).min(wide - 1)];
            }
            return;
        }
        let near = line(y / down);
        let far = match (down, y % 2) {
            (1, _) => near,
            (_, 0) => line((y / 2).saturating_sub(1)),
            _ => line(y / 2 + 1),
        };
        match (across, down) {
            (1, 1) => out[..wide].copy_from_slice(near),
            (1, _) => {
                let more = 1 + (y % 2) as u16;
                for ((out, near), far) in out.iter_mut().zip(near).zip(far) {
                    *out = ((3 * u16::from(*near) + u16::from(*far) + more) >> 2) as u8;
                }
            }
            (_, 1) => {
                for (sum, near) in sums.iter_mut().zip(near) {
                    *sum = u16::from(*near);
                }
                widen::<2>(&sums[..wide], [1, 2], out);
            }
            _ => {
                for ((sum, near), far) in sums.iter_mut().zip(near).zip(far) {
                    *sum = 3 * u16::from(*near) + u16::from(*far);
                }
                widen::<4>(&sums[..wide], [8, 7], out);
            }
        }
    }
}
