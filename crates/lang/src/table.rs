// The table of one language, read by the macros while the app is compiled and by the app itself
// (`apps/veylo/src/lang.rs`) for the words it only meets at run time.
//
// Two lines for each entry, the English as the code has it and the translation after "= ":
//
//     Recent searches
//     = Ricerche recenti
//
// Empty lines and lines that start with "# " are left out. "\n" stands for a line break. An English
// line that ends in "##something" is said without that end: it tells two meanings of one word
// apart ("Clear##search", "Clear##history").

/// Every entry in the file's order; `Err` names the line that is not one.
pub fn entries(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut waiting: Option<String> = None;
    for (i, line) in text.lines().enumerate() {
        let at = i + 1;
        if let Some(said) = line.strip_prefix("= ") {
            let Some(english) = waiting.take() else {
                return Err(format!("line {at}: a translation without its English line"));
            };
            out.push((english, said.replace("\\n", "\n")));
        } else if line.trim().is_empty() || line == "#" || line.starts_with("# ") {
            if let Some(english) = waiting {
                return Err(format!("line {at}: no translation for \"{english}\""));
            }
        } else if let Some(english) = waiting {
            return Err(format!("line {at}: no translation for \"{english}\""));
        } else {
            waiting = Some(line.replace("\\n", "\n"));
        }
    }
    match waiting {
        Some(english) => Err(format!("no translation for \"{english}\"")),
        None => Ok(out),
    }
}

/// The English as it is said: without the "##meaning" that tells two uses of a word apart.
pub fn said(english: &str) -> &str {
    english.split_once("##").map_or(english, |(said, _)| said)
}
