//! The sound of a transport stream, cut into what its decoder takes: one
//! frame a packet, wherever the borders of the PES packets lie.

use super::latm::{self, Latm};
use super::{parse_ac3_header, parse_adts_header, parse_mpeg_audio_header, AudioFrameHeader};
use crate::{AudioCodec, PcmFormat};
use veylo_base::log;

/// Bytes of an incomplete frame carried to the next PES packet.
const MAX_CARRY: usize = 16 * 1024;
/// The longest of the frame headers.
const HEADER: usize = 9;

/// How the frames of a sound lie in its PES packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Framing {
    /// AAC, each frame with a header of its own.
    Adts,
    /// AAC in LATM.
    Latm,
    MpegAudio,
    /// AC-3 and E-AC-3.
    Dolby,
    /// LPCM of a Blu-ray.
    Lpcm,
    /// Each PES packet is handed on whole (DTS, TrueHD).
    Whole,
}

/// What the first frames say of a sound.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Format {
    pub rate: u32,
    pub channels: u16,
    pub decoder: Vec<u8>,
    pub pcm: Option<PcmFormat>,
}

/// A frame for the decoder.
#[derive(Debug, PartialEq)]
pub(super) struct Frame {
    pub at: f64,
    /// How long it plays (0: only the decoder knows).
    pub secs: f64,
    pub data: Vec<u8>,
}

/// The header of the frame at the start of `b`. One without samples goes
/// with the frame before it.
fn header(framing: Framing, b: &[u8]) -> Option<AudioFrameHeader> {
    match framing {
        Framing::Adts => parse_adts_header(b),
        Framing::MpegAudio => parse_mpeg_audio_header(b),
        Framing::Dolby => parse_ac3_header(b).map(|(_, h)| h),
        Framing::Latm => latm::frame_len(b).map(|frame_len| AudioFrameHeader {
            object_type: 0,
            sample_rate: 0,
            channels: 0,
            header_len: 0,
            frame_len,
            samples: 0,
        }),
        Framing::Lpcm | Framing::Whole => None,
    }
}

/// What `payload`, of a PES packet, says of its sound.
pub(super) fn format(framing: Framing, codec: &AudioCodec, payload: &[u8]) -> Option<Format> {
    let known = |rate, channels| Format {
        rate,
        channels,
        decoder: Vec::new(),
        pcm: None,
    };
    let mut headers = (0..payload.len()).filter_map(|i| Some((i, header(framing, &payload[i..])?)));
    match framing {
        Framing::Whole => crate::audio::probe_format(codec, payload).map(|(r, c)| known(r, c)),
        Framing::Lpcm => {
            let l = Lpcm::parse(payload)?;
            let pcm = Some(l.format());
            Some(Format {
                pcm,
                ..known(l.rate, l.order.len() as u16)
            })
        }
        Framing::Latm => headers.find_map(|(i, h)| {
            let mut latm = Latm::default();
            latm.read(payload.get(i..i + h.frame_len)?).ok()?;
            let c = latm.config?;
            Some(Format {
                decoder: c.decoder,
                ..known(c.sample_rate, c.channels)
            })
        }),
        Framing::Adts => headers.next().map(|(_, h)| {
            // (It may leave its speakers to the stream (0): the decoder finds
            // them, the output needs a number to open.)
            let channels = h.channels.max(1);
            let decoder =
                super::super::make_aac_config(h.object_type.max(1), h.sample_rate, channels);
            Format {
                decoder,
                ..known(h.sample_rate, channels)
            }
        }),
        Framing::MpegAudio => headers
            .next()
            .map(|(_, h)| known(h.sample_rate, h.channels.max(1))),
        Framing::Dolby => {
            let (_, first) = headers.find(|(_, h)| h.samples > 0)?;
            Some(known(first.sample_rate, first.channels))
        }
    }
}

/// Cuts a sound into frames.
#[derive(Default)]
pub(super) struct Cutter {
    /// The begun frame at the end of the last PES packet.
    carry: Vec<u8>,
    /// Where the next frame begins that no timestamp is for.
    next: Option<f64>,
    latm: Latm,
}

