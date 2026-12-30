//! Bytes in letters, four for three (RFC 4648).

/// With `+` and `/`, and `=` for what is missing in the end: as mail and most services have it.
pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    let mut out = written(bytes.as_ref(), LETTERS);
    out.extend(std::iter::repeat_n('=', (4 - out.len() % 4) % 4));
    out
}
/// With `-` and `_`, and nothing in the end: as it stands in links and tokens.
pub fn encode_for_links(bytes: impl AsRef<[u8]>) -> String {
    written(bytes.as_ref(), LETTERS_FOR_LINKS)
}
/// What [`encode`] wrote; nothing where a letter is none of its own, or not where it would be.
pub fn decode(text: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    let text = text.as_ref();
    let missing = text.iter().rev().take_while(|b| **b == b'=').count();
    let whole = text.len().is_multiple_of(4) && missing < 3;
    whole.then(|| read(&text[..text.len() - missing], LETTERS))?
}
/// What [`encode_for_links`] wrote.
pub fn decode_for_links(text: impl AsRef<[u8]>) -> Option<Vec<u8>> {
    read(text.as_ref(), LETTERS_FOR_LINKS)
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const LETTERS_FOR_LINKS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn written(bytes: &[u8], letters: &[u8; 64]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let at = |i: usize| u32::from(three.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        // (One byte takes two letters, two take three.)
        for i in 0..=three.len() {
            out.push(char::from(letters[(bits >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}
fn read(text: &[u8], letters: &[u8; 64]) -> Option<Vec<u8>> {
    let mut known = [None; 256];
    for (i, letter) in letters.iter().enumerate() {
        known[usize::from(*letter)] = Some(i as u32);
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for four in text.chunks(4) {
        let bits = four
            .iter()
            .try_fold(0, |bits, b| Some(bits << 6 | known[usize::from(*b)]?))?;
        let bits: u32 = bits << (6 * (4 - four.len()));
        let bytes = bits.to_be_bytes();
        // (One letter alone says no byte, and what is left over of the last one is nothing.)
        let many = four.len() - 1;
        if many == 0 || bytes[1 + many..].iter().any(|b| *b != 0) {
            return None;
        }
        out.extend_from_slice(&bytes[1..=many]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_examples_of_the_standard() {
        let examples = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, written) in examples {
            assert_eq!(encode(plain), written);
            assert_eq!(decode(written).as_deref(), Some(plain.as_bytes()));
            let bare = written.trim_end_matches('=');
            assert_eq!(encode_for_links(plain), bare);
            assert_eq!(decode_for_links(bare).as_deref(), Some(plain.as_bytes()));
        }
        let all: Vec<u8> = (0..=255).collect();
        assert!(encode(&all).contains('+') && encode_for_links(&all).contains('-'));
        for from in 0..9 {
            assert_eq!(decode(encode(&all[from..])).as_deref(), Some(&all[from..]));
            let links = encode_for_links(&all[from..]);
            assert_eq!(decode_for_links(links).as_deref(), Some(&all[from..]));
        }
    }
    #[test]
    fn what_nobody_writes_so_is_none() {
        for bad in [
            "Z", "Zg", "Zg=", "Zg===", "Zh==", "Zm9=", "=", "====", "Zm9v\n", "Zm 9", "Zm-_", "é",
        ] {
            assert_eq!(decode(bad), None, "{bad}");
        }
        for bad in ["Z", "Zh", "Zg==", "Zm9", "Zm+/", "Zm9vY"] {
            assert_eq!(decode_for_links(bad), None, "{bad}");
        }
    }
}
