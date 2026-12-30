//! The kind of WebP that loses nothing (RFC 9649, part 3). It also carries how much is to be seen of a picture of the
//! other kind.

use super::MOST_BYTES;

/// A point: how much is to be seen of it, red, green and blue, from the top.
pub(super) type Point = u32;
const GREEN: u32 = 0xff00_ff00;
const RED_BLUE: u32 = 0x00ff_00ff;

/// The points of a picture of that size.
pub(super) fn read(data: &[u8], size: [usize; 2]) -> Option<Vec<Point>> {
    // (Four bytes for each, twice at the most.)
    if size[0] * size[1] > MOST_BYTES / 4 {
        return None;
    }
    let mut bits = Bits::new(data);
    let mut now = size;
    let mut changes: Vec<(u32, usize, Change)> = Vec::new();
    loop {
        bits.fill();
        if bits.take(1) == 0 {
            break;
        }
        // (Each of them once.)
        let kind = bits.take(2);
        if changes.iter().any(|(known, ..)| *known == kind) {
            return None;
        }
        let wide = now[0];
        let change = Change::read(kind, &mut bits, &mut now)?;
        changes.push((kind, wide, change));
    }
    let mut out = points(&mut bits, now, true)?;
    for (_, wide, change) in changes.into_iter().rev() {
        change.undo(&mut out, wide);
    }
    Some(out)
}

/// Bits, the lowest of each byte first.
#[derive(Clone, Copy)]
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    held: u64,
    many: u32,
}
impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            held: 0,
            many: 0,
        }
    }
    /// At least 56 of them are here from now on: behind the end they are nothing, which [`Bits::is_over`] tells.
    #[inline(always)]
    fn fill(&mut self) {
        if let Some(next) = self.data.get(self.at..self.at + 8) {
            let next = u64::from_le_bytes(next.try_into().expect("eight"));
            self.held |= next << self.many;
            self.at += ((63 - self.many) >> 3) as usize;
            self.many |= 56;
            return;
        }
        while self.many <= 56 {
            let next = self.data.get(self.at).copied().unwrap_or(0);
            self.held |= u64::from(next) << self.many;
            self.at += 1;
            self.many += 8;
        }
    }
    #[inline(always)]
    fn take(&mut self, many: u32) -> u32 {
        let v = self.held & ((1 << many) - 1);
        self.held >>= many;
        self.many -= many;
        v as u32
    }
    fn is_over(&self) -> bool {
        self.at > self.data.len() + (self.many >> 3) as usize
    }
}

/// Tables that say what the next bits mean: how many of them, in the lowest four bits, and what, above those. Codes have
/// up to fifteen bits. Where eight are not enough, the first table marks where one for the rest begins, and how many
/// bits find something in there.
type Table = Vec<u32>;
const LONGER: u32 = 1 << 31;
const FIRST: u32 = 8;
/// (So many of them take as much room as a picture may.)
const MOST_SAID: usize = MOST_BYTES / 4;

