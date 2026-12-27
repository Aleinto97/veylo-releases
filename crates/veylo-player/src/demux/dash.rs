//! DASH (`.mpd`, video on demand): the film in segments that a manifest
//! describes ([`super::segmented`] plays it).
//!
//! - The manifest is parsed by [`super::dash_mpd::parse_mpd`], its segments
//!   expanded by [`super::dash_mpd::expand_segments`]; those of a
//!   `SegmentBase` stand in the `sidx` index of its file.
//! - The video `Representation`s are the qualities: H.264, HEVC, VP9 and AV1,
//!   or those that do not say. Dolby Vision (`dvh1`/`dvhe`, `dav1`,
//!   `dva1`/`dvav`) plays through its base layer; the profile the manifest
//!   names (codecs, `supplementalCodecs` or a property) fills in the video
//!   track's when the init segment carries none.
//! - Audio `AdaptationSet`s are sounds to choose from, named by their `Label`
//!   and what they are for. Without any, the sound in the video segments is.
//! - Text `AdaptationSet`s are subtitles: WebVTT and TTML, in files of their
//!   own or in fMP4 segments.
//! - What there is in WebM too is taken from MP4.
//! - Periods play one after another, each with the representations that go on
//!   with those before them.
//! - Strict size bounds hold (MPD 4 MiB, init 16 MiB, segment 256 MiB), and
//!   malformed, empty or truncated manifests are errors.
//!
//! Privacy: manifest/segment URLs (paths, queries, tokens) and header values are
//! never logged or included in error messages; only the host (or `"local file"`)
//! is reported.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use url::Url;

use super::dash_mpd::{
    base_url_layers, expand_segments_relative, fill_period_durations, parse_byte_range, parse_mpd,
    DashAdaptationSet, DashManifest, DashManifestType, DashPeriod, DashRepresentation,
    DashSegmentBase, MAX_EXPANDED_SEGMENTS, MAX_MPD_BYTES as MPD_BYTE_LIMIT,
};
use super::quality::{video_codec, Quality};
use super::segmented::{
    ByteRange, Fetcher, InitSection, Listing, Location, MediaPlaylist, Presentation, Rendition,
    Rung, Segment, SegmentedDemuxer,
};
use crate::io::{Cookies, HttpConfig};
use crate::{AudioCodec, PlayerError, Result};

/// Largest MPD manifest accepted (4 MiB).
const MAX_MPD_BYTES: u64 = MPD_BYTE_LIMIT as u64;
/// Largest `sidx` segment index read for a `SegmentBase` representation.
const MAX_INDEX_BYTES: u64 = 4 << 20;
/// `BaseURL` combinations tried for one segment (the first is preferred).
const MAX_BASES: usize = 4;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

/// Resolves `reference` against `base` like a browser (RFC 3986): `BaseURL`
/// levels and segment references alike. An empty reference is `base`
/// itself. Local manifests resolve through `file:` URLs so a directory
/// `BaseURL` (`video/`) keeps its meaning; remote ones never reach files.
fn join_ref(base: &Location, reference: &str) -> Result<Location> {
    let r = reference.trim();
    if r.is_empty() {
        return Ok(base.clone());
    }
    match base {
        Location::Url(_) => base.resolve(r),
        Location::Path(p) => {
            let abs = if p.is_absolute() {
                p.clone()
            } else {
                std::env::current_dir()
                    .map_err(|e| err(format!("DASH local path: {}", e.kind())))?
                    .join(p)
            };
            // A directory BaseURL ("video/") keeps its trailing slash so the
            // next layer joins inside it rather than next to it.
            let raw = abs.as_os_str().to_string_lossy();
            let is_dir = raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR);
            let file_url = if is_dir {
                Url::from_directory_path(&abs)
            } else {
                Url::from_file_path(&abs)
            };
            let Ok(file_url) = file_url else {
                return base.resolve(r);
            };
            let joined = file_url
                .join(r)
                .map_err(|_| err("invalid relative URI in DASH manifest"))?;
            match joined.scheme() {
                "file" => {
                    let dir = joined.path().ends_with('/');
                    joined
                        .to_file_path()
                        .map(|p| Location::Path(if dir { p.join("") } else { p }))
                        .map_err(|_| err("invalid file:// URI in DASH manifest"))
                }
                "http" | "https" => Ok(Location::Url(joined)),
                s => Err(err(format!(
                    "unsupported URI scheme {s:?} in DASH manifest"
                ))),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Manifest selection helpers
// ---------------------------------------------------------------------------

const PLAYABLE_VIDEO_PREFIXES: &[&str] = &[
    "avc1", "avc3", "hvc1", "hev1", "dvh1", "dvhe", "dav1", "dva1", "dvav", "vp09", "vp9", "av01",
];

const AUDIO_CODEC_PREFIXES: &[&str] = &["mp4a", "opus", "flac", "ac-3", "ec-3", "vorbis"];

fn effective_codecs<'a>(adaptation: &'a DashAdaptationSet, rep: &'a DashRepresentation) -> &'a str {
    rep.codecs
        .as_deref()
        .or(adaptation.codecs.as_deref())
        .unwrap_or("")
        .trim()
}

/// Dolby Vision profile a video representation declares: a DV `codecs`
/// string (`dvh1.05.06`), else SCTE 214 `supplementalCodecs`
/// (`dvh1.08.06` on an `hvc1` base layer), else a `SupplementalProperty` /
/// `EssentialProperty` whose value is a DV codec string. The
/// Representation's own values come before its AdaptationSet's.
fn dovi_profile_of(adaptation: &DashAdaptationSet, rep: &DashRepresentation) -> Option<u8> {
    let from_list = |list: Option<&String>| {
        list?
            .split([',', ' '])
            .find_map(|c| super::dovi_codec(c).and_then(|(_, p)| p))
    };
    let from_properties =
        |props: &[(String, String)]| props.iter().find_map(|(_, value)| from_list(Some(value)));
    from_list(rep.codecs.as_ref().or(adaptation.codecs.as_ref()))
        .or_else(|| from_list(rep.supplemental_codecs.as_ref()))
        .or_else(|| from_list(adaptation.supplemental_codecs.as_ref()))
        .or_else(|| from_properties(&rep.properties))
        .or_else(|| from_properties(&adaptation.properties))
}

fn effective_mime<'a>(adaptation: &'a DashAdaptationSet, rep: &'a DashRepresentation) -> &'a str {
    rep.mime_type
        .as_deref()
        .or(adaptation.mime_type.as_deref())
        .unwrap_or("")
        .trim()
}

fn is_video_adaptation(adaptation: &DashAdaptationSet) -> bool {
    if let Some(ct) = adaptation.content_type.as_deref() {
        if ct.eq_ignore_ascii_case("video") {
            return true;
        }
        if ct.eq_ignore_ascii_case("audio") || ct.eq_ignore_ascii_case("text") {
            return false;
        }
    }
    if let Some(mime) = adaptation.mime_type.as_deref() {
        let m = mime.to_ascii_lowercase();
        if m.starts_with("video/") {
            return true;
        }
        if m.starts_with("audio/") || m.starts_with("text/") {
            return false;
        }
    }
    adaptation.representations.iter().any(|r| {
        let m = effective_mime(adaptation, r).to_ascii_lowercase();
        if m.starts_with("video/") {
            return true;
        }
        if r.width.is_some() || r.height.is_some() {
            return true;
        }
        let codecs = effective_codecs(adaptation, r).to_ascii_lowercase();
        codecs.split(',').any(|c| {
            let c = c.trim();
            PLAYABLE_VIDEO_PREFIXES.iter().any(|p| c.starts_with(p))
        })
    })
}

fn is_audio_adaptation(adaptation: &DashAdaptationSet) -> bool {
    if let Some(ct) = adaptation.content_type.as_deref() {
        if ct.eq_ignore_ascii_case("audio") {
            return true;
        }
        if ct.eq_ignore_ascii_case("video") || ct.eq_ignore_ascii_case("text") {
            return false;
        }
    }
    if let Some(mime) = adaptation.mime_type.as_deref() {
        let m = mime.to_ascii_lowercase();
        if m.starts_with("audio/") {
            return true;
        }
        if m.starts_with("video/") || m.starts_with("text/") {
            return false;
        }
    }
    adaptation.representations.iter().any(|r| {
        let m = effective_mime(adaptation, r).to_ascii_lowercase();
        if m.starts_with("audio/") {
            return true;
        }
        let codecs = effective_codecs(adaptation, r).to_ascii_lowercase();
        codecs.split(',').any(|c| {
            let c = c.trim();
            AUDIO_CODEC_PREFIXES.iter().any(|p| c.starts_with(p))
        })
    })
}

fn is_text_adaptation(adaptation: &DashAdaptationSet) -> bool {
    let is = |kind: &Option<String>, names: &[&str]| {
        let kind = kind.as_deref().unwrap_or("").to_ascii_lowercase();
        names.iter().any(|n| kind.starts_with(n))
    };
    let texts = ["text/vtt", "application/ttml+xml", "application/x-mp4-vtt"];
    let rep = adaptation.representations.first();
    let codecs = |c: &Option<String>| is(c, &["wvtt", "stpp"]);
    is(&adaptation.mime_type, &texts)
        || codecs(&adaptation.codecs)
        || rep.is_some_and(|r| is(&r.mime_type, &texts) || codecs(&r.codecs))
}

/// What a set of sound or subtitles is for, beside the film's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// It says so itself.
    Main,
    Plain,
    HearingImpaired,
    Described,
    Commentary,
    Forced,
}

impl Purpose {
    fn of(adaptation: &DashAdaptationSet) -> Self {
        let mut purpose = Self::Plain;
        for (scheme, value) in &adaptation.roles {
            purpose = match (
                &*value.to_ascii_lowercase(),
                scheme.contains("AudioPurposeCS"),
            ) {
                ("1", true) | ("description", _) => Self::Described,
                ("commentary", _) => Self::Commentary,
                ("2", true) | ("enhanced-audio-intelligibility" | "caption", _) => {
                    Self::HearingImpaired
                }
                ("forced-subtitle" | "forced_subtitle", _) => Self::Forced,
                ("main", _) if purpose == Self::Plain => Self::Main,
                _ => purpose,
            };
        }
        purpose
    }

    /// (In words the app knows.)
    fn name(self) -> Option<&'static str> {
        match self {
            Self::Main | Self::Plain | Self::Forced => None,
            Self::HearingImpaired => Some("Hearing impaired"),
            Self::Described => Some("Audio description"),
            Self::Commentary => Some("Commentary"),
        }
    }
}

/// The name of a set: what it is called, and what it is for unless the name
/// says so.
fn title_of(adaptation: &DashAdaptationSet) -> String {
    let label = adaptation.label.clone().unwrap_or_default();
    let Some(purpose) = Purpose::of(adaptation).name() else {
        return label;
    };
    let low = label.to_ascii_lowercase();
    let told = ["descri", "comment", "hearing"]
        .iter()
        .any(|word| low.contains(word));
    match label.is_empty() {
        true => purpose.to_string(),
        false if told => label,
        false => format!("{label} ({purpose})"),
    }
}

/// Whether it is in WebM.
fn is_webm(adaptation: &DashAdaptationSet, rep: &DashRepresentation) -> bool {
    effective_mime(adaptation, rep)
        .to_ascii_lowercase()
        .ends_with("/webm")
}

fn audio_codec_hint(codecs: &str) -> AudioCodec {
    for c in codecs.split(',') {
        let c = c.trim().to_ascii_lowercase();
        if c.starts_with("mp4a") {
            return AudioCodec::Aac;
        } else if c.starts_with("opus") {
            return AudioCodec::Opus;
        } else if c.starts_with("flac") {
            return AudioCodec::Flac;
        } else if c.starts_with("ac-3") {
            return AudioCodec::Ac3;
        } else if c.starts_with("ec-3") {
            return AudioCodec::Eac3;
        } else if c.starts_with("vorbis") {
            return AudioCodec::Vorbis;
        }
    }
    AudioCodec::Unknown(codecs.to_string())
}

/// The video representations of a period that may be played, with their
/// adaptation sets: all but those that are there to be sped through.
fn video_representations(
    period: &DashPeriod,
) -> impl Iterator<Item = (&DashAdaptationSet, &DashRepresentation)> {
    let trick = |a: &DashAdaptationSet| a.properties.iter().any(|(s, _)| s.contains("trickmode"));
    let sets = period.adaptation_sets.iter();
    let sets = sets.filter(move |a| is_video_adaptation(a) && !trick(a));
    let all = sets.flat_map(|a| a.representations.iter().map(move |r| (a, r)));
    let all = all.filter(|(a, r)| quality_of(a, r).is_playable());
    let mp4 = all.clone().any(|(a, r)| !is_webm(a, r));
    all.filter(move |(a, r)| !(mp4 && is_webm(a, r)))
}

fn quality_of(ad: &DashAdaptationSet, rep: &DashRepresentation) -> Quality {
    let codecs = effective_codecs(ad, rep);
    let video = video_codec(codecs);
    Quality {
        bandwidth: rep.bandwidth,
        size: rep.width.zip(rep.height),
        declared: !codecs.is_empty(),
        ten_bit: video.as_ref().is_some_and(|v| v.1),
        video: video.map(|v| v.0),
        dolby_vision: dovi_profile_of(ad, rep),
    }
}

/// Selects the highest-bandwidth representation from an audio AdaptationSet.
fn select_audio_representation(adaptation: &DashAdaptationSet) -> Option<&DashRepresentation> {
    adaptation
        .representations
        .iter()
        .rev()
        .max_by_key(|r| (!is_webm(adaptation, r), r.bandwidth))
}

/// The sets of `period` that `is` picks: those in WebM only where there is
/// nothing else.
fn sets_of(period: &DashPeriod, is: fn(&DashAdaptationSet) -> bool) -> Vec<&DashAdaptationSet> {
    let webm = |a: &DashAdaptationSet| a.representations.iter().all(|r| is_webm(a, r));
    let mut sets: Vec<&DashAdaptationSet> = period
        .adaptation_sets
        .iter()
        .filter(|a| is(a) && !a.representations.is_empty())
        .collect();
    if sets.iter().any(|a| !webm(a)) {
        sets.retain(|a| !webm(a));
    }
    sets
}

/// The one of `sets` that goes on with `ad` in a later period: of the same
/// language, codec and purpose, or as much of that as there is, else the one
/// at the same place.
fn goes_on<'a>(
    sets: &[&'a DashAdaptationSet],
    ad: &DashAdaptationSet,
    place: usize,
) -> Option<&'a DashAdaptationSet> {
    let codec = |a: &DashAdaptationSet| {
        let rep = select_audio_representation(a)?;
        Some(audio_codec_hint(effective_codecs(a, rep)))
    };
    let of = |a: &DashAdaptationSet| (codec(a), Purpose::of(a));
    let ours = of(ad);
    let same = |a: &&&DashAdaptationSet| a.lang.is_some() && a.lang == ad.lang;
    let score = |a: &&&DashAdaptationSet| {
        let (codec, purpose) = of(a);
        (codec == ours.0, purpose == ours.1)
    };
    // (Of equal ones the first.)
    let best = sets.iter().rev().filter(same).max_by_key(score);
    best.or_else(|| sets.get(place)).copied()
}

