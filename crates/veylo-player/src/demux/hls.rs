//! HLS (HTTP Live Streaming, `#EXTM3U`) demuxer over MPEG-TS, fragmented
//! MP4 (CMAF) or packed audio segments.
//!
//! [`HlsDemuxer`] reads a playlist from an `http(s)://` URL
//! ([`HlsDemuxer::open_url`]) or a local `.m3u8` file
//! ([`HlsDemuxer::open_file`]):
//!
//! - A master playlist (`#EXT-X-STREAM-INF`) starts on the highest-bandwidth
//!   variant whose `CODECS` are H.264/HEVC/AV1/VP9 (or unspecified).
//!   Dolby Vision variants (`dvh1`/`dvhe`, `dav1`, `dva1`/`dvav`, or a DV
//!   entry in `SUPPLEMENTAL-CODECS`) play through their base layer; the
//!   profile they name fills in the video track's when the segments carry
//!   none (an fMP4 init segment's `dvcC`/`dvvC` wins).
//! - Separate audio: when the variant's `AUDIO` group has
//!   `#EXT-X-MEDIA:TYPE=AUDIO` renditions with their own `URI`, every
//!   rendition of the group is an audio track (`LANGUAGE`, `NAME`, `DEFAULT`;
//!   track ids `0x10000 + index`). The default one's playlist plays alongside
//!   the variant, packets interleaved by decode time; seeks line it up with
//!   the video keyframe, and [`Demuxer::select_audio_track`] switches
//!   renditions at the current audio position. A rendition without `URI`
//!   plays the variant's muxed audio.
//! - Adaptive bitrate: the playable variants of the same `AUDIO` group form
//!   a ladder. At each variant segment boundary the throughput average
//!   (EMA of segment bytes / download time) moves playback down when it is
//!   below 1.15x the variant's `BANDWIDTH` (or a download was retried or
//!   slower than real time), and up only after two boundaries in a row with
//!   room for 1.6x a higher rung. Only variants with the video codec the
//!   decoder runs are candidates (without `CODECS`, the first segment
//!   tells); the switch lands on the next segment by time (VOD) or sequence
//!   number (live), on the same timeline, or on the one after when the next
//!   is downloaded already. fMP4 variants get their parameter sets in-band
//!   so the decoder keeps going.
//! - A media playlist lists segments (`#EXTINF`, `#EXT-X-BYTERANGE`,
//!   `#EXT-X-DISCONTINUITY`, `#EXT-X-MEDIA-SEQUENCE`, `#EXT-X-MAP`). Each
//!   segment is fetched whole and demuxed from memory: MPEG-TS with
//!   [`TsDemuxer`], fMP4 / CMAF segments (those under an `#EXT-X-MAP` init
//!   section, fetched once and cached) with [`Mp4Demuxer::open_segment`],
//!   bare AAC or MP3 frames (YouTube's audio renditions) with [`PackedAudio`].
//! - Timestamps stay continuous across segments: one [`TsClock`] is handed
//!   from segment to segment (fMP4 segments carry absolute `tfdt` times and
//!   share one offset per run), and each discontinuity run is anchored at
//!   its playlist time.
//! - VOD (`#EXT-X-ENDLIST`) reports the summed `#EXTINF` duration and seeks
//!   by jumping straight to the segment holding the target. Live playlists
//!   are reloaded when the known segments run out.
//! - While segment `i` plays, one background `veylo-hls-prefetch` thread
//!   downloads segment `i + 1`, so segment boundaries do not wait on the
//!   network. A seek to another segment discards (and cancels) that prefetch.
//! - `#EXT-X-KEY:METHOD=AES-128` segments (MPEG-TS and fMP4, and `#EXT-X-MAP`
//!   init sections under a key) are decrypted with AES-128-CBC and PKCS#7
//!   unpadding (pure Rust, [`aes128`]). The `IV` attribute or the media
//!   sequence number is the IV; each key URI is fetched once, with the
//!   configured headers. `METHOD=NONE` ends encryption. SAMPLE-AES and DRM
//!   key formats are rejected with a clear error.
//!
//! Privacy: playlist, segment and key URLs (paths, queries, tokens), header
//! values and key bytes are never logged or put into errors; only the host is.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use url::Url;

use super::mp4::Mp4Demuxer;
use super::packed::PackedAudio;
use super::ts::{TsClock, TsDemuxer};
use crate::io::net::HttpGetter;
use crate::io::CancelToken;
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PlayerError, Result, TrackKind,
    VideoCodec, VideoTrackInfo,
};

#[path = "aes128.rs"]
mod aes128;

/// Largest playlist accepted.
const MAX_PLAYLIST_BYTES: u64 = 16 << 20;
/// Largest segment accepted (a 10 s segment at 200 Mb/s is 250 MB).
const MAX_SEGMENT_BYTES: u64 = 256 << 20;
/// Largest fMP4 init section (`#EXT-X-MAP`) accepted.
const MAX_INIT_BYTES: u64 = 16 << 20;
/// Segments from the end of a live playlist where playback starts.
const LIVE_START_SEGMENTS: usize = 3;
/// Longest `#EXT-X-TARGETDURATION` accepted, in seconds: real streams use a few seconds; a
/// day is far past any of them and still a wait a `Duration` can hold.
const MAX_TARGET_DURATION: f64 = 86_400.0;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

// ---------------------------------------------------------------------------
// Locations
// ---------------------------------------------------------------------------

/// Where a playlist or segment lives. `Debug` never shows URL paths or queries.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Location {
    Url(Url),
    Path(PathBuf),
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Url(u) => write!(f, "Url({})", host_label(u)),
            Location::Path(p) => write!(f, "Path({})", p.display()),
        }
    }
}

impl Location {
    /// Resolves a playlist URI against this location.
    pub fn resolve(&self, reference: &str) -> Result<Location> {
        let r = reference.trim();
        let has_scheme = r.split_once(':').is_some_and(|(s, _)| {
            s.len() > 1
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        });
        if has_scheme {
            let u = Url::parse(r).map_err(|_| err("invalid URI in HLS playlist"))?;
            return match u.scheme() {
                "http" | "https" => Ok(Location::Url(u)),
                // A remote playlist must not read local files.
                "file" if matches!(self, Location::Url(_)) => {
                    Err(err("remote HLS playlist cannot reference a file:// URI"))
                }
                "file" => u
                    .to_file_path()
                    .map(Location::Path)
                    .map_err(|_| err("invalid file:// URI in HLS playlist")),
                s => Err(err(format!("unsupported URI scheme {s:?} in HLS playlist"))),
            };
        }
        match self {
            Location::Url(base) => base
                .join(r)
                .map(Location::Url)
                .map_err(|_| err("invalid relative URI in HLS playlist")),
            Location::Path(p) => {
                let rp = Path::new(r);
                Ok(Location::Path(if rp.is_absolute() {
                    rp.to_path_buf()
                } else {
                    p.parent().unwrap_or_else(|| Path::new("")).join(rp)
                }))
            }
        }
    }

    /// Text safe for logs and errors: the host, or "local file".
    pub fn label(&self) -> String {
        match self {
            Location::Url(u) => host_label(u),
            Location::Path(_) => "local file".to_string(),
        }
    }
}

/// `host[:port]` of a URL: the only part of it we ever log.
fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("unknown-host");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Playlists
// ---------------------------------------------------------------------------

/// One `#EXT-X-STREAM-INF` entry of a master playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub location: Location,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    /// `CODECS` attribute as written (may be empty).
    pub codecs: String,
    /// `SUPPLEMENTAL-CODECS` attribute as written (may be empty): Dolby
    /// Vision on a backward-compatible base layer, e.g. `dvh1.08.07/db4h`.
    pub supplemental_codecs: String,
    /// `AUDIO` group ID, when the variant names one.
    pub audio_group: Option<String>,
    /// The `#EXT-X-MEDIA:TYPE=AUDIO` renditions of that group.
    pub audio_renditions: Vec<Rendition>,
}

/// One `#EXT-X-MEDIA:TYPE=AUDIO` rendition.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendition {
    pub group_id: String,
    pub name: String,
    pub language: String,
    pub default: bool,
    pub autoselect: bool,
    /// Channel count from `CHANNELS` (`"6"`, `"16/JOC"` -> 16), when given.
    pub channels: Option<u16>,
    /// Its own media playlist; `None` when the audio is muxed into the
    /// variant streams.
    pub location: Option<Location>,
}

impl Variant {
    /// True when the variant is H.264/HEVC/AV1/VP9 (Dolby Vision on one
    /// of them included), or does not say.
    pub fn is_playable(&self) -> bool {
        self.codecs.trim().is_empty() || self.video_codec().is_some()
    }

    /// Dolby Vision profile named by `CODECS` (a DV sample entry such as
    /// `dvh1.05.06`) or else by `SUPPLEMENTAL-CODECS` (`dvh1.08.07/db4h`
    /// on an `hvc1` base layer).
    pub fn dolby_vision_profile(&self) -> Option<u8> {
        let dv = |list: &str| {
            list.split(',')
                .find_map(|c| super::dovi_codec(c).and_then(|(_, p)| p))
        };
        dv(&self.codecs).or_else(|| dv(&self.supplemental_codecs))
    }

    /// True when the variant's audio only exists as separate renditions
    /// (every rendition of its `AUDIO` group has its own `URI`).
    pub fn needs_external_audio(&self) -> bool {
        !self.audio_renditions.is_empty()
            && self.audio_renditions.iter().all(|r| r.location.is_some())
    }

    /// True when some rendition of its `AUDIO` group has its own playlist.
    pub fn has_separate_audio(&self) -> bool {
        self.audio_renditions.iter().any(|r| r.location.is_some())
    }

    /// The video codec its `CODECS` names; `None` when it names none we play.
    pub fn video_codec(&self) -> Option<VideoCodec> {
        self.codecs.split(',').find_map(|c| {
            let c = c.trim().to_ascii_lowercase();
            if c.starts_with("avc1") || c.starts_with("avc3") {
                Some(VideoCodec::H264)
            } else if c.starts_with("hvc1") || c.starts_with("hev1") {
                Some(VideoCodec::Hevc)
            } else if c.starts_with("av01") {
                Some(VideoCodec::Av1)
            } else if c.starts_with("vp09") {
                Some(VideoCodec::Vp9)
            } else {
                super::dovi_codec(&c).map(|(codec, _)| codec)
            }
        })
    }
}

/// `#EXT-X-BYTERANGE` sub-range of a segment resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

/// `#EXT-X-KEY:METHOD=AES-128` decryption of a segment or init section.
#[derive(Clone, PartialEq, Eq)]
pub struct SegmentKey {
    /// Where the 16-byte key is fetched from; never logged.
    pub uri: Location,
    /// The explicit `IV`, or the media sequence number (RFC 8216 §5.2).
    pub iv: [u8; 16],
}

impl fmt::Debug for SegmentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SegmentKey(AES-128, {:?})", self.uri)
    }
}

/// `#EXT-X-MAP` media initialization section of fMP4 segments.
#[derive(Debug, Clone, PartialEq)]
pub struct InitSection {
    pub location: Location,
    pub byte_range: Option<ByteRange>,
    /// AES-128 key in effect where the `#EXT-X-MAP` tag appears.
    pub key: Option<SegmentKey>,
}

/// One media segment.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub location: Location,
    /// `#EXTINF` duration.
    pub duration: f64,
    /// Playlist time of the segment start (sum of earlier durations).
    pub start: f64,
    /// Media sequence number.
    pub sequence: u64,
    /// Discontinuity sequence number.
    pub discontinuity: u64,
    pub byte_range: Option<ByteRange>,
    /// Init section of an fMP4 segment (`None`: MPEG-TS). Shared by every
    /// segment the `#EXT-X-MAP` covers.
    pub init: Option<Arc<InitSection>>,
    /// AES-128 decryption, when an `#EXT-X-KEY` applies (shared by the
    /// segments of a key with an explicit IV).
    pub key: Option<Arc<SegmentKey>>,
}

/// A media playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    pub target_duration: f64,
    pub media_sequence: u64,
    pub segments: Vec<Segment>,
    /// `#EXT-X-ENDLIST` (or `#EXT-X-PLAYLIST-TYPE:VOD`): the list is final.
    pub ended: bool,
}

impl MediaPlaylist {
    /// Sum of segment durations.
    pub fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.duration).sum()
    }

    /// Index of the segment holding `time_secs` (clamped to the list).
    pub fn segment_at(&self, time_secs: f64) -> usize {
        self.segments
            .iter()
            .rposition(|s| s.start <= time_secs + 1e-6)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master(Vec<Variant>),
    Media(MediaPlaylist),
}

/// Parses an attribute list: `KEY=VALUE,KEY="quoted, value"`.
pub(crate) fn parse_attributes(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim().to_ascii_uppercase();
        rest = &rest[eq + 1..];
        let value;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            value = r[..end].to_string();
            rest = r.get(end + 1..).unwrap_or("");
            rest = rest.trim_start();
            rest = rest.strip_prefix(',').unwrap_or(rest);
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_string();
            rest = rest.get(end + 1..).unwrap_or("");
        }
        out.push((key, value));
        rest = rest.trim_start();
    }
    out
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// The encryption an `#EXT-X-KEY` tag sets up.
enum KeyTag {
    None,
    Aes128 { uri: Location, iv: Option<[u8; 16]> },
}

/// Parses an `IV=0x...` attribute (up to 32 hex digits, big-endian).
fn parse_iv(s: &str) -> Result<[u8; 16]> {
    let hex = s
        .trim()
        .strip_prefix("0x")
        .or_else(|| s.trim().strip_prefix("0X"))
        .ok_or_else(|| err("invalid #EXT-X-KEY IV"))?;
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(err("invalid #EXT-X-KEY IV"));
    }
    let v = u128::from_str_radix(hex, 16).map_err(|_| err("invalid #EXT-X-KEY IV"))?;
    Ok(v.to_be_bytes())
}

/// The IV of a segment without an explicit one: its media sequence number
/// as a 128-bit big-endian integer (RFC 8216 §5.2).
fn sequence_iv(sequence: u64) -> [u8; 16] {
    u128::from(sequence).to_be_bytes()
}

/// Interprets `#EXT-X-KEY` attributes: `METHOD=NONE` or AES-128 with the
/// `identity` key format; SAMPLE-AES and DRM key systems are rejected.
fn parse_key(attrs: &[(String, String)], base: &Location) -> Result<KeyTag> {
    let method = attr(attrs, "METHOD").unwrap_or("NONE");
    if method.eq_ignore_ascii_case("NONE") {
        return Ok(KeyTag::None);
    }
    let identity = attr(attrs, "KEYFORMAT").is_none_or(|f| f.eq_ignore_ascii_case("identity"));
    if !method.eq_ignore_ascii_case("AES-128") || !identity {
        return Err(err(
            "SAMPLE-AES / DRM-encrypted HLS streams are not supported",
        ));
    }
    let uri = attr(attrs, "URI").ok_or_else(|| err("#EXT-X-KEY AES-128 without URI"))?;
    Ok(KeyTag::Aes128 {
        uri: base.resolve(uri)?,
        iv: attr(attrs, "IV").map(parse_iv).transpose()?,
    })
}

/// `#EXT-X-SESSION-KEY` only previews keys: AES-128 and NONE pass,
/// anything else means the stream needs DRM.
fn check_session_key(attrs: &[(String, String)], base: &Location) -> Result<()> {
    parse_key(attrs, base).map(|_| ())
}

/// Parses a master or media playlist; URIs are resolved against `base`.
pub fn parse_playlist(text: &str, base: &Location) -> Result<Playlist> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if !lines.next().is_some_and(|l| l.starts_with("#EXTM3U")) {
        return Err(err("not an HLS playlist (missing #EXTM3U)"));
    }
    let mut variants = Vec::new();
    let mut pending_variant: Option<Vec<(String, String)>> = None;
    let mut segments = Vec::new();
    let mut target_duration = 0.0f64;
    let mut media_sequence = 0u64;
    let mut discontinuity = 0u64;
    let mut ended = false;
    let mut duration: Option<f64> = None;
    let mut range: Option<(u64, Option<u64>)> = None;
    let mut pending_disc = false;
    // End of the previous segment's byte range, for `len` without `@offset`.
    let mut prev_range_end: Option<(Location, u64)> = None;
    let mut start = 0.0f64;
    let mut init: Option<Arc<InitSection>> = None;
    let mut renditions: Vec<Rendition> = Vec::new();
    // The AES-128 key in effect: (key URI, explicit IV).
    let mut key: Option<(Location, Option<[u8; 16]>)> = None;
    // The key as the segments share it (explicit IV only: an implicit IV
    // is the sequence number, which differs per segment).
    let mut key_shared: Option<Arc<SegmentKey>> = None;

    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending_variant = Some(parse_attributes(rest));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            // Checked like `#EXTINF`: "inf", "nan" and "1e30" parse as numbers, and the live
            // reload turns this into a wait (`Duration::from_secs_f64` panics on them) and a
            // segment without its own duration takes it.
            target_duration = rest
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite() && (0.0..=MAX_TARGET_DURATION).contains(d))
                .ok_or_else(|| err("invalid #EXT-X-TARGETDURATION"))?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = rest
                .trim()
                .parse()
                .map_err(|_| err("invalid #EXT-X-MEDIA-SEQUENCE"))?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
            discontinuity = rest
                .trim()
                .parse()
                .map_err(|_| err("invalid #EXT-X-DISCONTINUITY-SEQUENCE"))?;
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let d = rest.split(',').next().unwrap_or("").trim();
            duration = Some(
                d.parse::<f64>()
                    .ok()
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .ok_or_else(|| err("invalid #EXTINF duration"))?,
            );
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            let (len, off) = match rest.trim().split_once('@') {
                Some((l, o)) => (l, Some(o)),
                None => (rest.trim(), None),
            };
            let len = len
                .trim()
                .parse()
                .map_err(|_| err("invalid #EXT-X-BYTERANGE"))?;
            let off = off
                .map(|o| {
                    o.trim()
                        .parse()
                        .map_err(|_| err("invalid #EXT-X-BYTERANGE"))
                })
                .transpose()?;
            range = Some((len, off));
        } else if line == "#EXT-X-DISCONTINUITY" {
            pending_disc = true;
        } else if line == "#EXT-X-ENDLIST" {
            ended = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-PLAYLIST-TYPE:") {
            if rest.trim().eq_ignore_ascii_case("VOD") {
                ended = true;
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            key = match parse_key(&parse_attributes(rest), base)? {
                KeyTag::None => None,
                KeyTag::Aes128 { uri, iv } => Some((uri, iv)),
            };
            key_shared = key.as_ref().and_then(|(uri, iv)| {
                iv.map(|iv| {
                    Arc::new(SegmentKey {
                        uri: uri.clone(),
                        iv,
                    })
                })
            });
        } else if let Some(rest) = line.strip_prefix("#EXT-X-SESSION-KEY:") {
            check_session_key(&parse_attributes(rest), base)?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attributes(rest);
            let uri = attr(&attrs, "URI").ok_or_else(|| err("#EXT-X-MAP without URI"))?;
            let byte_range = attr(&attrs, "BYTERANGE")
                .map(|r| {
                    let (len, off) = r.split_once('@').unwrap_or((r, "0"));
                    let range = ByteRange {
                        length: len.trim().parse().ok()?,
                        offset: off.trim().parse().ok()?,
                    };
                    range.offset.checked_add(range.length)?;
                    Some(range)
                })
                .map(|r| r.ok_or_else(|| err("invalid #EXT-X-MAP BYTERANGE")))
                .transpose()?;
            // Without an IV the init section uses the sequence number of
            // the segment that follows it.
            let next_sequence = media_sequence
                .checked_add(segments.len() as u64)
                .ok_or_else(|| err("invalid #EXT-X-MEDIA-SEQUENCE"))?;
            init = Some(Arc::new(InitSection {
                location: base.resolve(uri)?,
                byte_range,
                key: key.as_ref().map(|(uri, iv)| SegmentKey {
                    uri: uri.clone(),
                    iv: iv.unwrap_or_else(|| sequence_iv(next_sequence)),
                }),
            }));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attributes(rest);
            if attr(&attrs, "TYPE").is_some_and(|t| t.eq_ignore_ascii_case("AUDIO")) {
                renditions.push(Rendition {
                    group_id: attr(&attrs, "GROUP-ID").unwrap_or("").to_string(),
                    name: attr(&attrs, "NAME").unwrap_or("").to_string(),
                    language: attr(&attrs, "LANGUAGE").unwrap_or("").to_string(),
                    default: attr(&attrs, "DEFAULT").is_some_and(|d| d.eq_ignore_ascii_case("YES")),
                    autoselect: attr(&attrs, "AUTOSELECT")
                        .is_some_and(|d| d.eq_ignore_ascii_case("YES")),
                    channels: attr(&attrs, "CHANNELS").and_then(|c| {
                        let digits: String =
                            c.trim().chars().take_while(char::is_ascii_digit).collect();
                        digits.parse().ok().filter(|&n: &u16| n > 0)
                    }),
                    location: attr(&attrs, "URI").map(|u| base.resolve(u)).transpose()?,
                });
            }
        } else if line.starts_with('#') {
            // Comments and tags we do not need (#EXT-X-VERSION, ...).
        } else if let Some(attrs) = pending_variant.take() {
            variants.push(Variant {
                location: base.resolve(line)?,
                bandwidth: attr(&attrs, "BANDWIDTH")
                    .and_then(|b| b.parse().ok())
                    .unwrap_or(0),
                resolution: attr(&attrs, "RESOLUTION").and_then(|r| {
                    let (w, h) = r.split_once(['x', 'X'])?;
                    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                }),
                codecs: attr(&attrs, "CODECS").unwrap_or("").to_string(),
                supplemental_codecs: attr(&attrs, "SUPPLEMENTAL-CODECS")
                    .unwrap_or("")
                    .to_string(),
                audio_group: attr(&attrs, "AUDIO").map(str::to_string),
                audio_renditions: Vec::new(),
            });
        } else {
            let location = base.resolve(line)?;
            if pending_disc {
                discontinuity += 1;
                pending_disc = false;
            }
            let byte_range = match range.take() {
                Some((length, off)) => {
                    let offset = match off {
                        Some(o) => o,
                        None => match &prev_range_end {
                            Some((loc, end)) if *loc == location => *end,
                            _ => 0,
                        },
                    };
                    let end = offset
                        .checked_add(length)
                        .ok_or_else(|| err("invalid #EXT-X-BYTERANGE"))?;
                    prev_range_end = Some((location.clone(), end));
                    Some(ByteRange { offset, length })
                }
                None => {
                    prev_range_end = None;
                    None
                }
            };
            let d = duration.take().unwrap_or(target_duration);
            let sequence = media_sequence
                .checked_add(segments.len() as u64)
                .ok_or_else(|| err("invalid #EXT-X-MEDIA-SEQUENCE"))?;
            segments.push(Segment {
                location,
                duration: d,
                start,
                sequence,
                discontinuity,
                byte_range,
                init: init.clone(),
                key: match (&key, &key_shared) {
                    (Some(_), Some(shared)) => Some(Arc::clone(shared)),
                    (Some((uri, _)), None) => Some(Arc::new(SegmentKey {
                        uri: uri.clone(),
                        iv: sequence_iv(sequence),
                    })),
                    (None, _) => None,
                },
            });
            start += d;
        }
    }
    if !variants.is_empty() {
        // #EXT-X-MEDIA may follow the variants that use it.
        for v in &mut variants {
            if let Some(group) = &v.audio_group {
                v.audio_renditions = renditions
                    .iter()
                    .filter(|r| &r.group_id == group)
                    .cloned()
                    .collect();
            }
        }
        return Ok(Playlist::Master(variants));
    }
    Ok(Playlist::Media(MediaPlaylist {
        target_duration,
        media_sequence,
        segments,
        ended,
    }))
}

