//! Colours: red, green, blue and how much of them there is, a byte each, and the first three already have the fourth
//! in them. (So what shines can be told from what covers: a colour without any cover only adds to what is behind it.)

use crate::math::lerp;

#[repr(C, align(4))]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Color32([u8; 4]);

/// The bytes of these, one colour after the other.
pub(crate) fn bytes(all: &[Color32]) -> &[u8] {
    // SAFETY: a colour is four bytes and nothing else.
    unsafe { std::slice::from_raw_parts(all.as_ptr().cast(), size_of_val(all)) }
}
/// To the nearest byte.
fn byte(v: f32) -> u8 {
    (v + 0.5) as u8
}
/// One byte as a part of the whole of another, to the nearest.
const fn part(of: u8, much: u8) -> u8 {
    let v = of as u32 * much as u32;
    ((v + 127) / 255) as u8
}
impl Color32 {
    pub const TRANSPARENT: Self = Self([0; 4]);
    pub const BLACK: Self = Self::from_gray(0);
    pub const DARK_GRAY: Self = Self::from_gray(96);
    pub const GRAY: Self = Self::from_gray(160);
    pub const LIGHT_GRAY: Self = Self::from_gray(220);
    pub const WHITE: Self = Self::from_gray(255);
    pub const RED: Self = Self::from_rgb(255, 0, 0);
    pub const GREEN: Self = Self::from_rgb(0, 255, 0);
    pub const BLUE: Self = Self::from_rgb(0, 0, 255);
    pub const YELLOW: Self = Self::from_rgb(255, 255, 0);
    /// No colour there could be: whoever draws says which one it is.
    pub const PLACEHOLDER: Self = Self([64, 254, 0, 128]);

    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b, 255])
    }
    pub const fn from_gray(l: u8) -> Self {
        Self([l, l, l, 255])
    }
    /// (With the cover in them already.)
    pub const fn from_rgba_premultiplied(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([r, g, b, a])
    }
    pub const fn from_rgba_unmultiplied(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self([part(r, a), part(g, a), part(b, a), a])
    }
    pub const fn from_black_alpha(a: u8) -> Self {
        Self([0, 0, 0, a])
    }
    pub const fn from_white_alpha(a: u8) -> Self {
        Self([a; 4])
    }
    pub const fn r(&self) -> u8 {
        self.0[0]
    }
    pub const fn g(&self) -> u8 {
        self.0[1]
    }
    pub const fn b(&self) -> u8 {
        self.0[2]
    }
    pub const fn a(&self) -> u8 {
        self.0[3]
    }
    pub const fn is_opaque(&self) -> bool {
        self.a() == 255
    }
    pub const fn to_array(&self) -> [u8; 4] {
        self.0
    }
    /// The colour by itself, and its cover beside it.
    pub fn to_srgba_unmultiplied(&self) -> [u8; 4] {
        let [r, g, b, a] = self.0;
        if a == 0 || a == 255 {
            return self.0;
        }
        let whole = |v: u8| byte(255. / f32::from(a) * f32::from(v));
        [whole(r), whole(g), whole(b), a]
    }
    /// So much of it, as the eye sees it.
    #[must_use]
    pub fn gamma_multiply(self, much: f32) -> Self {
        Self(self.0.map(|v| byte(f32::from(v) * much)))
    }
    #[must_use]
    pub fn gamma_multiply_u8(self, much: u8) -> Self {
        Self(self.0.map(|v| part(v, much)))
    }
    /// So far on the way to another.
    #[must_use]
    pub fn lerp_to_gamma(&self, other: Self, t: f32) -> Self {
        Self(std::array::from_fn(|i| {
            byte(lerp(f32::from(self.0[i])..=f32::from(other.0[i]), t))
        }))
    }
    /// Another on top of it.
    #[must_use]
    pub fn blend(self, on_top: Self) -> Self {
        self.gamma_multiply_u8(255 - on_top.a()) + on_top
    }
    /// How bright it is, up to 1.
    pub fn intensity(&self) -> f32 {
        let [r, g, b, _] = self.0.map(f32::from);
        (r * 0.299 + g * 0.587 + b * 0.114) / 255.
    }
}
impl std::fmt::Debug for Color32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [r, g, b, a] = self.0;
        write!(f, "#{r:02X}_{g:02X}_{b:02X}_{a:02X}")
    }
}
/// One seen through the other.
impl std::ops::Mul for Color32 {
    type Output = Self;
    fn mul(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| {
            byte(f32::from(self.0[i]) * f32::from(other.0[i]) / 255.)
        }))
    }
}
impl std::ops::Add for Color32 {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| {
            self.0[i].saturating_add(other.0[i])
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_has_its_cover_in_it() {
        let half = Color32::from_rgba_unmultiplied(200, 100, 0, 128);
        assert_eq!(half.to_array(), [100, 50, 0, 128]);
        assert_eq!(half.to_srgba_unmultiplied(), [199, 100, 0, 128]);
        assert_eq!(
            Color32::WHITE.gamma_multiply(0.5),
            Color32::from_white_alpha(128)
        );
        assert_eq!(
            Color32::BLACK.blend(Color32::from_white_alpha(51)),
            Color32::from_gray(51)
        );
        assert_eq!(
            Color32::BLACK.lerp_to_gamma(Color32::WHITE, 0.2),
            Color32::from_gray(51)
        );
    }
}
