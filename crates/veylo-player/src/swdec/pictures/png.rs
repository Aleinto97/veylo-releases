//! PNG (https://www.w3.org/TR/png-3): of every kind, as eight bits a part.

use super::{Rows, MOST_BYTES, MOST_SIDE};
use crate::swdec::lanes::I16x8;
use veylo_base::inflate;

const BEGIN: [u8; 8] = *b"\x89PNG\r\n\x1a\n";

pub(super) fn is_one(bytes: &[u8]) -> bool {
    bytes.starts_with(&BEGIN)
}
/// What a point is made of.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Grey,
    Rgb,
    Palette,
    GreyClear,
    RgbClear,
}
impl Kind {
    fn parts(self) -> usize {
        match self {
            Self::Grey | Self::Palette => 1,
            Self::GreyClear => 2,
            Self::Rgb => 3,
            Self::RgbClear => 4,
        }
    }
}
struct Head {
    size: [usize; 2],
    bits: usize,
    kind: Kind,
    /// The picture comes in seven parts, each finer than the one before.
    in_parts: bool,
}
impl Head {
    fn read(body: &[u8]) -> Option<Self> {
        let (size, rest) = body.split_first_chunk::<8>()?;
        let number =
            |at: usize| u32::from_be_bytes([size[at], size[at + 1], size[at + 2], size[at + 3]]);
        let size = [number(0) as usize, number(4) as usize];
        let [bits, kind, 0, 0, in_parts] = *rest.first_chunk::<5>()? else {
            return None;
        };
        let (kind, all_bits): (_, &[u8]) = match kind {
            0 => (Kind::Grey, &[1, 2, 4, 8, 16]),
            2 => (Kind::Rgb, &[8, 16]),
            3 => (Kind::Palette, &[1, 2, 4, 8]),
            4 => (Kind::GreyClear, &[8, 16]),
            6 => (Kind::RgbClear, &[8, 16]),
            _ => return None,
        };
        let is_fine = size.iter().all(|n| (1..=MOST_SIDE).contains(n)) && all_bits.contains(&bits);
        (is_fine && in_parts < 2).then_some(Self {
            size,
            bits: usize::from(bits),
            kind,
            in_parts: in_parts == 1,
        })
    }
    /// The bytes of a line so wide.
    fn line(&self, wide: usize) -> usize {
        (wide * self.kind.parts() * self.bits).div_ceil(8)
    }
}
/// The columns and lines each part of a picture has: from where on, and each so far from the next.
const PARTS: [([usize; 2], [usize; 2]); 7] = [
    ([0, 0], [8, 8]),
    ([4, 0], [8, 8]),
    ([0, 4], [4, 8]),
    ([2, 0], [4, 4]),
    ([0, 2], [2, 4]),
    ([1, 0], [2, 2]),
    ([0, 1], [1, 2]),
];

/// What makes points of a line.
struct Painter<'a> {
    head: &'a Head,
    /// Colours by their number, with how much is to be seen of them.
    palette: [[u8; 4]; 256],
    /// The one colour that is not to be seen, as it comes.
    clear: Option<[u16; 3]>,
    /// Three, or four.
    parts: usize,
}

