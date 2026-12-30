//! Tolerant SRT/WebVTT subtitle parsing for the local player.
//!
//! This mirrors VLC's subtitle-file approach rather than any VLC C code: the
//! format is detected from the content instead of the file extension, damaged
//! files are parsed permissively, markup/ASS overrides/HTML entities are
//! stripped, and unknown header or NOTE/STYLE/REGION blocks are ignored.
//! Downloading and caching stay elsewhere; this module only turns subtitle
//! bytes into timed text cues.

use veylo_base::error::{bail, Result};

/// Whole-document bound in bytes. Subtitle files are small; larger input is
/// hostile or not a subtitle at all (VLC applies a comparable sanity cap).
pub(crate) const LIMIT: usize = 4 * 1024 * 1024;

/// Retained-cue bound, so damaged or hostile files cannot grow without limit.
const MAX_CUES: usize = 20_000;
/// Inspected-line bound: a 4 MiB file of newlines must not cost unbounded work.
const MAX_LINES: usize = 500_000;
/// Longest retained cue text, in characters.
const MAX_TEXT_CHARS: usize = 500;

/// One timed text cue, ready for the player overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Cue currently being accumulated until the next timing line.
struct Pending {
    start_ms: u64,
    end_ms: u64,
    lines: Vec<(String, bool)>,
    chars: usize,
    capped: bool,
    /// An empty line came after what there is of it, and one stood before the last line there is.
    apart: bool,
    last_apart: bool,
}

/// Parses subtitle bytes as SRT, WebVTT, or a tolerant mixture of both.
///
/// Cues are sorted by start then end; cues with a non-positive duration or no
/// text are dropped. Malformed input is tolerated: whatever timed text can be
/// extracted is returned, and only oversized documents are an error.
#[allow(dead_code)]
pub(crate) fn parse(bytes: &[u8]) -> Result<Vec<Cue>> {
    parse_for_lang(bytes, None)
}

/// [`parse`] with the subtitle's declared language (ISO 639-1/639-2 code or English name), which
/// picks the legacy code page when the document is neither UTF-8 nor UTF-16.
pub(crate) fn parse_for_lang(bytes: &[u8], lang: Option<&str>) -> Result<Vec<Cue>> {
    if bytes.len() > LIMIT {
        bail!("subtitle too large");
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }

    let document = decode_bytes_for_lang(bytes, lang);
    let mut cues: Vec<Cue> = Vec::new();
    let mut pending: Option<Pending> = None;
    let mut line_count = 0usize;

    for raw_line in document.split('\n') {
        line_count += 1;
        if line_count > MAX_LINES || cues.len() >= MAX_CUES {
            break;
        }
        let line = raw_line.trim();
        if line.is_empty() {
            // (It may stand inside a cue: only a new one ends it.)
            if let Some(p) = pending.as_mut() {
                p.apart = true;
            }
            continue;
        }
        let block = |p: &Pending| p.apart && is_block(line);
        if pending.as_ref().is_some_and(block) {
            if let Some(p) = pending.take() {
                push_cue(&mut cues, p);
            }
        }
        if line.contains("-->") {
            if let Some((start_ms, end_ms)) = parse_timing(line) {
                if let Some(mut previous) = pending.take() {
                    // Dense malformed SRT may place the next numeric cue
                    // identifier here without a blank separator. Preserve
                    // ordinary text: it can be the previous cue's final line.
                    let numbered = previous.lines.last().is_some_and(|(_, numeric)| *numeric);
                    if numbered && (previous.lines.len() > 1 || previous.last_apart) {
                        previous.lines.pop();
                    }
                    push_cue(&mut cues, previous);
                }
                pending = Some(Pending {
                    start_ms,
                    end_ms,
                    lines: Vec::new(),
                    chars: 0,
                    capped: false,
                    apart: false,
                    last_apart: false,
                });
                continue;
            }
            // An arrow line that is not a valid timing is plain text inside a
            // cue; outside a cue it is ignored like any other marker line.
        }
        if let Some(p) = pending.as_mut() {
            if p.capped {
                continue;
            }
            let numeric = !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit());
            p.last_apart = std::mem::take(&mut p.apart);
            for part in sanitize_line(line).split('\n') {
                let trimmed = part.trim();
                let n = trimmed.chars().count();
                if p.chars + n > MAX_TEXT_CHARS {
                    let take = MAX_TEXT_CHARS.saturating_sub(p.chars);
                    if take > 0 {
                        p.lines.push((trimmed.chars().take(take).collect(), false));
                        p.chars = MAX_TEXT_CHARS;
                    }
                    p.capped = true;
                    break;
                }
                let sep = usize::from(!p.lines.is_empty());
                p.lines.push((trimmed.to_owned(), numeric));
                p.chars += n + sep;
            }
        }
    }

    if let Some(p) = pending.take() {
        if cues.len() < MAX_CUES {
            push_cue(&mut cues, p);
        }
    }

    cues.sort_by(|a, b| a.start_ms.cmp(&b.start_ms).then(a.end_ms.cmp(&b.end_ms)));
    Ok(cues)
}

/// Whether a WebVTT block that is no cue begins with this line.
fn is_block(line: &str) -> bool {
    let word = line.split_whitespace().next();
    word.is_some_and(|w| matches!(w, "WEBVTT" | "NOTE" | "STYLE" | "REGION"))
}

