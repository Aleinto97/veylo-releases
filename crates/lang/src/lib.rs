//! The interface's words in the viewer's language.
//!
//! `tr!("Recent searches")` is the English or the Italian line, whichever the app is set to: a
//! `&'static str`. With values in it, `tr!("{count} results for “{query}”")` is a `String`
//! made like `format!` makes it: the same arguments, captured names and `{size:.1}` all work, and
//! the translation may put them in another order.
//!
//! The translations stand in `lang/it.txt` of the crate that uses the macro (`table.rs` has the
//! format). A line without one does not compile, so no text can reach a release in one language
//! only, and the compiler checks the values of both lines.
//!
//! `word!("Trending movies")` is the English line itself, checked the same way: for constants and
//! for names that are also keys, which are said with `lang::say` where they are shown.
mod table;

use proc_macro::{Delimiter, Literal, Span, TokenStream, TokenTree};
use std::{
    collections::HashMap,
    str::FromStr,
    sync::{LazyLock, Mutex},
};

/// The Italian of the crate being compiled, or why its file cannot be used.
type Table = Result<HashMap<String, String>, String>;

fn read_table(root: &str) -> Table {
    let mut all = HashMap::new();
    for file in ["lang/it.txt", "lang/it.words.txt"] {
        let path = std::path::Path::new(root).join(file);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("{} cannot be read: {e}", path.display()))?;
        for (english, said) in table::entries(&text).map_err(|e| format!("{file}: {e}"))? {
            if all.insert(english.clone(), said).is_some() {
                return Err(format!("{file}: \"{english}\" is there twice"));
            }
        }
    }
    Ok(all)
}

/// The translation of a line. Each crate's file is read once.
fn italian(english: &str) -> Result<String, String> {
    static READ: LazyLock<Mutex<HashMap<String, Table>>> = LazyLock::new(Default::default);
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    let table = read
        .entry(root)
        .or_insert_with_key(|root| read_table(root))
        .as_ref()
        .map_err(String::clone)?;
    table.get(english).cloned().ok_or_else(|| {
        format!(
            "no Italian for {english:?}: add the line and, under it, its translation after \
             \"= \" to lang/it.txt"
        )
    })
}

/// The line in the viewer's language (see the crate's own page).
#[proc_macro]
pub fn tr(input: TokenStream) -> TokenStream {
    let (english, span, args) = match line(input) {
        Ok(l) => l,
        Err((why, at)) => return refuse(&why, at),
    };
    let italian = match italian(&english) {
        Ok(it) => it,
        Err(why) => return refuse(&why, span),
    };
    let en = quoted(table::said(&english), span);
    let it = quoted(&italian, span);
    let holds_values = has_values(&english);
    if !holds_values && (has_values(&italian) || !args.is_empty()) {
        return refuse(
            "values in only one of the two lines (write {{ for a brace)",
            span,
        );
    }
    let arm = |text: TokenTree| -> TokenStream {
        if !holds_values {
            return text.into();
        }
        let mut inner: TokenStream = text.into();
        inner.extend(args.clone());
        let mut call = code("::std::format!");
        call.extend([TokenTree::Group(proc_macro::Group::new(
            Delimiter::Parenthesis,
            inner,
        ))]);
        call
    };
    let mut arms = code("crate::lang::Lang::Italian =>");
    arms.extend(arm(it));
    arms.extend(code(", crate::lang::Lang::English =>"));
    arms.extend(arm(en));
    let mut out = code("match crate::lang::current()");
    out.extend([TokenTree::Group(proc_macro::Group::new(
        Delimiter::Brace,
        arms,
    ))]);
    // In parentheses, so it can stand where an operator or a method follows.
    TokenTree::Group(proc_macro::Group::new(Delimiter::Parenthesis, out)).into()
}

/// The English line itself, once its translation is known to exist: for constants, and for names
/// that are keys as well. Shown with `lang::say`.
#[proc_macro]
pub fn word(input: TokenStream) -> TokenStream {
    let (english, span, args) = match line(input) {
        Ok(l) => l,
        Err((why, at)) => return refuse(&why, at),
    };
    if !args.is_empty() || has_values(&english) {
        return refuse("a word takes no values: use tr!", span);
    }
    match italian(&english) {
        Ok(_) => quoted(&english, span).into(),
        Err(why) => refuse(&why, span),
    }
}

