//! Places, sizes and rectangles, in points: as large on every screen, whatever its pixels are. Down is down.

use std::ops::{
    Add, AddAssign, BitOr, BitOrAssign, Div, DivAssign, Mul, MulAssign, Neg, RangeInclusive, Sub,
    SubAssign,
};

/// A way: so far to the right, and so far down. Also a size.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}
/// A place.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Pos2 {
    pub x: f32,
    pub y: f32,
}
pub const fn vec2(x: f32, y: f32) -> Vec2 {
    Vec2 { x, y }
}
pub const fn pos2(x: f32, y: f32) -> Pos2 {
    Pos2 { x, y }
}

/// What ways and places have in common.
macro_rules! pair {
    ($name:ident) => {
        impl $name {
            pub const ZERO: Self = Self::new(0., 0.);
            pub const INFINITY: Self = Self::new(f32::INFINITY, f32::INFINITY);
            pub const NAN: Self = Self::new(f32::NAN, f32::NAN);
            pub const fn new(x: f32, y: f32) -> Self {
                Self { x, y }
            }
            fn each(self, of: impl Fn(f32) -> f32) -> Self {
                Self::new(of(self.x), of(self.y))
            }
            fn with(self, other: Self, of: impl Fn(f32, f32) -> f32) -> Self {
                Self::new(of(self.x, other.x), of(self.y, other.y))
            }
            #[must_use]
            pub fn floor(self) -> Self {
                self.each(f32::floor)
            }
            #[must_use]
            pub fn round(self) -> Self {
                self.each(f32::round)
            }
            #[must_use]
            pub fn ceil(self) -> Self {
                self.each(f32::ceil)
            }
            #[must_use]
            pub fn min(self, other: Self) -> Self {
                self.with(other, f32::min)
            }
            #[must_use]
            pub fn max(self, other: Self) -> Self {
                self.with(other, f32::max)
            }
            #[must_use]
            pub fn clamp(self, least: Self, most: Self) -> Self {
                self.max(least).min(most)
            }
            pub fn is_finite(self) -> bool {
                self.x.is_finite() && self.y.is_finite()
            }
            pub fn any_nan(self) -> bool {
                self.x.is_nan() || self.y.is_nan()
            }
        }
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "[{:.1} {:.1}]", self.x, self.y)
            }
        }
        impl std::ops::Index<usize> for $name {
            type Output = f32;
            fn index(&self, i: usize) -> &f32 {
                if i == 0 {
                    &self.x
                } else {
                    &self.y
                }
            }
        }
        impl std::ops::IndexMut<usize> for $name {
            fn index_mut(&mut self, i: usize) -> &mut f32 {
                if i == 0 {
                    &mut self.x
                } else {
                    &mut self.y
                }
            }
        }
        impl From<[f32; 2]> for $name {
            fn from([x, y]: [f32; 2]) -> Self {
                Self::new(x, y)
            }
        }
        impl From<(f32, f32)> for $name {
            fn from((x, y): (f32, f32)) -> Self {
                Self::new(x, y)
            }
        }
        impl From<$name> for [f32; 2] {
            fn from(its: $name) -> Self {
                [its.x, its.y]
            }
        }
        impl Add<Vec2> for $name {
            type Output = Self;
            fn add(self, by: Vec2) -> Self {
                Self::new(self.x + by.x, self.y + by.y)
            }
        }
        impl Sub<Vec2> for $name {
            type Output = Self;
            fn sub(self, by: Vec2) -> Self {
                Self::new(self.x - by.x, self.y - by.y)
            }
        }
        impl AddAssign<Vec2> for $name {
            fn add_assign(&mut self, by: Vec2) {
                *self = *self + by;
            }
        }
        impl SubAssign<Vec2> for $name {
            fn sub_assign(&mut self, by: Vec2) {
                *self = *self - by;
            }
        }
        impl Mul<f32> for $name {
            type Output = Self;
            fn mul(self, by: f32) -> Self {
                self.each(|v| v * by)
            }
        }
        impl Mul<$name> for f32 {
            type Output = $name;
            fn mul(self, its: $name) -> $name {
                its * self
            }
        }
        impl Div<f32> for $name {
            type Output = Self;
            fn div(self, by: f32) -> Self {
                self.each(|v| v / by)
            }
        }
        impl MulAssign<f32> for $name {
            fn mul_assign(&mut self, by: f32) {
                *self = *self * by;
            }
        }
        impl DivAssign<f32> for $name {
            fn div_assign(&mut self, by: f32) {
                *self = *self / by;
            }
        }
    };
}
pair!(Vec2);
pair!(Pos2);

