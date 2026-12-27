//! WebVTT (`.vtt`) parsing.

use super::{
    decode_entities, normalize_newlines, parse_html_color, parse_timing_line, srt::starts_next_cue,
    strip_tags, tidy_lines, SpanBuilder, StyledCue, StyledText,
};
use crate::{PlayerError, Result, SubtitleAlign, SubtitleCue, SubtitlePlacement};

/// Text colours of `::cue(.class)` rules from a file's `STYLE` blocks.
type ClassColors = Vec<(String, u32)>;

/// Parses a whole WebVTT file.
///
/// The `WEBVTT` header (and any metadata lines under it), `NOTE`, `STYLE`
/// and `REGION` blocks are skipped. Timestamps may be `HH:MM:SS.mmm` or
/// `MM:SS.mmm`; cue settings after the end timestamp are ignored, and markup
/// (`<v Speaker>`, `<c.color>`, `<i>`, `<00:01:02.000>`) is stripped.
/// Unreadable cue blocks are skipped. Fails only when the header is missing.
pub fn parse_vtt(input: &str) -> Result<Vec<SubtitleCue>> {
    Ok(parse_vtt_styled(input)?
        .into_iter()
        .map(|c| c.cue)
        .collect())
}

/// [`parse_vtt`] keeping `<b>`/`<i>`/`<u>`/`<c.colour>` styling and the
/// `line:` cue setting as vertical alignment.
pub fn parse_vtt_styled(input: &str) -> Result<Vec<StyledCue>> {
    let vtt = read_cues(input)?;
    Ok(styled(vtt.cues, &vtt.classes))
}

/// Cues as they are shown, with the colours of the file's `classes`.
pub(super) fn styled(cues: Vec<VttCue>, classes: &[(String, u32)]) -> Vec<StyledCue> {
    let styled = |c: VttCue| {
        let text = clean_vtt_text(&c.text);
        let cue = styled_vtt_text_with(&c.text, &c.settings, classes);
        cue.into_cue(c.start_secs, c.end_secs, text)
    };
    cues.into_iter().map(styled).collect()
}

/// One cue as the file has it, its markup left in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VttCue {
    pub start_secs: f64,
    pub end_secs: f64,
    /// `line:0% align:start`, ...
    pub settings: String,
    pub text: String,
}

/// A WebVTT file, or a segment of one.
pub(crate) struct Vtt {
    /// By their beginning; none is empty.
    pub cues: Vec<VttCue>,
    /// `X-TIMESTAMP-MAP`: this time of its own is that of MPEG-TS.
    pub map: Option<(f64, u64)>,
    classes: Vec<(String, u32)>,
}

/// Reads the cues of a WebVTT file.
pub(crate) fn read_cues(input: &str) -> Result<Vtt> {
    let text = normalize_newlines(input);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let first = text.split('\n').next().unwrap_or("");
    if !is_header(first) {
        return Err(PlayerError::Subtitle("missing WEBVTT header".into()));
    }

    let all_blocks = blocks(text);
    let classes = style_class_colors(&all_blocks);
    let map = all_blocks
        .first()
        .and_then(|b| b.iter().find_map(|l| timestamp_map(l)));
    let mut cues = Vec::new();
    for (index, block) in all_blocks.into_iter().enumerate() {
        let timing_at = if index == 0 {
            // Header block: metadata lines, unless a cue follows without a
            // blank line (seen in the wild).
            match block.iter().skip(1).position(|l| l.contains("-->")) {
                Some(p) => p + 1,
                None => continue,
            }
        } else if is_non_cue_block(block[0]) {
            continue;
        } else if block[0].contains("-->") {
            0
        } else if block.get(1).is_some_and(|l| l.contains("-->")) {
            1 // cue identifier first
        } else {
            continue;
        };

        let mut at = timing_at;
        while at < block.len() {
            // Cues that no blank line parts: a text ends where the next one begins.
            let next = (at + 1..block.len()).find(|&i| starts_next_cue(&block, i));
            let ends = next.unwrap_or(block.len());
            if let Some((start, end)) = parse_timing_line(block[at]) {
                let raw = block[at + 1..ends].join("\n");
                if end > start && !clean_vtt_text(&raw).is_empty() {
                    cues.push(VttCue {
                        start_secs: start,
                        end_secs: end,
                        settings: cue_settings(block[at]).to_owned(),
                        text: raw,
                    });
                }
            }
            let timed = |&i: &usize| block[i].contains("-->");
            at = (ends..block.len()).find(timed).unwrap_or(block.len());
        }
    }
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(Vtt { cues, map, classes })
}

