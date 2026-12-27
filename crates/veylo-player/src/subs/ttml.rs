//! TTML subtitles (`.ttml`, `.dfxp`, IMSC): an XML document whose paragraphs
//! say when they are shown. Streams give them whole or one document a
//! segment.

use super::vtt::VttCue;
use crate::xml::{local_name, XmlEvent, XmlScanner};
use crate::Result;

/// How the times of a document count.
struct Clock {
    frames: f64,
    ticks: f64,
}

/// An element that is open: from when on what is in it counts, and whether
/// it is a paragraph, and in italics.
struct Open {
    name: String,
    begins: f64,
    ends: Option<f64>,
    italic: bool,
}

/// Whether `text` is such a document.
pub(crate) fn is_ttml(text: &str) -> bool {
    let start = text.trim_start_matches('\u{feff}').trim_start();
    if !start.starts_with('<') {
        return false;
    }
    let mut end = start.len().min(4096);
    while !start.is_char_boundary(end) {
        end -= 1;
    }
    let head = &start[..end];
    head.contains("<tt ")
        || head.contains("<tt>")
        || head.contains(":tt ")
        || head.contains("<tt\n")
}

fn attribute<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = attrs.iter().find(|(k, _)| local_name(k) == name);
    found.map(|(_, v)| v.trim())
}

impl Clock {
    fn of(attrs: &[(String, String)]) -> Self {
        let number = |name| {
            attribute(attrs, name)?
                .parse::<f64>()
                .ok()
                .filter(|n| *n > 0.0)
        };
        let frames = number("frameRate").unwrap_or(30.0);
        let multiplier = attribute(attrs, "frameRateMultiplier").and_then(|m| {
            let (n, d) = m.split_once([' ', ':'])?;
            let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
            (n > 0.0 && d > 0.0).then_some(n / d)
        });
        let frames = frames * multiplier.unwrap_or(1.0);
        Self {
            frames,
            ticks: number("tickRate").unwrap_or(if number("frameRate").is_some() {
                frames
            } else {
                1.0
            }),
        }
    }

    /// `01:02:03.4`, `01:02:03:12` (frames), or a number with its unit.
    fn secs(&self, time: &str) -> Option<f64> {
        let time = time.trim();
        if time.contains(':') {
            let mut parts = time.split(':');
            let mut next = || parts.next()?.parse::<f64>().ok();
            let (hours, minutes, secs) = (next()?, next()?, next()?);
            let frames = next().unwrap_or(0.0);
            let secs = hours * 3600.0 + minutes * 60.0 + secs + frames / self.frames;
            return secs.is_finite().then_some(secs);
        }
        let unit = time.find(|c: char| c.is_ascii_alphabetic())?;
        let count = time[..unit].trim().parse::<f64>().ok()?;
        let secs = match &time[unit..] {
            "h" => count * 3600.0,
            "m" => count * 60.0,
            "s" => count,
            "ms" => count / 1000.0,
            "f" => count / self.frames,
            "t" => count / self.ticks,
            _ => return None,
        };
        secs.is_finite().then_some(secs)
    }
}

