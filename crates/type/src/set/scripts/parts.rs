//! What each sign is to a syllable: of the scripts of India, of Khmer and of Burmese in one way, and of all others
//! that are written in syllables in another.

#![allow(non_upper_case_globals)]

use crate::signs::{join, part, side, sign, Sign};

/// Names for numbers, and the names themselves for the grammars.
macro_rules! names {
    ($all:ident: $($name:ident)*) => {
        names!(0, $($name)*);
        pub const $all: &[&str] = &[$(stringify!($name)),*];
    };
    ($i:expr, $first:ident $($name:ident)*) => {
        #[allow(non_upper_case_globals)]
        pub const $first: u8 = $i;
        names!($i + 1, $($name)*);
    };
    ($i:expr,) => {};
}

/// Signs of India, Khmer and Burmese.
pub mod indic {
    names!(ALL: X C V N H ZWNJ ZWJ M SM A Placeholder Circle RS MPst Repha Ra CM Symbol CS SMPst
        VAbv VBlw VPre VPst Robatic Xgroup Ygroup As MH MR MW MY PT VS ML);

    /// Where a sign goes in its syllable, in this order.
    pub mod place {
        pub const START: u8 = 0;
        pub const REPH: u8 = 1;
        pub const BEFORE_MATRA: u8 = 2;
        pub const BEFORE: u8 = 3;
        pub const BASE: u8 = 4;
        pub const AFTER_MAIN: u8 = 5;
        pub const ABOVE: u8 = 6;
        pub const BEFORE_SUB: u8 = 7;
        pub const BELOW: u8 = 8;
        pub const AFTER_SUB: u8 = 9;
        pub const BEFORE_POST: u8 = 10;
        pub const POST: u8 = 11;
        pub const AFTER_POST: u8 = 12;
        pub const MODIFIER: u8 = 13;
        pub const END: u8 = 14;
    }
    pub fn is_consonant(part: u8) -> bool {
        matches!(part, C | CS | Ra | CM | V | Placeholder | Circle)
    }
}
/// Signs of all others.
pub mod other {
    names!(ALL: O B N GB CGJ SUB H HN ZWNJ WJ R CS IS Sk FAbv FBlw FPst MAbv MBlw MPst MPre CMAbv CMBlw
        VAbv VBlw VPst VPre VMAbv VMBlw VMPst VMPre SMAbv SMBlw FMAbv FMBlw FMPst G J SB SE HVM HM HR RK);
}

