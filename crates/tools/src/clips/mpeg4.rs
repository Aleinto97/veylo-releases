//! The clips of the MPEG-4 tests (`swdec/mpeg4/tests.rs`).
//!
//! No free encoder has all of it, and none mixes it. So most of these are written here, macroblock by macroblock, each
//! of a kind drawn by lot: what is to be seen on them makes no sense, and every decoder has to agree on it all the
//! same (but for how it rounds the transform). The codes are the decoder's own.

use std::collections::HashMap;

use veylo_base::error::Result;

use super::bits::{codes, signed, table, Bits, Codes};
use crate::dice::Dice;

/// Whether it is the last one, how many zeros are before it, and how far it is from zero.
type Runs = HashMap<(i32, i32, i32), (u32, u32)>;
struct Tables {
    kinds: [Codes; 2],
    patterns: Codes,
    motions: Codes,
    /// For blocks that are made by themselves, and for the others.
    runs: [Runs; 2],
    runs_back: [Runs; 2],
}
impl Tables {
    fn read(source: &str) -> Result<Self> {
        let runs = |name| -> Result<[Runs; 2]> {
            let rows = table(source, name)?;
            let of = |which: usize| -> Runs {
                let rows = rows.iter().map(|row| {
                    let (both, far) = (row[2 + 2 * which], row[3 + 2 * which]);
                    ((both / 64, both % 64, far), (row[0] as u32, row[1] as u32))
                });
                rows.collect()
            };
            Ok([of(0), of(1)])
        };
        Ok(Self {
            kinds: [codes(source, "KINDS_I")?, codes(source, "KINDS_P")?],
            patterns: codes(source, "PATTERNS")?,
            motions: codes(source, "MOTIONS")?,
            runs: runs("RUNS")?,
            runs_back: runs("RUNS_BACK")?,
        })
    }
    /// The farthest there is a code for with so many zeros before it, and the most zeros before one so far.
    fn farthest(&self, of: usize, last: i32, zeros: i32) -> Option<i32> {
        let all = self.runs[of]
            .keys()
            .filter(|run| (run.0, run.1) == (last, zeros));
        all.map(|run| run.2).max()
    }
    fn longest(&self, of: usize, last: i32, far: i32) -> Option<i32> {
        let all = self.runs[of]
            .keys()
            .filter(|run| (run.0, run.2) == (last, far));
        all.map(|run| run.1).max()
    }
}
/// Said before what no code is for.
const ESCAPE: (u32, u32) = (7, 3);
/// What a first coefficient is told in steps of.
fn scale(is_luma: bool, q: i32) -> i32 {
    match (is_luma, q) {
        (_, ..5) => 8,
        (true, 5..9) => 2 * q,
        (true, 9..25) => q + 8,
        (true, _) => 2 * q - 16,
        (false, 5..25) => (q + 13) / 2,
        (false, _) => q - 6,
    }
}
/// From which quantiser on first coefficients are told like the others.
const ALIKE: [i32; 8] = [32, 13, 15, 17, 19, 21, 23, 0];

