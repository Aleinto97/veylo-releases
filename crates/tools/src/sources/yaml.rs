//! Whether a workflow can be read: as much of YAML as they are written in. What GitHub cannot read it does not run, and
//! hardly says so.

/// What is wrong, and in which line.
pub fn wrong(text: &str) -> Vec<(usize, String)> {
    let mut wrong = Vec::new();
    // Those that are open: how far in, whether it is a list, and the names that were there.
    let mut open: Vec<(usize, bool, Vec<String>)> = Vec::new();
    // Lines of a text that goes on for as long as they stand further in than this.
    let mut block = None;
    // Brackets, or a text in quotes, that go on in the next line.
    let mut left = 0_i32;
    for (at, line) in text.lines().enumerate() {
        let at = at + 1;
        let mut say = |why: &str| wrong.push((at, why.to_owned()));
        let bare = line.trim_start();
        let mut far = line.len() - bare.len();
        if bare.trim_end().is_empty() {
            continue;
        }
        if block.is_some_and(|block| far > block) {
            continue;
        }
        block = None;
        if bare.starts_with('#') {
            continue;
        }
        if line[..far].contains('\t') {
            say("a tab where only spaces may stand");
            continue;
        }
        if left > 0 {
            left += brackets(bare);
            continue;
        }
        // What begins here ends what stood further in.
        open.retain(|(inside, ..)| *inside <= far);
        let mut rest = bare;
        // (A list may stand as far in as its name.)
        while let Some(item) = rest.strip_prefix("- ").or((rest == "-").then_some("")) {
            open.retain(|(inside, list, _)| *inside < far || *inside == far && *list);
            if !open.iter().any(|(inside, list, _)| *inside == far && *list) {
                open.push((far, true, Vec::new()));
            }
            let next = item.trim_start();
            far += rest.len() - next.len();
            rest = next;
        }
        if rest.is_empty() || rest.starts_with('#') {
            continue;
        }
        let value = match name(rest) {
            Some((name, value)) => {
                open.retain(|(inside, list, _)| *inside < far || *inside == far && !list);
                match open.iter_mut().find(|(inside, ..)| *inside == far) {
                    Some((_, _, names)) if names.contains(&name) => {
                        say("a name that is there already")
                    }
                    Some((_, _, names)) => names.push(name),
                    None => open.push((far, false, vec![name])),
                }
                value
            }
            // (One of a list.)
            None if far > line.len() - bare.len()
                || open.last().is_some_and(|(_, list, _)| *list) =>
            {
                rest
            }
            None => {
                say("neither a name nor one of a list");
                continue;
            }
        };
        let value = value.trim();
        if value.starts_with(['|', '>']) {
            block = Some(line.len() - bare.len());
            continue;
        }
        match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                if !closes(value, quote) {
                    say("quotes that do not end, or something behind them");
                }
            }
            Some('{' | '[') => left = brackets(value),
            Some('@' | '`' | '%' | '&' | '*' | '!') => say("a value that has to stand in quotes"),
            Some(_) => {
                let value = value.split(" #").next().unwrap_or(value);
                if value.contains(": ") || value.ends_with(':') {
                    say("a colon in a value that does not stand in quotes");
                }
            }
            None => {}
        }
    }
    if left > 0 {
        wrong.push((text.lines().count(), "brackets that do not close".into()));
    }
    wrong
}
/// The name in front of a colon, and what stands behind it.
fn name(text: &str) -> Option<(String, &str)> {
    if let Some(quote) = text
        .chars()
        .next()
        .filter(|quote| matches!(quote, '"' | '\''))
    {
        let end = 1 + text[1..].find(quote)?;
        let value = text[end + 1..].strip_prefix(':')?;
        return Some((text[1..end].to_owned(), value));
    }
    if text.starts_with(['{', '[']) {
        return None;
    }
    let end = text
        .find(": ")
        .or_else(|| text.strip_suffix(':').map(str::len))?;
    let is_name = !text[..end].contains([' ', '#'])
        || text[..end]
            .chars()
            .all(|c| c.is_alphanumeric() || " -_".contains(c));
    is_name.then(|| (text[..end].to_owned(), &text[end + 1..]))
}
/// Whether a text in quotes ends where it should.
fn closes(value: &str, quote: char) -> bool {
    let mut letters = value.char_indices().skip(1).peekable();
    while let Some((at, letter)) = letters.next() {
        if quote == '"' && letter == '\\' {
            letters.next();
        } else if letter == quote {
            // (Two of these are one.)
            if quote == '\'' && letters.peek().is_some_and(|(_, next)| *next == quote) {
                letters.next();
                continue;
            }
            let rest = value[at + 1..].trim_start();
            return rest.is_empty() || rest.starts_with('#');
        }
    }
    false
}
/// How many brackets stay open, but for those in quotes.
fn brackets(text: &str) -> i32 {
    let mut quote = None;
    let mut open = 0;
    for letter in text.chars() {
        match (quote, letter) {
            (Some(is), letter) if is == letter => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(letter),
            (None, '{' | '[') => open += 1,
            (None, '}' | ']') => open -= 1,
            _ => {}
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_good_one_is_read() {
        let text = r#"name: a try
on:
  push:
    branches: [main, "x"]
  schedule:
    # why
    - cron: "17 3 * * 1"
env:
  A: 'it''s'  # said so
jobs:
  one:
    if: github.event_name == 'push' && !cancelled()
    strategy:
      matrix:
        include:
          - { profile: phone, api: 34 }
          - profile: tv
            api: 36
    steps:
      - uses: a/b@c
      - name: Two
        run: |
          python: not a name
        	even tabs
        env:
          X: ${{ matrix.api == 'x' && 'a: b' || '' }}
      - run: >-
          folded
    needs: [
      a, b
    ]
"#;
        assert_eq!(
            wrong(text),
            [(
                26,
                "a colon in a value that does not stand in quotes".to_owned()
            )]
        );
        let text = text.replace("'a: b'", "'ab'");
        assert_eq!(wrong(&text), []);
    }
    #[test]
    fn a_bad_one_is_not() {
        let line = |text: &str| wrong(text).first().map(|(line, _)| *line);
        assert_eq!(line("a:\n  - run: echo a: b\n"), Some(2));
        assert_eq!(line("a:\n\tb: c\n"), Some(2));
        assert_eq!(line("a: 1\nb: 2\na: 3\n"), Some(3));
        assert_eq!(line("a: \"b\nc: d\n"), Some(1));
        assert_eq!(line("a: 'b' c\n"), Some(1));
        assert_eq!(line("a: [b, c\n"), Some(1));
        assert_eq!(line("a:\n  b: 1\n  what is this\n"), Some(3));
        assert_eq!(line("a:\n  - x: 1\n    y: 2\n    x: 3\n"), Some(4));
        assert_eq!(line("a: @b\n"), Some(1));
        assert_eq!(line("a:\n  - x: 1\n  - x: 2\nb:\n- y\n- z\nc: d\n"), None);
    }
}