impl Vec2 {
    pub const X: Self = Self::new(1., 0.);
    pub const Y: Self = Self::new(0., 1.);
    pub const DOWN: Self = Self::Y;
    pub const UP: Self = Self::new(0., -1.);

    pub const fn splat(v: f32) -> Self {
        Self::new(v, v)
    }
    pub const fn to_pos2(self) -> Pos2 {
        pos2(self.x, self.y)
    }
    pub fn length(self) -> f32 {
        self.x.hypot(self.y)
    }
    pub fn length_sq(self) -> f32 {
        self.x * self.x + self.y * self.y
    }
    pub fn angled(angle: f32) -> Self {
        let (sin, cos) = angle.sin_cos();
        Self::new(cos, sin)
    }
    pub fn angle(self) -> f32 {
        self.y.atan2(self.x)
    }
    /// As long as one; nothing stays nothing.
    #[must_use]
    pub fn normalized(self) -> Self {
        let long = self.length();
        if long <= 0. {
            self
        } else {
            self / long
        }
    }
    /// A quarter of a turn, against the clock.
    #[must_use]
    pub fn rot90(self) -> Self {
        Self::new(self.y, -self.x)
    }
    #[must_use]
    pub fn abs(self) -> Self {
        self.each(f32::abs)
    }
    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }
    pub fn min_elem(self) -> f32 {
        self.x.min(self.y)
    }
    pub fn max_elem(self) -> f32 {
        self.x.max(self.y)
    }
    #[must_use]
    pub fn yx(self) -> Self {
        Self::new(self.y, self.x)
    }
}
impl Neg for Vec2 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}
impl Mul for Vec2 {
    type Output = Self;
    fn mul(self, other: Self) -> Self {
        Self::new(self.x * other.x, self.y * other.y)
    }
}
impl Div for Vec2 {
    type Output = Self;
    fn div(self, other: Self) -> Self {
        Self::new(self.x / other.x, self.y / other.y)
    }
}
impl std::iter::Sum for Vec2 {
    fn sum<I: Iterator<Item = Self>>(all: I) -> Self {
        all.fold(Self::ZERO, |sum, its| sum + its)
    }
}
impl Pos2 {
    pub const fn to_vec2(self) -> Vec2 {
        vec2(self.x, self.y)
    }
    pub fn distance(self, other: Self) -> f32 {
        (self - other).length()
    }
    pub fn distance_sq(self, other: Self) -> f32 {
        (self - other).length_sq()
    }
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        self + (other - self) * t
    }
}
impl Sub for Pos2 {
    type Output = Vec2;
    fn sub(self, other: Self) -> Vec2 {
        vec2(self.x - other.x, self.y - other.y)
    }
}

/// Numbers that go no lower or no higher than something.
pub trait NumExt {
    #[must_use]
    fn at_least(self, least: Self) -> Self;
    #[must_use]
    fn at_most(self, most: Self) -> Self;
}
macro_rules! num_ext {
    ($($of:ty)*) => { $(
        impl NumExt for $of {
            fn at_least(self, least: Self) -> Self {
                self.max(least)
            }
            fn at_most(self, most: Self) -> Self {
                self.min(most)
            }
        }
    )* };
}
num_ext!(f32 f64 usize Vec2 Pos2);