/// What a stream may have.
#[derive(Default, Clone, Copy)]
struct Has {
    weights: bool,
    alike: bool,
    packets: bool,
    fields: bool,
    quarters: bool,
    warped: bool,
    named: bool,
    apart: bool,
    back: bool,
    efforts: bool,
    /// So many points of a picture move it, as finely as this; and the coarsest quantiser.
    points: i32,
    q: i32,
}
/// A macroblock of a packet that says first what all of it is.
struct Told {
    at: i32,
    kind: i32,
    luma: i32,
    chroma: i32,
    /// (Where these were not told before.)
    firsts: Option<[i32; 6]>,
}
struct Stream<'t> {
    tables: &'t Tables,
    lot: Dice,
    out: Bits,
    wide: i32,
    high: i32,
    has: Has,
    efforts: [i32; 3],
    seconds: [i32; 2],
    /// `I`, `P`, `B` or `S`.
    kind: u8,
    alike: usize,
    trail: Vec<[i32; 2]>,
    q: i32,
    reach: [i32; 2],
    /// The first coefficients of blocks, and the packet each is of.
    firsts: HashMap<(i32, i32), (i32, i32)>,
    packet: i32,
    /// Those nothing was told of in the last picture that others are made from.
    same: Vec<bool>,
}
/// So many parts a second has.
const TICKS: i32 = 25;
impl<'t> Stream<'t> {
    fn new(tables: &'t Tables, beginning: u32, (wide, high): (i32, i32), has: Has) -> Self {
        Self {
            tables,
            lot: Dice::new(beginning),
            out: Bits::default(),
            wide,
            high,
            has,
            efforts: [0; 3],
            seconds: [0; 2],
            kind: b'I',
            alike: 0,
            trail: Vec::new(),
            q: 1,
            reach: [0; 2],
            firsts: HashMap::new(),
            packet: 0,
            same: Vec::new(),
        }
    }
    fn put(&mut self, many: u32, v: i32) {
        self.out.put(many, v.into());
    }
    fn flag(&mut self, is: bool) {
        self.out.flag(is);
    }
    /// What is before every start code and every packet.
    fn fill(&mut self) {
        self.flag(false);
        let long = self.out.all.len().next_multiple_of(8);
        self.out.all.resize(long, true);
    }
    fn start(&mut self, code: i32) {
        if !self.out.all.is_empty() {
            self.fill();
        }
        self.put(24, 1);
        self.put(8, code);
    }
    fn lot_bit(&mut self) -> bool {
        let is = self.lot.bit();
        self.flag(is);
        is
    }

    fn layer(&mut self) {
        let has = self.has;
        let version = if has.warped || has.quarters || has.named {
            5
        } else {
            1
        };
        self.start(0xb0);
        self.put(8, 0xf5);
        self.start(0xb5);
        for (many, v) in [(1, 1), (4, version), (3, 1), (4, 1), (1, 0)] {
            self.put(many, v);
        }
        self.start(0x00);
        self.start(0x20);
        for (many, v) in [
            (1, 0),
            (8, 17),
            (1, 1),
            (4, version),
            (3, 1),
            (4, 1),
            (1, 1),
            (2, 1),
            (1, 0),
            (1, 0),
        ] {
            self.put(many, v);
        }
        for (many, v) in [(2, 0), (1, 1), (16, TICKS), (1, 1), (1, 0), (1, 1)] {
            self.put(many, v);
        }
        for (many, v) in [(13, self.wide * 16), (1, 1), (13, self.high * 16), (1, 1)] {
            self.put(many, v);
        }
        self.flag(has.fields);
        self.flag(true);
        if version == 1 {
            self.flag(false);
        } else {
            self.put(2, if has.warped { 2 } else { 0 });
        }
        if has.warped {
            self.put(6, has.points);
            self.put(2, 3);
            self.flag(false);
        }
        self.flag(false);
        self.flag(has.weights);
        for _ in 0..if has.weights { 2 } else { 0 } {
            let own = self.lot.yes(0.6);
            self.flag(own);
            if own {
                let many = self.lot.any(&[3, 20, 64]);
                for at in 0..many {
                    let weight = if at == 0 { 8 } else { self.lot.from(8, 40) };
                    self.put(8, weight);
                }
                if many < 64 {
                    self.put(8, 0);
                }
            }
        }
        if version != 1 {
            self.flag(has.quarters);
        }
        // How hard its pictures are to decode: which of them say what of that, in as many bits.
        self.efforts = [0; 3];
        self.flag(!has.efforts);
        if has.efforts {
            self.put(2, 0);
            let groups: [Option<&[usize]>; 6] = [
                Some(&[0; 6]),
                Some(&[0, 1, 1, 0]),
                None,
                Some(&[0; 4]),
                Some(&[1, 1, 2, 2, 1, 1]),
                None,
            ];
            for group in groups {
                let Some(group) = group else {
                    self.flag(true);
                    continue;
                };
                let none = self.lot.yes(0.3);
                self.flag(none);
                for (at, which) in group.iter().enumerate().filter(|_| !none) {
                    if self.lot_bit() {
                        let is_short = group.len() == 4 && group[1] == 0 && at == 3;
                        self.efforts[*which] += if is_short { 4 } else { 8 };
                    }
                }
            }
        }
        self.flag(!has.packets);
        self.flag(has.apart);
        if has.apart {
            self.flag(has.back);
        }
        if version != 1 {
            self.flag(has.named);
            if has.named {
                self.put(3, 0);
            }
            self.flag(false);
        }
        self.flag(false);
    }
    fn group(&mut self, time: i32) {
        self.start(0xb3);
        for (many, v) in [(5, 0), (6, 0), (1, 1), (6, time / TICKS), (2, 0)] {
            self.put(many, v);
        }
        self.seconds = [time / TICKS; 2];
    }
    /// As many bits as a part of a second takes.
    fn of_ticks() -> u32 {
        (TICKS as u32 - 1).ilog2() + 1
    }
    fn name(&mut self) {
        let long = (Self::of_ticks() + 3).min(15);
        self.put(long, 5);
        let other = self.lot.yes(0.5);
        self.flag(other);
        if other {
            self.put(long, 4);
        }
        self.flag(true);
    }

