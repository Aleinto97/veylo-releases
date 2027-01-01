//! Pictures between their makers and the screen: those under way, and those whose turn it is to be
//! shown, until they are whole and packed as the renderer wants them.

use std::collections::VecDeque;
use std::sync::Arc;

use super::bands::{Frame, Sample};
use super::below_seek_floor;
use super::grain::Grain;
use super::noise::{Noise, Work};
use super::pack::{interleave_row_8, make_frame, FromRgb, Packed};
use crate::bitstream::PictureColor;
use crate::{PixelFormat, VideoFrame};

/// How a picture is to be shown, known when its bits come.
#[derive(Clone, Debug)]
pub(super) struct Looks {
    pub color: PictureColor,
    /// The part that is shown: left, top, width, height.
    pub crop: [usize; 4],
    /// The bits of a sample, of luma and of chroma.
    pub depth: [u32; 2],
    /// What is put on it for show.
    pub grain: Option<Arc<Grain>>,
    /// The same as AV1 has it: made to the bit, of the samples as they are.
    pub noise: Option<Arc<Noise>>,
    /// What stands for each number of one byte, of luma and of chroma, where a picture was made in a smaller
    /// range.
    pub levels: Option<Arc<[[u8; 256]; 2]>>,
}

/// A picture that is made, or being made.
pub(super) trait Whole: Send + Sync {
    /// All of it is there.
    fn ready(&self) -> bool;
    /// Until all of it is.
    fn wait(&self);
    /// The part that is shown. Waits for lines that are not there yet.
    fn pack(&self, looks: &Looks) -> Packed;
}
impl<S: Sample, N: Send + Sync> Whole for Frame<S, N> {
    fn ready(&self) -> bool {
        self.whole()
    }
    fn wait(&self) {
        Frame::wait(self);
    }
    fn pack(&self, looks: &Looks) -> Packed {
        let shape = self.shape;
        let kind = (shape.planes, shape.halved);
        let Some(noise) = &looks.noise else {
            return pack(kind, |c, y| self.line(c, y), looks);
        };
        // (32 lines after the other: so what has grain is still at hand when it is packed.)
        let mut packing = Packing::new::<S>(looks);
        let (mut work, mut made) = (Work::default(), <[Vec<S>; 3]>::default());
        let size = [shape.wide, shape.high];
        for number in 0..shape.high.div_ceil(32) {
            let line = |c, y| self.line(c, y);
            noise.onto(&mut work, (number, shape.planes), size, line, &mut made);
            let line = |c: usize, y: usize| {
                let (wide, down) = (shape.wide(c), shape.halved(c)[1]);
                &made[c][(y - ((number * 32) >> down)) * wide..][..wide]
            };
            packing.lines(
                kind,
                number * 32..(number * 32 + 32).min(shape.high),
                line,
                looks,
            );
        }
        packing.end::<S>()
    }
}

