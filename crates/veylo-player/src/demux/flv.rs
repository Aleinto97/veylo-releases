//! FLV (Flash Video) container demuxer (`.flv`).
//!
//! [`FlvDemuxer`] reads FLV v1 files from any [`ReadSeek`] source:
//!
//! - Header validation: checks `FLV\x01`, audio/video flags and `data_offset`.
//! - Video tags: H.264 (`codec_id == 7`), HEVC (`12`, unofficial) and, by the
//!   FourCC of extended tags, H.264, HEVC, AV1 and VP9. The configuration
//!   record goes to `VideoTrackInfo::extra_data`; the size and the shape of
//!   the pixels come from it. A film in another codec (VP6, Sorenson) is
//!   refused rather than played as sound alone.
//! - Audio tags: AAC, MP3, PCM and, extended, AC-3, E-AC-3, Opus and FLAC.
//!   Others are listed as what they are.
//! - Script data (`onMetaData`): bounded AMF0 reader extracting `duration`
//!   (plus optional `width`, `height`, `framerate` and `keyframes` table).
//!   Without a stated duration the last tag of the file tells it.
//! - Times count from the first picture or sound: a copy of a live stream
//!   begins hours in.
//! - [`Demuxer::seek`] goes by the key pictures seen so far, or by the table;
//!   beyond those it searches the file by halves.
//! - Strict bounds checks: capped tag sizes, bounded AMF0 recursion, and
//!   checked arithmetic throughout.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use super::{capped_len, Access};
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, HdrMetadata, MediaInfo, Packet, PcmFormat, PlayerError,
    ReadSeek, Result, TrackKind, VideoCodec, VideoTrackInfo,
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
const VIDEO_CODEC_HEVC: u8 = 12;
const VIDEO_FRAME_KEYFRAME: u8 = 1;
const VIDEO_FRAME_INFO: u8 = 5;

const EX_PKT_SEQUENCE_START: u8 = 0;
const EX_PKT_CODED_FRAMES: u8 = 1;
const EX_PKT_CODED_FRAMES_X: u8 = 3;
const EX_PKT_MULTITRACK: u8 = 6;
const EX_AUDIO_MULTITRACK: u8 = 5;

const AUDIO_FORMAT_PCM: u8 = 0;
const AUDIO_FORMAT_MP3: u8 = 2;
const AUDIO_FORMAT_PCM_LE: u8 = 3;
const AUDIO_FORMAT_EXTENDED: u8 = 9;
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
/// A search by halves ends when so much is left.
const SEEK_WINDOW: u64 = 1 << 20;
/// Bytes at the end of a file that was cut off in which its last time is.
const TAIL_LIMIT: u64 = 1 << 20;
/// Bytes of a video tag the keyframe scan needs (the longest header read by
/// [`parse_video_tag`] is the extended one with its composition time).
const SCAN_HEAD: usize = 8;
/// Buffered reader capacity.
const READ_BUFFER: usize = 64 * 1024;
/// Bounds for AMF0 script data parsing (a value takes a byte at least, so
/// there are never more than the tag has bytes).
const MAX_AMF_DEPTH: usize = 16;
const MAX_AMF_STR_LEN: usize = 64 * 1024;
/// Bytes of a number in an array.
const AMF_NUMBER: usize = 9;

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
    /// By the stream's own clock (see [`FlvDemuxer::secs`]).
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

impl FlvMetadata {
    /// The first of several counts.
    fn take_missing(&mut self, from: Self) {
        self.duration_secs = self.duration_secs.or(from.duration_secs);
        self.width = self.width.or(from.width);
        self.height = self.height.or(from.height);
        self.framerate = self.framerate.or(from.framerate);
        if self.keyframes.is_empty() {
            self.keyframes = from.keyframes;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct KeyframeEntry {
    dts_secs: f64,
    offset: u64,
}

/// What a tag of pictures holds.
#[derive(Debug, PartialEq)]
enum VideoTag<'a> {
    /// The codec's configuration record.
    Setup {
        codec: VideoCodec,
        record: &'a [u8],
    },
    Picture {
        codec: VideoCodec,
        is_keyframe: bool,
        /// Milliseconds from its time to when it is shown.
        shown_after: i32,
        data: &'a [u8],
    },
    Nothing,
}

/// What a tag of sound holds.
#[derive(Debug, PartialEq)]
enum AudioTag<'a> {
    Setup {
        codec: AudioCodec,
        record: &'a [u8],
    },
    Frames {
        codec: AudioCodec,
        sample_rate: u32,
        channels: u16,
        pcm: Option<PcmFormat>,
        data: &'a [u8],
    },
    Nothing,
}

/// Pure-Rust FLV container demuxer.
pub struct FlvDemuxer {
    reader: BufReader<Box<dyn ReadSeek>>,
    info: MediaInfo,
    data_start: u64,
    file_len: u64,
    cursor: u64,
    /// The time of the first picture or sound: a copy of a live stream
    /// begins hours in.
    first_ms: Option<u32>,
    /// Key pictures by their place, not all of them: up to `indexed_up_to`
    /// every one is known, and from a table (`has_table`) in all of the file.
    keyframes: Vec<KeyframeEntry>,
    indexed_up_to: u64,
    has_table: bool,
    tag_buf: Vec<u8>,
    /// The last tag's `PreviousTagSize` did not match its size: the next
    /// header must prove itself (type, bounds, its own `PreviousTagSize`)
    /// before it is trusted.
    strict_next: bool,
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

        let mut demux = Self {
            reader: BufReader::with_capacity(READ_BUFFER, reader),
            info: MediaInfo::default(),
            data_start,
            file_len,
            cursor: data_start,
            first_ms: None,
            keyframes: Vec::new(),
            indexed_up_to: data_start,
            has_table: false,
            tag_buf: Vec::new(),
            strict_next: false,
            audio_index: Vec::new(),
        };
        demux.go_to(data_start)?;
        demux.probe(access == Access::Anywhere)?;
        demux.go_to(data_start)?;
        Ok(demux)
    }

