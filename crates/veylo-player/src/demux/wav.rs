//! Pure-Rust RIFF/WAVE (`.wav`) PCM demuxer.
//!
//! Supports uncompressed PCM (`WAVE_FORMAT_PCM`), IEEE float
//! (`WAVE_FORMAT_IEEE_FLOAT`), and `WAVE_FORMAT_EXTENSIBLE` with PCM or float
//! subformat. Unknown metadata chunks (`LIST`, `INFO`, `JUNK`, `bext`, ...)
//! are skipped with RIFF word alignment.

use std::fs::File;
use std::io::SeekFrom;
use std::path::Path;

use super::{Access, ENDLESS};

use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PcmFormat, PlayerError, ReadSeek,
    Result, TrackKind,
};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// Frames emitted per [`Demuxer::next_packet`] call (~21 ms at 48 kHz).
const PACKET_FRAMES: usize = 1024;
/// Upper bound on a `fmt ` chunk we buffer into memory.
const MAX_FMT_SIZE: u64 = 64 * 1024;
/// KSDATAFORMAT_SUBTYPE_PCM / IEEE_FLOAT tail bytes after the 16-bit tag.
const SUBFORMAT_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(format!("wav: {}", msg.into()))
}

fn read_exact_or_eof(r: &mut dyn ReadSeek, buf: &mut [u8]) -> Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        let n = r.read(&mut buf[got..])?;
        if n == 0 {
            if got == 0 {
                return Ok(false);
            }
            return Err(err("truncated chunk"));
        }
        got += n;
    }
    Ok(true)
}

fn pcm_format(tag: u16, bits_per_sample: u16) -> Result<PcmFormat> {
    match (tag, bits_per_sample) {
        (WAVE_FORMAT_PCM, 8) => Ok(PcmFormat::U8),
        (WAVE_FORMAT_PCM, 16) => Ok(PcmFormat::S16Le),
        (WAVE_FORMAT_PCM, 24) => Ok(PcmFormat::S24Le),
        (WAVE_FORMAT_PCM, 32) => Ok(PcmFormat::S32Le),
        (WAVE_FORMAT_IEEE_FLOAT, 32) => Ok(PcmFormat::F32Le),
        (WAVE_FORMAT_IEEE_FLOAT, 64) => Ok(PcmFormat::F64Le),
        _ => Err(err(format!(
            "unsupported format tag {tag:#x} ({bits_per_sample}-bit)"
        ))),
    }
}

struct Fmt {
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    pcm: PcmFormat,
}

fn parse_fmt(data: &[u8]) -> Result<Fmt> {
    if data.len() < 16 {
        return Err(err("fmt chunk too short"));
    }
    let mut tag = u16::from_le_bytes([data[0], data[1]]);
    let channels = u16::from_le_bytes([data[2], data[3]]);
    let sample_rate = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let block_align = usize::from(u16::from_le_bytes([data[12], data[13]]));
    let bits = u16::from_le_bytes([data[14], data[15]]);

    if tag == WAVE_FORMAT_EXTENSIBLE {
        if data.len() < 40 {
            return Err(err("extensible fmt chunk too short"));
        }
        let sub = &data[24..40];
        if sub[2..] != SUBFORMAT_TAIL {
            return Err(err("unsupported extensible subformat GUID"));
        }
        tag = u16::from_le_bytes([sub[0], sub[1]]);
    }

    if channels == 0 || sample_rate == 0 {
        return Err(err("invalid channel count or sample rate"));
    }
    let pcm = pcm_format(tag, bits)?;
    let bytes_per_sample = usize::from(bits / 8);
    let min_align = usize::from(channels).saturating_mul(bytes_per_sample);
    if min_align == 0 || block_align < min_align {
        return Err(err("invalid block_align"));
    }
    Ok(Fmt {
        channels,
        sample_rate,
        block_align,
        pcm,
    })
}

pub struct WavDemuxer {
    reader: Box<dyn ReadSeek>,
    info: MediaInfo,
    data_offset: u64,
    data_len: u64,
    pos_bytes: u64,
    block_align: usize,
    sample_rate: u32,
}

