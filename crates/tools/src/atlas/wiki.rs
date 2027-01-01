//! Reads Wikipedia's articles as they are written: what the box on a film's page says, what happens in it, and what the
//! critics said of it.

use veylo_base::json::Value;
use veylo_base::pattern::Pattern;

use super::folder::spaced;

/// What an answer holds of an article.
pub fn text_of(page: &Value) -> &str {
    let text = page.pointer("/revisions/0/slots/main/content");
    text.and_then(Value::as_str).unwrap_or_default()
}

/// A text without notes and what a reader does not see; `tags`: nor any other tag. `with`: what is put in their place.
fn without_notes(text: &str, with: &str, tags: bool) -> String {
    let long = |rest: &str| -> Option<usize> {
        if let Some(end) = rest.strip_prefix("<!--").and_then(|rest| rest.find("-->")) {
            return Some(4 + end + 3);
        }
        if let Some(inside) = rest.strip_prefix("<ref") {
            let end = inside
                .find(['>', '/'])
                .filter(|end| inside[*end..].starts_with("/>"));
            if let Some(end) = end {
                return Some(4 + end + 2);
            }
            if let Some(end) = inside.find("</ref>") {
                return Some(4 + end + 6);
            }
        }
        let end = rest.find('>').filter(|end| tags && *end > 1)?;
        Some(end + 1)
    };
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find('<') {
        out += &rest[..at];
        rest = &rest[at..];
        let Some(long) = long(rest) else {
            out.push('<');
            rest = &rest[1..];
            continue;
        };
        out += with;
        rest = &rest[long..];
    }
    out + rest
}

/// All that is looked for in articles, read once.
pub struct Wiki {
    template: Pattern,
    picture: Pattern,
    link: Pattern,
    /// A link's article alone.
    article: Pattern,
    outside: Pattern,
    field: Pattern,
    other_field: Pattern,
    lines: Pattern,
    commas: Pattern,
    odd: Pattern,
    plot: Pattern,
    critics: Pattern,
    money: Pattern,
    counted: Pattern,
}
impl Wiki {
    pub fn new() -> Self {
        Self {
            template: Pattern::new(r"\{\{[^{}]*\}\}"),
            picture: Pattern::new(
                r"\[\[(?:File|Image|Immagine):[^\[\]]*(?:\[\[[^\]]*\]\][^\[\]]*)*\]\]",
            ),
            link: Pattern::new(r"\[\[(?:[^\]|]*\|)?([^\]]*)\]\]"),
            article: Pattern::new(r"\[\[([^\]|#]+)(?:#[^\]|]*)?(?:\|[^\]]*)?\]\]"),
            outside: Pattern::new(r"^\[https?:\S+ ?([^\]]*)\]"),
            field: Pattern::new(r"^[ \t]*\|[ \t]*(genere(?: \d)?|attori|starring)[ \t]*="),
            other_field: Pattern::new(r"^[ \t]*(?:\|[ \t]*[A-Za-z0-9_à-ü ]+=|\}\})"),
            lines: Pattern::new(r"\n\s*\*"),
            commas: Pattern::new(r",|<br ?/?>|\n"),
            odd: Pattern::new(r"[{}|=\[\]]"),
            plot: Pattern::new(concat!(
                r"(?i)^(?:plot(?: summary| synopsis| and \w+)?|synopsis|premise|story(?:line)?|summary",
                r"|overview|series overview|content|trama)$"
            )),
            critics: Pattern::new(concat!(
                r"(?i)^(?:(?:critical |public |general )?(?:reception|response|reviews?|reaction)s?(?: and .*)?",
                r"|critical .*|accoglienza(?: .*)?|critica|ricezione(?: .*)?|giudizi.*|recensioni)$"
            )),
            // Parts of those sections, and sentences, that say nothing of the film itself.
            money: Pattern::new(concat!(
                r"(?i)^(?:box[ -]office|accolades|awards?.*|nominations?|ratings?|viewership|home media",
                r"|incass.*|riconosciment.*|premi.*|ascolti|botteghino)$"
            )),
            counted: Pattern::new(concat!(
                "(?i)Rotten Tomatoes|Metacritic|CinemaScore|PostTrak|IMDb|weighted average|Movieplayer",
                r"|MYmovies|\d ?%"
            )),
        }
    }