/// What can be between two others: numbers.
pub trait Real:
    Copy + PartialEq + Add<Output = Self> + Sub<Output = Self> + Mul<Output = Self> + Div<Output = Self>
{
    const ONE: Self;
}
impl Real for f32 {
    const ONE: Self = 1.;
}
impl Real for f64 {
    const ONE: Self = 1.;
}
/// So far between two: 0 is the first, 1 the second.
pub fn lerp<R, T>(range: impl Into<RangeInclusive<R>>, t: T) -> R
where
    T: Real + Mul<R, Output = R>,
    R: Copy + Add<R, Output = R>,
{
    let range = range.into();
    (T::ONE - t) * *range.start() + t * *range.end()
}
/// A number out of one range at the same place in another.
pub fn remap<T: Real>(
    x: T,
    from: impl Into<RangeInclusive<T>>,
    to: impl Into<RangeInclusive<T>>,
) -> T {
    let (from, to) = (from.into(), to.into());
    let t = (x - *from.start()) / (*from.end() - *from.start());
    (T::ONE - t) * *to.start() + t * *to.end()
}
/// The same, and never outside of it.
pub fn remap_clamp<T: Real + PartialOrd>(
    x: T,
    from: impl Into<RangeInclusive<T>>,
    to: impl Into<RangeInclusive<T>>,
) -> T {
    let (from, to) = (from.into(), to.into());
    let (first, last) = (*from.start(), *from.end());
    if last < first {
        return remap_clamp(x, last..=first, *to.end()..=*to.start());
    }
    if x <= first {
        *to.start()
    } else if last <= x {
        *to.end()
    } else {
        remap(x, from, to)
    }
}
/// How much of the way to go now, so that `part` of it is gone after `seconds`, whatever the frames are.
pub fn exponential_smooth_factor(part: f32, seconds: f32, now: f32) -> f32 {
    1. - (1. - part).powf(now / seconds)
}

pub mod easing {
    /// Fast at first, and slower and slower.
    pub fn cubic_out(t: f32) -> f32 {
        let t = t - 1.;
        t * t * t + 1.
    }
}

/// Where the edges of controls go: on parts of a point that every screen can show the same.
pub trait GuiRounding: Sized {
    #[must_use]
    fn to(self, of: impl Fn(f32) -> f32) -> Self;
    #[must_use]
    fn round_ui(self) -> Self {
        self.to(|v| (v * 32.).round() / 32.)
    }
    #[must_use]
    fn floor_ui(self) -> Self {
        self.to(|v| (v * 32.).floor() / 32.)
    }
    #[must_use]
    fn round_to_pixels(self, pixels_per_point: f32) -> Self {
        self.to(|v| (v * pixels_per_point).round() / pixels_per_point)
    }
    #[must_use]
    fn round_to_pixel_center(self, pixels_per_point: f32) -> Self {
        self.to(|v| ((v * pixels_per_point - 0.5).round() + 0.5) / pixels_per_point)
    }
}
impl GuiRounding for f32 {
    fn to(self, of: impl Fn(f32) -> f32) -> Self {
        of(self)
    }
}
impl GuiRounding for Vec2 {
    fn to(self, of: impl Fn(f32) -> f32) -> Self {
        self.each(of)
    }
}
impl GuiRounding for Pos2 {
    fn to(self, of: impl Fn(f32) -> f32) -> Self {
        self.each(of)
    }
}
impl GuiRounding for Rect {
    fn to(self, of: impl Fn(f32) -> f32) -> Self {
        Self::from_min_max(self.min.each(&of), self.max.each(&of))
    }
}

