//! Pure-Rust MPEG-DASH MPD (Media Presentation Description) parser.
//!
//! Zero external dependencies: a small, bounded, non-recursive XML tag and
//! attribute scanner tailored to MPEG-DASH manifests. All limits are enforced
//! up front so malformed, truncated, or adversarial XML never panics, overflows
//! the stack, or allocates unbounded memory.
//!
//! Supported elements and attributes:
//! - `<MPD>`: `type` (`static` / `dynamic`), `mediaPresentationDuration`,
//!   `BaseURL`.
//! - `<Period>`: `id`, `start`, `duration`, `BaseURL`, `SegmentTemplate`,
//!   `AdaptationSet`.
//! - `<AdaptationSet>`: `id`, `contentType`, `mimeType`, `lang`, `codecs`,
//!   `BaseURL`, `SegmentTemplate`, `Representation`.
//! - `<Representation>`: `id`, `bandwidth`, `width`, `height`, `codecs`,
//!   `frameRate`, `mimeType`, `BaseURL`, `SegmentTemplate`, `SegmentBase`.
//! - `<SegmentTemplate>`: `initialization`, `media`, `timescale`, `duration`,
//!   `startNumber`, `presentationTimeOffset`, `<SegmentTimeline><S t d r/></SegmentTimeline>`.
//! - `<SegmentBase>` (Representation or AdaptationSet): `indexRange`,
//!   `timescale`, `presentationTimeOffset`,
//!   `<Initialization range="..." sourceURL="..."/>`.
//! - `<SegmentList>` (Period, AdaptationSet or Representation): `duration`,
//!   `timescale`, `startNumber`, `presentationTimeOffset`,
//!   `<Initialization sourceURL range/>`, `<SegmentURL media mediaRange/>`,
//!   `<SegmentTimeline>`.

use crate::{PlayerError, Result};

/// Maximum accepted MPD document size (4 MiB).
pub const MAX_MPD_BYTES: usize = 4 * 1024 * 1024;
/// Maximum XML element nesting depth.
pub const MAX_XML_DEPTH: usize = 64;
/// Maximum XML start elements parsed in a single manifest.
pub const MAX_XML_ELEMENTS: usize = 100_000;
/// Maximum number of segments returned by [`expand_segments`].
pub const MAX_EXPANDED_SEGMENTS: usize = 50_000;

/// Presentation type from `<MPD type="...">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DashManifestType {
    #[default]
    Static,
    Dynamic,
}

/// Parsed MPEG-DASH MPD manifest.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashManifest {
    pub manifest_type: DashManifestType,
    /// Total duration in seconds (`mediaPresentationDuration`).
    pub media_presentation_duration: Option<f64>,
    pub base_urls: Vec<String>,
    pub periods: Vec<DashPeriod>,
}

/// A `<Period>` element inside an MPD.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashPeriod {
    pub id: Option<String>,
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub base_urls: Vec<String>,
    pub segment_template: Option<DashSegmentTemplate>,
    pub segment_list: Option<DashSegmentList>,
    pub adaptation_sets: Vec<DashAdaptationSet>,
}

/// An `<AdaptationSet>` element inside a `<Period>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashAdaptationSet {
    pub id: Option<String>,
    pub content_type: Option<String>,
    pub mime_type: Option<String>,
    pub lang: Option<String>,
    pub codecs: Option<String>,
    /// SCTE 214 `supplementalCodecs` (Dolby Vision on a compatible base
    /// layer, e.g. `dvh1.08.06`).
    pub supplemental_codecs: Option<String>,
    /// `(schemeIdUri, value)` of each `SupplementalProperty` /
    /// `EssentialProperty` child.
    pub properties: Vec<(String, String)>,
    pub base_urls: Vec<String>,
    pub segment_template: Option<DashSegmentTemplate>,
    pub segment_list: Option<DashSegmentList>,
    pub segment_base: Option<DashSegmentBase>,
    pub representations: Vec<DashRepresentation>,
}

/// A `<Representation>` element inside an `<AdaptationSet>`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashRepresentation {
    pub id: String,
    pub bandwidth: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    /// SCTE 214 `supplementalCodecs`.
    pub supplemental_codecs: Option<String>,
    /// `(schemeIdUri, value)` of each `SupplementalProperty` /
    /// `EssentialProperty` child.
    pub properties: Vec<(String, String)>,
    pub frame_rate: Option<String>,
    pub mime_type: Option<String>,
    pub base_urls: Vec<String>,
    pub segment_template: Option<DashSegmentTemplate>,
    pub segment_base: Option<DashSegmentBase>,
    pub segment_list: Option<DashSegmentList>,
}

/// A `<SegmentList>` element: explicit segment URLs (or byte ranges of one
/// file).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashSegmentList {
    pub timescale: Option<u64>,
    pub duration: Option<u64>,
    pub start_number: Option<u64>,
    pub presentation_time_offset: Option<u64>,
    /// `<Initialization sourceURL>`.
    pub initialization: Option<String>,
    /// `<Initialization range>`.
    pub initialization_range: Option<String>,
    pub segment_urls: Vec<DashSegmentUrl>,
    pub timeline: Vec<DashTimelineEntry>,
}

/// A `<SegmentURL>` of a [`DashSegmentList`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DashSegmentUrl {
    /// `media`; `None`: the representation's `BaseURL` itself.
    pub media: Option<String>,
    /// `mediaRange` (`first-last`, inclusive).
    pub media_range: Option<String>,
}

/// A `<SegmentTemplate>` element (may appear on Period, AdaptationSet, or Representation).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DashSegmentTemplate {
    pub initialization: Option<String>,
    pub media: Option<String>,
    pub timescale: Option<u64>,
    pub duration: Option<u64>,
    pub start_number: Option<u64>,
    pub presentation_time_offset: Option<u64>,
    pub timeline: Vec<DashTimelineEntry>,
}

/// An `<S>` entry inside `<SegmentTimeline>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DashTimelineEntry {
    /// Start time in `timescale` units (`t`).
    pub t: Option<u64>,
    /// Segment duration in `timescale` units (`d`).
    pub d: u64,
    /// Repeat count (`r`): `0` = single segment, `>0` = `r + 1` total,
    /// `<0` = repeat until the end of the period/presentation.
    pub r: i64,
}

/// A `<SegmentBase>` element (typically used with single-file byte-range VOD).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DashSegmentBase {
    pub index_range: Option<String>,
    pub timescale: Option<u64>,
    pub presentation_time_offset: Option<u64>,
    pub initialization_range: Option<String>,
    pub initialization_url: Option<String>,
}

/// A single expanded media segment returned by [`expand_segments`].
#[derive(Debug, Clone, PartialEq)]
pub struct DashSegment {
    /// 1-based (or `startNumber`-based) segment sequence number.
    pub number: u64,
    /// Segment timestamp in `timescale` units.
    pub time: u64,
    /// Resolved media segment URL (or relative path if no `BaseURL` is set).
    pub url: String,
    /// Resolved initialization segment URL, if declared by the template.
    pub init_url: Option<String>,
    /// Segment start time in seconds (relative to the period).
    pub start_secs: f64,
    /// Segment duration in seconds.
    pub duration_secs: f64,
    /// Byte range `(offset, length)` of `url` holding the segment
    /// (`SegmentURL@mediaRange`); `None`: the whole resource.
    pub media_range: Option<(u64, u64)>,
    /// Byte range `(offset, length)` of `init_url` (`Initialization@range`).
    pub init_range: Option<(u64, u64)>,
    /// `presentationTimeOffset` in seconds: subtracted from the media's own
    /// timestamps to place them on the period's timeline.
    pub presentation_time_offset_secs: f64,
}

