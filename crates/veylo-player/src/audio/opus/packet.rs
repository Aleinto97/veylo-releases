//! Opus packet framing (RFC 6716 section 3): the TOC byte and the frame
//! packing codes 0-3 with padding, plus the self-delimited variant used by
//! every stream but the last of a multistream packet (RFC 6716 appendix B).

/// Most frames in one packet (120 ms of 2.5 ms frames).
pub(super) const MAX_FRAMES: usize = 48;
/// Largest Opus frame.
const MAX_FRAME_BYTES: usize = 1275;

/// Coding mode of a frame (TOC configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Silk,
    Hybrid,
    Celt,
}

/// Audio bandwidth of a frame (TOC configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bandwidth {
    Narrow,
    Medium,
    Wide,
    SuperWide,
    Full,
}

impl Bandwidth {
    /// The CELT end band of this bandwidth.
    pub fn celt_end_band(self) -> usize {
        match self {
            Self::Narrow => 13,
            Self::Medium | Self::Wide => 17,
            Self::SuperWide => 19,
            Self::Full => 21,
        }
    }
}

/// `opus_packet_get_mode`.
pub(super) fn toc_mode(toc: u8) -> Mode {
    if toc & 0x80 != 0 {
        Mode::Celt
    } else if toc & 0x60 == 0x60 {
        Mode::Hybrid
    } else {
        Mode::Silk
    }
}

/// `opus_packet_get_bandwidth`.
pub(super) fn toc_bandwidth(toc: u8) -> Bandwidth {
    const SILK: [Bandwidth; 4] = [
        Bandwidth::Narrow,
        Bandwidth::Medium,
        Bandwidth::Wide,
        Bandwidth::SuperWide,
    ];
    const CELT: [Bandwidth; 4] = [
        Bandwidth::Narrow,
        Bandwidth::Wide,
        Bandwidth::SuperWide,
        Bandwidth::Full,
    ];
    let i = usize::from((toc >> 5) & 3);
    match toc_mode(toc) {
        Mode::Celt => CELT[i],
        Mode::Hybrid if toc & 0x10 != 0 => Bandwidth::Full,
        Mode::Hybrid => Bandwidth::SuperWide,
        Mode::Silk => SILK[i],
    }
}

/// `opus_packet_get_samples_per_frame` at 48 kHz.
pub(super) fn toc_frame_size(toc: u8) -> usize {
    let size = usize::from((toc >> 3) & 3);
    match toc_mode(toc) {
        Mode::Celt => 120 << size,
        Mode::Hybrid if toc & 0x08 != 0 => 960,
        Mode::Hybrid => 480,
        Mode::Silk if size == 3 => 2880,
        Mode::Silk => 480 << size,
    }
}

/// `opus_packet_get_nb_channels`.
pub(super) fn toc_channels(toc: u8) -> usize {
    if toc & 0x04 != 0 {
        2
    } else {
        1
    }
}

/// One parsed packet: its TOC and the byte ranges of its frames.
#[derive(Debug, Clone)]
pub(super) struct Packet {
    pub toc: u8,
    pub count: usize,
    /// Start of the first frame in the input.
    pub payload_offset: usize,
    pub sizes: [u16; MAX_FRAMES],
    /// Bytes of the input this packet takes (frames and padding).
    pub packet_len: usize,
}

impl Packet {
    /// Samples per channel at 48 kHz.
    pub fn samples(&self) -> usize {
        self.count * toc_frame_size(self.toc)
    }
}

/// `parse_size`: a 1-2 byte frame length.
fn parse_size(data: &[u8]) -> Option<(usize, usize)> {
    match *data {
        [] => None,
        [b0, ..] if b0 < 252 => Some((usize::from(b0), 1)),
        [_] => None,
        [b0, b1, ..] => Some((4 * usize::from(b1) + usize::from(b0), 2)),
    }
}

