//! What macroblocks are taken from: which picture, or which of its fields, where it goes on beyond its edges,
//! and how it is made darker or brighter before (8.3.2, 8.3.6.5, 8.3.8, 10.3.2 and 10.3.8 of SMPTE ST 421).

use std::sync::Arc;

use super::super::bands::Frame;
use super::header::{Entry, Lines, Taken};
use super::motion::{of_chroma, to_halves, Far};
use super::picture::Maker;
use super::take::{cubic, linear, whole, To};
use super::{Kept, Moved, Notes};

/// What becomes of the samples of a picture before others are made from it: those of luma and of chroma.
pub(super) struct Light {
    luma: [u8; 256],
    chroma: [u8; 256],
}
impl Light {
    /// By how much they are stretched, and moved (figure 67).
    pub fn new([scale, shift]: [u8; 2]) -> Self {
        let [scale, shift] = [scale, shift].map(i32::from);
        let (by, more) = match scale {
            0 => (
                -64,
                255 * 64 - shift * 2 * 64 + if shift > 31 { 128 * 64 } else { 0 },
            ),
            _ => (scale + 32, (shift - if shift > 31 { 64 } else { 0 }) * 64),
        };
        let of = |v: i32| ((v + 32) >> 6).clamp(0, 255) as u8;
        Self {
            luma: std::array::from_fn(|i| of(by * i as i32 + more)),
            chroma: std::array::from_fn(|i| of(by * (i as i32 - 128) + 128 * 64)),
        }
    }
    /// Twice the range it had, or half of it.
    pub fn range(wider: bool) -> Self {
        let all = std::array::from_fn(|i| {
            let far = i as i32 - 128;
            let far = if wider { far * 2 } else { far >> 1 };
            (far + 128).clamp(0, 255) as u8
        });
        Self {
            luma: all,
            chroma: all,
        }
    }
    /// How pictures are shown whose range was made smaller: by so many eighths, of luma and of chroma
    /// (6.2.15 and 6.2.16).
    fn levels(levels: [Option<u8>; 2]) -> Self {
        let [luma, chroma] = levels.map(|by| {
            std::array::from_fn(|i| match by {
                None => i as u8,
                Some(by) => {
                    let far = (i as i32 - 128) * (i32::from(by) + 9) + 4;
                    ((far >> 3) + 128).clamp(0, 255) as u8
                }
            })
        });
        Self { luma, chroma }
    }
    /// What a picture is shown with: brought to its whole range, if it was made in a smaller one.
    pub fn of_shown(entry: &Entry, reduced: bool) -> Option<Self> {
        match entry.levels {
            _ if reduced => Some(Self::range(true)),
            [None, None] => None,
            levels => Some(Self::levels(levels)),
        }
    }
    /// First this one, then the other.
    pub fn then(&self, other: &Self) -> Self {
        Self {
            luma: self.luma.map(|v| other.luma[usize::from(v)]),
            chroma: self.chroma.map(|v| other.chroma[usize::from(v)]),
        }
    }
    pub fn of(&self, c: usize) -> &[u8; 256] {
        if c == 0 {
            &self.luma
        } else {
            &self.chroma
        }
    }
}
pub(super) type Lights = [Option<Arc<Light>>; 2];

/// A picture others are made from.
#[derive(Clone)]
pub(super) struct Reference {
    pub frame: Kept,
    pub lines: Lines,
    /// What becomes of either field first.
    pub lights: Lights,
    /// Nothing in it moved, whatever is noted: it is the one before it again.
    pub still: bool,
    /// The motions of its fields are told in halves of a sample.
    pub halves: [bool; 2],
    /// How many frames lie between it and the one before it, as its fields say.
    pub distance: i32,
    /// It has half the range.
    pub reduced: bool,
}
impl Reference {
    /// What is noted of a row of it. (Nothing where its lines are others than those of the picture that asks.)
    pub fn notes(&self, row: usize, field: Option<usize>, lines: Lines) -> &[Moved] {
        if self.still || self.lines != lines {
            return &[];
        }
        let rows = self.frame.shape.high.div_ceil(32);
        self.frame.note(field.unwrap_or(0) * rows + row)
    }
}

