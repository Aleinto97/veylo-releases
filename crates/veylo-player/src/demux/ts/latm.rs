//! AAC in LATM (ISO/IEC 14496-3, 1.7), as many HD channels of European
//! broadcasters send it: a frame may tell the decoder's set-up anew, and the
//! AAC in it begins in the middle of a byte.

use crate::bitstream::{BitReader, BitWriter};
use crate::{PlayerError, Result};

/// Bytes of the header around each frame: a sync word and its length.
const HEADER: usize = 3;

/// How the frames that follow are packed.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Config {
    /// The decoder's set-up (`AudioSpecificConfig`).
    pub decoder: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
    /// Samples of a channel in one piece of AAC.
    pub samples: u32,
    /// Pieces of AAC in a frame, and their size where it is always the same.
    pieces: u32,
    size: Option<usize>,
}

/// Unpacks a stream of them.
#[derive(Debug, Default)]
pub(super) struct Latm {
    pub config: Option<Config>,
}

fn unknown(what: &str) -> PlayerError {
    PlayerError::Demux(format!("LATM with {what}"))
}

/// Size of the frame at the start of `b`, by its header.
pub(super) fn frame_len(b: &[u8]) -> Option<usize> {
    let sync = b.len() >= HEADER && b[0] == 0x56 && b[1] & 0xE0 == 0xE0;
    sync.then(|| HEADER + (usize::from(b[1] & 0x1F) << 8 | usize::from(b[2])))
}

/// `LatmGetValue`.
fn value(r: &mut BitReader) -> Result<usize> {
    let bytes = r.read_bits(2)? + 1;
    Ok(r.read_bits(8 * bytes)? as usize)
}

fn object_type(r: &mut BitReader) -> Result<u32> {
    match r.read_bits(5)? {
        31 => Ok(32 + r.read_bits(6)?),
        t => Ok(t),
    }
}

fn sample_rate(r: &mut BitReader) -> Result<u32> {
    match r.read_bits(4)? {
        15 => r.read_bits(24),
        i => super::AAC_RATES
            .get(i as usize)
            .copied()
            .ok_or_else(|| unknown("an unknown rate")),
    }
}

/// Reads an `AudioSpecificConfig`: its rate, channels and samples a frame.
fn decoder_config(r: &mut BitReader) -> Result<(u32, u16, u32)> {
    let mut kind = object_type(r)?;
    let rate = sample_rate(r)?;
    let layout = r.read_bits(4)?;
    if matches!(kind, 5 | 29) {
        // SBR, said beforehand: what follows is the AAC below it.
        sample_rate(r)?;
        kind = object_type(r)?;
        if kind == 22 {
            r.skip_bits(4)?;
        }
    }
    if !matches!(kind, 1..=4 | 6 | 7 | 17 | 19..=23) {
        return Err(unknown("another sound than AAC"));
    }
    let samples = if r.read_flag()? { 960 } else { 1024 };
    if r.read_flag()? {
        r.skip_bits(14)?;
    }
    let extended = r.read_flag()?;
    let channels = match layout {
        1..=6 => layout as u16,
        7 | 12 | 14 => 8,
        11 => 7,
        _ => return Err(unknown("speakers of its own")),
    };
    if matches!(kind, 6 | 20) {
        r.skip_bits(3)?;
    }
    if extended {
        let more = match kind {
            22 => 16,
            17 | 19 | 20 | 23 => 3,
            _ => 0,
        };
        r.skip_bits(more + 1)?;
    }
    Ok((rate, channels, samples))
}

/// `StreamMuxConfig`, for one stream of sound.
fn mux_config(r: &mut BitReader) -> Result<Config> {
    let lengths = r.read_flag()?;
    if lengths {
        if r.read_flag()? {
            return Err(unknown("a later version"));
        }
        value(r)?;
    }
    let in_step = r.read_flag()?;
    let pieces = r.read_bits(6)? + 1;
    if !in_step || r.read_bits(4)? != 0 || r.read_bits(3)? != 0 {
        return Err(unknown("more than one stream"));
    }
    let told = if lengths { Some(value(r)?) } else { None };
    let mut ahead = r.clone();
    let (sample_rate, channels, samples) = decoder_config(&mut ahead)?;
    let bits = told.unwrap_or(ahead.position() - r.position());
    if bits > r.bits_left() {
        return Err(unknown("too little of its set-up"));
    }
    let mut decoder = BitWriter::default();
    decoder.copy(r, bits)?;
    let size = match r.read_bits(3)? {
        0 => {
            r.skip_bits(8)?;
            None
        }
        1 => Some(r.read_bits(9)? as usize + 20),
        _ => return Err(unknown("another sound than AAC")),
    };
    // What else is in it follows the AAC: nobody needs its length.
    if r.read_flag()? {
        if lengths {
            value(r)?;
        } else {
            while r.read_flag()? {
                r.skip_bits(8)?;
            }
            r.skip_bits(8)?;
        }
    }
    if r.read_flag()? {
        r.skip_bits(8)?;
    }
    Ok(Config {
        decoder: decoder.into_bytes(),
        sample_rate,
        channels,
        samples,
        pieces,
        size,
    })
}