/// The lines of a document, by their beginning.
pub(crate) fn read_cues(text: &str) -> Result<Vec<VttCue>> {
    let mut scanner = XmlScanner::with_spaces(text.trim_start_matches('\u{feff}'));
    let mut clock = Clock {
        frames: 30.0,
        ticks: 1.0,
    };
    let mut open: Vec<Open> = Vec::new();
    // The paragraph under way: its times, and its text so far.
    let mut line: Option<(f64, Option<f64>, String)> = None;
    let mut cues: Vec<VttCue> = Vec::new();
    while let Some(event) = scanner.next_event()? {
        match event {
            XmlEvent::Start {
                name,
                attrs,
                self_closing,
            } => {
                let name = local_name(&name).to_string();
                if name == "tt" {
                    clock = Clock::of(&attrs);
                }
                if let (Some((.., text)), "br") = (&mut line, &*name) {
                    text.push('\n');
                }
                // Times count from those of what they are in.
                let from = open.last().map_or(0.0, |o| o.begins);
                let until = open.last().and_then(|o| o.ends);
                let time = |name| attribute(&attrs, name).and_then(|t| clock.secs(t));
                let begins = from + time("begin").unwrap_or(0.0);
                let ends = time("dur")
                    .map(|d| begins + d)
                    .or(time("end").map(|e| from + e));
                let ends = match (ends, until) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let italic = attribute(&attrs, "fontStyle") == Some("italic");
                if name == "p" {
                    line = Some((begins, ends, String::new()));
                }
                if self_closing {
                    continue;
                }
                if let (true, Some((.., text))) = (italic, &mut line) {
                    text.push_str("<i>");
                }
                open.push(Open {
                    name,
                    begins,
                    ends,
                    italic,
                });
            }
            XmlEvent::Text(text) => {
                // (What describes the document has paragraphs of no time.)
                if let Some((.., line)) = &mut line {
                    push_text(line, &text);
                }
            }
            XmlEvent::End(name) => {
                let Some(closed) = open.pop() else { break };
                if closed.name != local_name(&name) {
                    break;
                }
                if let (true, Some((.., text))) = (closed.italic, &mut line) {
                    text.push_str("</i>");
                }
                if closed.name != "p" {
                    continue;
                }
                let Some((begins, ends, text)) = line.take() else {
                    continue;
                };
                let lines = text.split('\n').map(str::trim).filter(|l| !l.is_empty());
                let text = lines.collect::<Vec<_>>().join("\n");
                let empty = text
                    .replace("<i>", "")
                    .replace("</i>", "")
                    .trim()
                    .is_empty();
                if let Some(ends) = ends.filter(|e| *e > begins && !empty) {
                    cues.push(VttCue {
                        start_secs: begins,
                        end_secs: ends,
                        settings: String::new(),
                        text,
                    });
                }
            }
        }
    }
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(cues)
}

/// Adds `text` to `line` the way XML means it: line breaks and runs of spaces
/// are one space, and what looks like a tag is none.
fn push_text(line: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            c if c.is_whitespace() => {
                if !line.ends_with([' ', '\n']) {
                    line.push(' ');
                }
            }
            '<' => line.push_str("&lt;"),
            '&' => line.push_str("&amp;"),
            c => line.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_are_lines() {
        let doc = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttp="http://www.w3.org/ns/ttml#parameter"
    xmlns:tts="http://www.w3.org/ns/ttml#styling" ttp:frameRate="25" ttp:tickRate="10000000">
  <head><metadata><ttm:title>Not a line</ttm:title></metadata></head>
  <body><div begin="10s">
    <p begin="00:00:01.500" end="00:00:03:05">One
       <span tts:fontStyle="italic">two</span> <span>three</span><br/>four &amp; &lt;five&gt;</p>
    <p begin="50000000t" dur="2s">six</p>
    <p begin="8s" end="9s">  <br/> </p>
    <p>no time</p>
  </div>
  <p begin="1500ms" end="2s">zero</p></body></tt>"#;
        assert!(is_ttml(doc) && !is_ttml("WEBVTT\n\n<tt >") && !is_ttml("<b>1</b>"));
        let cues = read_cues(doc).unwrap();
        let told: Vec<(f64, f64, &str)> = cues
            .iter()
            .map(|c| (c.start_secs, c.end_secs, &*c.text))
            .collect();
        assert_eq!(
            told,
            [
                (1.5, 2.0, "zero"),
                (11.5, 13.2, "One <i>two</i> three\nfour &amp; &lt;five>"),
                (15.0, 17.0, "six"),
            ]
        );
        assert!(read_cues("<tt><body><p begin='1s' end='2s'>x")
            .unwrap()
            .is_empty());
        assert!(read_cues("<tt a=").is_err());
        // As a file of its own, too.
        let cues = crate::subs::parse_subtitle_text_styled(doc, Some("ttml")).unwrap();
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[1].cue.text, "One two three\nfour & <five>");
        // What is no time leaves its paragraph out.
        let odd = "<tt><body><p begin='nan:0:0' end='inf:0:0'>x</p><p begin='1s' end='2s'>y</p></body></tt>";
        assert_eq!(read_cues(odd).unwrap().len(), 1);
    }
}