/// Where the codes for a kind of thing are in the tables, and how many bits are looked up first.
#[derive(Clone, Copy, Default)]
struct Codes {
    at: usize,
    first: u32,
}
impl Codes {
    /// From how long the code of each thing is; 0: it has none. All codes there can be have to be there; one alone
    /// takes no bits.
    fn of(lengths: &[u8], tables: &mut Table) -> Option<Self> {
        let at = tables.len();
        let mut many = [0_u32; 16];
        lengths
            .iter()
            .for_each(|long| many[usize::from(*long)] += 1);
        many[0] = 0;
        if many.iter().sum::<u32>() == 1 {
            let only = lengths.iter().position(|long| *long > 0)?;
            tables.push((only as u32) << 4);
            return Some(Self { at, first: 0 });
        }
        let left = many[1..]
            .iter()
            .try_fold(1_u32, |left, many| (left * 2).checked_sub(*many));
        if left != Some(0) || at > MOST_SAID {
            return None;
        }
        let mut next = [0_u32; 17];
        for long in 1..16 {
            next[long + 1] = (next[long] + many[long]) << 1;
        }
        let longest = many.iter().rposition(|many| *many > 0)? as u32;
        let first = longest.min(FIRST);
        tables.resize(at + (1 << first), 0);
        // Of those that begin alike the longest says how large the table for the rest is.
        for more in 1..=longest - first {
            let long = (first + more) as usize;
            let all = next[long] >> more..(next[long] + many[long]).div_ceil(1 << more);
            for begin in all {
                let begin = begin.reverse_bits() >> (32 - first);
                tables[at + begin as usize] = LONGER | more;
            }
        }
        let mut end = 1 << first;
        for say in &mut tables[at..] {
            if *say & LONGER != 0 {
                let long = *say & 15;
                *say |= end << 4;
                end += 1 << long;
            }
        }
        tables.resize(at + end as usize, 0);
        let tables = &mut tables[at..];
        for (thing, long) in lengths.iter().enumerate().filter(|(_, long)| **long > 0) {
            let long = u32::from(*long);
            // (The first bit of a code is its highest, and comes first.)
            let code = (next[long as usize].reverse_bits() >> (32 - long)) as usize;
            next[long as usize] += 1;
            let begin = code & ((1 << first) - 1);
            let (table, code, long) = match tables[begin] {
                say if long > first => {
                    let (from, bits) = ((say & !LONGER) >> 4, say & 15);
                    (
                        &mut tables[from as usize..][..1 << bits],
                        code >> first,
                        long - first,
                    )
                }
                _ => (&mut tables[..1 << first], code, long),
            };
            for say in table[code..].iter_mut().step_by(1 << long) {
                *say = (thing as u32) << 4 | long;
            }
        }
        Some(Self { at, first })
    }
    /// What the next code says. (At least fifteen bits must be here.)
    #[inline(always)]
    fn next(self, tables: &[u32], bits: &mut Bits) -> usize {
        let mut say = tables[self.at + (bits.held & ((1 << self.first) - 1)) as usize];
        if say & LONGER != 0 {
            bits.take(self.first);
            let rest = bits.held as usize & ((1 << (say & 15)) - 1);
            say = tables[self.at + ((say & !LONGER) >> 4) as usize + rest];
        }
        bits.take(say & 15);
        (say >> 4) as usize
    }
    /// What all of them say, where there is only one.
    fn only(self, tables: &[u32]) -> Option<Point> {
        (self.first == 0).then(|| tables[self.at] >> 4)
    }
    /// The codes for so many things, as they come (3.7.2.1).
    fn read(bits: &mut Bits, things: usize, tables: &mut Table) -> Option<Self> {
        let mut lengths = [0; 256 + 24 + (1 << 11)];
        let lengths = &mut lengths[..things];
        bits.fill();
        if bits.take(1) == 1 {
            let two = bits.take(1) == 1;
            let long = if bits.take(1) == 1 { 8 } else { 1 };
            *lengths.get_mut(bits.take(long) as usize)? = 1;
            if two {
                *lengths.get_mut(bits.take(8) as usize)? = 1;
            }
            return Self::of(lengths, tables);
        }
        const ORDER: [usize; 19] = [
            17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ];
        let mut own = [0; 19];
        let count = 4 + bits.take(4) as usize;
        for i in ORDER.into_iter().take(count) {
            bits.fill();
            own[i] = bits.take(3) as u8;
        }
        let mut table = Table::new();
        let codes = Self::of(&own, &mut table)?;
        bits.fill();
        let mut most = things;
        if bits.take(1) == 1 {
            let long = 2 + 2 * bits.take(3);
            most = 2 + bits.take(long) as usize;
            if most > things {
                return None;
            }
        }
        let (mut at, mut before) = (0, 8);
        while at < things && most > 0 {
            most -= 1;
            bits.fill();
            let (long, times) = match codes.next(&table, bits) {
                16 => (before, 3 + bits.take(2) as usize),
                17 => (0, 3 + bits.take(3) as usize),
                18 => (0, 11 + bits.take(7) as usize),
                long => (long as u8, 1),
            };
            if long > 0 {
                before = long;
            }
            lengths.get_mut(at..at + times)?.fill(long);
            at += times;
        }
        Self::of(lengths, tables)
    }
}
/// The codes of a part of the picture: green, lengths and known colours; red; blue; how much is to be seen; distances.
struct Group {
    codes: [Codes; 5],
    /// What the second to the fourth say, where nothing has to be read for that.
    rest: Option<Point>,
}
impl Group {
    fn read(bits: &mut Bits, known: usize, tables: &mut Table) -> Option<Self> {
        let mut codes = [Codes::default(); 5];
        for (codes, things) in codes.iter_mut().zip([256 + 24 + known, 256, 256, 256, 40]) {
            *codes = Codes::read(bits, things, tables)?;
        }
        let [_, red, blue, seen, _] = codes.map(|codes| codes.only(tables));
        let rest = seen.zip(red).zip(blue);
        let rest = rest.map(|((seen, red), blue)| seen << 24 | red << 16 | blue);
        (!bits.is_over()).then_some(Self { codes, rest })
    }
}
/// A length or a distance: what its code says, and the bits behind that (3.6.2.2).
#[inline(always)]
fn number(said: usize, bits: &mut Bits) -> usize {
    if said < 4 {
        return said + 1;
    }
    let more = (said as u32 - 2) >> 1;
    ((2 + (said & 1)) << more) + bits.take(more) as usize + 1
}
/// How far back that is in a picture so wide: a number for each of those near by, and then all others.
fn far_back(number: usize, wide: usize) -> usize {
    match NEAR.get(number - 1) {
        Some((left, up)) => {
            let back = isize::from(*left) + isize::from(*up) * wide as isize;
            back.max(1) as usize
        }
        None => number - NEAR.len(),
    }
}
/// Where the nearest 120 points lie: so many above, and so many to the left (or to the right).
const NEAR: [(i8, i8); 120] = [
    (0, 1),
    (1, 0),
    (1, 1),
    (-1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (-1, 2),
    (2, 1),
    (-2, 1),
    (2, 2),
    (-2, 2),
    (0, 3),
    (3, 0),
    (1, 3),
    (-1, 3),
    (3, 1),
    (-3, 1),
    (2, 3),
    (-2, 3),
    (3, 2),
    (-3, 2),
    (0, 4),
    (4, 0),
    (1, 4),
    (-1, 4),
    (4, 1),
    (-4, 1),
    (3, 3),
    (-3, 3),
    (2, 4),
    (-2, 4),
    (4, 2),
    (-4, 2),
    (0, 5),
    (3, 4),
    (-3, 4),
    (4, 3),
    (-4, 3),
    (5, 0),
    (1, 5),
    (-1, 5),
    (5, 1),
    (-5, 1),
    (2, 5),
    (-2, 5),
    (5, 2),
    (-5, 2),
    (4, 4),
    (-4, 4),
    (3, 5),
    (-3, 5),
    (5, 3),
    (-5, 3),
    (0, 6),
    (6, 0),
    (1, 6),
    (-1, 6),
    (6, 1),
    (-6, 1),
    (2, 6),
    (-2, 6),
    (6, 2),
    (-6, 2),
    (4, 5),
    (-4, 5),
    (5, 4),
    (-5, 4),
    (3, 6),
    (-3, 6),
    (6, 3),
    (-6, 3),
    (0, 7),
    (7, 0),
    (1, 7),
    (-1, 7),
    (5, 5),
    (-5, 5),
    (7, 1),
    (-7, 1),
    (4, 6),
    (-4, 6),
    (6, 4),
    (-6, 4),
    (2, 7),
    (-2, 7),
    (7, 2),
    (-7, 2),
    (3, 7),
    (-3, 7),
    (7, 3),
    (-7, 3),
    (5, 6),
    (-5, 6),
    (6, 5),
    (-6, 5),
    (8, 0),
    (4, 7),
    (-4, 7),
    (7, 4),
    (-7, 4),
    (8, 1),
    (8, 2),
    (6, 6),
    (-6, 6),
    (8, 3),
    (5, 7),
    (-5, 7),
    (7, 5),
    (-7, 5),
    (8, 4),
    (6, 7),
    (-6, 7),
    (7, 6),
    (-7, 6),
    (8, 5),
    (7, 7),
    (-7, 7),
    (8, 6),
    (8, 7),
];

/// The points of a picture, as they come. `is_whole`: it is the picture itself, and not one that says something of it.
fn points(all: &mut Bits, [wide, high]: [usize; 2], is_whole: bool) -> Option<Vec<Point>> {
    let mut bits = *all;
    bits.fill();
    let mut known = Known::default();
    if bits.take(1) == 1 {
        known = Known::of(bits.take(4))?;
    }
    // Which part of the picture has which codes.
    let mut parts = None;
    if is_whole && bits.take(1) == 1 {
        let side = bits.take(3) + 2;
        let size = [wide, high].map(|n| n.div_ceil(1 << side));
        parts = Some((side, size[0], points(&mut bits, size, false)?));
    }
    let which = |point: Point| (point >> 8 & 0xffff) as usize;
    let last = parts
        .iter()
        .flat_map(|(.., all)| all)
        .copied()
        .map(which)
        .max();
    let (mut groups, mut tables) = (Vec::new(), Table::new());
    for _ in 0..=last.unwrap_or(0) {
        groups.push(Group::read(&mut bits, known.points.len(), &mut tables)?);
    }

    let total = wide * high;
    // (What is damaged says it is larger than it is: most room is made when it is needed.)
    let mut out = Vec::with_capacity(total.min(1 << 20));
    while out.len() < total {
        // As far as the same codes hold: to the end of the part, or of all.
        let at = out.len();
        let (group, end) = match &parts {
            None => (&groups[0], total),
            Some((side, across, all)) => {
                let (x, y) = (at % wide, at / wide);
                let part = all[(y >> side) * across + (x >> side)];
                let end = (((x >> side) + 1) << side).min(wide);
                (&groups[which(part)], y * wide + end)
            }
        };
        if bits.is_over() {
            return None;
        }
        // (Not too far before somebody looks whether there still is something to read.)
        let end = end.min(at + 4096);
        let [green, red, blue, seen, far] = group.codes;
        while out.len() < end {
            bits.fill();
            let said = green.next(&tables, &mut bits);
            if said < 256 {
                let rest = group.rest.unwrap_or_else(|| {
                    let red = red.next(&tables, &mut bits) as Point;
                    let blue = blue.next(&tables, &mut bits) as Point;
                    bits.fill();
                    (seen.next(&tables, &mut bits) as Point) << 24 | red << 16 | blue
                });
                let point = rest | (said as Point) << 8;
                out.push(point);
                known.keep(&[point]);
            } else if let Some(which) = said.checked_sub(256 + 24) {
                let point = known.points[which];
                out.push(point);
                known.keep(&[point]);
            } else {
                let long = number(said - 256, &mut bits);
                bits.fill();
                let said = far.next(&tables, &mut bits);
                bits.fill();
                let back = far_back(number(said, &mut bits), wide);
                let at = out.len();
                if back > at || long > total - at {
                    return None;
                }
                // (What is there already is there as often as it takes.)
                let (from, to) = (at - back, at + long);
                while out.len() < to {
                    let many = (out.len() - from).min(to - out.len());
                    out.extend_from_within(from..from + many);
                }
                known.keep(&out[at..]);
            }
        }
    }
    *all = bits;
    (!bits.is_over()).then_some(out)
}
/// Colours that were there before, each at the place its value gives it.
#[derive(Default)]
struct Known {
    points: Vec<Point>,
    down: u32,
}
impl Known {
    fn of(bits: u32) -> Option<Self> {
        (1..=11).contains(&bits).then(|| Self {
            points: vec![0; 1 << bits],
            down: 32 - bits,
        })
    }
    #[inline(always)]
    fn keep(&mut self, points: &[Point]) {
        if self.points.is_empty() {
            return;
        }
        for point in points {
            let place = point.wrapping_mul(0x1e35_a7bd) >> self.down;
            self.points[place as usize] = *point;
        }
    }
}

/// What was done to a picture so that it takes less room (3.5).
enum Change {
    /// Each point is what it differs by from one that was foretold, in one of fourteen ways for each square.
    Foretold(u32, Vec<Point>),
    /// Red and blue without what green tells of them, by three numbers for each square.
    Told(u32, Vec<Point>),
    /// Red and blue without the green.
    Green,
    /// The number of a colour in this table, several to a point.
    Numbers(u32, Vec<Point>),
}
impl Change {
    /// `size`: of the picture it was done to; what came out of it may be less wide.
    fn read(kind: u32, bits: &mut Bits, size: &mut [usize; 2]) -> Option<Self> {
        if kind == 2 {
            return Some(Self::Green);
        }
        if kind < 2 {
            let side = bits.take(3) + 2;
            let squares = points(bits, size.map(|n| n.div_ceil(1 << side)), false)?;
            return Some(match kind {
                0 => Self::Foretold(side, squares),
                _ => Self::Told(side, squares),
            });
        }
        let count = bits.take(8) as usize + 1;
        let mut colors = points(bits, [count, 1], false)?;
        for i in 1..count {
            colors[i] = sum(colors[i], colors[i - 1]);
        }
        let several = match count {
            0..=2 => 3,
            3..=4 => 2,
            5..=16 => 1,
            _ => 0,
        };
        size[0] = size[0].div_ceil(1 << several);
        Some(Self::Numbers(several, colors))
    }
    /// `wide`: how wide the picture was before.
    fn undo(self, all: &mut Vec<Point>, wide: usize) {
        match self {
            Self::Foretold(side, ways) => foretold(all, wide, side, &ways),
            Self::Told(side, by) => told(all, wide, side, &by),
            Self::Green => {
                for point in all {
                    let green = *point >> 8 & 0xff;
                    *point = sum(*point, green << 16 | green);
                }
            }
            Self::Numbers(several, colors) => *all = colored(all, wide, several, &colors),
        }
    }
}
/// Each part of two points added, without what does not fit.
#[inline(always)]
fn sum(a: Point, b: Point) -> Point {
    let green = (a & GREEN).wrapping_add(b & GREEN) & GREEN;
    green | (((a & RED_BLUE) + (b & RED_BLUE)) & RED_BLUE)
}
/// Half of the sum of each part.
#[inline(always)]
fn mean(a: Point, b: Point) -> Point {
    ((a ^ b) >> 1 & 0x7f7f_7f7f) + (a & b)
}
/// How far two points are from each other in all their parts together.
#[inline(always)]
fn apart(a: Point, b: Point) -> u32 {
    let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
    (0..4).map(|i| u32::from(a[i].abs_diff(b[i]))).sum()
}
/// The nearest byte to what comes out for each part.
#[inline(always)]
fn each([a, b, c]: [Point; 3], how: impl Fn(i16, i16, i16) -> i16) -> Point {
    let [a, b, c] = [a, b, c].map(|point| point.to_le_bytes().map(i16::from));
    let made: [i16; 4] = std::array::from_fn(|i| how(a[i], b[i], c[i]));
    u32::from_le_bytes(made.map(|v| v.clamp(0, 255) as u8))
}

fn foretold(all: &mut [Point], wide: usize, side: u32, ways: &[Point]) {
    // Nothing is above the first line: there it is the one before, and for the first of all black.
    let mut left = BLACK;
    for point in all.iter_mut().take(wide) {
        *point = sum(*point, left);
        left = *point;
    }
    let ways = ways.chunks_exact(wide.div_ceil(1 << side));
    for y in 1..all.len() / wide {
        // To the right above the last point of a line lies the first of that same line.
        let (above, line) = all.split_at_mut(y * wide + 1);
        let above = &mut above[(y - 1) * wide..];
        above[wide] = sum(above[wide], above[0]);
        let ways = ways.clone().nth(y >> side).unwrap_or_default();
        let mut from = 1;
        for (i, way) in ways.iter().enumerate() {
            let to = ((i + 1) << side).min(wide);
            if from < to {
                let left = if from == 1 {
                    above[wide]
                } else {
                    line[from - 2]
                };
                one_way(
                    *way >> 8 & 15,
                    &mut line[from - 1..to - 1],
                    &above[from - 1..=to],
                    left,
                );
                from = to;
            }
        }
    }
}
const BLACK: Point = 0xff00_0000;
/// Some points of a line. `above`: those above them, with one more on each side.
fn one_way(way: u32, line: &mut [Point], above: &[Point], left: Point) {
    #[inline(always)]
    fn go(
        line: &mut [Point],
        above: &[Point],
        mut left: Point,
        how: impl Fn(Point, [Point; 3]) -> Point,
    ) {
        for (point, above) in line.iter_mut().zip(above.array_windows::<3>()) {
            *point = sum(*point, how(left, *above));
            left = *point;
        }
    }
    match way {
        1 => go(line, above, left, |left, _| left),
        2 => go(line, above, left, |_, [_, up, _]| up),
        3 => go(line, above, left, |_, [.., right]| right),
        4 => go(line, above, left, |_, [corner, ..]| corner),
        5 => go(line, above, left, |left, [_, up, right]| {
            mean(mean(left, right), up)
        }),
        6 => go(line, above, left, |left, [corner, ..]| mean(left, corner)),
        7 => go(line, above, left, |left, [_, up, _]| mean(left, up)),
        8 => go(line, above, left, |_, [corner, up, _]| mean(corner, up)),
        9 => go(line, above, left, |_, [_, up, right]| mean(up, right)),
        10 => go(line, above, left, |left, [corner, up, right]| {
            mean(mean(left, corner), mean(up, right))
        }),
        // (Left and up without the corner is what one would expect: it is as far from the left one as up is from the
        // corner.)
        11 => go(line, above, left, |left, [corner, up, _]| {
            match apart(up, corner) < apart(left, corner) {
                true => left,
                false => up,
            }
        }),
        12 => go(line, above, left, |left, [corner, up, _]| {
            each([left, up, corner], |left, up, corner| left + up - corner)
        }),
        13 => go(line, above, left, |left, [corner, up, _]| {
            each([mean(left, up), corner, 0], |mean, corner, _| {
                mean + (mean - corner) / 2
            })
        }),
        _ => go(line, above, left, |_, _| BLACK),
    }
}
fn told(all: &mut [Point], wide: usize, side: u32, by: &[Point]) {
    let part = |by: i8, of: u32| ((i32::from(by) * i32::from(of as i8)) >> 5) as u32;
    let by = by.chunks_exact(wide.div_ceil(1 << side));
    for (lines, by) in all.chunks_mut(wide << side).zip(by) {
        for line in lines.chunks_exact_mut(wide) {
            for (points, by) in line.chunks_mut(1 << side).zip(by) {
                let [green_to_red, green_to_blue, red_to_blue, _] =
                    by.to_le_bytes().map(|v| v as i8);
                for point in points {
                    let green = *point >> 8;
                    let red = (*point >> 16).wrapping_add(part(green_to_red, green)) & 0xff;
                    let more = part(green_to_blue, green).wrapping_add(part(red_to_blue, red));
                    *point = *point & GREEN | red << 16 | point.wrapping_add(more) & 0xff;
                }
            }
        }
    }
}
fn colored(all: &[Point], wide: usize, several: u32, colors: &[Point]) -> Vec<Point> {
    let mut table = [0; 256];
    table[..colors.len()].copy_from_slice(colors);
    let bits = 8 >> several;
    let mut out = vec![0; all.len() / wide.div_ceil(1 << several) * wide];
    let lines = all.chunks_exact(wide.div_ceil(1 << several));
    for (out, line) in out.chunks_exact_mut(wide).zip(lines) {
        for (out, several) in out.chunks_mut(1 << several).zip(line) {
            let mut numbers = *several >> 8 & 0xff;
            for out in out {
                *out = table[(numbers & ((1 << bits) - 1)) as usize];
                numbers >>= bits;
            }
        }
    }
    out
}
