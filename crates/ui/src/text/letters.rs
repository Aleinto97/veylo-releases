//! The picture that holds every letter drawn so far, as large as it was drawn: one beside the other, line by line.

use std::sync::Arc;

use veylo_type::{fit, ink, Face};

use crate::color::Color32;
use crate::math::{pos2, vec2, Pos2, Vec2};
use crate::picture::{
    ColorImage, CoverImage, Grows, ImageData, ImageDelta, TextureId, TextureOptions,
};
use crate::quick::Map;
use crate::text::ahead::Ahead;
use crate::text::faces::ReadPng;

/// Free between two letters, in points of the picture.
const FREE: usize = 1;
/// The largest circle that is kept there.
const LARGEST: f32 = 8.;

/// A small circle that is there already.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Disc {
    pub radius: f32,
    /// Where it is in the picture, and how wide.
    pub at: Pos2,
    pub wide: f32,
}
/// A letter in the picture.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Drawn {
    /// Where its first pixel lies from where the letter is written, down being down.
    pub left: i32,
    pub top: i32,
    /// Where it is in the picture.
    pub from: [u16; 2],
    pub size: [u16; 2],
    pub is_coloured: bool,
}
impl Drawn {
    pub fn is_nothing(&self) -> bool {
        self.size[0] == 0
    }
}
/// A letter of a typeface as large as this, and so many quarters of a pixel to the right.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Which {
    pub face: u32,
    pub glyph: u16,
    pub quarter: u8,
    pub is_fitted: bool,
    /// (The bits of it, in pixels.)
    pub size: u32,
}
/// How much of each pixel a letter covers.
pub(super) fn ink(face: &Face, which: Which) -> Option<ink::Ink> {
    let scale = f32::from_bits(which.size) / face.units();
    let mut outline = face.outline(which.glyph)?;
    if which.is_fitted {
        outline = fit::fit(&outline, face.units(), scale);
    } else {
        let right = f32::from(which.quarter) * 0.25;
        outline.change(|x, y| (x * scale + right, y * scale));
    }
    ink::fill(&outline)
}

/// Which pixel a letter is written at, and how many quarters of one further. (Letters stand as far from each other
/// as they should, and there are but four of each.)
fn quarters(at: f32) -> (i32, u8) {
    let whole = (at + 0.125).floor();
    (whole as i32, (((at + 0.125 - whole) * 4.) as u8).min(3))
}

/// How wide the picture is, and how high at first.
const WIDE: usize = 2048;
const HIGH: usize = 256;

/// A picture that is filled from the top, line by line.
struct Page<I: Grows> {
    /// (Shared with whoever tells the graphics, until they have been told: then it is changed where it is.)
    image: Arc<I>,
    size: [usize; 2],
    most_high: usize,
    /// Where the next one goes, and how high this line is.
    next: [usize; 2],
    line: usize,
    is_over: bool,
    changed: Changed,
}
/// What changed since the graphics were told: all of it, or from here to there.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Changed {
    Nothing,
    All,
    Part([usize; 2], [usize; 2]),
}
impl<I: Grows> Page<I>
where
    ImageData: From<Arc<I>>,
{
    /// `side`: the largest picture that the graphics take.
    fn new(side: usize) -> Self {
        let side = side.clamp(1024, 16 * 1024);
        let size = [side.min(WIDE), HIGH];
        Self {
            image: I::of(size, vec![I::Point::default(); size[0] * size[1]]).into(),
            size,
            most_high: side,
            next: [0; 2],
            line: 0,
            is_over: false,
            changed: Changed::All,
        }
    }
    /// How much of the largest picture is taken.
    fn full(&self) -> f32 {
        if self.is_over {
            return 1.;
        }
        (self.next[1] + self.line) as f32 / self.most_high as f32
    }
    /// What the graphics have to be told.
    fn take_change(&mut self) -> Option<ImageDelta> {
        let options = TextureOptions::LINEAR;
        match std::mem::replace(&mut self.changed, Changed::Nothing) {
            Changed::Nothing => None,
            // (Nobody says what is in the rest of it there: each letter comes with what is free around it.)
            Changed::All => {
                let high = (self.next[1] + self.line + FREE).min(self.size[1]);
                Some(ImageDelta {
                    lines: 0..high,
                    ..ImageDelta::full(Arc::clone(&self.image), options)
                })
            }
            Changed::Part(from @ [x, y], [right, bottom]) => {
                let size = [right - x, bottom - y];
                let mut points = Vec::with_capacity(size[0] * size[1]);
                for line in self
                    .image
                    .points()
                    .chunks_exact(self.size[0])
                    .take(bottom)
                    .skip(y)
                {
                    points.extend_from_slice(&line[x..right]);
                }
                let part = Arc::new(I::of(size, points));
                Some(ImageDelta::partial(from, part, options))
            }
        }
    }
    /// Puts something into the picture, and says where.
    fn add(
        &mut self,
        [wide, high]: [usize; 2],
        point: impl Fn(usize, usize) -> I::Point,
    ) -> [usize; 2] {
        if self.next[0] + wide > self.size[0] {
            self.next = [0, self.next[1] + self.line + FREE];
            self.line = 0;
        }
        self.line = self.line.max(high);
        let (size, points) = Arc::make_mut(&mut self.image).parts();
        let needed = self.next[1] + self.line;
        if needed > self.most_high {
            // It is full: over older ones then, until it begins anew with the next frame.
            veylo_base::log::warn!("the picture of the letters is full");
            self.next = [0, self.size[1] / 3];
            self.line = high;
            self.is_over = true;
        } else if needed >= self.size[1] && self.size[1] < self.most_high {
            while self.size[1] <= needed {
                self.size[1] *= 2;
            }
            self.size[1] = self.size[1].min(self.most_high);
            points.resize(self.size[0] * self.size[1], I::Point::default());
            *size = self.size;
            self.changed = Changed::All;
        }
        let at = self.next;
        self.next[0] += wide + FREE;
        let end = [wide, high].map(|side| side + FREE);
        let end = [0, 1].map(|way| (at[way] + end[way]).min(self.size[way]));
        self.changed = match self.changed {
            Changed::All => Changed::All,
            Changed::Nothing => Changed::Part(at, end),
            Changed::Part(from, to) => Changed::Part(
                [from[0].min(at[0]), from[1].min(at[1])],
                [to[0].max(end[0]), to[1].max(end[1])],
            ),
        };
        for y in 0..high {
            let line = &mut points[(at[1] + y) * self.size[0] + at[0]..][..wide];
            (line.iter_mut().enumerate()).for_each(|(x, its)| *its = point(x, y));
        }
        at
    }
}