/// Sanitizes and appends one pending cue, dropping unsound or empty ones.
fn push_cue(cues: &mut Vec<Cue>, pending: Pending) {
    if cues.len() >= MAX_CUES || pending.end_ms <= pending.start_ms {
        return;
    }
    let Some(first) = pending.lines.iter().position(|(line, _)| !line.is_empty()) else {
        return;
    };
    let Some(last) = pending.lines.iter().rposition(|(line, _)| !line.is_empty()) else {
        return;
    };
    let mut text = pending.lines[first..=last]
        .iter()
        .map(|(l, _)| l.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.chars().count() > MAX_TEXT_CHARS {
        text = text.chars().take(MAX_TEXT_CHARS).collect();
    }
    if text.is_empty() {
        return;
    }
    cues.push(Cue {
        start_ms: pending.start_ms,
        end_ms: pending.end_ms,
        text,
    });
}

/// `text` with `\n` at the end of its lines: for `\r\n`, for a `\r` by itself, and for what a file
/// saved several times through a text mode has (`\r\r\n`).
fn line_ends(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('\r') {
        out.push_str(&rest[..i]);
        let after = rest[i..].trim_start_matches('\r');
        let returns = rest.len() - i - after.len();
        rest = after.strip_prefix('\n').unwrap_or(after);
        let lines = if rest.len() < after.len() { 1 } else { returns };
        out.extend(std::iter::repeat_n('\n', lines));
    }
    out.push_str(rest);
    out
}

/// Whether the document is an ASS/SSA script (passed to the player verbatim), in any of the
/// Unicode encodings [`decode_bytes_for_lang`] understands.
pub(crate) fn is_ass(bytes: &[u8]) -> bool {
    // Only the head matters; an even length keeps UTF-16 code units whole.
    let head = &bytes[..bytes.len().min(512)];
    decode_bytes_for_lang(head, None)
        .trim_start()
        .starts_with("[Script Info]")
}

/// Decodes a whole subtitle document: UTF-16 LE/BE (BOM, or the unmistakable NUL pattern of
/// BOM-less UTF-16), UTF-8 with or without BOM, else a legacy Windows code page chosen from the
/// declared language or, without one, detected from the bytes. Every U+FEFF is removed and line
/// endings are normalized to '\n'.
pub(crate) fn decode_bytes_for_lang(bytes: &[u8], lang: Option<&str>) -> String {
    let mut text = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        utf16(rest, false)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        utf16(rest, true)
    } else if let Some(big_endian) = bomless_utf16(bytes) {
        utf16(bytes, big_endian)
    } else {
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        match std::str::from_utf8(bytes) {
            Ok(valid) => valid.to_string(),
            Err(_) => damaged_utf8(bytes).unwrap_or_else(|| {
                let page = legacy_page(bytes, lang);
                bytes.iter().map(|&byte| page.decode(byte)).collect()
            }),
        }
    };
    if text.contains('\u{feff}') {
        text = text.replace('\u{feff}', "");
    }
    if text.contains('\r') {
        text = line_ends(&text);
    }
    text
}

/// A document in the old Windows code page of its declared language, as Unicode text; None for
/// one that is Unicode already, or whose language says nothing about the page. (Then the player
/// reads the bytes: it goes by them alone, and knows more scripts than are listed here.)
pub(crate) fn recoded(bytes: &[u8], lang: Option<&str>) -> Option<String> {
    let lang = lang.filter(|l| !pages_for_lang(l).is_empty())?;
    let marked = [&[0xFF, 0xFE][..], &[0xFE, 0xFF], &[0xEF, 0xBB, 0xBF]];
    if marked.iter().any(|m| bytes.starts_with(m))
        || bomless_utf16(bytes).is_some()
        || std::str::from_utf8(bytes).is_ok()
        || damaged_utf8(bytes).is_some()
    {
        return None;
    }
    let page = legacy_page(bytes, Some(lang));
    Some(bytes.iter().map(|&byte| page.decode(byte)).collect())
}

/// `bytes` as UTF-8 when nearly all of it is: a few stray bytes (a Latin-1
/// credit line in a merged file, a file cut short) must not turn every other
/// accent into rubbish. A stray byte reads as Windows-1252. The
/// player's own file loader (its `subs::charset`) has the same rule. `None` when the
/// text beyond ASCII is not clearly UTF-8.
fn damaged_utf8(bytes: &[u8]) -> Option<String> {
    let (mut good, mut bad) = (0usize, 0usize);
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        good += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        text.push_str(chunk.valid());
        match chunk.invalid() {
            [] => {}
            [byte] => {
                bad += 1;
                text.push(cp1252(*byte));
            }
            // The start of a character that was cut off.
            _ => {
                bad += 1;
                text.push('\u{FFFD}');
            }
        }
    }
    // Legacy text only hits upon a valid sequence now and then.
    (good >= 4 * bad).then_some(text)
}

fn utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or('\u{FFFD}'))
        .collect()
}

/// UTF-16 without a BOM: text subtitles are mostly ASCII (digits, arrows, punctuation), so one
/// byte of nearly every pair is NUL. UTF-8 and legacy subtitles never contain NUL bytes.
fn bomless_utf16(bytes: &[u8]) -> Option<bool> {
    let head = &bytes[..bytes.len().min(4096) & !1];
    let pairs = head.len() / 2;
    if pairs < 8 {
        return None;
    }
    let zero_even = head.iter().step_by(2).filter(|&&b| b == 0).count();
    let zero_odd = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    if zero_odd * 10 >= pairs * 6 && zero_even * 20 <= pairs {
        Some(false)
    } else if zero_even * 10 >= pairs * 6 && zero_odd * 20 <= pairs {
        Some(true)
    } else {
        None
    }
}

/// Legacy single-byte Windows code pages for subtitles that are not Unicode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodePage {
    /// Western European (the historical default).
    W1252,
    /// Central European Latin.
    W1250,
    /// Cyrillic.
    W1251,
    /// Greek.
    W1253,
    /// Turkish.
    W1254,
    /// Hebrew.
    W1255,
    /// Arabic.
    W1256,
}

impl CodePage {
    fn decode(self, byte: u8) -> char {
        if byte < 0x80 {
            return byte as char;
        }
        let table = match self {
            CodePage::W1252 => return cp1252(byte),
            CodePage::W1250 => &CP1250,
            CodePage::W1251 => &CP1251,
            CodePage::W1253 => &CP1253,
            CodePage::W1254 => &CP1254,
            CodePage::W1255 => &CP1255,
            CodePage::W1256 => &CP1256,
        };
        char::from_u32(u32::from(table[usize::from(byte - 0x80)])).unwrap_or('\u{FFFD}')
    }