    /// The film's time of a tag.
    fn secs(&self, timestamp_ms: u32) -> f64 {
        let first = i64::from(self.first_ms.unwrap_or(0));
        (i64::from(timestamp_ms) - first) as f64 / 1000.0
    }

    fn go_to(&mut self, offset: u64) -> Result<()> {
        self.reader.seek(SeekFrom::Start(offset))?;
        self.cursor = offset;
        self.strict_next = false;
        Ok(())
    }

    /// Reads the first part of the stream for what `MediaInfo` tells, and
    /// the start of the index.
    fn probe(&mut self, whole: bool) -> Result<()> {
        let probe_end = self.data_start.saturating_add(PROBE_LIMIT);
        let mut metadata = FlvMetadata::default();
        // What there is that nobody here plays.
        let mut unknown: Option<VideoCodec> = None;
        let mut last_secs: f64 = 0.0;
        let mut at_end = true;
        loop {
            if self.cursor >= probe_end {
                at_end = false;
                break;
            }
            // (A file cut short, or damaged beyond finding anything more.)
            let Some((offset, tag)) = self.read_next_tag().or_else(damage_ends)? else {
                break;
            };
            let has_media = matches!(tag.tag_type, TAG_AUDIO | TAG_VIDEO) && tag.data_size > 0;
            if has_media {
                self.first_ms.get_or_insert(tag.timestamp_ms);
                last_secs = last_secs.max(self.secs(tag.timestamp_ms));
            }
            match tag.tag_type {
                TAG_SCRIPT => {
                    if let Some(meta) = parse_on_metadata(&self.tag_buf) {
                        metadata.take_missing(meta);
                    }
                }
                TAG_VIDEO => match parse_video_tag(&self.tag_buf) {
                    Ok(VideoTag::Setup { codec, record }) => {
                        self.info
                            .video
                            .get_or_insert_with(|| video_track(codec, record));
                    }
                    Ok(VideoTag::Picture {
                        codec, is_keyframe, ..
                    }) => {
                        unknown = unknown.or(Some(codec));
                        if is_keyframe {
                            let dts_secs = self.secs(tag.timestamp_ms);
                            self.record_keyframe(KeyframeEntry { dts_secs, offset });
                        }
                    }
                    Ok(VideoTag::Nothing) | Err(_) => {}
                },
                TAG_AUDIO => self.learn_audio(),
                _ => {}
            }
            self.indexed_up_to = self.cursor;
        }
        if let (None, Some(codec)) = (&self.info.video, unknown) {
            // Its sound alone would play, without a word about the picture.
            let codec = match codec {
                VideoCodec::Unknown(name) => name,
                known => format!("{known:?} without its set-up"),
            };
            return Err(PlayerError::UnsupportedCodec(format!(
                "FLV with {codec} video"
            )));
        }
        if self.info.video.is_none() && self.info.audio.is_none() {
            return Err(PlayerError::Demux(
                "no picture and no sound in this FLV".into(),
            ));
        }

        if !at_end && !metadata.keyframes.is_empty() {
            // Its times are the tags', or count from the first picture.
            let first = f64::from(self.first_ms.unwrap_or(0)) / 1000.0;
            let from = if metadata.keyframes[0].0 * 2.0 < first {
                0.0
            } else {
                first
            };
            self.has_table = true;
            for (time_secs, offset) in metadata.keyframes {
                if (self.indexed_up_to..self.file_len).contains(&offset) {
                    let dts_secs = (time_secs - from).max(0.0);
                    self.record_keyframe(KeyframeEntry { dts_secs, offset });
                }
            }
        }

        let told = metadata.duration_secs.filter(|d| d.is_finite() && *d > 0.0);
        let duration_secs = match told {
            Some(secs) => secs,
            None if at_end => last_secs,
            None if whole => self.last_secs()?.unwrap_or(0.0).max(0.0),
            None => 0.0,
        };
        self.info.duration_secs = duration_secs;
        if let Some(v) = &mut self.info.video {
            if v.width == 0 || v.height == 0 {
                (v.width, v.height) = (metadata.width.unwrap_or(0), metadata.height.unwrap_or(0));
            }
            v.fps = metadata.framerate.unwrap_or(0.0);
            v.duration_secs = duration_secs;
        }
        for a in self
            .info
            .audio
            .iter_mut()
            .chain(&mut self.info.audio_tracks)
        {
            a.duration_secs = duration_secs;
        }
        Ok(())
    }

    /// The time of the last tag of the file: the last bytes say how long it
    /// is. After a file that was cut off, the last whole one's.
    fn last_secs(&mut self) -> Result<Option<f64>> {
        let is_media = |t: &TagHeader| t.tag_type != TAG_SCRIPT;
        let end = self.file_len;
        if let Some(at) = end.checked_sub(PREV_TAG_SIZE as u64) {
            self.reader.seek(SeekFrom::Start(at))?;
            let mut size = [0u8; PREV_TAG_SIZE];
            read_full(&mut self.reader, &mut size)?;
            if let Some(tag) = at.checked_sub(u64::from(read_u32_be(&size))) {
                if let Some(tag) = self.valid_tag_at(tag)?.filter(is_media) {
                    return Ok(Some(self.secs(tag.timestamp_ms)));
                }
            }
        }
        let mut last = None;
        let mut next = self.resync(end.saturating_sub(TAIL_LIMIT).max(self.data_start))?;
        while let Some(at) = next {
            let Some(tag) = self.valid_tag_at(at)? else {
                break;
            };
            if is_media(&tag) {
                last = Some(self.secs(tag.timestamp_ms));
            }
            next = Some(at + (TAG_HEADER_SIZE + tag.data_size + PREV_TAG_SIZE) as u64);
        }
        Ok(last)
    }