impl Cutter {
    /// Hands `out` the frames that `payload` completes. `at`: the time of the
    /// first one that begins in it.
    pub fn feed(
        &mut self,
        framing: Framing,
        at: Option<f64>,
        payload: Vec<u8>,
        mut out: impl FnMut(Frame),
    ) {
        match framing {
            Framing::Whole => {
                let at = at.or(self.next).unwrap_or(0.0);
                return out(Frame {
                    at,
                    secs: 0.0,
                    data: payload,
                });
            }
            Framing::Lpcm => {
                let Some(l) = Lpcm::parse(&payload) else {
                    return;
                };
                let at = at.or(self.next).unwrap_or(0.0);
                let (data, secs) = l.samples(&payload[LPCM_HEADER..]);
                self.next = Some(at + secs);
                return out(Frame { at, secs, data });
            }
            _ => {}
        }
        let carried = self.carry.len();
        // Without a carried frame the payload itself is the buffer (no copy).
        let mut buf = if carried == 0 {
            payload
        } else {
            let mut carry = std::mem::take(&mut self.carry);
            carry.extend_from_slice(&payload);
            carry
        };
        // (A frame waits for more channels of its sound, which come behind it.)
        let mut ready: Option<Frame> = None;
        let mut told = at;
        let mut o = 0;
        while o < buf.len() {
            let Some(h) = header(framing, &buf[o..]) else {
                if buf.len() - o < HEADER {
                    break; // maybe a header that is cut, too
                }
                o += 1;
                continue;
            };
            if o + h.frame_len > buf.len() {
                break;
            }
            let frame = &buf[o..o + h.frame_len];
            let own_time = if o >= carried { told.take() } else { None };
            let at = own_time.or(self.next).or(at).unwrap_or(0.0);
            o += h.frame_len;
            if framing == Framing::Latm {
                let units = self.latm.read(frame).unwrap_or_else(|e| {
                    log::debug!("ts: {e}");
                    Vec::new()
                });
                let Some(c) = &self.latm.config else { continue };
                let secs = f64::from(c.samples) / f64::from(c.sample_rate.max(1));
                let count = units.len();
                for (i, data) in units.into_iter().enumerate() {
                    out(Frame {
                        at: at + i as f64 * secs,
                        secs,
                        data,
                    });
                }
                self.next = Some(at + count as f64 * secs);
                continue;
            }
            if let (0, Some(first)) = (h.samples, &mut ready) {
                first.data.extend_from_slice(frame);
                continue;
            }
            if let Some(before) = ready.take() {
                out(before);
            }
            let secs = f64::from(h.samples) / f64::from(h.sample_rate.max(1));
            self.next = Some(at + secs);
            let data = frame[h.header_len..].to_vec();
            ready = Some(Frame { at, secs, data });
        }
        if let Some(last) = ready {
            out(last);
        }
        if buf.len() - o <= MAX_CARRY {
            // The unfinished tail becomes the carry, in the buffer at hand
            // (moved to its front) instead of a fresh copy.
            buf.copy_within(o.., 0);
            buf.truncate(buf.len() - o);
            if buf.capacity() > 4 * MAX_CARRY {
                buf.shrink_to(MAX_CARRY);
            }
            self.carry = buf;
        }
    }
}

/// Bytes in front of the LPCM of each PES packet.
const LPCM_HEADER: usize = 4;

/// The LPCM of a Blu-ray: big-endian samples of 16 or 24 bits, an even number
/// of channels in an order of its own.
struct Lpcm {
    rate: u32,
    /// Bytes of a sample.
    bytes: usize,
    /// Which of the channels goes where ([`crate::audio`]'s order), and none
    /// where there is nothing for a speaker.
    order: &'static [Option<usize>],
    /// How many there are in the stream.
    stored: usize,
}

