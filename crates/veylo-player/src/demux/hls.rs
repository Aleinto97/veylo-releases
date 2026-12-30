//! HLS (HTTP Live Streaming, `#EXTM3U`): its playlists, and the film in
//! segments they describe ([`super::segmented`] plays it).
//!
//! - A master playlist (`#EXT-X-STREAM-INF`) lists qualities: H.264, HEVC,
//!   AV1 and VP9, or those that do not say. Dolby Vision (`dvh1`/`dvhe`,
//!   `dav1`, `dva1`/`dvav`, or an entry in `SUPPLEMENTAL-CODECS`) plays
//!   through its base layer; the profile named there fills in the video
//!   track's when the segments carry none.
//! - `#EXT-X-MEDIA` lists sound (`TYPE=AUDIO`) and subtitles
//!   (`TYPE=SUBTITLES`, WebVTT) in playlists of their own; a sound without
//!   `URI` is the one in the variant's segments.
//! - A media playlist lists segments (`#EXTINF`, `#EXT-X-BYTERANGE`,
//!   `#EXT-X-DISCONTINUITY`, `#EXT-X-MEDIA-SEQUENCE`, `#EXT-X-MAP`,
//!   `#EXT-X-GAP`): MPEG-TS, fragmented MP4 (CMAF), or bare frames of sound.
//!   With `#EXT-X-ENDLIST` it is a film; without, a live channel, or a film
//!   that is still being written (`#EXT-X-PLAYLIST-TYPE:EVENT`).
//! - `#EXT-X-KEY:METHOD=AES-128` segments and init sections are decrypted.
//!   The `IV` attribute or the media sequence number is the IV. SAMPLE-AES
//!   and DRM key formats are rejected with a clear error.
//!
//! Privacy: playlist, segment and key URLs (paths, queries, tokens), header
//! values and key bytes are never logged or put into errors; only the host is.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use veylo_base::url::Url;

use super::quality::{video_codec, Quality};
pub use super::segmented::{
    ByteRange, InitSection, Location, MediaPlaylist, Segment, SegmentKey, SegmentedDemuxer,
};
use super::segmented::{Fetcher, Listing, Presentation, Rendition, Rung};
use crate::io::{Cookies, HttpConfig};
use crate::{PlayerError, Result};

/// Longest `#EXT-X-TARGETDURATION` accepted, in seconds: real streams use a few seconds; a
/// day is far past any of them and still a wait a `Duration` can hold.
const MAX_TARGET_DURATION: f64 = 86_400.0;
/// Largest playlist accepted.
const MAX_PLAYLIST_BYTES: u64 = 16 << 20;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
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
    /// `AUDIO` and `SUBTITLES` group IDs, when the variant names them.
    pub audio_group: Option<String>,
    pub text_group: Option<String>,
}

impl Variant {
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

    fn quality(&self) -> Quality {
        let video = video_codec(&self.codecs);
        Quality {
            bandwidth: self.bandwidth,
            size: self.resolution,
            declared: !self.codecs.trim().is_empty(),
            ten_bit: video.as_ref().is_some_and(|v| v.1),
            video: video.map(|v| v.0),
            dolby_vision: self.dolby_vision_profile(),
        }
    }
}

/// What an `#EXT-X-MEDIA` tag stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Audio,
    Subtitles,
}

/// One `#EXT-X-MEDIA` tag: sound or subtitles beside the variants.
#[derive(Debug, Clone, PartialEq)]
pub struct Media {
    pub kind: MediaKind,
    pub group_id: String,
    pub name: String,
    pub language: String,
    pub default: bool,
    pub autoselect: bool,
    pub forced: bool,
    /// Channel count from `CHANNELS` (`"6"`, `"16/JOC"` -> 16), when given.
    pub channels: Option<u16>,
    /// It describes the picture, for those who do not see it.
    pub describes: bool,
    /// Its own media playlist; `None` when it is in the variants' segments.
    pub location: Option<Location>,
}

impl Media {
    fn rendition(&self) -> Rendition {
        const DESCRIBES: &str = "Audio description";
        let told = self.name.to_ascii_lowercase().contains("descri");
        let name = match (self.describes && !told, self.name.is_empty()) {
            (false, _) => self.name.clone(),
            (true, true) => DESCRIBES.to_owned(),
            (true, false) => format!("{} ({DESCRIBES})", self.name),
        };
        Rendition {
            name,
            language: self.language.clone(),
            default: self.default,
            autoselect: self.autoselect,
            forced: self.forced,
            channels: self.channels,
            codec: None,
            listing: self.location.clone().map(Listing::Playlist),
        }
    }
}