impl WavDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        Self::open_reader(Box::new(file))
    }

    pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Self> {
        Self::open_with(reader, Access::Anywhere)
    }

    /// [`WavDemuxer::open_reader`] of a source that may not be readable from
    /// everywhere.
    pub(crate) fn open_with(mut reader: Box<dyn ReadSeek>, access: Access) -> Result<Self> {
        let file_len = access.length(&mut *reader)?;
        let mut header = [0u8; 12];
        if !read_exact_or_eof(&mut *reader, &mut header)? {
            return Err(err("empty file"));
        }
        if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
            return Err(err("missing RIFF/WAVE header"));
        }

        let mut fmt: Option<Fmt> = None;
        let mut data_span: Option<(u64, u64)> = None;
        let mut offset = 12u64;

        while offset.saturating_add(8) <= file_len {
            reader.seek(SeekFrom::Start(offset))?;
            let mut ch = [0u8; 8];
            if !read_exact_or_eof(&mut *reader, &mut ch)? {
                break;
            }
            let id = &ch[0..4];
            let chunk_size = u64::from(u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
            let body_offset = offset.saturating_add(8);
            let avail = file_len.saturating_sub(body_offset);
            let bounded_size = chunk_size.min(avail);

            if id == b"fmt " {
                if bounded_size > MAX_FMT_SIZE {
                    return Err(err("fmt chunk too large"));
                }
                let mut buf = vec![0u8; bounded_size as usize];
                read_exact_or_eof(&mut *reader, &mut buf)?;
                fmt = Some(parse_fmt(&buf)?);
            } else if id == b"data" {
                // (Who writes to a pipe cannot know the size: 0, or all ones.)
                let told = !matches!(chunk_size, 0 | 0xFFFF_FFFF);
                data_span = Some((body_offset, if told { bounded_size } else { avail }));
                if fmt.is_some() {
                    break;
                }
            }

            let padded = chunk_size.saturating_add(chunk_size & 1);
            let next = body_offset.saturating_add(padded);
            if next <= offset {
                break;
            }
            offset = next;
        }

        let fmt = fmt.ok_or_else(|| err("missing fmt chunk"))?;
        let (data_offset, raw_len) = data_span.ok_or_else(|| err("missing data chunk"))?;
        let align = fmt.block_align as u64;
        let data_len = raw_len - (raw_len % align);
        let endless = file_len == ENDLESS && data_offset.saturating_add(raw_len) == file_len;
        let total_frames = if endless { 0 } else { data_len / align };
        let duration_secs = total_frames as f64 / f64::from(fmt.sample_rate);

        let audio = AudioTrackInfo {
            track_id: 1,
            codec: AudioCodec::Pcm,
            sample_rate: fmt.sample_rate,
            channels: fmt.channels,
            extra_data: Vec::new(),
            duration_secs,
            lang: String::new(),
            title: String::new(),
            default: true,
            forced: false,
            pcm_format: Some(fmt.pcm),
        };
        let info = MediaInfo {
            duration_secs,
            video: None,
            audio: Some(audio.clone()),
            audio_tracks: vec![audio],
            subtitle_tracks: Vec::new(),
            chapters: Vec::new(),
        };

        reader.seek(SeekFrom::Start(data_offset))?;
        Ok(Self {
            reader,
            info,
            data_offset,
            data_len,
            pos_bytes: 0,
            block_align: fmt.block_align,
            sample_rate: fmt.sample_rate,
        })
    }
}

