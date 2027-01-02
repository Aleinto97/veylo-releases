//! Outlines as TrueType writes them (`glyf`): points with a bend between them, and glyphs made of others.

use crate::file::Numbers;
use crate::outline::{Kind, Outline, Point};

/// The tables a glyph is read from.
#[derive(Clone, Copy)]
pub struct Glyphs<'a> {
    pub glyf: &'a [u8],
    pub loca: &'a [u8],
    /// Places in four bytes, not in two.
    pub is_long: bool,
    pub measures: Measures<'a>,
}
/// How far to go after each glyph, and where it begins (`hmtx`, `vmtx`).
#[derive(Clone, Copy)]
pub struct Measures<'a> {
    pub table: &'a [u8],
    /// The first ones that have a width of their own; the others have the last one's.
    pub many: u16,
}
impl Measures<'_> {
    pub fn advance(&self, glyph: u16) -> u16 {
        let i = usize::from(glyph.min(self.many.saturating_sub(1)));
        self.table.u16(4 * i).unwrap_or(0)
    }
    pub fn start(&self, glyph: u16) -> Option<i16> {
        let (glyph, many) = (usize::from(glyph), usize::from(self.many));
        match glyph.checked_sub(many) {
            None => self.table.i16(4 * glyph + 2),
            Some(after) => self.table.i16(4 * many + 2 * after),
        }
    }
}

/// How deep glyphs may be made of others.
const DEEP: u32 = 8;

const ON: u8 = 1;
const SHORT_X: u8 = 2;
const SHORT_Y: u8 = 4;
const AGAIN: u8 = 8;
const SAME_X: u8 = 16;
const SAME_Y: u8 = 32;

const WORDS: u16 = 1;
const ARE_PLACES: u16 = 2;
const ONE_SCALE: u16 = 8;
const MORE: u16 = 32;
const TWO_SCALES: u16 = 64;
const FOUR_SCALES: u16 = 128;
const ITS_MEASURES: u16 = 512;
const SCALED_PLACE: u16 = 2048;