/// A master playlist.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Master {
    pub variants: Vec<Variant>,
    pub media: Vec<Media>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master(Master),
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
    Aes128 {
        uri: Location,
        iv: Option<[u8; 16]>,
    },
    /// For the players of somebody else.
    Foreign,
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
/// `identity` key format. SAMPLE-AES and DRM key systems are not for this
/// player; the same segments may have a key that is, in a tag beside it.
fn parse_key(attrs: &[(String, String)], base: &Location) -> Result<KeyTag> {
    let method = attr(attrs, "METHOD").unwrap_or("NONE");
    if method.eq_ignore_ascii_case("NONE") {
        return Ok(KeyTag::None);
    }
    let identity = attr(attrs, "KEYFORMAT").is_none_or(|f| f.eq_ignore_ascii_case("identity"));
    if !method.eq_ignore_ascii_case("AES-128") || !identity {
        return Ok(KeyTag::Foreign);
    }
    let uri = attr(attrs, "URI").ok_or_else(|| err("#EXT-X-KEY AES-128 without URI"))?;
    Ok(KeyTag::Aes128 {
        uri: base.resolve(uri)?,
        iv: attr(attrs, "IV").map(parse_iv).transpose()?,
    })
}

/// What is said of a stream with nothing but [`KeyTag::Foreign`] keys.
fn needs_drm() -> PlayerError {
    err("SAMPLE-AES / DRM-encrypted HLS streams are not supported")
}

/// Parses a master or media playlist; URIs are resolved against `base`.
pub fn parse_playlist(text: &str, base: &Location) -> Result<Playlist> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if !lines.next().is_some_and(|l| l.starts_with("#EXTM3U")) {
        return Err(err("not an HLS playlist (missing #EXTM3U)"));
    }
    let mut master = Master::default();
    let mut pending_variant: Option<Vec<(String, String)>> = None;
    let mut segments = Vec::new();
    let mut target_duration = 0.0f64;
    let mut media_sequence = 0u64;
    let mut discontinuity = 0u64;
    let mut discontinuity_sequence = 0u64;
    let mut ended = false;
    let mut event = false;
    let mut start_offset = None;
    let mut gap = false;
    let mut duration: Option<f64> = None;
    let mut range: Option<(u64, Option<u64>)> = None;
    let mut pending_disc = false;
    // End of the previous segment's byte range, for `len` without `@offset`.
    let mut prev_range_end: Option<(Location, u64)> = None;
    let mut start = 0.0f64;
    let mut init: Option<Arc<InitSection>> = None;
    // The AES-128 key in effect: (key URI, explicit IV).
    let mut key: Option<(Location, Option<[u8; 16]>)> = None;
    // The key as the segments share it (explicit IV only: an implicit IV
    // is the sequence number, which differs per segment).
    let mut key_shared: Option<Arc<SegmentKey>> = None;
    // There is a key for somebody else, too; and whether any of those that a
    // master names is one for us.
    let mut foreign = false;
    let mut session: Option<bool> = None;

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
            discontinuity_sequence = discontinuity;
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
        } else if line == "#EXT-X-GAP" {
            gap = true;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-PLAYLIST-TYPE:") {
            ended |= rest.trim().eq_ignore_ascii_case("VOD");
            event |= rest.trim().eq_ignore_ascii_case("EVENT");
        } else if let Some(rest) = line.strip_prefix("#EXT-X-START:") {
            let attrs = parse_attributes(rest);
            let at = attr(&attrs, "TIME-OFFSET").and_then(|t| t.parse::<f64>().ok());
            start_offset = at.filter(|t| t.is_finite());
        } else if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            match parse_key(&parse_attributes(rest), base)? {
                KeyTag::None => (key, foreign) = (None, false),
                KeyTag::Aes128 { uri, iv } => key = Some((uri, iv)),
                KeyTag::Foreign => foreign = true,
            }
            key_shared = key.as_ref().and_then(|(uri, iv)| {
                iv.map(|iv| {
                    Arc::new(SegmentKey {
                        uri: uri.clone(),
                        iv,
                    })
                })
            });
        } else if let Some(rest) = line.strip_prefix("#EXT-X-SESSION-KEY:") {
            // (They only tell beforehand which keys there will be.)
            let usable = !matches!(parse_key(&parse_attributes(rest), base)?, KeyTag::Foreign);
            session = Some(session.unwrap_or(false) || usable);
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
                mirrors: Vec::new(),
                byte_range,
                key: key.as_ref().map(|(uri, iv)| SegmentKey {
                    uri: uri.clone(),
                    iv: iv.unwrap_or_else(|| sequence_iv(next_sequence)),
                }),
            }));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attributes(rest);
            let is = |key: &str| attr(&attrs, key).is_some_and(|v| v.eq_ignore_ascii_case("YES"));
            let text = |key: &str| attr(&attrs, key).unwrap_or("").to_string();
            let kind = match attr(&attrs, "TYPE").map(str::to_ascii_uppercase).as_deref() {
                Some("AUDIO") => MediaKind::Audio,
                Some("SUBTITLES") => MediaKind::Subtitles,
                _ => continue,
            };
            master.media.push(Media {
                kind,
                group_id: text("GROUP-ID"),
                name: text("NAME"),
                language: text("LANGUAGE"),
                default: is("DEFAULT"),
                autoselect: is("AUTOSELECT"),
                forced: is("FORCED"),
                channels: attr(&attrs, "CHANNELS").and_then(|c| {
                    let digits: String =
                        c.trim().chars().take_while(char::is_ascii_digit).collect();
                    digits.parse().ok().filter(|&n: &u16| n > 0)
                }),
                describes: text("CHARACTERISTICS").contains("describes-video"),
                location: attr(&attrs, "URI").map(|u| base.resolve(u)).transpose()?,
            });
        } else if line.starts_with('#') {
            // Comments and tags we do not need (#EXT-X-VERSION, ...).
        } else if let Some(attrs) = pending_variant.take() {
            master.variants.push(Variant {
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
                text_group: attr(&attrs, "SUBTITLES").map(str::to_string),
            });
        } else {
            if foreign && key.is_none() {
                return Err(needs_drm());
            }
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
                mirrors: Vec::new(),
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
                gap: std::mem::take(&mut gap),
                offset: None,
                variant: 0,
            });
            start += d;
        }
    }
    if session == Some(false) {
        return Err(needs_drm());
    }
    if !master.variants.is_empty() {
        return Ok(Playlist::Master(master));
    }
    Ok(Playlist::Media(MediaPlaylist {
        target_duration,
        media_sequence,
        discontinuity_sequence,
        segments,
        ended,
        event,
        start_offset,
    }))
}

