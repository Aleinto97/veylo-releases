//! FLV (Flash Video) container demuxer (`.flv`).
//!
//! [`FlvDemuxer`] reads FLV v1 files from any [`ReadSeek`] source:
//!
//! - Header validation: checks `FLV\x01`, audio/video flags and `data_offset`.
//! - Video tags:
//!   - Legacy H.264/AVC (`codec_id == 7`): sequence header (`avcC`) stored in
//!     `VideoTrackInfo::extra_data` and length-prefixed NALU packets with signed
//!     24-bit composition time offset (CTS).
//!   - Enhanced FLV HEVC (extended header with `FourCC` `hvc1`):
//!     `SequenceStart` (`hvcC`), `CodedFrames` (with CTS) and `CodedFramesX`
//!     (zero CTS).
//! - Audio tags:
//!   - AAC (`sound_format == 10`): sequence header (`AudioSpecificConfig`)
//!     stored in `AudioTrackInfo::extra_data` and raw AAC frames.
//!   - MP3 (`sound_format == 2` or `14`): raw MPEG audio frames.
//! - Script data (`onMetaData`): bounded AMF0 reader extracting `duration`
//!   (plus optional `width`, `height`, `framerate` and `keyframes` table).
//! - Keyframe indexing and [`Demuxer::seek`]: indexes keyframes encountered
//!   during open and playback (and scans forward on demand when seeking past
//!   the indexed region).
//! - Strict bounds checks: capped tag sizes, bounded AMF0 recursion and item
//!   counts, and checked arithmetic throughout.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use super::{capped_len, Access};
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, HdrMetadata, MediaInfo, Packet, PlayerError, ReadSeek,
    Result, TrackKind, VideoCodec, VideoTrackInfo,
};

/// FLV file magic bytes.
pub const FLV_MAGIC: [u8; 3] = *b"FLV";
/// Supported FLV version.
pub const FLV_VERSION: u8 = 1;
/// Minimum FLV header size in bytes.
const FLV_HEADER_SIZE: usize = 9;
/// FLV tag header size in bytes.
const TAG_HEADER_SIZE: usize = 11;
/// Trailing PreviousTagSize field in bytes.
const PREV_TAG_SIZE: usize = 4;

const TAG_AUDIO: u8 = 8;
const TAG_VIDEO: u8 = 9;
const TAG_SCRIPT: u8 = 18;

const FLAG_AUDIO: u8 = 0x04;
const FLAG_VIDEO: u8 = 0x01;

const VIDEO_TRACK_ID: u32 = 1;
const AUDIO_TRACK_ID: u32 = 2;

const VIDEO_CODEC_AVC: u8 = 7;
const VIDEO_FRAME_KEYFRAME: u8 = 1;
const VIDEO_FRAME_INFO: u8 = 5;

const EX_PKT_SEQUENCE_START: u8 = 0;
const EX_PKT_CODED_FRAMES: u8 = 1;
const EX_PKT_SEQUENCE_END: u8 = 2;
const EX_PKT_CODED_FRAMES_X: u8 = 3;

const AUDIO_FORMAT_MP3: u8 = 2;
const AUDIO_FORMAT_AAC: u8 = 10;
const AUDIO_FORMAT_MP3_8K: u8 = 14;

/// Maximum accepted FLV tag payload (guards against corrupt sizes / OOM).
const MAX_TAG_SIZE: usize = 32 << 20;
/// Maximum accepted FLV header `data_offset`.
const MAX_DATA_OFFSET: u32 = 1 << 20;
/// Maximum bytes scanned during open to discover tracks and keyframes.
const PROBE_LIMIT: u64 = 4 << 20;
/// Furthest a resync looks for the next valid tag.
const RESYNC_LIMIT: u64 = 16 << 20;
/// Bytes of a video tag the keyframe scan needs (the longest header read by
/// [`parse_video_tag`] is the enhanced one with its composition time).
const SCAN_HEAD: usize = 8;
/// Buffered reader capacity.
const READ_BUFFER: usize = 64 * 1024;
/// Bounds for AMF0 script data parsing.
const MAX_AMF_DEPTH: usize = 16;
const MAX_AMF_ITEMS: usize = 4096;
const MAX_AMF_STR_LEN: usize = 64 * 1024;

/// Parsed FLV file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlvHeader {
    pub version: u8,
    pub has_audio: bool,
    pub has_video: bool,
    pub data_offset: u32,
}