/// Chroma interleaved and at half the size, deeper samples with their value in the upper bits.
/// `line`: a line of a plane; of planes there are one or three, chroma halved so often.
pub(super) fn pack<'a, S: Sample>(
    kind: (usize, [u32; 2]),
    line: impl Fn(usize, usize) -> &'a [S],
    looks: &Looks,
) -> Packed {
    let mut packing = Packing::new::<S>(looks);
    packing.lines(kind, 0..looks.crop[3], line, looks);
    packing.end::<S>()
}
/// A picture that is being packed.
struct Packing {
    y_plane: Vec<u8>,
    uv_plane: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
}
impl Packing {
    fn new<S: Sample>(looks: &Looks) -> Self {
        let [_, _, wide, high] = looks.crop;
        let bytes = if S::SMALL { 1 } else { 2 };
        let (y_stride, uv_stride) = (wide * bytes, wide.div_ceil(2) * 2 * bytes);
        Self {
            y_plane: crate::pool::take_plane_writable(y_stride * high),
            uv_plane: crate::pool::take_plane_writable(uv_stride * high.div_ceil(2)),
            y_stride,
            uv_stride,
        }
    }
    /// Some lines of what is shown of it, from an even one on, and the chroma that belongs to them.
    fn lines<'a, S: Sample>(
        &mut self,
        kind: (usize, [u32; 2]),
        these: std::ops::Range<usize>,
        line: impl Fn(usize, usize) -> &'a [S],
        looks: &Looks,
    ) {
        if !looks.color.rgb || kind != (3, [0; 2]) || looks.depth[0] != looks.depth[1] {
            return self.put(kind, these, line, looks);
        }
        // Green, blue and red: some lines at a time, which are still at hand when they are packed.
        let way = FromRgb::new(&looks.color, looks.depth[0]);
        let (top, mut made) = (looks.crop[1], <[Vec<S>; 3]>::default());
        for start in these.clone().step_by(32) {
            let some = start..(start + 32).min(these.end);
            let wide = line(0, top + start).len();
            made.iter_mut()
                .for_each(|made| made.resize(wide * 32, S::default()));
            for (i, y) in some.clone().enumerate() {
                let [green, blue, red] = [0, 1, 2].map(|c| &line(c, top + y)[..wide]);
                let [luma, u, v] = made.each_mut().map(|made| &mut made[i * wide..][..wide]);
                for x in 0..wide {
                    let [a, b, c] = way.turn(green[x].get(), blue[x].get(), red[x].get());
                    (luma[x], u[x], v[x]) = (S::of(a), S::of(b), S::of(c));
                }
            }
            let line = |c: usize, y: usize| &made[c][(y - top - start) * wide..][..wide];
            self.put(kind, some, line, looks);
        }
    }
    /// The same of luma and chroma as they are.
    fn put<'a, S: Sample>(
        &mut self,
        (planes, halved): (usize, [u32; 2]),
        these: std::ops::Range<usize>,
        line: impl Fn(usize, usize) -> &'a [S],
        looks: &Looks,
    ) {
        let ([left, top, wide, high], depth) = (looks.crop, looks.depth);
        let up = depth.map(|depth| 16 - depth.min(16));
        let stride = self.y_stride.max(1);
        let out = &mut self.y_plane[these.start * stride..these.end * stride];
        for (out, y) in out.chunks_exact_mut(stride).zip(these.clone()) {
            put_line(out, &line(0, top + y)[left..][..wide], up[0]);
        }
        let these = these.start / 2..these.end.div_ceil(2);
        let stride = self.uv_stride.max(1);
        let pairs = &mut self.uv_plane[these.start * stride..these.end * stride];
        let pairs = pairs.chunks_exact_mut(stride);
        if planes == 1 {
            for out in pairs {
                if S::SMALL {
                    out.fill(0x80);
                } else {
                    out.as_chunks_mut::<2>().0.fill(0x8000u16.to_le_bytes());
                }
            }
            return;
        }
        let (left_c, top_c) = (left >> halved[0], top >> halved[1]);
        let (wide_c, high_c) = (
            (wide + (1 << halved[0]) - 1) >> halved[0],
            (high + (1 << halved[1]) - 1) >> halved[1],
        );
        let line = |c: usize, y: usize| &line(c, top_c + y)[left_c..][..wide_c];
        // Where chroma has all lines, two of them become one; and where it has all columns, half of them are left.
        let mut both = [vec![S::default(); wide_c], vec![S::default(); wide_c]];
        let mut half = [0; 2].map(|_| vec![S::default(); wide_c.div_ceil(2)]);
        for (out, y) in pairs.zip(these) {
            let mut lines = [0, 1].map(|c| {
                if halved[1] == 1 {
                    return line(c + 1, y);
                }
                line(c + 1, 2 * y)
            });
            if halved[1] == 0 {
                let last = (2 * y + 1).min(high_c - 1);
                for (c, mean) in both.iter_mut().enumerate() {
                    let two = lines[c].iter().zip(line(c + 1, last));
                    for (mean, (one, two)) in mean.iter_mut().zip(two) {
                        *mean = one.mean(*two);
                    }
                }
                lines = [&both[0], &both[1]];
            }
            if halved[0] == 0 {
                half.iter_mut()
                    .zip(lines)
                    .for_each(|(half, line)| halve(half, line));
                lines = [&half[0], &half[1]];
            }
            put_pairs(out, lines, up[1]);
        }
    }
    fn end<S: Sample>(self) -> Packed {
        Packed {
            format: if S::SMALL {
                PixelFormat::Nv12
            } else {
                PixelFormat::P010
            },
            y_plane: self.y_plane,
            y_stride: self.y_stride as u32,
            uv_plane: self.uv_plane,
            uv_stride: self.uv_stride as u32,
        }
    }
}
/// One byte to a sample, or two of its value times `2^up`.
fn put_line<S: Sample>(out: &mut [u8], line: &[S], up: u32) {
    if S::SMALL {
        for (out, v) in out.iter_mut().zip(line) {
            *out = v.get() as u8;
        }
    } else {
        for (out, v) in out.as_chunks_mut::<2>().0.iter_mut().zip(line) {
            *out = ((v.get() as u16) << up).to_le_bytes();
        }
    }
}
/// Pairs of the two planes of chroma.
fn put_pairs<S: Sample>(out: &mut [u8], [u, v]: [&[S]; 2], up: u32) {
    if S::SMALL {
        // (Bytes already: the vector unit has a way of its own for them.)
        let mut lines = [[0u8; 256]; 2];
        for (out, (u, v)) in out.chunks_mut(512).zip(u.chunks(256).zip(v.chunks(256))) {
            for (line, plane) in lines.iter_mut().zip([u, v]) {
                for (line, v) in line.iter_mut().zip(plane) {
                    *line = v.get() as u8;
                }
            }
            interleave_row_8(out, &lines[0][..u.len()], &lines[1][..v.len()]);
        }
        return;
    }
    let pairs = out.as_chunks_mut::<2>().0.as_chunks_mut::<2>().0;
    for ([one, two], (u, v)) in pairs.iter_mut().zip(u.iter().zip(v)) {
        *one = ((u.get() as u16) << up).to_le_bytes();
        *two = ((v.get() as u16) << up).to_le_bytes();
    }
}
/// Every other sample of a line, with half of its neighbours: as 4:2:0 lies, beside every other sample of luma.
fn halve<S: Sample>(out: &mut [S], line: &[S]) {
    let of =
        |before: S, own: S, after: S| S::of((before.get() + 2 * own.get() + after.get() + 2) >> 2);
    let Some((first, rest)) = line.split_first() else {
        return;
    };
    if let Some(out) = out.first_mut() {
        *out = of(*first, *first, *rest.first().unwrap_or(first));
    }
    // (Each pair is the one before a sample, and that.)
    let pairs = rest.as_chunks::<2>().0;
    let (Some(out), Some(next)) = (out.get_mut(1..), pairs.get(1..)) else {
        return;
    };
    for (out, ([before, own], [after, _])) in out.iter_mut().zip(pairs.iter().zip(next)) {
        *out = of(*before, *own, *after);
    }
    if let (Some(out), Some([before, own])) = (out.get_mut(pairs.len() - 1), pairs.last()) {
        *out = of(*before, *own, *rest.get(2 * pairs.len()).unwrap_or(own));
    }
}

