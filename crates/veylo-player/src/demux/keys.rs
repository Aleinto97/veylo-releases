//! Where a film's key pictures are, to read one of them beside the playback.

use std::sync::Arc;

use super::{mkv, mp4};
use crate::{ReadSeek, Result};

/// The key pictures of a file: when each is shown, and where it is.
pub struct KeyIndex {
    /// Seconds, rising.
    pub times: Vec<f64>,
    pub(super) file: KeyFile,
}
pub(super) enum KeyFile {
    /// The place and the size of each.
    Mp4(Vec<(u64, u32)>),
    Matroska(Box<mkv::Keys>),
}

impl KeyIndex {
    /// The bytes picture `i` takes: at most these when `false` (Matroska says only where the next
    /// one is).
    pub fn bytes(&self, i: usize) -> (u64, bool) {
        match &self.file {
            KeyFile::Mp4(places) => (places.get(i).map_or(0, |p| u64::from(p.1)), true),
            KeyFile::Matroska(keys) => (keys.reach(i), false),
        }
    }

    /// Where picture `i` begins (in Matroska the cluster it is in).
    pub fn place(&self, i: usize) -> u64 {
        match &self.file {
            KeyFile::Mp4(places) => places.get(i).map_or(0, |p| p.0),
            KeyFile::Matroska(keys) => keys.place(i),
        }
    }
}

/// Reads key pictures through a byte source of its own.
pub struct KeyReader {
    index: Arc<KeyIndex>,
    source: KeySource,
}
enum KeySource {
    Mp4(Box<dyn ReadSeek>),
    Matroska(Box<mkv::MkvDemuxer>),
}

impl KeyReader {
    pub fn open(index: Arc<KeyIndex>, reader: Box<dyn ReadSeek>) -> Result<Self> {
        let source = match &index.file {
            KeyFile::Mp4(_) => KeySource::Mp4(reader),
            KeyFile::Matroska(keys) => {
                KeySource::Matroska(Box::new(mkv::MkvDemuxer::of_keys(keys, reader)?))
            }
        };
        Ok(Self { index, source })
    }

    /// The packet of picture `i`.
    pub fn packet(&mut self, i: usize) -> Result<Vec<u8>> {
        match (&mut self.source, &self.index.file) {
            (KeySource::Mp4(reader), KeyFile::Mp4(places)) => mp4::read_key(reader, places.get(i)),
            (KeySource::Matroska(d), _) => d.key_packet(i),
            _ => unreachable!("opened from its own index"),
        }
    }
}
