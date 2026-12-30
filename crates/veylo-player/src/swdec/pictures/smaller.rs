//! Pictures in another size, line by line.

use super::{Picture, Rows};

/// Every point of a smaller picture is the mean of what lies under it, where a point that lies there in part counts by
/// that part; in a larger one it lies between two and has something of both. What is to be seen through counts less for
/// the colour of a point, and what cannot be seen at all not at all.
pub(super) struct Smaller {
    parts: usize,
    from: [usize; 2],
    to: [usize; 2],
    columns: Vec<Share>,
    lines: Vec<Share>,
    /// Which line comes next, and which one is made.
    next: usize,
    line: usize,
    /// The line that came last in its new width, and the one before it.
    narrow: [Vec<f32>; 2],
    /// Of the one that is made.
    sums: Vec<f32>,
    out: Vec<u8>,
}
/// Of which old points a new one is made. Those between the first and the last count whole, these by what is given, and
/// all is multiplied by the last number, so that they come to one.
#[derive(Clone, Copy, Debug)]
struct Share {
    from: usize,
    count: usize,
    first: f32,
    last: f32,
    each: f32,
}
impl Share {
    fn of(&self, which: usize) -> f32 {
        self.each
            * match which {
                0 => self.first,
                i if i + 1 == self.count => self.last,
                _ => 1.0,
            }
    }
}
/// How `from` points come to `to`.
fn shares(from: usize, to: usize) -> Vec<Share> {
    let ratio = from as f64 / to as f64;
    let larger = |i: usize| {
        let middle = ((i as f64 + 0.5) * ratio - 0.5).clamp(0.0, (from - 1) as f64);
        let (at, part) = (middle as usize, middle.fract() as f32);
        Share {
            from: at,
            count: 2.min(from - at),
            first: if at + 1 < from { 1.0 - part } else { 1.0 },
            last: part,
            each: 1.0,
        }
    };
    let smaller = |i: usize| {
        let (begin, end) = (i as f64 * ratio, (i + 1) as f64 * ratio);
        let first = (begin as usize).min(from - 1);
        // (A hair of a point is none.)
        let past = ((end - 1e-6).ceil() as usize).clamp(first + 1, from);
        let part = |of: f64| of.clamp(0.0, 1.0);
        let (before, after) = (
            part((first + 1) as f64 - begin),
            part(end - (past - 1) as f64),
        );
        let count = past - first;
        let whole = match count {
            1 => before,
            _ => before + (count - 2) as f64 + after,
        };
        Share {
            from: first,
            count,
            first: before as f32,
            last: after as f32,
            each: (1.0 / whole) as f32,
        }
    };
    match from >= to {
        true => (0..to).map(smaller).collect(),
        false => (0..to).map(larger).collect(),
    }
}
impl Smaller {
    pub fn new(from: [usize; 2], to: [usize; 2], parts: usize) -> Self {
        let is_same = from == to;
        let room = if is_same { 0 } else { to[0] * parts };
        let shares = |i: usize| match is_same {
            true => Vec::new(),
            false => shares(from[i], to[i]),
        };
        Self {
            parts,
            from,
            to,
            columns: shares(0),
            lines: shares(1),
            next: 0,
            line: 0,
            narrow: [vec![0.0; room], vec![0.0; room]],
            sums: vec![0.0; room],
            out: Vec::with_capacity(to[0] * to[1] * parts),
        }
    }
    /// (What never came is black.)
    pub fn done(mut self) -> Picture {
        self.out.resize(self.to[0] * self.to[1] * self.parts, 0);
        Picture {
            wide: self.to[0],
            high: self.to[1],
            parts: self.parts,
            bytes: self.out,
        }
    }
    fn add(&mut self, which: usize, weight: f32) {
        for (sum, part) in self.sums.iter_mut().zip(&self.narrow[which]) {
            *sum += part * weight;
        }
    }
    fn finish(&mut self) {
        if self.parts == 3 {
            self.out
                .extend(self.sums.iter().map(|sum| (sum + 0.5) as u8));
        } else {
            for [red, green, blue, seen] in self.sums.as_chunks::<4>().0 {
                let color = |sum: f32| (sum / seen.max(1e-6) + 0.5) as u8;
                let seen = (seen + 0.5) as u8;
                self.out
                    .extend([color(*red), color(*green), color(*blue), seen]);
            }
        }
        self.sums.fill(0.0);
        self.line += 1;
    }
}
impl Rows for Smaller {
    fn row(&mut self, line: &[u8]) {
        if self.from == self.to {
            return self.out.extend_from_slice(line);
        }
        let y = self.next;
        self.next += 1;
        self.narrow.swap(0, 1);
        match self.parts {
            3 => narrow::<3>(line, &self.columns, &mut self.narrow[0]),
            _ => narrow::<4>(line, &self.columns, &mut self.narrow[0]),
        }
        while let Some(share) = self.lines.get(self.line).copied() {
            if y < share.from {
                return;
            }
            self.add(0, share.of(y - share.from));
            if y + 1 < share.from + share.count {
                return;
            }
            self.finish();
            // (In a larger picture several lines lie between the same two.)
            if let Some(next) = self.lines.get(self.line).filter(|next| next.from < y) {
                self.add(1, next.of(0));
            }
        }
    }
}
/// A line in its new width. Of four parts the colours are multiplied by how much is to be seen of them.
fn narrow<const N: usize>(line: &[u8], columns: &[Share], out: &mut [f32]) {
    let points = line.as_chunks::<N>().0;
    let part = |point: &[u8; N]| -> [u32; N] {
        let seen = if N == 4 { u32::from(point[N - 1]) } else { 1 };
        std::array::from_fn(|i| match (N, i) {
            (4, 3) => seen,
            _ => u32::from(point[i]) * seen,
        })
    };
    for (share, out) in columns.iter().zip(out.as_chunks_mut::<N>().0) {
        let Some((first, more)) = points[share.from..share.from + share.count].split_first() else {
            continue;
        };
        let mut sums = part(first).map(|v| v as f32 * share.first);
        if let Some((last, between)) = more.split_last() {
            let mut whole = part(last).map(|v| v as f32 * share.last);
            let mut inner = [0; N];
            for point in between {
                let point = part(point);
                (0..N).for_each(|i| inner[i] += point[i]);
            }
            (0..N).for_each(|i| whole[i] += inner[i] as f32);
            (0..N).for_each(|i| sums[i] += whole[i]);
        }
        *out = sums.map(|sum| sum * share.each);
    }
}
