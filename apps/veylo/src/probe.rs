use anyhow::{anyhow, bail, ensure, Result};
use std::time::{Duration, Instant};
use veylo_player::engine::{EngineConfig, PlayerEngine};

pub fn run(require_hardware: bool) -> Result<()> {
    for (name, bytes) in [
        ("H.264", include_bytes!("../assets/selftest.mp4").as_slice()),
        (
            "HDR10",
            include_bytes!("../assets/selftest-hdr.mp4").as_slice(),
        ),
    ] {
        // The HDR10 clip is H.264 High 10, which only libavcodec decodes in software (no GPU
        // decoder takes 10-bit H.264). Without it the clip proves nothing about this build.
        if name == "HDR10" && !veylo_player::swdec::probe_software_10bit().contains(&"h264") {
            println!(
                "HDR10  skipped: no 10-bit H.264 software decoder (libavcodec) on this machine"
            );
            continue;
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("clip.mp4");
        std::fs::write(&path, bytes)?;
        let mut cfg = EngineConfig::new(path.to_string_lossy());
        cfg.enable_audio_output = false;
        cfg.prefer_hwdec = true;
        // A stock CI machine has no GPU decoder and may ship without libavcodec and OpenH264:
        // then nothing here can decode H.264 and the clip proves nothing about the build.
        // `--require-hardware` keeps it a failure.
        let may_skip = name == "H.264"
            && !require_hardware
            && !veylo_player::swdec::probe_software().contains(&"h264");
        const NO_DECODER: &str =
            "H.264  skipped: no H.264 decoder on this machine (no hardware decoder, libavcodec or OpenH264)";
        let start = Instant::now();
        let (handle, frames, _events) = match PlayerEngine::start(cfg) {
            Ok(started) => started,
            Err(_) if may_skip => {
                println!("{NO_DECODER}");
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let mut count = 0;
        let mut first = 0;
        let mut hw = true;
        while start.elapsed() < Duration::from_secs(10) {
            if let Ok(frame) = frames.recv_timeout(Duration::from_millis(40)) {
                ensure!(frame.width() > 0 && frame.height() > 0);
                if count == 0 {
                    first = start.elapsed().as_millis();
                }
                hw &= handle.diagnostics().decoder.hw_active;
                count += 1;
            }

            let state = handle.state_arc();
            if state.ended || state.error.is_some() {
                break;
            }
        }
        let state = handle.state_arc();
        handle.join();
        hw &= count > 0;
        println!(
            "{name}  {}  hardware={hw}  frames={count}  dropped={}  first={first}ms",
            state.hwdec, state.dropped_frames
        );
        let played = state.ended && count > 0 && state.error.is_none();
        if !played && may_skip {
            println!("{NO_DECODER}");
            continue;
        }
        ensure!(played, "clip failed");
        if name == "H.264" {
            ensure!(!require_hardware || hw, "hardware decode unavailable");
        } else {
            ensure!(
                state.transfer == veylo_player::TransferFunction::Pq
                    && state.color_space == veylo_player::ColorSpace::Bt2020,
                "HDR metadata mismatch"
            );
        }
    }
    Ok(())
}

/// How long `--profile-stream` waits for the first picture.
const PROFILE_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long it counts pictures after the first, unless
/// `VEYLO_PROFILE_SECONDS` says otherwise (clamped to 3..=120).
const PROFILE_WINDOW_SECS: f64 = 12.0;
const PROFILE_WINDOW_RANGE: (f64, f64) = (3.0, 120.0);
const PROFILE_POLL: Duration = Duration::from_millis(200);
/// The closing stretch reported on its own, so an early fallback or startup
/// hiccup is told apart from the sustained rate.
const PROFILE_TAIL_SECS: f64 = 5.0;

/// `--profile-stream`: plays one source read from stdin (an `https://` URL
/// or a local path) muted for the window after its first picture and prints
/// only aggregate engine figures. Pictures are counted as the engine hands
/// them over and dropped at once: no upload, no display, no 60 Hz sink.
/// Nothing printed or returned names the source or carries an engine error.
///
/// Optional environment: `VEYLO_PROFILE_START_SECS` (start position, default
/// 0), `VEYLO_PROFILE_SECONDS` (window, default 12, clamped to 3..=120) and
/// `VEYLO_PROFILE_SOFTWARE=1` (software decoding into the same CPU frames),
/// `VEYLO_PROFILE_DMABUF=0|1` (zero-copy DMA-BUF frames, as the app's EGL
/// presenter uses; default on) and `VEYLO_PROFILE_FLUTTER_CONFIG=0|1` (the
/// app's own open config: 256 MiB disk cache, 2 parallel connections and the
/// app cache directory; default on) and `VEYLO_PROFILE_CONNECTIONS=1..=4`
/// (HTTP connections per source; default the app's own count) and
/// `VEYLO_PROFILE_START_LEAD=<secs>` (HTTP lead before the clock starts,
/// 0..=10; default the app's own). The window opens at the first picture
/// delivered while the engine is no longer buffering, so a start-up wait for
/// the lead counts as start-up time, not as missing frames.
pub(crate) fn profile_stream() -> Result<()> {
    let settings = ProfileSettings::from_env().inspect_err(|e| eprintln!("{e}"))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|_| anyhow!("profile: could not read the source from stdin"))?;
    let source = line.trim().to_owned();
    drop(line);
    if !source_allowed(&source) {
        bail!("profile: expected one https:// URL or an existing local path on stdin");
    }
    let mut cfg = if settings.flutter_config {
        crate::playback::config::build_engine_config(
            source,
            &crate::playback::config::PlaybackConfig {
                prefer_dmabuf: settings.dmabuf,
                prefer_hwdec: !settings.software,
                start_secs: settings.start_secs,
                ..Default::default()
            },
        )
    } else {
        let mut cfg = EngineConfig::new(source);
        cfg.start_secs = settings.start_secs;
        cfg.prefer_hwdec = !settings.software;
        cfg.prefer_dmabuf = settings.dmabuf;
        cfg.enable_audio_output = true;
        cfg.disk_cache_bytes = 0;
        cfg
    };
    if let Some(n) = settings.connections {
        cfg.parallel_connections = n;
    }
    if let Some(secs) = settings.start_lead {
        cfg.start_lead_secs = secs;
    }
    let connections = cfg.parallel_connections;
    let start_lead = cfg.start_lead_secs;
    let started = Instant::now();
    let (handle, frames, _states) = PlayerEngine::start(cfg)
        .map_err(|_| anyhow!("profile: the engine could not open the source"))?;
    let _ = handle.send(veylo_player::engine::EngineCommand::SetMuted(true));

    let window_target = Duration::from_secs_f64(settings.window_secs);
    let mut first: Option<Instant> = None;
    let mut base: Option<Baseline> = None;
    let mut received = 0u64;
    // Pictures delivered while the engine was still buffering (a preview).
    let mut preroll_frames = 0u64;
    let mut first_picture: Option<Instant> = None;
    // Every picture by kind, the first included: zero-copy (DMA-BUF /
    // hardware buffer) or CPU planes.
    let (mut zero_copy_frames, mut cpu_frames) = (0u64, 0u64);
    // Seconds after the first picture at which each picture arrived (the
    // first itself at 0), and the late-drop counter at each poll.
    let mut arrivals: Vec<f64> = Vec::new();
    let mut late_samples: Vec<(f64, u64)> = Vec::new();
    let mut hw_lost_at: Option<f64> = None;
    // Seconds after the first picture at which the first in-window rebuffer began.
    let mut first_rebuffer_at: Option<f64> = None;
    let mut first_rebuffer_cause = "n/a";
    // HTTP lead (seconds of media) at the first picture.
    let mut http_ahead_at_first = 0.0f32;
    let mut decode = Vec::new();
    let mut decode_seq: Option<u64> = None;
    let mut decode_lost = 0u64;
    let mut av_offset = Vec::new();
    let mut ahead_min = f64::INFINITY;
    let mut video_q_max = 0u8;
    let mut pending_max = 0u16;
    let mut next_poll = started;
    let mut outcome = "window_complete";
    loop {
        match frames.recv_timeout(Duration::from_millis(20)) {
            Ok(frame) => {
                if frame.width() > 0 && frame.height() > 0 {
                    match frame {
                        veylo_player::engine::EngineFrame::ZeroCopy(_) => zero_copy_frames += 1,
                        veylo_player::engine::EngineFrame::Cpu(_) => cpu_frames += 1,
                    }
                    let now = Instant::now();
                    first_picture.get_or_insert(now);
                    match first {
                        None if handle.state_arc().buffering => preroll_frames += 1,
                        None => {
                            // Baseline right at the first picture, not at the
                            // next poll.
                            first = Some(now);
                            let d = handle.diagnostics();
                            http_ahead_at_first = d.queues.http_ahead_secs;
                            let b = Baseline::take(&d, &handle.state_arc());
                            decode_seq = Some(b.decode_seq);
                            late_samples.push((0.0, b.late));
                            base = Some(b);
                            arrivals.push(0.0);
                        }
                        Some(at) => {
                            received += 1;
                            arrivals.push(now.duration_since(at).as_secs_f64());
                        }
                    }
                }
            }
            Err(e) if e.is_disconnected() => {
                outcome = "engine_stopped";
                break;
            }
            Err(_) => {}
        }
        let now = Instant::now();
        if now < next_poll {
            continue;
        }
        next_poll = now + PROFILE_POLL;
        let diag = handle.diagnostics();
        let state = handle.state_arc();
        if let (Some(at), Some(b), Some(seq)) = (first, base.as_ref(), decode_seq.as_mut()) {
            let since = now.duration_since(at).as_secs_f64();
            // Decode times from the window's first picture on.
            decode_lost += absorb(&diag.spark_decode, seq, &mut decode);
            late_samples.push((since, diag.drops.late_sync));
            if first_rebuffer_at.is_none() && diag.rebuffer.count > b.rebuffers {
                first_rebuffer_at = Some(since);
                first_rebuffer_cause = diag.rebuffer.last_cause.as_str();
            }
            if b.hw_active && !diag.decoder.hw_active && hw_lost_at.is_none() {
                hw_lost_at = Some(since);
            }
            if state.audio_sync_offset_ms.is_finite() {
                av_offset.push(state.audio_sync_offset_ms.abs() as f32);
            }
            ahead_min = ahead_min.min(state.buffered_ahead_secs);
            video_q_max = video_q_max.max(diag.queues.video_max);
            pending_max = pending_max.max(diag.queues.pending_max);
            if now.duration_since(at) >= window_target {
                break;
            }
        } else if now.duration_since(started) >= PROFILE_STARTUP_TIMEOUT {
            outcome = "startup_timeout";
            break;
        }
        if state.error.is_some() {
            outcome = "engine_error";
            break;
        }
        if state.ended {
            outcome = "ended_early";
            break;
        }
    }
    let end = Instant::now();
    let diag = handle.diagnostics();
    let state = handle.state_arc();
    handle.join();

    let hw = if diag.decoder.hw_active { "hw" } else { "sw" };
    let hw_at_first = match &base {
        Some(b) if b.hw_active => "hw",
        Some(_) => "sw",
        None => "n/a",
    };
    let transfer = match state.transfer {
        veylo_player::TransferFunction::Sdr => "sdr",
        veylo_player::TransferFunction::Pq => "pq",
        veylo_player::TransferFunction::Hlg => "hlg",
    };
    let window = first.map_or(0.0, |t| end.duration_since(t).as_secs_f64());
    let startup_ms = first.map(|t| t.duration_since(started).as_millis());
    let first_picture_ms = first_picture.map(|t| t.duration_since(started).as_millis());
    let decode_s = percentiles(&decode);
    let av_s = percentiles(&av_offset);
    let b = base.unwrap_or_default();
    if first.is_some() {
        late_samples.push((window, diag.drops.late_sync));
    }
    if b.hw_active && !diag.decoder.hw_active && hw_lost_at.is_none() {
        hw_lost_at = Some(window);
    }
    let tail = tail_frames(&arrivals, window, PROFILE_TAIL_SECS);
    let tail_late = tail_delta(&late_samples, window, PROFILE_TAIL_SECS);
    let http = state.http_stats.as_ref();
    let downloaded = http.map(|h| h.total_downloaded_bytes.saturating_sub(b.downloaded));

    println!("profile-stream (engine receive counts; no upload or display measured)");
    println!("outcome={outcome}");
    println!(
        "start_s={:.1}  window_target_s={:.0}  decoder_requested={}",
        settings.start_secs,
        settings.window_secs,
        if settings.software { "sw" } else { "hw" }
    );
    println!(
        "dmabuf_requested={}  zero_copy_frames={zero_copy_frames}  cpu_frames={cpu_frames}  app_config={}  http_connections={connections}",
        settings.dmabuf, settings.flutter_config
    );
    println!(
        "codec={}  decoder={hw}  bit_depth={}  transfer={transfer}  pixels={}x{}",
        codec_label(&state.codec),
        diag.source.bit_depth,
        state.width,
        state.height
    );
    println!(
        "decoder_at_first_frame={hw_at_first}  hw_lost_after_first_s={}  fallback={}  hw_faults={}  initial_hw_failures={}",
        hw_lost_at.map_or_else(|| "n/a".to_owned(), |t| format!("{t:.2}")),
        diag.decoder.fallback_reason.as_str(),
        diag.decoder.hw_faults,
        diag.decoder.initial_hw_failures
    );
    println!(
        "fps_target={:.3}  frame_budget_ms={:.2}",
        state.video_fps, diag.content_frame_ms
    );
    println!(
        "startup_first_frame_ms={}  first_picture_ms={}  preroll_frames={preroll_frames}  start_lead_s={start_lead:.2}  engine_startup_ms={}",
        opt(startup_ms),
        opt(first_picture_ms),
        opt(diag.rebuffer.startup_ms)
    );
    println!(
        "window_s={window:.2}  position_delta_s={:.2}  frames_received={received}  received_fps={:.2}  expected_frames={:.0}",
        state.position_secs - b.position,
        rate(received, window),
        state.video_fps * window
    );
    println!(
        "dropped_late={}  dropped_decode_error={}  dropped_overflow={}  dropped_fallback={}  engine_decoded={}",
        diag.drops.late_sync.saturating_sub(b.late),
        diag.drops.decode_error.saturating_sub(b.decode_error),
        diag.drops.host_overflow.saturating_sub(b.overflow),
        diag.drops.fallback_flush.saturating_sub(b.fallback),
        state.decoded_frames.saturating_sub(b.decoded)
    );
    println!(
        "tail_s={:.2}  tail_frames={}  tail_fps={:.2}  tail_max_gap_ms={:.1}  tail_dropped_late={tail_late}",
        tail.secs,
        tail.frames,
        rate(tail.frames, tail.secs),
        tail.max_gap_ms
    );
    println!(
        "decode_ms_p50={:.2}  decode_ms_p95={:.2}  decode_ms_max={:.2}  decode_samples={}  decode_samples_lost={decode_lost}",
        decode_s.0, decode_s.1, decode_s.2, decode.len()
    );
    println!(
        "av_offset_abs_ms_p50={:.1}  av_offset_abs_ms_p95={:.1}  av_offset_abs_ms_max={:.1}",
        av_s.0, av_s.1, av_s.2
    );
    println!(
        "rebuffers={}  rebuffer_ms={}  audio_underruns={}  audio_underrun_ms={:.0}",
        diag.rebuffer.count.saturating_sub(b.rebuffers),
        diag.rebuffer.total_ms.saturating_sub(b.rebuffer_ms),
        diag.audio.underruns.saturating_sub(b.underruns),
        (diag.audio.underrun_ms - b.underrun_ms).max(0.0)
    );
    println!(
        "buffered_ahead_s_end={:.1}  buffered_ahead_s_min={:.1}  http_ahead_s={:.1}  video_queue_max={video_q_max}  pending_packets_max={pending_max}",
        state.buffered_ahead_secs,
        if ahead_min.is_finite() { ahead_min } else { 0.0 },
        diag.queues.http_ahead_secs
    );
    println!(
        "first_rebuffer_after_first_s={}  first_rebuffer_cause={first_rebuffer_cause}  http_ahead_s_at_first={http_ahead_at_first:.2}",
        first_rebuffer_at.map_or_else(|| "n/a".to_owned(), |t| format!("{t:.2}"))
    );
    match (http, downloaded) {
        (Some(h), Some(bytes)) => println!(
            "throughput_smoothed_mbit_s={:.1}  window_avg_mbit_s={:.1}  read_stalls={}  read_stall_ms={}  window_read_stalls={}  window_read_stall_ms={}  retries={}  connection_resets={}",
            // `throughput_bps` is bytes per second.
            h.throughput_bps as f64 * 8.0 / 1e6,
            rate(bytes * 8, window) / 1e6,
            h.read_stalls,
            h.read_stall_ms,
            h.read_stalls.saturating_sub(b.read_stalls),
            h.read_stall_ms.saturating_sub(b.read_stall_ms),
            h.retries,
            h.connection_resets
        ),
        _ => println!("throughput_smoothed_mbit_s=n/a"),
    }
    ensure!(
        first.is_some(),
        "profile: no picture before the startup timeout"
    );
    Ok(())
}

/// Counters at the first picture, so the window figures leave startup out.
#[derive(Default)]
struct Baseline {
    position: f64,
    decoded: u64,
    late: u64,
    decode_error: u64,
    overflow: u64,
    fallback: u64,
    rebuffers: u32,
    rebuffer_ms: u64,
    underruns: u64,
    underrun_ms: f32,
    downloaded: u64,
    read_stalls: u64,
    read_stall_ms: u64,
    decode_seq: u64,
    hw_active: bool,
}

impl Baseline {
    fn take(
        diag: &veylo_player::diag::PlaybackDiagnostics,
        state: &veylo_player::engine::EngineState,
    ) -> Self {
        Self {
            position: state.position_secs,
            decoded: state.decoded_frames,
            late: diag.drops.late_sync,
            decode_error: diag.drops.decode_error,
            overflow: diag.drops.host_overflow,
            fallback: diag.drops.fallback_flush,
            rebuffers: diag.rebuffer.count,
            rebuffer_ms: diag.rebuffer.total_ms,
            underruns: diag.audio.underruns,
            underrun_ms: diag.audio.underrun_ms,
            downloaded: state
                .http_stats
                .as_ref()
                .map_or(0, |h| h.total_downloaded_bytes),
            read_stalls: state.http_stats.as_ref().map_or(0, |h| h.read_stalls),
            read_stall_ms: state.http_stats.as_ref().map_or(0, |h| h.read_stall_ms),
            // Keep the sample of the picture that opened the window.
            decode_seq: diag.spark_decode.seq().saturating_sub(1),
            hw_active: diag.decoder.hw_active,
        }
    }
}

/// Optional knobs read from the environment; invalid values are refused.
#[derive(Debug, PartialEq)]
struct ProfileSettings {
    start_secs: f64,
    window_secs: f64,
    software: bool,
    /// `VEYLO_PROFILE_DMABUF=1`: ask the engine for zero-copy frames.
    dmabuf: bool,
    /// `VEYLO_PROFILE_FLUTTER_CONFIG=1`: open with the app's playback config.
    flutter_config: bool,
    /// `VEYLO_PROFILE_CONNECTIONS`: HTTP connections per source, when set.
    connections: Option<usize>,
    /// `VEYLO_PROFILE_START_LEAD`: HTTP lead seconds before the clock starts, when set.
    start_lead: Option<f64>,
}

impl ProfileSettings {
    fn from_env() -> Result<Self> {
        let mut s = Self::parse(
            env_value("VEYLO_PROFILE_START_SECS")?.as_deref(),
            env_value("VEYLO_PROFILE_SECONDS")?.as_deref(),
            env_value("VEYLO_PROFILE_SOFTWARE")?.as_deref(),
        )?;
        s.dmabuf = flag_default(
            "VEYLO_PROFILE_DMABUF",
            env_value("VEYLO_PROFILE_DMABUF")?.as_deref(),
            true,
        )?;
        s.flutter_config = flag_default(
            "VEYLO_PROFILE_FLUTTER_CONFIG",
            env_value("VEYLO_PROFILE_FLUTTER_CONFIG")?.as_deref(),
            true,
        )?;
        s.connections = connections(env_value("VEYLO_PROFILE_CONNECTIONS")?.as_deref())?;
        s.start_lead = start_lead(env_value("VEYLO_PROFILE_START_LEAD")?.as_deref())?;
        Ok(s)
    }

    fn parse(start: Option<&str>, window: Option<&str>, software: Option<&str>) -> Result<Self> {
        let number = |v: &str, name: &str| -> Result<f64> {
            v.trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or_else(|| anyhow!("profile: {name} must be a finite number"))
        };
        let start_secs = match start {
            None => 0.0,
            Some(v) => number(v, "VEYLO_PROFILE_START_SECS")?,
        };
        ensure!(
            start_secs >= 0.0,
            "profile: VEYLO_PROFILE_START_SECS must not be negative"
        );
        let window_secs = match window {
            None => PROFILE_WINDOW_SECS,
            Some(v) => number(v, "VEYLO_PROFILE_SECONDS")?,
        }
        .clamp(PROFILE_WINDOW_RANGE.0, PROFILE_WINDOW_RANGE.1);
        let software = flag("VEYLO_PROFILE_SOFTWARE", software)?;
        Ok(Self {
            start_secs,
            window_secs,
            software,
            dmabuf: true,
            flutter_config: true,
            connections: None,
            start_lead: None,
        })
    }
}

/// `VEYLO_PROFILE_START_LEAD`: unset, or seconds in 0..=10.
fn start_lead(value: Option<&str>) -> Result<Option<f64>> {
    match value.map(str::trim) {
        None => Ok(None),
        Some(v) => match v.parse::<f64>() {
            Ok(n) if (0.0..=10.0).contains(&n) => Ok(Some(n)),
            _ => bail!("profile: VEYLO_PROFILE_START_LEAD must be 0..=10 seconds"),
        },
    }
}

/// `VEYLO_PROFILE_CONNECTIONS`: unset, or a whole number the engine accepts.
fn connections(value: Option<&str>) -> Result<Option<usize>> {
    let max = veylo_player::io::http::MAX_PARALLEL_CONNECTIONS;
    match value.map(str::trim) {
        None => Ok(None),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=max).contains(&n) => Ok(Some(n)),
            _ => bail!("profile: VEYLO_PROFILE_CONNECTIONS must be 1..={max}"),
        },
    }
}