    /// Letters that are frequent in this page's languages and tell it apart from the other
    /// pages decoding the same bytes (detection only).
    fn telltale_letters(self) -> &'static str {
        match self {
            CodePage::W1252 => "àâäæçèéêëîïñôöùûüœßáíóúãõøåìò¿¡ºª",
            CodePage::W1250 => "ąćęłńśźżčďěňřšťůžőűăşţđ",
            CodePage::W1254 => "ğışĞİŞ",
            CodePage::W1251 => "оеаинтсрвл",
            CodePage::W1253 => "αοιετσνηάέίό",
            CodePage::W1255 => "יוהאלמרבנת",
            CodePage::W1256 => "اليمونهرتب",
        }
    }
}

/// Candidate code pages for a declared subtitle language; empty when the language says nothing
/// about the code page (then the bytes decide).
fn pages_for_lang(lang: &str) -> &'static [CodePage] {
    let lang = lang.trim().to_ascii_lowercase();
    let code = lang.split(['-', '_', ' ']).next().unwrap_or("");
    match code {
        "ru" | "rus" | "russian" | "uk" | "ukr" | "ukrainian" | "be" | "bel" | "belarusian"
        | "bg" | "bul" | "bulgarian" | "mk" | "mac" | "mkd" | "macedonian" | "kk" | "kaz"
        | "ky" | "kir" | "tg" | "tgk" | "mn" | "mon" => &[CodePage::W1251],
        // Serbian and Bosnian subtitles come in either script.
        "sr" | "srp" | "serbian" | "bs" | "bos" | "bosnian" => &[CodePage::W1250, CodePage::W1251],
        "pl" | "pol" | "polish" | "cs" | "cze" | "ces" | "czech" | "sk" | "slo" | "slk"
        | "slovak" | "hu" | "hun" | "hungarian" | "ro" | "rum" | "ron" | "romanian" | "hr"
        | "hrv" | "scr" | "croatian" | "sl" | "slv" | "slovenian" | "sq" | "alb" | "sqi"
        | "albanian" => &[CodePage::W1250],
        "el" | "gre" | "ell" | "greek" => &[CodePage::W1253],
        "tr" | "tur" | "turkish" | "az" | "aze" | "azerbaijani" => &[CodePage::W1254],
        "he" | "heb" | "hebrew" | "iw" | "yi" | "yid" | "yiddish" => &[CodePage::W1255],
        "ar" | "ara" | "arabic" | "fa" | "per" | "fas" | "persian" | "farsi" | "ur" | "urd"
        | "urdu" | "ps" | "pus" | "pashto" => &[CodePage::W1256],
        _ => &[],
    }
}

/// The legacy code page a non-Unicode document most likely uses.
fn legacy_page(bytes: &[u8], lang: Option<&str>) -> CodePage {
    let hinted = lang.map(pages_for_lang).unwrap_or(&[]);
    if let [only] = hinted {
        return *only;
    }
    let candidates: &[CodePage] = if !hinted.is_empty() {
        hinted
    } else {
        // Latin-script languages use high bytes for a minority of letters; Cyrillic, Greek,
        // Hebrew and Arabic text is almost entirely high bytes.
        let high = bytes.iter().filter(|&&b| b >= 0x80).count();
        let latin = bytes.iter().filter(|b| b.is_ascii_alphabetic()).count();
        if high == 0 {
            return CodePage::W1252;
        }
        if high > latin {
            &[
                CodePage::W1251,
                CodePage::W1253,
                CodePage::W1255,
                CodePage::W1256,
            ]
        } else {
            &[CodePage::W1252, CodePage::W1250, CodePage::W1254]
        }
    };
    let mut counts = [0usize; 256];
    for &byte in bytes {
        counts[usize::from(byte)] += 1;
    }
    let score = |page: CodePage| -> usize {
        let telltale = page.telltale_letters();
        (0x80..=0xFFu8)
            .filter(|&byte| counts[usize::from(byte)] > 0)
            .filter(|&byte| {
                let c = page.decode(byte);
                telltale.contains(c) || telltale.contains(c.to_lowercase().next().unwrap_or(c))
            })
            .map(|byte| counts[usize::from(byte)])
            .sum()
    };
    // The first candidate wins a tie.
    let mut best = candidates[0];
    let mut best_score = score(best);
    for &page in &candidates[1..] {
        let page_score = score(page);
        if page_score > best_score {
            best = page;
            best_score = page_score;
        }
    }
    best
}

/// Windows-1252 decoding: the 0x80..=0x9F table plus 0xA0..=0xFF pass-through.
fn cp1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];
    match byte {
        0x80..=0x9F => HIGH[(byte - 0x80) as usize],
        other => other as char,
    }
}