impl Latm {
    /// The pieces of AAC in a whole frame, header and all. None until a
    /// frame told how they are packed.
    pub fn read(&mut self, frame: &[u8]) -> Result<Vec<Vec<u8>>> {
        let mut r = BitReader::new(frame.get(HEADER..).unwrap_or_default());
        if !r.read_flag()? {
            self.config = Some(mux_config(&mut r)?);
        }
        let Some(config) = &self.config else {
            return Ok(Vec::new());
        };
        let mut pieces = Vec::new();
        for _ in 0..config.pieces {
            let size = match config.size {
                Some(size) => size,
                None => {
                    let mut size = 0;
                    loop {
                        let part = r.read_bits(8)? as usize;
                        size += part;
                        if part < 255 {
                            break size;
                        }
                    }
                }
            };
            if size * 8 > r.bits_left() {
                return Err(unknown("a frame cut short"));
            }
            let mut piece = BitWriter::default();
            piece.copy(&mut r, size * 8)?;
            pieces.push(piece.into_bytes());
        }
        Ok(pieces)
    }
}

#[cfg(test)]
pub(super) use tests::frame as test_frame;

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame around `aac`, which tells its set-up (AAC LC, 48 kHz, stereo)
    /// when `config`; `lengths` in the later way of writing it.
    pub(crate) fn frame(aac: &[&[u8]], config: bool, lengths: bool) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.bit(!config);
        if config {
            w.bit(lengths);
            if lengths {
                w.bit(false);
                w.put(0, 2);
                w.put(0xFF, 8);
            }
            w.bit(true);
            w.put(aac.len() as u64 - 1, 6);
            w.put(0, 4 + 3);
            if lengths {
                w.put(0, 2);
                w.put(16, 8);
            }
            w.put(0b0001_0001_1001_0000, 16);
            w.put(0, 3);
            w.put(0xFF, 8);
            w.bit(false);
            w.bit(false);
        }
        for unit in aac {
            let mut left = unit.len();
            while left >= 255 {
                w.put(255, 8);
                left -= 255;
            }
            w.put(left as u64, 8);
            for b in *unit {
                w.put(u64::from(*b), 8);
            }
        }
        let body = w.into_bytes();
        let mut out = vec![0x56, 0xE0 | (body.len() >> 8) as u8, body.len() as u8];
        out.extend(body);
        out
    }

    #[test]
    fn frames_give_their_aac_and_its_set_up() {
        let long: Vec<u8> = (0..600).map(|i| i as u8).collect();
        for lengths in [false, true] {
            let mut latm = Latm::default();
            // Nothing can be told of one that came before its set-up.
            assert!(latm
                .read(&frame(&[b"lost"], false, lengths))
                .unwrap()
                .is_empty());
            let first = frame(&[b"abc", &long], true, lengths);
            assert_eq!(frame_len(&first), Some(first.len()));
            assert_eq!(latm.read(&first).unwrap(), [b"abc".to_vec(), long.clone()]);
            let config = latm.config.clone().unwrap();
            assert_eq!(config.decoder, [0x11, 0x90]);
            assert_eq!(
                (config.sample_rate, config.channels, config.samples),
                (48_000, 2, 1024)
            );
            let next = frame(&[b"def", b"g"], false, lengths);
            assert_eq!(latm.read(&next).unwrap(), [b"def".to_vec(), b"g".to_vec()]);
            assert!(latm.read(&next[..5]).is_err(), "cut short");
        }
        assert_eq!(frame_len(&[0x56, 0xC0, 0]), None);
    }

    #[test]
    fn damaged_frames_do_not_panic() {
        let long: Vec<u8> = (0..300).map(|i| i as u8).collect();
        for lengths in [false, true] {
            let first = frame(&[b"abc", &long], true, lengths);
            crate::robust::hammer("LATM frame", &first, |bytes| {
                let mut latm = Latm::default();
                let _ = frame_len(&bytes);
                let read = latm.read(&bytes).is_ok();
                // The next one, by whatever set-up the damaged one told.
                let _ = latm.read(&frame(&[b"def"], false, lengths));
                read
            });
        }
    }
}