    fn picture(&mut self, kind: u8, time: i32) {
        let has = self.has;
        self.start(0xb6);
        self.put(2, which(kind));
        let second = time / TICKS;
        let base = self.seconds[usize::from(kind != b'B')];
        for _ in base..second {
            self.flag(true);
        }
        if kind != b'B' {
            self.seconds = [self.seconds[1], second];
        }
        self.flag(false);
        self.flag(true);
        self.put(Self::of_ticks(), time % TICKS);
        self.flag(true);
        self.flag(true);
        if has.named {
            self.name();
        }
        self.kind = kind;
        if matches!(kind, b'P' | b'S') {
            self.lot_bit();
        }
        let some = match kind {
            b'I' => 1,
            b'B' => 3,
            _ => 2,
        };
        for _ in 0..self.efforts[..some].iter().sum::<i32>() / 4 {
            let effort = self.lot.from(0, 15);
            self.put(4, effort);
        }
        let is_alike = has.alike && self.lot.yes(0.7);
        self.alike = if is_alike {
            self.lot.from(0, 7) as usize
        } else {
            0
        };
        self.put(3, self.alike as i32);
        if has.fields {
            self.lot_bit();
            let upright = self.lot.yes(0.3);
            self.flag(upright);
        }
        self.trail.clear();
        if kind == b'S' {
            for _ in 0..has.points {
                let mut way = || {
                    if self.lot.yes(0.8) {
                        self.lot.from(-20, 20)
                    } else {
                        0
                    }
                };
                let point = [way(), way()];
                self.trail.push(point);
            }
            self.trajectory();
        }
        self.quantiser();
        let most = if has.quarters { 3 } else { 2 };
        self.reach = [self.lot.from(1, most), self.lot.from(1, most)];
        self.reaches();
        self.firsts.clear();
        self.packet = 0;
        let all = self.wide * self.high;
        if kind != b'B' {
            self.same = vec![false; all as usize];
        }
        let mut at = 0;
        while at < all {
            let mut long = all;
            if has.packets {
                let most = self.lot.any(&[3, 10, 30]);
                long = self.lot.from(1, most);
            }
            let end = all.min(at + long);
            if at > 0 {
                self.begin(at);
            }
            self.packet += 1;
            if has.apart && kind != b'B' {
                self.parts(at, end);
            } else {
                (at..end).for_each(|at| self.macroblock(at));
            }
            at = end;
        }
    }
    fn quantiser(&mut self) {
        self.q = self.lot.from(1, self.has.q);
        self.put(5, self.q);
    }
    fn reaches(&mut self) {
        if self.kind != b'I' {
            self.put(3, self.reach[0]);
        }
        if self.kind == b'B' {
            self.put(3, self.reach[1]);
        }
    }
    fn trajectory(&mut self) {
        for v in self.trail.concat() {
            let (size, v) = signed(v);
            const SIZES: [(u32, u32); 8] = [
                (2, 0),
                (3, 2),
                (3, 3),
                (3, 4),
                (3, 5),
                (3, 6),
                (4, 14),
                (5, 30),
            ];
            self.out.code(SIZES[size as usize]);
            self.out.put(size, v);
            self.flag(true);
        }
    }
    fn begin(&mut self, at: i32) {
        self.fill();
        let long = match self.kind {
            b'I' => 17,
            b'B' => 16 + self.reach[0].max(self.reach[1]).max(2),
            _ => 16 + self.reach[0],
        };
        self.put(long as u32, 1);
        let all = (self.wide * self.high - 1) as u32;
        self.put((32 - all.leading_zeros()).max(1), at);
        self.quantiser();
        let again = self.lot.yes(0.3);
        self.flag(again);
        if again {
            self.flag(false);
            self.flag(true);
            self.put(Self::of_ticks(), 0);
            self.flag(true);
            self.put(2, which(self.kind));
            self.put(3, self.alike as i32);
            if self.kind == b'S' {
                self.trajectory();
            }
            self.reaches();
        }
        if self.has.named {
            self.name();
        }
    }

