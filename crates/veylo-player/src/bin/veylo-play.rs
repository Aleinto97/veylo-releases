//! `veylo-play`: prototype Linux player entry point.
//!
//! ```text
//! veylo-play [--sub F] [--header H]... <file-or-url>   play in a window
//! veylo-play --probe-vaapi                             VA-API, DMA-BUF export and EGL import
//! veylo-play --test-pattern                            animated SDR colour bars (NV12)
//! veylo-play --test-hdr10                              animated HDR10 pattern (P010, PQ, BT.2020)
//! veylo-play [--sub F] [--header H]... --headless-decode <file-or-url>
//! veylo-play [--sub F] [--header H]... --headless-zerocopy <file-or-url>
//! veylo-play [--header H]... --bench <file-or-url> [--sw] [--secs N] [--json]
//! ```
//!
//! Interactive playback runs on [`PlayerEngine`]; the window only shows its
//! frames and sends keys. `--headless-zerocopy` decodes with VA-API, exports
//! every surface as a DMA-BUF and draws it on the GPU through EGL/GLES
//! without the pixels ever touching the CPU (only a small readback for the
//! report).
//!
//! Sources are local MP4, MKV/WebM and MPEG-TS files, HLS playlists (local
//! `.m3u8` or over HTTP), `file://` URLs or `http(s)://` URLs streamed with
//! Range requests. URLs (which may carry tokens in their
//! query) and header values are never printed, logged or put in the window
//! title: only the host and the file name are shown.

use std::fmt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use veylo_base::log;

use veylo_base::channel::{self, Receiver, RecvTimeoutError, Sender, TrySendError};
use veylo_base::error::{bail, Context};

use veylo_player::audio::AudioDecoder;
use veylo_player::diag::{decoder_label, PlaybackDiagnostics, Ring};
use veylo_player::engine::{
    EngineCommand, EngineConfig, EngineFrame, EngineState, PlayerEngine, PlayerHandle,
};
use veylo_player::render::dmabuf_egl::{self, DmaBufImportPath, EglDmaBufProbe, EglDmaBufRenderer};
use veylo_player::render::{self, PlayerCommand};
use veylo_player::subs::SubtitleEngine;
use veylo_player::{
    demux, hwdec, AudioTrackInfo, ColorSpace, Demuxer, DmaBufExport, FitMode, MediaInfo,
    PixelFormat, SubtitleTrackInfo, TrackKind, TransferFunction, VideoCodec, VideoFrame,
    ZeroCopyFrame,
};

const USAGE: &str = "usage:
  veylo-play [options] <file-or-url>                    play in a window
  veylo-play --probe-vaapi                              show VA-API, DMA-BUF export and EGL/GLES import
  veylo-play --test-pattern                             show animated SDR colour bars (NV12)
  veylo-play --test-hdr10                               show an animated HDR10 pattern (P010, PQ, BT.2020)
  veylo-play [options] --headless-decode <file-or-url>  decode without output and report stats
  veylo-play [options] --headless-zerocopy <file-or-url>
                                                        decode via VA-API DMA-BUF, draw every frame
                                                        zero-copy on the GPU (EGL/GLES), report stats
  veylo-play [options] --bench <file-or-url> [--sw] [--secs N] [--json]
                                                        play through the real engine (audio muted) into
                                                        a headless 60 Hz sink for N s (default 10) and
                                                        grade the playback quality; exit status 1 when
                                                        a target is missed

sources: MP4, MKV/WebM, MPEG-TS and HLS (.m3u8) as local files, file:// URLs,
         http:// or https:// URLs

options:
  --sub <path>            load an external .srt, .vtt or .ass subtitle file
  --header \"Name: Value\"  send this HTTP header to http(s) sources (repeatable)
  --sw                    --bench: software decoding only
  --secs <N>              --bench: seconds of playback to measure (default 10)
  --json                  --bench: print the result as JSON

keys: Space pause, Left/Right seek 5 s, F fit mode, A next audio track,
      S next subtitle track, V subtitles on/off, [ / ] speed, Q/Esc quit";

/// Frames in flight between the playback thread and the window.
const FRAME_CHANNEL_DEPTH: usize = 3;
/// Periodic status refresh (position); state changes are sent at once.
const STATUS_INTERVAL: Duration = Duration::from_millis(250);
/// `[` / `]` change the playback speed in these steps, within these bounds.
const SPEED_STEP: f64 = 0.25;
const MIN_PLAY_SPEED: f64 = 0.5;
const MAX_PLAY_SPEED: f64 = 2.0;
/// Size of the generated test patterns.
const TEST_PATTERN_SIZE: (u32, u32) = (1280, 720);

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

/// A media source and the options that apply to it.
#[derive(Clone, Default, PartialEq)]
struct SourceArgs {
    /// Local path or URL, exactly as given.
    input: String,
    /// Extra HTTP headers for http(s) sources (values may be credentials).
    headers: Vec<(String, String)>,
    /// External subtitle file.
    subtitle: Option<PathBuf>,
}

/// Shows only what is safe to log: the display name and header names.
impl fmt::Debug for SourceArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("SourceArgs")
            .field("source", &display_name(&self.input))
            .field("headers", &header_names)
            .field("subtitle", &self.subtitle)
            .finish()
    }
}

#[derive(Debug)]
enum Mode {
    ProbeVaapi,
    TestPattern,
    TestHdr10,
    HeadlessDecode(SourceArgs),
    HeadlessZeroCopy(SourceArgs),
    Bench(SourceArgs, BenchOptions),
    Play(SourceArgs),
    Help,
}

/// `--bench` settings.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BenchOptions {
    /// `--sw`: software decoders only.
    software: bool,
    /// `--secs`: playback seconds to measure.
    secs: f64,
    /// `--json`: machine-readable output.
    json: bool,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            software: false,
            secs: BENCH_DEFAULT_SECS,
            json: false,
        }
    }
}

fn set_input(input: &mut Option<String>, value: &str) -> veylo_base::error::Result<()> {
    if input.is_some() {
        // Neither value is echoed: either may be a URL with a token.
        bail!("more than one file or URL given\n\n{USAGE}");
    }
    *input = Some(value.to_string());
    Ok(())
}

/// Parses `Name: Value`. The value is never echoed in errors: it may be a
/// credential.
fn parse_header(raw: &str) -> veylo_base::error::Result<(String, String)> {
    let Some((name, value)) = raw.split_once(':') else {
        bail!("invalid --header: expected \"Name: Value\"");
    };
    let (name, value) = (name.trim(), value.trim());
    let token_char = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    if name.is_empty() || !name.bytes().all(token_char) {
        bail!("invalid --header name: expected \"Name: Value\"");
    }
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        bail!("invalid --header {name}: the value contains a line break");
    }
    Ok((name.to_string(), value.to_string()))
}

fn parse_args(args: &[String]) -> veylo_base::error::Result<Mode> {
    let mut standalone: Option<(&str, Mode)> = None;
    // `--headless-decode` or `--headless-zerocopy`.
    let mut headless: Option<&str> = None;
    let mut input: Option<String> = None;
    let mut headers = Vec::new();
    let mut subtitle: Option<PathBuf> = None;
    let mut bench = BenchOptions::default();
    // A `--bench`-only option seen (named in the error without `--bench`).
    let mut bench_option: Option<&str> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Mode::Help),
            flag @ ("--probe-vaapi" | "--test-pattern" | "--test-hdr10") => {
                if let Some((previous, _)) = &standalone {
                    bail!("{previous} and {flag} cannot be combined\n\n{USAGE}");
                }
                let mode = match flag {
                    "--probe-vaapi" => Mode::ProbeVaapi,
                    "--test-pattern" => Mode::TestPattern,
                    _ => Mode::TestHdr10,
                };
                standalone = Some((flag, mode));
            }
            flag @ ("--headless-decode" | "--headless-zerocopy" | "--bench") => {
                match headless {
                    Some(previous) if previous == flag => bail!("{flag} given twice\n\n{USAGE}"),
                    Some(previous) => bail!("{previous} and {flag} cannot be combined\n\n{USAGE}"),
                    None => {}
                }
                match it.next() {
                    Some(source) if !source.starts_with("--") => set_input(&mut input, source)?,
                    _ => bail!("{flag} needs a file or URL\n\n{USAGE}"),
                }
                headless = Some(flag);
            }
            flag @ ("--sw" | "--json") => {
                if flag == "--sw" {
                    bench.software = true;
                } else {
                    bench.json = true;
                }
                bench_option = Some(flag);
            }
            "--secs" => {
                let secs = it
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0 && *v <= 24.0 * 3600.0);
                let Some(secs) = secs else {
                    bail!("--secs needs a number of seconds above 0\n\n{USAGE}");
                };
                bench.secs = secs;
                bench_option = Some("--secs");
            }
            "--sub" => {
                let Some(path) = it.next() else {
                    bail!("--sub needs a subtitle file\n\n{USAGE}");
                };
                if subtitle.is_some() {
                    bail!("--sub given twice\n\n{USAGE}");
                }
                subtitle = Some(PathBuf::from(path));
            }
            "--header" => {
                let Some(raw) = it.next() else {
                    bail!("--header needs \"Name: Value\"\n\n{USAGE}");
                };
                headers.push(parse_header(raw)?);
            }
            other if other.starts_with('-') && other.len() > 1 => {
                // Only the option name: anything after '=' may be a secret.
                let name = other.split('=').next().unwrap_or(other);
                bail!("unrecognised option {name}\n\n{USAGE}");
            }
            other => set_input(&mut input, other)?,
        }
    }
    if let Some((flag, mode)) = standalone {
        if input.is_some()
            || headless.is_some()
            || !headers.is_empty()
            || subtitle.is_some()
            || bench_option.is_some()
        {
            bail!("{flag} takes no other arguments\n\n{USAGE}");
        }
        return Ok(mode);
    }
    if let Some(option) = bench_option.filter(|_| headless != Some("--bench")) {
        bail!("{option} only applies to --bench\n\n{USAGE}");
    }
    let Some(input) = input else {
        bail!("missing file or URL\n\n{USAGE}");
    };
    if !headers.is_empty() && !is_http_url(&input) {
        bail!("--header only applies to http:// and https:// sources");
    }
    let source = SourceArgs {
        input,
        headers,
        subtitle,
    };
    Ok(match headless {
        Some("--headless-zerocopy") => Mode::HeadlessZeroCopy(source),
        Some("--bench") => Mode::Bench(source, bench),
        Some(_) => Mode::HeadlessDecode(source),
        None => Mode::Play(source),
    })
}

fn has_scheme(source: &str, scheme: &str) -> bool {
    source
        .get(..scheme.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
}

fn is_http_url(source: &str) -> bool {
    has_scheme(source, "http://") || has_scheme(source, "https://")
}

/// A name safe for titles, logs and reports: the file name of a local path
/// or URL path (falling back to the host), never a query string,
/// credentials or the full URL.
fn display_name(input: &str) -> String {
    if is_http_url(input) || has_scheme(input, "file://") {
        let Ok(url) = veylo_base::url::Url::parse(input) else {
            return "stream".into();
        };
        return url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|segment| !segment.is_empty())
            .or_else(|| url.host_str())
            .unwrap_or("stream")
            .to_string();
    }
    Path::new(input)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| input.to_string())
}

/// `host[:port]` of an http(s) source.
fn source_host(input: &str) -> Option<String> {
    if !is_http_url(input) {
        return None;
    }
    let url = veylo_base::url::Url::parse(input).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

fn open_source(source: &SourceArgs) -> veylo_base::error::Result<Box<dyn Demuxer>> {
    let name = display_name(&source.input);
    if let Some(host) = source_host(&source.input) {
        log::info!("streaming {name} from {host}");
    }
    demux::open_source(&source.input, &source.headers).with_context(|| format!("opening {name}"))
}

fn load_external_subtitles(
    source: &SourceArgs,
) -> veylo_base::error::Result<Option<SubtitleEngine>> {
    let Some(path) = &source.subtitle else {
        return Ok(None);
    };
    let engine = SubtitleEngine::load_file(path)
        .with_context(|| format!("loading subtitles from {}", path.display()))?;
    Ok(Some(engine))
}

fn main() -> veylo_base::error::Result<()> {
    let most = std::env::var("VEYLO_LOG").ok();
    let most = most.and_then(|name| log::Level::named(&name));
    log::print(most.unwrap_or(log::Level::Warn));
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args)? {
        Mode::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Mode::ProbeVaapi => probe_vaapi(),
        Mode::TestPattern => test_pattern(Pattern::SdrBars),
        Mode::TestHdr10 => test_pattern(Pattern::Hdr10),
        Mode::HeadlessDecode(source) => headless_decode(&source),
        Mode::HeadlessZeroCopy(source) => headless_zerocopy(&source).map(|_| ()),
        Mode::Bench(source, options) => bench(&source, options),
        Mode::Play(source) => play(&source),
    }
}

// ---------------------------------------------------------------------------
// Shared formatting
// ---------------------------------------------------------------------------

/// The next speed in the `[` / `]` cycle: 0.25x steps within 0.5x..=2.0x.
fn stepped_speed(current: f64, faster: bool) -> f64 {
    let current = if current.is_finite() { current } else { 1.0 };
    let snapped = (current / SPEED_STEP).round() * SPEED_STEP;
    let next = if faster {
        snapped + SPEED_STEP
    } else {
        snapped - SPEED_STEP
    };
    next.clamp(MIN_PLAY_SPEED, MAX_PLAY_SPEED)
}

fn pixel_format_label(format: PixelFormat) -> &'static str {
    match format {
        PixelFormat::Nv12 => "NV12 8-bit",
        PixelFormat::P010 => "P010 10-bit",
        PixelFormat::Rgba8 => "RGBA 8-bit",
    }
}

fn transfer_label(transfer: TransferFunction) -> &'static str {
    match transfer {
        TransferFunction::Sdr => "SDR",
        TransferFunction::Pq => "PQ (HDR10)",
        TransferFunction::Hlg => "HLG",
    }
}

fn color_space_label(color_space: ColorSpace) -> &'static str {
    match color_space {
        ColorSpace::Bt709 => "BT.709",
        ColorSpace::Bt601 => "BT.601",
        ColorSpace::Bt2020 => "BT.2020",
        ColorSpace::DolbyVisionIpt => "DV-IPT",
    }
}

fn codec_label(codec: &VideoCodec) -> String {
    match codec {
        VideoCodec::H264 => "H.264".into(),
        VideoCodec::Hevc => "HEVC".into(),
        VideoCodec::Av1 => "AV1".into(),
        VideoCodec::Vp9 => "VP9".into(),
        VideoCodec::Unknown(name) => name.clone(),
    }
}

/// Window badge: codec, then bit depth and dynamic range once a frame has
/// been decoded, e.g. `HEVC 10-bit HDR10`.
fn video_badge(
    codec: Option<&VideoCodec>,
    picture: Option<(PixelFormat, TransferFunction)>,
) -> String {
    let Some(codec) = codec else {
        return "audio only".into();
    };
    let mut badge = codec_label(codec);
    if let Some((format, transfer)) = picture {
        let depth = match format {
            PixelFormat::P010 => "10-bit",
            PixelFormat::Nv12 | PixelFormat::Rgba8 => "8-bit",
        };
        let range = match transfer {
            TransferFunction::Sdr => "SDR",
            TransferFunction::Pq => "HDR10",
            TransferFunction::Hlg => "HLG",
        };
        badge = format!("{badge} {depth} {range}");
    }
    badge
}

/// `mm:ss` or `h:mm:ss`; `--:--` for unknown times.
fn format_clock(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".into();
    }
    let total = secs.floor() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Everything shown in the window title while playing.
struct StatusParts<'a> {
    position: f64,
    duration: f64,
    badge: &'a str,
    paused: bool,
    speed: f64,
    audio: Option<&'a str>,
    subtitles: Option<&'a str>,
    text: Option<&'a str>,
}

/// `00:12 / 01:45 | [HEVC 10-bit HDR10] | 1.00x | audio 1/2 Aac 2ch | subs 1/1 eng | "Line"`
fn format_status(parts: &StatusParts<'_>) -> String {
    let duration = if parts.duration.is_finite() && parts.duration > 0.0 {
        format_clock(parts.duration)
    } else {
        "--:--".into()
    };
    let mut fields = vec![
        format!("{} / {duration}", format_clock(parts.position)),
        format!("[{}]", parts.badge),
    ];
    if parts.paused {
        fields.push("paused".into());
    }
    fields.push(format!("{:.2}x", parts.speed));
    fields.extend(parts.audio.map(str::to_string));
    fields.extend(parts.subtitles.map(str::to_string));
    fields.extend(parts.text.map(|text| format!("\"{text}\"")));
    fields.join(" | ")
}

/// Sends status lines to the window: at most every [`STATUS_INTERVAL`]
/// unless forced, and never the same line twice in a row.
struct StatusThrottle {
    tx: Option<Sender<String>>,
    last_line: Option<String>,
    last_sent: Option<Instant>,
}

impl StatusThrottle {
    fn new(tx: Option<Sender<String>>) -> Self {
        Self {
            tx,
            last_line: None,
            last_sent: None,
        }
    }

    fn active(&self) -> bool {
        self.tx.is_some()
    }

