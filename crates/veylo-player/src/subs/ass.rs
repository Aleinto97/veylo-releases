//! SubStation Alpha / Advanced SubStation Alpha (`.ssa`/`.ass`) parsing.
//!
//! Events keep their timing, plain text and inline styling: bold, italic,
//! underline, primary colour and alpha (from `[V4+ Styles]` and `\b`/`\i`/
//! `\u`/`\c`/`\1c`/`\alpha`/`\1a`/`\r` overrides) and vertical
//! alignment (`\an`/`\a`, style `Alignment`, or the height of a `\pos`/
//! `\move` against `PlayResY`). Animation, fonts and vector drawings
//! (`{\p1}...{\p0}`) are dropped; drawing coordinates never reach the text.

use std::collections::HashMap;

use super::{
    normalize_newlines, packet_cue, parse_timestamp, tidy_lines, SpanBuilder, SpanStyle, StyledCue,
    StyledText,
};
use crate::{Result, SubtitleAlign, SubtitleCue, SubtitlePlacement};

/// Base look of an ASS style (`[V4+ Styles]` line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AssStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// `0xRRGGBBAA`; `None` for the usual opaque white, so players can apply
    /// their own default text colour.
    pub color_rgba: Option<u32>,
    pub align: SubtitleAlign,
    /// Numpad anchor of the style's `Alignment` (1..=9); 0 when not set,
    /// which reads as 2 (bottom centre).
    pub anchor: u8,
    /// `MarginL`, `MarginR`, `MarginV` of the style, in script pixels.
    pub margins: [u16; 3],
    /// `Fontsize` in hundredths of a script pixel (0: not said), and `ScaleY` in percent.
    pub size: u32,
    pub scale_y: u16,
    /// Style selects a symbol or subsetted/obfuscated embedded font that
    /// remaps ASCII codepoints to arbitrary glyphs (unreadable without libass).
    pub obfuscated_font: bool,
}

impl AssStyle {
    /// The size of the letters in script pixels, and how they are stretched, in percent.
    fn letters(self) -> [f64; 2] {
        let scale = if self.scale_y == 0 { 100 } else { self.scale_y };
        [f64::from(self.size) / 100.0, f64::from(scale)]
    }

    fn span_style(self) -> SpanStyle {
        SpanStyle {
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            color_rgba: self.color_rgba,
        }
    }
}

/// The styles of a script, by lower-cased name, and its script resolution.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssStyles {
    styles: HashMap<String, AssStyle>,
    /// `PlayResY` of the `[Script Info]` section (with the renderers'
    /// defaults when only `PlayResX` or neither is given). `None` without a
    /// `[Script Info]` section.
    play_res_y: Option<u32>,
    /// `PlayResX`, likewise (derived from `PlayResY` when absent).
    play_res_x: Option<u32>,
    /// `WrapStyle` of the script (0 by default): `\n` breaks the line only
    /// in style 2.
    wrap_style: u8,
    /// True when the ASS header carries font-subsetting markers (`assfonts`,
    /// `AssFontSubset`, `[Fonts]`, or an obfuscated subset style font name).
    subsetted_fonts: bool,
}

