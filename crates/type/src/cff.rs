//! Outlines as PostScript writes them (`CFF `, `CFF2`): small programs that draw. Of typefaces that can be varied
//! only what they are to begin with is drawn.

use std::ops::Range;

use crate::file::Numbers;
use crate::outline::{Kind, Outline, Point};

/// A row of pieces of any length.
#[derive(Clone, Default, Debug)]
pub struct Row {
    many: usize,
    wide: usize,
    places: usize,
    /// One before the first piece: places are counted from one.
    base: usize,
}
impl Row {
    /// It, and what comes after it.
    fn read(table: &[u8], at: usize, is_two: bool) -> Option<(Self, usize)> {
        let (many, at) = match is_two {
            true => (table.u32(at)? as usize, at + 4),
            false => (table.u16(at)?.into(), at + 2),
        };
        if many == 0 {
            return Some((Self::default(), at));
        }
        let wide = usize::from(table.u8(at).filter(|wide| (1..=4).contains(wide))?);
        let places = at + 1;
        let base = places.checked_add(many.checked_add(1)?.checked_mul(wide)?)? - 1;
        let row = Self {
            many,
            wide,
            places,
            base,
        };
        let end = base.checked_add(row.place(table, many)?)?;
        (end <= table.len()).then_some((row, end))
    }
    fn place(&self, table: &[u8], i: usize) -> Option<usize> {
        let bytes = table.part(self.places + i * self.wide, self.wide)?;
        Some(
            bytes
                .iter()
                .fold(0, |all, byte| all << 8 | usize::from(*byte)),
        )
    }
    fn get<'a>(&self, table: &'a [u8], i: usize) -> Option<&'a [u8]> {
        let i = (i < self.many).then_some(i)?;
        let (from, to) = (self.place(table, i)?, self.place(table, i + 1)?);
        table.get(self.base + from..self.base.checked_add(to)?)
    }
}

/// Words with numbers before them.
fn words(mut data: &[u8], mut tell: impl FnMut(u16, &[f64])) -> Option<()> {
    let mut numbers = Vec::new();
    while let Some(first) = data.u8(0) {
        let long = match first {
            0..=21 => {
                let (word, long) = match first {
                    12 => (0x0c00 | u16::from(data.u8(1)?), 2),
                    _ => (first.into(), 1),
                };
                tell(word, &numbers);
                numbers.clear();
                long
            }
            28 => {
                numbers.push(data.i16(1)?.into());
                3
            }
            29 => {
                numbers.push(data.i32(1)?.into());
                5
            }
            30 => {
                let mut text = String::new();
                let mut long = 1;
                'all: loop {
                    let byte = data.u8(long)?;
                    long += 1;
                    for half in [byte >> 4, byte & 15] {
                        match half {
                            0..=9 => text.push(char::from(b'0' + half)),
                            10 => text.push('.'),
                            11 => text.push('E'),
                            12 => text.push_str("E-"),
                            14 => text.push('-'),
                            _ => break 'all,
                        }
                    }
                }
                numbers.push(text.parse().unwrap_or(0.));
                long
            }
            32..=246 => {
                numbers.push(f64::from(first) - 139.);
                1
            }
            247..=254 => {
                numbers.push(two_bytes(first, data.u8(1)?).into());
                2
            }
            _ => 1,
        };
        data = data.from(long)?;
    }
    Some(())
}
fn two_bytes(first: u8, second: u8) -> i32 {
    let (first, second) = (i32::from(first), i32::from(second));
    match first {
        ..=250 => (first - 247) * 256 + second + 108,
        _ => -(first - 251) * 256 - second - 108,
    }
}

/// What a part of the glyphs has for itself.
#[derive(Clone, Default, Debug)]
struct Own {
    pieces: Row,
    variation: usize,
}