/// `X-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000`, in either order.
fn timestamp_map(line: &str) -> Option<(f64, u64)> {
    let rest = line.trim().strip_prefix("X-TIMESTAMP-MAP")?;
    let rest = rest.trim_start().strip_prefix('=')?;
    let (mut local, mut mpegts) = (None, None);
    for part in rest.split(',') {
        let (key, value) = part.split_once(':')?;
        match key.trim().to_ascii_uppercase().as_str() {
            "LOCAL" => local = super::parse_timestamp(value),
            "MPEGTS" => mpegts = value.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    local.zip(mpegts)
}

/// Strips WebVTT cue markup (class/voice/language/ruby spans, `<i>`/`<b>`/
/// `<u>`, inline timestamps), decodes entities and trims each line, dropping
/// empty ones.
pub fn clean_vtt_text(raw: &str) -> String {
    tidy_lines(&decode_entities(&strip_tags(raw, true)))
}

/// Styled runs of WebVTT cue text: `<b>`, `<i>`, `<u>` and the default
/// colour classes (`<c.yellow>`, `<c.lime>`, ..., and `<c.colorRRGGBB>`);
/// voice, language, ruby and timestamp tags are dropped and character
/// references (`&amp;`, `&nbsp;`, `&lrm;`, ...) decoded. `settings` are the
/// cue settings (`line:0%`, `line:-1`, ...) deciding the vertical alignment.
pub fn styled_vtt_text(raw: &str, settings: &str) -> StyledText {
    styled_vtt_text_with(raw, settings, &[])
}

/// [`styled_vtt_text`] also knowing the colours a file's `STYLE` blocks
/// give to classes.
fn styled_vtt_text_with(raw: &str, settings: &str, classes: &[(String, u32)]) -> StyledText {
    let mut b = SpanBuilder::default();
    let mut colors: Vec<Option<u32>> = Vec::new();
    let mut pending = String::new();
    let flush = |b: &mut SpanBuilder, pending: &mut String| {
        b.push_str(&decode_entities(pending));
        pending.clear();
    };
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            let after = &rest[1..];
            let opens_tag = after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '/');
            if opens_tag {
                if let Some(close) = after.find(['>', '<', '\n']) {
                    if after[close..].starts_with('>') {
                        flush(&mut b, &mut pending);
                        apply_vtt_tag(&after[..close], &mut b, &mut colors, classes);
                        rest = &after[close + 1..];
                        continue;
                    }
                }
            }
        }
        pending.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut b, &mut pending);
    StyledText {
        spans: b.finish(),
        align: line_align_band(settings),
        placement: cue_placement(settings),
    }
}

fn apply_vtt_tag(
    tag: &str,
    b: &mut SpanBuilder,
    colors: &mut Vec<Option<u32>>,
    classes: &[(String, u32)],
) {
    let (closing, body) = match tag.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, tag),
    };
    let head = body.split_whitespace().next().unwrap_or("");
    let mut parts = head.split('.');
    let name = parts.next().unwrap_or("").to_ascii_lowercase();
    match name.as_str() {
        "b" => b.style.bold = !closing,
        "i" => b.style.italic = !closing,
        "u" => b.style.underline = !closing,
        "c" if closing => {
            if let Some(prev) = colors.pop() {
                b.style.color_rgba = prev;
            }
        }
        "c" => {
            colors.push(b.style.color_rgba);
            if let Some(color) = parts.rev().find_map(|class| class_color(class, classes)) {
                b.style.color_rgba = Some(color);
            }
        }
        _ => {}
    }
}

/// The text colour a cue class gives: a `STYLE` rule, a default WebVTT
/// colour class (`yellow`, `lime`, ...) or `colorRRGGBB`. Background
/// classes (`bg_*`) give none.
fn class_color(class: &str, classes: &[(String, u32)]) -> Option<u32> {
    if let Some((_, c)) = classes.iter().rev().find(|(name, _)| name == class) {
        return Some(*c);
    }
    if class.starts_with("bg_") {
        return None;
    }
    if let Some(hex) = class
        .strip_prefix("color")
        .filter(|h| h.len() == 6 || h.len() == 8)
    {
        return parse_html_color(&format!("#{hex}"));
    }
    parse_html_color(class)
}

