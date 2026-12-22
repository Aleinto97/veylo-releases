//! Cleaning the text of titles before the model reads it.
use std::sync::OnceLock;

/// Remove markup and decode common named/numeric entities before it is embedded.
/// Entities are decoded in a single pass, so "&amp;#39;" stays the text "&#39;" and is never
/// decoded twice; a reference to NUL or another control character is dropped.
pub fn clean(input: &str, max_chars: usize) -> String {
    let chars: Vec<char> = input.chars().take(16000).collect();
    let mut plain = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Only "<" followed by a tag-like character opens markup ("I <3 you" stays text), and only
        // when the tag is closed by ">" before another "<": an unclosed "<b" never swallows the rest.
        let opens = c == '<'
            && chars
                .get(i + 1)
                .is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, '/' | '!'));
        if opens {
            if let Some(end) = chars[i + 1..]
                .iter()
                .position(|x| matches!(x, '<' | '>'))
                .filter(|p| chars[i + 1 + p] == '>')
            {
                plain.push(' ');
                i += end + 2;
                continue;
            }
        }
        plain.push(c);
        i += 1;
    }
    static ENTITY: OnceLock<regex::Regex> = OnceLock::new();
    let entity = ENTITY.get_or_init(|| {
        regex::Regex::new(r"&(?:#([xX][0-9a-fA-F]{1,8}|[0-9]{1,10})|(nbsp|quot|apos|lt|gt|amp));")
            .expect("entity regex")
    });
    let decoded = entity.replace_all(&plain, |caps: &regex::Captures| -> String {
        if let Some(digits) = caps.get(1).map(|d| d.as_str()) {
            let number = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => digits.parse::<u32>().ok(),
            };
            return number
                .and_then(char::from_u32)
                .filter(|c| !c.is_control() || c.is_whitespace())
                .map(String::from)
                .unwrap_or_default();
        }
        match &caps[2] {
            "nbsp" => " ",
            "quot" => "\"",
            "apos" => "'",
            "lt" => "<",
            "gt" => ">",
            _ => "&",
        }
        .to_owned()
    });
    decoded
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleans_html_tags_and_entities() {
        assert_eq!(clean("I <3 you, a < b > c", 100), "I <3 you, a < b > c");
        assert_eq!(
            clean(
                "<p>Bob&#39;s <b>family</b>&nbsp;&amp; &#x66;riends.</p>",
                100
            ),
            "Bob's family & friends."
        );
    }
    #[test]
    fn entities_decode_once_and_unclosed_tags_keep_the_text() {
        assert_eq!(
            clean("&amp;#39; &amp;lt;b&amp;gt; &amp;amp;", 100),
            "&#39; &lt;b&gt; &amp;"
        );
        assert_eq!(clean("A&#0;B &#x0; &#7; C", 100), "AB C");
        assert_eq!(clean("&#xD800; &#1114112; ok", 100), "ok");
        assert_eq!(
            clean("Great show <b and more text", 100),
            "Great show <b and more text"
        );
        assert_eq!(
            clean("a <b and c <i>text</i> end", 100),
            "a <b and c text end"
        );
        assert_eq!(clean("<p>one</p><p>two", 100), "one two");
        assert_eq!(clean("Fish &AMP; Chips &lt;3", 100), "Fish &AMP; Chips <3");
    }
}