/// Reads it, and gives its lines to what `begin` makes of its size and of the parts of a point.
pub(super) fn read<R: Rows>(
    bytes: &[u8],
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let mut rest = bytes.strip_prefix(&BEGIN)?;
    let (mut head, mut packed) = (None::<Head>, Vec::new());
    let (mut palette, mut clear) = (None::<&[u8]>, None::<&[u8]>);
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let (name, after) = after.split_first_chunk::<4>()?;
        let (body, after) = after.split_at_checked(u32::from_be_bytes(*length) as usize)?;
        match name {
            b"IHDR" => head = Some(Head::read(body)?),
            b"PLTE" => palette = Some(body),
            b"tRNS" => clear = Some(body),
            // (Mostly there is one, and it need not be copied.)
            b"IDAT" => packed.push(body),
            b"IEND" => break,
            // (What has to be understood begins with a capital.)
            [first, ..] if first.is_ascii_uppercase() => return None,
            _ => {}
        }
        // (Four bytes prove it. What is damaged does not come out as it should all the same.)
        rest = after.get(4..)?;
    }
    let head = head?;
    let painter = Painter::new(&head, palette, clear)?;
    let [wide, high] = head.size;
    let line = |part: usize| {
        let (from, step) = PARTS[part];
        let size = [0, 1].map(|i| (head.size[i] + step[i] - 1 - from[i]) / step[i]);
        if size[0] == 0 {
            [0, 0]
        } else {
            size
        }
    };
    let room: usize = match head.in_parts {
        false => (1 + head.line(wide)) * high,
        true => (0..7)
            .map(line)
            .map(|[wide, high]| (1 + head.line(wide)) * high)
            .sum(),
    };
    // (Nothing can be packed smaller than to a thousandth part.)
    let there: usize = packed.iter().map(|some| some.len()).sum();
    if room > MOST_BYTES || room / 1032 > there {
        return None;
    }
    let all = match &packed[..] {
        [] => return None,
        [one] => inflate::zlib_of(one, room),
        many => inflate::zlib_of(&many.concat(), room),
    };
    let mut all = all?;
    let mut out = begin(head.size, painter.parts)?;
    if !head.in_parts {
        let mut points = vec![0; wide * painter.parts];
        unfiltered(&mut all, &head, wide, |_, line| {
            if painter.is_plain() {
                return out.row(line);
            }
            painter.paint(line, &mut points);
            out.row(&points);
        })?;
        return Some(out);
    }
    let mut whole = vec![0; wide * high * painter.parts];
    let mut rest = &mut all[..];
    for (i, (from, step)) in PARTS.into_iter().enumerate() {
        let [some, lines] = line(i);
        let (own, others) = rest.split_at_mut((1 + head.line(some)) * lines);
        rest = others;
        let mut points = vec![0; some * painter.parts];
        unfiltered(own, &head, some, |y, line| {
            painter.paint(line, &mut points);
            let to = &mut whole[(from[1] + y * step[1]) * wide * painter.parts..];
            let to = to
                .chunks_exact_mut(painter.parts)
                .skip(from[0])
                .step_by(step[0]);
            for (to, point) in to.zip(points.chunks_exact(painter.parts)) {
                to.copy_from_slice(point);
            }
        })?;
    }
    whole
        .chunks_exact(wide * painter.parts)
        .for_each(|line| out.row(line));
    Some(out)
}