impl Lpcm {
    fn parse(b: &[u8]) -> Option<Self> {
        const fn all<const N: usize>(from: [usize; N]) -> [Option<usize>; N] {
            let mut out = [None; N];
            let mut i = 0;
            while i < N {
                out[i] = if from[i] < 8 { Some(from[i]) } else { None };
                i += 1;
            }
            out
        }
        static MONO: [Option<usize>; 1] = all([0]);
        static STEREO: [Option<usize>; 2] = all([0, 1]);
        static FRONT: [Option<usize>; 3] = all([0, 1, 2]);
        // One speaker behind the listener plays from both.
        static BACK: [Option<usize>; 4] = all([0, 1, 2, 2]);
        static FRONT_BACK: [Option<usize>; 5] = all([0, 1, 2, 3, 3]);
        static QUAD: [Option<usize>; 4] = all([0, 1, 2, 3]);
        static FIVE: [Option<usize>; 5] = all([0, 1, 2, 3, 4]);
        static FIVE_ONE: [Option<usize>; 6] = all([0, 1, 2, 5, 3, 4]);
        static SEVEN: [Option<usize>; 8] = all([0, 1, 2, 8, 4, 5, 3, 6]);
        static SEVEN_ONE: [Option<usize>; 8] = all([0, 1, 2, 7, 4, 5, 3, 6]);
        let b = b.get(..LPCM_HEADER)?;
        let (order, channels): (&'static [Option<usize>], usize) = match b[2] >> 4 {
            1 => (&MONO, 1),
            3 => (&STEREO, 2),
            4 => (&FRONT, 3),
            5 => (&BACK, 3),
            6 => (&FRONT_BACK, 4),
            7 => (&QUAD, 4),
            8 => (&FIVE, 5),
            9 => (&FIVE_ONE, 6),
            10 => (&SEVEN, 7),
            11 => (&SEVEN_ONE, 8),
            _ => return None,
        };
        Some(Self {
            rate: match b[2] & 0x0F {
                1 => 48_000,
                4 => 96_000,
                5 => 192_000,
                _ => return None,
            },
            bytes: match b[3] >> 6 {
                1 => 2,
                // (20 bits are stored as 24.)
                2 | 3 => 3,
                _ => return None,
            },
            order,
            stored: channels.next_multiple_of(2),
        })
    }

    fn format(&self) -> PcmFormat {
        if self.bytes == 2 {
            PcmFormat::S16Be
        } else {
            PcmFormat::S24Be
        }
    }

    /// The samples in the player's order, and how long they play.
    fn samples(&self, stored: &[u8]) -> (Vec<u8>, f64) {
        let instants = stored.chunks_exact(self.stored * self.bytes);
        let secs = instants.len() as f64 / f64::from(self.rate);
        let mut out = Vec::with_capacity(instants.len() * self.order.len() * self.bytes);
        for all in instants {
            for from in self.order {
                match from {
                    Some(c) => out.extend_from_slice(&all[c * self.bytes..][..self.bytes]),
                    None => out.extend(std::iter::repeat_n(0, self.bytes)),
                }
            }
        }
        (out, secs)
    }
}

#[cfg(test)]
mod tests {
    use super::super::latm::test_frame;
    use super::*;

    const SILENCE: &[u8] = include_bytes!("../../audio/silence.ac3");

    fn feed(c: &mut Cutter, framing: Framing, at: Option<f64>, payload: &[u8]) -> Vec<Frame> {
        let mut frames = Vec::new();
        c.feed(framing, at, payload.to_vec(), |f| frames.push(f));
        frames
    }

