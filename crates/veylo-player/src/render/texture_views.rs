//! The shader's views of the textures pictures were drawn from lately (Windows).
//!
//! A decoder cycles through a small pool, so a view of each of its textures is worth keeping; but a
//! view keeps the whole texture it looks into, and that is the whole pool of a decoder: 285 to 570 MB
//! for 4K. What a stream that changed no longer draws from has to go at once.

/// Views kept: a decoder's pool (reference pictures plus the ones the display holds) is rarely
/// larger, and a missing one only costs two view creations.
const MOST: usize = 32;

/// Where a view looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    /// The texture (its COM pointer) and the slice of it.
    pub texture: usize,
    pub slice: u32,
    /// Its size and format.
    pub shape: (u32, u32, i32),
    /// One of many slices: a decoder's pool. Otherwise a texture of its own.
    pub pooled: bool,
}

/// The views, the one drawn last at the end.
#[derive(Debug)]
pub(super) struct TextureViews<V>(Vec<(Place, V)>);

impl<V> Default for TextureViews<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> TextureViews<V> {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// The view of `place`, if it is still there.
    pub fn get(&mut self, place: Place) -> Option<&V> {
        let at = self.0.iter().position(|(p, _)| *p == place)?;
        let found = self.0.remove(at);
        self.0.push(found);
        self.0.last().map(|(_, view)| view)
    }

    /// Keeps `view` of `place`, and lets go of what the stream has left behind: textures of
    /// another shape, and with a new pool the old one.
    pub fn keep(&mut self, place: Place, view: V) -> &V {
        self.0.retain(|(p, _)| {
            let old_pool = place.pooled && p.pooled && p.texture != place.texture;
            p.shape == place.shape && !old_pool
        });
        if self.0.len() >= MOST {
            self.0.remove(0);
        }
        self.0.push((place, view));
        &self.0[self.0.len() - 1].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(texture: usize, slice: u32, height: u32, pooled: bool) -> Place {
        Place {
            texture,
            slice,
            shape: (1920, height, 103),
            pooled,
        }
    }

    #[test]
    fn a_pool_that_is_left_behind_goes() {
        let mut views = TextureViews::default();
        for slice in 0..12 {
            views.keep(place(0xA, slice, 1088, true), slice);
        }
        assert_eq!(views.get(place(0xA, 3, 1088, true)), Some(&3));
        assert_eq!(views.0.len(), 12);
        // Copies of its pictures stand beside it.
        views.keep(place(0xC, 0, 1088, false), 50);
        assert_eq!(views.0.len(), 13);
        // Another pool of the same shape: a new decoder.
        views.keep(place(0xB, 0, 1088, true), 100);
        assert_eq!(views.get(place(0xA, 3, 1088, true)), None);
        assert_eq!(views.0.len(), 2);
        // Another size: everything else goes.
        views.keep(place(0xD, 0, 720, true), 200);
        assert_eq!(views.0.len(), 1);
        for slice in 1..60 {
            views.keep(place(0xD, slice, 720, true), slice);
        }
        assert_eq!(views.0.len(), MOST);
    }
}