pub(crate) struct Letters {
    /// The letters, of which only is said how much of a point they cover: they are of any colour.
    page: Page<CoverImage>,
    /// And those that have colours of their own, once there is one.
    coloured: Option<Page<ColorImage>>,
    side: usize,
    drawn: Map<Which, Drawn>,
    /// Those without colours of their own, as they came.
    order: Vec<Which>,
    discs: Vec<Disc>,
}
/// How much of a letter is seen where so much of a pixel is covered: light text on a dark ground looks thinner than
/// it is.
fn strength(cover: f32) -> u8 {
    ((2. * cover - cover * cover) * 255. + 0.5) as u8
}
/// The same by the byte that says it: 255 is all of a pixel.
const STRENGTH: [u8; 256] = {
    let mut all = [0; 256];
    let mut i = 0;
    while i < 256 {
        // (2c - c², to the nearest.)
        all[i] = ((2 * 255 * i - i * i + 127) / 255) as u8;
        i += 1;
    }
    all
};
impl Letters {
    /// `side`: the largest picture that the graphics take.
    pub fn new(side: usize) -> Self {
        let mut its = Self {
            page: Page::new(side),
            coloured: None,
            side,
            drawn: Map::default(),
            order: Vec::new(),
            discs: Vec::new(),
        };
        // The first point is white: for all that has a colour and no picture.
        its.page.add([1, 1], |_, _| 255);
        for i in 0.. {
            let radius = 2_f32.powf(i as f32 * 0.5 - 1.);
            if radius > LARGEST {
                break;
            }
            let half = (radius + 0.5).ceil();
            let wide = 2 * half as usize + 1;
            let at = its.page.add([wide, wide], |x, y| {
                let far = vec2(x as f32 - half, y as f32 - half).length();
                strength((radius + 0.5 - far).clamp(0., 1.))
            });
            its.discs.push(Disc {
                radius,
                at: pos2(at[0] as f32, at[1] as f32),
                wide: wide as f32,
            });
        }
        its
    }
    pub fn image(&self) -> CoverImage {
        (*self.page.image).clone()
    }
    /// How large the picture of the letters is, and that of those which have colours of their own.
    pub fn sizes(&self) -> [[usize; 2]; 2] {
        let coloured = self.coloured.as_ref().map_or([1; 2], |page| page.size);
        [self.page.size, coloured]
    }
    pub(super) fn order(&self) -> &[Which] {
        &self.order
    }
    pub fn discs(&self) -> &[Disc] {
        &self.discs
    }
    /// How much of the largest picture is taken.
    pub fn full(&self) -> f32 {
        let coloured = self.coloured.as_ref().map_or(0., Page::full);
        self.page.full().max(coloured)
    }
    /// What the graphics have to be told.
    pub fn take_changes(&mut self) -> [(TextureId, Option<ImageDelta>); 2] {
        let coloured = self.coloured.as_mut().and_then(Page::take_change);
        [
            (TextureId::default(), self.page.take_change()),
            (TextureId::COLOURED, coloured),
        ]
    }
    /// A glyph of a typeface at a size in pixels, written at `at` pixels from the left: at which pixel it is, and
    /// where in the picture.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn glyph(
        &mut self,
        (key, face): (u32, &Face),
        glyph: u16,
        letter: char,
        size: f32,
        at: f32,
        read: Option<ReadPng>,
        ahead: &Ahead,
    ) -> (i32, Drawn) {
        let is_fitted = fit::is_fitted(letter);
        let is_even = is_fitted || read.is_some() && face.is_coloured(glyph);
        let (pixel, quarter) = match is_even {
            true => (at.round() as i32, 0),
            false => quarters(at),
        };
        let which = Which {
            face: key,
            glyph,
            quarter,
            is_fitted,
            size: size.to_bits(),
        };
        if let Some(drawn) = self.drawn.get(&which) {
            return (pixel, *drawn);
        }
        let drawn = self.draw(face, which, size, read, ahead);
        let drawn = drawn.unwrap_or_default();
        self.drawn.insert(which, drawn);
        if !drawn.is_coloured && !drawn.is_nothing() {
            self.order.push(which);
        }
        (pixel, drawn)
    }
    fn draw(
        &mut self,
        face: &Face,
        which: Which,
        size: f32,
        read: Option<ReadPng>,
        ahead: &Ahead,
    ) -> Option<Drawn> {
        if let Some(its) = read.and_then(|read| face.paint(which.glyph, size, read)) {
            let side = self.side;
            let page = self.coloured.get_or_insert_with(|| Page::new(side));
            if its.wide == 0 || its.wide > page.size[0] {
                return None;
            }
            let from = page.add([its.wide, its.high], |x, y| {
                let [r, g, b, a] = its.pixels[y * its.wide + x];
                Color32::from_rgba_premultiplied(r, g, b, a)
            });
            return Some(Drawn {
                left: its.left,
                top: its.top,
                from: from.map(|v| v as u16),
                size: [its.wide as u16, its.high as u16],
                is_coloured: true,
            });
        }
        let its = match ahead.take(which) {
            Some(its) => its,
            None => ink(face, which)?,
        };
        if its.wide > self.page.size[0] {
            return None;
        }
        let from = self.page.add([its.wide, its.high], |x, y| {
            STRENGTH[usize::from(its.cover[y * its.wide + x])]
        });
        Some(Drawn {
            left: its.left,
            top: its.top,
            from: from.map(|v| v as u16),
            size: [its.wide as u16, its.high as u16],
            is_coloured: false,
        })
    }
}
impl Drawn {
    /// Where it lies from where it is written, and its size: in points.
    pub fn place(&self, pixels_per_point: f32) -> (Vec2, Vec2) {
        let points = |x: f32, y: f32| vec2(x, y) / pixels_per_point;
        (
            points(self.left as f32, self.top as f32),
            points(self.size[0].into(), self.size[1].into()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_is_strong_however_it_is_said() {
        for (i, its) in STRENGTH.iter().enumerate() {
            let exact = strength(i as f32 / 255.);
            assert!(its.abs_diff(exact) <= 1, "{i}: {its} {exact}");
        }
        assert_eq!((STRENGTH[0], STRENGTH[255]), (0, 255));
    }
    #[test]
    fn letters_stand_at_quarters_of_a_pixel() {
        for (at, whole, quarter) in [
            (3., 3, 0),
            (3.2, 3, 1),
            (3.5, 3, 2),
            (3.8, 3, 3),
            (3.9, 4, 0),
            (-0.2, -1, 3),
        ] {
            assert_eq!(quarters(at), (whole, quarter), "{at}");
        }
    }
    #[test]
    fn the_picture_grows_and_says_what_changed() {
        let mut its = Page::<CoverImage>::new(1024);
        its.add([1, 1], |_, _| 255);
        let first = its.take_change().unwrap();
        assert_eq!(
            (first.pos, first.whole, first.size()),
            (None, [1024, 256], [1024, 2])
        );
        assert_eq!(first.bytes()[..2], [255, 0]);
        assert!(its.take_change().is_none());
        let at = its.add([5, 6], |x, y| (10 * y + x) as u8);
        let change = its.take_change().unwrap();
        assert_eq!((change.pos, change.size()), (Some(at), [6, 7]));
        assert_eq!(change.bytes()[4..8], [4, 0, 10, 11]);
        for _ in 0..15 {
            its.add([1000, 20], |_, _| 7);
        }
        let all = its.take_change().unwrap();
        assert!(all.pos.is_none(), "all that is used, once it is larger");
        assert_eq!((all.whole, all.size()[1] < 400), ([1024, 512], true));
        assert!(its.full() > 0.3);
        for _ in 0..50 {
            its.add([1000, 20], |_, _| 7);
        }
        assert_eq!((its.full(), its.size[1]), (1., 1024));
    }
}