// ---------------------------------------------------------------------------
// Segments
// ---------------------------------------------------------------------------

/// The `BaseURL` chains of a representation, resolved level by level from
/// `root` (the manifest's final URL): the first `BaseURL` of every level
/// first, then each alternative of one level (at most [`MAX_BASES`]).
fn base_candidates(root: &Location, layers: [&[String]; 4]) -> Result<Vec<Location>> {
    let mut picks = vec![[0usize; 4]];
    for (level, urls) in layers.iter().enumerate() {
        for alt in 1..urls.len() {
            let mut pick = [0usize; 4];
            pick[level] = alt;
            picks.push(pick);
        }
    }
    let mut out: Vec<Location> = Vec::new();
    for (n, pick) in picks.iter().enumerate() {
        if out.len() >= MAX_BASES {
            break;
        }
        let mut loc = root.clone();
        let mut usable = true;
        for (level, urls) in layers.iter().enumerate() {
            let Some(b) = urls.get(pick[level]) else {
                continue;
            };
            match join_ref(&loc, b) {
                Ok(next) => loc = next,
                // The preferred chain must resolve; an alternative may not.
                Err(e) if n == 0 => return Err(e),
                Err(_) => {
                    usable = false;
                    break;
                }
            }
        }
        if usable && !out.contains(&loc) {
            out.push(loc);
        }
    }
    Ok(out)
}

/// The segments of `rep` in `period` (starting at `start` seconds of the
/// presentation): `SegmentTemplate`, `SegmentList`, or `SegmentBase` (whose
/// `sidx` index is fetched here). They are numbered from `first` on.
#[allow(clippy::too_many_arguments)]
fn resolve_segments(
    fetcher: &mut Fetcher,
    root: &Location,
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    rep: &DashRepresentation,
    start: f64,
    first: u64,
) -> Result<Vec<Segment>> {
    let layers = base_url_layers(manifest, period, adaptation, rep);
    let bases = base_candidates(root, layers)?;
    let expanded = expand_segments_relative(manifest, period, adaptation, rep);
    if expanded.is_empty() {
        let base = rep
            .segment_base
            .as_ref()
            .or(adaptation.segment_base.as_ref());
        return match base {
            Some(sb) => index_segments(fetcher, &bases, sb, start, first),
            // Subtitles are often one file.
            None if is_text_adaptation(adaptation) => {
                let (location, mirrors) = places(&bases, "")?;
                let length = period.duration.or(manifest.media_presentation_duration);
                Ok(vec![Segment {
                    location,
                    mirrors,
                    duration: length.unwrap_or(f64::from(u32::MAX)),
                    start,
                    sequence: first,
                    discontinuity: 0,
                    byte_range: None,
                    init: None,
                    key: None,
                    gap: false,
                    offset: Some(start),
                    variant: 0,
                }])
            }
            None => Ok(Vec::new()),
        };
    }
    let range = |r: Option<(u64, u64)>| r.map(|(offset, length)| ByteRange { offset, length });
    // Every segment of a representation names the same init section.
    let mut init: Option<(String, Option<ByteRange>, Arc<InitSection>)> = None;
    let mut segments = Vec::with_capacity(expanded.len());
    for (n, seg) in expanded.into_iter().enumerate() {
        let (location, mirrors) = places(&bases, &seg.url)?;
        let init_range = range(seg.init_range);
        let same = init
            .as_ref()
            .filter(|(u, r, _)| Some(u) == seg.init_url.as_ref() && *r == init_range);
        let section = match (same, seg.init_url) {
            (Some((.., section)), _) => Some(Arc::clone(section)),
            (None, Some(url)) => {
                let (location, mirrors) = places(&bases, &url)?;
                let section = Arc::new(InitSection {
                    location,
                    mirrors,
                    byte_range: init_range,
                    key: None,
                });
                init = Some((url, init_range, Arc::clone(&section)));
                Some(section)
            }
            // (Text in files of its own needs none.)
            (None, None) if is_text_adaptation(adaptation) => None,
            (None, None) => return Err(err("DASH segment without an init section")),
        };
        segments.push(Segment {
            location,
            mirrors,
            duration: seg.duration_secs,
            start: start + seg.start_secs,
            sequence: first + n as u64,
            discontinuity: 0,
            byte_range: range(seg.media_range),
            init: section,
            key: None,
            gap: false,
            offset: Some(start - seg.presentation_time_offset_secs),
            variant: 0,
        });
    }
    Ok(segments)
}

