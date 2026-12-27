//! Subtitle engine: SRT / WebVTT / ASS / tx3g parsing into
//! [`crate::SubtitleCue`]s (with inline styling kept alongside), Blu-ray PGS
//! and DVD VobSub bitmap decoding, and a timeline that answers "what is on screen at time
//! t".

pub mod ass;
mod charset;
pub mod pace;
pub mod pgs;
pub mod srt;
pub(crate) mod ttml;
pub mod vobsub;
pub mod vtt;

use crate::{
    Packet, PlayerError, Result, StyledSubtitle, SubtitleAlign, SubtitleBitmap, SubtitleCodec,
    SubtitleCue, SubtitlePlacement, SubtitleSpan,
};
use std::collections::VecDeque;
use std::path::Path;

/// How long a streamed cue lasts when its packet carries no duration
/// (e.g. a Matroska block without `BlockDuration`).
const DEFAULT_PACKET_CUE_SECS: f64 = 5.0;

/// Two streamed cues closer than this in start and end, with the same text,
/// are the same cue (re-read after a seek).
const DEDUP_EPSILON_SECS: f64 = 1e-3;

/// A cue with its inline styling. `cue.text` is the plain text (what
/// [`SubtitleEngine::active_text_at`] shows); the spans carry the same text
/// split into styled runs, or are empty for unstyled cues.
#[derive(Debug, Clone, PartialEq)]
pub struct StyledCue {
    pub cue: SubtitleCue,
    pub spans: Vec<SubtitleSpan>,
    pub align: SubtitleAlign,
    pub placement: SubtitlePlacement,
}

impl StyledCue {
    /// An unstyled, bottom-aligned cue.
    pub fn plain(cue: SubtitleCue) -> Self {
        Self {
            cue,
            spans: Vec::new(),
            align: SubtitleAlign::Bottom,
            placement: SubtitlePlacement::default(),
        }
    }

    /// The styled runs, or one plain run holding the text.
    pub fn spans_or_plain(&self) -> Vec<SubtitleSpan> {
        if self.spans.is_empty() {
            vec![SubtitleSpan {
                text: self.cue.text.clone(),
                ..SubtitleSpan::default()
            }]
        } else {
            self.spans.clone()
        }
    }
}

/// Styled text of one event before timing is attached.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StyledText {
    pub spans: Vec<SubtitleSpan>,
    pub align: SubtitleAlign,
    pub placement: SubtitlePlacement,
}

impl StyledText {
    /// The runs' text concatenated.
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }

    /// Times this text as a cue. Spans are kept only when they style
    /// something (a single unstyled run adds nothing over the plain text).
    pub(crate) fn into_cue(self, start_secs: f64, end_secs: f64, text: String) -> StyledCue {
        let plain =
            matches!(self.spans.as_slice(), [only] if span_style(only) == SpanStyle::default());
        StyledCue {
            cue: SubtitleCue {
                start_secs,
                end_secs,
                text,
            },
            spans: if plain { Vec::new() } else { self.spans },
            align: self.align,
            placement: self.placement,
        }
    }
}

/// The style part of a [`SubtitleSpan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub color_rgba: Option<u32>,
}

pub(crate) fn span_style(s: &SubtitleSpan) -> SpanStyle {
    SpanStyle {
        bold: s.bold,
        italic: s.italic,
        underline: s.underline,
        color_rgba: s.color_rgba,
    }
}

/// Collects text into runs of the current [`SpanStyle`].
#[derive(Debug, Default)]
pub(crate) struct SpanBuilder {
    spans: Vec<SubtitleSpan>,
    pub style: SpanStyle,
}

impl SpanBuilder {
    pub fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(last) if span_style(last) == self.style => last.text.push_str(text),
            _ => self.spans.push(SubtitleSpan {
                text: text.to_owned(),
                bold: self.style.bold,
                italic: self.style.italic,
                underline: self.style.underline,
                color_rgba: self.style.color_rgba,
            }),
        }
    }

    pub fn push(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.push_str(c.encode_utf8(&mut buf));
    }

    /// The runs, tidied like [`tidy_lines`]: every line trimmed, empty lines
    /// dropped.
    pub fn finish(self) -> Vec<SubtitleSpan> {
        tidy_spans(self.spans)
    }
}

/// [`tidy_lines`] for styled runs: the result's concatenated text equals
/// `tidy_lines` of the input's, and adjacent runs of equal style are merged.
pub(crate) fn tidy_spans(spans: Vec<SubtitleSpan>) -> Vec<SubtitleSpan> {
    // One run on one already tidy line (the common event): nothing to do.
    if let [only] = spans.as_slice() {
        if !only.text.is_empty() && !only.text.contains('\n') && only.text.trim() == only.text {
            return spans;
        }
    }
    let mut out: Vec<SubtitleSpan> = Vec::with_capacity(spans.len());
    // The non-empty pieces of the line being read: (run it came from, text).
    let mut line: Vec<(&SubtitleSpan, &str)> = Vec::new();
    let flush = |line: &mut Vec<(&SubtitleSpan, &str)>, out: &mut Vec<SubtitleSpan>| {
        // Trim the line: drop leading / trailing pieces that are only
        // whitespace, then trim the outermost remaining ones.
        let Some(first) = line.iter().position(|(_, t)| !t.trim_start().is_empty()) else {
            line.clear();
            return;
        };
        let last = line
            .iter()
            .rposition(|(_, t)| !t.trim_end().is_empty())
            .unwrap_or(first);
        let pieces = &mut line[first..=last];
        let n = pieces.len();
        pieces[0].1 = pieces[0].1.trim_start();
        pieces[n - 1].1 = pieces[n - 1].1.trim_end();
        if let Some(prev) = out.last_mut() {
            prev.text.push('\n');
        }
        for &(span, text) in pieces.iter() {
            match out.last_mut() {
                Some(prev) if span_style(prev) == span_style(span) => prev.text.push_str(text),
                _ => out.push(SubtitleSpan {
                    text: text.to_owned(),
                    bold: span.bold,
                    italic: span.italic,
                    underline: span.underline,
                    color_rgba: span.color_rgba,
                }),
            }
        }
        line.clear();
    };
    for span in &spans {
        for (i, piece) in span.text.split('\n').enumerate() {
            if i > 0 {
                flush(&mut line, &mut out);
            }
            if !piece.is_empty() {
                line.push((span, piece));
            }
        }
    }
    flush(&mut line, &mut out);
    out
}

/// An HTML/CSS colour (`#rgb`, `#rrggbb`, `#rrggbbaa`, or a basic colour
/// name) as `0xRRGGBBAA`.
pub(crate) fn parse_html_color(value: &str) -> Option<u32> {
    let v = value.trim().trim_matches(['"', '\'']).trim();
    if let Some(hex) = v.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u32::from_str_radix(hex, 16).ok()?;
        return match hex.len() {
            3 => {
                let (r, g, b) = ((n >> 8) & 0xF, (n >> 4) & 0xF, n & 0xF);
                Some((r * 17) << 24 | (g * 17) << 16 | (b * 17) << 8 | 0xFF)
            }
            6 => Some(n << 8 | 0xFF),
            8 => Some(n),
            _ => None,
        };
    }
    let rgb: u32 = match v.to_ascii_lowercase().as_str() {
        "white" => 0xFFFFFF,
        "black" => 0x000000,
        "red" => 0xFF0000,
        "lime" => 0x00FF00,
        "green" => 0x008000,
        "blue" => 0x0000FF,
        "yellow" => 0xFFFF00,
        "cyan" | "aqua" => 0x00FFFF,
        "magenta" | "fuchsia" => 0xFF00FF,
        "silver" => 0xC0C0C0,
        "gray" | "grey" => 0x808080,
        "maroon" => 0x800000,
        "olive" => 0x808000,
        "purple" => 0x800080,
        "teal" => 0x008080,
        "navy" => 0x000080,
        "orange" => 0xFFA500,
        _ => return None,
    };
    Some(rgb << 8 | 0xFF)
}

/// Decodes an MP4 `tx3g` (3GPP timed text) sample: a 16-bit big-endian
/// text length, then the text (UTF-8, or UTF-16BE behind a `FE FF` BOM).
/// Trailing modifier boxes (`styl`, `hlit`, ...) are ignored. An empty
/// sample clears the screen and yields `None`.
pub fn parse_tx3g_packet(data: &[u8], pts_secs: f64, duration_secs: f64) -> Option<SubtitleCue> {
    let len = usize::from(u16::from_be_bytes([*data.first()?, *data.get(1)?]));
    let body = data.get(2..)?;
    let body = &body[..len.min(body.len())];
    let text = match body.strip_prefix(&[0xFE, 0xFF]) {
        Some(utf16) => decode_utf16(utf16, u16::from_be_bytes),
        None => String::from_utf8_lossy(body).into_owned(),
    };
    packet_cue(
        pts_secs,
        duration_secs,
        tidy_lines(&normalize_newlines(&text)),
    )
}

/// Turns one demuxed subtitle packet into a cue timed by the packet.
/// Returns `None` for empty/invisible events and unknown codecs.
/// Bitmap codecs (PGS) yield `None`: they go through [`pgs::PgsDecoder`].
pub fn decode_packet(codec: &SubtitleCodec, packet: &Packet) -> Option<SubtitleCue> {
    decode_packet_styled(codec, packet, None).map(|c| c.cue)
}

/// [`decode_packet`] keeping inline styling. `ass_styles` are the track's
/// `[V4+ Styles]` (from its codec private data), if known.
pub fn decode_packet_styled(
    codec: &SubtitleCodec,
    packet: &Packet,
    ass_styles: Option<&ass::AssStyles>,
) -> Option<StyledCue> {
    let (pts, duration, data) = (
        packet.pts_secs,
        packet.duration_secs,
        packet.data.as_slice(),
    );
    match codec {
        SubtitleCodec::Srt => {
            let raw = String::from_utf8_lossy(data);
            let cue = packet_cue(pts, duration, srt::clean_srt_text(&raw))?;
            Some(srt::styled_srt_text(&raw).into_cue(cue.start_secs, cue.end_secs, cue.text))
        }
        SubtitleCodec::WebVtt => {
            // MP4 `wvtt` samples are boxes; Matroska blocks are the bare cue text.
            let (text, settings) = match wvtt_payloads(data) {
                Some((payloads, settings)) => (payloads.join("\n"), settings),
                None => (String::from_utf8_lossy(data).into_owned(), None),
            };
            let text = normalize_newlines(&text);
            let cue = packet_cue(pts, duration, vtt::clean_vtt_text(&text))?;
            let styled = vtt::styled_vtt_text(&text, settings.as_deref().unwrap_or(""));
            Some(styled.into_cue(cue.start_secs, cue.end_secs, cue.text))
        }
        SubtitleCodec::Ass => ass::parse_mkv_ass_packet_styled(data, pts, duration, ass_styles),
        SubtitleCodec::Tx3g => parse_tx3g_packet(data, pts, duration).map(StyledCue::plain),
        SubtitleCodec::Pgs | SubtitleCodec::VobSub | SubtitleCodec::Unknown(_) => None,
    }
}

/// Parses a whole subtitle file already decoded to text. The format is
/// detected from the content (`WEBVTT` header, ASS `[Script Info]`/`[Events]`
/// sections), then from `extension` (`ass`/`ssa`), and defaults to SubRip.
pub fn parse_subtitle_text(text: &str, extension: Option<&str>) -> Result<Vec<SubtitleCue>> {
    Ok(parse_subtitle_text_styled(text, extension)?
        .into_iter()
        .map(|c| c.cue)
        .collect())
}

