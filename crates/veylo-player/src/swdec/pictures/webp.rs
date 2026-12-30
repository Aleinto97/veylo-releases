//! WebP (RFC 9649): a key picture of VP8, with how much is to be seen of it beside it, or the kind that loses nothing.
//! Of one that moves the first picture.

use super::colors::{to_rgb, widen, Kind};
use super::{lossless, Picture, Rows, MOST_BYTES};
use crate::swdec::vp8::key;

pub(super) fn is_one(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
}

pub(super) fn read<R: Rows>(
    bytes: &[u8],
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let rest = bytes.get(12..)?;
    let moves = match piece(&mut { rest })? {
        (b"VP8X", head) => head.first()? & 2 != 0,
        _ => false,
    };
    match moves {
        true => first_of_many(rest, begin),
        false => still(rest, begin),
    }
}
/// The picture among these pieces.
fn still<R: Rows>(
    mut rest: &[u8],
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let mut seen = None;
    loop {
        match piece(&mut rest)? {
            (b"ALPH", body) => seen = Some(body),
            (b"VP8 ", body) => return with_loss(body, seen, begin),
            (b"VP8L", body) => return without_loss(body, begin),
            _ => {}
        }
    }
}
/// The next piece of a file: its name and what is in it.
fn piece<'a>(rest: &mut &'a [u8]) -> Option<(&'a [u8; 4], &'a [u8])> {
    let (name, more) = rest.split_first_chunk::<4>()?;
    let (size, more) = more.split_first_chunk::<4>()?;
    let size = u32::from_le_bytes(*size) as usize;
    let body = more.get(..size)?;
    // (An odd one has a byte more, which the last of a file may lack.)
    *rest = more.get(size + size % 2..).unwrap_or_default();
    Some((name, body))
}
fn three_bytes(body: &[u8], at: usize) -> Option<usize> {
    let bytes = body.get(at..at + 3)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]) as usize)
}

/// The first picture of one that moves.
fn first_of_many<R: Rows>(
    mut rest: &[u8],
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let (_, head) = piece(&mut rest)?;
    let first = loop {
        if let (b"ANMF", body) = piece(&mut rest)? {
            break body;
        }
    };
    let size = [three_bytes(head, 4)? + 1, three_bytes(head, 7)? + 1];
    let [x, y] = [2 * three_bytes(first, 0)?, 2 * three_bytes(first, 3)?];
    let own = [three_bytes(first, 6)? + 1, three_bytes(first, 9)? + 1];
    let first = first.get(16..)?;
    if [x, y] == [0, 0] && own == size {
        return still(first, begin);
    }
    if x + own[0] > size[0] || y + own[1] > size[1] {
        return None;
    }
    // It lies on a ground where nothing is to be seen.
    let made = still(first, |found, parts| {
        let is_fine = found == own && own[0] * own[1] <= MOST_BYTES / 4;
        is_fine.then(|| Whole(Vec::with_capacity(own[0] * own[1] * parts), parts))
    })?;
    let made = Picture::new(own[0], own[1], made.1, made.0)?.with_four();
    let mut out = begin(size, 4)?;
    let mut line = vec![0; size[0] * 4];
    (0..y).for_each(|_| out.row(&line));
    for own in made.bytes.chunks_exact(own[0] * 4) {
        line[x * 4..][..own.len()].copy_from_slice(own);
        out.row(&line);
    }
    line.fill(0);
    (y + own[1]..size[1]).for_each(|_| out.row(&line));
    Some(out)
}
/// All lines of a picture.
struct Whole(Vec<u8>, usize);
impl Rows for Whole {
    fn row(&mut self, line: &[u8]) {
        self.0.extend_from_slice(line);
    }
}