    /// Regression: only AAC and MP3 went over the border of a PES packet; the
    /// rest of a Dolby frame was thrown away.
    #[test]
    fn a_dolby_frame_goes_on_in_the_next_pes() {
        let (_, h) = parse_ac3_header(SILENCE).unwrap();
        let one = &SILENCE[..h.frame_len];
        let secs = f64::from(h.samples) / f64::from(h.sample_rate);
        let stream = [one, one, one].concat();
        let cut = h.frame_len + 100;
        let mut c = Cutter::default();
        let first = feed(&mut c, Framing::Dolby, Some(1.0), &stream[..cut]);
        assert_eq!(first.len(), 1);
        assert_eq!(
            (first[0].at, first[0].secs, &*first[0].data),
            (1.0, secs, one)
        );
        // The time of the PES is that of the first frame that begins in it.
        let rest = feed(&mut c, Framing::Dolby, Some(5.0), &stream[cut..]);
        assert_eq!(rest.len(), 2);
        assert!((rest[0].at - (1.0 + secs)).abs() < 1e-9);
        assert_eq!((rest[1].at, &*rest[1].data), (5.0, one));
        // Damage in between is stepped over.
        let damaged = [&[0x0B, 0, 7, 7][..], one].concat();
        assert_eq!(feed(&mut c, Framing::Dolby, None, &damaged).len(), 1);
        assert_eq!(
            format(Framing::Dolby, &AudioCodec::Ac3, &damaged).map(|f| (f.rate, f.channels)),
            Some((h.sample_rate, h.channels))
        );
    }

    #[test]
    fn latm_gives_aac() {
        let stream = [
            test_frame(&[b"lost"], false, false),
            test_frame(&[b"one", b"two"], true, false),
            test_frame(&[b"three", b"four"], false, false),
        ]
        .concat();
        let known = format(Framing::Latm, &AudioCodec::Aac, &stream).unwrap();
        assert_eq!(
            (known.rate, known.channels, &*known.decoder),
            (48_000, 2, &[0x11, 0x90][..])
        );
        let mut c = Cutter::default();
        let mut frames = feed(&mut c, Framing::Latm, Some(2.0), &stream[..20]);
        frames.extend(feed(&mut c, Framing::Latm, None, &stream[20..]));
        let data: Vec<&[u8]> = frames.iter().map(|f| &*f.data).collect();
        assert_eq!(data, [&b"one"[..], b"two", b"three", b"four"]);
        let steps: Vec<f64> = frames.windows(2).map(|w| w[1].at - w[0].at).collect();
        assert!(
            steps.iter().all(|s| (s - 1024.0 / 48_000.0).abs() < 1e-9),
            "{steps:?}"
        );
    }

    #[test]
    fn lpcm_is_put_into_the_order_of_the_player() {
        // 5.1 at 48 kHz in 24 bits: L R C Ls Rs LFE.
        let mut pes = vec![0, 0, 0x91, 0xC0];
        for instant in 0..2u8 {
            for channel in 0..6u8 {
                pes.extend([instant, channel, 9]);
            }
        }
        let known = format(Framing::Lpcm, &AudioCodec::Pcm, &pes).unwrap();
        assert_eq!(
            (known.rate, known.channels, known.pcm),
            (48_000, 6, Some(PcmFormat::S24Be))
        );
        let mut c = Cutter::default();
        let frames = feed(&mut c, Framing::Lpcm, Some(3.0), &pes);
        assert_eq!((frames.len(), frames[0].secs), (1, 2.0 / 48_000.0));
        let order: Vec<u8> = frames[0].data.chunks(3).map(|s| s[1]).collect();
        assert_eq!(order, [0, 1, 2, 5, 3, 4, 0, 1, 2, 5, 3, 4]);
        // Mono fills up to two channels; seven leave the bass speaker silent.
        let l = Lpcm::parse(&[0, 0, 0x11, 0x40]).unwrap();
        assert_eq!(l.samples(&[1, 2, 0, 0, 3, 4, 0, 0]).0, [1, 2, 3, 4]);
        let l = Lpcm::parse(&[0, 0, 0xA4, 0x40]).unwrap();
        let stored: Vec<u8> = (1..=8).flat_map(|c| [c, c]).collect();
        let order: Vec<u8> = l.samples(&stored).0.chunks(2).map(|s| s[0]).collect();
        assert_eq!((l.rate, order), (96_000, vec![1, 2, 3, 0, 5, 6, 4, 7]));
        assert!(Lpcm::parse(&[0, 0, 0x21, 0x40]).is_none());
        assert!(Lpcm::parse(&[0, 0, 0x31, 0x00]).is_none());
    }
}
