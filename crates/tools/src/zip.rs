//! Zip files (an APK is one): what is in one, and how one is made. Nothing larger than four gigabytes, and nothing in
//! ways that no Android knows.

use veylo_base::error::{Context, Result};
use veylo_base::inflate;

use crate::bytes::Bytes;
use crate::pack;

/// One file of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_packed: bool,
    /// How long it is, unpacked and in the file.
    pub long: usize,
    packed: usize,
    crc: u32,
    /// Where its bytes begin.
    pub at: usize,
}
/// Where the list of what is in it begins, and the end of it all.
pub fn list(data: &[u8]) -> Option<(usize, usize)> {
    let end = (0..=data.len().checked_sub(22)?).rev();
    let end = end
        .take(0x10016)
        .find(|at| data[*at..].starts_with(b"PK\x05\x06"))?;
    Some((Bytes(data).u32(end + 16)?, end))
}
pub fn entries(data: &[u8]) -> Result<Vec<Entry>> {
    let (mut at, end) = list(data).context("not a zip file")?;
    let bytes = Bytes(data);
    let mut all = Vec::new();
    for _ in 0..bytes.u16(end + 10).unwrap_or(0) {
        let one = (|| {
            if bytes.some(at, 4)? != b"PK\x01\x02" {
                return None;
            }
            let (name, more, word) = (
                bytes.u16(at + 28)?,
                bytes.u16(at + 30)?,
                bytes.u16(at + 32)?,
            );
            let own = bytes.u32(at + 42)?;
            let entry = Entry {
                name: String::from_utf8(bytes.some(at + 46, name)?.to_vec()).ok()?,
                is_packed: match bytes.u16(at + 10)? {
                    0 => false,
                    8 => true,
                    _ => return None,
                },
                crc: bytes.u32(at + 16)? as u32,
                packed: bytes.u32(at + 20)?,
                long: bytes.u32(at + 24)?,
                // (What it says of itself need not be as long as what the list says of it.)
                at: own + 30 + bytes.u16(own + 26)? + bytes.u16(own + 28)?,
            };
            at += 46 + name + more + word;
            Some(entry)
        })();
        all.push(one.context("a zip file that is not right")?);
    }
    Ok(all)
}
/// What one holds.
pub fn read(data: &[u8], entry: &Entry) -> Result<Vec<u8>> {
    let there = Bytes(data).some(entry.at, entry.packed);
    let there = there.context("a zip file that ends too early")?;
    let is = match entry.is_packed {
        true => inflate::bare(there, entry.long).map(|(is, _)| is),
        false => Some(there.to_vec()),
    };
    let is = is.filter(|is| is.len() == entry.long && inflate::crc(is) == entry.crc);
    is.with_context(|| format!("{} is damaged", entry.name))
}

/// Makes one.
#[derive(Default)]
pub struct Made {
    data: Vec<u8>,
    list: Vec<u8>,
    many: u16,
}
impl Made {
    pub fn add(&mut self, name: &str, is: &[u8], packs: bool) {
        let packed = packs.then(|| pack::deflate(is));
        self.put(name, is, packed.as_deref(), &[]);
    }
    fn put(&mut self, name: &str, is: &[u8], packed: Option<&[u8]>, filling: &[u8]) {
        let there = packed.unwrap_or(is);
        let at = self.data.len() as u32;
        // Twice the same: which version reads it, how it is packed, when it is from (1980: a time nobody asks for),
        // its sum, and how long everything is.
        let mut about = vec![
            20,
            0,
            0,
            0,
            if packed.is_some() { 8 } else { 0 },
            0,
            0,
            0,
            0x21,
            0,
        ];
        about.extend(inflate::crc(is).to_le_bytes());
        about.extend((there.len() as u32).to_le_bytes());
        about.extend((is.len() as u32).to_le_bytes());
        about.extend((name.len() as u16).to_le_bytes());
        self.data.extend(b"PK\x03\x04");
        self.data.extend(&about);
        self.data.extend((filling.len() as u16).to_le_bytes());
        self.data.extend(name.as_bytes());
        self.data.extend(filling);
        self.data.extend(there);
        self.list.extend(b"PK\x01\x02\x14\0");
        self.list.extend(&about);
        self.list.extend([0; 12]);
        self.list.extend(at.to_le_bytes());
        self.list.extend(name.as_bytes());
        self.many += 1;
    }
    pub fn end(mut self) -> Vec<u8> {
        let (at, long) = (self.data.len() as u32, self.list.len() as u32);
        self.data.append(&mut self.list);
        self.data.extend(b"PK\x05\x06\0\0\0\0");
        self.data.extend(self.many.to_le_bytes());
        self.data.extend(self.many.to_le_bytes());
        self.data.extend(long.to_le_bytes());
        self.data.extend(at.to_le_bytes());
        self.data.extend([0, 0]);
        self.data
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// As `zipalign` does it: what stands before its bytes is made longer until they begin where they should.
    pub fn add_at(made: &mut Made, name: &str, is: &[u8], every: usize) {
        let from = made.data.len() + 30 + name.len();
        let filling = vec![0; from.next_multiple_of(every) - from];
        made.put(name, is, None, &filling);
    }

    #[test]
    fn what_goes_in_comes_out() {
        let mut made = Made::default();
        made.add("a.txt", &[b'a'; 1000], true);
        made.add("b/è.txt", b"b", false);
        add_at(&mut made, "c", b"see", 4096);
        made.add("empty", b"", true);
        let data = made.end();
        let all = entries(&data).unwrap();
        let names: Vec<_> = all
            .iter()
            .map(|one| (&*one.name, one.is_packed, one.long))
            .collect();
        assert_eq!(
            names,
            [
                ("a.txt", true, 1000),
                ("b/è.txt", false, 1),
                ("c", false, 3),
                ("empty", true, 0)
            ]
        );
        assert_eq!(all[2].at % 4096, 0);
        assert_eq!(read(&data, &all[0]).unwrap(), [b'a'; 1000]);
        assert_eq!(read(&data, &all[2]).unwrap(), b"see");
        for damaged in 0..data.len() {
            let mut data = data.clone();
            data[damaged] ^= 0x55;
            for one in entries(&data).into_iter().flatten() {
                let _ = read(&data, &one);
            }
            let _ = entries(&data[..damaged]);
        }
    }
}
