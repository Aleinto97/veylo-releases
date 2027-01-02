//! Veylo player: a cross-platform media player (Linux, Windows, macOS,
//! Android) built from pure-Rust components plus OS hardware APIs, without
//! libmpv. Video decodes on VA-API (Linux), VideoToolbox (macOS), Media
//! Foundation (Windows) or MediaCodec (Android), and by our own decoders
//! (`swdec`) where these cannot; audio plays through PipeWire/PulseAudio,
//! ALSA, CoreAudio, WASAPI, AAudio or OpenSL ES; pictures present through wgpu, EGL/GL (`render::dmabuf_egl`,
//! also CGL on macOS) or D3D11 on Windows.
//!
//! Pipeline: [`Demuxer`] -> [`Packet`] -> (`bitstream` AVCC->Annex B) ->
//! [`VideoDecoder`] -> [`VideoFrame`] -> `render`; audio packets -> `audio`
//! -> [`AudioFrame`] -> audio output, with `sync` keeping video on the audio
//! clock.

pub mod audio;
pub mod bitstream;
pub mod decoders;
pub mod demux;
pub mod diag;
pub mod engine;
pub mod framerate;
pub mod hwdec;
pub mod io;
pub mod pool;
pub mod render;
#[cfg(test)]
mod robust;
pub mod stills;
pub mod subs;
pub mod swdec;
#[cfg(windows)]
mod system_windows;
pub use swdec::pictures;
pub mod sync;
pub mod time;
mod xml;

pub use bitstream::dovi_rpu::DoviReshape;

/// Errors shared by every pipeline stage.
#[derive(Debug)]
pub enum PlayerError {
    Io(std::io::Error),
    Demux(String),
    UnsupportedCodec(String),
    Bitstream(String),
    HwDec(String),
    Audio(String),
    Render(String),
    Network(String),
    Subtitle(String),
    EndOfStream,
}
impl std::fmt::Display for PlayerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Demux(why) => write!(f, "demux error: {why}"),
            Self::UnsupportedCodec(what) => write!(f, "unsupported codec: {what}"),
            Self::Bitstream(why) => write!(f, "bitstream error: {why}"),
            Self::HwDec(why) => write!(f, "hardware decode error: {why}"),
            Self::Audio(why) => write!(f, "audio error: {why}"),
            Self::Render(why) => write!(f, "render error: {why}"),
            Self::Network(why) => write!(f, "network error: {why}"),
            Self::Subtitle(why) => write!(f, "subtitle error: {why}"),
            Self::EndOfStream => f.write_str("end of stream"),
        }
    }
}
impl std::error::Error for PlayerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<std::io::Error> for PlayerError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, PlayerError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
    Vp9,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    /// MPEG audio, Layer II and III (the frames tell which).
    Mp3,
    Flac,
    Opus,
    Vorbis,
    Ac3,
    Eac3,
    Pcm,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpace {
    #[default]
    Bt709,
    Bt601,
    Bt2020,
    /// Dolby Vision Profile 5 proprietary IPT-PQ-c2 full-range color space.
    DolbyVisionIpt,
}

/// Electro-optical transfer function of the decoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransferFunction {
    /// BT.709 / BT.1886 gamma (standard dynamic range).
    #[default]
    Sdr,
    /// SMPTE ST 2084 perceptual quantizer (HDR10).
    Pq,
    /// ARIB STD-B67 hybrid log-gamma.
    Hlg,
}

/// Quantization range of the decoded luma/chroma samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorRange {
    /// Limited ("TV", "MPEG") range: 16..=235 luma at 8 bits.
    #[default]
    Limited,
    /// Full ("PC", "JPEG") range: 0..=255 at 8 bits.
    Full,
}

/// Static HDR metadata (CTA-861.3 content light level and SMPTE ST 2086
/// mastering display luminance). Every field is optional: containers and
/// bitstreams often carry only part of it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HdrMetadata {
    /// Maximum content light level, cd/m².
    pub max_cll: Option<u32>,
    /// Maximum frame-average light level, cd/m².
    pub max_fall: Option<u32>,
    /// Mastering display maximum luminance, cd/m².
    pub mastering_max_luminance: Option<f32>,
    /// Mastering display minimum luminance, cd/m².
    pub mastering_min_luminance: Option<f32>,
    /// Mastering display primaries as CIE 1931 xy chromaticities, in
    /// red, green, blue order.
    pub mastering_primaries: Option<[[f32; 2]; 3]>,
    /// Mastering display white point as a CIE 1931 xy chromaticity.
    pub mastering_white_point: Option<[f32; 2]>,
    /// The transfer the stream itself prefers to the one its parameter sets
    /// name for sets that know no better (HLG in DVB broadcasts).
    pub preferred_transfer: Option<TransferFunction>,
    /// The light of the room the picture was made for, as streams and files
    /// state it (`ambient_viewing_environment`, the `amve` box): 0.0001 lux
    /// in 32 bits, then x and y in steps of 0.00002. An iPhone's HDR clips
    /// have it, and Apple's own screens go by it.
    pub ambient_viewing: Option<[u8; 8]>,
}