// Bytes 0x80..=0xFF of the Windows code pages (U+FFFD where a page leaves a byte undefined),
// generated from the WHATWG/Unicode mapping tables.
#[rustfmt::skip]
const CP1250: [u16; 128] = [
    0x20AC, 0xFFFD, 0x201A, 0xFFFD, 0x201E, 0x2026, 0x2020, 0x2021,
    0xFFFD, 0x2030, 0x0160, 0x2039, 0x015A, 0x0164, 0x017D, 0x0179,
    0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0xFFFD, 0x2122, 0x0161, 0x203A, 0x015B, 0x0165, 0x017E, 0x017A,
    0x00A0, 0x02C7, 0x02D8, 0x0141, 0x00A4, 0x0104, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0x015E, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x017B,
    0x00B0, 0x00B1, 0x02DB, 0x0142, 0x00B4, 0x00B5, 0x00B6, 0x00B7,
    0x00B8, 0x0105, 0x015F, 0x00BB, 0x013D, 0x02DD, 0x013E, 0x017C,
    0x0154, 0x00C1, 0x00C2, 0x0102, 0x00C4, 0x0139, 0x0106, 0x00C7,
    0x010C, 0x00C9, 0x0118, 0x00CB, 0x011A, 0x00CD, 0x00CE, 0x010E,
    0x0110, 0x0143, 0x0147, 0x00D3, 0x00D4, 0x0150, 0x00D6, 0x00D7,
    0x0158, 0x016E, 0x00DA, 0x0170, 0x00DC, 0x00DD, 0x0162, 0x00DF,
    0x0155, 0x00E1, 0x00E2, 0x0103, 0x00E4, 0x013A, 0x0107, 0x00E7,
    0x010D, 0x00E9, 0x0119, 0x00EB, 0x011B, 0x00ED, 0x00EE, 0x010F,
    0x0111, 0x0144, 0x0148, 0x00F3, 0x00F4, 0x0151, 0x00F6, 0x00F7,
    0x0159, 0x016F, 0x00FA, 0x0171, 0x00FC, 0x00FD, 0x0163, 0x02D9,
];
#[rustfmt::skip]
const CP1251: [u16; 128] = [
    0x0402, 0x0403, 0x201A, 0x0453, 0x201E, 0x2026, 0x2020, 0x2021,
    0x20AC, 0x2030, 0x0409, 0x2039, 0x040A, 0x040C, 0x040B, 0x040F,
    0x0452, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0xFFFD, 0x2122, 0x0459, 0x203A, 0x045A, 0x045C, 0x045B, 0x045F,
    0x00A0, 0x040E, 0x045E, 0x0408, 0x00A4, 0x0490, 0x00A6, 0x00A7,
    0x0401, 0x00A9, 0x0404, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x0407,
    0x00B0, 0x00B1, 0x0406, 0x0456, 0x0491, 0x00B5, 0x00B6, 0x00B7,
    0x0451, 0x2116, 0x0454, 0x00BB, 0x0458, 0x0405, 0x0455, 0x0457,
    0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F,
    0x0420, 0x0421, 0x0422, 0x0423, 0x0424, 0x0425, 0x0426, 0x0427,
    0x0428, 0x0429, 0x042A, 0x042B, 0x042C, 0x042D, 0x042E, 0x042F,
    0x0430, 0x0431, 0x0432, 0x0433, 0x0434, 0x0435, 0x0436, 0x0437,
    0x0438, 0x0439, 0x043A, 0x043B, 0x043C, 0x043D, 0x043E, 0x043F,
    0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447,
    0x0448, 0x0449, 0x044A, 0x044B, 0x044C, 0x044D, 0x044E, 0x044F,
];
#[rustfmt::skip]
const CP1253: [u16; 128] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
    0xFFFD, 0x2030, 0xFFFD, 0x2039, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD,
    0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0xFFFD, 0x2122, 0xFFFD, 0x203A, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD,
    0x00A0, 0x0385, 0x0386, 0x00A3, 0x00A4, 0x00A5, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0xFFFD, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x2015,
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x0384, 0x00B5, 0x00B6, 0x00B7,
    0x0388, 0x0389, 0x038A, 0x00BB, 0x038C, 0x00BD, 0x038E, 0x038F,
    0x0390, 0x0391, 0x0392, 0x0393, 0x0394, 0x0395, 0x0396, 0x0397,
    0x0398, 0x0399, 0x039A, 0x039B, 0x039C, 0x039D, 0x039E, 0x039F,
    0x03A0, 0x03A1, 0xFFFD, 0x03A3, 0x03A4, 0x03A5, 0x03A6, 0x03A7,
    0x03A8, 0x03A9, 0x03AA, 0x03AB, 0x03AC, 0x03AD, 0x03AE, 0x03AF,
    0x03B0, 0x03B1, 0x03B2, 0x03B3, 0x03B4, 0x03B5, 0x03B6, 0x03B7,
    0x03B8, 0x03B9, 0x03BA, 0x03BB, 0x03BC, 0x03BD, 0x03BE, 0x03BF,
    0x03C0, 0x03C1, 0x03C2, 0x03C3, 0x03C4, 0x03C5, 0x03C6, 0x03C7,
    0x03C8, 0x03C9, 0x03CA, 0x03CB, 0x03CC, 0x03CD, 0x03CE, 0xFFFD,
];
#[rustfmt::skip]
const CP1254: [u16; 128] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
    0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0xFFFD, 0xFFFD, 0xFFFD,
    0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD, 0xFFFD, 0x0178,
    0x00A0, 0x00A1, 0x00A2, 0x00A3, 0x00A4, 0x00A5, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0x00AA, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x00AF,
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00B4, 0x00B5, 0x00B6, 0x00B7,
    0x00B8, 0x00B9, 0x00BA, 0x00BB, 0x00BC, 0x00BD, 0x00BE, 0x00BF,
    0x00C0, 0x00C1, 0x00C2, 0x00C3, 0x00C4, 0x00C5, 0x00C6, 0x00C7,
    0x00C8, 0x00C9, 0x00CA, 0x00CB, 0x00CC, 0x00CD, 0x00CE, 0x00CF,
    0x011E, 0x00D1, 0x00D2, 0x00D3, 0x00D4, 0x00D5, 0x00D6, 0x00D7,
    0x00D8, 0x00D9, 0x00DA, 0x00DB, 0x00DC, 0x0130, 0x015E, 0x00DF,
    0x00E0, 0x00E1, 0x00E2, 0x00E3, 0x00E4, 0x00E5, 0x00E6, 0x00E7,
    0x00E8, 0x00E9, 0x00EA, 0x00EB, 0x00EC, 0x00ED, 0x00EE, 0x00EF,
    0x011F, 0x00F1, 0x00F2, 0x00F3, 0x00F4, 0x00F5, 0x00F6, 0x00F7,
    0x00F8, 0x00F9, 0x00FA, 0x00FB, 0x00FC, 0x0131, 0x015F, 0x00FF,
];
#[rustfmt::skip]
const CP1255: [u16; 128] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
    0x02C6, 0x2030, 0xFFFD, 0x2039, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD,
    0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0xFFFD, 0x203A, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD,
    0x00A0, 0x00A1, 0x00A2, 0x00A3, 0x20AA, 0x00A5, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0x00D7, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x00AF,
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00B4, 0x00B5, 0x00B6, 0x00B7,
    0x00B8, 0x00B9, 0x00F7, 0x00BB, 0x00BC, 0x00BD, 0x00BE, 0x00BF,
    0x05B0, 0x05B1, 0x05B2, 0x05B3, 0x05B4, 0x05B5, 0x05B6, 0x05B7,
    0x05B8, 0x05B9, 0xFFFD, 0x05BB, 0x05BC, 0x05BD, 0x05BE, 0x05BF,
    0x05C0, 0x05C1, 0x05C2, 0x05C3, 0x05F0, 0x05F1, 0x05F2, 0x05F3,
    0x05F4, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD, 0xFFFD,
    0x05D0, 0x05D1, 0x05D2, 0x05D3, 0x05D4, 0x05D5, 0x05D6, 0x05D7,
    0x05D8, 0x05D9, 0x05DA, 0x05DB, 0x05DC, 0x05DD, 0x05DE, 0x05DF,
    0x05E0, 0x05E1, 0x05E2, 0x05E3, 0x05E4, 0x05E5, 0x05E6, 0x05E7,
    0x05E8, 0x05E9, 0x05EA, 0xFFFD, 0xFFFD, 0x200E, 0x200F, 0xFFFD,
];
#[rustfmt::skip]
const CP1256: [u16; 128] = [
    0x20AC, 0x067E, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
    0x02C6, 0x2030, 0x0679, 0x2039, 0x0152, 0x0686, 0x0698, 0x0688,
    0x06AF, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x06A9, 0x2122, 0x0691, 0x203A, 0x0153, 0x200C, 0x200D, 0x06BA,
    0x00A0, 0x060C, 0x00A2, 0x00A3, 0x00A4, 0x00A5, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0x06BE, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x00AF,
    0x00B0, 0x00B1, 0x00B2, 0x00B3, 0x00B4, 0x00B5, 0x00B6, 0x00B7,
    0x00B8, 0x00B9, 0x061B, 0x00BB, 0x00BC, 0x00BD, 0x00BE, 0x061F,
    0x06C1, 0x0621, 0x0622, 0x0623, 0x0624, 0x0625, 0x0626, 0x0627,
    0x0628, 0x0629, 0x062A, 0x062B, 0x062C, 0x062D, 0x062E, 0x062F,
    0x0630, 0x0631, 0x0632, 0x0633, 0x0634, 0x0635, 0x0636, 0x00D7,
    0x0637, 0x0638, 0x0639, 0x063A, 0x0640, 0x0641, 0x0642, 0x0643,
    0x00E0, 0x0644, 0x00E2, 0x0645, 0x0646, 0x0647, 0x0648, 0x00E7,
    0x00E8, 0x00E9, 0x00EA, 0x00EB, 0x0649, 0x064A, 0x00EE, 0x00EF,
    0x064B, 0x064C, 0x064D, 0x064E, 0x00F4, 0x064F, 0x0650, 0x00F7,
    0x0651, 0x00F9, 0x0652, 0x00FB, 0x00FC, 0x200E, 0x200F, 0x06D2,
];

