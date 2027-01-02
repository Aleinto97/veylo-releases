//! Pictures: their points here, and what the graphics are told of them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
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
    /// Nothing is seen through it anywhere.
    pub fn is_opaque(&self) -> bool {
        // (Many at once: one that is not is found soon enough.)
        let all = |some: &[Color32]| some.iter().fold(255, |all, its| all & its.a()) == 255;
        self.points.chunks(1024).all(all)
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

/// A picture that only says how much of each point there is: white, and so much of it.
#[derive(Clone, Default, PartialEq)]
pub struct CoverImage {
    size: [usize; 2],
    points: Vec<u8>,
}
impl std::fmt::Debug for CoverImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoverImage({} x {})", self.size[0], self.size[1])
    }
}
impl CoverImage {
    pub fn new(size: [usize; 2], points: Vec<u8>) -> Self {
        assert_eq!(
            size[0] * size[1],
            points.len(),
            "a picture of {size:?} has as many points"
        );
        Self { size, points }
    }
    pub fn width(&self) -> usize {
        self.size[0]
    }
    pub fn points(&self) -> &[u8] {
        &self.points
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ImageData {
    Color(Arc<ColorImage>),
    Cover(Arc<CoverImage>),
}
impl From<CoverImage> for ImageData {
    fn from(its: CoverImage) -> Self {
        Self::Cover(Arc::new(its))
    }
}
impl From<Arc<CoverImage>> for ImageData {
    fn from(its: Arc<CoverImage>) -> Self {
        Self::Cover(its)
    }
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
    pub fn is_opaque(&self) -> bool {
        match self {
            Self::Color(image) => image.is_opaque(),
            Self::Cover(image) => image.points.iter().all(|its| *its == 255),
        }
    }
    pub fn resolution(&self) -> [usize; 2] {
        match self {
            Self::Color(image) => image.size,
            Self::Cover(image) => image.size,
        }
    }
    /// How many bytes a point has: four (red, green, blue, how much of it there is), or that last one alone.
    pub fn each(&self) -> usize {
        match self {
            Self::Color(_) => size_of::<Color32>(),
            Self::Cover(_) => 1,
        }
    }
    /// The bytes of some of its lines.
    pub fn lines(&self, lines: Range<usize>) -> &[u8] {
        let wide = self.resolution()[0];
        let of = lines.start * wide..lines.end * wide;
        match self {
            Self::Color(image) => crate::color::bytes(&image.points[of]),
            Self::Cover(image) => &image.points[of],
        }
    }
}

/// A picture that somebody goes on with: its size and its points, as they can be changed.
pub(crate) trait Grows: Clone {
    type Point: Copy + Default;
    fn of(size: [usize; 2], points: Vec<Self::Point>) -> Self;
    fn points(&self) -> &[Self::Point];
    fn parts(&mut self) -> (&mut [usize; 2], &mut Vec<Self::Point>);
}
macro_rules! grows {
    ($($of:ident $point:ty)*) => { $(
        impl Grows for $of {
            type Point = $point;
            fn of(size: [usize; 2], points: Vec<$point>) -> Self {
                Self::new(size, points)
            }
            fn points(&self) -> &[$point] {
                &self.points
            }
            fn parts(&mut self) -> (&mut [usize; 2], &mut Vec<$point>) {
                (&mut self.size, &mut self.points)
            }
        }
    )* };
}
grows!(ColorImage Color32  CoverImage u8);

/// Which picture. The first is that of the letters, where the first point is white; the second that of letters which
/// have colours of their own ([`TextureId::COLOURED`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum TextureId {
    /// One of ours.
    Managed(u64),
    /// One that whoever draws has by themselves.
    User(u64),
}
impl TextureId {
    pub const COLOURED: Self = Self::Managed(1);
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
    /// These of its lines are meant.
    pub lines: Range<usize>,
    pub options: TextureOptions,
    /// Where they go. None: the picture is new, and they are its first ones.
    pub pos: Option<[usize; 2]>,
    /// How large a new one is: the rest of it comes later.
    pub whole: [usize; 2],
}
impl ImageDelta {
    pub fn full(image: impl Into<ImageData>, options: TextureOptions) -> Self {
        let image = image.into();
        let whole @ [_, high] = image.resolution();
        Self {
            image,
            lines: 0..high,
            options,
            pos: None,
            whole,
        }
    }
    pub fn partial(pos: [usize; 2], image: impl Into<ImageData>, options: TextureOptions) -> Self {
        Self {
            pos: Some(pos),
            ..Self::full(image, options)
        }
    }
    /// How large the part is that is meant.
    pub fn size(&self) -> [usize; 2] {
        [self.image.resolution()[0], self.lines.len()]
    }
    pub fn bytes(&self) -> &[u8] {
        self.image.lines(self.lines.clone())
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
    /// How much goes to the graphics.
    pub fn bytes(&self) -> usize {
        let each = self.set.values().flatten();
        each.map(|change| change.bytes().len()).sum()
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
    /// Those that go to the graphics bit by bit, the first one first.
    waiting: VecDeque<Waiting>,
}
struct Waiting {
    id: TextureId,
    image: ImageData,
    options: TextureOptions,
    /// So many of its lines went already.
    gone: usize,
}
struct Known {
    name: String,
    size: [usize; 2],
    is_opaque: bool,
    holders: usize,
}
impl Default for TextureManager {
    fn default() -> Self {
        let letters = |name: &str| Known {
            name: name.into(),
            size: [0; 2],
            is_opaque: false,
            holders: 1,
        };
        let all = [
            (TextureId::default(), letters("letters")),
            (TextureId::COLOURED, letters("coloured letters")),
        ];
        Self {
            next: 2,
            all: all.into(),
            changes: TexturesDelta::default(),
            waiting: VecDeque::new(),
        }
    }
}
impl TextureManager {
    pub fn alloc(&mut self, name: String, image: ImageData, options: TextureOptions) -> TextureId {
        let is_opaque = image.is_opaque();
        self.add(name, image, options, is_opaque)
    }
    /// `is_opaque`: whether the picture is so. (Found out before anybody else waits for this.)
    pub(crate) fn add(
        &mut self,
        name: String,
        image: ImageData,
        options: TextureOptions,
        is_opaque: bool,
    ) -> TextureId {
        let id = self.known(name, image.resolution(), is_opaque);
        self.changes.push(id, ImageDelta::full(image, options));
        id
    }
    /// The same bit by bit ([`Self::go_on`]): nothing stands still while a large one comes.
    pub(crate) fn add_gently(
        &mut self,
        name: String,
        image: ImageData,
        options: TextureOptions,
        is_opaque: bool,
    ) -> TextureId {
        let id = self.known(name, image.resolution(), is_opaque);
        self.waiting.push_back(Waiting {
            id,
            image,
            options,
            gone: 0,
        });
        id
    }
    fn known(&mut self, name: String, size: [usize; 2], is_opaque: bool) -> TextureId {
        let id = TextureId::Managed(self.next);
        self.next += 1;
        let known = Known {
            name,
            size,
            is_opaque,
            holders: 1,
        };
        self.all.insert(id, known);
        id
    }
    /// So many more bytes of those that wait go to the graphics with the next frame. Whether any still wait.
    pub(crate) fn go_on(&mut self, most: usize) -> bool {
        let mut left = most;
        while let Some(first) = self.waiting.front_mut().filter(|_| left > 0) {
            let whole @ [wide, high] = first.image.resolution();
            let line = wide * first.image.each();
            let lines = (left / line.max(1)).clamp(1, high - first.gone);
            let change = ImageDelta {
                lines: first.gone..first.gone + lines,
                pos: (first.gone > 0).then_some([0, first.gone]),
                whole,
                ..ImageDelta::full(first.image.clone(), first.options)
            };
            first.gone += lines;
            left = left.saturating_sub(lines * line);
            self.changes.push(first.id, change);
            if first.gone >= high {
                self.waiting.pop_front();
            }
        }
        !self.waiting.is_empty()
    }
    pub fn set(&mut self, id: TextureId, change: ImageDelta) {
        let Some(known) = self.all.get_mut(&id) else {
            return;
        };
        let size = change.size();
        // (Nobody asks this of the pictures of letters, which change most.)
        let is_letters = [TextureId::default(), TextureId::COLOURED].contains(&id);
        let is_opaque = !is_letters && change.image.is_opaque();
        known.is_opaque = is_opaque && (known.is_opaque || change.pos.is_none());
        match change.pos {
            None => known.size = change.whole,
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
            self.waiting.retain(|its| its.id != id);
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
    /// The graphics have all of it. (One that comes bit by bit is not to be shown before.)
    pub fn is_here(&self) -> bool {
        self.all().waiting.iter().all(|its| its.id != self.id)
    }
    /// Nothing is seen through it anywhere.
    pub fn is_opaque(&self) -> bool {
        self.all()
            .all
            .get(&self.id)
            .is_some_and(|known| known.is_opaque)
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
        image[(1, 1)] = Color32::RED;
        let image = ImageData::from(image);
        assert_eq!((image.each(), image.is_opaque()), (4, true));
        assert_eq!(image.lines(1..2), [3, 3, 3, 255, 255, 0, 0, 255]);
        let cover = ImageData::from(CoverImage::new([2, 2], vec![1, 2, 3, 4]));
        assert_eq!((cover.each(), cover.lines(1..2)), (1, &[3, 4][..]));
    }
    #[test]
    fn a_large_picture_comes_bit_by_bit() {
        let all = Arc::new(Mutex::new(TextureManager::default()));
        let add = |lines| {
            let image = ColorImage::filled([10, lines], Color32::RED);
            let options = TextureOptions::LINEAR;
            let id = (all.lock().unwrap()).add_gently("its".into(), image.into(), options, true);
            TextureHandle::new(all.clone(), id)
        };
        let (large, small, last) = (add(100), add(5), add(5));
        let frame = || {
            let mut its = all.lock().unwrap();
            let waits = its.go_on(40 * 60);
            let mut set: Vec<_> = its.take_delta().set.into_iter().collect();
            set.sort_by_key(|(id, _)| *id);
            let parts = set.into_iter().flat_map(|(id, all)| {
                let one = move |its: ImageDelta| (id, its.pos, its.whole, its.size());
                all.into_iter().map(one)
            });
            (waits, parts.collect::<Vec<_>>())
        };
        let (waits, parts) = frame();
        assert_eq!(parts, [(large.id(), None, [10, 100], [10, 60])]);
        assert!(waits && !large.is_here() && !small.is_here());
        drop(last);
        let (waits, parts) = frame();
        let rest = (large.id(), Some([0, 60]), [10, 100], [10, 40]);
        assert_eq!(parts, [rest, (small.id(), None, [10, 5], [10, 5])]);
        assert!(!waits && large.is_here() && small.is_here());
    }
}