/// A CIE 1931 xy chromaticity in CTA-861.3 units (steps of 0.00002).
pub fn chromaticity_cta861(v: f32) -> u16 {
    (v * 50_000.0).round().clamp(0.0, 50_000.0) as u16
}

impl HdrMetadata {
    /// Brightest level the content is expected to reach, in nits: MaxCLL
    /// when present and non-zero, otherwise the mastering display peak.
    pub fn peak_nits(&self) -> Option<f32> {
        if let Some(cll) = self.max_cll.filter(|&v| v > 0) {
            return Some(cll as f32);
        }
        self.mastering_max_luminance
            .filter(|v| v.is_finite() && *v > 0.0)
    }

    /// Fields of `self`, with each missing one taken from `fallback` (for
    /// example per-frame bitstream SEI over container-level metadata).
    pub fn merge_fallback(&self, fallback: &HdrMetadata) -> HdrMetadata {
        HdrMetadata {
            max_cll: self.max_cll.or(fallback.max_cll),
            max_fall: self.max_fall.or(fallback.max_fall),
            mastering_max_luminance: self
                .mastering_max_luminance
                .or(fallback.mastering_max_luminance),
            mastering_min_luminance: self
                .mastering_min_luminance
                .or(fallback.mastering_min_luminance),
            mastering_primaries: self.mastering_primaries.or(fallback.mastering_primaries),
            mastering_white_point: self
                .mastering_white_point
                .or(fallback.mastering_white_point),
            preferred_transfer: self.preferred_transfer.or(fallback.preferred_transfer),
            ambient_viewing: self.ambient_viewing.or(fallback.ambient_viewing),
        }
    }
}

/// Sample layout of raw PCM audio as stored in the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PcmFormat {
    U8,
    S8,
    #[default]
    S16Le,
    S16Be,
    S24Le,
    S24Be,
    S32Le,
    S32Be,
    F32Le,
    F32Be,
    F64Le,
    F64Be,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleCodec {
    /// SubRip text (`S_TEXT/UTF8`, `.srt`).
    Srt,
    /// WebVTT (`S_TEXT/WEBVTT`, `wvtt`, `.vtt`).
    WebVtt,
    /// SSA/ASS (`S_TEXT/ASS`, `S_TEXT/SSA`); the header lives in `extra_data`.
    Ass,
    /// MP4 timed text (`tx3g`).
    Tx3g,
    /// Blu-ray HDMV Presentation Graphics bitmaps (`S_HDMV/PGS`, M2TS stream
    /// type `0x90`, `.sup`), decoded by [`subs::pgs::PgsDecoder`].
    Pgs,
    /// DVD VobSub bitmaps (`S_VOBSUB`, `.idx`/`.sub`).
    VobSub,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoTrackInfo {
    pub track_id: u32,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub timescale: u32,
    pub duration_secs: f64,
    /// Raw codec configuration record (avcC / hvcC), without the box header.
    pub extra_data: Vec<u8>,
    /// Length prefix size of each NAL unit in packets (typically 4 for MP4/MKV).
    pub nal_length_size: u8,
    /// Matrix coefficients signalled by the container, if any.
    pub color_space: Option<ColorSpace>,
    /// Sample range signalled by the container, if any.
    pub color_range: Option<ColorRange>,
    /// Transfer characteristics signalled by the container, if any.
    pub transfer: Option<TransferFunction>,
    /// Container-level static HDR metadata (empty when absent).
    pub hdr_metadata: HdrMetadata,
    /// Sample aspect ratio as `(num, den)`; `(1, 1)` for square pixels.
    pub sar: (u32, u32),
    /// Clockwise display rotation in degrees (0, 90, 180 or 270).
    pub rotation_deg: u16,
    /// Dolby Vision profile from the container's configuration record.
    pub dolby_vision_profile: Option<u8>,
    /// What a set without Dolby Vision makes of the picture, by that record
    /// (`dv_bl_signal_compatibility_id`): 0 is nothing. `None`: not said.
    pub dolby_vision_base: Option<u8>,
}

impl VideoTrackInfo {
    /// The picture is in Dolby Vision's own colours (IPT-PQ-c2) and nothing
    /// else: green and purple for whoever takes it for an ordinary one.
    /// Profile 5 always is, 10 (AV1) and 20 (stereo HEVC) can be.
    pub fn dolby_vision_ipt(&self) -> bool {
        match self.dolby_vision_profile {
            Some(5) => true,
            Some(10 | 20) => self.dolby_vision_base == Some(0),
            _ => false,
        }
    }
}

/// Tells the language that the name of a track speaks of: "Français" is "fr".
pub type LanguageOfName = fn(&str) -> Option<&'static str>;

static LANGUAGE_OF_NAME: std::sync::OnceLock<LanguageOfName> = std::sync::OnceLock::new();

/// Lets the readers go by the name of a track where a file does not say its
/// language. The names of languages are the app's to know, not the player's.
pub fn set_language_of_name(of_name: LanguageOfName) {
    let _ = LANGUAGE_OF_NAME.set(of_name);
}

/// The code of the language a track's name speaks of, by what
/// [`set_language_of_name`] was given.
fn language_of_name(name: &str) -> Option<&'static str> {
    LANGUAGE_OF_NAME.get().and_then(|of_name| of_name(name))
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioTrackInfo {
    pub track_id: u32,
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u16,
    pub extra_data: Vec<u8>,
    pub duration_secs: f64,
    /// Language tag as stored in the container (e.g. "ita", "en-US"); may be empty.
    pub lang: String,
    /// Track name/title (e.g. "Italian E-AC-3 5.1"); may be empty.
    pub title: String,
    /// The container marks this track as the default choice.
    pub default: bool,
    /// The container marks this track as forced.
    pub forced: bool,
    /// Sample layout when `codec` is [`AudioCodec::Pcm`].
    pub pcm_format: Option<PcmFormat>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleTrackInfo {
    pub track_id: u32,
    pub codec: SubtitleCodec,
    /// Language tag as stored in the container (e.g. "eng", "en"); may be empty.
    pub lang: String,
    /// Track name/title; may be empty.
    pub title: String,
    /// The container marks this track as the default choice.
    pub default: bool,
    /// Forced subtitles (foreign-language dialogue only).
    pub forced: bool,
    /// Codec private data (e.g. the ASS `[Script Info]`/`[V4+ Styles]` header).
    pub extra_data: Vec<u8>,
}

/// When a line of a subtitle track is shown, in seconds. Where only its start is known both are
/// the same.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub from: f64,
    pub to: f64,
}

/// Says when the lines of a subtitle track are shown, by its id, in their order: as the container
/// lists them, without the file being read through. Of picture subtitles it lists what clears the
/// screen too.
pub type Spoken = std::sync::Arc<dyn Fn(u32) -> Vec<Line> + Send + Sync>;

/// Which lines of a subtitle track [`LineIndex::read`] is asked for (seconds of the film).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LinesWanted {
    /// The ones on at `on_at`, and those after it, as far as the film leaves them out when it is
    /// sought to `sought`: it is read from the key picture before that on.
    LeftOut { on_at: f64, sought: f64 },
    /// The ones that begin after `after` and no later than `until`, with those on at `after`
    /// where these are the `first`.
    Ahead { after: f64, until: f64, first: bool },
}