impl AssStyles {
    /// The named style; unknown names (and `*Default`) fall back to
    /// `Default`, then to a plain style.
    pub fn get(&self, name: &str) -> AssStyle {
        let name = name.trim().trim_start_matches('*');
        // Style names are short: lower-case into a stack buffer instead of
        // allocating a `String` for every event.
        let mut buf = [0u8; 64];
        let found = if name.len() <= buf.len() {
            let lower = &mut buf[..name.len()];
            lower.copy_from_slice(name.as_bytes());
            lower.make_ascii_lowercase();
            // ASCII lower-casing keeps valid UTF-8 valid.
            std::str::from_utf8(lower)
                .ok()
                .and_then(|n| self.styles.get(n))
        } else {
            self.styles.get(&name.to_ascii_lowercase())
        };
        found
            .or_else(|| self.styles.get("default"))
            .copied()
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.styles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// The script's vertical resolution, which `\pos` coordinates refer to.
    pub fn play_res_y(&self) -> Option<u32> {
        self.play_res_y
    }

    /// The script's horizontal resolution, which `\pos` x refers to.
    pub fn play_res_x(&self) -> Option<u32> {
        self.play_res_x
    }

    /// Whether a `\n` in event text is a hard line break (`WrapStyle: 2`);
    /// in the other styles it is a soft break, shown as a space.
    pub fn newline_breaks(&self) -> bool {
        self.wrap_style == 2
    }

    /// Whether the ASS header advertises font subsetting / obfuscated fonts.
    pub fn uses_subsetted_fonts(&self) -> bool {
        self.subsetted_fonts
    }
}

/// Whether an ASS script header (e.g. Matroska `CodecPrivate`) indicates
/// subsetted/obfuscated embedded fonts that cannot be rendered as plain text.
pub fn header_uses_subsetted_fonts(input: &str) -> bool {
    parse_ass_styles(input).uses_subsetted_fonts()
}

/// Parses the `[V4+ Styles]` (ASS) or `[V4 Styles]` (SSA) section of a
/// script or of a Matroska ASS track's codec private data.
pub fn parse_ass_styles(input: &str) -> AssStyles {
    parse_ass_styles_normalized(&normalize_newlines(input))
}

/// [`parse_ass_styles`] for text whose newlines are already normalised.
fn parse_ass_styles_normalized(text: &str) -> AssStyles {
    let mut section_legacy: Option<bool> = None;
    let mut format: Option<StyleFormat> = None;
    let mut out = AssStyles::default();
    let mut in_info = false;
    let mut saw_info = false;
    let (mut res_x, mut res_y): (Option<u32>, Option<u32>) = (None, None);
    for line in text.split('\n') {
        let line = line.trim();
        if line.starts_with('[') {
            if line.eq_ignore_ascii_case("[fonts]") {
                out.subsetted_fonts = true;
            }
            in_info = line.eq_ignore_ascii_case("[script info]");
            saw_info |= in_info;
            section_legacy = if line.eq_ignore_ascii_case("[v4+ styles]") {
                Some(false)
            } else if line.eq_ignore_ascii_case("[v4 styles]") {
                Some(true)
            } else {
                None
            };
            format = None;
            continue;
        }
        if line.starts_with(';') && is_subset_comment(line) {
            out.subsetted_fonts = true;
            continue;
        }
        if in_info {
            let positive = |v: &str| v.trim().parse::<u32>().ok().filter(|&n| n > 0);
            if let Some(v) = strip_prefix_ci(line, "PlayResY:") {
                res_y = positive(v);
            } else if let Some(v) = strip_prefix_ci(line, "PlayResX:") {
                res_x = positive(v);
            } else if let Some(v) = strip_prefix_ci(line, "WrapStyle:") {
                out.wrap_style = v.trim().parse().unwrap_or(0);
            } else if is_subset_comment(line) {
                out.subsetted_fonts = true;
            }
            continue;
        }
        let Some(legacy) = section_legacy else {
            continue;
        };
        if let Some(spec) = strip_prefix_ci(line, "Format:") {
            format = Some(StyleFormat::from_spec(spec));
        } else if let Some(body) = strip_prefix_ci(line, "Style:") {
            let f = format.unwrap_or(if legacy {
                StyleFormat::SSA_DEFAULT
            } else {
                StyleFormat::ASS_DEFAULT
            });
            let parts: Vec<&str> = body.split(',').map(str::trim).collect();
            let Some(name) = f.name.and_then(|i| parts.get(i)) else {
                continue;
            };
            let fontname = f.fontname.and_then(|i| parts.get(i)).copied().unwrap_or("");
            let obfuscated_font = is_obfuscated_font_name(fontname);
            if obfuscated_font {
                out.subsetted_fonts = true;
            }
            let flag = |i: Option<usize>| {
                i.and_then(|i| parts.get(i))
                    .and_then(|v| v.parse::<i32>().ok())
                    .is_some_and(|v| v != 0)
            };
            let color_rgba = f
                .primary
                .and_then(|i| parts.get(i))
                .and_then(|v| parse_ass_color(v))
                .filter(|&c| c != 0xFFFF_FFFF);
            let number = f
                .alignment
                .and_then(|i| parts.get(i))
                .and_then(|v| v.parse::<u32>().ok());
            let anchor = number
                .and_then(|n| {
                    if legacy {
                        legacy_anchor(n)
                    } else {
                        numpad_anchor(n)
                    }
                })
                .unwrap_or(0);
            let align = SubtitlePlacement::from_anchor(anchor).align();
            let margin = |i: Option<usize>| {
                i.and_then(|i| parts.get(i))
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(0)
            };
            let margins = [margin(f.margin_l), margin(f.margin_r), margin(f.margin_v)];
            let number = |i: Option<usize>| {
                i.and_then(|i| parts.get(i))
                    .and_then(|v| parse_bounded_f64(v, 0.0, 1000.0, false))
            };
            out.styles.insert(
                name.to_ascii_lowercase(),
                AssStyle {
                    bold: flag(f.bold),
                    italic: flag(f.italic),
                    underline: flag(f.underline),
                    color_rgba,
                    align,
                    anchor,
                    margins,
                    size: number(f.size).map_or(0, |v| (v * 100.0) as u32),
                    scale_y: number(f.scale_y).map_or(100, |v| v as u16),
                    obfuscated_font,
                },
            );
        }
    }
    if saw_info {
        // libass / VSFilter defaults for a missing PlayResY.
        let y = res_y.unwrap_or(match res_x {
            Some(1280) => 1024,
            Some(x) => (x * 3 / 4).max(1),
            None => 288,
        });
        out.play_res_y = Some(y);
        out.play_res_x = Some(res_x.unwrap_or_else(|| {
            if res_y.is_some() {
                (y * 4 / 3).max(1)
            } else {
                384
            }
        }));
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct StyleFormat {
    name: Option<usize>,
    fontname: Option<usize>,
    primary: Option<usize>,
    bold: Option<usize>,
    italic: Option<usize>,
    underline: Option<usize>,
    alignment: Option<usize>,
    margin_l: Option<usize>,
    margin_r: Option<usize>,
    margin_v: Option<usize>,
    size: Option<usize>,
    scale_y: Option<usize>,
}

impl StyleFormat {
    /// `Name, Fontname, Fontsize, PrimaryColour, SecondaryColour,
    /// OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ...,
    /// Alignment (18), ...`
    const ASS_DEFAULT: Self = Self {
        name: Some(0),
        fontname: Some(1),
        primary: Some(3),
        bold: Some(7),
        italic: Some(8),
        underline: Some(9),
        alignment: Some(18),
        margin_l: Some(19),
        margin_r: Some(20),
        margin_v: Some(21),
        size: Some(2),
        scale_y: Some(12),
    };
    /// `Name, Fontname, Fontsize, PrimaryColour, SecondaryColour,
    /// TertiaryColour, BackColour, Bold, Italic, BorderStyle, Outline,
    /// Shadow, Alignment (12), ...`
    const SSA_DEFAULT: Self = Self {
        name: Some(0),
        fontname: Some(1),
        primary: Some(3),
        bold: Some(7),
        italic: Some(8),
        underline: None,
        alignment: Some(12),
        margin_l: Some(13),
        margin_r: Some(14),
        margin_v: Some(15),
        size: Some(2),
        scale_y: None,
    };

    fn from_spec(spec: &str) -> Self {
        let names: Vec<String> = spec
            .split(',')
            .map(|f| f.trim().to_ascii_lowercase())
            .collect();
        let pos = |name: &str| names.iter().position(|f| f == name);
        Self {
            name: pos("name"),
            fontname: pos("fontname"),
            primary: pos("primarycolour").or(pos("primarycolor")),
            bold: pos("bold"),
            italic: pos("italic"),
            underline: pos("underline"),
            alignment: pos("alignment"),
            margin_l: pos("marginl"),
            margin_r: pos("marginr"),
            margin_v: pos("marginv"),
            size: pos("fontsize"),
            scale_y: pos("scaley"),
        }
    }
}

/// Parses the `[Events]` section of a whole ASS/SSA script.
///
/// `Format:` decides where `Start`, `End` and `Text` are (the ASS default
/// order is assumed until one is seen); `Text` keeps its commas. `Comment:`
/// lines, unreadable events and events with no visible text (drawings,
/// empty signs) are skipped. Cues are returned sorted by start time.
pub fn parse_ass_file(input: &str) -> Result<Vec<SubtitleCue>> {
    Ok(parse_ass_file_styled(input)?
        .into_iter()
        .map(|c| c.cue)
        .collect())
}

/// [`parse_ass_file`] keeping each event's styling (its style from
/// `[V4+ Styles]` plus inline overrides).
pub fn parse_ass_file_styled(input: &str) -> Result<Vec<StyledCue>> {
    let text = normalize_newlines(input);
    let styles = parse_ass_styles_normalized(&text);
    let mut in_events = false;
    let mut format = EventFormat::ASS_DEFAULT;
    let mut cues = Vec::new();
    for line in text.split('\n') {
        let line = line.trim();
        if line.starts_with('[') {
            in_events = line.eq_ignore_ascii_case("[events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(spec) = strip_prefix_ci(line, "Format:") {
            format = EventFormat::from_spec(spec).unwrap_or(EventFormat::ASS_DEFAULT);
        } else if let Some(body) = strip_prefix_ci(line, "Dialogue:") {
            let Some((start, end, style, raw, margins)) = format.split(body) else {
                continue;
            };
            if end > start {
                // One scan of the event gives both the styled runs and the
                // plain text.
                let (styled, text) = styled_ass_event(raw, &styles, styles.get(style));
                let styled = with_event_margins(styled, margins, &styles);
                if !text.is_empty() && !is_unreadable_ass_cue(&text, styles.subsetted_fonts) {
                    cues.push(styled.into_cue(start, end, text));
                }
            }
        }
    }
    // Stable: events with equal start keep script order.
    cues.sort_by(|a, b| a.cue.start_secs.total_cmp(&b.cue.start_secs));
    // Identical simultaneous events (layer copies drawing an outline or a
    // shadow) show once.
    let mut out: Vec<StyledCue> = Vec::with_capacity(cues.len());
    for cue in cues {
        let start = cue.cue.start_secs;
        let duplicate = out
            .iter()
            .rev()
            .take_while(|c| c.cue.start_secs == start)
            .any(|c| c.cue == cue.cue && c.align == cue.align && c.placement == cue.placement);
        if !duplicate {
            out.push(cue);
        }
    }
    Ok(out)
}

/// Turns ASS event text into plain text.
///
/// Drops `{...}` override blocks (`{\an8}`, `{\pos(x,y)}`, `{\fad(200,200)}`,
/// comments), turns `\N` and `\n` into line breaks and `\h` into a
/// non-breaking space (U+00A0), and drops the vector drawing commands between `{\p1}` (any non-zero
/// level) and `{\p0}`. Each line is trimmed and empty lines are dropped.
pub fn clean_ass_text(raw: &str) -> String {
    clean_ass_text_with(raw, true)
}

/// [`clean_ass_text`] where `\n` is a line break only when `newline_breaks`
/// (WrapStyle 2); otherwise it is the soft break libass shows as a space.
pub(crate) fn clean_ass_text_with(raw: &str, newline_breaks: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut drawing = false;
    // No `}` follows the last unclosed `{`: later braces need no search.
    let mut no_close = false;
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        match c {
            '{' => {
                let close = if no_close { None } else { rest.find('}') };
                if let Some(close) = close {
                    if let Some(level) = drawing_level(&rest[1..close]) {
                        drawing = level > 0;
                    }
                    rest = &rest[close + 1..];
                    continue;
                }
                no_close = true;
                // Unclosed brace: plain text.
                if !drawing {
                    out.push('{');
                }
            }
            '\\' => match rest[1..].chars().next() {
                Some(n @ ('N' | 'n')) => {
                    out.push(if n == 'N' || newline_breaks {
                        '\n'
                    } else {
                        ' '
                    });
                    rest = &rest[2..];
                    continue;
                }
                Some('h') => {
                    if !drawing {
                        out.push(HARD_SPACE);
                    }
                    rest = &rest[2..];
                    continue;
                }
                _ => {
                    if !drawing {
                        out.push('\\');
                    }
                }
            },
            _ => {
                if !drawing {
                    out.push(c);
                }
            }
        }
        rest = &rest[c.len_utf8()..];
    }
    tidy_lines(&out)
}

/// `\h`: a space lines never break at.
const HARD_SPACE: char = '\u{a0}';

/// Styled runs of ASS event text, starting from `base` (the event's style).
///
/// Follows [`clean_ass_text`] for the text and applies `\b`, `\i`, `\u`,
/// `\c`/`\1c`, `\alpha`/`\1a`, `\r[Style]`, `\an1..9` / `\a` overrides.
/// Without an alignment tag, a `\pos(x,y)` / `\move(x1,y1,...)` picks the
/// top, middle or bottom third from `y` against the script's `PlayResY`.
/// Other tags (`\fad`, `\t(...)`, `\clip`, fonts, borders) are ignored.
pub fn styled_ass_text(raw: &str, styles: &AssStyles, base: AssStyle) -> StyledText {
    scan_ass_event(raw, styles, base).0
}

/// An event's styled runs and its plain text (what [`clean_ass_text`]
/// returns) from a single scan of `raw`.
pub(crate) fn styled_ass_event(
    raw: &str,
    styles: &AssStyles,
    base: AssStyle,
) -> (StyledText, String) {
    let (styled, agrees) = scan_ass_event(raw, styles, base);
    let text = if agrees {
        let len = styled.spans.iter().map(|s| s.text.len()).sum();
        let mut text = String::with_capacity(len);
        for span in &styled.spans {
            text.push_str(&span.text);
        }
        text
    } else {
        clean_ass_text_with(raw, styles.newline_breaks())
    };
    (styled, text)
}

/// Scans `raw` once. The flag says the runs' text is exactly
/// [`clean_ass_text`]'s: the two differ only when the drawing mode (`\p`)
/// resolves differently, e.g. for a bare `{\p}` that ends drawing for the
/// styled scan but is ignored by the plain one.
fn scan_ass_event(raw: &str, styles: &AssStyles, base: AssStyle) -> (StyledText, bool) {
    let mut agrees = true;
    // The drawing flag `clean_ass_text` would hold.
    let mut clean_drawing = false;
    let mut b = SpanBuilder {
        style: base.span_style(),
        ..SpanBuilder::default()
    };
    let mut anchor = base.anchor;
    let mut align_set = false;
    let mut pos: Option<(f64, f64)> = None;
    let mut drawing = false;
    let mut obfuscated_font = base.obfuscated_font;
    // The size of the letters, and of the first one there is to see.
    let mut size = base.letters();
    let mut first_size = None;
    // No `}` follows the last unclosed `{`: later braces need no search.
    let mut no_close = false;
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        let hidden = drawing || obfuscated_font;
        match c {
            '{' => {
                let close = if no_close { None } else { rest.find('}') };
                if let Some(close) = close {
                    let mut ctx = OverrideCtx {
                        style: &mut b.style,
                        anchor: &mut anchor,
                        align_set: &mut align_set,
                        pos: &mut pos,
                        drawing: &mut drawing,
                        obfuscated_font: &mut obfuscated_font,
                        size: &mut size,
                        styles,
                        base,
                    };
                    apply_overrides(&rest[1..close], &mut ctx);
                    if let Some(level) = drawing_level(&rest[1..close]) {
                        clean_drawing = level > 0;
                    }
                    agrees &= clean_drawing == drawing;
                    rest = &rest[close + 1..];
                    continue;
                }
                no_close = true;
                if !hidden {
                    b.push('{');
                }
            }
            '\\' => match rest[1..].chars().next() {
                Some(n @ ('N' | 'n')) => {
                    if !obfuscated_font {
                        // `\n` is a soft break outside WrapStyle 2.
                        b.push(if n == 'N' || styles.newline_breaks() {
                            '\n'
                        } else {
                            ' '
                        });
                    }
                    rest = &rest[2..];
                    continue;
                }
                Some('h') => {
                    if !hidden {
                        b.push(HARD_SPACE);
                    }
                    rest = &rest[2..];
                    continue;
                }
                _ => {
                    if !hidden {
                        b.push('\\');
                    }
                }
            },
            _ => {
                if !hidden {
                    first_size.get_or_insert(size);
                    b.push(c);
                }
            }
        }
        rest = &rest[c.len_utf8()..];
    }
    let mut placement = SubtitlePlacement::from_anchor(anchor);
    let mut align = placement.align();
    if !align_set {
        if let (Some((_, y)), Some(res)) = (pos, styles.play_res_y()) {
            align = position_align(y, res);
        }
    }
    // Script pixels to frame fractions (libass' 384x288 without a header).
    let res_x = f64::from(styles.play_res_x().unwrap_or(384));
    let res_y = f64::from(styles.play_res_y().unwrap_or(288));
    let fraction = |v: f64, res: f64| (v / res).clamp(0.0, 1.0) as f32;
    placement.position = pos.map(|(x, y)| [fraction(x, res_x), fraction(y, res_y)]);
    // (Dialogue is as large as the viewer likes it, a sign as large as what it lies on.)
    let [letters, scale] = first_size.unwrap_or(size);
    let share = letters * scale / 100.0 / res_y;
    placement.size = (pos.is_some() && share > 0.0).then_some(share.min(1.0) as f32);
    placement.margin_l = fraction(f64::from(base.margins[0]), res_x);
    placement.margin_r = fraction(f64::from(base.margins[1]), res_x);
    placement.margin_v = fraction(f64::from(base.margins[2]), res_y);
    (
        StyledText {
            spans: b.finish(),
            align,
            placement,
        },
        agrees,
    )
}

/// Applies an event's own `MarginL/R/V` (0 keeps the style's) to a scanned
/// event.
fn with_event_margins(mut text: StyledText, margins: [u32; 3], styles: &AssStyles) -> StyledText {
    let res_x = f64::from(styles.play_res_x().unwrap_or(384));
    let res_y = f64::from(styles.play_res_y().unwrap_or(288));
    let fraction = |v: u32, res: f64| (f64::from(v) / res).clamp(0.0, 1.0) as f32;
    if margins[0] > 0 {
        text.placement.margin_l = fraction(margins[0], res_x);
    }
    if margins[1] > 0 {
        text.placement.margin_r = fraction(margins[1], res_x);
    }
    if margins[2] > 0 {
        text.placement.margin_v = fraction(margins[2], res_y);
    }
    text
}

/// The screen third holding `y` of a `play_res_y`-high script.
fn position_align(y: f64, play_res_y: u32) -> SubtitleAlign {
    let fraction = y / f64::from(play_res_y);
    if fraction < 1.0 / 3.0 {
        SubtitleAlign::Top
    } else if fraction <= 2.0 / 3.0 {
        SubtitleAlign::Middle
    } else {
        SubtitleAlign::Bottom
    }
}

struct OverrideCtx<'a> {
    style: &'a mut SpanStyle,
    anchor: &'a mut u8,
    /// ASS uses the first alignment tag of a line.
    align_set: &'a mut bool,
    /// `(x, y)` of the first `\pos` / `\move` of the line.
    pos: &'a mut Option<(f64, f64)>,
    drawing: &'a mut bool,
    obfuscated_font: &'a mut bool,
    /// See [`AssStyle::letters`].
    size: &'a mut [f64; 2],
    styles: &'a AssStyles,
    base: AssStyle,
}

/// Explicit position parsed from an ASS `\pos(x,y)` or
/// `\move(x1,y1,x2,y2[,t1,t2])` override tag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AssPosition {
    /// Fixed `\pos(x, y)`.
    Fixed { x: f64, y: f64 },
    /// Animated `\move(x1, y1, x2, y2[, t1, t2])`, with optional start/end
    /// times in milliseconds.
    Move {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        t1_ms: Option<i64>,
        t2_ms: Option<i64>,
    },
}