    /// Takes in what the tag at hand says of the sound.
    fn learn_audio(&mut self) {
        let track = match parse_audio_tag(&self.tag_buf) {
            Ok(AudioTag::Setup { codec, record }) => {
                let known = self.info.audio.as_ref();
                if known.is_some_and(|a| a.codec != codec || !a.extra_data.is_empty()) {
                    return;
                }
                let told = known.map_or((0, 0), |a| (a.sample_rate, a.channels));
                let (rate, channels) = format_of_setup(&codec, record).unwrap_or(told);
                audio_track(codec, rate, channels, record.to_vec())
            }
            Ok(AudioTag::Frames {
                codec,
                sample_rate,
                channels,
                pcm,
                ..
            }) => {
                if self.info.audio.is_some() {
                    return;
                }
                let mut track = audio_track(codec, sample_rate, channels, Vec::new());
                track.pcm_format = pcm;
                track
            }
            Ok(AudioTag::Nothing) | Err(_) => return,
        };
        let track = AudioTrackInfo {
            duration_secs: self.info.duration_secs,
            ..track
        };
        self.info.audio = Some(track.clone());
        self.info.audio_tracks = vec![track];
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

    /// The tag at `offset` was read, and `cursor` is behind it: without a
    /// gap to what is known from the start on, the index is whole up to here.
    fn pass(&mut self, offset: u64) {
        if offset <= self.indexed_up_to {
            self.indexed_up_to = self.indexed_up_to.max(self.cursor);
        }
    }

    fn record_keyframe(&mut self, entry: KeyframeEntry) {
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
            self.reader.seek_relative(tag.data_size as i64)?;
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
                }
            }
            at += (got - (TAG_HEADER_SIZE - 1)) as u64;
        }
        Ok(None)
    }

    /// Goes from tag to tag from the one at `from` on, up to the first key
    /// picture after `target_secs`, and returns the last one before it. Only
    /// the head of each tag of pictures is read; the rest is skipped in the
    /// buffer.
    fn key_picture_from(&mut self, from: u64, target_secs: f64) -> Result<Option<u64>> {
        let mut found = None;
        self.go_to(from)?;
        while let Some((offset, tag, end)) = self.next_header()? {
            let mut key = false;
            if tag.tag_type == TAG_VIDEO {
                self.read_tag_payload(tag.data_size.min(SCAN_HEAD))?;
                let head = parse_video_tag(&self.tag_buf);
                key = matches!(
                    head,
                    Ok(VideoTag::Picture {
                        is_keyframe: true,
                        ..
                    })
                );
                self.reader
                    .seek_relative((tag.data_size - self.tag_buf.len()) as i64)?;
            } else {
                self.reader.seek_relative(tag.data_size as i64)?;
            }
            self.end_tag(&tag, end)?;
            self.pass(offset);
            let dts_secs = self.secs(tag.timestamp_ms);
            if key {
                self.record_keyframe(KeyframeEntry { dts_secs, offset });
                if dts_secs > target_secs + 1e-6 {
                    break;
                }
                found = Some(offset);
            }
        }
        Ok(found)
    }

    /// A tag before `target_secs` and not far from it, by halves of what
    /// lies between `low` and `high`.
    fn find_near(&mut self, mut low: u64, mut high: u64, target_secs: f64) -> Result<u64> {
        while high.saturating_sub(low) > SEEK_WINDOW {
            let middle = low + (high - low) / 2;
            let tag = match self.resync(middle)?.filter(|at| *at < high) {
                Some(at) => self.valid_tag_at(at)?.map(|t| (at, t)),
                None => None,
            };
            match tag {
                Some((at, t)) if self.secs(t.timestamp_ms) <= target_secs => low = at,
                _ => high = middle,
            }
        }
        Ok(low)
    }

    /// The place of the last key picture at or before `target_secs`.
    fn find_key_picture(&mut self, target_secs: f64) -> Result<u64> {
        loop {
            let before = |k: &KeyframeEntry| k.dts_secs <= target_secs + 1e-6;
            let known = self.keyframes.iter().rposition(before);
            let next = known.map_or(0, |i| i + 1);
            let covered = self
                .keyframes
                .get(next)
                .is_some_and(|k| self.has_table || k.offset < self.indexed_up_to);
            let from = known.map_or(self.data_start, |i| self.keyframes[i].offset);
            if covered || self.indexed_up_to >= self.file_len {
                // (The places a table names are not trusted: one without a
                // picture is taken off it.)
                let is_there =
                    matches!(self.valid_tag_at(from)?, Some(t) if t.tag_type == TAG_VIDEO);
                match known {
                    Some(i) if !is_there => {
                        self.keyframes.remove(i);
                        continue;
                    }
                    _ => return Ok(from),
                }
            }
            // Beyond what is known: near it, and from there on.
            let low = from.max(self.indexed_up_to);
            let mut near = self.find_near(low, self.file_len, target_secs)?;
            let mut window = SEEK_WINDOW;
            loop {
                if let Some(found) = self.key_picture_from(near, target_secs)? {
                    return Ok(found);
                }
                if near <= low {
                    return Ok(from);
                }
                let back = near.saturating_sub(window).max(low);
                near = match back > low {
                    true => self.resync(back)?.filter(|at| *at < near).unwrap_or(low),
                    false => low,
                };
                window *= 2;
            }
        }
    }

    /// The header of the next tag at `self.cursor`, where it is and where
    /// its payload ends, which the reader stands before; `None` at the end.
    /// Damaged data between tags (an unknown tag type, a size past the end
    /// of the file, a `PreviousTagSize` that does not add up) is skipped by
    /// looking for the next valid tag.
    fn next_header(&mut self) -> Result<Option<(u64, TagHeader, u64)>> {
        loop {
            if self.cursor >= self.file_len {
                return Ok(None);
            }
            let tag_offset = self.cursor;
            let mut cut_off = false;
            match read_tag_header(&mut self.reader) {
                Ok(Some(tag)) if is_tag_type(tag.tag_type) => {
                    let start = tag_offset + TAG_HEADER_SIZE as u64;
                    let end = start + tag.data_size as u64;
                    if end > self.file_len {
                        cut_off = true;
                    } else if !self.strict_next {
                        return Ok(Some((tag_offset, tag, end)));
                    } else if self.valid_tag_at(tag_offset)?.is_some() {
                        // (That moved the reader past the header.)
                        self.reader.seek(SeekFrom::Start(start))?;
                        self.strict_next = false;
                        return Ok(Some((tag_offset, tag, end)));
                    }
                }
                Ok(None) => return Ok(None),
                Ok(Some(_)) | Err(PlayerError::Demux(_)) => {}
                Err(e) => return Err(e),
            }
            match self.resync(tag_offset + 1)? {
                Some(o) => self.go_to(o)?,
                None => {
                    self.cursor = self.file_len;
                    if cut_off {
                        return Err(PlayerError::Demux("truncated FLV tag payload".into()));
                    }
                    return Ok(None);
                }
            }
        }
    }

    /// The reader stands behind the payload of `tag`, which ends at `end`.
    fn end_tag(&mut self, tag: &TagHeader, end: u64) -> Result<()> {
        let next = end.saturating_add(PREV_TAG_SIZE as u64);
        if next > self.file_len {
            self.cursor = self.file_len;
            return Ok(());
        }
        let mut prev = [0u8; PREV_TAG_SIZE];
        let got = read_full(&mut self.reader, &mut prev)?;
        self.strict_next = got < PREV_TAG_SIZE
            || read_u32_be(&prev) as u64 != TAG_HEADER_SIZE as u64 + tag.data_size as u64;
        self.cursor = next;
        Ok(())
    }

    /// Reads the next tag into `tag_buf`; `None` at the end.
    fn read_next_tag(&mut self) -> Result<Option<(u64, TagHeader)>> {
        let Some((offset, tag, end)) = self.next_header()? else {
            return Ok(None);
        };
        self.read_tag_payload(tag.data_size)?;
        self.end_tag(&tag, end)?;
        Ok(Some((offset, tag)))
    }
}