    /// Wikitext as somebody reads it.
    pub fn plain(&self, text: &str) -> String {
        let mut text = without_notes(text, " ", true);
        // (Templates stand in templates.)
        for _ in 0..4 {
            text = self.template.replace_all(&text, " ").into_owned();
        }
        while let Some(from) = text.find("{|") {
            // (A table that does not end is none.)
            let Some(long) = text[from + 2..].find("|}") else {
                break;
            };
            text.replace_range(from..from + 2 + long + 2, " ");
        }
        let text = self.picture.replace_all(&text, " ");
        let text = self.link.replace_all(&text, "$1");
        spaced(&self.without_signs(&text))
    }
    /// Without what makes letters thick, lines items of a list, and headings; of addresses outside their words are kept.
    fn without_signs(&self, text: &str) -> String {
        let (mut out, mut rest, mut is_first) = (String::with_capacity(text.len()), text, true);
        while let Some(letter) = rest.chars().next() {
            let run =
                |of: &dyn Fn(char) -> bool| rest.find(|letter| !of(letter)).unwrap_or(rest.len());
            let line = rest.split('\n').next().unwrap_or(rest);
            let gone = match letter {
                '[' if rest.starts_with("[http") => self.outside.find(rest).map(|found| {
                    out += &found[1];
                    found.range(0).map_or(0, |place| place.end)
                }),
                '\'' => Some(run(&|letter| letter == '\'')).filter(|long| *long > 1),
                '*' | ':' | ';' | '#' if is_first => Some(run(&|letter| "*:;#".contains(letter))),
                '=' if is_first && is_heading(line) => Some(line.len()),
                _ => None,
            };
            match gone.filter(|long| *long > 0) {
                Some(long) => {
                    is_first = rest[..long].ends_with('\n');
                    rest = &rest[long..];
                }
                None => {
                    out.push(letter);
                    is_first = letter == '\n';
                    rest = &rest[letter.len_utf8()..];
                }
            }
        }
        out
    }