impl AssPosition {
    /// Starting coordinates `(x, y)`.
    pub fn start(self) -> (f64, f64) {
        match self {
            Self::Fixed { x, y } => (x, y),
            Self::Move { x1, y1, .. } => (x1, y1),
        }
    }

    /// Starting vertical coordinate (`y` for `\pos`, `y1` for `\move`).
    pub fn start_y(self) -> f64 {
        self.start().1
    }
}

/// Extra ASS override attributes parsed from an event's `{...}` blocks.
/// Kept separate from [`StyledText`] so the existing cue/span API stays intact.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssOverrides {
    /// First valid `\pos(x,y)` or `\move(...)` in the event.
    pub position: Option<AssPosition>,
    /// Last explicit `\fs<size>` (positive, bounded).
    pub font_size: Option<f64>,
    /// Last explicit `\fn<name>` (empty reset clears to `None`).
    pub font_name: Option<String>,
    /// Last explicit `\bord<width>` (non-negative, bounded).
    pub border: Option<f64>,
    /// Last explicit `\shad<depth>` (non-negative, bounded).
    pub shadow: Option<f64>,
    /// Last explicit `\3c` / `\3a` outline colour as `0xRRGGBBAA`.
    pub outline_color_rgba: Option<u32>,
}

/// Scans `{...}` override blocks in `raw` and extracts positioning
/// (`\pos`, `\move`), font (`\fs`, `\fn`), outline/shadow (`\bord`, `\shad`),
/// and outline colour (`\3c`, `\3a`) tags. Malformed or truncated tags are
/// ignored safely.
pub fn parse_ass_overrides(raw: &str) -> AssOverrides {
    let mut out = AssOverrides::default();
    let mut rest = raw;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            break;
        };
        for_each_tag(&after_open[..close], |tag| {
            if let Some(pos) = parse_ass_position(tag) {
                if out.position.is_none() {
                    out.position = Some(pos);
                }
            } else if is_karaoke_tag(tag) {
                // Karaoke timing tags carry no visual override attribute.
            } else if let Some(v) = tag.strip_prefix("fs") {
                out.font_size = if v.trim().is_empty() {
                    None
                } else {
                    parse_bounded_f64(v, 0.0, 1000.0, false).or(out.font_size)
                };
            } else if let Some(name) = tag.strip_prefix("fn") {
                let name = name.trim();
                if name.is_empty() {
                    out.font_name = None;
                } else if name.len() <= 128 {
                    out.font_name = Some(name.to_owned());
                }
            } else if let Some(v) = tag.strip_prefix("bord") {
                out.border = if v.trim().is_empty() {
                    None
                } else {
                    parse_bounded_f64(v, 0.0, 1000.0, true).or(out.border)
                };
            } else if let Some(v) = tag.strip_prefix("shad") {
                out.shadow = if v.trim().is_empty() {
                    None
                } else {
                    parse_bounded_f64(v, 0.0, 1000.0, true).or(out.shadow)
                };
            } else if let Some(value) = tag.strip_prefix("3c") {
                if value.trim().is_empty() {
                    out.outline_color_rgba = None;
                } else if value.trim_start().starts_with(['&', 'H', 'h']) {
                    if let Some(c) = parse_ass_color(value) {
                        let alpha = out.outline_color_rgba.map_or(0xFF, |prev| prev & 0xFF);
                        out.outline_color_rgba = Some((c & 0xFFFF_FF00) | alpha);
                    }
                }
            } else if let Some(value) = tag.strip_prefix("3a") {
                if value.trim().is_empty() {
                    if let Some(prev) = out.outline_color_rgba {
                        out.outline_color_rgba = Some((prev & 0xFFFF_FF00) | 0xFF);
                    }
                } else if let Some(aa) = parse_ass_alpha(value) {
                    let rgb = out.outline_color_rgba.unwrap_or(0) & 0xFFFF_FF00;
                    out.outline_color_rgba = Some(rgb | (255 - aa));
                }
            } else if tag.starts_with('r') {
                out.font_size = None;
                out.font_name = None;
                out.border = None;
                out.shadow = None;
                out.outline_color_rgba = None;
            }
        });
        rest = &after_open[close + 1..];
    }
    out
}

/// Parses a `\pos(x,y)` or `\move(x1,y1,x2,y2[,t1,t2])` override tag (with or
/// without its leading `\`). Returns `None` for malformed, truncated, or
/// non-finite values.
pub fn parse_ass_position(tag: &str) -> Option<AssPosition> {
    let tag = tag.trim();
    let tag = tag.strip_prefix('\\').unwrap_or(tag);
    if let Some(rest) = tag.strip_prefix("pos(") {
        let close = rest.find(')')?;
        let mut it = rest[..close].split(',').map(str::trim);
        let x = parse_finite_f64(it.next()?)?;
        let y = parse_finite_f64(it.next()?)?;
        if it.next().is_some() {
            return None;
        }
        return Some(AssPosition::Fixed { x, y });
    }
    if let Some(rest) = tag.strip_prefix("move(") {
        let close = rest.find(')')?;
        let parts: Vec<&str> = rest[..close].split(',').map(str::trim).collect();
        if parts.len() != 4 && parts.len() != 6 {
            return None;
        }
        let x1 = parse_finite_f64(parts[0])?;
        let y1 = parse_finite_f64(parts[1])?;
        let x2 = parse_finite_f64(parts[2])?;
        let y2 = parse_finite_f64(parts[3])?;
        let (t1_ms, t2_ms) = if parts.len() == 6 {
            (
                Some(parse_bounded_ms(parts[4])?),
                Some(parse_bounded_ms(parts[5])?),
            )
        } else {
            (None, None)
        };
        return Some(AssPosition::Move {
            x1,
            y1,
            x2,
            y2,
            t1_ms,
            t2_ms,
        });
    }
    None
}

fn parse_finite_f64(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    let v = s.parse::<f64>().ok()?;
    (v.is_finite() && v.abs() <= 1_000_000.0).then_some(v)
}

fn parse_bounded_f64(s: &str, min: f64, max: f64, inclusive_min: bool) -> Option<f64> {
    let v = parse_finite_f64(s)?;
    let above_min = if inclusive_min { v >= min } else { v > min };
    (above_min && v <= max).then_some(v)
}

fn parse_bounded_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() || s.len() > 16 {
        return None;
    }
    let v = s.parse::<i64>().ok()?;
    (v.abs() <= 86_400_000_000).then_some(v)
}

