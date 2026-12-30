//! Pictures as the web has them: JPEG, PNG and WebP, read and written.
//!
//! Most are shown smaller than they come. So they are made smaller while they are read, line by line, and the whole
//! picture is nowhere where that can be helped.

mod colors;
mod jpeg;
mod lossless;
mod png;
mod smaller;
#[cfg(test)]
mod tests;
mod webp;

use smaller::Smaller;

/// No larger ones are read, nor any that take more memory than so on the way.
const MOST_SIDE: usize = 8192;
const MOST_BYTES: usize = 96 << 20;

/// Red, green and blue of every point, line after line, and how much is to be seen of it where it is not opaque all
/// over; eight bits each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub wide: usize,
    pub high: usize,
    /// Three, or four.
    pub parts: usize,
    pub bytes: Vec<u8>,
}
impl Picture {
    pub fn new(wide: usize, high: usize, parts: usize, bytes: Vec<u8>) -> Option<Self> {
        let is_whole = matches!(parts, 3 | 4) && bytes.len() == wide * high * parts;
        (is_whole && wide > 0 && high > 0).then_some(Self {
            wide,
            high,
            parts,
            bytes,
        })
    }
    /// The same in another size.
    pub fn in_size(&self, [wide, high]: [usize; 2]) -> Self {
        let mut out = Smaller::new([self.wide, self.high], [wide, high], self.parts);
        for line in self.bytes.chunks_exact(self.wide * self.parts) {
            out.row(line);
        }
        out.done()
    }
    /// The part of it that begins here and is so large.
    pub fn cut(&self, [x, y]: [usize; 2], [wide, high]: [usize; 2]) -> Self {
        let lines = self.bytes.chunks_exact(self.wide * self.parts);
        let of = x * self.parts..(x + wide) * self.parts;
        let bytes = lines.skip(y).take(high).flat_map(|line| &line[of.clone()]);
        Self {
            wide,
            high,
            parts: self.parts,
            bytes: bytes.copied().collect(),
        }
    }
    /// One of four parts to a point, each as this says for its place.
    pub fn drawn(wide: usize, high: usize, point: impl Fn(usize, usize) -> [u8; 4]) -> Self {
        let points = (0..high).flat_map(|y| (0..wide).map(move |x| (x, y)));
        Self {
            wide,
            high,
            parts: 4,
            bytes: points.flat_map(|(x, y)| point(x, y)).collect(),
        }
    }
    /// The points of one that has four parts to each (none of another).
    pub fn points(&self) -> &[[u8; 4]] {
        match self.parts {
            4 => self.bytes.as_chunks().0,
            _ => &[],
        }
    }
    pub fn points_mut(&mut self) -> &mut [[u8; 4]] {
        match self.parts {
            4 => self.bytes.as_chunks_mut().0,
            _ => &mut [],
        }
    }
    /// With four parts to each point, whatever it had.
    pub fn with_four(self) -> Self {
        if self.parts == 4 {
            return self;
        }
        let mut bytes = vec![255; self.wide * self.high * 4];
        let points = self.bytes.as_chunks::<3>().0;
        for (to, [red, green, blue]) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(points) {
            *to = [*red, *green, *blue, 255];
        }
        Self {
            parts: 4,
            bytes,
            ..self
        }
    }
}

impl Picture {
    /// As a file that loses nothing of it.
    pub fn as_png(&self) -> Vec<u8> {
        png::write(self)
    }
    /// As a small one that looks the same. `quality`: up to 100, as everybody counts it.
    pub fn as_jpeg(&self, quality: u8) -> Vec<u8> {
        jpeg::write(self, quality)
    }
}

/// Whoever takes the lines of a picture, from the top.
trait Rows {
    fn row(&mut self, line: &[u8]);
}

/// Reads a picture. `size` hears how large it is and how many parts a point has, and says how large it is wanted.
pub fn read(bytes: &[u8], size: impl FnOnce([usize; 2], usize) -> [usize; 2]) -> Option<Picture> {
    let to = |parts: usize| {
        move |from: [usize; 2]| {
            let [wide, high] = size(from, parts);
            let is_fine = wide.min(high) > 0 && wide.max(high) <= MOST_SIDE;
            is_fine.then(|| Smaller::new(from, [wide, high], parts))
        }
    };
    if jpeg::is_one(bytes) {
        return jpeg::read(bytes, to(3)).map(Smaller::done);
    }
    if png::is_one(bytes) {
        return png::read(bytes, |from, parts| to(parts)(from)).map(Smaller::done);
    }
    if webp::is_one(bytes) {
        return webp::read(bytes, |from, parts| to(parts)(from)).map(Smaller::done);
    }
    None
}
