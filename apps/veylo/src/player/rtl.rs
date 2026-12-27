//! Lines of scripts that are read from the right (Arabic, Hebrew, Persian, Urdu). egui shapes a run
//! of letters from one font and turns it round, but sets the runs in the order they come, and
//! breaks a line only after that, its end first. So each word is handed over by itself, in the
//! order the words stand on the screen, in lines that are broken already.
use egui::text::{LayoutJob, TextFormat};
use unicode_bidi::{BidiInfo, Level};

/// A letter that is read from the right.
fn from_right(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFE | 0x1_0800..=0x1_0FFF | 0x1_E800..=0x1_EFFF)
        && !c.is_numeric()
}
/// A mark that belongs to the letter before it.
fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x200C..=0x200D)
}
/// The other one of a pair: what opens a bracket in a line read from the right looks to the right.
fn mirrored(c: char) -> char {
    const PAIRS: [(char, char); 6] = [
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('<', '>'),
        ('\u{ab}', '\u{bb}'),
        ('\u{2039}', '\u{203a}'),
    ];
    for (a, b) in PAIRS {
        if c == a {
            return b;
        }
        if c == b {
            return a;
        }
    }
    c
}

/// The letters of one row, each with what it carries, as they stand from left to right: in pieces, of
/// which those that are read from the right are single words, their letters in the order they are
/// read in. A word that carries two things (its end in bold) is two pieces. `rtl`: the line is read
/// from the right.
fn as_seen<T: Copy + PartialEq>(row: &[(char, T)], rtl: bool) -> Vec<Vec<(char, T)>> {
    let text: String = row.iter().map(|(c, _)| *c).collect();
    let level = if rtl { Level::rtl() } else { Level::ltr() };
    let info = BidiInfo::new(&text, Some(level));
    let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    let mut out: Vec<Vec<(char, T)>> = Vec::new();
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let first = starts.partition_point(|at| *at < run.start);
            let last = starts.partition_point(|at| *at < run.end);
            let letters = &row[first..last];
            if levels[run.start].is_ltr() {
                out.push(letters.to_vec());
                continue;
            }
            // Its words, the last first; what stands between them sign by sign.
            let mut words: Vec<Vec<(char, T)>> = Vec::new();
            let mut in_word = false;
            for (c, carried) in letters {
                let joins = from_right(*c) || in_word && is_mark(*c);
                match words.last_mut() {
                    Some(word) if joins && in_word && word[0].1 == *carried => {
                        word.push((*c, *carried));
                    }
                    _ => words.push(vec![(mirrored(*c), *carried)]),
                }
                in_word = joins;
            }
            out.extend(words.into_iter().rev());
        }
    }
    out
}