/// Whether `tag` (without its leading `\`) is a karaoke timing override
/// (`\k`, `\kf`, `\ko`, `\K` followed by an optional non-negative integer).
fn is_karaoke_tag(tag: &str) -> bool {
    let rest = if let Some(r) = tag.strip_prefix("kf") {
        r
    } else if let Some(r) = tag.strip_prefix("ko") {
        r
    } else if let Some(r) = tag.strip_prefix(['k', 'K']) {
        r
    } else {
        return false;
    };
    rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit())
}

/// Applies the tags of one `{...}` block. Tags run from `\` to the next `\`
/// outside parentheses, so `\t(\c&HFF&)` animations are skipped whole.
fn apply_overrides(block: &str, ctx: &mut OverrideCtx<'_>) {
    for_each_tag(block, |tag| apply_tag(tag, ctx));
}

fn for_each_tag(block: &str, mut f: impl FnMut(&str)) {
    let mut rest = block;
    while let Some(i) = rest.find('\\') {
        rest = &rest[i + 1..];
        let mut depth = 0u32;
        let mut end = rest.len();
        for (j, c) in rest.char_indices() {
            match c {
                '(' => depth = depth.saturating_add(1),
                ')' => depth = depth.saturating_sub(1),
                '\\' if depth == 0 => {
                    end = j;
                    break;
                }
                _ => {}
            }
        }
        f(rest[..end].trim());
        rest = &rest[end..];
    }
}

fn apply_tag(tag: &str, ctx: &mut OverrideCtx<'_>) {
    let digits = |s: &str| -> Option<Option<u32>> {
        if s.is_empty() {
            Some(None)
        } else if s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse().ok().map(Some)
        } else {
            None
        }
    };
    if let Some(pos) = parse_ass_position(tag) {
        if ctx.pos.is_none() {
            *ctx.pos = Some(pos.start());
        }
    } else if is_karaoke_tag(tag) {
        // Timing-only karaoke tags never affect plain/styled text.
    } else if let Some(value) = tag.strip_prefix("alpha").or_else(|| tag.strip_prefix("1a")) {
        // `&HAA&`: 00 opaque, FF invisible. Empty: back to the style's.
        let alpha = if value.trim().is_empty() {
            ctx.base.color_rgba.map_or(0xFF, |c| c & 0xFF)
        } else {
            let Some(aa) = parse_ass_alpha(value) else {
                return;
            };
            255 - aa
        };
        let rgb = ctx.style.color_rgba.unwrap_or(0xFFFF_FFFF) & 0xFFFF_FF00;
        ctx.style.color_rgba = Some(rgb | alpha).filter(|&c| c != 0xFFFF_FFFF);
    } else if let Some(v) = tag.strip_prefix("an").and_then(digits) {
        if let Some(a) = v.and_then(numpad_anchor) {
            if !*ctx.align_set {
                *ctx.anchor = a;
                *ctx.align_set = true;
            }
        }
    } else if let Some(v) = tag.strip_prefix('a').and_then(digits) {
        if let Some(a) = v.and_then(legacy_anchor) {
            if !*ctx.align_set {
                *ctx.anchor = a;
                *ctx.align_set = true;
            }
        }
    } else if let Some(v) = tag.strip_prefix('b').and_then(digits) {
        // `\b1`, `\b0`, or a font weight (`\b700`).
        ctx.style.bold = v.map_or(ctx.base.bold, |w| w == 1 || w >= 600);
    } else if let Some(v) = tag.strip_prefix('i').and_then(digits) {
        ctx.style.italic = v.map_or(ctx.base.italic, |n| n != 0);
    } else if let Some(v) = tag.strip_prefix('u').and_then(digits) {
        ctx.style.underline = v.map_or(ctx.base.underline, |n| n != 0);
    } else if let Some(v) = tag.strip_prefix('p').and_then(digits) {
        *ctx.drawing = v.unwrap_or(0) > 0;
    } else if let Some(value) = tag.strip_prefix("1c").or_else(|| tag.strip_prefix('c')) {
        if value.is_empty() {
            ctx.style.color_rgba = ctx.base.color_rgba;
        } else if value.starts_with(['&', 'H', 'h']) {
            if let Some(c) = parse_ass_color(value) {
                // `\c` sets the colour only; the current alpha stays.
                let alpha = ctx.style.color_rgba.map_or(0xFF, |c| c & 0xFF);
                ctx.style.color_rgba = Some((c & 0xFFFF_FF00) | alpha);
            }
        }
    } else if let Some(name) = tag.strip_prefix("fn") {
        let name = name.trim();
        *ctx.obfuscated_font = if name.is_empty() {
            ctx.base.obfuscated_font
        } else {
            is_obfuscated_font_name(name)
        };
    } else if let Some(name) = tag.strip_prefix('r') {
        let style = if name.trim().is_empty() {
            ctx.base
        } else {
            ctx.styles.get(name)
        };
        *ctx.style = style.span_style();
        *ctx.obfuscated_font = style.obfuscated_font;
        *ctx.size = style.letters();
    } else if let Some(v) = tag.strip_prefix("fscy") {
        ctx.size[1] = match v.trim().is_empty() {
            true => ctx.base.letters()[1],
            false => parse_bounded_f64(v, 0.0, 1000.0, false).unwrap_or(ctx.size[1]),
        };
    } else if let Some(v) = tag.strip_prefix("fs").map(str::trim) {
        // (`\fsp` and `\fscx` are no sizes. With a sign it is so many tenths more or less.)
        let more = v.starts_with(['+', '-']);
        ctx.size[0] = match parse_finite_f64(v) {
            _ if v.is_empty() => ctx.base.letters()[0],
            Some(v) if more => (ctx.size[0] * (1.0 + v / 10.0)).clamp(0.0, 1000.0),
            Some(v) if v > 0.0 && v <= 1000.0 => v,
            _ => ctx.size[0],
        };
    }
}

/// `&HBBGGRR&` or `&HAABBGGRR&` (ASS alpha: `00` opaque) as `0xRRGGBBAA`.
/// Decimal values (some old SSA scripts) are accepted too.
pub fn parse_ass_color(value: &str) -> Option<u32> {
    let v = value.trim().trim_end_matches('&');
    let v = v.strip_prefix('&').unwrap_or(v);
    let n = if let Some(hex) = v.strip_prefix(['H', 'h']) {
        if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else {
        v.parse::<i64>().ok().map(|n| n as u32)?
    };
    let (r, g, b, a) = (n & 0xFF, (n >> 8) & 0xFF, (n >> 16) & 0xFF, n >> 24);
    Some(r << 24 | g << 16 | b << 8 | (255 - a))
}

/// An `\alpha` / `\1a` value (`&HAA&`, `&HAA`, `HAA`) as the ASS alpha
/// byte (`00` opaque).
fn parse_ass_alpha(value: &str) -> Option<u32> {
    let v = value.trim().trim_end_matches('&');
    let v = v.strip_prefix('&').unwrap_or(v);
    let hex = v.strip_prefix(['H', 'h']).unwrap_or(v);
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Longer values (some tools write `&H000000FF&`): the low byte counts.
    Some(u32::from_str_radix(hex, 16).ok()? & 0xFF)
}

/// `\an` / ASS numpad alignment as an anchor (1..=9).
pub(crate) fn numpad_anchor(n: u32) -> Option<u8> {
    (1..=9).contains(&n).then_some(n as u8)
}

/// `\a` / SSA alignment as a numpad anchor: 1-3 bottom, 5-7 top (left to
/// right), 9-11 middle.
pub(crate) fn legacy_anchor(n: u32) -> Option<u8> {
    match n {
        1..=3 => Some(n as u8),
        5..=7 => Some(n as u8 + 2),
        9..=11 => Some(n as u8 - 5),
        _ => None,
    }
}

/// Decodes a Matroska `S_TEXT/ASS` / `S_TEXT/SSA` block:
/// `ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text`, timed by
/// the block. A full `Dialogue:` line (written by some muxers) is accepted
/// too. Returns `None` when the event has no visible text.
pub fn parse_mkv_ass_packet(data: &[u8], pts_secs: f64, duration_secs: f64) -> Option<SubtitleCue> {
    parse_mkv_ass_packet_styled(data, pts_secs, duration_secs, None).map(|c| c.cue)
}

/// [`parse_mkv_ass_packet`] keeping styling; `styles` come from the track's
/// codec private data.
pub fn parse_mkv_ass_packet_styled(
    data: &[u8],
    pts_secs: f64,
    duration_secs: f64,
    styles: Option<&AssStyles>,
) -> Option<StyledCue> {
    let line = String::from_utf8_lossy(data);
    let line = line.trim_start_matches('\u{feff}').trim();
    let (style, raw, margins) = match strip_prefix_ci(line, "Dialogue:") {
        Some(body) => {
            let (_, _, style, raw, margins) = EventFormat::ASS_DEFAULT.split(body)?;
            (style, raw, margins)
        }
        None => {
            // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV,
            // Effect, Text.
            let mut parts = line.splitn(9, ',');
            let style = parts.nth(2)?;
            let _name = parts.next();
            let mut margins = [0u32; 3];
            for m in &mut margins {
                *m = parts.next()?.trim().parse().unwrap_or(0);
            }
            (style, parts.nth(1)?, margins)
        }
    };
    let empty = AssStyles::default();
    let styles = styles.unwrap_or(&empty);
    let (styled, text) = styled_ass_event(raw, styles, styles.get(style));
    let styled = with_event_margins(styled, margins, styles);
    if is_unreadable_ass_cue(&text, styles.subsetted_fonts) {
        return None;
    }
    let cue = packet_cue(pts_secs, duration_secs, text)?;
    Some(styled.into_cue(cue.start_secs, cue.end_secs, cue.text))
}

/// Comment or info line added by ASS font-subsetting tools (`assfonts`,
/// `AssFontSubset`, `subfont`).
fn is_subset_comment(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("assfonts")
        || lower.contains("assfontsubset")
        || lower.contains("font subset")
        || lower.contains("fontsubset")
        || lower.contains("subsetted by")
}

/// Whether an ASS font name identifies a symbol font or a subsetted/obfuscated
/// embedded font (e.g. `Fnt_7X9aBcDe`, `8K2m9P1q`, `Wingdings`).
fn is_obfuscated_font_name(name: &str) -> bool {
    let n = name.trim().trim_start_matches('@');
    if n.is_empty() {
        return false;
    }
    let lower = n.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "wingdings"
            | "wingdings 2"
            | "wingdings 3"
            | "webdings"
            | "symbol"
            | "marlett"
            | "zapfdingbats"
            | "mt extra"
    ) {
        return true;
    }
    if lower.starts_with("fnt_") || lower.ends_with("_subset") || lower.contains("subset") {
        return true;
    }
    // Random 6..=12-char alphanumeric subset IDs (e.g. `8K2m9P1q`, `A3F9B2C1`).
    if (6..=12).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric()) {
        let digits = n.bytes().filter(|b| b.is_ascii_digit()).count();
        let uppers = n.bytes().filter(|b| b.is_ascii_uppercase()).count();
        let lowers = n.bytes().filter(|b| b.is_ascii_lowercase()).count();
        let hex_only = n.bytes().all(|b| b.is_ascii_hexdigit());
        if n.len() == 8 && hex_only && digits >= 2 && (uppers + lowers) >= 2 {
            return true;
        }
        if digits >= 2 && uppers >= 2 && lowers >= 2 {
            return true;
        }
    }
    false
}