/// Splits one timing line ("start --> end [settings]") into millisecond bounds.
fn parse_timing(line: &str) -> Option<(u64, u64)> {
    let (left, right) = line.split_once("-->")?;
    let start_ms = parse_timestamp(left.trim())?;
    // Cue settings such as "align:start position:10%" follow the end stamp.
    let end_token = right.split_whitespace().next()?;
    let end_ms = parse_timestamp(end_token)?;
    Some((start_ms, end_ms))
}

/// Parses [HH:]MM:SS.mmm or [HH:]MM:SS,mmm with 1..=3 fraction digits.
fn parse_timestamp(token: &str) -> Option<u64> {
    let token = token.trim();
    if token.is_empty() || !token.is_ascii() {
        return None;
    }
    let fraction_at = token.find(['.', ','])?;
    let (whole, fraction) = token.split_at(fraction_at);
    let fraction = &fraction[1..];
    if fraction.is_empty() || fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let fraction_ms = match fraction.len() {
        1 => fraction.parse::<u64>().ok()? * 100,
        2 => fraction.parse::<u64>().ok()? * 10,
        _ => fraction.parse::<u64>().ok()?,
    };
    let mut parts = whole.split(':').rev();
    let seconds = parse_clock_part(parts.next()?, 59)?;
    let minutes = parse_clock_part(parts.next()?, 59)?;
    let hours = match parts.next() {
        Some(hours) => {
            if hours.is_empty() || hours.len() > 3 || !hours.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            hours.parse::<u64>().ok()?
        }
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    let total_seconds = hours
        .checked_mul(3_600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    total_seconds.checked_mul(1_000)?.checked_add(fraction_ms)
}

/// Parses one minutes/seconds clock component: one or two digits, at most limit.
fn parse_clock_part(part: &str, limit: u64) -> Option<u64> {
    if part.is_empty() || part.len() > 2 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = part.parse::<u64>().ok()?;
    (value <= limit).then_some(value)
}

/// Cleans one line of cue text: markup, ASS overrides, escapes, entities, controls.
fn sanitize_line(line: &str) -> String {
    let stripped = strip_markup(line);
    let unescaped = decode_escapes(&stripped);
    let decoded = decode_entities(&unescaped);
    clean_controls(&decoded)
}

/// Removes <...> markup tags and {...} ASS/SSA override blocks.
///
/// A < or { that does not open a real tag/override is kept literally, so
/// ordinary text such as 5 < 10 survives.
fn strip_markup(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                let (inner, closed) = take_until(&mut chars, '>', 64);
                if closed && looks_like_tag(&inner) {
                    continue;
                }
                output.push('<');
                output.push_str(&inner);
                if closed {
                    output.push('>');
                }
            }
            '{' => {
                let (inner, closed) = take_until(&mut chars, '}', 512);
                if closed {
                    continue;
                }
                output.push('{');
                output.push_str(&inner);
            }
            _ => output.push(c),
        }
    }
    output
}