    /// True when a periodic refresh is due.
    fn due(&self, now: Instant) -> bool {
        self.active()
            && self
                .last_sent
                .is_none_or(|at| now.duration_since(at) >= STATUS_INTERVAL)
    }

    fn send(&mut self, line: String, now: Instant) {
        self.last_sent = Some(now);
        if self.last_line.as_deref() == Some(line.as_str()) {
            return;
        }
        if let Some(tx) = &self.tx {
            if tx.send(line.clone()).is_err() {
                // The window is gone; stop building status lines.
                self.tx = None;
            }
        }
        self.last_line = Some(line);
    }
}

// ---------------------------------------------------------------------------
// --probe-vaapi
// ---------------------------------------------------------------------------

/// A DRM fourcc as text, e.g. `NV12`.
fn fourcc_name(fourcc: u32) -> String {
    let text: String = fourcc
        .to_le_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                char::from(b)
            } else {
                '?'
            }
        })
        .collect();
    text.trim_end().to_string()
}

/// A readable name for a DRM format modifier.
fn modifier_name(modifier: u64) -> String {
    const LINEAR: u64 = 0;
    const INVALID: u64 = 0x00ff_ffff_ffff_ffff;
    match modifier {
        LINEAR => "linear".into(),
        INVALID => "invalid/implicit".into(),
        _ => {
            let vendor = modifier >> 56;
            let code = modifier & 0x00ff_ffff_ffff_ffff;
            match (vendor, code) {
                (0x01, 1) => "Intel X-tiled".into(),
                (0x01, 2) => "Intel Y-tiled".into(),
                (0x01, 3) => "Intel Yf-tiled".into(),
                (0x01, 4..=8) => "Intel Y-tiled + CCS".into(),
                (0x01, 9) => "Intel Tile4".into(),
                (0x01, _) => "Intel tiled".into(),
                (0x02, _) => "AMD tiled".into(),
                (0x03, _) => "NVIDIA tiled".into(),
                _ => format!("vendor {vendor:#04x}"),
            }
        }
    }
}

fn describe_dmabuf(label: &str, export: &DmaBufExport) -> Vec<String> {
    let mut lines = vec![format!(
        "  {label}: {}x{} fourcc {} ({:#010x}), modifier {:#018x} ({}), {} plane(s)",
        export.width,
        export.height,
        fourcc_name(export.fourcc),
        export.fourcc,
        export.modifier,
        modifier_name(export.modifier),
        export.planes.len()
    )];
    for (i, plane) in export.planes.iter().enumerate() {
        lines.push(format!(
            "    plane {i}: offset {:>8}, pitch {:>6}",
            plane.offset, plane.pitch
        ));
    }
    lines
}

fn probe_vaapi() -> veylo_base::error::Result<()> {
    let info = hwdec::probe_vaapi().context("VA-API probe failed")?;
    println!("VA-API device : {}", info.device_path);
    println!("Driver vendor : {}", info.vendor);
    println!(
        "VA-API version: {}.{}",
        info.major_version, info.minor_version
    );
    println!("Profiles ({}):", info.profiles.len());
    for profile in &info.profiles {
        println!("  {profile}");
    }

    println!("DMA-BUF zero-copy export (vaExportSurfaceHandle, DRM PRIME 2):");
    let probes = [
        ("NV12 1280x720  ", hwdec::probe_vaapi_dmabuf()),
        (
            "P010 1920x1088 ",
            hwdec::probe_vaapi_dmabuf_with(PixelFormat::P010, 1920, 1088),
        ),
    ];
    for (label, result) in probes {
        match result {
            Ok(export) => {
                for line in describe_dmabuf(label.trim_end(), &export) {
                    println!("{line}");
                }
            }
            Err(e) => println!("  {}: not available ({e})", label.trim_end()),
        }
    }

    println!("EGL/GLES zero-copy import (headless context):");
    match dmabuf_egl::probe_egl_dmabuf() {
        Ok(probe) => {
            for line in describe_egl_probe(&probe) {
                println!("{line}");
            }
        }
        Err(e) => println!("  not available ({e})"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// --test-pattern / --test-hdr10
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pattern {
    /// NV12 SMPTE-style bars, BT.709 SDR.
    SdrBars,
    /// P010 BT.2020 PQ bars, luminance steps and a PQ ramp.
    Hdr10,
}

impl Pattern {
    fn title(self) -> &'static str {
        match self {
            Pattern::SdrBars => "Veylo test pattern",
            Pattern::Hdr10 => "Veylo HDR10 test pattern",
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Pattern::SdrBars => "NV12 8-bit SDR BT.709",
            Pattern::Hdr10 => "P010 10-bit HDR10 PQ BT.2020",
        }
    }

    fn frame(self, idx: u32) -> VideoFrame {
        let (w, h) = TEST_PATTERN_SIZE;
        match self {
            Pattern::SdrBars => render::generate_test_nv12_frame(w, h, idx),
            Pattern::Hdr10 => render::generate_test_p010_hdr10_frame(w, h, idx),
        }
    }
}

fn pattern_status(pattern: Pattern, idx: u32, speed: f64, paused: bool) -> String {
    let mut line = format!("[{}] frame {idx} | {speed:.2}x", pattern.badge());
    if paused {
        line.push_str(" | paused");
    }
    line
}

fn test_pattern(pattern: Pattern) -> veylo_base::error::Result<()> {
    let (frame_tx, frame_rx) = channel::bounded::<VideoFrame>(FRAME_CHANNEL_DEPTH);
    let (cmd_tx, cmd_rx) = channel::unbounded::<PlayerCommand>();
    let (status_tx, status_rx) = channel::unbounded::<String>();

    let producer = thread::Builder::new()
        .name("veylo-test-pattern".into())
        .spawn(move || test_pattern_loop(pattern, &frame_tx, &cmd_rx, Some(status_tx)))
        .context("spawning test-pattern thread")?;

    let result =
        render::run_window_with_status(pattern.title().into(), frame_rx, status_rx, cmd_tx);
    // run_window dropped the frame receiver and sent Quit (or the command
    // channel closed): the producer exits promptly.
    let _ = producer.join();
    result.context("window")
}

fn test_pattern_loop(
    pattern: Pattern,
    frame_tx: &Sender<VideoFrame>,
    cmd_rx: &Receiver<PlayerCommand>,
    status_tx: Option<Sender<String>>,
) {
    const BASE_FPS: f64 = 60.0;
    let mut paused = false;
    let mut speed = 1.0f64;
    let mut idx: u32 = 0;
    let mut next = Instant::now();
    let mut status = StatusThrottle::new(status_tx);
    let mut dirty = true;
    loop {
        let now = Instant::now();
        if dirty || status.due(now) {
            status.send(pattern_status(pattern, idx, speed, paused), now);
            dirty = false;
        }
        let timeout = next.saturating_duration_since(now);
        match cmd_rx.recv_timeout(timeout) {
            Ok(command) => {
                match command {
                    PlayerCommand::TogglePause => {
                        paused = !paused;
                        log::info!("test pattern {}", if paused { "paused" } else { "resumed" });
                    }
                    // The window applies the fit itself.
                    PlayerCommand::CycleFit => {}
                    PlayerCommand::SeekRelative(delta) => {
                        let frames = (delta * BASE_FPS).round() as i64;
                        idx = (i64::from(idx) + frames).clamp(0, i64::from(u32::MAX)) as u32;
                    }
                    PlayerCommand::NextAudioTrack
                    | PlayerCommand::NextSubtitleTrack
                    | PlayerCommand::ToggleSubtitles => {
                        log::info!("the test pattern has no audio or subtitle tracks");
                    }
                    PlayerCommand::SpeedUp => speed = stepped_speed(speed, true),
                    PlayerCommand::SpeedDown => speed = stepped_speed(speed, false),
                    PlayerCommand::Quit => return,
                }
                dirty = true;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        next += Duration::from_secs_f64(1.0 / (BASE_FPS * speed));
        // Never try to catch up a backlog (e.g. after a stall).
        let now = Instant::now();
        if next < now {
            next = now + Duration::from_secs_f64(1.0 / (BASE_FPS * speed));
        }
        if paused {
            continue;
        }
        let frame = pattern.frame(idx);
        idx = idx.wrapping_add(1);
        match frame_tx.try_send(frame) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// --headless-decode
// ---------------------------------------------------------------------------

/// Every audio track, falling back to the selected one for demuxers that
/// do not list them.
fn all_audio_tracks(info: &MediaInfo) -> Vec<AudioTrackInfo> {
    if info.audio_tracks.is_empty() {
        info.audio.iter().cloned().collect()
    } else {
        info.audio_tracks.clone()
    }
}

fn subtitle_track_desc(track: &SubtitleTrackInfo) -> String {
    let mut desc = format!("track {} {:?}", track.track_id, track.codec);
    if !track.lang.is_empty() {
        desc.push_str(&format!(" [{}]", track.lang));
    }
    if !track.title.is_empty() {
        desc.push_str(&format!(" \"{}\"", track.title));
    }
    desc
}

fn print_media_info(name: &str, host: Option<&str>, info: &MediaInfo) {
    println!("Source  : {name}");
    if let Some(host) = host {
        println!("Host    : {host} (HTTP range streaming)");
    }
    println!("Duration: {:.3} s", info.duration_secs);
    match &info.video {
        Some(v) => println!(
            "Video   : track {} {} {}x{} @ {:.3} fps",
            v.track_id,
            codec_label(&v.codec),
            v.width,
            v.height,
            v.fps
        ),
        None => println!("Video   : none"),
    }
    let audio_tracks = all_audio_tracks(info);
    if audio_tracks.is_empty() {
        println!("Audio   : none");
    } else {
        let selected = info.audio.as_ref().map(|a| a.track_id);
        println!("Audio   : {} track(s)", audio_tracks.len());
        for (i, a) in audio_tracks.iter().enumerate() {
            println!(
                "  {}. track {} {:?} {} Hz, {} ch{}",
                i + 1,
                a.track_id,
                a.codec,
                a.sample_rate,
                a.channels,
                if selected == Some(a.track_id) {
                    " (selected)"
                } else {
                    ""
                }
            );
        }
    }
    if info.subtitle_tracks.is_empty() {
        println!("Subtitle: none");
    } else {
        println!("Subtitle: {} track(s)", info.subtitle_tracks.len());
        for (i, track) in info.subtitle_tracks.iter().enumerate() {
            println!("  {}. {}", i + 1, subtitle_track_desc(track));
        }
    }
}

/// FNV-1a checksum and mean of the visible luma of `frame`.
fn luma_stats(frame: &VideoFrame) -> (u64, f64) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let stride = frame.y_stride as usize;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut sum: u64 = 0;
    let mut count: u64 = 0;
    for row in 0..h {
        let start = row * stride;
        match frame.format {
            PixelFormat::Nv12 => {
                let Some(line) = frame.y_plane.get(start..start + w) else {
                    break;
                };
                for &y in line {
                    hash = (hash ^ u64::from(y)).wrapping_mul(0x0100_0000_01b3);
                    sum += u64::from(y);
                }
                count += w as u64;
            }
            PixelFormat::P010 => {
                let Some(line) = frame.y_plane.get(start..start + w * 2) else {
                    break;
                };
                for px in line.as_chunks::<2>().0 {
                    // 10-bit sample in the upper bits; hash it, average on the 8-bit scale.
                    let y10 = u16::from_le_bytes([px[0], px[1]]) >> 6;
                    hash = (hash ^ u64::from(y10)).wrapping_mul(0x0100_0000_01b3);
                    sum += u64::from(y10 >> 2);
                }
                count += w as u64;
            }
            PixelFormat::Rgba8 => {
                let Some(line) = frame.y_plane.get(start..start + w * 4) else {
                    break;
                };
                for px in line.as_chunks::<4>().0 {
                    // BT.709 luma, full range.
                    let y = (0.2126 * f64::from(px[0])
                        + 0.7152 * f64::from(px[1])
                        + 0.0722 * f64::from(px[2]))
                    .round() as u64;
                    hash = (hash ^ y).wrapping_mul(0x0100_0000_01b3);
                    sum += y;
                }
                count += w as u64;
            }
        }
    }
    let mean = if count == 0 {
        0.0
    } else {
        sum as f64 / count as f64
    };
    (hash, mean)
}

/// Pixel format, transfer and matrix of a decoded picture.
type PictureKind = (PixelFormat, TransferFunction, ColorSpace);

fn picture_kind(frame: &VideoFrame) -> PictureKind {
    (frame.format, frame.transfer, frame.color_space)
}

fn picture_kind_label((format, transfer, color_space): PictureKind) -> String {
    format!(
        "{}, {}, {}",
        pixel_format_label(format),
        transfer_label(transfer),
        color_space_label(color_space)
    )
}

#[derive(Debug, Clone)]
struct FrameSummary {
    pts: f64,
    width: u32,
    height: u32,
    kind: PictureKind,
    checksum: u64,
    mean_luma: f64,
}

impl FrameSummary {
    fn of(frame: &VideoFrame) -> Self {
        let (checksum, mean_luma) = luma_stats(frame);
        Self {
            pts: frame.pts_secs,
            width: frame.width,
            height: frame.height,
            kind: picture_kind(frame),
            checksum,
            mean_luma,
        }
    }

    fn print(&self, label: &str) {
        println!(
            "  {label:<5} frame: pts {:.3} s, {}x{} {}, mean luma {:.2}, checksum {:016x}",
            self.pts,
            self.width,
            self.height,
            picture_kind_label(self.kind),
            self.mean_luma,
            self.checksum
        );
    }
}

#[derive(Debug, Default)]
struct VideoStats {
    frames: u64,
    first: Option<FrameSummary>,
    last: Option<FrameSummary>,
    /// Most recent decoded frame; summarised once in [`Self::finish`] so
    /// `--headless-decode` does not hash every frame's luma plane.
    last_frame: Option<VideoFrame>,
    /// Frame count per picture kind, in order of first appearance.
    kinds: Vec<(PictureKind, u64)>,
}

impl VideoStats {
    fn add(&mut self, mut frames: Vec<VideoFrame>) {
        if frames.is_empty() {
            return;
        }
        for frame in &frames {
            self.frames += 1;
            if self.first.is_none() {
                self.first = Some(FrameSummary::of(frame));
            }
            let kind = picture_kind(frame);
            match self.kinds.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, count)) => *count += 1,
                None => self.kinds.push((kind, 1)),
            }
        }
        self.last_frame = frames.pop();
    }

    fn finish(&mut self) {
        if let Some(frame) = self.last_frame.take() {
            self.last = Some(FrameSummary::of(&frame));
        }
    }
}

#[derive(Debug, Default)]
struct HeadlessReport {
    decoder: Option<String>,
    video_packets: u64,
    video: VideoStats,
    audio_decoded: bool,
    audio_packets: u64,
    audio_frames: u64,
    audio_samples: u64,
    audio_secs: f64,
    subtitle_track: Option<SubtitleTrackInfo>,
    subtitle_packets: u64,
    subtitle_cues: usize,
    elapsed: f64,
}

impl HeadlessReport {
    fn print(&self) {
        if let Some(decoder) = &self.decoder {
            println!("Decoder : {decoder}");
        }
        println!("Decode summary ({:.3} s wall clock):", self.elapsed);
        if self.decoder.is_some() {
            let fps = if self.elapsed > 0.0 {
                self.video.frames as f64 / self.elapsed
            } else {
                0.0
            };
            println!(
                "  video: {} packets -> {} frames, {fps:.1} fps decoded",
                self.video_packets, self.video.frames
            );
            for (kind, count) in &self.video.kinds {
                println!(
                    "  video format: {} ({count} frames)",
                    picture_kind_label(*kind)
                );
            }
            if let Some(first) = &self.video.first {
                first.print("first");
            }
            if let Some(last) = &self.video.last {
                last.print("last");
            }
        }
        if self.audio_decoded {
            println!(
                "  audio: {} packets -> {} frames, {} samples/channel ({:.3} s)",
                self.audio_packets, self.audio_frames, self.audio_samples, self.audio_secs
            );
        }
        if let Some(track) = &self.subtitle_track {
            println!(
                "  subtitles: {}: {} packets -> {} cues",
                subtitle_track_desc(track),
                self.subtitle_packets,
                self.subtitle_cues
            );
        }
    }
}

/// Decodes every packet of the selected video and audio tracks and of the
/// first subtitle track, without output.
fn decode_all(
    demuxer: &mut dyn Demuxer,
    info: &MediaInfo,
) -> veylo_base::error::Result<HeadlessReport> {
    let mut report = HeadlessReport::default();
    let mut video_dec = match &info.video {
        Some(track) => {
            let dec = hwdec::create_video_decoder(track).context("creating video decoder")?;
            report.decoder = Some(dec.name().to_string());
            Some(dec)
        }
        None => None,
    };
    let mut audio_dec = match &info.audio {
        Some(track) => match AudioDecoder::new(track) {
            Ok(dec) => Some(dec),
            Err(e) => {
                println!("Audio   : not decoded ({e})");
                None
            }
        },
        None => None,
    };
    report.audio_decoded = audio_dec.is_some();
    let subtitle_track = info.subtitle_tracks.first().cloned();
    if let Some(track) = &subtitle_track {
        demuxer
            .select_subtitle_track(Some(track.track_id))
            .context("selecting subtitle track")?;
    }
    let mut subtitles = SubtitleEngine::new();

    let started = Instant::now();
    while let Some(packet) = demuxer.next_packet().context("demuxing")? {
        match packet.kind {
            TrackKind::Video => {
                if let Some(dec) = video_dec.as_mut() {
                    report.video_packets += 1;
                    let frames = dec.decode(&packet).with_context(|| {
                        format!("decoding video packet at {:.3} s", packet.pts_secs)
                    })?;
                    report.video.add(frames);
                }
            }
            TrackKind::Audio => {
                if let Some(dec) = audio_dec.as_mut() {
                    report.audio_packets += 1;
                    let frames = dec.decode(&packet).with_context(|| {
                        format!("decoding audio packet at {:.3} s", packet.pts_secs)
                    })?;
                    for frame in frames {
                        report.audio_frames += 1;
                        let ch = u64::from(frame.channels.max(1));
                        let per_channel = frame.samples.len() as u64 / ch;
                        report.audio_samples += per_channel;
                        if frame.sample_rate > 0 {
                            report.audio_secs += per_channel as f64 / f64::from(frame.sample_rate);
                        }
                    }
                }
            }
            TrackKind::Subtitle => {
                if let Some(track) = subtitle_track
                    .as_ref()
                    .filter(|t| t.track_id == packet.track_id)
                {
                    report.subtitle_packets += 1;
                    subtitles.push_packet(&track.codec, &packet);
                }
            }
        }
    }
    if let Some(dec) = video_dec.as_mut() {
        report
            .video
            .add(dec.flush().context("flushing video decoder")?);
    }
    report.elapsed = started.elapsed().as_secs_f64();
    report.video.finish();
    report.subtitle_cues = subtitles.cue_count();
    report.subtitle_track = subtitle_track;
    Ok(report)
}

fn headless_decode(source: &SourceArgs) -> veylo_base::error::Result<()> {
    let external = load_external_subtitles(source)?;
    let mut demuxer = open_source(source)?;
    let info = demuxer.info().clone();
    print_media_info(
        &display_name(&source.input),
        source_host(&source.input).as_deref(),
        &info,
    );
    if let (Some(path), Some(engine)) = (&source.subtitle, &external) {
        println!(
            "External: {} cues from {}",
            engine.cue_count(),
            display_name(&path.to_string_lossy())
        );
    }
    let report = decode_all(demuxer.as_mut(), &info)?;
    report.print();
    Ok(())
}

// ---------------------------------------------------------------------------
// --headless-zerocopy
// ---------------------------------------------------------------------------

/// Largest offscreen target of `--headless-zerocopy`: big enough to check
/// the picture, small enough that the per-frame readback stays cheap.
const ZEROCOPY_MAX_TARGET: (u32, u32) = (640, 360);

/// The offscreen target for a `width` x `height` picture: its own size,
/// scaled down (aspect kept) to fit [`ZEROCOPY_MAX_TARGET`].
fn zerocopy_target_size(width: u32, height: u32) -> (u32, u32) {
    let (max_w, max_h) = ZEROCOPY_MAX_TARGET;
    if width == 0 || height == 0 {
        return ZEROCOPY_MAX_TARGET;
    }
    let scale = (f64::from(max_w) / f64::from(width))
        .min(f64::from(max_h) / f64::from(height))
        .min(1.0);
    let scaled = |v: u32, max: u32| ((f64::from(v) * scale).round() as u32).clamp(1, max);
    (scaled(width, max_w), scaled(height, max_h))
}

fn import_path_label(path: Option<DmaBufImportPath>) -> &'static str {
    match path {
        Some(DmaBufImportPath::TwoPlaneTexture2D) => "TwoPlane",
        Some(DmaBufImportPath::ExternalOes) => "ExternalOes",
        Some(DmaBufImportPath::HardwareBufferYuv) => "AHardwareBuffer YUV",
        Some(DmaBufImportPath::HardwareBufferExternal) => "AHardwareBuffer driver YUV",
        None => "none",
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// The EGL / GLES half of `--probe-vaapi`.
fn describe_egl_probe(probe: &EglDmaBufProbe) -> Vec<String> {
    let ready = probe.has_dmabuf_import && (probe.has_external_oes || probe.has_r16_norm);
    vec![
        format!("  EGL platform : {}", probe.egl_platform),
        format!("  EGL vendor   : {}", probe.egl_vendor),
        format!("  EGL version  : {}", probe.egl_version),
        format!("  GL renderer  : {}", probe.gl_renderer),
        format!("  GL version   : {}", probe.gl_version),
        format!(
            "  EGL_EXT_image_dma_buf_import          : {}",
            yes_no(probe.has_dmabuf_import)
        ),
        format!(
            "  EGL_EXT_image_dma_buf_import_modifiers: {}",
            yes_no(probe.has_dmabuf_modifiers)
        ),
        format!(
            "  GL_OES_EGL_image_external (OES)       : {}",
            yes_no(probe.has_external_oes)
        ),
        format!(
            "  GL_EXT_texture_norm16 (P010 two-plane): {}",
            yes_no(probe.has_r16_norm)
        ),
        format!(
            "  zero-copy VA-API -> GPU: {}",
            if !probe.has_dmabuf_import {
                "unavailable (no DMA-BUF import)"
            } else if ready {
                "ready (NV12 + P010)"
            } else {
                "NV12 only (no OES and no R16 for P010)"
            }
        ),
    ]
}

/// Checksum, brightness and coverage of a tightly packed RGBA8 picture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RgbaStats {
    /// FNV-1a over the RGB bytes (alpha is always opaque).
    checksum: u64,
    /// Mean BT.709 luma of the gamma-encoded pixels, 0..=255.
    mean_brightness: f64,
    /// Share of pixels with any channel above 16 (not black).
    non_black: f64,
}

fn rgba_stats(rgba: &[u8]) -> RgbaStats {
    let mut checksum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut sum = 0.0f64;
    let mut lit: u64 = 0;
    let mut count: u64 = 0;
    for px in rgba.as_chunks::<4>().0 {
        for &c in &px[..3] {
            checksum = (checksum ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3);
        }
        sum += 0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]);
        if px[..3].iter().any(|&c| c > 16) {
            lit += 1;
        }
        count += 1;
    }
    let share = |v: f64| if count == 0 { 0.0 } else { v / count as f64 };
    RgbaStats {
        checksum,
        mean_brightness: share(sum),
        non_black: share(lit as f64),
    }
}