impl Glyphs<'_> {
    /// Nothing where there is nothing to see, as of a space.
    pub fn outline(&self, glyph: u16) -> Option<Outline> {
        let mut outline = Outline::default();
        let start = self.add(glyph, &mut outline, 0)?;
        // Glyphs start where `hmtx` says, whatever their points say.
        if start != 0. {
            outline.change(|x, y| (x + start, y));
        }
        Some(outline)
    }
    fn data(&self, glyph: u16) -> Option<&[u8]> {
        let i = usize::from(glyph);
        let place = |i: usize| match self.is_long {
            true => self.loca.u32(4 * i).map(|at| at as usize),
            false => self.loca.u16(2 * i).map(|at| 2 * usize::from(at)),
        };
        let (from, to) = (place(i)?, place(i + 1).unwrap_or(self.glyf.len()));
        self.glyf.get(from..to.min(self.glyf.len()))
    }
    /// Says how far the whole has to move to the right.
    fn add(&self, glyph: u16, outline: &mut Outline, deep: u32) -> Option<f32> {
        let data = self.data(glyph)?;
        if data.is_empty() {
            return Some(0.);
        }
        let start = f32::from(data.i16(2)?);
        let start = self
            .measures
            .start(glyph)
            .map_or(0., |its| f32::from(its) - start);
        match data.i16(0)? {
            many @ 0.. => {
                plain(data.from(10)?, many.cast_unsigned().into(), outline).map(|()| start)
            }
            _ if deep == DEEP => None,
            _ => self.made(data.from(10)?, outline, deep + 1, start),
        }
    }
    /// One that is made of others.
    fn made(&self, mut data: &[u8], outline: &mut Outline, deep: u32, start: f32) -> Option<f32> {
        let mut start = start;
        loop {
            let (flags, glyph) = (data.u16(0)?, data.u16(2)?);
            let (a, b, mut at) = match flags & WORDS != 0 {
                true => (data.i16(4)?, data.i16(6)?, 8),
                false => (data.i8(4)?.into(), data.i8(5)?.into(), 6),
            };
            let mut scale = |many: usize| {
                let from = at;
                at += 2 * many;
                move |i: usize| data.f2dot14(from + 2 * i)
            };
            let [xx, xy, yx, yy] = if flags & ONE_SCALE != 0 {
                let both = scale(1)(0)?;
                [both, 0., 0., both]
            } else if flags & TWO_SCALES != 0 {
                let of = scale(2);
                [of(0)?, 0., 0., of(1)?]
            } else if flags & FOUR_SCALES != 0 {
                let of = scale(4);
                [of(0)?, of(1)?, of(2)?, of(3)?]
            } else {
                [1., 0., 0., 1.]
            };
            let from = outline.points.len();
            let its_start = self.add(glyph, outline, deep)?;
            if flags & ITS_MEASURES != 0 {
                start = its_start;
            }
            if outline.points.len() > Outline::MOST {
                return None;
            }
            let turned = |x: f32, y: f32| (x * xx + y * yx, x * xy + y * yy);
            for point in &mut outline.points[from..] {
                (point.x, point.y) = turned(point.x, point.y);
            }
            let (x, y) = if flags & ARE_PLACES != 0 {
                let (x, y) = (f32::from(a), f32::from(b));
                match flags & SCALED_PLACE != 0 {
                    true => (x * xx.hypot(xy), y * yx.hypot(yy)),
                    false => (x, y),
                }
            } else {
                // Two points that lie on each other. (These are numbers without a sign.)
                let place = |v: i16| match flags & WORDS != 0 {
                    true => usize::from(v.cast_unsigned()),
                    false => usize::from(v.cast_unsigned() & 0xff),
                };
                let to = outline.points[..from].get(place(a))?;
                let of = outline.points[from..].get(place(b))?;
                (to.x - of.x, to.y - of.y)
            };
            for point in &mut outline.points[from..] {
                (point.x, point.y) = (point.x + x, point.y + y);
            }
            if flags & MORE == 0 {
                return Some(start);
            }
            data = data.from(at)?;
        }
    }
}

/// One of points alone.
fn plain(data: &[u8], lines: usize, outline: &mut Outline) -> Option<()> {
    if lines == 0 {
        return Some(());
    }
    let from = outline.points.len();
    let mut many = 0;
    for line in 0..lines {
        let end = usize::from(data.u16(2 * line)?) + 1;
        if end < many {
            return None;
        }
        many = end;
        outline.ends.push(from + end);
    }
    if from + many > Outline::MOST {
        return None;
    }
    let orders = usize::from(data.u16(2 * lines)?);
    let mut rest = data.from(2 * lines + 2 + orders)?.iter().copied();
    let mut flags = Vec::with_capacity(many);
    while flags.len() < many {
        let flag = rest.next()?;
        let again = if flag & AGAIN != 0 { rest.next()? } else { 0 };
        let times = (usize::from(again) + 1).min(many - flags.len());
        flags.extend(std::iter::repeat_n(flag, times));
    }
    outline.points.extend(flags.iter().map(|flag| {
        let kind = match flag & ON != 0 {
            true => Kind::On,
            false => Kind::Bend,
        };
        Point::new(0., 0., kind)
    }));
    // All across first, and then all up: each from the one before.
    let mut places = |short: u8, same: u8, to: fn(&mut Point) -> &mut f32| {
        let mut place = 0_i32;
        for (flag, point) in flags.iter().zip(&mut outline.points[from..]) {
            place += match (flag & short != 0, flag & same != 0) {
                (true, true) => i32::from(rest.next()?),
                (true, false) => -i32::from(rest.next()?),
                (false, true) => 0,
                (false, false) => i16::from_be_bytes([rest.next()?, rest.next()?]).into(),
            };
            *to(point) = place as f32;
        }
        Some(())
    };
    places(SHORT_X, SAME_X, |point| &mut point.x)?;
    places(SHORT_Y, SAME_Y, |point| &mut point.y)?;
    Some(())
}