    /// A step away from whatever is foreseen.
    fn motion(&mut self, reach: i32) {
        for _ in 0..2 {
            let v = match self.lot.yes(0.8) {
                true => self.lot.any(&[0, 0, 1, 2, 3, 5, 9, 14, 32]),
                false => self.lot.from(0, 32),
            };
            self.out.code(self.tables.motions[&vec![v]]);
            if v != 0 {
                self.lot_bit();
                if reach > 1 {
                    let more = self.lot.from(0, (1 << (reach - 1)) - 1);
                    self.put(reach as u32 - 1, more);
                }
            }
        }
    }
    fn requantise(&mut self) {
        let step = self.lot.from(0, 3);
        self.put(2, step);
        self.q = (self.q + [-1, -2, 1, 2][step as usize]).clamp(1, 31);
    }

    /// What it is, and which blocks it has; `None` for one that nothing is told of.
    fn kind_of(&mut self) -> Option<(i32, i32, i32)> {
        if self.kind != b'I' && self.lot.yes(0.15) {
            return None;
        }
        let kinds: &[i32] = if self.kind == b'I' {
            &[3, 3, 4]
        } else {
            &[0, 0, 0, 1, 2, 2, 3, 4]
        };
        let kind = self.lot.any(kinds);
        let luma = if self.lot.yes(0.7) {
            self.lot.from(0, 15)
        } else {
            0
        };
        let chroma = if self.lot.yes(0.6) {
            self.lot.from(0, 3)
        } else {
            0
        };
        Some((kind, luma, chroma))
    }
    /// Says it. Whether the whole picture's motion moves it.
    fn say_kind(&mut self, kind: i32, chroma: i32) {
        if self.kind != b'I' {
            self.flag(false);
        }
        let of = usize::from(self.kind != b'I');
        self.out
            .code(self.tables.kinds[of][&vec![kind * 4 + chroma]]);
    }
    fn is_warped(&mut self, kind: i32) -> bool {
        if self.kind != b'S' || kind >= 2 {
            return false;
        }
        let is = self.lot.yes(0.6);
        self.flag(is);
        is
    }
    fn nothing_told(&mut self, at: i32) {
        self.flag(true);
        self.same[at as usize] = self.kind == b'P';
    }
    fn macroblock(&mut self, at: i32) {
        if self.kind == b'B' {
            return self.between(at);
        }
        while self.lot.yes(0.03) {
            if self.kind != b'I' {
                self.flag(false);
            }
            let of = usize::from(self.kind != b'I');
            self.out.code(self.tables.kinds[of][&vec![255]]);
        }
        let Some((kind, luma, chroma)) = self.kind_of() else {
            return self.nothing_told(at);
        };
        self.say_kind(kind, chroma);
        let warped = self.is_warped(kind);
        let (own, before) = (kind > 2, self.q);
        if own {
            self.lot_bit();
        }
        self.out
            .code(self.tables.patterns[&vec![if own { luma } else { 15 - luma }]]);
        if matches!(kind, 1 | 4) {
            self.requantise();
        }
        let mut two = false;
        if self.has.fields {
            if own || luma != 0 || chroma != 0 {
                self.lot_bit();
            }
            if kind < 2 && !warped {
                two = self.lot_bit();
                if two {
                    let which = self.lot.from(0, 3);
                    self.put(2, which);
                }
            }
        }
        if !own && !warped {
            let many = match kind {
                2 => 4,
                _ if two => 2,
                _ => 1,
            };
            (0..many).for_each(|_| self.motion(self.reach[0]));
        }
        self.blocks(at, own, luma << 2 | chroma, before);
    }
    fn blocks(&mut self, at: i32, own: bool, these: i32, before: i32) {
        for which in 0..6 {
            let some = these >> (5 - which) & 1 == 1;
            if !own {
                if some {
                    self.block(1, 0, None);
                }
                continue;
            }
            let alike = before >= ALIKE[self.alike];
            let more = match some || !alike {
                true => self.first_of(at, which),
                false => self.as_foreseen(at, which),
            };
            if !alike {
                self.size(which, more);
            }
            if some {
                self.block(0, if alike { 0 } else { 1 }, alike.then_some(more));
            }
        }
    }
    /// The first coefficients of the blocks on the left, between them, and above, as far as there are any.
    fn around(&self, at: i32, which: i32) -> [i32; 3] {
        let (x, y) = (at % self.wide, at / self.wide);
        let places = if which > 3 {
            [(x - 1, y, which), (x - 1, y - 1, which), (x, y - 1, which)]
        } else {
            let (u, v) = (2 * x + which % 2, 2 * y + which / 2);
            let of = |(u, v): (i32, i32)| {
                (
                    u.div_euclid(2),
                    v.div_euclid(2),
                    v.rem_euclid(2) * 2 + u.rem_euclid(2),
                )
            };
            [(u - 1, v), (u - 1, v - 1), (u, v - 1)].map(of)
        };
        places.map(|(x, y, which)| {
            let first = self
                .firsts
                .get(&(y * self.wide + x, which))
                .filter(|_| x >= 0 && y >= 0);
            let first = first.filter(|(packet, _)| *packet == self.packet);
            first.map_or(1024, |(_, first)| *first)
        })
    }
    fn foreseen(&self, at: i32, which: i32) -> i32 {
        let [left, corner, above] = self.around(at, which);
        let s = scale(which < 4, self.q);
        let near = if (left - corner).abs() < (corner - above).abs() {
            above
        } else {
            left
        };
        (near + s / 2) / s
    }
    fn as_foreseen(&mut self, at: i32, which: i32) -> i32 {
        let first = self.foreseen(at, which) * scale(which < 4, self.q);
        self.firsts
            .insert((at, which), (self.packet, first.min(2047)));
        0
    }
    /// The difference of a first coefficient, such that it stays one of a picture.
    fn first_of(&mut self, at: i32, which: i32) -> i32 {
        let (s, was) = (scale(which < 4, self.q), self.foreseen(at, which));
        let new = match self.lot.yes(0.8) {
            true => (was + self.lot.from(-20, 20)).min(2040 / s).max(1),
            false => self.lot.from(1, 2040 / s),
        };
        self.firsts.insert((at, which), (self.packet, new * s));
        new - was
    }
    fn size(&mut self, which: i32, v: i32) {
        let (size, v) = signed(v);
        let code = match (which < 4, size) {
            (true, 0) => (3, 3),
            (true, 1) => (2, 3),
            (true, 2) => (2, 2),
            (true, 3) => (3, 2),
            (true, 4) => (3, 1),
            (true, size) => (size - 1, 1),
            (false, 0) => (2, 3),
            (false, 1) => (2, 2),
            (false, 2) => (2, 1),
            (false, size) => (size, 1),
        };
        self.out.code(code);
        self.out.put(size, v);
        if size > 8 {
            self.flag(true);
        }
    }
    /// Coefficients from place `at` on; `first`: the first one is told, too, unless it is nothing.
    fn block(&mut self, of: usize, mut at: i32, first: Option<i32>) {
        let mut all = Vec::new();
        match first {
            None => {}
            Some(0) => {
                at = self.lot.from(1, 3);
                all.push((at, self.lot.any(&[-1, 1])));
                at += 1;
            }
            Some(first) => {
                all.push((0, first));
                at = 1;
            }
        }
        let many: &[i32] = if all.is_empty() {
            &[1, 2, 3, 6, 12]
        } else {
            &[0, 1, 2, 3, 6, 12]
        };
        for _ in 0..self.lot.any(many) {
            let zeros = self.lot.any(&[0, 0, 0, 1, 1, 2, 3, 5, 9, 20, 30]);
            if at + zeros > 63 {
                break;
            }
            // (Not so far from zero that it would have to be cut off.)
            let far = self
                .lot
                .any(&[1, 1, 1, 2, 3, 5, 9, 14, 30])
                .min((200 / self.q).max(1));
            all.push((zeros, far * self.lot.any(&[-1, 1])));
            at += zeros + 1;
        }
        let long = all.len();
        for (at, (zeros, v)) in all.into_iter().enumerate() {
            let (last, far) = (i32::from(at + 1 == long), v.abs());
            if self.has.back && self.kind != b'B' {
                let code = self.tables.runs_back[of].get(&(last, zeros, far));
                if let Some(code) = code.filter(|_| self.lot.yes(0.9)) {
                    self.out.code(*code);
                } else {
                    for (many, v) in [(5, 1), (1, last), (6, zeros), (1, 1), (11, far), (5, 16)] {
                        self.put(many, v);
                    }
                }
                self.flag(v < 0);
                continue;
            }
            let runs = &self.tables.runs[of];
            let plain = runs.get(&(last, zeros, far));
            let farthest = self.tables.farthest(of, last, zeros);
            let nearer = farthest.and_then(|most| runs.get(&(last, zeros, far - most)));
            let longest = self.tables.longest(of, last, far);
            let fewer = longest.and_then(|most| runs.get(&(last, zeros - most - 1, far)));
            let mut ways = Vec::new();
            ways.extend([plain; 9].into_iter().flatten().map(|_| 0));
            ways.extend([nearer; 3].into_iter().flatten().map(|_| 1));
            ways.extend([fewer; 3].into_iter().flatten().map(|_| 2));
            ways.push(3);
            match (self.lot.any(&ways), plain, nearer, fewer) {
                (0, Some(code), ..) => self.out.code(*code),
                (1, _, Some(code), _) => {
                    self.out.code(ESCAPE);
                    self.put(1, 0);
                    self.out.code(*code);
                }
                (2, .., Some(code)) => {
                    self.out.code(ESCAPE);
                    self.put(2, 2);
                    self.out.code(*code);
                }
                _ => {
                    self.out.code(ESCAPE);
                    for (many, v) in [
                        (2, 3),
                        (1, last),
                        (6, zeros),
                        (1, 1),
                        (12, v & 4095),
                        (1, 1),
                    ] {
                        self.put(many, v);
                    }
                    continue;
                }
            }
            self.flag(v < 0);
        }
    }