/// What a sign of India is, and where it goes.
pub fn of_india(c: char) -> (u8, u8) {
    use indic::*;
    let v = c as u32;
    let its = sign(c);
    let mut what = match v {
        0xfe00..=0xfe0f => VS,
        0xb2 | 0xb3 | 0x2074 | 0x2082..=0x2084 => SMPst,
        0x2015 | 0x2022 | 0x25fb..=0x25fe | 0x9fc | 0xc80 | 0xd04 | 0x17d9 | 0x104a => Placeholder,
        0x25cc => Circle,
        0x930 | 0x9b0 | 0x9f0 | 0xa30 | 0xab0 | 0xb30 | 0xbb0 | 0xc30 | 0xcb0 | 0xd30 => Ra,
        0x179a | 0x1004 | 0x101b | 0x105a => Ra,
        0x953 | 0x954 | 0x11301 | 0x11303 => SM,
        0xa40 => MPst,
        0xa72 | 0xa73 | 0x104e => C,
        0x1dfb | 0x20f0 => X,
        0x1ce2..=0x1ce8 | 0x1ced | 0x1032 | 0x1036 => A,
        0xa8f2..=0xa8f7 | 0x1ce9..=0x1cec | 0x1cee..=0x1cf1 => Symbol,
        0xa51 => M,
        0x1133b | 0x1133c | 0xafb | 0xb55 => N,
        0x17cc | 0x17c9 | 0x17ca => Robatic,
        0x17c6 | 0x17cb | 0x17cd..=0x17d1 => Xgroup,
        0x17c7 | 0x17c8 | 0x17dd | 0x17d3 => Ygroup,
        0x103a => As,
        0x103e => MH,
        0x1060 => ML,
        0x103c => MR,
        0x103d | 0x1082 => MW,
        0x103b | 0x105e | 0x105f => MY,
        0x1063 | 0x1064 | 0x1069..=0x106d | 0xaa7b => PT,
        0x1038 | 0x1087..=0x108d | 0x108f | 0x109a..=0x109c => SM,
        // (Newer parts of Unicode are for scripts that are set in the other way.)
        0x11000.. if !matches!(v, 0x116d0..=0x116e3) => X,
        _ => match its.part {
            part::AVAGRAHA => Symbol,
            part::BINDU | part::GEMINATION | part::MODIFIER | part::VISARGA => SM,
            part::JOINING_NUMBER | part::PLACEHOLDER | part::NUMBER | part::NUMBER_JOINER => {
                Placeholder
            }
            part::CANTILLATION => A,
            part::CONSONANT | part::DEAD | part::HEAD | part::INITIAL_POSTFIXED => C,
            part::FINAL | part::MEDIAL | part::SUBJOINED | part::SUCCEEDING_REPHA => CM,
            part::CONSONANT_KILLER
            | part::PURE_KILLER
            | part::VOWEL_SIGN
            | part::REORDERING_KILLER => M,
            part::PRECEDING_REPHA => Repha,
            part::WITH_STACKER => CS,
            part::STACKER | part::VIRAMA => H,
            part::JOINER => ZWJ,
            part::NON_JOINER => ZWNJ,
            part::NUKTA | part::TONE => N,
            part::REGISTER => RS,
            part::VOWEL | part::VOWEL_LETTER => V,
            _ => X,
        },
    };
    let stands = match its.side {
        side::LEFT => place::BEFORE,
        side::LEFT_AS_SEEN => place::BEFORE_MATRA,
        side::TOP | side::TOP_LEFT => place::ABOVE,
        side::BOTTOM | side::TOP_BOTTOM | side::TOP_BOTTOM_LEFT | side::BOTTOM_LEFT => place::BELOW,
        side::NONE => place::END,
        side::OVER => place::AFTER_MAIN,
        _ => place::POST,
    };
    let is_eastern = matches!(v, 0x1000..=0x109f | 0x1780..=0x17ff | 0xa9e0..=0xa9ff | 0xaa60..=0xaa7f | 0x116d0..=0x116ff);
    let place = match what {
        what if is_consonant(what) => place::BASE,
        M | MPst if is_eastern => {
            what = match stands {
                place::BEFORE => VPre,
                place::ABOVE => VAbv,
                place::BELOW => VBlw,
                _ => VPst,
            };
            stands
        }
        M | MPst => beside(v, stands),
        SM | SMPst | A | Symbol => place::MODIFIER,
        H => stands,
        _ => place::END,
    };
    // (Oriya's bindu goes before what is under the letter.)
    (what, if v == 0xb01 { place::BEFORE_SUB } else { place })
}
/// Where a vowel's sign goes, by its script and by the side it stands at.
fn beside(v: u32, stands: u8) -> u8 {
    use indic::place::*;
    match (v >> 7, stands) {
        (0xa0 | 0x14, BELOW) if v == 0xa51 => BELOW,
        (_, BEFORE) => BEFORE_MATRA,
        // Devanagari, Bengali; Gurmukhi, Gujarati; Oriya, Tamil; Telugu, Kannada; Malayalam.
        (_, POST) => match v & !0x7f {
            0x980 | 0xa00 | 0xa80 | 0xb00 | 0xb80 | 0xd00 => AFTER_POST,
            0xc00 if v <= 0xc42 => BEFORE_SUB,
            0xc80 if !(0xcc3..=0xcd6).contains(&v) => BEFORE_SUB,
            _ => AFTER_SUB,
        },
        (_, ABOVE) => match v & !0x7f {
            0xa00 => AFTER_POST,
            0xb00 => AFTER_MAIN,
            0xc00 | 0xc80 => BEFORE_SUB,
            _ => AFTER_SUB,
        },
        (_, BELOW) => match v & !0x7f {
            0xa00 | 0xa80 | 0xb80 | 0xd00 => AFTER_POST,
            0xc00 | 0xc80 => BEFORE_SUB,
            _ => AFTER_SUB,
        },
        (_, stands) => stands,
    }
}

