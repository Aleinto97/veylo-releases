//! Reads numbers and texts out of files whose makers may have been wrong: nothing here goes past the end.

/// The numbers of a file, the lowest byte first.
#[derive(Clone, Copy)]
pub struct Bytes<'a>(pub &'a [u8]);
impl<'a> Bytes<'a> {
    pub fn some(self, at: usize, long: usize) -> Option<&'a [u8]> {
        self.0.get(at..at.checked_add(long)?)
    }
    fn array<const N: usize>(self, at: usize) -> Option<[u8; N]> {
        self.0.get(at..)?.first_chunk().copied()
    }
    pub fn u16(self, at: usize) -> Option<usize> {
        self.array(at).map(|two| u16::from_le_bytes(two).into())
    }
    pub fn u32(self, at: usize) -> Option<usize> {
        usize::try_from(u32::from_le_bytes(self.array(at)?)).ok()
    }
    pub fn u64(self, at: usize) -> Option<usize> {
        usize::try_from(u64::from_le_bytes(self.array(at)?)).ok()
    }
    /// The letters from there to the next zero.
    pub fn name(self, at: usize) -> Option<&'a str> {
        let name = self.0.get(at..)?;
        let name = name.get(..name.iter().position(|byte| *byte == 0)?)?;
        std::str::from_utf8(name).ok()
    }
}

/// Where something stands first, from there on.
pub fn find(data: &[u8], what: &[u8], from: usize) -> Option<usize> {
    let first = *what.first()?;
    let mut at = from;
    loop {
        at += data.get(at..)?.iter().position(|byte| *byte == first)?;
        if data[at..].starts_with(what) {
            return Some(at);
        }
        at += 1;
    }
}
/// A text as Windows writes it.
pub fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}
/// Whether a text stands in it, in either way of writing it.
pub fn contains(data: &[u8], text: &str) -> bool {
    find(data, text.as_bytes(), 0).is_some() || find(data, &wide(text), 0).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_read_past_the_end() {
        let bytes = Bytes(&[1, 2, 3, 4, b'a', b'b', 0]);
        assert_eq!(
            (bytes.u16(0), bytes.u32(0)),
            (Some(0x201), Some(0x0403_0201))
        );
        assert_eq!(
            (bytes.u64(0), bytes.u16(6), bytes.u32(usize::MAX)),
            (None, None, None)
        );
        assert_eq!((bytes.name(4), bytes.name(7)), (Some("ab"), None));
        assert_eq!(Bytes(b"abc").name(0), None);
    }
    #[test]
    fn a_text_is_found_in_both_ways_of_writing_it() {
        let data = [b"xxxno".as_slice(), &wide("nose"), b"non"].concat();
        assert!(contains(&data, "nose") && contains(&data, "non") && !contains(&data, "noses"));
        assert_eq!(
            (find(b"aab", b"ab", 0), find(b"aab", b"ab", 2)),
            (Some(1), None)
        );
    }
}