/// How a decoded surface reached the GPU.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ZeroCopyFormat {
    fourcc: u32,
    modifier: u64,
    planes: usize,
    kind: PictureKind,
    import: Option<DmaBufImportPath>,
}

impl ZeroCopyFormat {
    fn label(&self) -> String {
        format!(
            "{} ({:#010x}) modifier {:#018x} ({}), {} plane(s), {}, import {}",
            fourcc_name(self.fourcc),
            self.fourcc,
            self.modifier,
            modifier_name(self.modifier),
            self.planes,
            picture_kind_label(self.kind),
            import_path_label(self.import)
        )
    }
}

/// One zero-copy frame as decoded and as the GPU drew it.
#[derive(Debug, Clone, PartialEq)]
struct ZeroCopySummary {
    pts: f64,
    /// Visible size.
    width: u32,
    height: u32,
    /// Allocated (padded) surface size.
    surface: (u32, u32),
    format: ZeroCopyFormat,
    rgba: RgbaStats,
}

impl ZeroCopySummary {
    fn print(&self, label: &str) {
        println!(
            "  {label:<5} frame: pts {:.3} s, {}x{} (surface {}x{}) {}, import {}, \
             RGBA mean brightness {:.2}, non-black {:.1}%, checksum {:016x}",
            self.pts,
            self.width,
            self.height,
            self.surface.0,
            self.surface.1,
            fourcc_name(self.format.fourcc),
            import_path_label(self.format.import),
            self.rgba.mean_brightness,
            self.rgba.non_black * 100.0,
            self.rgba.checksum
        );
    }
}

#[derive(Debug, Default)]
struct ZeroCopyReport {
    decoder: String,
    gpu: EglDmaBufProbe,
    /// Offscreen RGBA8 target every frame is drawn into.
    target: (u32, u32),
    video_packets: u64,
    /// Audio and subtitle packets read past (not decoded in this mode).
    other_packets: u64,
    frames: u64,
    first: Option<ZeroCopySummary>,
    last: Option<ZeroCopySummary>,
    /// Frame count per DMA-BUF layout, in order of first appearance.
    formats: Vec<(ZeroCopyFormat, u64)>,
    /// Time spent in the decoder (incl. DMA-BUF export).
    decode_secs: f64,
    /// Time spent importing, drawing and reading back on the GPU.
    render_secs: f64,
    /// Most EGL images alive after any frame (0: none leaked).
    peak_live_egl_images: usize,
    /// EGL images alive after the whole run.
    live_egl_images: usize,
    elapsed: f64,
}

impl ZeroCopyReport {
    fn fps(&self) -> f64 {
        if self.elapsed > 0.0 {
            self.frames as f64 / self.elapsed
        } else {
            0.0
        }
    }

    fn print(&self) {
        println!("Decoder : {}", self.decoder);
        println!(
            "GPU     : {} ({}, EGL {} on {})",
            self.gpu.gl_renderer, self.gpu.gl_version, self.gpu.egl_version, self.gpu.egl_platform
        );
        println!(
            "Target  : {}x{} RGBA8 offscreen framebuffer, fit, every frame read back",
            self.target.0, self.target.1
        );
        println!(
            "Zero-copy summary ({:.3} s wall clock, VA-API -> DMA-BUF -> EGLImage -> GLES):",
            self.elapsed
        );
        println!(
            "  video: {} packets -> {} frames decoded + GPU-rendered zero-copy, {:.1} fps",
            self.video_packets,
            self.frames,
            self.fps()
        );
        println!(
            "  time : decode + export {:.3} s, GPU import + draw + readback {:.3} s",
            self.decode_secs, self.render_secs
        );
        if self.other_packets > 0 {
            println!(
                "  other: {} audio/subtitle packets skipped",
                self.other_packets
            );
        }
        for (format, count) in &self.formats {
            println!("  dmabuf: {} ({count} frames)", format.label());
        }
        if let Some(first) = &self.first {
            first.print("first");
        }
        if let Some(last) = &self.last {
            last.print("last");
        }
        println!(
            "  EGL images alive: {} after the run (peak {} between frames)",
            self.live_egl_images, self.peak_live_egl_images
        );
    }
}

/// Decodes every video packet of `demuxer` as DMA-BUF exports and draws each
/// one through `renderer` into an offscreen target. Fails when the decoder
/// cannot export a frame zero-copy: there is no CPU fallback here.
fn zerocopy_all(
    demuxer: &mut dyn Demuxer,
    info: &MediaInfo,
    renderer: &mut EglDmaBufRenderer,
) -> veylo_base::error::Result<ZeroCopyReport> {
    let Some(track) = &info.video else {
        bail!("no video track to decode");
    };
    let mut decoder = hwdec::create_video_decoder(track).context("creating video decoder")?;
    let target = zerocopy_target_size(track.width, track.height);
    let mut report = ZeroCopyReport {
        decoder: decoder.name().to_string(),
        gpu: renderer.info().clone(),
        target,
        ..ZeroCopyReport::default()
    };
    // The newest frame's RGBA, summarised once the run is over.
    let mut last: Option<(ZeroCopySummary, Vec<u8>)> = None;

    let mut draw = |frames: Vec<ZeroCopyFrame>,
                    report: &mut ZeroCopyReport,
                    renderer: &mut EglDmaBufRenderer|
     -> veylo_base::error::Result<()> {
        for frame in frames {
            let started = Instant::now();
            let rgba = renderer
                .render_dmabuf_to_fbo(&frame, target.0, target.1, FitMode::Fit)
                .with_context(|| format!("GPU zero-copy draw at {:.3} s", frame.pts_secs))?;
            report.render_secs += started.elapsed().as_secs_f64();
            report.peak_live_egl_images =
                report.peak_live_egl_images.max(renderer.live_egl_images());
            report.frames += 1;
            let format = ZeroCopyFormat {
                fourcc: frame.dmabuf.fourcc,
                modifier: frame.dmabuf.modifier,
                planes: frame.dmabuf.planes.len(),
                kind: (frame.format, frame.transfer, frame.color_space),
                import: renderer.import_path(frame.format),
            };
            match report.formats.iter_mut().find(|(f, _)| *f == format) {
                Some((_, count)) => *count += 1,
                None => report.formats.push((format, 1)),
            }
            let summary = ZeroCopySummary {
                pts: frame.pts_secs,
                width: frame.display_width,
                height: frame.display_height,
                surface: (frame.dmabuf.width, frame.dmabuf.height),
                format,
                rgba: RgbaStats {
                    checksum: 0,
                    mean_brightness: 0.0,
                    non_black: 0.0,
                },
            };
            if report.first.is_none() {
                report.first = Some(ZeroCopySummary {
                    rgba: rgba_stats(&rgba),
                    ..summary.clone()
                });
            }
            last = Some((summary, rgba));
            // `frame` drops here, closing its DMA-BUF fd.
        }
        Ok(())
    };

    let no_export = |name: &str| {
        veylo_base::error!(
            "{name} cannot export DMA-BUF frames for this stream: zero-copy unavailable"
        )
    };
    let started = Instant::now();
    while let Some(packet) = demuxer.next_packet().context("demuxing")? {
        if packet.kind != TrackKind::Video {
            report.other_packets += 1;
            continue;
        }
        report.video_packets += 1;
        let decode_started = Instant::now();
        let frames = decoder
            .decode_dmabuf(&packet)
            .with_context(|| format!("decoding video packet at {:.3} s", packet.pts_secs))?
            .ok_or_else(|| no_export(decoder.name()))?;
        report.decode_secs += decode_started.elapsed().as_secs_f64();
        draw(frames, &mut report, renderer)?;
    }
    let decode_started = Instant::now();
    let frames = decoder
        .flush_dmabuf()
        .context("flushing video decoder")?
        .ok_or_else(|| no_export(decoder.name()))?;
    report.decode_secs += decode_started.elapsed().as_secs_f64();
    draw(frames, &mut report, renderer)?;
    report.elapsed = started.elapsed().as_secs_f64();
    report.live_egl_images = renderer.live_egl_images();
    report.last = last.map(|(summary, rgba)| ZeroCopySummary {
        rgba: rgba_stats(&rgba),
        ..summary
    });
    Ok(report)
}

fn headless_zerocopy(source: &SourceArgs) -> veylo_base::error::Result<ZeroCopyReport> {
    let external = load_external_subtitles(source)?;
    let mut demuxer = open_source(source)?;
    let info = demuxer.info().clone();
    print_media_info(
        &display_name(&source.input),
        source_host(&source.input).as_deref(),
        &info,
    );
    if let (Some(path), Some(engine)) = (&source.subtitle, &external) {
        println!(
            "External: {} cues from {}",
            engine.cue_count(),
            display_name(&path.to_string_lossy())
        );
    }
    let mut renderer =
        EglDmaBufRenderer::new_headless().context("creating the EGL/GLES zero-copy renderer")?;
    let report = zerocopy_all(demuxer.as_mut(), &info, &mut renderer)?;
    report.print();
    if report.frames == 0 {
        bail!("no video frame was decoded");
    }
    Ok(report)
}

// ---------------------------------------------------------------------------
// Interactive playback (PlayerEngine)
// ---------------------------------------------------------------------------

fn engine_config(source: &SourceArgs) -> EngineConfig {
    EngineConfig {
        headers: source.headers.clone(),
        external_sub: source.subtitle.clone(),
        // The window uploads system-memory frames (wgpu).
        prefer_dmabuf: false,
        enable_audio_output: true,
        ..EngineConfig::new(source.input.clone())
    }
}

/// Prints what the engine opened (its first state is complete at once).
fn print_engine_info(name: &str, host: Option<&str>, state: &EngineState) {
    println!("Source  : {name}");
    if let Some(host) = host {
        println!("Host    : {host} (HTTP range streaming)");
    }
    println!("Duration: {:.3} s", state.duration_secs);
    if state.codec.is_empty() {
        println!("Video   : none");
    } else {
        println!(
            "Video   : {} {}x{} via {}",
            codec_label(&engine_codec(&state.codec)),
            state.width,
            state.height,
            state.hwdec
        );
    }
    println!("Audio   : {} track(s)", state.audio_tracks.len());
    println!("Subtitle: {} track(s)", state.subtitle_tracks.len());
}

fn play(source: &SourceArgs) -> veylo_base::error::Result<()> {
    let name = display_name(&source.input);
    // Check the --sub file up front: the engine would only report it in its state.
    if let Some(engine) = load_external_subtitles(source)? {
        println!("External: {} subtitle cues", engine.cue_count());
    }
    if let Some(host) = source_host(&source.input) {
        log::info!("streaming {name} from {host}");
    }
    let (handle, engine_frames, engine_states) =
        PlayerEngine::start(engine_config(source)).with_context(|| format!("opening {name}"))?;
    print_engine_info(
        &name,
        source_host(&source.input).as_deref(),
        &handle.state(),
    );

    let (frame_tx, frame_rx) = channel::bounded::<VideoFrame>(FRAME_CHANNEL_DEPTH);
    let (cmd_tx, cmd_rx) = channel::unbounded::<PlayerCommand>();
    let (status_tx, status_rx) = channel::unbounded::<String>();

    let bridge = EngineBridge::new(handle, engine_frames, engine_states, frame_tx, cmd_rx)
        .with_status(status_tx);
    let worker = thread::Builder::new()
        .name("veylo-engine-bridge".into())
        .spawn(move || bridge.run())
        .context("spawning playback thread")?;

    // winit (Wayland in particular) requires the event loop on the main thread.
    let window_result =
        render::run_window_with_status(format!("Veylo — {name}"), frame_rx, status_rx, cmd_tx);
    let playback_result = worker
        .join()
        .map_err(|_| veylo_base::error!("playback thread panicked"))?;
    window_result.context("window")?;
    playback_result
}