/// Collects up to max chars until stop (consumed); reports whether it was found.
fn take_until<I: Iterator<Item = char>>(
    chars: &mut std::iter::Peekable<I>,
    stop: char,
    max: usize,
) -> (String, bool) {
    let mut inner = String::new();
    let mut count = 0usize;
    for c in chars.by_ref() {
        if c == stop {
            return (inner, true);
        }
        inner.push(c);
        count += 1;
        if count >= max {
            break;
        }
    }
    (inner, false)
}

/// Heuristic: does the content of a <...> construct look like markup?
fn looks_like_tag(inner: &str) -> bool {
    let inner = inner.trim_start_matches('/');
    match inner.chars().next() {
        Some(first) if first.is_ascii_alphabetic() => true,
        Some('!') => true,
        // WebVTT timestamp tags, e.g. <00:00:01.500>, start with digits.
        Some(first) if first.is_ascii_digit() => inner.contains(':'),
        _ => false,
    }
}

/// Turns ASS-style \N / \n line breaks into newlines and \h into spaces.
fn decode_escapes(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            output.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('N') | Some('n') => {
                chars.next();
                output.push('\n');
            }
            Some('h') => {
                chars.next();
                output.push(' ');
            }
            _ => output.push('\\'),
        }
    }
    output
}

/// Decodes the HTML entities found in real subtitle files.
///
/// Unknown entities are kept verbatim; numeric entities must be valid Unicode
/// scalar values to be decoded.
fn decode_entities(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            output.push(c);
            continue;
        }
        let mut name = String::new();
        let mut closed = false;
        while let Some(&next) = chars.peek() {
            if next == ';' {
                chars.next();
                closed = true;
                break;
            }
            if next.is_whitespace() || next == '&' || name.len() >= 10 {
                break;
            }
            name.push(next);
            chars.next();
        }
        match (closed, entity_char(&name)) {
            (true, Some(decoded)) => output.push(decoded),
            _ => {
                output.push('&');
                output.push_str(&name);
                if closed {
                    output.push(';');
                }
            }
        }
    }
    output
}