/// The text (a string literal), where it stands, and what follows it: `, count, query = q`.
fn line(input: TokenStream) -> Result<(String, Span, TokenStream), (String, Span)> {
    let mut tokens = input.into_iter();
    let mut first = tokens
        .next()
        .ok_or_else(|| ("a line of text is missing".to_owned(), Span::call_site()))?;
    // A literal that came through another macro arrives in an invisible group.
    while let TokenTree::Group(g) = &first {
        match (g.delimiter(), g.stream().into_iter().next()) {
            (Delimiter::None, Some(inner)) => first = inner,
            _ => break,
        }
    }
    let span = first.span();
    let text = match &first {
        TokenTree::Literal(l) => unquoted(&l.to_string()),
        _ => None,
    };
    match text {
        Some(text) => Ok((text, span, tokens.collect())),
        None => Err(("the line must be a string literal".to_owned(), span)),
    }
}

/// Whether `text` takes values the way `format!` reads it (`{{` is a brace).
fn has_values(text: &str) -> bool {
    text.replace("{{", "").contains('{')
}

fn code(rust: &str) -> TokenStream {
    TokenStream::from_str(rust).expect("the macro's own code")
}
/// `text` as a literal that stands where the caller's stood, so `format!` finds the names in it.
fn quoted(text: &str, span: Span) -> TokenTree {
    let mut l = Literal::string(text);
    l.set_span(span);
    TokenTree::Literal(l)
}
fn refuse(why: &str, at: Span) -> TokenStream {
    let mut out = code("::std::compile_error!");
    let mut why = TokenStream::from(quoted(why, at));
    why = why
        .into_iter()
        .map(|mut t| {
            t.set_span(at);
            t
        })
        .collect();
    out.extend([TokenTree::Group(proc_macro::Group::new(
        Delimiter::Parenthesis,
        why,
    ))]);
    out.into_iter()
        .map(|mut t| {
            t.set_span(at);
            t
        })
        .collect()
}

/// What a string literal of the source stands for; `None` when it is no string.
fn unquoted(source: &str) -> Option<String> {
    if let Some(raw) = source.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        return raw
            .get(hashes + 1..raw.len().checked_sub(hashes + 1)?)
            .map(str::to_owned);
    }
    let inner = source.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            'x' => {
                let code: String = chars.by_ref().take(2).collect();
                out.push(char::from(u8::from_str_radix(&code, 16).ok()?));
            }
            'u' => {
                let code: String = chars
                    .by_ref()
                    .skip(1)
                    .take_while(|c| *c != '}')
                    .filter(|c| *c != '_')
                    .collect();
                out.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
            }
            // A line that goes on: the break and the next line's indent are not in the text.
            '\n' => {
                let rest = chars.as_str().trim_start();
                chars = rest.chars();
            }
            other => out.push(other),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_are_read_as_the_compiler_reads_them() {
        let read = |s: &str| unquoted(s).unwrap();
        assert_eq!(read(r#""a \"b\" \\ \n""#), "a \"b\" \\ \n");
        assert_eq!(read(r#""Couldn\u{2019}t \x41""#), "Couldn’t A");
        assert_eq!(read("\"one \\\n      two\""), "one two");
        assert_eq!(read(r##"r#"a "b" \n"#"##), r#"a "b" \n"#);
        assert_eq!(unquoted("12"), None);
    }

    #[test]
    fn a_table_is_pairs_and_says_what_is_wrong() {
        let ok = table::entries("# words\n\nSave\n= Salva\nTwo\\nlines\n= Due\\nrighe\n").unwrap();
        assert_eq!(ok[0], ("Save".into(), "Salva".into()));
        assert_eq!(ok[1], ("Two\nlines".into(), "Due\nrighe".into()));
        for bad in [
            "Save\nOpen\n= Apri\n",
            "= Apri\n",
            "Save\n",
            "Save\n\n= Salva\n",
        ] {
            assert!(table::entries(bad).is_err(), "{bad:?}");
        }
        assert_eq!(table::said("Clear##search"), "Clear");
        assert_eq!(table::said("Clear"), "Clear");
    }

    #[test]
    fn braces_that_stand_for_values() {
        assert!(has_values("{count} results"));
        assert!(has_values("{{{x}}}"));
        assert!(!has_values("a {{literal}} brace"));
        assert!(!has_values("none"));
    }
}