/// The highest-bandwidth playable variant (its audio may be muxed in or
/// come from separate renditions); else the best of any.
pub fn select_variant(variants: &[Variant]) -> Option<&Variant> {
    // `max_by_key` keeps the last maximum; prefer the first listed.
    let best = |ok: &dyn Fn(&Variant) -> bool| {
        variants
            .iter()
            .filter(|v| ok(v))
            .rev()
            .max_by_key(|v| v.bandwidth)
    };
    best(&|v| v.is_playable()).or_else(|| best(&|_| true))
}

/// The ABR ladder around `chosen`: playable variants of the same `AUDIO`
/// group, by ascending bandwidth, and the index of `chosen` in it.
pub fn abr_ladder(variants: &[Variant], chosen: &Variant) -> (Vec<Variant>, usize) {
    let mut ladder: Vec<Variant> = variants
        .iter()
        .filter(|v| v.is_playable() && v.audio_group == chosen.audio_group)
        .cloned()
        .collect();
    if !ladder.contains(chosen) {
        ladder.push(chosen.clone());
    }
    ladder.sort_by_key(|v| v.bandwidth);
    let at = ladder.iter().position(|v| v == chosen).unwrap_or(0);
    (ladder, at)
}

// ---------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------

/// Message of the error a cancelled fetch ends with.
const CANCELLED: &str = "cancelled";

/// Loads playlists and segments from HTTP(S) (see [`HttpGetter`]: headers
/// scoped to the presentation's origin, retries, cancellation) or local
/// files.
struct Fetcher {
    http: HttpGetter,
    /// Run HTTP fetches on a helper thread (the demuxer's own thread), so a
    /// cancel does not wait for a stalled read.
    interruptible: bool,
    /// Retries the last HTTP fetch needed (a slow-network hint for ABR).
    last_retries: u32,
}

impl Fetcher {
    fn new(headers: &[(String, String)], cancel: Option<CancelToken>) -> Self {
        Self {
            http: HttpGetter::new(headers, Duration::from_secs(30), cancel),
            interruptible: true,
            last_retries: 0,
        }
    }

    /// A fetcher with the same headers and settings (and the same pooled
    /// HTTP client, once built) for a background thread.
    fn worker_copy(&self) -> Self {
        Self {
            http: self.http.clone(),
            interruptible: false,
            last_retries: 0,
        }
    }

    fn cancel(&self) -> Option<&CancelToken> {
        self.http.cancel_token()
    }

    fn cancelled(&self) -> bool {
        self.http.cancelled()
    }

    /// Sleeps for `wait`; false when this job or the presentation was
    /// cancelled meanwhile.
    fn sleep(&self, wait: Duration, job: Option<&AtomicBool>) -> bool {
        self.http.sleep(wait, job)
    }

    /// Fetches a whole resource or one byte range of it. Setting `cancel`
    /// makes an HTTP fetch give up between retries and body chunks.
    fn fetch(
        &mut self,
        loc: &Location,
        range: Option<ByteRange>,
        what: &str,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        self.fetch_at(loc, range, what, limit, cancel)
            .map(|(bytes, _)| bytes)
    }

    /// [`Self::fetch`], also returning where the resource was found (the
    /// final URL after redirects), for resolving relative URIs in it.
    fn fetch_at(
        &mut self,
        loc: &Location,
        range: Option<ByteRange>,
        what: &str,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<u8>, Location)> {
        self.last_retries = 0;
        match loc {
            Location::Path(p) => {
                let mut f = std::fs::File::open(p)?;
                let bytes = match range {
                    Some(r) => {
                        f.seek(SeekFrom::Start(r.offset))?;
                        let mut buf = vec![0u8; usize::try_from(r.length.min(limit)).unwrap_or(0)];
                        f.read_exact(&mut buf)?;
                        buf
                    }
                    None => {
                        let mut buf = Vec::new();
                        f.take(limit).read_to_end(&mut buf)?;
                        buf
                    }
                };
                Ok((bytes, loc.clone()))
            }
            Location::Url(url) => {
                let range = range.map(|r| (r.offset, r.length));
                let what = format!("HLS {what}");
                let (bytes, final_url) = if self.interruptible {
                    self.http.get_interruptible(url, range, limit, &what)?
                } else {
                    self.http.get(url, range, limit, &what, cancel)?
                };
                self.last_retries = self.http.last_retries;
                Ok((bytes, Location::Url(final_url)))
            }
        }
    }

    /// Fetches and parses a playlist; relative URIs in it resolve against
    /// where it was found (the final URL after redirects).
    fn load_playlist(
        &mut self,
        loc: &Location,
        what: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Playlist> {
        let (text, base) = self.fetch_text(loc, what, cancel)?;
        parse_playlist(&text, &base)
    }

    fn fetch_text(
        &mut self,
        loc: &Location,
        what: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<(String, Location)> {
        let (bytes, base) = self.fetch_at(loc, None, what, MAX_PLAYLIST_BYTES, cancel)?;
        let text =
            String::from_utf8(bytes).map_err(|_| err(format!("HLS {what} is not UTF-8 text")))?;
        Ok((text, base))
    }
}

// ---------------------------------------------------------------------------
// Prefetch
// ---------------------------------------------------------------------------

/// Work on its own thread (a key or an init section fetched while the
/// segment downloads, a quality change being prepared), waited for until the
/// presentation is cancelled.
struct BackgroundFetch<T> {
    rx: std::sync::mpsc::Receiver<Result<T>>,
    what: &'static str,
}

impl BackgroundFetch<Vec<u8>> {
    fn start(
        mut fetcher: Fetcher,
        loc: Location,
        range: Option<ByteRange>,
        what: &'static str,
        limit: u64,
    ) -> Self {
        Self::run(what, move || fetcher.fetch(&loc, range, what, limit, None))
    }
}

impl<T: Send + 'static> BackgroundFetch<T> {
    fn run(what: &'static str, work: impl FnOnce() -> Result<T> + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let job = move || {
            let _ = tx.send(work());
        };
        if let Err(e) = std::thread::Builder::new()
            .name("veylo-hls-fetch".into())
            .spawn(job)
        {
            log::warn!("hls: no download thread ({e})");
        }
        Self { rx, what }
    }

    fn wait(&self, cancel: Option<&CancelToken>) -> Result<T> {
        loop {
            match self.rx.recv_timeout(crate::io::net::POLL) {
                Ok(r) => return r,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if crate::io::net::is_cancelled(cancel) {
                        return Err(PlayerError::Network(format!(
                            "HLS {}: {CANCELLED}",
                            self.what
                        )));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(err(format!("HLS {} download thread failed", self.what)));
                }
            }
        }
    }
}

/// A downloaded segment and how long the download took.
struct Fetched {
    /// The segment (already decrypted when `decrypted`).
    bytes: Vec<u8>,
    /// Bytes on the wire (what ABR measures).
    wire_bytes: usize,
    /// The prefetch thread already applied the segment's AES-128 key.
    decrypted: bool,
    secs: f64,
    retries: u32,
}

/// One segment download for the prefetch thread.
struct PrefetchJob {
    index: usize,
    sequence: u64,
    location: Location,
    range: Option<ByteRange>,
    /// Key and IV to decrypt the download with on the prefetch thread.
    decrypt: Option<([u8; 16], [u8; 16])>,
    /// Set when the job is discarded, so its download stops early.
    cancel: Arc<AtomicBool>,
}

/// The single prefetch slot.
enum Slot {
    Idle,
    /// Waiting for the thread to pick it up.
    Queued(PrefetchJob),
    /// Being downloaded.
    Fetching {
        index: usize,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    },
    /// Downloaded (or failed), waiting for `load_segment`.
    Ready {
        index: usize,
        sequence: u64,
        result: Result<Fetched>,
    },
}

impl Slot {
    /// Drops the slot's job, stopping its download if one is running.
    fn discard(&mut self) {
        match std::mem::replace(self, Slot::Idle) {
            Slot::Queued(job) => job.cancel.store(true, Ordering::Release),
            Slot::Fetching { cancel, .. } => cancel.store(true, Ordering::Release),
            Slot::Idle | Slot::Ready { .. } => {}
        }
    }
}

struct PrefetchState {
    slot: Slot,
    shutdown: bool,
    /// The thread left its loop.
    exited: bool,
}

/// Longest a dropped prefetcher waits for its thread; one stuck in a
/// stalled read is left to finish alone (it only holds its own state).
const PREFETCH_JOIN_WAIT: Duration = Duration::from_millis(500);

/// Marks the prefetch thread as gone, however it leaves.
struct PrefetchExit<'a>(&'a PrefetchShared);

impl Drop for PrefetchExit<'_> {
    fn drop(&mut self) {
        self.0.lock().exited = true;
        self.0.cond.notify_all();
    }
}

struct PrefetchShared {
    state: Mutex<PrefetchState>,
    cond: Condvar,
}