/// From here to there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rangef {
    pub min: f32,
    pub max: f32,
}
impl Rangef {
    pub const EVERYTHING: Self = Self::new(f32::NEG_INFINITY, f32::INFINITY);
    pub const fn new(min: f32, max: f32) -> Self {
        Self { min, max }
    }
    pub const fn point(at: f32) -> Self {
        Self::new(at, at)
    }
    pub fn span(self) -> f32 {
        self.max - self.min
    }
    pub fn center(self) -> f32 {
        0.5 * (self.min + self.max)
    }
    pub fn contains(self, v: f32) -> bool {
        self.min <= v && v <= self.max
    }
    pub fn clamp(self, v: f32) -> f32 {
        v.clamp(self.min, self.max)
    }
    #[must_use]
    pub fn expand(self, by: f32) -> Self {
        Self::new(self.min - by, self.max + by)
    }
    #[must_use]
    pub fn shrink(self, by: f32) -> Self {
        self.expand(-by)
    }
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        Self::new(self.min.max(other.min), self.max.min(other.max))
    }
    pub fn intersects(self, other: Self) -> bool {
        other.min <= self.max && self.min <= other.max
    }
}
impl From<Rangef> for RangeInclusive<f32> {
    fn from(its: Rangef) -> Self {
        its.min..=its.max
    }
}
impl From<RangeInclusive<f32>> for Rangef {
    fn from(its: RangeInclusive<f32>) -> Self {
        Self::new(*its.start(), *its.end())
    }
}
impl From<(f32, f32)> for Rangef {
    fn from((min, max): (f32, f32)) -> Self {
        Self::new(min, max)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Rect {
    pub min: Pos2,
    pub max: Pos2,
}
impl std::fmt::Debug for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{:?} - {:?}]", self.min, self.max)
    }
}
impl Rect {
    pub const EVERYTHING: Self = Self {
        min: pos2(f32::NEG_INFINITY, f32::NEG_INFINITY),
        max: Pos2::INFINITY,
    };
    /// So empty that together with anything it is that.
    pub const NOTHING: Self = Self {
        min: Pos2::INFINITY,
        max: pos2(f32::NEG_INFINITY, f32::NEG_INFINITY),
    };
    pub const NAN: Self = Self {
        min: Pos2::NAN,
        max: Pos2::NAN,
    };
    pub const ZERO: Self = Self {
        min: Pos2::ZERO,
        max: Pos2::ZERO,
    };

