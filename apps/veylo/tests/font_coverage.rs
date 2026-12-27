//! Every character the UI source can draw has a glyph in the app's fonts.
//!
//! A character no font in egui's chain covers is drawn as a replacement box (a missing arrow
//! glyph once shipped that way). This test reads every string and char literal in `src/`
//! (comments and `#[cfg(test)]` modules left out), and asks egui itself, with the same font
//! chain `src/app/view.rs` installs (its `include_bytes!` list of `assets/*.ttf` first, then
//! egui's default fonts), whether it can draw each character.
//!
//! Characters that only take part in matching provider text and are never drawn by the app are
//! listed in `NOT_DRAWN`, each with the file that uses them and why.
use egui::epaint::text::{FontData, FontDefinitions, FontFamily, FontId, Fonts};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// (file under src/, characters, why they are never drawn).
const NOT_DRAWN: &[(&str, &str, &str)] = &[
    (
        "tracks.rs",
        "コメンタリー音声解説副音声코멘터리음성해설评论音轨評論音軌导评導評口述影像",
        "keywords that recognise commentary and audio-description tracks by the names providers
         give them; matched against track titles, never drawn",
    ),
    (
        "backend/release.rs",
        "【】〔〕",
        "brackets around a site's name in front of a release's, looked for and never drawn",
    ),
    (
        "addons.rs",
        "日本語한국어中文",
        "how add-ons write a language in its own letters, looked for in their text; what is drawn
         is its English or Italian name",
    ),
];

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs")
            // Modules of tests in a file of their own.
            && !path.file_stem().is_some_and(|n| n.to_string_lossy().ends_with("tests"))
        {
            out.push(path);
        }
    }
}

/// The text of every string and char literal outside comments and `#[cfg(test)]` modules, with
/// its line number. Escapes (`\u{2192}`, `\n`, ...) are decoded. Byte literals are skipped.
fn literals(src: &str) -> Vec<(usize, String)> {
    let s: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut depth: i32 = 0;
    // Brace depth at which a #[cfg(test)] module's block opened; literals inside are skipped.
    let mut test_mod: Option<i32> = None;
    let mut pending_test_attr = false;
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let advance = |i: &mut usize, line: &mut usize, n: usize| {
        for _ in 0..n {
            if s.get(*i) == Some(&'\n') {
                *line += 1;
            }
            *i += 1;
        }
    };
    while i < s.len() {
        let c = s[i];
        let next = s.get(i + 1).copied();
        let prev_ident = i > 0 && is_ident(s[i - 1]);
        // Comments.
        if c == '/' && next == Some('/') {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut nest = 0;
            while i < s.len() {
                if s[i] == '/' && s.get(i + 1) == Some(&'*') {
                    nest += 1;
                    advance(&mut i, &mut line, 2);
                } else if s[i] == '*' && s.get(i + 1) == Some(&'/') {
                    nest -= 1;
                    advance(&mut i, &mut line, 2);
                    if nest == 0 {
                        break;
                    }
                } else {
                    advance(&mut i, &mut line, 1);
                }
            }
            continue;
        }
        // Attributes that open a test-only module.
        if c == '#' && s[i..].iter().take(12).collect::<String>() == "#[cfg(test)]" {
            pending_test_attr = true;
            advance(&mut i, &mut line, 12);
            continue;
        }
        if c == '{' {
            if pending_test_attr && test_mod.is_none() {
                test_mod = Some(depth);
            }
            pending_test_attr = false;
            depth += 1;
            advance(&mut i, &mut line, 1);
            continue;
        }
        if c == '}' {
            depth -= 1;
            if test_mod == Some(depth) {
                test_mod = None;
            }
            advance(&mut i, &mut line, 1);
            continue;
        }
        if c == ';' {
            // `#[cfg(test)] use ...;` or a test-only item without a block.
            pending_test_attr = false;
        }
        // Literal prefixes: b"", b'', br"", r"", r#""#, c"".
        let (byte, raw, skip) = if prev_ident {
            (false, false, 0)
        } else {
            match (c, next, s.get(i + 2).copied()) {
                ('b', Some('r'), Some('"' | '#')) => (true, true, 2),
                ('b', Some('"' | '\''), _) => (true, false, 1),
                ('r', Some('"'), _) | ('r', Some('#'), Some('"' | '#')) => (false, true, 1),
                ('c', Some('"'), _) => (false, false, 1),
                _ => (false, false, 0),
            }
        };
        let start = i + skip;
        let start_line = line;
        if raw {
            let mut j = start;
            let mut hashes = 0;
            while s.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if s.get(j) != Some(&'"') {
                advance(&mut i, &mut line, 1);
                continue;
            }
            j += 1;
            let body_start = j;
            loop {
                if j >= s.len() {
                    break;
                }
                if s[j] == '"' && (0..hashes).all(|k| s.get(j + 1 + k) == Some(&'#')) {
                    break;
                }
                j += 1;
            }
            let text: String = s[body_start..j.min(s.len())].iter().collect();
            if !byte && test_mod.is_none() {
                out.push((start_line, text));
            }
            let len = (j + 1 + hashes).min(s.len()) - i;
            advance(&mut i, &mut line, len);
            continue;
        }
        let quote = s.get(start).copied();
        let is_string = quote == Some('"');
        let is_char = quote == Some('\'')
            && !prev_ident
            && (s.get(start + 1) == Some(&'\\')
                || (s.get(start + 1).is_some_and(|&x| x != '\'')
                    && s.get(start + 2) == Some(&'\'')));
        if !(is_string || is_char) {
            advance(&mut i, &mut line, 1);
            continue;
        }
        let close = if is_string { '"' } else { '\'' };
        let mut j = start + 1;
        let mut text = String::new();
        while j < s.len() && s[j] != close {
            if s[j] == '\\' {
                match s.get(j + 1).copied() {
                    Some('n') | Some('r') | Some('t') | Some('0') | Some('\\') | Some('"')
                    | Some('\'') => {
                        text.push(match s[j + 1] {
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            '0' => '\0',
                            x => x,
                        });
                        j += 2;
                    }
                    Some('x') => {
                        let hex: String = s[j + 2..(j + 4).min(s.len())].iter().collect();
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            text.push(ch);
                        }
                        j += 4;
                    }
                    Some('u') => {
                        let end = s[j..]
                            .iter()
                            .position(|&x| x == '}')
                            .map_or(s.len(), |p| j + p);
                        let hex: String = s[j + 3..end].iter().filter(|&&x| x != '_').collect();
                        if let Some(ch) =
                            u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                        {
                            text.push(ch);
                        }
                        j = end + 1;
                    }
                    Some('\n') => {
                        // Line continuation: the newline and the next line's indentation vanish.
                        j += 1;
                        while j < s.len() && s[j].is_whitespace() {
                            j += 1;
                        }
                    }
                    _ => j += 1,
                }
            } else {
                text.push(s[j]);
                j += 1;
            }
        }
        if !byte && test_mod.is_none() {
            out.push((start_line, text));
        }
        let len = (j + 1).min(s.len()) - i;
        advance(&mut i, &mut line, len);
    }
    out
}