/// A key picture of VP8. `seen`: how much is to be seen of each point.
fn with_loss<R: Rows>(
    data: &[u8],
    seen: Option<&[u8]>,
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let ([wide, high], frame) = key::whole(data, true).ok()?;
    let seen = match seen {
        Some(seen) => Some(how_much(seen, [wide, high])?),
        None => None,
    };
    let parts = if seen.is_some() { 4 } else { 3 };
    let mut out = begin([wide, high], parts)?;
    let mut line = vec![0; wide * parts];
    let mut sums = vec![0; wide.div_ceil(2)];
    let mut colors = [0, 1].map(|_| vec![0; wide + 1]);
    for y in 0..high {
        // Of colour there is half as much both ways: the nearest line counts three times, that behind it once.
        let near = y / 2;
        let far = match y % 2 {
            0 => near.saturating_sub(1),
            _ => (near + 1).min(high.div_ceil(2) - 1),
        };
        for (i, color) in colors.iter_mut().enumerate() {
            let (near, far) = (frame.line(1 + i, near), frame.line(1 + i, far));
            for ((sum, near), far) in sums.iter_mut().zip(near).zip(far) {
                *sum = 3 * u16::from(*near) + u16::from(*far);
            }
            widen::<4>(&sums, [8, 8], color);
        }
        let whole = [frame.line(0, y), &colors[0], &colors[1]].map(|line| &line[..wide]);
        to_rgb(Kind::Video, whole, &mut line[..wide * 3]);
        if let Some(seen) = &seen {
            // (From the last one on, so that none is written over before it is moved.)
            for (x, seen) in seen[y * wide..][..wide].iter().enumerate().rev() {
                line.copy_within(3 * x..3 * x + 3, 4 * x);
                line[4 * x + 3] = *seen;
            }
        }
        out.row(&line);
    }
    Some(out)
}
/// How much is to be seen of each point (2.7.1.2).
fn how_much(body: &[u8], [wide, high]: [usize; 2]) -> Option<Vec<u8>> {
    let (how, data) = body.split_first()?;
    let mut all = match how & 3 {
        0 => data.get(..wide * high)?.to_vec(),
        1 => {
            let points = lossless::read(data, [wide, high])?;
            points.into_iter().map(|point| (point >> 8) as u8).collect()
        }
        _ => return None,
    };
    // Each may be what it differs by from the one to the left, the one above, or what both make expect.
    let how = how >> 2 & 3;
    if how == 0 {
        return Some(all);
    }
    let mut left = 0;
    for v in &mut all[..wide] {
        left = v.wrapping_add(left);
        *v = left;
    }
    for y in 1..high {
        let (above, line) = all.split_at_mut(y * wide);
        let above = &above[(y - 1) * wide..];
        if how == 2 {
            for (v, up) in line.iter_mut().zip(above) {
                *v = v.wrapping_add(*up);
            }
            continue;
        }
        let (mut left, mut corner) = (above[0], above[0]);
        for (v, up) in line.iter_mut().zip(above) {
            let expected = match how {
                1 => left,
                _ => (i16::from(left) + i16::from(*up) - i16::from(corner)).clamp(0, 255) as u8,
            };
            left = v.wrapping_add(expected);
            (*v, corner) = (left, *up);
        }
    }
    Some(all)
}

fn without_loss<R: Rows>(
    data: &[u8],
    begin: impl FnOnce([usize; 2], usize) -> Option<R>,
) -> Option<R> {
    let ([mark, head @ ..], rest) = data.split_first_chunk::<5>()?;
    let head = u32::from_le_bytes(*head);
    if *mark != 0x2f || head >> 29 != 0 {
        return None;
    }
    let size = [head & 0x3fff, head >> 14 & 0x3fff].map(|n| n as usize + 1);
    let parts = if head >> 28 & 1 == 1 { 4 } else { 3 };
    let mut out = begin(size, parts)?;
    let points = lossless::read(rest, size)?;
    let mut line = vec![0; size[0] * parts];
    for points in points.chunks_exact(size[0]) {
        // (Red, green, blue and how much is to be seen, from the top.)
        let points = points
            .iter()
            .map(|point| point.rotate_left(8).to_be_bytes());
        match parts {
            3 => {
                for (out, [red, green, blue, _]) in
                    line.as_chunks_mut::<3>().0.iter_mut().zip(points)
                {
                    *out = [red, green, blue];
                }
            }
            _ => {
                for (out, point) in line.as_chunks_mut::<4>().0.iter_mut().zip(points) {
                    *out = point;
                }
            }
        }
        out.row(&line);
    }
    Some(out)
}