/// The engine's codec name (`h264`, `hevc`, ...) as a [`VideoCodec`].
fn engine_codec(codec: &str) -> VideoCodec {
    match codec {
        "h264" => VideoCodec::H264,
        "hevc" => VideoCodec::Hevc,
        "av1" => VideoCodec::Av1,
        "vp9" => VideoCodec::Vp9,
        other => VideoCodec::Unknown(other.to_string()),
    }
}

/// The engine's pixel format name (`nv12`, `p010`, `rgba8`).
fn engine_pixel_format(format: &str) -> Option<PixelFormat> {
    match format {
        "nv12" => Some(PixelFormat::Nv12),
        "p010" => Some(PixelFormat::P010),
        "rgba8" => Some(PixelFormat::Rgba8),
        _ => None,
    }
}

fn engine_audio_label(state: &EngineState) -> Option<String> {
    let id = state.selected_audio_id?;
    let index = state.audio_tracks.iter().position(|t| t.track_id == id)?;
    let track = &state.audio_tracks[index];
    Some(format!(
        "audio {}/{} {:?} {}ch",
        index + 1,
        state.audio_tracks.len(),
        track.codec,
        track.channels
    ))
}

fn engine_subtitle_label(state: &EngineState) -> Option<String> {
    if !state.has_external_subtitle && state.subtitle_tracks.is_empty() {
        return None;
    }
    let embedded = state.selected_subtitle_id.and_then(|id| {
        let index = state
            .subtitle_tracks
            .iter()
            .position(|t| t.track_id == id)?;
        Some((index, &state.subtitle_tracks[index]))
    });
    let mut label = if state.using_external_subtitle {
        "subs external".to_string()
    } else if let Some((index, track)) = embedded {
        let mut label = format!("subs {}/{}", index + 1, state.subtitle_tracks.len());
        if !track.lang.is_empty() {
            label.push(' ');
            label.push_str(&track.lang);
        }
        label
    } else {
        return Some("subs off".into());
    };
    if !state.subtitle_enabled {
        label.push_str(" (hidden)");
    }
    Some(label)
}

/// The window status line for an engine state, e.g.
/// `00:12 / 01:45 | [HEVC 10-bit HDR10] | 1.00x | audio 1/2 Aac 2ch | subs 1/1 eng | "Line"`.
fn engine_status_line(state: &EngineState) -> String {
    let badge = if state.codec.is_empty() {
        video_badge(None, None)
    } else {
        let picture = engine_pixel_format(&state.pixel_format).map(|f| (f, state.transfer));
        video_badge(Some(&engine_codec(&state.codec)), picture)
    };
    let audio = engine_audio_label(state);
    let subtitles = engine_subtitle_label(state);
    let text = state
        .subtitle_text
        .as_deref()
        .filter(|_| state.subtitle_enabled);
    let mut line = format_status(&StatusParts {
        position: state.position_secs,
        duration: state.duration_secs,
        badge: &badge,
        paused: state.paused,
        speed: state.speed,
        audio: audio.as_deref(),
        subtitles: subtitles.as_deref(),
        text,
    });
    if state.ended {
        line.push_str(" | ended");
    }
    line
}

/// The engine command for a window key, given the speed in effect. `None`
/// for keys the window handles itself (fit mode).
fn engine_command(cmd: PlayerCommand, speed: f64) -> Option<EngineCommand> {
    Some(match cmd {
        PlayerCommand::TogglePause => EngineCommand::TogglePause,
        PlayerCommand::SeekRelative(delta) => EngineCommand::SeekRelative(delta),
        PlayerCommand::CycleFit => return None,
        PlayerCommand::Quit => EngineCommand::Stop,
        PlayerCommand::NextAudioTrack => EngineCommand::NextAudioTrack,
        PlayerCommand::NextSubtitleTrack => EngineCommand::NextSubtitleTrack,
        PlayerCommand::ToggleSubtitles => EngineCommand::ToggleSubtitles,
        PlayerCommand::SpeedUp => EngineCommand::SetSpeed(stepped_speed(speed, true)),
        PlayerCommand::SpeedDown => EngineCommand::SetSpeed(stepped_speed(speed, false)),
    })
}

/// Runs between the window and a [`PlayerEngine`]: forwards keys as
/// [`EngineCommand`]s, due frames to the window and engine states as
/// status lines. Stopping (Quit, window closed) stops and joins the engine.
struct EngineBridge {
    handle: PlayerHandle,
    engine_frames: Receiver<EngineFrame>,
    engine_states: Receiver<EngineState>,
    frame_tx: Sender<VideoFrame>,
    cmd_rx: Receiver<PlayerCommand>,
    status: StatusThrottle,
    state: EngineState,
    /// Speed last asked for; keys step from it even before the engine
    /// publishes the change.
    speed: f64,
    last_error: Option<String>,
}

impl EngineBridge {
    fn new(
        handle: PlayerHandle,
        engine_frames: Receiver<EngineFrame>,
        engine_states: Receiver<EngineState>,
        frame_tx: Sender<VideoFrame>,
        cmd_rx: Receiver<PlayerCommand>,
    ) -> Self {
        let state = handle.state();
        Self {
            speed: state.speed,
            state,
            handle,
            engine_frames,
            engine_states,
            frame_tx,
            cmd_rx,
            status: StatusThrottle::new(None),
            last_error: None,
        }
    }

    /// Send window status lines on `tx`.
    fn with_status(mut self, tx: Sender<String>) -> Self {
        self.status = StatusThrottle::new(Some(tx));
        self
    }

    fn run(mut self) -> veylo_base::error::Result<()> {
        self.on_state(self.state.clone());
        let user_quit = loop {
            match channel::first(
                &[&self.cmd_rx, &self.engine_states, &self.engine_frames],
                None,
            ) {
                Some(0) => match self.cmd_rx.recv() {
                    Ok(cmd) => {
                        if !self.on_command(cmd) {
                            break true;
                        }
                    }
                    // The window is gone.
                    Err(_) => break true,
                },
                Some(1) => match self.engine_states.recv() {
                    Ok(state) => self.on_state(state),
                    // The engine worker ended.
                    Err(_) => break false,
                },
                _ => match self.engine_frames.recv() {
                    Ok(EngineFrame::Cpu(frame)) => match self.frame_tx.try_send(frame) {
                        Ok(()) => {}
                        Err(TrySendError::Full(frame)) => {
                            log::debug!("window busy: skipped frame at {:.3}s", frame.pts_secs);
                        }
                        Err(TrySendError::Disconnected(_)) => break true,
                    },
                    Ok(EngineFrame::ZeroCopy(frame)) => {
                        log::debug!("zero-copy frame at {:.3}s not shown", frame.pts_secs);
                    }
                    Err(_) => break false,
                },
            }
        };
        let final_state = self.handle.state();
        self.handle.join();
        if !user_quit && !final_state.loaded {
            if let Some(error) = final_state.error {
                bail!("playback stopped: {error}");
            }
        }
        Ok(())
    }

    /// Forwards one window command; false once playback should end.
    fn on_command(&mut self, cmd: PlayerCommand) -> bool {
        let Some(engine_cmd) = engine_command(cmd, self.speed) else {
            log::debug!("fit mode changed by the window");
            return true;
        };
        if let EngineCommand::SetSpeed(speed) = engine_cmd {
            self.speed = speed;
            log::info!("speed {speed:.2}x");
        }
        if engine_cmd == EngineCommand::Stop {
            return false;
        }
        self.handle.send(engine_cmd).is_ok()
    }

    fn on_state(&mut self, state: EngineState) {
        if state.error != self.last_error {
            if let Some(error) = &state.error {
                // Engine errors never carry URLs or header values.
                log::warn!("{error}");
            }
            self.last_error = state.error.clone();
        }
        self.state = state;
        if self.status.active() {
            let now = Instant::now();
            self.status.send(engine_status_line(&self.state), now);
        }
    }
}

// ---------------------------------------------------------------------------
// --bench
// ---------------------------------------------------------------------------

/// Playback seconds `--bench` measures unless `--secs` says otherwise.
const BENCH_DEFAULT_SECS: f64 = 10.0;
/// Refresh rate of the simulated display.
const BENCH_REFRESH_HZ: f64 = 60.0;
/// How often the engine's diagnostics are collected (its rings hold two
/// seconds at 60 fps, so nothing is missed).
const BENCH_POLL: Duration = Duration::from_millis(100);
/// Extra wall time allowed for start-up and stalls before giving up.
const BENCH_GRACE: Duration = Duration::from_secs(30);
/// Targets: 95th percentile lateness, and dropped pictures.
const BENCH_LATE_P95_TARGET_MS: f64 = 20.0;
const BENCH_DROP_TARGET_PCT: f64 = 0.1;

/// Every sample of one diagnostics ring over the whole run, gathered from
/// successive snapshots by their sequence numbers.
#[derive(Debug, Default)]
struct SampleLog {
    values: Vec<f32>,
    seq: u64,
    /// Samples that left the ring before they were collected.
    lost: u64,
}

impl SampleLog {
    fn absorb(&mut self, ring: &Ring) {
        let (values, len, seq) = ring.tail();
        let len = usize::from(len);
        let new = seq.saturating_sub(self.seq);
        let take = (new.min(len as u64)) as usize;
        self.lost += new - take as u64;
        self.values.extend_from_slice(&values[len - take..len]);
        self.seq = seq;
    }

    fn summary(&self) -> Summary {
        Summary::of(&self.values)
    }
}

/// Percentiles of a whole run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Summary {
    p50: f64,
    p95: f64,
    max: f64,
    n: usize,
}

impl Summary {
    fn of(values: &[f32]) -> Self {
        let mut v: Vec<f32> = values.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            return Self::default();
        }
        v.sort_by(f32::total_cmp);
        let n = v.len();
        let at = |p: f64| f64::from(v[((p * n as f64).ceil() as usize).clamp(1, n) - 1]);
        Self {
            p50: at(0.50),
            p95: at(0.95),
            max: f64::from(v[n - 1]),
            n,
        }
    }
}

/// What `--bench` measured. Numbers, enum names and the static decoder
/// label only: never the source.
#[derive(Debug, Clone, PartialEq)]
struct BenchReport {
    decoder: &'static str,
    hw_active: bool,
    fallback: &'static str,
    play_secs: f64,
    decoded_frames: u64,
    decoded_fps: f64,
    presented_fps: f64,
    /// Pictures the 60 Hz sink replaced before they were shown.
    vsync_coalesced: u64,
    budget_ms: f64,
    decode: Summary,
    late: Summary,
    deliver: Summary,
    samples_lost: u64,
    drops_late: u64,
    drops_host: u64,
    drops_decode_error: u64,
    drops_fallback: u64,
    drops_preroll: u64,
    rebuffers: u32,
    rebuffer_ms: u64,
    startup_ms: Option<u32>,
    audio_underruns: u64,
    audio_short_callbacks: u64,
    audio_underrun_ms: f64,
    ended: bool,
}

impl BenchReport {
    /// Pictures lost in playback, as a share of the pictures decoded.
    fn drop_pct(&self) -> f64 {
        let dropped =
            self.drops_late + self.drops_host + self.drops_decode_error + self.drops_fallback;
        if self.decoded_frames == 0 {
            return if dropped > 0 { 100.0 } else { 0.0 };
        }
        dropped as f64 * 100.0 / self.decoded_frames as f64
    }