/// While a file is opened, damage that nothing can be found behind is its
/// end.
fn damage_ends<T>(e: PlayerError) -> Result<Option<T>> {
    match e {
        PlayerError::Demux(_) => Ok(None),
        e => Err(e),
    }
}

fn video_track(codec: VideoCodec, record: &[u8]) -> VideoTrackInfo {
    let shape = super::ts::Shape::of_record(&codec, record);
    let shape = shape.unwrap_or_default();
    VideoTrackInfo {
        track_id: VIDEO_TRACK_ID,
        nal_length_size: match codec {
            VideoCodec::H264 => super::avcc_nal_length_size(record),
            VideoCodec::Hevc => super::hvcc_nal_length_size(record),
            _ => 0,
        },
        codec,
        width: shape.size.0,
        height: shape.size.1,
        fps: 0.0,
        timescale: 1000,
        duration_secs: 0.0,
        extra_data: record.to_vec(),
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: HdrMetadata::default(),
        sar: shape.sar,
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    }
}

fn audio_track(codec: AudioCodec, rate: u32, channels: u16, extra_data: Vec<u8>) -> AudioTrackInfo {
    AudioTrackInfo {
        track_id: AUDIO_TRACK_ID,
        codec,
        sample_rate: rate,
        channels,
        extra_data,
        duration_secs: 0.0,
        lang: String::new(),
        title: String::new(),
        default: true,
        forced: false,
        pcm_format: None,
    }
}