#[derive(Clone, Debug)]
pub struct Cff {
    is_two: bool,
    glyphs: Row,
    shared: Row,
    own: Vec<Own>,
    /// Which part of the glyphs each is of.
    parts: Option<usize>,
    /// Which letter each glyph is, for those that are made of two others.
    names: usize,
    /// How many ways each kind of variation has.
    ways: Vec<usize>,
}
impl Cff {
    pub fn read(table: &[u8]) -> Option<Self> {
        let is_two = table.u8(0)? == 2;
        let start = usize::from(table.u8(2)?);
        let (top, shared) = if is_two {
            let long = usize::from(table.u16(3)?);
            (table.part(start, long)?, start + long)
        } else {
            let (_, after) = Row::read(table, start, false)?;
            let (tops, after) = Row::read(table, after, false)?;
            let (_, after) = Row::read(table, after, false)?;
            (tops.get(table, 0)?, after)
        };
        let (shared, _) = Row::read(table, shared, is_two)?;
        let place = |of: &[f64]| of.last().map_or(0, |v| *v as usize);
        let (mut glyphs, mut own, mut all, mut parts, mut names, mut store) = (0, None, 0, 0, 0, 0);
        words(top, |word, of| match word {
            17 => glyphs = place(of),
            18 => own = private(of),
            15 => names = place(of),
            24 => store = place(of),
            0x0c24 => all = place(of),
            0x0c25 => parts = place(of),
            _ => {}
        })?;
        let (glyphs, _) = Row::read(table, glyphs, is_two)?;
        let own = match all {
            0 => vec![own.map_or_else(Own::default, |place| Own::read(table, place, is_two))],
            all => {
                let (all, _) = Row::read(table, all, is_two)?;
                let part = |i: usize| {
                    let mut own = None;
                    words(all.get(table, i)?, |word, of| {
                        if word == 18 {
                            own = private(of);
                        }
                    })?;
                    Some(own.map_or_else(Own::default, |place| Own::read(table, place, is_two)))
                };
                (0..all.many.min(256))
                    .map(|i| part(i).unwrap_or_default())
                    .collect()
            }
        };
        Some(Self {
            is_two,
            glyphs,
            shared,
            own,
            parts: (parts != 0).then_some(parts),
            names,
            ways: ways(table, store).unwrap_or_default(),
        })
    }
    pub fn many(&self) -> usize {
        self.glyphs.many
    }
    fn part(&self, table: &[u8], glyph: u16) -> usize {
        let part = || {
            let table = table.from(self.parts?)?;
            let row = |wide: usize, many: usize, at: usize| {
                let place = |i: usize| match wide {
                    2 => table.u16(at + 3 * i).map(u32::from),
                    _ => table.u32(at + 6 * i),
                };
                let after = |i: usize| place(i).is_none_or(|first| first > glyph.into());
                let i = crate::letters::first(many, after)
                    .unwrap_or(many)
                    .checked_sub(1)?;
                match wide {
                    2 => table.u8(at + 3 * i + 2).map(usize::from),
                    _ => table.u16(at + 6 * i + 4).map(usize::from),
                }
            };
            match table.u8(0)? {
                0 => table.u8(1 + usize::from(glyph)).map(usize::from),
                3 => row(2, table.u16(1)?.into(), 3),
                4 => row(4, table.u32(1)? as usize, 5),
                _ => None,
            }
        };
        part().unwrap_or(0)
    }
    /// The glyph, and the strokes it says lie flat: each with its lower and its upper end.
    pub fn outline(&self, table: &[u8], glyph: u16) -> Option<(Outline, Vec<[f32; 2]>)> {
        let mut hand = Hand::of(self, table, glyph)?;
        hand.run(self.glyphs.get(table, glyph.into())?, 0)?;
        if hand.is_open {
            hand.outline.close();
        }
        Some((hand.outline, hand.flat))
    }
    /// The glyph that has one of the 229 names every such typeface knows, by its number.
    fn named(&self, table: &[u8], name: u16) -> Option<u16> {
        let many = u16::try_from(self.glyphs.many).ok()?;
        match self.names {
            // (The well-known ones in their own order.)
            0..=2 => Some(name).filter(|name| *name < many),
            at => {
                let table = table.from(at)?;
                let kind = table.u8(0)?;
                let (mut glyph, mut at) = (1_u16, 1);
                while glyph < many {
                    let first = table.u16(at)?;
                    let (more, long) = match kind {
                        0 => (0, 2),
                        1 => (table.u8(at + 2)?.into(), 3),
                        _ => (table.u16(at + 2)?, 4),
                    };
                    if let Some(by) = name.checked_sub(first).filter(|by| *by <= more) {
                        return glyph.checked_add(by);
                    }
                    glyph = glyph.checked_add(more)?.checked_add(1)?;
                    at += long;
                }
                None
            }
        }
    }
}
fn private(of: &[f64]) -> Option<Range<usize>> {
    let [long, at] = of.get(of.len().checked_sub(2)?..)? else {
        return None;
    };
    let (long, at) = (*long as usize, *at as usize);
    Some(at..at.checked_add(long)?)
}
impl Own {
    fn read(table: &[u8], place: Range<usize>, is_two: bool) -> Self {
        let mut own = Self::default();
        let start = place.start;
        let read = |data: &[u8]| {
            words(data, |word, of| match (word, of.last()) {
                (19, Some(at)) => {
                    let row = Row::read(table, start.saturating_add(*at as usize), is_two);
                    own.pieces = row.map(|row| row.0).unwrap_or_default();
                }
                (22, Some(kind)) => own.variation = *kind as usize,
                _ => {}
            })
        };
        table.get(place).and_then(read);
        own
    }
}
/// How many ways each kind of variation has, of the store they are kept in.
fn ways(table: &[u8], store: usize) -> Option<Vec<usize>> {
    // (The store's length comes before it.)
    let store = (store != 0).then(|| table.from(store + 2))??;
    let many = usize::from(store.u16(6)?);
    let of = |i: usize| {
        let of = store.to32(8 + 4 * i).and_then(|data| data.u16(4));
        of.map_or(0, usize::from)
    };
    Some((0..many).map(of).collect())
}

