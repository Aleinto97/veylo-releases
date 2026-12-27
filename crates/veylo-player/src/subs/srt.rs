//! SubRip (`.srt`) parsing.

use super::{
    decode_entities, normalize_newlines, parse_html_color, parse_timing_line, strip_tags,
    tidy_lines, SpanBuilder, StyledCue, StyledText,
};
use crate::{Result, SubtitleCue, SubtitlePlacement};

/// Parses a whole SubRip file.
///
/// Tolerates a UTF-8 BOM, `\r\n`/`\r`/`\n` line endings, missing cue
/// numbers, missing blank lines between cues, blank ones inside a cue, and
/// `,` or `.` before the milliseconds. Blocks whose timing line cannot be read, whose end is not
/// after their start, or whose text is empty are skipped; cues are returned
/// sorted by start time.
pub fn parse_srt(input: &str) -> Result<Vec<SubtitleCue>> {
    Ok(parse_srt_styled(input)?
        .into_iter()
        .map(|c| c.cue)
        .collect())
}

/// [`parse_srt`] keeping `<b>`/`<i>`/`<u>`/`<font color>` styling and
/// `{\an8}` alignment.
pub fn parse_srt_styled(input: &str) -> Result<Vec<StyledCue>> {
    let text = normalize_newlines(input);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut cues = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((start, end)) = parse_timing_line(lines[i]) else {
            // Cue numbers, stray text of malformed blocks, blank lines.
            i += 1;
            continue;
        };
        i += 1;
        let body_start = i;
        while i < lines.len() && !starts_next_cue(&lines, i) {
            i += 1;
        }
        let raw = lines[body_start..i].join("\n");
        let text = clean_srt_text(&raw);
        if end > start && !text.is_empty() {
            cues.push(styled_srt_text(&raw).into_cue(start, end, text));
        }
    }
    cues.sort_by(|a, b| a.cue.start_secs.total_cmp(&b.cue.start_secs));
    Ok(cues)
}

/// Strips the HTML-like tags SubRip files use (`<i>`, `<b>`, `<u>`,
/// `<font ...>`), ASS override blocks some files carry (`{\an8}`), decodes
/// basic entities and trims each line, dropping empty ones.
pub fn clean_srt_text(raw: &str) -> String {
    let text = strip_tags(raw, false).replace("\\N", "\n");
    tidy_lines(&decode_entities(&strip_ass_blocks(&text)))
}

/// Styled runs of SubRip cue text: `<b>`, `<i>`, `<u>` (and closing tags),
/// `<font color="#RRGGBB">` / named colours (nested fonts restore the outer
/// colour), and ASS `{\an1..9}` / `{\a..}` alignment blocks. Other tags
/// and blocks are dropped; entities are decoded.
pub fn styled_srt_text(raw: &str) -> StyledText {
    let mut b = SpanBuilder::default();
    let mut colors: Vec<Option<u32>> = Vec::new();
    let mut anchor: Option<u8> = None;
    let mut pending = String::new();
    let flush = |b: &mut SpanBuilder, pending: &mut String| {
        b.push_str(&decode_entities(&pending.replace("\\N", "\n")));
        pending.clear();
    };
    let mut rest = raw;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            let after = &rest[1..];
            let opens_tag = after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
            if opens_tag {
                if let Some(close) = after.find(['>', '<', '\n']) {
                    if after[close..].starts_with('>') {
                        flush(&mut b, &mut pending);
                        apply_html_tag(&after[..close], &mut b, &mut colors);
                        rest = &after[close + 1..];
                        continue;
                    }
                }
            }
        } else if rest.starts_with("{\\") {
            if let Some(close) = rest.find('}') {
                if anchor.is_none() {
                    anchor = block_anchor(&rest[1..close]);
                }
                rest = &rest[close + 1..];
                continue;
            }
        }
        pending.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut b, &mut pending);
    let placement = SubtitlePlacement::from_anchor(anchor.unwrap_or(2));
    StyledText {
        spans: b.finish(),
        align: placement.align(),
        placement,
    }
}

/// Applies one `<tag ...>` / `</tag>` (content between the angle brackets).
fn apply_html_tag(tag: &str, b: &mut SpanBuilder, colors: &mut Vec<Option<u32>>) {
    let (closing, body) = match tag.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, tag),
    };
    let name_end = body
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(body.len());
    let name = body[..name_end].to_ascii_lowercase();
    match name.as_str() {
        "b" => b.style.bold = !closing,
        "i" => b.style.italic = !closing,
        "u" => b.style.underline = !closing,
        "font" if closing => {
            if let Some(prev) = colors.pop() {
                b.style.color_rgba = prev;
            }
        }
        "font" => {
            colors.push(b.style.color_rgba);
            if let Some(c) = attribute(&body[name_end..], "color").and_then(parse_html_color) {
                b.style.color_rgba = Some(c);
            }
        }
        _ => {}
    }
}