impl Demuxer for FlvDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        while let Some((offset, tag)) = self.read_next_tag()? {
            self.pass(offset);
            let dts_secs = self.secs(tag.timestamp_ms);
            match tag.tag_type {
                TAG_VIDEO => {
                    let Ok(VideoTag::Picture {
                        is_keyframe,
                        shown_after,
                        data,
                        ..
                    }) = parse_video_tag(&self.tag_buf)
                    else {
                        continue;
                    };
                    if data.is_empty() || self.info.video.is_none() {
                        continue;
                    }
                    let data = data.to_vec();
                    if is_keyframe {
                        self.record_keyframe(KeyframeEntry { dts_secs, offset });
                    }
                    return Ok(Some(Packet {
                        track_id: VIDEO_TRACK_ID,
                        kind: TrackKind::Video,
                        pts_secs: dts_secs + f64::from(shown_after) / 1000.0,
                        dts_secs,
                        duration_secs: 0.0,
                        is_keyframe,
                        data,
                    }));
                }
                TAG_AUDIO => {
                    if self
                        .info
                        .audio
                        .as_ref()
                        .is_none_or(|a| a.extra_data.is_empty())
                    {
                        self.learn_audio();
                    }
                    let Ok(AudioTag::Frames { data, .. }) = parse_audio_tag(&self.tag_buf) else {
                        continue;
                    };
                    if data.is_empty() {
                        continue;
                    }
                    let data = data.to_vec();
                    note_audio(&mut self.audio_index, offset, dts_secs);
                    return Ok(Some(Packet {
                        track_id: AUDIO_TRACK_ID,
                        kind: TrackKind::Audio,
                        pts_secs: dts_secs,
                        dts_secs,
                        duration_secs: 0.0,
                        is_keyframe: true,
                        data,
                    }));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        if !time_secs.is_finite() || time_secs <= 0.0 {
            return self.go_to(self.data_start);
        }
        if self.info.video.is_some() {
            let offset = self.find_key_picture(time_secs)?;
            return self.go_to(offset);
        }
        // Sound alone: from the nearest tag that was seen before the place,
        // or by halves, on to the first one there.
        let known = self.audio_index.partition_point(|&(t, _)| t <= time_secs);
        let low = known
            .checked_sub(1)
            .map_or(self.data_start, |i| self.audio_index[i].1);
        let high = self
            .audio_index
            .get(known)
            .map_or(self.file_len, |&(_, o)| o);
        let mut from = self.find_near(low, high, time_secs)?;
        if from != self.data_start && self.valid_tag_at(from)?.is_none() {
            // What was noted no longer holds: from the start instead.
            self.audio_index.clear();
            from = self.data_start;
        }
        self.go_to(from)?;
        while let Some((offset, tag, end)) = self.next_header()? {
            let at = self.secs(tag.timestamp_ms);
            if tag.tag_type == TAG_AUDIO {
                note_audio(&mut self.audio_index, offset, at);
                if at >= time_secs {
                    return self.go_to(offset);
                }
            }
            self.reader.seek_relative(tag.data_size as i64)?;
            self.end_tag(&tag, end)?;
        }
        Ok(())
    }
}

/// Remembers an audio tag about a second after the one noted before it.
fn note_audio(index: &mut Vec<(f64, u64)>, offset: u64, secs: f64) {
    let i = index.partition_point(|&(_, o)| o < offset);
    let far = |n: Option<&(f64, u64)>| n.is_none_or(|&(t, _)| (secs - t).abs() >= 1.0);
    if index.len() < 1 << 20
        && far(i.checked_sub(1).and_then(|b| index.get(b)))
        && far(index.get(i))
    {
        index.insert(i, (secs, offset));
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

/// The codec that a FourCC of an extended tag names.
fn video_of(fourcc: &[u8]) -> VideoCodec {
    match fourcc {
        b"avc1" => VideoCodec::H264,
        b"hvc1" => VideoCodec::Hevc,
        b"av01" => VideoCodec::Av1,
        b"vp09" => VideoCodec::Vp9,
        other => VideoCodec::Unknown(name_of(other)),
    }
}

fn audio_of(fourcc: &[u8]) -> AudioCodec {
    match fourcc {
        b"mp4a" => AudioCodec::Aac,
        b".mp3" => AudioCodec::Mp3,
        b"ac-3" => AudioCodec::Ac3,
        b"ec-3" => AudioCodec::Eac3,
        b"Opus" => AudioCodec::Opus,
        b"fLaC" => AudioCodec::Flac,
        other => AudioCodec::Unknown(name_of(other)),
    }
}

fn name_of(fourcc: &[u8]) -> String {
    String::from_utf8_lossy(fourcc).trim().to_ascii_lowercase()
}

fn parse_video_tag(data: &[u8]) -> Result<VideoTag<'_>> {
    let Some(&first) = data.first() else {
        return Ok(VideoTag::Nothing);
    };
    let truncated = || PlayerError::Demux("truncated FLV video tag".into());
    let frame_type = first >> 4 & 0x07;
    if frame_type == VIDEO_FRAME_INFO {
        return Ok(VideoTag::Nothing);
    }
    let is_keyframe = frame_type == VIDEO_FRAME_KEYFRAME;
    let picture = |codec, shown_after, data| VideoTag::Picture {
        codec,
        is_keyframe,
        shown_after,
        data,
    };
    let shown_after = |at: usize| data.get(at..at + 3).map(read_i24_be).ok_or_else(truncated);

    // Extended tags name their codec by a FourCC.
    if first & 0x80 != 0 {
        let kind = first & 0x0F;
        if kind == EX_PKT_MULTITRACK {
            return Ok(picture(VideoCodec::Unknown("multitrack".into()), 0, &[]));
        }
        if !matches!(
            kind,
            EX_PKT_SEQUENCE_START | EX_PKT_CODED_FRAMES | EX_PKT_CODED_FRAMES_X
        ) {
            return Ok(VideoTag::Nothing);
        }
        let codec = video_of(data.get(1..5).ok_or_else(truncated)?);
        let has_nals = matches!(codec, VideoCodec::H264 | VideoCodec::Hevc);
        return match kind {
            EX_PKT_SEQUENCE_START => Ok(VideoTag::Setup {
                codec,
                record: &data[5..],
            }),
            EX_PKT_CODED_FRAMES if has_nals => Ok(picture(codec, shown_after(5)?, &data[8..])),
            _ => Ok(picture(codec, 0, &data[5..])),
        };
    }

    let codec = match first & 0x0F {
        VIDEO_CODEC_AVC => VideoCodec::H264,
        // (Never in the standard, and widely used before the extended tags.)
        VIDEO_CODEC_HEVC => VideoCodec::Hevc,
        other => {
            let name = match other {
                2 => "sorenson".to_string(),
                3 | 6 => "screen".to_string(),
                4 | 5 => "vp6".to_string(),
                n => format!("codec {n}"),
            };
            return Ok(picture(VideoCodec::Unknown(name), 0, &data[1..]));
        }
    };
    let kind = *data.get(1).ok_or_else(truncated)?;
    let shown_after = shown_after(2)?;
    Ok(match kind {
        0 => VideoTag::Setup {
            codec,
            record: &data[5..],
        },
        1 => picture(codec, shown_after, &data[5..]),
        _ => VideoTag::Nothing,
    })
}

fn parse_audio_tag(data: &[u8]) -> Result<AudioTag<'_>> {
    let Some(&first) = data.first() else {
        return Ok(AudioTag::Nothing);
    };
    let truncated = || PlayerError::Demux("truncated FLV audio tag".into());
    let sound_rate = match (first >> 2) & 0x03 {
        0 => 5512,
        1 => 11025,
        2 => 22050,
        _ => 44100,
    };
    let channels: u16 = if (first & 0x01) != 0 { 2 } else { 1 };
    let frames = |codec, (sample_rate, channels), data| AudioTag::Frames {
        codec,
        sample_rate,
        channels,
        pcm: None,
        data,
    };
    let named = |name: &str| AudioCodec::Unknown(name.into());
    let told = (sound_rate, channels);

    Ok(match first >> 4 {
        AUDIO_FORMAT_EXTENDED => match first & 0x0F {
            EX_PKT_SEQUENCE_START => AudioTag::Setup {
                codec: audio_of(data.get(1..5).ok_or_else(truncated)?),
                record: &data[5..],
            },
            EX_PKT_CODED_FRAMES => {
                let codec = audio_of(data.get(1..5).ok_or_else(truncated)?);
                let data = &data[5..];
                // (Of the others the set-up tells, or the decoder.)
                let format = match codec {
                    AudioCodec::Mp3 => parse_mp3_header(data),
                    AudioCodec::Ac3 | AudioCodec::Eac3 => {
                        super::ts::parse_ac3_header(data).map(|(_, h)| (h.sample_rate, h.channels))
                    }
                    _ => None,
                };
                frames(codec, format.unwrap_or((0, 0)), data)
            }
            EX_AUDIO_MULTITRACK => frames(named("multitrack"), (0, 0), &[]),
            _ => AudioTag::Nothing,
        },
        AUDIO_FORMAT_AAC => match data.get(1).ok_or_else(truncated)? {
            0 => AudioTag::Setup {
                codec: AudioCodec::Aac,
                record: &data[2..],
            },
            1 => frames(AudioCodec::Aac, told, &data[2..]),
            _ => AudioTag::Nothing,
        },
        format @ (AUDIO_FORMAT_MP3 | AUDIO_FORMAT_MP3_8K) => {
            let data = &data[1..];
            let rate = if format == AUDIO_FORMAT_MP3_8K {
                8000
            } else {
                sound_rate
            };
            frames(
                AudioCodec::Mp3,
                parse_mp3_header(data).unwrap_or((rate, channels)),
                data,
            )
        }
        // (Its byte order is "that of the machine": everybody wrote this one.)
        AUDIO_FORMAT_PCM | AUDIO_FORMAT_PCM_LE => AudioTag::Frames {
            codec: AudioCodec::Pcm,
            sample_rate: sound_rate,
            channels,
            pcm: Some(if first & 0x02 != 0 {
                PcmFormat::S16Le
            } else {
                PcmFormat::U8
            }),
            data: &data[1..],
        },
        other => {
            let name = match other {
                1 => "adpcm",
                4..=6 => "nellymoser",
                7 | 8 => "g711",
                11 => "speex",
                _ => "flash sound",
            };
            frames(named(name), told, &data[1..])
        }
    })
}

/// Rate and channels by the set-up of a sound.
fn format_of_setup(codec: &AudioCodec, record: &[u8]) -> Option<(u32, u16)> {
    match codec {
        AudioCodec::Aac => super::aac_config_rate_channels(record),
        AudioCodec::Opus => Some((48_000, u16::from(*record.get(9)?))),
        AudioCodec::Flac => {
            // `fLaC`, the header of the first block, and its STREAMINFO.
            let at = if record.starts_with(b"fLaC") { 8 } else { 0 };
            let b = record.get(at + 10..at + 13)?;
            Some((read_u24_be(b) >> 4, u16::from(b[2] >> 1 & 0x07) + 1))
        }
        _ => None,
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
}

impl<'a> AmfReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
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
        // (A name in an old alphabet is none that is looked for here.)
        Some(std::str::from_utf8(self.take(len)?).unwrap_or("?"))
    }