/// What a sign of any other script is.
pub fn of_others(c: char) -> u8 {
    use other::*;
    let v = c as u32;
    let its = sign(c);
    let is_letter = its.is_other_letter();
    // Where Unicode's lists do not say it, or not as typefaces take it.
    let its_part = match v {
        0xf18 | 0xf19 | 0xf3e | 0xf3f => part::VOWEL_SIGN,
        0xf86 | 0xf87 => part::TONE,
        _ => its.part,
    };
    let its_side = match v {
        0x11302 | 0x11303 | 0x114c1 | 0x1cf8 | 0x1cf9 => side::TOP,
        _ => its.side,
    };
    // (Signs that Unicode's lists leave out, or tell of otherwise than typefaces are made.)
    match v {
        0x200d => return CGJ,
        0x5b | 0x7b | 0x27e6 | 0x27e8 | 0x2e22 | 0x2e24 => return SB,
        0x5d | 0x7d | 0x27e7 | 0x27e9 | 0x2e23 | 0x2e25 => return SE,
        0xdca => return HVM,
        0x1bab | 0xaaf6 | 0x10a3f => return IS,
        0x11133 | 0x113d0 | 0x1193e | 0x11a47 | 0x11a99 | 0x11d45 | 0x11d97 | 0x11f42 => return IS,
        0x2d7f => return H,
        0x25cc => return B,
        0x1880..=0x1884 => return GB,
        0x1885 | 0x1886 | 0x10d27 | 0x11134 | 0x1e944..=0x1e94a => return CMAbv,
        0xf71 | 0x859..=0x85b | 0x18a9 | 0x10a38 | 0x10ae5 | 0x10ae6 => return CMBlw,
        0x10f82..=0x10f85 | 0x113cf | 0x16f4f | 0x1bc9d | 0x1bc9e => return CMBlw,
        0xaa35 => return MAbv,
        0xa9be | 0x11942 => return MPst,
        0xf74 | 0x1a18 | 0xaab4 | 0x10d69..=0x10d6d => return VAbv,
        0x10eab | 0x10eac | 0x1112a | 0x1112b | 0x11131 | 0x11132 | 0x1e4ec..=0x1e4ef => {
            return VAbv
        }
        0xf72 | 0xf7a..=0xf7d | 0xf80 | 0xaab0 | 0xaab2 | 0xaab3 | 0xaab7 | 0xaab8 | 0xaabe => {
            return VBlw
        }
        0x11127..=0x11129 | 0x1112d | 0x11130 | 0x16f51..=0x16f87 => return VBlw,
        0x10a0c => return VPst,
        0x7eb..=0x7f3 | 0x7fd | 0x193a | 0x1a7b | 0x1a7c | 0xaa29 | 0x10d24..=0x10d26 => {
            return VMAbv
        }
        0x113ce | 0x16b30..=0x16b36 | 0x1e130..=0x1e136 | 0x1e2ae | 0x1e2ec..=0x1e2ef => {
            return VMAbv
        }
        0x1a7f | 0x1ce2..=0x1ce8 | 0x1ced | 0x10a0d | 0x10f46..=0x10f50 | 0x16f8f..=0x16f92 => {
            return VMBlw
        }
        0xf7f | 0x1cf2 | 0x1cf3 => return O,
        0x1a60 => return Sk,
        0x13437 => return SB,
        0x13438 => return SE,
        0x13430..=0x1343b => return J,
        0x13440 => return HR,
        0x13447..=0x13455 => return HM,
        0x13000..=0x143ff if !its.is_unknown() => return G,
        0x11a3b..=0x11a3e => return SUB,
        0x1b6b..=0x1b73 => return SMAbv,
        _ => {}
    }
    let by_side = |above: u8, below: u8, after: u8, before: u8| match its_side {
        side::TOP => above,
        side::BOTTOM | side::OVER => below,
        side::RIGHT => after,
        side::LEFT => before,
        _ => O,
    };
    match its_part {
        part::JOINING_NUMBER => N,
        part::PLACEHOLDER => GB,
        part::NON_JOINER => ZWNJ,
        part::NUMBER_JOINER => HN,
        part::STACKER => H,
        part::VIRAMA => H,
        part::REORDERING_KILLER => RK,
        part::PRECEDING_REPHA | part::PREFIXED => R,
        part::WITH_STACKER => CS,
        part::NUMBER | part::CONSONANT | part::HEAD | part::TONE_LETTER | part::VOWEL_LETTER => B,
        part::AVAGRAHA
        | part::BINDU
        | part::FINAL
        | part::MEDIAL
        | part::SUBJOINED
        | part::VOWEL
        | part::VOWEL_SIGN
            if is_letter =>
        {
            B
        }
        part::DEAD => B,
        part::FINAL | part::SUCCEEDING_REPHA => by_side(FAbv, FBlw, FPst, O),
        part::MODIFIER => match its_side {
            side::TOP => FMAbv,
            side::BOTTOM => FMBlw,
            _ => FMPst,
        },
        part::MEDIAL | part::INITIAL_POSTFIXED => match its_side {
            side::TOP => MAbv,
            side::BOTTOM | side::BOTTOM_LEFT | side::BOTTOM_RIGHT => MBlw,
            side::RIGHT => MPst,
            side::LEFT | side::TOP_BOTTOM_LEFT => MPre,
            _ => O,
        },
        part::NUKTA | part::GEMINATION | part::CONSONANT_KILLER => match its_side {
            side::TOP => CMAbv,
            _ => CMBlw,
        },
        part::SUBJOINED => SUB,
        part::PURE_KILLER | part::VOWEL | part::VOWEL_SIGN => match its_side {
            side::TOP | side::TOP_BOTTOM | side::TOP_BOTTOM_RIGHT | side::TOP_RIGHT => VAbv,
            side::BOTTOM | side::OVER | side::BOTTOM_RIGHT => VBlw,
            side::RIGHT => VPst,
            side::LEFT | side::TOP_LEFT | side::TOP_LEFT_RIGHT | side::LEFT_RIGHT => VPre,
            _ => O,
        },
        part::TONE | part::CANTILLATION | part::REGISTER | part::VISARGA | part::BINDU => {
            by_side(VMAbv, VMBlw, VMPst, VMPre)
        }
        _ => rest(c, &its),
    }
}
/// A sign of which no list says what it is to a syllable.
fn rest(c: char, its: &Sign) -> u8 {
    use other::*;
    let is_own = !matches!(
        &its.script.name(),
        b"Zyyy" | b"Zinh" | b"Zzzz" | b"Arab" | b"Syrc" | b"Latn" | b"Grek"
    );
    let is_letter =
        its.is_letter() || its.is_digit() || matches!(c as u32, 0xf00..=0xf06 | 0x1800 | 0x2d6f);
    if is_own
        && (is_letter
            || matches!(
                its.join,
                join::RIGHT | join::BOTH | join::CAUSES | join::LEFT | join::ALAPH | join::DALATH
            ))
    {
        return B;
    }
    if !crate::signs::is_unseen(c) && !crate::signs::is_chooser(c) {
        return O;
    }
    if its.is_mark() {
        CGJ
    } else {
        WJ
    }
}