/// Maps one entity name (without & and ;) to its decoded character.
fn entity_char(name: &str) -> Option<char> {
    match name {
        "gt" => return Some('>'),
        "lt" => return Some('<'),
        "amp" => return Some('&'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        "nbsp" => return Some(' '),
        _ => {}
    }
    let digits = name.strip_prefix('#')?;
    if let Some(hex) = digits
        .strip_prefix('x')
        .or_else(|| digits.strip_prefix('X'))
    {
        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
    } else {
        digits.parse::<u32>().ok().and_then(char::from_u32)
    }
}

/// Keeps printable text and newlines; tabs become spaces; other controls vanish.
fn clean_controls(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\n' => output.push('\n'),
            '\t' => output.push(' '),
            _ if c.is_control() => {}
            _ => output.push(c),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(cues: &[Cue]) -> Vec<&str> {
        cues.iter().map(|cue| cue.text.as_str()).collect()
    }

    #[test]
    fn parses_srt_with_indexes_crlf_markup_and_entities() {
        let input = "1\r\n00:00:01,500 --> 00:00:04,250\r\n<i>Hello</i> &amp; welcome\r\nsecond line &gt; third\r\n\r\n2\r\n00:00:05,000 --> 00:00:06,000\r\n<font color=\"red\">Next</font>\r\n";
        let cues = parse(input.as_bytes()).expect("srt parses");
        assert_eq!(cues.len(), 2);
        assert_eq!(
            cues[0],
            Cue {
                start_ms: 1_500,
                end_ms: 4_250,
                text: "Hello & welcome\nsecond line > third".to_string(),
            }
        );
        assert_eq!(cues[1].start_ms, 5_000);
        assert_eq!(cues[1].end_ms, 6_000);
        assert_eq!(cues[1].text, "Next");
    }

    #[test]
    fn parses_reference_opensubtitles_v3_mixed_file() {
        let input = "WEBVTT\n\nheader\n00:00:01.000 --> 00:00:06.000\n&gt;&gt;OpenSubtitles v3+ v0.0.4&lt;&lt;\n<u>=&gt;The.Terminal.2004.720p.BluRay.X264-AMIABLE.srt</u>\n\nWEBVTT\n\n\u{feff}1\n00:00:41.625 --> 00:00:43.252\n<i>United Airlines announcing</i>\n\n2\n00:00:43.335 --> 00:00:46.714\n<i>the arrival of Flight\n9435 from Beijing.</i>";
        let cues = parse(input.as_bytes()).expect("mixed file parses");
        assert_eq!(cues.len(), 3);
        assert_eq!(
            cues[0],
            Cue {
                start_ms: 1_000,
                end_ms: 6_000,
                text:
                    ">>OpenSubtitles v3+ v0.0.4<<\n=>The.Terminal.2004.720p.BluRay.X264-AMIABLE.srt"
                        .to_string(),
            }
        );
        assert_eq!(cues[1].start_ms, 41_625);
        assert_eq!(cues[1].end_ms, 43_252);
        assert_eq!(cues[1].text, "United Airlines announcing");
        assert_eq!(cues[2].start_ms, 43_335);
        assert_eq!(cues[2].end_ms, 46_714);
        assert_eq!(cues[2].text, "the arrival of Flight\n9435 from Beijing.");
    }

    #[test]
    fn skips_vtt_metadata_blocks_and_ignores_cue_settings() {
        let input = "\u{feff}WEBVTT\n\nNOTE this note is ignored\nand so is this line\n\nSTYLE\n::cue { color: yellow }\n\nREGION\nid:fred width:40%\n\nintro\n00:01.000 --> 00:02.500 align:start position:10%\nShort timestamp cue\n\n2\n00:03.000 --> 00:04.000\n<i>Second</i>\n";
        let cues = parse(input.as_bytes()).expect("vtt parses");
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].start_ms, cues[0].end_ms), (1_000, 2_500));
        assert_eq!(cues[0].text, "Short timestamp cue");
        assert_eq!((cues[1].start_ms, cues[1].end_ms), (3_000, 4_000));
        assert_eq!(cues[1].text, "Second");
    }

    #[test]
    fn drops_invalid_cues_and_tolerates_garbage() {
        let input = "not a subtitle at all\n\n1\n00:00:05,000 --> 00:00:04,000\nreversed range\n\n2\n00:00:06,000 --> 00:00:06,000\nzero length\n\n3\n00:00:07,000 --> 00:00:08,000\n   \n\n";
        assert!(parse(input.as_bytes()).expect("tolerant").is_empty());
        assert!(parse(b"").expect("empty input").is_empty());
        assert!(parse(b"\n\n\r\n").expect("blank input").is_empty());
        assert!(parse(b"hello world\nno timestamps here")
            .expect("prose")
            .is_empty());

        let oversized = vec![b'x'; LIMIT + 1];
        let error = parse(&oversized).expect_err("oversized rejected");
        assert_eq!(error.to_string(), "subtitle too large");
    }

    #[test]
    fn a_stray_byte_does_not_garble_a_utf8_document() {
        let mut bytes =
            "1\n00:00:01,000 --> 00:00:02,000\nPerché è così\n\n2\n00:00:03,000 --> 00:00:04,000\n"
                .as_bytes()
                .to_vec();
        bytes.extend(b"Tradotto da Nicol\xF2\n\n");
        bytes.extend("3\n00:00:05,000 --> 00:00:06,000\nPiù su\n".as_bytes());
        for lang in [None, Some("ita"), Some("pol")] {
            let cues = parse_for_lang(&bytes, lang).unwrap();
            let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
            assert_eq!(
                texts,
                ["Perché è così", "Tradotto da Nicolò", "Più su"],
                "{lang:?}"
            );
        }
    }

    #[test]
    fn decodes_cp1252_and_utf8_bom() {
        let windows = b"Caf\xe9\n\n00:00:01,000 --> 00:00:02,000\nCaf\xe9";
        let cues = parse(windows).expect("cp1252");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Café");

        let mut bom = Vec::from(&b"\xef\xbb\xbf"[..]);
        bom.extend_from_slice("1\n00:00:01,000 --> 00:00:02,000\nHel\u{feff}lo\n".as_bytes());
        let cues = parse(&bom).expect("utf-8 bom");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Hello");
    }

    fn encode(page: CodePage, text: &str) -> Vec<u8> {
        text.chars()
            .map(|c| {
                if c.is_ascii() {
                    c as u8
                } else {
                    (0x80..=0xFFu8)
                        .find(|&b| page.decode(b) == c)
                        .unwrap_or_else(|| panic!("{c} not in {page:?}"))
                }
            })
            .collect()
    }

    fn srt(text: &str) -> String {
        format!("1\r\n00:00:01,000 --> 00:00:02,000\r\n{text}\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n{text}\r\n")
    }

    #[test]
    fn decodes_utf16_with_and_without_bom() {
        let text = srt("Привет, мир — ça va?");
        let le: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for (name, bytes) in [
            ("le bom", [&[0xFF, 0xFE][..], &le].concat()),
            ("be bom", [&[0xFE, 0xFF][..], &be].concat()),
            ("le bare", le.clone()),
            ("be bare", be.clone()),
        ] {
            let cues = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(cues.len(), 2, "{name}");
            assert_eq!(cues[0].text, "Привет, мир — ça va?", "{name}");
        }
        let ass: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                "[Script Info]\nTitle: x"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        assert!(is_ass(&ass));
        assert!(is_ass(b"\xef\xbb\xbf  [Script Info]\n"));
        assert!(!is_ass(srt("x").as_bytes()));
    }

    #[test]
    fn language_hint_picks_the_legacy_code_page() {
        let cases = [
            (CodePage::W1251, "rus", "Он сказал, что это неправда."),
            (CodePage::W1250, "pol", "Zażółć gęślą jaźń, proszę."),
            (CodePage::W1250, "cze", "Příliš žluťoučký kůň."),
            (CodePage::W1253, "ell", "Καλημέρα, τι κάνεις;"),
            (CodePage::W1254, "tr", "Işık ağaçta, şimdi gidiyoruz."),
            (CodePage::W1255, "heb", "שלום, מה שלומך היום?"),
            (CodePage::W1256, "ara", "مرحبا، كيف حالك اليوم؟"),
        ];
        for (page, lang, text) in cases {
            let bytes = encode(page, &srt(text));
            let cues = parse_for_lang(&bytes, Some(lang)).unwrap();
            assert_eq!(cues.len(), 2, "{lang}");
            assert_eq!(cues[0].text, text, "{lang}");
        }
        // An unrelated hint keeps the Western default.
        let cues = parse_for_lang(b"00:00:01,000 --> 00:00:02,000\nCaf\xe9", Some("fre")).unwrap();
        assert_eq!(cues[0].text, "Café");
    }

    #[test]
    fn detects_the_script_without_a_language_hint() {
        let cases = [
            (
                CodePage::W1251,
                "Он сказал мне, что они ничего не знают о том, что произошло вчера вечером.",
            ),
            (
                CodePage::W1253,
                "Δεν ξέρω τι να σου πω, αλλά πιστεύω ότι όλα θα πάνε καλά από εδώ και πέρα.",
            ),
            (
                CodePage::W1255,
                "אני לא יודע מה לומר לך, אבל אני מאמין שהכול יהיה בסדר מעכשיו והלאה.",
            ),
            (
                CodePage::W1256,
                "لا أعرف ماذا أقول لك، لكنني أعتقد أن كل شيء سيكون على ما يرام من الآن.",
            ),
            (CodePage::W1250, "Mój błąd, przepraszam. Właśnie tak było."),
            (
                CodePage::W1252,
                "¡Hola! ¿Qué tal? Está aquí, señor. Très bien, à bientôt.",
            ),
        ];
        for (page, text) in cases {
            let bytes = encode(page, &srt(text));
            assert_eq!(legacy_page(&bytes, None), page, "{text}");
            assert_eq!(parse(&bytes).unwrap()[0].text, text);
        }
        // A bilingual hint (Serbian) still chooses between its scripts by content.
        let cyrillic = encode(CodePage::W1251, &srt("Он је рекао да то није истина."));
        assert_eq!(legacy_page(&cyrillic, Some("srp")), CodePage::W1251);
        let latin = encode(CodePage::W1250, &srt("Šta želiš? Čekaj, đače."));
        assert_eq!(legacy_page(&latin, Some("srp")), CodePage::W1250);
    }

    #[test]
    fn strips_ass_overrides_and_decodes_entities() {
        let input = "1\n00:00:01,000 --> 00:00:02,000\n{\\i1}Tom &amp; Jerry{\\i0} &#65;&#x42; &lt;tag&gt; &quot;q&quot; &apos;a&apos; &nbsp;z\n\n2\n00:00:03,000 --> 00:00:04,000\nline one\\Nline two\\nline three\n";
        let cues = parse(input.as_bytes()).expect("markup");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "Tom & Jerry AB <tag> \"q\" 'a'  z");
        assert_eq!(cues[1].text, "line one\nline two\nline three");
    }

    #[test]
    fn sorts_cues_by_start_then_end() {
        let input = "1\n00:00:09,000 --> 00:00:10,000\nlate\n\n2\n00:00:02,000 --> 00:00:04,000\nearly long\n\n3\n00:00:02,000 --> 00:00:03,000\nearly short\n";
        let cues = parse(input.as_bytes()).expect("sorting");
        assert_eq!(texts(&cues), vec!["early short", "early long", "late"]);
        assert_eq!(cues[0].end_ms, 3_000);
        assert_eq!(cues[1].end_ms, 4_000);
        assert_eq!(cues[2].start_ms, 9_000);
    }

    #[test]
    fn parses_hour_timestamps_and_short_forms() {
        let input = "1\n01:02:03,004 --> 02:03:04.500\nhours\n";
        let cues = parse(input.as_bytes()).expect("hours");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 3_723_004);
        assert_eq!(cues[0].end_ms, 7_384_500);
    }

    #[test]
    fn empty_lines_do_not_end_a_cue_and_twice_ended_ones_are_read() {
        let texts = |file: &str| -> Vec<String> {
            let cues = parse(file.as_bytes()).unwrap();
            cues.into_iter().map(|c| c.text).collect()
        };
        let time = "00:00:01,000 --> 00:00:02,000";
        let next = "00:00:03,000 --> 00:00:04,000";
        assert_eq!(
            texts(&format!("1\r\r\n{time}\r\r\nHello\r\r\n\r\r\n")),
            ["Hello"]
        );
        assert_eq!(
            texts(&format!("1\n\n{time}\n\nHello\n\n2\n\n{next}\n\nB")),
            ["Hello", "B"]
        );
        assert_eq!(
            texts(&format!("1\n{time}\n- A\n\n- B\n\n2\n{next}\nC")),
            ["- A\n- B", "C"]
        );
        // A cue without a text has no number for one, and a number may be all of a text.
        assert_eq!(texts(&format!("1\n{time}\n\n2\n{next}\nB")), ["B"]);
        assert_eq!(texts(&format!("{time}\n3\n\n{next}\nB")), ["3", "B"]);
    }

    #[test]
    fn drops_identifier_before_timing_without_blank_line() {
        let input = "1\n00:00:01,000 --> 00:00:02,000\nfirst text\n2\n00:00:03,000 --> 00:00:04,000\nsecond text\n";
        let cues = parse(input.as_bytes()).expect("dense srt");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "first text");
        assert_eq!(cues[1].text, "second text");
    }

    #[test]
    fn preserves_final_text_without_separator_or_identifier() {
        let input = "00:00:01,000 --> 00:00:02,000\nfirst text\n00:00:03,000 --> 00:00:04,000\nsecond text\n";
        let cues = parse(input.as_bytes()).expect("dense cues");
        assert_eq!(texts(&cues), vec!["first text", "second text"]);
    }

    #[test]
    fn caps_cue_text_length() {
        let long = "y".repeat(600);
        let input = format!("1\n00:00:01,000 --> 00:00:02,000\n{long}\n");
        let cues = parse(input.as_bytes()).expect("long text");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text.chars().count(), MAX_TEXT_CHARS);
        assert!(cues[0].text.chars().all(|c| c == 'y'));
    }

    #[test]
    fn bounds_retained_cue_count() {
        let mut input = String::new();
        for index in 0..(MAX_CUES + 25) {
            input.push_str(&format!(
                "{index}\n00:00:01,000 --> 00:00:02,000\ntext {index}\n\n"
            ));
        }
        let cues = parse(input.as_bytes()).expect("many cues");
        assert_eq!(cues.len(), MAX_CUES);
    }
}

#[cfg(test)]
mod recoding_tests {
    use super::recoded;

    #[test]
    fn a_file_in_its_languages_old_page_becomes_unicode_once() {
        // "diyeceğimi sanıyordum" in Windows-1254.
        let turkish = b"diyece\xF0imi san\xFDyordum";
        assert_eq!(
            recoded(turkish, Some("tur")).as_deref(),
            Some("diyeceğimi sanıyordum")
        );
        // Without a language, or with one that says nothing about the page, the bytes stay.
        assert_eq!(recoded(turkish, None), None);
        assert_eq!(recoded(turkish, Some("eng")), None);
        // Unicode stays what it is.
        assert_eq!(recoded("diyeceğimi".as_bytes(), Some("tur")), None);
        assert_eq!(recoded(b"\xFF\xFEa\0b\0", Some("tur")), None);
    }
}