/// Every line as it was before it was made easier to pack (9.2).
fn unfiltered(
    all: &mut [u8],
    head: &Head,
    wide: usize,
    mut give: impl FnMut(usize, &[u8]),
) -> Option<()> {
    let length = head.line(wide);
    // (How far back the same part of the point before is: a byte at least.)
    let back = (head.kind.parts() * head.bits).div_ceil(8);
    // (Above the first there is nothing.)
    let mut above = &vec![0; length][..];
    let mut lines = all.chunks_exact_mut(1 + length).enumerate().peekable();
    while let Some((y, line)) = lines.next() {
        let (how, line) = line.split_first_mut()?;
        if let (NEAREST, 3 | 4, Some((_, next))) = (*how, back, lines.peek_mut()) {
            // Two such lines are made at once.
            if next[0] == NEAREST {
                match back {
                    3 => two_by_nearest::<3>(line, &mut next[1..], above),
                    _ => two_by_nearest::<4>(line, &mut next[1..], above),
                }
                (*how, next[0]) = (0, 0);
            }
        }
        match (*how, back) {
            (0, _) => {}
            (2, _) => {
                for (v, up) in line.iter_mut().zip(above) {
                    *v = v.wrapping_add(*up);
                }
            }
            (how @ (1 | 3 | NEAREST), 1) => by_neighbours::<1>(how, line, above),
            (how @ (1 | 3 | NEAREST), 2) => by_neighbours::<2>(how, line, above),
            (how @ (1 | 3 | NEAREST), 3) => by_neighbours::<3>(how, line, above),
            (how @ (1 | 3 | NEAREST), 4) => by_neighbours::<4>(how, line, above),
            (how @ (1 | 3 | NEAREST), 6) => by_neighbours::<6>(how, line, above),
            (how @ (1 | 3 | NEAREST), 8) => by_neighbours::<8>(how, line, above),
            _ => return None,
        }
        give(y, line);
        above = line;
    }
    Some(())
}
/// The way by the nearest of three (Paeth's).
const NEAREST: u8 = 4;
/// What was taken off by the point before, by that and the one above, or by whichever of three is nearest.
fn by_neighbours<const N: usize>(how: u8, line: &mut [u8], above: &[u8]) {
    let (points, _) = line.as_chunks_mut::<N>();
    let (above, _) = above.as_chunks::<N>();
    let mut left = [0_u8; N];
    match how {
        1 => {
            for point in points {
                for i in 0..N {
                    point[i] = point[i].wrapping_add(left[i]);
                }
                left = *point;
            }
        }
        3 => {
            for (point, up) in points.iter_mut().zip(above) {
                for i in 0..N {
                    let mean = (u16::from(left[i]) + u16::from(up[i])) / 2;
                    point[i] = point[i].wrapping_add(mean as u8);
                }
                left = *point;
            }
        }
        _ => {
            let mut corner = [0_u8; N];
            for (point, up) in points.iter_mut().zip(above) {
                for i in 0..N {
                    left[i] = point[i].wrapping_add(nearest(left[i], up[i], corner[i]));
                }
                *point = left;
                corner = *up;
            }
        }
    }
}
/// Left and above less the corner is what one would expect. The nearest to that is the lesser of the two if the corner
/// is as large as the larger or nearly so, and the larger one the other way round; in between it is the corner itself.
#[inline(always)]
fn nearest(left: u8, up: u8, corner: u8) -> u8 {
    let (less, more) = (left.min(up), left.max(up));
    let middle = 3 * i16::from(corner) - i16::from(left) - i16::from(up);
    if middle >= i16::from(more) {
        less
    } else if middle <= i16::from(less) {
        more
    } else {
        corner
    }
}
/// Two lines one below the other by the nearest of three. Each point has to wait for the one before it; so the lower
/// line goes along, a point behind.
fn two_by_nearest<const N: usize>(one: &mut [u8], other: &mut [u8], above: &[u8]) {
    let (one, other) = (one.as_chunks_mut::<N>().0, other.as_chunks_mut::<N>().0);
    let above = above.as_chunks::<N>().0;
    let low = I16x8::all(255);
    // (The upper line in the lower half of each.)
    let nothing = I16x8::all(0);
    let (mut left, mut corner) = (nothing, nothing);
    let mut both = |points: [[u8; N]; 2], up: &[u8; N]| {
        let mut wide = [[0; 4]; 2];
        for (wide, point) in wide.iter_mut().zip(points) {
            wide[..N].copy_from_slice(&point);
        }
        let mut above = [0; 8];
        above[..N].copy_from_slice(up);
        let points = I16x8::of_bytes(*wide.as_flattened().first_chunk().expect("eight"));
        let up = I16x8::of_bytes(above).mix_low_4(left);
        let (less, more) = (left.min(up), left.max(up));
        let middle = corner.add(corner).add(corner).sub(left.add(up));
        let near = more.not_above(middle).choose(less, corner);
        let near = middle.not_above(less).choose(more, near);
        left = points.add(near).and(low);
        corner = up;
        let made = left.bytes();
        let half = |from: usize| -> [u8; N] { *made[from..].first_chunk().expect("a point") };
        [half(0), half(4)]
    };
    let mut before = None::<&mut [u8; N]>;
    for ((point, next), up) in one.iter_mut().zip(other).zip(above) {
        let lower = before.as_deref().copied().unwrap_or([0; N]);
        let [upper, lower] = both([*point, lower], up);
        *point = upper;
        if let Some(before) = before {
            *before = lower;
        }
        before = Some(next);
    }
    if let Some(before) = before {
        *before = both([[0; N], *before], &[0; N])[1];
    }
}