    /// (Their quantiser is known here.)
    fn firsts(&mut self, at: i32, before: i32, these: i32) -> Option<[i32; 6]> {
        if before < ALIKE[self.alike] {
            for which in 0..6 {
                let more = self.first_of(at, which);
                self.size(which, more);
            }
            return None;
        }
        Some(
            [0, 1, 2, 3, 4, 5].map(|which| match these >> (5 - which) & 1 {
                1 => self.first_of(at, which),
                _ => self.as_foreseen(at, which),
            }),
        )
    }
    /// A packet that says first what all of its macroblocks are.
    fn parts(&mut self, first: i32, end: i32) {
        let mut all = Vec::new();
        for at in first..end {
            let Some((kind, luma, chroma)) = self.kind_of() else {
                self.nothing_told(at);
                continue;
            };
            self.say_kind(kind, chroma);
            let mut firsts = None;
            if self.kind == b'I' {
                let before = self.q;
                if kind == 4 {
                    self.requantise();
                }
                firsts = self.firsts(at, before, luma << 2 | chroma);
            } else {
                let warped = self.is_warped(kind);
                if kind < 3 && !warped {
                    (0..if kind == 2 { 4 } else { 1 }).for_each(|_| self.motion(self.reach[0]));
                }
            }
            all.push(Told {
                at,
                kind,
                luma,
                chroma,
                firsts,
            });
        }
        match self.kind {
            b'I' => self.put(19, 0b110_1011_0000_0000_0001),
            _ => self.put(17, 0b1_1111_0000_0000_0001),
        }
        for one in &mut all {
            let own = one.kind > 2;
            if own {
                self.lot_bit();
            }
            self.out
                .code(self.tables.patterns[&vec![if own { one.luma } else { 15 - one.luma }]]);
            if self.kind != b'I' {
                let before = self.q;
                if matches!(one.kind, 1 | 4) {
                    self.requantise();
                }
                if own {
                    one.firsts = self.firsts(one.at, before, one.luma << 2 | one.chroma);
                }
            }
        }
        for one in all {
            for which in 0..6 {
                if (one.luma << 2 | one.chroma) >> (5 - which) & 1 == 0 {
                    continue;
                }
                match one.firsts {
                    _ if one.kind < 3 => self.block(1, 0, None),
                    Some(firsts) => self.block(0, 0, Some(firsts[which])),
                    None => self.block(0, 1, None),
                }
            }
        }
    }

