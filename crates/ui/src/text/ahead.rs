//! Letters drawn before anybody asks for them: those of the last time, by a thread of its own. A page that opens for
//! the first time has most of its letters there then, and only puts them where they go.
//!
//! They are written down as a line for each typeface and size: its name, the size, whether its letters are fitted to
//! the pixels, and the glyphs, each with the quarters of a pixel it is moved by.

use std::collections::hash_map::Entry;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use veylo_type::ink::Ink;
use veylo_type::Face;

use crate::quick::{Map, Set};
use crate::text::letters::{ink, Which};

/// So many are kept in mind at most: several screens of every size.
const MOST: usize = 6000;
/// No letter is as large or as small, whatever a file says: in pixels.
const SIZES: std::ops::RangeInclusive<f32> = 4.0..=400.0;
/// How many are drawn before they are handed over.
const AT_ONCE: usize = 64;

#[derive(Default)]
pub(super) struct Ahead {
    /// Those that are drawn, and that nobody asked for yet.
    drawn: Arc<Mutex<Map<Which, Ink>>>,
    /// All that were asked to be drawn.
    asked: Vec<Which>,
}
impl Ahead {
    pub fn take(&self, which: Which) -> Option<Ink> {
        if self.asked.is_empty() {
            return None;
        }
        let mut drawn = self.drawn.lock().unwrap_or_else(PoisonError::into_inner);
        drawn.remove(&which)
    }
    /// What draws those that are written down here. `face`: one that the app has by its name, and its number.
    pub fn begin(
        &mut self,
        said: &str,
        mut face: impl FnMut(&str) -> Option<(u32, Arc<Face>)>,
    ) -> Box<dyn FnOnce() + Send> {
        let mut all: Vec<(Arc<Face>, Which)> = Vec::new();
        for line in said.lines() {
            let mut words = line.split('\t');
            let its = (words.next(), words.next(), words.next(), words.next());
            let (Some(name), Some(size), Some(fitted), Some(glyphs)) = its else {
                continue;
            };
            let size = u32::from_str_radix(size, 16).ok();
            let size = size.filter(|size| SIZES.contains(&f32::from_bits(*size)));
            let (Some(size), Some((key, face))) = (size, face(name)) else {
                continue;
            };
            for glyph in glyphs.split(' ').take(MOST - all.len()) {
                let Ok(its) = u32::from_str_radix(glyph, 16) else {
                    continue;
                };
                let which = Which {
                    face: key,
                    glyph: (its >> 2) as u16,
                    quarter: (its & 3) as u8,
                    is_fitted: fitted == "1",
                    size,
                };
                all.push((Arc::clone(&face), which));
            }
        }
        self.asked = all.iter().map(|(_, which)| *which).collect();
        let to = Arc::clone(&self.drawn);
        Box::new(move || {
            for some in all.chunks(AT_ONCE) {
                let some: Vec<_> = some
                    .iter()
                    .filter_map(|(face, which)| Some((*which, ink(face, *which)?)))
                    .collect();
                let mut to = to.lock().unwrap_or_else(PoisonError::into_inner);
                to.extend(some);
            }
        })
    }
    /// Writes down which letters there were: those that were `used`, in their order, and then those that were drawn
    /// ahead for nobody this time.
    pub fn written(&self, used: &[Which], name: impl Fn(u32) -> Option<String>) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut places: Map<(u32, u32, bool), Option<usize>> = Map::default();
        let mut seen: Set<Which> = Set::default();
        let all = used.iter().chain(&self.asked);
        for which in all.filter(|which| seen.insert(**which)).take(MOST) {
            let place = match places.entry((which.face, which.size, which.is_fitted)) {
                Entry::Occupied(known) => *known.get(),
                Entry::Vacant(new) => *new.insert(name(which.face).map(|name| {
                    let (size, is_fitted) = (which.size, u8::from(which.is_fitted));
                    lines.push(format!("{name}\t{size:x}\t{is_fitted}\t"));
                    lines.len() - 1
                })),
            };
            if let Some(line) = place.and_then(|i| lines.get_mut(i)) {
                let its = u32::from(which.glyph) << 2 | u32::from(which.quarter);
                let free = if line.ends_with('\t') { "" } else { " " };
                let _ = write!(line, "{free}{its:x}");
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use crate::text::{FontDefinitions, FontId, Fonts};
    use crate::{Color32, TextureId};

    /// The pictures of two texts, and how many letters were drawn for them by who asked.
    fn write(fonts: &mut Fonts) -> Vec<u8> {
        fonts.begin(2048, 1.5);
        for (text, size) in [("Where were we?", 17.), ("Là, è già finito", 30.)] {
            let font = FontId::proportional(size);
            fonts.layout_no_wrap(text.into(), font, Color32::WHITE);
        }
        fonts.image().points().to_vec()
    }

    #[test]
    fn the_letters_of_last_time_are_there_and_look_the_same() {
        let mut first = Fonts::new(2048, FontDefinitions::default());
        let as_ever = write(&mut first);
        let said = first.letters_drawn();
        assert!(
            said.lines().count() >= 2 && said.contains("Ubuntu-Light\t"),
            "{said}"
        );

        let mut next = Fonts::new(2048, FontDefinitions::default());
        next.letters_ahead(&said)();
        assert_eq!(write(&mut next), as_ever);
        assert!(next.take_changes()[0].0 == TextureId::default());
        // Whoever uses none of them keeps them in mind all the same.
        let mut idle = Fonts::new(2048, FontDefinitions::default());
        let _ = idle.letters_ahead(&said);
        assert_eq!(idle.letters_drawn(), said);
    }
    #[test]
    fn whatever_is_written_there_does_no_harm() {
        let mut fonts = Fonts::new(2048, FontDefinitions::default());
        for said in [
            "",
            "\t\t\t",
            "Ubuntu-Light\t7fc00000\t0\t4",
            "Ubuntu-Light\tff800000\t0\t4",
            "Ubuntu-Light\t41800000\t0\tffffffff zz  4",
            "Nobody\t41800000\t0\t4",
            "Ubuntu-Light\t41800000",
        ] {
            fonts.letters_ahead(said)();
        }
        let many = "4 ".repeat(100_000);
        fonts.letters_ahead(&format!("Ubuntu-Light\t41800000\t1\t{many}"))();
        let all = fonts.letters_drawn();
        assert_eq!(all, "Ubuntu-Light\t41800000\t1\t4");
    }
}
