//! The picture that holds every letter drawn so far, as large as it was drawn: one beside the other, line by line.

use veylo_type::{fit, ink, Face};

use crate::color::Color32;
use crate::math::{pos2, vec2, Pos2, Vec2};
use crate::picture::{ColorImage, ImageDelta, TextureOptions};
use crate::quick::Map;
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
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Which {
    face: u32,
    glyph: u16,
    quarter: u8,
    is_fitted: bool,
    size: u32,
}

/// Which pixel a letter is written at, and how many quarters of one further. (Letters stand as far from each other
/// as they should, and there are but four of each.)
fn quarters(at: f32) -> (i32, u8) {
    let whole = (at + 0.125).floor();
    (whole as i32, (((at + 0.125 - whole) * 4.) as u8).min(3))
}

pub(crate) struct Letters {
    image: ColorImage,
    most_high: usize,
    /// Where the next one goes, and how high this line is.
    next: [usize; 2],
    line: usize,
    is_over: bool,
    /// What changed since the graphics were told: all of it, or from here to there.
    changed: Changed,
    drawn: Map<Which, Drawn>,
    discs: Vec<Disc>,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Changed {
    Nothing,
    All,
    Part([usize; 2], [usize; 2]),
}
/// How much of a letter is seen where so much of a pixel is covered: light text on a dark ground looks thinner than
/// it is.
fn strength(cover: f32) -> u8 {
    ((2. * cover - cover * cover) * 255. + 0.5) as u8
}
impl Letters {
    /// `side`: the largest picture that the graphics take.
    pub fn new(side: usize) -> Self {
        let side = side.clamp(1024, 16 * 1024);
        let mut its = Self {
            image: ColorImage::filled([side, 32], Color32::TRANSPARENT),
            most_high: side,
            next: [0; 2],
            line: 0,
            is_over: false,
            changed: Changed::All,
            drawn: Map::default(),
            discs: Vec::new(),
        };
        // The first point is white: for all that has a colour and no picture.
        its.add([1, 1], |_, _| Color32::WHITE);
        for i in 0.. {
            let radius = 2_f32.powf(i as f32 * 0.5 - 1.);
            if radius > LARGEST {
                break;
            }
            let half = (radius + 0.5).ceil();
            let wide = 2 * half as usize + 1;
            let at = its.add([wide, wide], |x, y| {
                let far = vec2(x as f32 - half, y as f32 - half).length();
                Color32::from_white_alpha(strength((radius + 0.5 - far).clamp(0., 1.)))
            });
            its.discs.push(Disc {
                radius,
                at: pos2(at[0] as f32, at[1] as f32),
                wide: wide as f32,
            });
        }
        its
    }
    pub fn image(&self) -> &ColorImage {
        &self.image
    }
    pub fn discs(&self) -> &[Disc] {
        &self.discs
    }
    /// How much of the largest picture is taken.
    pub fn full(&self) -> f32 {
        if self.is_over {
            return 1.;
        }
        (self.next[1] + self.line) as f32 / self.most_high as f32
    }
    /// What the graphics have to be told.
    pub fn take_change(&mut self) -> Option<ImageDelta> {
        let options = TextureOptions::LINEAR;
        match std::mem::replace(&mut self.changed, Changed::Nothing) {
            Changed::Nothing => None,
            Changed::All => Some(ImageDelta::full(self.image.clone(), options)),
            Changed::Part(from, to) => {
                let size = [to[0] - from[0], to[1] - from[1]];
                let part = self.image.region_by_pixels(from, size);
                Some(ImageDelta::partial(from, part, options))
            }
        }
    }
    /// Puts something into the picture, and says where.
    fn add(
        &mut self,
        [wide, high]: [usize; 2],
        point: impl Fn(usize, usize) -> Color32,
    ) -> [usize; 2] {
        if self.next[0] + wide > self.image.width() {
            self.next = [0, self.next[1] + self.line + FREE];
            self.line = 0;
        }
        self.line = self.line.max(high);
        let needed = self.next[1] + self.line;
        if needed > self.most_high {
            // It is full: over older ones then, until it begins anew with the next frame.
            veylo_base::log::warn!("the picture of the letters is full");
            self.next = [0, self.image.height() / 3];
            self.line = high;
            self.is_over = true;
        } else if needed >= self.image.height() && self.image.height() < self.most_high {
            let mut more = self.image.height();
            while more <= needed {
                more *= 2;
            }
            self.image.grow(more.min(self.most_high));
            self.changed = Changed::All;
        }
        let at = self.next;
        self.next[0] += wide + FREE;
        let end = [at[0] + wide, at[1] + high];
        self.changed = match self.changed {
            Changed::All => Changed::All,
            Changed::Nothing => Changed::Part(at, end),
            Changed::Part(from, to) => Changed::Part(
                [from[0].min(at[0]), from[1].min(at[1])],
                [to[0].max(end[0]), to[1].max(end[1])],
            ),
        };
        for y in 0..high {
            for x in 0..wide {
                self.image[(at[0] + x, at[1] + y)] = point(x, y);
            }
        }
        at
    }
    /// A glyph of a typeface at a size in pixels, written at `at` pixels from the left: at which pixel it is, and
    /// where in the picture.
    pub fn glyph(
        &mut self,
        (key, face): (u32, &Face),
        glyph: u16,
        letter: char,
        size: f32,
        at: f32,
        read: Option<ReadPng>,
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
        let drawn = self.draw(face, which, size, read).unwrap_or_default();
        self.drawn.insert(which, drawn);
        (pixel, drawn)
    }
    fn draw(
        &mut self,
        face: &Face,
        which: Which,
        size: f32,
        read: Option<ReadPng>,
    ) -> Option<Drawn> {
        if let Some(its) = read.and_then(|read| face.paint(which.glyph, size, read)) {
            if its.wide == 0 || its.wide > self.image.width() {
                return None;
            }
            let from = self.add([its.wide, its.high], |x, y| {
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
        let scale = size / face.units();
        let mut outline = face.outline(which.glyph)?;
        if which.is_fitted {
            outline = fit::fit(&outline, face.units(), scale);
        } else {
            let right = f32::from(which.quarter) * 0.25;
            outline.change(|x, y| (x * scale + right, y * scale));
        }
        let its = ink::fill(&outline)?;
        let from = self.add([its.wide, its.high], |x, y| {
            Color32::from_white_alpha(strength(f32::from(its.cover[y * its.wide + x]) / 255.))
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
        let mut its = Letters::new(1024);
        assert!(matches!(its.take_change(), Some(change) if change.pos.is_none()));
        assert_eq!(its.image()[(0, 0)], Color32::WHITE);
        assert!(its.take_change().is_none());
        let at = its.add([5, 6], |x, _| Color32::from_gray(x as u8));
        let change = its.take_change().unwrap();
        assert_eq!((change.pos, change.image.resolution()), (Some(at), [5, 6]));
        for _ in 0..5 {
            its.add([1000, 20], |_, _| Color32::RED);
        }
        assert!(its.image().height() >= 100 && its.full() > 0.09);
        assert!(
            its.take_change().unwrap().pos.is_none(),
            "all of it, once it is larger"
        );
        for _ in 0..60 {
            its.add([1000, 20], |_, _| Color32::RED);
        }
        assert_eq!((its.full(), its.image().height()), (1., 1024));
    }
}