/// The font chain src/app/view.rs installs: its bundled faces first, then egui's defaults.
fn app_fonts() -> (Fonts, Vec<String>) {
    let view = manifest_dir().join("src/app/view.rs");
    let text = std::fs::read_to_string(&view).expect("src/app/view.rs");
    let mut defs = FontDefinitions::default();
    let mut names = Vec::new();
    for (k, _) in text.match_indices("include_bytes!(\"") {
        let rest = &text[k + "include_bytes!(\"".len()..];
        let rel = &rest[..rest.find('"').unwrap()];
        if !rel.ends_with(".ttf") && !rel.ends_with(".otf") {
            continue;
        }
        let path = view.parent().unwrap().join(rel);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = Path::new(rel)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .to_string();
        defs.font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
        names.push(name);
    }
    assert!(
        names.len() >= 2,
        "found {} bundled fonts in src/app/view.rs; did the font setup move?",
        names.len()
    );
    let chain = defs.families.get_mut(&FontFamily::Proportional).unwrap();
    for (n, name) in names.iter().enumerate() {
        chain.insert(n, name.clone());
    }
    (Fonts::new(Default::default(), defs), names)
}

#[test]
fn every_character_in_the_ui_source_has_a_glyph() {
    let (mut fonts, names) = app_fonts();
    let font = FontId::new(16.0, FontFamily::Proportional);
    let src = manifest_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(
        files.len() > 10,
        "only {} source files under src/",
        files.len()
    );
    // Missing character -> places it is used.
    let mut missing: BTreeMap<char, Vec<String>> = BTreeMap::new();
    let mut checked = std::collections::BTreeSet::new();
    for file in &files {
        let rel = file
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).unwrap();
        for (line, lit) in literals(&text) {
            for ch in lit.chars() {
                // ASCII control characters are never meant to be drawn (\n, \t, \0, ESC ...).
                if ch.is_control() {
                    continue;
                }
                if NOT_DRAWN
                    .iter()
                    .any(|(f, chars, _)| rel == *f && chars.contains(ch))
                {
                    continue;
                }
                checked.insert(ch);
                if !fonts.has_glyph(&font, ch) {
                    let places = missing.entry(ch).or_default();
                    if places.len() < 4 {
                        places.push(format!("src/{rel}:{line}"));
                    }
                }
            }
        }
    }
    println!(
        "{} distinct characters checked against {:?} + egui's default fonts",
        checked.len(),
        names
    );
    let report: Vec<String> = missing
        .iter()
        .map(|(ch, places)| format!("  U+{:04X} {:?} at {}", *ch as u32, ch, places.join(", ")))
        .collect();
    assert!(
        report.is_empty(),
        "{} character(s) in UI strings have no glyph in the app's fonts (they draw as a box):\n{}\n\
         Use a character the fonts have, draw it as an icon, or, if the literal is never drawn,\n\
         add it to NOT_DRAWN in tests/font_coverage.rs with the reason.",
        report.len(),
        report.join("\n")
    );
}

#[test]
fn the_literal_scanner_reads_escapes_and_skips_comments_and_tests() {
    let src = r##"
// "→ in a comment"
/* "also ← here" */
const A: &str = "a\u{2192}b";
const B: char = '←';
const C: &str = r#"raw "quoted" ✓"#;
fn f<'a>(x: &'a str) -> &'a str { x }
const D: &[u8] = b"bytes";
#[cfg(test)]
mod tests {
    const T: &str = "⚠ test only";
    fn g() { let _ = "nested {"; }
}
const E: &str = "after \
                 continuation";
"##;
    let lits: Vec<String> = literals(src).into_iter().map(|(_, t)| t).collect();
    assert_eq!(
        lits,
        vec!["a→b", "←", "raw \"quoted\" ✓", "after continuation"]
    );
}