/// Where the lines of a film's own subtitles are, to read some of them beside the film.
pub trait LineIndex: Send + Sync {
    /// Whether it lists the lines of this track.
    fn knows(&self, track_id: u32) -> bool;
    /// The packets of those lines, in their order, read from `reader`, the film's file.
    fn read(
        &self,
        reader: Box<dyn ReadSeek>,
        track_id: u32,
        wanted: LinesWanted,
    ) -> Result<Vec<Packet>>;
}

/// What a film's index tells, where that came only after the film was opened
/// ([`Demuxer::index_later`]).
pub struct Indexed {
    pub keys: Option<demux::keys::KeyIndex>,
    pub spoken: Option<Spoken>,
    pub lines: Option<std::sync::Arc<dyn LineIndex>>,
}
/// Gives it once it is here; asked from time to time, and once more at most after that.
pub type IndexLater = Box<dyn Fn() -> Option<Indexed> + Send + Sync>;

/// One container chapter (Matroska Chapters, MP4 Nero `chpl`).
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterInfo {
    pub start_secs: f64,
    /// End time when the container stores one.
    pub end_secs: Option<f64>,
    /// Display title; may be empty.
    pub title: String,
}

/// One timed subtitle event, text already decoded to UTF-8.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub text: String,
}

/// Vertical placement of a text subtitle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleAlign {
    Top,
    Middle,
    #[default]
    Bottom,
}

/// Where a text subtitle sits on the video frame, beyond its vertical band
/// ([`SubtitleAlign`]): the ASS `\an` anchor, an explicit position, and the
/// margins. Distances are fractions of the frame width (`x`, left and right
/// margins) or height (`y`, vertical margin), so they do not depend on the
/// script's own resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubtitlePlacement {
    /// Numpad anchor as in ASS `\an`: 1-3 bottom, 4-6 middle, 7-9 top, each
    /// left, centre, right. 2 is the usual bottom centre.
    pub anchor: u8,
    /// Explicit `(x, y)` of the anchor point (`\pos`, the start of
    /// `\move`, a WebVTT line and position), as frame fractions.
    pub position: Option<[f32; 2]>,
    /// How tall the script wants the letters, from the top of the highest to
    /// the foot of the lowest, of a text it lays on the picture.
    pub size: Option<f32>,
    /// Left margin from the frame edge.
    pub margin_l: f32,
    /// Right margin from the frame edge.
    pub margin_r: f32,
    /// Margin from the top edge for top anchors and from the bottom edge
    /// for the others.
    pub margin_v: f32,
}

impl Default for SubtitlePlacement {
    fn default() -> Self {
        Self::from_anchor(2)
    }
}