    pub const fn from_min_max(min: Pos2, max: Pos2) -> Self {
        Self { min, max }
    }
    pub fn from_min_size(min: Pos2, size: Vec2) -> Self {
        Self::from_min_max(min, min + size)
    }
    pub fn from_center_size(center: Pos2, size: Vec2) -> Self {
        Self::from_min_max(center - size * 0.5, center + size * 0.5)
    }
    pub fn from_x_y_ranges(x: impl Into<Rangef>, y: impl Into<Rangef>) -> Self {
        let (x, y) = (x.into(), y.into());
        Self::from_min_max(pos2(x.min, y.min), pos2(x.max, y.max))
    }
    pub fn from_two_pos(a: Pos2, b: Pos2) -> Self {
        Self::from_min_max(a.min(b), a.max(b))
    }
    pub fn from_points(points: &[Pos2]) -> Self {
        let mut all = Self::NOTHING;
        points.iter().for_each(|point| all.extend_with(*point));
        all
    }
    #[must_use]
    pub fn with_min_x(mut self, x: f32) -> Self {
        self.min.x = x;
        self
    }
    #[must_use]
    pub fn with_min_y(mut self, y: f32) -> Self {
        self.min.y = y;
        self
    }
    #[must_use]
    pub fn with_max_x(mut self, x: f32) -> Self {
        self.max.x = x;
        self
    }
    #[must_use]
    pub fn with_max_y(mut self, y: f32) -> Self {
        self.max.y = y;
        self
    }
    #[must_use]
    pub fn expand(self, by: f32) -> Self {
        self.expand2(Vec2::splat(by))
    }
    #[must_use]
    pub fn expand2(self, by: Vec2) -> Self {
        Self::from_min_max(self.min - by, self.max + by)
    }
    #[must_use]
    pub fn shrink(self, by: f32) -> Self {
        self.shrink2(Vec2::splat(by))
    }
    #[must_use]
    pub fn shrink2(self, by: Vec2) -> Self {
        Self::from_min_max(self.min + by, self.max - by)
    }
    #[must_use]
    pub fn translate(self, by: Vec2) -> Self {
        Self::from_min_max(self.min + by, self.max + by)
    }
    /// What holds the whole of it once it is turned around the beginning of all places.
    #[must_use]
    pub fn rotate_bb(self, by: Rot2) -> Self {
        let corners = [
            self.left_top(),
            self.right_top(),
            self.left_bottom(),
            self.right_bottom(),
        ];
        Self::from_points(&corners.map(|corner| (by * corner.to_vec2()).to_pos2()))
    }
    pub fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && other.min.x <= self.max.x
            && self.min.y <= other.max.y
            && other.min.y <= self.max.y
    }
    pub fn set_width(&mut self, wide: f32) {
        self.max.x = self.min.x + wide;
    }
    pub fn set_height(&mut self, high: f32) {
        self.max.y = self.min.y + high;
    }
    pub fn set_center(&mut self, center: Pos2) {
        *self = self.translate(center - self.center());
    }
    pub fn contains(&self, at: Pos2) -> bool {
        self.x_range().contains(at.x) && self.y_range().contains(at.y)
    }
    pub fn contains_rect(&self, other: Self) -> bool {
        self.contains(other.min) && self.contains(other.max)
    }
    /// The nearest place in it.
    pub fn clamp(&self, at: Pos2) -> Pos2 {
        at.max(self.min).min(self.max)
    }
    pub fn extend_with(&mut self, at: Pos2) {
        *self = Self::from_min_max(self.min.min(at), self.max.max(at));
    }
    pub fn extend_with_x(&mut self, x: f32) {
        (self.min.x, self.max.x) = (self.min.x.min(x), self.max.x.max(x));
    }
    pub fn extend_with_y(&mut self, y: f32) {
        (self.min.y, self.max.y) = (self.min.y.min(y), self.max.y.max(y));
    }
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self::from_min_max(self.min.min(other.min), self.max.max(other.max))
    }
    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        Self::from_min_max(self.min.max(other.min), self.max.min(other.max))
    }
    pub fn center(&self) -> Pos2 {
        pos2(
            0.5 * (self.min.x + self.max.x),
            0.5 * (self.min.y + self.max.y),
        )
    }
    pub fn size(&self) -> Vec2 {
        self.max - self.min
    }
    pub fn width(&self) -> f32 {
        self.max.x - self.min.x
    }
    pub fn height(&self) -> f32 {
        self.max.y - self.min.y
    }
    pub fn aspect_ratio(&self) -> f32 {
        self.width() / self.height()
    }
    pub fn area(&self) -> f32 {
        self.width() * self.height()
    }
    pub fn distance_sq_to_pos(&self, at: Pos2) -> f32 {
        let far = |least: f32, most: f32, v: f32| (least - v).max(v - most).max(0.);
        let (dx, dy) = (
            far(self.min.x, self.max.x, at.x),
            far(self.min.y, self.max.y, at.y),
        );
        dx * dx + dy * dy
    }
    pub fn distance_to_pos(&self, at: Pos2) -> f32 {
        self.distance_sq_to_pos(at).sqrt()
    }
    /// A place in it by parts of its size.
    pub fn lerp_inside(&self, t: impl Into<Vec2>) -> Pos2 {
        let t = t.into();
        pos2(lerp(self.x_range(), t.x), lerp(self.y_range(), t.y))
    }
    pub fn x_range(&self) -> Rangef {
        Rangef::new(self.min.x, self.max.x)
    }
    pub fn y_range(&self) -> Rangef {
        Rangef::new(self.min.y, self.max.y)
    }
    pub fn is_negative(&self) -> bool {
        self.max.x < self.min.x || self.max.y < self.min.y
    }
    pub fn is_positive(&self) -> bool {
        self.min.x < self.max.x && self.min.y < self.max.y
    }
    pub fn is_finite(&self) -> bool {
        self.min.is_finite() && self.max.is_finite()
    }
    pub fn any_nan(self) -> bool {
        self.min.any_nan() || self.max.any_nan()
    }
    pub fn left(&self) -> f32 {
        self.min.x
    }
    pub fn right(&self) -> f32 {
        self.max.x
    }
    pub fn top(&self) -> f32 {
        self.min.y
    }
    pub fn bottom(&self) -> f32 {
        self.max.y
    }
    pub fn left_mut(&mut self) -> &mut f32 {
        &mut self.min.x
    }
    pub fn set_left(&mut self, x: f32) {
        self.min.x = x;
    }
    pub fn set_right(&mut self, x: f32) {
        self.max.x = x;
    }
    pub fn set_top(&mut self, y: f32) {
        self.min.y = y;
    }
    pub fn set_bottom(&mut self, y: f32) {
        self.max.y = y;
    }
    pub fn left_top(&self) -> Pos2 {
        self.min
    }
    pub fn center_top(&self) -> Pos2 {
        pos2(self.center().x, self.min.y)
    }
    pub fn right_top(&self) -> Pos2 {
        pos2(self.max.x, self.min.y)
    }
    pub fn left_center(&self) -> Pos2 {
        pos2(self.min.x, self.center().y)
    }
    pub fn right_center(&self) -> Pos2 {
        pos2(self.max.x, self.center().y)
    }
    pub fn left_bottom(&self) -> Pos2 {
        pos2(self.min.x, self.max.y)
    }
    pub fn center_bottom(&self) -> Pos2 {
        pos2(self.center().x, self.max.y)
    }
    pub fn right_bottom(&self) -> Pos2 {
        self.max
    }
}
impl From<[Pos2; 2]> for Rect {
    fn from([min, max]: [Pos2; 2]) -> Self {
        Self { min, max }
    }
}
impl Mul<f32> for Rect {
    type Output = Self;
    fn mul(self, by: f32) -> Self {
        Self::from_min_max(self.min * by, self.max * by)
    }
}
impl BitOr for Rect {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}
impl BitOrAssign for Rect {
    fn bitor_assign(&mut self, other: Self) {
        *self = self.union(other);
    }
}