impl<'a> Painter<'a> {
    fn new(head: &'a Head, colors: Option<&[u8]>, clear: Option<&[u8]>) -> Option<Self> {
        let mut palette = [[0, 0, 0, 255]; 256];
        if head.kind == Kind::Palette {
            let colors = colors?.chunks_exact(3);
            for (to, color) in palette.iter_mut().zip(colors) {
                to[..3].copy_from_slice(color);
            }
            for (to, clear) in palette.iter_mut().zip(clear.unwrap_or_default()) {
                to[3] = *clear;
            }
        }
        let word = |at: usize| {
            let bytes = clear?.get(2 * at..2 * at + 2)?;
            Some(u16::from_be_bytes([bytes[0], bytes[1]]))
        };
        let one = match head.kind {
            Kind::Grey => word(0).map(|v| [v; 3]),
            Kind::Rgb => word(2).and_then(|blue| Some([word(0)?, word(1)?, blue])),
            _ => None,
        };
        let is_clear = match head.kind {
            Kind::Palette => clear.is_some(),
            Kind::GreyClear | Kind::RgbClear => true,
            _ => one.is_some(),
        };
        Some(Self {
            head,
            palette,
            clear: one,
            parts: if is_clear { 4 } else { 3 },
        })
    }
    /// Nothing is to be done with the points.
    fn is_plain(&self) -> bool {
        let is_so = matches!(self.head.kind, Kind::Rgb | Kind::RgbClear);
        is_so && self.head.bits == 8 && self.clear.is_none()
    }
    fn paint(&self, line: &[u8], out: &mut [u8]) {
        if self.is_plain() {
            return out.copy_from_slice(line);
        }
        let kind = self.head.kind;
        let to = out.chunks_exact_mut(self.parts);
        let part = |at: usize| -> u16 {
            match self.head.bits {
                16 => u16::from_be_bytes([line[2 * at], line[2 * at + 1]]),
                8 => u16::from(line[at]),
                bits => {
                    let byte = line[at * bits / 8];
                    u16::from(byte >> (8 - bits - at * bits % 8)) & ((1 << bits) - 1)
                }
            }
        };
        let eight = |v: u16| match self.head.bits {
            16 => ((u32::from(v) + 128) / 257) as u8,
            8 => v as u8,
            bits => (u32::from(v) * 255 / ((1 << bits) - 1)) as u8,
        };
        for (i, to) in to.enumerate() {
            let point = match kind {
                Kind::Palette => self.palette[usize::from(part(i))],
                Kind::Grey | Kind::GreyClear => {
                    let step = kind.parts();
                    let grey = part(i * step);
                    let seen = match (step, self.clear) {
                        (2, _) => eight(part(2 * i + 1)),
                        (_, Some([clear, ..])) if clear == grey => 0,
                        _ => 255,
                    };
                    let grey = eight(grey);
                    [grey, grey, grey, seen]
                }
                Kind::Rgb | Kind::RgbClear => {
                    let step = kind.parts();
                    let color = [0, 1, 2].map(|part_of| part(i * step + part_of));
                    let seen = match step {
                        4 => eight(part(4 * i + 3)),
                        _ if self.clear == Some(color) => 0,
                        _ => 255,
                    };
                    let [red, green, blue] = color.map(eight);
                    [red, green, blue, seen]
                }
            };
            to.copy_from_slice(&point[..self.parts]);
        }
    }
}

/// A picture as PNG: each line as what has changed from the one above.
pub(super) fn write(picture: &super::Picture) -> Vec<u8> {
    let length = picture.wide * picture.parts;
    let mut lines = Vec::with_capacity((1 + length) * picture.high);
    let mut above = &vec![0; length][..];
    for line in picture.bytes.chunks_exact(length) {
        lines.push(2);
        lines.extend(line.iter().zip(above).map(|(v, up)| v.wrapping_sub(*up)));
        above = line;
    }
    let mut out = BEGIN.to_vec();
    let mut put = |name: &[u8; 4], body: &[u8]| {
        out.extend((body.len() as u32).to_be_bytes());
        let from = out.len();
        out.extend(name);
        out.extend(body);
        let proof = inflate::crc(&out[from..]);
        out.extend(proof.to_be_bytes());
    };
    let mut head = Vec::new();
    head.extend((picture.wide as u32).to_be_bytes());
    head.extend((picture.high as u32).to_be_bytes());
    head.extend([8, if picture.parts == 4 { 6 } else { 2 }, 0, 0, 0]);
    put(b"IHDR", &head);
    put(b"IDAT", &inflate::to_zlib(&lines));
    put(b"IEND", &[]);
    out
}