/// A `0` / `1` switch; unset is `default`, anything else is refused.
fn flag_default(name: &str, value: Option<&str>, default: bool) -> Result<bool> {
    match value.map(str::trim) {
        None => Ok(default),
        Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => bail!("profile: {name} must be 0 or 1"),
    }
}

/// A `0` / `1` switch; unset is off, anything else is refused.
fn flag(name: &str, value: Option<&str>) -> Result<bool> {
    flag_default(name, value, false)
}

/// An environment variable, unset or empty as `None`; non-UTF-8 is refused.
fn env_value(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(v) if v.trim().is_empty() => Ok(None),
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => bail!("profile: {name} is not valid text"),
    }
}

/// Delivery over the last `span` seconds of a window that ran `end` seconds
/// after the first picture (or the whole window when shorter).
#[derive(Debug, PartialEq)]
struct Tail {
    secs: f64,
    frames: u64,
    /// Longest wait between pictures in the stretch, the wait after the
    /// last one up to `end` included.
    max_gap_ms: f64,
}

/// `arrivals` are ascending seconds after the first picture, which is at 0.
fn tail_frames(arrivals: &[f64], end: f64, span: f64) -> Tail {
    let from = (end - span).max(0.0);
    let mut frames = 0u64;
    let mut max_gap = 0.0f64;
    let mut prev: Option<f64> = None;
    for &t in arrivals {
        if t > from {
            frames += 1;
            max_gap = max_gap.max(t - prev.unwrap_or(from));
        }
        prev = Some(t);
    }
    if end > from {
        max_gap = max_gap.max(end - prev.unwrap_or(from).max(from));
    }
    Tail {
        secs: (end - from).max(0.0),
        frames,
        max_gap_ms: max_gap * 1e3,
    }
}