/// Where `media` (or the base itself when empty) is: at the first of `bases`,
/// and at the others should it not be there.
fn places(bases: &[Location], media: &str) -> Result<(Location, Vec<Location>)> {
    let mut all = bases.iter().map(|b| join_ref(b, media));
    let first = all
        .next()
        .ok_or_else(|| err("DASH segment has no BaseURL"))??;
    Ok((first, all.filter_map(Result::ok).collect()))
}

/// A parsed `sidx` box.
#[derive(Debug, PartialEq)]
struct SegmentIndex {
    timescale: u32,
    earliest: u64,
    /// File offset of the first referenced byte.
    first_offset: u64,
    /// `(size in bytes, duration in timescale units)` of each subsegment.
    refs: Vec<(u64, u64)>,
}

/// Finds and parses the `sidx` box in `data`, which starts at file offset
/// `at` (offsets in the box count from its end).
fn parse_sidx(data: &[u8], at: u64) -> Result<SegmentIndex> {
    let bad = || err("DASH segment index (sidx) is malformed");
    let be32 = |b: &[u8], i: usize| -> Option<u32> {
        Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
    };
    let be64 = |b: &[u8], i: usize| -> Option<u64> {
        Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
    };
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = be32(data, pos).ok_or_else(bad)?;
        let kind = &data[pos + 4..pos + 8];
        let (size, header) = match size32 {
            1 => (be64(data, pos + 8).ok_or_else(bad)?, 16usize),
            0 => ((data.len() - pos) as u64, 8),
            n => (u64::from(n), 8),
        };
        if size < header as u64 {
            return Err(bad());
        }
        if kind != b"sidx" {
            pos = usize::try_from(size)
                .ok()
                .and_then(|s| pos.checked_add(s))
                .ok_or_else(bad)?;
            continue;
        }
        let body_end = usize::try_from(size)
            .ok()
            .and_then(|s| pos.checked_add(s))
            .filter(|&e| e <= data.len())
            .ok_or_else(bad)?;
        let b = &data[pos + header..body_end];
        let version = *b.first().ok_or_else(bad)?;
        let timescale = be32(b, 8).ok_or_else(bad)?;
        let (earliest, first_offset, mut i) = if version == 0 {
            (
                u64::from(be32(b, 12).ok_or_else(bad)?),
                u64::from(be32(b, 16).ok_or_else(bad)?),
                20,
            )
        } else {
            (
                be64(b, 12).ok_or_else(bad)?,
                be64(b, 20).ok_or_else(bad)?,
                28,
            )
        };
        let count = b
            .get(i + 2..i + 4)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .ok_or_else(bad)?;
        i += 4;
        let mut refs = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let word = be32(b, i).ok_or_else(bad)?;
            let duration = be32(b, i + 4).ok_or_else(bad)?;
            if word & 0x8000_0000 != 0 {
                return Err(err("DASH hierarchical segment index is not supported"));
            }
            refs.push((u64::from(word & 0x7FFF_FFFF), u64::from(duration)));
            i += 12;
            if refs.len() >= MAX_EXPANDED_SEGMENTS {
                break;
            }
        }
        if timescale == 0 {
            return Err(bad());
        }
        let anchor = at
            .checked_add(body_end as u64)
            .and_then(|a| a.checked_add(first_offset))
            .ok_or_else(bad)?;
        return Ok(SegmentIndex {
            timescale,
            earliest,
            first_offset: anchor,
            refs,
        });
    }
    Err(err("DASH segment index has no sidx box"))
}

/// The segments of a `SegmentBase` representation: byte ranges of one file
/// listed by its `sidx` index (fetched from `indexRange`).
fn index_segments(
    fetcher: &mut Fetcher,
    bases: &[Location],
    sb: &DashSegmentBase,
    start: f64,
    first: u64,
) -> Result<Vec<Segment>> {
    let (index_at, index_len) = sb
        .index_range
        .as_deref()
        .and_then(parse_byte_range)
        .ok_or_else(|| err("DASH SegmentBase without a valid indexRange"))?;
    let (file, mirrors) = places(bases, "")?;
    let range = ByteRange {
        offset: index_at,
        length: index_len,
    };
    let what = "segment index";
    let data = fetcher.fetch_any(&file, &mirrors, Some(range), what, MAX_INDEX_BYTES, None)?;
    let index = parse_sidx(&data, index_at)?;
    let ts = f64::from(index.timescale);
    let pto_secs = sb.presentation_time_offset.unwrap_or(0) as f64
        / sb.timescale
            .filter(|&t| t > 0)
            .unwrap_or(u64::from(index.timescale)) as f64;
    // The init section: as declared, else everything before the index.
    let declared = sb
        .initialization_range
        .as_deref()
        .and_then(parse_byte_range);
    let init_range = declared.or((index_at > 0).then_some((0, index_at)));
    let init_url = sb.initialization_url.as_deref().unwrap_or_default();
    let (location, init_mirrors) = places(bases, init_url)?;
    let init = Arc::new(InitSection {
        location,
        mirrors: init_mirrors,
        byte_range: init_range.map(|(offset, length)| ByteRange { offset, length }),
        key: None,
    });
    let mut segments = Vec::with_capacity(index.refs.len());
    let mut offset = index.first_offset;
    let mut t = index.earliest;
    for (i, &(size, dur)) in index.refs.iter().enumerate() {
        segments.push(Segment {
            location: file.clone(),
            mirrors: mirrors.clone(),
            duration: dur as f64 / ts,
            start: start + t as f64 / ts - pto_secs,
            sequence: first + i as u64,
            discontinuity: 0,
            byte_range: Some(ByteRange {
                offset,
                length: size,
            }),
            init: Some(Arc::clone(&init)),
            key: None,
            gap: false,
            offset: Some(start - pto_secs),
            variant: 0,
        });
        offset = offset.saturating_add(size);
        t = t.saturating_add(dur);
    }
    Ok(segments)
}

// ---------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------

/// Which representation plays in a period: the period, its adaptation set and
/// the place in there, and where the period starts.
#[derive(Debug, Clone, Copy)]
struct Pick {
    period: usize,
    set: usize,
    rep: usize,
    start: f64,
}

impl Pick {
    fn of(self, manifest: &DashManifest) -> (&DashPeriod, &DashAdaptationSet, &DashRepresentation) {
        let period = &manifest.periods[self.period];
        let set = &period.adaptation_sets[self.set];
        (period, set, &set.representations[self.rep])
    }
}

/// The list of a stream that plays `picks` one after another.
fn listing(manifest: &Arc<DashManifest>, root: &Location, picks: Vec<Pick>) -> Listing {
    let (manifest, root) = (Arc::clone(manifest), root.clone());
    Listing::Asked(Arc::new(move |fetcher: &mut Fetcher| {
        let mut segments: Vec<Segment> = Vec::new();
        for pick in &picks {
            let (period, set, rep) = pick.of(&manifest);
            let first = segments.len() as u64;
            let (root, start) = (&root, pick.start);
            let some = resolve_segments(fetcher, root, &manifest, period, set, rep, start, first)?;
            let run = pick.period as u64;
            segments.extend(some.into_iter().map(|s| Segment {
                discontinuity: run,
                ..s
            }));
        }
        let longest = segments.iter().map(|s| s.duration).fold(0.0, f64::max);
        Ok(MediaPlaylist {
            target_duration: longest,
            segments,
            ended: true,
            ..MediaPlaylist::default()
        })
    }))
}

