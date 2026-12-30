//! Numbers as JSON has them: whole ones exactly, all others as fractions.

use super::write::Out;
use std::fmt;

/// A number. Whole ones are kept as they are up to 64 bits; `1` and `1.0` are two different ones.
#[derive(Clone, Copy, PartialEq)]
pub struct Number(pub(super) Kind);
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// Not below nothing.
    Whole(u64),
    /// Below nothing.
    Below(i64),
    Fraction(f64),
}
impl Number {
    /// A fraction; there is none that is no number, or without end.
    pub fn from_f64(v: f64) -> Option<Self> {
        v.is_finite().then_some(Self(Kind::Fraction(v)))
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            Kind::Whole(v) => i64::try_from(v).ok(),
            Kind::Below(v) => Some(v),
            Kind::Fraction(_) => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            Kind::Whole(v) => Some(v),
            Kind::Below(_) | Kind::Fraction(_) => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        Some(match self.0 {
            Kind::Whole(v) => v as f64,
            Kind::Below(v) => v as f64,
            Kind::Fraction(v) => v,
        })
    }
    pub fn is_f64(&self) -> bool {
        matches!(self.0, Kind::Fraction(_))
    }
}
impl Number {
    pub(super) fn write(&self, out: &mut impl Out) {
        let (sign, mut v) = match self.0 {
            Kind::Whole(v) => ("", v),
            Kind::Below(v) => ("-", v.unsigned_abs()),
            Kind::Fraction(v) => return out.push(&fraction(v)),
        };
        out.push(sign);
        // (The last digit first.)
        let mut digits = [0; 20];
        let mut from = digits.len();
        loop {
            from -= 1;
            digits[from] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        out.push(std::str::from_utf8(&digits[from..]).unwrap_or_default());
    }
}
impl From<u64> for Number {
    fn from(v: u64) -> Self {
        Self(Kind::Whole(v))
    }
}
impl From<i64> for Number {
    fn from(v: i64) -> Self {
        Self(match u64::try_from(v) {
            Ok(v) => Kind::Whole(v),
            Err(_) => Kind::Below(v),
        })
    }
}
impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = String::new();
        self.write(&mut out);
        f.write_str(&out)
    }
}
impl fmt::Debug for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A fraction in as few digits as tell it from every other: `1.0`, `0.25`, `1e+30`, `1.5e-7`. (As Veylo has
/// always written them: plain from five places behind the point to sixteen before it.)
fn fraction(v: f64) -> String {
    // The digits and the power of ten of the first one.
    let written = format!("{v:e}");
    let (digits, power) = written.split_once('e').unwrap_or((&written, "0"));
    let power: i32 = power.parse().unwrap_or(0);
    match power {
        16.. => return format!("{digits}e+{power}"),
        -5..16 => {}
        _ => return written,
    }
    let sign = if digits.starts_with('-') { "-" } else { "" };
    let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
    match usize::try_from(power) {
        Ok(power) if power + 1 >= digits.len() => format!("{sign}{digits:0<0$}.0", power + 1),
        Ok(power) => {
            let (whole, rest) = digits.split_at(power + 1);
            format!("{sign}{whole}.{rest}")
        }
        Err(_) => {
            let nothings = "0".repeat(power.unsigned_abs() as usize - 1);
            format!("{sign}0.{nothings}{digits}")
        }
    }
}