    fn between(&mut self, at: i32) {
        if self.same[at as usize] {
            return;
        }
        if self.lot.yes(0.15) {
            return self.flag(true);
        }
        self.flag(false);
        let some = self.lot.yes(0.7);
        self.flag(!some);
        let kind = self.lot.from(0, 3);
        self.put(kind as u32 + 1, 1);
        let these = if some { self.lot.from(0, 63) } else { 0 };
        if some {
            self.put(6, these);
        }
        if kind != 0 && these != 0 {
            let step = self.lot.from(0, 2) as usize;
            self.out.code([(1, 0), (2, 2), (2, 3)][step]);
            self.q = (self.q + [0, -2, 2][step]).clamp(1, 31);
        }
        let mut two = false;
        if self.has.fields {
            if these != 0 {
                self.lot_bit();
            }
            if kind != 0 {
                two = self.lot_bit();
                if two {
                    let (many, most) = if kind == 1 { (4, 15) } else { (2, 3) };
                    let which = self.lot.from(0, most);
                    self.put(many, which);
                }
            }
        }
        if kind == 0 {
            self.motion(1);
        }
        for side in 0..2 {
            if kind != 0 && kind != [2, 3][side] {
                (0..1 + i32::from(two)).for_each(|_| self.motion(self.reach[side]));
            }
        }
        for which in 0..6 {
            if these >> (5 - which) & 1 == 1 {
                self.block(1, 0, None);
            }
        }
    }