// ---------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------

/// The film that `playlist`, found at `from`, describes.
fn film(playlist: Playlist, from: Location) -> Presentation {
    let label = from.label();
    let mut master = match playlist {
        Playlist::Media(list) => {
            return Presentation {
                label,
                rungs: vec![Rung {
                    quality: Quality::default(),
                    sound_group: None,
                    sound_apart: false,
                    listing: Listing::Here(Box::new(list), Some(from)),
                }],
                ..Presentation::default()
            }
        }
        Playlist::Master(master) => master,
    };
    let mut sounds: HashMap<String, Vec<Rendition>> = HashMap::new();
    for m in master.media.iter().filter(|m| m.kind == MediaKind::Audio) {
        sounds
            .entry(m.group_id.clone())
            .or_default()
            .push(m.rendition());
    }
    // The subtitles of the variants: as a rule one group for all of them.
    let group = master.variants.iter().find_map(|v| v.text_group.clone());
    let texts = master
        .media
        .iter()
        .filter(|m| m.kind == MediaKind::Subtitles);
    let texts = texts.filter(|m| group.as_ref().is_none_or(|g| *g == m.group_id));
    let texts = texts.map(Media::rendition).collect();
    master.variants.sort_by_key(|v| v.bandwidth);
    let rung = |v: &Variant| {
        let sound_group = v.audio_group.clone().filter(|g| sounds.contains_key(g));
        let of_group = sound_group.as_ref().and_then(|g| sounds.get(g));
        Rung {
            quality: v.quality(),
            sound_apart: of_group.is_some_and(|s| s.iter().all(|r| r.listing.is_some())),
            sound_group,
            listing: Listing::Playlist(v.location.clone()),
        }
    };
    Presentation {
        label,
        rungs: master.variants.iter().map(rung).collect(),
        texts,
        sounds,
        duration: None,
    }
}

/// Opens an `http://` / `https://` playlist. The headers of `config` go with
/// every request to its origin (only the public ones elsewhere). The URL and
/// header values are never logged.
pub fn open_url(url: &str, config: &HttpConfig) -> Result<SegmentedDemuxer> {
    let parsed = Url::parse(url).map_err(|_| PlayerError::Network("invalid HLS URL".into()))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(PlayerError::Network(format!(
            "unsupported URL scheme {:?}",
            parsed.scheme()
        )));
    }
    let fetcher = Fetcher::new("HLS", &config.headers, config.cancel.clone());
    open_location(Location::Url(parsed), fetcher, config)
}

/// Opens a playlist already downloaded from `url` (the final URL after
/// redirects: relative URIs resolve against it, and reloads go there), whose
/// server set `cookies`. The headers belong to `origin`, the link as given.
pub(crate) fn open_url_text(
    url: Url,
    origin: &Url,
    cookies: Cookies,
    config: &HttpConfig,
    text: &str,
) -> Result<SegmentedDemuxer> {
    let mut fetcher = Fetcher::new("HLS", &config.headers, config.cancel.clone());
    fetcher.http.set_origin(origin);
    fetcher.http.set_cookies(cookies);
    let from = Location::Url(url);
    let playlist = parse_playlist(text, &from)?;
    SegmentedDemuxer::open(
        film(playlist, from),
        fetcher,
        config.stream.clone(),
        config.memory(),
    )
}