/// The film that manifest `xml`, found at `root` (its final URL), describes.
fn film(root: &Location, fetcher: &mut Fetcher, xml: &str) -> Result<Presentation> {
    let mut manifest = parse_mpd(xml)?;
    fill_period_durations(&mut manifest);
    if manifest.manifest_type == DashManifestType::Dynamic {
        return Err(err("live (dynamic) DASH manifests are not supported"));
    }
    if manifest.periods.is_empty() {
        return Err(err("DASH manifest has no <Period> elements"));
    }
    let manifest = Arc::new(manifest);
    // Where each period starts: as it says, else where the one before ends.
    let mut starts = Vec::with_capacity(manifest.periods.len());
    let mut end = 0.0f64;
    for (i, period) in manifest.periods.iter().enumerate() {
        let start = period.start.unwrap_or(end);
        starts.push(start);
        end = match period.duration {
            Some(d) => start + d,
            None if i + 1 == manifest.periods.len() => start,
            None => {
                let best = video_representations(period).max_by_key(|(_, r)| r.bandwidth);
                let segments = match best {
                    Some((a, r)) => {
                        resolve_segments(fetcher, root, &manifest, period, a, r, start, 0)?
                    }
                    None => Vec::new(),
                };
                segments.last().map_or(start, |s| s.start + s.duration)
            }
        };
    }
    let place = |period: usize, ad: &DashAdaptationSet, rep: &DashRepresentation| {
        let sets = &manifest.periods[period].adaptation_sets;
        let set = sets.iter().position(|a| std::ptr::eq(a, ad))?;
        let rep = ad
            .representations
            .iter()
            .position(|r| std::ptr::eq(r, rep))?;
        let start = starts[period];
        Some(Pick {
            period,
            set,
            rep,
            start,
        })
    };
    // The qualities are those of the first period with a picture. Later ones
    // go on with the representation of the same name, else the one nearest.
    let first = (0..manifest.periods.len())
        .find(|&p| video_representations(&manifest.periods[p]).next().is_some())
        .ok_or_else(|| err("DASH manifest has no playable video AdaptationSet"))?;
    // Sounds and subtitles, each with what goes on with it later.
    let renditions = |is: fn(&DashAdaptationSet) -> bool| -> Vec<(Purpose, Rendition)> {
        let mut all = Vec::new();
        for (pos, ad) in sets_of(&manifest.periods[first], is)
            .into_iter()
            .enumerate()
        {
            let Some(rep) = select_audio_representation(ad) else {
                continue;
            };
            let mut picks: Vec<Pick> = place(first, ad, rep).into_iter().collect();
            for (later, period) in manifest.periods.iter().enumerate().skip(first + 1) {
                let ad = goes_on(&sets_of(period, is), ad, pos);
                let rep = ad.and_then(|a| select_audio_representation(a).map(|r| (a, r)));
                picks.extend(rep.and_then(|(a, r)| place(later, a, r)));
            }
            let language = ad.lang.clone().unwrap_or_default();
            let mut name = title_of(ad);
            if name.is_empty() && language.is_empty() {
                // (A language is a name already.)
                name = ad.id.clone().unwrap_or_default();
            }
            let purpose = Purpose::of(ad);
            all.push((
                purpose,
                Rendition {
                    name,
                    language,
                    default: false,
                    autoselect: matches!(purpose, Purpose::Main | Purpose::Plain),
                    forced: purpose == Purpose::Forced,
                    channels: None,
                    codec: Some(audio_codec_hint(effective_codecs(ad, rep))),
                    listing: Some(listing(&manifest, root, picks)),
                },
            ));
        }
        all
    };
    let mut sounds = renditions(is_audio_adaptation);
    // The one that calls itself the main one, or the first for everybody.
    let main = [Purpose::Main, Purpose::Plain]
        .iter()
        .find_map(|p| sounds.iter().position(|(purpose, _)| purpose == p));
    if let Some((_, sound)) = sounds.get_mut(main.unwrap_or(0)) {
        sound.default = true;
    }
    let sounds: Vec<Rendition> = sounds.into_iter().map(|(_, r)| r).collect();
    let texts = renditions(is_text_adaptation)
        .into_iter()
        .map(|(_, r)| r)
        .collect();
    let mut rungs: Vec<Rung> = Vec::new();
    for (ad, rep) in video_representations(&manifest.periods[first]) {
        let mut picks: Vec<Pick> = place(first, ad, rep).into_iter().collect();
        for (later, period) in manifest.periods.iter().enumerate().skip(first + 1) {
            // (The decoder goes on: the codec counts before the name.)
            let codec = quality_of(ad, rep).video;
            let pixels = |r: &DashRepresentation| {
                u64::from(r.width.unwrap_or(0)) * u64::from(r.height.unwrap_or(0))
            };
            let near = |(a, r): &(&DashAdaptationSet, &DashRepresentation)| {
                let other = quality_of(a, r).video != codec;
                let size = pixels(r).abs_diff(pixels(rep));
                (
                    other,
                    r.id != rep.id,
                    size,
                    r.bandwidth.abs_diff(rep.bandwidth),
                )
            };
            let best = video_representations(period).min_by_key(near);
            picks.extend(best.and_then(|(a, r)| place(later, a, r)));
        }
        rungs.push(Rung {
            quality: quality_of(ad, rep),
            sound_group: (!sounds.is_empty()).then(String::new),
            sound_apart: !sounds.is_empty(),
            listing: listing(&manifest, root, picks),
        });
    }
    rungs.sort_by_key(|r| r.quality.bandwidth);
    let one = (manifest.periods.len() == 1)
        .then(|| manifest.periods[0].duration)
        .flatten();
    let duration = manifest.media_presentation_duration.or(one);
    Ok(Presentation {
        label: root.label(),
        rungs,
        sounds: HashMap::from([(String::new(), sounds)]),
        texts,
        duration: duration.filter(|d| d.is_finite() && *d > 0.0),
    })
}

/// Opens an `http://` / `https://` MPD manifest. The headers of `config` go
/// with every request to its origin (only the public ones elsewhere). URLs
/// and header values are never logged.
pub fn open_url(url: &str, config: &HttpConfig) -> Result<SegmentedDemuxer> {
    let parsed = Url::parse(url).map_err(|_| PlayerError::Network("invalid DASH URL".into()))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(PlayerError::Network(format!(
            "unsupported URL scheme {:?}",
            parsed.scheme()
        )));
    }
    let fetcher = Fetcher::new("DASH", &config.headers, config.cancel.clone());
    open_location(&Location::Url(parsed), fetcher, config)
}

/// Opens a manifest already downloaded from `url` (the final URL after
/// redirects: relative references resolve against it), whose server set
/// `cookies`. The headers belong to `origin`, the link as given.
pub(crate) fn open_url_text(
    url: Url,
    origin: &Url,
    cookies: Cookies,
    config: &HttpConfig,
    xml: &str,
) -> Result<SegmentedDemuxer> {
    let mut fetcher = Fetcher::new("DASH", &config.headers, config.cancel.clone());
    fetcher.http.set_origin(origin);
    fetcher.http.set_cookies(cookies);
    open_xml(&Location::Url(url), fetcher, config, xml)
}

/// Opens a local `.mpd` manifest, resolving relative segment paths on disk.
pub fn open_file(path: &Path) -> Result<SegmentedDemuxer> {
    let fetcher = Fetcher::new("DASH", &[], None);
    open_location(
        &Location::Path(path.to_path_buf()),
        fetcher,
        &HttpConfig::default(),
    )
}

fn open_location(
    from: &Location,
    mut fetcher: Fetcher,
    config: &HttpConfig,
) -> Result<SegmentedDemuxer> {
    let (xml, base) = fetcher.text(from, "manifest", MAX_MPD_BYTES, None)?;
    open_xml(&base, fetcher, config, &xml)
}

