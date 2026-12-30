//! A picture as a JPEG: light and both colours in full (nothing of them is left out between the points), all in one
//! pass, with codes made for this very picture.

use super::PLACES;
use crate::swdec::lanes::{turned, I16x8, Pair};
use crate::swdec::pictures::Picture;

/// The steps of annex K for light and for colour, line after line.
const LIGHT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const COLOR: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// `quality`: 1 to 100, as everybody counts it.
pub(in crate::swdec::pictures) fn write(picture: &Picture, quality: u8) -> Vec<u8> {
    let steps = [LIGHT, COLOR].map(|table| steps(&table, quality));
    let mut said = Said::default();
    let [across, down] = [picture.wide, picture.high].map(|n| n.div_ceil(8));
    let mut strip = Strip::new(across * 8);
    let by = [0, 1, 1].map(|which: usize| {
        let by = steps[which].map(|step| ((1 << 14) as f32 / f32::from(step)).round() as i16);
        *by.as_chunks::<8>()
            .0
            .first_chunk::<8>()
            .expect("eight of eight")
    });
    let mut before = [0; 3];
    for row in 0..down {
        strip.take(picture, row * 8);
        for column in 0..across {
            for (part, before) in before.iter_mut().enumerate() {
                let block = quantized(strip.block(part, column), &by[part]);
                said.block(usize::from(part > 0), &block, before);
            }
        }
    }

    let codes = said.counts.each_ref().map(Codes::of);
    let mut out = Vec::with_capacity(1024 + said.all.len() * 2);
    out.extend([0xff, 0xd8]);
    segment(&mut out, 0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (which, steps) in steps.iter().enumerate() {
        let mut body = vec![which as u8];
        body.extend(PLACES[..64].iter().map(|place| steps[usize::from(*place)]));
        segment(&mut out, 0xdb, &body);
    }
    let [high, wide] = [picture.high, picture.wide].map(|n| (n as u16).to_be_bytes());
    let mut body = vec![8, high[0], high[1], wide[0], wide[1], 3];
    body.extend([1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
    segment(&mut out, 0xc0, &body);
    for (which, codes) in codes.iter().enumerate() {
        // (Of light and of colour, and in each the first coefficient's and the others'.)
        let mut body = vec![((which as u8 % 2) << 4) | (which as u8 / 2)];
        body.extend(codes.many);
        body.extend(&codes.values);
        segment(&mut out, 0xc4, &body);
    }
    segment(&mut out, 0xda, &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
    let mut bits = Bits::of(out);
    for one in &said.all {
        let (which, value, size) = (one >> 24, one >> 16 & 0xff, one >> 16 & 15);
        let (code, long) = codes[which as usize].codes[value as usize];
        bits.put(
            u32::from(code) << size | one & 0xffff,
            u32::from(long) + size,
        );
    }
    bits.end()
}
fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend([0xff, marker]);
    out.extend((body.len() as u16 + 2).to_be_bytes());
    out.extend(body);
}
/// The steps for a quality, column after column as the coefficients lie in a block.
fn steps(table: &[u8; 64], quality: u8) -> [u8; 64] {
    let quality = u32::from(quality.clamp(1, 100));
    let percent = if quality < 50 {
        5000 / quality
    } else {
        200 - 2 * quality
    };
    std::array::from_fn(|i| {
        let step = u32::from(table[i % 8 * 8 + i / 8]);
        ((step * percent + 50) / 100).clamp(1, 255) as u8
    })
}

/// Eight lines of a picture: light and two colours, around zero, in sixteenths.
struct Strip {
    wide: usize,
    parts: [Vec<i16>; 3],
}
impl Strip {
    fn new(wide: usize) -> Self {
        Self {
            wide,
            parts: std::array::from_fn(|_| vec![0; wide * 8]),
        }
    }
    /// The lines from this one on. (Beyond its edges a picture goes on as it ends.)
    fn take(&mut self, picture: &Picture, from: usize) {
        for y in 0..8 {
            let line = (from + y).min(picture.high - 1) * picture.wide * picture.parts;
            let line = &picture.bytes[line..line + picture.wide * picture.parts];
            let mut parts = self
                .parts
                .iter_mut()
                .map(|part| &mut part[y * self.wide..][..self.wide]);
            let parts = [(); 3].map(|_| parts.next().expect("three parts").as_chunks_mut::<8>().0);
            match picture.parts {
                3 => light_and_colors(line.as_chunks::<3>().0, parts),
                _ => light_and_colors(line.as_chunks::<4>().0, parts),
            }
        }
    }
    #[inline(always)]
    fn block(&self, part: usize, column: usize) -> [I16x8; 8] {
        let mut rows = [I16x8::all(0); 8];
        for (row, line) in rows
            .iter_mut()
            .zip(self.parts[part].chunks_exact(self.wide))
        {
            *row = I16x8::of(line.as_chunks::<8>().0[column]);
        }
        rows
    }
}
/// (JFIF 1.02.)
fn light_and_colors<const N: usize>(points: &[[u8; N]], [light, blue, red]: [&mut [[i16; 8]]; 3]) {
    let by = |[r, g, b, level]: [i16; 4]| (Pair::of([r, g]), Pair::of([b, level]));
    let to_light = by([9_798, 19_235, 3_736, -1 << 14]);
    let to_blue = by([-5_529, -10_855, 1 << 14, 0]);
    let to_red = by([1 << 14, -13_720, -2_664, 0]);
    let level = I16x8::all(256);
    let (many, rest) = points.as_chunks::<8>();
    let mut last = [points[points.len() - 1]; 8];
    last[..rest.len()].copy_from_slice(rest);
    let all = many.iter().chain((!rest.is_empty()).then_some(&last));
    for (((points, light), blue), red) in all.zip(light).zip(blue).zip(red) {
        let mut parts = [[0; 8]; 3];
        for (i, point) in points.iter().enumerate() {
            (parts[0][i], parts[1][i], parts[2][i]) = (point[0], point[1], point[2]);
        }
        let [r, g, b] = parts.map(I16x8::of_bytes);
        let sum = |by: (Pair, Pair)| {
            let [low, high] = b.more_products(level, by.1, r.products(g, by.0));
            low.narrow_rounded::<11>(high).get()
        };
        (*light, *blue, *red) = (sum(to_light), sum(to_blue), sum(to_red));
    }
}

/// The coefficients of a block (A.3.3) in steps, column after column. `by`: 2^14 in each of these.
#[inline(always)]
fn quantized(block: [I16x8; 8], by: &[[i16; 8]; 8]) -> [[i16; 8]; 8] {
    let block = waves(turned(waves(block)));
    let mut out = [[0; 8]; 8];
    for ((out, line), by) in out.iter_mut().zip(block).zip(by) {
        // (The nearest whole number.)
        let [low, high] = line.each_by(I16x8::of(*by), I16x8::all(512), I16x8::all(256));
        *out = low.narrow_down::<18>(high).get();
    }
    out
}
/// Eight columns of eight samples each become waves.
#[inline(always)]
fn waves(rows: [I16x8; 8]) -> [I16x8; 8] {
    // Half the cosine of 1 to 7 sixteenths of a half turn, in parts of 2^15; the fourth stands for the level as well.
    const C: [i16; 8] = [0, 16_069, 15_137, 13_623, 11_585, 9_102, 6_270, 3_196];
    let [a, b, c, d, e, f, g, h] = rows;
    let [sum_a, sum_b, sum_c, sum_d] = [a.add(h), b.add(g), c.add(f), d.add(e)];
    let [a, b, c, d] = [a.sub(h), b.sub(g), c.sub(f), d.sub(e)];
    let two = |a: I16x8, b: I16x8, by: [i16; 2]| {
        let [low, high] = a.products(b, Pair::of(by));
        low.narrow_rounded::<15>(high)
    };
    let four = |by: [i16; 4]| {
        let some = a.products(b, Pair::of([by[0], by[1]]));
        let [low, high] = c.more_products(d, Pair::of([by[2], by[3]]), some);
        low.narrow_rounded::<15>(high)
    };
    let (outer, inner) = (sum_a.add(sum_d), sum_b.add(sum_c));
    let (outer_away, inner_away) = (sum_a.sub(sum_d), sum_b.sub(sum_c));
    [
        two(outer, inner, [C[4], C[4]]),
        four([C[1], C[3], C[5], C[7]]),
        two(outer_away, inner_away, [C[2], C[6]]),
        four([C[3], -C[7], -C[1], -C[5]]),
        two(outer, inner, [C[4], -C[4]]),
        four([C[5], -C[1], C[7], C[3]]),
        two(outer_away, inner_away, [C[6], -C[2]]),
        four([C[7], -C[5], C[3], -C[1]]),
    ]
}

/// All that is to be written: which codes it takes (in the highest byte), what of them, and the bits that follow (as
/// many as the lowest four of what it says); and how often each comes.
#[derive(Default)]
struct Said {
    all: Vec<u32>,
    counts: [Counts; 4],
}
struct Counts([u32; 256]);
impl Default for Counts {
    fn default() -> Self {
        Self([0; 256])
    }
}
impl Said {
    #[inline(always)]
    fn put(&mut self, which: usize, run: u32, value: i32) {
        // A number has as many bits as it takes; one below zero is said less one (F.1.2.1).
        let size = 32 - value.unsigned_abs().leading_zeros();
        let bits = (value + (value >> 31)) as u32 & ((1 << size) - 1);
        let value = run << 4 | size;
        self.counts[which].0[value as usize] += 1;
        self.all.push((which as u32) << 24 | value << 16 | bits);
    }
    /// `kind`: light, or colour.
    #[inline(always)]
    fn block(&mut self, kind: usize, block: &[[i16; 8]; 8], before: &mut i32) {
        let first = i32::from(block[0][0]);
        self.put(2 * kind, 0, first - *before);
        *before = first;
        // Those that are something, in the order in which they are written.
        let mut some = 0_u64;
        for (i, column) in block.iter().enumerate() {
            let which = u64::from_le_bytes(column.map(|v| u8::from(v != 0)));
            let mut which = which.wrapping_mul(0x0102_0408_1020_4080) >> 56;
            while which != 0 {
                some |= 1 << ORDER[i * 8 + which.trailing_zeros() as usize];
                which &= which - 1;
            }
        }
        some &= !1;
        let mut at = 1;
        while some != 0 {
            let next = some.trailing_zeros();
            some &= some - 1;
            let mut run = next - at;
            while run > 15 {
                self.put(2 * kind + 1, 15, 0);
                run -= 16;
            }
            let value = block.as_flattened()[usize::from(PLACES[next as usize] & 63)];
            self.put(2 * kind + 1, run, i32::from(value));
            at = next + 1;
        }
        if at < 64 {
            // (Nothing more.)
            self.put(2 * kind + 1, 0, 0);
        }
    }
}
/// When the coefficient at each place is written.
const ORDER: [u8; 64] = {
    let (mut order, mut i) = ([0; 64], 0);
    while i < 64 {
        order[PLACES[i] as usize] = i as u8;
        i += 1;
    }
    order
};

/// Codes for a kind of thing: the more often it comes, the shorter.
struct Codes {
    /// How many there are of each length from 1 on, and what they say, in rising order.
    many: [u8; 16],
    values: Vec<u8>,
    /// By what it says: the code, and how long it is.
    codes: Box<[(u16, u8); 256]>,
}
impl Codes {
    fn of(counts: &Counts) -> Self {
        // One more, which never comes, gets the code of all ones: there must not be any (annex C).
        let mut some = vec![(0, 0)];
        some.extend(
            (0..256)
                .filter(|i| counts.0[*i] > 0)
                .map(|i| (counts.0[i], i)),
        );
        some[1..].sort_unstable();
        let mut lengths = lengths(&some);
        while lengths[0] > 16 {
            some.iter_mut()
                .skip(1)
                .for_each(|(count, _)| *count = count.div_ceil(2));
            lengths = self::lengths(&some);
        }
        let mut codes = Self {
            many: [0; 16],
            values: Vec::with_capacity(some.len() - 1),
            codes: Box::new([(0, 0); 256]),
        };
        // (The last of them come most often, and are the shortest.)
        let (mut code, mut before) = (0_u32, 0);
        for ((_, value), long) in some.iter().zip(lengths).skip(1).rev() {
            code <<= long - before;
            before = long;
            codes.codes[*value] = (code as u16, long as u8);
            codes.many[long as usize - 1] += 1;
            codes.values.push(*value as u8);
            code += 1;
        }
        codes
    }
}
/// How long the code of each is, of at least two that come ever more often (Huffman).
fn lengths(some: &[(u32, usize)]) -> Vec<u32> {
    let many = some.len();
    let mut weights: Vec<u32> = some.iter().map(|(count, _)| *count).collect();
    let mut above = vec![0; 2 * many - 1];
    let (mut one, mut joined) = (0, many);
    for new in many..2 * many - 1 {
        // The two that come least often of those left: single ones, and those that were joined.
        let mut sum = 0;
        for _ in 0..2 {
            let is_one = one < many && (joined == new || weights[one] <= weights[joined]);
            let least = if is_one { &mut one } else { &mut joined };
            above[*least] = new;
            sum += weights[*least];
            *least += 1;
        }
        weights.push(sum);
    }
    let mut lengths = vec![0; 2 * many - 1];
    for i in (0..2 * many - 2).rev() {
        lengths[i] = lengths[above[i]] + 1;
    }
    lengths.truncate(many);
    lengths
}

/// Bits, written from the top.
struct Bits {
    out: Vec<u8>,
    held: u64,
    count: u32,
}
impl Bits {
    fn of(out: Vec<u8>) -> Self {
        Self {
            out,
            held: 0,
            count: 0,
        }
    }
    /// (At most 32.)
    #[inline(always)]
    fn put(&mut self, bits: u32, count: u32) {
        self.held = self.held << count | u64::from(bits);
        self.count += count;
        if self.count >= 32 {
            self.count -= 32;
            let four = ((self.held >> self.count) as u32).to_be_bytes();
            match four.contains(&0xff) {
                false => self.out.extend_from_slice(&four),
                true => self.bytes(&four),
            }
        }
    }
    /// (After one that looks like a marker comes a zero.)
    fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.out.push(*byte);
            if *byte == 0xff {
                self.out.push(0);
            }
        }
    }
    fn end(mut self) -> Vec<u8> {
        // (Ones fill the last byte.)
        self.put(0x7f, 7);
        let left = (self.held << (32 - self.count)) as u32;
        let bytes = left.to_be_bytes();
        self.bytes(&bytes[..self.count as usize / 8]);
        self.out.extend([0xff, 0xd9]);
        self.out
    }
}