/// How much a counter sampled as ascending `(seconds, value)` pairs grew over
/// the last `span` seconds before `end`, from the last sample at or before
/// the stretch's start (the first sample when none is).
fn tail_delta(samples: &[(f64, u64)], end: f64, span: f64) -> u64 {
    let from = end - span;
    let Some(&(_, last)) = samples.last() else {
        return 0;
    };
    let start = samples
        .iter()
        .take_while(|(t, _)| *t <= from)
        .last()
        .or(samples.first())
        .map_or(0, |&(_, v)| v);
    last.saturating_sub(start)
}

/// An `https://` URL, or a path to an existing local file. Nothing else.
fn source_allowed(source: &str) -> bool {
    if source.is_empty() || source.chars().any(char::is_control) {
        return false;
    }
    if let Some(rest) = source.strip_prefix("https://") {
        return !rest.is_empty();
    }
    !source.contains("://") && std::path::Path::new(source).is_file()
}

/// A fixed label for the codec name the engine reports.
fn codec_label(codec: &str) -> &'static str {
    match codec.to_ascii_lowercase().as_str() {
        "" => "none",
        "hevc" | "h265" => "hevc",
        "h264" | "avc" | "avc1" => "h264",
        "av1" => "av1",
        "vp9" => "vp9",
        "vp8" => "vp8",
        "mpeg2" | "mpeg2video" => "mpeg2",
        _ => "other",
    }
}