/// `opus_packet_parse_impl`; `None` for an invalid packet.
pub(super) fn parse(packet: &[u8], self_delimited: bool) -> Option<Packet> {
    let (&toc, mut data) = packet.split_first()?;
    let framesize = toc_frame_size(toc);
    let mut len = data.len() as isize;
    let mut sizes = [0u16; MAX_FRAMES];
    let mut last_size = len;
    let mut pad = 0usize;
    let mut cbr = false;
    let count;
    match toc & 3 {
        0 => count = 1,
        1 => {
            count = 2;
            cbr = true;
            if !self_delimited {
                if len & 1 != 0 {
                    return None;
                }
                last_size = len / 2;
                sizes[0] = last_size.min(u16::MAX as isize) as u16;
            }
        }
        2 => {
            count = 2;
            let (size, bytes) = parse_size(data)?;
            len -= bytes as isize;
            if size as isize > len {
                return None;
            }
            data = &data[bytes..];
            sizes[0] = size as u16;
            last_size = len - size as isize;
        }
        _ => {
            let (&ch, rest) = data.split_first()?;
            data = rest;
            count = usize::from(ch & 0x3F);
            if count == 0 || framesize * count > 5760 {
                return None;
            }
            len -= 1;
            if ch & 0x40 != 0 {
                loop {
                    let (&p, rest) = data.split_first()?;
                    if len <= 0 {
                        return None;
                    }
                    data = rest;
                    len -= 1;
                    let tmp = if p == 255 { 254 } else { usize::from(p) };
                    len -= tmp as isize;
                    pad += tmp;
                    if p != 255 {
                        break;
                    }
                }
            }
            if len < 0 {
                return None;
            }
            cbr = ch & 0x80 == 0;
            if !cbr {
                last_size = len;
                for size_slot in sizes.iter_mut().take(count - 1) {
                    let (size, bytes) = parse_size(&data[..(len.max(0) as usize).min(data.len())])?;
                    len -= bytes as isize;
                    if size as isize > len {
                        return None;
                    }
                    data = &data[bytes..];
                    *size_slot = size as u16;
                    last_size -= (bytes + size) as isize;
                }
                if last_size < 0 {
                    return None;
                }
            } else if !self_delimited {
                last_size = len / count as isize;
                if last_size * count as isize != len {
                    return None;
                }
                for s in sizes.iter_mut().take(count - 1) {
                    *s = last_size.min(u16::MAX as isize) as u16;
                }
            }
        }
    }
    if self_delimited {
        let avail = (len.max(0) as usize).min(data.len());
        let (size, bytes) = parse_size(&data[..avail])?;
        len -= bytes as isize;
        if size as isize > len {
            return None;
        }
        data = &data[bytes..];
        sizes[count - 1] = size as u16;
        if cbr {
            if (size * count) as isize > len {
                return None;
            }
            for s in sizes.iter_mut().take(count - 1) {
                *s = size as u16;
            }
        } else if (bytes + size) as isize > last_size {
            return None;
        }
    } else {
        if last_size > MAX_FRAME_BYTES as isize || last_size < 0 {
            return None;
        }
        sizes[count - 1] = last_size as u16;
    }
    let payload_offset = packet.len() - data.len();
    let frames: usize = sizes[..count].iter().map(|&s| usize::from(s)).sum();
    // Every frame (and the padding) must lie inside the input.
    if frames + pad > data.len() {
        return None;
    }
    if sizes[..count]
        .iter()
        .any(|&s| usize::from(s) > MAX_FRAME_BYTES)
    {
        return None;
    }
    Some(Packet {
        toc,
        count,
        payload_offset,
        sizes,
        packet_len: (payload_offset + frames + pad).min(packet.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_fields() {
        // Config 31 (CELT FB 20 ms), stereo, code 0.
        let toc = (31 << 3) | 0x04;
        assert_eq!(toc_mode(toc), Mode::Celt);
        assert_eq!(toc_bandwidth(toc), Bandwidth::Full);
        assert_eq!(toc_frame_size(toc), 960);
        assert_eq!(toc_channels(toc), 2);
        // Config 16 (CELT NB 2.5 ms).
        assert_eq!(toc_bandwidth(16 << 3), Bandwidth::Narrow);
        assert_eq!(toc_frame_size(16 << 3), 120);
        // Config 3 (SILK NB 60 ms), 13 (hybrid SWB 20 ms), 15 (hybrid FB 20 ms).
        assert_eq!(
            (toc_mode(3 << 3), toc_frame_size(3 << 3)),
            (Mode::Silk, 2880)
        );
        assert_eq!(toc_bandwidth(13 << 3), Bandwidth::SuperWide);
        assert_eq!(
            (toc_bandwidth(15 << 3), toc_frame_size(15 << 3)),
            (Bandwidth::Full, 960)
        );
        assert_eq!(
            (toc_mode(12 << 3), toc_frame_size(12 << 3)),
            (Mode::Hybrid, 480)
        );
    }

    #[test]
    fn frame_packing_codes() {
        let toc = 31 << 3;
        let p = parse(&[toc, 1, 2, 3], false).unwrap();
        assert_eq!((p.count, p.payload_offset, p.sizes[0]), (1, 1, 3));
        // Code 1: two equal frames; odd payload is invalid.
        let p = parse(&[toc | 1, 1, 2, 3, 4], false).unwrap();
        assert_eq!((p.count, p.sizes[0], p.sizes[1]), (2, 2, 2));
        assert!(parse(&[toc | 1, 1, 2, 3], false).is_none());
        // Code 2: explicit first size.
        let p = parse(&[toc | 2, 1, 9, 8, 7], false).unwrap();
        assert_eq!(
            (p.count, p.payload_offset, p.sizes[0], p.sizes[1]),
            (2, 2, 1, 2)
        );
        assert!(parse(&[toc | 2, 5, 9], false).is_none());
        // Code 3 CBR, 3 frames of 2 bytes, 2 bytes of padding.
        let p = parse(&[toc | 3, 0x43, 2, 1, 1, 2, 2, 3, 3, 0, 0], false).unwrap();
        assert_eq!((p.count, p.payload_offset, p.sizes[2]), (3, 3, 2));
        assert_eq!(p.packet_len, 11);
        // Code 3 VBR, 2 frames (1 + rest).
        let p = parse(&[toc | 3, 0x82, 1, 5, 6, 7], false).unwrap();
        assert_eq!((p.sizes[0], p.sizes[1], p.payload_offset), (1, 2, 3));
        // Too long (49 x 2.5 ms isn't allowed; 7 x 20 ms > 120 ms).
        assert!(parse(&[toc | 3, 7], false).is_none());
        assert!(parse(&[], false).is_none());
    }

    #[test]
    fn self_delimited_sizes() {
        let toc = 31 << 3;
        // Code 0 with an explicit size 2 and a trailing second packet.
        let p = parse(&[toc, 2, 9, 9, toc, 1], true).unwrap();
        assert_eq!((p.payload_offset, p.sizes[0], p.packet_len), (2, 2, 4));
        // Code 1 CBR: one size for both frames.
        let p = parse(&[toc | 1, 1, 7, 8, 0xAA], true).unwrap();
        assert_eq!((p.sizes[0], p.sizes[1], p.packet_len), (1, 1, 4));
        assert!(parse(&[toc, 3, 9], true).is_none());
    }

    #[test]
    fn random_packets_never_panic() {
        let mut seed = 0x1234_5678u32;
        let mut buf = [0u8; 64];
        for _ in 0..200_000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let len = (seed >> 26) as usize;
            for b in buf.iter_mut().take(len) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *b = (seed >> 24) as u8;
            }
            for sd in [false, true] {
                if let Some(p) = parse(&buf[..len], sd) {
                    let total: usize = p.sizes[..p.count].iter().map(|&s| usize::from(s)).sum();
                    assert!(p.payload_offset + total <= len);
                    assert!(p.packet_len <= len);
                }
            }
        }
    }
}