/// Who draws a glyph by its program.
struct Hand<'a> {
    cff: &'a Cff,
    table: &'a [u8],
    own: &'a Own,
    numbers: Vec<f32>,
    kept: [f32; 32],
    x: f32,
    y: f32,
    outline: Outline,
    is_open: bool,
    /// Strokes that were announced: only how many matters to what follows.
    strokes: usize,
    flat: Vec<[f32; 2]>,
    has_width: bool,
    ways: usize,
    /// Nobody needs a million steps for a letter.
    steps: u32,
    is_over: bool,
}
impl<'a> Hand<'a> {
    fn of(cff: &'a Cff, table: &'a [u8], glyph: u16) -> Option<Self> {
        let own = cff.own.get(cff.part(table, glyph)).or(cff.own.first())?;
        Some(Self {
            cff,
            table,
            own,
            numbers: Vec::with_capacity(48),
            kept: [0.; 32],
            x: 0.,
            y: 0.,
            outline: Outline::default(),
            is_open: false,
            strokes: 0,
            flat: Vec::new(),
            has_width: cff.is_two,
            ways: cff.ways.get(own.variation).copied().unwrap_or(0),
            steps: 0,
            is_over: false,
        })
    }
    fn add(&mut self, dx: f32, dy: f32, kind: Kind) {
        (self.x, self.y) = (self.x + dx, self.y + dy);
        self.outline.points.push(Point::new(self.x, self.y, kind));
    }
    fn curve(&mut self, [a, b, c, d, e, f]: [f32; 6]) {
        self.add(a, b, Kind::Pair);
        self.add(c, d, Kind::Pair);
        self.add(e, f, Kind::On);
    }
    fn go(&mut self, dx: f32, dy: f32) {
        if self.is_open {
            self.outline.close();
        }
        self.is_open = true;
        self.add(dx, dy, Kind::On);
    }
    /// The first number may be the glyph's width, where there is one more than needed.
    fn width(&mut self, needs: usize) {
        if !std::mem::replace(&mut self.has_width, true) && self.numbers.len() > needs {
            self.numbers.remove(0);
        }
    }
    fn announce(&mut self, are_flat: bool) {
        let pairs = self.numbers.len() / 2;
        self.width(2 * pairs);
        self.strokes += pairs;
        if are_flat {
            let mut at = 0.;
            for pair in self.numbers.chunks_exact(2) {
                let (from, to) = (at + pair[0], at + pair[0] + pair[1]);
                self.flat.push([from, to]);
                at = to;
            }
        }
        self.numbers.clear();
    }
    fn call(&mut self, is_shared: bool, deep: u32) -> Option<()> {
        let row = if is_shared {
            &self.cff.shared
        } else {
            &self.own.pieces
        };
        let base = match row.many {
            0..1240 => 107,
            1240..33900 => 1131,
            _ => 32768,
        };
        let i = usize::try_from(self.numbers.pop()? as i32 + base).ok()?;
        let piece = row.get(self.table, i)?;
        self.run(piece, deep + 1)
    }
    fn run(&mut self, code: &[u8], deep: u32) -> Option<()> {
        if deep > 12 {
            return None;
        }
        let mut at = 0;
        while let Some(first) = code.u8(at) {
            at += 1;
            self.steps += 1;
            if self.steps > 500_000 || self.outline.points.len() > Outline::MOST {
                return None;
            }
            match first {
                28 => {
                    self.numbers.push(code.i16(at)?.into());
                    at += 2;
                }
                32..=246 => self.numbers.push(f32::from(first) - 139.),
                247..=254 => {
                    self.numbers.push(two_bytes(first, code.u8(at)?) as f32);
                    at += 1;
                }
                255 => {
                    self.numbers.push(code.fixed(at)?);
                    at += 4;
                }
                1 | 18 => self.announce(true),
                3 | 23 => self.announce(false),
                19 | 20 => {
                    // (Upright strokes may come without their own word.)
                    self.announce(false);
                    at += self.strokes.div_ceil(8);
                }
                10 | 29 => self.call(first == 29, deep)?,
                11 => return Some(()),
                14 => {
                    self.end(deep)?;
                    self.is_over = true;
                }
                12 => {
                    let second = code.u8(at)?;
                    at += 1;
                    self.count(second)?;
                }
                _ => self.draw(first)?,
            }
            if self.is_over {
                return Some(());
            }
            if self.numbers.len() > 513 {
                return None;
            }
        }
        Some(())
    }
    /// The end; four numbers before it are two letters of which this one is made.
    fn end(&mut self, deep: u32) -> Option<()> {
        if self.is_open {
            self.outline.close();
            self.is_open = false;
        }
        self.width(if self.numbers.len() >= 4 { 4 } else { 0 });
        let [.., dx, dy, base, mark] = self.numbers[..] else {
            return Some(());
        };
        for (letter, dx, dy) in [(base, 0., 0.), (mark, dx, dy)] {
            let glyph = self.cff.named(self.table, name(letter as u8)?)?;
            let mut hand = Hand::of(self.cff, self.table, glyph)?;
            (hand.x, hand.y) = (dx, dy);
            hand.run(self.cff.glyphs.get(self.table, glyph.into())?, deep + 4)?;
            let from = self.outline.points.len();
            self.outline.points.extend(hand.outline.points);
            self.outline
                .ends
                .extend(hand.outline.ends.iter().map(|end| from + end));
            self.flat.extend(hand.flat);
        }
        Some(())
    }
    fn draw(&mut self, word: u8) -> Option<()> {
        match word {
            21 => self.width(2),
            4 | 22 => self.width(1),
            15 | 16 => {}
            _ => self.has_width = true,
        }
        let of = std::mem::take(&mut self.numbers);
        match word {
            21 => self.go(*of.first()?, *of.get(1)?),
            22 => self.go(*of.first()?, 0.),
            4 => self.go(0., *of.first()?),
            5 => of
                .chunks_exact(2)
                .for_each(|p| self.add(p[0], p[1], Kind::On)),
            6 | 7 => {
                for (i, by) in of.iter().enumerate() {
                    match (i % 2 == 0) == (word == 6) {
                        true => self.add(*by, 0., Kind::On),
                        false => self.add(0., *by, Kind::On),
                    }
                }
            }
            8 => of.chunks_exact(6).for_each(|c| self.six(c)),
            24 => {
                let curves = of.len().saturating_sub(2) / 6 * 6;
                of[..curves].chunks_exact(6).for_each(|c| self.six(c));
                if let [dx, dy, ..] = of[curves..] {
                    self.add(dx, dy, Kind::On);
                }
            }
            25 => {
                let lines = of.len().checked_sub(6)? / 2 * 2;
                of[..lines]
                    .chunks_exact(2)
                    .for_each(|p| self.add(p[0], p[1], Kind::On));
                self.six(&of[lines..]);
            }
            26 | 27 => {
                let odd = of.len() % 4 != 0;
                let mut across = if odd { *of.first()? } else { 0. };
                for c in of[usize::from(odd)..].chunks_exact(4) {
                    match word {
                        26 => self.curve([across, c[0], c[1], c[2], 0., c[3]]),
                        _ => self.curve([c[0], across, c[1], c[2], c[3], 0.]),
                    }
                    across = 0.;
                }
            }
            30 | 31 => {
                let mut is_flat = word == 31;
                let curves = of.len() / 4;
                for (i, c) in of.chunks_exact(4).enumerate() {
                    let last = match of.len() % 4 == 1 && i + 1 == curves {
                        true => of[of.len() - 1],
                        false => 0.,
                    };
                    match is_flat {
                        true => self.curve([c[0], 0., c[1], c[2], last, c[3]]),
                        false => self.curve([0., c[0], c[1], c[2], c[3], last]),
                    }
                    is_flat = !is_flat;
                }
            }
            15 if self.cff.is_two => {
                let kind = *of.last()? as usize;
                self.ways = self.cff.ways.get(kind).copied().unwrap_or(0);
            }
            16 if self.cff.is_two => {
                // Each number comes with how it varies: only what it is to begin with stays.
                let many = *of.last()? as usize;
                let all = many.checked_mul(self.ways + 1)?;
                let from = (of.len() - 1).checked_sub(all)?;
                self.numbers.extend(&of[..from + many]);
            }
            _ => {}
        }
        Some(())
    }
    fn six(&mut self, c: &[f32]) {
        if let Some(c) = c.first_chunk() {
            self.curve(*c);
        }
    }
    /// Curves that are nearly flat, and sums.
    fn count(&mut self, word: u8) -> Option<()> {
        if (34..=37).contains(&word) {
            let of = std::mem::take(&mut self.numbers);
            match (word, &of[..]) {
                (34, [a, b, c, d, e, f, g, ..]) => {
                    self.curve([*a, 0., *b, *c, *d, 0.]);
                    self.curve([*e, 0., *f, -c, *g, 0.]);
                }
                (35, [first @ .., _]) if first.len() == 12 => {
                    self.six(&first[..6]);
                    self.six(&first[6..]);
                }
                (36, [a, b, c, d, e, f, g, h, i, ..]) => {
                    self.curve([*a, *b, *c, *d, *e, 0.]);
                    self.curve([*f, 0., *g, *h, *i, -(b + d + h)]);
                }
                (37, [first @ .., last]) if first.len() == 10 => {
                    let sum = |from: usize| -> f32 { first[from..].iter().step_by(2).sum() };
                    let (dx, dy) = (sum(0), sum(1));
                    let end = match dx.abs() > dy.abs() {
                        true => [*last, -dy],
                        false => [-dx, *last],
                    };
                    self.six(&first[..6]);
                    self.curve([first[6], first[7], first[8], first[9], end[0], end[1]]);
                }
                _ => return None,
            }
            return Some(());
        }
        let numbers = &mut self.numbers;
        let mut pop = || numbers.pop();
        let is = |so: bool| f32::from(u8::from(so));
        let said = match word {
            3 => {
                let (b, a) = (pop()?, pop()?);
                is(a != 0. && b != 0.)
            }
            4 => {
                let (b, a) = (pop()?, pop()?);
                is(a != 0. || b != 0.)
            }
            5 => is(pop()? == 0.),
            9 => pop()?.abs(),
            10 => pop()? + pop()?,
            11 => -(pop()? - pop()?),
            12 => {
                let b = pop()?;
                pop()? / b
            }
            14 => -pop()?,
            15 => is(pop()? == pop()?),
            18 => {
                pop()?;
                return Some(());
            }
            20 => {
                let (at, v) = (pop()? as usize, pop()?);
                *self.kept.get_mut(at)? = v;
                return Some(());
            }
            21 => *self.kept.get(pop()? as usize)?,
            22 => {
                let (d, c, b, a) = (pop()?, pop()?, pop()?, pop()?);
                if c <= d {
                    a
                } else {
                    b
                }
            }
            23 => 0.5,
            24 => pop()? * pop()?,
            26 => pop()?.max(0.).sqrt(),
            27 => {
                let v = *numbers.last()?;
                v
            }
            28 => {
                let (b, a) = (pop()?, pop()?);
                numbers.push(b);
                a
            }
            29 => {
                let i = pop()?.max(0.) as usize;
                *numbers.get(numbers.len().checked_sub(i + 1)?)?
            }
            30 => {
                let (by, many) = (pop()? as i64, pop()? as usize);
                let from = numbers.len().checked_sub(many)?;
                if many > 0 {
                    numbers[from..].rotate_right(by.rem_euclid(many as i64) as usize);
                }
                return Some(());
            }
            _ => {
                numbers.clear();
                return Some(());
            }
        };
        self.numbers.push(said);
        Some(())
    }
}
/// The number of the name that a letter has in Adobe's own order.
fn name(letter: u8) -> Option<u16> {
    Some(u16::from(match letter {
        32..=126 => letter - 31,
        161..=175 => letter - 65,
        177..=180 => letter - 66,
        182..=189 => letter - 67,
        191 => 123,
        193..=200 => letter - 69,
        202 | 203 => letter - 70,
        205..=208 => letter - 71,
        225 => 138,
        227 => 139,
        232..=235 => letter - 92,
        241 => 144,
        245 => 145,
        248..=251 => letter - 102,
        _ => return None,
    }))
}
