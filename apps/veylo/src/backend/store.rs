//! What the app keeps in its own folder besides the library: settings.json, tonight's Picks duel
//! (picks-duel.json) and the search history (search-history.json).
use super::*;

// ---------------------------------------------------------------- settings

/// Viewer settings kept in the app's own folder (settings.json).
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// BetterPosters (btttr.cc) first, the add-on's poster as fallback.
    pub better_posters: bool,
    /// Picks leaves out titles you finished watching.
    pub picks_hide_watched: bool,
    /// Preferred audio language for streams (a key of `crate::addons::LANGUAGES`): English unless
    /// chosen (there is no "any language"; settings saved without one read as English).
    pub stream_language: Option<String>,
    /// Send HDR to a display that shows it (off: always tone-map to SDR). Windows: the screen
    /// in HDR mode; Android: an HDR display, through the video layer under the interface.
    pub hdr_output: bool,
    /// Android's "Video output": `auto`, `gpu` or `direct` (the player's `VideoOutputPref`).
    pub video_output: String,
    /// Subtitle font scale (0.6..=2.0, default 1.05).
    pub sub_scale: f64,
    /// Subtitle vertical position from top in percent (70..=100, default 100).
    pub sub_pos: i32,
    /// Draw a subtle dark pill behind subtitles for legibility over bright scenes.
    pub sub_bg: bool,
    /// Subtitle text color as CSS hex (default "#F2EFEA").
    pub sub_color: String,
    /// Dynamic range compression / dialogue boost for quiet 5.1/7.1 tracks on speakers.
    pub audio_night_mode: bool,
    /// HDMI bitstream audio passthrough (AC3/EAC3/DTS/TrueHD) for AVRs and soundbars.
    pub audio_passthrough: bool,
    /// Desktop hardware decoding mode: "auto", "copy", or "no".
    pub hwdec_mode: String,
    /// Automatically count down to the next episode at credits or end of episode.
    pub auto_next: bool,
    pub auto_skip_intro: bool,
    /// Streaming bitrate cap for autoplay: None = Auto (match connection speed),
    /// Some(0) = Unlimited (always highest quality), Some(n) = cap at n Mbps.
    pub max_bitrate_mbps: Option<u32>,
    /// Send redacted crashes, UI errors, playback failures and performance reports to Firebase (opt-in).
    pub telemetry_enabled: bool,
    /// Query installed stream add-ons while browsing a title page (off by default for browsing privacy).
    pub prefetch_sources: bool,
    /// The Flutter client's Linux switch between Veylo's own player and libmpv, kept so settings
    /// files written by it round-trip; this app always plays through its own player.
    pub native_player: bool,
    /// Rust player: dialogue (centre channel) boost in dB, `0.0..=12.0` (0 = off).
    pub rust_dialogue_boost_db: f32,
    /// Rust player: ReplayGain / loudness gain trim in dB, `-24.0..=12.0` (0 = off).
    pub rust_replay_gain_db: f32,
    /// Rust player: 5-band graphic EQ gains (60, 250, 1k, 4k, 12k Hz) in dB, `-12.0..=12.0`.
    pub rust_eq_gains_db: [f32; 5],
    /// Rust player: headphone-style spatial downmix of surround tracks to stereo.
    pub rust_spatial_audio: bool,
    /// Rust player: Contrast Adaptive Sharpening strength, `0.0..=1.0` (0 = off).
    pub rust_sharpness: f32,
    /// Rust player: debanding strength, `0.0..=1.0` (0 = off).
    pub rust_deband: f32,
    /// Rust player: HDR tone-mapping curve: "spline" (default), "bt2390", "hable", "reinhard" or
    /// "passthrough".
    pub rust_hdr_tone_map: String,
    /// Rust player: display peak in nits HDR is tone-mapped to, `80.0..=10000.0` (default 203).
    pub rust_hdr_target_nits: f32,
    /// Rust player: keep the stream's read-ahead in an on-disk cache (on by default).
    pub rust_ssd_cache: bool,
    /// Rust player: fetch the stream over several parallel HTTP ranges (off by default).
    pub rust_parallel_http: bool,
    /// Rust player: HDR→SDR follows each scene's measured peak instead of the stream's static
    /// metadata (on by default).
    pub rust_dynamic_peak: bool,
    /// Rust player: HDR→SDR contrast recovery strength, `0.0..=1.0` (default 0.3).
    pub rust_contrast_recovery: f32,
    /// Rust player: HDR→SDR maps out-of-gamut colours perceptually instead of clipping (on by default).
    pub rust_perceptual_gamut: bool,
    /// Rust player: SDR output gamut: "auto" (default; Display P3 on a wide-gamut screen), "bt709" or "p3".
    pub rust_output_gamut: String,
}

/// Rust player HDR tone-mapping curve when none (or an unknown one) is saved.
pub const DEFAULT_RUST_HDR_TONE_MAP: &str = "spline";
/// Rust player HDR target peak when none is saved (SDR reference white).
pub const DEFAULT_RUST_HDR_TARGET_NITS: f32 = 203.0;
/// Rust player HDR→SDR contrast recovery when none is saved.
pub const DEFAULT_RUST_CONTRAST_RECOVERY: f32 = 0.3;
/// Rust player SDR output gamut when none (or an unknown one) is saved.
pub const DEFAULT_RUST_OUTPUT_GAMUT: &str = "auto";

/// Whether `v` names a Rust player HDR tone-mapping curve.
pub fn is_rust_tone_map(v: &str) -> bool {
    matches!(
        v,
        "spline" | "bt2390" | "hable" | "reinhard" | "passthrough"
    )
}

/// Whether `v` names a Rust player SDR output gamut.
pub fn is_rust_output_gamut(v: &str) -> bool {
    matches!(v, "auto" | "bt709" | "p3")
}

fn rust_tone_map(v: Option<&str>) -> String {
    v.filter(|m| is_rust_tone_map(m))
        .unwrap_or(DEFAULT_RUST_HDR_TONE_MAP)
        .to_owned()
}

fn rust_output_gamut(v: Option<&str>) -> String {
    v.filter(|g| is_rust_output_gamut(g))
        .unwrap_or(DEFAULT_RUST_OUTPUT_GAMUT)
        .to_owned()
}

/// A saved number clamped to its range, `default` when missing, not a number or not finite.
fn finite_f32(v: &Value, default: f32, min: f32, max: f32) -> f32 {
    v.as_f64()
        .map_or(default, |n| clamp_f32(n as f32, default, min, max))
}

/// `n` clamped to `min..=max`, `default` when it is NaN or infinite.
fn clamp_f32(n: f32, default: f32, min: f32, max: f32) -> f32 {
    if n.is_finite() {
        n.clamp(min, max)
    } else {
        default
    }
}

static TELEMETRY_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PREFETCH_SOURCES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// -1 = Auto (match connection), 0 = Unlimited, >0 = manual cap in Mbps.
static MAX_BITRATE_MBPS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);