/// Drops ASS cues whose text is font-remapped ASCII gibberish (produced by
/// `AssFontSubset` / `assfonts` when rendered without `libass` and MKV font
/// attachments).
fn is_unreadable_ass_cue(text: &str, subsetted_header: bool) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return true;
    }
    if lines
        .iter()
        .all(|l| is_obfuscated_glyph_line(l, subsetted_header))
    {
        return true;
    }
    // Subsetted tracks also emit lone single-letter positioned glyph fragments
    // (`q`, `h`, `u`); keep normal dialogue words like `I` or `a`.
    if subsetted_header && lines.len() == 1 {
        let b = lines[0].as_bytes();
        if b.len() == 1 && b[0].is_ascii_lowercase() && b[0] != b'a' {
            return true;
        }
    }
    false
}

/// Detects one spaceless pure-ASCII line of font-subsetted glyph remapping
/// (e.g. `v:CgCr2:d3T0D!`, `.'XPgDKtGwP.:!`, `NsNr32kkIvNNBo`). `cut`: the
/// track says that its fonts are.
fn is_obfuscated_glyph_line(line: &str, cut: bool) -> bool {
    if line.len() < 8 || !line.is_ascii() {
        return false;
    }
    if line.contains(' ') || line.contains('\t') {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
        return false;
    }
    let bytes = line.as_bytes();
    let mut has_upper = false;
    let mut has_lower = false;
    let mut has_digit = false;
    let mut weird_punct = 0usize;
    let mut case_flips = 0usize;
    let mut lower_to_upper = 0usize;
    let mut digit_letter_flips = 0usize;
    let mut prev_letter: Option<bool> = None; // Some(true)=upper, Some(false)=lower
    let mut prev_digit: Option<bool> = None;
    // How a shouted or trailing-off word ends (`Dottore...`, `Davvero?!?"`)
    // is ordinary punctuation.
    let word_end = line.trim_end_matches(['.', '!', '?', '"', '\'', ',']).len();
    let sentence_mark = |at: usize| matches!(bytes.get(at), Some(b'.' | b'!' | b'?'));

    for (i, &b) in bytes.iter().enumerate() {
        let is_u = b.is_ascii_uppercase();
        let is_l = b.is_ascii_lowercase();
        let is_d = b.is_ascii_digit();
        has_upper |= is_u;
        has_lower |= is_l;
        has_digit |= is_d;

        if is_u || is_l {
            if let Some(was_u) = prev_letter {
                if was_u != is_u {
                    // Ignore initial Capital -> lowercase at word start (`Hello`).
                    if !(i == 1 && was_u && is_l) {
                        case_flips += 1;
                    }
                    if !was_u && is_u {
                        lower_to_upper += 1;
                    }
                }
            }
            prev_letter = Some(is_u);
            if prev_digit == Some(true) {
                digit_letter_flips += 1;
            }
            prev_digit = Some(false);
        } else if is_d {
            if prev_digit == Some(false) {
                digit_letter_flips += 1;
            }
            prev_digit = Some(true);
            prev_letter = None;
        } else {
            prev_letter = None;
            prev_digit = None;
            // Internal punctuation (not normal contractions/hyphens or numeric `12:30` / `3.14`).
            let is_mid = i > 0 && i + 1 < bytes.len() && i < word_end;
            // Inside the line too: `No...Aspetta`, `Cosa?!Dai`.
            let repeated =
                sentence_mark(i) && (sentence_mark(i + 1) || (i > 0 && sentence_mark(i - 1)));
            let between_digits =
                is_mid && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit();
            let weird_apos = is_mid
                && b == b'\''
                && (bytes[i - 1].is_ascii_digit() || bytes[i + 1].is_ascii_digit());
            if (is_mid
                && matches!(b, b'!' | b'?' | b';' | b':' | b'"' | b',' | b'.')
                && !between_digits
                && !repeated)
                || weird_apos
            {
                weird_punct += 1;
            }
        }
    }

    let classes = usize::from(has_upper) + usize::from(has_lower) + usize::from(has_digit);
    // 2+ internal weird punctuation marks mixed with upper+lower case, no spaces. Real lines have
    // them too ("No,no,no!", "J.J.Abrams"), but between words.
    let words = || {
        line.split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
    };
    let odd = || digit_letter_flips >= 2 || line.contains(';') || !words().all(is_spelt);
    if weird_punct >= 2 && has_upper && has_lower && (cut || odd()) {
        return true;
    }
    // 1+ internal weird punctuation mark mixed with upper+lower+digit and >= 4 flips.
    if weird_punct >= 1 && classes == 3 && (case_flips + digit_letter_flips) >= 4 {
        return true;
    }
    // Pure alphanumeric obfuscation: length >= 10, upper+lower+digit, and chaotic flips.
    if line.len() >= 10
        && classes == 3
        && (case_flips + digit_letter_flips) >= 5
        && (lower_to_upper >= 3 || digit_letter_flips >= 3)
    {
        return true;
    }
    false
}

/// Whether capitals stand where they do in a word: "no", "No", "NO", "McCoy", "iPhone".
fn is_spelt(word: &str) -> bool {
    let caps = word.bytes().filter(u8::is_ascii_uppercase).count();
    let inner = word.bytes().skip(1).rposition(|b| b.is_ascii_uppercase());
    match inner {
        None => true,
        Some(_) if caps == word.len() => true,
        // One capital inside, between small letters.
        Some(i) => {
            let one = word.bytes().skip(1).filter(u8::is_ascii_uppercase).count() == 1;
            let after = word.len() - (i + 2);
            one && after >= 2 && (i > 0 || word.as_bytes()[0].is_ascii_lowercase())
        }
    }
}

/// Field positions of `Dialogue:` lines, from the `[Events]` `Format:` line.
#[derive(Debug, Clone, Copy)]
struct EventFormat {
    fields: usize,
    start: usize,
    end: usize,
    style: Option<usize>,
    text: usize,
    margins: [Option<usize>; 3],
}

impl EventFormat {
    /// `Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text`
    /// (SSA's `Marked` takes the place of `Layer`).
    const ASS_DEFAULT: Self = Self {
        fields: 10,
        start: 1,
        end: 2,
        style: Some(3),
        text: 9,
        margins: [Some(5), Some(6), Some(7)],
    };

    fn from_spec(spec: &str) -> Option<Self> {
        let names: Vec<String> = spec
            .split(',')
            .map(|f| f.trim().to_ascii_lowercase())
            .collect();
        let pos = |name: &str| names.iter().position(|f| f == name);
        Some(Self {
            fields: names.len(),
            start: pos("start")?,
            end: pos("end")?,
            style: pos("style"),
            text: pos("text")?,
            margins: [pos("marginl"), pos("marginr"), pos("marginv")],
        })
    }

    /// Start, end, style name, raw text and event margins (0 when absent)
    /// of a `Dialogue:` body. `Text` is the last field in valid scripts, so
    /// it keeps any commas.
    fn split(self, body: &str) -> Option<(f64, f64, &str, &str, [u32; 3])> {
        let (mut start, mut end, mut style, mut text) = (None, None, "", None);
        let mut margins = [0u32; 3];
        for (i, part) in body.splitn(self.fields, ',').enumerate() {
            if i == self.start {
                start = Some(part);
            }
            if i == self.end {
                end = Some(part);
            }
            if Some(i) == self.style {
                style = part;
            }
            if i == self.text {
                text = Some(part);
            }
            for (m, at) in margins.iter_mut().zip(self.margins) {
                if Some(i) == at {
                    *m = part.trim().parse().unwrap_or(0);
                }
            }
        }
        let start = parse_timestamp(start?)?;
        let end = parse_timestamp(end?)?;
        Some((start, end, style, text?, margins))
    }
}