struct Output {
    whole: Arc<dyn Whole>,
    looks: Looks,
    pts_secs: f64,
}
/// Pictures in the order they are shown, until they are whole.
#[derive(Default)]
pub(super) struct Reel {
    out: VecDeque<Output>,
    /// Nothing before this time is shown: a jump goes there.
    floor: Option<f64>,
    /// The last one before it, should nothing come after it.
    held: Option<Output>,
}
impl Reel {
    pub fn floor(&self) -> Option<f64> {
        self.floor
    }
    pub fn set_floor(&mut self, floor_secs: Option<f64>) {
        self.floor = floor_secs.filter(|f| f.is_finite());
        if self.floor.is_none() {
            self.held = None;
        }
    }
    /// It is a picture's turn.
    pub fn show(&mut self, whole: Arc<dyn Whole>, looks: Looks, pts_secs: f64) {
        let output = Output {
            whole,
            looks,
            pts_secs,
        };
        if below_seek_floor(self.floor, pts_secs) {
            self.held = Some(output);
        } else {
            self.held = None;
            self.out.push_back(output);
        }
    }
    /// The film is over. After a jump past its last picture this one is all there is to show.
    pub fn end(&mut self) {
        if self.out.is_empty() {
            self.out.extend(self.held.take());
        }
    }
    /// The next one, if it is whole, and as many as there are more than `most`. (No more than that: a
    /// player with several of them at hand asks for none for a while. Nothing would be made meanwhile,
    /// and those that come after them would be late.)
    pub fn ready(&mut self, most: usize) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        let whole = |out: &VecDeque<Output>| out.front().is_some_and(|o| o.whole.ready());
        while self.out.len() > most || frames.is_empty() && whole(&self.out) {
            let Some(output) = self.out.pop_front() else {
                break;
            };
            let looks = &output.looks;
            let mut packed = output.whole.pack(looks);
            if let Some(grain) = &looks.grain {
                // (The same picture has the same grain, however often it is shown.)
                grain.onto(&mut packed, looks, (output.pts_secs * 1000.0) as i64 as u32);
            }
            if let Some(levels) = &looks.levels {
                for (plane, level) in [&mut packed.y_plane, &mut packed.uv_plane]
                    .into_iter()
                    .zip(levels.iter())
                {
                    for v in plane.iter_mut() {
                        *v = level[usize::from(*v)];
                    }
                }
            }
            let (wide, high) = (looks.crop[2] as u32, looks.crop[3] as u32);
            let frame = make_frame(packed, wide, high, output.pts_secs, looks.color);
            frames.push(frame);
        }
        frames
    }
    pub fn clear(&mut self) {
        self.out.clear();
        self.held = None;
    }
}