/// The value of `name=value` / `name="value"` / `name='value'` in a tag's
/// attribute list.
fn attribute<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        let rest = attrs[from..].trim_start();
        let Some(value) = rest.strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        if !before_ok {
            continue;
        }
        return Some(match value.chars().next() {
            Some(q @ ('"' | '\'')) => {
                let inner = &value[1..];
                &inner[..inner.find(q).unwrap_or(inner.len())]
            }
            _ => &value[..value.find(char::is_whitespace).unwrap_or(value.len())],
        });
    }
    None
}

/// The numpad anchor of an ASS override block's `\an<n>` / `\a<n>`.
fn block_anchor(block: &str) -> Option<u8> {
    for tag in block.split('\\').skip(1) {
        let (legacy, digits) = match tag.strip_prefix("an") {
            Some(d) => (false, d),
            None => match tag.strip_prefix('a') {
                Some(d) => (true, d),
                None => continue,
            },
        };
        let Ok(n) = digits.trim().parse::<u32>() else {
            continue;
        };
        let anchor = if legacy {
            super::ass::legacy_anchor(n)
        } else {
            super::ass::numpad_anchor(n)
        };
        if anchor.is_some() {
            return anchor;
        }
    }
    None
}

/// The next cue begins here: with its timing line, or with its number, which
/// a timing line follows (after blank lines only where one stands before the
/// number too: it might be somebody's answer).
pub(super) fn starts_next_cue(lines: &[&str], i: usize) -> bool {
    if parse_timing_line(lines[i]).is_some() {
        return true;
    }
    if !is_index_line(lines[i]) {
        return false;
    }
    let blank = |line: &&str| line.trim().is_empty();
    let after = lines[i + 1..].iter().take_while(|l| blank(l)).count();
    let apart = i.checked_sub(1).is_some_and(|before| blank(&lines[before]));
    let next = lines.get(i + 1 + after);
    (after == 0 || apart) && next.is_some_and(|next| parse_timing_line(next).is_some())
}