/// The last `\p<level>` in an override block, if any (`\pos`/`\pbo` are
/// other tags).
fn drawing_level(block: &str) -> Option<u32> {
    let mut level = None;
    let mut rest = block;
    while let Some(i) = rest.find("\\p") {
        let after = &rest[i + 2..];
        let digits_end = after
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after.len());
        if digits_end > 0 {
            level = after[..digits_end].parse().ok();
        }
        rest = after;
    }
    level
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SubtitleSpan;

    fn span(text: &str) -> SubtitleSpan {
        SubtitleSpan {
            text: text.into(),
            ..SubtitleSpan::default()
        }
    }

    fn styled(raw: &str) -> StyledText {
        styled_ass_text(raw, &AssStyles::default(), AssStyle::default())
    }

    #[test]
    fn inline_bold_italic_underline_and_colour() {
        let t = styled("{\\b1}Bold{\\b0} {\\i1}it{\\i0} {\\u1}u{\\u0} {\\c&H0000FF&}red{\\c} {\\1c&HFF0000&}blue");
        assert_eq!(t.text(), "Bold it u red blue");
        assert_eq!(
            t.spans,
            vec![
                SubtitleSpan {
                    bold: true,
                    ..span("Bold")
                },
                span(" "),
                SubtitleSpan {
                    italic: true,
                    ..span("it")
                },
                span(" "),
                SubtitleSpan {
                    underline: true,
                    ..span("u")
                },
                span(" "),
                SubtitleSpan {
                    color_rgba: Some(0xFF00_00FF),
                    ..span("red")
                },
                span(" "),
                SubtitleSpan {
                    color_rgba: Some(0x0000_FFFF),
                    ..span("blue")
                },
            ]
        );
        assert_eq!(t.align, SubtitleAlign::Bottom);
    }

    #[test]
    fn alignment_tags() {
        assert_eq!(styled("{\\an8}Top").align, SubtitleAlign::Top);
        assert_eq!(styled("{\\an7}Top").align, SubtitleAlign::Top);
        assert_eq!(styled("{\\an5}Mid").align, SubtitleAlign::Middle);
        assert_eq!(styled("{\\an2}Low").align, SubtitleAlign::Bottom);
        assert_eq!(styled("{\\a6}Legacy top").align, SubtitleAlign::Top);
        assert_eq!(styled("{\\a10}Legacy mid").align, SubtitleAlign::Middle);
        // First alignment tag wins.
        assert_eq!(styled("{\\an8}A{\\an2}B").align, SubtitleAlign::Top);
    }

    #[test]
    fn ignores_animation_position_and_drawings() {
        let t = styled("{\\pos(10,20)\\move(1,2,3,4)\\fad(200,200)\\t(\\c&H0000FF&\\b1)\\blur2\\bord3}Plain\\N{\\p1}m 0 0 l 1 1{\\p0}{\\i1}next");
        assert_eq!(t.text(), "Plain\nnext");
        assert_eq!(
            t.spans,
            vec![
                span("Plain\n"),
                SubtitleSpan {
                    italic: true,
                    ..span("next")
                }
            ]
        );
    }

    #[test]
    fn colour_values() {
        assert_eq!(parse_ass_color("&H00FFFFFF"), Some(0xFFFF_FFFF));
        assert_eq!(parse_ass_color("&H80FF8000&"), Some(0x0080_FF7F));
        assert_eq!(parse_ass_color("&H00FF&"), Some(0xFF00_00FF));
        assert_eq!(parse_ass_color("255"), Some(0xFF00_00FF));
        assert_eq!(parse_ass_color("&Hxyz&"), None);
    }

    #[test]
    fn styles_section_sets_base_and_reset() {
        let script = "[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
Style: Sign,Arial,20,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n\
\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,Yellow {\\rDefault}plain\n\
Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,Normal\n";
        let cues = parse_ass_file_styled(script).unwrap();
        assert_eq!(cues[0].cue.text, "Yellow plain");
        assert_eq!(cues[0].align, SubtitleAlign::Top);
        assert_eq!(
            cues[0].spans,
            vec![
                SubtitleSpan {
                    bold: true,
                    color_rgba: Some(0xFFFF_00FF),
                    ..span("Yellow ")
                },
                span("plain")
            ]
        );
        // Unstyled event: no spans, bottom.
        assert!(cues[1].spans.is_empty());
        assert_eq!(cues[1].align, SubtitleAlign::Bottom);

        let styles = parse_ass_styles(script);
        assert_eq!(styles.len(), 2);
        let cue =
            parse_mkv_ass_packet_styled(b"1,0,Sign,,0,0,0,,{\\i1}Hi", 1.0, 1.0, Some(&styles))
                .unwrap();
        assert_eq!(cue.align, SubtitleAlign::Top);
        assert!(cue.spans[0].bold && cue.spans[0].italic);
    }

    #[test]
    fn styled_text_matches_plain_text() {
        for raw in [
            "{\\an8\\fad(200,200)}Hello,\\Nworld{\\i1}!{\\i0}",
            "  {\\b1} lead \\N  \\N trail {\\b0}  ",
            "{comment}Plain {unclosed",
            "C:\\path",
            "a\\hb",
        ] {
            assert_eq!(styled(raw).text(), clean_ass_text(raw), "{raw}");
        }
    }

    fn script_with(info: &str, events: &[&str]) -> String {
        let mut s = format!("[Script Info]\n{info}\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
        for e in events {
            s.push_str("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,");
            s.push_str(e);
            s.push('\n');
        }
        s
    }

    #[test]
    fn vector_drawings_never_leak_coordinates() {
        let raws = [
            "{\\p1}m 0 0 l 100 100 200 0{\\p0}",
            "{\\an7\\pos(10,10)\\p1\\bord0}m 0 0 b 10 20 30 40 50 60 l 0 0",
            "{\\p2}m 0 0 s 100 0 100 100 0 100 c{\\p0}Real text",
            "Before{\\p4\\c&H0000FF&}m 12 34 l 56 78{\\p0} after",
            "{\\pos(1,2)\\pbo-50\\p1}n 5 5 l 10 10 p 20 20",
            "{\\t(0,100,\\fscx120)\\p1}m 1 2 l 3 4{\\p0\\i1}italic",
        ];
        let expected = ["", "", "Real text", "Before after", "", "italic"];
        for (raw, want) in raws.iter().zip(expected) {
            let plain = clean_ass_text(raw);
            assert_eq!(plain, want, "{raw}");
            assert_eq!(styled(raw).text(), want, "{raw}");
            assert!(
                !plain.chars().any(|c| c.is_ascii_digit()),
                "{raw} -> {plain}"
            );
        }
        // Drawing-only events never become cues.
        let cues = parse_ass_file_styled(&script_with(
            "PlayResY: 720",
            &["{\\p1}m 0 0 l 100 100{\\p0}", "{\\p1}m 0 0 l 5 5"],
        ))
        .unwrap();
        assert!(cues.is_empty(), "{cues:?}");
    }

    #[test]
    fn pos_picks_vertical_third_from_play_res_y() {
        let cues = parse_ass_file_styled(&script_with(
            "PlayResX: 1920\nPlayResY: 1080",
            &[
                "{\\pos(960,60)}Top sign",
                "{\\pos(960,540)}Middle",
                "{\\pos(960,1040)}Bottom",
                "{\\an2\\pos(960,60)}Explicit an wins",
                "{\\pos(960,60)\\an2}Explicit an wins after pos",
                "{\\move(960,900,960,100,0,500)}Move uses start",
                "{\\pos( 100 , 200 )}Spaces",
            ],
        ))
        .unwrap();
        let aligns: Vec<(&str, SubtitleAlign)> = cues
            .iter()
            .map(|c| (c.cue.text.as_str(), c.align))
            .collect();
        assert_eq!(
            aligns,
            [
                ("Top sign", SubtitleAlign::Top),
                ("Middle", SubtitleAlign::Middle),
                ("Bottom", SubtitleAlign::Bottom),
                ("Explicit an wins", SubtitleAlign::Bottom),
                ("Explicit an wins after pos", SubtitleAlign::Bottom),
                ("Move uses start", SubtitleAlign::Bottom),
                ("Spaces", SubtitleAlign::Top),
            ]
        );

        // No PlayResY: the 288-line default; PlayResX alone: 3/4 of it.
        let cue =
            &parse_ass_file_styled(&script_with("Title: x", &["{\\pos(192,250)}Low"])).unwrap()[0];
        assert_eq!(cue.align, SubtitleAlign::Bottom);
        let cue = &parse_ass_file_styled(&script_with("PlayResX: 640", &["{\\pos(320,100)}Hi"]))
            .unwrap()[0];
        assert_eq!(cue.align, SubtitleAlign::Top); // 100 of 480
        assert_eq!(
            parse_ass_styles("[Script Info]\nPlayResY: 1080\n").play_res_y(),
            Some(1080)
        );
        assert_eq!(
            parse_ass_styles("[Script Info]\nPlayResX: 1280\n").play_res_y(),
            Some(1024)
        );
        // Without [Script Info] (bare Matroska header) the position is unknown.
        assert_eq!(parse_ass_styles("[V4+ Styles]\n").play_res_y(), None);
        assert_eq!(styled("{\\pos(0,0)}x").align, SubtitleAlign::Bottom);

        // Streamed packets use the header's PlayResY.
        let header = parse_ass_styles("[Script Info]\nPlayResY: 720\n");
        let cue = parse_mkv_ass_packet_styled(
            b"3,0,Default,,0,0,0,,{\\pos(640,40)}Sign",
            1.0,
            1.0,
            Some(&header),
        )
        .unwrap();
        assert_eq!(cue.align, SubtitleAlign::Top);
    }

    #[test]
    fn hard_space_breaks_colours_and_alpha() {
        let t = styled("a\\hb\\Nc\\nd");
        // `\n` is a soft break (a space) outside WrapStyle 2.
        assert_eq!(t.text(), "a\u{a0}b\nc d");
        assert_eq!(clean_ass_text("a\\hb\\Nc\\nd"), "a\u{a0}b\nc\nd");
        assert_eq!(clean_ass_text_with("a\\hb\\Nc\\nd", false), "a\u{a0}b\nc d");

        let t = styled("{\\1c&H00FF00&}g{\\c&HFF0000&}b{\\c&H0000FF&\\alpha&H80&}r");
        assert_eq!(
            t.spans.iter().map(|s| s.color_rgba).collect::<Vec<_>>(),
            [Some(0x00FF_00FF), Some(0x0000_FFFF), Some(0xFF00_007F)]
        );
        // `\c` keeps an earlier alpha; `\1a` sets it; `\alpha&H00&` on white is plain.
        let t = styled("{\\alpha&HFF&\\c&H00FFFF&}inv{\\1a&H00&}y{\\c&HFFFFFF&}w");
        assert_eq!(
            t.spans.iter().map(|s| s.color_rgba).collect::<Vec<_>>(),
            [Some(0xFFFF_0000), Some(0xFFFF_00FF), Some(0xFFFF_FFFF)]
        );
        let t = styled("{\\alpha&H40&}half{\\alpha&H00&}full");
        assert_eq!(
            t.spans.iter().map(|s| s.color_rgba).collect::<Vec<_>>(),
            [Some(0xFFFF_FFBF), None]
        );
        // Fonts, sizes, weights and resets.
        let t = styled("{\\fnArial\\fs40\\b700}heavy{\\b0\\i1\\u1}iu{\\r}plain{\\b1}{\\fs20}bold");
        assert_eq!(t.text(), "heavyiuplainbold");
        assert!(t.spans[0].bold && !t.spans[0].italic);
        assert!(t.spans[1].italic && t.spans[1].underline && !t.spans[1].bold);
        assert!(!t.spans[2].bold && !t.spans[2].italic);
        assert!(t.spans[3].bold);
    }

    #[test]
    fn identical_layer_copies_show_once() {
        let script = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\bord6\\3c&H000000&}Hello\n\
Dialogue: 1,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\bord0}Hello\n\
Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Other\n\
Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Hello\n\
Dialogue: 0,0:00:00.50,0:00:01.50,Default,,0,0,0,,\\N\\N  \\N\n";
        let cues = parse_ass_file(script).unwrap();
        let texts: Vec<(&str, f64)> = cues.iter().map(|c| (c.text.as_str(), c.end_secs)).collect();
        assert_eq!(texts, [("Hello", 3.0), ("Other", 3.0), ("Hello", 2.0)]);
        assert!(cues
            .iter()
            .all(|c| !c.text.starts_with('\n') && !c.text.ends_with('\n')));
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    const SCRIPT: &str = "\u{feff}[Script Info]\r\n\
Title: Test\r\n\
ScriptType: v4.00+\r\n\
\r\n\
[V4+ Styles]\r\n\
Format: Name, Fontname, Fontsize, PrimaryColour\r\n\
Style: Default,Arial,20,&H00FFFFFF\r\n\
\r\n\
[Events]\r\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n\
Dialogue: 0,0:00:05.00,0:00:07.50,Default,,0,0,0,,Later, with a comma\r\n\
Comment: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Not shown\r\n\
Dialogue: 0,0:00:01.00,0:00:03.25,Default,Bob,0,0,0,,{\\an8\\fad(200,200)}Hello,\\Nworld{\\i1}!{\\i0}\r\n\
Dialogue: 1,0:00:02.00,0:00:04.00,Sign,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100 0 100{\\p0}\r\n\
Dialogue: 0,bad,0:00:04.00,Default,,0,0,0,,Broken time\r\n\
Dialogue: 0,1:02:03.04,1:02:04.00,Default,,0,0,0,,Hard\\hspace\r\n";

    #[test]
    fn parses_full_script() {
        let cues = parse_ass_file(SCRIPT).unwrap();
        assert_eq!(cues.len(), 3, "{cues:?}");
        assert!(approx(cues[0].start_secs, 1.0));
        assert!(approx(cues[0].end_secs, 3.25));
        assert_eq!(cues[0].text, "Hello,\nworld!");
        assert_eq!(cues[1].text, "Later, with a comma");
        assert!(approx(cues[1].end_secs, 7.5));
        assert!(approx(cues[2].start_secs, 3723.04));
        assert_eq!(cues[2].text, "Hard\u{a0}space");
    }

    #[test]
    fn honours_custom_format_order() {
        let script = "[Events]\nFormat: Start, End, Text, Style\nDialogue: 0:00:01.00,0:00:02.00,Hi,Default\n";
        let cues = parse_ass_file(script).unwrap();
        assert_eq!(cues[0].text, "Hi");
        assert!(approx(cues[0].start_secs, 1.0));
    }

    #[test]
    fn ignores_dialogue_outside_events() {
        let script = "[Script Info]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Nope\n";
        assert!(parse_ass_file(script).unwrap().is_empty());
    }

    #[test]
    fn cleans_override_tags_breaks_and_drawings() {
        assert_eq!(
            clean_ass_text("{\\pos(320,50)}Top{\\c&H00FF00&} green"),
            "Top green"
        );
        assert_eq!(clean_ass_text("One\\NTwo\\nThree"), "One\nTwo\nThree");
        assert_eq!(clean_ass_text("a\\hb"), "a\u{a0}b");
        assert_eq!(clean_ass_text("{\\p1}m 0 0 l 10 10{\\p0}Text"), "Text");
        assert_eq!(
            clean_ass_text("{\\an7\\p2\\pos(1,2)}m 0 0 b 1 2 3 4 5 6"),
            ""
        );
        assert_eq!(clean_ass_text("{\\pbo5}Kept{\\pos(1,2)}"), "Kept");
        assert_eq!(
            clean_ass_text("{comment}Plain {unclosed"),
            "Plain {unclosed"
        );
        assert_eq!(clean_ass_text("C:\\path"), "C:\\path");
        assert_eq!(clean_ass_text("  \\N  "), "");
    }

    #[test]
    fn parses_mkv_block_payload() {
        let data = b"12,0,Default,,0,0,0,,{\\an8}Hello, world{\\i1}!\\Nline two";
        let cue = parse_mkv_ass_packet(data, 10.0, 2.5).unwrap();
        assert!(approx(cue.start_secs, 10.0));
        assert!(approx(cue.end_secs, 12.5));
        assert_eq!(cue.text, "Hello, world!\nline two");

        let dialogue = b"Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,Full line";
        assert_eq!(
            parse_mkv_ass_packet(dialogue, 3.0, 1.0).unwrap().text,
            "Full line"
        );

        assert!(parse_mkv_ass_packet(b"1,0,Sign,,0,0,0,,{\\p1}m 0 0 l 1 1", 0.0, 1.0).is_none());
        assert!(parse_mkv_ass_packet(b"too,few,fields", 0.0, 1.0).is_none());
        assert!(parse_mkv_ass_packet(b"", 0.0, 1.0).is_none());
    }
    #[test]
    fn one_scan_gives_the_plain_text_of_clean_ass_text() {
        // Fragments covering overrides, drawings, escapes and odd braces.
        let frags = [
            "Hello",
            " ",
            "world",
            "{\\i1}",
            "{\\i0}",
            "{\\b1}",
            "{\\an8}",
            "{\\pos(1,2)}",
            "{\\p1}",
            "{\\p0}",
            "{\\p}",
            "{\\p2\\p0}",
            "{\\fs20\\p1}",
            "m 0 0 l 1 1",
            "\\N",
            "\\n",
            "\\h",
            "\\x",
            "{",
            "}",
            "{unclosed",
            "{comment}",
            "é",
            "  ",
            "\\",
            "{\\c&H0000FF&}",
            "{\\r}",
            "{\\pbo-10}",
            "{\\t(\\p1)}",
            "{\\p99999999999}",
        ];
        let styles = AssStyles::default();
        let mut state = 0x5eedu64;
        let mut next = |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as usize) % n
        };
        let mut diverged = 0;
        for _ in 0..60_000 {
            let mut raw = String::new();
            for _ in 0..1 + next(8) {
                raw.push_str(frags[next(frags.len())]);
            }
            let (styled, text) = styled_ass_event(&raw, &styles, AssStyle::default());
            assert_eq!(
                text,
                clean_ass_text_with(&raw, styles.newline_breaks()),
                "{raw:?}"
            );
            assert_eq!(styled, styled_ass_text(&raw, &styles, AssStyle::default()));
            diverged += usize::from(!scan_ass_event(&raw, &styles, AssStyle::default()).1);
        }
        // The fallback (bare `{\p}` etc.) is exercised too.
        assert!(diverged > 0);
    }

    #[test]
    fn style_lookup_ignores_case_stars_and_long_names() {
        let styles = parse_ass_styles(
            "[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,20,&H00FFFFFF,0,0,0,0,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1\nStyle: Loud,Arial,20,&H00FFFFFF,0,0,0,-1,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1\n",
        );
        assert!(styles.get("loud").bold);
        assert!(styles.get("  *LOUD ").bold);
        assert!(!styles.get("missing").bold);
        assert!(!styles.get(&"x".repeat(200)).bold);
        assert!(!styles.get("").bold);
        assert!(!styles.get("Lo\u{fc}d").bold);
    }

    #[test]
    fn drops_font_subsetted_obfuscated_ass_cues_and_keeps_normal_text() {
        // Real font-subsetted glyph lines from anime ASS forced tracks.
        for bad in [
            "v:CgCr2:d3T0D!",
            ".'XPgDKtGwP.:!",
            "c;j!M?OAGHUTP!",
            "iCxnpvB,9'NBK!",
            "wWJ1.FaP,J72f!",
            "wV\"rBWME0kxO4!",
            "i'FdYSK.347ZnV",
            "'0k74hTgL3W",
            "EdsIMTJK7pj.2C",
            "NsNr32kkIvNNBo",
            "qpFZzjXjmFBu3k",
            "9pu7Ufwi6H,pBW",
            "dJ!q4769Y11S8!",
            "I0qEju,8!IY'1!",
            "TFFMf4W2Hc0E3!",
            "ix'BItv\"agu\"T!",
            "RgVq03ul1IQZk!",
        ] {
            assert!(is_obfuscated_glyph_line(bad, false), "should drop {bad:?}");
            let pkt = format!("0,0,Default,,0,0,0,,{bad}");
            assert!(
                parse_mkv_ass_packet_styled(pkt.as_bytes(), 1.0, 2.0, None).is_none(),
                "packet should be dropped for {bad:?}"
            );
        }

        // Normal dialogue, brand names, URLs, acronyms and numbers stay intact.
        for ok in [
            "Hello, world!",
            "It's 10:30 p.m.!",
            "McDonald's",
            "S.H.I.E.L.D.",
            "U.S.A.",
            "C-3PO",
            "R2-D2",
            "iPhone15ProMax",
            "10:30:45",
            "1,000,000",
            "Dottore...",
            "Fermati!!!",
            "Davvero?!?",
            "\"Aspetta...\"",
            "\"Aspetta!\",",
            "No...Aspetta",
            "Ma...no...Dai!",
            "https://example.com/aB3dE5fG",
            "No,no,no!",
            "Yes,yes,yes.",
            "Ha!Ha!Ha!",
            "Go!Go!Go!",
            "Dai,dai,dai!",
            "J.J.Abrams",
            "A.T.Field",
            "U.S.Marshal",
            "Ph.D.Student",
            "Vol.3:Ep.12",
            "McCoy,McCall,DeVito!",
            "Later, the Gojo and Kamo clans proposed removing the Zen'in clan.",
        ] {
            assert!(!is_obfuscated_glyph_line(ok, false), "should keep {ok:?}");
            let pkt = format!("0,0,Default,,0,0,0,,{ok}");
            assert!(
                parse_mkv_ass_packet_styled(pkt.as_bytes(), 1.0, 2.0, None).is_some(),
                "packet should be kept for {ok:?}"
            );
        }

        // Where the track says that its fonts are cut, less is taken for a line.
        assert!(is_obfuscated_glyph_line("No,no,no!", true));

        // Header & style subsetting detection.
        let subset_hdr = "\
[Script Info]
; Font Subset by AssFontSubset
PlayResY: 1080

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Sign,8K2m9P1q,40,&H00FFFFFF,0,0,0,0,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1
Style: Default,Arial,40,&H00FFFFFF,0,0,0,0,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1
";
        assert!(header_uses_subsetted_fonts(subset_hdr));
        let styles = parse_ass_styles(subset_hdr);
        assert!(styles.get("Sign").obfuscated_font);
        assert!(!styles.get("Default").obfuscated_font);
        // Cues on an obfuscated style (including single-char fragments `q`, `h`, `u`) are dropped.
        assert!(
            parse_mkv_ass_packet_styled(b"0,0,Sign,,0,0,0,,q", 1.0, 2.0, Some(&styles)).is_none()
        );
        // Inline `{\fnFnt_7X9aBcDe}` spans are dropped while normal text survives.
        let mixed = parse_mkv_ass_packet_styled(
            b"0,0,Default,,0,0,0,,{\\fnFnt_7X9aBcDe}v:CgCr2{\\fnArial}Clean text",
            1.0,
            2.0,
            Some(&styles),
        )
        .expect("normal span survives");
        assert_eq!(mixed.cue.text, "Clean text");

        // Standard ASS header is not flagged as subsetted.
        let normal_hdr = "\
[Script Info]
PlayResY: 1080

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,FOT-NewRodin Pro DB,40,&H00FFFFFF,0,0,0,0,0,0,0,100,100,0,0,1,2,1,2,10,10,10,1
";
        assert!(!header_uses_subsetted_fonts(normal_hdr));
    }

    #[test]
    fn parses_pos_and_move_positions() {
        assert_eq!(
            parse_ass_position("\\pos(320.5, 180)"),
            Some(AssPosition::Fixed { x: 320.5, y: 180.0 })
        );
        assert_eq!(
            parse_ass_position("pos(0,0)"),
            Some(AssPosition::Fixed { x: 0.0, y: 0.0 })
        );
        assert_eq!(
            parse_ass_position("\\move(10, 20, 30, 40)"),
            Some(AssPosition::Move {
                x1: 10.0,
                y1: 20.0,
                x2: 30.0,
                y2: 40.0,
                t1_ms: None,
                t2_ms: None,
            })
        );
        assert_eq!(
            parse_ass_position("\\move(10,20,30,40,100,500)"),
            Some(AssPosition::Move {
                x1: 10.0,
                y1: 20.0,
                x2: 30.0,
                y2: 40.0,
                t1_ms: Some(100),
                t2_ms: Some(500),
            })
        );
        assert_eq!(
            parse_ass_position("\\move(10,20,30,40,100,500)")
                .unwrap()
                .start(),
            (10.0, 20.0)
        );
        // Malformed, truncated, out-of-bounds, or non-finite values.
        for bad in [
            "\\pos(10)",
            "\\pos(10,20,30)",
            "\\pos(10,20",
            "\\pos(NaN,10)",
            "\\pos(inf,10)",
            "\\pos(1e9,10)",
            "\\move(1,2,3)",
            "\\move(1,2,3,4,5)",
            "\\move(1,2,3,4,5,6,7)",
            "\\move(1,2,3,4,abc,500)",
            "\\move(1,2,3,4",
            "",
        ] {
            assert_eq!(parse_ass_position(bad), None, "expected None for {bad:?}");
        }
    }

    #[test]
    fn parses_font_outline_shadow_and_outline_colour_overrides() {
        let raw = "{\\pos(100,200)\\pos(300,400)\\fnNoto Sans\\fs42.5\\bord2.5\\shad1\\3c&H00FF00&\\3a&H80&}Line";
        let ov = parse_ass_overrides(raw);
        assert_eq!(ov.position, Some(AssPosition::Fixed { x: 100.0, y: 200.0 }));
        assert_eq!(ov.font_name.as_deref(), Some("Noto Sans"));
        assert_eq!(ov.font_size, Some(42.5));
        assert_eq!(ov.border, Some(2.5));
        assert_eq!(ov.shadow, Some(1.0));
        assert_eq!(ov.outline_color_rgba, Some(0x00FF_007F));

        // `\3c` keeps previous outline alpha; `\3a` alone defaults RGB to black; `\r` resets.
        let ov2 = parse_ass_overrides("{\\3a&H40&\\3c&H0000FF&}Red");
        assert_eq!(ov2.outline_color_rgba, Some(0xFF00_00BF));
        let ov3 = parse_ass_overrides("{\\fs40\\bord3\\shad2\\fnArial\\r}Reset");
        assert_eq!(ov3, AssOverrides::default());
        // Out-of-bounds values are ignored, existing valid values stay.
        let ov4 =
            parse_ass_overrides("{\\fs24\\fs0\\fs-5\\fs9999\\bord2\\bord-1\\shad1\\shad-2}Ok");
        assert_eq!(ov4.font_size, Some(24.0));
        assert_eq!(ov4.border, Some(2.0));
        assert_eq!(ov4.shadow, Some(1.0));
        // Empty resets clear individual attributes.
        let ov5 = parse_ass_overrides(
            "{\\fs24\\fnArial\\bord2\\shad1\\3c&HFFFFFF&\\fs\\fn\\bord\\shad\\3c}Clr",
        );
        assert_eq!(ov5, AssOverrides::default());
        // `\t(...)` animation blocks do not leak overrides.
        let ov6 = parse_ass_overrides("{\\t(0,500,\\fs99\\bord10\\3c&H0000FF&)}Anim");
        assert_eq!(ov6, AssOverrides::default());
    }

    #[test]
    fn strips_karaoke_tags_cleanly() {
        let raw = "{\\k20}Hel{\\kf30}lo {\\ko15}wor{\\K40}ld{\\k}!";
        assert_eq!(clean_ass_text(raw), "Hello world!");
        assert_eq!(styled(raw).text(), "Hello world!");
        assert_eq!(parse_ass_overrides(raw), AssOverrides::default());
    }

    #[test]
    fn handles_malformed_and_truncated_override_blocks() {
        for raw in [
            "{\\pos(10,20}Text",
            "{\\move(1,2,3)}Text",
            "{\\fs\\bordabc\\shad\\3c&Hxyz&\\3a&Hzz&}Text",
            "{}Text",
            "{\\t((((\\c&H0000FF&}Text",
        ] {
            let plain = clean_ass_text(raw);
            assert_eq!(plain, "Text", "{raw}");
            assert_eq!(styled(raw).text(), "Text", "{raw}");
            let _ = parse_ass_overrides(raw);
        }
        // Unclosed trailing override block does not panic.
        assert_eq!(
            parse_ass_overrides("Hi {\\pos(1,2"),
            AssOverrides::default()
        );
        assert_eq!(clean_ass_text("Hi {\\pos(1,2"), "Hi {\\pos(1,2");
    }

    const PLACED: &str = "[Script Info]\nPlayResX: 640\nPlayResY: 480\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,1,64,32,48,1\n";

    #[test]
    fn placement_carries_anchor_position_and_margins() {
        let styles = parse_ass_styles(PLACED);
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        let t = styled_ass_text("Hi", &styles, styles.get("Default"));
        assert_eq!(t.placement.anchor, 1);
        assert_eq!(t.align, SubtitleAlign::Bottom);
        assert!(near(t.placement.margin_l, 0.1) && near(t.placement.margin_r, 0.05));
        assert!(near(t.placement.margin_v, 0.1));
        assert_eq!(t.placement.position, None);

        let t = styled_ass_text("{\\an9\\pos(320,120)}Hi", &styles, styles.get("Default"));
        assert_eq!(t.placement.anchor, 9);
        assert_eq!(t.align, SubtitleAlign::Top);
        let [x, y] = t.placement.position.unwrap();
        assert!(near(x, 0.5) && near(y, 0.25));

        // An event's own margins replace the style's; 0 keeps them.
        let text = format!(
            "{PLACED}\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,96,,Low\n"
        );
        let cues = parse_ass_file_styled(&text).unwrap();
        let p = cues[0].placement;
        assert!(near(p.margin_l, 0.1) && near(p.margin_v, 0.2));
        // The Matroska packet form carries them too.
        let cue =
            parse_mkv_ass_packet_styled(b"0,0,Default,,10,20,48,,Hi", 1.0, 1.0, Some(&styles))
                .unwrap();
        assert!(near(cue.placement.margin_l, 10.0 / 640.0));
        assert!(near(cue.placement.margin_v, 0.1));
        // SSA's legacy numbers map onto the numpad.
        assert_eq!(legacy_anchor(6), Some(8));
        assert_eq!(legacy_anchor(10), Some(5));
        assert_eq!(numpad_anchor(0), None);
    }

    #[test]
    fn soft_newline_is_a_space_unless_wrap_style_two() {
        let soft = parse_ass_styles("[Script Info]\nPlayResY: 288\n");
        let hard = parse_ass_styles("[Script Info]\nWrapStyle: 2\n");
        let text =
            |styles: &AssStyles| styled_ass_event("a\\nb\\Nc", styles, AssStyle::default()).1;
        assert_eq!(text(&soft), "a b\nc");
        assert_eq!(text(&hard), "a\nb\nc");
    }

    #[test]
    fn unclosed_braces_scan_in_linear_time() {
        // Thousands of `{` without a `}`: each used to rescan the rest.
        let raw = "{".repeat(200_000);
        let start = std::time::Instant::now();
        let (styled, text) = styled_ass_event(&raw, &AssStyles::default(), AssStyle::default());
        assert_eq!(text.len(), 200_000);
        assert_eq!(styled.text().len(), 200_000);
        assert_eq!(clean_ass_text(&raw).len(), 200_000);
        assert!(start.elapsed().as_secs() < 5);
    }
}