fn open_xml(
    base: &Location,
    mut fetcher: Fetcher,
    config: &HttpConfig,
    xml: &str,
) -> Result<SegmentedDemuxer> {
    let film = film(base, &mut fetcher, xml)?;
    SegmentedDemuxer::open(film, fetcher, config.stream.clone(), config.memory())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::quality::{self, StreamHints};
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::{Demuxer, Packet, TrackKind, VideoCodec};
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn open(url: &str, headers: &[(String, String)]) -> Result<SegmentedDemuxer> {
        let config = HttpConfig {
            headers: headers.to_vec(),
            ..HttpConfig::default()
        };
        open_url(url, &config)
    }

    /// The representations of `period` in the order they are tried.
    fn tried(period: &DashPeriod) -> Vec<String> {
        let mut all: Vec<_> = video_representations(period).collect();
        all.sort_by_key(|(_, r)| r.bandwidth);
        let qualities: Vec<Quality> = all.iter().map(|(a, r)| quality_of(a, r)).collect();
        let order = quality::order(&qualities, &StreamHints::default());
        order.into_iter().map(|i| all[i].1.id.clone()).collect()
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Option<Self> {
            let dir =
                std::env::temp_dir().join(format!("veylo-dash-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).ok()?;
            Some(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Generates a 4 s H.264 video (160x120, 25 fps, GOP 25) + 2 separate
    /// AAC audio streams (stereo `eng`, mono `ita`) packaged as VOD MPEG-DASH
    /// with 2 s segments. Returns `None` if ffmpeg is unavailable.
    fn make_dash_fixture(dir: &Path) -> Option<PathBuf> {
        let mpd_path = dir.join("manifest.mpd");
        let status = Command::new("ffmpeg")
            .current_dir(dir)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000:duration=4",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "libx264",
                "-g",
                "25",
                "-keyint_min",
                "25",
                "-sc_threshold",
                "0",
                "-bf",
                "2",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-ac:a:0",
                "2",
                "-ac:a:1",
                "1",
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=ita",
                "-f",
                "dash",
                "-seg_duration",
                "2",
                "-init_seg_name",
                "init-$RepresentationID$.m4s",
                "-media_seg_name",
                "chunk-$RepresentationID$-$Number%05d$.m4s",
                "manifest.mpd",
            ])
            .status()
            .ok()?;
        if !status.success() || !mpd_path.exists() {
            eprintln!("ffmpeg could not generate DASH fixture; skipping");
            return None;
        }
        Some(mpd_path)
    }

    fn collect_packets(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().expect("next_packet") {
            out.push(p);
        }
        out
    }

    #[test]
    fn codec_selection_picks_highest_playable_video() {
        let xml = r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="unplayable" bandwidth="9000000" codecs="theora" width="1920" height="1080">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="low" bandwidth="500000" codecs="avc1.4d401e" width="640" height="360">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="high" bandwidth="2500000" codecs="hvc1.1.6.L120.90" width="1920" height="1080">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="vp9" bandwidth="1500000" codecs="vp09.00.31.08" width="1280" height="720">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let m = parse_mpd(xml).unwrap();
        assert_eq!(tried(&m.periods[0]), ["high", "vp9", "low"]);
    }

    #[test]
    fn dolby_vision_representations() {
        let xml = r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT4S" xmlns:scte214="urn:scte:dash:scte214-extensions">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="p5" bandwidth="9000000" codecs="dvh1.05.06"/>
      <Representation id="p81" bandwidth="8000000" codecs="hvc1.2.4.L153.B0" scte214:supplementalCodecs="dvh1.08.06" scte214:supplementalProfiles="db1p"/>
      <Representation id="hdr10" bandwidth="7000000" codecs="hvc1.2.4.L153.B0"/>
      <Representation id="p10" bandwidth="6000000" codecs="dav1.10.09"/>
      <Representation id="p9" bandwidth="5000000" codecs="dvav.09.05"/>
      <Representation id="prop" bandwidth="4000000" codecs="hvc1.2.4.L150.B0">
        <SupplementalProperty schemeIdUri="urn:dolby:dash:dolbyvision:2014" value="dvhe.07.06"/>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="video" mimeType="video/mp4" codecs="hvc1.2.4.L153.B0">
      <EssentialProperty schemeIdUri="urn:example:supplemental-codecs" value="dvh1.08.07"/>
      <Representation id="set" bandwidth="1000"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let p = &m.periods[0];
        let got: Vec<(&str, bool, Option<u8>)> = p
            .adaptation_sets
            .iter()
            .flat_map(|ad| {
                ad.representations.iter().map(move |r| {
                    (
                        r.id.as_str(),
                        quality_of(ad, r).is_playable(),
                        dovi_profile_of(ad, r),
                    )
                })
            })
            .collect();
        assert_eq!(
            got,
            [
                ("p5", true, Some(5)),
                ("p81", true, Some(8)),
                ("hdr10", true, None),
                ("p10", true, Some(10)),
                ("p9", true, Some(9)),
                ("prop", true, Some(7)),
                ("set", true, Some(8)),
            ]
        );
        assert_eq!(
            p.adaptation_sets[0].representations[5].properties,
            [(
                "urn:dolby:dash:dolbyvision:2014".to_string(),
                "dvhe.07.06".to_string()
            )]
        );
        // DV representations are eligible and rank by bandwidth (with a line
        // for them: 12 Mbit/s are taken for granted).
        assert_eq!(tried(p)[..3], ["p81", "hdr10", "p10"]);
    }

    #[test]
    fn malformed_and_empty_manifests_return_errors() {
        let dir = TempDir::new("malformed").unwrap();
        let cases = [
            ("empty.mpd", ""),
            ("garbage.mpd", "not xml at all"),
            (
                "no_period.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"></MPD>"#,
            ),
            (
                "no_video.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
                  <AdaptationSet contentType="audio" mimeType="audio/mp4">
                    <Representation id="a" bandwidth="64000" codecs="mp4a.40.2"/>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
            (
                "no_segments.mpd",
                r#"<MPD type="static"><Period>
                  <AdaptationSet contentType="video" mimeType="video/mp4">
                    <Representation id="v" bandwidth="500000" codecs="avc1.4d401e"/>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
            (
                "missing_seg.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
                  <AdaptationSet contentType="video" mimeType="video/mp4">
                    <Representation id="v" bandwidth="500000" codecs="avc1.4d401e">
                      <SegmentTemplate initialization="missing-init.m4s" media="missing-$Number$.m4s" timescale="1" duration="2" startNumber="1"/>
                    </Representation>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
        ];

        for (name, body) in cases {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            assert!(open_file(&p).is_err(), "expected error for {name}");
        }

        // Missing file path.
        assert!(open_file(&dir.path().join("does-not-exist.mpd")).is_err());

        // Remote URL cannot resolve file:// URIs.
        let remote = Location::Url(Url::parse("https://example.com/live/manifest.mpd").unwrap());
        assert!(remote.resolve("file:///etc/passwd").is_err());
        assert!(remote.resolve("ftp://example.com/seg.m4s").is_err());
        assert!(remote.resolve("").is_err());
    }

    #[test]
    fn debug_and_errors_do_not_leak_secrets() {
        let loc = Location::Url(
            Url::parse("https://cdn.example.com:8443/private/path/manifest.mpd?token=SUPERSECRET")
                .unwrap(),
        );
        let dbg = format!("{loc:?}");
        assert!(dbg.contains("cdn.example.com:8443"), "{dbg}");
        assert!(!dbg.contains("private"), "{dbg}");
        assert!(!dbg.contains("SUPERSECRET"), "{dbg}");
        assert!(!dbg.contains("token"), "{dbg}");

        let err = open(
            "ftp://cdn.example.com/video.mpd?token=SUPERSECRET",
            &[("Authorization".into(), "Bearer HEADERSECRET".into())],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("SUPERSECRET"), "{msg}");
        assert!(!msg.contains("HEADERSECRET"), "{msg}");
    }

    #[test]
    fn open_file_interleaves_tracks_seeks_and_switches_audio() {
        let Some(dir) = TempDir::new("file") else {
            return;
        };
        let Some(mpd_path) = make_dash_fixture(dir.path()) else {
            return;
        };

        let mut d = open_file(&mpd_path).expect("open local DASH MPD");
        let info = d.info().clone();
        let v = info.video.as_ref().expect("video track");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert!(
            (info.duration_secs - 4.0).abs() < 0.2,
            "duration {}",
            info.duration_secs
        );
        assert_eq!(info.audio_tracks.len(), 2, "{:?}", info.audio_tracks);
        let a0 = info.audio_tracks[0].clone();
        let a1 = info.audio_tracks[1].clone();
        assert_ne!(a0.track_id, a1.track_id);
        assert_eq!(a0.codec, AudioCodec::Aac);
        assert_eq!(a0.channels, 2);
        assert_eq!(a0.lang, "eng");
        assert_eq!(a1.lang, "ita");
        assert_eq!(info.audio.as_ref(), Some(&a0));

        let init_after_open = d.init_fetches();
        assert_eq!(init_after_open, 2, "video + audio init fetched once each");

        let packets = collect_packets(&mut d);
        let video_count = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .count();
        let audio_count = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .count();
        assert_eq!(video_count, 100, "4 s at 25 fps");
        assert!(audio_count > 100, "audio packets {audio_count}");
        assert!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .all(|p| p.track_id == a0.track_id),
            "only active audio track emitted"
        );
        // Packets are interleaved in non-decreasing DTS order.
        for pair in packets.windows(2) {
            assert!(
                pair[0].dts_secs <= pair[1].dts_secs + 1e-6,
                "out of DTS order: {} > {}",
                pair[0].dts_secs,
                pair[1].dts_secs
            );
        }
        // Init segments stayed cached across all media segments.
        assert_eq!(d.init_fetches(), init_after_open);
        assert!(d.segments_fetched() >= 2);

        // Seek into the second segment (t = 2.5 s).
        d.seek(2.5).expect("seek to 2.5s");
        let after_seek = collect_packets(&mut d);
        let first_v = after_seek
            .iter()
            .find(|p| p.kind == TrackKind::Video)
            .expect("video after seek");
        assert!(first_v.is_keyframe, "seek must land on keyframe");
        assert!(
            first_v.pts_secs >= 1.9 && first_v.pts_secs <= 2.6,
            "first video pts after seek: {}",
            first_v.pts_secs
        );
        let first_a = after_seek
            .iter()
            .find(|p| p.kind == TrackKind::Audio)
            .expect("audio after seek");
        assert!(
            first_a.pts_secs >= 1.5 && first_a.pts_secs <= 2.6,
            "first audio pts after seek: {}",
            first_a.pts_secs
        );

        // Switch audio track to the mono `ita` AdaptationSet.
        d.seek(0.0).expect("seek to 0");
        d.select_audio_track(a1.track_id).expect("switch to a1");
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.track_id),
            Some(a1.track_id)
        );
        assert_eq!(d.info().audio.as_ref().map(|a| a.channels), Some(1));
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.codec.clone()),
            Some(AudioCodec::Aac)
        );
        let switched = collect_packets(&mut d);
        let sw_audio: Vec<&Packet> = switched
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .collect();
        assert!(sw_audio.len() > 100);
        assert!(sw_audio.iter().all(|p| p.track_id == a1.track_id));

        // Unknown track id is rejected without changing active track.
        assert!(d.select_audio_track(9999).is_err());
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.track_id),
            Some(a1.track_id)
        );

        // Non-finite and out-of-range seeks are safe.
        assert!(d.seek(f64::NAN).is_ok());
        assert!(d.seek(-5.0).is_ok());
        assert!(d.seek(999.0).is_ok());
    }

    #[test]
    fn open_url_uses_headers_matches_local_and_caches_init() {
        let Some(dir) = TempDir::new("http") else {
            return;
        };
        let Some(mpd_path) = make_dash_fixture(dir.path()) else {
            return;
        };

        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                let route = format!("/dash/{name}");
                files.push((route, std::fs::read(&path).unwrap()));
            }
        }
        let routes: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let opts = ServerOptions {
            required_header: Some(("x-dash-auth".into(), "topsecret".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(routes, opts);
        let url = server.url("/dash/manifest.mpd?sig=URLSECRET");
        let headers = vec![("X-Dash-Auth".to_string(), "topsecret".to_string())];

        // Missing header fails cleanly without leaking URL query or secret.
        let e = open(&url, &[]).unwrap_err();
        let msg = e.to_string();
        assert!(!msg.contains("URLSECRET"), "{msg}");
        assert!(!msg.contains("topsecret"), "{msg}");

        let mut http = open(&url, &headers).expect("open over http");
        let mut local = open_file(&mpd_path).expect("open local");
        assert_eq!(http.info(), local.info());

        let http_pkts = collect_packets(&mut http);
        let local_pkts = collect_packets(&mut local);
        assert_eq!(http_pkts.len(), local_pkts.len());
        assert_eq!(http_pkts, local_pkts);
        assert_eq!(http.init_fetches(), 2);

        // The next segments download while the first ones play: at the
        // boundary nothing waits for the server, which no longer answers.
        let from = server.state.seen().len();
        let mut ahead = open(&url, &headers).unwrap();
        ahead.settle();
        server.state.hang.store(true, Ordering::SeqCst);
        let started = Instant::now();
        assert_eq!(collect_packets(&mut ahead), local_pkts);
        assert!(started.elapsed() < Duration::from_secs(5));
        server.state.hang.store(false, Ordering::SeqCst);
        let mut paths: Vec<String> = server.state.seen()[from..]
            .iter()
            .map(|q| q.path.clone())
            .collect();
        let requests = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), requests, "each URL once: {paths:?}");

        // Debug never exposes query strings.
        let dbg = format!("{http:?}");
        assert!(!dbg.contains("URLSECRET"), "{dbg}");
        assert!(!dbg.contains("sig="), "{dbg}");

        // Seeking over HTTP jumps straight to the target segment.
        http.seek(2.5).expect("http seek");
        let after = collect_packets(&mut http);
        let first_v = after
            .iter()
            .find(|p| p.kind == TrackKind::Video)
            .expect("video after http seek");
        assert!(first_v.is_keyframe);
        assert!(first_v.pts_secs >= 1.9 && first_v.pts_secs <= 2.6);
        assert_eq!(http.init_fetches(), 2);
    }

    #[test]
    fn oversized_response_is_rejected() {
        let server = TestServer::start(
            vec![("/big.mpd", vec![b'x'; (MAX_MPD_BYTES as usize) + 1024])],
            ServerOptions::default(),
        );
        let url = server.url("/big.mpd?secret=HIDE");
        let err = open(&url, &[]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("larger than"), "{msg}");
        assert!(!msg.contains("HIDE"), "{msg}");
    }

    fn ffmpeg_ok(dir: &Path, args: &[&str]) -> bool {
        Command::new("ffmpeg")
            .current_dir(dir)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
    }

    const VIDEO_IN: [&str; 4] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=160x120:rate=25:duration=4",
    ];
    const H264: [&str; 12] = [
        "-c:v",
        "libx264",
        "-g",
        "25",
        "-keyint_min",
        "25",
        "-sc_threshold",
        "0",
        "-bf",
        "2",
        "-pix_fmt",
        "yuv420p",
    ];

    #[test]
    fn live_manifests_are_refused_clearly() {
        let dir = TempDir::new("dynamic").unwrap();
        let p = dir.path().join("live.mpd");
        std::fs::write(
            &p,
            r#"<MPD type="dynamic"><Period><AdaptationSet contentType="video">
              <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
                <SegmentTemplate media="s-$Number$.m4s" initialization="i.m4s" duration="2"/>
              </Representation></AdaptationSet></Period></MPD>"#,
        )
        .unwrap();
        let e = open_file(&p).unwrap_err();
        assert!(e.to_string().contains("live (dynamic)"), "{e}");
    }

    #[test]
    fn base_urls_join_like_a_browser_and_fail_over() {
        let root = Location::Url(Url::parse("https://a.example/x/manifest.mpd?t=1").unwrap());
        let mpd = vec![
            "https://cdn1.example/base/".to_string(),
            "https://cdn2.example/b/".into(),
        ];
        let period = vec!["../p/".to_string()];
        let rep = vec!["v/".to_string()];
        let bases = base_candidates(&root, [&mpd, &period, &[], &rep]).unwrap();
        let urls: Vec<String> = bases
            .iter()
            .map(|b| match b {
                Location::Url(u) => u.to_string(),
                Location::Path(_) => unreachable!(),
            })
            .collect();
        assert_eq!(
            urls,
            ["https://cdn1.example/p/v/", "https://cdn2.example/p/v/"]
        );
        let seg = join_ref(&bases[0], "seg-1.m4s?x=2").unwrap();
        assert_eq!(
            seg,
            Location::Url(Url::parse("https://cdn1.example/p/v/seg-1.m4s?x=2").unwrap())
        );
        // An absolute path keeps the host; no BaseURL keeps the manifest's.
        assert_eq!(
            join_ref(&root, "/abs/s.m4s").unwrap(),
            Location::Url(Url::parse("https://a.example/abs/s.m4s").unwrap())
        );
        assert!(join_ref(&root, "file:///etc/passwd").is_err());
        // Local manifests: a directory BaseURL stays a directory (Unix
        // paths: Windows has no absolute path without a drive).
        #[cfg(unix)]
        {
            let local = Location::Path(PathBuf::from("/srv/media/manifest.mpd"));
            let dir = join_ref(&local, "video/").unwrap();
            assert_eq!(
                join_ref(&dir, "s1.m4s").unwrap(),
                Location::Path(PathBuf::from("/srv/media/video/s1.m4s"))
            );
        }
    }

    #[test]
    fn presentation_time_offset_moves_packets_with_segments() {
        let xml = r#"<MPD type="static" mediaPresentationDuration="PT8S">
          <Period start="PT0S" duration="PT4S"><AdaptationSet contentType="video">
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
              <SegmentTemplate media="s-$Number$.m4s" initialization="i.m4s" timescale="1000"
                 duration="2000" presentationTimeOffset="10000"/>
            </Representation></AdaptationSet></Period>
          <Period duration="PT4S"><AdaptationSet contentType="video">
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
              <SegmentTemplate media="t-$Number$.m4s" initialization="j.m4s" timescale="1" duration="2"/>
            </Representation></AdaptationSet></Period></MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let root = Location::Url(Url::parse("https://h.example/m.mpd").unwrap());
        let mut f = Fetcher::new("DASH", &[], None);
        let mut segments = |period: usize, start: f64| {
            let p = &m.periods[period];
            let (ad, rep) = video_representations(p).next().unwrap();
            resolve_segments(&mut f, &root, &m, p, ad, rep, start, 0).unwrap()
        };
        let segs = segments(0, 0.0);
        // The media's own time 10 s is presentation time 0.
        assert!((segs[0].offset.unwrap() + 10.0).abs() < 1e-9);
        assert!(segs[0].start.abs() < 1e-9);
        assert!((segs[1].start - 2.0).abs() < 1e-9);
        assert!(Arc::ptr_eq(
            segs[0].init.as_ref().unwrap(),
            segs[1].init.as_ref().unwrap()
        ));
        let segs = segments(1, 4.0);
        assert!((segs[0].start - 4.0).abs() < 1e-9);
        assert!((segs[0].offset.unwrap() - 4.0).abs() < 1e-9);
        let second = Url::parse("https://h.example/t-2.m4s").unwrap();
        assert_eq!(segs[1].location, Location::Url(second));
        // One film: the second period follows the first.
        let film = film(&root, &mut f, xml).unwrap();
        let Listing::Asked(list) = &film.rungs[0].listing else {
            panic!("a list to be asked for");
        };
        let list = list(&mut f).unwrap();
        let of = |s: &Segment| (s.sequence, s.discontinuity, s.start);
        assert_eq!(
            list.segments.iter().map(of).collect::<Vec<_>>(),
            [(0, 0, 0.0), (1, 0, 2.0), (2, 1, 4.0), (3, 1, 6.0)]
        );
        assert_eq!(film.duration, Some(8.0));
    }

    #[test]
    fn sidx_parsing() {
        let mut b = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 8]);
        b.extend_from_slice(b"free");
        let body_len = 4 + 4 + 4 + 4 + 4 + 2 + 2 + 2 * 12;
        b.extend_from_slice(&(8 + body_len as u32).to_be_bytes());
        b.extend_from_slice(b"sidx");
        b.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags
        b.extend_from_slice(&1u32.to_be_bytes()); // reference_ID
        b.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        b.extend_from_slice(&500u32.to_be_bytes()); // earliest
        b.extend_from_slice(&16u32.to_be_bytes()); // first_offset
        b.extend_from_slice(&[0, 0, 0, 2]); // reserved, count
        for (size, dur) in [(100u32, 2000u32), (200, 1500)] {
            b.extend_from_slice(&size.to_be_bytes());
            b.extend_from_slice(&dur.to_be_bytes());
            b.extend_from_slice(&0x9000_0000u32.to_be_bytes());
        }
        let idx = parse_sidx(&b, 1000).unwrap();
        assert_eq!(idx.timescale, 1000);
        assert_eq!(idx.earliest, 500);
        assert_eq!(idx.first_offset, 1000 + b.len() as u64 + 16);
        assert_eq!(idx.refs, vec![(100, 2000), (200, 1500)]);
        assert!(parse_sidx(&b[..20], 0).is_err());
        assert!(parse_sidx(b"\0\0\0\x08free", 0).is_err());
    }

    /// Video packets of a file opened directly (no DASH), for comparisons.
    fn video_pts(path: &Path) -> Vec<f64> {
        let mut d = crate::demux::open_file(path).unwrap();
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            if p.kind == TrackKind::Video {
                out.push(p.pts_secs);
            }
        }
        out
    }

    #[test]
    fn segment_list_single_file_over_http_without_ranges() {
        let Some(dir) = TempDir::new("seglist") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(H264);
        args.extend([
            "-f",
            "dash",
            "-seg_duration",
            "2",
            "-single_file",
            "1",
            "-single_file_name",
            "media-$RepresentationID$.mp4",
            "manifest.mpd",
        ]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let xml = std::fs::read_to_string(dir.path().join("manifest.mpd")).unwrap();
        assert!(
            xml.contains("SegmentList") && xml.contains("mediaRange"),
            "{xml}"
        );
        let mut local = open_file(&dir.path().join("manifest.mpd")).unwrap();
        let local_pkts = collect_packets(&mut local);
        assert_eq!(
            local_pkts
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            100
        );
        // Over a server that ignores Range: the ranges are cut from the stream.
        let routes = vec![
            ("/d/manifest.mpd", xml.clone().into_bytes()),
            (
                "/d/media-0.mp4",
                std::fs::read(dir.path().join("media-0.mp4")).unwrap(),
            ),
        ];
        let server = TestServer::start(
            routes,
            ServerOptions {
                ignore_ranges: true,
                ..ServerOptions::default()
            },
        );
        let mut http = open(&server.url("/d/manifest.mpd"), &[]).unwrap();
        assert_eq!(collect_packets(&mut http), local_pkts);
    }

    #[test]
    fn a_chosen_muxed_audio_track_stays_chosen() {
        let Some(dir) = TempDir::new("muxed") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"]);
        args.extend(["-f", "lavfi", "-i", "sine=frequency=880:duration=4"]);
        args.extend(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:a", "aac"]);
        args.extend(H264);
        args.extend(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"]);
        args.extend(["-hls_segment_type", "fmp4", "-hls_segment_filename"]);
        args.extend(["s%d.m4s", "v.m3u8"]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let count = (0..)
            .take_while(|i| dir.path().join(format!("s{i}.m4s")).exists())
            .count();
        assert!(count >= 2);
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
              <AdaptationSet contentType="video" mimeType="video/mp4">
              <SegmentTemplate initialization="init.mp4" media="s$Number$.m4s" startNumber="0" duration="{}" timescale="1000"/>
              <Representation id="v" bandwidth="1" codecs="avc1.64000b" width="160" height="120"/>
              </AdaptationSet></Period></MPD>"#,
            4000 / count
        );
        let mpd = dir.path().join("m.mpd");
        std::fs::write(&mpd, &xml).unwrap();
        let audio = |d: &mut dyn Demuxer, track: usize| -> Vec<Vec<u8>> {
            let id = d.info().audio_tracks[track].track_id;
            d.select_audio_track(id).unwrap();
            collect_packets(d)
                .into_iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .inspect(|p| assert_eq!(p.track_id, id))
                .map(|p| p.data)
                .collect()
        };
        let list = dir.path().join("v.m3u8");
        for track in [1, 0] {
            let mut hls = crate::demux::hls::open_file(&list).unwrap();
            let mut dash = open_file(&mpd).unwrap();
            let want = audio(&mut hls, track);
            assert!(want.len() > 100);
            assert_eq!(audio(&mut dash, track), want, "track {track}");
        }
    }

    #[test]
    fn segment_base_with_sidx_and_two_periods() {
        let Some(dir) = TempDir::new("segbase") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(H264);
        args.extend([
            "-an",
            "-f",
            "mp4",
            "-frag_duration",
            "2000000",
            "-movflags",
            "+dash+global_sidx",
            "v.mp4",
        ]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let file = std::fs::read(dir.path().join("v.mp4")).unwrap();
        let sidx = file.windows(4).position(|w| w == b"sidx").unwrap() - 4;
        let size = u32::from_be_bytes(file[sidx..sidx + 4].try_into().unwrap()) as usize;
        let rep = format!(
            r#"<Representation id="v" bandwidth="1" codecs="avc1.64000b" width="160" height="120">
              <BaseURL>v.mp4</BaseURL>
              <SegmentBase indexRange="{}-{}"><Initialization range="0-{}"/></SegmentBase>
            </Representation>"#,
            sidx,
            sidx + size - 1,
            sidx - 1
        );
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT8S">
              <Period duration="PT4S"><AdaptationSet contentType="video">{rep}</AdaptationSet></Period>
              <Period duration="PT4S"><AdaptationSet contentType="video">{rep}</AdaptationSet></Period>
            </MPD>"#
        );
        let mpd = dir.path().join("two.mpd");
        std::fs::write(&mpd, &xml).unwrap();
        let mut d = open_file(&mpd).unwrap();
        assert!((d.info().duration_secs - 8.0).abs() < 1e-6);
        let pkts = collect_packets(&mut d);
        let mut pts: Vec<f64> = pkts
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .map(|p| p.pts_secs)
            .collect();
        pts.sort_by(f64::total_cmp);
        let mut once = video_pts(&dir.path().join("v.mp4"));
        once.sort_by(f64::total_cmp);
        assert_eq!(pts.len(), 2 * once.len(), "both periods play");
        // The second period continues 4 s later on the same timeline.
        for (a, b) in once.iter().zip(&pts[once.len()..]) {
            assert!((b - a - 4.0).abs() < 1e-3, "{a} vs {b}");
        }
        // Seeking into the second period.
        d.seek(5.0).unwrap();
        let first = collect_packets(&mut d)
            .into_iter()
            .find(|p| p.kind == TrackKind::Video)
            .unwrap();
        assert!(
            first.pts_secs >= 3.9 && first.pts_secs <= 5.0,
            "{}",
            first.pts_secs
        );
    }

    #[test]
    fn credentials_stay_on_the_manifest_origin() {
        let Some(dir) = TempDir::new("origins") else {
            return;
        };
        let Some(_) = make_dash_fixture(dir.path()) else {
            return;
        };
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            files.push((format!("/c/{name}"), std::fs::read(&path).unwrap()));
        }
        let cdn = TestServer::start(
            files.iter().map(|(k, v)| (k.as_str(), v.clone())).collect(),
            ServerOptions::default(),
        );
        // The manifest (behind a redirect) points at the CDN with a BaseURL.
        let xml = std::fs::read_to_string(dir.path().join("manifest.mpd")).unwrap();
        let xml = xml.replacen(
            "<Period",
            &format!("<BaseURL>{}</BaseURL><Period", cdn.url("/c/")),
            1,
        );
        let origin = TestServer::start(
            vec![("/real/m.mpd", xml.into_bytes())],
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer SECRET".into())),
                redirects: vec![("/m.mpd".into(), "/real/m.mpd".into())],
                ..ServerOptions::default()
            },
        );
        let headers = vec![("Authorization".to_string(), "Bearer SECRET".to_string())];
        let mut d = open(&origin.url("/m.mpd"), &headers).unwrap();
        assert_eq!(
            collect_packets(&mut d)
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            100
        );
        let seen = cdn.state.seen();
        assert!(!seen.is_empty());
        assert!(seen
            .iter()
            .all(|q| !q.headers.contains_key("authorization")));
    }

    /// Two qualities, and a line that carries only the smaller one; and the
    /// last segment that the manifest lists is not there.
    #[test]
    fn quality_follows_the_line_and_a_missing_end_is_the_end() {
        let Some(dir) = TempDir::new("ladder") else {
            return;
        };
        let mut args: Vec<&str> = vec!["-f", "lavfi", "-i"];
        args.extend([
            "testsrc=size=160x120:rate=25:duration=12",
            "-map",
            "0:v",
            "-map",
            "0:v",
        ]);
        args.extend(H264);
        args.extend(["-b:v:0", "900k", "-b:v:1", "100k", "-s:v:1", "80x60"]);
        args.extend([
            "-f",
            "dash",
            "-seg_duration",
            "2",
            "-use_timeline",
            "0",
            "manifest.mpd",
        ]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let mut files = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            files.push((format!("/d/{name}"), std::fs::read(&path).unwrap()));
        }
        let xml = std::fs::read_to_string(dir.path().join("manifest.mpd")).unwrap();
        // (A second more than there is.)
        let longer = xml.replace("PT12.0S", "PT14.0S");
        assert_ne!(longer, xml, "{xml}");
        files.push(("/d/longer.mpd".into(), longer.into_bytes()));
        let files = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
        let server = TestServer::start(files, ServerOptions::default());
        let config = HttpConfig {
            block_size: 1024,
            max_cached_blocks: 1,
            ..HttpConfig::default()
        };
        let mut d = open_url(&server.url("/d/longer.mpd"), &config).unwrap();
        let top = d.variant_bandwidth().unwrap();
        d.settle();
        d.pin_throughput(Some(300_000.0));
        let next = || {
            d.settle();
            d.next_packet().unwrap()
        };
        let all: Vec<Packet> = std::iter::from_fn(next).collect();
        assert!(d.variant_bandwidth().unwrap() < top);
        assert_eq!(d.variant_switches(), 1);
        assert_eq!(all.len(), 300);
        assert!(all.windows(2).all(|w| w[1].dts_secs > w[0].dts_secs));
        // A jump back goes to the first quality again, and on.
        d.seek(0.5).unwrap();
        assert_eq!(collect_packets(&mut d).len(), 300);
    }

    fn described(xml: &str) -> Presentation {
        let root = Location::Url(Url::parse("https://cdn.example/f/m.mpd").unwrap());
        let mut fetcher = Fetcher::new("DASH", &[], None);
        film(&root, &mut fetcher, xml).unwrap()
    }

    /// Regression: sound for the blind, listed first, was the film's own, and
    /// both had the same name; subtitles were left out without a word.
    #[test]
    fn sounds_and_subtitles_say_what_they_are() {
        let template =
            r#"<SegmentTemplate media="$Number$.m4s" initialization="i.mp4" duration="2"/>"#;
        let sound = |attrs: &str, inner: &str| {
            format!(
                r#"<AdaptationSet contentType="audio" mimeType="audio/mp4" lang="it" {attrs}>{inner}
                {template}<Representation id="a" bandwidth="1" codecs="mp4a.40.2"/></AdaptationSet>"#
            )
        };
        let role =
            |v: &str| format!(r#"<Role schemeIdUri="urn:mpeg:dash:role:2011" value="{v}"/>"#);
        let blind =
            r#"<Accessibility schemeIdUri="urn:tva:metadata:cs:AudioPurposeCS:2007" value="1"/>"#;
        let text = |mime: &str, codecs: &str, inner: &str| {
            format!(
                r#"<AdaptationSet mimeType="{mime}" codecs="{codecs}" lang="en">{inner}
                <Representation id="t" bandwidth="1"><BaseURL>en.vtt</BaseURL></Representation></AdaptationSet>"#
            )
        };
        let xml = [
            r#"<MPD mediaPresentationDuration="PT4S"><Period>"#.to_string(),
            format!(
                r#"<AdaptationSet contentType="video">{template}
                <Representation id="v" bandwidth="1" codecs="avc1.640028"/></AdaptationSet>"#
            ),
            sound("", &format!("{}{blind}", role("main"))),
            sound("", &format!("{}<Label>Regista</Label>", role("commentary"))),
            sound("", ""),
            sound(
                "",
                &format!("{}<Label>Audio descrizione</Label>", role("description")),
            ),
            text("text/vtt", "", "<Label>English</Label>"),
            text(
                "application/mp4",
                "stpp.ttml.im1t",
                &role("forced-subtitle"),
            ),
            text("image/jpeg", "", ""),
            "</Period></MPD>".to_string(),
        ]
        .concat();
        let film = described(&xml);
        let sounds = &film.sounds[""];
        let told: Vec<(&str, bool)> = sounds.iter().map(|s| (&*s.name, s.default)).collect();
        assert_eq!(
            told,
            [
                ("Audio description", false),
                ("Regista (Commentary)", false),
                ("", true),
                ("Audio descrizione", false),
            ]
        );
        let texts: Vec<_> = film.texts.iter().map(|t| (&*t.name, t.forced)).collect();
        assert_eq!(texts, [("English", false), ("", true)]);
        // The whole file is the one segment.
        let list = match film.texts[0].listing.as_ref().unwrap() {
            Listing::Asked(ask) => ask(&mut Fetcher::new("DASH", &[], None)).unwrap(),
            other => panic!("{other:?}"),
        };
        assert_eq!(list.segments.len(), 1);
        assert_eq!(
            (list.segments[0].duration, list.segments[0].init.is_none()),
            (4.0, true)
        );
        let at = Url::parse("https://cdn.example/f/en.vtt").unwrap();
        assert_eq!(list.segments[0].location, Location::Url(at));
    }

    /// Regression: VP9 in WebM has the higher rate, and was given to the MP4
    /// reader; and a later period went on with another codec.
    #[test]
    fn what_goes_together_is_taken_together() {
        let video = |id: &str, mime: &str, codecs: &str, rate: u32, height: u32| {
            format!(
                r#"<Representation id="{id}" mimeType="{mime}" codecs="{codecs}" bandwidth="{rate}"
                width="{}" height="{height}"/>"#,
                height * 16 / 9
            )
        };
        let sound = |id: &str, mime: &str, codecs: &str| {
            format!(
                r#"<AdaptationSet mimeType="{mime}" lang="it"><SegmentTemplate media="{id}-$Number$"
                initialization="{id}-i" duration="2"/><Representation id="{id}" bandwidth="9"
                codecs="{codecs}"/></AdaptationSet>"#
            )
        };
        let period = |videos: &[String], sounds: &[String]| {
            format!(
                r#"<Period duration="PT2S"><AdaptationSet><SegmentTemplate
                media="$RepresentationID$-$Number$" initialization="$RepresentationID$-i" duration="2"/>{}
                </AdaptationSet>{}</Period>"#,
                videos.concat(),
                sounds.concat()
            )
        };
        let xml = format!(
            "<MPD>{}{}</MPD>",
            period(
                &[
                    video("a", "video/mp4", "avc1.640028", 5, 1080),
                    video("w", "video/webm", "vp09.00.40.08", 12, 2160),
                ],
                &[
                    sound("o", "audio/webm", "opus"),
                    sound("m", "audio/mp4", "mp4a.40.2"),
                    sound("e", "audio/mp4", "ec-3"),
                ],
            ),
            period(
                &[
                    video("h", "video/mp4", "hvc1.1.6.L120.90", 5, 1080),
                    video("b", "video/mp4", "avc1.640020", 2, 720),
                    video("c", "video/mp4", "avc1.640028", 9, 1080),
                ],
                &[
                    sound("e2", "audio/mp4", "ec-3"),
                    sound("m2", "audio/mp4", "mp4a.40.2")
                ],
            ),
        );
        let film = described(&xml);
        let files = |listing: &Listing| -> Vec<String> {
            let Listing::Asked(ask) = listing else {
                panic!("{listing:?}")
            };
            let list = ask(&mut Fetcher::new("DASH", &[], None)).unwrap();
            let name = |s: &Segment| match &s.location {
                Location::Url(u) => u.path().rsplit('/').next().unwrap().to_string(),
                Location::Path(_) => panic!(),
            };
            list.segments.iter().map(name).collect()
        };
        let videos: Vec<_> = film.rungs.iter().map(|r| files(&r.listing)).collect();
        assert_eq!(videos, [["a-1", "c-1"]]);
        let sounds = &film.sounds[""];
        let sounds: Vec<_> = sounds
            .iter()
            .map(|s| files(s.listing.as_ref().unwrap()))
            .collect();
        assert_eq!(sounds, [["m-1", "m2-1"], ["e-1", "e2-1"]]);
    }

    /// Regression: with the first server of a manifest down, each segment
    /// waited all its retries there before the second was asked.
    #[test]
    fn the_server_that_works_is_asked_first() {
        let files: Vec<(String, Vec<u8>)> =
            (0..6).map(|n| (format!("/b/{n}"), vec![n; 9])).collect();
        let files = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
        let server = TestServer::start(files, ServerOptions::default());
        let mut fetcher = Fetcher::new("DASH", &[], None);
        let began = Instant::now();
        for n in 0..6u8 {
            // Nobody listens there; and one that has nothing.
            let at = |base: &str| Location::Url(Url::parse(&format!("{base}{n}")).unwrap());
            let mirrors = [at(&server.url("/a/")), at(&server.url("/b/"))];
            let from = at("http://127.0.0.1:9/");
            let got = fetcher
                .fetch_any(&from, &mirrors, None, "x", 99, None)
                .unwrap();
            assert_eq!(got, [n; 9]);
        }
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(server.asked("/a/0"), 1);
        assert_eq!(
            (1..6)
                .map(|n| server.asked(&format!("/a/{n}")))
                .sum::<usize>(),
            0
        );
    }

    /// Subtitles in one file for all of the film, and in TTML.
    #[test]
    fn subtitles_in_one_file_play() {
        let Some(dir) = TempDir::new("texts") else {
            return;
        };
        if make_dash_fixture(dir.path()).is_none() {
            return;
        }
        let vtt = "WEBVTT\n\n00:00.500 --> 00:01.000\none\n\n00:03.000 --> 00:03.500\ntwo\n";
        std::fs::write(dir.path().join("en.vtt"), vtt).unwrap();
        let ttml = r#"<tt xmlns="http://www.w3.org/ns/ttml"><body><div>
            <p begin="1s" end="2s">uno</p></div></body></tt>"#;
        std::fs::write(dir.path().join("it.ttml"), ttml).unwrap();
        let mpd = dir.path().join("manifest.mpd");
        let xml = std::fs::read_to_string(&mpd).unwrap();
        let set = |mime: &str, lang: &str, file: &str| {
            format!(
                r#"<AdaptationSet mimeType="{mime}" lang="{lang}"><Representation id="{lang}" bandwidth="1">
                <BaseURL>{file}</BaseURL></Representation></AdaptationSet></Period>"#
            )
        };
        let xml = xml.replace("</Period>", &set("text/vtt", "en", "en.vtt"));
        let xml = xml.replace("</Period>", &set("application/ttml+xml", "it", "it.ttml"));
        std::fs::write(&mpd, xml).unwrap();
        let mut d = open_file(&mpd).unwrap();
        let tracks = d.info().subtitle_tracks.clone();
        assert_eq!(
            tracks.iter().map(|t| &*t.lang).collect::<Vec<_>>(),
            ["en", "it"]
        );
        for (track, want) in [
            (0, vec![(0.5, "one"), (3.0, "two")]),
            (1, vec![(1.0, "uno")]),
        ] {
            d.select_subtitle_track(Some(tracks[track].track_id))
                .unwrap();
            d.seek(0.0).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            let lines: Vec<(f64, String)> = collect_packets(&mut d)
                .iter()
                .filter(|p| p.kind == TrackKind::Subtitle)
                .map(|p| {
                    let codec = &crate::SubtitleCodec::WebVtt;
                    let cue = crate::subs::decode_packet_styled(codec, p, None).unwrap();
                    (p.pts_secs, cue.cue.text)
                })
                .collect();
            let want: Vec<_> = want.into_iter().map(|(t, s)| (t, s.to_string())).collect();
            assert_eq!(lines, want);
        }
    }
}