/// [`parse_subtitle_text`] keeping inline styling.
pub fn parse_subtitle_text_styled(text: &str, extension: Option<&str>) -> Result<Vec<StyledCue>> {
    let body = text.trim_start_matches('\u{feff}').trim_start();
    if body.starts_with("WEBVTT") {
        return vtt::parse_vtt_styled(text);
    }
    if ttml::is_ttml(body) {
        return Ok(vtt::styled(ttml::read_cues(body)?, &[]));
    }
    let looks_like_ass = body.lines().any(|line| {
        let line = line.trim();
        line.eq_ignore_ascii_case("[script info]") || line.eq_ignore_ascii_case("[events]")
    });
    let ext_is_ass =
        extension.is_some_and(|e| e.eq_ignore_ascii_case("ass") || e.eq_ignore_ascii_case("ssa"));
    if looks_like_ass || ext_is_ass {
        ass::parse_ass_file_styled(text)
    } else {
        srt::parse_srt_styled(text)
    }
}

/// The largest subtitle file read into memory (a Blu-ray `.sup` of a long
/// film is a few hundred MB at most).
const MAX_FILE_BYTES: u64 = 256 << 20;

/// Reads a subtitle file, refusing one larger than [`MAX_FILE_BYTES`]
/// (a wrong file picked as a subtitle must not fill the memory).
fn read_capped(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    // One byte past the cap tells a file at the cap from a longer one.
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(PlayerError::Subtitle("subtitle file is too large".into()));
    }
    Ok(bytes)
}

/// The existing file next to `path` with extension `ext` (any case).
fn sibling(path: &Path, ext: &str) -> Option<std::path::PathBuf> {
    [ext.to_ascii_lowercase(), ext.to_ascii_uppercase()]
        .into_iter()
        .map(|e| path.with_extension(e))
        .find(|p| p.is_file())
}

/// Decodes subtitle file bytes: UTF-8 (with or without BOM), UTF-16 (with
/// a BOM, or recognised by its zero bytes) and otherwise the legacy
/// encoding the letters point to (Windows code pages, Shift JIS, EUC-KR,
/// GBK, Big5), Windows-1252 when none stands out (common for older SRT
/// files).
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    // Zero bytes are valid UTF-8, so UTF-16 without a mark is looked for first.
    if let Some(little_endian) = charset::utf16_without_bom(bytes) {
        return if little_endian {
            decode_utf16(bytes, u16::from_le_bytes)
        } else {
            decode_utf16(bytes, u16::from_be_bytes)
        };
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    if let Some(text) = charset::damaged_utf8(bytes) {
        return text;
    }
    if let Some(encoding) = charset::legacy_encoding(bytes) {
        return encoding.decode_without_bom_handling(bytes).0.into_owned();
    }
    bytes.iter().map(|&b| windows_1252(b)).collect()
}

/// Timeline of subtitle cues for the selected track.
///
/// Cues come from a whole file ([`SubtitleEngine::load_file`]) or are
/// streamed from demuxed packets ([`SubtitleEngine::push_packet`]); they are
/// kept sorted by start time. PGS packets feed a bitmap timeline instead
/// ([`SubtitleEngine::active_bitmap_at`]). For streamed tracks call
/// [`SubtitleEngine::clear`] on seek or track switch.
#[derive(Debug, Clone)]
pub struct SubtitleEngine {
    cues: Vec<SubtitleCue>,
    /// Styling of `cues[i]`, same order and length.
    styles: Vec<CueStyle>,
    delay_secs: f64,
    enabled: bool,
    /// `prefix_max_end[i]` is the latest end among the ordinary cues
    /// `0..=i` (a long cue counts only its start), so the first index whose
    /// value exceeds `t` bounds how far back a lookup scans, in `O(log n)`.
    prefix_max_end: Vec<f64>,
    /// Indices (ascending) of the cues longer than [`LONG_CUE_SECS`], such
    /// as a whole-episode watermark: checked directly so they cannot drag
    /// every lookup back to the start of the track.
    long_cues: Vec<usize>,
    pgs: pgs::PgsDecoder,
    /// Bitmap timeline of an external `.sup` file, when one was loaded.
    sup: Option<pgs::SupTimeline>,
    /// Streamed DVD VobSub (`S_VOBSUB`) bitmap timeline.
    vobsub: vobsub::VobSubDecoder,
    /// Bitmap timeline of an external `.idx` + `.sub` pair, when loaded.
    vobsub_file: Option<vobsub::VobSubFile>,
    /// `[V4+ Styles]` of the streamed ASS track, from its codec private data.
    ass_styles: Option<ass::AssStyles>,
    /// Show only the pictures flagged forced (PGS, VobSub).
    forced_only: bool,
    /// Where the film is, once it is said ([`Self::trim_bitmap_cache`]): the
    /// pictures of a track read as it plays are made shortly before they are
    /// due, for they take a hundred times the room of their packets.
    now: Option<f64>,
    /// Their packets until then.
    ahead: VecDeque<(SubtitleCodec, Packet)>,
}

/// Pictures are made no earlier than this before their time (seconds).
const MADE_AHEAD_SECS: f64 = 2.0;
/// And kept for so long once they are over.
const KEPT_SECS: f64 = 2.0;

#[derive(Debug, Clone, PartialEq, Default)]
struct CueStyle {
    /// Empty for unstyled cues.
    spans: Vec<SubtitleSpan>,
    align: SubtitleAlign,
    placement: SubtitlePlacement,
}

impl Default for SubtitleEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SubtitleEngine {
    /// An empty, enabled timeline with no delay.
    pub fn new() -> Self {
        Self {
            cues: Vec::new(),
            styles: Vec::new(),
            delay_secs: 0.0,
            enabled: true,
            prefix_max_end: Vec::new(),
            long_cues: Vec::new(),
            pgs: pgs::PgsDecoder::new(),
            sup: None,
            vobsub: vobsub::VobSubDecoder::new(),
            vobsub_file: None,
            ass_styles: None,
            forced_only: false,
            now: None,
            ahead: VecDeque::new(),
        }
    }

    /// A timeline holding `cues` (any order; duplicates and cues with
    /// non-finite times are dropped).
    pub fn from_cues(cues: Vec<SubtitleCue>) -> Self {
        Self::from_styled_cues(cues.into_iter().map(StyledCue::plain).collect())
    }

    /// [`SubtitleEngine::from_cues`] for styled cues.
    pub fn from_styled_cues(cues: Vec<StyledCue>) -> Self {
        let mut engine = Self::new();
        let mut cues: Vec<StyledCue> = cues
            .into_iter()
            .filter(|c| c.cue.start_secs.is_finite() && c.cue.end_secs.is_finite())
            .collect();
        cues.sort_by(|a, b| a.cue.start_secs.total_cmp(&b.cue.start_secs));
        cues.dedup_by(|b, a| same_cue(&a.cue, &b.cue));
        (engine.cues, engine.styles) = cues
            .into_iter()
            .map(|c| {
                let style = CueStyle {
                    spans: c.spans,
                    align: c.align,
                    placement: c.placement,
                };
                (c.cue, style)
            })
            .unzip();
        engine.rebuild_index();
        engine
    }

    /// Recompute `prefix_max_end` and `long_cues` from `cues`.
    fn rebuild_index(&mut self) {
        self.prefix_max_end.clear();
        self.long_cues.clear();
        let mut max_end = f64::NEG_INFINITY;
        for (i, cue) in self.cues.iter().enumerate() {
            max_end = max_end.max(indexed_end(cue));
            self.prefix_max_end.push(max_end);
            if is_long(cue) {
                self.long_cues.push(i);
            }
        }
    }

    /// Loads an external `.srt`, `.vtt`, `.ass`/`.ssa`, Blu-ray `.sup` or
    /// DVD VobSub `.idx` (with its sibling `.sub`) file (detected by
    /// content, then extension; a binary VobSub `.sub` finds its `.idx`).
    /// Bitmap files feed the bitmap timeline
    /// ([`SubtitleEngine::active_bitmap_at`]) and hold no text cues. Fails
    /// if the file cannot be read or holds no cues or pictures.
    pub fn load_file(path: &Path) -> Result<Self> {
        let extension = path.extension().and_then(|e| e.to_str());
        let with_path = |e: PlayerError| match e {
            PlayerError::Subtitle(msg) => {
                PlayerError::Subtitle(format!("{msg} in {}", path.display()))
            }
            other => other,
        };
        if extension.is_some_and(|e| e.eq_ignore_ascii_case("idx")) {
            return Self::load_vobsub(path).map_err(with_path);
        }
        let bytes = read_capped(path)?;
        if extension.is_some_and(|e| e.eq_ignore_ascii_case("sub"))
            && vobsub::looks_like_sub(&bytes)
        {
            if let Some(idx) = sibling(path, "idx") {
                let idx_text = decode_text(&read_capped(&idx)?);
                return Self::from_vobsub(&idx_text, bytes).map_err(with_path);
            }
        }
        Self::from_file_bytes(bytes, extension).map_err(with_path)
    }

    /// Loads an `.idx` file and the `.sub` next to it.
    fn load_vobsub(idx_path: &Path) -> Result<Self> {
        let idx_text = decode_text(&read_capped(idx_path)?);
        let sub_path = sibling(idx_path, "sub").ok_or_else(|| {
            PlayerError::Subtitle("VobSub .sub file not found next to the .idx".into())
        })?;
        Self::from_vobsub(&idx_text, read_capped(&sub_path)?)
    }

    /// A bitmap timeline from VobSub `.idx` text and `.sub` contents.
    pub fn from_vobsub(idx_text: &str, sub: Vec<u8>) -> Result<Self> {
        let file = vobsub::VobSubFile::parse(idx_text, sub)
            .ok_or_else(|| PlayerError::Subtitle("no VobSub subtitles found".into()))?;
        let mut engine = Self::new();
        engine.vobsub_file = Some(file);
        Ok(engine)
    }

    /// [`SubtitleEngine::load_file`] for file contents already in memory;
    /// `extension` is the file's (without the dot), if known.
    pub fn from_file_bytes(bytes: Vec<u8>, extension: Option<&str>) -> Result<Self> {
        let ext_is_sup = extension.is_some_and(|e| e.eq_ignore_ascii_case("sup"));
        if ext_is_sup || pgs::looks_like_sup(&bytes) {
            let timeline = pgs::SupTimeline::parse(bytes)
                .ok_or_else(|| PlayerError::Subtitle("no PGS display sets found".into()))?;
            let mut engine = Self::new();
            engine.sup = Some(timeline);
            return Ok(engine);
        }
        let text = decode_text(&bytes);
        let cues = parse_subtitle_text_styled(&text, extension)?;
        if cues.is_empty() {
            return Err(PlayerError::Subtitle("no subtitle cues found".into()));
        }
        Ok(Self::from_styled_cues(cues))
    }

    /// Moves the lines of a file made for another copy of the film to where this one says them.
    /// (Of a file with pictures nothing is known; it stays as it is.)
    pub fn keep_pace(&mut self, pace: pace::Pace) {
        if pace == pace::Pace::default() {
            return;
        }
        for cue in &mut self.cues {
            cue.start_secs = pace.at(cue.start_secs);
            cue.end_secs = pace.at(cue.end_secs);
        }
        self.rebuild_index();
    }

    /// Whether this timeline shows pictures (an external `.sup` or
    /// `.idx`/`.sub` file) rather than text.
    pub fn is_bitmap_file(&self) -> bool {
        self.sup.is_some() || self.vobsub_file.is_some()
    }

    /// The `.idx`/`.sub` timeline, when a VobSub file was loaded.
    pub fn vobsub_file(&self) -> Option<&vobsub::VobSubFile> {
        self.vobsub_file.as_ref()
    }

    /// The `.sup` timeline, when a `.sup` file was loaded.
    pub fn sup(&self) -> Option<&pgs::SupTimeline> {
        self.sup.as_ref()
    }