/// Parses a DASH byte range `first-last` (inclusive) into `(offset, length)`.
pub fn parse_byte_range(s: &str) -> Option<(u64, u64)> {
    let (a, b) = s.trim().split_once('-')?;
    let a: u64 = a.trim().parse().ok()?;
    let b: u64 = b.trim().parse().ok()?;
    (b >= a).then(|| (a, b - a + 1))
}

/// Values substituted into `$...$` placeholders inside a `SegmentTemplate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DashTemplateVars<'a> {
    pub representation_id: &'a str,
    pub number: u64,
    pub bandwidth: u64,
    pub time: u64,
}

/// Parses an MPEG-DASH MPD XML document into a [`DashManifest`].
pub fn parse_mpd(xml: &str) -> Result<DashManifest> {
    if xml.len() > MAX_MPD_BYTES {
        return Err(PlayerError::Demux(format!(
            "MPD exceeds maximum size ({} > {MAX_MPD_BYTES} bytes)",
            xml.len()
        )));
    }

    let input = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);
    let mut parser = XmlScanner::new(input);
    let mut stack: Vec<Frame> = Vec::new();
    let mut manifest: Option<DashManifest> = None;
    let mut element_count: usize = 0;

    while let Some(event) = parser.next_event()? {
        match event {
            XmlEvent::Start {
                name,
                attrs,
                self_closing,
            } => {
                element_count += 1;
                if element_count > MAX_XML_ELEMENTS {
                    return Err(PlayerError::Demux(
                        "MPD exceeds maximum element count".into(),
                    ));
                }
                if stack.len() >= MAX_XML_DEPTH {
                    return Err(PlayerError::Demux(
                        "MPD exceeds maximum XML nesting depth".into(),
                    ));
                }

                let local = local_name(&name);
                if stack.is_empty() {
                    if local != "MPD" {
                        return Err(PlayerError::Demux(format!(
                            "expected <MPD> root element, got <{local}>"
                        )));
                    }
                    let mut m = DashManifest::default();
                    for (k, v) in &attrs {
                        match local_name(k) {
                            "type" => {
                                m.manifest_type = match v.trim() {
                                    "dynamic" => DashManifestType::Dynamic,
                                    "static" => DashManifestType::Static,
                                    other => {
                                        return Err(PlayerError::Demux(format!(
                                            "unknown MPD type: {other}"
                                        )));
                                    }
                                };
                            }
                            "mediaPresentationDuration" => {
                                // (The segments tell it too.)
                                m.media_presentation_duration = parse_iso8601_duration(v);
                                if m.media_presentation_duration.is_none() {
                                    log::warn!("dash: a length that cannot be read: {v:?}");
                                }
                            }
                            _ => {}
                        }
                    }
                    if self_closing {
                        manifest = Some(m);
                        continue;
                    }
                    stack.push(Frame::Mpd(m));
                    continue;
                }

                let parent_kind = stack.last().map(Frame::kind);
                let frame = match (parent_kind, local) {
                    (Some(FrameKind::Mpd), "Period") => {
                        let mut p = DashPeriod::default();
                        for (k, v) in &attrs {
                            match local_name(k) {
                                "id" => p.id = Some(v.clone()),
                                "start" => p.start = parse_iso8601_duration(v),
                                "duration" => p.duration = parse_iso8601_duration(v),
                                _ => {}
                            }
                        }
                        Frame::Period(p)
                    }
                    (Some(FrameKind::Period), "AdaptationSet") => {
                        let mut a = DashAdaptationSet::default();
                        for (k, v) in &attrs {
                            match local_name(k) {
                                "id" => a.id = Some(v.clone()),
                                "contentType" => a.content_type = Some(v.clone()),
                                "mimeType" => a.mime_type = Some(v.clone()),
                                "lang" => a.lang = Some(v.clone()),
                                "codecs" => a.codecs = Some(v.clone()),
                                "supplementalCodecs" => {
                                    a.supplemental_codecs = Some(v.clone());
                                }
                                _ => {}
                            }
                        }
                        Frame::AdaptationSet(a)
                    }
                    (Some(FrameKind::AdaptationSet), "Representation") => {
                        let mut r = DashRepresentation::default();
                        for (k, v) in &attrs {
                            match local_name(k) {
                                "id" => r.id = v.clone(),
                                "bandwidth" => {
                                    r.bandwidth = v.trim().parse::<u64>().unwrap_or(0);
                                }
                                "width" => r.width = v.trim().parse::<u32>().ok(),
                                "height" => r.height = v.trim().parse::<u32>().ok(),
                                "codecs" => r.codecs = Some(v.clone()),
                                "supplementalCodecs" => {
                                    r.supplemental_codecs = Some(v.clone());
                                }
                                "frameRate" => r.frame_rate = Some(v.clone()),
                                "mimeType" => r.mime_type = Some(v.clone()),
                                _ => {}
                            }
                        }
                        Frame::Representation(r)
                    }
                    (
                        Some(
                            FrameKind::Period
                            | FrameKind::AdaptationSet
                            | FrameKind::Representation,
                        ),
                        "SegmentTemplate",
                    ) => Frame::SegmentTemplate(parse_segment_template_attrs(&attrs)),
                    (
                        Some(
                            FrameKind::Period
                            | FrameKind::AdaptationSet
                            | FrameKind::Representation,
                        ),
                        "SegmentList",
                    ) => Frame::SegmentList(parse_segment_list_attrs(&attrs)),
                    (Some(FrameKind::SegmentList), "Initialization") => {
                        if let Some(Frame::SegmentList(sl)) = stack.last_mut() {
                            for (k, v) in &attrs {
                                match local_name(k) {
                                    "range" => sl.initialization_range = Some(v.clone()),
                                    "sourceURL" => sl.initialization = Some(v.clone()),
                                    _ => {}
                                }
                            }
                        }
                        Frame::Other(local.to_string())
                    }
                    (
                        Some(FrameKind::AdaptationSet | FrameKind::Representation),
                        "SupplementalProperty" | "EssentialProperty",
                    ) => {
                        let get = |name: &str| {
                            attrs
                                .iter()
                                .find(|(k, _)| local_name(k) == name)
                                .map_or_else(String::new, |(_, v)| v.clone())
                        };
                        let property = (get("schemeIdUri"), get("value"));
                        match stack.last_mut() {
                            Some(Frame::AdaptationSet(a)) if a.properties.len() < 64 => {
                                a.properties.push(property);
                            }
                            Some(Frame::Representation(r)) if r.properties.len() < 64 => {
                                r.properties.push(property);
                            }
                            _ => {}
                        }
                        Frame::Other(local.to_string())
                    }
                    (Some(FrameKind::SegmentList), "SegmentURL") => {
                        if let Some(Frame::SegmentList(sl)) = stack.last_mut() {
                            let mut u = DashSegmentUrl::default();
                            for (k, v) in &attrs {
                                match local_name(k) {
                                    "media" => u.media = Some(v.clone()),
                                    "mediaRange" => u.media_range = Some(v.clone()),
                                    _ => {}
                                }
                            }
                            if sl.segment_urls.len() < MAX_EXPANDED_SEGMENTS {
                                sl.segment_urls.push(u);
                            }
                        }
                        Frame::Other(local.to_string())
                    }
                    (
                        Some(FrameKind::SegmentTemplate | FrameKind::SegmentList),
                        "SegmentTimeline",
                    ) => Frame::SegmentTimeline,
                    (Some(FrameKind::SegmentTimeline), "S") => {
                        let entry = parse_timeline_entry_attrs(&attrs)?;
                        // Attach to the parent SegmentTimeline's template or list.
                        match stack.iter_mut().rev().find(|f| {
                            matches!(f, Frame::SegmentTemplate(_) | Frame::SegmentList(_))
                        }) {
                            Some(Frame::SegmentTemplate(st)) => st.timeline.push(entry),
                            Some(Frame::SegmentList(sl)) => sl.timeline.push(entry),
                            _ => {}
                        }
                        Frame::Other(local.to_string())
                    }
                    (Some(FrameKind::Representation | FrameKind::AdaptationSet), "SegmentBase") => {
                        Frame::SegmentBase(parse_segment_base_attrs(&attrs))
                    }
                    (Some(FrameKind::SegmentBase), "Initialization") => {
                        if let Some(Frame::SegmentBase(sb)) = stack.last_mut() {
                            for (k, v) in &attrs {
                                match local_name(k) {
                                    "range" => sb.initialization_range = Some(v.clone()),
                                    "sourceURL" => sb.initialization_url = Some(v.clone()),
                                    _ => {}
                                }
                            }
                        }
                        Frame::Other(local.to_string())
                    }
                    (
                        Some(
                            FrameKind::Mpd
                            | FrameKind::Period
                            | FrameKind::AdaptationSet
                            | FrameKind::Representation,
                        ),
                        "BaseURL",
                    ) => Frame::BaseUrl(String::new()),
                    _ => Frame::Other(local.to_string()),
                };

                if self_closing {
                    attach_frame(&mut stack, &mut manifest, frame);
                } else {
                    stack.push(frame);
                }
            }
            XmlEvent::Text(text) => {
                if let Some(Frame::BaseUrl(buf)) = stack.last_mut() {
                    buf.push_str(&text);
                }
            }
            XmlEvent::End(name) => {
                let local = local_name(&name);
                let Some(frame) = stack.pop() else {
                    return Err(PlayerError::Demux(format!(
                        "unexpected closing tag </{local}>"
                    )));
                };
                if frame.tag_name() != local {
                    return Err(PlayerError::Demux(format!(
                        "mismatched closing tag: expected </{}>, got </{local}>",
                        frame.tag_name()
                    )));
                }
                attach_frame(&mut stack, &mut manifest, frame);
            }
        }
    }

    if let Some(open) = stack.last() {
        return Err(PlayerError::Demux(format!(
            "unclosed XML element <{}>",
            open.tag_name()
        )));
    }

    manifest.ok_or_else(|| PlayerError::Demux("empty or missing <MPD> document".into()))
}