impl SubtitlePlacement {
    /// A placement with only an anchor (1..=9; anything else is 2).
    pub fn from_anchor(anchor: u8) -> Self {
        Self {
            anchor: if (1..=9).contains(&anchor) { anchor } else { 2 },
            position: None,
            size: None,
            margin_l: 0.0,
            margin_r: 0.0,
            margin_v: 0.0,
        }
    }

    /// The vertical band of the anchor.
    pub fn align(&self) -> SubtitleAlign {
        match self.anchor {
            7..=9 => SubtitleAlign::Top,
            4..=6 => SubtitleAlign::Middle,
            _ => SubtitleAlign::Bottom,
        }
    }

    /// Horizontal anchor: 0 left, 1 centre, 2 right.
    pub fn horizontal(&self) -> u8 {
        (self.anchor.clamp(1, 9) - 1) % 3
    }
}

/// A run of subtitle text sharing one style. `\n` inside `text` is a line
/// break.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtitleSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// `0xRRGGBBAA` (straight alpha) when the subtitle sets a colour.
    pub color_rgba: Option<u32>,
}

/// The styled text on screen at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct StyledSubtitle {
    /// Plain text, identical to [`subs::SubtitleEngine::active_text_at`].
    pub text: String,
    /// Styled runs; their texts concatenated equal `text`.
    pub spans: Vec<SubtitleSpan>,
    pub align: SubtitleAlign,
    /// Anchor, explicit position and margins (see [`SubtitlePlacement`]);
    /// `align` is the band of its anchor, except where several cues of
    /// different anchors were merged into one block.
    pub placement: SubtitlePlacement,
}

/// A decoded bitmap subtitle (Blu-ray PGS) placed on the video frame.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleBitmap {
    /// Changes whenever the picture changes, so callers can cache uploads.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    /// Top-left corner in video coordinates.
    pub x: u32,
    pub y: u32,
    /// The video size the position refers to.
    pub video_width: u32,
    pub video_height: u32,
    /// Straight (non-premultiplied) RGBA8, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// The picture is flagged "forced" (foreign-language dialogue, signs):
    /// the PGS composition object flag or the DVD `FSTA_DSP` command.
    pub forced: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub duration_secs: f64,
    /// The selected (initially the default/first) video track.
    pub video: Option<VideoTrackInfo>,
    /// The selected (initially the default/first) audio track.
    pub audio: Option<AudioTrackInfo>,
    /// Every audio track in the container, in container order.
    pub audio_tracks: Vec<AudioTrackInfo>,
    /// Every subtitle track in the container, in container order.
    pub subtitle_tracks: Vec<SubtitleTrackInfo>,
    /// Container chapters, sorted by start time.
    pub chapters: Vec<ChapterInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

/// One compressed access unit as stored in the container.
#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub track_id: u32,
    pub kind: TrackKind,
    pub pts_secs: f64,
    pub dts_secs: f64,
    pub duration_secs: f64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Y plane followed by an interleaved half-resolution UV plane.
    Nv12,
    /// Tightly packed RGBA, stored in `y_plane`.
    Rgba8,
    /// 10-bit 4:2:0 semi-planar: Y plane of 16-bit little-endian samples with
    /// the value in the upper 10 bits, followed by an interleaved
    /// half-resolution plane of 16-bit LE U/V pairs (also upper 10 bits).
    /// Strides are in bytes.
    P010,
}

/// Where 4:2:0 chroma samples sit relative to luma (ITU-T H.273
/// `Chroma420SampleLocType`, the H.264 / HEVC VUI `chroma_sample_loc_type`).
/// The renderers sample chroma at this position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum ChromaLocation {
    /// Type 0: co-sited with the left luma column, centred vertically
    /// (MPEG-2, H.264 / HEVC default).
    #[default]
    Left,
    /// Type 1: centred both ways (MPEG-1, JPEG).
    Center,
    /// Type 2: co-sited with the top-left luma sample (UHD Blu-ray, AV1
    /// "colocated").
    TopLeft,
    /// Type 3: centred horizontally, on the top row.
    Top,
    /// Type 4: left column, bottom row.
    BottomLeft,
    /// Type 5: centred horizontally, on the bottom row.
    Bottom,
}

impl ChromaLocation {
    /// From an H.273 / VUI `chroma_sample_loc_type` (0..=5); anything
    /// else is the default type 0.
    pub fn from_h273(code: u32) -> Self {
        match code {
            1 => Self::Center,
            2 => Self::TopLeft,
            3 => Self::Top,
            4 => Self::BottomLeft,
            5 => Self::Bottom,
            _ => Self::Left,
        }
    }

    /// From AV1's `chroma_sample_position` (0 unknown, 1 vertical = type
    /// 0, 2 colocated = type 2).
    pub fn from_av1(position: u8) -> Self {
        if position == 2 {
            Self::TopLeft
        } else {
            Self::Left
        }
    }

    /// The H.273 code.
    pub fn h273(self) -> u32 {
        match self {
            Self::Left => 0,
            Self::Center => 1,
            Self::TopLeft => 2,
            Self::Top => 3,
            Self::BottomLeft => 4,
            Self::Bottom => 5,
        }
    }