impl Demuxer for WavDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let remaining = self.data_len.saturating_sub(self.pos_bytes);
        if remaining == 0 {
            return Ok(None);
        }
        let max_bytes = (PACKET_FRAMES as u64).saturating_mul(self.block_align as u64);
        let to_read = remaining.min(max_bytes) as usize;
        let mut data = vec![0u8; to_read];
        let mut read = 0;
        while read < to_read {
            let n = self.reader.read(&mut data[read..])?;
            if n == 0 {
                break;
            }
            read += n;
        }
        let align = self.block_align;
        let usable = read - (read % align);
        if usable == 0 {
            self.pos_bytes = self.data_len;
            return Ok(None);
        }
        data.truncate(usable);

        let frame_idx = self.pos_bytes / align as u64;
        let frames = usable / align;
        let pts_secs = frame_idx as f64 / f64::from(self.sample_rate);
        let duration_secs = frames as f64 / f64::from(self.sample_rate);
        self.pos_bytes = self.pos_bytes.saturating_add(usable as u64);

        Ok(Some(Packet {
            kind: TrackKind::Audio,
            track_id: 1,
            pts_secs,
            dts_secs: pts_secs,
            duration_secs,
            is_keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let clamped = if time_secs.is_finite() {
            let end = self.info.duration_secs;
            time_secs.clamp(0.0, if end > 0.0 { end } else { f64::MAX })
        } else {
            0.0
        };
        let target_frame = (clamped * f64::from(self.sample_rate)).floor() as u64;
        let byte_off = target_frame
            .saturating_mul(self.block_align as u64)
            .min(self.data_len);
        self.reader
            .seek(SeekFrom::Start(self.data_offset.saturating_add(byte_off)))?;
        self.pos_bytes = byte_off;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_wav(tag: u16, channels: u16, rate: u32, bits: u16, samples: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits / 8);
        let byte_rate = rate * u32::from(block_align);
        let mut fmt = Vec::with_capacity(16);
        fmt.extend_from_slice(&tag.to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&byte_rate.to_le_bytes());
        fmt.extend_from_slice(&block_align.to_le_bytes());
        fmt.extend_from_slice(&bits.to_le_bytes());

        let total = 4 + (8 + fmt.len()) + (8 + samples.len());
        let mut out = Vec::with_capacity(8 + total);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        out.extend_from_slice(&fmt);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        out.extend_from_slice(samples);
        out
    }

    #[test]
    fn pcm16_reads_packets_and_seeks() {
        let frames = 2048usize;
        let samples: Vec<u8> = (0..frames * 2)
            .flat_map(|i| ((i as i16).wrapping_mul(17)).to_le_bytes())
            .collect();
        let wav = make_wav(WAVE_FORMAT_PCM, 2, 48_000, 16, &samples);
        let mut d = WavDemuxer::open_reader(Box::new(Cursor::new(wav))).expect("open wav");
        let a = d.info().audio.as_ref().expect("audio track");
        assert_eq!(a.codec, AudioCodec::Pcm);
        assert_eq!(a.pcm_format, Some(PcmFormat::S16Le));
        assert_eq!(a.channels, 2);
        assert_eq!(a.sample_rate, 48_000);
        assert!((d.info().duration_secs - frames as f64 / 48_000.0).abs() < 1e-6);

        let p1 = d.next_packet().unwrap().unwrap();
        assert_eq!(p1.data.len(), 1024 * 4);
        assert_eq!(p1.pts_secs, 0.0);
        let p2 = d.next_packet().unwrap().unwrap();
        assert_eq!(p2.data.len(), 1024 * 4);
        assert!(d.next_packet().unwrap().is_none());

        d.seek(1024.0 / 48_000.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!((p.pts_secs - 1024.0 / 48_000.0).abs() < 1e-6);
        assert_eq!(p.data, p2.data);

        // NaN seek resets cleanly to start.
        d.seek(f64::NAN).unwrap();
        let p0 = d.next_packet().unwrap().unwrap();
        assert_eq!(p0.pts_secs, 0.0);
    }

    #[test]
    fn float32_and_malformed_inputs() {
        let wav = make_wav(WAVE_FORMAT_IEEE_FLOAT, 1, 44_100, 32, &[0u8; 40]);
        let d = WavDemuxer::open_reader(Box::new(Cursor::new(wav))).expect("open float wav");
        assert_eq!(
            d.info().audio.as_ref().unwrap().pcm_format,
            Some(PcmFormat::F32Le)
        );

        assert!(WavDemuxer::open_reader(Box::new(Cursor::new(b"".to_vec()))).is_err());
        assert!(WavDemuxer::open_reader(Box::new(Cursor::new(b"RIFF   WAVE".to_vec()))).is_err());
        let bad_fmt = make_wav(99, 2, 48_000, 16, &[0u8; 16]);
        assert!(WavDemuxer::open_reader(Box::new(Cursor::new(bad_fmt))).is_err());
    }

    #[test]
    fn damaged_files_do_not_panic_or_balloon() {
        let mut wav = make_wav(WAVE_FORMAT_PCM, 2, 48_000, 16, &[0x55u8; 6000]);
        // A metadata chunk before the data, as encoders write them.
        let list = [b"LIST".as_slice(), &5u32.to_le_bytes(), b"INFOx", &[0]].concat();
        wav.splice(36..36, list);
        crate::robust::hammer_demuxer("wav", &wav, |bytes| {
            Ok(Box::new(WavDemuxer::open_reader(Box::new(Cursor::new(
                bytes,
            )))?))
        });
    }
}