/// `job` with every line that is read from the right as it is to stand; one without any is as it
/// was. `wide`: how wide a piece of text is.
pub(super) fn in_order(job: LayoutJob, wide: impl Fn(&str, &TextFormat) -> f32) -> LayoutJob {
    if !job.text.chars().any(from_right) {
        return job;
    }
    let style_at = |at: usize| {
        let holds =
            |s: &egui::text::LayoutSection| s.byte_range.start.0 <= at && at < s.byte_range.end.0;
        job.sections.iter().position(holds).unwrap_or(0)
    };
    let letters: Vec<(char, usize)> = (job.text.char_indices())
        .map(|(at, c)| (c, style_at(at)))
        .collect();
    let mut out = Pieces {
        job: LayoutJob {
            halign: job.halign,
            wrap: job.wrap,
            ..LayoutJob::default()
        },
        styles: &job,
        odd: false,
    };
    for (n, line) in letters.split(|(c, _)| *c == '\n').enumerate() {
        if n > 0 {
            out.add(&[('\n', line.first().map_or(0, |l| l.1))]);
        }
        if !line.iter().any(|(c, _)| from_right(*c)) {
            out.add(line);
            continue;
        }
        // The way a line is read is that of its first letter.
        let first = line.iter().find(|(c, _)| c.is_alphabetic());
        let rtl = first.is_some_and(|(c, _)| from_right(*c));
        let measure = |word: &[(char, usize)]| -> f32 {
            let parts = word.chunk_by(|a, b| a.1 == b.1);
            let width = |part: &[(char, usize)]| {
                let text: String = part.iter().map(|(c, _)| *c).collect();
                job.sections
                    .get(part[0].1)
                    .map_or(0., |s| wide(&text, &s.format))
            };
            parts.map(width).sum()
        };
        // (A little less than there is: what is measured word by word is not broken again.)
        for (n, row) in broken(line, 0.98 * job.wrap.max_width, measure).enumerate() {
            if n > 0 {
                out.add(&[('\n', row[0].1)]);
            }
            for word in as_seen(row, rtl) {
                out.add(&word);
            }
        }
    }
    out.job
}
/// A job made of pieces that egui shapes one by one.
struct Pieces<'a> {
    job: LayoutJob,
    styles: &'a LayoutJob,
    odd: bool,
}
impl Pieces<'_> {
    fn add(&mut self, piece: &[(char, usize)]) {
        for part in piece.chunk_by(|a, b| a.1 == b.1) {
            let text: String = part.iter().map(|(c, _)| *c).collect();
            let style = self.styles.sections.get(part[0].1);
            let mut format = style.map(|s| s.format.clone()).unwrap_or_default();
            // Two of the same style would become one again: they differ in what is not seen.
            format.expand_bg = if self.odd { 0. } else { 1. };
            self.odd = !self.odd;
            self.job.append(&text, 0., format);
        }
    }
}
/// The rows `line` is broken into, none wider than `room` unless a single word is.
fn broken<T>(
    line: &[(char, T)],
    room: f32,
    wide: impl Fn(&[(char, T)]) -> f32,
) -> impl Iterator<Item = &[(char, T)]> {
    let mut rows: Vec<&[(char, T)]> = Vec::new();
    let (mut from, mut at, mut width) = (0, 0, 0.);
    for word in line.split_inclusive(|(c, _)| *c == ' ') {
        let w = wide(word);
        if at > from && width + w > room {
            rows.push(&line[from..at]);
            (from, width) = (at, 0.);
        }
        (at, width) = (at + word.len(), width + w);
    }
    rows.push(&line[from..]);
    rows.into_iter().filter(|r| !r.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(text: &str, rtl: bool) -> String {
        let row: Vec<(char, ())> = text.chars().map(|c| (c, ())).collect();
        as_seen(&row, rtl)
            .into_iter()
            .flatten()
            .map(|(c, _)| c)
            .collect()
    }

    /// Regression: the words of a line in Hebrew or Arabic stood in the wrong order.
    #[test]
    fn words_read_from_the_right_stand_from_the_right() {
        // (Each word stays as it is read: egui turns it round.)
        let (a, b) = (
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd}",
            "\u{5e2}\u{5d5}\u{5dc}\u{5dd}",
        );
        assert_eq!(seen(&format!("{a} {b}"), true), format!("{b} {a}"));
        assert_eq!(seen(&format!("{a}, ({b})!"), true), format!("!({b}) ,{a}"));
        // A number and a name in another script are read as ever.
        let line = format!("{a} 2024 {b} John Smith");
        assert_eq!(seen(&line, true), format!("John Smith {b} 2024 {a}"));
        // The same words in a line that is read from the left keep their place in it.
        let line = format!("He said {a} {b} twice");
        assert_eq!(seen(&line, false), format!("He said {b} {a} twice"));
        assert_eq!(seen("Nothing (here) moves", false), "Nothing (here) moves");
        assert!(!from_right('5') && from_right('\u{627}'));
        // The comma after a word in bold, which is not, stands to its left.
        let (bold, plain) = (
            "\u{628}\u{62e}\u{64a}\u{631}",
            "\u{60c} \u{634}\u{643}\u{631}",
        );
        let carried = |text: &str, n: u8| text.chars().map(|c| (c, n)).collect::<Vec<_>>();
        let row = [carried(bold, 1), carried(plain, 0)].concat();
        let pieces: Vec<String> = as_seen(&row, true)
            .iter()
            .map(|p| p.iter().map(|(c, _)| *c).collect())
            .collect();
        assert_eq!(pieces, ["\u{634}\u{643}\u{631}", " ", "\u{60c}", bold]);
    }

    #[test]
    fn a_long_line_is_broken_first_and_put_in_order_then() {
        let ctx = egui::Context::default();
        let _ = crate::run_headless(&ctx, Default::default(), |ui| {
            // Twelve words, each of its own letter.
            let letter = |i: u32| char::from_u32(0x5d0 + i).unwrap();
            let words: Vec<String> = (0..12).map(|i| String::from(letter(i)).repeat(4)).collect();
            let text = format!("{}\nplain words", words.join(" "));
            let font = egui::FontId::proportional(20.);
            let job = LayoutJob::simple(text, font, egui::Color32::WHITE, 200.);
            let painter = ui.painter();
            let wide = |text: &str, format: &TextFormat| {
                let job = LayoutJob::single_section(text.to_owned(), format.clone());
                painter.layout_job(job).size().x
            };
            let galley = painter.layout_job(in_order(job, wide));
            let rows: Vec<String> = (galley.rows.iter())
                .map(|r| {
                    r.glyphs
                        .iter()
                        .map(|g| g.chr)
                        .collect::<String>()
                        .trim()
                        .to_owned()
                })
                .collect();
            assert!(rows.len() > 3, "{rows:?}");
            assert_eq!(rows.last().map(String::as_str), Some("plain words"));
            // Read from the right, row after row, the words come in their order. (egui lists a
            // letter turned round more than once.)
            let mut read = vec![];
            for row in &rows[..rows.len() - 1] {
                read.extend(
                    row.split_whitespace()
                        .rev()
                        .filter_map(|w| w.chars().next()),
                );
            }
            assert_eq!(read, (0..12).map(letter).collect::<Vec<_>>());
            assert!(galley.size().x <= 201.);
        });
    }
}
