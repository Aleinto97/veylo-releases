//! The file of the film being played, read once more beside its player.

use std::fs::File;
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::Arc;

use super::http::{HttpStatsHandle, SideNotes};
use crate::ReadSeek;

/// The film's file. See [`crate::engine::PlayerHandle::file`].
#[derive(Clone)]
pub struct FilmFile(Place);

#[derive(Clone)]
pub(crate) enum Place {
    Http(HttpStatsHandle),
    Local(PathBuf),
}

/// What tells a file from any other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub bytes: u64,
    /// Its size plus the 64-bit words of its first and its last 64 KiB: what databases of
    /// subtitles call its hash, written with 16 hexadecimal digits.
    pub sum: u64,
}

/// So much is summed up at each end.
const END: usize = 64 << 10;

/// A reader, and its notes where it reads from the net.
type Beside = (Box<dyn ReadSeek>, Option<Arc<SideNotes>>);

impl Place {
    /// A reader of its own. `outlive`: it goes on when the film is closed.
    pub fn open(&self, outlive: bool) -> std::io::Result<Beside> {
        Ok(match self {
            Self::Http(http) => {
                let (reader, notes) = http.side_reader(outlive);
                (Box::new(reader), Some(notes))
            }
            Self::Local(path) => (Box::new(File::open(path)?), None),
        })
    }
}

impl FilmFile {
    /// Of the film played from `http`, or from this `path`.
    pub(crate) fn new(http: Option<&HttpStatsHandle>, path: Option<PathBuf>) -> Option<Self> {
        let http = http.filter(|h| h.content_length() > 0);
        let place = http.map(|h| Place::Http(h.clone()));
        place.or(path.map(Place::Local)).map(Self)
    }
    /// One on this device.
    pub fn local(path: PathBuf) -> Self {
        Self(Place::Local(path))
    }
    /// A reader of its own, for a few small places in it.
    pub(crate) fn reader(&self) -> std::io::Result<Box<dyn ReadSeek>> {
        Ok(self.0.open(false)?.0)
    }
    /// Where its link led in the end, and how long the file there is; none for one on this device.
    /// An address may carry credentials: never to be shown or logged.
    pub fn led_to(&self) -> Option<(veylo_base::url::Url, u64)> {
        match &self.0 {
            Place::Http(http) => Some((http.led_to(), http.content_length())),
            Place::Local(_) => None,
        }
    }
    /// Reads what tells it from any other file, on the caller's thread, which waits for it. With
    /// `at_hand` only if the film's own reader has it already, so that nothing is asked of a
    /// server. `None` too for a file that cannot be read now, or is too small to be a film.
    pub fn mark(&self, at_hand: bool) -> Option<Mark> {
        let (mut file, notes) = self.0.open(false).ok()?;
        let bytes = file.seek(SeekFrom::End(0)).ok()?;
        let last = bytes.checked_sub(END as u64).filter(|n| *n >= END as u64)?;
        if let Place::Http(http) = &self.0 {
            let here = http.at_hand(0..END as u64) && http.at_hand(last..bytes);
            if at_hand && !here {
                return None;
            }
        }
        let mut sum = bytes;
        let mut part = vec![0; END];
        for from in [0, last] {
            if let Some(notes) = &notes {
                notes.expect(END as u64);
            }
            file.seek(SeekFrom::Start(from)).ok()?;
            file.read_exact(&mut part).ok()?;
            let words = part
                .chunks_exact(8)
                .map(|w| w.try_into().unwrap_or_default());
            sum = words.fold(sum, |sum, w| sum.wrapping_add(u64::from_le_bytes(w)));
        }
        Some(Mark { bytes, sum })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_size_and_its_two_ends() {
        let path = std::env::temp_dir().join(format!("veylo-mark-{}", std::process::id()));
        let file = FilmFile::local(path.clone());
        let mark = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            file.mark(true)
        };
        // Nothing in it: its size alone.
        let mut film = vec![0u8; 300_000];
        let plain = |sum| {
            Some(Mark {
                bytes: 300_000,
                sum,
            })
        };
        assert_eq!(mark(&film), plain(300_000));
        // A word at the beginning, one at the end, and one in the middle, which does not count.
        film[8] = 1;
        film[150_000] = 9;
        let end = film.len() - 8;
        film[end + 1] = 2;
        assert_eq!(mark(&film), plain(300_000 + 1 + (2 << 8)));
        // It runs over.
        film[..8].fill(0xFF);
        assert_eq!(mark(&film), plain(300_000 + (2 << 8)));
        assert_eq!(mark(&film[..100_000]), None);
        let _ = std::fs::remove_file(&path);
        assert_eq!(file.mark(false), None);
    }

    #[test]
    fn a_server_is_asked_for_it_only_when_that_is_allowed() {
        use crate::io::test_server::{ServerOptions, TestServer};
        use crate::io::{HttpConfig, HttpRangeReader};
        use std::io::Read;
        let film: Vec<u8> = (0..900_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let path = std::env::temp_dir().join(format!("veylo-mark-net-{}", std::process::id()));
        std::fs::write(&path, &film).unwrap();
        let known = FilmFile::local(path.clone()).mark(true);
        let _ = std::fs::remove_file(path);
        assert!(known.is_some());

        let server = TestServer::start(vec![("/film.mkv", film)], ServerOptions::default());
        let config = HttpConfig {
            block_size: 64 << 10,
            max_cached_blocks: 4,
            ..HttpConfig::default()
        };
        let url = server.url("/film.mkv");
        let mut reader = HttpRangeReader::open(&url, config).unwrap();
        let file = FilmFile::new(Some(&reader.stats_handle()), None).unwrap();
        let mut some = [0; 1000];
        reader.read_exact(&mut some).unwrap();
        // Its end begins in the twelfth block.
        let end = format!("bytes={}-", 12 * (64 << 10));
        let asked = || server.state.ranges().iter().any(|r| r.starts_with(&end));
        assert_eq!(file.mark(true), None, "its end is not here");
        assert!(!asked());
        assert_eq!(file.mark(false), known);
        assert!(asked(), "{:?}", server.state.ranges());
    }
}