/// Parses an ISO-8601 duration such as `PT1H23M45.678S` or `P1DT2H` into seconds.
///
/// Rejects negative values, empty `P`/`PT`, ambiguous year/month units, and
/// trailing junk.
pub fn parse_iso8601_duration(input: &str) -> Option<f64> {
    let s = input.trim();
    let mut chars = s.bytes().peekable();
    if !matches!(chars.next(), Some(b'P' | b'p')) {
        return None;
    }

    let mut in_time = false;
    let mut saw_any = false;
    let mut total = 0.0_f64;

    while let Some(&b) = chars.peek() {
        if matches!(b, b'T' | b't') {
            if in_time {
                return None;
            }
            chars.next();
            in_time = true;
            // Reject trailing `T` with no time components.
            chars.peek()?;
            continue;
        }

        let mut num = String::new();
        let mut saw_dot = false;
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() {
                num.push(c as char);
                chars.next();
            } else if matches!(c, b'.' | b',') && !saw_dot {
                saw_dot = true;
                num.push('.');
                chars.next();
            } else {
                break;
            }
        }
        if num.is_empty() || num == "." {
            return None;
        }
        let value: f64 = num.parse().ok()?;
        if !value.is_finite() || value < 0.0 {
            return None;
        }

        let unit = chars.next()?;
        let factor = match (in_time, unit) {
            // How long a year is depends on the year; none are none.
            (false, b'Y' | b'y' | b'M' | b'm') if value == 0.0 => 0.0,
            (false, b'W' | b'w') => 7.0 * 86_400.0,
            (false, b'D' | b'd') => 86_400.0,
            (true, b'H' | b'h') => 3_600.0,
            (true, b'M' | b'm') => 60.0,
            (true, b'S' | b's') => 1.0,
            _ => return None,
        };
        total += value * factor;
        saw_any = true;
    }

    if !saw_any || !total.is_finite() {
        return None;
    }
    Some(total)
}

/// Substitutes DASH template identifiers (`$RepresentationID$`, `$Number$`,
/// `$Number%0Nd$`, `$Bandwidth$`, `$Bandwidth%0Nd$`, `$Time$`, `$Time%0Nd$`,
/// and `$$` literal `$`).
///
/// Unknown or unclosed `$...$` tokens are preserved verbatim so the function
/// never panics on malformed templates.
pub fn format_segment_template(template: &str, vars: &DashTemplateVars<'_>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;

    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let after_dollar = &rest[dollar + 1..];
        let Some(end) = after_dollar.find('$') else {
            // Unclosed '$': keep remainder verbatim.
            out.push('$');
            out.push_str(after_dollar);
            return out;
        };

        let token = &after_dollar[..end];
        rest = &after_dollar[end + 1..];

        if token.is_empty() {
            out.push('$');
        } else if token == "RepresentationID" {
            out.push_str(vars.representation_id);
        } else if let Some(formatted) = format_numeric_token(token, "Number", vars.number)
            .or_else(|| format_numeric_token(token, "Bandwidth", vars.bandwidth))
            .or_else(|| format_numeric_token(token, "Time", vars.time))
        {
            out.push_str(&formatted);
        } else {
            out.push('$');
            out.push_str(token);
            out.push('$');
        }
    }

    out.push_str(rest);
    out
}

fn format_numeric_token(token: &str, name: &str, value: u64) -> Option<String> {
    if token == name {
        return Some(value.to_string());
    }
    let fmt = token.strip_prefix(name)?.strip_prefix('%')?;
    let width_str = fmt.strip_suffix('d')?;
    let zero_pad = width_str.starts_with('0');
    let width: usize = width_str.parse().ok()?;
    let width = width.min(32);
    if zero_pad {
        Some(format!("{value:0width$}"))
    } else {
        Some(format!("{value:width$}"))
    }
}

/// Gives every `Period` without `@duration` the one its surroundings imply:
/// up to the next period's `@start`, or to the end of the presentation for
/// the last. Its segments are counted from that; the length of the whole
/// presentation would list segments that do not exist.
pub fn fill_period_durations(manifest: &mut DashManifest) {
    let total = manifest.media_presentation_duration;
    // Start of the period at hand, while it is known.
    let mut start = Some(0.0);
    for i in 0..manifest.periods.len() {
        let end = match manifest.periods.get(i + 1) {
            Some(next) => next.start,
            None => total,
        };
        let period = &mut manifest.periods[i];
        start = period.start.or(start);
        if period.duration.is_none() {
            period.duration = start.zip(end).map(|(s, e)| e - s).filter(|d| *d > 0.0);
        }
        start = start.zip(period.duration).map(|(s, d)| s + d);
    }
}

/// Expands a representation's effective [`DashSegmentTemplate`] into a list of
/// concrete [`DashSegment`] entries.
///
/// The template is inherited and merged from `period` -> `adaptation` ->
/// `representation`. Relative URLs are joined with the most-specific `BaseURL`.
pub fn expand_segments(
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    representation: &DashRepresentation,
) -> Vec<DashSegment> {
    let base_url = effective_base_url(manifest, period, adaptation, representation);
    let mut segments = expand_segments_relative(manifest, period, adaptation, representation);
    for s in &mut segments {
        s.url = join_base_url(base_url.as_deref(), &s.url);
        s.init_url = s
            .init_url
            .take()
            .map(|u| join_base_url(base_url.as_deref(), &u));
    }
    segments
}

