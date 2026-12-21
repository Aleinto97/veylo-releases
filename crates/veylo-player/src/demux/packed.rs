//! Packed audio: an HLS segment that is a bare run of AAC (ADTS) or MP3 frames, without a
//! container. YouTube's audio renditions come this way.
//!
//! RFC 8216 section 3.4: the segment starts with an ID3 tag whose `PRIV` frame,
//! `com.apple.streaming.transportStreamTimestamp`, holds the first frame's 33-bit 90 kHz
//! timestamp, on the same clock as the video's MPEG-TS segments.

use super::ts::{parse_adts_header, parse_mpeg_audio_header, AudioFrameHeader, TsClock};
use crate::{AudioCodec, AudioTrackInfo, MediaInfo, Packet, PlayerError, Result, TrackKind};

const TIMESTAMP_OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
const TRACK_ID: u32 = 1;

/// One frame's payload in the segment, and its start in seconds from the segment's first frame.
struct Frame {
    start: usize,
    end: usize,
    at: f64,
    secs: f64,
}

pub(crate) struct PackedAudio {
    data: Vec<u8>,
    frames: Vec<Frame>,
    next: usize,
    first_ts: Option<u64>,
    clock: TsClock,
    /// Timeline position of the first frame.
    base: f64,
    info: MediaInfo,
}

/// The size of the ID3v2 tag at the start of `b` (header, body and footer).
fn id3_len(b: &[u8]) -> Option<usize> {
    if b.len() < 10 || !b.starts_with(b"ID3") || b[6..10].iter().any(|x| x & 0x80 != 0) {
        return None;
    }
    let body = b[6..10]
        .iter()
        .fold(0usize, |n, x| (n << 7) | usize::from(*x));
    let footer = if b[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + body + footer)
}

fn id3_timestamp(tag: &[u8]) -> Option<u64> {
    let at = tag
        .windows(TIMESTAMP_OWNER.len())
        .position(|w| w == TIMESTAMP_OWNER)?
        + TIMESTAMP_OWNER.len();
    let raw: [u8; 8] = tag.get(at..at + 8)?.try_into().ok()?;
    Some(u64::from_be_bytes(raw) & 0x1_FFFF_FFFF)
}

fn frame_header(b: &[u8]) -> Option<(AudioCodec, AudioFrameHeader)> {
    parse_adts_header(b)
        .map(|h| (AudioCodec::Aac, h))
        .or_else(|| parse_mpeg_audio_header(b).map(|h| (AudioCodec::Mp3, h)))
}

impl PackedAudio {
    /// Whether a segment is packed audio rather than MPEG-TS (sync byte 0x47).
    pub(crate) fn sniff(b: &[u8]) -> bool {
        // Two frames in a row: a single header can be chance (M2TS packets start with free bytes).
        id3_len(b).is_some()
            || frame_header(b).is_some_and(|(codec, h)| {
                b.get(h.frame_len..)
                    .and_then(frame_header)
                    .is_some_and(|(next, _)| next == codec)
            })
    }

    pub(crate) fn open(data: Vec<u8>) -> Result<Self> {
        let mut frames: Vec<Frame> = Vec::new();
        let mut first_ts = None;
        let mut format: Option<(AudioCodec, AudioFrameHeader)> = None;
        let (mut o, mut at) = (0usize, 0f64);
        while o < data.len() {
            if let Some(len) = id3_len(&data[o..]) {
                let end = (o + len).min(data.len());
                if frames.is_empty() && first_ts.is_none() {
                    first_ts = id3_timestamp(&data[o..end]);
                }
                o = end;
                continue;
            }
            let Some((codec, h)) = frame_header(&data[o..]) else {
                o += 1; // damaged: find the next frame
                continue;
            };
            if format.as_ref().is_some_and(|(c, _)| *c != codec) {
                o += 1;
                continue;
            }
            if o + h.frame_len > data.len() {
                break;
            }
            let secs = f64::from(h.samples) / f64::from(h.sample_rate.max(1));
            frames.push(Frame {
                start: o + h.header_len,
                end: o + h.frame_len,
                at,
                secs,
            });
            at += secs;
            o += h.frame_len;
            format.get_or_insert((codec, h));
        }
        let Some((codec, h)) = format else {
            return Err(PlayerError::Demux(
                "packed audio segment without AAC or MP3 frames".into(),
            ));
        };
        let channels = h.channels.max(1);
        let extra_data = if codec == AudioCodec::Aac {
            super::make_aac_config(h.object_type.max(1), h.sample_rate, channels)
        } else {
            Vec::new()
        };
        let track = AudioTrackInfo {
            track_id: TRACK_ID,
            codec,
            sample_rate: h.sample_rate,
            channels,
            extra_data,
            duration_secs: at,
            lang: String::new(),
            title: String::new(),
            default: true,
            forced: false,
            pcm_format: None,
        };
        Ok(Self {
            data,
            frames,
            next: 0,
            first_ts,
            clock: TsClock::new(first_ts.unwrap_or(0), 0.0),
            base: 0.0,
            info: MediaInfo {
                duration_secs: at,
                audio: Some(track.clone()),
                audio_tracks: vec![track],
                ..MediaInfo::default()
            },
        })
    }