/// `::cue(.class) { color: ... }` rules of the `STYLE` blocks (also
/// `::cue(c.class)`); other selectors and properties are ignored.
fn style_class_colors(blocks: &[Vec<&str>]) -> ClassColors {
    let mut out = ClassColors::new();
    for block in blocks {
        if !block[0].starts_with("STYLE") || block[0].contains("-->") {
            continue;
        }
        let css = block[1..].join("\n");
        let mut rest = css.as_str();
        while let Some(at) = rest.find("::cue(") {
            let after = &rest[at + 6..];
            let Some(close) = after.find(')') else { break };
            let selector = after[..close].trim();
            let Some(open) = after[close..].find('{') else {
                break;
            };
            let body_start = close + open + 1;
            let Some(body_len) = after[body_start..].find('}') else {
                break;
            };
            let body = &after[body_start..body_start + body_len];
            rest = &after[body_start + body_len..];
            let class = selector
                .strip_prefix("c.")
                .or_else(|| selector.strip_prefix('.'))
                .filter(|c| !c.is_empty() && !c.contains(['.', ' ', ':', '[']));
            let Some(class) = class else { continue };
            let color = body.split(';').find_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                prop.trim()
                    .eq_ignore_ascii_case("color")
                    .then(|| css_color(value))
                    .flatten()
            });
            if let Some(color) = color {
                out.push((class.to_owned(), color));
            }
        }
    }
    out
}