/// Where a piece comes from.
#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    frame: &'a Frame<u8, Notes>,
    /// Of one of its fields.
    field: Option<usize>,
    lights: [Option<&'a Light>; 2],
    /// It has lines of two fields, each of which goes on by itself beyond the edges.
    woven: bool,
}
impl<'a> Source<'a> {
    /// Which line of the whole picture is the one that lies there.
    fn line(&self, c: usize, y: i32) -> usize {
        let last = self.frame.shape.high(c) as i32 - 1;
        let y = match (self.field, self.woven) {
            (None, false) => y.clamp(0, last),
            (None, true) if y < 0 => y & 1,
            (None, true) if y > last => last - 1 + ((y - last - 1) & 1),
            (None, true) => y,
            (Some(field), woven) => match y * 2 + field as i32 {
                // (Lines of one moment go on as they are, for both fields.)
                y if y < 0 => field as i32 * i32::from(woven),
                y if y > last && woven => last - 1 + field as i32,
                y => y.min(last),
            },
        };
        y.clamp(0, last) as usize
    }
    /// So many lines of it from a place on, `L` samples of each, and how far it is from one to the next.
    #[inline(always)]
    fn piece<'b, const L: usize>(
        &self,
        c: usize,
        at: (i32, i32),
        many: usize,
        own: &'b mut [[u8; 19 * 19]; 2],
    ) -> (&'b [u8], usize)
    where
        'a: 'b,
    {
        let [one, other] = own;
        let line = |y| self.line(c, y);
        let piece = (self.frame).of_field_by::<L>(self.field, c, at, many, one, line);
        if self.lights.iter().all(Option::is_none) {
            return piece;
        }
        let lines = piece.0.chunks(piece.1);
        for (i, (out, line)) in other.chunks_mut(L).zip(lines).take(many).enumerate() {
            let field = self
                .field
                .unwrap_or_else(|| self.line(c, at.1 + i as i32) & 1);
            match self.lights[field] {
                Some(light) => {
                    let light = light.of(c);
                    for (out, v) in out.iter_mut().zip(line) {
                        *out = light[usize::from(*v)];
                    }
                }
                None => out.copy_from_slice(&line[..L]),
            }
        }
        (other, L)
    }
}