/// Validates and parses the first 9 bytes of an FLV stream.
pub fn parse_header(buf: &[u8]) -> Result<FlvHeader> {
    if buf.len() < FLV_HEADER_SIZE {
        return Err(PlayerError::Demux("truncated FLV header".into()));
    }
    if buf[..3] != FLV_MAGIC {
        return Err(PlayerError::Demux("invalid FLV signature".into()));
    }
    let version = buf[3];
    if version != FLV_VERSION {
        return Err(PlayerError::Demux(format!(
            "unsupported FLV version: {version}"
        )));
    }
    let flags = buf[4];
    let data_offset = read_u32_be(&buf[5..9]);
    if data_offset < FLV_HEADER_SIZE as u32 || data_offset > MAX_DATA_OFFSET {
        return Err(PlayerError::Demux(format!(
            "invalid FLV data offset: {data_offset}"
        )));
    }
    Ok(FlvHeader {
        version,
        has_audio: (flags & FLAG_AUDIO) != 0,
        has_video: (flags & FLAG_VIDEO) != 0,
        data_offset,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TagHeader {
    tag_type: u8,
    data_size: usize,
    timestamp_ms: u32,
}

/// Parsed subset of `onMetaData`.
#[derive(Debug, Default, Clone)]
struct FlvMetadata {
    duration_secs: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    framerate: Option<f64>,
    keyframes: Vec<(f64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct KeyframeEntry {
    dts_secs: f64,
    pts_secs: f64,
    offset: u64,
}

enum VideoTag<'a> {
    SequenceHeader {
        codec: VideoCodec,
        extra_data: &'a [u8],
        nal_length_size: u8,
    },
    Packet {
        pts_ms: i64,
        dts_ms: u32,
        is_keyframe: bool,
        payload: &'a [u8],
    },
    Ignore,
}

enum AudioTag<'a> {
    AacSequenceHeader {
        asc: &'a [u8],
        sample_rate: u32,
        channels: u16,
    },
    Packet {
        codec: AudioCodec,
        sample_rate: u32,
        channels: u16,
        payload: &'a [u8],
    },
    Ignore,
}

/// Pure-Rust FLV container demuxer.
pub struct FlvDemuxer {
    reader: BufReader<Box<dyn ReadSeek>>,
    info: MediaInfo,
    data_start: u64,
    file_len: u64,
    cursor: u64,
    keyframes: Vec<KeyframeEntry>,
    indexed_up_to: u64,
    index_complete: bool,
    video_codec: Option<VideoCodec>,
    has_video: bool,
    has_audio: bool,
    last_dts_secs: f64,
    tag_buf: Vec<u8>,
    /// The last tag's `PreviousTagSize` did not match its size: the next
    /// header must prove itself (type, bounds, its own `PreviousTagSize`)
    /// before it is trusted.
    strict_next: bool,
    /// [`Self::strict_next`] for the keyframe scan, at `indexed_up_to`.
    scan_strict: bool,
    /// Audio tags about a second apart, `(time, offset)`, so seeking an
    /// audio-only stream does not rescan from the start.
    audio_index: Vec<(f64, u64)>,
}

impl FlvDemuxer {
    /// Opens a local FLV file.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        Self::open_reader(Box::new(file))
    }

    /// Opens an FLV stream from any seekable byte source.
    pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Self> {
        Self::open_with(reader, Access::Anywhere)
    }

    /// [`FlvDemuxer::open_reader`] of a source that may not be readable from
    /// everywhere.
    pub(crate) fn open_with(mut reader: Box<dyn ReadSeek>, access: Access) -> Result<Self> {
        let file_len = access.length(&mut *reader)?;

        let mut hdr_buf = [0u8; FLV_HEADER_SIZE];
        read_exact_or_err(&mut *reader, &mut hdr_buf, "truncated FLV header")?;
        let header = parse_header(&hdr_buf)?;

        let data_start = u64::from(header.data_offset)
            .checked_add(PREV_TAG_SIZE as u64)
            .ok_or_else(|| PlayerError::Demux("FLV data offset overflow".into()))?;
        if data_start > file_len {
            return Err(PlayerError::Demux("truncated FLV after header".into()));
        }

        let mut buf_reader = BufReader::with_capacity(READ_BUFFER, reader);
        buf_reader.seek(SeekFrom::Start(data_start))?;

        let mut demux = Self {
            reader: buf_reader,
            info: MediaInfo::default(),
            data_start,
            file_len,
            cursor: data_start,
            keyframes: Vec::new(),
            indexed_up_to: data_start,
            index_complete: false,
            video_codec: None,
            has_video: header.has_video,
            has_audio: header.has_audio,
            last_dts_secs: 0.0,
            tag_buf: Vec::new(),
            strict_next: false,
            scan_strict: false,
            audio_index: Vec::new(),
        };

        demux.probe()?;
        demux.reader.seek(SeekFrom::Start(data_start))?;
        demux.cursor = data_start;
        Ok(demux)
    }

    /// Scans the initial portion of the stream to populate `MediaInfo` and
    /// seed the keyframe index.
    fn probe(&mut self) -> Result<()> {
        let probe_end = self
            .data_start
            .saturating_add(PROBE_LIMIT)
            .min(self.file_len);
        let mut metadata = FlvMetadata::default();
        let mut video_track: Option<VideoTrackInfo> = None;
        let mut audio_track: Option<AudioTrackInfo> = None;
        let mut max_pts_secs: f64 = 0.0;
        let mut offset = self.data_start;

        loop {
            if offset >= self.file_len {
                self.index_complete = true;
                break;
            }
            let have_expected_video = !self.has_video || video_track.is_some();
            let have_expected_audio = !self.has_audio || audio_track.is_some();
            if offset >= probe_end && have_expected_video && have_expected_audio {
                break;
            }
            if offset >= probe_end && offset >= self.data_start.saturating_add(PROBE_LIMIT) {
                break;
            }

            let Some(tag) = read_tag_header(&mut self.reader)? else {
                self.index_complete = true;
                break;
            };
            let next_offset = match offset
                .checked_add(TAG_HEADER_SIZE as u64)
                .and_then(|v| v.checked_add(tag.data_size as u64))
                .and_then(|v| v.checked_add(PREV_TAG_SIZE as u64))
            {
                Some(v) => v,
                None => return Err(PlayerError::Demux("FLV tag offset overflow".into())),
            };

            if offset
                .saturating_add(TAG_HEADER_SIZE as u64)
                .saturating_add(tag.data_size as u64)
                > self.file_len
            {
                // Truncated trailing tag: stop probing cleanly.
                self.index_complete = true;
                break;
            }

            self.read_tag_payload(tag.data_size)?;
            let dts_secs = f64::from(tag.timestamp_ms) / 1000.0;
            if dts_secs > max_pts_secs {
                max_pts_secs = dts_secs;
            }

            match tag.tag_type {
                TAG_SCRIPT => {
                    if let Some(meta) = parse_on_metadata(&self.tag_buf) {
                        if metadata.duration_secs.is_none() {
                            metadata.duration_secs = meta.duration_secs;
                        }
                        if metadata.width.is_none() {
                            metadata.width = meta.width;
                        }
                        if metadata.height.is_none() {
                            metadata.height = meta.height;
                        }
                        if metadata.framerate.is_none() {
                            metadata.framerate = meta.framerate;
                        }
                        if metadata.keyframes.is_empty() && !meta.keyframes.is_empty() {
                            metadata.keyframes = meta.keyframes;
                        }
                    }
                }
                TAG_VIDEO => {
                    match parse_video_tag(
                        &self.tag_buf,
                        tag.timestamp_ms,
                        self.video_codec.as_ref(),
                    ) {
                        Ok(VideoTag::SequenceHeader {
                            codec,
                            extra_data,
                            nal_length_size,
                        }) => {
                            self.video_codec = Some(codec.clone());
                            video_track = Some(VideoTrackInfo {
                                track_id: VIDEO_TRACK_ID,
                                codec,
                                width: metadata.width.unwrap_or(0),
                                height: metadata.height.unwrap_or(0),
                                fps: metadata.framerate.unwrap_or(0.0),
                                timescale: 1000,
                                duration_secs: metadata.duration_secs.unwrap_or(0.0),
                                extra_data: extra_data.to_vec(),
                                nal_length_size,
                                color_space: None,
                                color_range: None,
                                transfer: None,
                                hdr_metadata: HdrMetadata::default(),
                                sar: (1, 1),
                                rotation_deg: 0,
                                dolby_vision_profile: None,
                                dolby_vision_base: None,
                            });
                        }
                        Ok(VideoTag::Packet {
                            pts_ms,
                            dts_ms,
                            is_keyframe,
                            ..
                        }) => {
                            let pts_secs = (pts_ms as f64) / 1000.0;
                            let dts_secs = f64::from(dts_ms) / 1000.0;
                            if pts_secs > max_pts_secs {
                                max_pts_secs = pts_secs;
                            }
                            if is_keyframe {
                                self.record_keyframe(KeyframeEntry {
                                    dts_secs,
                                    pts_secs,
                                    offset,
                                });
                            }
                        }
                        Ok(VideoTag::Ignore) | Err(_) => {}
                    }
                }
                TAG_AUDIO => match parse_audio_tag(&self.tag_buf) {
                    Ok(AudioTag::AacSequenceHeader {
                        asc,
                        sample_rate,
                        channels,
                    }) => {
                        audio_track = Some(AudioTrackInfo {
                            track_id: AUDIO_TRACK_ID,
                            codec: AudioCodec::Aac,
                            sample_rate,
                            channels,
                            extra_data: asc.to_vec(),
                            duration_secs: metadata.duration_secs.unwrap_or(0.0),
                            lang: String::new(),
                            title: String::new(),
                            default: true,
                            forced: false,
                            pcm_format: None,
                        });
                    }
                    Ok(AudioTag::Packet {
                        codec,
                        sample_rate,
                        channels,
                        ..
                    }) => {
                        if audio_track.is_none() {
                            audio_track = Some(AudioTrackInfo {
                                track_id: AUDIO_TRACK_ID,
                                codec,
                                sample_rate,
                                channels,
                                extra_data: Vec::new(),
                                duration_secs: metadata.duration_secs.unwrap_or(0.0),
                                lang: String::new(),
                                title: String::new(),
                                default: true,
                                forced: false,
                                pcm_format: None,
                            });
                        }
                    }
                    Ok(AudioTag::Ignore) | Err(_) => {}
                },
                _ => {}
            }

            if next_offset <= self.file_len {
                let mut prev = [0u8; PREV_TAG_SIZE];
                let _ = self.reader.read_exact(&mut prev);
                offset = next_offset;
            } else {
                self.index_complete = true;
                offset = self.file_len;
                break;
            }
        }

        self.indexed_up_to = offset;

        // If onMetaData provided a keyframe table and we didn't finish indexing,
        // fold in validated entries beyond what we scanned.
        if !self.index_complete && !metadata.keyframes.is_empty() {
            for (time_secs, pos) in metadata.keyframes {
                if pos >= self.data_start && pos < self.file_len && time_secs.is_finite() {
                    self.record_keyframe(KeyframeEntry {
                        dts_secs: time_secs.max(0.0),
                        pts_secs: time_secs.max(0.0),
                        offset: pos,
                    });
                }
            }
        }

        let duration_secs = metadata
            .duration_secs
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(max_pts_secs);

        if let Some(vt) = video_track.as_mut() {
            if vt.width == 0 {
                vt.width = metadata.width.unwrap_or(0);
            }
            if vt.height == 0 {
                vt.height = metadata.height.unwrap_or(0);
            }
            if vt.fps == 0.0 {
                vt.fps = metadata.framerate.unwrap_or(0.0);
            }
            vt.duration_secs = duration_secs;
        }
        if let Some(at) = audio_track.as_mut() {
            at.duration_secs = duration_secs;
        }

        self.info.duration_secs = duration_secs;
        self.info.video = video_track;
        if let Some(at) = audio_track {
            self.info.audio = Some(at.clone());
            self.info.audio_tracks = vec![at];
        }
        Ok(())
    }

    fn read_tag_payload(&mut self, size: usize) -> Result<()> {
        if size > MAX_TAG_SIZE {
            return Err(PlayerError::Demux(format!(
                "FLV tag size {size} exceeds limit {MAX_TAG_SIZE}"
            )));
        }
        self.tag_buf.resize(size, 0);
        read_exact_or_err(
            &mut self.reader,
            &mut self.tag_buf,
            "truncated FLV tag payload",
        )
    }

    fn record_keyframe(&mut self, entry: KeyframeEntry) {
        if let Some(last) = self.keyframes.last() {
            if last.offset == entry.offset {
                return;
            }
            if entry.offset > last.offset {
                self.keyframes.push(entry);
                return;
            }
        }
        if let Err(idx) = self
            .keyframes
            .binary_search_by(|k| k.offset.cmp(&entry.offset))
        {
            self.keyframes.insert(idx, entry);
        }
    }

    /// Whether a plausible tag starts at `offset`: a known type, a size that
    /// fits the file, zero StreamID and, where one follows, a
    /// `PreviousTagSize` that matches. Moves the reader.
    fn valid_tag_at(&mut self, offset: u64) -> Result<Option<TagHeader>> {
        let Some(head_end) = offset.checked_add(TAG_HEADER_SIZE as u64) else {
            return Ok(None);
        };
        if head_end > self.file_len {
            return Ok(None);
        }
        self.reader.seek(SeekFrom::Start(offset))?;
        let mut hdr = [0u8; TAG_HEADER_SIZE];
        if read_full(&mut self.reader, &mut hdr)? < TAG_HEADER_SIZE {
            return Ok(None);
        }
        if !is_tag_type(hdr[0] & 0x1F) || hdr[8..11] != [0, 0, 0] {
            return Ok(None);
        }
        let Ok(tag) = parse_tag_header(&hdr) else {
            return Ok(None);
        };
        let end = head_end + tag.data_size as u64;
        if end > self.file_len {
            return Ok(None);
        }
        if end + PREV_TAG_SIZE as u64 <= self.file_len {
            self.reader.seek(SeekFrom::Start(end))?;
            let mut prev = [0u8; PREV_TAG_SIZE];
            if read_full(&mut self.reader, &mut prev)? < PREV_TAG_SIZE
                || read_u32_be(&prev) as u64 != TAG_HEADER_SIZE as u64 + tag.data_size as u64
            {
                return Ok(None);
            }
        }
        Ok(Some(tag))
    }

    /// Looks for the next valid tag at or after `from` (damaged data between
    /// two tags), within [`RESYNC_LIMIT`]. Moves the reader.
    fn resync(&mut self, from: u64) -> Result<Option<u64>> {
        let limit = from.saturating_add(RESYNC_LIMIT).min(self.file_len);
        let mut chunk = vec![0u8; 64 * 1024];
        let mut at = from.max(self.data_start);
        while at.saturating_add(TAG_HEADER_SIZE as u64) <= limit {
            self.reader.seek(SeekFrom::Start(at))?;
            let want = capped_len(limit - at, chunk.len());
            let got = read_full(&mut self.reader, &mut chunk[..want])?;
            if got < TAG_HEADER_SIZE {
                break;
            }
            for i in 0..=got - TAG_HEADER_SIZE {
                let h = &chunk[i..i + TAG_HEADER_SIZE];
                if is_tag_type(h[0] & 0x1F) && h[8..11] == [0, 0, 0] {
                    let candidate = at + i as u64;
                    if self.valid_tag_at(candidate)?.is_some() {
                        return Ok(Some(candidate));
                    }
                    // `valid_tag_at` moved the reader: refill from here.
                    self.reader.seek(SeekFrom::Start(at))?;
                    let _ = read_full(&mut self.reader, &mut chunk[..want])?;
                }
            }
            at += (got - (TAG_HEADER_SIZE - 1)) as u64;
        }
        Ok(None)
    }

    /// Extends the keyframe index from `self.indexed_up_to` until a keyframe
    /// with `dts_secs >= target_secs` is seen or EOF is reached. Only the
    /// head of each video tag is read; the rest is skipped in the buffer.
    fn scan_keyframes_until(&mut self, target_secs: f64) -> Result<()> {
        if self.index_complete {
            return Ok(());
        }
        let mut offset = self.indexed_up_to;
        let mut strict = self.scan_strict;
        self.reader.seek(SeekFrom::Start(offset))?;
        let mut hdr = [0u8; TAG_HEADER_SIZE];
        while offset.saturating_add(TAG_HEADER_SIZE as u64) <= self.file_len {
            if strict {
                let ok = self.valid_tag_at(offset)?.is_some();
                if !ok {
                    match self.resync(offset + 1)? {
                        Some(o) => offset = o,
                        None => break,
                    }
                }
                strict = false;
                self.reader.seek(SeekFrom::Start(offset))?;
            }
            if read_full(&mut self.reader, &mut hdr)? < TAG_HEADER_SIZE {
                break;
            }
            let tag = match parse_tag_header(&hdr) {
                Ok(t) if is_tag_type(t.tag_type) => t,
                _ => match self.resync(offset + 1)? {
                    Some(o) => {
                        offset = o;
                        self.reader.seek(SeekFrom::Start(offset))?;
                        continue;
                    }
                    None => break,
                },
            };
            let payload_end = offset
                .checked_add(TAG_HEADER_SIZE as u64)
                .and_then(|v| v.checked_add(tag.data_size as u64))
                .ok_or_else(|| PlayerError::Demux("FLV tag offset overflow".into()))?;
            if payload_end > self.file_len {
                // Not a tag after all, or the truncated tail.
                match self.resync(offset + 1)? {
                    Some(o) => {
                        offset = o;
                        self.reader.seek(SeekFrom::Start(offset))?;
                        continue;
                    }
                    None => break,
                }
            }
            let next_offset = payload_end
                .saturating_add(PREV_TAG_SIZE as u64)
                .min(self.file_len);

            // Read the head of a video tag (all the keyframe flag needs),
            // then skip the rest of the payload and the PreviousTagSize.
            let mut head_len = 0usize;
            let mut keyframe = None;
            if tag.tag_type == TAG_VIDEO && tag.data_size > 0 {
                head_len = tag.data_size.min(SCAN_HEAD);
                self.tag_buf.resize(head_len, 0);
                if read_full(&mut self.reader, &mut self.tag_buf)? < head_len {
                    break;
                }
                if let Ok(VideoTag::Packet {
                    pts_ms,
                    dts_ms,
                    is_keyframe: true,
                    ..
                }) = parse_video_tag(&self.tag_buf, tag.timestamp_ms, self.video_codec.as_ref())
                {
                    keyframe = Some((f64::from(dts_ms) / 1000.0, pts_ms as f64 / 1000.0));
                }
            }
            let rest = (tag.data_size - head_len) as i64;
            if payload_end + PREV_TAG_SIZE as u64 <= self.file_len {
                self.reader.seek_relative(rest)?;
                let mut prev = [0u8; PREV_TAG_SIZE];
                let got = read_full(&mut self.reader, &mut prev)?;
                strict = got < PREV_TAG_SIZE
                    || read_u32_be(&prev) as u64 != TAG_HEADER_SIZE as u64 + tag.data_size as u64;
            } else {
                self.reader.seek_relative(rest)?;
            }

            if let Some((dts_secs, pts_secs)) = keyframe {
                self.record_keyframe(KeyframeEntry {
                    dts_secs,
                    pts_secs,
                    offset,
                });
                offset = next_offset;
                self.indexed_up_to = offset;
                self.scan_strict = strict;
                if dts_secs > target_secs {
                    return Ok(());
                }
                continue;
            }
            offset = next_offset;
            self.indexed_up_to = offset;
            self.scan_strict = strict;
        }
        self.index_complete = true;
        Ok(())
    }

    /// Reads the next raw tag at `self.cursor`, returning `None` at EOF.
    /// Damaged data between tags (an unknown tag type, a size past the end
    /// of the file, a `PreviousTagSize` that does not add up) is skipped by
    /// looking for the next valid tag.
    fn read_next_tag(&mut self) -> Result<Option<(u64, TagHeader)>> {
        loop {
            if self.cursor >= self.file_len {
                return Ok(None);
            }
            let tag_offset = self.cursor;
            // `Some(truncated)` marks a header that is bad.
            let mut bad: Option<bool> = None;
            let mut found = None;
            match read_tag_header(&mut self.reader) {
                Ok(Some(tag)) if is_tag_type(tag.tag_type) => {
                    let end = (tag_offset + TAG_HEADER_SIZE as u64)
                        .checked_add(tag.data_size as u64)
                        .ok_or_else(|| PlayerError::Demux("FLV tag offset overflow".into()))?;
                    if end > self.file_len {
                        bad = Some(true);
                    } else if self.strict_next && self.valid_tag_at(tag_offset)?.is_none() {
                        bad = Some(false);
                    } else {
                        found = Some((tag, end));
                    }
                }
                Ok(None) => return Ok(None),
                Ok(Some(_)) | Err(PlayerError::Demux(_)) => bad = Some(false),
                Err(e) => return Err(e),
            }
            let Some((tag, payload_end)) = found else {
                match self.resync(tag_offset + 1)? {
                    Some(o) => {
                        self.cursor = o;
                        self.strict_next = false;
                        self.reader.seek(SeekFrom::Start(o))?;
                        continue;
                    }
                    None if bad == Some(true) => {
                        self.cursor = self.file_len;
                        return Err(PlayerError::Demux("truncated FLV tag payload".into()));
                    }
                    None => {
                        self.cursor = self.file_len;
                        return Ok(None);
                    }
                }
            };
            if self.strict_next {
                // `valid_tag_at` moved the reader past the header.
                self.reader
                    .seek(SeekFrom::Start(tag_offset + TAG_HEADER_SIZE as u64))?;
                self.strict_next = false;
            }
            self.read_tag_payload(tag.data_size)?;
            let next_offset = payload_end.saturating_add(PREV_TAG_SIZE as u64);
            if next_offset <= self.file_len {
                let mut prev = [0u8; PREV_TAG_SIZE];
                let got = read_full(&mut self.reader, &mut prev)?;
                self.strict_next = got < PREV_TAG_SIZE
                    || read_u32_be(&prev) as u64 != TAG_HEADER_SIZE as u64 + tag.data_size as u64;
                self.cursor = next_offset;
            } else {
                self.cursor = self.file_len;
            }
            return Ok(Some((tag_offset, tag)));
        }
    }
}

impl Demuxer for FlvDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        while let Some((tag_offset, tag)) = self.read_next_tag()? {
            match tag.tag_type {
                TAG_VIDEO => {
                    match parse_video_tag(
                        &self.tag_buf,
                        tag.timestamp_ms,
                        self.video_codec.as_ref(),
                    ) {
                        Ok(VideoTag::SequenceHeader {
                            codec,
                            extra_data,
                            nal_length_size,
                        }) => {
                            self.video_codec = Some(codec.clone());
                            if let Some(vt) = self.info.video.as_mut() {
                                if vt.extra_data.is_empty() {
                                    vt.extra_data = extra_data.to_vec();
                                    vt.nal_length_size = nal_length_size;
                                }
                            } else {
                                self.info.video = Some(VideoTrackInfo {
                                    track_id: VIDEO_TRACK_ID,
                                    codec,
                                    width: 0,
                                    height: 0,
                                    fps: 0.0,
                                    timescale: 1000,
                                    duration_secs: self.info.duration_secs,
                                    extra_data: extra_data.to_vec(),
                                    nal_length_size,
                                    color_space: None,
                                    color_range: None,
                                    transfer: None,
                                    hdr_metadata: HdrMetadata::default(),
                                    sar: (1, 1),
                                    rotation_deg: 0,
                                    dolby_vision_profile: None,
                                    dolby_vision_base: None,
                                });
                            }
                        }
                        Ok(VideoTag::Packet {
                            pts_ms,
                            dts_ms,
                            is_keyframe,
                            payload,
                        }) => {
                            if payload.is_empty() {
                                continue;
                            }
                            let data = payload.to_vec();
                            let dts_secs = f64::from(dts_ms) / 1000.0;
                            let pts_secs = (pts_ms as f64) / 1000.0;
                            if is_keyframe {
                                self.record_keyframe(KeyframeEntry {
                                    dts_secs,
                                    pts_secs,
                                    offset: tag_offset,
                                });
                            }
                            if self.cursor > self.indexed_up_to {
                                self.indexed_up_to = self.cursor;
                                self.scan_strict = self.strict_next;
                            }
                            self.last_dts_secs = dts_secs;
                            return Ok(Some(Packet {
                                track_id: VIDEO_TRACK_ID,
                                kind: TrackKind::Video,
                                pts_secs,
                                dts_secs,
                                duration_secs: 0.0,
                                is_keyframe,
                                data,
                            }));
                        }
                        Ok(VideoTag::Ignore) => {}
                        Err(_) => continue,
                    }
                }
                TAG_AUDIO => match parse_audio_tag(&self.tag_buf) {
                    Ok(AudioTag::AacSequenceHeader {
                        asc,
                        sample_rate,
                        channels,
                    }) => {
                        if let Some(at) = self.info.audio.as_mut() {
                            if at.extra_data.is_empty() {
                                at.extra_data = asc.to_vec();
                                at.sample_rate = sample_rate;
                                at.channels = channels;
                            }
                        } else {
                            let at = AudioTrackInfo {
                                track_id: AUDIO_TRACK_ID,
                                codec: AudioCodec::Aac,
                                sample_rate,
                                channels,
                                extra_data: asc.to_vec(),
                                duration_secs: self.info.duration_secs,
                                lang: String::new(),
                                title: String::new(),
                                default: true,
                                forced: false,
                                pcm_format: None,
                            };
                            self.info.audio = Some(at.clone());
                            self.info.audio_tracks = vec![at];
                        }
                    }
                    Ok(AudioTag::Packet { payload, .. }) => {
                        if payload.is_empty() {
                            continue;
                        }
                        let dts_secs = f64::from(tag.timestamp_ms) / 1000.0;
                        self.last_dts_secs = dts_secs;
                        note_audio(&mut self.audio_index, tag_offset, dts_secs);
                        if self.cursor > self.indexed_up_to {
                            self.indexed_up_to = self.cursor;
                            self.scan_strict = self.strict_next;
                        }
                        return Ok(Some(Packet {
                            track_id: AUDIO_TRACK_ID,
                            kind: TrackKind::Audio,
                            pts_secs: dts_secs,
                            dts_secs,
                            duration_secs: 0.0,
                            is_keyframe: true,
                            data: payload.to_vec(),
                        }));
                    }
                    Ok(AudioTag::Ignore) => {}
                    Err(_) => continue,
                },
                _ => {}
            }
        }
        Ok(None)
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let target = if time_secs.is_finite() && time_secs > 0.0 {
            time_secs
        } else {
            0.0
        };

        if target == 0.0 {
            self.reader.seek(SeekFrom::Start(self.data_start))?;
            self.cursor = self.data_start;
            self.last_dts_secs = 0.0;
            return Ok(());
        }

        if self.info.video.is_some() {
            let need_scan = !self.index_complete
                && self
                    .keyframes
                    .last()
                    .is_none_or(|last| last.dts_secs < target);
            if need_scan {
                self.scan_keyframes_until(target)?;
            }

            // The keyframe offsets of `onMetaData` are not trusted: a tag
            // that is not a video tag there is dropped from the index.
            let target_offset = loop {
                let Some(i) = self
                    .keyframes
                    .iter()
                    .rposition(|k| k.dts_secs <= target + 1e-6)
                else {
                    break self.data_start;
                };
                let offset = self.keyframes[i].offset;
                if matches!(self.valid_tag_at(offset)?, Some(t) if t.tag_type == TAG_VIDEO) {
                    break offset;
                }
                self.keyframes.remove(i);
            };

            self.reader.seek(SeekFrom::Start(target_offset))?;
            self.cursor = target_offset;
            self.strict_next = false;
            return Ok(());
        }

        // Audio-only stream: scan forward to the first tag >= target,
        // starting from the nearest audio tag already seen before it.
        let start = match self.audio_index.partition_point(|&(t, _)| t <= target) {
            0 => (self.data_start, false),
            i => (self.audio_index[i - 1].1, true),
        };
        self.cursor = start.0;
        self.strict_next = false;
        self.reader.seek(SeekFrom::Start(self.cursor))?;
        let mut checked = !start.1;
        while self.cursor < self.file_len {
            let saved = self.cursor;
            if !checked {
                checked = true;
                if self.valid_tag_at(saved)?.is_none() {
                    // A stale index entry: scan from the start instead.
                    self.audio_index.clear();
                    self.cursor = self.data_start;
                    self.reader.seek(SeekFrom::Start(self.cursor))?;
                    continue;
                }
                self.reader.seek(SeekFrom::Start(saved))?;
            }
            let tag = match read_tag_header(&mut self.reader) {
                Ok(Some(t)) if is_tag_type(t.tag_type) => t,
                Ok(None) => break,
                Ok(Some(_)) | Err(PlayerError::Demux(_)) => match self.resync(saved + 1)? {
                    Some(o) => {
                        self.cursor = o;
                        self.reader.seek(SeekFrom::Start(o))?;
                        continue;
                    }
                    None => {
                        self.cursor = self.file_len;
                        break;
                    }
                },
                Err(e) => return Err(e),
            };
            let ts_secs = f64::from(tag.timestamp_ms) / 1000.0;
            if tag.tag_type == TAG_AUDIO {
                note_audio(&mut self.audio_index, saved, ts_secs);
                if ts_secs >= target {
                    self.reader.seek(SeekFrom::Start(saved))?;
                    self.cursor = saved;
                    return Ok(());
                }
            }
            let next = saved
                .checked_add(TAG_HEADER_SIZE as u64)
                .and_then(|v| v.checked_add(tag.data_size as u64))
                .and_then(|v| v.checked_add(PREV_TAG_SIZE as u64))
                .ok_or_else(|| PlayerError::Demux("FLV tag offset overflow".into()))?;
            if next > self.file_len {
                self.cursor = self.file_len;
                break;
            }
            self.reader
                .seek_relative(tag.data_size as i64 + PREV_TAG_SIZE as i64)?;
            self.cursor = next;
        }
        Ok(())
    }
}