    /// `(name, passed)` per target.
    fn checks(&self) -> [(&'static str, bool); 4] {
        [
            ("frames", self.decoded_frames > 0),
            ("late_p95", self.late.p95 < BENCH_LATE_P95_TARGET_MS),
            ("drops", self.drop_pct() < BENCH_DROP_TARGET_PCT),
            (
                "decode_p95",
                self.budget_ms <= 0.0 || self.decode.p95 < self.budget_ms,
            ),
        ]
    }

    fn passed(&self) -> bool {
        self.checks().iter().all(|(_, ok)| *ok)
    }

    fn text(&self) -> String {
        let mark = |ok: bool| if ok { "PASS" } else { "FAIL" };
        let [frames, late, drops, decode] = self.checks();
        let opt = |v: Option<u32>| v.map_or("-".to_string(), |v| format!("{v} ms"));
        let mut out = String::new();
        out.push_str(&format!(
            "Decoder   : {} ({}), fallback {}\n",
            self.decoder,
            if self.hw_active {
                "hardware"
            } else {
                "software"
            },
            self.fallback
        ));
        out.push_str(&format!(
            "Played    : {:.1} s{}, start-up {}\n",
            self.play_secs,
            if self.ended { " (to the end)" } else { "" },
            opt(self.startup_ms)
        ));
        out.push_str(&format!(
            "Frames    : {} decoded, {:.2} fps decoded, {:.2} fps presented at {BENCH_REFRESH_HZ:.0} Hz ({} coalesced) [{}]\n",
            self.decoded_frames,
            self.decoded_fps,
            self.presented_fps,
            self.vsync_coalesced,
            mark(frames.1)
        ));
        out.push_str(&format!(
            "Decode    : p50 {:.2} / p95 {:.2} / max {:.2} ms vs {:.2} ms budget ({} samples) [{}]\n",
            self.decode.p50,
            self.decode.p95,
            self.decode.max,
            self.budget_ms,
            self.decode.n,
            mark(decode.1)
        ));
        out.push_str(&format!(
            "Lateness  : p50 {:.2} / p95 {:.2} / max {:.2} ms (target p95 < {BENCH_LATE_P95_TARGET_MS:.0} ms) [{}]\n",
            self.late.p50,
            self.late.p95,
            self.late.max,
            mark(late.1)
        ));
        out.push_str(&format!(
            "Delivery  : interval p50 {:.2} / p95 {:.2} / max {:.2} ms\n",
            self.deliver.p50, self.deliver.p95, self.deliver.max
        ));
        out.push_str(&format!(
            "Drops     : {:.3}% (target < {BENCH_DROP_TARGET_PCT}%): late {}, host {}, decode errors {}, fallback {}; pre-roll skipped {} [{}]\n",
            self.drop_pct(),
            self.drops_late,
            self.drops_host,
            self.drops_decode_error,
            self.drops_fallback,
            self.drops_preroll,
            mark(drops.1)
        ));
        out.push_str(&format!(
            "Rebuffers : {} ({} ms)\n",
            self.rebuffers, self.rebuffer_ms
        ));
        out.push_str(&format!(
            "Audio     : {} underruns, {} short callbacks, {:.1} ms of silence\n",
            self.audio_underruns, self.audio_short_callbacks, self.audio_underrun_ms
        ));
        if self.samples_lost > 0 {
            out.push_str(&format!(
                "Note      : {} samples were not collected\n",
                self.samples_lost
            ));
        }
        out.push_str(&format!("Verdict   : {}\n", mark(self.passed())));
        out
    }

    fn json(&self) -> String {
        let num = |v: f64| {
            if v.is_finite() {
                format!("{v:.3}")
            } else {
                "null".into()
            }
        };
        let summary = |s: &Summary| {
            format!(
                "{{\"p50\":{},\"p95\":{},\"max\":{},\"n\":{}}}",
                num(s.p50),
                num(s.p95),
                num(s.max),
                s.n
            )
        };
        let checks = self
            .checks()
            .iter()
            .map(|(name, ok)| format!("\"{name}\":{ok}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            concat!(
                "{{\"decoder\":\"{}\",\"hw_active\":{},\"fallback\":\"{}\",",
                "\"play_secs\":{},\"ended\":{},\"decoded_frames\":{},",
                "\"decoded_fps\":{},\"presented_fps\":{},\"refresh_hz\":{},\"vsync_coalesced\":{},",
                "\"budget_ms\":{},\"decode_ms\":{},\"late_ms\":{},\"deliver_interval_ms\":{},",
                "\"samples_lost\":{},",
                "\"drops\":{{\"pct\":{},\"late_sync\":{},\"host_overflow\":{},\"decode_error\":{},",
                "\"fallback_flush\":{},\"preroll_discarded\":{}}},",
                "\"rebuffers\":{},\"rebuffer_ms\":{},\"startup_ms\":{},",
                "\"audio\":{{\"underruns\":{},\"short_callbacks\":{},\"underrun_ms\":{}}},",
                "\"checks\":{{{}}},\"pass\":{}}}"
            ),
            self.decoder,
            self.hw_active,
            self.fallback,
            num(self.play_secs),
            self.ended,
            self.decoded_frames,
            num(self.decoded_fps),
            num(self.presented_fps),
            num(BENCH_REFRESH_HZ),
            self.vsync_coalesced,
            num(self.budget_ms),
            summary(&self.decode),
            summary(&self.late),
            summary(&self.deliver),
            self.samples_lost,
            num(self.drop_pct()),
            self.drops_late,
            self.drops_host,
            self.drops_decode_error,
            self.drops_fallback,
            self.drops_preroll,
            self.rebuffers,
            self.rebuffer_ms,
            self.startup_ms.map_or("null".into(), |v| v.to_string()),
            self.audio_underruns,
            self.audio_short_callbacks,
            num(self.audio_underrun_ms),
            checks,
            self.passed(),
        )
    }
}

/// Collects the run's samples from one diagnostics snapshot.
#[derive(Debug, Default)]
struct BenchSamples {
    decode: SampleLog,
    late: SampleLog,
    deliver: SampleLog,
}

impl BenchSamples {
    fn absorb(&mut self, d: &PlaybackDiagnostics) {
        self.decode.absorb(&d.spark_decode);
        self.late.absorb(&d.spark_late);
        self.deliver.absorb(&d.spark_deliver);
    }
}

/// `--bench`: plays `source` through the real [`PlayerEngine`] (audio on
/// the default device, muted) into a headless sink that shows the newest
/// picture at every 60 Hz refresh, then grades the run.
fn bench(source: &SourceArgs, options: BenchOptions) -> veylo_base::error::Result<()> {
    let name = display_name(&source.input);
    let config = EngineConfig {
        headers: source.headers.clone(),
        external_sub: source.subtitle.clone(),
        prefer_hwdec: !options.software,
        // Like the GL hosts: zero-copy pictures when decoding in hardware.
        prefer_dmabuf: !options.software,
        enable_audio_output: true,
        ..EngineConfig::new(source.input.clone())
    };
    let (handle, frames, _states) =
        PlayerEngine::start(config).with_context(|| format!("opening {name}"))?;
    handle.send(EngineCommand::SetMuted(true))?;
    let measure = Duration::from_secs_f64(options.secs);
    let refresh = Duration::from_secs_f64(1.0 / BENCH_REFRESH_HZ);
    let started = Instant::now();
    let deadline = started + measure + BENCH_GRACE;
    let mut next_vsync = started + refresh;
    let mut next_poll = started;
    // The sink: the picture waiting for the next refresh, and the one on
    // screen (held like a real host holds its surface).
    let mut pending: Option<EngineFrame> = None;
    let mut on_screen: Option<EngineFrame> = None;
    let mut presented = 0u64;
    let mut coalesced = 0u64;
    let mut first_frame: Option<Instant> = None;
    // Decoded count when the first picture arrived, and when.
    let mut decoded_base: Option<(Instant, u64)> = None;
    let mut samples = BenchSamples::default();
    let mut ended = false;
    loop {
        let now = Instant::now();
        if now >= next_vsync {
            if let Some(frame) = pending.take() {
                on_screen = Some(frame);
                presented += 1;
            }
            next_vsync += refresh;
            if next_vsync <= now {
                next_vsync = now + refresh;
            }
        }
        if now >= next_poll {
            next_poll = now + BENCH_POLL;
            samples.absorb(&handle.diagnostics());
            let state = handle.state();
            if first_frame.is_some() && decoded_base.is_none() {
                decoded_base = Some((now, state.decoded_frames));
            }
            if state.ended || !state.loaded || state.error.is_some() {
                ended = state.ended;
                break;
            }
            if first_frame.is_some_and(|t| now.duration_since(t) >= measure) || now >= deadline {
                break;
            }
        }
        match frames.recv_deadline(next_vsync.min(next_poll)) {
            Ok(frame) => {
                first_frame.get_or_insert_with(Instant::now);
                if pending.replace(frame).is_some() {
                    coalesced += 1;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let end = Instant::now();
    let diag = handle.diagnostics();
    samples.absorb(&diag);
    let state = handle.state();
    handle.join();
    drop(pending);
    drop(on_screen);

    let play_secs = first_frame.map_or(0.0, |t| end.duration_since(t).as_secs_f64());
    let decoded_fps = decoded_base.map_or(0.0, |(at, base)| {
        let secs = end.duration_since(at).as_secs_f64();
        if secs > 0.0 {
            state.decoded_frames.saturating_sub(base) as f64 / secs
        } else {
            0.0
        }
    });
    let report = BenchReport {
        decoder: decoder_label(&state.hwdec),
        hw_active: diag.decoder.hw_active,
        fallback: diag.decoder.fallback_reason.as_str(),
        play_secs,
        decoded_frames: state.decoded_frames,
        decoded_fps,
        presented_fps: if play_secs > 0.0 {
            presented as f64 / play_secs
        } else {
            0.0
        },
        vsync_coalesced: coalesced,
        budget_ms: f64::from(diag.content_frame_ms),
        decode: samples.decode.summary(),
        late: samples.late.summary(),
        deliver: samples.deliver.summary(),
        samples_lost: samples.decode.lost + samples.late.lost + samples.deliver.lost,
        drops_late: diag.drops.late_sync,
        drops_host: diag.drops.host_overflow,
        drops_decode_error: diag.drops.decode_error,
        drops_fallback: diag.drops.fallback_flush,
        drops_preroll: diag.drops.preroll_discarded,
        rebuffers: diag.rebuffer.count,
        rebuffer_ms: diag.rebuffer.total_ms,
        startup_ms: diag.rebuffer.startup_ms,
        audio_underruns: diag.audio.underruns,
        audio_short_callbacks: diag.audio.short_callbacks,
        audio_underrun_ms: f64::from(diag.audio.underrun_ms),
        ended,
    };
    if options.json {
        println!("{}", report.json());
    } else {
        print!("{}", report.text());
    }
    if !report.passed() {
        bail!("playback quality is below target");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::Arc;
    use veylo_player::VideoDecoder;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn require_vaapi() -> bool {
        std::env::var_os("VEYLO_REQUIRE_VAAPI").is_some()
    }

    // -- command line -------------------------------------------------------

    #[test]
    fn parses_modes() {
        assert!(matches!(
            parse_args(&args(&["--probe-vaapi"])),
            Ok(Mode::ProbeVaapi)
        ));
        assert!(matches!(
            parse_args(&args(&["--test-pattern"])),
            Ok(Mode::TestPattern)
        ));
        assert!(matches!(
            parse_args(&args(&["--test-hdr10"])),
            Ok(Mode::TestHdr10)
        ));
        assert!(matches!(parse_args(&args(&["--help"])), Ok(Mode::Help)));
        assert!(matches!(
            parse_args(&args(&["--headless-decode", "a.mp4"])),
            Ok(Mode::HeadlessDecode(s)) if s.input == "a.mp4" && s.headers.is_empty()
        ));
        assert!(matches!(
            parse_args(&args(&["movie.mkv"])),
            Ok(Mode::Play(s)) if s.input == "movie.mkv" && s.subtitle.is_none()
        ));
        assert!(parse_args(&args(&[])).is_err());
        assert!(parse_args(&args(&["--headless-decode"])).is_err());
        assert!(parse_args(&args(&["--headless-decode", "--sub"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());
        assert!(parse_args(&args(&["a", "b"])).is_err());
        assert!(parse_args(&args(&["--test-hdr10", "--test-pattern"])).is_err());
        assert!(parse_args(&args(&["--test-hdr10", "movie.mkv"])).is_err());
        assert!(parse_args(&args(&["--probe-vaapi", "--sub", "a.srt"])).is_err());
    }

    #[test]
    fn parses_subtitle_and_header_options() {
        let mode = parse_args(&args(&["--sub", "subs/en.srt", "movie.mkv"])).unwrap();
        assert!(matches!(
            &mode,
            Mode::Play(s) if s.input == "movie.mkv"
                && s.subtitle.as_deref() == Some(Path::new("subs/en.srt"))
        ));
        let mode = parse_args(&args(&[
            "--header",
            "Authorization: Bearer s3cr3t",
            "https://cdn.example.com/a.mkv?token=abc",
            "--header",
            "X-Api-Key:k3y",
            "--sub",
            "a.vtt",
        ]))
        .unwrap();
        let Mode::Play(source) = mode else {
            panic!("expected play mode");
        };
        assert_eq!(
            source.headers,
            vec![
                ("Authorization".to_string(), "Bearer s3cr3t".to_string()),
                ("X-Api-Key".to_string(), "k3y".to_string()),
            ]
        );
        assert_eq!(source.subtitle.as_deref(), Some(Path::new("a.vtt")));
        // Debug output never carries the URL query or header values.
        let debug = format!("{source:?}");
        for secret in ["s3cr3t", "k3y", "token", "abc", "cdn.example.com/"] {
            assert!(!debug.contains(secret), "{debug}");
        }
        assert!(
            debug.contains("a.mkv") && debug.contains("Authorization"),
            "{debug}"
        );

        assert!(matches!(
            parse_args(&args(&[
                "--header",
                "Cookie: a=b",
                "--headless-decode",
                "HTTP://host/x.mp4",
            ])),
            Ok(Mode::HeadlessDecode(s)) if s.headers.len() == 1
        ));
        // Headers only make sense for HTTP sources.
        assert!(parse_args(&args(&["--header", "A: b", "movie.mkv"])).is_err());
        assert!(parse_args(&args(&["--header"])).is_err());
        assert!(parse_args(&args(&["--sub"])).is_err());
        assert!(parse_args(&args(&["--sub", "a", "--sub", "b", "m.mkv"])).is_err());
    }

    #[test]
    fn argument_errors_never_echo_secrets() {
        let cases: [&[&str]; 5] = [
            &["--header", "no-colon-s3cr3t", "https://h/a.mkv"],
            &["--header", "Bad Name: s3cr3t", "https://h/a.mkv"],
            &[
                "--header",
                "X-Token: s3cr3t\r\nInjected: 1",
                "https://h/a.mkv",
            ],
            &["--token=s3cr3t", "https://h/a.mkv"],
            &["https://h/a.mkv?sig=s3cr3t", "https://h/b.mkv?sig=s3cr3t"],
        ];
        for case in cases {
            let err = parse_args(&args(case)).expect_err("must be rejected");
            let text = format!("{err:#}");
            assert!(!text.contains("s3cr3t"), "{text}");
        }
    }

    #[test]
    fn url_detection_and_safe_names() {
        assert!(is_http_url("http://h/a.mkv"));
        assert!(is_http_url("HTTPS://h/a.mkv"));
        assert!(!is_http_url("httpx://h/a.mkv"));
        assert!(!is_http_url("/videos/http-talk.mkv"));
        assert!(!is_http_url("file:///videos/a.mkv"));

        let url = "https://user:pw@cdn.example.com:8443/media/My%20Movie.mkv?token=abc#t=1";
        assert_eq!(display_name(url), "My%20Movie.mkv");
        assert_eq!(source_host(url).as_deref(), Some("cdn.example.com:8443"));
        for shown in [display_name(url), source_host(url).unwrap()] {
            assert!(!shown.contains("token") && !shown.contains("pw") && !shown.contains("abc"));
        }
        assert_eq!(
            display_name("https://cdn.example.com/?sig=1"),
            "cdn.example.com"
        );
        assert_eq!(display_name("http://[::1]:8080/a/b.mp4"), "b.mp4");
        assert_eq!(display_name("file:///videos/clip.mkv"), "clip.mkv");
        assert_eq!(display_name("/videos/clip.mkv"), "clip.mkv");
        assert_eq!(display_name("clip.mkv"), "clip.mkv");
        assert_eq!(source_host("/videos/clip.mkv"), None);
    }

    // -- formatting -----------------------------------------------------------

    #[test]
    fn speed_steps_by_quarters_within_bounds() {
        assert_eq!(stepped_speed(1.0, true), 1.25);
        assert_eq!(stepped_speed(1.0, false), 0.75);
        assert_eq!(stepped_speed(0.5, false), 0.5);
        assert_eq!(stepped_speed(2.0, true), 2.0);
        assert_eq!(stepped_speed(1.9, true), 2.0);
        assert_eq!(stepped_speed(0.25, true), 0.5);
        assert_eq!(stepped_speed(4.0, false), 2.0);
        assert_eq!(stepped_speed(f64::NAN, true), 1.25);
        let mut speed = 1.0;
        for _ in 0..10 {
            speed = stepped_speed(speed, true);
        }
        assert_eq!(speed, MAX_PLAY_SPEED);
        for _ in 0..10 {
            speed = stepped_speed(speed, false);
        }
        assert_eq!(speed, MIN_PLAY_SPEED);
    }

    #[test]
    fn status_line_formatting() {
        assert_eq!(format_clock(0.0), "00:00");
        assert_eq!(format_clock(65.9), "01:05");
        assert_eq!(format_clock(3725.0), "1:02:05");
        assert_eq!(format_clock(f64::NAN), "--:--");

        assert_eq!(video_badge(None, None), "audio only");
        assert_eq!(video_badge(Some(&VideoCodec::H264), None), "H.264");
        assert_eq!(
            video_badge(
                Some(&VideoCodec::Hevc),
                Some((PixelFormat::P010, TransferFunction::Pq))
            ),
            "HEVC 10-bit HDR10"
        );
        assert_eq!(
            video_badge(
                Some(&VideoCodec::Hevc),
                Some((PixelFormat::P010, TransferFunction::Hlg))
            ),
            "HEVC 10-bit HLG"
        );

        let line = format_status(&StatusParts {
            position: 12.4,
            duration: 105.0,
            badge: "HEVC 10-bit HDR10",
            paused: true,
            speed: 1.25,
            audio: Some("audio 2/2 Aac 2ch"),
            subtitles: Some("subs 1/1 eng"),
            text: Some("Hello\nworld"),
        });
        assert_eq!(
            line,
            "00:12 / 01:45 | [HEVC 10-bit HDR10] | paused | 1.25x | audio 2/2 Aac 2ch \
             | subs 1/1 eng | \"Hello\nworld\""
        );
        assert_eq!(
            render::compose_window_title("Veylo — a.mkv", &line),
            "Veylo — a.mkv — 00:12 / 01:45 | [HEVC 10-bit HDR10] | paused | 1.25x \
             | audio 2/2 Aac 2ch | subs 1/1 eng | \"Hello / world\""
        );
        let minimal = format_status(&StatusParts {
            position: 1.0,
            duration: 0.0,
            badge: "H.264",
            paused: false,
            speed: 1.0,
            audio: None,
            subtitles: None,
            text: None,
        });
        assert_eq!(minimal, "00:01 / --:-- | [H.264] | 1.00x");
    }

    #[test]
    fn status_throttle_dedups_and_limits() {
        let (tx, rx) = channel::unbounded();
        let mut status = StatusThrottle::new(Some(tx));
        let t0 = Instant::now();
        assert!(status.due(t0));
        status.send("a".into(), t0);
        assert!(!status.due(t0 + Duration::from_millis(100)));
        assert!(status.due(t0 + STATUS_INTERVAL));
        status.send("a".into(), t0 + STATUS_INTERVAL);
        status.send("b".into(), t0 + STATUS_INTERVAL);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec!["a", "b"]);
        drop(rx);
        status.send("c".into(), t0 + STATUS_INTERVAL * 2);
        assert!(!status.active(), "a closed window stops the status");
        assert!(!StatusThrottle::new(None).due(t0));
    }

    #[test]
    fn dmabuf_description() {
        assert_eq!(fourcc_name(hwdec::DRM_FORMAT_NV12), "NV12");
        assert_eq!(fourcc_name(hwdec::DRM_FORMAT_P010), "P010");
        assert_eq!(fourcc_name(hwdec::DRM_FORMAT_R8), "R8");
        assert_eq!(modifier_name(0), "linear");
        assert_eq!(modifier_name(0x0100_0000_0000_0002), "Intel Y-tiled");
        assert_eq!(modifier_name(0x0100_0000_0000_0009), "Intel Tile4");
        assert_eq!(modifier_name(0x00ff_ffff_ffff_ffff), "invalid/implicit");
        assert_eq!(modifier_name(0x0200_0000_0000_1234), "AMD tiled");

        let fd = std::os::fd::OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
        let export = DmaBufExport {
            width: 1920,
            height: 1088,
            fourcc: hwdec::DRM_FORMAT_P010,
            modifier: 0,
            fd,
            second: None,
            planes: vec![
                veylo_player::DmaBufPlane {
                    offset: 0,
                    pitch: 3840,
                    object: 0,
                },
                veylo_player::DmaBufPlane {
                    offset: 4_177_920,
                    pitch: 3840,
                    object: 0,
                },
            ],
        };
        let lines = describe_dmabuf("P010 1920x1088", &export);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("1920x1088 fourcc P010"), "{}", lines[0]);
        assert!(lines[0].contains("(linear)") && lines[0].contains("2 plane(s)"));
        assert!(lines[2].contains("offset  4177920") && lines[2].contains("pitch   3840"));
    }

    /// Real VA-API zero-copy export of NV12 and P010 surfaces.
    #[test]
    fn probe_exports_dmabuf_surfaces() {
        let export = match hwdec::probe_vaapi_dmabuf() {
            Ok(export) => export,
            Err(e) => {
                assert!(!require_vaapi(), "VA-API required: {e}");
                eprintln!("no VA-API DMA-BUF export ({e}); skipping");
                return;
            }
        };
        assert_eq!((export.width, export.height), (1280, 720));
        assert_eq!(export.fourcc, hwdec::DRM_FORMAT_NV12);
        assert_eq!(export.planes.len(), 2);
        assert!(export.planes[0].pitch >= 1280);
        assert!(export.planes[1].offset > 0 || export.planes[1].pitch > 0);
        println!("{}", describe_dmabuf("NV12", &export).join("\n"));
        match hwdec::probe_vaapi_dmabuf_with(PixelFormat::P010, 1920, 1088) {
            Ok(p010) => {
                assert_eq!(p010.fourcc, hwdec::DRM_FORMAT_P010);
                assert!(p010.planes[0].pitch >= 1920 * 2);
                println!("{}", describe_dmabuf("P010", &p010).join("\n"));
            }
            Err(e) => eprintln!("P010 export not supported here ({e})"),
        }
    }

    // -- test patterns ----------------------------------------------------------

    #[test]
    fn luma_stats_of_test_pattern() {
        let frame = render::generate_test_nv12_frame(50, 32, 0);
        let (sum_a, mean) = luma_stats(&frame);
        assert!((16.0..=235.0).contains(&mean), "mean {mean}");
        let (sum_b, _) = luma_stats(&frame);
        assert_eq!(sum_a, sum_b);
        // Stride padding must not affect the result.
        let mut padded = frame.clone();
        for row in 0..padded.height as usize {
            let start = row * padded.y_stride as usize + padded.width as usize;
            let end = (row + 1) * padded.y_stride as usize;
            padded.y_plane[start..end].fill(0xAA);
        }
        assert_eq!(luma_stats(&padded).0, sum_a);

        let hdr = render::generate_test_p010_hdr10_frame(64, 36, 0);
        let (_, mean) = luma_stats(&hdr);
        assert!((4.0..=255.0).contains(&mean), "P010 mean {mean}");
        assert_eq!(
            picture_kind_label(picture_kind(&hdr)),
            "P010 10-bit, PQ (HDR10), BT.2020"
        );
    }

    fn wait_status(
        rx: &Receiver<String>,
        timeout: Duration,
        pred: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let end = Instant::now() + timeout;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(line) if pred(&line) => return Some(line),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// The HDR10 test pattern streams P010 PQ frames and answers every command.
    #[test]
    fn hdr10_test_pattern_loop_handles_commands() {
        let (frame_tx, frame_rx) = channel::bounded(FRAME_CHANNEL_DEPTH);
        let (cmd_tx, cmd_rx) = channel::unbounded();
        let (status_tx, status_rx) = channel::unbounded();
        let worker = thread::spawn(move || {
            test_pattern_loop(Pattern::Hdr10, &frame_tx, &cmd_rx, Some(status_tx));
        });

        let frame = frame_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a pattern frame");
        assert_eq!(frame.format, PixelFormat::P010);
        assert_eq!(frame.transfer, TransferFunction::Pq);
        assert_eq!(frame.color_space, ColorSpace::Bt2020);
        assert_eq!((frame.width, frame.height), TEST_PATTERN_SIZE);

        let first = wait_status(&status_rx, Duration::from_secs(2), |_| true).expect("status");
        assert!(
            first.contains("HDR10 PQ BT.2020") && first.contains("1.00x"),
            "{first}"
        );
        for cmd in [
            PlayerCommand::NextAudioTrack,
            PlayerCommand::NextSubtitleTrack,
            PlayerCommand::ToggleSubtitles,
            PlayerCommand::CycleFit,
            PlayerCommand::SeekRelative(5.0),
            PlayerCommand::SpeedUp,
        ] {
            cmd_tx.send(cmd).unwrap();
        }
        assert!(wait_status(&status_rx, Duration::from_secs(2), |s| s.contains("1.25x")).is_some());
        cmd_tx.send(PlayerCommand::SpeedDown).unwrap();
        cmd_tx.send(PlayerCommand::SpeedDown).unwrap();
        assert!(wait_status(&status_rx, Duration::from_secs(2), |s| s.contains("0.75x")).is_some());
        cmd_tx.send(PlayerCommand::TogglePause).unwrap();
        assert!(wait_status(&status_rx, Duration::from_secs(2), |s| s
            .ends_with("| paused"))
        .is_some());
        cmd_tx.send(PlayerCommand::Quit).unwrap();
        worker.join().expect("pattern thread exits cleanly");
    }

    // -- media samples ------------------------------------------------------------

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("veylo-play-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Runs ffmpeg with `args` writing `name` in the per-process temp dir.
    fn ffmpeg(name: &str, args: &[&str]) -> Option<PathBuf> {
        let out = temp_dir().join(name);
        let status = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(&out)
            .status()
            .ok()?;
        (status.success() && out.exists()).then_some(out)
    }

    /// 4 s 320x240 25 fps H.264 (B-frames, GOP 25) in a per-process temp dir.
    fn h264_sample(name: &str) -> Option<PathBuf> {
        ffmpeg(
            name,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=25:duration=4",
                "-c:v",
                "libx264",
                "-g",
                "25",
                "-bf",
                "2",
                "-pix_fmt",
                "yuv420p",
            ],
        )
    }

    const SAMPLE_SRT: &str = "1\n00:00:00,000 --> 00:00:01,500\nHello HEVC\n\n\
                              2\n00:00:01,600 --> 00:00:02,400\nSecond line\n\n\
                              3\n00:00:03,000 --> 00:00:03,900\nThird line\n";

    /// 4 s 320x240 25 fps HEVC Main (libx265, B-frames, GOP 25) in Matroska,
    /// with two AAC tracks (48 kHz, 44.1 kHz) and an English SRT track of
    /// three cues ([`SAMPLE_SRT`]).
    fn hevc_mkv_sample(name: &str) -> Option<PathBuf> {
        let srt = temp_dir().join(format!("{name}.srt"));
        std::fs::write(&srt, SAMPLE_SRT).ok()?;
        let srt_arg = srt.to_string_lossy().into_owned();
        let out = ffmpeg(
            name,
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=25:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=44100:duration=4",
                "-i",
                &srt_arg,
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-map",
                "3:s",
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:keyint=25:min-keyint=25:scenecut=0:bframes=2",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "-c:s",
                "srt",
                "-metadata:s:s:0",
                "language=eng",
            ],
        );
        let _ = std::fs::remove_file(&srt);
        if out.is_none() {
            eprintln!("ffmpeg/libx265 could not create {name}");
        }
        out
    }

    fn sample_or_skip(sample: Option<PathBuf>) -> Option<PathBuf> {
        if sample.is_none() {
            assert!(!require_vaapi(), "ffmpeg could not create the sample");
            eprintln!("ffmpeg unavailable; skipping");
        }
        sample
    }

    fn decoder_or_skip(info: &MediaInfo, path: &Path) -> Option<Box<dyn VideoDecoder>> {
        let track = info.video.as_ref().expect("video track");
        match hwdec::create_video_decoder(track) {
            Ok(dec) => Some(dec),
            Err(e) => {
                assert!(!require_vaapi(), "VA-API required: {e}");
                eprintln!("no VA-API decoder ({e}); skipping");
                let _ = std::fs::remove_file(path);
                None
            }
        }
    }

    fn recv_frames_for(rx: &Receiver<VideoFrame>, dur: Duration) -> Vec<f64> {
        let end = Instant::now() + dur;
        let mut pts = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(frame) = rx.recv_timeout(left) {
                pts.push(frame.pts_secs);
            }
        }
        pts
    }

    // -- interactive playback (PlayerEngine bridge) -----------------------------------

    /// The window's side of a running [`EngineBridge`].
    struct BridgeRig {
        frame_rx: Receiver<VideoFrame>,
        cmd_tx: Sender<PlayerCommand>,
        status_rx: Receiver<String>,
        worker: thread::JoinHandle<veylo_base::error::Result<()>>,
    }

    impl BridgeRig {
        fn wait(&self, pred: impl Fn(&str) -> bool) -> Option<String> {
            wait_status(&self.status_rx, Duration::from_secs(3), pred)
        }

        fn send(&self, cmd: PlayerCommand) {
            self.cmd_tx.send(cmd).expect("bridge running");
        }

        fn quit(self) {
            self.cmd_tx.send(PlayerCommand::Quit).unwrap();
            self.worker.join().expect("no panic").expect("clean exit");
        }
    }

    /// Starts the real engine (VA-API video, no audio device) behind the
    /// bridge, exactly as `play` does minus the window. `None` (skip) when
    /// the engine cannot start without `VEYLO_REQUIRE_VAAPI`.
    fn start_bridge(source: &SourceArgs) -> Option<BridgeRig> {
        let config = EngineConfig {
            enable_audio_output: false,
            ..engine_config(source)
        };
        let (handle, frames, states) = match PlayerEngine::start(config) {
            Ok(parts) => parts,
            Err(e) => {
                assert!(!require_vaapi(), "engine start: {e}");
                eprintln!("engine could not start ({e}); skipping");
                return None;
            }
        };
        let (frame_tx, frame_rx) = channel::bounded(FRAME_CHANNEL_DEPTH);
        let (cmd_tx, cmd_rx) = channel::unbounded();
        let (status_tx, status_rx) = channel::unbounded();
        let bridge =
            EngineBridge::new(handle, frames, states, frame_tx, cmd_rx).with_status(status_tx);
        let worker = thread::spawn(move || bridge.run());
        Some(BridgeRig {
            frame_rx,
            cmd_tx,
            status_rx,
            worker,
        })
    }

    fn local_source(path: &Path) -> SourceArgs {
        SourceArgs {
            input: path.to_string_lossy().into_owned(),
            ..SourceArgs::default()
        }
    }

    #[test]
    fn window_keys_map_to_engine_commands() {
        use EngineCommand as E;
        use PlayerCommand as P;
        assert_eq!(engine_command(P::TogglePause, 1.0), Some(E::TogglePause));
        assert_eq!(
            engine_command(P::SeekRelative(-5.0), 1.0),
            Some(E::SeekRelative(-5.0))
        );
        assert_eq!(engine_command(P::CycleFit, 1.0), None);
        assert_eq!(engine_command(P::Quit, 1.0), Some(E::Stop));
        assert_eq!(
            engine_command(P::NextAudioTrack, 1.0),
            Some(E::NextAudioTrack)
        );
        assert_eq!(
            engine_command(P::NextSubtitleTrack, 1.0),
            Some(E::NextSubtitleTrack)
        );
        assert_eq!(
            engine_command(P::ToggleSubtitles, 1.0),
            Some(E::ToggleSubtitles)
        );
        assert_eq!(engine_command(P::SpeedUp, 1.0), Some(E::SetSpeed(1.25)));
        assert_eq!(engine_command(P::SpeedDown, 1.0), Some(E::SetSpeed(0.75)));
        assert_eq!(engine_command(P::SpeedUp, 2.0), Some(E::SetSpeed(2.0)));
        assert_eq!(engine_command(P::SpeedDown, 0.5), Some(E::SetSpeed(0.5)));
    }

    #[test]
    fn engine_state_status_line() {
        let audio = |id: u32, channels: u16| AudioTrackInfo {
            track_id: id,
            codec: veylo_player::AudioCodec::Aac,
            sample_rate: 48_000,
            channels,
            extra_data: Vec::new(),
            duration_secs: 0.0,
            lang: String::new(),
            title: String::new(),
            default: false,
            forced: false,
            pcm_format: None,
        };
        let sub = |id: u32, lang: &str| SubtitleTrackInfo {
            track_id: id,
            codec: veylo_player::SubtitleCodec::Srt,
            lang: lang.into(),
            title: String::new(),
            default: false,
            forced: false,
            extra_data: Vec::new(),
        };
        let mut state = EngineState {
            position_secs: 12.4,
            duration_secs: 105.0,
            paused: true,
            speed: 1.25,
            codec: "hevc".into(),
            pixel_format: "p010".into(),
            transfer: TransferFunction::Pq,
            audio_tracks: vec![audio(1, 2), audio(2, 6)],
            selected_audio_id: Some(2),
            subtitle_tracks: vec![sub(3, "eng")],
            selected_subtitle_id: Some(3),
            subtitle_text: Some("Hello".into()),
            ..EngineState::default()
        };
        let line = engine_status_line(&state);
        assert!(
            line.starts_with("00:12 / 01:45 | [HEVC 10-bit HDR10] | paused | 1.25x | audio 2/2 "),
            "{line}"
        );
        assert!(line.ends_with("6ch | subs 1/1 eng | \"Hello\""), "{line}");

        state.subtitle_enabled = false;
        let line = engine_status_line(&state);
        assert!(
            line.contains("subs 1/1 eng (hidden)") && !line.contains('"'),
            "{line}"
        );
        state.selected_subtitle_id = None;
        assert!(engine_status_line(&state).contains("subs off"));
        state.has_external_subtitle = true;
        state.using_external_subtitle = true;
        state.subtitle_enabled = true;
        assert!(engine_status_line(&state).contains("subs external | \"Hello\""));

        let ended = EngineState {
            position_secs: 4.0,
            duration_secs: 4.0,
            codec: "vp9".into(),
            pixel_format: "nv12".into(),
            ended: true,
            ..EngineState::default()
        };
        assert_eq!(
            engine_status_line(&ended),
            "00:04 / 00:04 | [VP9 8-bit SDR] | 1.00x | ended"
        );
        let audio_only = EngineState {
            audio_tracks: vec![audio(1, 2)],
            selected_audio_id: Some(1),
            ..EngineState::default()
        };
        let line = engine_status_line(&audio_only);
        assert!(
            line.contains("[audio only]") && line.contains("audio 1/1"),
            "{line}"
        );
        assert_eq!(engine_codec("h264"), VideoCodec::H264);
        assert_eq!(engine_codec("mpeg2"), VideoCodec::Unknown("mpeg2".into()));
        assert_eq!(engine_pixel_format("p010"), Some(PixelFormat::P010));
        assert_eq!(engine_pixel_format(""), None);
    }

    /// The engine config carries the CLI source, headers and `--sub`, and
    /// its Debug output keeps the URL query and header values out.
    #[test]
    fn engine_config_from_cli_source_is_redacted() {
        let Mode::Play(source) = parse_args(&args(&[
            "--header",
            "Authorization: Bearer s3cr3t",
            "--sub",
            "subs/en.srt",
            "https://cdn.example.com/media/a.mkv?token=q-s3cr3t",
        ]))
        .expect("args") else {
            panic!("expected play mode");
        };
        let config = engine_config(&source);
        assert_eq!(config.source, source.input);
        assert_eq!(config.headers, source.headers);
        assert_eq!(
            config.external_sub.as_deref(),
            Some(Path::new("subs/en.srt"))
        );
        assert!(!config.prefer_dmabuf && config.enable_audio_output);
        let debug = format!("{config:?}");
        assert!(
            !debug.contains("s3cr3t") && !debug.contains("token"),
            "{debug}"
        );
    }

    /// Drives the real engine (demux + VA-API, no window or audio) through
    /// the bridge: playback, a forward seek, pause, resume and quit.
    #[test]
    fn engine_playback_seeks_pauses_and_quits() {
        let Some(path) = sample_or_skip(h264_sample("playback.mp4")) else {
            return;
        };
        let Some(rig) = start_bridge(&local_source(&path)) else {
            let _ = std::fs::remove_file(&path);
            return;
        };

        let before = recv_frames_for(&rig.frame_rx, Duration::from_millis(400));
        assert!(before.len() >= 5, "too few frames presented: {before:?}");
        assert!(before.windows(2).all(|w| w[0] < w[1]), "{before:?}");
        assert!(before[0] < 0.1, "playback starts at 0: {before:?}");

        rig.send(PlayerCommand::SeekRelative(2.0));
        let after = recv_frames_for(&rig.frame_rx, Duration::from_millis(400));
        let last = *after.last().expect("frames after seek");
        assert!(last >= 2.2, "seek did not move forward: {after:?}");

        rig.send(PlayerCommand::TogglePause);
        rig.wait(|s| s.contains("| paused")).expect("paused status");
        thread::sleep(Duration::from_millis(100));
        while rig.frame_rx.try_recv().is_ok() {}
        let while_paused = recv_frames_for(&rig.frame_rx, Duration::from_millis(300));
        assert!(
            while_paused.is_empty(),
            "frames while paused: {while_paused:?}"
        );

        rig.send(PlayerCommand::TogglePause);
        let resumed = recv_frames_for(&rig.frame_rx, Duration::from_millis(300));
        assert!(!resumed.is_empty(), "no frames after resume");

        rig.quit();
        let _ = std::fs::remove_file(&path);
    }

    /// External `--sub` cues show in the status, survive seeks, hide with V
    /// and cycle with S, all through the engine.
    #[test]
    fn external_subtitles_survive_seek_and_toggle() {
        let Some(path) = sample_or_skip(h264_sample("external-subs.mp4")) else {
            return;
        };
        let vtt = temp_dir().join("external.vtt");
        std::fs::write(
            &vtt,
            "WEBVTT\n\n00:00:00.000 --> 00:01:00.000\nKept after seek\n",
        )
        .unwrap();
        let source = SourceArgs {
            subtitle: Some(vtt.clone()),
            ..local_source(&path)
        };
        let engine = load_external_subtitles(&source)
            .expect("load")
            .expect("engine");
        assert_eq!(engine.cue_count(), 1);
        let Some(rig) = start_bridge(&source) else {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(&vtt);
            return;
        };

        let line = rig
            .wait(|s| s.contains("\"Kept after seek\""))
            .expect("external cue shown");
        assert!(
            line.contains("subs external") && line.contains("[H.264"),
            "{line}"
        );

        rig.send(PlayerCommand::SeekRelative(2.0));
        let line = rig
            .wait(|s| s.starts_with("00:02"))
            .expect("status after seek");
        assert!(
            line.contains("\"Kept after seek\""),
            "external cues kept: {line}"
        );

        rig.send(PlayerCommand::ToggleSubtitles);
        let line = rig.wait(|s| s.contains("(hidden)")).expect("hidden");
        assert!(
            !line.contains('"'),
            "hidden subtitles are not shown: {line}"
        );
        rig.send(PlayerCommand::ToggleSubtitles);
        rig.wait(|s| s.contains("\"Kept after seek\""))
            .expect("shown again");

        rig.send(PlayerCommand::NextSubtitleTrack);
        let line = rig.wait(|s| s.contains("subs off")).expect("off");
        assert!(!line.contains('"'), "{line}");
        rig.send(PlayerCommand::NextSubtitleTrack);
        rig.wait(|s| s.contains("subs external") && s.contains("\"Kept after seek\""))
            .expect("external again");

        rig.quit();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&vtt);
    }

    /// End to end on an HEVC clip through the engine: Matroska demux ->
    /// VaapiHevcDecoder -> A/V sync -> frames, with embedded subtitles in the
    /// status, speed, subtitle/audio track switching, seek and quit.
    #[test]
    fn hevc_playback_end_to_end() {
        let Some(path) = sample_or_skip(hevc_mkv_sample("hevc-play.mkv")) else {
            return;
        };
        let Some(rig) = start_bridge(&local_source(&path)) else {
            let _ = std::fs::remove_file(&path);
            return;
        };

        // Frames flow in order from the start, as 8-bit SDR NV12.
        let first = rig
            .frame_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("first HEVC frame");
        assert_eq!(first.format, PixelFormat::Nv12);
        assert_eq!(first.transfer, TransferFunction::Sdr);
        assert_eq!((first.width, first.height), (320, 240));
        assert!(first.pts_secs < 0.1, "starts at 0: {}", first.pts_secs);
        let before = recv_frames_for(&rig.frame_rx, Duration::from_millis(300));
        assert!(before.len() >= 4, "too few frames presented: {before:?}");
        assert!(before.windows(2).all(|w| w[0] < w[1]), "{before:?}");

        let line = rig
            .wait(|s| s.contains("\"Hello HEVC\"") && s.contains("[HEVC 8-bit SDR]"))
            .expect("embedded subtitle and badge in status");
        assert!(line.contains("subs 1/1 eng"), "{line}");
        assert!(
            line.contains("audio 1/2") && line.contains("1.00x"),
            "{line}"
        );

        rig.send(PlayerCommand::SpeedUp);
        rig.wait(|s| s.contains("1.25x")).expect("speed up");
        rig.send(PlayerCommand::SpeedDown);
        rig.send(PlayerCommand::SpeedDown);
        rig.wait(|s| s.contains("0.75x")).expect("speed down");
        rig.send(PlayerCommand::SpeedUp);
        rig.wait(|s| s.contains("1.00x")).expect("normal speed");

        rig.send(PlayerCommand::ToggleSubtitles);
        let line = rig
            .wait(|s| s.contains("subs 1/1 eng (hidden)"))
            .expect("hidden");
        assert!(!line.contains('"'), "{line}");
        rig.send(PlayerCommand::ToggleSubtitles);
        rig.wait(|s| !s.contains("(hidden)")).expect("shown");

        rig.send(PlayerCommand::NextAudioTrack);
        rig.wait(|s| s.contains("audio 2/2"))
            .expect("second audio track");
        rig.send(PlayerCommand::NextSubtitleTrack);
        rig.wait(|s| s.contains("subs off")).expect("subtitles off");
        rig.send(PlayerCommand::NextSubtitleTrack);
        rig.wait(|s| s.contains("subs 1/1 eng"))
            .expect("subtitle track again");
        rig.send(PlayerCommand::CycleFit);

        while rig.frame_rx.try_recv().is_ok() {}
        let before_seek = rig
            .frame_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("frame before seek")
            .pts_secs;
        rig.send(PlayerCommand::SeekRelative(1.5));
        let after = recv_frames_for(&rig.frame_rx, Duration::from_millis(300));
        let last = *after.last().expect("frames after seek");
        assert!(
            last >= before_seek + 1.4,
            "seek from {before_seek}: {after:?}"
        );
        rig.wait(|s| s.contains("\"Third line\""))
            .expect("cue after the seek");

        rig.quit();
        let _ = std::fs::remove_file(&path);
    }

    // -- headless decode ----------------------------------------------------------------

    fn check_hevc_report(info: &MediaInfo, report: &HeadlessReport) {
        assert_eq!(info.audio_tracks.len(), 2);
        assert_eq!(info.subtitle_tracks.len(), 1);
        assert_eq!(info.subtitle_tracks[0].lang, "eng");
        let decoder = report.decoder.as_deref().unwrap_or_default();
        assert!(decoder.to_ascii_lowercase().contains("hevc"), "{decoder}");
        assert_eq!(report.video.frames, 100, "4 s at 25 fps");
        // Untagged SD content: the matrix is the decoder's call (BT.601 here).
        let [((format, transfer, _), count)] = report.video.kinds[..] else {
            panic!("one picture kind expected: {:?}", report.video.kinds);
        };
        assert_eq!(
            (format, transfer, count),
            (PixelFormat::Nv12, TransferFunction::Sdr, 100)
        );
        let first = report.video.first.as_ref().expect("first frame");
        assert!(first.pts < 0.01 && (first.width, first.height) == (320, 240));
        assert!(
            report.audio_decoded && report.audio_secs > 3.5,
            "{report:?}"
        );
        assert_eq!(report.subtitle_packets, 3);
        assert_eq!(report.subtitle_cues, 3);
    }

    /// --headless-decode of the HEVC clip: tracks, frame formats and cues.
    #[test]
    fn headless_decode_hevc_reports_tracks_formats_and_cues() {
        let Some(path) = sample_or_skip(hevc_mkv_sample("hevc-headless.mkv")) else {
            return;
        };
        let source = SourceArgs {
            input: path.to_string_lossy().into_owned(),
            ..SourceArgs::default()
        };
        let mut demuxer = open_source(&source).expect("open sample");
        let info = demuxer.info().clone();
        if decoder_or_skip(&info, &path).is_none() {
            return;
        }
        let report = decode_all(demuxer.as_mut(), &info).expect("decode");
        report.print();
        check_hevc_report(&info, &report);
        headless_decode(&source).expect("CLI headless decode");
        let _ = std::fs::remove_file(&path);
    }

    /// True when this ffmpeg's libx265 can encode 10-bit 4:2:0.
    fn libx265_10bit() -> bool {
        std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-h", "encoder=libx265"])
            .output()
            .is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.contains("Supported pixel formats") && l.contains("yuv420p10le"))
            })
    }

    /// HEVC Main10 HDR10 decodes to P010 frames flagged PQ / BT.2020. Needs
    /// a 10-bit libx265 and VAProfileHEVCMain10.
    #[test]
    fn headless_decode_hevc_main10_hdr10_reports_p010_pq() {
        if !libx265_10bit() {
            eprintln!("this ffmpeg's libx265 is 8-bit only; skipping");
            return;
        }
        let main10 = hwdec::probe_vaapi()
            .is_ok_and(|info| info.profiles.iter().any(|p| p == "VAProfileHEVCMain10"));
        if !main10 {
            eprintln!("no VAProfileHEVCMain10; skipping");
            return;
        }
        let Some(path) = sample_or_skip(ffmpeg(
            "hevc-hdr10.mkv",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=1",
                "-pix_fmt",
                "yuv420p10le",
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:keyint=25:colorprim=bt2020:transfer=smpte2084:\
                 colormatrix=bt2020nc:hdr10=1",
            ],
        )) else {
            return;
        };
        let mut demuxer = demux::open_file(&path).expect("open");
        let info = demuxer.info().clone();
        let report = decode_all(demuxer.as_mut(), &info).expect("decode");
        assert_eq!(report.video.frames, 25);
        assert_eq!(
            report.video.kinds,
            vec![(
                (PixelFormat::P010, TransferFunction::Pq, ColorSpace::Bt2020),
                25
            )]
        );
        let _ = std::fs::remove_file(&path);
    }

    // -- --headless-zerocopy ------------------------------------------------------------

    #[test]
    fn parses_headless_zerocopy() {
        assert!(matches!(
            parse_args(&args(&["--headless-zerocopy", "clip.webm"])),
            Ok(Mode::HeadlessZeroCopy(s)) if s.input == "clip.webm" && s.headers.is_empty()
        ));
        let mode = parse_args(&args(&[
            "--sub",
            "en.srt",
            "--header",
            "Authorization: Bearer s3cr3t",
            "--headless-zerocopy",
            "https://cdn.example.com/hls/master.m3u8?token=q-s3cr3t",
        ]))
        .expect("args");
        let Mode::HeadlessZeroCopy(source) = &mode else {
            panic!("expected zero-copy mode: {mode:?}");
        };
        assert_eq!(source.subtitle.as_deref(), Some(Path::new("en.srt")));
        assert_eq!(source.headers.len(), 1);
        let debug = format!("{mode:?}");
        assert!(
            debug.contains("master.m3u8") && !debug.contains("s3cr3t") && !debug.contains("token"),
            "{debug}"
        );

        assert!(parse_args(&args(&["--headless-zerocopy"])).is_err());
        assert!(parse_args(&args(&["--headless-zerocopy", "--sub", "a.srt"])).is_err());
        assert!(parse_args(&args(&["--headless-zerocopy", "a.ts", "b.ts"])).is_err());
        assert!(parse_args(&args(&[
            "--headless-zerocopy",
            "a.ts",
            "--headless-zerocopy",
            "b.ts"
        ]))
        .is_err());
        let both = parse_args(&args(&[
            "--headless-decode",
            "a.ts",
            "--headless-zerocopy",
            "b.ts",
        ]))
        .expect_err("cannot combine");
        assert!(format!("{both:#}").contains("cannot be combined"));
        assert!(parse_args(&args(&["--probe-vaapi", "--headless-zerocopy", "a.ts"])).is_err());
        assert!(parse_args(&args(&["--header", "A: b", "--headless-zerocopy", "a.ts"])).is_err());
        // Errors name the option, never the (possibly secret) URL.
        let err = parse_args(&args(&[
            "--headless-zerocopy",
            "https://h/a.m3u8?sig=s3cr3t",
            "https://h/b.m3u8?sig=s3cr3t",
        ]))
        .expect_err("two sources");
        assert!(!format!("{err:#}").contains("s3cr3t"));
    }

    // -- --bench ------------------------------------------------------------------------

    #[test]
    fn parses_bench() {
        let mode = parse_args(&args(&["--bench", "clip.mkv"])).expect("bench");
        assert!(matches!(
            &mode,
            Mode::Bench(s, o) if s.input == "clip.mkv" && *o == BenchOptions::default()
        ));
        let mode = parse_args(&args(&[
            "--header",
            "Authorization: Bearer s3cr3t",
            "--bench",
            "https://cdn.example.com/a.mkv?token=s3cr3t",
            "--sw",
            "--secs",
            "2.5",
            "--json",
        ]))
        .expect("bench options");
        let Mode::Bench(source, options) = &mode else {
            panic!("expected bench: {mode:?}");
        };
        assert_eq!(source.headers.len(), 1);
        assert_eq!(
            *options,
            BenchOptions {
                software: true,
                secs: 2.5,
                json: true
            }
        );
        assert!(!format!("{mode:?}").contains("s3cr3t"));
        assert!(parse_args(&args(&["--bench"])).is_err());
        assert!(parse_args(&args(&["--bench", "a.mkv", "--secs"])).is_err());
        assert!(parse_args(&args(&["--bench", "a.mkv", "--secs", "0"])).is_err());
        assert!(parse_args(&args(&["--bench", "a.mkv", "--secs", "nan"])).is_err());
        assert!(parse_args(&args(&["--bench", "a.mkv", "--headless-decode", "b.mkv"])).is_err());
        let err = parse_args(&args(&["--sw", "a.mkv"])).expect_err("--sw without --bench");
        assert!(format!("{err:#}").contains("only applies to --bench"));
        assert!(parse_args(&args(&["--headless-decode", "a.mkv", "--json"])).is_err());
        assert!(parse_args(&args(&["--probe-vaapi", "--json"])).is_err());
    }

    #[test]
    fn bench_sample_log_collects_every_new_sample_once() {
        let mut ring = Ring::new();
        let mut log = SampleLog::default();
        for i in 0..10 {
            ring.push(i as f32);
        }
        log.absorb(&ring);
        log.absorb(&ring);
        assert_eq!(log.values.len(), 10);
        for i in 10..15 {
            ring.push(i as f32);
        }
        log.absorb(&ring);
        assert_eq!(log.values, (0..15).map(|i| i as f32).collect::<Vec<_>>());
        // More than a window between two looks: the overflow is counted.
        for i in 0..(veylo_player::diag::DIAG_WINDOW + 5) {
            ring.push(i as f32);
        }
        log.absorb(&ring);
        assert_eq!(log.lost, 5);
        let s = Summary::of(&[1.0, 2.0, 3.0, 4.0, f32::NAN]);
        assert_eq!((s.p50, s.p95, s.max, s.n), (2.0, 4.0, 4.0, 4));
        assert_eq!(Summary::of(&[]), Summary::default());
    }

    fn sample_report() -> BenchReport {
        BenchReport {
            decoder: decoder_label("vaapi-hevc (/dev/dri/renderD128, Mesa)"),
            hw_active: true,
            fallback: "none",
            play_secs: 10.0,
            decoded_frames: 240,
            decoded_fps: 23.98,
            presented_fps: 23.9,
            vsync_coalesced: 0,
            budget_ms: 41.7,
            decode: Summary {
                p50: 3.0,
                p95: 6.0,
                max: 9.0,
                n: 240,
            },
            late: Summary {
                p50: 1.0,
                p95: 4.0,
                max: 12.0,
                n: 240,
            },
            deliver: Summary {
                p50: 41.7,
                p95: 43.0,
                max: 50.0,
                n: 239,
            },
            samples_lost: 0,
            drops_late: 0,
            drops_host: 0,
            drops_decode_error: 0,
            drops_fallback: 0,
            drops_preroll: 3,
            rebuffers: 0,
            rebuffer_ms: 0,
            startup_ms: Some(180),
            audio_underruns: 0,
            audio_short_callbacks: 0,
            audio_underrun_ms: 0.0,
            ended: false,
        }
    }

    #[test]
    fn bench_report_grades_against_the_targets() {
        let good = sample_report();
        assert!(good.passed());
        assert_eq!(good.decoder, "vaapi-hevc");
        let text = good.text();
        assert!(text.contains("Verdict   : PASS"), "{text}");
        assert!(!text.contains("/dev/dri"), "{text}");
        let json = good.json();
        assert!(json.starts_with('{') && json.ends_with('}'), "{json}");
        assert!(json.contains("\"pass\":true"), "{json}");
        assert!(json.contains("\"decoder\":\"vaapi-hevc\""), "{json}");
        assert!(json.contains("\"startup_ms\":180"), "{json}");
        assert_eq!(json.matches('{').count(), json.matches('}').count());

        let late = BenchReport {
            late: Summary {
                p95: 25.0,
                ..good.late
            },
            ..good.clone()
        };
        assert!(!late.passed());
        assert!(late.json().contains("\"late_p95\":false"));
        // 1 drop in 240 is 0.42 %: over the 0.1 % target.
        let dropping = BenchReport {
            drops_late: 1,
            ..good.clone()
        };
        assert!((dropping.drop_pct() - 100.0 / 240.0).abs() < 1e-9);
        assert!(!dropping.passed());
        assert!(dropping.text().contains("Verdict   : FAIL"));
        let slow = BenchReport {
            decode: Summary {
                p95: 50.0,
                ..good.decode
            },
            ..good.clone()
        };
        assert!(!slow.passed());
        let nothing = BenchReport {
            decoded_frames: 0,
            ..good
        };
        assert!(!nothing.passed());
        assert!(nothing.json().contains("\"frames\":false"));
    }

    #[test]
    fn zerocopy_target_is_capped() {
        assert_eq!(zerocopy_target_size(320, 240), (320, 240));
        assert_eq!(zerocopy_target_size(640, 360), (640, 360));
        assert_eq!(zerocopy_target_size(1920, 1080), (640, 360));
        assert_eq!(zerocopy_target_size(3840, 2160), (640, 360));
        assert_eq!(zerocopy_target_size(1440, 1080), (480, 360));
        assert_eq!(zerocopy_target_size(1080, 1920), (203, 360));
        assert_eq!(zerocopy_target_size(0, 0), ZEROCOPY_MAX_TARGET);
        assert_eq!(zerocopy_target_size(100_000, 1), (640, 1));
    }

    #[test]
    fn rgba_stats_of_pictures() {
        let black = [0u8, 0, 0, 255].repeat(100);
        let stats = rgba_stats(&black);
        assert_eq!(stats.mean_brightness, 0.0);
        assert_eq!(stats.non_black, 0.0);
        let mut half = black.clone();
        for px in half.as_chunks_mut::<4>().0.iter_mut().take(50) {
            px[..3].copy_from_slice(&[255, 255, 255]);
        }
        let stats = rgba_stats(&half);
        assert!((stats.mean_brightness - 127.5).abs() < 1e-9, "{stats:?}");
        assert!((stats.non_black - 0.5).abs() < 1e-12);
        assert_ne!(stats.checksum, rgba_stats(&black).checksum);
        // Alpha does not count.
        let mut translucent = half.clone();
        translucent[3] = 0;
        assert_eq!(rgba_stats(&translucent), stats);
        assert_eq!(rgba_stats(&[]).non_black, 0.0);
    }

    #[test]
    fn egl_probe_description() {
        let probe = EglDmaBufProbe {
            egl_platform: "surfaceless".into(),
            egl_vendor: "Mesa Project".into(),
            egl_version: "1.5".into(),
            gl_renderer: "Apple M1 (G13G B1)".into(),
            gl_version: "OpenGL ES 3.2 Mesa".into(),
            has_dmabuf_import: true,
            has_dmabuf_modifiers: true,
            has_external_oes: true,
            has_r16_norm: true,
        };
        let text = describe_egl_probe(&probe).join("\n");
        for want in [
            "surfaceless",
            "Mesa Project",
            "Apple M1 (G13G B1)",
            "OpenGL ES 3.2",
            "EGL_EXT_image_dma_buf_import          : yes",
            "EGL_EXT_image_dma_buf_import_modifiers: yes",
            "GL_OES_EGL_image_external (OES)       : yes",
            "GL_EXT_texture_norm16 (P010 two-plane): yes",
            "ready (NV12 + P010)",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        let none = describe_egl_probe(&EglDmaBufProbe::default()).join("\n");
        assert!(none.contains("unavailable (no DMA-BUF import)"), "{none}");
        assert_eq!(
            import_path_label(Some(DmaBufImportPath::TwoPlaneTexture2D)),
            "TwoPlane"
        );
        assert_eq!(
            import_path_label(Some(DmaBufImportPath::ExternalOes)),
            "ExternalOes"
        );
    }

    /// `--probe-vaapi` end to end, including the EGL/GLES import report.
    #[test]
    fn probe_reports_egl_dmabuf_import() {
        match dmabuf_egl::probe_egl_dmabuf() {
            Ok(probe) => {
                println!("{}", describe_egl_probe(&probe).join("\n"));
                assert!(
                    probe.has_dmabuf_import || !require_vaapi(),
                    "no EGL_EXT_image_dma_buf_import: {probe:?}"
                );
                assert!(!probe.gl_renderer.is_empty() && !probe.gl_version.is_empty());
            }
            Err(e) => {
                assert!(!require_vaapi(), "EGL probe failed: {e}");
                eprintln!("no headless EGL ({e}); skipping");
                return;
            }
        }
        if hwdec::probe_vaapi().is_ok() {
            probe_vaapi().expect("--probe-vaapi");
        }
    }

    /// The headless zero-copy renderer, or `None` (skip) without
    /// `VEYLO_REQUIRE_VAAPI`.
    fn renderer_or_skip() -> Option<EglDmaBufRenderer> {
        match EglDmaBufRenderer::new_headless() {
            Ok(renderer) => Some(renderer),
            Err(e) => {
                assert!(!require_vaapi(), "EGL/GLES renderer required: {e}");
                eprintln!("no headless EGL renderer ({e}); skipping");
                None
            }
        }
    }

    fn has_vaapi_profile(profile: &str) -> bool {
        hwdec::probe_vaapi().is_ok_and(|info| info.profiles.iter().any(|p| p == profile))
    }

    fn has_encoder(name: &str) -> bool {
        std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-h", &format!("encoder={name}")])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(name))
    }

    /// `secs` of 320x240 30 fps testsrc2 as VP9 (profile 0 8-bit or profile
    /// 2 10-bit) in WebM.
    fn vp9_webm_sample(name: &str, secs: u32, ten_bit: bool) -> Option<PathBuf> {
        let source = format!("testsrc2=size=320x240:rate=30:duration={secs}");
        let (profile, pix_fmt) = if ten_bit {
            ("2", "yuv420p10le")
        } else {
            ("0", "yuv420p")
        };
        ffmpeg(
            name,
            &[
                "-f",
                "lavfi",
                "-i",
                &source,
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                profile,
                "-pix_fmt",
                pix_fmt,
                "-b:v",
                "400k",
                "-g",
                "30",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-f",
                "webm",
            ],
        )
    }

    /// Checks a zero-copy run of `frames` 320x240 frames of `fourcc`: every
    /// frame went through the GPU, the first and last are real pictures and
    /// no EGL image outlived its frame.
    fn check_zerocopy_report(report: &ZeroCopyReport, frames: u64, fourcc: u32) {
        report.print();
        assert_eq!(report.frames, frames, "{report:?}");
        assert_eq!(report.target, (320, 240));
        assert_eq!(report.live_egl_images, 0, "EGL images leaked");
        assert_eq!(
            report.peak_live_egl_images, 0,
            "EGL images kept between frames"
        );
        assert!(report.fps() > 0.0 && report.render_secs > 0.0);
        let [(format, count)] = report.formats[..] else {
            panic!("one DMA-BUF layout expected: {:?}", report.formats);
        };
        assert_eq!(count, frames);
        assert_eq!(fourcc_name(format.fourcc), fourcc_name(fourcc));
        assert_eq!(format.planes, 2);
        assert!(format.import.is_some(), "no import path recorded");
        let first = report.first.as_ref().expect("first frame");
        let last = report.last.as_ref().expect("last frame");
        // MPEG-TS keeps the encoder's B-frame delay (0.08 s at 25 fps).
        assert!(first.pts < 0.2, "{first:?}");
        assert!(last.pts > first.pts);
        for frame in [first, last] {
            assert_eq!((frame.width, frame.height), (320, 240));
            assert!(frame.surface.0 >= 320 && frame.surface.1 >= 240);
            // testsrc2 is colourful nearly everywhere: never a black picture.
            assert!(frame.rgba.non_black > 0.5, "black picture: {frame:?}");
            assert!(frame.rgba.mean_brightness > 20.0, "{frame:?}");
        }
        assert_ne!(
            first.rgba.checksum, last.rgba.checksum,
            "picture never changed"
        );
    }

    /// VP9 profile 0 in WebM: VA-API VP9 decode -> DMA-BUF -> EGLImage ->
    /// GLES shader, every frame, through `--headless-zerocopy`.
    #[test]
    fn headless_zerocopy_vp9_webm() {
        if !has_encoder("libvpx-vp9") || !has_vaapi_profile("VAProfileVP9Profile0") {
            assert!(
                !require_vaapi(),
                "libvpx-vp9 and VAProfileVP9Profile0 required"
            );
            eprintln!("no libvpx-vp9 encoder or VA-API VP9; skipping");
            return;
        }
        let Some(path) = sample_or_skip(vp9_webm_sample("zc-vp9.webm", 2, false)) else {
            return;
        };
        let Some(mut renderer) = renderer_or_skip() else {
            let _ = std::fs::remove_file(&path);
            return;
        };
        let source = local_source(&path);
        let mut demuxer = open_source(&source).expect("open WebM");
        let info = demuxer.info().clone();
        assert_eq!(
            info.video.as_ref().map(|v| v.codec.clone()),
            Some(VideoCodec::Vp9)
        );
        let report = zerocopy_all(demuxer.as_mut(), &info, &mut renderer).expect("zero-copy");
        assert!(
            report.decoder.to_ascii_lowercase().contains("vp9"),
            "{}",
            report.decoder
        );
        check_zerocopy_report(&report, 60, hwdec::DRM_FORMAT_NV12);
        assert_eq!(
            report.formats[0].0.kind.0,
            PixelFormat::Nv12,
            "{:?}",
            report.formats
        );
        assert_eq!(renderer.live_egl_images(), 0);

        // And through the CLI entry point with its own renderer.
        let cli = headless_zerocopy(&source).expect("--headless-zerocopy");
        assert_eq!(cli.frames, 60);
        assert_eq!(cli.live_egl_images, 0);
        let _ = std::fs::remove_file(&path);
    }

    /// VP9 profile 2 (10-bit) decodes to P010 DMA-BUFs and draws zero-copy.
    #[test]
    fn headless_zerocopy_vp9_10bit_webm() {
        if !has_encoder("libvpx-vp9") || !has_vaapi_profile("VAProfileVP9Profile2") {
            eprintln!("no libvpx-vp9 encoder or VAProfileVP9Profile2; skipping");
            return;
        }
        let Some(path) = sample_or_skip(vp9_webm_sample("zc-vp9-10bit.webm", 1, true)) else {
            return;
        };
        let Some(mut renderer) = renderer_or_skip() else {
            let _ = std::fs::remove_file(&path);
            return;
        };
        let mut demuxer = open_source(&local_source(&path)).expect("open WebM");
        let info = demuxer.info().clone();
        let report = zerocopy_all(demuxer.as_mut(), &info, &mut renderer).expect("zero-copy");
        check_zerocopy_report(&report, 30, hwdec::DRM_FORMAT_P010);
        assert_eq!(report.formats[0].0.kind.0, PixelFormat::P010);
        let _ = std::fs::remove_file(&path);
    }

    /// A 3 s 320x240 25 fps H.264 + AAC VOD HLS rendition (1 s MPEG-TS
    /// segments) in its own directory: the directory and its playlist.
    fn hls_sample(name: &str) -> Option<(PathBuf, PathBuf)> {
        let dir = temp_dir().join(name);
        std::fs::create_dir_all(&dir).ok()?;
        let playlist = dir.join("media.m3u8");
        let status = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=3",
            ])
            .args([
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=3",
            ])
            .args([
                "-c:v", "libx264", "-g", "25", "-bf", "2", "-pix_fmt", "yuv420p",
            ])
            .args(["-c:a", "aac", "-ac", "2"])
            .args(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"])
            .arg("-hls_segment_filename")
            .arg(dir.join("seg%d.ts"))
            .arg(&playlist)
            .status()
            .ok()?;
        (status.success() && playlist.exists()).then_some((dir, playlist))
    }

    /// HLS (m3u8 + MPEG-TS segments) through `--headless-zerocopy`, from a
    /// local playlist and over HTTP with a required header and a token in
    /// the query: H.264 VA-API -> DMA-BUF -> EGL/GLES on every frame.
    #[test]
    fn headless_zerocopy_hls_local_and_http() {
        if !has_vaapi_profile("VAProfileH264High") {
            assert!(!require_vaapi(), "VAProfileH264High required");
            eprintln!("no VA-API H.264; skipping");
            return;
        }
        let Some((dir, playlist)) = hls_sample("zc-hls") else {
            assert!(!require_vaapi(), "ffmpeg could not create the HLS sample");
            eprintln!("ffmpeg unavailable; skipping");
            return;
        };
        let Some(mut renderer) = renderer_or_skip() else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };

        // Local playlist.
        let local = local_source(&playlist);
        let mut demuxer = open_source(&local).expect("open local HLS");
        let info = demuxer.info().clone();
        assert_eq!(
            info.video.as_ref().map(|v| v.codec.clone()),
            Some(VideoCodec::H264)
        );
        let report = zerocopy_all(demuxer.as_mut(), &info, &mut renderer).expect("zero-copy");
        assert!(report.other_packets > 0, "the AAC packets are read past");
        check_zerocopy_report(&report, 75, hwdec::DRM_FORMAT_NV12);

        // The same rendition over HTTP: the header reaches every request.
        let files: Vec<(String, Vec<u8>)> = std::fs::read_dir(&dir)
            .expect("read HLS dir")
            .flatten()
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                (
                    format!("/hls/{name}"),
                    std::fs::read(entry.path()).expect("read"),
                )
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        let addr = serve_http_files(files, ("x-veylo-key", "k3y-s3cr3t"));
        let url = format!("http://{addr}/hls/media.m3u8?token=q-s3cr3t");
        let Mode::HeadlessZeroCopy(source) = parse_args(&args(&[
            "--header",
            "X-Veylo-Key: k3y-s3cr3t",
            "--headless-zerocopy",
            &url,
        ]))
        .expect("args") else {
            panic!("expected zero-copy mode");
        };
        let report = headless_zerocopy(&source).expect("zero-copy over HTTP");
        check_zerocopy_report(&report, 75, hwdec::DRM_FORMAT_NV12);
        let debug = format!("{report:?}");
        assert!(
            !debug.contains("s3cr3t") && !debug.contains("token"),
            "{debug}"
        );

        // Without the header the server refuses; the error keeps secrets out.
        let denied = SourceArgs {
            input: url.clone(),
            ..SourceArgs::default()
        };
        let err = headless_zerocopy(&denied).expect_err("403 must fail");
        let text = format!("{err:#}");
        assert!(text.contains("media.m3u8"), "{text}");
        assert!(
            !text.contains("s3cr3t") && !text.contains("token"),
            "{text}"
        );
    }