    /// Position of the chroma sample from the top-left luma sample of its
    /// 2x2 block, in luma samples (`(0, 0.5)` for type 0).
    pub fn luma_offset(self) -> (f32, f32) {
        match self {
            Self::Left => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
            Self::TopLeft => (0.0, 0.0),
            Self::Top => (0.5, 0.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::Bottom => (0.5, 1.0),
        }
    }

    /// How far a renderer moves its chroma lookup, in chroma texels, from
    /// the position a centred (type 1) sample would have: a picture
    /// position maps to chroma texel coordinates `uv * size + shift`.
    /// Type 0 gives `(0.25, 0.0)`: a quarter texel right.
    pub fn texel_shift(self) -> (f32, f32) {
        let (x, y) = self.luma_offset();
        (0.25 - x / 2.0, 0.25 - y / 2.0)
    }
}

/// A decoded picture in system memory.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_secs: f64,
    pub format: PixelFormat,
    pub color_space: ColorSpace,
    pub transfer: TransferFunction,
    pub color_range: ColorRange,
    pub hdr_metadata: HdrMetadata,
    /// Sample aspect ratio as `(num, den)`; `(1, 1)` for square pixels.
    pub sar: (u32, u32),
    /// Clockwise display rotation in degrees.
    pub rotation_deg: u16,
    /// NV12/P010: luma plane. Rgba8: the whole tightly-packed RGBA image.
    pub y_plane: Vec<u8>,
    pub y_stride: u32,
    /// NV12/P010: interleaved chroma plane. Rgba8: empty.
    pub uv_plane: Vec<u8>,
    pub uv_stride: u32,
    /// Where the chroma samples sit (NV12 / P010).
    pub chroma_location: ChromaLocation,
    /// Dolby Vision reshaping of this picture, from its RPU (set by the
    /// engine for Dolby Vision HEVC streams; see
    /// [`bitstream::dovi_rpu::RpuTracker`]). Renderers apply it to
    /// [`ColorSpace::DolbyVisionIpt`] pictures; `None` keeps the plain
    /// IPT-PQ-c2 conversion.
    pub dovi: Option<std::sync::Arc<DoviReshape>>,
}

impl Drop for VideoFrame {
    fn drop(&mut self) {
        pool::recycle_plane(std::mem::take(&mut self.y_plane));
        pool::recycle_plane(std::mem::take(&mut self.uv_plane));
    }
}

/// Decoded PCM audio.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFrame {
    pub pts_secs: f64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved f32 samples in -1.0..=1.0.
    pub samples: Vec<f32>,
}

/// How the picture is scaled into the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FitMode {
    /// Letterbox: keep aspect ratio, whole picture visible.
    #[default]
    Fit,
    /// Keep aspect ratio, fill the window and crop overflow.
    Fill,
    /// Ignore aspect ratio and fill the window.
    Stretch,
}

/// Byte source a demuxer can read from: a local file or a network stream.
pub trait ReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

/// Container reader producing packets for the selected video/audio tracks.
pub trait Demuxer: Send {
    fn info(&self) -> &MediaInfo;
    /// Next packet in decode order; `Ok(None)` at end of stream.
    fn next_packet(&mut self) -> Result<Option<Packet>>;
    /// The next packet if it is there: a source read on a thread of its own
    /// answers at once ([`std::task::Poll::Pending`]: on its way, see
    /// [`Self::arrivals`]), any other is read now.
    fn poll_packet(&mut self) -> Result<std::task::Poll<Option<Packet>>> {
        self.next_packet().map(std::task::Poll::Ready)
    }
    /// Says when a packet came after [`Self::poll_packet`] had none. `None`
    /// for a source that never answers so.
    fn arrivals(&self) -> Option<veylo_base::channel::Receiver<()>> {
        None
    }
    /// Takes the source back from the thread that reads it, before a call
    /// that may wait here.
    fn hold(&mut self) {}
    /// That gave a read up half way: a seek comes before the next packet.
    fn needs_seek(&self) -> bool {
        false
    }
    /// Seek to the keyframe at or before `time_secs`.
    fn seek(&mut self, time_secs: f64) -> Result<()>;
    /// Where the key pictures are, when the container says so for all of them.
    fn key_index(&self) -> Option<demux::keys::KeyIndex> {
        None
    }
    /// When the lines of its subtitle tracks are shown, where the container says so.
    fn spoken(&self) -> Option<Spoken> {
        None
    }
    /// Where those lines are, to read some of them beside the film.
    fn line_index(&self) -> Option<std::sync::Arc<dyn LineIndex>> {
        None
    }
    /// The last three of a file that is played from its beginning while its index is still on its
    /// way: until it is here they say nothing, and this tells when.
    fn index_later(&self) -> Option<IndexLater> {
        None
    }
    /// A live stream still going on: opened again, its times start anew.
    fn is_live(&self) -> bool {
        false
    }
    /// Where it begins when nobody asks for another place: a live stream near
    /// its end.
    fn begins_at(&self) -> f64 {
        0.0
    }
    /// From where on a live stream can still be had, and where what it has so
    /// far ends, in its own times.
    fn live_begin(&self) -> Option<f64> {
        None
    }
    fn live_end(&self) -> Option<f64> {
        None
    }
    /// Where times leap ahead in the film without a gap in its packets, since
    /// the last seek: `(when, by how much)`. The film is that much further on
    /// from there (a part was cut out of a recording), and
    /// [`Demuxer::seek`] and the length go by that.
    fn holes(&self) -> Vec<(f64, f64)> {
        Vec::new()
    }
    /// The quality that plays, in bits a second, of a stream with several.
    fn quality(&self) -> Option<u64> {
        None
    }
    /// How far its streams are loaded, for one that loads ahead by itself:
    /// the least of them counts.
    fn reserves(&self) -> Vec<std::sync::Arc<demux::Reserve>> {
        Vec::new()
    }
    /// Switch audio output to the track with this id (from
    /// [`MediaInfo::audio_tracks`]). Default: no-op for single-track demuxers.
    fn select_audio_track(&mut self, _track_id: u32) -> Result<()> {
        Ok(())
    }
    /// Emit [`TrackKind::Subtitle`] packets for this track, or none for `None`.
    /// Default: no-op.
    fn select_subtitle_track(&mut self, _track_id: Option<u32>) -> Result<()> {
        Ok(())
    }
    /// Emit the packets of this subtitle track beside those of the selected one, or no longer.
    /// Default: only a container that holds its tracks side by side can.
    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        match track_id {
            Some(_) => Err(PlayerError::Demux("one subtitle track at a time".into())),
            None => Ok(()),
        }
    }
}