/// A CSS colour: what [`parse_html_color`] reads, or `rgb()`/`rgba()`.
fn css_color(value: &str) -> Option<u32> {
    let v = value.trim().trim_end_matches("!important").trim();
    let args = v
        .strip_prefix("rgba(")
        .or_else(|| v.strip_prefix("rgb("))
        .and_then(|a| a.strip_suffix(')'));
    let Some(args) = args else {
        return parse_html_color(v);
    };
    let parts: Vec<&str> = args.split(',').map(str::trim).collect();
    let channel = |s: &str| {
        s.parse::<f64>()
            .ok()
            .map(|n| n.clamp(0.0, 255.0).round() as u32)
    };
    let (r, g, b) = (
        channel(parts.first()?)?,
        channel(parts.get(1)?)?,
        channel(parts.get(2)?)?,
    );
    let a = match parts.get(3) {
        Some(a) => (a.parse::<f64>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u32,
        None => 255,
    };
    Some(r << 24 | g << 16 | b << 8 | a)
}

/// The settings after the end timestamp of a timing line.
fn cue_settings(timing_line: &str) -> &str {
    let Some((_, right)) = timing_line.split_once("-->") else {
        return "";
    };
    let right = right.trim_start();
    match right.find(char::is_whitespace) {
        Some(i) => right[i..].trim(),
        None => "",
    }
}

/// Placement from the `line:`, `position:` and `align:` cue settings. A
/// percentage `line` puts the box at that height of the frame (its top
/// edge, or its middle or bottom edge with a `center` / `end` line
/// alignment); an integer one only picks the top or bottom band. `position`
/// and `align` choose where it stands across it.
fn cue_placement(settings: &str) -> SubtitlePlacement {
    let mut line_pct: Option<f32> = None;
    let mut line_align = "start";
    let mut position: Option<f32> = None;
    let mut text_align = "center";
    for setting in settings.split_whitespace() {
        if let Some(v) = setting.strip_prefix("line:") {
            let mut parts = v.split(',');
            if let Some(p) = parts.next().and_then(|p| p.strip_suffix('%')) {
                line_pct = p.parse::<f32>().ok().filter(|p| p.is_finite());
            }
            if let Some(a) = parts.next() {
                line_align = a;
            }
        } else if let Some(v) = setting.strip_prefix("position:") {
            let mut parts = v.split(',');
            position = parts
                .next()
                .and_then(|p| p.strip_suffix('%'))
                .and_then(|p| p.parse::<f32>().ok())
                .filter(|p| p.is_finite());
        } else if let Some(v) = setting.strip_prefix("align:") {
            text_align = v;
        }
    }
    let col = match text_align {
        "start" | "left" => 0u8,
        "end" | "right" => 2,
        _ => 1,
    };
    let band = line_align_band(settings);
    let row = match (line_pct, band) {
        // The line alignment says which edge of the box sits on the line.
        (Some(_), _) => match line_align {
            "center" => 1u8,
            "end" => 0,
            _ => 2,
        },
        (None, SubtitleAlign::Top) => 2,
        (None, SubtitleAlign::Middle) => 1,
        (None, SubtitleAlign::Bottom) => 0,
    };
    let mut placement = SubtitlePlacement::from_anchor(row * 3 + col + 1);
    if let Some(line) = line_pct {
        let y = (line / 100.0).clamp(0.0, 1.0);
        let x = match position {
            Some(p) => (p / 100.0).clamp(0.0, 1.0),
            None => [0.0, 0.5, 1.0][usize::from(col)],
        };
        placement.position = Some([x, y]);
    } else if let Some(p) = position {
        // At the foot or the head, where the viewer has them, only further to one side.
        let p = (p / 100.0).clamp(0.0, 1.0);
        match col {
            0 => placement.margin_l = p,
            2 => placement.margin_r = 1.0 - p,
            _ => {
                placement.margin_l = (2.0 * p - 1.0).max(0.0);
                placement.margin_r = (1.0 - 2.0 * p).max(0.0);
            }
        }
    }
    placement
}

/// Vertical alignment from the `line:` cue setting: a percentage below a
/// third is top, up to two thirds middle; a non-negative line number counts
/// from the top, a negative one from the bottom.
fn line_align_band(settings: &str) -> SubtitleAlign {
    for setting in settings.split_whitespace() {
        let Some(value) = setting.strip_prefix("line:") else {
            continue;
        };
        let value = value.split(',').next().unwrap_or("");
        if let Some(pct) = value.strip_suffix('%') {
            if let Ok(p) = pct.parse::<f64>() {
                return if p < 100.0 / 3.0 {
                    SubtitleAlign::Top
                } else if p <= 200.0 / 3.0 {
                    SubtitleAlign::Middle
                } else {
                    SubtitleAlign::Bottom
                };
            }
        } else if let Ok(n) = value.parse::<i64>() {
            return if n >= 0 {
                SubtitleAlign::Top
            } else {
                SubtitleAlign::Bottom
            };
        }
    }
    SubtitleAlign::Bottom
}

fn is_header(line: &str) -> bool {
    line.strip_prefix("WEBVTT")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// `NOTE`, `STYLE` and `REGION` blocks: the keyword alone or followed by
/// whitespace, and never a timing line.
fn is_non_cue_block(first: &str) -> bool {
    if first.contains("-->") {
        return false;
    }
    ["NOTE", "STYLE", "REGION"].iter().any(|kw| {
        first
            .strip_prefix(kw)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
    })
}

/// Groups lines into blocks separated by blank lines.
fn blocks(text: &str) -> Vec<Vec<&str>> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SubtitleSpan;

    /// Regression: cues that no blank line parts were one, with raw times on the screen.
    #[test]
    fn cues_without_a_blank_line_between_them_are_two() {
        let file = "WEBVTT\n\n00:01.000 --> 00:02.000\nA\n2\n00:03.000 --> 00:04.000 position:35% align:start\nB\n00:05.000 --> 00:06.000\nC\n";
        let cues = parse_vtt_styled(file).unwrap();
        let said: Vec<_> = cues
            .iter()
            .map(|c| (c.cue.start_secs, c.cue.text.as_str()))
            .collect();
        assert_eq!(said, [(1.0, "A"), (3.0, "B"), (5.0, "C")]);
        // One that begins a third in from the left, at the foot as usual.
        let placed = cues[1].placement;
        assert_eq!((placed.anchor, placed.position), (1, None));
        assert!((placed.margin_l - 0.35).abs() < 1e-6);
        let middle = |p: f32| {
            let placed = cue_placement(&format!("position:{p}%"));
            (placed.margin_l + 1.0 - placed.margin_r) / 2.0
        };
        assert!((middle(30.0) - 0.3).abs() < 1e-6 && (middle(80.0) - 0.8).abs() < 1e-6);
        assert!((1.0 - cue_placement("position:90% align:end").margin_r - 0.9).abs() < 1e-6);
        // Empty lines before the header.
        let late = parse_vtt("\n\nWEBVTT\n\n00:01.000 --> 00:02.000\nA\n").unwrap();
        assert_eq!(late[0].text, "A");
    }

    fn span(text: &str) -> SubtitleSpan {
        SubtitleSpan {
            text: text.into(),
            ..SubtitleSpan::default()
        }
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    const SAMPLE: &str = "\u{feff}WEBVTT - English subtitles\r\n\
Kind: captions\r\n\
Language: en\r\n\
\r\n\
NOTE This is a comment\r\n\
spanning two lines --> not a cue\r\n\
\r\n\
STYLE\r\n\
::cue { color: yellow; }\r\n\
\r\n\
REGION\r\n\
id:fred width:40%\r\n\
\r\n\
intro\r\n\
00:01.000 --> 00:04.000 align:start position:10%\r\n\
<v Bob>Hello <c.yellow>there</c></v>\r\n\
\r\n\
00:00:05.500 --> 00:00:07.250 line:0\r\n\
<i>Karaoke</i> <00:00:06.000>style &amp; more\r\n\
second line\r\n\
\r\n\
NOTE\r\n\
trailing note\r\n";

    #[test]
    fn parses_cues_and_skips_header_note_style_region() {
        let cues = parse_vtt(SAMPLE).unwrap();
        assert_eq!(cues.len(), 2, "{cues:?}");
        assert!(approx(cues[0].start_secs, 1.0));
        assert!(approx(cues[0].end_secs, 4.0));
        assert_eq!(cues[0].text, "Hello there");
        assert!(approx(cues[1].start_secs, 5.5));
        assert!(approx(cues[1].end_secs, 7.25));
        assert_eq!(cues[1].text, "Karaoke style & more\nsecond line");
    }

    #[test]
    fn styled_tags_classes_and_line_setting() {
        let cues = parse_vtt_styled(SAMPLE).unwrap();
        assert_eq!(cues[0].align, SubtitleAlign::Bottom);
        assert_eq!(
            cues[0].spans,
            vec![
                span("Hello "),
                SubtitleSpan {
                    color_rgba: Some(0xFFFF_00FF),
                    ..span("there")
                }
            ]
        );
        // `line:0` counts from the top.
        assert_eq!(cues[1].align, SubtitleAlign::Top);
        assert_eq!(
            cues[1].spans[0],
            SubtitleSpan {
                italic: true,
                ..span("Karaoke")
            }
        );
        assert_eq!(
            cues[1]
                .spans
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            cues[1].cue.text
        );

        let t = styled_vtt_text("<b>B</b> <u>U</u> <i>I</i>", "line:10% align:start");
        assert_eq!(t.align, SubtitleAlign::Top);
        assert_eq!(t.text(), "B U I");
        assert!(t.spans[0].bold && t.spans[2].underline && t.spans[4].italic);
        assert_eq!(styled_vtt_text("x", "line:0%").align, SubtitleAlign::Top);
        assert_eq!(
            styled_vtt_text("x", "line:50%").align,
            SubtitleAlign::Middle
        );
        assert_eq!(
            styled_vtt_text("x", "line:90%,end").align,
            SubtitleAlign::Bottom
        );
        assert_eq!(styled_vtt_text("x", "line:-1").align, SubtitleAlign::Bottom);
        assert_eq!(styled_vtt_text("x", "").align, SubtitleAlign::Bottom);
        assert_eq!(
            cue_settings("00:01.000 --> 00:02.000 line:0% size:50%"),
            "line:0% size:50%"
        );
    }

    #[test]
    fn decodes_entities_without_leaving_raw_text() {
        let input = "WEBVTT\n\n00:01.000 --> 00:02.000\nTom &amp; Jerry &lt;3 &gt; x&nbsp;y &lrm;L&rlm;R &quot;q&quot; &#39;s &#x263A; &hellip;\n\n\
00:03.000 --> 00:04.000\n<i>&lt;i&gt; is literal</i> &amp;amp; &unknown; AT&T\n";
        let cues = parse_vtt_styled(input).unwrap();
        assert_eq!(
            cues[0].cue.text,
            "Tom & Jerry <3 > x\u{a0}y \u{200e}L\u{200f}R \"q\" 's \u{263a} \u{2026}"
        );
        assert_eq!(cues[1].cue.text, "<i> is literal &amp; &unknown; AT&T");
        assert!(cues[1].spans[0].italic);
        assert_eq!(cues[1].spans[0].text, "<i> is literal");
        assert!(!cues[0].cue.text.contains("&amp;") && !cues[0].cue.text.contains("&nbsp;"));
        for c in &cues {
            assert_eq!(
                c.spans_or_plain()
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<String>(),
                c.cue.text
            );
        }
        assert_eq!(clean_vtt_text("a&nbsp;b &lrm;&amp;"), "a\u{a0}b \u{200e}&");
    }

    #[test]
    fn colour_classes_from_names_hex_and_style_blocks() {
        let input = "WEBVTT\n\nSTYLE\n::cue(.speaker1) { color: #00ffff; font-weight: bold }\n::cue(c.warn) {\n  color: rgb(255, 128, 0)\n}\n::cue(.bg) { background-color: red }\n\n\
00:01.000 --> 00:02.000\n<c.speaker1>Cyan</c> <c.warn>Orange</c> <c.bg>none</c>\n\n\
00:03.000 --> 00:04.000\n<c.colorFF0000>Red</c> <c.white.bg_black>White</c> <c.magenta>M <c.lime>L</c> M</c>\n";
        let cues = parse_vtt_styled(input).unwrap();
        let colors = |i: usize| -> Vec<(String, Option<u32>)> {
            cues[i]
                .spans
                .iter()
                .map(|s| (s.text.clone(), s.color_rgba))
                .collect()
        };
        assert_eq!(
            colors(0),
            [
                ("Cyan".to_owned(), Some(0x00FF_FFFF)),
                (" ".to_owned(), None),
                ("Orange".to_owned(), Some(0xFF80_00FF)),
                (" none".to_owned(), None),
            ]
        );
        assert_eq!(
            colors(1),
            [
                ("Red".to_owned(), Some(0xFF00_00FF)),
                (" ".to_owned(), None),
                ("White".to_owned(), Some(0xFFFF_FFFF)),
                (" ".to_owned(), None),
                ("M ".to_owned(), Some(0xFF00_FFFF)),
                ("L".to_owned(), Some(0x00FF_00FF)),
                (" M".to_owned(), Some(0xFF00_FFFF)),
            ]
        );
        assert_eq!(css_color("rgba(0, 0, 255, 0.5)"), Some(0x0000_FF80));
        assert_eq!(css_color("yellow !important"), Some(0xFFFF_00FF));
    }

    #[test]
    fn rejects_missing_header() {
        assert!(parse_vtt("00:01.000 --> 00:02.000\nHi\n").is_err());
        assert!(parse_vtt("WEBVTTX\n\n00:01.000 --> 00:02.000\nHi\n").is_err());
    }

    #[test]
    fn accepts_cue_directly_after_header_and_skips_bad_blocks() {
        let input = "WEBVTT\n00:01.000 --> 00:02.000\nFirst\n\n\
                     bad --> timing\nIgnored\n\n\
                     just text\nwithout timing\n\n\
                     id\n01:02:03.004 --> 01:02:04.000 size:50%\nLast\n";
        let cues = parse_vtt(input).unwrap();
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["First", "Last"]);
        assert!(approx(cues[1].start_secs, 3723.004));
    }

    #[test]
    fn cue_settings_place_the_box() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        // Default: bottom centre, no explicit position.
        let p = styled_vtt_text("x", "").placement;
        assert_eq!((p.anchor, p.position), (2, None));
        // The bottom edge of the box on the 90% line, centred.
        let p = styled_vtt_text("x", "line:90%,end").placement;
        assert_eq!(p.anchor, 2);
        let [x, y] = p.position.unwrap();
        assert!(near(x, 0.5) && near(y, 0.9));
        // Left aligned at a position, top edge on the line.
        let p = styled_vtt_text("x", "line:10% position:20% align:start").placement;
        assert_eq!(p.anchor, 7);
        let [x, y] = p.position.unwrap();
        assert!(near(x, 0.2) && near(y, 0.1));
        // A horizontal alignment alone keeps the vertical band.
        let p = styled_vtt_text("x", "align:end").placement;
        assert_eq!((p.anchor, p.position), (3, None));
        assert_eq!(styled_vtt_text("x", "line:0").placement.anchor, 8);
    }
}
