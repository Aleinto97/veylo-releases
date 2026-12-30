//! Letters: without their marks, as older files write them, and which way they are read. The tables are Unicode's
//! and WHATWG's own (`examples/letters.rs` makes them).

pub mod bidi;
pub mod charset;
pub mod tongue;

/// A number of two or four bytes in a table.
fn two(table: &[u8], at: usize) -> u16 {
    table[2 * at..]
        .first_chunk()
        .map_or(0, |b| u16::from_le_bytes(*b))
}
fn four(table: &[u8], at: usize) -> u32 {
    table[4 * at..]
        .first_chunk()
        .map_or(0, |b| u32::from_le_bytes(*b))
}
/// The last of `many` rows of a table whose first number is not above `v`; the rows are `wide` numbers long.
fn row(table: &[u8], wide: usize, v: u32) -> Option<usize> {
    let many = table.len() / (4 * wide);
    let (mut from, mut to) = (0, many);
    while from < to {
        let middle = (from + to) / 2;
        match four(table, middle * wide) <= v {
            true => from = middle + 1,
            false => to = middle,
        }
    }
    from.checked_sub(1)
}

/// Letters with a mark that is a part of them, each with the letter alone.
static BARE: &[u8] = include_bytes!("bare.bin");
/// The first and the last of marks that follow each other.
static MARKS: &[u8] = include_bytes!("marks.bin");

/// A text without the marks on its letters: `Éxito` is `Exito`, `ệ` is `e`. (What Korean writes in one sign is
/// taken apart into its letters.)
pub fn bare(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(without_marks)
}
/// The same of one letter.
pub fn without_marks(c: char) -> impl Iterator<Item = char> {
    let v = c as u32;
    let letters = match v {
        ..0xc0 => [Some(c), None, None],
        0xac00..0xd7a4 => {
            // 19 first ones, 21 in the middle, and 27 that may be the last.
            let v = v - 0xac00;
            let last = v % 28;
            let parts = [0x1100 + v / 588, 0x1161 + v % 588 / 28, 0x11a7 + last];
            let [first, middle, end] = parts.map(char::from_u32);
            [first, middle, end.filter(|_| last > 0)]
        }
        _ if is_mark(c) => [None; 3],
        _ => {
            let alone = row(BARE, 2, v).filter(|row| four(BARE, 2 * row) == v);
            let alone = alone.and_then(|row| char::from_u32(four(BARE, 2 * row + 1)));
            [alone.or(Some(c)), None, None]
        }
    };
    letters.into_iter().flatten()
}
/// A mark that belongs to the letter before it.
pub fn is_mark(c: char) -> bool {
    let v = c as u32;
    v >= 0x300 && row(MARKS, 2, v).is_some_and(|row| v <= four(MARKS, 2 * row + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_lose_their_marks() {
        let bare = |text| bare(text).collect::<String>();
        assert_eq!(
            bare("Amélie à Łódź, Čapek, Ångström, ệ"),
            "Amelie a Łodz, Capek, Angstrom, e"
        );
        assert_eq!(bare("Any\u{301} ά 日本 é"), "Any α 日本 e");
        assert_eq!(
            bare("한글"),
            "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}"
        );
        assert!(is_mark('\u{301}') && is_mark('\u{5b0}') && !is_mark('a') && !is_mark('é'));
    }
    /// The sum over all letters when they were compared with another program's.
    #[test]
    fn every_letter_is_as_ever() {
        let sum = ('\0'..=char::MAX).fold(0, |sum, c| {
            let mark = if is_mark(c) { '1' } else { '0' };
            let bare: String = without_marks(c).chain([mark]).collect();
            crate::inflate::crc_from(sum, bare.as_bytes())
        });
        assert_eq!(sum, 0x5e64_9b72);
    }
}