/// Remembers an audio tag about a second after the last one noted.
fn note_audio(index: &mut Vec<(f64, u64)>, offset: u64, secs: f64) {
    let due = index
        .last()
        .is_none_or(|&(t, o)| secs >= t + 1.0 && offset > o);
    if due && index.len() < 1 << 20 {
        index.push((secs, offset));
    }
}

fn is_tag_type(t: u8) -> bool {
    matches!(t, TAG_AUDIO | TAG_VIDEO | TAG_SCRIPT)
}

/// Fills `buf` unless the source ends first; returns the bytes read. A
/// short `read` (a network source hands over what it has) is not the end.
fn read_full<R: Read + ?Sized>(r: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(filled)
}

fn read_exact_or_err<R: Read + ?Sized>(r: &mut R, buf: &mut [u8], msg: &str) -> Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..])? {
            0 => return Err(PlayerError::Demux(msg.into())),
            n => filled += n,
        }
    }
    Ok(())
}

fn read_tag_header<R: Read>(r: &mut R) -> Result<Option<TagHeader>> {
    let mut buf = [0u8; TAG_HEADER_SIZE];
    let mut filled = 0;
    while filled < TAG_HEADER_SIZE {
        match r.read(&mut buf[filled..])? {
            0 if filled == 0 => return Ok(None),
            0 => return Err(PlayerError::Demux("truncated FLV tag header".into())),
            n => filled += n,
        }
    }
    Ok(Some(parse_tag_header(&buf)?))
}