/// Pictures that may not be whole yet, the oldest first.
#[derive(Default)]
pub(super) struct Flight(VecDeque<Arc<dyn Whole>>);
impl Flight {
    /// One more is under way; waits while there are more than `most`.
    pub fn begin(&mut self, picture: Arc<dyn Whole>, most: usize) {
        self.0.push_back(picture);
        while self.0.len() > most {
            if let Some(oldest) = self.0.pop_front() {
                oldest.wait();
            }
        }
        while self.0.front().is_some_and(|picture| picture.ready()) {
            self.0.pop_front();
        }
    }
}

/// How many threads make pictures of a size: as many as there are cores, and no more than what makes
/// up for the memory each picture under way takes. (After a jump all of them are needed, however few
/// pictures a second the film has; and a computer with two weak cores needs both for the film itself.
/// The rest of the player takes little.)
pub(super) fn threads(wide: u32, high: u32) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let large = u64::from(wide) * u64::from(high) > 1920 * 1088;
    cores.clamp(2, if large { 6 } else { 4 })
}

/// How many pictures may wait to be shown while they are made, of a video with so many a second. A
/// film needs no more than a few, and each is 25 MB in 4K; one with more to do takes all threads. (After
/// a jump none of them is shown before its place is reached: then all threads work anyway. A processor of
/// 32 bits, as televisions have it, is so slow that a film needs all four cores.)
pub(super) fn ahead(fps: f64, threads: usize) -> usize {
    let film = fps > 0.0 && fps <= 35.0;
    let few = if cfg!(target_pointer_width = "32") {
        4
    } else {
        3
    };
    threads.min(if film { few } else { usize::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;
    use crate::swdec::bands::{Shape, Shelf};

    /// Whatever the chroma, a picture is packed as its definition says, also into planes that held another one.
    #[test]
    fn a_picture_is_packed_as_it_should() {
        fn check<S: Sample>(rng: &mut Rng, depth: u32) {
            for (planes, halved) in [(1, [1, 1]), (3, [1, 1]), (3, [1, 0]), (3, [0, 0])] {
                let (wide, high) = (38, 22);
                let shape = Shape {
                    wide,
                    high,
                    planes,
                    halved,
                    band: 3,
                    room: 0,
                };
                let shelf: Arc<Shelf<S>> = Arc::default();
                let frame = Frame::<S, ()>::new(shape, 1, 0, &shelf);
                for i in 0..shape.bands() {
                    let mut band = shelf.take(shape);
                    for v in band.iter_mut().flatten() {
                        *v = S::of(rng.below(1 << depth) as i32);
                    }
                    frame.give(i, band);
                }
                let looks = Looks {
                    color: PictureColor::default(),
                    crop: [0, 0, wide, high],
                    depth: [depth; 2],
                    grain: None,
                    noise: None,
                    levels: None,
                };
                let of = |c: usize, x: usize, y: usize| frame.line(c, y)[x].get();
                // Chroma lies beside every other sample of luma, and between two lines of it.
                let lines = |c: usize, x: usize, y: usize| match halved[1] {
                    1 => of(c, x, y),
                    _ => (of(c, x, 2 * y) + of(c, x, 2 * y + 1) + 1) >> 1,
                };
                let chroma = |c: usize, x: usize, y: usize| match (planes, halved[0]) {
                    (1, _) => 1 << (depth - 1),
                    (_, 1) => lines(c, x, y),
                    _ => {
                        let beside = [(2 * x).max(1) - 1, 2 * x, (2 * x + 1).min(wide - 1)];
                        let [a, b, d] = beside.map(|x| lines(c, x, y));
                        (a + 2 * b + d + 2) >> 2
                    }
                };
                let bytes = |v: i32| match S::SMALL {
                    true => vec![v as u8],
                    false => ((v as u16) << (16 - depth)).to_le_bytes().to_vec(),
                };
                let places = |wide: usize, high: usize| {
                    (0..high).flat_map(move |y| (0..wide).map(move |x| (x, y)))
                };
                let luma: Vec<u8> = places(wide, high)
                    .flat_map(|(x, y)| bytes(of(0, x, y)))
                    .collect();
                let pairs: Vec<u8> = places(wide / 2, high / 2)
                    .flat_map(|(x, y)| [bytes(chroma(1, x, y)), bytes(chroma(2, x, y))])
                    .flatten()
                    .collect();
                for _ in 0..3 {
                    let mut packed = frame.pack(&looks);
                    assert!(packed.y_plane == luma, "{planes} {halved:?} {depth}");
                    assert!(packed.uv_plane == pairs, "{planes} {halved:?} {depth}");
                    // (Its planes go back to where the next ones come from.)
                    packed.y_plane.fill(0xee);
                    packed.uv_plane.fill(0xee);
                }
            }
        }
        let mut rng = Rng(11);
        check::<u8>(&mut rng, 8);
        for depth in [10, 12] {
            check::<u16>(&mut rng, depth);
        }
    }

    /// Green, blue and red come to the luma and chroma that a screen turns back into them.
    #[test]
    fn a_screen_that_was_recorded_has_its_own_colours() {
        use crate::{ColorRange, ColorSpace};
        fn check<S: Sample>(depth: u32, color: PictureColor) {
            let shape = Shape {
                wide: 70,
                high: 66,
                planes: 3,
                halved: [0, 0],
                band: 3,
                room: 0,
            };
            // Tones of one colour in each square of 10, so that chroma can be told at its middle.
            let tone = |c: usize, x: usize, y: usize| {
                let most = match color.color_range {
                    ColorRange::Full => 255,
                    ColorRange::Limited => 235,
                };
                let least = 255 - most;
                let v = (x / 10 * 97 + y / 10 * 41 + c * 83) % 256;
                (v.clamp(least, most) as i32) << (depth - 8)
            };
            let shelf: Arc<Shelf<S>> = Arc::default();
            let frame = Frame::<S, ()>::new(shape, 1, 0, &shelf);
            for i in 0..shape.bands() {
                let mut band = shelf.take(shape);
                for (c, plane) in band.iter_mut().enumerate() {
                    for (at, v) in plane.iter_mut().enumerate() {
                        *v = S::of(tone(c, at % 70, i * 8 + at / 70));
                    }
                }
                frame.give(i, band);
            }
            let looks = Looks {
                color,
                crop: [10, 10, 60, 56],
                depth: [depth; 2],
                grain: None,
                noise: None,
                levels: None,
            };
            let packed = frame.pack(&looks);
            let at = |plane: &[u8], i: usize| match S::SMALL {
                true => f64::from(plane[i]),
                false => {
                    let two = [plane[2 * i], plane[2 * i + 1]];
                    f64::from(u16::from_le_bytes(two) >> (16 - depth))
                }
            };
            let (red, blue) = match color.color_space {
                ColorSpace::Bt601 => (0.299, 0.114),
                _ => (0.2126, 0.0722),
            };
            let unit = f64::from(1 << (depth - 8));
            // From 0 to 1, and from -1/2 to 1/2.
            let [luma, chroma] = match color.color_range {
                ColorRange::Full => [
                    (0.0, 256.0 * unit - 1.0),
                    (128.0 * unit, 256.0 * unit - 1.0),
                ],
                ColorRange::Limited => [(16.0 * unit, 219.0 * unit), (128.0 * unit, 224.0 * unit)],
            };
            for (x, y) in (0..6).flat_map(|x| (0..5).map(move |y| (x * 10 + 4, y * 10 + 4))) {
                let y_ = (at(&packed.y_plane, y * 60 + x) - luma.0) / luma.1;
                let pair = y / 2 * 60 + x;
                let u = (at(&packed.uv_plane, pair) - chroma.0) / chroma.1;
                let v = (at(&packed.uv_plane, pair + 1) - chroma.0) / chroma.1;
                let r = y_ + 2.0 * (1.0 - red) * v;
                let b = y_ + 2.0 * (1.0 - blue) * u;
                let g = (y_ - red * r - blue * b) / (1.0 - red - blue);
                for (c, got) in [g, b, r].into_iter().enumerate() {
                    let want = (f64::from(tone(c, x + 10, y + 10)) - luma.0) / luma.1;
                    let off = (got - want).abs() * luma.1;
                    assert!(off < 2.0, "{depth} {x} {y} {c}: {got} for {want}");
                }
            }
        }
        for (color_space, color_range) in [
            (ColorSpace::Bt709, ColorRange::Full),
            (ColorSpace::Bt601, ColorRange::Limited),
        ] {
            let color = PictureColor {
                color_space,
                color_range,
                rgb: true,
                ..PictureColor::default()
            };
            check::<u8>(8, color);
            check::<u16>(10, color);
        }
    }
}