/// The `BaseURL`s of each level (MPD, Period, AdaptationSet,
/// Representation), outermost first: each resolves against the one before
/// (the first of a level is preferred; the others are failover).
pub fn base_url_layers<'a>(
    manifest: &'a DashManifest,
    period: &'a DashPeriod,
    adaptation: &'a DashAdaptationSet,
    representation: &'a DashRepresentation,
) -> [&'a [String]; 4] {
    [
        &manifest.base_urls,
        &period.base_urls,
        &adaptation.base_urls,
        &representation.base_urls,
    ]
}

/// [`expand_segments`] without the `BaseURL`s: `url` and `init_url` are the
/// references as the manifest writes them (an empty `url` is the
/// representation's `BaseURL` itself), to resolve against
/// [`base_url_layers`]. Handles `SegmentTemplate` and `SegmentList`.
pub fn expand_segments_relative(
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    representation: &DashRepresentation,
) -> Vec<DashSegment> {
    if let Some(list) = merge_lists(
        period.segment_list.as_ref(),
        adaptation.segment_list.as_ref(),
        representation.segment_list.as_ref(),
    ) {
        return expand_list(manifest, period, &list);
    }
    let Some(template) = merge_templates(
        period.segment_template.as_ref(),
        adaptation.segment_template.as_ref(),
        representation.segment_template.as_ref(),
    ) else {
        return Vec::new();
    };

    let Some(media_tpl) = template.media.as_deref() else {
        return Vec::new();
    };

    let timescale = template.timescale.unwrap_or(1).max(1) as f64;
    let start_number = template.start_number.unwrap_or(1);
    let pto = template.presentation_time_offset.unwrap_or(0);
    let pto_secs = pto as f64 / timescale;
    let total_duration = period.duration.or(manifest.media_presentation_duration);

    let init_url = template.initialization.as_deref().map(|tpl| {
        let vars = DashTemplateVars {
            representation_id: &representation.id,
            number: start_number,
            bandwidth: representation.bandwidth,
            time: 0,
        };
        format_segment_template(tpl, &vars)
    });

    let mut segments = Vec::new();

    if !template.timeline.is_empty() {
        let mut cursor_time: u64 = 0;
        let mut seg_num = start_number;
        // `S@t` is media time, which starts at presentationTimeOffset.
        let period_end = total_duration
            .map(|secs| ((secs * timescale).round().max(0.0) as u64).saturating_add(pto));

        for (i, entry) in template.timeline.iter().enumerate() {
            if let Some(t) = entry.t {
                cursor_time = t;
            }
            if entry.d == 0 {
                continue;
            }

            let repeat_count: usize = if entry.r >= 0 {
                entry.r.saturating_add(1) as usize
            } else if let Some(end_u) = template
                .timeline
                .get(i + 1)
                .and_then(|next| next.t)
                .or(period_end)
            {
                // Repeats up to the next entry, or to the end of the period.
                if cursor_time >= end_u {
                    0
                } else {
                    let rem = end_u.saturating_sub(cursor_time);
                    rem.div_ceil(entry.d) as usize
                }
            } else {
                // Unknown end duration with r="-1": emit one entry rather than looping forever.
                1
            };

            for _ in 0..repeat_count {
                if segments.len() >= MAX_EXPANDED_SEGMENTS {
                    return segments;
                }
                let vars = DashTemplateVars {
                    representation_id: &representation.id,
                    number: seg_num,
                    bandwidth: representation.bandwidth,
                    time: cursor_time,
                };
                let rendered = format_segment_template(media_tpl, &vars);
                let start_secs = (cursor_time as f64 - pto as f64) / timescale;
                let duration_secs = entry.d as f64 / timescale;
                segments.push(DashSegment {
                    number: seg_num,
                    time: cursor_time,
                    url: rendered,
                    init_url: init_url.clone(),
                    start_secs,
                    duration_secs,
                    media_range: None,
                    init_range: None,
                    presentation_time_offset_secs: pto_secs,
                });
                cursor_time = cursor_time.saturating_add(entry.d);
                seg_num = seg_num.saturating_add(1);
            }
        }
        return segments;
    }

    // Fixed-duration SegmentTemplate.
    let (Some(seg_dur), Some(total_secs)) = (template.duration, total_duration) else {
        return segments;
    };
    if seg_dur == 0 || !total_secs.is_finite() || total_secs <= 0.0 {
        return segments;
    }

    let seg_dur_secs = seg_dur as f64 / timescale;
    // (A length that is a hair more than its segments brings no other one.)
    let count = (total_secs / seg_dur_secs - 1e-6).ceil().max(1.0) as usize;
    let count = count.min(MAX_EXPANDED_SEGMENTS);

    for i in 0..count {
        let seg_num = start_number.saturating_add(i as u64);
        let time = (i as u64).saturating_mul(seg_dur);
        let vars = DashTemplateVars {
            representation_id: &representation.id,
            number: seg_num,
            bandwidth: representation.bandwidth,
            time,
        };
        let rendered = format_segment_template(media_tpl, &vars);
        // Number-based timing is already on the period's timeline;
        // presentationTimeOffset only maps the media's own timestamps.
        let start_secs = time as f64 / timescale;
        let remaining = (total_secs - i as f64 * seg_dur_secs).max(0.0);
        let duration_secs = seg_dur_secs.min(remaining);
        segments.push(DashSegment {
            number: seg_num,
            time,
            url: rendered,
            init_url: init_url.clone(),
            start_secs,
            duration_secs,
            media_range: None,
            init_range: None,
            presentation_time_offset_secs: pto_secs,
        });
    }

    segments
}

/// Expands a `SegmentList`: one segment per `SegmentURL`, timed by its
/// `SegmentTimeline` or fixed `duration`.
fn expand_list(
    manifest: &DashManifest,
    period: &DashPeriod,
    list: &DashSegmentList,
) -> Vec<DashSegment> {
    let timescale = list.timescale.unwrap_or(1).max(1) as f64;
    let start_number = list.start_number.unwrap_or(1);
    let pto = list.presentation_time_offset.unwrap_or(0);
    let init_url = list
        .initialization
        .clone()
        .or_else(|| list.initialization_range.as_ref().map(|_| String::new()));
    let init_range = list
        .initialization_range
        .as_deref()
        .and_then(parse_byte_range);
    let total = period.duration.or(manifest.media_presentation_duration);
    // (time, duration) of each listed segment, in timescale units.
    let mut times: Vec<(u64, u64)> = Vec::new();
    let mut cursor = 0u64;
    for entry in &list.timeline {
        if let Some(t) = entry.t {
            cursor = t;
        }
        let repeat = if entry.r >= 0 {
            entry.r.saturating_add(1) as usize
        } else {
            list.segment_urls.len().saturating_sub(times.len())
        };
        for _ in 0..repeat {
            if times.len() >= list.segment_urls.len() {
                break;
            }
            times.push((cursor, entry.d));
            cursor = cursor.saturating_add(entry.d);
        }
    }
    let mut segments = Vec::new();
    for (i, url) in list
        .segment_urls
        .iter()
        .enumerate()
        .take(MAX_EXPANDED_SEGMENTS)
    {
        // Timeline entries are media time (minus presentationTimeOffset);
        // `@duration` counts from the period start.
        let (time, dur, pto_here) = match times.get(i) {
            Some(&(t, d)) => (t, d, pto),
            None => match list.duration {
                Some(d) if d > 0 => ((i as u64).saturating_mul(d), d, 0),
                _ => {
                    // A single segment without timing spans the period.
                    if list.segment_urls.len() == 1 {
                        let d = total.map_or(0, |t| (t * timescale).round().max(0.0) as u64);
                        (0, d, 0)
                    } else {
                        return Vec::new();
                    }
                }
            },
        };
        let media_range = url.media_range.as_deref().and_then(parse_byte_range);
        if url.media_range.is_some() && media_range.is_none() {
            return Vec::new();
        }
        let start_secs = (time as f64 - pto_here as f64) / timescale;
        let mut duration_secs = dur as f64 / timescale;
        if let Some(t) = total.filter(|t| t.is_finite() && *t > 0.0) {
            duration_secs = duration_secs.min((t - start_secs).max(0.0));
        }
        segments.push(DashSegment {
            number: start_number.saturating_add(i as u64),
            time,
            url: url.media.clone().unwrap_or_default(),
            init_url: init_url.clone(),
            start_secs,
            duration_secs,
            media_range,
            init_range,
            presentation_time_offset_secs: pto as f64 / timescale,
        });
    }
    segments
}