/// One plane of an exported DMA-BUF surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmaBufPlane {
    /// Byte offset of the plane within the buffer.
    pub offset: u32,
    /// Row pitch in bytes.
    pub pitch: u32,
    /// Which buffer it lies in: 0 the export's own, 1 its second one.
    pub object: u8,
}

/// The second buffer of an export whose planes do not lie in one.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmaBufObject {
    pub fd: std::os::fd::OwnedFd,
    /// DRM format modifier.
    pub modifier: u64,
}

/// A decoded surface exported as a DMA-BUF (e.g. via
/// `vaExportSurfaceHandle` with `VA_EXPORT_SURFACE_COMPOSED_LAYERS`).
///
/// DMA-BUFs exist on Linux only: elsewhere the type keeps its geometry
/// fields but has no `fd`, and no decoder produces one, so
/// [`ZeroCopyFrame`] and the zero-copy decoder hooks compile everywhere
/// without per-OS branches in their users.
#[derive(Debug)]
pub struct DmaBufExport {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc of the composed layer (e.g. `NV12`, `P010`).
    pub fourcc: u32,
    /// DRM format modifier.
    pub modifier: u64,
    #[cfg(target_os = "linux")]
    pub fd: std::os::fd::OwnedFd,
    /// Where chroma has a buffer of its own (NVIDIA's driver).
    #[cfg(target_os = "linux")]
    pub second: Option<DmaBufObject>,
    pub planes: Vec<DmaBufPlane>,
    /// Android: the picture is this `AHardwareBuffer` (MediaCodec rendering
    /// into an `AImageReader`) instead of a DMA-BUF; `planes` is empty and
    /// `width` x `height` is the buffer's (coded) size. Dropping it hands
    /// the buffer back to the decoder.
    #[cfg(target_os = "android")]
    pub hardware_buffer: Option<crate::hwdec::android_image::HardwareBufferImage>,
    /// Android direct-to-display output: the picture is still in this
    /// MediaCodec output buffer, which renders into the display's own
    /// window. The host presents it with
    /// [`crate::hwdec::mediacodec::direct::DirectLease::present_at`] instead
    /// of drawing it (`planes` is empty, no `hardware_buffer`); dropping it
    /// releases the buffer unrendered.
    #[cfg(target_os = "android")]
    pub direct: Option<crate::hwdec::mediacodec::direct::DirectLease>,
    /// Windows: the picture is this Direct3D 11 texture of the hardware
    /// decoder (NV12 / P010) on the device it shares with the presenter,
    /// instead of a DMA-BUF; `planes` is empty and `width` x `height` is
    /// the texture's (coded) size. Dropping it hands the texture back to
    /// the decoder.
    #[cfg(windows)]
    pub d3d11: Option<crate::hwdec::d3d11_windows::D3d11Picture>,
    /// macOS: the picture is this retained `CVPixelBuffer` (VideoToolbox's
    /// IOSurface) instead of a DMA-BUF; `planes` is empty. The host hands
    /// it to a system video layer, or copies it out
    /// ([`crate::hwdec::pixel_buffer_macos::copy_to_cpu`]) for a GPU
    /// renderer. Dropping it releases the buffer.
    #[cfg(target_os = "macos")]
    pub pixel_buffer: Option<crate::hwdec::pixel_buffer_macos::PixelBufferImage>,
}

