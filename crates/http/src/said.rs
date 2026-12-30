//! A server that is none: what it says is known beforehand. For tests, and for the fuzzer.

use crate::wire::{read_head, Frame, Incoming};
use crate::Method;
use std::io;

/// What a server says, in the parts in which it comes.
pub(crate) struct Said {
    parts: std::vec::IntoIter<Vec<u8>>,
    here: Vec<u8>,
}
pub(crate) fn heard_in(parts: Vec<Vec<u8>>) -> Said {
    let (parts, here) = (parts.into_iter(), Vec::new());
    Said { parts, here }
}
impl Incoming for Said {
    fn here(&self) -> &[u8] {
        &self.here
    }
    fn took(&mut self, count: usize) {
        self.here.drain(..count);
    }
    fn more(&mut self) -> io::Result<usize> {
        let part = self.parts.next().unwrap_or_default();
        self.here.extend_from_slice(&part);
        Ok(part.len())
    }
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.here.is_empty() {
            self.more()?;
        }
        let count = into.len().min(self.here.len());
        into[..count].copy_from_slice(&self.here[..count]);
        self.took(count);
        Ok(count)
    }
}
/// One answer, its body by so much at a time.
pub(crate) fn read_all(from: &mut Said, method: Method, room: usize) -> io::Result<(u16, Vec<u8>)> {
    let head = read_head(from)?;
    let mut frame = Frame::of(method, &head)?;
    let (mut all, mut some) = (Vec::new(), vec![0; room]);
    loop {
        match frame.read(from, &mut some)? {
            0 => return Ok((head.status.as_u16(), all)),
            count => all.extend_from_slice(&some[..count]),
        }
    }
}

/// Any bytes as the answers of a server: they are the same however they are cut.
#[cfg(fuzzing)]
pub fn answers(data: &[u8]) {
    let Some((size, data)) = data.split_first() else {
        return;
    };
    let read = |mut from: Said, room: usize| {
        let mut all = Vec::new();
        while let Ok(answer) = read_all(&mut from, Method::GET, room) {
            all.push(answer);
            if all.len() > 100 {
                break;
            }
        }
        all
    };
    let whole = read(heard_in(vec![data.to_vec()]), 4096);
    let parts = data.chunks(usize::from(*size).max(1)).map(<[u8]>::to_vec);
    let cut = read(heard_in(parts.collect()), 7);
    assert_eq!(whole, cut);
}