fn parse_tag_header(buf: &[u8; TAG_HEADER_SIZE]) -> Result<TagHeader> {
    let tag_type = buf[0] & 0x1F;
    let data_size = read_u24_be(&buf[1..4]) as usize;
    if data_size > MAX_TAG_SIZE {
        return Err(PlayerError::Demux(format!(
            "FLV tag size {data_size} exceeds limit {MAX_TAG_SIZE}"
        )));
    }
    let ts_low = read_u24_be(&buf[4..7]);
    let ts_ext = u32::from(buf[7]);
    let timestamp_ms = (ts_ext << 24) | ts_low;
    Ok(TagHeader {
        tag_type,
        data_size,
        timestamp_ms,
    })
}

fn parse_video_tag<'a>(
    data: &'a [u8],
    dts_ms: u32,
    known_codec: Option<&VideoCodec>,
) -> Result<VideoTag<'a>> {
    let Some(&first) = data.first() else {
        return Ok(VideoTag::Ignore);
    };

    // Enhanced FLV (high bit set).
    if (first & 0x80) != 0 {
        let frame_type = (first >> 4) & 0x07;
        let packet_type = first & 0x0F;
        if frame_type == VIDEO_FRAME_INFO {
            return Ok(VideoTag::Ignore);
        }
        if data.len() < 5 {
            return Err(PlayerError::Demux(
                "truncated enhanced FLV video tag".into(),
            ));
        }
        let fourcc = &data[1..5];
        if fourcc != b"hvc1" {
            return Ok(VideoTag::Ignore);
        }
        let is_keyframe = frame_type == VIDEO_FRAME_KEYFRAME;
        return match packet_type {
            EX_PKT_SEQUENCE_START => {
                let hvcc = &data[5..];
                Ok(VideoTag::SequenceHeader {
                    codec: VideoCodec::Hevc,
                    extra_data: hvcc,
                    nal_length_size: super::hvcc_nal_length_size(hvcc),
                })
            }
            EX_PKT_CODED_FRAMES => {
                if data.len() < 8 {
                    return Err(PlayerError::Demux(
                        "truncated enhanced FLV HEVC coded frame".into(),
                    ));
                }
                let cts_ms = read_i24_be(&data[5..8]);
                let pts_ms = i64::from(dts_ms) + i64::from(cts_ms);
                Ok(VideoTag::Packet {
                    pts_ms,
                    dts_ms,
                    is_keyframe,
                    payload: &data[8..],
                })
            }
            EX_PKT_CODED_FRAMES_X => Ok(VideoTag::Packet {
                pts_ms: i64::from(dts_ms),
                dts_ms,
                is_keyframe,
                payload: &data[5..],
            }),
            EX_PKT_SEQUENCE_END => Ok(VideoTag::Ignore),
            _ => Ok(VideoTag::Ignore),
        };
    }

    // Legacy FLV video tag.
    let frame_type = (first >> 4) & 0x0F;
    let codec_id = first & 0x0F;
    if frame_type == VIDEO_FRAME_INFO || codec_id != VIDEO_CODEC_AVC {
        return Ok(VideoTag::Ignore);
    }
    if data.len() < 5 {
        return Err(PlayerError::Demux("truncated FLV AVC video tag".into()));
    }
    let _ = known_codec;
    let avc_packet_type = data[1];
    let cts_ms = read_i24_be(&data[2..5]);
    let is_keyframe = frame_type == VIDEO_FRAME_KEYFRAME;
    match avc_packet_type {
        0 => {
            let avcc = &data[5..];
            Ok(VideoTag::SequenceHeader {
                codec: VideoCodec::H264,
                extra_data: avcc,
                nal_length_size: super::avcc_nal_length_size(avcc),
            })
        }
        1 => {
            let pts_ms = i64::from(dts_ms) + i64::from(cts_ms);
            Ok(VideoTag::Packet {
                pts_ms,
                dts_ms,
                is_keyframe,
                payload: &data[5..],
            })
        }
        2 => Ok(VideoTag::Ignore),
        _ => Ok(VideoTag::Ignore),
    }
}