pub fn telemetry_enabled() -> bool {
    TELEMETRY_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn set_telemetry_enabled(on: bool) {
    TELEMETRY_ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn prefetch_sources_enabled() -> bool {
    PREFETCH_SOURCES.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn set_prefetch_sources_enabled(on: bool) {
    PREFETCH_SOURCES.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn max_bitrate_mbps() -> Option<u32> {
    let raw = MAX_BITRATE_MBPS.load(std::sync::atomic::Ordering::Relaxed);
    (raw >= 0).then_some(raw as u32)
}

pub(super) fn set_max_bitrate_mbps(cap: Option<u32>) {
    MAX_BITRATE_MBPS.store(
        cap.map_or(-1, i64::from),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Live measured CDN download speed in Mbps from recent playback or autoplay probes, if fresh.
pub fn connection_mbps() -> Option<f64> {
    BACKEND.get().and_then(|b| b.proxy.estimated_mbps())
}

/// The audio language when none was chosen, or the saved one is unknown.
pub const DEFAULT_LANGUAGE: &str = "english";

/// The saved audio language, English when there is none (older settings saved "Any language" as null).
pub(super) fn audio_language(saved: &Value) -> String {
    saved["stream_language"]
        .as_str()
        .filter(|l| crate::addons::language(l).is_some())
        .unwrap_or(DEFAULT_LANGUAGE)
        .to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            better_posters: true,
            picks_hide_watched: true,
            stream_language: Some(DEFAULT_LANGUAGE.into()),
            hdr_output: true,
            video_output: "auto".into(),
            sub_scale: 1.05,
            sub_pos: 100,
            sub_bg: false,
            sub_color: "#F2EFEA".into(),
            audio_night_mode: false,
            audio_passthrough: false,
            hwdec_mode: "auto".into(),
            auto_next: true,
            auto_skip_intro: true,
            max_bitrate_mbps: None,
            telemetry_enabled: false,
            prefetch_sources: false,
            native_player: cfg!(target_os = "linux"),
            rust_dialogue_boost_db: 0.0,
            rust_replay_gain_db: 0.0,
            rust_eq_gains_db: [0.0; 5],
            rust_spatial_audio: false,
            rust_sharpness: 0.0,
            rust_deband: 0.0,
            rust_hdr_tone_map: DEFAULT_RUST_HDR_TONE_MAP.into(),
            rust_hdr_target_nits: DEFAULT_RUST_HDR_TARGET_NITS,
            rust_ssd_cache: true,
            rust_parallel_http: false,
            rust_dynamic_peak: true,
            rust_contrast_recovery: DEFAULT_RUST_CONTRAST_RECOVERY,
            rust_perceptual_gamut: true,
            rust_output_gamut: DEFAULT_RUST_OUTPUT_GAMUT.into(),
        }
    }
}

pub(super) fn parse_max_bitrate(v: &Value) -> Option<u32> {
    v.get("max_bitrate_mbps")
        .and_then(Value::as_u64)
        .filter(|n| *n <= 500)
        .map(|n| n as u32)
}

fn parse_eq_gains(v: &Value) -> [f32; 5] {
    let mut out = [0.0; 5];
    if let Some(arr) = v.as_array() {
        for (dst, src) in out.iter_mut().zip(arr.iter()) {
            *dst = finite_f32(src, 0.0, -12.0, 12.0);
        }
    }
    out
}

static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
static SETTINGS_CACHE: Mutex<Option<Settings>> = Mutex::new(None);

/// A saved "Video output" as one of its three keys (anything else is `auto`).
fn video_output(saved: Option<&str>) -> String {
    veylo_player::hwdec::direct_output::VideoOutputPref::parse(saved.unwrap_or_default())
        .unwrap_or_default()
        .as_str()
        .to_owned()
}

fn parse_settings(v: &Value) -> Settings {
    Settings {
        better_posters: v["better_posters"].as_bool().unwrap_or(true),
        picks_hide_watched: v["picks_hide_watched"].as_bool().unwrap_or(true),
        stream_language: Some(audio_language(v)),
        hdr_output: v["hdr_output"].as_bool().unwrap_or(true),
        video_output: video_output(v["video_output"].as_str()),
        sub_scale: v["sub_scale"].as_f64().unwrap_or(1.05).clamp(0.6, 2.0),
        sub_pos: v["sub_pos"].as_i64().unwrap_or(100).clamp(70, 100) as i32,
        sub_bg: v["sub_bg"].as_bool().unwrap_or(false),
        sub_color: v["sub_color"]
            .as_str()
            .filter(|c| c.starts_with('#') && c.len() == 7)
            .unwrap_or("#F2EFEA")
            .to_owned(),
        audio_night_mode: v["audio_night_mode"].as_bool().unwrap_or(false),
        audio_passthrough: v["audio_passthrough"].as_bool().unwrap_or(false),
        hwdec_mode: match v["hwdec_mode"].as_str() {
            Some("copy") => "copy",
            Some("no") => "no",
            _ => "auto",
        }
        .to_owned(),
        auto_next: v["auto_next"].as_bool().unwrap_or(true),
        auto_skip_intro: v["auto_skip_intro"].as_bool().unwrap_or(true),
        max_bitrate_mbps: parse_max_bitrate(v),
        telemetry_enabled: v["telemetry_enabled"].as_bool().unwrap_or(false),
        prefetch_sources: v["prefetch_sources"].as_bool().unwrap_or(false),
        native_player: v["native_player"]
            .as_bool()
            .unwrap_or(cfg!(target_os = "linux")),
        rust_dialogue_boost_db: finite_f32(&v["rust_dialogue_boost_db"], 0.0, 0.0, 12.0),
        rust_replay_gain_db: finite_f32(&v["rust_replay_gain_db"], 0.0, -24.0, 12.0),
        rust_eq_gains_db: parse_eq_gains(&v["rust_eq_gains_db"]),
        rust_spatial_audio: v["rust_spatial_audio"].as_bool().unwrap_or(false),
        rust_sharpness: finite_f32(&v["rust_sharpness"], 0.0, 0.0, 1.0),
        rust_deband: finite_f32(&v["rust_deband"], 0.0, 0.0, 1.0),
        rust_hdr_tone_map: rust_tone_map(v["rust_hdr_tone_map"].as_str()),
        rust_hdr_target_nits: finite_f32(
            &v["rust_hdr_target_nits"],
            DEFAULT_RUST_HDR_TARGET_NITS,
            80.0,
            10000.0,
        ),
        rust_ssd_cache: v["rust_ssd_cache"].as_bool().unwrap_or(true),
        rust_parallel_http: v["rust_parallel_http"].as_bool().unwrap_or(false),
        rust_dynamic_peak: v["rust_dynamic_peak"].as_bool().unwrap_or(true),
        rust_contrast_recovery: finite_f32(
            &v["rust_contrast_recovery"],
            DEFAULT_RUST_CONTRAST_RECOVERY,
            0.0,
            1.0,
        ),
        rust_perceptual_gamut: v["rust_perceptual_gamut"].as_bool().unwrap_or(true),
        rust_output_gamut: rust_output_gamut(v["rust_output_gamut"].as_str()),
    }
}

pub fn load_settings() -> Settings {
    if let Ok(g) = SETTINGS_CACHE.lock() {
        if let Some(cached) = g.as_ref() {
            return cached.clone();
        }
    }
    let _guard = SETTINGS_LOCK.lock();
    if let Ok(g) = SETTINGS_CACHE.lock() {
        if let Some(cached) = g.as_ref() {
            return cached.clone();
        }
    }
    let v: Value = std::fs::read_to_string(backend().data_dir.join("settings.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let s = parse_settings(&v);
    if let Ok(mut g) = SETTINGS_CACHE.lock() {
        *g = Some(s.clone());
    }
    s
}

static WRITE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write a file atomically that may hold credentials or private user data, restricting permissions
/// to the current user (`0600` on Unix; best-effort user-only ACL via `icacls` on Windows).
pub(crate) fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let seq = WRITE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("veylo"),
        std::process::id(),
        seq,
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(f);
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        // Restrict the parent directory once with an inheritable user-only ACL so every file
        // created inside it is private without spawning `icacls` on every write.
        if let Some(dir) = path.parent() {
            static SECURED_DIRS: std::sync::LazyLock<
                std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>,
            > = std::sync::LazyLock::new(
                || std::sync::Mutex::new(std::collections::HashSet::new()),
            );
            let should_acl = SECURED_DIRS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(dir.to_path_buf());
            if let Some(user) = should_acl
                .then(|| std::env::var("USERNAME").ok())
                .flatten()
                .filter(|u| !u.is_empty())
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let grant = format!("{user}:(OI)(CI)(F)");
                let _ = std::process::Command::new("icacls")
                    .arg(dir)
                    .args(["/inheritance:r", "/grant:r", &grant])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(f);
        // Retry atomic replace briefly on Windows (antivirus/indexer sharing violations).
        let mut last_err = None;
        for delay_ms in [0u64, 15, 40, 100] {
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
        let _ = std::fs::remove_file(&tmp);
        Err(last_err.unwrap_or_else(|| std::io::Error::other("failed to replace file")))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)
    }
}

/// What settings.json holds, every number already in its range.
fn settings_json(settings: &Settings) -> Value {
    json!({
        "better_posters": settings.better_posters,
        "picks_hide_watched": settings.picks_hide_watched,
        "stream_language": settings.stream_language,
        "hdr_output": settings.hdr_output,
        "video_output": video_output(Some(&settings.video_output)),
        "sub_scale": settings.sub_scale.clamp(0.6, 2.0),
        "sub_pos": settings.sub_pos.clamp(70, 100),
        "sub_bg": settings.sub_bg,
        "sub_color": settings.sub_color,
        "audio_night_mode": settings.audio_night_mode,
        "audio_passthrough": settings.audio_passthrough,
        "hwdec_mode": settings.hwdec_mode,
        "auto_next": settings.auto_next,
        "auto_skip_intro": settings.auto_skip_intro,
        "max_bitrate_mbps": settings.max_bitrate_mbps,
        "telemetry_enabled": settings.telemetry_enabled,
        "prefetch_sources": settings.prefetch_sources,
        "native_player": settings.native_player,
        "rust_dialogue_boost_db": clamp_f32(settings.rust_dialogue_boost_db, 0.0, 0.0, 12.0),
        "rust_replay_gain_db": clamp_f32(settings.rust_replay_gain_db, 0.0, -24.0, 12.0),
        "rust_eq_gains_db": settings.rust_eq_gains_db.map(|g| clamp_f32(g, 0.0, -12.0, 12.0)),
        "rust_spatial_audio": settings.rust_spatial_audio,
        "rust_sharpness": clamp_f32(settings.rust_sharpness, 0.0, 0.0, 1.0),
        "rust_deband": clamp_f32(settings.rust_deband, 0.0, 0.0, 1.0),
        "rust_hdr_tone_map": rust_tone_map(Some(&settings.rust_hdr_tone_map)),
        "rust_hdr_target_nits": clamp_f32(settings.rust_hdr_target_nits, DEFAULT_RUST_HDR_TARGET_NITS, 80.0, 10000.0),
        "rust_ssd_cache": settings.rust_ssd_cache,
        "rust_parallel_http": settings.rust_parallel_http,
        "rust_dynamic_peak": settings.rust_dynamic_peak,
        "rust_contrast_recovery": clamp_f32(settings.rust_contrast_recovery, DEFAULT_RUST_CONTRAST_RECOVERY, 0.0, 1.0),
        "rust_perceptual_gamut": settings.rust_perceptual_gamut,
        "rust_output_gamut": rust_output_gamut(Some(&settings.rust_output_gamut)),
    })
}

/// Write settings.json first; the in-memory cache and live switches change only once the file is
/// safely on disk (a failed write leaves the running state matching what is saved).
fn save_settings_unlocked(settings: &Settings) -> std::io::Result<()> {
    let data = settings_json(settings).to_string();
    write_private_file(&backend().data_dir.join("settings.json"), data.as_bytes())?;
    let previous = SETTINGS_CACHE
        .lock()
        .ok()
        .and_then(|mut g| g.replace(settings.clone()));
    BETTER_POSTERS.store(
        settings.better_posters,
        std::sync::atomic::Ordering::Relaxed,
    );
    HDR_OUTPUT.store(settings.hdr_output, std::sync::atomic::Ordering::Relaxed);
    set_telemetry_enabled(settings.telemetry_enabled);
    set_prefetch_sources_enabled(settings.prefetch_sources);
    set_max_bitrate_mbps(settings.max_bitrate_mbps);
    set_stream_language(settings.stream_language.clone());
    // Only a change to what shapes source lists (language, bitrate cap, add-ons' prefetch, keys)
    // drops the cached lists; a subtitle colour or a poster toggle keeps them.
    let sources_changed = previous
        .as_ref()
        .is_none_or(|p| sources_settings_changed(p, settings));
    if sources_changed {
        forget_sources();
    }
    if previous
        .as_ref()
        .is_some_and(|p| p.better_posters != settings.better_posters)
    {
        // Cached title metadata carries the poster choice.
        clear_title_meta_cache();
    }
    sync_soon();
    Ok(())
}

/// Whether a settings change can alter which sources autoplay would pick.
fn sources_settings_changed(before: &Settings, after: &Settings) -> bool {
    before.stream_language != after.stream_language
        || before.max_bitrate_mbps != after.max_bitrate_mbps
        || before.prefetch_sources != after.prefetch_sources
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn save_settings(settings: &Settings) -> std::io::Result<()> {
    let _guard = SETTINGS_LOCK.lock();
    save_settings_unlocked(settings)
}

// ---------------------------------------------------------------- per-title track preferences

/// Remembered audio and subtitle language for a series or film (`track-prefs.json`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TrackPref {
    pub audio_lang: Option<String>,
    pub sub_lang: Option<String>,
    pub sub_off: bool,
}

fn track_prefs_path() -> PathBuf {
    backend().data_dir.join("track-prefs.json")
}

static TRACK_PREFS: Mutex<Option<HashMap<String, TrackPref>>> = Mutex::new(None);

fn read_track_prefs_from(path: &std::path::Path) -> HashMap<String, TrackPref> {
    let v: Value = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, entry)| {
            let pref = TrackPref {
                audio_lang: entry["audio"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                sub_lang: entry["sub"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                sub_off: entry["sub_off"].as_bool().unwrap_or(false),
            };
            (k.clone(), pref)
        })
        .collect()
}

fn write_track_prefs_json(map: &HashMap<String, TrackPref>) -> String {
    let obj: serde_json::Map<String, Value> = map
        .iter()
        .map(|(k, p)| {
            (
                k.clone(),
                json!({"audio": p.audio_lang, "sub": p.sub_lang, "sub_off": p.sub_off}),
            )
        })
        .collect();
    Value::Object(obj).to_string()
}

fn ensure_track_prefs_loaded() {
    if TRACK_PREFS.lock().ok().is_some_and(|g| g.is_some()) {
        return;
    }
    // Flush pending writes BEFORE taking TRACK_PREFS so we never nest WRITING inside TRACK_PREFS.
    flush_writes();
    let loaded = read_track_prefs_from(&track_prefs_path());
    if let Ok(mut guard) = TRACK_PREFS.lock() {
        guard.get_or_insert(loaded);
    }
}

pub fn load_track_pref(media_key: &str) -> Option<TrackPref> {
    ensure_track_prefs_loaded();
    let guard = TRACK_PREFS.lock().ok()?;
    guard.as_ref()?.get(media_key).cloned()
}

/// The remembered tracks for a title by its type and id, whichever add-on it was opened from
/// (a key is "type|id|add-on"): for lookups that know the video but not the add-on.
pub(super) fn load_track_pref_for_title(kind: &str, id: &str) -> Option<TrackPref> {
    if id.is_empty() {
        return None;
    }
    ensure_track_prefs_loaded();
    let guard = TRACK_PREFS.lock().ok()?;
    let prefix = format!("{kind}|{id}|");
    guard
        .as_ref()?
        .iter()
        .find(|(k, _)| k.starts_with(&prefix))
        .map(|(_, p)| p.clone())
}

pub fn save_track_pref(media_key: &str, update: impl FnOnce(&mut TrackPref)) {
    ensure_track_prefs_loaded();
    let Ok(mut guard) = TRACK_PREFS.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    let entry = map.entry(media_key.to_owned()).or_default();
    update(entry);
    // Keep the file bounded to 400 recent titles.
    if map.len() > 400 {
        let drop_key = map.keys().find(|k| k.as_str() != media_key).cloned();
        if let Some(k) = drop_key {
            map.remove(&k);
        }
    }
    write_soon(track_prefs_path(), write_track_prefs_json(map));
    sync_soon();
}

pub(super) fn export_track_prefs_value() -> Value {
    ensure_track_prefs_loaded();
    let Ok(guard) = TRACK_PREFS.lock() else {
        return json!({});
    };
    let Some(map) = guard.as_ref() else {
        return json!({});
    };
    let obj: serde_json::Map<String, Value> = map
        .iter()
        .map(|(k, p)| {
            (
                k.clone(),
                json!({"audio": p.audio_lang, "sub": p.sub_lang, "sub_off": p.sub_off}),
            )
        })
        .collect();
    Value::Object(obj)
}

pub(super) fn merge_track_prefs_value(v: &Value) {
    let Some(remote) = v.as_object() else { return };
    ensure_track_prefs_loaded();
    let Ok(mut guard) = TRACK_PREFS.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    let mut changed = false;
    for (k, entry) in remote {
        if !map.contains_key(k) && map.len() >= 400 {
            continue;
        }
        let pref = TrackPref {
            audio_lang: entry["audio"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            sub_lang: entry["sub"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            sub_off: entry["sub_off"].as_bool().unwrap_or(false),
        };
        if map.get(k) != Some(&pref) {
            map.insert(k.clone(), pref);
            changed = true;
        }
    }
    if changed {
        write_soon(track_prefs_path(), write_track_prefs_json(map));
    }
}

// ---------------------------------------------------------------- redacted diagnostics

static DIAG_RING: Mutex<std::collections::VecDeque<String>> =
    Mutex::new(std::collections::VecDeque::new());

/// Strip URLs, API keys, tokens, cookies, signatures, emails, JWTs, recovery keys, and user home
/// paths from diagnostic lines so logs are always safe to share.
pub fn redact_diagnostic(line: &str) -> String {
    static_re!(
        url_re,
        r"(?i)(?:https?|stremio|veylo|wss?|ftp)://[^\s\x22<>]+"
    );
    static_re!(magnet_re, r"(?i)\bmagnet:\?[^\s\x22'<>]+");
    static_re!(
        jwt_re,
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b"
    );
    static_re!(recovery_re, r"\bVEYLO-[A-Za-z0-9_-]{16,}\b");
    static_re!(email_re, r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b");
    static_re!(home_unix_re, r"/(?:home|Users)/[^/\s\x22'<>]+");
    static_re!(home_win_re, r"(?i)[A-Z]:[/\\]Users[/\\][^/\\\s\x22'<>]+");
    // `Cookie: a=b; c=d` / `"set-cookie": "..."`: the whole value, to the end of the line or quote.
    static_re!(
        cookie_re,
        r"(?i)[\x22']?\b(set-cookie|cookie)[\x22']?\s*[:=]\s*[\x22']?[^\r\n\x22']+"
    );
    // Debug-printed header tuples: ("x-api-key", "value") and ("authorization", Sensitive).
    static_re!(
        tuple_re,
        r"(?i)\(\s*[\x22'](authorization|proxy-authorization|cookie|set-cookie|x-api-key|api[_-]?key|x-auth-token|x-token|token)[\x22']\s*,\s*(?:[\x22'][^\x22']*[\x22']|[A-Za-z_]+)"
    );
    static_re!(
        auth_hdr_re,
        r"(?i)[\x22']?\b(authorization)[\x22']?\s*[:=]\s*[\x22']?(?:bearer|basic|token|digest)\s+[^\s&,\x22'\}]+"
    );
    static_re!(bearer_re, r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}");
    static_re!(
        secret_re,
        r"(?i)[\x22']?(x[_-]api[_-]key|api[_-]?key|token|secret|password|authorization|bearer|refresh[_-]?token|refresh|sync_key|rd_key|tmdb_key|realdebrid|signature|sig|apikey)[\x22']?\s*[:=]\s*[\x22']?[^\s&,\x22'\}]+"
    );
    static_re!(hex_re, r"\b[0-9a-fA-F]{32,}\b");
    static_re!(b64_re, r"[A-Za-z0-9+/_-]{40,}={0,2}");
    let step = url_re().replace_all(line, "[URL]");
    let step = magnet_re().replace_all(&step, "[URL]");
    let step = jwt_re().replace_all(&step, "[JWT]");
    let step = recovery_re().replace_all(&step, "[KEY]");
    let step = email_re().replace_all(&step, "[EMAIL]");
    let step = home_unix_re().replace_all(&step, "[HOME]");
    let step = home_win_re().replace_all(&step, "[HOME]");
    let step = cookie_re().replace_all(&step, "$1=[REDACTED]");
    let step = tuple_re().replace_all(&step, "(\"$1\", \"[REDACTED]\"");
    let step = auth_hdr_re().replace_all(&step, "$1=[REDACTED]");
    let step = bearer_re().replace_all(&step, "$1 [REDACTED]");
    let step = secret_re().replace_all(&step, "$1=[REDACTED]");
    let step = hex_re().replace_all(&step, "[HEX]");
    // Long base64-ish runs are tokens, unless they look like a path or a plain identifier: a token
    // mixes upper case, lower case and digits.
    b64_re()
        .replace_all(&step, |c: &regex::Captures| {
            let run = &c[0];
            let mixed = run.bytes().any(|b| b.is_ascii_uppercase())
                && run.bytes().any(|b| b.is_ascii_lowercase())
                && run.bytes().any(|b| b.is_ascii_digit());
            if mixed && run.matches('/').count() < 3 {
                "[TOKEN]".to_owned()
            } else {
                run.to_owned()
            }
        })
        .into_owned()
}

pub fn record_diag_line(message: &str) {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let clean = redact_diagnostic(message);
    if let Ok(mut q) = DIAG_RING.lock() {
        if q.len() >= 200 {
            q.pop_front();
        }
        q.push_back(format!("{ms} {clean}"));
    }
}

/// A shareable, redacted diagnostic snapshot (version, OS/arch, HDR screen, recent events, last panic).
pub fn diagnostic_report() -> String {
    let mut out = String::new();
    let settings = load_settings();
    let (screen_title, _) = crate::display::summary(crate::display::screen(), settings.hdr_output);
    out.push_str(&format!(
        "Veylo {} ({}/{})\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    out.push_str(&format!("Screen: {screen_title}\n"));
    out.push_str(&format!(
        "Language: {} | Account: {}\n",
        settings
            .stream_language
            .as_deref()
            .unwrap_or(DEFAULT_LANGUAGE),
        if account().is_some() {
            "signed in"
        } else {
            "signed out"
        },
    ));
    out.push_str("--- Recent events ---\n");
    let mut lines: Vec<String> = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(backend().data_dir.join("dev-log.txt")) {
        for l in raw
            .lines()
            .rev()
            .take(120)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            lines.push(redact_diagnostic(l));
        }
    }
    if lines.is_empty() {
        if let Ok(q) = DIAG_RING.lock() {
            lines.extend(q.iter().cloned());
        }
    }
    if lines.is_empty() {
        out.push_str("(no recent events)\n");
    } else {
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
    }
    // A panic from a long-gone session (or one already reported) isn't news: only a recent one is
    // attached, with its age, so a report never blames today's behaviour on an old crash.
    let panic_path = backend().data_dir.join("last-panic.txt");
    let panic_age = std::fs::metadata(&panic_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| std::time::SystemTime::now().duration_since(t).ok());
    if let (Some(age), Ok(panic_text)) = (panic_age, std::fs::read_to_string(&panic_path)) {
        if age <= Duration::from_secs(7 * 24 * 3600) {
            let snippet: String = panic_text
                .lines()
                .take(25)
                .map(redact_diagnostic)
                .collect::<Vec<_>>()
                .join("\n");
            if !snippet.trim().is_empty() {
                let hours = age.as_secs() / 3600;
                out.push_str(&format!(
                    "--- Last panic ({}) ---\n",
                    if hours < 48 {
                        format!("{hours} h ago")
                    } else {
                        format!("{} days ago", hours / 24)
                    }
                ));
                out.push_str(&snippet);
                out.push('\n');
            }
        }
    }
    out
}

// ---------------------------------------------------------------- watch-history import & export (Trakt / IMDb / Veylo)

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedTitle {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub year: String,
    pub watched: bool,
    pub saved: bool,
    pub liked: i64,
}

/// Parse a Trakt watched JSON export (`[{"movie":{...}}]` / `[{"show":{...}}]`), a Veylo JSON
/// export (`{"veylo_export":1,"items":[...]}`), or an IMDb CSV / plain list of `tt...` IDs.
pub fn parse_watch_history_import(raw: &str) -> Vec<ImportedTitle> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    fn push_item(out: &mut Vec<ImportedTitle>, seen: &mut HashSet<String>, item: ImportedTitle) {
        if item.id.is_empty() {
            return;
        }
        let k = format!("{}|{}", item.kind, item.id);
        if seen.insert(k) {
            out.push(item);
        }
    }

    if let Ok(v) = serde_json::from_str::<Value>(raw.trim()) {
        // Veylo JSON export
        if let Some(items) = v.get("items").and_then(Value::as_array) {
            for e in items {
                let id = s(e, "id");
                let kind = Some(s(e, "type"))
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| "movie".into());
                let name = Some(s(e, "name"))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| id.clone());
                let year = s(e, "year");
                let watched = e["watched"].as_bool().unwrap_or(true);
                let saved = e["saved"].as_bool().unwrap_or(false);
                let liked = e["liked"].as_i64().unwrap_or(0).clamp(-1, 1);
                push_item(
                    &mut out,
                    &mut seen,
                    ImportedTitle {
                        id,
                        kind,
                        name,
                        year,
                        watched,
                        saved,
                        liked,
                    },
                );
            }
            return out;
        }
        // Trakt watched / history / watchlist JSON array
        if let Some(arr) = v.as_array() {
            for e in arr {
                if let Some(m) = e.get("movie") {
                    let id = s(&m["ids"], "imdb");
                    let name = Some(s(m, "title"))
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| id.clone());
                    let year = m["year"]
                        .as_i64()
                        .map(|y| y.to_string())
                        .unwrap_or_default();
                    let saved = e.get("listed_at").is_some();
                    push_item(
                        &mut out,
                        &mut seen,
                        ImportedTitle {
                            id,
                            kind: "movie".into(),
                            name,
                            year,
                            watched: !saved,
                            saved,
                            liked: 0,
                        },
                    );
                } else if let Some(sh) = e.get("show") {
                    let id = s(&sh["ids"], "imdb");
                    let name = Some(s(sh, "title"))
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| id.clone());
                    let year = sh["year"]
                        .as_i64()
                        .map(|y| y.to_string())
                        .unwrap_or_default();
                    let saved = e.get("listed_at").is_some();
                    push_item(
                        &mut out,
                        &mut seen,
                        ImportedTitle {
                            id,
                            kind: "series".into(),
                            name,
                            year,
                            watched: !saved,
                            saved,
                            liked: 0,
                        },
                    );
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }

    // Fallback: IMDb CSV export or plain text containing `tt1234567` IDs.
    static_re!(imdb_re, r"\b(tt\d{7,9})\b");
    for line in raw.lines() {
        let Some(caps) = imdb_re().captures(line) else {
            continue;
        };
        let id = caps[1].to_owned();
        let lower = line.to_lowercase();
        let kind =
            if lower.contains("tv series") || lower.contains("tv mini") || lower.contains("series")
            {
                "series"
            } else {
                "movie"
            }
            .to_owned();
        // Best-effort title from CSV if present (column after id or quoted title).
        let name = line
            .split(',')
            .nth(5)
            .map(|c| c.trim().trim_matches('"').to_owned())
            .filter(|n| !n.is_empty() && !n.starts_with("http"))
            .unwrap_or_else(|| id.clone());
        push_item(
            &mut out,
            &mut seen,
            ImportedTitle {
                id,
                kind,
                name,
                year: String::new(),
                watched: true,
                saved: false,
                liked: 0,
            },
        );
    }
    out
}

/// Export watched, saved, and liked titles as a portable JSON backup (zero keys or addon secrets).
pub async fn export_watch_history() -> Result<String> {
    let items = library().await?;
    let rows: Vec<Value> = items
        .into_iter()
        .filter(|m| m.watched || m.saved || m.liked != 0 || m.position_ms > 0)
        .map(|m| {
            json!({
                "id": m.id,
                "type": m.kind,
                "name": m.name,
                "year": m.year,
                "watched": m.watched,
                "saved": m.saved,
                "liked": m.liked,
            })
        })
        .collect();
    let payload = json!({"veylo_export": 1, "exported_at": now_secs(), "items": rows});
    let text = serde_json::to_string_pretty(&payload)?;
    let _ = write_private_file(
        &backend().data_dir.join("veylo-history-export.json"),
        text.as_bytes(),
    );
    Ok(text)
}

/// Import titles from Trakt JSON, Veylo JSON, or IMDb CSV into the local library & Picks taste.
pub async fn import_watch_history(raw: &str) -> Result<usize> {
    let parsed = parse_watch_history_import(raw);
    anyhow::ensure!(
        !parsed.is_empty(),
        "No titles found. Paste a Trakt watched JSON, Veylo export JSON, or IMDb CSV."
    );
    let mut count = 0usize;
    let mut failed = 0usize;
    for item in parsed {
        let meta = json!({
            "id": item.id,
            "type": item.kind,
            "name": item.name,
            "releaseInfo": item.year,
        });
        let Some(media) = Media::from_json(&meta, CINEMETA) else {
            continue;
        };
        let mut ok = true;
        if item.watched && set_watched(&media, true).await.is_err() {
            ok = false;
        }
        if item.saved && set_saved(&media, true).await.is_err() {
            ok = false;
        }
        if item.liked != 0 && feedback(&media, item.liked).await.is_err() {
            ok = false;
        }
        if ok {
            count += 1;
        } else {
            failed += 1;
        }
    }
    sync_soon();
    if count == 0 && failed > 0 {
        anyhow::bail!("Couldn't save the imported titles to your local library.");
    }
    Ok(count)
}

/// Change one or more settings: read, changed, saved and applied; returns what was saved.
/// When the file can't be written nothing changes and the unchanged settings come back.
pub fn update_settings(change: impl FnOnce(&mut Settings)) -> Settings {
    match try_update_settings(change) {
        Ok(saved) => saved,
        Err((unchanged, error)) => {
            record_diag_line(&format!("settings not saved: {error}"));
            unchanged
        }
    }
}

/// Like `update_settings`, but says whether the file was written (the error carries the settings in force).
// A settings save is rare and the caller wants the settings back by value on failure too.
#[allow(clippy::result_large_err)]
pub fn try_update_settings(
    change: impl FnOnce(&mut Settings),
) -> std::result::Result<Settings, (Settings, std::io::Error)> {
    let _guard = SETTINGS_LOCK.lock();
    let current = if let Ok(g) = SETTINGS_CACHE.lock() {
        g.clone()
    } else {
        None
    }
    .unwrap_or_else(|| {
        let v: Value = std::fs::read_to_string(backend().data_dir.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        parse_settings(&v)
    });
    let mut settings = current.clone();
    change(&mut settings);
    match save_settings_unlocked(&settings) {
        Ok(()) => Ok(settings),
        Err(e) => Err((current, e)),
    }
}

// ---------------------------------------------------------------- picks duel

/// Genres some installed catalog can be asked for (lower-case), e.g. Cinemeta's genre list.
pub async fn catalog_genres() -> HashSet<String> {
    let Ok(v) = exec(json!({"op":"addons"})).await else {
        return HashSet::new();
    };
    v["addons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| !retired_addon(&s(a, "manifest_url")))
        .flat_map(|a| a["catalogs"].as_array().into_iter().flatten())
        .flat_map(|c| c["extra"].as_array().into_iter().flatten())
        .filter(|e| e["name"] == "genre")
        .flat_map(|e| e["options"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_lowercase)
        .collect()
}

/// More candidates for a genre: every installed catalog that declares this genre as an option
/// (Cinemeta for its own, an installed anime add-on for genres such as Martial Arts), first page of each.
pub async fn genre_candidates(genre: &str) -> Vec<Media> {
    let Ok(v) = exec(json!({"op":"addons"})).await else {
        return Vec::new();
    };
    let mut requests = Vec::new();
    for addon in v["addons"].as_array().into_iter().flatten() {
        let url = s(addon, "manifest_url");
        if retired_addon(&url) {
            continue;
        }
        for c in addon["catalogs"].as_array().into_iter().flatten() {
            let extras: Vec<&Value> = c["extra"].as_array().into_iter().flatten().collect();
            // Only catalogs whose other extras are optional, and that list this genre.
            if extras
                .iter()
                .any(|e| e["isRequired"] == true && e["name"] != "genre")
            {
                continue;
            }
            let option = extras
                .iter()
                .filter(|e| e["name"] == "genre")
                .flat_map(|e| e["options"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .find(|o| o.eq_ignore_ascii_case(genre));
            if let Some(option) = option {
                requests.push(json!({"op":"catalog","addon_url":url,"type":s(c, "type"),"id":s(c, "id"),"extra":{"genre":option}}));
            }
        }
    }
    let requests: Vec<Value> = requests.into_iter().take(6).collect();
    on_runtime(async move {
        let mut jobs = tokio::task::JoinSet::new();
        for (i, req) in requests.into_iter().enumerate() {
            jobs.spawn(async move {
                let origin = s(&req, "addon_url");
                let items = backend()
                    .core
                    .execute(req)
                    .await
                    .ok()
                    .map(|v| metas(&v, &origin))
                    .unwrap_or_default();
                (i, items)
            });
        }
        let mut results: Vec<(usize, Vec<Media>)> = Vec::new();
        while let Some(done) = jobs.join_next().await {
            if let Ok(pair) = done {
                results.push(pair);
            }
        }
        results.sort_by_key(|(i, _)| *i);
        results.into_iter().flat_map(|(_, items)| items).collect()
    })
    .await
    .unwrap_or_default()
}

pub(super) fn duel_state_path() -> PathBuf {
    backend().data_dir.join("picks-duel.json")
}

/// Tonight in Picks, kept across tabs and restarts: the filters, the night it belongs to, the
/// cards on screen and what you kept and starred.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DuelState {
    pub kind: Option<String>,
    pub style: String,
    pub genres: Vec<String>,
    pub from: String,
    pub to: String,
    /// The night (the brain's session) and when it was last played.
    pub night: u64,
    pub last: i64,
    pub round: u32,
    pub streak: u32,
    pub shown: Vec<String>,
    pub left: Option<Media>,
    pub right: Option<Media>,
    /// Titles kept at least once tonight, and the ones that won their way onto the shortlist.
    pub kept: Vec<Media>,
    pub starred: Vec<Media>,
}

/// A title as JSON that `Media::from_json` reads back unchanged, without a series' episode list
/// (hundreds of entries the duel never reads back: its cards load the title's metadata).
pub(super) fn media_json(m: &Media) -> Value {
    let mut o: serde_json::Map<String, Value> = m
        .raw
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.as_str() != "videos")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, x) in [
        ("id", &m.id),
        ("type", &m.kind),
        ("name", &m.name),
        ("addon_url", &m.addon_url),
        ("poster", &m.poster),
        ("background", &m.background),
        ("description", &m.description),
        ("releaseInfo", &m.year),
    ] {
        o.insert(k.into(), json!(x));
    }
    o.insert("genres".into(), json!(m.genres));
    Value::Object(o)
}

/// Files written behind the UI: each keeps only its latest content, and a later write always
/// lands after an earlier one. For state saved often that nothing reads back at once.
pub(super) fn write_soon(path: std::path::PathBuf, text: String) {
    let first = PENDING_WRITES
        .lock()
        .map(|mut p| {
            let map = p.get_or_insert_with(HashMap::new);
            let first = map.is_empty();
            map.insert(path, text);
            first
        })
        .unwrap_or(false);
    if first {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            flush_writes();
        });
    }
}
static PENDING_WRITES: Mutex<Option<HashMap<std::path::PathBuf, String>>> = Mutex::new(None);
static WRITING: Mutex<()> = Mutex::new(());

/// Write what `write_soon` still holds, now: before a file is read back or the app exits.
pub fn flush_writes() {
    let _turn = WRITING.lock();
    let batch = PENDING_WRITES
        .lock()
        .ok()
        .and_then(|mut p| p.take())
        .unwrap_or_default();
    for (path, text) in batch {
        let _ = write_private_file(&path, text.as_bytes());
    }
}

pub fn save_duel(d: &DuelState) {
    let m = |x: &Option<Media>| x.as_ref().map(media_json).unwrap_or(Value::Null);
    let list = |l: &[Media]| l.iter().map(media_json).collect::<Vec<_>>();
    write_soon(duel_state_path(), json!({"version": 3, "kind": d.kind, "style": d.style, "genres": d.genres, "genre": d.genres.first(), "from": d.from, "to": d.to,
        "night": d.night.to_string(), "last": d.last, "round": d.round, "streak": d.streak, "shown": d.shown,
        "left": m(&d.left), "right": m(&d.right), "kept": list(&d.kept), "starred": list(&d.starred)}).to_string());
}

pub fn load_duel() -> Option<DuelState> {
    flush_writes();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(duel_state_path()).ok()?).ok()?;
    let m = |k: &str| {
        (!v[k].is_null())
            .then(|| Media::from_json(&v[k], ""))
            .flatten()
    };
    let list = |k: &str| {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| Media::from_json(x, ""))
            .collect::<Vec<_>>()
    };
    // An earlier duel's suggested pick carries on as the card you kept.
    let winner = m("winner");
    let genres: Vec<String> = v["genres"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|g| !g.is_empty())
        .or_else(|| v["genre"].as_str().map(|g| vec![g.to_owned()]))
        .unwrap_or_default();
    Some(DuelState {
        // "anime" was a type before Style existed: it is the Animation style now.
        kind: v["kind"]
            .as_str()
            .filter(|k| *k != "anime")
            .map(str::to_owned),
        style: if v["kind"] == "anime" {
            "animation".into()
        } else {
            v["style"].as_str().unwrap_or("live").to_owned()
        },
        genres,
        from: s(&v, "from"),
        to: s(&v, "to"),
        night: v["night"]
            .as_str()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0),
        last: v["last"].as_i64().unwrap_or(0),
        round: v["round"].as_u64().unwrap_or(0) as u32,
        streak: v["streak"].as_u64().unwrap_or(0) as u32,
        shown: v["shown"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        left: m("left").or_else(|| winner.clone()),
        right: m("right"),
        kept: {
            let mut k = list("kept");
            if let Some(w) = winner {
                if !k.iter().any(|x| x.key() == w.key()) {
                    k.push(w);
                }
            }
            k
        },
        starred: list("starred"),
    })
}

// ---------------------------------------------------------------- search history

/// App-private search history: recorded on submit or opening a result, never per keystroke.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct History {
    pub queries: Vec<String>,
    pub items: Vec<Media>,
}

pub(super) fn history_path() -> PathBuf {
    backend().data_dir.join("search-history.json")
}

pub fn load_history() -> History {
    flush_writes();
    let Ok(text) = std::fs::read_to_string(history_path()) else {
        return History::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return History::default();
    };
    History {
        queries: v["queries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        items: v["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| Media::from_json(m, ""))
            .collect(),
    }
}

pub(super) fn save_history(h: &History) {
    let items: Vec<Value> = h
        .items
        .iter()
        .map(|m| {
            let mut raw: serde_json::Map<String, Value> = m
                .raw
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| k.as_str() != "videos")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            raw.insert("addon_url".into(), json!(m.addon_url));
            if let Some(Value::String(d)) = raw.get_mut("description") {
                d.truncate(d.char_indices().nth(1000).map_or(d.len(), |(i, _)| i));
            }
            Value::Object(raw)
        })
        .collect();
    write_soon(
        history_path(),
        json!({"queries":h.queries,"items":items}).to_string(),
    );
}

pub fn recent_queries(query: &str, previous: &[String]) -> Vec<String> {
    let trimmed: String = query.trim().chars().take(200).collect();
    if trimmed.chars().count() < 2 {
        return previous.to_vec();
    }
    let mut out = vec![trimmed];
    for p in previous {
        if !out.iter().any(|x| x.to_lowercase() == p.to_lowercase()) {
            out.push(p.clone());
        }
    }
    out.truncate(HISTORY_LIMIT);
    out
}

pub fn remember_query(h: &mut History, query: &str) {
    h.queries = recent_queries(query, &h.queries);
    save_history(h);
}

pub fn remember_item(h: &mut History, media: &Media) {
    let mut items = vec![media.clone()];
    items.extend(h.items.iter().filter(|m| m.key() != media.key()).cloned());
    items.truncate(HISTORY_LIMIT);
    h.items = items;
    save_history(h);
}

pub fn clear_history(h: &mut History) {
    *h = History::default();
    // Through the same writer, so a save still pending can't bring the old history back.
    save_history(h);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_file_enforces_owner_only_permissions_on_unix() {
        let dir = std::env::temp_dir().join(format!("veylo-store-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("secret.json");
        std::fs::create_dir_all(&dir).unwrap();
        // Start with world-readable 0644 and verify write_private_file tightens it to 0600.
        std::fs::write(&path, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_private_file(&path, b"{\"key\":\"top-secret\"}").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"key\":\"top-secret\"}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "secret file mode was {mode:o}, expected 0600");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_soon_coalesces_and_flush_writes_persists_immediately() {
        let dir = std::env::temp_dir().join(format!("veylo-store-flush-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        for i in 1..=20 {
            write_soon(path.clone(), format!("{{\"rev\":{i}}}"));
        }
        flush_writes();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"rev\":20}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn track_prefs_roundtrip_and_redaction() {
        let dir = std::env::temp_dir().join(format!("veylo-track-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("track-prefs.json");
        let mut map = HashMap::new();
        map.insert(
            "series|tt1|a".into(),
            TrackPref {
                audio_lang: Some("jpn".into()),
                sub_lang: Some("eng".into()),
                sub_off: false,
            },
        );
        std::fs::write(&path, write_track_prefs_json(&map)).unwrap();
        assert_eq!(read_track_prefs_from(&path), map);
        let _ = std::fs::remove_dir_all(&dir);

        let clean = redact_diagnostic(
            r#"fetch https://addon.example/key=SECRET/manifest.json HTTPS://addon.example/it's/UPPER_SECRET api_key=12345 token=abc {"rd_key": "QUOTED_RD", "refresh_token": "QUOTED_REF"} VEYLO-ABCDEFGHIJKLMNOPQRSTUVWX Authorization: Bearer jwt_secret_999 Bearer other_tok_777 Basic dXNlcjpwYXNz magnet:?xt=urn:btih:DEADBEEF user=alice@example.com /home/alice/file.txt C:\Users\Alice\file.txt C:/Users/Bob/file.txt"#,
        );
        assert!(
            !clean.contains("SECRET")
                && !clean.contains("UPPER_SECRET")
                && !clean.contains("12345")
                && !clean.contains("abc")
                && !clean.contains("QUOTED_RD")
                && !clean.contains("QUOTED_REF")
                && !clean.contains("ABCDEFGHIJKLMNOPQRSTUVWX")
                && !clean.contains("jwt_secret_999")
                && !clean.contains("other_tok_777")
                && !clean.contains("dXNlcjpwYXNz")
                && !clean.contains("DEADBEEF")
                && !clean.contains("alice@example.com")
                && !clean.contains("/home/alice")
                && !clean.contains("Users\\Alice")
                && !clean.contains("Users/Bob"),
            "{clean}"
        );
        assert!(
            clean.contains("[URL]")
                && clean.contains("[KEY]")
                && clean.contains("[REDACTED]")
                && clean.contains("[EMAIL]")
                && clean.contains("[HOME]"),
            "{clean}"
        );
        let more = redact_diagnostic(
            r#"Cookie: sid=COOKIEVAL; other=2 headers {"x-api-key": "XKEYVAL"} ("x-api-key", "TUPLEVAL") ("authorization", Sensitive) sig=SIGVAL signature: SIGNATUREVAL id d41d8cd98f00b204e9800998ecf8427e blob QUJDREVGR0hJSktMTW5vcHFyc3R1dnd4eXowMTIzNDU2Nzg5QUJD ok"#,
        );
        for secret in [
            "COOKIEVAL",
            "XKEYVAL",
            "TUPLEVAL",
            "SIGVAL",
            "SIGNATUREVAL",
            "d41d8cd98f00b204e9800998ecf8427e",
            "QUJDREVGR0hJSktM",
        ] {
            assert!(!more.contains(secret), "{secret} leaked: {more}");
        }
        assert!(
            !Settings::default().telemetry_enabled,
            "telemetry must be opt-in by default"
        );
        assert!(
            !Settings::default().prefetch_sources,
            "browsing prefetch must be opt-in by default"
        );
        assert_eq!(
            Settings::default().native_player,
            cfg!(target_os = "linux"),
            "Veylo's own player is on by default on Linux only"
        );
    }

    #[test]
    fn rust_player_settings_default_and_round_trip() {
        let d = Settings::default();
        assert_eq!(
            (
                d.rust_dialogue_boost_db,
                d.rust_spatial_audio,
                d.rust_sharpness,
                d.rust_deband
            ),
            (0.0, false, 0.0, 0.0)
        );
        assert_eq!(
            (d.rust_hdr_tone_map.as_str(), d.rust_hdr_target_nits),
            ("spline", 203.0)
        );
        assert!(d.rust_ssd_cache && !d.rust_parallel_http);
        assert!(d.rust_dynamic_peak && d.rust_perceptual_gamut);
        assert_eq!(
            (d.rust_contrast_recovery, d.rust_output_gamut.as_str()),
            (0.3, "auto")
        );
        // A settings.json from before these keys existed reads as the defaults.
        let old = json!({ "better_posters": false, "native_player": true, "hwdec_mode": "copy" });
        let parsed = parse_settings(&old);
        assert_eq!(
            parsed,
            Settings {
                better_posters: false,
                native_player: true,
                hwdec_mode: "copy".into(),
                ..Settings::default()
            }
        );
        assert!(parsed.rust_dynamic_peak && parsed.rust_perceptual_gamut);
        assert_eq!(
            (
                parsed.rust_hdr_tone_map.as_str(),
                parsed.rust_contrast_recovery,
                parsed.rust_output_gamut.as_str()
            ),
            ("spline", 0.3, "auto")
        );
        // A file saved with the old default curve keeps it.
        assert_eq!(
            parse_settings(&json!({ "rust_hdr_tone_map": "bt2390" })).rust_hdr_tone_map,
            "bt2390"
        );
        assert_eq!(parse_settings(&json!({})), d);
        assert_eq!(parse_settings(&settings_json(&d)), d);

        let custom = Settings {
            rust_dialogue_boost_db: 6.5,
            rust_replay_gain_db: -4.0,
            rust_eq_gains_db: [2.0, -1.5, 0.0, 3.0, -2.5],
            rust_spatial_audio: true,
            rust_sharpness: 0.3,
            rust_deband: 0.7,
            rust_hdr_tone_map: "hable".into(),
            rust_hdr_target_nits: 400.0,
            rust_ssd_cache: false,
            rust_parallel_http: true,
            rust_dynamic_peak: false,
            rust_contrast_recovery: 0.75,
            rust_perceptual_gamut: false,
            rust_output_gamut: "p3".into(),
            ..Settings::default()
        };
        let text = settings_json(&custom).to_string();
        assert_eq!(
            parse_settings(&serde_json::from_str::<Value>(&text).unwrap()),
            custom
        );
        for (curve, gamut) in [
            ("spline", "bt709"),
            ("reinhard", "auto"),
            ("passthrough", "p3"),
        ] {
            let s = Settings {
                rust_hdr_tone_map: curve.into(),
                rust_output_gamut: gamut.into(),
                ..Settings::default()
            };
            assert_eq!(parse_settings(&settings_json(&s)), s);
        }

        // Out-of-range, non-finite and unknown values are tamed on load and on save.
        let wild = parse_settings(&json!({
            "rust_dialogue_boost_db": 99.0, "rust_sharpness": -1.0, "rust_deband": "x",
            "rust_replay_gain_db": -99.0, "rust_eq_gains_db": [99.0, -99.0, "bad", 1.0],
            "rust_hdr_tone_map": "aces", "rust_hdr_target_nits": 1.0, "rust_ssd_cache": "yes",
            "rust_dynamic_peak": "no", "rust_contrast_recovery": 5.0, "rust_perceptual_gamut": 0,
            "rust_output_gamut": "rec2020",
        }));
        assert_eq!(wild.rust_replay_gain_db, -24.0);
        assert_eq!(wild.rust_eq_gains_db, [12.0, -12.0, 0.0, 1.0, 0.0]);
        assert_eq!(
            (
                wild.rust_dialogue_boost_db,
                wild.rust_sharpness,
                wild.rust_deband
            ),
            (12.0, 0.0, 0.0)
        );
        assert_eq!(
            (
                wild.rust_hdr_tone_map.as_str(),
                wild.rust_hdr_target_nits,
                wild.rust_ssd_cache
            ),
            ("spline", 80.0, true)
        );
        assert!(wild.rust_dynamic_peak && wild.rust_perceptual_gamut);
        assert_eq!(
            (wild.rust_contrast_recovery, wild.rust_output_gamut.as_str()),
            (1.0, "auto")
        );
        assert_eq!(
            parse_settings(&json!({ "rust_contrast_recovery": -0.5 })).rust_contrast_recovery,
            0.0
        );
        let nan = Settings {
            rust_sharpness: f32::NAN,
            rust_hdr_target_nits: f32::INFINITY,
            rust_contrast_recovery: f32::NAN,
            rust_hdr_tone_map: "aces".into(),
            rust_output_gamut: "rec2020".into(),
            ..Settings::default()
        };
        let saved = settings_json(&nan);
        assert_eq!(
            (
                saved["rust_sharpness"].as_f64(),
                saved["rust_hdr_target_nits"].as_f64()
            ),
            (Some(0.0), Some(203.0))
        );
        assert_eq!(
            saved["rust_contrast_recovery"].as_f64(),
            Some(f64::from(0.3f32))
        );
        assert_eq!(
            (
                saved["rust_hdr_tone_map"].as_str(),
                saved["rust_output_gamut"].as_str()
            ),
            (Some("spline"), Some("auto"))
        );
        let over = settings_json(&Settings {
            rust_contrast_recovery: 3.0,
            ..Settings::default()
        });
        assert_eq!(over["rust_contrast_recovery"].as_f64(), Some(1.0));
    }

    #[test]
    fn parses_trakt_veylo_and_imdb_history_imports() {
        let trakt = r#"[
            {"plays":1,"movie":{"title":"Dune","year":2021,"ids":{"imdb":"tt1160419"}}},
            {"plays":2,"show":{"title":"Severance","year":2022,"ids":{"imdb":"tt11280740"}}}
        ]"#;
        let t = parse_watch_history_import(trakt);
        assert_eq!(t.len(), 2);
        assert_eq!(
            (
                t[0].id.as_str(),
                t[0].kind.as_str(),
                t[0].name.as_str(),
                t[0].watched
            ),
            ("tt1160419", "movie", "Dune", true)
        );
        assert_eq!(
            (t[1].id.as_str(), t[1].kind.as_str(), t[1].name.as_str()),
            ("tt11280740", "series", "Severance")
        );

        let veylo = r#"{"veylo_export":1,"items":[{"id":"tt0133093","type":"movie","name":"The Matrix","year":"1999","watched":true,"saved":true,"liked":1}]}"#;
        let v = parse_watch_history_import(veylo);
        assert_eq!(v.len(), 1);
        assert_eq!(
            (v[0].id.as_str(), v[0].saved, v[0].liked),
            ("tt0133093", true, 1)
        );

        let csv = "Const,Your Rating,Date Rated,Title Type,URL,Title\ntt0468569,10,2024-01-01,Movie,https://imdb.com,The Dark Knight\ntt0903747,10,2024-01-02,TV Series,https://imdb.com,Breaking Bad\n";
        let c = parse_watch_history_import(csv);
        assert_eq!(c.len(), 2);
        assert_eq!(
            (c[0].id.as_str(), c[0].kind.as_str(), c[0].name.as_str()),
            ("tt0468569", "movie", "The Dark Knight")
        );
        assert_eq!(
            (c[1].id.as_str(), c[1].kind.as_str(), c[1].name.as_str()),
            ("tt0903747", "series", "Breaking Bad")
        );
    }
}