fn merge_lists(
    period: Option<&DashSegmentList>,
    adaptation: Option<&DashSegmentList>,
    representation: Option<&DashSegmentList>,
) -> Option<DashSegmentList> {
    let mut out: Option<DashSegmentList> = None;
    for layer in [period, adaptation, representation].into_iter().flatten() {
        let dst = out.get_or_insert_with(DashSegmentList::default);
        if layer.timescale.is_some() {
            dst.timescale = layer.timescale;
        }
        if layer.duration.is_some() {
            dst.duration = layer.duration;
        }
        if layer.start_number.is_some() {
            dst.start_number = layer.start_number;
        }
        if layer.presentation_time_offset.is_some() {
            dst.presentation_time_offset = layer.presentation_time_offset;
        }
        if layer.initialization.is_some() || layer.initialization_range.is_some() {
            dst.initialization = layer.initialization.clone();
            dst.initialization_range = layer.initialization_range.clone();
        }
        if !layer.segment_urls.is_empty() {
            dst.segment_urls = layer.segment_urls.clone();
        }
        if !layer.timeline.is_empty() {
            dst.timeline = layer.timeline.clone();
        }
    }
    out.filter(|l| !l.segment_urls.is_empty())
}

fn merge_templates(
    period: Option<&DashSegmentTemplate>,
    adaptation: Option<&DashSegmentTemplate>,
    representation: Option<&DashSegmentTemplate>,
) -> Option<DashSegmentTemplate> {
    let mut out: Option<DashSegmentTemplate> = None;
    for layer in [period, adaptation, representation].into_iter().flatten() {
        let dst = out.get_or_insert_with(DashSegmentTemplate::default);
        if layer.initialization.is_some() {
            dst.initialization = layer.initialization.clone();
        }
        if layer.media.is_some() {
            dst.media = layer.media.clone();
        }
        if layer.timescale.is_some() {
            dst.timescale = layer.timescale;
        }
        if layer.duration.is_some() {
            dst.duration = layer.duration;
        }
        if layer.start_number.is_some() {
            dst.start_number = layer.start_number;
        }
        if layer.presentation_time_offset.is_some() {
            dst.presentation_time_offset = layer.presentation_time_offset;
        }
        if !layer.timeline.is_empty() {
            dst.timeline = layer.timeline.clone();
        }
    }
    out
}

fn effective_base_url(
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    representation: &DashRepresentation,
) -> Option<String> {
    let mut resolved: Option<String> = None;
    for layer in [
        manifest.base_urls.first(),
        period.base_urls.first(),
        adaptation.base_urls.first(),
        representation.base_urls.first(),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = layer.trim();
        if trimmed.is_empty() {
            continue;
        }
        resolved = Some(join_base_url(resolved.as_deref(), trimmed));
    }
    resolved
}

fn join_base_url(base: Option<&str>, relative: &str) -> String {
    // An absolute base joins like a browser would (RFC 3986): `../`, `/x`,
    // `?q` and the like resolve properly.
    if let Some(joined) = base
        .and_then(|b| url::Url::parse(b).ok())
        .and_then(|b| b.join(relative).ok())
    {
        return joined.to_string();
    }
    if relative.contains("://") || relative.starts_with('/') {
        return relative.to_string();
    }
    let Some(base) = base else {
        return relative.to_string();
    };
    if base.is_empty() {
        return relative.to_string();
    }
    if base.ends_with('/') {
        format!("{base}{relative}")
    } else if let Some(slash) = base.rfind('/') {
        // Avoid truncating the scheme "https://".
        if base.find("://").is_some_and(|s| slash == s + 1) {
            format!("{base}/{relative}")
        } else {
            format!("{}{relative}", &base[..=slash])
        }
    } else {
        format!("{base}/{relative}")
    }
}