/// A decoded hardware picture exported as a Linux DMA-BUF without copying
/// pixels to CPU memory (Linux only in practice; see [`DmaBufExport`]).
#[derive(Debug)]
pub struct ZeroCopyFrame {
    pub dmabuf: DmaBufExport,
    /// Visible (cropped) picture width in pixels.
    pub display_width: u32,
    /// Visible (cropped) picture height in pixels.
    pub display_height: u32,
    pub pts_secs: f64,
    pub format: PixelFormat,
    pub color_space: ColorSpace,
    pub transfer: TransferFunction,
    pub color_range: ColorRange,
    pub hdr_metadata: HdrMetadata,
    /// Sample aspect ratio as `(num, den)`; `(1, 1)` for square pixels.
    pub sar: (u32, u32),
    /// Clockwise display rotation in degrees.
    pub rotation_deg: u16,
    /// Top-left corner `(left, top)` of the visible picture in the coded
    /// surface (a conformance window / crop that does not start at the
    /// origin); `(0, 0)` for most pictures.
    pub crop_origin: (u32, u32),
    /// Where the chroma samples sit.
    pub chroma_location: ChromaLocation,
    /// Dolby Vision reshaping of this picture (see [`VideoFrame::dovi`]).
    pub dovi: Option<std::sync::Arc<DoviReshape>>,
    /// Set by the engine when the picture is interlaced and deinterlacing
    /// is on: the renderer rebuilds the picture from its fields, this one
    /// first (the GPU counterpart of the CPU filter in
    /// [`render::deinterlace`]). `None` draws the frame as it is.
    pub deinterlace: Option<render::deinterlace::FieldOrder>,
    /// Keeps the decoder from reusing the VA surface behind `dmabuf` while
    /// this frame is alive: the decoder holds the matching `Weak` and skips
    /// the surface until every clone of this lease is dropped. `None` for
    /// frames that do not come from a surface pool.
    pub surface_lease: Option<SurfaceLease>,
}

impl ZeroCopyFrame {
    /// Mark this frame as handed to the display side (frame channel,
    /// pending, on screen). The decoder may then briefly wait for its
    /// surface to come back instead of growing its pool (see
    /// [`SurfaceLease::mark_delivered`]).
    pub fn mark_delivered(&self) {
        if let Some(lease) = &self.surface_lease {
            lease.mark_delivered();
        }
    }
}

/// A live claim on the decoder surface behind a [`ZeroCopyFrame`]. The
/// surface is not decoded into again until every clone is dropped; the
/// last drop wakes a decoder waiting for it.
#[derive(Debug, Clone)]
pub struct SurfaceLease(std::sync::Arc<SurfaceLeaseInner>);

/// Signals lease drops to the decoder: a drop counter under a mutex plus
/// a condvar, shared by every lease of one decoder.
pub(crate) type LeaseNotify = std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>;

/// Shared state of one [`SurfaceLease`] and its clones.
#[derive(Debug)]
pub(crate) struct SurfaceLeaseInner {
    /// Set once the frame left the decode thread for the display side.
    /// Its own `Arc` so the decoder can read it without upgrading the
    /// lease's `Weak` (an upgrade whose temporary turned out to be the
    /// last reference would run [`Drop`] and lock `notify` re-entrantly).
    delivered: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The turn of its delivery among all pictures (0: not delivered).
    turn: std::sync::Arc<std::sync::atomic::AtomicU64>,
    notify: LeaseNotify,
}