fn parse_audio_tag(data: &[u8]) -> Result<AudioTag<'_>> {
    let Some(&first) = data.first() else {
        return Ok(AudioTag::Ignore);
    };
    let sound_format = (first >> 4) & 0x0F;
    let sound_rate = match (first >> 2) & 0x03 {
        0 => 5512,
        1 => 11025,
        2 => 22050,
        _ => 44100,
    };
    let channels: u16 = if (first & 0x01) != 0 { 2 } else { 1 };

    match sound_format {
        AUDIO_FORMAT_AAC => {
            if data.len() < 2 {
                return Err(PlayerError::Demux("truncated FLV AAC audio tag".into()));
            }
            match data[1] {
                0 => {
                    let asc = &data[2..];
                    let (rate, ch) =
                        super::aac_config_rate_channels(asc).unwrap_or((sound_rate, channels));
                    Ok(AudioTag::AacSequenceHeader {
                        asc,
                        sample_rate: rate,
                        channels: ch,
                    })
                }
                1 => Ok(AudioTag::Packet {
                    codec: AudioCodec::Aac,
                    sample_rate: sound_rate,
                    channels,
                    payload: &data[2..],
                }),
                _ => Ok(AudioTag::Ignore),
            }
        }
        AUDIO_FORMAT_MP3 | AUDIO_FORMAT_MP3_8K => {
            let payload = &data[1..];
            let default_rate = if sound_format == AUDIO_FORMAT_MP3_8K {
                8000
            } else {
                sound_rate
            };
            let (rate, ch) = parse_mp3_header(payload).unwrap_or((default_rate, channels));
            Ok(AudioTag::Packet {
                codec: AudioCodec::Mp3,
                sample_rate: rate,
                channels: ch,
                payload,
            })
        }
        _ => Ok(AudioTag::Ignore),
    }
}