fn parse_segment_template_attrs(attrs: &[(String, String)]) -> DashSegmentTemplate {
    let mut st = DashSegmentTemplate::default();
    for (k, v) in attrs {
        match local_name(k) {
            "initialization" => st.initialization = Some(v.clone()),
            "media" => st.media = Some(v.clone()),
            "timescale" => st.timescale = v.trim().parse::<u64>().ok(),
            "duration" => st.duration = v.trim().parse::<u64>().ok(),
            "startNumber" => st.start_number = v.trim().parse::<u64>().ok(),
            "presentationTimeOffset" => st.presentation_time_offset = v.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    st
}

fn parse_segment_list_attrs(attrs: &[(String, String)]) -> DashSegmentList {
    let mut sl = DashSegmentList::default();
    for (k, v) in attrs {
        match local_name(k) {
            "timescale" => sl.timescale = v.trim().parse::<u64>().ok(),
            "duration" => sl.duration = v.trim().parse::<u64>().ok(),
            "startNumber" => sl.start_number = v.trim().parse::<u64>().ok(),
            "presentationTimeOffset" => sl.presentation_time_offset = v.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    sl
}

fn parse_segment_base_attrs(attrs: &[(String, String)]) -> DashSegmentBase {
    let mut sb = DashSegmentBase::default();
    for (k, v) in attrs {
        match local_name(k) {
            "indexRange" => sb.index_range = Some(v.clone()),
            "timescale" => sb.timescale = v.trim().parse::<u64>().ok(),
            "presentationTimeOffset" => sb.presentation_time_offset = v.trim().parse::<u64>().ok(),
            _ => {}
        }
    }
    sb
}

fn parse_timeline_entry_attrs(attrs: &[(String, String)]) -> Result<DashTimelineEntry> {
    let mut entry = DashTimelineEntry::default();
    for (k, v) in attrs {
        match local_name(k) {
            "t" => {
                entry.t = Some(v.trim().parse::<u64>().map_err(|_| {
                    PlayerError::Demux(format!("invalid SegmentTimeline S@t: {v}"))
                })?);
            }
            "d" => {
                entry.d = v
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| PlayerError::Demux(format!("invalid SegmentTimeline S@d: {v}")))?;
            }
            "r" => {
                entry.r = v
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| PlayerError::Demux(format!("invalid SegmentTimeline S@r: {v}")))?;
            }
            _ => {}
        }
    }
    Ok(entry)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Mpd,
    Period,
    AdaptationSet,
    Representation,
    SegmentTemplate,
    SegmentTimeline,
    SegmentBase,
    SegmentList,
    BaseUrl,
    Other,
}

enum Frame {
    Mpd(DashManifest),
    Period(DashPeriod),
    AdaptationSet(DashAdaptationSet),
    Representation(DashRepresentation),
    SegmentTemplate(DashSegmentTemplate),
    SegmentTimeline,
    SegmentBase(DashSegmentBase),
    SegmentList(DashSegmentList),
    BaseUrl(String),
    Other(String),
}

impl Frame {
    fn kind(&self) -> FrameKind {
        match self {
            Frame::Mpd(_) => FrameKind::Mpd,
            Frame::Period(_) => FrameKind::Period,
            Frame::AdaptationSet(_) => FrameKind::AdaptationSet,
            Frame::Representation(_) => FrameKind::Representation,
            Frame::SegmentTemplate(_) => FrameKind::SegmentTemplate,
            Frame::SegmentTimeline => FrameKind::SegmentTimeline,
            Frame::SegmentBase(_) => FrameKind::SegmentBase,
            Frame::SegmentList(_) => FrameKind::SegmentList,
            Frame::BaseUrl(_) => FrameKind::BaseUrl,
            Frame::Other(_) => FrameKind::Other,
        }
    }

    fn tag_name(&self) -> &str {
        match self {
            Frame::Mpd(_) => "MPD",
            Frame::Period(_) => "Period",
            Frame::AdaptationSet(_) => "AdaptationSet",
            Frame::Representation(_) => "Representation",
            Frame::SegmentTemplate(_) => "SegmentTemplate",
            Frame::SegmentTimeline => "SegmentTimeline",
            Frame::SegmentBase(_) => "SegmentBase",
            Frame::SegmentList(_) => "SegmentList",
            Frame::BaseUrl(_) => "BaseURL",
            Frame::Other(name) => name.as_str(),
        }
    }
}

fn attach_frame(stack: &mut [Frame], manifest: &mut Option<DashManifest>, frame: Frame) {
    match frame {
        Frame::Mpd(m) => {
            *manifest = Some(m);
        }
        Frame::Period(p) => {
            if let Some(Frame::Mpd(m)) = stack.last_mut() {
                m.periods.push(p);
            }
        }
        Frame::AdaptationSet(a) => {
            if let Some(Frame::Period(p)) = stack.last_mut() {
                p.adaptation_sets.push(a);
            }
        }
        Frame::Representation(r) => {
            if let Some(Frame::AdaptationSet(a)) = stack.last_mut() {
                a.representations.push(r);
            }
        }
        Frame::SegmentTemplate(st) => match stack.last_mut() {
            Some(Frame::Period(p)) => p.segment_template = Some(st),
            Some(Frame::AdaptationSet(a)) => a.segment_template = Some(st),
            Some(Frame::Representation(r)) => r.segment_template = Some(st),
            _ => {}
        },
        Frame::SegmentBase(sb) => match stack.last_mut() {
            Some(Frame::Representation(r)) => r.segment_base = Some(sb),
            Some(Frame::AdaptationSet(a)) => a.segment_base = Some(sb),
            _ => {}
        },
        Frame::SegmentList(sl) => match stack.last_mut() {
            Some(Frame::Period(p)) => p.segment_list = Some(sl),
            Some(Frame::AdaptationSet(a)) => a.segment_list = Some(sl),
            Some(Frame::Representation(r)) => r.segment_list = Some(sl),
            _ => {}
        },
        Frame::BaseUrl(url) => {
            let trimmed = url.trim().to_string();
            if !trimmed.is_empty() {
                match stack.last_mut() {
                    Some(Frame::Mpd(m)) => m.base_urls.push(trimmed),
                    Some(Frame::Period(p)) => p.base_urls.push(trimmed),
                    Some(Frame::AdaptationSet(a)) => a.base_urls.push(trimmed),
                    Some(Frame::Representation(r)) => r.base_urls.push(trimmed),
                    _ => {}
                }
            }
        }
        Frame::SegmentTimeline | Frame::Other(_) => {}
    }
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

enum XmlEvent {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End(String),
    Text(String),
}

struct XmlScanner<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> XmlScanner<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.pos..]
    }

    fn next_event(&mut self) -> Result<Option<XmlEvent>> {
        loop {
            let rem = self.remaining();
            if rem.is_empty() {
                return Ok(None);
            }
            if !rem.starts_with('<') {
                let next_lt = rem.find('<').unwrap_or(rem.len());
                let raw = &rem[..next_lt];
                self.pos += next_lt;
                if raw.trim().is_empty() {
                    continue;
                }
                return Ok(Some(XmlEvent::Text(unescape_xml(raw))));
            }

            if let Some(rest) = rem.strip_prefix("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| PlayerError::Demux("unterminated XML comment".into()))?;
                self.pos += 4 + end + 3;
                continue;
            }
            if let Some(rest) = rem.strip_prefix("<![CDATA[") {
                let end = rest
                    .find("]]>")
                    .ok_or_else(|| PlayerError::Demux("unterminated CDATA section".into()))?;
                let text = rest[..end].to_string();
                self.pos += 9 + end + 3;
                return Ok(Some(XmlEvent::Text(text)));
            }
            if let Some(rest) = rem.strip_prefix("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| PlayerError::Demux("unterminated XML declaration".into()))?;
                self.pos += 2 + end + 2;
                continue;
            }
            if let Some(rest) = rem.strip_prefix("<!") {
                // Skip simple declarations such as <!DOCTYPE ...> without expanding entities.
                let end = rest
                    .find('>')
                    .ok_or_else(|| PlayerError::Demux("unterminated XML declaration".into()))?;
                self.pos += 2 + end + 1;
                continue;
            }
            if rem.starts_with("</") {
                self.pos += 2;
                self.skip_ws();
                let name = self.read_name()?;
                self.skip_ws();
                if !self.consume('>') {
                    return Err(PlayerError::Demux(format!(
                        "expected '>' after closing tag </{name}>"
                    )));
                }
                return Ok(Some(XmlEvent::End(name)));
            }

            // Start or self-closing tag.
            self.pos += 1;
            let name = self.read_name()?;
            let mut attrs = Vec::new();
            let self_closing = loop {
                self.skip_ws();
                let r = self.remaining();
                if r.is_empty() {
                    return Err(PlayerError::Demux(format!(
                        "unterminated start tag <{name}>"
                    )));
                }
                if r.starts_with("/>") {
                    self.pos += 2;
                    break true;
                }
                if r.starts_with('>') {
                    self.pos += 1;
                    break false;
                }
                let attr_name = self.read_name()?;
                self.skip_ws();
                if !self.consume('=') {
                    return Err(PlayerError::Demux(format!(
                        "expected '=' after attribute {attr_name} in <{name}>"
                    )));
                }
                self.skip_ws();
                let attr_val = self.read_attr_value()?;
                attrs.push((attr_name, attr_val));
            };

            return Ok(Some(XmlEvent::Start {
                name,
                attrs,
                self_closing,
            }));
        }
    }

    fn skip_ws(&mut self) {
        let rem = self.remaining();
        let skipped = rem
            .find(|c: char| !matches!(c, ' ' | '\t' | '\r' | '\n'))
            .unwrap_or(rem.len());
        self.pos += skipped;
    }

    fn consume(&mut self, ch: char) -> bool {
        if self.remaining().starts_with(ch) {
            self.pos += ch.len_utf8();
            true
        } else {
            false
        }
    }

    fn read_name(&mut self) -> Result<String> {
        let rem = self.remaining();
        let len = rem
            .find(|c: char| c.is_whitespace() || matches!(c, '>' | '/' | '=' | '<' | '"' | '\''))
            .unwrap_or(rem.len());
        if len == 0 {
            return Err(PlayerError::Demux(
                "expected XML tag or attribute name".into(),
            ));
        }
        let name = rem[..len].to_string();
        self.pos += len;
        Ok(name)
    }

    fn read_attr_value(&mut self) -> Result<String> {
        let rem = self.remaining();
        let quote = rem
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''))
            .ok_or_else(|| PlayerError::Demux("expected quoted XML attribute value".into()))?;
        let after_quote = &rem[quote.len_utf8()..];
        let end = after_quote
            .find(quote)
            .ok_or_else(|| PlayerError::Demux("unterminated XML attribute value".into()))?;
        let raw = &after_quote[..end];
        self.pos += quote.len_utf8() + end + quote.len_utf8();
        Ok(unescape_xml(raw))
    }
}

fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            out.push_str(after);
            return out;
        };
        let entity = &after[..semi];
        rest = &after[semi + 1..];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            e if e.starts_with('#') => {
                if let Some(ch) = e[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOD_SEGMENT_TEMPLATE_MPD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT12.5S">
  <BaseURL>https://cdn.example.com/vod/</BaseURL>
  <Period id="0" start="PT0S">
    <AdaptationSet id="1" contentType="video" mimeType="video/mp4" codecs="avc1.640028">
      <SegmentTemplate timescale="1000" duration="4000" startNumber="1"
                       initialization="init-$RepresentationID$.mp4"
                       media="chunk-$RepresentationID$-$Number%05d$.m4s"/>
      <Representation id="v1080" bandwidth="5000000" width="1920" height="1080" frameRate="30000/1001"/>
      <Representation id="v720" bandwidth="2500000" width="1280" height="720" codecs="avc1.4d401f"/>
    </AdaptationSet>
    <AdaptationSet id="2" contentType="audio" mimeType="audio/mp4" lang="en">
      <Representation id="a128" bandwidth="128000" codecs="mp4a.40.2">
        <SegmentTemplate timescale="48000" duration="192000" startNumber="1"
                         initialization="audio-init.mp4"
                         media="audio-$Bandwidth$-$Number$.m4s"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    #[test]
    fn parses_vod_segment_template_and_expands() {
        let mpd = parse_mpd(VOD_SEGMENT_TEMPLATE_MPD).unwrap();
        assert_eq!(mpd.manifest_type, DashManifestType::Static);
        assert_eq!(mpd.media_presentation_duration, Some(12.5));
        assert_eq!(mpd.base_urls, vec!["https://cdn.example.com/vod/"]);
        assert_eq!(mpd.periods.len(), 1);

        let period = &mpd.periods[0];
        assert_eq!(period.id.as_deref(), Some("0"));
        assert_eq!(period.start, Some(0.0));
        assert_eq!(period.adaptation_sets.len(), 2);

        let video_as = &period.adaptation_sets[0];
        assert_eq!(video_as.content_type.as_deref(), Some("video"));
        assert_eq!(video_as.mime_type.as_deref(), Some("video/mp4"));
        assert_eq!(video_as.codecs.as_deref(), Some("avc1.640028"));

        let v1080 = &video_as.representations[0];
        assert_eq!(v1080.id, "v1080");
        assert_eq!(v1080.bandwidth, 5_000_000);
        assert_eq!((v1080.width, v1080.height), (Some(1920), Some(1080)));
        assert_eq!(v1080.frame_rate.as_deref(), Some("30000/1001"));

        let segs = expand_segments(&mpd, period, video_as, v1080);
        assert_eq!(segs.len(), 4);
        assert_eq!(
            segs[0].init_url.as_deref(),
            Some("https://cdn.example.com/vod/init-v1080.mp4")
        );
        assert_eq!(
            segs[0].url,
            "https://cdn.example.com/vod/chunk-v1080-00001.m4s"
        );
        assert_eq!(
            segs[3].url,
            "https://cdn.example.com/vod/chunk-v1080-00004.m4s"
        );
        assert!((segs[0].start_secs - 0.0).abs() < 1e-6);
        assert!((segs[0].duration_secs - 4.0).abs() < 1e-6);
        assert!((segs[3].start_secs - 12.0).abs() < 1e-6);
        assert!((segs[3].duration_secs - 0.5).abs() < 1e-6);

        let audio_as = &period.adaptation_sets[1];
        assert_eq!(audio_as.lang.as_deref(), Some("en"));
        let a128 = &audio_as.representations[0];
        let asegs = expand_segments(&mpd, period, audio_as, a128);
        assert_eq!(asegs.len(), 4);
        assert_eq!(
            asegs[1].url,
            "https://cdn.example.com/vod/audio-128000-2.m4s"
        );
    }

    #[test]
    fn parses_segment_timeline_with_repeats() {
        let xml = r#"
<MPD type="dynamic" mediaPresentationDuration="PT20S">
  <Period>
    <AdaptationSet contentType="video">
      <SegmentTemplate timescale="1000" startNumber="10"
                       media="seg-$RepresentationID$-$Time$.m4s">
        <SegmentTimeline>
          <S t="0" d="4000" r="2"/>
          <S d="2000"/>
          <S t="14000" d="3000" r="-1"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="hi" bandwidth="3000000"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let mpd = parse_mpd(xml).unwrap();
        assert_eq!(mpd.manifest_type, DashManifestType::Dynamic);
        let p = &mpd.periods[0];
        let a = &p.adaptation_sets[0];
        let r = &a.representations[0];
        let segs = expand_segments(&mpd, p, a, r);

        // 3 repeats (0, 4000, 8000) + 1 (12000) + 2 from r=-1 to 20000 (14000, 17000) = 6
        assert_eq!(segs.len(), 6);
        let times: Vec<u64> = segs.iter().map(|s| s.time).collect();
        assert_eq!(times, vec![0, 4000, 8000, 12000, 14000, 17000]);
        let nums: Vec<u64> = segs.iter().map(|s| s.number).collect();
        assert_eq!(nums, vec![10, 11, 12, 13, 14, 15]);
        assert_eq!(segs[2].url, "seg-hi-8000.m4s");
        assert_eq!(segs[5].url, "seg-hi-17000.m4s");
    }

    #[test]
    fn parses_segment_base_and_xml_entities() {
        let xml = r#"
<MPD type="static" mediaPresentationDuration="PT1M">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="main" bandwidth="1500000">
        <BaseURL>https://cdn.example.com/file.mp4?a=1&amp;b=2</BaseURL>
        <SegmentBase indexRange="800-1200" timescale="90000">
          <Initialization range="0-799"/>
        </SegmentBase>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let mpd = parse_mpd(xml).unwrap();
        let rep = &mpd.periods[0].adaptation_sets[0].representations[0];
        assert_eq!(
            rep.base_urls,
            vec!["https://cdn.example.com/file.mp4?a=1&b=2"]
        );
        let sb = rep.segment_base.as_ref().unwrap();
        assert_eq!(sb.index_range.as_deref(), Some("800-1200"));
        assert_eq!(sb.timescale, Some(90000));
        assert_eq!(sb.initialization_range.as_deref(), Some("0-799"));
    }

    #[test]
    fn parses_iso8601_durations() {
        assert_eq!(parse_iso8601_duration("PT0S"), Some(0.0));
        assert_eq!(parse_iso8601_duration("PT10S"), Some(10.0));
        assert_eq!(parse_iso8601_duration("PT1M30.5S"), Some(90.5));
        assert!((parse_iso8601_duration("PT1H23M45.25S").unwrap() - 5025.25).abs() < 1e-9);
        assert_eq!(parse_iso8601_duration("P1DT2H3M4S"), Some(93_784.0));
        assert_eq!(parse_iso8601_duration("P1W"), Some(604_800.0));
        assert_eq!(parse_iso8601_duration("PT1,5S"), Some(1.5));

        assert_eq!(parse_iso8601_duration(""), None);
        assert_eq!(parse_iso8601_duration("P"), None);
        assert_eq!(parse_iso8601_duration("PT"), None);
        assert_eq!(parse_iso8601_duration("-PT5S"), None);
        assert_eq!(parse_iso8601_duration("10S"), None);
        assert_eq!(parse_iso8601_duration("PT10X"), None);
        assert_eq!(parse_iso8601_duration("P1Y"), None);
        assert_eq!(parse_iso8601_duration("P0Y0M0DT1H30M0S"), Some(5400.0));
    }

    #[test]
    fn formats_segment_templates() {
        let vars = DashTemplateVars {
            representation_id: "video_1",
            number: 42,
            bandwidth: 2_500_000,
            time: 120_000,
        };
        assert_eq!(
            format_segment_template("seg-$RepresentationID$-$Number%05d$.m4s", &vars),
            "seg-video_1-00042.m4s"
        );
        assert_eq!(
            format_segment_template("$$/$Bandwidth$/$Time%08d$", &vars),
            "$/2500000/00120000"
        );
        assert_eq!(
            format_segment_template("keep-$Unknown$-$Unclosed", &vars),
            "keep-$Unknown$-$Unclosed"
        );
    }

    #[test]
    fn handles_malformed_and_truncated_xml_without_panicking() {
        let cases = [
            "",
            "   ",
            "not xml at all",
            "<Other/>",
            "<MPD>",
            "<MPD><Period></MPD>",
            "<MPD><!-- unterminated",
            "<MPD><![CDATA[unterminated",
            "<MPD><Period id=\"unterminated",
            "<MPD><Period id></Period></MPD>",
            "<MPD type=\"invalid\"/>",
            "<MPD><Period><AdaptationSet><SegmentTemplate><SegmentTimeline><S d=\"abc\"/></SegmentTimeline></SegmentTemplate></AdaptationSet></Period></MPD>",
            "</MPD>",
        ];
        for bad in cases {
            assert!(parse_mpd(bad).is_err(), "expected error for: {bad:?}");
        }

        // Excessive nesting depth is rejected cleanly.
        let mut deep = String::from("<MPD>");
        for _ in 0..(MAX_XML_DEPTH + 5) {
            deep.push_str("<X>");
        }
        for _ in 0..(MAX_XML_DEPTH + 5) {
            deep.push_str("</X>");
        }
        deep.push_str("</MPD>");
        assert!(parse_mpd(&deep).is_err());

        // Oversized input is rejected before scanning.
        let huge = format!("<MPD><!-- {} --></MPD>", "a".repeat(MAX_MPD_BYTES));
        assert!(parse_mpd(&huge).is_err());
    }

    #[test]
    fn handles_bom_namespaces_comments_and_cdata() {
        let xml = "\u{FEFF}<?xml version=\"1.0\"?>\
<!-- leading comment -->\
<mpd:MPD xmlns:mpd=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\">\
  <mpd:BaseURL><![CDATA[https://cdn.example.com/a&b/]]></mpd:BaseURL>\
  <mpd:Period/>\
</mpd:MPD>";
        let mpd = parse_mpd(xml).unwrap();
        assert_eq!(mpd.base_urls, vec!["https://cdn.example.com/a&b/"]);
        assert_eq!(mpd.periods.len(), 1);
    }

    #[test]
    fn a_period_without_duration_ends_where_the_next_begins() {
        let set = r#"<AdaptationSet contentType="video">
            <SegmentTemplate media="$Number$.m4s" initialization="i.mp4" duration="2"/>
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e"/></AdaptationSet>"#;
        let timeline = r#"<AdaptationSet contentType="video">
            <SegmentTemplate media="$Time$.m4s" initialization="i.mp4" timescale="10" presentationTimeOffset="1000">
            <SegmentTimeline><S t="1000" d="20" r="-1"/><S t="1080" d="40" r="-1"/></SegmentTimeline></SegmentTemplate>
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e"/></AdaptationSet>"#;
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT60S">
            <Period start="PT0S">{set}</Period>
            <Period start="PT10S">{set}</Period>
            <Period start="PT40S">{timeline}</Period></MPD>"#
        );
        let mut m = parse_mpd(&xml).unwrap();
        fill_period_durations(&mut m);
        let durations: Vec<_> = m.periods.iter().map(|p| p.duration).collect();
        assert_eq!(durations, [Some(10.0), Some(30.0), Some(20.0)]);
        let segments = |i: usize| {
            let p = &m.periods[i];
            let a = &p.adaptation_sets[0];
            expand_segments_relative(&m, p, a, &a.representations[0])
        };
        assert_eq!(segments(0).len(), 5);
        assert_eq!(segments(1).len(), 15);
        // 4 segments of 2 s up to the second entry, then 3 of 4 s to the end.
        let last = segments(2);
        assert_eq!(last.len(), 7);
        assert_eq!((last[4].time, last[4].start_secs), (1080, 8.0));
        let end = last[6].start_secs + last[6].duration_secs;
        assert!((end - 20.0).abs() < 1e-9, "{end}");

        // Nothing to go by: left as it is.
        let mut m = parse_mpd("<MPD type=\"static\"><Period/><Period/></MPD>").unwrap();
        fill_period_durations(&mut m);
        assert!(m.periods.iter().all(|p| p.duration.is_none()));
    }

    #[test]
    fn parses_and_expands_segment_lists() {
        let xml = r#"<MPD type="static" mediaPresentationDuration="PT5S">
  <BaseURL>https://cdn.example.com/a/</BaseURL>
  <Period><AdaptationSet contentType="video">
    <SegmentList timescale="1000" duration="2000" presentationTimeOffset="500">
      <Initialization sourceURL="init.mp4" range="0-99"/>
    </SegmentList>
    <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
      <BaseURL>../b/v.mp4</BaseURL>
      <SegmentList>
        <SegmentURL mediaRange="100-1099"/>
        <SegmentURL mediaRange="1100-1599"/>
        <SegmentURL media="tail.m4s"/>
      </SegmentList>
    </Representation>
  </AdaptationSet></Period></MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let (p, a) = (&m.periods[0], &m.periods[0].adaptation_sets[0]);
        let r = &a.representations[0];
        let list = r.segment_list.as_ref().unwrap();
        assert_eq!(list.segment_urls.len(), 3);
        assert_eq!(list.segment_urls[0].media, None);
        let segs = expand_segments(&m, p, a, r);
        assert_eq!(segs.len(), 3);
        // URL joins follow RFC 3986: `../b/` climbs out of `/a/`.
        assert_eq!(segs[0].url, "https://cdn.example.com/b/v.mp4");
        assert_eq!(segs[2].url, "https://cdn.example.com/b/tail.m4s");
        assert_eq!(segs[0].media_range, Some((100, 1000)));
        assert_eq!(segs[1].media_range, Some((1100, 500)));
        assert_eq!(segs[2].media_range, None);
        assert_eq!(
            segs[0].init_url.as_deref(),
            Some("https://cdn.example.com/b/init.mp4")
        );
        assert_eq!(segs[0].init_range, Some((0, 100)));
        assert!((segs[1].start_secs - 2.0).abs() < 1e-9);
        assert!(
            (segs[2].duration_secs - 1.0).abs() < 1e-9,
            "clipped to the period"
        );
        assert!((segs[0].presentation_time_offset_secs - 0.5).abs() < 1e-9);
        // Byte ranges must be well formed.
        assert_eq!(parse_byte_range("10-9"), None);
        assert_eq!(parse_byte_range("5-5"), Some((5, 1)));
    }

    #[test]
    fn a_length_a_hair_over_brings_no_segment_more() {
        let of = |length: &str, duration: u32| {
            let xml = format!(
                r#"<MPD mediaPresentationDuration="{length}"><Period><AdaptationSet>
                <Representation id="v" bandwidth="1"><SegmentTemplate media="$Number$"
                timescale="1000" duration="{duration}"/></Representation>
                </AdaptationSet></Period></MPD>"#
            );
            let m = parse_mpd(&xml).unwrap();
            let p = &m.periods[0];
            let (a, r) = (&p.adaptation_sets[0], &p.adaptation_sets[0].representations[0]);
            expand_segments(&m, p, a, r).len()
        };
        assert_eq!(of("PT600.6S", 2002), 300);
        assert_eq!(of("PT600.7S", 2002), 301);
        assert_eq!(of("PT0.5S", 2000), 1);
    }
}