    /// Drops decoded `.sup` bitmaps away from playback time `time_secs`
    /// (call now and then, e.g. per UI refresh; lookups decode on demand).
    pub fn trim_bitmap_cache(&mut self, time_secs: f64) {
        let now = time_secs - self.delay_secs;
        if let Some(sup) = &mut self.sup {
            sup.trim_cache(now);
        }
        if let Some(file) = &mut self.vobsub_file {
            file.trim_cache(now);
        }
        if now.is_finite() {
            self.now = Some(now);
            self.pgs.drop_before(now - KEPT_SECS);
            self.vobsub.drop_before(now - KEPT_SECS);
            self.make_pictures();
        }
    }

    /// Makes the pictures that are due soon, as far as there is room; what is
    /// due now in any case.
    fn make_pictures(&mut self) {
        while let Some((_, packet)) = self.ahead.front() {
            if let Some(now) = self.now {
                let room = self.pgs.held() + self.vobsub.held() < pgs::MAX_EVENT_BYTES / 2;
                let reach = if room { MADE_AHEAD_SECS } else { 0.0 };
                if packet.pts_secs > now + reach {
                    return;
                }
            }
            let Some((codec, packet)) = self.ahead.pop_front() else {
                return;
            };
            match codec {
                SubtitleCodec::Pgs => self.pgs.push_packet(&packet),
                _ => self.vobsub.push_packet(&packet),
            }
        }
    }

    /// Hands over the selected track's codec private data. For ASS/SSA it
    /// holds the `[V4+ Styles]` whose bold/italic/colour/alignment streamed
    /// events inherit; for VobSub the `.idx` header with the palette and
    /// canvas size. Other codecs ignore it.
    pub fn set_track_header(&mut self, codec: &SubtitleCodec, extra_data: &[u8]) {
        self.ass_styles = match codec {
            SubtitleCodec::Ass => Some(ass::parse_ass_styles(&decode_text(extra_data))),
            _ => None,
        };
        if *codec == SubtitleCodec::VobSub {
            self.vobsub
                .set_header(vobsub::parse_idx_header(&decode_text(extra_data)));
        }
    }

    /// Inserts a cue in start order (after cues with the same start). A cue
    /// equal to one already held, as happens when packets are re-read after
    /// a seek, is ignored, as are cues with non-finite times.
    pub fn push_cue(&mut self, cue: SubtitleCue) {
        self.push_styled_cue(StyledCue::plain(cue));
    }

    /// [`SubtitleEngine::push_cue`] for a styled cue.
    pub fn push_styled_cue(&mut self, styled: StyledCue) {
        let StyledCue {
            cue,
            spans,
            align,
            placement,
        } = styled;
        if !cue.start_secs.is_finite() || !cue.end_secs.is_finite() {
            return;
        }
        let near = self
            .cues
            .partition_point(|c| c.start_secs < cue.start_secs - DEDUP_EPSILON_SECS);
        let duplicate = self.cues[near..]
            .iter()
            .take_while(|c| c.start_secs <= cue.start_secs + DEDUP_EPSILON_SECS)
            .any(|c| same_cue(c, &cue));
        if duplicate {
            return;
        }
        let at = self
            .cues
            .partition_point(|c| c.start_secs <= cue.start_secs);
        // Keep the lookup index exact: shift the long-cue indices behind the
        // insertion, then raise the running maximum from `at` on (it stops
        // changing as soon as the old value already covers the new one).
        for i in self.long_cues.iter_mut().filter(|i| **i >= at) {
            *i += 1;
        }
        if is_long(&cue) {
            let pos = self.long_cues.partition_point(|&i| i < at);
            self.long_cues.insert(pos, at);
        }
        let before = at
            .checked_sub(1)
            .map_or(f64::NEG_INFINITY, |i| self.prefix_max_end[i]);
        let new_max = before.max(indexed_end(&cue));
        self.prefix_max_end.insert(at, new_max);
        for m in &mut self.prefix_max_end[at + 1..] {
            if *m >= new_max {
                break;
            }
            *m = new_max;
        }
        self.cues.insert(at, cue);
        self.styles.insert(
            at,
            CueStyle {
                spans,
                align,
                placement,
            },
        );
    }

    /// Decodes a demuxed subtitle packet and adds its cue, if any. PGS and
    /// VobSub packets feed the bitmap timeline.
    pub fn push_packet(&mut self, codec: &SubtitleCodec, packet: &Packet) {
        if matches!(codec, SubtitleCodec::Pgs | SubtitleCodec::VobSub) {
            self.ahead.push_back((codec.clone(), packet.clone()));
            return self.make_pictures();
        }
        if let Some(cue) = decode_packet_styled(codec, packet, self.ass_styles.as_ref()) {
            self.push_styled_cue(cue);
        }
    }

    /// Drops every cue and decoded bitmap (seek or track switch for streamed
    /// subtitles), including a loaded `.sup` or `.idx`/`.sub` timeline.
    /// Delay, the enabled flag and the track header are kept.
    pub fn clear(&mut self) {
        self.cues.clear();
        self.styles.clear();
        self.prefix_max_end.clear();
        self.long_cues.clear();
        self.pgs.reset();
        self.vobsub.reset();
        self.ahead.clear();
        self.now = None;
        self.sup = None;
        self.vobsub_file = None;
    }

    /// Shifts subtitles later by `delay_secs` (negative: earlier).
    /// Non-finite values are ignored.
    pub fn set_delay(&mut self, delay_secs: f64) {
        if delay_secs.is_finite() {
            self.delay_secs = delay_secs;
        }
    }