/// Where a piece goes in the macroblock at hand: its first sample and line, how many lines apart its lines
/// are, and how many there are; and whether there is another one already it is mixed with.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub x: usize,
    pub y: usize,
    pub step: usize,
    pub high: usize,
    pub second: bool,
}
impl<'a> Maker<'a> {
    /// The picture on one side: of a field, the one it is itself in it (or the other one).
    #[inline(always)]
    pub fn source(&self, side: usize, other: bool) -> Option<Source<'a>> {
        let field = self.field.map(|own| if other { 1 - own } else { own });
        if let (true, Some(first)) = (side == 0 && other, self.first_field()) {
            // The field that came before it is in the same frame.
            let light = self.plan.first_light.as_deref();
            return Some(Source {
                frame: first,
                field: None,
                lights: [light; 2],
                woven: false,
            });
        }
        let from = self.references[side].as_ref()?;
        Some(Source {
            frame: &from.frame,
            field,
            lights: [0, 1].map(|field| from.lights[field].as_deref()),
            woven: from.lines != Lines::All,
        })
    }
    /// One of the fields of a picture for a macroblock of a frame that has both.
    pub fn source_field(&self, side: usize, field: usize) -> Option<Source<'a>> {
        self.source(side, false).map(|source| Source {
            field: Some(field),
            ..source
        })
    }
    /// The macroblock at hand as it was in the picture before. Says whether there is one.
    pub fn same_place(&mut self) -> bool {
        let side = usize::from(self.references[0].is_none());
        let Some(source) = self.source(side, false) else {
            return false;
        };
        let [x, y] = [self.spot.column, self.spot.row].map(|v| v as i32 * 64);
        let place = Place {
            x: 0,
            y: 0,
            step: 1,
            high: 16,
            second: false,
        };
        self.luma::<16, 19, 17>(&source, [x, y], place);
        let place = Place { high: 8, ..place };
        self.chroma::<8>(&source, [x / 2, y / 2], place);
        true
    }
    /// Luma from a place (in quarters of a sample), `W` samples to a line.
    #[inline(always)]
    pub fn luma<const W: usize, const L: usize, const M: usize>(
        &mut self,
        source: &Source<'a>,
        [x, y]: [i32; 2],
        place: Place,
    ) {
        let stride = self.strides[0];
        let out = self.spot.first[0] + place.y * stride + place.x;
        let to = To {
            out: &mut self.now[0][out..],
            stride: stride * place.step,
            high: place.high,
            second: place.second,
        };
        let part = [x & 3, y & 3].map(|v| v as usize);
        let (x, y) = (x >> 2, y >> 2);
        let own = &mut *self.beyond;
        let (high, less) = (place.high, self.picture.front.down);
        match part {
            [0, 0] => whole::<W>(source.piece::<W>(0, (x, y), high, own), to),
            _ if self.picture.taken == Taken::Middles => {
                let from = source.piece::<M>(0, (x, y), high + 1, own);
                linear::<W, M>(from, part, less, to);
            }
            [_, 0] => {
                let from = source.piece::<L>(0, (x - 1, y), high, own);
                cubic::<W, L>(from, part, less, to);
            }
            _ => {
                let from = source.piece::<L>(0, (x - 1, y - 1), high + 3, own);
                cubic::<W, L>(from, part, less, to);
            }
        }
    }
    /// Both planes of chroma, 8 or 4 samples to a line.
    #[inline(always)]
    pub fn chroma<const W: usize>(&mut self, source: &Source<'a>, [x, y]: [i32; 2], place: Place) {
        let part = [x & 3, y & 3].map(|v| v as usize);
        let (x, y) = (x >> 2, y >> 2);
        for c in 1..3 {
            let stride = self.strides[c];
            let out = self.spot.first[c] + place.y * stride + place.x;
            let to = To {
                out: &mut self.now[c][out..],
                stride: stride * place.step,
                high: place.high,
                second: place.second,
            };
            let own = &mut *self.beyond;
            if part == [0; 2] {
                whole::<W>(source.piece::<W>(c, (x, y), place.high, own), to);
            } else {
                let from = source.piece::<9>(c, (x, y), place.high + 1, own);
                linear::<W, 9>(from, part, self.picture.front.down, to);
            }
        }
    }
    /// How far chroma goes with luma, in quarters of its own samples.
    #[inline(always)]
    pub fn far_of_chroma(&self, far: [i32; 2]) -> [i32; 2] {
        let far = far.map(|v| of_chroma(v as i16));
        match self.plan.entry.fast {
            true => far.map(to_halves),
            false => far,
        }
    }
    /// Where the simple and the main profile have what lies too far out: no farther than next to the picture.
    /// (`at`: where it begins, in quarters; `size`: of a macroblock in this plane.)
    #[inline(always)]
    pub fn near(&self, at: [i32; 2], size: i32) -> [i32; 2] {
        if self.plan.advanced {
            return at;
        }
        [0, 1].map(|i| {
            let whole = (at[i] >> 2).clamp(-size, self.blocks[i] as i32 * size);
            whole * 4 + (at[i] & 3)
        })
    }
    /// The macroblock at hand in one piece, from one side. `other`: from the other field than its own.
    #[inline(always)]
    pub fn in_one(&mut self, side: usize, far: [i32; 2], other: bool, second: bool) -> Option<Far> {
        let source = self.source(side, other)?;
        let first = [self.spot.column, self.spot.row].map(|v| v as i32 * 64);
        let down = self.between_fields(other);
        let place = Place {
            x: 0,
            y: 0,
            step: 1,
            high: 16,
            second,
        };
        let at = self.near([first[0] + far[0], first[1] + far[1] + down], 16);
        self.luma::<16, 19, 17>(&source, at, place);
        let place = Place { high: 8, ..place };
        let first = first.map(|v| v / 2);
        if self.picture.kind == super::header::Kind::Between && !self.plan.advanced {
            // (Here chroma follows what is left of the motion of luma.)
            let far = [0, 1].map(|i| at[i] - first[i] * 2);
            let far = self.far_of_chroma(far);
            self.chroma::<8>(&source, [first[0] + far[0], first[1] + far[1]], place);
            return Some(far.map(|v| v as i16));
        }
        let far = self.far_of_chroma(far);
        let at = self.near([first[0] + far[0], first[1] + far[1] + down], 8);
        self.chroma::<8>(&source, at, place);
        Some([0, 1].map(|i| (at[i] - first[i]) as i16))
    }
    /// The lines of the other field lie between those of a field: how far a motion goes to stay where it is.
    #[inline(always)]
    pub fn between_fields(&self, other: bool) -> i32 {
        match self.field {
            Some(own) if other => own as i32 * 4 - 2,
            _ => 0,
        }
    }
}