fn is_index_line(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// Removes `{\...}` blocks (ASS override tags found in many SRT files).
fn strip_ass_blocks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("{\\") {
        out.push_str(&rest[..i]);
        match rest[i..].find('}') {
            Some(j) => rest = &rest[i + j + 1..],
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SubtitleAlign, SubtitleSpan};

    /// Regression: whatever followed an empty line inside a cue was left out.
    #[test]
    fn an_empty_line_does_not_end_a_cue() {
        let texts = |file: &str| -> Vec<String> {
            let cues = parse_srt(file).unwrap();
            cues.into_iter().map(|c| c.text).collect()
        };
        let time = "00:00:01,000 --> 00:00:03,000";
        let next = "00:00:04,000 --> 00:00:05,000";
        let file = format!("1\n{time}\n- Hello.\n\n- Hi.\n\n2\n{next}\nB\n");
        assert_eq!(texts(&file), ["- Hello.\n- Hi.", "B"]);
        // A number before the next cue's time belongs to that, also with a gap between them.
        assert_eq!(
            texts(&format!("1\n{time}\nA\n\n2\n\n{next}\nB\n")),
            ["A", "B"]
        );
        // Somebody's answer does not.
        assert_eq!(
            texts(&format!("1\n{time}\nHow many?\n3\n\n{next}\nB\n")),
            ["How many?\n3", "B"]
        );
        assert_eq!(texts(&format!("{time}\nA\n{next}\nB")), ["A", "B"]);
    }

    fn span(text: &str) -> SubtitleSpan {
        SubtitleSpan {
            text: text.into(),
            ..SubtitleSpan::default()
        }
    }

    #[test]
    fn styled_tags_and_colours() {
        let t = styled_srt_text(
            "<i>Italic</i> and <b>bold</b> <u>u</u>\n<font color=\"#ff0000\">Red <font color=blue>Blue</font> red</font> &amp; <FONT COLOR='Yellow'>y</FONT>",
        );
        assert_eq!(t.text(), "Italic and bold u\nRed Blue red & y");
        assert_eq!(
            t.spans,
            vec![
                SubtitleSpan {
                    italic: true,
                    ..span("Italic")
                },
                span(" and "),
                SubtitleSpan {
                    bold: true,
                    ..span("bold")
                },
                span(" "),
                SubtitleSpan {
                    underline: true,
                    ..span("u\n")
                },
                SubtitleSpan {
                    color_rgba: Some(0xFF00_00FF),
                    ..span("Red ")
                },
                SubtitleSpan {
                    color_rgba: Some(0x0000_FFFF),
                    ..span("Blue")
                },
                SubtitleSpan {
                    color_rgba: Some(0xFF00_00FF),
                    ..span(" red")
                },
                span(" & "),
                SubtitleSpan {
                    color_rgba: Some(0xFFFF_00FF),
                    ..span("y")
                },
            ]
        );
        assert_eq!(t.align, SubtitleAlign::Bottom);
    }

    #[test]
    fn styled_alignment_blocks() {
        assert_eq!(styled_srt_text("{\\an8}Top line").align, SubtitleAlign::Top);
        assert_eq!(styled_srt_text("{\\an5}Mid").align, SubtitleAlign::Middle);
        assert_eq!(styled_srt_text("{\\a6}Old top").align, SubtitleAlign::Top);
        assert_eq!(styled_srt_text("{\\an8}Top line").text(), "Top line");
    }

    #[test]
    fn styled_file_cues_keep_plain_text() {
        let input = "1\n00:00:01,000 --> 00:00:02,000\n{\\an8}<i>Hi</i> there\n\n2\n00:00:03,000 --> 00:00:04,000\nPlain\n";
        let cues = parse_srt_styled(input).unwrap();
        assert_eq!(cues[0].cue.text, "Hi there");
        assert_eq!(cues[0].align, SubtitleAlign::Top);
        assert_eq!(
            cues[0].spans,
            vec![
                SubtitleSpan {
                    italic: true,
                    ..span("Hi")
                },
                span(" there")
            ]
        );
        assert!(cues[1].spans.is_empty());
        assert_eq!(parse_srt(input).unwrap()[0].text, "Hi there");
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn parses_bom_crlf_and_multiline_text() {
        let input = "\u{feff}1\r\n00:01:23,456 --> 00:01:26,789\r\nHello\r\nWorld\r\n\r\n2\r\n00:01:27.000 --> 00:01:28.500\r\nSecond\r\n";
        let cues = parse_srt(input).unwrap();
        assert_eq!(cues.len(), 2);
        assert!(approx(cues[0].start_secs, 83.456));
        assert!(approx(cues[0].end_secs, 86.789));
        assert_eq!(cues[0].text, "Hello\nWorld");
        assert!(approx(cues[1].start_secs, 87.0));
        assert!(approx(cues[1].end_secs, 88.5));
        assert_eq!(cues[1].text, "Second");
    }

    #[test]
    fn strips_html_like_tags_and_ass_blocks() {
        let input = "1\n00:00:01,000 --> 00:00:02,000\n<i>Italic</i> and <b>bold</b> <u>u</u>\n<font color=\"#ff0000\">Red</font> &amp; a < b\n\n2\n00:00:03,000 --> 00:00:04,000\n{\\an8}Top line\n";
        let cues = parse_srt(input).unwrap();
        assert_eq!(cues[0].text, "Italic and bold u\nRed & a < b");
        assert_eq!(cues[1].text, "Top line");
    }

    #[test]
    fn skips_malformed_blocks_without_failing() {
        let input = "1\n00:00:xx,000 --> 00:00:02,000\nBroken timing\n\n\
                     2\n00:00:05,000 --> 00:00:04,000\nEnds before it starts\n\n\
                     garbage line\n\n\
                     00:00:06,000 --> 00:00:07,000\nNo number\n\
                     4\n00:00:08,000 --> 00:00:09,000\nNo blank line before\n\
                     00:00:10,000 --> 00:00:11,000\n\n\
                     6\n00:00:12,000 --> 00:00:13,000\n42\n";
        let cues = parse_srt(input).unwrap();
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["No number", "No blank line before", "42"]);
        assert!(approx(cues[1].start_secs, 8.0));
    }

    #[test]
    fn sorts_out_of_order_cues_and_handles_empty_input() {
        let input = "2\n00:00:05,000 --> 00:00:06,000\nB\n\n1\n00:00:01,000 --> 00:00:02,000\nA\n";
        let cues = parse_srt(input).unwrap();
        assert_eq!(cues[0].text, "A");
        assert_eq!(cues[1].text, "B");
        assert!(parse_srt("").unwrap().is_empty());
        assert!(parse_srt("\u{feff}").unwrap().is_empty());
    }

    #[test]
    fn accepts_hours_past_99_and_short_fractions() {
        let cues = parse_srt("1\n100:00:00,5 --> 100:00:01,25\nLate\n").unwrap();
        assert!(approx(cues[0].start_secs, 360_000.5));
        assert!(approx(cues[0].end_secs, 360_001.25));
    }
}
