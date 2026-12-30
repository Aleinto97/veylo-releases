//! What stands at the top of an object that is written as JSON, without reading all that is in it: some
//! thousand titles, each with its episodes, are parted so when an old store is taken over.

/// Each name with what it is, as they are written. `None`: it is no object. (What a value is made of is not
/// looked at, but for where it ends.)
pub(crate) fn fields(text: &str) -> Option<Vec<(&str, &str)>> {
    let bytes = text.as_bytes();
    let mut fields = Vec::new();
    let mut at = space(bytes, 0);
    if bytes.get(at) != Some(&b'{') {
        return None;
    }
    at = space(bytes, at + 1);
    if bytes.get(at) != Some(&b'}') {
        loop {
            let name = at;
            at = string_end(bytes, at)?;
            let name = &text[name + 1..at - 1];
            at = space(bytes, at);
            if bytes.get(at) != Some(&b':') {
                return None;
            }
            let value = space(bytes, at + 1);
            at = value_end(bytes, value)?;
            let value = text[value..at].trim_ascii_end();
            if value.is_empty() {
                return None;
            }
            fields.push((name, value));
            if bytes[at] == b'}' {
                break;
            }
            at = space(bytes, at + 1);
        }
    }
    (space(bytes, at + 1) == bytes.len()).then_some(fields)
}
/// The first place from there on that has something.
fn space(bytes: &[u8], at: usize) -> usize {
    let rest = bytes.get(at..).unwrap_or_default();
    let spaces = rest.iter().take_while(|b| b.is_ascii_whitespace());
    at + spaces.count()
}
/// Behind the text that begins there with its quote.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    let mut at = at + 1;
    loop {
        at += bytes
            .get(at..)?
            .iter()
            .position(|b| matches!(b, b'"' | b'\\'))?;
        if bytes[at] == b'"' {
            return Some(at + 1);
        }
        at += 2;
    }
}
/// At the comma or the bracket behind the value that begins there.
fn value_end(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut deep = 0;
    loop {
        match *bytes.get(at)? {
            b'"' => at = string_end(bytes, at)?,
            b',' | b'}' if deep == 0 => return Some(at),
            b']' if deep == 0 => return None,
            b'{' | b'[' => {
                deep += 1;
                at += 1;
            }
            b'}' | b']' => {
                deep -= 1;
                at += 1;
            }
            _ => at += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::Dice;
    use serde_json::{json, Map, Value};

    fn some(dice: &mut Dice, deep: usize) -> Value {
        match dice.below(if deep > 3 { 6 } else { 8 }) {
            0 => Value::Null,
            1 => json!(dice.below(2) == 0),
            2 => json!(dice.below(1 << 30) as i64 - (1 << 29)),
            3 => json!(dice.below(1 << 30) as f64 / 8.0),
            4 | 5 => json!(text(dice)),
            6 => (0..dice.below(4)).map(|_| some(dice, deep + 1)).collect(),
            _ => Value::Object(object(dice, deep + 1)),
        }
    }
    fn text(dice: &mut Dice) -> String {
        let letters = [
            "a", "\"", "\\", "{", "}", "[", "]", ",", ":", "é", "\n", "\u{1}", "😀", " ",
        ];
        (0..dice.below(9))
            .map(|_| letters[dice.below(letters.len())])
            .collect()
    }
    fn object(dice: &mut Dice, deep: usize) -> Map<String, Value> {
        let many = dice.below(6);
        (0..many).map(|_| (text(dice), some(dice, deep))).collect()
    }

    /// The parts are those that a reader of all of it finds.
    #[test]
    fn the_parts_of_an_object_are_told_without_reading_them() {
        let mut dice = Dice(1);
        for round in 0..3000 {
            let all = object(&mut dice, 0);
            let written = match round % 2 {
                0 => serde_json::to_string(&all).unwrap(),
                _ => format!("  {}\n", serde_json::to_string_pretty(&all).unwrap()),
            };
            let parts = fields(&written).unwrap_or_else(|| panic!("{written}"));
            let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
            let again: Map<String, Value> = parts
                .iter()
                .map(|(name, value)| {
                    let name: String = serde_json::from_str(&format!("\"{name}\"")).unwrap();
                    (name, read(value))
                })
                .collect();
            assert_eq!(again, all, "{written}");
            assert_eq!(parts.len(), all.len());
            // Cut or changed anywhere it is no object, or another one; nothing panics.
            for _ in 0..6 {
                let mut other = written.clone();
                let mut at = dice.below(other.len() + 1);
                while !other.is_char_boundary(at) {
                    at -= 1;
                }
                other.truncate(at);
                assert!(fields(&other).is_none() || other.trim() == written.trim());
                other.push_str([",", "\"", "}", "]", "\\", ":1}"][dice.below(6)]);
                let _ = fields(&other);
            }
        }
        for none in [
            "",
            "[]",
            "null",
            "{",
            "{}}",
            "{\"a\"}",
            "{\"a\":}",
            "{\"a\":1,}",
            "{,}",
            "7",
        ] {
            assert!(fields(none).is_none(), "{none}");
        }
        assert_eq!(fields(" { } "), Some(Vec::new()));
    }
}