/// Opens a local `.m3u8` playlist; segment URIs may be relative paths or URLs.
pub fn open_file(path: &Path) -> Result<SegmentedDemuxer> {
    let config = HttpConfig::default();
    let fetcher = Fetcher::new("HLS", &[], None);
    open_location(Location::Path(path.to_path_buf()), fetcher, &config)
}

fn open_location(
    from: Location,
    mut fetcher: Fetcher,
    config: &HttpConfig,
) -> Result<SegmentedDemuxer> {
    let (text, base) = fetcher.text(&from, "playlist", MAX_PLAYLIST_BYTES, None)?;
    let playlist = parse_playlist(&text, &base)?;
    SegmentedDemuxer::open(
        film(playlist, from),
        fetcher,
        config.stream.clone(),
        config.memory(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::quality::{self, StreamHints};
    use crate::demux::segmented::{aes128, parameter_set_nals, RENDITION_TRACK_BASE};
    use crate::demux::test_util::{h264_aac_args, sample_root};
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::io::CancelToken;
    use crate::{AudioCodec, Demuxer, Packet, TrackKind, VideoCodec};
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn url(s: &str) -> Location {
        Location::Url(Url::parse(s).unwrap())
    }

    fn media(p: Playlist) -> MediaPlaylist {
        match p {
            Playlist::Media(m) => m,
            Playlist::Master(_) => panic!("expected a media playlist"),
        }
    }

    fn master(text: &str, from: &str) -> Master {
        match parse_playlist(text, &url(from)).unwrap() {
            Playlist::Master(m) => m,
            Playlist::Media(_) => panic!("expected a master playlist"),
        }
    }

    fn config(headers: &[(String, String)]) -> HttpConfig {
        HttpConfig {
            headers: headers.to_vec(),
            // (Every line will do, unless a test says otherwise.)
            stream: StreamHints {
                line_bps: Some(1e9),
                ..StreamHints::default()
            },
            ..HttpConfig::default()
        }
    }

    fn open(url: &str, headers: &[(String, String)]) -> Result<SegmentedDemuxer> {
        open_url(url, &config(headers))
    }

    fn open_with(url: &str, cancel: &CancelToken) -> Result<SegmentedDemuxer> {
        open_url(
            url,
            &HttpConfig {
                cancel: Some(cancel.clone()),
                ..config(&[])
            },
        )
    }

    /// The qualities of a master playlist in the order they are tried, by
    /// their bandwidth.
    fn tried(m: Master, hints: &StreamHints) -> Vec<u64> {
        let film = film(Playlist::Master(m), url("https://h/m.m3u8"));
        let all: Vec<Quality> = film.rungs.into_iter().map(|r| r.quality).collect();
        let order = quality::order(&all, hints);
        order.into_iter().map(|i| all[i].bandwidth).collect()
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
        let m = master(text, "http://h.example:8080/live/master.m3u8?sig=XYZ");
        let vs = &m.variants;
        assert_eq!(vs.len(), 3);
        assert_eq!(
            vs[0].location,
            url("http://h.example:8080/live/low/index.m3u8")
        );
        assert_eq!(vs[1].resolution, Some((1920, 1080)));
        assert_eq!(
            vs[1].location,
            url("https://cdn.example.com/hi/index.m3u8?token=SECRET")
        );
        assert_eq!(vs[2].location, url("http://h.example:8080/abs/av1.m3u8"));
        assert!(!vs[2].quality().is_playable());
        // Debug output names the host only.
        let dbg = format!("{vs:?}");
        assert!(
            dbg.contains("cdn.example.com") && !dbg.contains("SECRET") && !dbg.contains("index"),
            "{dbg}"
        );
        // What no codec here plays comes last.
        let hints = StreamHints::default();
        assert_eq!(tried(m, &hints), [2_500_000, 500_000, 9_000_000]);
        assert!(tried(Master::default(), &hints).is_empty());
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
        // Regression: a key for other players beside the plain one made the
        // whole list unplayable.
        let both = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x1\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"pr\",KEYFORMAT=\"com.microsoft.playready\"\n\
            #EXTINF:2,\na.ts\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nb.ts\n";
        let Playlist::Media(list) = parse_playlist(both, &url("https://h/v.m3u8")).unwrap() else {
            panic!()
        };
        let keys: Vec<_> = list
            .segments
            .iter()
            .map(|s| s.key.as_ref().map(|k| &k.uri))
            .collect();
        assert_eq!(keys, [Some(&url("https://h/k")), None]);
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
            mirrors: Vec::new(),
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
                mirrors: Vec::new(),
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
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"muxed\",NAME=\"Extra\",CHARACTERISTICS=\"public.accessibility.describes-video\",URI=\"audio/c.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",FORCED=YES,URI=\"subs/en.m3u8\"\n";
        let m = master(text, "https://h/m/master.m3u8");
        assert!(
            m.variants.iter().all(|v| v.quality().is_playable()),
            "AV1 and VP9 are playable"
        );
        let film = film(Playlist::Master(m), url("https://h/m/master.m3u8"));
        // By ascending bandwidth.
        let codecs: Vec<_> = film
            .rungs
            .iter()
            .map(|r| r.quality.video.clone().unwrap())
            .collect();
        assert_eq!(codecs, [VideoCodec::H264, VideoCodec::Vp9, VideoCodec::Av1]);
        let ext = &film.sounds["ext"];
        assert_eq!(
            ext.iter()
                .map(|r| (&*r.name, &*r.language, r.default))
                .collect::<Vec<_>>(),
            [("English", "en", true), ("Italiano", "it", false)]
        );
        assert!(ext.iter().all(|r| r.listing.is_some()));
        assert_eq!(film.rungs[2].sound_group.as_deref(), Some("ext"));
        assert!(film.rungs[2].sound_apart);
        // One rendition of the group is muxed in, and one is not the film's
        // sound but describes its picture.
        let muxed = &film.sounds["muxed"];
        assert!(muxed[0].listing.is_none() && !film.rungs[1].sound_apart);
        assert_eq!(muxed[1].name, "Extra (Audio description)");
        assert_eq!(film.rungs[0].sound_group, None);
        assert_eq!(film.texts.len(), 1);
        assert_eq!(
            (&*film.texts[0].language, film.texts[0].forced),
            ("en", true)
        );

        // A missing rendition playlist fails without leaking its URI.
        let only_ext = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",URI=\"audio.m3u8?token=SECRET\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000,CODECS=\"avc1.64001f,mp4a.40.2\",AUDIO=\"a\"\n\
            video.m3u8\n";
        let path = crate::demux::test_util::write_temp("only_ext_audio.m3u8", only_ext).unwrap();
        let e = open_file(&path).unwrap_err().to_string();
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
        let m = master(text, "http://h.example/m.m3u8");
        let of = |v: &Variant| {
            let q = v.quality();
            (q.video, q.dolby_vision, q.ten_bit)
        };
        assert_eq!(
            m.variants.iter().map(of).collect::<Vec<_>>(),
            [
                (Some(VideoCodec::Hevc), None, true),
                (Some(VideoCodec::Hevc), Some(5), true),
                (Some(VideoCodec::Hevc), Some(8), true),
                (Some(VideoCodec::Av1), Some(10), true),
                (Some(VideoCodec::H264), Some(9), true),
                (Some(VideoCodec::Hevc), Some(8), true),
            ]
        );
        assert_eq!(m.variants[2].supplemental_codecs, "dvh1.08.07/db4h");
        // DV variants rank by bandwidth like any other.
        let hints = StreamHints {
            line_bps: Some(50e6),
            ..StreamHints::default()
        };
        assert_eq!(tried(m, &hints)[0], 9_000_000);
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
            let d = open_file(&list).unwrap();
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
        sample_root().join(name)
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

        // Seeking asks for nothing that is here.
        let mut d = open(&master_url, &headers).unwrap();
        collect(&mut d);
        let want = pl.segment_at(1.5);
        assert!(want > 0);
        let gets = server.state.gets.load(Ordering::SeqCst);
        d.seek(1.5).unwrap();
        assert_eq!(d.current_segment(), Some(want));
        assert_eq!(server.state.gets.load(Ordering::SeqCst), gets);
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

    /// Every segment is loaded once, ahead of the reader, and what was read
    /// is there for a step back.
    #[test]
    fn hls_loads_ahead_and_keeps_what_was_read() {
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
        let link = server.url("/p/media.m3u8?token=PRIVATE");
        let mut d = open(&link, &[]).unwrap();
        d.settle();
        assert_eq!(
            gets(),
            1 + n,
            "the playlist and all three seconds of the film"
        );
        let reserves = d.reserves();
        assert!((reserves[0].loaded_to().unwrap() - pl.duration()).abs() < 1e-6);
        assert!(!reserves[0].is_loading());
        // A server that no longer answers does not matter.
        server.state.hang.store(true, Ordering::SeqCst);
        let all = collect(&mut d);
        check_continuous(&all, 75);
        // Back to the start, and near the end, from what is kept.
        d.seek(0.0).unwrap();
        assert_eq!(collect(&mut d), all);
        d.seek(pl.segments[n - 1].start + 0.1).unwrap();
        assert_eq!(d.current_segment(), Some(n - 1));
        let first = d.next_packet().unwrap().unwrap();
        assert!(
            first.pts_secs >= pl.segments[n - 1].start - 0.05,
            "at {}",
            first.pts_secs
        );
        assert_eq!(gets(), 1 + n);
        server.state.hang.store(false, Ordering::SeqCst);

        // Opened where it was left, nothing before that is asked for.
        let mut there = config(&[]);
        there.stream.start_secs = pl.segments[n - 1].start + 0.1;
        let from = server.state.seen().len();
        let mut d = open_url(&link, &there).unwrap();
        d.settle();
        assert_eq!(d.current_segment(), Some(n - 1));
        assert_eq!(
            server.state.seen().len() - from,
            2,
            "the playlist and one segment"
        );
        // The engine asks for the place once more: no request.
        d.seek(there.stream.start_secs).unwrap();
        assert_eq!(d.next_packet().unwrap().unwrap(), first);
        assert_eq!(server.state.seen().len() - from, 2);
        // A place that this film does not have: from the start.
        there.stream.start_secs = 5000.0;
        assert_eq!(open_url(&link, &there).unwrap().current_segment(), Some(0));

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

        let mut local = open_file(&list).unwrap();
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

        let mut local = open_file(&list).unwrap();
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
        let mut http = open(&server.url("/f/media.m3u8?token=PRIVATE"), &[]).unwrap();
        assert_eq!(collect(&mut http), all);
        http.settle();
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
        let e = open(&server.url("/m/media.m3u8?token=PRIVATE"), &[]).unwrap_err();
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
            let mut d = open(&list, &headers).expect("open encrypted HLS");
            let all = collect(&mut d);
            check_continuous(&all, 75);
            d.settle();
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
            let e = open(&server.url("/e/media.m3u8"), &[]).unwrap_err();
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
            let msg = open(&server.url("/e/media.m3u8"), &[])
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
        let plain = collect(&mut open_file(&dir.join("media.m3u8")).unwrap());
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
        let mut local = open_file(&enc_dir.join("media.m3u8")).unwrap();
        assert_eq!(collect(&mut local), plain);
        let files = routes(&enc_dir, "/x/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut http = open(&server.url("/x/media.m3u8"), &[]).unwrap();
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
        let Playlist::Master(parsed) =
            parse_playlist(&master, &Location::Path(dir.join("master.m3u8"))).unwrap()
        else {
            panic!("master expected: {master}");
        };
        assert_eq!(parsed.variants.len(), 1, "{master}");
        let rs = &parsed.media;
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
        let audio_list = |r: &Media| match r.location.as_ref().unwrap() {
            Location::Path(p) => p.clone(),
            Location::Url(_) => unreachable!(),
        };
        // Each rendition's audio, played alone.
        let alone = |r: &Media| -> Vec<Vec<u8>> {
            let mut d = open_file(&audio_list(r)).unwrap();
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
        let mut d = open(&server.url("/r/master.m3u8?token=PRIVATE"), &headers)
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
        let mut fresh = open(&server.url("/r/master.m3u8?token=PRIVATE"), &headers).unwrap();
        fresh.settle();
        fresh.select_audio_track(t1.track_id).unwrap();
        fresh.settle();
        fresh.seek(0.0).unwrap();
        fresh.settle();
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
            let mut other = open(&server.url("/r/master.m3u8"), &headers).unwrap();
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

    /// Memory for one segment ahead and none behind: every step of a test is
    /// one of the reader.
    fn tight(url: &str) -> SegmentedDemuxer {
        let config = HttpConfig {
            block_size: 1024,
            max_cached_blocks: 1,
            ..config(&[])
        };
        open_url(url, &config).unwrap()
    }

    /// Reads until segment `to` is in hand, the loader keeping up.
    fn read_to(d: &mut SegmentedDemuxer, to: usize) -> Vec<Packet> {
        let mut all = Vec::new();
        while d.current_segment() != Some(to) {
            d.settle();
            all.push(d.next_packet().unwrap().expect("more segments"));
        }
        all
    }

    /// The rest, the loader keeping up.
    fn read_on(d: &mut SegmentedDemuxer) -> Vec<Packet> {
        let next = || {
            d.settle();
            d.next_packet().unwrap()
        };
        std::iter::from_fn(next).collect()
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
        let lo_only = collect(&mut open_file(&lo_list).unwrap());
        let mut files = routes(&dir.join("lo"), "/a/lo/");
        files.extend(routes(&dir.join("hi"), "/a/hi/"));
        files.push(("/a/master.m3u8".into(), master.into_bytes()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let url = server.url("/a/master.m3u8?token=PRIVATE");

        // Fast loopback: stays on the top H.264 rung (the HEVC one is not a candidate).
        let mut d = open(&url, &[]).unwrap();
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        let fast = collect(&mut d);
        assert_eq!(d.variant_switches(), 0);
        check_continuous(&fast, 150);

        // Throughput below 1.15 x 900k: down to 300k. Segment 1 is here
        // already, so it still plays; the low variant follows, its playlist
        // and first segment downloaded meanwhile.
        let mut d = tight(&url);
        d.settle();
        d.pin_throughput(Some(500_000.0));
        let from = server.state.seen().len();
        let mut all = read_to(&mut d, 1);
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        d.settle();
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
        // Back over the change: each part in the quality it was played in,
        // on one timeline.
        d.seek(0.0).unwrap();
        let again = collect(&mut d);
        check_continuous(&again, 150);

        // Up again only after two segments with room for 1.6 x 900k.
        let mut d = tight(&url);
        d.settle();
        d.pin_throughput(Some(100_000.0));
        let mut all = read_to(&mut d, 1);
        d.pin_throughput(Some(10_000_000.0));
        all.extend(read_to(&mut d, 2));
        assert_eq!(d.variant_bandwidth(), Some(300_000), "not at once");
        all.extend(read_on(&mut d));
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        assert_eq!(d.variant_switches(), 2);
        check_continuous(&all, 150);

        // A seek away drops a change under way; playback goes on and adapts.
        let mut d = tight(&url);
        d.settle();
        d.pin_throughput(Some(500_000.0));
        d.next_packet().unwrap();
        assert!(d.main.lane.change.is_some());
        d.seek(3.5).unwrap();
        let rest = read_on(&mut d);
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        assert!(rest
            .windows(2)
            .all(|w| w[0].kind != w[1].kind || w[1].dts_secs > w[0].dts_secs));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The line falls while a segment is under way: it is given up for a
    /// smaller one, and not waited for.
    #[test]
    fn a_segment_that_would_come_too_late_is_given_up() {
        let Some((dir, master)) = abr_sample("abrlate") else {
            return;
        };
        // The large variant's segments are some 2 MB, for one second.
        let mut files = routes(&dir.join("lo"), "/l/lo/");
        for (path, mut data) in routes(&dir.join("hi"), "/l/hi/") {
            if path.ends_with(".ts") {
                // (Empty packets: nobody reads them.)
                let null = [&[0x47, 0x1F, 0xFF, 0x10][..], &[0xFF; 184]].concat();
                data.extend(null.repeat(10_000));
            }
            files.push((path, data));
        }
        files.push(("/l/master.m3u8".into(), master.into_bytes()));
        let options = ServerOptions {
            ignore_ranges: true,
            ..ServerOptions::default()
        };
        let files = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
        let server = TestServer::start(files, options);
        let mut d = tight(&server.url("/l/master.m3u8"));
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        // From here on 20 kB a second: a minute and a half for each of them.
        server.state.bytes_per_sec.store(20_000, Ordering::SeqCst);
        d.main.lane.loader.clear();
        let began = Instant::now();
        let mut all = Vec::new();
        while d.variant_bandwidth() == Some(900_000) {
            all.push(d.next_packet().unwrap().expect("more"));
        }
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(d.variant_bandwidth(), Some(300_000));
        server.state.bytes_per_sec.store(0, Ordering::SeqCst);
        all.extend(collect(&mut d));
        check_continuous(&all, 150);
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
        let mut d = tight(&server.url("/e/master.m3u8"));
        d.settle();
        d.pin_throughput(Some(500_000.0));
        let mut all = Vec::new();
        for segment in [1, 2] {
            // Everything the boundary needs is here before it.
            for _ in 0..3 {
                all.push(d.next_packet().unwrap().expect("a packet"));
                d.settle();
            }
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
    fn a_step_down_and_up_again_brings_the_first_quality_s_sets_back() {
        let mut files = Vec::new();
        for (sub, size) in [("lo", "80x60"), ("hi", "160x120")] {
            let args = [
                "-hls_segment_type",
                "fmp4",
                "-hls_fmp4_init_filename",
                "init.mp4",
            ];
            let sized = |a: &str| {
                a.replace("duration=2", "duration=6")
                    .replace("size=160x120", &format!("size={size}"))
            };
            let name = format!("abrsets{sub}");
            let Some((dir, text)) = hls_sample_with(&name, &args, "seg%d.m4s", sized) else {
                return;
            };
            for (path, data) in routes(&dir, &format!("/s/{sub}/")) {
                let list = path.ends_with(".m3u8");
                files.push((
                    path,
                    if list {
                        text.clone().into_bytes()
                    } else {
                        data
                    },
                ));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        let master = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=80x60\n\
            lo/media.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=160x120\n\
            hi/media.m3u8\n";
        files.push(("/s/master.m3u8".into(), master.as_bytes().to_vec()));
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let mut d = tight(&server.url("/s/master.m3u8"));
        d.settle();
        assert_eq!(d.variant_bandwidth(), Some(900_000));
        let first = d.info().video.as_ref().unwrap().clone();
        let sets = parameter_set_nals(&first.codec, &first.extra_data, 4).unwrap();
        d.pin_throughput(Some(100_000.0));
        let (mut was, mut changes) = (Some(900_000), Vec::new());
        while let Some(p) = d.next_packet().unwrap() {
            d.settle();
            if d.current_segment() == Some(2) {
                d.pin_throughput(Some(10_000_000.0));
            }
            let is = d.variant_bandwidth();
            if is != was && p.kind == TrackKind::Video && p.is_keyframe {
                was = is;
                // (An access unit of 4-byte lengths: the sets come first.)
                changes.push((is, p.data[4] & 0x1f, p.data.starts_with(&sets)));
            }
        }
        assert_eq!(
            changes,
            [(Some(300_000), 7, false), (Some(900_000), 7, true)],
            "each change brings the sets that its pictures need"
        );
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
        let mut d = tight(&server.url("/n/master.m3u8"));
        d.settle();
        d.pin_throughput(Some(800_000.0));
        let all = collect(&mut d);
        check_continuous(&all, 150);
        assert_eq!(d.blocked, [None, Some(None), None]);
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

    #[test]
    fn redirected_playlist_resolves_segments_and_keeps_secrets_home() {
        let Some((dir, text)) = hls_sample("redir", &["-hls_flags", "single_file"]) else {
            return;
        };
        assert!(text.contains("BYTERANGE"), "{text}");
        let local = collect(&mut open_file(&dir.join("media.m3u8")).unwrap());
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
        let mut d = open(&origin.url("/p/media.m3u8"), &headers).unwrap();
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
        let mut d = open(&home.url("/list.m3u8"), &headers).unwrap();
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
        let mut d = open_with(&server.url("/c/media.m3u8"), &cancel).unwrap();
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

    /// Regression: the next press was heard once all of the segment for the one before it was
    /// there, however long that took.
    #[test]
    fn a_seek_gives_way_to_the_next_press() {
        let Some((dir, _)) = hls_sample("gives-way", &[]) else {
            return;
        };
        let files = routes(&dir, "/c/");
        let server = TestServer::start(
            files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect(),
            ServerOptions::default(),
        );
        let cancel = CancelToken::new();
        let mut d = open_with(&server.url("/c/media.m3u8"), &cancel).unwrap();
        d.next_packet().unwrap();
        server.state.hang.store(true, Ordering::SeqCst);
        let there = d.info().duration_secs - 0.5;
        // On the engine's thread.
        cancel.begin_read(true);
        cancel.interrupt();
        let began = Instant::now();
        assert!(d.seek(there).is_err());
        assert!(cancel.end_read(), "given up, not failed");
        assert!(began.elapsed() < Duration::from_millis(1500));
        // On the one that reads ahead, which the engine wants to seek with.
        let wanted = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            wanted.take_back(true);
        });
        CancelToken::begin_ahead();
        let began = Instant::now();
        while d.next_packet().is_ok_and(|p| p.is_some()) {}
        assert!(CancelToken::end_ahead());
        assert!(began.elapsed() < Duration::from_millis(1200));
        cancel.take_back(false);
        // Nothing is lost by it.
        server.state.hang.store(false, Ordering::SeqCst);
        d.seek(there).unwrap();
        let first = d.next_packet().unwrap().expect("a packet there");
        assert!(first.pts_secs <= there && first.pts_secs > there - 4.0);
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

    #[test]
    fn damaged_playlists_do_not_panic() {
        let master =
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",URI=\"en.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,FRAME-RATE=23.976,\
             CODECS=\"hvc1.1.6.L120.90,mp4a.40.2\",AUDIO=\"a\"\nhi/index.m3u8\n";
        let media = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
             #EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@0\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x00000000000000000000000000000001\n\
             #EXTINF:4.004,\n#EXT-X-BYTERANGE:1000@800\na.mp4\n#EXT-X-DISCONTINUITY\n\
             #EXTINF:2,\n#EXT-X-BYTERANGE:900\na.mp4\n#EXT-X-ENDLIST\n";
        let base = url("https://cdn.example.com/film/index.m3u8");
        for (what, text) in [("master playlist", master), ("media playlist", media)] {
            crate::robust::hammer(what, text.as_bytes(), |bytes| {
                parse_playlist(&String::from_utf8_lossy(&bytes), &base).is_ok()
            });
        }
    }
}