impl PrefetchShared {
    fn lock(&self) -> MutexGuard<'_, PrefetchState> {
        // A panic while holding the lock cannot leave the slot half-written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A reusable background thread that downloads one segment ahead.
struct Prefetcher {
    shared: Arc<PrefetchShared>,
    thread: Option<JoinHandle<()>>,
    /// The presentation's cancel token: waits for the thread give up on it.
    cancel: Option<CancelToken>,
}

impl Prefetcher {
    fn spawn(fetcher: Fetcher, label: String) -> std::io::Result<Self> {
        let shared = Arc::new(PrefetchShared {
            state: Mutex::new(PrefetchState {
                slot: Slot::Idle,
                shutdown: false,
                exited: false,
            }),
            cond: Condvar::new(),
        });
        let cancel = fetcher.cancel().cloned();
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("veylo-hls-prefetch".into())
            .spawn(move || Self::run(&worker, fetcher, &label))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            cancel,
        })
    }

    fn run(shared: &PrefetchShared, mut fetcher: Fetcher, label: &str) {
        let _exit = PrefetchExit(shared);
        loop {
            let job = {
                let mut st = shared.lock();
                loop {
                    if st.shutdown {
                        return;
                    }
                    if matches!(st.slot, Slot::Queued(_)) {
                        let Slot::Queued(job) = std::mem::replace(&mut st.slot, Slot::Idle) else {
                            unreachable!()
                        };
                        st.slot = Slot::Fetching {
                            index: job.index,
                            sequence: job.sequence,
                            cancel: Arc::clone(&job.cancel),
                        };
                        break job;
                    }
                    st = shared.cond.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            let what = format!("segment {}", job.sequence);
            let started = Instant::now();
            let result = fetcher
                .fetch(
                    &job.location,
                    job.range,
                    &what,
                    MAX_SEGMENT_BYTES,
                    Some(&job.cancel),
                )
                .and_then(|bytes| {
                    // The download's own time: decryption is not network.
                    let secs = started.elapsed().as_secs_f64();
                    let retries = fetcher.last_retries;
                    let wire_bytes = bytes.len();
                    match job.decrypt {
                        Some((secret, iv)) => aes128::cbc_decrypt(&secret, &iv, bytes)
                            .map(|bytes| Fetched {
                                bytes,
                                wire_bytes,
                                decrypted: true,
                                secs,
                                retries,
                            })
                            .map_err(|e| {
                                err(format!("HLS {what}: AES-128 decryption failed: {e}"))
                            }),
                        None => Ok(Fetched {
                            bytes,
                            wire_bytes,
                            decrypted: false,
                            secs,
                            retries,
                        }),
                    }
                });
            let mut st = shared.lock();
            let current = matches!(
                &st.slot,
                Slot::Fetching { cancel, .. } if Arc::ptr_eq(cancel, &job.cancel)
            );
            if current && !job.cancel.load(Ordering::Acquire) {
                if let Err(e) = &result {
                    // Errors name the host only, never the URL.
                    log::debug!("hls: prefetch of {what} from {label} failed: {e}");
                }
                st.slot = Slot::Ready {
                    index: job.index,
                    sequence: job.sequence,
                    result,
                };
            } else if current {
                st.slot = Slot::Idle;
            }
            drop(st);
            shared.cond.notify_all();
        }
    }

    /// Replaces whatever is in the slot with a download of `job`.
    fn request(&self, job: PrefetchJob) {
        let mut st = self.shared.lock();
        if st.shutdown {
            return;
        }
        let already = match &st.slot {
            Slot::Queued(j) => j.index == job.index && j.sequence == job.sequence,
            Slot::Fetching {
                index, sequence, ..
            }
            | Slot::Ready {
                index, sequence, ..
            } => *index == job.index && *sequence == job.sequence,
            Slot::Idle => false,
        };
        if already {
            return;
        }
        st.slot.discard();
        st.slot = Slot::Queued(job);
        drop(st);
        self.shared.cond.notify_all();
    }

    /// Whether segment `index` is downloaded.
    fn is_ready(&self, index: usize, sequence: u64) -> bool {
        matches!(
            &self.shared.lock().slot,
            Slot::Ready { index: i, sequence: q, result: Ok(_) } if *i == index && *q == sequence
        )
    }

    /// The prefetched bytes of segment `index`, waiting for a download of it
    /// that is under way. `None` (and the slot cleared) when the slot holds
    /// another segment or nothing.
    fn take(&self, index: usize, sequence: u64) -> Option<Result<Fetched>> {
        let mut st = self.shared.lock();
        loop {
            if st.shutdown {
                return None;
            }
            let wait = match &st.slot {
                Slot::Ready {
                    index: i,
                    sequence: q,
                    ..
                } if *i == index && *q == sequence => {
                    let Slot::Ready { result, .. } = std::mem::replace(&mut st.slot, Slot::Idle)
                    else {
                        unreachable!()
                    };
                    return Some(result);
                }
                Slot::Queued(j) => j.index == index && j.sequence == sequence,
                Slot::Fetching {
                    index: i,
                    sequence: q,
                    ..
                } => *i == index && *q == sequence,
                Slot::Idle | Slot::Ready { .. } => false,
            };
            if !wait || crate::io::net::is_cancelled(self.cancel.as_ref()) {
                st.slot.discard();
                return None;
            }
            st = self
                .shared
                .cond
                .wait_timeout(st, crate::io::net::POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The playlist dropped its first `k` segments: renumber the slot.
    fn shift(&self, k: usize) {
        let mut st = self.shared.lock();
        let gone = match &mut st.slot {
            Slot::Queued(PrefetchJob { index, .. })
            | Slot::Fetching { index, .. }
            | Slot::Ready { index, .. } => match index.checked_sub(k) {
                Some(i) => {
                    *index = i;
                    false
                }
                None => true,
            },
            Slot::Idle => false,
        };
        if gone {
            st.slot.discard();
        }
    }

    /// Drops the queued, running or finished download (the playlist it
    /// indexes was replaced).
    fn discard(&self) {
        let mut st = self.shared.lock();
        st.slot.discard();
        drop(st);
        self.shared.cond.notify_all();
    }

    /// Blocks until no download is queued or running.
    #[cfg(test)]
    fn wait_settled(&self) {
        let mut st = self.shared.lock();
        while matches!(st.slot, Slot::Queued(_) | Slot::Fetching { .. }) {
            st = self.shared.cond.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for Prefetcher {
    fn drop(&mut self) {
        let deadline = Instant::now() + PREFETCH_JOIN_WAIT;
        let mut st = self.shared.lock();
        st.shutdown = true;
        st.slot.discard();
        self.shared.cond.notify_all();
        // The discarded job's cancel flag stops its download between body
        // chunks; a read stalled on the socket is not waited out.
        while !st.exited {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self
                .shared
                .cond
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let exited = st.exited;
        drop(st);
        if let Some(t) = self.thread.take() {
            if exited {
                let _ = t.join();
            } else {
                log::debug!("hls: prefetch thread still in a read; detached");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Adaptive bitrate
// ---------------------------------------------------------------------------

/// Weight of the newest sample in the throughput average.
const ABR_EMA_ALPHA: f64 = 0.3;
/// Step down while throughput is below this multiple of the variant's bandwidth.
const ABR_DOWN_FACTOR: f64 = 1.15;
/// Step up only to variants whose bandwidth times this is below throughput...
const ABR_UP_FACTOR: f64 = 1.6;
/// ...for this many segment boundaries in a row.
const ABR_UP_STREAK: u32 = 2;

/// One rung of the ABR ladder as [`Abr::decide`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AbrChoice {
    bandwidth: u64,
    /// Same video codec as the running decoder (and not known to fail).
    compatible: bool,
}

/// Throughput estimate and switch decisions.
#[derive(Debug, Default)]
struct Abr {
    /// Exponential moving average of segment download throughput (bit/s).
    ema_bps: Option<f64>,
    /// Consecutive decisions that saw room to step up.
    up_streak: u32,
    /// Tests: a fixed throughput instead of the measured one.
    pinned_bps: Option<f64>,
}

impl Abr {
    /// Adds one download (`bytes` in `secs`) to the average.
    fn record(&mut self, bytes: usize, secs: f64) {
        let sample = bytes as f64 * 8.0 / secs.max(1e-3);
        self.ema_bps = Some(match self.ema_bps {
            Some(e) => ABR_EMA_ALPHA * sample + (1.0 - ABR_EMA_ALPHA) * e,
            None => sample,
        });
    }

    fn throughput(&self) -> Option<f64> {
        self.pinned_bps.or(self.ema_bps)
    }

    /// The ladder index to switch to at this segment boundary, if any.
    /// `choices` ascend by bandwidth; `slow` flags a download that needed
    /// retries or took longer than the segment plays.
    fn decide(&mut self, choices: &[AbrChoice], current: usize, slow: bool) -> Option<usize> {
        let ema = self.throughput()?;
        let cur = choices.get(current)?.bandwidth;
        let bw = |i: usize| choices[i].bandwidth;
        if slow || ema < ABR_DOWN_FACTOR * cur as f64 {
            self.up_streak = 0;
            let lower: Vec<usize> = (0..choices.len())
                .filter(|&i| choices[i].compatible && bw(i) < cur)
                .collect();
            // The best lower rung the throughput sustains, else the lowest.
            let fit = lower
                .iter()
                .copied()
                .filter(|&i| ABR_DOWN_FACTOR * bw(i) as f64 <= ema)
                .max_by_key(|&i| bw(i));
            return fit.or_else(|| lower.iter().copied().min_by_key(|&i| bw(i)));
        }
        let up = (0..choices.len())
            .filter(|&i| choices[i].compatible && bw(i) > cur && ema > ABR_UP_FACTOR * bw(i) as f64)
            .max_by_key(|&i| bw(i));
        match up {
            Some(i) => {
                self.up_streak += 1;
                if self.up_streak >= ABR_UP_STREAK {
                    self.up_streak = 0;
                    Some(i)
                } else {
                    None
                }
            }
            None => {
                self.up_streak = 0;
                None
            }
        }
    }
}

/// The place in the running stream where another variant takes over.
struct SwitchPoint {
    /// Playlist time and media sequence number of the segment there.
    start: f64,
    sequence: u64,
    /// The running stream is VOD.
    ended: bool,
    /// Whether its segments are fMP4, when known.
    fmp4: Option<bool>,
}

impl SwitchPoint {
    /// The segment of `pl` (another variant's playlist) that starts here,
    /// with a live playlist moved onto the running timeline; `None` when a
    /// live one does not list it.
    fn place(&self, pl: &mut MediaPlaylist) -> Result<Option<usize>> {
        if pl.segments.is_empty() {
            return Err(err("HLS variant playlist has no segments"));
        }
        let index = if self.ended {
            if !pl.ended {
                return Err(err("variant playlist is live while the stream is VOD"));
            }
            vod_index_at(pl, self.start)
        } else {
            let (i, matched) = rebase_live(pl, Some((self.sequence, self.start)));
            if !matched {
                return Ok(None);
            }
            i
        };
        let Some(seg) = pl.segments.get(index) else {
            return Err(err("variant playlist ends before the next segment"));
        };
        if self.fmp4.is_some_and(|f| f != seg.init.is_some()) {
            return Err(err("variant uses another segment container"));
        }
        Ok(Some(index))
    }
}

/// A segment downloaded with what it needs to open.
struct PreparedSegment {
    segment: Fetched,
    /// Its AES-128 key (URI, bytes), when not known yet.
    key: Option<(Location, Vec<u8>)>,
    /// Its init section as downloaded.
    init: Option<Vec<u8>>,
}

/// Another variant, ready to take over.
struct PreparedVariant {
    playlist: MediaPlaylist,
    index: usize,
    segment: PreparedSegment,
}

/// A quality change prepared in the background while the active variant
/// plays its last segment. Dropping it stops the downloads.
struct PendingSwitch {
    /// Ladder rung to change to.
    to: usize,
    /// Media sequence number (of the active variant) of the first segment
    /// the new one plays.
    sequence: u64,
    cancel: Arc<AtomicBool>,
    /// `None`: a live variant that does not list that segment yet.
    job: BackgroundFetch<Option<PreparedVariant>>,
}

impl Drop for PendingSwitch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

/// Downloads the playlist at `loc` and its segment at `point`, with the
/// init section and the key (unless in `known_keys`) that one needs.
fn prepare_switch(
    fetcher: &mut Fetcher,
    loc: &Location,
    point: &SwitchPoint,
    known_keys: &HashSet<Location>,
    cancel: &AtomicBool,
) -> Result<Option<PreparedVariant>> {
    let Playlist::Media(mut playlist) =
        fetcher.load_playlist(loc, "variant playlist", Some(cancel))?
    else {
        return Err(err("nested HLS master playlists"));
    };
    let Some(index) = point.place(&mut playlist)? else {
        return Ok(None);
    };
    let seg = &playlist.segments[index];
    let key = match seg.key.as_deref() {
        Some(k) if !known_keys.contains(&k.uri) => {
            let bytes = fetcher.fetch(&k.uri, None, "key", MAX_KEY_BYTES, Some(cancel))?;
            Some((k.uri.clone(), bytes))
        }
        _ => None,
    };
    let init = match seg.init.as_deref() {
        Some(m) => Some(fetcher.fetch(
            &m.location,
            m.byte_range,
            "init section",
            MAX_INIT_BYTES,
            Some(cancel),
        )?),
        None => None,
    };
    let what = format!("segment {}", seg.sequence);
    let started = Instant::now();
    let bytes = fetcher.fetch(
        &seg.location,
        seg.byte_range,
        &what,
        MAX_SEGMENT_BYTES,
        Some(cancel),
    )?;
    let segment = PreparedSegment {
        segment: Fetched {
            wire_bytes: bytes.len(),
            bytes,
            decrypted: false,
            secs: started.elapsed().as_secs_f64(),
            retries: fetcher.last_retries,
        },
        key,
        init,
    };
    Ok(Some(PreparedVariant {
        playlist,
        index,
        segment,
    }))
}

// ---------------------------------------------------------------------------
// Demuxer
// ---------------------------------------------------------------------------

/// Track ids of separate audio renditions are `RENDITION_TRACK_BASE + index`
/// in the group (clear of MPEG-TS PIDs and MP4 track ids).
const RENDITION_TRACK_BASE: u32 = 0x0001_0000;
/// Largest `#EXT-X-KEY` response read (AES-128 keys are 16 bytes).
const MAX_KEY_BYTES: u64 = 1024;

/// One segment download, measured for ABR.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FetchStat {
    bytes: usize,
    secs: f64,
    retries: u32,
    /// The segment's `#EXTINF` duration.
    media_secs: f64,
}

/// State shared by the playlists of one presentation: the fetcher, the
/// AES-128 keys, and the timeline anchor of each discontinuity run. Variants
/// and renditions carry the same timestamps, so one anchor keeps video and
/// separate audio in sync and variant switches seamless.
struct Shared {
    fetcher: Fetcher,
    /// Keys by URI. Never logged.
    keys: HashMap<Location, [u8; 16]>,
    key_fetches: u64,
    /// First clock of each discontinuity run (MPEG-TS).
    run_clocks: HashMap<u64, TsClock>,
    /// fMP4: seconds added to container times, per discontinuity run.
    run_offsets: HashMap<u64, f64>,
}

impl Shared {
    fn new(fetcher: Fetcher) -> Self {
        Self {
            fetcher,
            keys: HashMap::new(),
            key_fetches: 0,
            run_clocks: HashMap::new(),
            run_offsets: HashMap::new(),
        }
    }

    /// The 16-byte key at `uri`, fetched once (with the configured headers).
    fn key(&mut self, uri: &Location) -> Result<[u8; 16]> {
        if let Some(k) = self.keys.get(uri) {
            return Ok(*k);
        }
        let bytes = self.fetcher.fetch(uri, None, "key", MAX_KEY_BYTES, None)?;
        self.insert_key(uri, &bytes)
    }

    /// Records the key `bytes` fetched from `uri`.
    fn insert_key(&mut self, uri: &Location, bytes: &[u8]) -> Result<[u8; 16]> {
        self.key_fetches += 1;
        let key: [u8; 16] = bytes.try_into().map_err(|_| {
            err(format!(
                "HLS AES-128 key from {} has {} bytes, expected 16",
                uri.label(),
                bytes.len()
            ))
        })?;
        self.keys.insert(uri.clone(), key);
        Ok(key)
    }

    /// Decrypts `bytes` when `key` applies.
    fn decrypt(&mut self, key: Option<&SegmentKey>, bytes: Vec<u8>, what: &str) -> Result<Vec<u8>> {
        let Some(k) = key else {
            return Ok(bytes);
        };
        let secret = self.key(&k.uri)?;
        aes128::cbc_decrypt(&secret, &k.iv, bytes)
            .map_err(|e| err(format!("HLS {what}: AES-128 decryption failed: {e}")))
    }
}

/// What a playlist contributes to the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The variant: video, plus its muxed audio unless a separate rendition plays.
    Main,
    /// A separate `#EXT-X-MEDIA:TYPE=AUDIO` rendition: audio only.
    Audio,
}

/// The video configuration [`MediaInfo`] announced; fMP4 segments of other
/// variants are adapted to it.
struct VideoBase {
    extra_data: Vec<u8>,
    nal_length_size: u8,
}

/// Plays the segments of one media playlist in order.
struct Stream {
    role: Role,
    /// Media playlist location (reloaded for live streams); never logged.
    media: Location,
    label: String,
    playlist: MediaPlaylist,
    current: Option<SegmentDemuxer>,
    /// Index of the segment in `current`.
    current_index: Option<usize>,
    next_index: usize,
    /// Clock of the last finished segment (linear playback).
    clock: Option<(usize, TsClock)>,
    /// The last fMP4 init section fetched (decrypted).
    init_cache: Option<(Arc<InitSection>, Arc<Vec<u8>>)>,
    /// Muxed audio: index of the track to play among a segment's audio tracks.
    audio_index: Option<usize>,
    /// Emit audio packets (false while a separate rendition plays the audio).
    pass_audio: bool,
    /// Track ids written on output packets (stable across variants).
    video_id: Option<u32>,
    audio_id: Option<u32>,
    base_video: Option<VideoBase>,
    /// Parameter sets to put in front of the next video keyframe.
    inject: Option<Vec<u8>>,
    /// Rewrite NAL length prefixes from `.0` to `.1` bytes.
    relength: Option<(u8, u8)>,
    segments_fetched: u64,
    /// Segments taken from the prefetch thread instead of a direct fetch.
    prefetch_hits: u64,
    /// Started with the first prefetch; stopped and joined on drop.
    prefetcher: Option<Prefetcher>,
    /// Another variant is about to take over: nothing more is prefetched here.
    hold_prefetch: bool,
    /// A segment of this playlist downloaded elsewhere (a quality change).
    prepared: Option<(usize, PreparedSegment)>,
    /// The last HTTP segment download, until ABR consumes it.
    last_stat: Option<FetchStat>,
    /// Live: the segment where playback jumped ahead (fell out of the live
    /// window, the encoder restarted, a segment vanished); its run gets a
    /// fresh timeline anchor when it loads.
    reanchor_at: Option<usize>,
}

/// Live: played segments kept behind the playing one (for short seeks back).
const LIVE_KEEP_BEHIND: usize = 32;
/// Live: trim only once this many more have piled up (each trim re-indexes).
const LIVE_TRIM_SLACK: usize = 32;

impl Stream {
    fn new(role: Role, media: Location, playlist: MediaPlaylist, next_index: usize) -> Self {
        Self {
            role,
            label: media.label(),
            media,
            playlist,
            current: None,
            current_index: None,
            next_index,
            clock: None,
            init_cache: None,
            audio_index: None,
            pass_audio: true,
            video_id: None,
            audio_id: None,
            base_video: None,
            inject: None,
            relength: None,
            segments_fetched: 0,
            prefetch_hits: 0,
            prefetcher: None,
            hold_prefetch: false,
            prepared: None,
            last_stat: None,
            reanchor_at: None,
        }
    }

    fn what(&self) -> &'static str {
        match self.role {
            Role::Main => "playlist reload",
            Role::Audio => "audio playlist reload",
        }
    }

    /// `(sequence, start)` of the segment being played.
    fn anchor(&self) -> Option<(u64, f64)> {
        let i = self.current_index.or(self.next_index.checked_sub(1))?;
        self.playlist.segments.get(i).map(|s| (s.sequence, s.start))
    }

    /// Starts downloading segment `i` in the background, if it exists.
    fn prefetch(&mut self, sh: &mut Shared, i: usize) {
        if self.hold_prefetch {
            return;
        }
        let Some(seg) = self.playlist.segments.get(i) else {
            return;
        };
        let (sequence, location, range, key) = (
            seg.sequence,
            seg.location.clone(),
            seg.byte_range,
            seg.key.clone(),
        );
        // The prefetch thread decrypts what it downloads, so the main
        // thread finds a ready segment. A key that cannot be fetched now
        // leaves the segment encrypted: the main thread reports it.
        let decrypt = key.and_then(|k| sh.key(&k.uri).ok().map(|secret| (secret, k.iv)));
        if self.prefetcher.is_none() {
            match Prefetcher::spawn(sh.fetcher.worker_copy(), self.label.clone()) {
                Ok(p) => self.prefetcher = Some(p),
                Err(e) => {
                    log::warn!("hls: no prefetch thread ({e}); segments load on demand");
                    return;
                }
            }
        }
        if let Some(p) = &self.prefetcher {
            p.request(PrefetchJob {
                index: i,
                sequence,
                location,
                range,
                decrypt,
                cancel: Arc::new(AtomicBool::new(false)),
            });
        }
    }

    /// Fetches, decrypts and opens segment `i`, optionally seeking inside it.
    /// Uses the prefetched copy when there is one, then prefetches `i + 1`.
    fn load_segment(&mut self, sh: &mut Shared, i: usize, seek_to: Option<f64>) -> Result<()> {
        let (sequence, duration, start, discontinuity, is_url, key, init) = {
            let seg = &self.playlist.segments[i];
            (
                seg.sequence,
                seg.duration,
                seg.start,
                seg.discontinuity,
                matches!(seg.location, Location::Url(_)),
                seg.key.clone(),
                seg.init.clone(),
            )
        };
        let what = format!("segment {sequence}");
        // An init section downloaded together with the segment.
        let mut raw_init: Option<Vec<u8>> = None;
        let prepared = self.prepared.take().filter(|(at, _)| *at == i);
        let ready = match prepared {
            Some((_, p)) => {
                if let Some((uri, bytes)) = &p.key {
                    sh.insert_key(uri, bytes)?;
                }
                raw_init = p.init;
                Some(Ok(p.segment))
            }
            None => self.prefetcher.as_ref().and_then(|p| p.take(i, sequence)),
        };
        let prefetched = match ready {
            Some(Ok(f)) => Some(f),
            Some(Err(e)) => {
                log::debug!(
                    "hls: prefetched {what} from {} failed ({e}); fetching again",
                    self.label
                );
                None
            }
            None => None,
        };
        let fetched = match prefetched {
            Some(f) => {
                self.prefetch_hits += 1;
                f
            }
            None => {
                let started = Instant::now();
                // What the segment needs and is not here yet (the first
                // segment, or the first after a key or map change): the key
                // and the init section download while the segment does,
                // instead of one round trip after another.
                let key_loc = key
                    .as_deref()
                    .filter(|k| is_url && !sh.keys.contains_key(&k.uri))
                    .map(|k| k.uri.clone());
                let init_missing = init
                    .as_ref()
                    .filter(|m| {
                        is_url
                            && !matches!(&self.init_cache, Some((c, _))
                                if Arc::ptr_eq(c, m) || **c == ***m)
                    })
                    .cloned();
                let seg = &self.playlist.segments[i];
                let bytes = if key_loc.is_none() && init_missing.is_none() {
                    sh.fetcher.fetch(
                        &seg.location,
                        seg.byte_range,
                        &what,
                        MAX_SEGMENT_BYTES,
                        None,
                    )?
                } else {
                    let key_job = key_loc.as_ref().map(|uri| {
                        BackgroundFetch::start(
                            sh.fetcher.worker_copy(),
                            uri.clone(),
                            None,
                            "key",
                            MAX_KEY_BYTES,
                        )
                    });
                    let init_job = init_missing.as_ref().map(|m| {
                        BackgroundFetch::start(
                            sh.fetcher.worker_copy(),
                            m.location.clone(),
                            m.byte_range,
                            "init section",
                            MAX_INIT_BYTES,
                        )
                    });
                    let segment = sh.fetcher.fetch(
                        &seg.location,
                        seg.byte_range,
                        &what,
                        MAX_SEGMENT_BYTES,
                        None,
                    );
                    // Errors surface in the order the sequential code met them
                    // (a failed segment leaves the other downloads alone).
                    let bytes = segment?;
                    let cancel = sh.fetcher.cancel().cloned();
                    let key_res = key_job.map(|j| j.wait(cancel.as_ref()));
                    let init_res = init_job.map(|j| j.wait(cancel.as_ref()));
                    if let (Some(uri), Some(res)) = (&key_loc, key_res) {
                        sh.insert_key(uri, &res?)?;
                    }
                    if let Some(res) = init_res {
                        raw_init = Some(res?);
                    }
                    bytes
                };
                Fetched {
                    wire_bytes: bytes.len(),
                    bytes,
                    decrypted: false,
                    secs: started.elapsed().as_secs_f64(),
                    retries: sh.fetcher.last_retries,
                }
            }
        };
        self.segments_fetched += 1;
        if is_url {
            self.last_stat = Some(FetchStat {
                bytes: fetched.wire_bytes,
                secs: fetched.secs,
                retries: fetched.retries,
                media_secs: duration,
            });
        }
        // The key first (fetched once, then cached): the next segment's
        // download is decrypted by the prefetch thread with it.
        if !fetched.decrypted {
            if let Some(k) = key.as_deref() {
                sh.key(&k.uri)?;
            }
        }
        self.prefetch(sh, i + 1);
        let bytes = if fetched.decrypted {
            fetched.bytes
        } else {
            sh.decrypt(key.as_deref(), fetched.bytes, &what)?
        };
        let in_segment = |e: PlayerError| match e {
            PlayerError::Demux(m) => err(format!("HLS {what}: {m}")),
            e => e,
        };
        self.inject = None;
        self.relength = None;
        if let Some(init) = &init {
            let init = self.init_section(sh, init, raw_init)?;
            // The segment moves into the demuxer: no copy of it, and none of
            // `init` + segment joined.
            let mut mp4 = Mp4Demuxer::open_segment_owned(&init, bytes).map_err(in_segment)?;
            let offset = match sh.run_offsets.get(&discontinuity) {
                Some(&o) => o,
                None => {
                    let o = start - mp4.first_dts().unwrap_or(0.0);
                    sh.run_offsets.insert(discontinuity, o);
                    o
                }
            };
            let id = self
                .audio_index
                .and_then(|k| mp4.info().audio_tracks.get(k))
                .map(|a| a.track_id);
            if let Some(id) = id {
                mp4.select_audio_track(id)?;
            }
            self.adapt_video(mp4.info().video.as_ref());
            if let Some(t) = seek_to {
                mp4.seek(t - offset)?;
            }
            self.current = Some(SegmentDemuxer::Mp4 {
                demux: Box::new(mp4),
                offset,
            });
            self.current_index = Some(i);
            return Ok(());
        }
        // The duration comes from the playlist: the segment's own end is
        // only read when a seek inside it can use it.
        let mut cur = if PackedAudio::sniff(&bytes) {
            SegmentDemuxer::Packed(Box::new(PackedAudio::open(bytes).map_err(in_segment)?))
        } else {
            let ts = TsDemuxer::open_segment(bytes, seek_to.is_some()).map_err(in_segment)?;
            SegmentDemuxer::Ts(Box::new(ts))
        };
        let linear = self
            .clock
            .filter(|(prev, _)| prev + 1 == i && i > 0)
            .filter(|_| self.playlist.segments[i - 1].discontinuity == discontinuity)
            .map(|(_, c)| c);
        let clock = match linear {
            Some(c) => c,
            None => match sh.run_clocks.get(&discontinuity) {
                Some(c) => {
                    let mut c = *c;
                    c.expect_near(start);
                    c
                }
                None => {
                    let c = TsClock::new(cur.first_timestamp().unwrap_or(0), start);
                    sh.run_clocks.insert(discontinuity, c);
                    c
                }
            },
        };
        match &mut cur {
            SegmentDemuxer::Ts(ts) => ts.set_clock(clock),
            SegmentDemuxer::Packed(p) => p.set_clock(clock, start),
            SegmentDemuxer::Mp4 { .. } => {}
        }
        let id = self
            .audio_index
            .and_then(|k| cur.info().audio_tracks.get(k))
            .map(|a| a.track_id);
        if let Some(id) = id {
            cur.select_audio_track(id)?;
        }
        if let Some(t) = seek_to {
            match &mut cur {
                SegmentDemuxer::Ts(ts) => ts.seek(t)?,
                SegmentDemuxer::Packed(p) => p.seek(t),
                SegmentDemuxer::Mp4 { .. } => {}
            }
        }
        self.current = Some(cur);
        self.current_index = Some(i);
        Ok(())
    }

    /// fMP4 segments of another variant: their parameter sets go in-band
    /// and their NAL length prefixes match the announced ones, so the
    /// running decoder keeps going.
    fn adapt_video(&mut self, v: Option<&VideoTrackInfo>) {
        let (Some(base), Some(v)) = (&self.base_video, v) else {
            return;
        };
        if base.nal_length_size != 0
            && v.nal_length_size != 0
            && v.nal_length_size != base.nal_length_size
        {
            self.relength = Some((v.nal_length_size, base.nal_length_size));
        }
        if v.extra_data != base.extra_data {
            self.inject = parameter_set_nals(&v.codec, &v.extra_data, base.nal_length_size);
        }
    }

    /// The bytes of an fMP4 init section (decrypted), fetched once while it
    /// stays the same.
    fn init_section(
        &mut self,
        sh: &mut Shared,
        init: &Arc<InitSection>,
        downloaded: Option<Vec<u8>>,
    ) -> Result<Arc<Vec<u8>>> {
        if let Some((cached, bytes)) = &self.init_cache {
            if Arc::ptr_eq(cached, init) || **cached == **init {
                return Ok(Arc::clone(bytes));
            }
        }
        let bytes = match downloaded {
            Some(bytes) => bytes,
            None => sh.fetcher.fetch(
                &init.location,
                init.byte_range,
                "init section",
                MAX_INIT_BYTES,
                None,
            )?,
        };
        let bytes = Arc::new(sh.decrypt(init.key.as_ref(), bytes, "init section")?);
        self.init_cache = Some((Arc::clone(init), Arc::clone(&bytes)));
        Ok(bytes)
    }

    /// Applies the role's filters and track ids to a segment packet.
    fn relabel(&mut self, mut p: Packet) -> Option<Packet> {
        match p.kind {
            TrackKind::Video => {
                if self.role == Role::Audio {
                    return None;
                }
                if let Some((from, to)) = self.relength {
                    if let Some(d) = relength_nals(&p.data, from, to) {
                        p.data = d;
                    }
                }
                if p.is_keyframe {
                    if let Some(mut ps) = self.inject.take() {
                        ps.extend_from_slice(&p.data);
                        p.data = ps;
                    }
                }
                if let Some(id) = self.video_id {
                    p.track_id = id;
                }
            }
            TrackKind::Audio => {
                if !self.pass_audio {
                    return None;
                }
                if let Some(id) = self.audio_id {
                    p.track_id = id;
                }
            }
            TrackKind::Subtitle => {
                if self.role == Role::Audio {
                    return None;
                }
            }
        }
        Some(p)
    }

    /// The next packet of the loaded segment; `None` once it is exhausted.
    fn packet_from_current(&mut self) -> Result<Option<Packet>> {
        loop {
            let Some(cur) = self.current.as_mut() else {
                return Ok(None);
            };
            match cur.next_packet()? {
                Some(p) => {
                    if let Some(p) = self.relabel(p) {
                        return Ok(Some(p));
                    }
                }
                None => {
                    let clock = match cur {
                        SegmentDemuxer::Ts(ts) => Some(ts.clock()),
                        SegmentDemuxer::Packed(p) => Some(p.clock()),
                        SegmentDemuxer::Mp4 { .. } => None,
                    };
                    if let Some(clock) = clock {
                        self.clock = self.current_index.map(|i| (i, clock));
                    }
                    self.current = None;
                }
            }
        }
    }

    /// Loads the next segment (reloading a live playlist when needed);
    /// `false` at the end of the stream.
    fn advance(&mut self, sh: &mut Shared) -> Result<bool> {
        while self.next_index >= self.playlist.segments.len() {
            if self.playlist.ended || !self.reload_live(sh)? {
                return Ok(false);
            }
        }
        let i = self.next_index;
        self.next_index += 1;
        match self.load_next(sh, i) {
            Ok(()) => Ok(true),
            // A live segment that vanished (404 behind the window, a CDN
            // hiccup at the edge): pick up at the newest segments instead.
            Err(e @ PlayerError::Network(_)) if !self.playlist.ended && !sh.fetcher.cancelled() => {
                log::warn!(
                    "hls: live segment from {} failed ({e}); jumping to the live edge",
                    self.label
                );
                self.reanchor_live(sh)?;
                while self.next_index >= self.playlist.segments.len() {
                    if self.playlist.ended || !self.reload_live(sh)? {
                        return Ok(false);
                    }
                }
                let i = self.next_index;
                self.next_index += 1;
                self.load_next(sh, i)?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    /// Loads segment `i` in playback order, giving it a fresh timeline
    /// anchor when playback jumped there.
    fn load_next(&mut self, sh: &mut Shared, i: usize) -> Result<()> {
        if self.reanchor_at == Some(i) {
            self.reanchor_at = None;
            if let Some(seg) = self.playlist.segments.get(i) {
                sh.run_clocks.remove(&seg.discontinuity);
                sh.run_offsets.remove(&seg.discontinuity);
            }
            self.clock = None;
        }
        self.load_segment(sh, i, None)
    }

    /// Reloads the live playlist and moves playback to its newest
    /// segments (a fresh timeline anchor there).
    fn reanchor_live(&mut self, sh: &mut Shared) -> Result<()> {
        let media = self.media.clone();
        let Playlist::Media(fresh) = sh.fetcher.load_playlist(&media, self.what(), None)? else {
            return Err(err("HLS media playlist turned into a master playlist"));
        };
        self.merge_live(fresh);
        let len = self.playlist.segments.len();
        let at = len.saturating_sub(LIVE_START_SEGMENTS).max(self.next_index);
        self.jump_to(at);
        Ok(())
    }

    /// Continues playback at segment `at` (a jump in a live stream).
    fn jump_to(&mut self, at: usize) {
        if let Some(p) = &self.prefetcher {
            p.discard();
        }
        self.current = None;
        self.current_index = None;
        self.clock = None;
        self.next_index = at;
        self.reanchor_at = Some(at);
    }

    fn next_packet(&mut self, sh: &mut Shared) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.packet_from_current()? {
                return Ok(Some(p));
            }
            if !self.advance(sh)? {
                return Ok(None);
            }
        }
    }

    /// Whether segment `i` is the one being demuxed.
    fn holds(&self, i: usize) -> bool {
        self.current.is_some() && self.current_index == Some(i)
    }

    fn seek(&mut self, sh: &mut Shared, time_secs: f64) -> Result<()> {
        let i = self.playlist.segment_at(time_secs);
        if self.holds(i) {
            // Already in memory (a new audio track, a short step): neither
            // it nor the prefetched one after it is downloaded again.
            return self.seek_in_current(time_secs);
        }
        self.current = None;
        self.current_index = None;
        self.clock = None;
        self.load_segment(sh, i, Some(time_secs))?;
        self.next_index = i + 1;
        Ok(())
    }

    /// Moves inside the loaded segment.
    fn seek_in_current(&mut self, time_secs: f64) -> Result<()> {
        self.clock = None;
        let video = match self.current.as_mut() {
            Some(SegmentDemuxer::Ts(ts)) => return ts.seek(time_secs),
            Some(SegmentDemuxer::Packed(p)) => {
                p.seek(time_secs);
                return Ok(());
            }
            Some(SegmentDemuxer::Mp4 { demux, offset }) => {
                demux.seek(time_secs - *offset)?;
                demux.info().video.clone()
            }
            None => return Ok(()),
        };
        // The decoder starts over: another variant's parameter sets go
        // in front of its next keyframe again.
        self.adapt_video(video.as_ref());
        Ok(())
    }

    /// Whether segment `i` is already downloaded.
    fn prefetched(&self, i: usize) -> bool {
        self.playlist
            .segments
            .get(i)
            .zip(self.prefetcher.as_ref())
            .is_some_and(|(s, p)| p.is_ready(i, s.sequence))
    }

    /// Plays `playlist` from segment `next_index` on (an ABR switch);
    /// returns the one played so far.
    fn replace_playlist(
        &mut self,
        media: Location,
        playlist: MediaPlaylist,
        next_index: usize,
    ) -> MediaPlaylist {
        if let Some(p) = &self.prefetcher {
            // Its slot indexes the old playlist.
            p.discard();
        }
        self.label = media.label();
        self.media = media;
        let old = std::mem::replace(&mut self.playlist, playlist);
        self.prepared = None;
        self.current = None;
        self.current_index = None;
        self.next_index = next_index;
        self.clock = None;
        self.last_stat = None;
        self.reanchor_at = None;
        old
    }

    /// Reloads a live playlist until it lists new segments; `false` when
    /// it ended without any.
    fn reload_live(&mut self, sh: &mut Shared) -> Result<bool> {
        let target = self.playlist.target_duration.max(1.0);
        let deadline = Instant::now() + Duration::from_secs_f64((target * 3.0).max(10.0));
        loop {
            let media = self.media.clone();
            let Playlist::Media(fresh) = sh.fetcher.load_playlist(&media, self.what(), None)?
            else {
                return Err(err("HLS media playlist turned into a master playlist"));
            };
            let ended = fresh.ended;
            let added = self.merge_live(fresh);
            if added > 0 {
                self.trim_live();
                return Ok(true);
            }
            if ended {
                return Ok(false);
            }
            if Instant::now() >= deadline {
                return Err(PlayerError::Network(format!(
                    "HLS live playlist from {} stopped updating",
                    self.label
                )));
            }
            let pause = Duration::from_secs_f64((target / 2.0).clamp(0.5, 5.0));
            if !sh.fetcher.sleep(pause, None) {
                return Err(PlayerError::Network(format!(
                    "HLS {}: {CANCELLED}",
                    self.what()
                )));
            }
        }
    }

    /// Appends the segments of a reloaded live playlist that follow the
    /// known ones, timed on from the last; returns how many. When the
    /// reload no longer follows on (playback fell out of the live window,
    /// or the sequence numbers started over after an encoder restart),
    /// playback jumps to its newest segments instead.
    fn merge_live(&mut self, fresh: MediaPlaylist) -> usize {
        self.playlist.ended = fresh.ended;
        if fresh.target_duration > 0.0 {
            self.playlist.target_duration = fresh.target_duration;
        }
        let known = self
            .playlist
            .segments
            .first()
            .zip(self.playlist.segments.last())
            .map(|(f, l)| (f.sequence, l.sequence, l.start + l.duration));
        let Some((first_seq, last_seq, mut end)) = known else {
            let n = fresh.segments.len();
            self.playlist.segments = fresh.segments;
            return n;
        };
        let fresh_first = fresh.segments.first().map(|s| s.sequence);
        let fresh_last = fresh.segments.last().map(|s| s.sequence);
        let gap = fresh_first.is_some_and(|f| f > last_seq.saturating_add(1));
        // Went back by more than its own window: not a stale cached copy
        // (a reload or two behind) but numbering that started over.
        let window = fresh.segments.len() as u64;
        let restarted =
            fresh_last.is_some_and(|l| l < first_seq || l.saturating_add(window) < last_seq);
        let jump = gap || restarted;
        let mut segments = fresh.segments;
        if jump {
            log::warn!(
                "hls: live playlist from {} {}; continuing at its newest segments",
                self.label,
                if gap {
                    "moved past the segments not yet played"
                } else {
                    "started over"
                }
            );
            let keep = segments.len().saturating_sub(LIVE_START_SEGMENTS);
            segments.drain(..keep);
        } else {
            segments.retain(|s| s.sequence > last_seq);
        }
        let added = segments.len();
        let at = self.playlist.segments.len();
        for mut s in segments {
            s.start = end;
            end += s.duration;
            self.playlist.segments.push(s);
        }
        if jump && added > 0 {
            self.jump_to(at);
        }
        added
    }

    /// Drops played live segments far behind the playing one, so a stream
    /// that runs for hours keeps a bounded list.
    fn trim_live(&mut self) {
        if self.playlist.ended {
            return;
        }
        let playing = self
            .current_index
            .unwrap_or(self.next_index.saturating_sub(1))
            .min(self.next_index);
        let k = playing.saturating_sub(LIVE_KEEP_BEHIND);
        if k < LIVE_TRIM_SLACK {
            return;
        }
        self.playlist.segments.drain(..k);
        self.next_index -= k;
        self.current_index = self.current_index.map(|i| i - k);
        self.clock = self
            .clock
            .and_then(|(i, c)| i.checked_sub(k).map(|i| (i, c)));
        self.reanchor_at = self.reanchor_at.and_then(|i| i.checked_sub(k));
        if let Some(p) = &self.prefetcher {
            p.shift(k);
        }
    }
}

/// Shifts a live playlist's segment times so the segment with sequence
/// `anchor.0` starts at `anchor.1`, returning `(its index, true)`. Without
/// a match, playback starts `LIVE_START_SEGMENTS` from the end, at 0 s.
fn rebase_live(pl: &mut MediaPlaylist, anchor: Option<(u64, f64)>) -> (usize, bool) {
    let matched = anchor.and_then(|(seq, at)| {
        let k = pl.segments.iter().position(|s| s.sequence == seq)?;
        Some((k, at))
    });
    let (first, at, found) = match matched {
        Some((k, at)) => (k, at, true),
        None => (
            pl.segments.len().saturating_sub(LIVE_START_SEGMENTS),
            0.0,
            false,
        ),
    };
    if let Some(seg) = pl.segments.get(first) {
        let shift = at - seg.start;
        for s in &mut pl.segments {
            s.start += shift;
        }
    }
    (first, found)
}

/// Index of the VOD segment starting at `t` (an aligned variant), else the
/// one holding it; the list length past its end.
fn vod_index_at(pl: &MediaPlaylist, t: f64) -> usize {
    if t >= pl.duration() - 1e-3 {
        return pl.segments.len();
    }
    pl.segments
        .iter()
        .position(|s| (s.start - t).abs() < 0.02)
        .unwrap_or_else(|| pl.segment_at(t))
}

/// SPS and PPS NAL units of an `avcC` record.
fn avcc_parameter_sets(avcc: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut pos = 6;
    let mut take = |count: usize, pos: &mut usize| -> Option<()> {
        for _ in 0..count {
            let len = usize::from(u16::from_be_bytes([*avcc.get(*pos)?, *avcc.get(*pos + 1)?]));
            out.push(avcc.get(*pos + 2..*pos + 2 + len)?.to_vec());
            *pos += 2 + len;
        }
        Some(())
    };
    take(usize::from(*avcc.get(5)? & 0x1F), &mut pos)?;
    let pps = usize::from(*avcc.get(pos)?);
    pos += 1;
    take(pps, &mut pos)?;
    Some(out)
}

/// The parameter sets of an `avcC` / `hvcC` record as length-prefixed NAL
/// units (`nal_length_size` bytes each), to send in-band.
fn parameter_set_nals(codec: &VideoCodec, extra: &[u8], nal_length_size: u8) -> Option<Vec<u8>> {
    let nals = match codec {
        VideoCodec::H264 => avcc_parameter_sets(extra)?,
        VideoCodec::Hevc => crate::bitstream::hevc::HvccConfig::parse(extra)
            .ok()?
            .parameter_sets(),
        _ => return None,
    };
    if nals.is_empty() || !(1..=4).contains(&nal_length_size) {
        return None;
    }
    let n = usize::from(nal_length_size);
    let mut out = Vec::new();
    for nal in nals {
        let len = u32::try_from(nal.len()).ok()?;
        if n < 4 && len >> (8 * n) != 0 {
            return None;
        }
        out.extend_from_slice(&len.to_be_bytes()[4 - n..]);
        out.extend_from_slice(&nal);
    }
    Some(out)
}

/// Re-prefixes length-prefixed NAL units with `to`-byte lengths.
fn relength_nals(data: &[u8], from: u8, to: u8) -> Option<Vec<u8>> {
    let nals = crate::bitstream::split_avcc_nals(data, from).ok()?;
    let n = usize::from(to);
    if !(1..=4).contains(&to) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() + nals.len() * 4);
    for nal in nals {
        let len = u32::try_from(nal.len()).ok()?;
        if n < 4 && len >> (8 * n) != 0 {
            return None;
        }
        out.extend_from_slice(&len.to_be_bytes()[4 - n..]);
        out.extend_from_slice(nal);
    }
    Some(out)
}

/// The rendition played first: `DEFAULT=YES`, else `AUTOSELECT=YES`, else the first.
fn default_rendition(renditions: &[Rendition]) -> usize {
    renditions
        .iter()
        .position(|r| r.default)
        .or_else(|| renditions.iter().position(|r| r.autoselect))
        .unwrap_or(0)
}

/// [`AudioTrackInfo`] of rendition `index`, from the codec parameters of
/// `probe` (a probed rendition). `exact`: `probe` is this rendition's own.
fn rendition_track(
    probe: &AudioTrackInfo,
    r: &Rendition,
    index: usize,
    duration: f64,
    exact: bool,
) -> AudioTrackInfo {
    let mut t = probe.clone();
    t.track_id = RENDITION_TRACK_BASE + index as u32;
    t.lang = r.language.clone();
    t.title = r.name.clone();
    t.default = r.default;
    t.forced = false;
    t.duration_secs = duration;
    if !exact && t.codec == AudioCodec::Aac {
        if let Some(ch) = r.channels.filter(|&c| c != t.channels && c <= 8) {
            let object_type = t.extra_data.first().map_or(2, |b| b >> 3);
            t.channels = ch;
            t.extra_data = super::make_aac_config(object_type, t.sample_rate, ch);
        }
    }
    t
}

/// HLS demuxer: plays a variant's media playlist, with a separate audio
/// rendition when the variant has one, switching variants by throughput.
pub struct HlsDemuxer {
    sh: Shared,
    main: Stream,
    /// The separate audio rendition being played, if any.
    audio: Option<Stream>,
    /// The variant's `#EXT-X-MEDIA:TYPE=AUDIO` group when it has separate
    /// renditions (empty: audio is muxed into the variant).
    renditions: Vec<Rendition>,
    /// Index of the active rendition.
    rendition: Option<usize>,
    /// ABR ladder (ascending bandwidth) and the active rung.
    ladder: Vec<Variant>,
    variant: Option<usize>,
    /// Rungs a switch to failed (not tried again).
    blocked: Vec<bool>,
    /// The quality change being prepared, if any.
    pending: Option<PendingSwitch>,
    abr: Abr,
    variant_switches: u64,
    info: MediaInfo,
    main_peek: Option<Packet>,
    audio_peek: Option<Packet>,
    main_done: bool,
    audio_done: bool,
    /// Audio packets before this time are dropped (after a rendition switch).
    audio_floor: Option<f64>,
    /// End time of the last audio packet handed out.
    audio_end: Option<f64>,
    /// Where playback last (re)started: 0 or a seek's video keyframe.
    start_point: f64,
}

impl fmt::Debug for HlsDemuxer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HlsDemuxer")
            .field("host", &self.main.label)
            .field("segments", &self.main.playlist.segments.len())
            .field("ended", &self.main.playlist.ended)
            .field("next_index", &self.main.next_index)
            .field("renditions", &self.renditions.len())
            .field("variants", &self.ladder.len())
            .finish_non_exhaustive()
    }
}

impl HlsDemuxer {
    /// Opens an `http://` / `https://` playlist, sending `headers` on every
    /// request to its origin (only the public ones elsewhere). The URL and
    /// header values are never logged.
    pub fn open_url(url: &str, headers: &[(String, String)]) -> Result<Self> {
        Self::open_url_with(url, headers, None)
    }

    /// [`Self::open_url`] with a cancel token that stops every network wait.
    pub(crate) fn open_url_with(
        url: &str,
        headers: &[(String, String)],
        cancel: Option<CancelToken>,
    ) -> Result<Self> {
        let parsed = Url::parse(url).map_err(|_| PlayerError::Network("invalid HLS URL".into()))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(PlayerError::Network(format!(
                "unsupported URL scheme {:?}",
                parsed.scheme()
            )));
        }
        Self::open_location(Location::Url(parsed), Fetcher::new(headers, cancel))
    }

    /// Opens a playlist already downloaded from `url` (the final URL after
    /// redirects: relative URIs resolve against it, and reloads go there).
    /// `headers` belong to `origin`, the link as given.
    pub(crate) fn open_url_text(
        url: Url,
        origin: &Url,
        headers: &[(String, String)],
        cancel: Option<CancelToken>,
        text: &str,
    ) -> Result<Self> {
        let mut fetcher = Fetcher::new(headers, cancel);
        fetcher.http.set_origin(origin);
        let loc = Location::Url(url);
        Self::open_text(loc.clone(), &loc, fetcher, text)
    }

    /// Opens a local `.m3u8` playlist; segment URIs may be relative paths or URLs.
    pub fn open_file(path: &Path) -> Result<Self> {
        Self::open_location(Location::Path(path.to_path_buf()), Fetcher::new(&[], None))
    }

    fn open_location(loc: Location, mut fetcher: Fetcher) -> Result<Self> {
        let (text, base) = fetcher.fetch_text(&loc, "playlist", None)?;
        Self::open_text(loc, &base, fetcher, &text)
    }

    /// Opens the presentation of playlist `text`, fetched from `loc` and
    /// found at `base` (after redirects).
    fn open_text(loc: Location, base: &Location, fetcher: Fetcher, text: &str) -> Result<Self> {
        let label = loc.label();
        let mut sh = Shared::new(fetcher);
        let (media, mut playlist, chosen, ladder, rung) = match parse_playlist(text, base)? {
            Playlist::Master(variants) => {
                let v = select_variant(&variants)
                    .ok_or_else(|| err("HLS master playlist has no variants"))?
                    .clone();
                log::info!(
                    "hls: {} variant(s) on {label}; picked {} bit/s {:?} codecs {:?}",
                    variants.len(),
                    v.bandwidth,
                    v.resolution,
                    v.codecs
                );
                let (ladder, rung) = abr_ladder(&variants, &v);
                match sh
                    .fetcher
                    .load_playlist(&v.location, "variant playlist", None)?
                {
                    Playlist::Media(m) => (v.location.clone(), m, Some(v), ladder, Some(rung)),
                    Playlist::Master(_) => return Err(err("nested HLS master playlists")),
                }
            }
            Playlist::Media(m) => (loc, m, None, Vec::new(), None),
        };
        if playlist.segments.is_empty() {
            return Err(err("HLS playlist has no segments"));
        }
        // Live: start near the edge, with that segment at 0 s.
        let first = if playlist.ended {
            0
        } else {
            rebase_live(&mut playlist, None).0
        };
        let first_anchor = (
            playlist.segments[first].sequence,
            playlist.segments[first].start,
        );
        let mut main = Stream::new(Role::Main, media, playlist, first + 1);
        main.load_segment(&mut sh, first, None)?;
        let mut info = main
            .current
            .as_ref()
            .ok_or_else(|| err("HLS segment did not open"))?
            .info()
            .clone();
        let duration = if main.playlist.ended {
            main.playlist.duration()
        } else {
            0.0
        };
        info.duration_secs = duration;
        if let Some(v) = info.video.as_mut() {
            v.duration_secs = duration;
            // TS segments say nothing about Dolby Vision unless the PMT has
            // a DOVI descriptor; the playlist's codec string fills that in.
            if v.dolby_vision_profile.is_none() {
                v.dolby_vision_profile = chosen.as_ref().and_then(Variant::dolby_vision_profile);
            }
            if v.width == 0 || v.height == 0 {
                if let Some((w, h)) = chosen.as_ref().and_then(|v| v.resolution) {
                    (v.width, v.height) = (w, h);
                }
            }
        }
        for a in info.audio_tracks.iter_mut().chain(info.audio.as_mut()) {
            a.duration_secs = duration;
        }
        main.base_video = info.video.as_ref().map(|v| VideoBase {
            extra_data: v.extra_data.clone(),
            nal_length_size: v.nal_length_size,
        });
        main.video_id = info.video.as_ref().map(|v| v.track_id);
        let renditions = chosen
            .as_ref()
            .filter(|v| v.has_separate_audio())
            .map(|v| v.audio_renditions.clone())
            .unwrap_or_default();
        let blocked = vec![false; ladder.len()];
        let mut d = Self {
            sh,
            main,
            audio: None,
            renditions,
            rendition: None,
            ladder,
            variant: rung,
            blocked,
            pending: None,
            abr: Abr::default(),
            variant_switches: 0,
            info,
            main_peek: None,
            audio_peek: None,
            main_done: false,
            audio_done: false,
            audio_floor: None,
            audio_end: None,
            start_point: 0.0,
        };
        if d.renditions.is_empty() {
            d.main.audio_index = d.muxed_audio_index();
            d.main.audio_id = d.info.audio.as_ref().map(|a| a.track_id);
        } else {
            d.open_renditions(first_anchor)?;
        }
        log::info!(
            "hls: {} segment(s), {} from {}{}",
            d.main.playlist.segments.len(),
            if d.main.playlist.ended {
                format!("{duration:.1} s VOD")
            } else {
                "live".to_string()
            },
            d.main.label,
            if d.renditions.is_empty() {
                String::new()
            } else {
                format!(", {} audio rendition(s)", d.renditions.len())
            }
        );
        Ok(d)
    }

    /// Index of `info.audio` among the muxed audio tracks.
    fn muxed_audio_index(&self) -> Option<usize> {
        let a = self.info.audio.as_ref()?;
        self.info
            .audio_tracks
            .iter()
            .position(|t| t.track_id == a.track_id)
    }

    /// Lists the variant's audio renditions as tracks and starts the
    /// default one (its own playlist, or the variant's muxed audio).
    fn open_renditions(&mut self, anchor: (u64, f64)) -> Result<()> {
        let pick = default_rendition(&self.renditions);
        let probe = if self.renditions[pick].location.is_some() {
            let stream = self.open_rendition_stream(pick, self.start_point, Some(anchor))?;
            let probe = stream.current.as_ref().and_then(|c| c.info().audio.clone());
            self.audio = Some(stream);
            self.main.pass_audio = false;
            probe.ok_or_else(|| err("HLS audio rendition has no audio track"))?
        } else {
            self.main.audio_index = self.muxed_audio_index();
            self.main.pass_audio = true;
            self.info
                .audio
                .clone()
                .ok_or_else(|| err("HLS variant has no muxed audio for its default rendition"))?
        };
        let duration = self.info.duration_secs;
        self.info.audio_tracks = self
            .renditions
            .iter()
            .enumerate()
            .map(|(i, r)| rendition_track(&probe, r, i, duration, i == pick))
            .collect();
        let id = RENDITION_TRACK_BASE + pick as u32;
        self.main.audio_id = Some(id);
        self.rendition = Some(pick);
        self.info.audio = Some(self.info.audio_tracks[pick].clone());
        Ok(())
    }

    /// Opens rendition `idx`'s playlist positioned at `at` seconds. Live
    /// playlists line up with `anchor` (`(sequence, start)`) when they list it.
    fn open_rendition_stream(
        &mut self,
        idx: usize,
        at: f64,
        anchor: Option<(u64, f64)>,
    ) -> Result<Stream> {
        let loc = self.renditions[idx]
            .location
            .clone()
            .ok_or_else(|| err("HLS audio rendition has no playlist"))?;
        let Playlist::Media(mut pl) =
            self.sh
                .fetcher
                .load_playlist(&loc, "audio playlist", None)?
        else {
            return Err(err("HLS audio rendition is a master playlist"));
        };
        if pl.segments.is_empty() {
            return Err(err("HLS audio playlist has no segments"));
        }
        let first = if pl.ended {
            0
        } else {
            rebase_live(&mut pl, anchor).0
        };
        let mut s = Stream::new(Role::Audio, loc, pl, first + 1);
        s.audio_index = Some(0);
        s.audio_id = Some(RENDITION_TRACK_BASE + idx as u32);
        if at > s.playlist.segments[first].start + 1e-6 {
            s.seek(&mut self.sh, at)?;
        } else {
            s.load_segment(&mut self.sh, first, None)?;
        }
        Ok(s)
    }

    /// The media playlist being played (the active variant's).
    pub fn playlist(&self) -> &MediaPlaylist {
        &self.main.playlist
    }

    /// Variant segments downloaded so far.
    pub fn segments_fetched(&self) -> u64 {
        self.main.segments_fetched
    }

    /// Index of the variant segment being demuxed.
    pub fn current_segment(&self) -> Option<usize> {
        self.main.current_index
    }

    /// Variant segments that came from the background prefetch.
    pub fn prefetch_hits(&self) -> u64 {
        self.main.prefetch_hits
    }

    /// `BANDWIDTH` of the variant being played (master playlists only).
    pub fn variant_bandwidth(&self) -> Option<u64> {
        self.variant.map(|i| self.ladder[i].bandwidth)
    }

    /// ABR variant switches so far.
    pub fn variant_switches(&self) -> u64 {
        self.variant_switches
    }

    /// AES-128 keys downloaded so far (each URI once).
    pub fn key_fetches(&self) -> u64 {
        self.sh.key_fetches
    }

    /// Blocks until the background prefetches are idle or done.
    #[cfg(test)]
    fn wait_prefetch_settled(&self) {
        for s in std::iter::once(&self.main).chain(self.audio.as_ref()) {
            if let Some(p) = &s.prefetcher {
                p.wait_settled();
            }
        }
        // The job holds the other handle until it is done.
        while self
            .pending
            .as_ref()
            .is_some_and(|p| Arc::strong_count(&p.cancel) > 1)
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Tests: decide ABR switches on this throughput instead of the measured one.
    #[cfg(test)]
    fn pin_throughput(&mut self, bps: Option<f64>) {
        self.abr.pinned_bps = bps;
    }

    /// The next variant packet, adapting the variant at segment boundaries.
    fn main_next(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.main.packet_from_current()? {
                return Ok(Some(p));
            }
            self.adapt();
            if self.main.current.is_some() {
                continue; // the first segment of another variant
            }
            if !self.main.advance(&mut self.sh)? {
                return Ok(None);
            }
        }
    }

    /// ABR at a segment boundary: feeds the last download into the
    /// throughput average and switches variants when [`Abr::decide`] says so.
    /// When the next segment is here already it still plays, and the new
    /// variant takes over after it: its playlist and first segment download
    /// meanwhile, so the change does not stop the picture.
    fn adapt(&mut self) {
        let stat = self.main.last_stat.take();
        if let Some(stat) = &stat {
            self.abr.record(stat.bytes, stat.secs);
        }
        if let Some(pending) = self.pending.take() {
            self.finish_switch(&pending);
            return;
        }
        let Some(stat) = stat else {
            return;
        };
        let at_end =
            self.main.playlist.ended && self.main.next_index >= self.main.playlist.segments.len();
        let (Some(cur), Some(codec)) = (self.variant, self.info.video.as_ref().map(|v| &v.codec))
        else {
            return;
        };
        if self.ladder.len() < 2 || at_end {
            return;
        }
        // Masters without `CODECS` are common: such rungs are taken to be
        // alike, and the first segment tells (see `check_formats`).
        let undeclared = |v: &Variant| v.codecs.trim().is_empty();
        let active = &self.ladder[cur];
        let choices: Vec<AbrChoice> = self
            .ladder
            .iter()
            .enumerate()
            .map(|(i, v)| AbrChoice {
                bandwidth: v.bandwidth,
                // Same codec and same Dolby Vision profile (or none): the
                // decoder and the picture path were set up for them.
                compatible: i == cur
                    || (!self.blocked[i]
                        && (v.video_codec().as_ref() == Some(codec)
                            || (undeclared(v)
                                && undeclared(active)
                                && v.resolution.is_some() == active.resolution.is_some()))
                        && v.dolby_vision_profile() == active.dolby_vision_profile()),
            })
            .collect();
        let slow = stat.retries > 0 || stat.secs > stat.media_secs.max(0.5);
        let Some(to) = self.abr.decide(&choices, cur, slow) else {
            return;
        };
        if to == cur {
            return;
        }
        let next = self.main.next_index;
        let r = if !self.main.prefetched(next) {
            self.switch_variant(to)
        } else if next + 1 < self.main.playlist.segments.len() {
            self.start_switch(to, next + 1)
        } else if self.main.playlist.ended {
            return; // the last segment is here: nothing left to change
        } else {
            self.switch_variant(to)
        };
        self.switched(to, r);
    }

    /// Notes a quality change to rung `to` that failed, so it is not tried again.
    fn switched(&mut self, to: usize, result: Result<()>) {
        if let Err(e) = result {
            log::warn!(
                "hls: switching to the {} bit/s variant on {} failed ({e}); staying",
                self.ladder[to].bandwidth,
                self.main.label
            );
            self.blocked[to] = true;
        }
    }

    /// Continues playback on ladder rung `to` from the next segment boundary.
    fn switch_variant(&mut self, to: usize) -> Result<()> {
        let point = self.switch_point(self.main.next_index)?;
        let loc = self.ladder[to].location.clone();
        let Playlist::Media(mut pl) =
            self.sh
                .fetcher
                .load_playlist(&loc, "variant playlist", None)?
        else {
            return Err(err("nested HLS master playlists"));
        };
        let index = point
            .place(&mut pl)?
            .ok_or_else(|| err("variant playlist does not list the next segment"))?;
        self.enter_variant(to, pl, index, None)
    }

    /// Prepares the change to ladder rung `to` in the background: segment
    /// `at` comes from it, the one before still from the active variant.
    fn start_switch(&mut self, to: usize, at: usize) -> Result<()> {
        let point = self.switch_point(at)?;
        let sequence = point.sequence;
        let loc = self.ladder[to].location.clone();
        let mut fetcher = self.sh.fetcher.worker_copy();
        let keys: HashSet<Location> = self.sh.keys.keys().cloned().collect();
        let cancel = Arc::new(AtomicBool::new(false));
        let job_cancel = Arc::clone(&cancel);
        let job = BackgroundFetch::run("variant", move || {
            prepare_switch(&mut fetcher, &loc, &point, &keys, &job_cancel)
        });
        // Its bandwidth goes to the new variant's segment, not to the old one's.
        self.main.hold_prefetch = true;
        self.pending = Some(PendingSwitch {
            to,
            sequence,
            cancel,
            job,
        });
        Ok(())
    }

    /// Takes the prepared quality change at the boundary it was made for.
    fn finish_switch(&mut self, pending: &PendingSwitch) {
        self.main.hold_prefetch = false;
        let next = self.main.playlist.segments.get(self.main.next_index);
        if next.map(|s| s.sequence) != Some(pending.sequence) {
            return; // playback jumped elsewhere meanwhile
        }
        let cancel = self.sh.fetcher.cancel().cloned();
        match pending.job.wait(cancel.as_ref()) {
            Ok(Some(s)) => {
                let r = self.enter_variant(pending.to, s.playlist, s.index, Some(s.segment));
                self.switched(pending.to, r);
            }
            // A live variant a moment behind: the next boundary decides again.
            Ok(None) => log::debug!("hls: the variant does not list the next segment yet"),
            Err(e) => self.switched(pending.to, Err(e)),
        }
    }

    /// Forgets a quality change under way (playback goes elsewhere).
    fn drop_pending_switch(&mut self) {
        self.pending = None;
        self.main.hold_prefetch = false;
    }

    /// Where segment `at` of the active variant starts, for another variant
    /// to take over there.
    fn switch_point(&self, at: usize) -> Result<SwitchPoint> {
        let old = &self.main.playlist;
        let (start, sequence) = match old.segments.get(at) {
            Some(s) => (s.start, s.sequence),
            None => {
                let l = old
                    .segments
                    .last()
                    .ok_or_else(|| err("empty HLS playlist"))?;
                (l.start + l.duration, l.sequence + 1)
            }
        };
        let fmp4 = at
            .checked_sub(1)
            .and_then(|i| old.segments.get(i))
            .map(|s| s.init.is_some());
        Ok(SwitchPoint {
            start,
            sequence,
            ended: old.ended,
            fmp4,
        })
    }

    /// Plays ladder rung `to` from segment `index` of its playlist `pl` on
    /// (`segment`: that segment, when it is already downloaded). When it does
    /// not open, or holds what the running decoders do not play, everything
    /// stays on the active variant.
    fn enter_variant(
        &mut self,
        to: usize,
        pl: MediaPlaylist,
        index: usize,
        segment: Option<PreparedSegment>,
    ) -> Result<()> {
        let v = self.ladder[to].clone();
        let start = pl.segments[index].start;
        let (media, next, clock) = (
            self.main.media.clone(),
            self.main.next_index,
            self.main.clock,
        );
        let old = self
            .main
            .replace_playlist(v.location.clone(), pl, index + 1);
        self.main.prepared = segment.map(|s| (index, s));
        let opened = self
            .main
            .load_segment(&mut self.sh, index, None)
            .and_then(|()| self.check_formats(&v));
        if let Err(e) = opened {
            self.main.replace_playlist(media, old, next);
            self.main.clock = clock;
            return Err(e);
        }
        self.variant = Some(to);
        self.variant_switches += 1;
        log::info!(
            "hls: switched to the {} bit/s variant {:?} on {} at {start:.2} s",
            v.bandwidth,
            v.resolution,
            self.main.label
        );
        Ok(())
    }

    /// Whether the segment just loaded from variant `v` suits the running
    /// decoders: a playlist without `CODECS` does not say so beforehand.
    fn check_formats(&self, v: &Variant) -> Result<()> {
        let declared = !v.codecs.trim().is_empty();
        let now = self.main.current.as_ref().map(SegmentDemuxer::info);
        let video = now.and_then(|i| i.video.as_ref());
        let same_video = match (&self.info.video, video) {
            (Some(a), Some(b)) => {
                a.codec == b.codec && (declared || a.dolby_vision_profile == b.dolby_vision_profile)
            }
            // An audio-only variant.
            _ => declared,
        };
        let audio = now.and_then(|i| i.audio_tracks.get(self.main.audio_index?));
        let same_audio = !self.main.pass_audio
            || match (&self.info.audio, audio) {
                (Some(a), Some(b)) => a.codec == b.codec,
                _ => true,
            };
        if same_video && same_audio {
            Ok(())
        } else {
            Err(err("variant uses other codecs"))
        }
    }

    /// Where a new audio rendition picks up: the end of the last audio
    /// packet handed out, else where playback (re)started.
    fn audio_resume_point(&self) -> f64 {
        self.audio_end.unwrap_or(self.start_point)
    }

    /// Drops a peeked variant packet that is (old) audio.
    fn drop_peeked_audio(&mut self) {
        if self
            .main_peek
            .as_ref()
            .is_some_and(|p| p.kind == TrackKind::Audio)
        {
            self.main_peek = None;
        }
    }

    fn select_rendition(&mut self, idx: usize) -> Result<()> {
        if self.rendition == Some(idx) {
            return Ok(());
        }
        let at = self.audio_resume_point();
        if self.renditions[idx].location.is_some() {
            let anchor = self
                .audio
                .as_ref()
                .and_then(Stream::anchor)
                .or_else(|| self.main.anchor());
            let stream = self.open_rendition_stream(idx, at, anchor)?;
            if let Some(probe) = stream.current.as_ref().and_then(|c| c.info().audio.clone()) {
                let t = &mut self.info.audio_tracks[idx];
                t.codec = probe.codec;
                t.sample_rate = probe.sample_rate;
                t.channels = probe.channels;
                t.extra_data = probe.extra_data;
                t.pcm_format = probe.pcm_format;
            }
            self.audio = Some(stream);
            self.main.pass_audio = false;
        } else {
            self.audio = None;
            self.main.pass_audio = true;
        }
        self.main.audio_id = Some(RENDITION_TRACK_BASE + idx as u32);
        self.audio_peek = None;
        self.audio_done = false;
        self.audio_floor = Some(at);
        self.drop_peeked_audio();
        self.rendition = Some(idx);
        self.info.audio = Some(self.info.audio_tracks[idx].clone());
        Ok(())
    }
}

/// The demuxer of the segment being played.
enum SegmentDemuxer {
    Ts(Box<TsDemuxer>),
    /// fMP4 segment; `offset` seconds map container time to playlist time.
    Mp4 {
        demux: Box<Mp4Demuxer>,
        offset: f64,
    },
    /// Bare audio frames.
    Packed(Box<PackedAudio>),
}

impl SegmentDemuxer {
    fn info(&self) -> &MediaInfo {
        match self {
            SegmentDemuxer::Ts(d) => d.info(),
            SegmentDemuxer::Mp4 { demux, .. } => demux.info(),
            SegmentDemuxer::Packed(p) => p.info(),
        }
    }

    /// Raw 90 kHz timestamp the segment starts at (MPEG-TS and packed audio).
    fn first_timestamp(&self) -> Option<u64> {
        match self {
            SegmentDemuxer::Ts(d) => d.first_timestamp(),
            SegmentDemuxer::Packed(p) => p.first_timestamp(),
            SegmentDemuxer::Mp4 { .. } => None,
        }
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        match self {
            SegmentDemuxer::Ts(d) => d.next_packet(),
            SegmentDemuxer::Mp4 { demux, offset } => Ok(demux.next_packet()?.map(|p| Packet {
                pts_secs: p.pts_secs + *offset,
                dts_secs: p.dts_secs + *offset,
                ..p
            })),
            SegmentDemuxer::Packed(p) => Ok(p.next_packet()),
        }
    }

    fn select_audio_track(&mut self, id: u32) -> Result<()> {
        match self {
            SegmentDemuxer::Ts(d) => d.select_audio_track(id),
            SegmentDemuxer::Mp4 { demux, .. } => demux.select_audio_track(id),
            SegmentDemuxer::Packed(_) => Ok(()),
        }
    }
}

impl Demuxer for HlsDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// Variant and rendition packets interleaved by decode time.
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if self.main_peek.is_none() && !self.main_done {
                self.main_peek = self.main_next()?;
                self.main_done = self.main_peek.is_none();
            }
            if self.audio_peek.is_none() && !self.audio_done {
                if let Some(a) = self.audio.as_mut() {
                    self.audio_peek = a.next_packet(&mut self.sh)?;
                    self.audio_done = self.audio_peek.is_none();
                }
            }
            let take_audio = match (&self.main_peek, &self.audio_peek) {
                (Some(m), Some(a)) => a.dts_secs < m.dts_secs,
                (None, Some(_)) => true,
                _ => false,
            };
            let p = if take_audio {
                self.audio_peek.take()
            } else {
                self.main_peek.take()
            };
            let Some(p) = p else {
                return Ok(None);
            };
            if p.kind == TrackKind::Audio {
                if self.audio_floor.is_some_and(|f| p.pts_secs + 1e-3 < f) {
                    continue;
                }
                self.audio_end = Some(p.pts_secs + p.duration_secs);
            }
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        if let Some(a) = self.audio.as_mut() {
            // Download the rendition's segment while the video's is loaded
            // and scanned for its keyframe. The rendition seeks to that
            // keyframe's time or earlier, nearly always inside the same
            // segment; a different one just discards this download.
            let i = a.playlist.segment_at(time_secs);
            if !a.holds(i) {
                a.prefetch(&mut self.sh, i);
            }
        }
        if !self.main.holds(self.main.playlist.segment_at(time_secs)) {
            self.drop_pending_switch();
        }
        self.main.seek(&mut self.sh, time_secs)?;
        self.main_peek = None;
        self.audio_peek = None;
        self.main_done = false;
        self.audio_done = false;
        self.audio_floor = None;
        self.audio_end = None;
        self.start_point = time_secs;
        if self.audio.is_some() {
            // Line the rendition up with the keyframe the video starts on.
            self.main_peek = self.main_next()?;
            self.main_done = self.main_peek.is_none();
            let at = self
                .main_peek
                .as_ref()
                .filter(|p| p.kind == TrackKind::Video)
                .map_or(time_secs, |p| p.pts_secs.min(time_secs));
            self.start_point = at;
            if let Some(a) = self.audio.as_mut() {
                a.seek(&mut self.sh, at)?;
            }
        }
        Ok(())
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let idx = self
            .info
            .audio_tracks
            .iter()
            .position(|a| a.track_id == track_id)
            .ok_or_else(|| err(format!("no audio track with id {track_id}")))?;
        if !self.renditions.is_empty() {
            return self.select_rendition(idx);
        }
        let seg_id = self
            .main
            .current
            .as_ref()
            .and_then(|c| c.info().audio_tracks.get(idx))
            .map(|a| a.track_id);
        if let (Some(cur), Some(id)) = (self.main.current.as_mut(), seg_id) {
            cur.select_audio_track(id)?;
        }
        self.main.audio_index = Some(idx);
        self.main.audio_id = Some(track_id);
        self.drop_peeked_audio();
        self.info.audio = Some(self.info.audio_tracks[idx].clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::test_util::h264_aac_args;
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::{AudioCodec, TrackKind, VideoCodec};
    use std::process::Command;
    use std::sync::atomic::Ordering;

    fn url(s: &str) -> Location {
        Location::Url(Url::parse(s).unwrap())
    }

    fn media(p: Playlist) -> MediaPlaylist {
        match p {
            Playlist::Media(m) => m,
            Playlist::Master(_) => panic!("expected a media playlist"),
        }
    }

    #[test]
    fn attribute_lists() {
        let a = parse_attributes(
            r#"BANDWIDTH=1280000, CODECS="avc1.4d401f,mp4a.40.2",RESOLUTION=1280x720,name="a=b""#,
        );
        assert_eq!(
            a,
            vec![
                ("BANDWIDTH".into(), "1280000".into()),
                ("CODECS".into(), "avc1.4d401f,mp4a.40.2".into()),
                ("RESOLUTION".into(), "1280x720".into()),
                ("NAME".into(), "a=b".into()),
            ]
        );
        assert!(parse_attributes("").is_empty());
    }

    #[test]
    fn master_playlist_picks_best_h264_hevc_variant() {
        let text = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360,CODECS=\"avc1.42e01e,mp4a.40.2\"\n\
            low/index.m3u8\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"hvc1.1.6.L120.90,mp4a.40.2\"\n\
            https://cdn.example.com/hi/index.m3u8?token=SECRET\n\
            #EXT-X-STREAM-INF:BANDWIDTH=9000000,CODECS=\"mp4v.20.9\"\n\
            /abs/av1.m3u8\n";
        let base = url("http://h.example:8080/live/master.m3u8?sig=XYZ");
        let Playlist::Master(vs) = parse_playlist(text, &base).unwrap() else {
            panic!("master expected");
        };
        assert_eq!(vs.len(), 3);
        assert_eq!(
            vs[0].location,
            url("http://h.example:8080/live/low/index.m3u8")
        );
        assert_eq!(vs[2].location, url("http://h.example:8080/abs/av1.m3u8"));
        assert!(!vs[2].is_playable());
        let best = select_variant(&vs).unwrap();
        assert_eq!(best.bandwidth, 2_500_000);
        assert_eq!(best.resolution, Some((1920, 1080)));
        assert_eq!(
            best.location,
            url("https://cdn.example.com/hi/index.m3u8?token=SECRET")
        );
        // Debug output names the host only.
        let dbg = format!("{vs:?}");
        assert!(
            dbg.contains("cdn.example.com") && !dbg.contains("SECRET") && !dbg.contains("index"),
            "{dbg}"
        );
        // Without playable variants, the best of the rest.
        assert_eq!(select_variant(&vs[2..]).unwrap().bandwidth, 9_000_000);
        assert!(select_variant(&[]).is_none());
    }

    /// Regression: "inf" or "1e30" passed as a target duration, and a live reload then built
    /// its wait from it (`Duration::from_secs_f64` panics), taking the player worker down.
    #[test]
    fn a_target_duration_that_is_no_real_number_of_seconds_is_refused() {
        let base = Location::Path(PathBuf::from("/media/live.m3u8"));
        let list =
            |target: &str| format!("#EXTM3U\n#EXT-X-TARGETDURATION:{target}\n#EXTINF:2,\nseg.ts\n");
        for bad in ["inf", "-inf", "NaN", "1e30", "-4", "four"] {
            assert!(parse_playlist(&list(bad), &base).is_err(), "{bad}");
        }
        for good in ["0", "2", "6.006"] {
            assert!(parse_playlist(&list(good), &base).is_ok(), "{good}");
        }
    }

    #[test]
    fn media_playlist_segments_ranges_and_discontinuities() {
        let text = "\u{feff}#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:4\n\
            #EXT-X-MEDIA-SEQUENCE:7\n\
            #EXTINF:4.0,first\n#EXT-X-BYTERANGE:1000@0\nall.ts\n\
            #EXTINF:3.5,\n#EXT-X-BYTERANGE:500\nall.ts\n\
            #EXT-X-DISCONTINUITY\n#EXTINF:2.25,\nhttps://other.example/x/seg.ts\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\n../up.ts\n#EXT-X-ENDLIST\n";
        let base = Location::Path(PathBuf::from("/media/show/list.m3u8"));
        let m = media(parse_playlist(text, &base).unwrap());
        assert!(m.ended);
        assert_eq!((m.target_duration, m.media_sequence), (4.0, 7));
        let s = &m.segments;
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].location, Location::Path("/media/show/all.ts".into()));
        assert_eq!(
            s[0].byte_range,
            Some(ByteRange {
                offset: 0,
                length: 1000
            })
        );
        assert_eq!(
            s[1].byte_range,
            Some(ByteRange {
                offset: 1000,
                length: 500
            }),
            "continues"
        );
        assert_eq!(s[2].location, url("https://other.example/x/seg.ts"));
        assert_eq!(s[2].byte_range, None);
        assert_eq!(s[3].location, Location::Path("/media/show/../up.ts".into()));
        assert_eq!(
            s.iter().map(|s| s.sequence).collect::<Vec<_>>(),
            [7, 8, 9, 10]
        );
        assert_eq!(
            s.iter().map(|s| s.discontinuity).collect::<Vec<_>>(),
            [0, 0, 1, 1]
        );
        assert_eq!(
            s.iter().map(|s| s.start).collect::<Vec<_>>(),
            [0.0, 4.0, 7.5, 9.75]
        );
        assert_eq!(m.duration(), 10.75);
        assert_eq!(m.segment_at(0.0), 0);
        assert_eq!(m.segment_at(7.4), 1);
        assert_eq!(m.segment_at(7.5), 2);
        assert_eq!(m.segment_at(99.0), 3);
        assert_eq!(m.segment_at(-1.0), 0);

        // Live: no ENDLIST; URL-relative segments keep resolving against the playlist.
        let live = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nseg100.ts?x=1\n";
        let m = media(parse_playlist(live, &url("https://h/a/b/live.m3u8?tok=1")).unwrap());
        assert!(!m.ended);
        assert_eq!(m.segments[0].location, url("https://h/a/b/seg100.ts?x=1"));
        // VOD type without ENDLIST is final too.
        let vod = "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:2,\na.ts\n";
        assert!(media(parse_playlist(vod, &url("https://h/v.m3u8")).unwrap()).ended);
    }

    #[test]
    fn rejects_drm_and_garbage() {
        for method in [
            "SAMPLE-AES",
            "SAMPLE-AES-CTR",
            "AES-128,KEYFORMAT=\"com.apple.streamingkeydelivery\"",
        ] {
            let text = format!(
                "#EXTM3U\n#EXT-X-KEY:METHOD={method},URI=\"https://keys.example/k?token=SECRET\"\n#EXTINF:2,\na.ts\n"
            );
            let e = parse_playlist(&text, &url("https://h/v.m3u8")).unwrap_err();
            assert_eq!(
                e.to_string(),
                "demux error: SAMPLE-AES / DRM-encrypted HLS streams are not supported"
            );
        }
        let master = "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n";
        assert!(parse_playlist(master, &url("https://h/m.m3u8")).is_err());
        let session = "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n";
        assert!(parse_playlist(session, &url("https://h/m.m3u8")).is_ok());
        for bad in [
            "#EXT-X-KEY:METHOD=AES-128",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=1234",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0xZZ",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x000102030405060708090a0b0c0d0e0f00",
        ] {
            let text = format!("#EXTM3U\n{bad}\n#EXTINF:2,\na.ts\n");
            assert!(
                parse_playlist(&text, &url("https://h/v.m3u8")).is_err(),
                "{bad}"
            );
        }
        let no_uri = "#EXTM3U\n#EXT-X-MAP:BYTERANGE=\"10@0\"\n#EXTINF:2,\na.m4s\n";
        assert!(parse_playlist(no_uri, &url("https://h/v.m3u8")).is_err());
        assert!(parse_playlist("hello", &url("https://h/v.m3u8")).is_err());
        assert!(parse_playlist("#EXTM3U\n#EXTINF:x,\na.ts\n", &url("https://h/v.m3u8")).is_err());
        let ftp = "#EXTM3U\n#EXTINF:1,\nftp://h/a.ts\n";
        assert!(parse_playlist(ftp, &url("https://h/v.m3u8")).is_err());
    }

    #[test]
    fn ext_x_map_init_sections() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nold.ts\n\
            #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@16\"\n\
            #EXTINF:2,\n#EXT-X-BYTERANGE:1000@736\nmedia.mp4\n\
            #EXTINF:2,\nseg2.m4s?tok=1\n\
            #EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"https://cdn.example/b/init2.mp4\"\n\
            #EXTINF:1.5,\nseg3.m4s\n#EXT-X-ENDLIST\n";
        let m = media(parse_playlist(text, &url("https://h/a/v.m3u8?sig=1")).unwrap());
        let s = &m.segments;
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].init, None, "TS segments before the map");
        let first = InitSection {
            location: url("https://h/a/init.mp4"),
            byte_range: Some(ByteRange {
                offset: 16,
                length: 720,
            }),
            key: None,
        };
        assert_eq!(s[1].init.as_deref(), Some(&first));
        assert_eq!(
            s[2].init.as_deref(),
            Some(&first),
            "the map applies until replaced"
        );
        assert_eq!(
            s[3].init.as_deref(),
            Some(&InitSection {
                location: url("https://cdn.example/b/init2.mp4"),
                byte_range: None,
                key: None,
            })
        );
        // BYTERANGE without an offset starts at 0.
        let t = "#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"99\"\n#EXTINF:1,\na.m4s\n";
        let m = media(parse_playlist(t, &url("https://h/v.m3u8")).unwrap());
        assert_eq!(
            m.segments[0].init.as_ref().unwrap().byte_range,
            Some(ByteRange {
                offset: 0,
                length: 99
            })
        );
        let bad = "#EXTM3U\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"x@1\"\n#EXTINF:1,\na.m4s\n";
        assert!(parse_playlist(bad, &url("https://h/v.m3u8")).is_err());
    }

    #[test]
    fn audio_renditions_and_codec_choice() {
        let text = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS=\"av01.0.08M.08,mp4a.40.2\",AUDIO=\"ext\"\n\
            av1/ext.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=6000000,CODECS=\"vp09.00.40.08,mp4a.40.2\",AUDIO=\"muxed\"\n\
            vp9/muxed.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000000,CODECS=\"avc1.64001f,mp4a.40.2\"\n\
            h264/plain.m3u8\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"ext\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"ext\",NAME=\"Italiano\",LANGUAGE=\"it\",URI=\"audio/it.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"muxed\",NAME=\"Main\",DEFAULT=YES\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"muxed\",NAME=\"Commentary\",URI=\"audio/c.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",URI=\"subs/en.m3u8\"\n";
        let Playlist::Master(vs) = parse_playlist(text, &url("https://h/m/master.m3u8")).unwrap()
        else {
            panic!("master expected");
        };
        assert!(
            vs.iter().all(Variant::is_playable),
            "AV1 and VP9 are playable"
        );
        assert_eq!(vs[0].audio_group.as_deref(), Some("ext"));
        let names: Vec<&str> = vs[0]
            .audio_renditions
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, ["English", "Italiano"]);
        let en = &vs[0].audio_renditions[0];
        assert!(en.default && en.language == "en");
        assert_eq!(en.location, Some(url("https://h/m/audio/en.m3u8")));
        assert!(vs[0].needs_external_audio());
        // One rendition of the group is muxed in: the variant plays as is.
        assert_eq!(vs[1].audio_renditions.len(), 2);
        assert!(!vs[1].needs_external_audio());
        assert!(!vs[2].needs_external_audio());
        assert!(vs[0].has_separate_audio() && vs[1].has_separate_audio());
        assert!(!vs[2].has_separate_audio());
        // Separate audio is played: the highest-bandwidth playable variant wins.
        assert_eq!(select_variant(&vs).unwrap().bandwidth, 8_000_000);
        assert_eq!(
            vs.iter().map(Variant::video_codec).collect::<Vec<_>>(),
            [
                Some(VideoCodec::Av1),
                Some(VideoCodec::Vp9),
                Some(VideoCodec::H264)
            ]
        );
        // The ABR ladder keeps the same audio group, by bandwidth.
        let (ladder, at) = abr_ladder(&vs, &vs[2]);
        assert_eq!((ladder.len(), at), (1, 0));
        let (ladder, at) = abr_ladder(&vs, &vs[0]);
        assert_eq!((ladder.len(), at), (1, 0));

        // A missing rendition playlist fails without leaking its URI.
        let only_ext = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",URI=\"audio.m3u8?token=SECRET\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS=\"avc1.64001f,mp4a.40.2\",AUDIO=\"a\"\n\
            video.m3u8\n";
        let path = crate::demux::test_util::write_temp("only_ext_audio.m3u8", only_ext).unwrap();
        let e = HlsDemuxer::open_file(&path).unwrap_err().to_string();
        assert!(!e.contains("SECRET"), "{e}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn dolby_vision_variants() {
        let text = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=8000000,CODECS=\"hvc1.2.4.L153.b0,ec-3\",VIDEO-RANGE=PQ\n\
            hdr10.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=9000000,CODECS=\"dvh1.05.06,ec-3\",VIDEO-RANGE=PQ\n\
            p5.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=8500000,CODECS=\"hvc1.2.4.L153.b0,ec-3\",\
            SUPPLEMENTAL-CODECS=\"dvh1.08.07/db4h\",VIDEO-RANGE=HLG\n\
            p84.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=7000000,CODECS=\"dav1.10.09,mp4a.40.2\"\n\
            p10.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"dvav.09.05,mp4a.40.2\"\n\
            p9.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"dvhe.08.06\"\n\
            dvhe.m3u8\n";
        let Playlist::Master(vs) = parse_playlist(text, &url("http://h.example/m.m3u8")).unwrap()
        else {
            panic!("master expected");
        };
        assert!(vs.iter().all(Variant::is_playable));
        assert_eq!(
            vs.iter().map(Variant::video_codec).collect::<Vec<_>>(),
            [
                VideoCodec::Hevc,
                VideoCodec::Hevc,
                VideoCodec::Hevc,
                VideoCodec::Av1,
                VideoCodec::H264,
                VideoCodec::Hevc
            ]
            .map(Some)
        );
        assert_eq!(
            vs.iter()
                .map(Variant::dolby_vision_profile)
                .collect::<Vec<_>>(),
            [None, Some(5), Some(8), Some(10), Some(9), Some(8)]
        );
        assert_eq!(vs[2].supplemental_codecs, "dvh1.08.07/db4h");
        // DV variants rank by bandwidth like any other.
        assert_eq!(select_variant(&vs).unwrap().bandwidth, 9_000_000);
        let (ladder, at) = abr_ladder(&vs, &vs[1]);
        assert_eq!(
            (ladder.len(), ladder[at].dolby_vision_profile()),
            (6, Some(5))
        );
    }

    /// A master playlist naming Dolby Vision over a TS segment whose PMT
    /// says nothing: the playlist's profile reaches the track; a DOVI
    /// descriptor in the segment wins over it.
    #[test]
    fn dolby_vision_profile_from_the_playlist() {
        use crate::demux::ts::test_mux::*;
        for (segment_profile, want) in [(None, Some(8)), (Some(5), Some(5))] {
            let desc = segment_profile.map_or_else(Vec::new, |p: u8| {
                vec![0xB0, 5, 1, 0, p << 1, (6 << 3) | 0b101, 0]
            });
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            m.psi(0x1000, &pmt(0x100, &[(0x24, 0x100, desc)]));
            for i in 0..3u64 {
                let pts = 90_000 + i * 3600;
                let au = [0, 0, 0, 1, 0x26, 0x01, 0xAF, 0x80];
                m.data_with_pcr(
                    0x100,
                    &pes(0xE0, Some(pts), None, &au, false),
                    pts - 9000,
                    false,
                );
            }
            let name = format!("dv_seg_{}.ts", segment_profile.unwrap_or(0));
            let seg = crate::demux::test_util::write_temp(&name, "").unwrap();
            std::fs::write(&seg, &m.out).unwrap();
            let master = format!(
                "#EXTM3U\n\
                #EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS=\"hvc1.2.4.L153.b0\",\
                SUPPLEMENTAL-CODECS=\"dvh1.08.06/db1p\"\n\
                dv_media_{0}.m3u8\n",
                segment_profile.unwrap_or(0)
            );
            let media_text = format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:0.12,\n{name}\n#EXT-X-ENDLIST\n"
            );
            crate::demux::test_util::write_temp(
                &format!("dv_media_{}.m3u8", segment_profile.unwrap_or(0)),
                &media_text,
            )
            .unwrap();
            let list = crate::demux::test_util::write_temp(
                &format!("dv_master_{}.m3u8", segment_profile.unwrap_or(0)),
                &master,
            )
            .unwrap();
            let d = HlsDemuxer::open_file(&list).unwrap();
            let v = d.info().video.clone().unwrap();
            assert_eq!((v.codec, v.dolby_vision_profile), (VideoCodec::Hevc, want));
        }
    }

    /// A 3 s H.264 + AAC VOD HLS rendition in its own temp directory:
    /// (directory, media playlist text). `None` without ffmpeg.
    fn hls_sample(name: &str, extra: &[&str]) -> Option<(PathBuf, String)> {
        hls_sample_named(name, extra, "seg%d.ts")
    }

    fn hls_sample_named(name: &str, extra: &[&str], segments: &str) -> Option<(PathBuf, String)> {
        hls_sample_with(name, extra, segments, |a| {
            a.replace("duration=2", "duration=3")
        })
    }

    /// The per-test directory for `name`.
    fn sample_dir(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("veylo-demux-test-{}", std::process::id()))
            .join(name)
    }

    /// Like [`hls_sample_named`], with each standard input argument mapped
    /// through `input` (duration, picture size).
    fn hls_sample_with(
        name: &str,
        extra: &[&str],
        segments: &str,
        input: impl Fn(&str) -> String,
    ) -> Option<(PathBuf, String)> {
        let dir = sample_dir(name);
        std::fs::create_dir_all(&dir).ok()?;
        let input: Vec<String> = h264_aac_args().into_iter().map(input).collect();
        let seg = dir.join(segments);
        let out = dir.join("media.m3u8");
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(&input)
            .args(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"])
            .args(extra)
            .arg("-hls_segment_filename")
            .arg(&seg)
            .arg(&out)
            .status()
            .ok()?;
        if !status.success() {
            eprintln!("ffmpeg could not produce HLS {name}; skipping");
            return None;
        }
        let text = std::fs::read_to_string(&out).ok()?;
        Some((dir, text))
    }

    fn collect(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            out.push(p);
        }
        out
    }

    /// Files of a rendition, keyed by `prefix` + file name.
    fn routes(dir: &Path, prefix: &str) -> Vec<(String, Vec<u8>)> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .map(|p| {
                let name = p.file_name().unwrap().to_str().unwrap().to_string();
                (format!("{prefix}{name}"), std::fs::read(&p).unwrap())
            })
            .collect()
    }

    /// Video timestamps stay continuous across segment boundaries.
    fn check_continuous(all: &[Packet], frames: usize) {
        let video: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Video).collect();
        assert_eq!(video.len(), frames);
        assert!(video[0].is_keyframe);
        assert!(
            video.windows(2).all(|w| w[1].dts_secs > w[0].dts_secs),
            "dts increase"
        );
        let mut pts: Vec<f64> = video.iter().map(|p| p.pts_secs).collect();
        pts.sort_by(f64::total_cmp);
        assert!(pts[0] >= 0.0 && pts[0] < 0.2, "first pts {}", pts[0]);
        for w in pts.windows(2) {
            assert!((w[1] - w[0] - 0.04).abs() < 0.002, "frame spacing {w:?}");
        }
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(audio.len() >= 135, "audio packets {}", audio.len());
        for w in audio.windows(2) {
            assert!(
                (w[1].pts_secs - w[0].pts_secs - 1024.0 / 48000.0).abs() < 2e-3,
                "{w:?}"
            );
        }
    }

    #[test]
    fn hls_vod_master_over_http_and_local() {
        let Some((dir, media_text)) = hls_sample("vod", &[]) else {
            return;
        };
        let local_list = dir.join("media.m3u8");
        let pl = media(parse_playlist(&media_text, &Location::Path(local_list.clone())).unwrap());
        assert!(pl.ended && pl.segments.len() >= 3, "{media_text}");

        let master = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=80x60,CODECS=\"avc1.42c00d,mp4a.40.2\"\n\
            lo/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=160x120,CODECS=\"avc1.64000b,mp4a.40.2\"\n\
            hi/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"mp4v.20.9\"\n\
            mpeg4/media.m3u8\n";
        let mut files = routes(&dir, "/hls/hi/");
        files.push(("/hls/master.m3u8".into(), master.as_bytes().to_vec()));
        let opts = ServerOptions {
            required_header: Some(("x-test-auth".into(), "abc".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            opts,
        );
        let master_url = server.url("/hls/master.m3u8?token=PRIVATE");
        let headers = vec![("X-Test-Auth".to_string(), "abc".to_string())];

        // Missing header: the error names neither the path nor the token.
        let e = crate::demux::open_source(&master_url, &[])
            .err()
            .expect("header required");
        let msg = e.to_string();
        assert!(msg.contains("403") && msg.contains("127.0.0.1"), "{msg}");
        assert!(
            !msg.contains("PRIVATE") && !msg.contains("master") && !msg.contains("hls"),
            "{msg}"
        );

        let mut http = crate::demux::open_source(&master_url, &headers).expect("open HLS");
        let info = http.info().clone();
        let v = info.video.as_ref().unwrap();
        assert_eq!(
            (v.codec.clone(), v.width, v.height),
            (VideoCodec::H264, 160, 120)
        );
        let a = info.audio.as_ref().unwrap();
        assert_eq!(
            (a.codec.clone(), a.sample_rate, a.channels),
            (AudioCodec::Aac, 48000, 2)
        );
        assert!((info.duration_secs - pl.duration()).abs() < 1e-9);
        assert!((info.duration_secs - 3.0).abs() < 0.1);
        let all = collect(&mut *http);
        check_continuous(&all, 75);

        // The local playlist yields the very same packets.
        let mut local = crate::demux::open_source(local_list.to_str().unwrap(), &[]).unwrap();
        assert_eq!(local.info(), http.info());
        assert_eq!(collect(&mut *local), all);

        // Seeking fetches only the segment holding the target (plus the
        // background prefetch of the one after it).
        let mut d = HlsDemuxer::open_url(&master_url, &headers).unwrap();
        collect(&mut d);
        let want = pl.segment_at(1.5);
        assert!(want > 0);
        d.wait_prefetch_settled();
        let gets = server.state.gets.load(Ordering::SeqCst);
        let fetched = d.segments_fetched();
        d.seek(1.5).unwrap();
        assert_eq!(d.current_segment(), Some(want));
        assert_eq!(d.segments_fetched() - fetched, 1);
        d.wait_prefetch_settled();
        assert_eq!(
            server.state.gets.load(Ordering::SeqCst) - gets,
            1 + usize::from(want + 1 < pl.segments.len()),
            "one GET, plus the prefetch"
        );
        let rest = collect(&mut d);
        let first = rest.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!(first.is_keyframe);
        let seg_start = pl.segments[want].start;
        assert!(
            first.pts_secs <= 1.5 && first.pts_secs >= seg_start - 0.05,
            "at {}",
            first.pts_secs
        );
        // Same timeline as linear playback: the rest matches the full run.
        let at = all
            .iter()
            .position(|p| p == first)
            .expect("same packet in the full run");
        let tail: Vec<&Packet> = all[at..]
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .collect();
        let got: Vec<&Packet> = rest.iter().filter(|p| p.kind == TrackKind::Video).collect();
        assert_eq!(got, tail);

        d.seek(0.0).unwrap();
        assert_eq!(d.current_segment(), Some(0));
        assert_eq!(collect(&mut d), all);
        d.seek(100.0).unwrap();
        assert_eq!(d.current_segment(), Some(pl.segments.len() - 1));
        assert!(d.select_audio_track(a.track_id).is_ok());
        assert!(d.select_audio_track(9999).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hls_prefetches_next_segment_and_seek_discards_stale() {
        let Some((dir, text)) = hls_sample("prefetch", &[]) else {
            return;
        };
        let pl = media(parse_playlist(&text, &Location::Path(dir.join("media.m3u8"))).unwrap());
        let n = pl.segments.len();
        assert!(n >= 3, "{text}");
        let files = routes(&dir, "/p/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let gets = || server.state.gets.load(Ordering::SeqCst);

        // Opening loads segment 0 and prefetches segment 1 in the background.
        let mut d = HlsDemuxer::open_url(&server.url("/p/media.m3u8?token=PRIVATE"), &[]).unwrap();
        d.wait_prefetch_settled();
        assert_eq!(gets(), 3, "playlist, segment 0, prefetched segment 1");
        assert_eq!((d.segments_fetched(), d.prefetch_hits()), (1, 0));

        // Crossing into segment 1 takes the prefetched copy: no GET for it at
        // the boundary, only the background prefetch of segment 2 afterwards.
        while d.current_segment() == Some(0) {
            d.next_packet().unwrap().expect("segment 0 has packets");
        }
        assert_eq!(d.current_segment(), Some(1));
        assert_eq!((d.segments_fetched(), d.prefetch_hits()), (2, 1));
        d.wait_prefetch_settled();
        assert_eq!(gets(), 4, "only segment 2 was fetched");

        // Linear playback to the end is served entirely by the prefetcher.
        let mut packets = 0;
        while d.next_packet().unwrap().is_some() {
            packets += 1;
        }
        assert!(packets > 0);
        d.wait_prefetch_settled();
        assert_eq!(d.segments_fetched(), n as u64);
        assert_eq!(d.prefetch_hits(), n as u64 - 1);
        assert_eq!(gets(), 1 + n, "every segment fetched exactly once");

        // A seek to segment 0 fetches it directly and prefetches segment 1;
        // a seek to the last segment then discards that stale prefetch.
        d.seek(0.0).unwrap();
        d.wait_prefetch_settled();
        assert_eq!(gets(), 1 + n + 2);
        let hits = d.prefetch_hits();
        d.seek(pl.segments[n - 1].start + 0.1).unwrap();
        assert_eq!(d.current_segment(), Some(n - 1));
        assert_eq!(d.prefetch_hits(), hits, "stale segment 1 not used");
        d.wait_prefetch_settled();
        assert_eq!(gets(), 1 + n + 3, "last segment fetched, nothing after it");
        assert_eq!(d.segments_fetched(), n as u64 + 2);
        let first = d.next_packet().unwrap().unwrap();
        assert!(
            first.pts_secs >= pl.segments[n - 1].start - 0.05,
            "at {}",
            first.pts_secs
        );

        // A seek into the prefetched segment uses it without another GET.
        d.seek(0.0).unwrap();
        d.wait_prefetch_settled();
        let before = gets();
        d.seek(pl.segments[1].start + 0.01).unwrap();
        assert_eq!(d.current_segment(), Some(1));
        assert_eq!(d.prefetch_hits(), hits + 1);
        d.wait_prefetch_settled();
        assert_eq!(gets(), before + 1, "only segment 2 was prefetched");

        // Dropping with a prefetch queued stops and joins the thread promptly.
        d.seek(0.0).unwrap();
        let t = Instant::now();
        drop(d);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hls_single_file_byte_ranges() {
        let Some((dir, text)) = hls_sample("single", &["-hls_flags", "single_file"]) else {
            return;
        };
        let list = dir.join("media.m3u8");
        let pl = media(parse_playlist(&text, &Location::Path(list.clone())).unwrap());
        assert!(pl.segments.len() >= 3);
        assert!(pl.segments.iter().all(|s| s.byte_range.is_some()), "{text}");
        assert!(pl
            .segments
            .windows(2)
            .all(|w| w[0].location == w[1].location));

        let mut local = HlsDemuxer::open_file(&list).unwrap();
        let all = collect(&mut local);
        check_continuous(&all, 75);

        let files = routes(&dir, "/br/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut http = crate::demux::open_source(&server.url("/br/media.m3u8"), &[]).unwrap();
        assert_eq!(collect(&mut *http), all);
        http.seek(2.2).unwrap();
        let first = http.next_packet().unwrap().unwrap();
        assert!(first.pts_secs > 1.5, "at {}", first.pts_secs);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hls_fmp4_segments_with_ext_x_map() {
        let Some((dir, text)) = hls_sample_named(
            "fmp4",
            &[
                "-hls_segment_type",
                "fmp4",
                "-hls_fmp4_init_filename",
                "init.mp4",
            ],
            "seg%d.m4s",
        ) else {
            return;
        };
        assert!(text.contains("#EXT-X-MAP"), "{text}");
        let list = dir.join("media.m3u8");
        let pl = media(parse_playlist(&text, &Location::Path(list.clone())).unwrap());
        assert!(pl.segments.len() >= 3, "{text}");
        assert!(pl.segments.iter().all(|s| s.init.is_some()));

        let mut local = HlsDemuxer::open_file(&list).unwrap();
        let info = local.info().clone();
        let v = info.video.as_ref().unwrap();
        assert_eq!(
            (v.codec.clone(), v.width, v.height),
            (VideoCodec::H264, 160, 120)
        );
        let a = info.audio.as_ref().unwrap();
        assert_eq!(
            (a.codec.clone(), a.sample_rate, a.channels),
            (AudioCodec::Aac, 48000, 2)
        );
        assert!(
            (info.duration_secs - 3.0).abs() < 0.1,
            "{}",
            info.duration_secs
        );
        let all = collect(&mut local);
        check_continuous(&all, 75);

        // Over HTTP: the same packets; the init section is fetched once.
        let files = routes(&dir, "/f/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut http =
            HlsDemuxer::open_url(&server.url("/f/media.m3u8?token=PRIVATE"), &[]).unwrap();
        assert_eq!(collect(&mut http), all);
        http.wait_prefetch_settled();
        assert_eq!(
            server.state.gets.load(Ordering::SeqCst),
            1 + 1 + pl.segments.len(),
            "playlist, init once, every segment once"
        );

        // Seeking lands on the timeline of linear playback.
        let want = pl.segment_at(2.2);
        http.seek(2.2).unwrap();
        assert_eq!(http.current_segment(), Some(want));
        let rest = collect(&mut http);
        let first = rest.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!(
            first.is_keyframe && first.pts_secs <= 2.2 + 1e-6,
            "at {}",
            first.pts_secs
        );
        assert!(all.contains(first), "same packet as linear playback");
        // A step inside the loaded segment gives what loading it anew gives.
        for at in [0.0, 0.9] {
            http.seek(2.9).unwrap();
            http.seek(at).unwrap();
            let anew = collect(&mut http);
            http.seek(0.0).unwrap();
            for _ in 0..40 {
                http.next_packet().unwrap().unwrap();
            }
            let fetched = http.segments_fetched();
            http.seek(at).unwrap();
            assert_eq!(http.segments_fetched(), fetched);
            assert_eq!(collect(&mut http), anew, "at {at}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hls_playlist_without_extension_is_sniffed() {
        let Some((dir, text)) = hls_sample("sniff", &[]) else {
            return;
        };
        let mut files = routes(&dir, "/s/");
        files.push(("/s/playlist".into(), text.into_bytes()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut d = crate::demux::open_url(&server.url("/s/playlist?x=1"), &[]).unwrap();
        assert!((d.info().duration_secs - 3.0).abs() < 0.1);
        check_continuous(&collect(&mut *d), 75);
        // A missing segment fails with the host only.
        let server = TestServer::start(
            vec![(
                "/m/media.m3u8",
                files
                    .iter()
                    .find(|f| f.0 == "/s/playlist")
                    .unwrap()
                    .1
                    .clone(),
            )],
            ServerOptions::default(),
        );
        let e = HlsDemuxer::open_url(&server.url("/m/media.m3u8?token=PRIVATE"), &[]).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("404") && msg.contains("segment 0"), "{msg}");
        assert!(!msg.contains("PRIVATE") && !msg.contains("seg0"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn key_tags_ivs_and_resets() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:5\n\
            #EXTINF:2,\nclear.ts\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example/k1?token=SECRET\",IV=0x000102030405060708090A0B0C0D0E0F\n\
            #EXTINF:2,\na.ts\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"k2.bin\",KEYFORMAT=\"identity\"\n\
            #EXTINF:2,\nb.ts\n\
            #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nc.m4s\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nd.m4s\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"k2.bin\",IV=0X1\n#EXTINF:2,\ne.m4s\n";
        let m = media(parse_playlist(text, &url("https://h/v/list.m3u8")).unwrap());
        let s = &m.segments;
        assert_eq!(s.len(), 6);
        assert_eq!(s[0].key, None);
        let k1 = SegmentKey {
            uri: url("https://keys.example/k1?token=SECRET"),
            iv: core::array::from_fn(|i| i as u8),
        };
        assert_eq!(s[1].key.as_deref(), Some(&k1));
        let seq_iv = |n: u8| {
            let mut iv = [0u8; 16];
            iv[15] = n;
            iv
        };
        let k2 = |iv| SegmentKey {
            uri: url("https://h/v/k2.bin"),
            iv,
        };
        assert_eq!(
            s[2].key.as_deref(),
            Some(&k2(seq_iv(7))),
            "sequence number as IV"
        );
        assert_eq!(s[3].key.as_deref(), Some(&k2(seq_iv(8))));
        // The init section is under the key in effect where #EXT-X-MAP
        // appears, with the next segment's sequence number as IV.
        assert_eq!(s[3].init.as_ref().unwrap().key, Some(k2(seq_iv(8))));
        assert_eq!(s[4].key, None, "METHOD=NONE ends encryption");
        assert_eq!(s[4].init, s[3].init);
        assert_eq!(
            s[5].key.as_deref(),
            Some(&k2(seq_iv(1))),
            "short IV is zero-extended"
        );
        assert_eq!(sequence_iv(0x0102), {
            let mut iv = [0u8; 16];
            iv[14..].copy_from_slice(&[1, 2]);
            iv
        });
        // Debug output names hosts only: no key path, token or IV.
        let dbg = format!("{s:?}");
        assert!(
            dbg.contains("keys.example") && !dbg.contains("SECRET") && !dbg.contains("k1"),
            "{dbg}"
        );
    }

    fn choice(bandwidth: u64, compatible: bool) -> AbrChoice {
        AbrChoice {
            bandwidth,
            compatible,
        }
    }

    #[test]
    fn abr_steps_down_on_low_throughput() {
        let ladder = [
            choice(300_000, true),
            choice(900_000, true),
            choice(2_000_000, true),
            choice(5_000_000, true),
        ];
        let mut abr = Abr::default();
        assert_eq!(abr.decide(&ladder, 2, false), None, "no estimate yet");
        abr.record(150_000, 1.0); // 1.2 Mbit/s
        assert_eq!(abr.ema_bps, Some(1_200_000.0));
        // 1.2 Mbit/s < 1.15 x 2 Mbit/s: the best rung it sustains (900k x 1.15).
        assert_eq!(abr.decide(&ladder, 2, false), Some(1));
        // Enough for the current rung: stay.
        assert_eq!(abr.decide(&ladder, 1, false), None);
        // Nothing lower fits: the lowest.
        abr.pinned_bps = Some(100_000.0);
        assert_eq!(abr.decide(&ladder, 3, false), Some(0));
        assert_eq!(abr.decide(&ladder, 0, false), None, "already lowest");
        // A retried / slower-than-real-time download steps down despite the average.
        abr.pinned_bps = Some(10_000_000.0);
        assert_eq!(abr.decide(&ladder, 2, true), Some(1));
        // The average moves 30% toward each sample.
        let mut abr = Abr::default();
        abr.record(125_000, 1.0);
        abr.record(250_000, 1.0);
        assert!((abr.ema_bps.unwrap() - 1_300_000.0).abs() < 1e-6);
        abr.record(1, 0.0);
        assert!(abr.ema_bps.unwrap().is_finite());
    }

    #[test]
    fn abr_steps_up_after_hysteresis() {
        let ladder = [
            choice(300_000, true),
            choice(900_000, true),
            choice(2_000_000, true),
        ];
        let mut abr = Abr {
            pinned_bps: Some(3_300_000.0),
            ..Abr::default()
        };
        // Room for 1.6 x 2 Mbit/s: two boundaries in a row before switching.
        assert_eq!(abr.decide(&ladder, 0, false), None);
        assert_eq!(abr.decide(&ladder, 0, false), Some(2));
        // A boundary without room resets the streak.
        assert_eq!(abr.decide(&ladder, 0, false), None);
        abr.pinned_bps = Some(1_100_000.0); // stays on 300k, no room for 1.6 x 900k
        assert_eq!(abr.decide(&ladder, 0, false), None);
        abr.pinned_bps = Some(3_300_000.0);
        assert_eq!(abr.decide(&ladder, 0, false), None, "streak restarted");
        assert_eq!(abr.decide(&ladder, 0, false), Some(2));
        // Between 1.15x and 1.6x: neither up nor down.
        abr.pinned_bps = Some(1_200_000.0);
        for _ in 0..4 {
            assert_eq!(abr.decide(&ladder, 1, false), None);
        }
        // A step down resets the streak too.
        abr.pinned_bps = Some(5_000_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), None);
        abr.pinned_bps = Some(500_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), Some(0));
        abr.pinned_bps = Some(5_000_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), None);
        assert_eq!(abr.decide(&ladder, 1, false), Some(2));
    }

    #[test]
    fn abr_never_crosses_video_codecs() {
        // 900k and 5M are another codec (e.g. HEVC under an H.264 decoder).
        let ladder = [
            choice(300_000, true),
            choice(900_000, false),
            choice(2_000_000, true),
            choice(5_000_000, false),
        ];
        let mut abr = Abr {
            pinned_bps: Some(1_100_000.0),
            ..Abr::default()
        };
        // 900k would fit, but only the compatible 300k is a candidate.
        assert_eq!(abr.decide(&ladder, 2, false), Some(0));
        abr.pinned_bps = Some(50_000_000.0);
        assert_eq!(abr.decide(&ladder, 0, false), None);
        assert_eq!(abr.decide(&ladder, 0, false), Some(2), "not the 5M rung");
        assert_eq!(abr.decide(&ladder, 2, false), None);
        assert_eq!(
            abr.decide(&ladder, 2, false),
            None,
            "nothing compatible above"
        );
        let only = [choice(300_000, false), choice(900_000, true)];
        abr.pinned_bps = Some(1.0);
        assert_eq!(abr.decide(&only, 1, false), None);
    }

    #[test]
    fn parameter_sets_go_in_band() {
        // avcC: 1 SPS (4 bytes), 1 PPS (2 bytes), 4-byte lengths.
        let avcc = [
            1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 1, 2, 3, 1, 0, 2, 0x68, 9,
        ];
        assert_eq!(
            avcc_parameter_sets(&avcc).unwrap(),
            vec![vec![0x67, 1, 2, 3], vec![0x68, 9]]
        );
        assert_eq!(
            parameter_set_nals(&VideoCodec::H264, &avcc, 2).unwrap(),
            vec![0, 4, 0x67, 1, 2, 3, 0, 2, 0x68, 9]
        );
        assert!(avcc_parameter_sets(&avcc[..10]).is_none());
        assert!(parameter_set_nals(&VideoCodec::Vp9, &avcc, 4).is_none());
        assert_eq!(
            relength_nals(&[0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41], 4, 2).unwrap(),
            vec![0, 2, 0x65, 1, 0, 1, 0x41]
        );
        assert!(relength_nals(&[0, 0, 0, 9, 1], 4, 2).is_none());
    }

    /// An AES-128 encrypted H.264 + AAC MPEG-TS rendition made by ffmpeg
    /// (`-hls_key_info_file`); the key URI carries a secret token.
    fn encrypted_ts_sample(
        name: &str,
        key: &[u8; 16],
        iv: Option<&str>,
    ) -> Option<(PathBuf, String)> {
        let dir = sample_dir(name);
        std::fs::create_dir_all(&dir).ok()?;
        let key_path = dir.join("key.bin");
        std::fs::write(&key_path, key).ok()?;
        let info = dir.join("key.info");
        let mut text = format!("key.bin?token=SECRET\n{}\n", key_path.display());
        if let Some(iv) = iv {
            text.push_str(iv);
            text.push('\n');
        }
        std::fs::write(&info, text).ok()?;
        let info = info.to_str()?.to_string();
        let out = hls_sample(name, &["-hls_key_info_file", &info]);
        let _ = std::fs::remove_file(dir.join("key.info"));
        out
    }

    #[test]
    fn hls_aes128_ts_segments_from_ffmpeg() {
        let key: [u8; 16] = core::array::from_fn(|i| (i * 17 + 5) as u8);
        for (name, iv) in [
            ("aes_iv", Some("00112233445566778899aabbccddeeff")),
            ("aes_seq", None),
        ] {
            let Some((dir, text)) = encrypted_ts_sample(name, &key, iv) else {
                return;
            };
            assert!(text.contains("METHOD=AES-128"), "{text}");
            let pl = media(parse_playlist(&text, &Location::Path(dir.join("media.m3u8"))).unwrap());
            assert!(pl.segments.len() >= 3);
            assert!(pl.segments.iter().all(|s| s.key.is_some()), "{text}");
            if iv.is_some() {
                assert_eq!(
                    pl.segments[1].key.as_ref().unwrap().iv,
                    parse_iv("0x00112233445566778899aabbccddeeff").unwrap()
                );
            }
            let seg0 = std::fs::read(dir.join("seg0.ts")).unwrap();
            assert_eq!(seg0.len() % 16, 0);
            assert!(
                !(seg0[0] == 0x47 && seg0[188] == 0x47 && seg0[376] == 0x47),
                "segments are encrypted"
            );

            let files = routes(&dir, "/e/");
            let opts = ServerOptions {
                required_header: Some(("x-test-auth".into(), "abc".into())),
                ..ServerOptions::default()
            };
            let server = TestServer::start(
                files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
                opts,
            );
            let headers = vec![("X-Test-Auth".to_string(), "abc".to_string())];
            let list = server.url("/e/media.m3u8?token=PRIVATE");
            let mut d = HlsDemuxer::open_url(&list, &headers).expect("open encrypted HLS");
            let all = collect(&mut d);
            check_continuous(&all, 75);
            d.wait_prefetch_settled();
            // The key is fetched once (with the auth header) for every segment.
            assert_eq!(d.key_fetches(), 1);
            assert_eq!(
                server.state.gets.load(Ordering::SeqCst),
                1 + 1 + pl.segments.len(),
                "playlist, key once, every segment once"
            );
            d.seek(1.5).unwrap();
            let first = d.next_packet().unwrap().unwrap();
            assert!(all.contains(&first), "seek lands on the same packets");

            // A wrong key fails cleanly, naming neither key URI nor token.
            let mut wrong = files.clone();
            for (path, data) in &mut wrong {
                if path.ends_with("key.bin") {
                    *data = vec![0x5A; 16];
                }
            }
            let server = TestServer::start(
                wrong.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
                ServerOptions::default(),
            );
            let e = HlsDemuxer::open_url(&server.url("/e/media.m3u8"), &[]).unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("segment 0"), "{msg}");
            assert!(!msg.contains("SECRET") && !msg.contains("key.bin"), "{msg}");
            // A key of the wrong size is refused.
            for (path, data) in &mut wrong {
                if path.ends_with("key.bin") {
                    *data = vec![1; 15];
                }
            }
            let server = TestServer::start(
                wrong.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
                ServerOptions::default(),
            );
            let msg = HlsDemuxer::open_url(&server.url("/e/media.m3u8"), &[])
                .unwrap_err()
                .to_string();
            assert!(msg.contains("15 bytes, expected 16"), "{msg}");
            assert!(!msg.contains("SECRET") && !msg.contains("key.bin"), "{msg}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn hls_aes128_fmp4_with_encrypted_init_section() {
        let Some((dir, text)) = hls_sample_named(
            "aes_fmp4",
            &[
                "-hls_segment_type",
                "fmp4",
                "-hls_fmp4_init_filename",
                "init.mp4",
            ],
            "seg%d.m4s",
        ) else {
            return;
        };
        let plain = collect(&mut HlsDemuxer::open_file(&dir.join("media.m3u8")).unwrap());
        check_continuous(&plain, 75);
        let key: [u8; 16] = core::array::from_fn(|i| 0xA0 ^ i as u8);
        let explicit: [u8; 16] = core::array::from_fn(|i| (i * 3) as u8);
        let enc_dir = sample_dir("aes_fmp4_enc");
        std::fs::create_dir_all(&enc_dir).unwrap();
        std::fs::write(enc_dir.join("key.bin"), key).unwrap();
        // The init section and segment 0 use the explicit IV; later segments
        // their sequence numbers (#EXT-X-MEDIA-SEQUENCE is 0).
        let mut out = String::new();
        let mut segment = 0u64;
        let mut iv = explicit;
        for line in text.lines() {
            if line.starts_with("#EXT-X-MAP") {
                out.push_str(
                    "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x000306090C0F1215181B1E2124272A2D\n",
                );
                let init = std::fs::read(dir.join("init.mp4")).unwrap();
                std::fs::write(
                    enc_dir.join("init.mp4"),
                    aes128::cbc_encrypt(&key, &iv, &init),
                )
                .unwrap();
            } else if !line.starts_with('#') && !line.is_empty() {
                if segment == 1 {
                    out.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n");
                }
                if segment >= 1 {
                    iv = sequence_iv(segment);
                }
                let data = std::fs::read(dir.join(line)).unwrap();
                std::fs::write(enc_dir.join(line), aes128::cbc_encrypt(&key, &iv, &data)).unwrap();
                segment += 1;
            }
            out.push_str(line);
            out.push('\n');
        }
        std::fs::write(enc_dir.join("media.m3u8"), &out).unwrap();
        let pl = media(parse_playlist(&out, &Location::Path(enc_dir.join("media.m3u8"))).unwrap());
        assert_eq!(
            pl.segments[0]
                .init
                .as_ref()
                .unwrap()
                .key
                .as_ref()
                .unwrap()
                .iv,
            explicit
        );
        assert!(pl.segments.iter().all(|s| s.key.is_some()));

        // Local files and HTTP decrypt to the very same packets.
        let mut local = HlsDemuxer::open_file(&enc_dir.join("media.m3u8")).unwrap();
        assert_eq!(collect(&mut local), plain);
        let files = routes(&enc_dir, "/x/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut http = HlsDemuxer::open_url(&server.url("/x/media.m3u8"), &[]).unwrap();
        assert_eq!(http.info(), local.info());
        assert_eq!(collect(&mut http), plain);
        assert_eq!(http.key_fetches(), 1);
        http.seek(2.2).unwrap();
        let first = http.next_packet().unwrap().unwrap();
        assert!(plain.contains(&first));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&enc_dir);
    }

    /// ffmpeg HLS with one video-only variant and two separate AAC audio
    /// renditions ("eng" 440 Hz default, "ita" 880 Hz): the directory.
    fn separate_audio_sample(name: &str) -> Option<PathBuf> {
        let dir = sample_dir(name);
        std::fs::create_dir_all(&dir).ok()?;
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc=size=160x120:rate=25:duration=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3"])
            .args(["-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000:duration=3"])
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:a"])
            .args(["-c:v", "libx264", "-g", "10", "-keyint_min", "10", "-sc_threshold", "0"])
            .args(["-bf", "2", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ac", "2"])
            .args(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"])
            .args([
                "-var_stream_map",
                "v:0,agroup:aud a:0,agroup:aud,language:eng,default:yes a:1,agroup:aud,language:ita",
                "-master_pl_name",
                "master.m3u8",
                "-hls_segment_filename",
            ])
            .arg(dir.join("seg_%v_%d.ts"))
            .arg(dir.join("out_%v.m3u8"))
            .status()
            .ok()?;
        if !status.success() || !dir.join("master.m3u8").exists() {
            eprintln!("ffmpeg could not produce separate audio renditions; skipping");
            return None;
        }
        Some(dir)
    }

    #[test]
    fn hls_separate_audio_renditions() {
        let Some(dir) = separate_audio_sample("renditions") else {
            return;
        };
        let master = std::fs::read_to_string(dir.join("master.m3u8")).unwrap();
        let Playlist::Master(vs) =
            parse_playlist(&master, &Location::Path(dir.join("master.m3u8"))).unwrap()
        else {
            panic!("master expected: {master}");
        };
        assert_eq!(vs.len(), 1, "{master}");
        let rs = &vs[0].audio_renditions;
        assert_eq!(rs.len(), 2, "{master}");
        assert_eq!(
            rs.iter()
                .map(|r| (r.language.as_str(), r.default, r.channels))
                .collect::<Vec<_>>(),
            // FFmpeg 7+ writes CHANNELS; 6.1 (Ubuntu 24.04) leaves it out.
            {
                let ch = master.contains("CHANNELS=").then_some(2);
                [("eng", true, ch), ("ita", false, ch)]
            }
        );
        assert!(vs[0].has_separate_audio());
        let audio_list = |r: &Rendition| match r.location.as_ref().unwrap() {
            Location::Path(p) => p.clone(),
            Location::Url(_) => unreachable!(),
        };
        // Each rendition's audio, played alone.
        let alone = |r: &Rendition| -> Vec<Vec<u8>> {
            let mut d = HlsDemuxer::open_file(&audio_list(r)).unwrap();
            collect(&mut d)
                .into_iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.data)
                .collect()
        };
        let (eng, ita) = (alone(&rs[0]), alone(&rs[1]));
        assert!(eng.len() >= 135 && ita.len() >= 135);

        let files = routes(&dir, "/r/");
        let opts = ServerOptions {
            required_header: Some(("x-test-auth".into(), "abc".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            opts,
        );
        let headers = vec![("X-Test-Auth".to_string(), "abc".to_string())];
        let mut d = HlsDemuxer::open_url(&server.url("/r/master.m3u8?token=PRIVATE"), &headers)
            .expect("open separate audio");
        let info = d.info().clone();
        assert_eq!(info.video.as_ref().unwrap().codec, VideoCodec::H264);
        assert_eq!(info.audio_tracks.len(), 2);
        let (t0, t1) = (&info.audio_tracks[0], &info.audio_tracks[1]);
        assert_eq!(
            (t0.track_id, t1.track_id),
            (RENDITION_TRACK_BASE, RENDITION_TRACK_BASE + 1)
        );
        assert_eq!((t0.lang.as_str(), t1.lang.as_str()), ("eng", "ita"));
        assert_eq!(
            (t0.title.as_str(), t1.title.as_str()),
            (rs[0].name.as_str(), rs[1].name.as_str())
        );
        assert!(t0.default && !t1.default);
        assert_eq!(
            (t0.codec.clone(), t0.sample_rate, t0.channels),
            (AudioCodec::Aac, 48000, 2)
        );
        assert_eq!(info.audio.as_ref(), Some(t0));
        assert!((info.duration_secs - 3.0).abs() < 0.1);

        // Video and the default rendition, interleaved by decode time.
        let all = collect(&mut d);
        assert!(
            all.windows(2)
                .all(|w| w[1].dts_secs >= w[0].dts_secs - 1e-9),
            "interleaved by dts"
        );
        check_continuous(&all, 75);
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(audio.iter().all(|p| p.track_id == t0.track_id));
        assert_eq!(
            audio.iter().map(|p| p.data.clone()).collect::<Vec<_>>(),
            eng
        );
        let first_video = all.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!(
            (audio[0].pts_secs - first_video.pts_secs).abs() < 0.15,
            "a/v start {} vs {}",
            audio[0].pts_secs,
            first_video.pts_secs
        );
        assert!(all.iter().position(|p| p.kind == TrackKind::Audio).unwrap() < 10);

        // Seeking keeps both playlists on the video keyframe.
        d.seek(1.5).unwrap();
        let rest = collect(&mut d);
        let kf = rest.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!(
            kf.is_keyframe && kf.pts_secs <= 1.5 && kf.pts_secs > 0.5,
            "at {}",
            kf.pts_secs
        );
        let a = rest.iter().find(|p| p.kind == TrackKind::Audio).unwrap();
        assert!(
            (a.pts_secs - kf.pts_secs).abs() < 0.05,
            "audio {} kf {}",
            a.pts_secs,
            kf.pts_secs
        );
        assert!(all.contains(kf));

        // Switch to Italian mid-stream: the audio continues from where English stopped.
        d.seek(0.0).unwrap();
        let mut before = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            let done = p.kind == TrackKind::Audio && p.pts_secs > 1.0;
            before.push(p);
            if done {
                break;
            }
        }
        let last = before
            .iter()
            .rev()
            .find(|p| p.kind == TrackKind::Audio)
            .unwrap();
        let resume = last.pts_secs + last.duration_secs;
        d.select_audio_track(t1.track_id).unwrap();
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.track_id),
            Some(t1.track_id)
        );
        let after = collect(&mut d);
        let audio: Vec<&Packet> = after
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .collect();
        assert!(audio.len() > 50, "{}", audio.len());
        assert!(audio.iter().all(|p| p.track_id == t1.track_id));
        assert!(
            audio[0].pts_secs >= resume - 2e-3 && audio[0].pts_secs < resume + 0.05,
            "resumes at {} after {resume}",
            audio[0].pts_secs
        );
        let data: Vec<Vec<u8>> = audio.iter().map(|p| p.data.clone()).collect();
        let at = ita
            .iter()
            .position(|d| *d == data[0])
            .expect("Italian audio");
        assert_eq!(&ita[at..], &data[..], "the rest of the Italian rendition");
        let mut joined: Vec<Packet> = before.clone();
        joined.extend(after.iter().cloned());
        assert_eq!(
            joined.iter().filter(|p| p.kind == TrackKind::Video).count(),
            75,
            "video unaffected by the switch"
        );

        // Choosing Italian right after opening, as the app does (the engine
        // then seeks to where it is): nothing is downloaded twice.
        let from = server.state.seen().len();
        let mut fresh =
            HlsDemuxer::open_url(&server.url("/r/master.m3u8?token=PRIVATE"), &headers).unwrap();
        fresh.wait_prefetch_settled();
        fresh.select_audio_track(t1.track_id).unwrap();
        fresh.wait_prefetch_settled();
        fresh.seek(0.0).unwrap();
        fresh.wait_prefetch_settled();
        let mut paths: Vec<String> = server.state.seen()[from..]
            .iter()
            .map(|q| q.path.clone())
            .collect();
        let requests = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), requests, "each URL once: {paths:?}");
        let started = collect(&mut fresh);
        check_continuous(&started, 75);
        assert_eq!(
            started
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.data.clone())
                .collect::<Vec<_>>(),
            ita
        );
        // A step back inside the segment gives what a fresh seek gives.
        for at in [0.0, 0.5, 0.9] {
            fresh.seek(0.0).unwrap();
            for _ in 0..30 {
                fresh.next_packet().unwrap().unwrap();
            }
            fresh.seek(at).unwrap();
            let mut other = HlsDemuxer::open_url(&server.url("/r/master.m3u8"), &headers).unwrap();
            other.select_audio_track(t1.track_id).unwrap();
            // Away and back: the segment is loaded anew.
            other.seek(2.9).unwrap();
            other.seek(at).unwrap();
            assert_eq!(collect(&mut fresh), collect(&mut other), "at {at}");
        }

        // Same track again is a no-op; unknown ids are rejected.
        d.select_audio_track(t1.track_id).unwrap();
        assert!(d.select_audio_track(9999).is_err());
        // Back to English after a seek.
        d.seek(2.0).unwrap();
        d.select_audio_track(t0.track_id).unwrap();
        let tail = collect(&mut d);
        let audio: Vec<Vec<u8>> = tail
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .inspect(|p| assert_eq!(p.track_id, t0.track_id))
            .map(|p| p.data.clone())
            .collect();
        let at = eng
            .iter()
            .position(|d| *d == audio[0])
            .expect("English audio");
        assert_eq!(&eng[at..], &audio[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two H.264 + AAC renditions of the same 6 s source (80x60 and 160x120)
    /// behind a master playlist: (directory, master text). `None` without ffmpeg.
    fn abr_sample(name: &str) -> Option<(PathBuf, String)> {
        let base = sample_dir(name);
        for (sub, size) in [("lo", "80x60"), ("hi", "160x120")] {
            let (dir, _) = hls_sample_with(&format!("{name}/{sub}"), &[], "seg%d.ts", |a| {
                a.replace("duration=2", "duration=6")
                    .replace("size=160x120", &format!("size={size}"))
            })?;
            assert!(dir.starts_with(&base));
        }
        let master = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=80x60,CODECS=\"avc1.42c00a,mp4a.40.2\"\n\
            lo/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=160x120,CODECS=\"avc1.64000b,mp4a.40.2\"\n\
            hi/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=600000,RESOLUTION=160x120,CODECS=\"hvc1.1.6.L60.90,mp4a.40.2\"\n\
            hevc/media.m3u8\n";
        Some((base, master.to_string()))
    }

    #[test]
    fn hls_abr_switches_variants_seamlessly() {
        let Some((dir, master)) = abr_sample("abr") else {
            return;
        };
        let lo_list = dir.join("lo/media.m3u8");
        let lo_pl = media(
            parse_playlist(
                &std::fs::read_to_string(&lo_list).unwrap(),
                &Location::Path(lo_list.clone()),
            )
            .unwrap(),
        );
        assert!(lo_pl.segments.len() >= 5);
        let lo_only = collect(&mut HlsDemuxer::open_file(&lo_list).unwrap());
        let mut files = routes(&dir.join("lo"), "/a/lo/");
        files.extend(routes(&dir.join("hi"), "/a/hi/"));
        files.push(("/a/master.m3u8".into(), master.into_bytes()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let url = server.url("/a/master.m3u8?token=PRIVATE");

        // Fast loopback: stays on the top H.264 rung (the HEVC one is not a candidate).
        let mut d = HlsDemuxer::open_url(&url, &[]).unwrap();
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        assert_eq!(d.ladder.len(), 3);
        let fast = collect(&mut d);
        assert_eq!(d.variant_switches(), 0);
        check_continuous(&fast, 150);

        // Throughput below 1.15 x 900k: down to 300k. Segment 1 is here
        // already when the first ends, so it still plays; the low variant
        // follows with its playlist and first segment downloaded meanwhile.
        let mut d = HlsDemuxer::open_url(&url, &[]).unwrap();
        d.pin_throughput(Some(500_000.0));
        d.wait_prefetch_settled();
        let from = server.state.seen().len();
        let mut all = Vec::new();
        while d.current_segment() != Some(1) {
            all.push(d.next_packet().unwrap().expect("more segments"));
        }
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        d.wait_prefetch_settled();
        // A server that no longer answers does not matter at the boundary.
        server.state.hang.store(true, Ordering::SeqCst);
        let crossing = Instant::now();
        while d.current_segment() != Some(2) {
            all.push(d.next_packet().unwrap().expect("more segments"));
        }
        assert!(crossing.elapsed() < Duration::from_secs(5));
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        server.state.hang.store(false, Ordering::SeqCst);
        all.extend(collect(&mut d));
        assert!(
            !server.state.seen()[from..]
                .iter()
                .any(|q| q.path.starts_with("/a/hi/")),
            "nothing more of the high variant is downloaded"
        );
        assert_eq!(
            (d.variant_switches(), d.variant_bandwidth()),
            (1, Some(300_000))
        );
        check_continuous(&all, 150);
        // From the switch on, the very packets of the low variant.
        let t = lo_pl.segments[2].start;
        let tail = |ps: &[Packet]| -> Vec<Packet> {
            ps.iter()
                .filter(|p| p.kind == TrackKind::Video && p.dts_secs >= t)
                .cloned()
                .collect()
        };
        assert_eq!(tail(&all), tail(&lo_only));
        assert_ne!(tail(&fast), tail(&lo_only));

        // Up again only after two boundaries with room for 1.6 x 900k.
        let mut d = HlsDemuxer::open_url(&url, &[]).unwrap();
        d.pin_throughput(Some(100_000.0));
        let mut all = Vec::new();
        let pull_until = |d: &mut HlsDemuxer, seg: usize, all: &mut Vec<Packet>| {
            while d.current_segment() != Some(seg) {
                d.wait_prefetch_settled();
                all.push(d.next_packet().unwrap().expect("more segments"));
            }
        };
        pull_until(&mut d, 2, &mut all);
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        d.pin_throughput(Some(10_000_000.0));
        pull_until(&mut d, 4, &mut all);
        assert_eq!(d.variant_bandwidth(), Some(300_000), "hysteresis");
        pull_until(&mut d, 5, &mut all);
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        assert_eq!(d.variant_switches(), 2);
        all.extend(collect(&mut d));
        check_continuous(&all, 150);

        // Seeking after a switch stays on the switched variant's timeline.
        d.seek(2.5).unwrap();
        let first = d.next_packet().unwrap().unwrap();
        assert!(fast.contains(&first), "same packets as the 900k variant");

        // The next segment not being here yet, the change does not wait for it.
        let mut d = HlsDemuxer::open_url(&url, &[]).unwrap();
        d.pin_throughput(Some(500_000.0));
        d.wait_prefetch_settled();
        d.main.prefetcher.as_ref().unwrap().discard();
        let all = collect(&mut d);
        assert_eq!(d.variant_switches(), 1);
        check_continuous(&all, 150);
        assert_eq!(
            tail(&all),
            tail(&lo_only),
            "the low variant from segment 1 or 2 on"
        );

        // A seek away drops a change under way; playback goes on and adapts.
        let mut d = HlsDemuxer::open_url(&url, &[]).unwrap();
        d.pin_throughput(Some(500_000.0));
        let mut skipped = Vec::new();
        pull_until(&mut d, 1, &mut skipped);
        assert!(d.pending.is_some());
        d.seek(3.5).unwrap();
        assert!(d.pending.is_none());
        let rest = collect(&mut d);
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        assert!(rest
            .windows(2)
            .all(|w| w[0].kind != w[1].kind || w[1].dts_secs > w[0].dts_secs));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The init section and the key of the other variant are part of what
    /// a change downloads ahead.
    #[test]
    fn hls_abr_changes_encrypted_fmp4_variants_without_a_wait() {
        let key = [7u8; 16];
        let mut files = Vec::new();
        for (sub, size) in [("lo", "80x60"), ("hi", "160x120")] {
            let Some((dir, text)) = hls_sample_with(
                &format!("abrfmp4{sub}"),
                &[
                    "-hls_segment_type",
                    "fmp4",
                    "-hls_fmp4_init_filename",
                    "init.mp4",
                ],
                "seg%d.m4s",
                |a| {
                    a.replace("duration=2", "duration=6")
                        .replace("size=160x120", &format!("size={size}"))
                },
            ) else {
                return;
            };
            let text = text.replacen(
                "#EXTINF",
                "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000000\n#EXTINF",
                1,
            );
            for (path, data) in routes(&dir, &format!("/e/{sub}/")) {
                files.push(if path.ends_with(".m4s") {
                    (path, aes128::cbc_encrypt(&key, &[0; 16], &data))
                } else if path.ends_with(".m3u8") {
                    (path, text.clone().into_bytes())
                } else {
                    (path, data)
                });
            }
            files.push((format!("/e/{sub}/key.bin"), key.to_vec()));
            let _ = std::fs::remove_dir_all(&dir);
        }
        let master = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=80x60\n\
            lo/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=160x120\n\
            hi/media.m3u8\n";
        files.push(("/e/master.m3u8".into(), master.as_bytes().to_vec()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut d = HlsDemuxer::open_url(&server.url("/e/master.m3u8"), &[]).unwrap();
        d.pin_throughput(Some(500_000.0));
        let mut all = Vec::new();
        for segment in [1, 2] {
            // Everything the boundary needs is here before it.
            d.wait_prefetch_settled();
            server.state.hang.store(true, Ordering::SeqCst);
            let crossing = Instant::now();
            while d.current_segment() != Some(segment) {
                all.push(d.next_packet().unwrap().expect("more segments"));
            }
            assert!(crossing.elapsed() < Duration::from_secs(5));
            server.state.hang.store(false, Ordering::SeqCst);
        }
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        all.extend(collect(&mut d));
        check_continuous(&all, 150);
    }

    #[test]
    fn hls_abr_without_codecs_goes_by_the_first_segment() {
        let Some((dir, master)) = abr_sample("abrnocodecs") else {
            return;
        };
        // The rung in between is another codec, which only its segments tell.
        let hevc = dir.join("hevc");
        std::fs::create_dir_all(&hevc).unwrap();
        let made = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=6",
            ])
            .args([
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=none:keyint=25",
            ])
            .args(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"])
            .arg("-hls_segment_filename")
            .arg(hevc.join("seg%d.ts"))
            .arg(hevc.join("media.m3u8"))
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("ffmpeg could not make HEVC; skipping");
            return;
        }
        let master: String = master
            .lines()
            .map(|l| l.split(",CODECS=").next().unwrap().to_string() + "\n")
            .collect();
        assert!(!master.contains("CODECS"));
        let mut files = Vec::new();
        for sub in ["lo", "hi", "hevc"] {
            files.extend(routes(&dir.join(sub), &format!("/n/{sub}/")));
        }
        files.push(("/n/master.m3u8".into(), master.into_bytes()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        // Room for the 600k HEVC rung only: refused, and never tried again;
        // the 300k one follows.
        let mut d = HlsDemuxer::open_url(&server.url("/n/master.m3u8"), &[]).unwrap();
        d.pin_throughput(Some(800_000.0));
        let all = collect(&mut d);
        check_continuous(&all, 150);
        assert_eq!(d.blocked, [false, true, false]);
        assert_eq!(
            (d.variant_switches(), d.variant_bandwidth()),
            (1, Some(300_000))
        );
        let asked = server.state.seen();
        assert_eq!(
            asked
                .iter()
                .filter(|q| q.path == "/n/hevc/media.m3u8")
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_playlists_cannot_reach_local_files() {
        let text =
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nfile:///etc/passwd\n#EXT-X-ENDLIST\n";
        let e = parse_playlist(text, &url("https://h.example/a/list.m3u8")).unwrap_err();
        assert!(e.to_string().contains("file"), "{e}");
        let key = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"file:///home/k.key\"\n#EXTINF:2,\ns.ts\n";
        assert!(parse_playlist(key, &url("https://h.example/a/list.m3u8")).is_err());
        // Local playlists may still name local files (a Unix path: on
        // Windows `file:///etc/passwd` names no drive).
        #[cfg(unix)]
        {
            let local = Location::Path(PathBuf::from("/media/list.m3u8"));
            assert!(parse_playlist(text, &local).is_ok());
        }
    }

    #[test]
    fn overflowing_numbers_are_parse_errors() {
        let seq = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{}\n\
             #EXTINF:2,\na.ts\n#EXTINF:2,\nb.ts\n",
            u64::MAX
        );
        assert!(parse_playlist(&seq, &url("https://h.example/l.m3u8")).is_err());
        let range = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n#EXT-X-BYTERANGE:10@{}\na.ts\n",
            u64::MAX - 3
        );
        assert!(parse_playlist(&range, &url("https://h.example/l.m3u8")).is_err());
        let follow = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n#EXT-X-BYTERANGE:{}@0\na.ts\n\
             #EXTINF:2,\n#EXT-X-BYTERANGE:{}\na.ts\n",
            u64::MAX,
            u64::MAX
        );
        assert!(parse_playlist(&follow, &url("https://h.example/l.m3u8")).is_err());
    }

    fn live_list(first: u64, count: u64) -> MediaPlaylist {
        let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
        for i in first..first + count {
            text.push_str(&format!("#EXTINF:2,\ns{i}.ts\n"));
        }
        media(parse_playlist(&text, &url("https://h.example/live.m3u8")).unwrap())
    }

    #[test]
    fn another_live_variant_takes_over_by_sequence_number() {
        let point = |sequence| SwitchPoint {
            start: 40.0,
            sequence,
            ended: false,
            fmp4: Some(false),
        };
        let mut pl = live_list(100, 6);
        assert_eq!(point(103).place(&mut pl).unwrap(), Some(3));
        assert_eq!(pl.segments[3].start, 40.0);
        // Not listed yet: no failure, just not now.
        assert_eq!(point(106).place(&mut live_list(100, 6)).unwrap(), None);
    }

    #[test]
    fn live_reloads_follow_on_jump_ahead_and_stay_bounded() {
        let loc = url("https://h.example/live.m3u8");
        let mut st = Stream::new(Role::Main, loc, live_list(0, 6), 0);
        // Follows on: only the new segments, timed after the known ones.
        assert_eq!(st.merge_live(live_list(3, 6)), 3);
        let segs = &st.playlist.segments;
        assert_eq!(segs.len(), 9);
        assert_eq!(segs[8].sequence, 8);
        assert!((segs[8].start - 16.0).abs() < 1e-9);
        assert_eq!(st.reanchor_at, None);
        // Fell out of the window: the newest segments, with a fresh anchor.
        st.next_index = 4;
        assert_eq!(st.merge_live(live_list(40, 6)), LIVE_START_SEGMENTS);
        assert_eq!(st.next_index, 9);
        assert_eq!(st.reanchor_at, Some(9));
        assert_eq!(
            st.playlist.segments[9].sequence,
            40 + 6 - LIVE_START_SEGMENTS as u64
        );
        // The encoder started over: sequence numbers went back to 0.
        assert!(st.merge_live(live_list(0, 4)) > 0);
        let n = st.playlist.segments.len();
        assert_eq!(st.reanchor_at, Some(n - LIVE_START_SEGMENTS.min(4)));
        assert_eq!(st.playlist.segments[n - 1].sequence, 3);
        // Hours of live: the list stays bounded behind the playing segment.
        let mut seq = 4;
        for _ in 0..200 {
            assert_eq!(st.merge_live(live_list(seq, 1)), 1);
            seq += 1;
            st.next_index = st.playlist.segments.len() - 1;
            st.reanchor_at = None;
            st.trim_live();
        }
        assert!(
            st.playlist.segments.len() <= LIVE_KEEP_BEHIND + LIVE_TRIM_SLACK + 2,
            "{}",
            st.playlist.segments.len()
        );
        assert_eq!(st.playlist.segments.last().unwrap().sequence, seq - 1);
        assert_eq!(st.next_index, st.playlist.segments.len() - 1);
        // Times stay continuous after trimming.
        for w in st.playlist.segments.windows(2) {
            assert!((w[1].start - w[0].start - 2.0).abs() < 1e-9);
        }
    }

    #[test]
    fn redirected_playlist_resolves_segments_and_keeps_secrets_home() {
        let Some((dir, text)) = hls_sample("redir", &["-hls_flags", "single_file"]) else {
            return;
        };
        assert!(text.contains("BYTERANGE"), "{text}");
        let local = collect(&mut HlsDemuxer::open_file(&dir.join("media.m3u8")).unwrap());
        // Relative segment names resolve against the redirected playlist,
        // and a server ignoring Range still yields the byte ranges.
        let mut files = routes(&dir, "/real/");
        files.retain(|f| !f.0.ends_with(".m3u8"));
        files.push(("/real/media.m3u8".into(), text.clone().into_bytes()));
        let origin = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer SECRET".into())),
                redirects: vec![("/p/media.m3u8".into(), "/real/media.m3u8".into())],
                ignore_ranges: true,
                ..ServerOptions::default()
            },
        );
        let headers = vec![("Authorization".to_string(), "Bearer SECRET".to_string())];
        let mut d = HlsDemuxer::open_url(&origin.url("/p/media.m3u8"), &headers).unwrap();
        assert_eq!(collect(&mut d), local);
        // Segments on another host do not get the credentials.
        let cdn = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let seg_name = text
            .lines()
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap()
            .to_string();
        let moved = text.replace(&seg_name, &cdn.url(&format!("/real/{seg_name}")));
        let home = TestServer::start(
            vec![("/list.m3u8", moved.into_bytes())],
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer SECRET".into())),
                ..ServerOptions::default()
            },
        );
        let mut d = HlsDemuxer::open_url(&home.url("/list.m3u8"), &headers).unwrap();
        assert_eq!(collect(&mut d), local);
        let seen = cdn.state.seen();
        assert!(!seen.is_empty());
        assert!(seen
            .iter()
            .all(|q| !q.headers.contains_key("authorization")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_interrupts_a_stalled_segment_download() {
        let Some((dir, _)) = hls_sample("cancel", &[]) else {
            return;
        };
        let files = routes(&dir, "/c/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let cancel = CancelToken::new();
        let mut d =
            HlsDemuxer::open_url_with(&server.url("/c/media.m3u8"), &[], Some(cancel.clone()))
                .unwrap();
        d.next_packet().unwrap();
        server.state.hang.store(true, Ordering::SeqCst);
        let reader = std::thread::spawn(move || {
            let r = loop {
                match d.next_packet() {
                    Ok(Some(_)) => continue,
                    other => break other.map(|_| ()),
                }
            };
            let t = Instant::now();
            drop(d);
            (r, t.elapsed())
        });
        std::thread::sleep(Duration::from_millis(400));
        let t = Instant::now();
        cancel.cancel();
        let (r, dropped) = reader.join().unwrap();
        assert!(
            t.elapsed() < Duration::from_millis(1500),
            "{:?}",
            t.elapsed()
        );
        assert!(dropped < Duration::from_secs(1), "{dropped:?}");
        assert!(r.unwrap_err().to_string().contains("cancelled"));
        server.state.hang.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_without_extension_from_a_server_without_ranges() {
        let Some((dir, text)) = hls_sample("seqsniff", &[]) else {
            return;
        };
        let mut files = routes(&dir, "/q/");
        files.push(("/q/playlist".into(), text.into_bytes()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions {
                ignore_ranges: true,
                redirects: vec![("/start".into(), "/q/playlist?x=1".into())],
                ..ServerOptions::default()
            },
        );
        // Redirected: the segments resolve against /q/, not /.
        let mut d = crate::demux::open_url(&server.url("/start"), &[]).unwrap();
        check_continuous(&collect(&mut *d), 75);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirected_playlist_without_extension_from_a_server_with_ranges() {
        let Some((dir, text)) = hls_sample("rangesniff", &[]) else {
            return;
        };
        let mut files = routes(&dir, "/q/");
        files.push(("/q/playlist".into(), text.into_bytes()));
        let files = || files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
        let headers = vec![("X-Test-Auth".to_string(), "abc".to_string())];
        // The same link opens fresh, and from a head fetched in advance.
        let server = TestServer::start(
            files(),
            ServerOptions {
                redirects: vec![("/start".into(), "/q/playlist?x=1".into())],
                required_header: Some(("x-test-auth".into(), "abc".into())),
                ..ServerOptions::default()
            },
        );
        let url = server.url("/start");
        let mut d = crate::demux::open_url(&url, &headers).unwrap();
        check_continuous(&collect(&mut *d), 75);
        let config = crate::io::HttpConfig {
            headers: headers.clone(),
            ..crate::io::HttpConfig::default()
        };
        crate::io::prewarm_head(&url, &config, 1 << 20).unwrap();
        let mut d = crate::demux::open_url(&url, &headers).unwrap();
        check_continuous(&collect(&mut *d), 75);

        // Redirected to another host: its segments play, and the headers
        // set for the link stay on the link's own host, ranges or not.
        for ignore_ranges in [false, true] {
            let cdn = TestServer::start(
                files(),
                ServerOptions {
                    ignore_ranges,
                    ..ServerOptions::default()
                },
            );
            let home = TestServer::start(
                vec![],
                ServerOptions {
                    redirects: vec![("/start".into(), cdn.url("/q/playlist"))],
                    ..ServerOptions::default()
                },
            );
            let mut d = crate::demux::open_url(&home.url("/start"), &headers).unwrap();
            check_continuous(&collect(&mut *d), 75);
            let seen = cdn.state.seen();
            assert!(seen.len() > 3, "{}", seen.len());
            assert!(seen.iter().all(|q| !q.headers.contains_key("x-test-auth")));
            assert!(home.state.seen()[0].headers.contains_key("x-test-auth"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