/// At the beginning, in the middle or at the end.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub enum Align {
    #[default]
    Min,
    Center,
    Max,
}
impl Align {
    pub const LEFT: Self = Self::Min;
    pub const RIGHT: Self = Self::Max;
    pub const TOP: Self = Self::Min;
    pub const BOTTOM: Self = Self::Max;
    pub fn to_factor(self) -> f32 {
        match self {
            Self::Min => 0.,
            Self::Center => 0.5,
            Self::Max => 1.,
        }
    }
    /// So much of a range as this size takes.
    pub fn align_size_within_range(self, size: f32, range: impl Into<Rangef>) -> Rangef {
        let Rangef { min, max } = range.into();
        if max - min == f32::INFINITY && size == f32::INFINITY {
            return Rangef::EVERYTHING;
        }
        match self {
            Self::Min => Rangef::new(min, min + size),
            Self::Center => {
                if size == f32::INFINITY {
                    Rangef::EVERYTHING
                } else {
                    let left = 0.5 * (min + max) - size / 2.;
                    Rangef::new(left, left + size)
                }
            }
            Self::Max => Rangef::new(max - size, max),
        }
    }
}
/// The same for both ways.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Align2(pub [Align; 2]);
impl Align2 {
    pub const LEFT_TOP: Self = Self([Align::Min, Align::Min]);
    pub const LEFT_CENTER: Self = Self([Align::Min, Align::Center]);
    pub const LEFT_BOTTOM: Self = Self([Align::Min, Align::Max]);
    pub const CENTER_TOP: Self = Self([Align::Center, Align::Min]);
    pub const CENTER_CENTER: Self = Self([Align::Center, Align::Center]);
    pub const CENTER_BOTTOM: Self = Self([Align::Center, Align::Max]);
    pub const RIGHT_TOP: Self = Self([Align::Max, Align::Min]);
    pub const RIGHT_CENTER: Self = Self([Align::Max, Align::Center]);
    pub const RIGHT_BOTTOM: Self = Self([Align::Max, Align::Max]);
    pub fn x(self) -> Align {
        self.0[0]
    }
    pub fn y(self) -> Align {
        self.0[1]
    }
    /// Something of this size, held at a place by its corner, its edge or its middle.
    pub fn anchor_size(self, at: Pos2, size: Vec2) -> Rect {
        let min = at - vec2(size.x * self.x().to_factor(), size.y * self.y().to_factor());
        Rect::from_min_size(min, size)
    }
    pub fn anchor_rect(self, rect: Rect) -> Rect {
        self.anchor_size(rect.min, rect.size())
    }
    pub fn align_size_within_rect(self, size: Vec2, frame: Rect) -> Rect {
        let x = self.x().align_size_within_range(size.x, frame.x_range());
        let y = self.y().align_size_within_range(size.y, frame.y_range());
        Rect::from_x_y_ranges(x, y)
    }
    pub fn pos_in_rect(self, frame: &Rect) -> Pos2 {
        frame.lerp_inside(vec2(self.x().to_factor(), self.y().to_factor()))
    }
}