    fn read_long_string(&mut self) -> Option<()> {
        let len = self.read_u32()? as usize;
        if len > MAX_AMF_STR_LEN {
            return None;
        }
        let _ = self.take(len)?;
        Some(())
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_AMF_DEPTH {
            return None;
        }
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
                for _ in 0..self.read_u32()? {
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
        // (A long film has thousands of key pictures.)
        let count = self.read_u32()? as usize;
        if count > (self.buf.len() - self.pos) / AMF_NUMBER {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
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
    // (What stands before something that cannot be read counts.)
    let _ = r.read_metadata_object(&mut meta, 0);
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
        assert!(FlvDemuxer::open_reader(Box::new(Cursor::new(flv.clone()))).is_err());
        // Behind something that plays it is the end, told as damage.
        let mut film = build_sample_h264_aac();
        film.extend_from_slice(&flv[13..]);
        let mut d = FlvDemuxer::open_reader(Box::new(Cursor::new(film))).unwrap();
        for _ in 0..7 {
            assert!(d.next_packet().unwrap().is_some());
        }
        assert!(d.next_packet().is_err());

        // Deeply nested AMF0 must terminate safely without stack overflow.
        let mut deep = vec![0x02];
        push_amf_string(&mut deep, "onMetaData");
        for _ in 0..40 {
            deep.push(0x03);
            push_amf_string(&mut deep, "a");
        }
        assert!(parse_on_metadata(&deep).is_some_and(|m| m.duration_secs.is_none()));

        // Truncated AVC and AAC payloads must not panic.
        assert!(parse_video_tag(&[0x17, 0x01]).is_err());
        assert!(parse_audio_tag(&[0xAF]).is_err());
        assert!(parse_video_tag(&[]).is_ok());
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

    fn open(flv: Vec<u8>) -> FlvDemuxer {
        FlvDemuxer::open_reader(Box::new(Cursor::new(flv))).unwrap()
    }

    /// `secs` of 4 pictures each, the first of each second a key one, from
    /// `first_ms` on, of `size` bytes, and a sound beside each.
    fn film(first_ms: u32, secs: u32, size: usize) -> Vec<u8> {
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO | FLAG_VIDEO);
        push_tag(&mut flv, TAG_VIDEO, first_ms, &build_avc_seq_header());
        push_tag(
            &mut flv,
            TAG_AUDIO,
            first_ms,
            &build_aac_seq_header(&[0x11, 0x90]),
        );
        let mut nal = vec![0x5A; size];
        for i in 0..secs * 4 {
            let key = i % 4 == 0;
            nal[0] = if key { 0x65 } else { 0x41 };
            push_tag(
                &mut flv,
                TAG_VIDEO,
                first_ms + i * 250,
                &build_avc_packet(key, 0, &nal),
            );
            push_tag(
                &mut flv,
                TAG_AUDIO,
                first_ms + i * 250,
                &build_aac_packet(&[1, 2]),
            );
        }
        flv
    }

    fn number(out: &mut Vec<u8>, v: f64) {
        out.push(0);
        out.extend_from_slice(&v.to_be_bytes());
    }

    /// `onMetaData` with a table of key pictures.
    fn table(duration: f64, times: &[f64], places: &[f64]) -> Vec<u8> {
        let mut p = vec![0x02];
        push_amf_string(&mut p, "onMetaData");
        p.push(0x08);
        p.extend_from_slice(&3u32.to_be_bytes());
        push_amf_string(&mut p, "duration");
        number(&mut p, duration);
        push_amf_string(&mut p, "keyframes");
        p.push(0x03);
        for (name, values) in [("filepositions", places), ("times", times)] {
            push_amf_string(&mut p, name);
            p.push(0x0A);
            p.extend_from_slice(&(values.len() as u32).to_be_bytes());
            values.iter().for_each(|v| number(&mut p, *v));
        }
        p.extend_from_slice(&[0, 0, 9, 0, 0, 9]);
        p
    }

    /// Regression: a table of more than 4096 numbers cost the film its length
    /// and its size, and one value nobody could read did too.
    #[test]
    fn the_table_of_a_long_film_is_read() {
        let times: Vec<f64> = (0..3600).map(|i| f64::from(i) * 2.0).collect();
        let places: Vec<f64> = times.iter().map(|t| 13.0 + t * 1000.0).collect();
        let meta = table(7200.0, &times, &places);
        let read = parse_on_metadata(&meta).unwrap();
        assert_eq!(
            (read.duration_secs, read.keyframes.len()),
            (Some(7200.0), 3600)
        );
        assert_eq!(read.keyframes[3599], (7198.0, 7_198_013));
        let cut = parse_on_metadata(&meta[..60]).unwrap();
        assert_eq!((cut.duration_secs, cut.keyframes.len()), (Some(7200.0), 0));
        // A count that the tag has no room for.
        let mut lies = meta;
        let at = lies
            .windows(13)
            .position(|w| w == b"filepositions")
            .unwrap()
            + 14;
        lies[at..at + 4].fill(0xFF);
        assert!(parse_on_metadata(&lies).unwrap().keyframes.is_empty());
    }

    /// Regression: without a stated length the film was as long as its first
    /// 4 MiB.
    #[test]
    fn the_last_tag_tells_the_length() {
        let mut flv = film(0, 120, 20_000);
        assert!(flv.len() > 9 << 20);
        let secs = |flv: Vec<u8>| open(flv).info().duration_secs;
        assert_eq!(secs(flv.clone()), 119.75);
        // Cut off in the middle of a tag.
        flv.truncate(flv.len() - 5_000);
        assert_eq!(secs(flv.clone()), 119.5);
        flv.extend_from_slice(&[0; 3000]);
        assert_eq!(secs(flv.clone()), 119.5);
        // From a server that only sends it from the start, nobody knows.
        let once = Box::new(Cursor::new(flv));
        let d = FlvDemuxer::open_with(once, Access::FrontToBack(None)).unwrap();
        assert_eq!(d.info().duration_secs, 0.0);
    }

    /// Regression: a film in VP6 or AV1 played as its sound alone, and one
    /// with other sound was silent, without a word.
    #[test]
    fn what_does_not_play_is_told() {
        let film = |video: &[&[u8]], audio: &[u8]| {
            let mut flv = Vec::new();
            push_header(&mut flv, FLAG_AUDIO | FLAG_VIDEO);
            video
                .iter()
                .for_each(|tag| push_tag(&mut flv, TAG_VIDEO, 0, tag));
            push_tag(&mut flv, TAG_AUDIO, 0, audio);
            FlvDemuxer::open_reader(Box::new(Cursor::new(flv)))
        };
        let mp3 = [0x2F, 0xFF, 0xFB, 0x90, 0x00, 0x11, 0x22];
        for (tag, name) in [
            (&[0x14, 1, 2][..], "vp6"),
            (&[0x91, b'v', b'v', b'c', b'1', 1], "vvc1"),
        ] {
            let refused = film(&[tag], &mp3).err().unwrap();
            let told = matches!(&refused, PlayerError::UnsupportedCodec(m) if m.contains(name));
            assert!(told, "{refused}");
        }
        // Those that do play come by their FourCC.
        let av1 = [&[0x90][..], b"av01", &[0x81, 0, 0, 0]].concat();
        let frame = [&[0x91][..], b"av01", &[0x12, 0, 7]].concat();
        let ac3 = [
            &[0x91][..],
            b"ac-3",
            &[0x0B, 0x77, 0, 0, 0x04, 0x40, 0xE1, 0, 0],
        ]
        .concat();
        let mut d = film(&[&av1, &frame], &ac3).unwrap();
        let info = d.info().clone();
        assert_eq!(
            info.video.map(|v| (v.codec, v.extra_data)),
            Some((VideoCodec::Av1, vec![0x81, 0, 0, 0]))
        );
        let a = info.audio.unwrap();
        assert_eq!(
            (a.codec, a.sample_rate, a.channels),
            (AudioCodec::Ac3, 48_000, 6)
        );
        assert_eq!(d.next_packet().unwrap().unwrap().data, [0x12, 0, 7]);
        assert_eq!(d.next_packet().unwrap().unwrap().data[..2], [0x0B, 0x77]);
        // (Size and pixels are those of the record.)
        let sps = [
            0x67, 0x42, 0xC0, 0x1E, 0xDA, 0x02, 0x80, 0xF6, 0x80, 0x6D, 0x0A, 0x13, 0x50,
        ];
        let record = [
            &[1, 0x42, 0xC0, 0x1E, 0xFF, 0xE1, 0, 13][..],
            &sps,
            &[1, 0, 2, 0x68, 0xCE],
        ]
        .concat();
        let shape = super::super::ts::Shape::of_record(&VideoCodec::H264, &record);
        let hevc = [&[0x1C, 0, 0, 0, 0][..], &[0; 23]].concat();
        let d = film(&[&[&[0x17, 0, 0, 0, 0], &record[..]].concat()], &mp3).unwrap();
        let v = d.info().video.clone().unwrap();
        assert_eq!(
            Some(((v.width, v.height), v.sar)),
            shape.map(|s| (s.size, s.sar))
        );
        assert!(v.width > 0);
        assert_eq!(
            film(&[&hevc], &mp3)
                .unwrap()
                .info()
                .video
                .as_ref()
                .unwrap()
                .codec,
            VideoCodec::Hevc
        );
        // Sound: PCM plays, Speex is named; Opus and FLAC say their format.
        let sound = |tag: &[u8]| film(&[&av1], tag).unwrap().info().audio.clone().unwrap();
        let pcm = sound(&[0x3E, 1, 2, 3, 4]);
        assert_eq!(
            (pcm.codec, pcm.pcm_format),
            (AudioCodec::Pcm, Some(PcmFormat::S16Le))
        );
        assert_eq!(sound(&[0xB2, 1]).codec, AudioCodec::Unknown("speex".into()));
        let head = [
            &[0x90][..],
            b"Opus",
            b"OpusHead",
            &[1, 6, 0, 0, 0x80, 0xBB, 0, 0],
        ]
        .concat();
        let opus = sound(&head);
        assert_eq!(
            (opus.codec, opus.sample_rate, opus.channels),
            (AudioCodec::Opus, 48_000, 6)
        );
        let info = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x17, 0x70, 0x02, 0xF0];
        let flac = [
            &[0x90][..],
            b"fLaC",
            b"fLaC",
            &[0x80, 0, 0, 34],
            &info,
            &[0; 20],
        ]
        .concat();
        let flac = sound(&flac);
        assert_eq!(
            (flac.codec, flac.sample_rate, flac.channels),
            (AudioCodec::Flac, 96_000, 2)
        );
    }

    /// Regression: a seek beyond what had been read went through all of the
    /// file up to there.
    #[test]
    fn a_far_seek_reads_little() {
        let flv = film(0, 600, 20_000);
        let len = flv.len() as u64;
        assert!(len > 45 << 20);
        let (reader, read) = crate::demux::test_util::counting_reader(flv);
        let mut d = FlvDemuxer::open_reader(Box::new(reader)).unwrap();
        assert_eq!(d.info().duration_secs, 599.75);
        let mut before = read.load(std::sync::atomic::Ordering::SeqCst);
        for to in [540.6, 60.3, 599.9, 300.0, 541.0] {
            d.seek(to).unwrap();
            let p = d.next_packet().unwrap().unwrap();
            assert!(p.is_keyframe && p.kind == TrackKind::Video, "{to}");
            assert_eq!(p.dts_secs, f64::from(to as f32).floor(), "{to}");
            let now = read.load(std::sync::atomic::Ordering::SeqCst);
            assert!(now - before < 8 << 20, "{to}: {} MiB", (now - before) >> 20);
            before = now;
        }
        // The same for sound alone.
        let mut flv = Vec::new();
        push_header(&mut flv, FLAG_AUDIO);
        push_tag(&mut flv, TAG_AUDIO, 0, &build_aac_seq_header(&[0x11, 0x90]));
        for i in 0..2400 {
            push_tag(
                &mut flv,
                TAG_AUDIO,
                i * 250,
                &build_aac_packet(&[7; 10_000]),
            );
        }
        let (reader, read) = crate::demux::test_util::counting_reader(flv);
        let mut d = FlvDemuxer::open_reader(Box::new(reader)).unwrap();
        let before = read.load(std::sync::atomic::Ordering::SeqCst);
        for to in [500.0, 100.0, 300.0] {
            d.seek(to).unwrap();
            assert_eq!(d.next_packet().unwrap().unwrap().dts_secs, to);
        }
        let read = read.load(std::sync::atomic::Ordering::SeqCst) - before;
        assert!(read < 8 << 20, "{} MiB", read >> 20);
    }

    /// Regression: a copy of a live stream began at the hour it was made.
    #[test]
    fn times_count_from_the_first_picture() {
        let first = 10_800_000;
        let mut d = open(film(first, 60, 20_000));
        assert_eq!(d.info().duration_secs, 59.75);
        let p = d.next_packet().unwrap().unwrap();
        assert_eq!((p.dts_secs, p.pts_secs), (0.0, 0.0));
        d.seek(50.3).unwrap();
        assert_eq!(d.next_packet().unwrap().unwrap().dts_secs, 50.0);
        // Its table has the times of the tags, or counts from the start too.
        for from in [10_800.0, 0.0] {
            let whole = film(first, 60, 20_000);
            let places: Vec<f64> = whole
                .windows(12)
                .enumerate()
                .filter(|(_, w)| w[0] == TAG_VIDEO && w[8..] == [0, 0, 0, 0x17])
                .map(|(i, _)| i as f64)
                .skip(1)
                .collect();
            let times: Vec<f64> = (0..places.len()).map(|i| from + i as f64).collect();
            let empty = table(60.0, &times, &places);
            let shift = (TAG_HEADER_SIZE + empty.len() + PREV_TAG_SIZE) as f64;
            let places: Vec<f64> = places.iter().map(|p| p + shift).collect();
            let mut flv = Vec::new();
            push_header(&mut flv, FLAG_AUDIO | FLAG_VIDEO);
            push_tag(&mut flv, TAG_SCRIPT, 0, &table(60.0, &times, &places));
            flv.extend_from_slice(&whole[13..]);
            let mut d = open(flv);
            assert_eq!(d.keyframes.len(), 60);
            d.seek(50.3).unwrap();
            assert_eq!(d.next_packet().unwrap().unwrap().dts_secs, 50.0, "{from}");
        }
    }
}