    pub(crate) fn info(&self) -> &MediaInfo {
        &self.info
    }

    pub(crate) fn first_timestamp(&self) -> Option<u64> {
        self.first_ts
    }

    pub(crate) fn clock(&self) -> TsClock {
        self.clock
    }

    /// Places the segment on the presentation's timeline: by its timestamp, else at `start`,
    /// where the playlist puts it.
    pub(crate) fn set_clock(&mut self, clock: TsClock, start: f64) {
        self.clock = clock;
        self.base = match self.first_ts {
            Some(ts) => self.clock.secs(ts),
            None => start,
        };
    }

    /// Continues at the frame playing at `time_secs`.
    pub(crate) fn seek(&mut self, time_secs: f64) {
        let t = time_secs - self.base;
        self.next = self
            .frames
            .partition_point(|f| f.at <= t + 1e-6)
            .saturating_sub(1);
    }

    pub(crate) fn next_packet(&mut self) -> Option<Packet> {
        let f = self.frames.get(self.next)?;
        self.next += 1;
        let pts = self.base + f.at;
        Some(Packet {
            track_id: TRACK_ID,
            kind: TrackKind::Audio,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: f.secs,
            is_keyframe: true,
            data: self.data[f.start..f.end].to_vec(),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The ID3 tag YouTube puts in front of a segment.
    pub(crate) fn timestamp_tag(ts: u64) -> Vec<u8> {
        let mut frame = b"PRIV".to_vec();
        frame.extend_from_slice(&((TIMESTAMP_OWNER.len() + 8) as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(TIMESTAMP_OWNER);
        frame.extend_from_slice(&ts.to_be_bytes());
        let mut tag = b"ID3\x03\x00\x00\x00\x00\x00".to_vec();
        tag.push(frame.len() as u8);
        tag.extend(frame);
        tag
    }

    fn adts(payload: usize) -> Vec<u8> {
        let len = payload + 7;
        let mut f = vec![
            0xFF,
            0xF1,
            0x50, // AAC LC, 44.1 kHz
            0x80 | (len >> 11) as u8,
            (len >> 3) as u8,
            ((len & 7) << 5) as u8 | 0x1F,
            0xFC,
        ];
        f.extend((0..payload).map(|i| i as u8 & 0x7F));
        f
    }

    #[test]
    fn frames_follow_the_timestamp_and_seek_lands_on_the_playing_one() {
        let mut seg = timestamp_tag(900_000);
        for _ in 0..10 {
            seg.extend(adts(50));
        }
        assert!(PackedAudio::sniff(&seg));
        let mut p = PackedAudio::open(seg).unwrap();
        let a = p.info().audio.clone().unwrap();
        assert_eq!(
            (a.codec, a.sample_rate, a.channels),
            (AudioCodec::Aac, 44100, 2)
        );
        assert_eq!(p.first_timestamp(), Some(900_000));
        // The video's clock started 1 s earlier.
        p.set_clock(TsClock::new(810_000, 5.0), 99.0);
        let step = 1024.0 / 44100.0;
        let all: Vec<Packet> = std::iter::from_fn(|| p.next_packet()).collect();
        assert_eq!(all.len(), 10);
        assert!((all[0].pts_secs - 6.0).abs() < 1e-9);
        assert!((all[9].pts_secs - (6.0 + 9.0 * step)).abs() < 1e-9);
        assert_eq!(all[0].data.len(), 50);
        p.seek(6.0 + 3.5 * step);
        assert!((p.next_packet().unwrap().pts_secs - (6.0 + 3.0 * step)).abs() < 1e-9);
        p.seek(0.0);
        assert!((p.next_packet().unwrap().pts_secs - 6.0).abs() < 1e-9);
    }

    #[test]
    fn without_a_timestamp_the_playlist_places_it_and_damage_is_skipped() {
        let mut seg = adts(40);
        seg.extend([1, 2, 3]);
        seg.extend(adts(40));
        seg.extend(&adts(40)[..20]);
        let mut p = PackedAudio::open(seg).unwrap();
        p.set_clock(TsClock::new(0, 0.0), 12.0);
        assert!((p.next_packet().unwrap().pts_secs - 12.0).abs() < 1e-9);
        assert!(p.next_packet().is_some());
        assert!(p.next_packet().is_none(), "a cut frame is left out");
        assert!(!PackedAudio::sniff(&[0x47; 188]));
        assert!(PackedAudio::open(timestamp_tag(1)).is_err());
        assert!(PackedAudio::open(b"ID3\x03\x00\x00\x7f\x7f\x7f\x7f".to_vec()).is_err());
    }
}