/// Extracts `(sample_rate, channels)` from the first MPEG audio frame header.
fn parse_mp3_header(data: &[u8]) -> Option<(u32, u16)> {
    if data.len() < 4 || data[0] != 0xFF || (data[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = (data[1] >> 3) & 0x03;
    let sr_idx = ((data[2] >> 2) & 0x03) as usize;
    let rate = match version {
        0b11 => [44100u32, 48000, 32000][..].get(sr_idx).copied()?, // MPEG1
        0b10 => [22050u32, 24000, 16000][..].get(sr_idx).copied()?, // MPEG2
        0b00 => [11025u32, 12000, 8000][..].get(sr_idx).copied()?,  // MPEG2.5
        _ => return None,
    };
    let channel_mode = (data[3] >> 6) & 0x03;
    let channels = if channel_mode == 0b11 { 1 } else { 2 };
    Some((rate, channels))
}

#[inline]
fn read_u16_be(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

#[inline]
fn read_u24_be(b: &[u8]) -> u32 {
    (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])
}

#[inline]
fn read_i24_be(b: &[u8]) -> i32 {
    let u = read_u24_be(b);
    if (u & 0x0080_0000) != 0 {
        (u | 0xFF00_0000) as i32
    } else {
        u as i32
    }
}

#[inline]
fn read_u32_be(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
fn read_f64_be(b: &[u8]) -> f64 {
    f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

struct AmfReader<'a> {
    buf: &'a [u8],
    pos: usize,
    items_seen: usize,
}

impl<'a> AmfReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            items_seen: 0,
        }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Option<u16> {
        Some(read_u16_be(self.take(2)?))
    }

    fn read_u32(&mut self) -> Option<u32> {
        Some(read_u32_be(self.take(4)?))
    }

    fn read_f64(&mut self) -> Option<f64> {
        Some(read_f64_be(self.take(8)?))
    }

    fn read_string(&mut self) -> Option<&'a str> {
        let len = usize::from(self.read_u16()?);
        if len > MAX_AMF_STR_LEN {
            return None;
        }
        std::str::from_utf8(self.take(len)?).ok()
    }

    fn read_long_string(&mut self) -> Option<()> {
        let len = self.read_u32()? as usize;
        if len > MAX_AMF_STR_LEN {
            return None;
        }
        let _ = self.take(len)?;
        Some(())
    }

    fn bump_items(&mut self) -> Option<()> {
        self.items_seen = self.items_seen.checked_add(1)?;
        if self.items_seen > MAX_AMF_ITEMS {
            return None;
        }
        Some(())
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_AMF_DEPTH {
            return None;
        }
        self.bump_items()?;
        match self.read_u8()? {
            0x00 => {
                let _ = self.read_f64()?;
            }
            0x01 => {
                let _ = self.read_u8()?;
            }
            0x02 => {
                let _ = self.read_string()?;
            }
            0x03 => {
                self.skip_properties(depth + 1)?;
            }
            0x05 | 0x06 => {}
            0x07 => {
                let _ = self.read_u16()?;
            }
            0x08 => {
                let _ = self.read_u32()?; // approximate element count
                self.skip_properties(depth + 1)?;
            }
            0x0A => {
                let count = self.read_u32()? as usize;
                if count > MAX_AMF_ITEMS {
                    return None;
                }
                for _ in 0..count {
                    self.skip_value(depth + 1)?;
                }
            }
            0x0B => {
                let _ = self.take(10)?;
            }
            0x0C => {
                self.read_long_string()?;
            }
            _ => return None,
        }
        Some(())
    }

    fn skip_properties(&mut self, depth: usize) -> Option<()> {
        loop {
            let key = self.read_string()?;
            let marker = self.buf.get(self.pos).copied()?;
            if key.is_empty() && marker == 0x09 {
                self.pos += 1;
                return Some(());
            }
            self.skip_value(depth)?;
        }
    }

    fn read_number_array(&mut self) -> Option<Vec<f64>> {
        if self.read_u8()? != 0x0A {
            return None;
        }
        let count = self.read_u32()? as usize;
        if count > MAX_AMF_ITEMS {
            return None;
        }
        let mut out = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            self.bump_items()?;
            if self.read_u8()? != 0x00 {
                return None;
            }
            out.push(self.read_f64()?);
        }
        Some(out)
    }

    fn read_keyframes(&mut self, depth: usize) -> Option<Vec<(f64, u64)>> {
        if depth > MAX_AMF_DEPTH {
            return None;
        }
        let ty = self.read_u8()?;
        if ty == 0x08 {
            let _ = self.read_u32()?;
        } else if ty != 0x03 {
            return None;
        }
        let mut times: Option<Vec<f64>> = None;
        let mut positions: Option<Vec<f64>> = None;
        loop {
            let key = self.read_string()?;
            let marker = self.buf.get(self.pos).copied()?;
            if key.is_empty() && marker == 0x09 {
                self.pos += 1;
                break;
            }
            match key {
                "times" => times = self.read_number_array(),
                "filepositions" => positions = self.read_number_array(),
                _ => self.skip_value(depth + 1)?,
            }
        }
        let (t, p) = (times?, positions?);
        let n = t.len().min(p.len());
        let mut out = Vec::with_capacity(n.min(256));
        for i in 0..n {
            if t[i].is_finite() && t[i] >= 0.0 && p[i].is_finite() && p[i] >= 0.0 {
                out.push((t[i], p[i] as u64));
            }
        }
        Some(out)
    }

    fn read_metadata_object(&mut self, out: &mut FlvMetadata, depth: usize) -> Option<()> {
        if depth > MAX_AMF_DEPTH {
            return None;
        }
        let ty = self.read_u8()?;
        if ty == 0x08 {
            let _ = self.read_u32()?; // ECMA array count
        } else if ty != 0x03 {
            return None;
        }
        loop {
            let key = self.read_string()?;
            let marker = self.buf.get(self.pos).copied()?;
            if key.is_empty() && marker == 0x09 {
                self.pos += 1;
                return Some(());
            }
            match key {
                "duration" => {
                    if self.buf.get(self.pos).copied() == Some(0x00) {
                        self.pos += 1;
                        let v = self.read_f64()?;
                        if v.is_finite() && v >= 0.0 {
                            out.duration_secs = Some(v);
                        }
                    } else {
                        self.skip_value(depth + 1)?;
                    }
                }
                "width" => {
                    if self.buf.get(self.pos).copied() == Some(0x00) {
                        self.pos += 1;
                        let v = self.read_f64()?;
                        if v.is_finite() && v > 0.0 && v <= f64::from(u32::MAX) {
                            out.width = Some(v as u32);
                        }
                    } else {
                        self.skip_value(depth + 1)?;
                    }
                }
                "height" => {
                    if self.buf.get(self.pos).copied() == Some(0x00) {
                        self.pos += 1;
                        let v = self.read_f64()?;
                        if v.is_finite() && v > 0.0 && v <= f64::from(u32::MAX) {
                            out.height = Some(v as u32);
                        }
                    } else {
                        self.skip_value(depth + 1)?;
                    }
                }
                "framerate" => {
                    if self.buf.get(self.pos).copied() == Some(0x00) {
                        self.pos += 1;
                        let v = self.read_f64()?;
                        if v.is_finite() && v > 0.0 {
                            out.framerate = Some(v);
                        }
                    } else {
                        self.skip_value(depth + 1)?;
                    }
                }
                "keyframes" => {
                    out.keyframes = self.read_keyframes(depth + 1)?;
                }
                _ => {
                    self.skip_value(depth + 1)?;
                }
            }
        }
    }
}