    /// `pictures`: such as `I0 P3 B1 B2`, a kind and when it is shown.
    fn film(mut self, pictures: &str) -> Vec<u8> {
        let mut packets = Vec::new();
        for one in pictures.split(' ') {
            let (kind, time) = (one.as_bytes()[0], one[1..].parse().unwrap_or(0));
            if kind == b'I' {
                self.layer();
                self.group(time);
            }
            self.picture(kind, time);
            self.fill();
            packets.extend(std::mem::take(&mut self.out).bytes());
        }
        packets
    }
}
/// The number a kind of picture goes by.
fn which(kind: u8) -> i32 {
    b"IPBS".iter().position(|one| *one == kind).unwrap_or(0) as i32
}

const WHOLE: &str = "I0 P1 P4 B2 B3 I5 P7 B6 P8";
const WARPED: &str = "I0 S1 S4 B2 B3 I5 S7 B6 P8";
/// The streams that are written here, by name.
pub fn streams(source: &str) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let tables = Tables::read(source)?;
    let film =
        |beginning, size, has, pictures| Stream::new(&tables, beginning, size, has).film(pictures);
    let has = Has {
        q: 9,
        points: 2,
        ..Has::default()
    };
    let plain = Has {
        weights: true,
        alike: true,
        packets: true,
        q: 20,
        ..has
    };
    let fields = Has {
        fields: true,
        quarters: true,
        ..has
    };
    let warped = Has {
        warped: true,
        quarters: true,
        named: true,
        points: 3,
        ..has
    };
    let even = Has {
        warped: true,
        packets: true,
        points: 1,
        ..has
    };
    let apart = Has {
        packets: true,
        apart: true,
        back: true,
        alike: true,
        efforts: true,
        q: 31,
        ..has
    };
    Ok(vec![
        ("plain", film(1, (5, 4), plain, WHOLE)),
        ("fields", film(2, (4, 5), fields, WHOLE)),
        ("warped", film(3, (5, 4), warped, WARPED)),
        ("even", film(4, (4, 4), even, WARPED)),
        ("apart", film(5, (5, 4), apart, "I0 P1 P2 P3 I4 P5")),
    ])
}