    pub fn delay_secs(&self) -> f64 {
        self.delay_secs
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The text on screen at playback time `time_secs`: every cue with
    /// `start <= time - delay < end`, in start order, joined with `\n`
    /// (identical texts, such as ASS layer copies, appear once). `None` when
    /// disabled or nothing is active.
    pub fn active_text_at(&self, time_secs: f64) -> Option<String> {
        self.text_of(&self.active_indices(time_secs))
    }

    /// [`SubtitleEngine::active_text_at`] with styling: the same text and
    /// its styled runs (cues joined by a line break). The alignment is the
    /// cues' common one; when they differ (a top sign over bottom dialogue)
    /// it is bottom if any cue is, so dialogue stays where viewers read it.
    /// [`SubtitleEngine::active_regions_at`] keeps them apart instead.
    pub fn active_styled_at(&self, time_secs: f64) -> Option<StyledSubtitle> {
        self.styled_of(&self.active_indices(time_secs))
    }

    /// The active cues grouped by alignment: one [`StyledSubtitle`] per
    /// screen region (top, middle, bottom, in that order), each holding its
    /// cues in start order. Empty when disabled or nothing is active.
    pub fn active_regions_at(&self, time_secs: f64) -> Vec<StyledSubtitle> {
        self.regions_of(&self.active_indices(time_secs))
    }

    /// [`active_text_at`](Self::active_text_at) and
    /// [`active_regions_at`](Self::active_regions_at) from a single scan of
    /// the timeline.
    pub fn active_all_at(&self, time_secs: f64) -> (Option<String>, Vec<StyledSubtitle>) {
        let active = self.active_indices(time_secs);
        let regions = self.regions_of(&active);
        let text = self.text_of(&active);
        (text.filter(|_| !regions.is_empty()), regions)
    }

    /// Whether something on screen at `then` is still there at `now`.
    pub fn stays(&self, then: f64, now: f64) -> bool {
        let before = self.active_indices(then);
        let picture = |t| self.active_bitmap_at(t).map(|b| b.id);
        self.active_indices(now).iter().any(|i| before.contains(i))
            || picture(then).is_some_and(|id| picture(now) == Some(id))
    }

    /// The first playback time after `time_secs` at which the text lookups
    /// can change (a cue starting or ending, delay included); `None` when
    /// disabled, `time_secs` is not finite, or nothing changes any more.
    /// Until the clock reaches it, the result of the last
    /// [`active_all_at`](Self::active_all_at) still holds, unless a cue was
    /// pushed, the timeline was cleared, or the delay or the enabled flag
    /// changed.
    pub fn next_change_after(&self, time_secs: f64) -> Option<f64> {
        if !self.enabled || !time_secs.is_finite() {
            return None;
        }
        let t = time_secs - self.delay_secs;
        let end = self.cues.partition_point(|c| c.start_secs <= t);
        let mut next = self.cues.get(end).map(|c| c.start_secs);
        for i in self.candidates(t, end) {
            let e = self.cues[i].end_secs;
            if e > t && next.is_none_or(|n| e < n) {
                next = Some(e);
            }
        }
        next.map(|n| n + self.delay_secs)
    }

    fn text_of(&self, active: &[usize]) -> Option<String> {
        (!active.is_empty()).then(|| {
            active
                .iter()
                .map(|&i| self.cues[i].text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
    }

    fn styled_of(&self, active: &[usize]) -> Option<StyledSubtitle> {
        let first = *active.first()?;
        let mut align = self.styles[first].align;
        let mut placement = self.styles[first].placement;
        let mixed = active.iter().any(|&i| self.styles[i].align != align);
        if mixed {
            if let Some(&bottom) = active
                .iter()
                .find(|&&i| self.styles[i].align == SubtitleAlign::Bottom)
            {
                align = SubtitleAlign::Bottom;
                placement = self.styles[bottom].placement;
            }
        }
        Some(self.merge_styled(active, align, placement))
    }

    /// The active cues grouped by region: the three vertical bands in order
    /// (top, middle, bottom); inside a band the cues sharing an anchor and
    /// no explicit position form one block (by anchor), and what has an
    /// explicit position is a block of its own, after them, unless it is a
    /// piece of a line (see [`Self::rows_of`]).
    fn regions_of(&self, active: &[usize]) -> Vec<StyledSubtitle> {
        let mut out = Vec::new();
        for align in [
            SubtitleAlign::Top,
            SubtitleAlign::Middle,
            SubtitleAlign::Bottom,
        ] {
            let band: Vec<usize> = active
                .iter()
                .copied()
                .filter(|&i| self.styles[i].align == align)
                .collect();
            let mut anchors: Vec<u8> = band
                .iter()
                .filter(|&&i| self.styles[i].placement.position.is_none())
                .map(|&i| self.styles[i].placement.anchor)
                .collect();
            anchors.sort_unstable();
            anchors.dedup();
            for anchor in anchors {
                let group: Vec<usize> = band
                    .iter()
                    .copied()
                    .filter(|&i| {
                        let p = &self.styles[i].placement;
                        p.position.is_none() && p.anchor == anchor
                    })
                    .collect();
                out.push(self.merge_styled(&group, align, self.styles[group[0]].placement));
            }
            let placed =
                (band.iter().copied()).filter(|&i| self.styles[i].placement.position.is_some());
            out.extend(self.rows_of(placed.collect()));
        }
        out
    }

    /// Texts with a place of their own. A song is often laid out syllable by
    /// syllable, to be sung along to: the pieces of one row, of one size and
    /// no further apart than their letters make them, are one line again.
    fn rows_of(&self, mut placed: Vec<usize>) -> Vec<StyledSubtitle> {
        let at = |i: usize| self.styles[i].placement.position.unwrap_or_default();
        let size = |i: usize| self.styles[i].placement.size.unwrap_or(0.05);
        // About as wide as the picture's height times this: a letter is half as wide as high, and
        // a picture 16 wide where it is 9 high.
        let wide = |i: usize| {
            let letters = self.cues[i].text.chars().count().max(1);
            letters as f32 * size(i) * 0.5 * 9.0 / 16.0
        };
        placed.sort_by(|&a, &b| {
            let ([ax, ay], [bx, by]) = (at(a), at(b));
            ay.total_cmp(&by).then(ax.total_cmp(&bx))
        });
        let mut rows: Vec<Vec<usize>> = Vec::new();
        for i in placed {
            let style = &self.styles[i];
            let col = style.placement.horizontal();
            // How far a piece stands from the one before it in its row, if they had no space
            // between them, and how far they do.
            let gap = |last: usize| {
                let expected = match col {
                    0 => wide(last),
                    1 => (wide(last) + wide(i)) / 2.0,
                    _ => wide(i),
                };
                (at(i)[0] - at(last)[0], expected)
            };
            let row = rows.iter_mut().find(|row| {
                let Some(&last) = row.last() else {
                    return false;
                };
                let (dx, expected) = gap(last);
                self.styles[last].placement.anchor == style.placement.anchor
                    && (at(i)[1] - at(last)[1]).abs() < 0.25 * size(i)
                    && (size(last) / size(i) - 1.0).abs() < 0.1
                    && dx >= 0.0
                    && dx < 1.8 * expected + 0.01
                    && ![last, i].iter().any(|&i| self.cues[i].text.contains('\n'))
            });
            match row {
                Some(row) => row.push(i),
                None => rows.push(vec![i]),
            }
        }
        rows.retain(|row| {
            // What is left of a font cut to the letters of a sign says nothing by itself.
            let text = &self.cues[row[0]].text;
            row.len() > 1
                || text.len() > 1
                || !text.contains(|c: char| c.is_ascii_lowercase() && c != 'a')
        });
        let join = |row: Vec<usize>| {
            let (first, last) = (row[0], row[row.len() - 1]);
            let mut line = self.merge_styled(
                &row[..1],
                self.styles[first].align,
                self.styles[first].placement,
            );
            for pair in row.windows(2) {
                let (before, i) = (pair[0], pair[1]);
                let expected = match line.placement.horizontal() {
                    0 => wide(before),
                    1 => (wide(before) + wide(i)) / 2.0,
                    _ => wide(i),
                };
                let apart = at(i)[0] - at(before)[0] > 1.35 * expected;
                let piece = self.merge_styled(&[i], line.align, line.placement);
                if apart && !line.text.ends_with(' ') && !piece.text.starts_with(' ') {
                    line.text.push(' ');
                    if let Some(span) = line.spans.last_mut() {
                        span.text.push(' ');
                    }
                }
                line.text.push_str(&piece.text);
                line.spans.extend(piece.spans);
            }
            let [x, y] = at(first);
            let x = match line.placement.horizontal() {
                0 => x,
                1 => (x - wide(first) / 2.0 + at(last)[0] + wide(last) / 2.0) / 2.0,
                _ => at(last)[0],
            };
            line.placement.position = Some([x, y]);
            line
        };
        rows.into_iter().map(join).collect()
    }

    /// Joins the cues at `indices` into one styled subtitle.
    fn merge_styled(
        &self,
        indices: &[usize],
        align: SubtitleAlign,
        placement: SubtitlePlacement,
    ) -> StyledSubtitle {
        let mut text = String::new();
        let mut spans: Vec<SubtitleSpan> = Vec::new();
        for &i in indices {
            let style = &self.styles[i];
            let cue_spans = if style.spans.is_empty() {
                vec![SubtitleSpan {
                    text: self.cues[i].text.clone(),
                    ..SubtitleSpan::default()
                }]
            } else {
                style.spans.clone()
            };
            if !text.is_empty() {
                text.push('\n');
                if let Some(last) = spans.last_mut() {
                    last.text.push('\n');
                }
            }
            text.push_str(&self.cues[i].text);
            for span in cue_spans {
                match spans.last_mut() {
                    Some(last) if span_style(last) == span_style(&span) => {
                        last.text.push_str(&span.text)
                    }
                    _ => spans.push(span),
                }
            }
        }
        StyledSubtitle {
            text,
            spans,
            align,
            placement,
        }
    }

    /// The bitmap on screen at playback time `time_secs`, from streamed
    /// PGS or VobSub packets, or a loaded `.sup` or `.idx`/`.sub` file
    /// (delay and the enabled flag apply as for text). `None` when disabled
    /// or nothing is shown.
    pub fn active_bitmap_at(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        if !self.enabled || !time_secs.is_finite() {
            return None;
        }
        let t = time_secs - self.delay_secs;
        let found = if let Some(sup) = &self.sup {
            sup.active_at(t)
        } else if let Some(file) = &self.vobsub_file {
            file.active_at(t)
        } else {
            self.pgs.active_at(t).or_else(|| self.vobsub.active_at(t))
        };
        found.filter(|b| !self.forced_only || b.forced)
    }

    /// [`SubtitleEngine::active_bitmap_at`] as a shared handle: the caller
    /// keeps the picture with an `Arc` clone instead of copying its RGBA
    /// bytes.
    pub fn active_bitmap_arc_at(&self, time_secs: f64) -> Option<std::sync::Arc<SubtitleBitmap>> {
        if !self.enabled || !time_secs.is_finite() {
            return None;
        }
        let t = time_secs - self.delay_secs;
        let found = if let Some(sup) = &self.sup {
            sup.active_bitmap_arc_at(t)
        } else if let Some(file) = &self.vobsub_file {
            file.active_bitmap_arc_at(t)
        } else {
            self.pgs
                .active_bitmap_arc_at(t)
                .or_else(|| self.vobsub.active_bitmap_arc_at(t))
        };
        found.filter(|b| !self.forced_only || b.forced)
    }

    /// Shows only the picture subtitles flagged forced (foreign-language
    /// dialogue and signs), as DVD and Blu-ray players do with subtitles
    /// off. Text subtitles carry no such flag and are unaffected.
    pub fn set_forced_only(&mut self, forced_only: bool) {
        self.forced_only = forced_only;
    }

    /// Whether only forced picture subtitles are shown.
    pub fn forced_only(&self) -> bool {
        self.forced_only
    }

    /// The PGS decoder holding the bitmap timeline.
    pub fn pgs(&self) -> &pgs::PgsDecoder {
        &self.pgs
    }

    /// The streamed VobSub decoder holding its bitmap timeline.
    pub fn vobsub(&self) -> &vobsub::VobSubDecoder {
        &self.vobsub
    }

    /// Indices (ascending, text duplicates included) of the cues active at
    /// `t` (after delay); `end` is `partition_point(start <= t)`.
    fn candidates(&self, t: f64, end: usize) -> Vec<usize> {
        // Every ordinary cue before `begin` ended by `t` (the running maximum
        // end is still `<= t` there).
        let begin = self.prefix_max_end[..end].partition_point(|&m| m <= t);
        let mut out: Vec<usize> = (begin..end)
            .filter(|&i| t < self.cues[i].end_secs && !self.long_cues.contains(&i))
            .collect();
        // Long cues (a watermark) are checked on their own.
        let long_end = self.long_cues.partition_point(|&i| i < end);
        let before = out.len();
        out.extend(
            self.long_cues[..long_end]
                .iter()
                .copied()
                .filter(|&i| t < self.cues[i].end_secs),
        );
        if out.len() != before {
            out.sort_unstable();
        }
        out
    }

    /// Indices of cues active at `time_secs` (after delay), in start order,
    /// identical texts once.
    fn active_indices(&self, time_secs: f64) -> Vec<usize> {
        if !self.enabled || !time_secs.is_finite() {
            return Vec::new();
        }
        let t = time_secs - self.delay_secs;
        let end = self.cues.partition_point(|c| c.start_secs <= t);
        // (A shadow is laid a little beside its text; the same syllable elsewhere is another.)
        let place = |i: usize| self.styles[i].placement.position;
        let same_place = |i: usize, j: usize| match (place(i), place(j)) {
            (Some([ax, ay]), Some([bx, by])) => (ax - bx).abs() < 0.01 && (ay - by).abs() < 0.015,
            _ => true,
        };
        let mut out: Vec<usize> = Vec::new();
        for i in self.candidates(t, end) {
            let cue = &self.cues[i];
            if !(out.iter()).any(|&j| self.cues[j].text == cue.text && same_place(i, j)) {
                out.push(i);
            }
        }
        out
    }

    pub fn cue_count(&self) -> usize {
        self.cues.len()
    }

    /// Every cue, sorted by start time.
    pub fn cues(&self) -> &[SubtitleCue] {
        &self.cues
    }
}

/// Cues longer than this (a whole-episode watermark) are kept out of the
/// running-maximum lookup index.
const LONG_CUE_SECS: f64 = 120.0;

fn is_long(cue: &SubtitleCue) -> bool {
    cue.end_secs - cue.start_secs > LONG_CUE_SECS
}

/// What a cue adds to `prefix_max_end`: its end, or only its start when it
/// is long (those are checked on their own).
fn indexed_end(cue: &SubtitleCue) -> f64 {
    if is_long(cue) {
        cue.start_secs
    } else {
        cue.end_secs
    }
}

fn same_cue(a: &SubtitleCue, b: &SubtitleCue) -> bool {
    (a.start_secs - b.start_secs).abs() <= DEDUP_EPSILON_SECS
        && (a.end_secs - b.end_secs).abs() <= DEDUP_EPSILON_SECS
        && a.text == b.text
}

/// A cue for a packet at `pts_secs`; a missing or invalid duration becomes
/// [`DEFAULT_PACKET_CUE_SECS`]. `None` for empty text or a non-finite pts.
pub(crate) fn packet_cue(pts_secs: f64, duration_secs: f64, text: String) -> Option<SubtitleCue> {
    if !pts_secs.is_finite() || text.is_empty() {
        return None;
    }
    let duration = if duration_secs.is_finite() && duration_secs > 0.0 {
        duration_secs
    } else {
        DEFAULT_PACKET_CUE_SECS
    };
    Some(SubtitleCue {
        start_secs: pts_secs,
        end_secs: pts_secs + duration,
        text,
    })
}

/// A WebVTT cue in the form MP4 gives it, which [`wvtt_payloads`] reads: its
/// settings (its place on the screen) go along with the text.
pub(crate) fn wvtt_cue(settings: &[u8], text: &[u8]) -> Vec<u8> {
    let boxed = |kind: &[u8; 4], body: &[u8]| {
        let size = (body.len() as u32 + 8).to_be_bytes();
        [&size, &kind[..], body].concat()
    };
    let cue = [boxed(b"sttg", settings), boxed(b"payl", text)].concat();
    boxed(b"vttc", &cue)
}

/// Text payloads of an MP4 `wvtt` sample (`vttc` boxes holding `payl`;
/// `vtte` is an empty gap) and the first cue's settings (`sttg`). `None`
/// when `data` is not box-structured.
fn wvtt_payloads(data: &[u8]) -> Option<(Vec<String>, Option<String>)> {
    let boxes = mp4_boxes(data)?;
    if boxes.is_empty()
        || boxes
            .iter()
            .any(|(kind, _)| !matches!(*kind, b"vttc" | b"vtte" | b"vtta"))
    {
        return None;
    }
    let mut payloads = Vec::new();
    let mut settings = None;
    for (kind, body) in boxes {
        if kind != b"vttc" {
            continue;
        }
        for (child, payload) in mp4_boxes(body)? {
            if child == b"payl" {
                payloads.push(String::from_utf8_lossy(payload).into_owned());
            } else if child == b"sttg" && settings.is_none() {
                settings = Some(String::from_utf8_lossy(payload).into_owned());
            }
        }
    }
    Some((payloads, settings))
}

/// Splits `data` into `(type, body)` boxes; `None` if it is not exactly a
/// sequence of well-formed 32-bit-size boxes.
fn mp4_boxes(data: &[u8]) -> Option<Vec<(&[u8; 4], &[u8])>> {
    let mut boxes = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let size = u32::from_be_bytes(data.get(pos..pos + 4)?.try_into().ok()?) as usize;
        let kind: &[u8; 4] = data.get(pos + 4..pos + 8)?.try_into().ok()?;
        if size < 8 {
            return None;
        }
        let end = pos.checked_add(size)?;
        boxes.push((kind, data.get(pos + 8..end)?));
        pos = end;
    }
    Some(boxes)
}

/// Removes a leading BOM and turns `\r\n` / `\r` into `\n`. Text that needs
/// neither (almost every file) is borrowed, not copied, so normalising twice
/// costs one scan.
pub(crate) fn normalize_newlines(input: &str) -> std::borrow::Cow<'_, str> {
    let input = input.trim_start_matches('\u{feff}');
    if !input.as_bytes().contains(&b'\r') {
        return std::borrow::Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(i) = rest.find('\r') {
        out.push_str(&rest[..i]);
        // `\r\n` is one line break, and so is what a file saved several times
        // makes of it (`\r\r\n`).
        let after = rest[i..].trim_start_matches('\r');
        let returns = rest.len() - i - after.len();
        rest = after.strip_prefix('\n').unwrap_or(after);
        let lines = if rest.len() < after.len() { 1 } else { returns };
        out.extend(std::iter::repeat_n('\n', lines));
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// Seconds from `HH:MM:SS.fff`, `MM:SS.fff` (any number of hour digits,
/// `.` or `,` before the fraction, fraction of any length).
pub(crate) fn parse_timestamp(s: &str) -> Option<f64> {
    let mut parts = s.trim().split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (hours, minutes, seconds) = match third {
        None => (0, digits(first)?, second),
        Some(sec) => (digits(first)?, digits(second)?, sec),
    };
    let (whole, fraction) = match seconds.find(['.', ',']) {
        Some(i) => (&seconds[..i], &seconds[i + 1..]),
        None => (seconds, ""),
    };
    let whole = digits(whole)?;
    let fraction = if fraction.is_empty() {
        0.0
    } else {
        fraction_value(fraction)?
    };
    // Absurd inputs wrap (as they did in release builds) instead of
    // panicking in debug ones.
    let secs = hours
        .wrapping_mul(3600)
        .wrapping_add(minutes.wrapping_mul(60))
        .wrapping_add(whole);
    Some(secs as f64 + fraction)
}

/// The value of `0.<digits>`: correctly rounded, like parsing the string.
fn fraction_value(fraction: &str) -> Option<f64> {
    // Validates the digits (and, like the integer parse it replaced, rejects
    // fractions that overflow a `u64`).
    let int = digits(fraction)?;
    const POW10: [f64; 16] = [
        1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    let n = fraction.len();
    if n < POW10.len() {
        // Both operands are exact in an f64, so the quotient is the
        // correctly rounded value of the decimal fraction.
        Some(int as f64 / POW10[n])
    } else {
        format!("0.{fraction}").parse::<f64>().ok()
    }
}

/// A non-empty run of ASCII digits as a `u64` (`None` on overflow).
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(value)
}

/// Start and end of a `start --> end [settings]` line.
pub(crate) fn parse_timing_line(line: &str) -> Option<(f64, f64)> {
    let (left, right) = line.split_once("-->")?;
    let start = parse_timestamp(left)?;
    let end = parse_timestamp(right.split_whitespace().next()?)?;
    Some((start, end))
}

/// Removes `<tag ...>` / `</tag>` markup. A `<` counts as a tag only when a
/// letter or `/` (or, with `allow_digit`, a digit, for WebVTT timestamps)
/// follows and a `>` closes it on the same line, so `a < b` survives.
pub(crate) fn strip_tags(s: &str, allow_digit: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let opens_tag = after.chars().next().is_some_and(|c| {
            c.is_ascii_alphabetic() || c == '/' || (allow_digit && c.is_ascii_digit())
        });
        if opens_tag {
            if let Some(close) = after.find(['>', '<', '\n']) {
                if after[close..].starts_with('>') {
                    rest = &after[close + 1..];
                    continue;
                }
            }
        }
        out.push('<');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Decodes the HTML/WebVTT character references subtitles use.
pub(crate) fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let decoded = after
            .find(';')
            .filter(|&end| end <= 10)
            .and_then(|end| entity(&after[..end]).map(|c| (c, end)));
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        "lrm" => Some('\u{200e}'),
        "rlm" => Some('\u{200f}'),
        "hellip" => Some('\u{2026}'),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201c}'),
        "rdquo" => Some('\u{201d}'),
        "copy" => Some('\u{a9}'),
        "reg" => Some('\u{ae}'),
        "trade" => Some('\u{2122}'),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Trims every line and drops empty ones.
pub(crate) fn tidy_lines(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.chunks_exact(2).map(|pair| unit([pair[0], pair[1]]));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}',
        '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}',
        '\u{178}',
    ];
    match byte {
        0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackKind;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    fn cue(start: f64, end: f64, text: &str) -> SubtitleCue {
        SubtitleCue {
            start_secs: start,
            end_secs: end,
            text: text.into(),
        }
    }

    fn packet(pts: f64, duration: f64, data: &[u8]) -> Packet {
        Packet {
            track_id: 3,
            kind: TrackKind::Subtitle,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: duration,
            is_keyframe: true,
            data: data.to_vec(),
        }
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    /// A file in an isolated temp directory, removed on drop.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let dir = std::env::temp_dir().join(format!("veylo-subs-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }

    #[test]
    fn timestamps() {
        assert!(approx(parse_timestamp("00:01:23,456").unwrap(), 83.456));
        assert!(approx(parse_timestamp("00:01:23.456").unwrap(), 83.456));
        assert!(approx(parse_timestamp("01:23.456").unwrap(), 83.456));
        assert!(approx(parse_timestamp("0:00:01.50").unwrap(), 1.5));
        assert!(approx(parse_timestamp(" 1:00:00 ").unwrap(), 3600.0));
        for bad in [
            "",
            "12",
            "aa:bb.ccc",
            "1:2:3:4",
            "-0:01.000",
            "00:01.4e2",
            "00:01:+1.000",
        ] {
            assert!(parse_timestamp(bad).is_none(), "{bad}");
        }
    }

    /// Tiny deterministic generator for differential tests.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The `parse_timestamp` this one replaced (allocating).
    fn reference_parse_timestamp(s: &str) -> Option<f64> {
        fn ref_digits(s: &str) -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse().ok()
        }
        let parts: Vec<&str> = s.trim().split(':').collect();
        let (hours, minutes, seconds) = match parts.as_slice() {
            [m, s] => (0, ref_digits(m)?, *s),
            [h, m, s] => (ref_digits(h)?, ref_digits(m)?, *s),
            _ => return None,
        };
        let (whole, fraction) = match seconds.find(['.', ',']) {
            Some(i) => (&seconds[..i], &seconds[i + 1..]),
            None => (seconds, ""),
        };
        let whole = ref_digits(whole)?;
        let fraction = if fraction.is_empty() {
            0.0
        } else {
            ref_digits(fraction)?;
            format!("0.{fraction}").parse::<f64>().ok()?
        };
        let secs = hours
            .wrapping_mul(3600u64)
            .wrapping_add(minutes.wrapping_mul(60))
            .wrapping_add(whole);
        Some(secs as f64 + fraction)
    }

    #[test]
    fn timestamp_parser_matches_the_allocating_original_bit_for_bit() {
        let mut rng = Lcg(0x7357);
        let pieces = [
            "0",
            "00",
            "1",
            "59",
            "07",
            "123",
            "1:",
            ":",
            "::",
            ".",
            ",",
            ".5",
            ",250",
            ".999",
            "0001",
            " ",
            "-",
            "+",
            "x",
            "99999999999999999999",
            "18446744073709551615",
            "123456789012345678",
            "3600",
        ];
        let mut checked = 0;
        for _ in 0..200_000 {
            let n = 1 + rng.below(7);
            let mut s = String::new();
            for _ in 0..n {
                s.push_str(pieces[rng.below(pieces.len() as u64) as usize]);
            }
            let (a, b) = (parse_timestamp(&s), reference_parse_timestamp(&s));
            assert_eq!(a.map(f64::to_bits), b.map(f64::to_bits), "{s:?}");
            checked += usize::from(a.is_some());
        }
        assert!(checked > 1000, "too few valid samples: {checked}");
        // Realistic stamps: every centisecond / millisecond fraction.
        for ms in 0..10_000u32 {
            for s in [
                format!("00:00:01,{:03}", ms % 1000),
                format!("1:23:45.{:02}", ms % 100),
                format!("12:{:02}.{:01}", ms % 60, ms % 10),
                format!("0:00:00.{:016}", u64::from(ms) * 7919),
            ] {
                assert_eq!(
                    parse_timestamp(&s).map(f64::to_bits),
                    reference_parse_timestamp(&s).map(f64::to_bits),
                    "{s}"
                );
            }
        }
    }

    #[test]
    fn newline_normalisation_matches_replace_chain() {
        let mut rng = Lcg(99);
        let pieces = ["a", "\r", "\n", "\r\n", "\u{feff}", " ", "é", "\r\r\n"];
        for _ in 0..20_000 {
            let mut s = String::new();
            for _ in 0..rng.below(10) {
                s.push_str(pieces[rng.below(pieces.len() as u64) as usize]);
            }
            let mut want = s.trim_start_matches('\u{feff}').to_owned();
            while want.contains("\r\r\n") {
                want = want.replace("\r\r\n", "\r\n");
            }
            let want = want.replace("\r\n", "\n").replace('\r', "\n");
            assert_eq!(normalize_newlines(&s), want, "{s:?}");
        }
        // Text that needs nothing is borrowed.
        assert!(matches!(
            normalize_newlines("plain\ntext"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    /// The `tidy_spans` this one replaced.
    fn reference_tidy_spans(spans: Vec<SubtitleSpan>) -> Vec<SubtitleSpan> {
        let mut lines: Vec<Vec<SubtitleSpan>> = vec![Vec::new()];
        for span in spans {
            for (i, piece) in span.text.split('\n').enumerate() {
                if i > 0 {
                    lines.push(Vec::new());
                }
                if !piece.is_empty() {
                    if let Some(line) = lines.last_mut() {
                        line.push(SubtitleSpan {
                            text: piece.to_owned(),
                            ..span.clone()
                        });
                    }
                }
            }
        }
        let mut out: Vec<SubtitleSpan> = Vec::new();
        for mut line in lines {
            while let Some(first) = line.first_mut() {
                let trimmed = first.text.trim_start();
                if trimmed.is_empty() {
                    line.remove(0);
                } else {
                    first.text = trimmed.to_owned();
                    break;
                }
            }
            while let Some(last) = line.last_mut() {
                let trimmed = last.text.trim_end();
                if trimmed.is_empty() {
                    line.pop();
                } else {
                    last.text = trimmed.to_owned();
                    break;
                }
            }
            if line.is_empty() {
                continue;
            }
            if let Some(prev) = out.last_mut() {
                prev.text.push('\n');
            }
            for seg in line {
                match out.last_mut() {
                    Some(prev) if span_style(prev) == span_style(&seg) => {
                        prev.text.push_str(&seg.text)
                    }
                    _ => out.push(seg),
                }
            }
        }
        out
    }

    #[test]
    fn tidy_spans_matches_the_original_and_tidy_lines() {
        let mut rng = Lcg(2024);
        let texts = [
            "", " ", "a", "b c", " lead", "trail ", "\n", "x\ny", "\n\n", "  \n  ", "\u{a0}",
            "é\u{a0}", "end\n", "\nstart",
        ];
        for _ in 0..50_000 {
            let spans: Vec<SubtitleSpan> = (0..rng.below(6))
                .map(|_| SubtitleSpan {
                    text: texts[rng.below(texts.len() as u64) as usize].to_owned(),
                    bold: rng.below(2) == 1,
                    italic: rng.below(3) == 1,
                    underline: false,
                    color_rgba: (rng.below(4) == 0).then_some(0xFF00_00FF),
                })
                .collect();
            let joined: String = spans.iter().map(|s| s.text.as_str()).collect();
            let got = tidy_spans(spans.clone());
            assert_eq!(got, reference_tidy_spans(spans.clone()), "{spans:?}");
            let text: String = got.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(text, tidy_lines(&joined), "{spans:?}");
        }
    }

    #[test]
    fn tx3g_decoding() {
        let mut data = vec![0x00, 0x0C];
        data.extend_from_slice(b"Hello\r\nworld");
        data.extend_from_slice(&mp4_box(
            b"styl",
            &[0, 1, 0, 0, 0, 5, 0, 1, 1, 12, 255, 255, 255, 255],
        ));
        let cue = parse_tx3g_packet(&data, 4.0, 1.5).unwrap();
        assert_eq!(cue.text, "Hello\nworld");
        assert!(approx(cue.start_secs, 4.0));
        assert!(approx(cue.end_secs, 5.5));

        // UTF-16BE with BOM.
        let utf16: Vec<u8> = [0xFE, 0xFF, 0x00, b'H', 0x00, 0xE9].to_vec();
        let mut data = vec![0x00, utf16.len() as u8];
        data.extend_from_slice(&utf16);
        assert_eq!(parse_tx3g_packet(&data, 0.0, 1.0).unwrap().text, "H\u{e9}");

        // Empty sample, truncated length, too short.
        assert!(parse_tx3g_packet(&[0, 0], 0.0, 1.0).is_none());
        assert_eq!(
            parse_tx3g_packet(&[0, 50, b'O', b'K'], 0.0, 1.0)
                .unwrap()
                .text,
            "OK"
        );
        assert!(parse_tx3g_packet(&[0], 0.0, 1.0).is_none());
        assert!(parse_tx3g_packet(&[], 0.0, 1.0).is_none());
    }

    #[test]
    fn decode_packet_dispatches_by_codec() {
        let srt = decode_packet(
            &SubtitleCodec::Srt,
            &packet(1.0, 2.0, b"<i>Hi</i>\r\nthere"),
        )
        .unwrap();
        assert_eq!(srt.text, "Hi\nthere");
        assert!(approx(srt.end_secs, 3.0));

        let vtt =
            decode_packet(&SubtitleCodec::WebVtt, &packet(1.0, 1.0, b"<v Ann>Hey</v>")).unwrap();
        assert_eq!(vtt.text, "Hey");

        let mut sample = mp4_box(
            b"vttc",
            &[
                mp4_box(b"sttg", b"align:start"),
                mp4_box(b"payl", b"<b>Boxed</b>"),
            ]
            .concat(),
        );
        sample.extend(mp4_box(b"vttc", &mp4_box(b"payl", b"Second")));
        let wvtt = decode_packet(&SubtitleCodec::WebVtt, &packet(2.0, 1.0, &sample)).unwrap();
        assert_eq!(wvtt.text, "Boxed\nSecond");
        assert!(decode_packet(
            &SubtitleCodec::WebVtt,
            &packet(2.0, 1.0, &mp4_box(b"vtte", &[]))
        )
        .is_none());

        let ass = decode_packet(
            &SubtitleCodec::Ass,
            &packet(5.0, 1.0, b"0,0,Default,,0,0,0,,{\\b1}Bold, text"),
        )
        .unwrap();
        assert_eq!(ass.text, "Bold, text");

        let tx3g = decode_packet(&SubtitleCodec::Tx3g, &packet(5.0, 1.0, b"\x00\x02Yo")).unwrap();
        assert_eq!(tx3g.text, "Yo");

        assert!(decode_packet(
            &SubtitleCodec::Unknown("S_HDMV/PGS".into()),
            &packet(0.0, 1.0, b"x")
        )
        .is_none());
        assert!(decode_packet(&SubtitleCodec::Pgs, &packet(0.0, 1.0, &[0x80, 0, 0])).is_none());
        assert!(decode_packet(&SubtitleCodec::Srt, &packet(0.0, 1.0, b"  <i></i> ")).is_none());
    }

    #[test]
    fn zero_or_bad_packet_duration_gets_default() {
        let cue = decode_packet(&SubtitleCodec::Srt, &packet(10.0, 0.0, b"x")).unwrap();
        assert!(approx(cue.end_secs, 10.0 + DEFAULT_PACKET_CUE_SECS));
        let cue = decode_packet(&SubtitleCodec::Srt, &packet(10.0, f64::NAN, b"x")).unwrap();
        assert!(approx(cue.end_secs, 10.0 + DEFAULT_PACKET_CUE_SECS));
        assert!(decode_packet(&SubtitleCodec::Srt, &packet(f64::NAN, 1.0, b"x")).is_none());
    }

    #[test]
    fn overlapping_cues_join_in_start_order() {
        let engine = SubtitleEngine::from_cues(vec![
            cue(2.0, 6.0, "second"),
            cue(1.0, 5.0, "first"),
            cue(1.0, 5.0, "first"), // exact duplicate is dropped
            cue(4.0, 4.5, "first"), // same text from another layer shows once
            cue(7.0, 8.0, "later"),
        ]);
        assert_eq!(engine.cue_count(), 4);
        assert_eq!(engine.active_text_at(0.5), None);
        assert_eq!(engine.active_text_at(1.0).as_deref(), Some("first"));
        assert_eq!(engine.active_text_at(4.2).as_deref(), Some("first\nsecond"));
        assert_eq!(engine.active_text_at(5.0).as_deref(), Some("second"));
        assert_eq!(engine.active_text_at(6.0), None); // end is exclusive
        assert_eq!(engine.active_text_at(7.5).as_deref(), Some("later"));
        assert_eq!(engine.active_text_at(f64::NAN), None);
    }

    #[test]
    fn long_cue_is_found_behind_many_short_ones() {
        let mut cues = vec![cue(0.0, 100.0, "sign")];
        cues.extend((1..50).map(|i| cue(f64::from(i), f64::from(i) + 0.5, "line")));
        let engine = SubtitleEngine::from_cues(cues);
        assert_eq!(engine.active_text_at(49.2).as_deref(), Some("sign\nline"));
        assert_eq!(engine.active_text_at(99.9).as_deref(), Some("sign"));
    }

    /// Brute-force reference: the cues with `start <= t < end`, in order,
    /// identical texts once.
    fn reference_text(cues: &[SubtitleCue], t: f64) -> Option<String> {
        let mut texts: Vec<&str> = Vec::new();
        for c in cues {
            if c.start_secs <= t && t < c.end_secs && !texts.contains(&c.text.as_str()) {
                texts.push(&c.text);
            }
        }
        (!texts.is_empty()).then(|| texts.join("\n"))
    }

    #[test]
    fn watermark_cue_does_not_break_the_lookup_index() {
        // A whole-episode watermark, ordinary lines, a streamed late
        // insertion and a second long cue: every lookup must match a plain
        // scan, and the index must stay exact through pushes.
        let mut engine = SubtitleEngine::new();
        let mut all: Vec<SubtitleCue> = Vec::new();
        let mut add = |engine: &mut SubtitleEngine, c: SubtitleCue| {
            all.push(c.clone());
            engine.push_cue(c);
        };
        add(&mut engine, cue(0.0, 7200.0, "watermark"));
        for i in 0..400 {
            let s = f64::from(i) * 7.0;
            add(
                &mut engine,
                cue(s, s + 2.5 + f64::from(i % 3), &format!("line {i}")),
            );
        }
        add(&mut engine, cue(1000.0, 1300.0, "banner"));
        add(&mut engine, cue(3.0, 3.5, "inserted early")); // out of order
        all.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        for k in 0..3000 {
            let t = f64::from(k) * 0.93;
            assert_eq!(engine.active_text_at(t), reference_text(&all, t), "t={t}");
        }
        // One scan gives both answers.
        let (text, regions) = engine.active_all_at(1000.5);
        assert_eq!(text, engine.active_text_at(1000.5));
        assert_eq!(regions, engine.active_regions_at(1000.5));
    }

    #[test]
    fn next_change_walks_the_cue_boundaries() {
        let mut engine = SubtitleEngine::from_cues(vec![
            cue(1.0, 2.0, "a"),
            cue(1.5, 4.0, "b"),
            cue(6.0, 7.0, "c"),
        ]);
        let mut t = -1.0;
        let mut seen = Vec::new();
        while let Some(n) = engine.next_change_after(t) {
            assert!(n > t);
            seen.push(n);
            t = n;
        }
        assert_eq!(seen, vec![1.0, 1.5, 2.0, 4.0, 6.0, 7.0]);
        // The delay shifts every boundary; disabled has none.
        engine.set_delay(0.5);
        assert!(approx(engine.next_change_after(0.0).unwrap(), 1.5));
        engine.set_enabled(false);
        assert_eq!(engine.next_change_after(0.0), None);
        // Between two boundaries the answer does not change.
        engine.set_enabled(true);
        let first = engine.active_all_at(1.6);
        let boundary = engine.next_change_after(1.6).unwrap();
        assert_eq!(engine.active_all_at(boundary - 1e-6), first);
    }

    #[test]
    fn delay_and_enabled() {
        let mut engine = SubtitleEngine::new();
        assert!(engine.is_enabled());
        engine.push_cue(cue(10.0, 12.0, "hi"));
        engine.set_delay(2.0); // show 2 s later
        assert_eq!(engine.active_text_at(10.5), None);
        assert_eq!(engine.active_text_at(12.0).as_deref(), Some("hi"));
        assert_eq!(engine.active_text_at(13.9).as_deref(), Some("hi"));
        engine.set_delay(-1.5); // show 1.5 s earlier
        assert_eq!(engine.active_text_at(8.5).as_deref(), Some("hi"));
        assert_eq!(engine.active_text_at(10.5), None);
        engine.set_delay(f64::INFINITY);
        assert!(approx(engine.delay_secs(), -1.5));

        engine.set_enabled(false);
        assert!(!engine.is_enabled());
        assert_eq!(engine.active_text_at(8.5), None);
        engine.set_enabled(true);
        assert_eq!(engine.active_text_at(8.5).as_deref(), Some("hi"));
    }

    #[test]
    fn streamed_cues_sort_dedupe_and_clear_on_seek() {
        let mut engine = SubtitleEngine::default();
        engine.push_packet(&SubtitleCodec::Srt, &packet(20.0, 2.0, b"C"));
        engine.push_packet(&SubtitleCodec::Srt, &packet(5.0, 2.0, b"A"));
        engine.push_packet(&SubtitleCodec::Srt, &packet(10.0, 2.0, b"B"));
        engine.push_packet(&SubtitleCodec::Srt, &packet(10.0, 2.0, b"B")); // re-read
        engine.push_packet(&SubtitleCodec::Srt, &packet(10.0, 2.0, b"B2")); // same time, other text
        engine.push_cue(cue(f64::NAN, 1.0, "nan"));
        let texts: Vec<&str> = engine.cues().iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["A", "B", "B2", "C"]);
        assert_eq!(engine.active_text_at(11.0).as_deref(), Some("B\nB2"));

        // Seeking backwards on a loaded timeline just works.
        assert_eq!(engine.active_text_at(21.0).as_deref(), Some("C"));
        assert_eq!(engine.active_text_at(5.5).as_deref(), Some("A"));

        // Streamed track: clear on seek, then packets from the new position.
        engine.set_delay(0.25);
        engine.clear();
        assert_eq!(engine.cue_count(), 0);
        assert_eq!(engine.active_text_at(5.5), None);
        engine.push_packet(&SubtitleCodec::Srt, &packet(30.0, 1.0, b"D"));
        assert_eq!(engine.active_text_at(30.5).as_deref(), Some("D"));
        assert!(approx(engine.delay_secs(), 0.25));
        assert!(engine.is_enabled());
    }

    #[test]
    fn load_file_detects_format() {
        let srt = TempFile::new("a.srt", b"1\n00:00:01,000 --> 00:00:02,000\nSRT\n");
        let engine = SubtitleEngine::load_file(&srt.0).unwrap();
        assert_eq!(engine.active_text_at(1.5).as_deref(), Some("SRT"));

        // Content wins over a misleading extension.
        let vtt = TempFile::new(
            "b.txt",
            b"WEBVTT\n\n00:01.000 --> 00:02.000\n<c.x>VTT</c>\n",
        );
        assert_eq!(
            SubtitleEngine::load_file(&vtt.0)
                .unwrap()
                .active_text_at(1.0)
                .as_deref(),
            Some("VTT")
        );

        let ass = TempFile::new(
            "c.ssa",
            b"[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
              Dialogue: Marked=0,0:00:01.00,0:00:02.00,Default,,0,0,0,,SSA, here\n",
        );
        assert_eq!(
            SubtitleEngine::load_file(&ass.0)
                .unwrap()
                .active_text_at(1.0)
                .as_deref(),
            Some("SSA, here")
        );

        // Windows-1252 bytes (not valid UTF-8).
        let latin = TempFile::new(
            "d.srt",
            b"1\n00:00:01,000 --> 00:00:02,000\nCaf\xe9 \x93ok\x94 \x80\n",
        );
        assert_eq!(
            SubtitleEngine::load_file(&latin.0)
                .unwrap()
                .active_text_at(1.0)
                .as_deref(),
            Some("Caf\u{e9} \u{201c}ok\u{201d} \u{20ac}")
        );

        // UTF-16LE with BOM.
        let text = "1\r\n00:00:01,000 --> 00:00:02,000\r\nWide\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let wide = TempFile::new("e.srt", &bytes);
        assert_eq!(
            SubtitleEngine::load_file(&wide.0)
                .unwrap()
                .active_text_at(1.0)
                .as_deref(),
            Some("Wide")
        );

        let empty = TempFile::new("f.srt", b"nothing here\n");
        assert!(matches!(
            SubtitleEngine::load_file(&empty.0),
            Err(PlayerError::Subtitle(_))
        ));
        assert!(matches!(
            SubtitleEngine::load_file(Path::new("/nonexistent/veylo/subs.srt")),
            Err(PlayerError::Io(_))
        ));
    }

    #[test]
    fn styled_lookup_matches_plain_text() {
        let mut engine = SubtitleEngine::new();
        engine.push_packet(
            &SubtitleCodec::Srt,
            &packet(
                1.0,
                4.0,
                b"{\\an8}<b>Bold</b> <font color=\"#00ff00\">green</font>",
            ),
        );
        engine.push_packet(&SubtitleCodec::Srt, &packet(2.0, 1.0, b"Plain"));
        engine.push_cue(cue(2.0, 3.0, "Plain")); // same text: shown once

        let styled = engine.active_styled_at(1.5).unwrap();
        assert_eq!(styled.text, "Bold green");
        assert_eq!(styled.align, SubtitleAlign::Top);
        assert!(styled.spans[0].bold);
        assert_eq!(styled.spans[2].color_rgba, Some(0x00FF_00FF));

        let both = engine.active_styled_at(2.5).unwrap();
        assert_eq!(Some(both.text.clone()), engine.active_text_at(2.5));
        assert_eq!(both.text, "Bold green\nPlain");
        assert_eq!(
            both.spans
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            both.text
        );
        assert_eq!(
            both.spans.last().unwrap(),
            &SubtitleSpan {
                text: "Plain".into(),
                ..SubtitleSpan::default()
            }
        );
        // A top cue over a bottom one: merged at the bottom, or kept apart
        // per region.
        assert_eq!(both.align, SubtitleAlign::Bottom);
        let regions = engine.active_regions_at(2.5);
        assert_eq!(regions.len(), 2);
        assert_eq!(
            (regions[0].align, regions[0].text.as_str()),
            (SubtitleAlign::Top, "Bold green")
        );
        assert_eq!(
            (regions[1].align, regions[1].text.as_str()),
            (SubtitleAlign::Bottom, "Plain")
        );
        assert_eq!(engine.active_regions_at(1.5).len(), 1);
        assert_eq!(engine.active_regions_at(1.5)[0].align, SubtitleAlign::Top);
        assert!(engine.active_regions_at(0.5).is_empty());

        assert!(engine.active_styled_at(0.5).is_none());
        engine.set_enabled(false);
        assert!(engine.active_styled_at(1.5).is_none());
        engine.set_enabled(true);
        engine.set_delay(10.0);
        assert!(engine.active_styled_at(11.5).is_some());
        engine.clear();
        assert!(engine.active_styled_at(11.5).is_none());
    }

    #[test]
    fn ass_track_header_styles_streamed_events() {
        let header = b"[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Top,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,-1,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n";
        let mut engine = SubtitleEngine::new();
        engine.set_track_header(&SubtitleCodec::Ass, header);
        engine.push_packet(
            &SubtitleCodec::Ass,
            &packet(1.0, 1.0, b"1,0,Top,,0,0,0,,Sign"),
        );
        let styled = engine.active_styled_at(1.5).unwrap();
        assert_eq!(styled.align, SubtitleAlign::Top);
        assert!(styled.spans[0].italic);
        assert_eq!(engine.active_text_at(1.5).as_deref(), Some("Sign"));
    }

    #[test]
    fn load_file_keeps_styles() {
        let vtt = TempFile::new(
            "styled.vtt",
            b"WEBVTT\n\n00:01.000 --> 00:02.000 line:10%\n<i>Up</i> here\n",
        );
        let engine = SubtitleEngine::load_file(&vtt.0).unwrap();
        let styled = engine.active_styled_at(1.5).unwrap();
        assert_eq!(styled.align, SubtitleAlign::Top);
        assert!(styled.spans[0].italic);
        assert_eq!(engine.active_text_at(1.5).as_deref(), Some("Up here"));
    }

    #[test]
    fn pgs_packets_feed_bitmap_timeline() {
        let mut engine = SubtitleEngine::new();
        engine.push_packet(
            &SubtitleCodec::Pgs,
            &packet(10.0, 0.0, &pgs::tests::white_display_set()),
        );
        engine.push_packet(
            &SubtitleCodec::Pgs,
            &packet(12.0, 0.0, &pgs::tests::clear_display_set()),
        );
        assert_eq!(engine.cue_count(), 0);
        assert!(engine.active_text_at(11.0).is_none());
        let bmp = engine.active_bitmap_at(11.0).unwrap();
        assert_eq!((bmp.width, bmp.height, bmp.x, bmp.y), (2, 2, 100, 900));
        assert!(engine.active_bitmap_at(12.0).is_none());
        assert!(engine.active_bitmap_at(f64::NAN).is_none());

        engine.set_delay(1.0);
        assert!(engine.active_bitmap_at(10.5).is_none());
        assert!(engine.active_bitmap_at(12.5).is_some());
        engine.set_delay(-1.0);
        assert!(engine.active_bitmap_at(9.0).is_some());
        assert!(engine.active_bitmap_at(11.0).is_none());

        engine.set_enabled(false);
        assert!(engine.active_bitmap_at(9.0).is_none());
        engine.set_enabled(true);
        let id = engine.active_bitmap_at(9.0).unwrap().id;

        engine.clear();
        assert!(engine.active_bitmap_at(9.0).is_none());
        assert!(engine.pgs().events().is_empty());
        engine.push_packet(
            &SubtitleCodec::Pgs,
            &packet(10.0, 0.0, &pgs::tests::white_display_set()),
        );
        assert!(engine.active_bitmap_at(9.0).unwrap().id > id);
    }

    #[test]
    fn load_file_reads_sup_bitmaps() {
        let sup = pgs::tests::sample_sup();
        let file = TempFile::new("movie.sup", &sup);
        let mut engine = SubtitleEngine::load_file(&file.0).unwrap();
        assert!(engine.is_bitmap_file());
        assert_eq!(engine.cue_count(), 0);
        assert!(engine.active_text_at(11.0).is_none());
        let bmp = engine.active_bitmap_at(11.0).expect("bitmap from .sup");
        assert_eq!((bmp.width, bmp.height, bmp.x, bmp.y), (2, 2, 100, 900));
        assert_eq!((bmp.video_width, bmp.video_height), (1920, 1080));
        assert!(engine.active_bitmap_at(12.5).is_none());
        assert!(engine.active_bitmap_at(21.0).is_some());
        assert!(engine.active_bitmap_at(31.0).is_none());

        // Delay and the enabled flag apply.
        engine.set_delay(5.0);
        assert!(engine.active_bitmap_at(11.0).is_none());
        assert!(engine.active_bitmap_at(16.0).is_some());
        engine.set_enabled(false);
        assert!(engine.active_bitmap_at(16.0).is_none());
        engine.set_enabled(true);
        assert!(engine.sup().unwrap().cached_count() > 0);
        engine.trim_bitmap_cache(16.0);
        assert!(engine.active_bitmap_at(16.0).is_some());

        // Detected by the `PG` magic whatever the extension.
        let renamed = TempFile::new("movie.srt", &sup);
        assert!(SubtitleEngine::load_file(&renamed.0)
            .unwrap()
            .active_bitmap_at(11.0)
            .is_some());

        // A `.sup` with no display sets fails cleanly instead of parsing as SRT.
        let bogus = TempFile::new("empty.sup", b"1\n00:00:01,000 --> 00:00:02,000\nText\n");
        assert!(matches!(
            SubtitleEngine::load_file(&bogus.0),
            Err(PlayerError::Subtitle(_))
        ));

        // Text files are unaffected.
        let srt = TempFile::new("plain.srt", b"1\n00:00:01,000 --> 00:00:02,000\nText\n");
        let text = SubtitleEngine::load_file(&srt.0).unwrap();
        assert!(!text.is_bitmap_file());
        assert!(text.active_bitmap_at(1.5).is_none());

        engine.clear();
        assert!(!engine.is_bitmap_file());
        assert!(engine.active_bitmap_at(16.0).is_none());
    }

    #[test]
    fn ass_file_signs_and_dialogue_keep_their_regions() {
        let script = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n\n[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{\\pos(960,80)}SIGN\n\
Dialogue: 1,0:00:01.00,0:00:05.00,Default,,0,0,0,,{\\pos(960,80)}SIGN\n\
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,Hello\\Nthere\n\
Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 100 200 0{\\p0}\n";
        let file = TempFile::new("signs.ass", script.as_bytes());
        let engine = SubtitleEngine::load_file(&file.0).unwrap();
        assert_eq!(engine.cue_count(), 2);
        assert_eq!(
            engine.active_text_at(3.0).as_deref(),
            Some("SIGN\nHello\nthere")
        );
        let regions = engine.active_regions_at(3.0);
        assert_eq!(regions.len(), 2);
        assert_eq!(
            (regions[0].align, regions[0].text.as_str()),
            (SubtitleAlign::Top, "SIGN")
        );
        assert_eq!(
            (regions[1].align, regions[1].text.as_str()),
            (SubtitleAlign::Bottom, "Hello\nthere")
        );
        assert_eq!(
            engine.active_styled_at(3.0).unwrap().align,
            SubtitleAlign::Bottom
        );
        assert_eq!(
            engine.active_styled_at(1.5).unwrap().align,
            SubtitleAlign::Top
        );
    }

    #[test]
    fn markup_helpers() {
        assert_eq!(
            strip_tags("<i>a</i> < b <c.red>x</c> <00:00:01.000>y", true),
            "a < b x y"
        );
        assert_eq!(
            strip_tags("<00:00:01.000>y <3", false),
            "<00:00:01.000>y <3"
        );
        assert_eq!(strip_tags("<i\nbroken", false), "<i\nbroken");
        assert_eq!(
            decode_entities("&amp;&lt;&gt;&#65;&#x42;&bogus; & x&"),
            "&<>AB&bogus; & x&"
        );
    }
    /// Everything a player does with a loaded subtitle timeline.
    fn exercise(engine: &mut SubtitleEngine) {
        for t in [-1.0, 0.0, 0.5, 1.0, 3.0, 10.5, 21.0, 1e9, f64::NAN] {
            let _ = engine.active_all_at(t);
            let _ = engine.active_bitmap_arc_at(t);
            let _ = engine.next_change_after(t);
            engine.trim_bitmap_cache(t);
        }
        engine.set_forced_only(true);
        let _ = engine.active_bitmap_at(10.5);
    }

    #[test]
    fn damaged_text_subtitles_do_not_panic() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\n<i>Hello</i> {\\an8}there\n\n\
                   2\n00:00:04,000 --> 00:00:06,500\nSecond &amp; last\n";
        let vtt = "WEBVTT\n\nintro\n00:01.000 --> 00:03.000 line:10% position:20% align:start\n\
                   <v Bob><b>Hi</b> <c.red>there</c>\n\n\
                   00:00:04.000 --> 00:00:06.000\nSecond\n";
        let ass = "[Script Info]\nPlayResX: 640\nPlayResY: 480\nWrapStyle: 2\n\n\
                   [V4+ Styles]\n\
                   Format: Name, Fontname, Fontsize, PrimaryColour, Bold, Italic, Alignment, MarginL, MarginR, MarginV\n\
                   Style: Default,Arial,28,&H00FFFFFF,0,0,2,10,10,20\n\n\
                   [Events]\n\
                   Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\an7\\pos(100,50)\\c&H0000FF&}Top\\Nleft\n\
                   Dialogue: 0,0:00:04.00,0:00:06.00,Default,,0,0,0,,{\\b1}Bold {\\i1}both\n";
        let ttml = "<?xml version=\"1.0\"?>\n<tt xmlns=\"http://www.w3.org/ns/ttml\" \
                    xmlns:tts=\"http://www.w3.org/ns/ttml#styling\" ttp:frameRate=\"25\">\
                    <body><div begin=\"10s\"><p begin=\"00:00:01.500\" end=\"00:00:03:05\">One \
                    <span tts:fontStyle=\"italic\">two</span><br/>three &amp; &#52;</p>\
                    <p begin=\"50000000t\" dur=\"2s\">six</p></div></body></tt>";
        for (ext, text) in [("srt", srt), ("vtt", vtt), ("ass", ass), ("ttml", ttml)] {
            let what = format!("{ext} subtitles");
            crate::robust::hammer(&what, text.as_bytes(), |bytes| {
                let Ok(mut engine) = SubtitleEngine::from_file_bytes(bytes, Some(ext)) else {
                    return false;
                };
                exercise(&mut engine);
                true
            });
        }
        // Without an extension the format is sniffed from the text.
        crate::robust::hammer("sniffed subtitles", srt.as_bytes(), |bytes| {
            let _ = decode_text(&bytes);
            SubtitleEngine::from_file_bytes(bytes, None).is_ok()
        });
    }

    #[test]
    fn damaged_streamed_subtitle_packets_do_not_panic() {
        let tx3g = [
            0u8, 5, b'h', b'e', b'l', b'l', b'o', 0, 0, 0, 12, b's', b't', b'y', b'l',
        ];
        let ass_event = b"12,0,Default,,0,0,0,,{\\an9}Streamed\\Ntext";
        let header = b"[V4+ Styles]\nFormat: Name, Fontsize, Alignment\nStyle: Default,20,2\n";
        for (codec, data) in [
            (SubtitleCodec::Tx3g, tx3g.to_vec()),
            (SubtitleCodec::Ass, ass_event.to_vec()),
            (SubtitleCodec::Srt, b"<b>text</b>".to_vec()),
            (SubtitleCodec::WebVtt, b"<v A>text</v>".to_vec()),
        ] {
            crate::robust::hammer("subtitle packet", &data, |bytes| {
                let mut engine = SubtitleEngine::new();
                engine.set_track_header(&codec, header);
                engine.push_packet(&codec, &packet(1.0, 2.0, &bytes));
                exercise(&mut engine);
                true
            });
        }
        crate::robust::hammer("subtitle track header", header, |bytes| {
            let mut engine = SubtitleEngine::new();
            engine.set_track_header(&SubtitleCodec::Ass, &bytes);
            engine.push_packet(
                &SubtitleCodec::Ass,
                &packet(1.0, 2.0, b"1,0,Default,,0,0,0,,x"),
            );
            exercise(&mut engine);
            true
        });
    }

    #[test]
    fn damaged_bitmap_subtitles_do_not_panic() {
        let sup = pgs::tests::sample_sup();
        crate::robust::hammer("pgs file", &sup, |bytes| {
            let Ok(mut engine) = SubtitleEngine::from_file_bytes(bytes, Some("sup")) else {
                return false;
            };
            exercise(&mut engine);
            true
        });
        // The same segments arriving as streamed packets.
        crate::robust::hammer("pgs packets", &sup, |bytes| {
            let mut engine = SubtitleEngine::new();
            let mut at = 10.0;
            for chunk in bytes.chunks(97) {
                engine.push_packet(&SubtitleCodec::Pgs, &packet(at, 1.0, chunk));
                at += 0.5;
            }
            exercise(&mut engine);
            true
        });

        let (sub, offsets) = vobsub::tests::sample_sub(&[vobsub::tests::sample_spu()]);
        let idx = vobsub::tests::sample_idx(&offsets, &["00:00:10:000"]);
        crate::robust::hammer("vobsub .sub", &sub, |bytes| {
            let Ok(mut engine) = SubtitleEngine::from_vobsub(&idx, bytes) else {
                return false;
            };
            exercise(&mut engine);
            true
        });
        crate::robust::hammer("vobsub .idx", idx.as_bytes(), |bytes| {
            let idx = String::from_utf8_lossy(&bytes).into_owned();
            let Ok(mut engine) = SubtitleEngine::from_vobsub(&idx, sub.clone()) else {
                return false;
            };
            exercise(&mut engine);
            true
        });
        crate::robust::hammer("vobsub packets", &vobsub::tests::sample_spu(), |bytes| {
            let mut engine = SubtitleEngine::new();
            engine.set_track_header(&SubtitleCodec::VobSub, idx.as_bytes());
            engine.push_packet(&SubtitleCodec::VobSub, &packet(10.0, 2.0, &bytes));
            exercise(&mut engine);
            true
        });
    }

    /// A script of these events (start, end, text), at 640 x 360 with letters 36 high.
    fn script(events: &[(&str, &str, &str)]) -> SubtitleEngine {
        let mut file = String::from(
            "[Script Info]\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, Bold, Alignment, ScaleY\nStyle: Default,Arial,36,&H00FFFFFF,0,2,100\nStyle: Song,Arial,36,&H00FFFFFF,0,5,50\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
        );
        for (from, to, text) in events {
            file += &format!("Dialogue: 0,{from},{to},Default,,0,0,0,,{text}\n");
        }
        SubtitleEngine::from_file_bytes(file.into_bytes(), Some("ass")).unwrap()
    }

    /// Regression: each syllable of a song was a box of its own in the size of dialogue, and one
    /// that comes twice was left out the second time.
    #[test]
    fn a_song_laid_out_syllable_by_syllable_is_one_line() {
        let piece = |x: u32, text: &str| format!("{{\\an5\\pos({x},60)\\fs18\\k20}}{text}");
        let pieces = [
            piece(400, "ka"),
            piece(420, "ra"),
            piece(440, "ka"),
            // A gap as wide as a letter, and another word.
            piece(474, "no"),
            // Its shadow, a pixel beside it.
            piece(475, "no"),
        ];
        let events: Vec<_> = (pieces.iter())
            .map(|p| ("0:00:01.00", "0:00:03.00", p.as_str()))
            .chain([("0:00:01.00", "0:00:03.00", "Said meanwhile")])
            // A sign elsewhere on that row, and one letter left of a cut font.
            .chain([("0:00:01.00", "0:00:03.00", "{\\an5\\pos(80,60)\\fs18}ki")])
            .chain([("0:00:01.00", "0:00:03.00", "{\\an5\\pos(80,200)}q")])
            .collect();
        let engine = script(&events);
        let regions = engine.active_regions_at(2.0);
        let texts: Vec<_> = regions.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["ki", "karaka no", "Said meanwhile"]);
        let song = &regions[1].placement;
        assert_eq!(song.size, Some(0.05));
        let [x, y] = song.position.unwrap();
        assert!(
            (x - 437.0 / 640.0).abs() < 0.01 && (y - 60.0 / 360.0).abs() < 0.001,
            "{x} {y}"
        );
        assert_eq!(
            regions[2].placement.size, None,
            "as large as the viewer likes it"
        );
        assert_eq!(
            regions[1]
                .spans
                .iter()
                .map(|s| s.text.as_str())
                .collect::<String>(),
            "karaka no"
        );
    }

    #[test]
    fn a_sign_is_as_large_as_its_script_says() {
        let size = |text: &str| {
            let engine = script(&[("0:00:01.00", "0:00:03.00", text)]);
            let regions = engine.active_regions_at(2.0);
            (regions[0].placement.size.unwrap() * 360.0).round()
        };
        assert_eq!(size("{\\pos(100,100)}Hotel"), 36.0);
        assert_eq!(size("{\\pos(100,100)\\fs90}Hotel"), 90.0);
        assert_eq!(
            size("{\\pos(100,100)\\fs90\\fscy50\\fscx20\\fsp3}Hotel"),
            45.0
        );
        assert_eq!(size("{\\pos(100,100)\\fs+5}Hotel"), 54.0);
        assert_eq!(size("{\\pos(100,100)\\fs90\\fs}Hotel"), 36.0);
        assert_eq!(size("{\\pos(100,100)\\fs90\\rSong}Hotel"), 18.0);
        // That of the first letter there is to see.
        assert_eq!(size("{\\pos(100,100)\\fs20}Ho{\\fs90}tel"), 20.0);
    }

    /// Regression: a sign of 45 seconds went away after 30, and of many pictures read ahead the
    /// first ones, which are due first, were dropped.
    #[test]
    fn pictures_read_ahead_are_there_in_their_time() {
        use pgs::tests::{clear_display_set, white_display_set};
        let set = |pts: f64, data: Vec<u8>| Packet {
            track_id: 3,
            kind: crate::TrackKind::Subtitle,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 0.0,
            is_keyframe: true,
            data,
        };
        let mut engine = SubtitleEngine::new();
        engine.trim_bitmap_cache(9.0);
        let codec = SubtitleCodec::Pgs;
        for i in 0..400 {
            engine.push_packet(
                &codec,
                &set(10.0 + f64::from(i) * 0.04, white_display_set()),
            );
        }
        engine.push_packet(&codec, &set(200.0, clear_display_set()));
        assert!(
            engine.pgs().events().len() < 60,
            "made shortly before they are due"
        );
        let mut ids = std::collections::HashSet::new();
        for i in 0..400 {
            let at = 10.0 + f64::from(i) * 0.04 + 0.01;
            engine.trim_bitmap_cache(at);
            ids.insert(engine.active_bitmap_at(at).expect("a picture").id);
            assert!(engine.pgs().events().len() < 120);
        }
        assert_eq!(ids.len(), 400);
        // The last one stays, however long.
        engine.trim_bitmap_cache(150.0);
        assert!(engine.active_bitmap_at(150.0).is_some());
        engine.trim_bitmap_cache(200.0);
        assert!(engine.active_bitmap_at(200.0).is_none());
        // One due already is made at once, also the first after a seek.
        engine.clear();
        engine.push_packet(&codec, &set(50.0, white_display_set()));
        assert!(engine.active_bitmap_at(51.0).is_some());
    }
}