    // -- HTTP sources ---------------------------------------------------------------------

    /// Loopback HTTP/1.1 server with byte ranges that answers 403 unless a
    /// request carries `required` (lowercase name, value). Every path
    /// serves `data`.
    fn serve_http(data: Vec<u8>, required: (&'static str, &'static str)) -> SocketAddr {
        serve_http_files(vec![("*".into(), data)], required)
    }

    /// [`serve_http`] with one body per path (`*` matches any path); other
    /// paths answer 404. The query string is ignored.
    fn serve_http_files(
        files: Vec<(String, Vec<u8>)>,
        required: (&'static str, &'static str),
    ) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let files = Arc::new(files);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = files.clone();
                thread::spawn(move || {
                    let _ = serve_connection(stream, &files, required);
                });
            }
        });
        addr
    }

    fn serve_connection(
        stream: TcpStream,
        files: &[(String, Vec<u8>)],
        (name, value): (&str, &str),
    ) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        loop {
            let mut request = String::new();
            if reader.read_line(&mut request)? == 0 {
                return Ok(());
            }
            let head = request.starts_with("HEAD ");
            let target = request.split_whitespace().nth(1).unwrap_or("/");
            let path = target.split('?').next().unwrap_or(target).to_string();
            let mut authorized = false;
            let mut range_header: Option<String> = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    return Ok(());
                }
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let Some((k, v)) = line.split_once(':') else {
                    continue;
                };
                let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
                if k == name && v == value {
                    authorized = true;
                }
                if k == "range" {
                    range_header = Some(v.to_string());
                }
            }
            let data = files
                .iter()
                .find(|(p, _)| p == "*" || *p == path)
                .map(|(_, d)| d.as_slice());
            let range = match (data, &range_header) {
                (Some(data), Some(v)) if !data.is_empty() => {
                    v.strip_prefix("bytes=").and_then(|r| {
                        let (a, b) = r.split_once('-')?;
                        let a: usize = a.parse().ok()?;
                        let b = b.parse::<usize>().unwrap_or(data.len() - 1);
                        (a < data.len()).then_some((a, b.min(data.len() - 1)))
                    })
                }
                _ => None,
            };
            let (status, body, extra) = match (authorized, data, range) {
                (false, _, _) => ("403 Forbidden", &b"forbidden"[..], String::new()),
                (true, None, _) => ("404 Not Found", &b"not found"[..], String::new()),
                (true, Some(data), Some((a, b))) => (
                    "206 Partial Content",
                    &data[a..=b],
                    format!("Content-Range: bytes {a}-{b}/{}\r\n", data.len()),
                ),
                (true, Some(data), None) => ("200 OK", data, String::new()),
            };
            write!(
                writer,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\n{extra}\r\n",
                body.len()
            )?;
            if !head {
                writer.write_all(body)?;
            }
            writer.flush()?;
        }
    }

    /// `http://` sources stream through the same demux/decode path; the
    /// `--header` reaches the server, and errors never reveal the URL query.
    #[test]
    fn http_source_with_header_decodes_headless() {
        let Some(path) = sample_or_skip(hevc_mkv_sample("hevc-http.mkv")) else {
            return;
        };
        let data = std::fs::read(&path).expect("read sample");
        let _ = std::fs::remove_file(&path);
        let addr = serve_http(data, ("x-veylo-key", "k3y-s3cr3t"));
        let url = format!("http://{addr}/media/clip.mkv?token=q-s3cr3t");
        assert_eq!(display_name(&url), "clip.mkv");

        // Without the header the server refuses, and nothing secret leaks.
        let denied = SourceArgs {
            input: url.clone(),
            ..SourceArgs::default()
        };
        let err = open_source(&denied).err().expect("403 must fail");
        let text = format!("{err:#}");
        assert!(text.contains("clip.mkv"), "{text}");
        assert!(
            !text.contains("s3cr3t") && !text.contains("token"),
            "{text}"
        );

        let Mode::HeadlessDecode(source) = parse_args(&args(&[
            "--header",
            "X-Veylo-Key: k3y-s3cr3t",
            "--headless-decode",
            &url,
        ]))
        .expect("args") else {
            panic!("expected headless mode");
        };
        let mut demuxer = open_source(&source).expect("open over HTTP");
        let info = demuxer.info().clone();
        assert_eq!(
            info.video.as_ref().map(|v| v.codec.clone()),
            Some(VideoCodec::Hevc)
        );
        if decoder_or_skip(&info, &path).is_none() {
            return;
        }
        let report = decode_all(demuxer.as_mut(), &info).expect("decode over HTTP");
        check_hevc_report(&info, &report);
    }
}