/// A turn, with the clock.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rot2 {
    s: f32,
    c: f32,
}
impl Default for Rot2 {
    fn default() -> Self {
        Self { s: 0., c: 1. }
    }
}
impl Rot2 {
    pub fn from_angle(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self { s, c }
    }
}
impl Mul<Vec2> for Rot2 {
    type Output = Vec2;
    fn mul(self, v: Vec2) -> Vec2 {
        vec2(self.c * v.x - self.s * v.y, self.s * v.x + self.c * v.y)
    }
}

/// Larger or smaller, and then elsewhere.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TSTransform {
    pub scaling: f32,
    pub translation: Vec2,
}
impl Default for TSTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}
impl TSTransform {
    pub const IDENTITY: Self = Self {
        scaling: 1.,
        translation: Vec2::ZERO,
    };
    pub fn new(translation: Vec2, scaling: f32) -> Self {
        Self {
            scaling,
            translation,
        }
    }
    pub fn from_translation(translation: Vec2) -> Self {
        Self::new(translation, 1.)
    }
    pub fn from_scaling(scaling: f32) -> Self {
        Self::new(Vec2::ZERO, scaling)
    }
    pub fn is_valid(&self) -> bool {
        self.scaling.is_finite() && self.translation.is_finite() && self.scaling != 0.
    }
    #[must_use]
    pub fn inverse(&self) -> Self {
        Self::new(-self.translation / self.scaling, 1. / self.scaling)
    }
}
impl Mul<Pos2> for TSTransform {
    type Output = Pos2;
    fn mul(self, at: Pos2) -> Pos2 {
        at * self.scaling + self.translation
    }
}
impl Mul<Rect> for TSTransform {
    type Output = Rect;
    fn mul(self, rect: Rect) -> Rect {
        Rect::from_min_max(self * rect.min, self * rect.max)
    }
}
/// First the second one, then the first.
impl Mul for TSTransform {
    type Output = Self;
    fn mul(self, inner: Self) -> Self {
        Self {
            scaling: self.scaling * inner.scaling,
            translation: self.translation + self.scaling * inner.translation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_go_from_one_range_to_another() {
        assert_eq!(lerp(10.0..=20.0, 0.25_f32), 12.5);
        assert_eq!(remap(5., 0.0..=10., 100.0..=200.), 150.);
        assert_eq!(remap_clamp(-5., 0.0..=10., 100.0..=200.), 100.);
        assert_eq!(remap_clamp(2., 10.0..=0., 0.0..=1.), 0.8);
        assert_eq!(easing::cubic_out(1.), 1.);
    }
    #[test]
    fn edges_go_to_pixels() {
        assert_eq!(1.34_f32.round_to_pixels(2.), 1.5);
        assert_eq!(0.17_f32.round_to_pixel_center(2.), 0.25);
        assert_eq!((1. / 32. * 1.11_f32).round_ui(), 1. / 32.);
        assert_eq!(f32::INFINITY.round_ui(), f32::INFINITY);
    }
    #[test]
    fn rectangles_meet_and_hold() {
        let rect = Rect::from_min_size(pos2(1., 2.), vec2(4., 6.));
        assert_eq!((rect.center(), rect.size()), (pos2(3., 5.), vec2(4., 6.)));
        assert_eq!(rect.union(Rect::NOTHING), rect);
        assert!(!Rect::NOTHING.is_positive() && rect.is_positive() && rect.contains(rect.max));
        assert_eq!(rect.distance_to_pos(pos2(8., 12.)), 5.);
        let held = Align2::RIGHT_BOTTOM.anchor_size(pos2(10., 10.), vec2(2., 3.));
        assert_eq!(held, Rect::from_min_max(pos2(8., 7.), pos2(10., 10.)));
        assert_eq!(
            Align2::CENTER_CENTER
                .align_size_within_rect(vec2(2., 2.), rect)
                .center(),
            rect.center()
        );
    }
    #[test]
    fn a_way_and_its_way_back_are_none() {
        let way = TSTransform::new(vec2(3., -2.), 2.);
        assert_eq!(way.inverse() * (way * pos2(5., 7.)), pos2(5., 7.));
        assert_eq!((way * way.inverse()).scaling, 1.);
        let turned = Rot2::from_angle(std::f32::consts::FRAC_PI_2) * vec2(1., 0.);
        assert!((turned - vec2(0., 1.)).length() < 1e-6);
    }
}