/// Adds the ring's samples newer than `seq`; returns how many were missed.
fn absorb(ring: &veylo_player::diag::Ring, seq: &mut u64, out: &mut Vec<f32>) -> u64 {
    let (values, len, now) = ring.tail();
    let len = usize::from(len);
    let new = now.saturating_sub(*seq);
    let take = new.min(len as u64) as usize;
    out.extend_from_slice(&values[len - take..len]);
    *seq = now.max(*seq);
    new - take as u64
}

/// p50, p95 and max of the finite values (zeros when there are none).
fn percentiles(values: &[f32]) -> (f32, f32, f32) {
    let mut v: Vec<f32> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    v.sort_by(f32::total_cmp);
    let n = v.len();
    let at = |p: f64| v[((p * n as f64).ceil() as usize).clamp(1, n) - 1];
    (at(0.50), at(0.95), v[n - 1])
}

fn rate(count: u64, secs: f64) -> f64 {
    if secs > 0.0 {
        count as f64 / secs
    } else {
        0.0
    }
}

fn opt<T: std::fmt::Display>(v: Option<T>) -> String {
    v.map_or_else(|| "n/a".to_owned(), |v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_or_existing_files_are_accepted() {
        assert!(source_allowed("https://example.invalid/a.mkv"));
        assert!(!source_allowed("http://example.invalid/a.mkv"));
        assert!(!source_allowed("https://"));
        assert!(!source_allowed(""));
        assert!(!source_allowed("ftp://x/y"));
        assert!(!source_allowed("https://a\nb"));
        assert!(!source_allowed("/definitely/not/here.mkv"));
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(source_allowed(&file.path().to_string_lossy()));
    }

    #[test]
    fn codec_labels_are_fixed() {
        assert_eq!(codec_label("HEVC"), "hevc");
        assert_eq!(codec_label("h264"), "h264");
        assert_eq!(codec_label(""), "none");
        assert_eq!(codec_label("https://secret"), "other");
    }

    #[test]
    fn ring_samples_are_collected_once() {
        let mut ring = veylo_player::diag::Ring::new();
        let (mut seq, mut out) = (0u64, Vec::new());
        for i in 0..10 {
            ring.push(i as f32);
        }
        assert_eq!(absorb(&ring, &mut seq, &mut out), 0);
        assert_eq!(absorb(&ring, &mut seq, &mut out), 0);
        assert_eq!(out.len(), 10);
        for i in 0..(veylo_player::diag::DIAG_WINDOW + 5) {
            ring.push(i as f32);
        }
        assert_eq!(absorb(&ring, &mut seq, &mut out), 5);
    }

    #[test]
    fn percentiles_skip_non_finite() {
        assert_eq!(
            percentiles(&[1.0, 2.0, 3.0, 4.0, f32::NAN]),
            (2.0, 4.0, 4.0)
        );
        assert_eq!(percentiles(&[]), (0.0, 0.0, 0.0));
        assert_eq!(rate(10, 0.0), 0.0);
    }

    #[test]
    fn profile_switches_are_zero_or_one() {
        assert!(!flag("VEYLO_PROFILE_DMABUF", None).unwrap());
        assert!(flag_default("VEYLO_PROFILE_DMABUF", None, true).unwrap());
        assert!(!flag("VEYLO_PROFILE_DMABUF", Some(" 0")).unwrap());
        assert!(flag("VEYLO_PROFILE_DMABUF", Some("1 ")).unwrap());
        let e = flag("VEYLO_PROFILE_FLUTTER_CONFIG", Some("yes")).unwrap_err();
        assert_eq!(
            e.to_string(),
            "profile: VEYLO_PROFILE_FLUTTER_CONFIG must be 0 or 1"
        );
    }

    #[test]
    fn profile_settings_default_clamp_and_refuse() {
        let d = ProfileSettings::parse(None, None, None).unwrap();
        assert_eq!(
            d,
            ProfileSettings {
                start_secs: 0.0,
                window_secs: 12.0,
                software: false,
                dmabuf: true,
                flutter_config: true,
                connections: None,
                start_lead: None,
            }
        );
        let s = ProfileSettings::parse(Some("1800.5"), Some("1"), Some("1")).unwrap();
        assert_eq!(
            (s.start_secs, s.window_secs, s.software),
            (1800.5, 3.0, true)
        );
        assert_eq!(
            ProfileSettings::parse(None, Some("600"), Some("0"))
                .unwrap()
                .window_secs,
            120.0
        );
        for bad in ["NaN", "inf", "-1", "abc"] {
            assert!(
                ProfileSettings::parse(Some(bad), None, None).is_err(),
                "{bad}"
            );
        }
        assert!(ProfileSettings::parse(None, Some("NaN"), None).is_err());
        assert!(ProfileSettings::parse(None, None, Some("yes")).is_err());
    }

    #[test]
    fn profile_connections_stay_in_the_engines_range() {
        assert_eq!(connections(None).unwrap(), None);
        assert_eq!(connections(Some(" 2 ")).unwrap(), Some(2));
        assert_eq!(connections(Some("4")).unwrap(), Some(4));
        for bad in ["0", "5", "-1", "two", "2.5"] {
            assert!(connections(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn profile_start_lead_is_bounded_seconds() {
        assert_eq!(start_lead(None).unwrap(), None);
        assert_eq!(start_lead(Some("0")).unwrap(), Some(0.0));
        assert_eq!(start_lead(Some(" 1.5 ")).unwrap(), Some(1.5));
        for bad in ["-0.5", "11", "NaN", "inf", "soon"] {
            assert!(start_lead(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn tail_counts_only_the_closing_stretch() {
        // 10 s window: 24 fps for 5 s, then a 1 s stall, then 24 fps again.
        let mut arrivals: Vec<f64> = (0..120).map(|i| i as f64 / 24.0).collect();
        arrivals.extend((0..96).map(|i| 6.0 + i as f64 / 24.0));
        let t = tail_frames(&arrivals, 10.0, 5.0);
        assert_eq!(t.secs, 5.0);
        assert_eq!(t.frames, 96);
        assert!(
            (t.max_gap_ms - (6.0 - 119.0 / 24.0) * 1e3).abs() < 1e-6,
            "{t:?}"
        );
        // Shorter than the span: the whole window, the first picture left out.
        let t = tail_frames(&[0.0, 0.5, 1.0], 2.0, 5.0);
        assert_eq!((t.secs, t.frames, t.max_gap_ms), (2.0, 2, 1000.0));
        assert_eq!(tail_frames(&[], 0.0, 5.0).frames, 0);
    }

    #[test]
    fn tail_delta_starts_at_the_stretch() {
        let s = [(0.0, 10), (4.0, 30), (5.2, 31), (9.0, 40), (10.0, 45)];
        assert_eq!(tail_delta(&s, 10.0, 5.0), 15);
        assert_eq!(tail_delta(&s, 3.0, 5.0), 35);
        assert_eq!(tail_delta(&[], 10.0, 5.0), 0);
    }
}