fn parse_on_metadata(data: &[u8]) -> Option<FlvMetadata> {
    let mut r = AmfReader::new(data);
    if r.read_u8()? != 0x02 {
        return None;
    }
    let name = r.read_string()?;
    if name != "onMetaData" {
        return None;
    }
    let mut meta = FlvMetadata::default();
    r.read_metadata_object(&mut meta, 0)?;
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn push_header(out: &mut Vec<u8>, flags: u8) {
        out.extend_from_slice(b"FLV");
        out.push(1);
        out.push(flags);
        out.extend_from_slice(&9u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // PreviousTagSize0
    }

    fn push_tag(out: &mut Vec<u8>, tag_type: u8, timestamp_ms: u32, payload: &[u8]) {
        let size = payload.len() as u32;
        out.push(tag_type);
        out.push(((size >> 16) & 0xFF) as u8);
        out.push(((size >> 8) & 0xFF) as u8);
        out.push((size & 0xFF) as u8);
        out.push(((timestamp_ms >> 16) & 0xFF) as u8);
        out.push(((timestamp_ms >> 8) & 0xFF) as u8);
        out.push((timestamp_ms & 0xFF) as u8);
        out.push(((timestamp_ms >> 24) & 0xFF) as u8);
        out.extend_from_slice(&[0, 0, 0]); // StreamID
        out.extend_from_slice(payload);
        let prev = (TAG_HEADER_SIZE as u32) + size;
        out.extend_from_slice(&prev.to_be_bytes());
    }

    fn push_amf_string(out: &mut Vec<u8>, s: &str) {
        let len = s.len() as u16;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    fn build_on_metadata(duration: f64, width: f64, height: f64, fps: f64) -> Vec<u8> {
        let mut p = Vec::new();
        p.push(0x02);
        push_amf_string(&mut p, "onMetaData");
        p.push(0x08); // ECMA array
        p.extend_from_slice(&4u32.to_be_bytes());
        for (k, v) in [
            ("duration", duration),
            ("width", width),
            ("height", height),
            ("framerate", fps),
        ] {
            push_amf_string(&mut p, k);
            p.push(0x00);
            p.extend_from_slice(&v.to_be_bytes());
        }
        p.extend_from_slice(&[0x00, 0x00, 0x09]); // object end
        p
    }

    fn build_avc_seq_header() -> Vec<u8> {
        // [keyframe|AVC, pkt_type=0, cts=0, minimal avcC]
        let mut p = vec![0x17, 0x00, 0x00, 0x00, 0x00];
        p.extend_from_slice(&[0x01, 0x64, 0x00, 0x1F, 0xFF]); // nal_length_size = 4
        p
    }

    fn build_avc_packet(is_keyframe: bool, cts_ms: i32, nal: &[u8]) -> Vec<u8> {
        let first = if is_keyframe { 0x17 } else { 0x27 };
        let cts = (cts_ms as u32) & 0x00FF_FFFF;
        let mut p = vec![
            first,
            0x01,
            ((cts >> 16) & 0xFF) as u8,
            ((cts >> 8) & 0xFF) as u8,
            (cts & 0xFF) as u8,
        ];
        p.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        p.extend_from_slice(nal);
        p
    }

    fn build_aac_seq_header(asc: &[u8]) -> Vec<u8> {
        let mut p = vec![0xAF, 0x00];
        p.extend_from_slice(asc);
        p
    }

    fn build_aac_packet(raw: &[u8]) -> Vec<u8> {
        let mut p = vec![0xAF, 0x01];
        p.extend_from_slice(raw);
        p
    }

    fn build_sample_h264_aac() -> Vec<u8> {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO | FLAG_VIDEO);
        push_tag(
            &mut flv,
            TAG_SCRIPT,
            0,
            &build_on_metadata(2.0, 320.0, 240.0, 25.0),
        );
        push_tag(&mut flv, TAG_VIDEO, 0, &build_avc_seq_header());
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_seq_header(&[0x11, 0x90])); // 48kHz stereo

        // GOP 1
        push_tag(
            &mut flv,
            TAG_VIDEO,
            0,
            &build_avc_packet(true, 80, &[0x65, 0x01]),
        );
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_packet(&[0xAA, 0xBB]));
        push_tag(
            &mut flv,
            TAG_VIDEO,
            40,
            &build_avc_packet(false, -40, &[0x41, 0x02]),
        );
        push_tag(&mut flv, TAG_AUDIO, 21, &build_aac_packet(&[0xCC, 0xDD]));

        // GOP 2 at 1000 ms
        push_tag(
            &mut flv,
            TAG_VIDEO,
            1000,
            &build_avc_packet(true, 40, &[0x65, 0x03]),
        );
        push_tag(&mut flv, TAG_AUDIO, 1000, &build_aac_packet(&[0xEE, 0xFF]));
        push_tag(
            &mut flv,
            TAG_VIDEO,
            1040,
            &build_avc_packet(false, 0, &[0x41, 0x04]),
        );

        flv
    }

    #[test]
    fn valid_h264_aac_stream() {
        let data = build_sample_h264_aac();
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(data))).unwrap();
        let info = d.info().clone();
        assert!((info.duration_secs - 2.0).abs() < 1e-6);

        let v = info.video.as_ref().expect("video track");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (320, 240));
        assert!((v.fps - 25.0).abs() < 1e-6);
        assert_eq!(v.nal_length_size, 4);
        assert_eq!(v.extra_data, vec![0x01, 0x64, 0x00, 0x1F, 0xFF]);

        let a = info.audio.as_ref().expect("audio track");
        assert_eq!(a.codec, AudioCodec::Aac);
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert_eq!(a.extra_data, vec![0x11, 0x90]);

        let mut packets = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            packets.push(p);
        }
        assert_eq!(packets.len(), 7);

        // First video keyframe with positive CTS (+80 ms).
        assert_eq!(packets[0].kind, TrackKind::Video);
        assert!(packets[0].is_keyframe);
        assert!((packets[0].dts_secs - 0.0).abs() < 1e-6);
        assert!((packets[0].pts_secs - 0.08).abs() < 1e-6);

        // Second video frame with negative CTS (-40 ms).
        assert_eq!(packets[2].kind, TrackKind::Video);
        assert!(!packets[2].is_keyframe);
        assert!((packets[2].dts_secs - 0.04).abs() < 1e-6);
        assert!((packets[2].pts_secs - 0.0).abs() < 1e-6);

        // First audio packet payload stripped of 2-byte FLV AAC header.
        assert_eq!(packets[1].kind, TrackKind::Audio);
        assert_eq!(packets[1].data, vec![0xAA, 0xBB]);
    }

    #[test]
    fn seek_to_keyframe() {
        let data = build_sample_h264_aac();
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(data))).unwrap();

        // Seek between GOP 1 and GOP 2 -> lands at GOP 1 keyframe (0.0 s).
        d.seek(0.5).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert_eq!(p.kind, TrackKind::Video);
        assert!(p.is_keyframe);
        assert!((p.dts_secs - 0.0).abs() < 1e-6);

        // Seek to GOP 2 (1.0 s) or past it (1.5 s) -> lands at 1.0 s keyframe.
        d.seek(1.5).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert_eq!(p.kind, TrackKind::Video);
        assert!(p.is_keyframe);
        assert!((p.dts_secs - 1.0).abs() < 1e-6);

        // Seek back to start.
        d.seek(0.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert_eq!(p.kind, TrackKind::Video);
        assert!(p.is_keyframe);
        assert!((p.dts_secs - 0.0).abs() < 1e-6);
    }

    #[test]
    fn enhanced_flv_hevc_and_mp3() {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO | FLAG_VIDEO);

        // Enhanced FLV SequenceStart for hvc1
        let mut hvcc_tag = vec![0x90, b'h', b'v', b'c', b'1'];
        let mut hvcc = vec![0u8; 23];
        hvcc[21] = 0x0F; // nal_length_size = 4
        hvcc_tag.extend_from_slice(&hvcc);
        push_tag(&mut flv, TAG_VIDEO, 0, &hvcc_tag);

        // Enhanced FLV CodedFrames (keyframe, +40ms CTS)
        let mut cf = vec![0x91, b'h', b'v', b'c', b'1', 0x00, 0x00, 0x28];
        cf.extend_from_slice(&[0x00, 0x00, 0x00, 0x02, 0x26, 0x01]);
        push_tag(&mut flv, TAG_VIDEO, 0, &cf);

        // Enhanced FLV CodedFramesX (inter, CTS=0)
        let mut cfx = vec![0xA3, b'h', b'v', b'c', b'1'];
        cfx.extend_from_slice(&[0x00, 0x00, 0x00, 0x02, 0x02, 0x01]);
        push_tag(&mut flv, TAG_VIDEO, 40, &cfx);

        // MP3 audio tag (MPEG1 Layer3 44.1kHz stereo header)
        let mp3 = vec![0x2F, 0xFF, 0xFB, 0x90, 0x00, 0x11, 0x22];
        push_tag(&mut flv, TAG_AUDIO, 0, &mp3);

        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(flv))).unwrap();
        let v = d.info().video.as_ref().expect("hevc track");
        assert_eq!(v.codec, VideoCodec::Hevc);
        assert_eq!(v.nal_length_size, 4);
        assert_eq!(v.extra_data, hvcc);

        let a = d.info().audio.as_ref().expect("mp3 track");
        assert_eq!(a.codec, AudioCodec::Mp3);
        assert_eq!((a.sample_rate, a.channels), (44100, 2));

        let p0 = d.next_packet().unwrap().unwrap();
        assert!(p0.is_keyframe);
        assert!((p0.pts_secs - 0.04).abs() < 1e-6);

        let p1 = d.next_packet().unwrap().unwrap();
        assert!(!p1.is_keyframe);
        assert!((p1.pts_secs - 0.04).abs() < 1e-6);
        assert!((p1.dts_secs - 0.04).abs() < 1e-6);

        let p2 = d.next_packet().unwrap().unwrap();
        assert_eq!(p2.kind, TrackKind::Audio);
        assert_eq!(p2.data, vec![0xFF, 0xFB, 0x90, 0x00, 0x11, 0x22]);
    }

    #[test]
    fn rejects_invalid_and_truncated_headers() {
        assert!(parse_header(b"FL").is_err());
        assert!(parse_header(b"MP4\x01\x05\x00\x00\x00\x09").is_err());
        assert!(parse_header(b"FLV\x02\x05\x00\x00\x00\x09").is_err());
        assert!(parse_header(b"FLV\x01\x05\x00\x00\x00\x08").is_err());
        assert!(parse_header(b"FLV\x01\x05\xFF\x00\x00\x00").is_err());

        // Truncated right after header (missing PreviousTagSize0)
        let short = b"FLV\x01\x05\x00\x00\x00\x09".to_vec();
        assert!(FlvDemuxer::open_reader(Box::new(Cursor::new(short))).is_err());
    }

    #[test]
    fn handles_corrupt_and_truncated_tags_safely() {
        // Truncated tag declaring maximum u24 payload size must error instead of OOM/panic.
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_VIDEO);
        flv.push(TAG_VIDEO);
        flv.extend_from_slice(&[0xFF, 0xFF, 0xFF]); // 16 MiB - 1
        flv.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
        flv.extend_from_slice(&[0x17, 0x01, 0x00]); // only 3 bytes of payload
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(flv))).unwrap();
        assert!(d.next_packet().is_err());

        // Deeply nested AMF0 must terminate safely without stack overflow.
        let mut deep = vec![0x02];
        push_amf_string(&mut deep, "onMetaData");
        for _ in 0..40 {
            deep.push(0x03);
            push_amf_string(&mut deep, "a");
        }
        assert!(parse_on_metadata(&deep).is_none());

        // Truncated AVC and AAC payloads must not panic.
        assert!(parse_video_tag(&[0x17, 0x01], 0, None).is_err());
        assert!(parse_audio_tag(&[0xAF]).is_err());
        assert!(parse_video_tag(&[], 0, None).is_ok());
        assert!(parse_audio_tag(&[]).is_ok());
    }

    /// A reader that hands over one byte per `read`.
    struct Trickle(Cursor<Vec<u8>>);
    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }
    impl Seek for Trickle {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }

    #[test]
    fn short_reads_are_not_the_end_of_the_index() {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_VIDEO);
        push_tag(&mut flv, TAG_VIDEO, 0, &build_avc_seq_header());
        push_tag(
            &mut flv,
            TAG_VIDEO,
            0,
            &build_avc_packet(true, 0, &[0x65, 1]),
        );
        // Past the 4 MiB probe window, so the seek has to scan.
        let filler = vec![0x41u8; 1 << 20];
        for i in 1..=6u32 {
            push_tag(
                &mut flv,
                TAG_VIDEO,
                i * 40,
                &build_avc_packet(false, 0, &filler),
            );
        }
        push_tag(
            &mut flv,
            TAG_VIDEO,
            5000,
            &build_avc_packet(true, 0, &[0x65, 2]),
        );
        let mut d = FlvDemuxer::open_reader(Box::new(Trickle(Cursor::new(flv)))).unwrap();
        d.seek(5.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!(p.is_keyframe);
        assert!((p.dts_secs - 5.0).abs() < 1e-6);
    }

    #[test]
    fn resyncs_after_garbage_between_tags() {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO);
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_seq_header(&[0x11, 0x90]));
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_packet(&[1, 2]));
        flv.extend_from_slice(&[0xEE; 37]); // not a tag
        push_tag(&mut flv, TAG_AUDIO, 20, &build_aac_packet(&[3, 4]));
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(flv))).unwrap();
        let mut got = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            got.push(p.data);
        }
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], [3, 4]);
    }

    #[test]
    fn audio_only_seek_uses_and_survives_its_index() {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO);
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_seq_header(&[0x11, 0x90]));
        for i in 0..50u32 {
            push_tag(
                &mut flv,
                TAG_AUDIO,
                i * 100,
                &build_aac_packet(&[i as u8, 0]),
            );
        }
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(flv))).unwrap();
        d.seek(3.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!((p.dts_secs - 3.0).abs() < 1e-6);
        d.seek(4.2).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!((p.dts_secs - 4.2).abs() < 1e-6);
        d.seek(1.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!((p.dts_secs - 1.0).abs() < 1e-6);
    }
    #[test]
    fn damaged_files_do_not_panic_or_balloon() {
        crate::robust::hammer_demuxer("flv", &build_sample_h264_aac(), |bytes| {
            Ok(Box::new(FlvDemuxer::open_reader(Box::new(Cursor::new(
                bytes,
            )))?))
        });
    }
}
