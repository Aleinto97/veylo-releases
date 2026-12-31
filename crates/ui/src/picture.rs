//! Pictures: their points here, and what the graphics are told of them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::color::Color32;
use crate::math::{vec2, Vec2};

/// A picture by its points, line after line from the top.
#[derive(Clone, Default, PartialEq)]
pub struct ColorImage {
    size: [usize; 2],
    points: Vec<Color32>,
}
impl std::fmt::Debug for ColorImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ColorImage({} x {})", self.size[0], self.size[1])
    }
}
impl ColorImage {
    pub fn new(size: [usize; 2], points: Vec<Color32>) -> Self {
        assert_eq!(
            size[0] * size[1],
            points.len(),
            "a picture of {size:?} has as many points"
        );
        Self { size, points }
    }
    pub fn filled(size: [usize; 2], color: Color32) -> Self {
        Self::new(size, vec![color; size[0] * size[1]])
    }
    /// Out of so many bytes for each point.
    fn of<const N: usize>(
        size: [usize; 2],
        bytes: &[u8],
        point: impl Fn([u8; N]) -> Color32,
    ) -> Self {
        assert_eq!(
            size[0] * size[1] * N,
            bytes.len(),
            "a picture of {size:?} has as many bytes"
        );
        let (points, _) = bytes.as_chunks::<N>();
        Self::new(size, points.iter().map(|its| point(*its)).collect())
    }
    pub fn from_rgba_unmultiplied(size: [usize; 2], bytes: &[u8]) -> Self {
        Self::of(size, bytes, |[r, g, b, a]| {
            Color32::from_rgba_unmultiplied(r, g, b, a)
        })
    }
    pub fn from_rgba_premultiplied(size: [usize; 2], bytes: &[u8]) -> Self {
        Self::of(size, bytes, |[r, g, b, a]| {
            Color32::from_rgba_premultiplied(r, g, b, a)
        })
    }
    pub fn from_rgb(size: [usize; 2], bytes: &[u8]) -> Self {
        Self::of(size, bytes, |[r, g, b]| Color32::from_rgb(r, g, b))
    }
    pub fn resolution(&self) -> [usize; 2] {
        self.size
    }
    pub fn width(&self) -> usize {
        self.size[0]
    }
    pub fn height(&self) -> usize {
        self.size[1]
    }
    pub fn pixels(&self) -> &[Color32] {
        &self.points
    }
    pub fn pixels_mut(&mut self) -> &mut [Color32] {
        &mut self.points
    }
    /// A part of it.
    pub fn region_by_pixels(&self, [x, y]: [usize; 2], [wide, high]: [usize; 2]) -> Self {
        assert!(
            x + wide <= self.size[0] && y + high <= self.size[1],
            "a part lies in its picture"
        );
        let lines = (y..y + high).flat_map(|line| &self.points[line * self.size[0] + x..][..wide]);
        Self::new([wide, high], lines.copied().collect())
    }
    /// As many lines at least; what is new is empty.
    pub(crate) fn grow(&mut self, high: usize) {
        self.size[1] = self.size[1].max(high);
        self.points
            .resize(self.size[0] * self.size[1], Color32::TRANSPARENT);
    }
}
impl std::ops::Index<(usize, usize)> for ColorImage {
    type Output = Color32;
    fn index(&self, (x, y): (usize, usize)) -> &Color32 {
        &self.points[y * self.size[0] + x]
    }
}
impl std::ops::IndexMut<(usize, usize)> for ColorImage {
    fn index_mut(&mut self, (x, y): (usize, usize)) -> &mut Color32 {
        &mut self.points[y * self.size[0] + x]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ImageData {
    Color(Arc<ColorImage>),
}
impl From<ColorImage> for ImageData {
    fn from(its: ColorImage) -> Self {
        Self::Color(Arc::new(its))
    }
}
impl From<Arc<ColorImage>> for ImageData {
    fn from(its: Arc<ColorImage>) -> Self {
        Self::Color(its)
    }
}
impl ImageData {
    pub fn resolution(&self) -> [usize; 2] {
        let Self::Color(image) = self;
        image.size
    }
}

/// Which picture. The first is that of the letters, where the first point is white.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum TextureId {
    /// One of ours.
    Managed(u64),
    /// One that whoever draws has by themselves.
    User(u64),
}
impl Default for TextureId {
    fn default() -> Self {
        Self::Managed(0)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TextureFilter {
    Nearest,
    Linear,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub enum TextureWrapMode {
    #[default]
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}
/// How it is seen larger or smaller than it is, and beyond its edges.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct TextureOptions {
    pub magnification: TextureFilter,
    pub minification: TextureFilter,
    pub wrap_mode: TextureWrapMode,
    /// Smaller ones made of it beforehand, and how they are seen.
    pub mipmap_mode: Option<TextureFilter>,
}
impl TextureOptions {
    pub const LINEAR: Self = Self::of(TextureFilter::Linear, TextureWrapMode::ClampToEdge);
    pub const NEAREST: Self = Self::of(TextureFilter::Nearest, TextureWrapMode::ClampToEdge);
    pub const LINEAR_REPEAT: Self = Self::of(TextureFilter::Linear, TextureWrapMode::Repeat);
    const fn of(filter: TextureFilter, wrap_mode: TextureWrapMode) -> Self {
        Self {
            magnification: filter,
            minification: filter,
            wrap_mode,
            mipmap_mode: None,
        }
    }
}
impl Default for TextureOptions {
    fn default() -> Self {
        Self::LINEAR
    }
}

/// A picture that is new, or a part of one that is there.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageDelta {
    pub image: ImageData,
    pub options: TextureOptions,
    /// Where the part goes. None: all of it is new.
    pub pos: Option<[usize; 2]>,
}
impl ImageDelta {
    pub fn full(image: impl Into<ImageData>, options: TextureOptions) -> Self {
        Self {
            image: image.into(),
            options,
            pos: None,
        }
    }
    pub fn partial(pos: [usize; 2], image: impl Into<ImageData>, options: TextureOptions) -> Self {
        Self {
            pos: Some(pos),
            ..Self::full(image, options)
        }
    }
}
/// What changed about the pictures since the graphics heard of them last. First come those that are new; those
/// that nobody needs go after everything is drawn.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct TexturesDelta {
    pub set: HashMap<TextureId, Vec<ImageDelta>>,
    pub free: HashSet<TextureId>,
}
impl TexturesDelta {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.free.is_empty()
    }
    pub fn push(&mut self, id: TextureId, change: ImageDelta) {
        let all = self.set.entry(id).or_default();
        if change.pos.is_none() {
            all.clear();
        }
        all.push(change);
    }
    /// What came after it.
    pub fn append(&mut self, newer: Self) {
        for id in &newer.free {
            self.set.remove(id);
        }
        for (id, changes) in newer.set {
            changes.into_iter().for_each(|change| self.push(id, change));
        }
        self.free.extend(newer.free);
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// All pictures there are, by who still holds them. (That of the letters is always there.)
pub struct TextureManager {
    next: u64,
    all: HashMap<TextureId, Known>,
    changes: TexturesDelta,
}
struct Known {
    name: String,
    size: [usize; 2],
    holders: usize,
}
impl Default for TextureManager {
    fn default() -> Self {
        let letters = Known {
            name: "letters".into(),
            size: [0; 2],
            holders: 1,
        };
        Self {
            next: 1,
            all: [(TextureId::default(), letters)].into(),
            changes: TexturesDelta::default(),
        }
    }
}
impl TextureManager {
    pub fn alloc(&mut self, name: String, image: ImageData, options: TextureOptions) -> TextureId {
        let id = TextureId::Managed(self.next);
        self.next += 1;
        let size = image.resolution();
        self.all.insert(
            id,
            Known {
                name,
                size,
                holders: 1,
            },
        );
        self.changes.push(id, ImageDelta::full(image, options));
        id
    }
    pub fn set(&mut self, id: TextureId, change: ImageDelta) {
        let Some(known) = self.all.get_mut(&id) else {
            return;
        };
        let size = change.image.resolution();
        match change.pos {
            None => known.size = size,
            Some([x, y]) => {
                let fits = x + size[0] <= known.size[0] && y + size[1] <= known.size[1];
                assert!(fits, "a part lies in its picture");
            }
        }
        self.changes.push(id, change);
    }
    fn hold(&mut self, id: TextureId) {
        if let Some(known) = self.all.get_mut(&id) {
            known.holders += 1;
        }
    }
    fn free(&mut self, id: TextureId) {
        let Some(known) = self.all.get_mut(&id) else {
            return;
        };
        known.holders -= 1;
        if known.holders == 0 {
            self.all.remove(&id);
            self.changes.free.insert(id);
        }
    }
    pub fn take_delta(&mut self) -> TexturesDelta {
        std::mem::take(&mut self.changes)
    }
    pub fn num_allocated(&self) -> usize {
        self.all.len()
    }
}

/// Somebody holds a picture; it is there as long as anybody does.
pub struct TextureHandle {
    all: Arc<Mutex<TextureManager>>,
    id: TextureId,
}
impl TextureHandle {
    pub fn new(all: Arc<Mutex<TextureManager>>, id: TextureId) -> Self {
        Self { all, id }
    }
    fn all(&self) -> MutexGuard<'_, TextureManager> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn id(&self) -> TextureId {
        self.id
    }
    pub fn set(&mut self, image: impl Into<ImageData>, options: TextureOptions) {
        self.all().set(self.id, ImageDelta::full(image, options));
    }
    pub fn set_partial(
        &mut self,
        pos: [usize; 2],
        image: impl Into<ImageData>,
        options: TextureOptions,
    ) {
        self.all()
            .set(self.id, ImageDelta::partial(pos, image, options));
    }
    pub fn resolution(&self) -> [usize; 2] {
        self.all()
            .all
            .get(&self.id)
            .map_or([0, 0], |known| known.size)
    }
    pub fn resolution_vec2(&self) -> Vec2 {
        let [wide, high] = self.resolution();
        vec2(wide as f32, high as f32)
    }
    /// How much memory it takes.
    pub fn byte_size(&self) -> usize {
        let [wide, high] = self.resolution();
        wide * high * size_of::<Color32>()
    }
    pub fn aspect_ratio(&self) -> f32 {
        let [wide, high] = self.resolution();
        wide as f32 / high.max(1) as f32
    }
    pub fn name(&self) -> String {
        self.all()
            .all
            .get(&self.id)
            .map_or_else(String::new, |known| known.name.clone())
    }
}
impl Clone for TextureHandle {
    fn clone(&self) -> Self {
        self.all().hold(self.id);
        Self::new(self.all.clone(), self.id)
    }
}
impl Drop for TextureHandle {
    fn drop(&mut self) {
        self.all().free(self.id);
    }
}
impl PartialEq for TextureHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for TextureHandle {}
impl std::fmt::Debug for TextureHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TextureHandle({:?})", self.id)
    }
}
impl From<&TextureHandle> for TextureId {
    fn from(its: &TextureHandle) -> Self {
        its.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_there_as_long_as_somebody_holds_it() {
        let all = Arc::new(Mutex::new(TextureManager::default()));
        let image = ColorImage::from_rgb([2, 1], &[1, 2, 3, 4, 5, 6]);
        let id =
            all.lock()
                .unwrap()
                .alloc("two".into(), image.clone().into(), TextureOptions::LINEAR);
        let mut one = TextureHandle::new(all.clone(), id);
        let other = one.clone();
        assert_eq!(
            (one.resolution(), one.byte_size(), one.aspect_ratio()),
            ([2, 1], 8, 2.)
        );
        one.set_partial(
            [1, 0],
            ColorImage::filled([1, 1], Color32::RED),
            TextureOptions::LINEAR,
        );
        assert_eq!(all.lock().unwrap().take_delta().set[&id].len(), 2);
        one.set_partial(
            [1, 0],
            ColorImage::filled([1, 1], Color32::RED),
            TextureOptions::LINEAR,
        );
        one.set(image, TextureOptions::LINEAR);
        assert_eq!(
            all.lock().unwrap().take_delta().set[&id].len(),
            1,
            "a whole one is instead of its parts"
        );
        drop(one);
        assert!(all.lock().unwrap().take_delta().free.is_empty());
        drop(other);
        assert!(all.lock().unwrap().take_delta().free.contains(&id));
    }
    #[test]
    fn parts_and_lines_are_where_they_were() {
        let mut image = ColorImage::from_rgb([2, 2], &[1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
        assert_eq!(image[(1, 0)], Color32::from_gray(2));
        assert_eq!(
            image.region_by_pixels([1, 0], [1, 2]).pixels(),
            [2, 4].map(Color32::from_gray)
        );
        image.grow(3);
        assert_eq!(
            (image[(1, 1)], image[(1, 2)]),
            (Color32::from_gray(4), Color32::TRANSPARENT)
        );
    }
}