    /// What the box on a film's page says, in its order: its genres ("g:", the Italian ones do) and who plays in it
    /// ("a:", the article's name when they have one).
    pub fn boxed(&self, text: &str) -> Vec<String> {
        let text = without_notes(text, "", false);
        let (mut genres, mut players) = (Vec::new(), Vec::new());
        let mut lines = text.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            let Some(field) = self.field.find(line) else {
                continue;
            };
            let mut value = line[field.range(0).map_or(0, |place| place.end)..].to_owned();
            while let Some(more) = lines.next_if(|line| !self.other_field.is_match(line)) {
                value += more;
            }
            if field[1].starts_with("genere") {
                genres.push(self.link.replace_all(&value, "$1").trim().to_lowercase());
            } else {
                self.players(&value, &mut players);
            }
        }
        let clean = |names: Vec<String>, most: usize, kind: &str| -> Vec<String> {
            let names = names
                .iter()
                .filter(|name| !self.odd.is_match(name))
                .map(|name| name.trim());
            let names = names.filter(|name| (2..60).contains(&name.chars().count()));
            names
                .take(most)
                .map(|name| format!("{kind}{name}"))
                .collect()
        };
        let mut all = clean(genres, 4, "g:");
        all.extend(clean(players, 15, "a:"));
        all
    }
    /// One to a line, their part after a colon; or one after the other.
    fn players(&self, value: &str, players: &mut Vec<String>) {
        let article = |text: &str| self.article.find(text).map(|found| found[1].to_owned());
        if value.contains('*') {
            let first = value.trim_start().strip_prefix('*').unwrap_or(value);
            let lines = self.lines.replace_all(first, "\0");
            for line in lines.split('\0').filter(|line| !line.trim().is_empty()) {
                let name = article(line.split(':').next().unwrap_or_default());
                let plain = || {
                    line.split([':', '<', '{', '\n'])
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                };
                players.push(name.unwrap_or_else(plain));
            }
            return;
        }
        let linked = self
            .article
            .find_all(value)
            .map(|found| found[1].to_owned());
        let linked: Vec<String> = linked.collect();
        if linked.is_empty() {
            let parts = self.commas.replace_all(value, "\0");
            players.extend(parts.split('\0').map(str::to_owned));
        } else {
            players.extend(linked);
        }
    }

    /// What happens in it, as its article tells; without a section for that, how it begins.
    pub fn story(&self, text: &str) -> Option<String> {
        let (begins, sections) = sections(text, 2);
        for (name, body) in sections {
            if self.plot.is_match(name) {
                let plain = self.plain(&body);
                if plain.chars().count() > 200 {
                    return Some(cut(&plain, 6000));
                }
            }
        }
        let begins = self.plain(&begins);
        (begins.chars().count() > 120).then(|| cut(&begins, 1500))
    }
    /// What the critics said of it, as its article tells: how a film feels is said here if anywhere.
    pub fn critics(&self, text: &str) -> Option<String> {
        let mut said = Vec::new();
        for (_, body) in sections(text, 2)
            .1
            .iter()
            .filter(|(name, _)| self.critics.is_match(name))
        {
            let (begins, parts) = sections(body, 3);
            said.push(begins);
            said.extend(
                parts
                    .into_iter()
                    .filter(|(name, _)| !self.money.is_match(name))
                    .map(|(_, body)| body),
            );
        }
        let plain = self.plain(&said.join(" "));
        let sentences = sentences(&plain)
            .into_iter()
            .filter(|sentence| !self.counted.is_match(sentence));
        let told = sentences.collect::<Vec<_>>().join(" ");
        (told.chars().count() > 120).then(|| cut(&told, 4000))
    }
}
fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}
/// `== Plot ==`, of any depth.
fn is_heading(line: &str) -> bool {
    let line = line.trim_end();
    line.len() > 1 && line.starts_with('=') && line.ends_with('=')
}
/// The name in a heading so deep (2: just so deep, 3: or deeper).
fn heading(line: &str, deep: usize) -> Option<&str> {
    let line = line.trim_end();
    let signs = "=".repeat(deep);
    let inside = line.strip_prefix(&signs)?.strip_suffix(&signs)?;
    let inside = if deep > 2 {
        inside.trim_matches('=')
    } else {
        inside
    };
    (!inside.is_empty() && !inside.starts_with('=')).then(|| inside.trim())
}
/// What is before the first heading, and what follows each.
fn sections(text: &str, deep: usize) -> (String, Vec<(&str, String)>) {
    let (mut begins, mut sections) = (String::new(), Vec::<(&str, String)>::new());
    for line in text.split_inclusive('\n') {
        match (heading(line, deep), sections.last_mut()) {
            // (Its end stays: what follows is the beginning of a line.)
            (Some(name), _) => sections.push((name, "\n".into())),
            (None, Some((_, body))) => *body += line,
            (None, None) => begins += line,
        }
    }
    (begins, sections)
}
fn sentences(text: &str) -> Vec<&str> {
    let is_first = |letter: char| matches!(letter, 'A'..='Z' | 'À'..='Ý' | '«' | '“' | '"');
    let (mut all, mut from) = (Vec::new(), 0);
    for (at, _) in text.match_indices(' ') {
        let next = text[at + 1..].chars().next();
        if text[..at].ends_with(['.', '!', '?']) && next.is_some_and(is_first) {
            all.push(&text[from..at]);
            from = at + 1;
        }
    }
    all.push(&text[from..]);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARTICLE: &str = "{{Infobox film\n| name = X\n| starring = {{plainlist|\n* [[Ann Lee (actress)|Ann Lee]]\n\
        * Bob Ray<ref>a</ref>\n}}\n| country = Italy\n}}\n'''X''' is a [[heist film|film]]<!-- not so -->.\n\
        == Plot ==\nA '''thief''' goes to [[Rome]].{{citation {{needed}}}} {|\n|table\n|}\n\
        [[File:a.jpg|thumb|In [[Rome]] again]]\n* See [https://a.b the page].\n=== After ===\nThe end.\n\
        == Reception ==\n=== Box office ===\nIt made much.\n=== Critics ===\nIt is warm. On Metacritic it has 80.\n\
        \"Cosy\", wrote one.\n";

    #[test]
    fn a_reader_sees_only_words() {
        let wiki = Wiki::new();
        let plain = wiki.plain(
            "A '''thief''' goes to [[Rome|the city]].<ref name=\"a\"/>\n* One\n==Two==\nThree<br>.",
        );
        assert_eq!(plain, "A thief goes to the city. One Three .");
        let (begins, parts) = sections(ARTICLE, 2);
        assert_eq!(
            parts.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["Plot", "Reception"]
        );
        assert!(begins.ends_with("not so -->.\n"));
        assert_eq!(
            wiki.plain(&parts[0].1),
            "A thief goes to Rome. See the page. The end."
        );
    }
    #[test]
    fn the_box_says_who_plays() {
        let wiki = Wiki::new();
        assert_eq!(wiki.boxed(ARTICLE), ["a:Ann Lee (actress)", "a:Bob Ray"]);
        let italian = "{{Film\n|genere = [[film drammatico|drammatico]]\n|genere 2 = Giallo\n|attori = *[[Anna Magnani]]: \
            Pina\n* Aldo Fabrizi: don Pietro\n|regista = [[Roberto Rossellini]]\n}}";
        let said = [
            "g:drammatico",
            "g:giallo",
            "a:Anna Magnani",
            "a:Aldo Fabrizi",
        ];
        assert_eq!(wiki.boxed(italian), said);
        assert_eq!(
            wiki.boxed("| starring = Ann Lee, Bob Ray<br />Cy Fox\n}}"),
            ["a:Ann Lee", "a:Bob Ray", "a:Cy Fox"]
        );
    }
    #[test]
    fn critics_are_heard_without_their_numbers() {
        let wiki = Wiki::new();
        assert_eq!(wiki.critics(ARTICLE), None);
        let long = ARTICLE.replace("It is warm.", &"It is warm. ".repeat(12));
        let said = wiki.critics(&long).unwrap();
        assert!(
            said.starts_with("It is warm. It is warm.") && said.ends_with("\"Cosy\", wrote one.")
        );
        assert!(!said.contains("Metacritic") && !said.contains("made much"));
        assert_eq!(wiki.story(&long), None);
    }
}