impl SurfaceLease {
    /// A new, undelivered lease that signals `notify` when dropped.
    // Only VA-API surface pools hand out leases so far.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn new(notify: LeaseNotify) -> Self {
        Self(std::sync::Arc::new(SurfaceLeaseInner {
            delivered: Default::default(),
            turn: Default::default(),
            notify,
        }))
    }

    /// The decoder's handle: whether the lease is alive, and whether it
    /// was delivered.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn watch(
        &self,
    ) -> (
        std::sync::Weak<SurfaceLeaseInner>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        (
            std::sync::Arc::downgrade(&self.0),
            std::sync::Arc::clone(&self.0.delivered),
        )
    }

    /// When the frame was delivered, as a number that only grows from one
    /// delivery to the next (0: not yet).
    pub(crate) fn watch_turn(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        std::sync::Arc::clone(&self.0.turn)
    }

    /// The frame was handed to the display side, which drops it once the
    /// next one is there.
    pub fn mark_delivered(&self) {
        static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        self.0.turn.store(
            TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
            std::sync::atomic::Ordering::Release,
        );
        self.0
            .delivered
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for SurfaceLeaseInner {
    fn drop(&mut self) {
        // The `Arc`'s strong count is already 0 here, and a decoder checks
        // it holding this same mutex, so the wakeup cannot be lost.
        let mut drops = self.notify.0.lock().unwrap_or_else(|e| e.into_inner());
        *drops = drops.wrapping_add(1);
        self.notify.1.notify_all();
    }
}

/// Video decoder (hardware or software). Frames are returned in
/// presentation order as they become available.
pub trait VideoDecoder: Send {
    fn name(&self) -> &str;
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>>;
    /// Drain frames held back for reordering at end of stream.
    fn flush(&mut self) -> Result<Vec<VideoFrame>>;
    /// Drop all decoder state (e.g. after a seek).
    fn reset(&mut self) -> Result<()>;
    /// Decode a packet and export zero-copy DMA-BUF frames if supported by
    /// the backend. Returns `Ok(None)` when zero-copy export is unavailable
    /// (callers should fall back to [`VideoDecoder::decode`]).
    fn decode_dmabuf(&mut self, _packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
        Ok(None)
    }
    /// Drain remaining frames as zero-copy DMA-BUF exports at end of stream.
    /// Returns `Ok(None)` when zero-copy export is unavailable (callers should
    /// fall back to [`VideoDecoder::flush`]).
    fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
        Ok(None)
    }
    /// After an end-of-stream flush: whether the decoder still holds
    /// pictures it could not hand out yet (Android zero-copy output, whose
    /// image reader was full). The caller flushes again once its queue has
    /// room, and the stream has not ended before this turns `false`.
    fn has_pending_output(&self) -> bool {
        false
    }
    /// Hint that frames well before `floor_secs` only rebuild references
    /// for a seek and will not be displayed. Backends may skip non-reference
    /// pictures and skip syncing/exporting pre-floor surfaces.
    fn set_seek_floor(&mut self, _floor_secs: Option<f64>) {}
    /// How long before that floor its pictures still come out: a backend that
    /// keeps the last ones before a seek's target.
    fn seek_floor_margin(&self) -> f64 {
        0.0
    }
    /// Whether the first picture after a seek may be shown while the ones up
    /// to the target are decoded: it then comes out like any other, the
    /// floor being set only after it. Not for a backend that shows its
    /// pictures itself or lends out few of them.
    fn previews_seeks(&self) -> bool {
        false
    }
    /// After [`Self::decode`] / [`Self::decode_dmabuf`] turned a packet
    /// away (`WouldBlock`): `Some` when no picture can come before
    /// something outside the decoder changes (Android direct output whose
    /// window is gone), and how long to wait before asking again. `None`:
    /// it is only busy.
    fn held_retry(&self) -> Option<std::time::Duration> {
        None
    }
    /// How soon a packet turned away for want of room is offered again, for
    /// a backend that holds so many that a while makes no difference. `None`:
    /// very soon.
    fn input_retry(&self) -> Option<std::time::Duration> {
        None
    }
    /// The decoder was opened again in mid-film and knows nothing of what
    /// came before: the stream is to start over from where the film is. Asked
    /// after every packet, true once.
    fn restarted(&mut self) -> bool {
        false
    }
    /// Nobody sees the film for a while: what the system has few of (a
    /// hardware decoder, its buffers) goes back to it. A jump follows before
    /// the next packet.
    fn rest(&mut self) {}
    /// The stream's frame rate, which its headers did not say.
    fn set_frame_rate(&mut self, _fps: f64) {}
    /// The most pictures worth queueing when this backend lends out only a
    /// few output buffers at once. `None`: no such limit.
    fn picture_queue_limit(&self) -> Option<usize> {
        None
    }
    /// Such a backend (see [`Self::ahead_pictures`]) does not show anything
    /// yet: the time waits for it.
    fn holds_clock(&self) -> bool {
        false
    }
    /// Such a backend shows its first picture only once it holds several: it
    /// gets them while paused too.
    fn coming_up(&self) -> bool {
        false
    }

    /// The stream was entered where it has no whole picture and mends itself
    /// bit by bit (H.264 with a moving column of intra blocks): no picture
    /// comes before it has, and that is no sign of a decoder that hangs.
    fn refreshing(&self) -> bool {
        false
    }

    /// Whether the lines of interlaced video are taken out behind this
    /// backend (a television's own decoder and screen): no picture has to
    /// come as a copy for that.
    fn deinterlaces(&self) -> bool {
        false
    }

    /// How many pictures to hand over ahead of their time, for a backend
    /// that shows them itself and whose pictures here are empty (LG's
    /// pipeline): it sets the queue's depth, and a part of it is waited for
    /// before playback starts. `None`: real pictures, the usual queue.
    fn ahead_pictures(&self) -> Option<usize> {
        None
    }
    /// The clock runs (`true`) or is held: a pause, buffering, the end.
    fn set_playing(&mut self, _on: bool) {}
    /// The playback speed. `true`: what was handed over was laid out for the
    /// old one, and the stream has to start over from where it is.
    fn set_speed(&mut self, _speed: f64) -> bool {
        false
    }
    /// Whether this backend, on this stream, reads CPU frames back so
    /// slowly that software decoding would keep up better. Only a hint for
    /// the CPU-frame path ([`VideoDecoder::decode`] /
    /// [`VideoDecoder::flush`]); zero-copy output is unaffected. Backends
    /// answer `true` only when they positively know the stream is too
    /// heavy for their readback; `false` (the default) when unsure.
    fn prefer_software_for_cpu_frames(&self) -> bool {
        false
    }
}
