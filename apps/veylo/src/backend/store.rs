//! What the app keeps in its own folder besides the library: settings.json and the search history
//! (search-history.json).
use super::*;

// ---------------------------------------------------------------- settings

/// Viewer settings kept in the app's own folder (settings.json).
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The Library's order for what is saved (0: the last changed first); this device's own.
    pub library_order: usize,
    /// BetterPosters (btttr.cc) first, the add-on's poster as fallback.
    pub better_posters: bool,
    /// Picks leaves out titles you finished watching.
    pub picks_hide_watched: bool,
    /// Preferred audio language for streams (a key of `crate::addons::LANGUAGES`): English unless
    /// chosen (there is no "any language"; settings saved without one read as English).
    pub stream_language: Option<String>,
    /// Preferred subtitle language (a key of `crate::addons::LANGUAGES`); `None` is the audio
    /// language's.
    pub subtitle_language: Option<String>,
    /// The interface's language (a `crate::lang::Lang` key); `None` follows the system's.
    pub app_language: Option<String>,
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
    /// The player's picture: brightness, contrast, saturation and gamma (-50..=50), and fine scaling.
    pub picture_levels: [i8; 4],
    pub picture_fine_scaling: bool,
    /// How loud the player was left (1 is 100%). Of this device alone.
    pub player_volume: f64,
    /// Dynamic range compression / dialogue boost for quiet 5.1/7.1 tracks on speakers.
    pub audio_night_mode: bool,
    /// The HDMI passthrough switch of earlier versions, kept so settings files and synced
    /// preferences written by them round-trip; the player decodes all audio itself.
    pub audio_passthrough: bool,
    /// Desktop hardware decoding mode: "auto", "copy", or "no".
    pub hwdec_mode: String,
    /// Automatically count down to the next episode at credits or end of episode.
    pub auto_next: bool,
    pub auto_skip_intro: bool,
    /// Small frames of what is watched stay on this device (`trail`): for Continue watching, and
    /// for who comes back to a film after some days.
    pub scenes: bool,
    /// Who steps back a few seconds reads what is said from there to where they were, though
    /// subtitles are off.
    pub say_again: bool,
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

/// Whether `v` names a Rust player HDR tone-mapping curve. (Until 0.25 there was `passthrough`
/// too: it was the default one by another name.)
pub fn is_rust_tone_map(v: &str) -> bool {
    matches!(v, "spline" | "bt2390" | "hable" | "reinhard")
}

/// Whether `v` names a Rust player SDR output gamut (`auto`: Rec.709).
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
            subtitle_language: None,
            app_language: None,
            video_output: "auto".into(),
            sub_scale: 1.05,
            sub_pos: 100,
            sub_bg: false,
            sub_color: "#F2EFEA".into(),
            picture_levels: [0; 4],
            picture_fine_scaling: false,
            player_volume: 1.0,
            audio_night_mode: false,
            audio_passthrough: false,
            hwdec_mode: "auto".into(),
            auto_next: true,
            auto_skip_intro: true,
            scenes: true,
            say_again: true,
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
            library_order: 0,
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
/// Shared, so a screen that reads the settings every frame borrows them instead of copying.
static SETTINGS_CACHE: Mutex<Option<std::sync::Arc<Settings>>> = Mutex::new(None);

/// A saved "Video output" as one of its three keys (anything else is `auto`).
fn video_output(saved: Option<&str>) -> String {
    veylo_player::hwdec::direct_output::VideoOutputPref::parse(saved.unwrap_or_default())
        .unwrap_or_default()
        .as_str()
        .to_owned()
}

/// A saved interface language this version speaks.
pub(super) fn app_language(v: &Value) -> Option<String> {
    v.as_str()
        .and_then(crate::lang::Lang::from_key)
        .map(|l| l.key().to_owned())
}

/// A language of the add-ons' list, by its key; None for anything else (the audio language's).
pub(super) fn spoken(v: &Value) -> Option<String> {
    crate::addons::language(v.as_str()?.trim()).map(|l| l.key.to_owned())
}

fn parse_settings(v: &Value) -> Settings {
    Settings {
        better_posters: v["better_posters"].as_bool().unwrap_or(true),
        picks_hide_watched: v["picks_hide_watched"].as_bool().unwrap_or(true),
        stream_language: Some(audio_language(v)),
        subtitle_language: spoken(&v["subtitle_language"]),
        app_language: app_language(&v["app_language"]),
        video_output: video_output(v["video_output"].as_str()),
        sub_scale: v["sub_scale"].as_f64().unwrap_or(1.05).clamp(0.6, 2.0),
        sub_pos: v["sub_pos"].as_i64().unwrap_or(100).clamp(70, 100) as i32,
        sub_bg: v["sub_bg"].as_bool().unwrap_or(false),
        sub_color: v["sub_color"]
            .as_str()
            .filter(|c| c.starts_with('#') && c.len() == 7)
            .unwrap_or("#F2EFEA")
            .to_owned(),
        picture_levels: std::array::from_fn(|i| {
            v["picture_levels"][i].as_i64().unwrap_or(0).clamp(-50, 50) as i8
        }),
        picture_fine_scaling: v["picture_fine_scaling"].as_bool().unwrap_or(false),
        player_volume: v["player_volume"].as_f64().unwrap_or(1.0).clamp(0.05, 1.5),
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
        scenes: v["scenes"].as_bool().unwrap_or(true),
        say_again: v["say_again"].as_bool().unwrap_or(true),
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
        library_order: v["library_order"].as_u64().unwrap_or(0) as usize,
    }
}

pub fn load_settings() -> Settings {
    Settings::clone(&shared_settings())
}

/// The saved settings without a copy, for code that only reads them (a Settings screen draws
/// from them every frame).
pub fn shared_settings() -> std::sync::Arc<Settings> {
    let cached = || SETTINGS_CACHE.lock().ok().and_then(|g| g.clone());
    if let Some(hit) = cached() {
        return hit;
    }
    let _guard = SETTINGS_LOCK.lock();
    if let Some(hit) = cached() {
        return hit;
    }
    let s = std::sync::Arc::new(read_settings_file());
    if let Ok(mut g) = SETTINGS_CACHE.lock() {
        *g = Some(s.clone());
    }
    s
}

/// A JSON file of the app's own. One that is not there, and one that cannot be read, are two
/// things: over the second nothing may be written as if it had been empty.
pub(super) fn read_json(path: &std::path::Path) -> std::result::Result<Option<Value>, String> {
    let mut last = String::new();
    // An antivirus or a backup may hold the file for a moment.
    for wait in [0u64, 20, 60, 150] {
        if wait > 0 {
            std::thread::sleep(Duration::from_millis(wait));
        }
        match std::fs::read(path) {
            Ok(bytes) => {
                return serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(|_| "not valid JSON".to_owned())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => last = format!("{:?}", e.kind()),
        }
    }
    Err(last)
}

/// The settings on disk could not be read when the app started: it runs with the defaults, and
/// those must not go to the account, which has the real ones.
static SETTINGS_LOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) fn settings_lost() -> bool {
    SETTINGS_LOST.load(std::sync::atomic::Ordering::Relaxed)
}

/// settings.json of `dir` (defaults for anything missing). One that cannot be read is kept as
/// `settings.json.unreadable` before anything is written in its place.
fn read_settings_from(dir: &std::path::Path) -> (Settings, bool) {
    let path = dir.join("settings.json");
    let (v, lost) = match read_json(&path) {
        Ok(v) => (v.unwrap_or_default(), false),
        Err(why) => {
            record_diag_line(&format!(
                "settings.json could not be read ({why}); kept aside"
            ));
            let aside = dir.join("settings.json.unreadable");
            if std::fs::copy(&path, &aside).is_err() {
                let _ = std::fs::rename(&path, &aside);
            }
            (Value::Null, true)
        }
    };
    let mut settings = parse_settings(&v);
    if v["subtitle_language"].is_null() {
        // Until 0.25 the subtitles' language had a file of its own.
        let old = std::fs::read_to_string(dir.join("subtitle-language")).unwrap_or_default();
        settings.subtitle_language = spoken(&json!(old));
    }
    (settings, lost)
}
fn read_settings_file() -> Settings {
    let (settings, lost) = read_settings_from(&backend().data_dir);
    SETTINGS_LOST.store(lost, std::sync::atomic::Ordering::Relaxed);
    settings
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
        // (Empty rather than null: written, and so no longer read from its old file.)
        "subtitle_language": settings.subtitle_language.clone().unwrap_or_default(),
        "app_language": settings.app_language,
        "video_output": video_output(Some(&settings.video_output)),
        "sub_scale": settings.sub_scale.clamp(0.6, 2.0),
        "sub_pos": settings.sub_pos.clamp(70, 100),
        "sub_bg": settings.sub_bg,
        "sub_color": settings.sub_color,
        "picture_levels": settings.picture_levels,
        "picture_fine_scaling": settings.picture_fine_scaling,
        "player_volume": settings.player_volume.clamp(0.05, 1.5),
        "audio_night_mode": settings.audio_night_mode,
        "audio_passthrough": settings.audio_passthrough,
        "hwdec_mode": settings.hwdec_mode,
        "auto_next": settings.auto_next,
        "auto_skip_intro": settings.auto_skip_intro,
        "scenes": settings.scenes,
        "say_again": settings.say_again,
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
        "library_order": settings.library_order,
    })
}

/// The settings are these from now on: the in-memory copy and the live switches. (Who calls it
/// writes the file.)
fn apply_settings(settings: &Settings) {
    let previous = SETTINGS_CACHE
        .lock()
        .ok()
        .and_then(|mut g| g.replace(std::sync::Arc::new(settings.clone())));
    BETTER_POSTERS.store(
        settings.better_posters,
        std::sync::atomic::Ordering::Relaxed,
    );
    set_telemetry_enabled(settings.telemetry_enabled);
    set_prefetch_sources_enabled(settings.prefetch_sources);
    set_max_bitrate_mbps(settings.max_bitrate_mbps);
    set_hardware_decoding(settings.hwdec_mode != "no");
    set_stream_language(settings.stream_language.clone());
    crate::lang::set(settings.app_language.as_deref());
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
        // Cached title metadata and artwork carry the poster choice.
        clear_title_meta_cache();
        clear_title_artwork_cache();
    }
    sync_soon();
}
fn settings_path() -> std::path::PathBuf {
    backend().data_dir.join("settings.json")
}

/// Whether a settings change can alter which sources autoplay would pick.
fn sources_settings_changed(before: &Settings, after: &Settings) -> bool {
    before.stream_language != after.stream_language
        || before.max_bitrate_mbps != after.max_bitrate_mbps
        || before.prefetch_sources != after.prefetch_sources
}

// ---------------------------------------------------------------- per-title track preferences

/// Remembered audio and subtitle language for a series or film (`track-prefs.json`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TrackPref {
    pub audio_lang: Option<String>,
    pub sub_lang: Option<String>,
    pub sub_off: bool,
    /// When it was chosen (unix seconds; 0 before that was kept): the newer choice wins, and the
    /// oldest goes when there are too many.
    pub at: i64,
}
impl TrackPref {
    fn parse(v: &Value) -> TrackPref {
        let said = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        TrackPref {
            audio_lang: said("audio"),
            sub_lang: said("sub"),
            sub_off: v["sub_off"].as_bool().unwrap_or(false),
            at: v["at"].as_i64().unwrap_or(0),
        }
    }
    fn json(&self) -> Value {
        json!({"audio": self.audio_lang, "sub": self.sub_lang, "sub_off": self.sub_off, "at": self.at})
    }
}
/// Titles whose tracks are remembered.
const TRACK_PREFS_MAX: usize = 400;
fn drop_oldest_prefs(map: &mut HashMap<String, TrackPref>, spare: Option<&str>) {
    while map.len() > TRACK_PREFS_MAX {
        let titles = map.iter().filter(|(k, _)| Some(k.as_str()) != spare);
        let Some(oldest) = titles
            .min_by_key(|(k, p)| (p.at, *k))
            .map(|(k, _)| k.clone())
        else {
            return;
        };
        map.remove(&oldest);
    }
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
        .map(|(k, entry)| (k.clone(), TrackPref::parse(entry)))
        .collect()
}

fn track_prefs_json(map: &HashMap<String, TrackPref>) -> Value {
    map.iter().map(|(k, p)| (k.clone(), p.json())).collect()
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

/// The file is another one now.
pub(super) fn forget_track_prefs() {
    if let Ok(mut prefs) = TRACK_PREFS.lock() {
        *prefs = None;
    }
}

/// The tracks chosen for a title before. IMDb's and Kitsu's ids mean the same whichever add-on it
/// is opened from; another one only to the add-on that gave it.
pub fn track_pref(m: &Media) -> Option<TrackPref> {
    ensure_track_prefs_loaded();
    let own = {
        let guard = TRACK_PREFS.lock().ok()?;
        guard.as_ref()?.get(&m.key()).cloned()
    };
    let shared = m.id.starts_with("tt") || m.id.starts_with("kitsu:");
    own.or_else(|| load_track_pref_for_title(&m.kind, &m.id).filter(|_| shared))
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
        .filter(|(k, _)| k.starts_with(&prefix))
        .max_by_key(|(_, p)| p.at)
        .map(|(_, p)| p.clone())
}

pub fn save_track_pref(media_key: &str, update: impl FnOnce(&mut TrackPref)) {
    ensure_track_prefs_loaded();
    let Ok(mut guard) = TRACK_PREFS.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    let entry = map.entry(media_key.to_owned()).or_default();
    let before = entry.clone();
    update(entry);
    if *entry == before {
        return;
    }
    entry.at = now_secs();
    drop_oldest_prefs(map, Some(media_key));
    write_soon(track_prefs_path(), track_prefs_json(map).to_string());
    sync_soon();
}

pub(super) fn export_track_prefs_value() -> Value {
    ensure_track_prefs_loaded();
    let Ok(guard) = TRACK_PREFS.lock() else {
        return json!({});
    };
    guard.as_ref().map_or_else(|| json!({}), track_prefs_json)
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
        let pref = TrackPref::parse(entry);
        // The choice made last, on whichever device.
        if map
            .get(k)
            .is_none_or(|mine| mine.at <= pref.at && *mine != pref)
        {
            map.insert(k.clone(), pref);
            changed = true;
        }
    }
    if changed {
        drop_oldest_prefs(map, None);
        write_soon(track_prefs_path(), track_prefs_json(map).to_string());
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
    // (Doubled backslashes are how a path is printed for debugging.)
    static_re!(
        home_win_re,
        r"(?i)[A-Z]:[/\\]{1,2}Users[/\\]{1,2}[^/\\\s\x22'<>]+"
    );
    // The services' keys as add-ons write them in their links: `|torbox=<key>`.
    static_re!(
        service_re,
        r"(?i)\b(real-?debrid|all-?debrid|premiumize|debrid-?link|torbox|easy-?debrid|offcloud|put\.?io|debridlinkapikey)(?:[=|:]|%3D|%7C)+[^\s|&/\x22'<>]+"
    );
    // Rust quotes the text it could not cut: a title, a file's name.
    static_re!(
        quoted_re,
        r"(byte index \d+[^`]*|when slicing )`[^`]*(?:`(?:\[\.\.\.\])?|$)"
    );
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
    let line = &without_home(line);
    let step = quoted_re().replace_all(line, "$1`[TEXT]`");
    let step = url_re().replace_all(&step, "[URL]");
    let step = magnet_re().replace_all(&step, "[URL]");
    let step = jwt_re().replace_all(&step, "[JWT]");
    let step = recovery_re().replace_all(&step, "[KEY]");
    let step = email_re().replace_all(&step, "[EMAIL]");
    let step = home_unix_re().replace_all(&step, "[HOME]");
    let step = home_win_re().replace_all(&step, "[HOME]");
    let step = service_re().replace_all(&step, "$1=[REDACTED]");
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

/// The user's own folder goes first and as a whole: its name may hold spaces, which no pattern can
/// tell from the end of a path.
fn without_home(line: &str) -> String {
    let home = ["HOME", "USERPROFILE"].map(|k| std::env::var(k).unwrap_or_default());
    without_folders(line, &home)
}
fn without_folders(line: &str, folders: &[String]) -> String {
    let mut out = line.to_owned();
    for home in folders.iter().filter(|h| h.len() > 3) {
        for written in [home.replace('\\', "\\\\"), home.clone()] {
            out = out.replace(&written, "[HOME]");
        }
    }
    out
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
    let (screen_title, _) = crate::display::summary(crate::display::screen());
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
    if let Ok(q) = DIAG_RING.lock() {
        lines.extend(q.iter().cloned());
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

/// One video of an imported title: an episode, or the film itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportedVideo {
    pub id: String,
    pub watched: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub watched_ms: i64,
    /// When (unix seconds), if the file says.
    pub at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportedTitle {
    pub id: String,
    pub kind: String,
    /// Empty when the file doesn't say: a title already here keeps its own.
    pub name: String,
    pub year: String,
    pub watched: bool,
    pub saved: bool,
    pub liked: i64,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub watched_ms: i64,
    pub video_id: String,
    /// When (unix seconds), if the file says.
    pub at: Option<i64>,
    pub videos: Vec<ImportedVideo>,
}

impl ImportedTitle {
    /// As the core's `import_history` takes it.
    fn request(&self) -> Value {
        let videos: Vec<Value> = self
            .videos
            .iter()
            .map(|v| {
                json!({"id": v.id, "watched": v.watched, "position_ms": v.position_ms,
                    "duration_ms": v.duration_ms, "watched_ms": v.watched_ms, "updated": v.at})
            })
            .collect();
        json!({"id": self.id, "type": self.kind, "name": self.name, "year": self.year,
            "watched": self.watched, "saved": self.saved, "liked": self.liked,
            "position_ms": self.position_ms, "duration_ms": self.duration_ms,
            "watched_ms": self.watched_ms,
            "video_id": Some(&self.video_id).filter(|v| !v.is_empty()),
            "updated": self.at, "videos": videos})
    }
}

/// Unix seconds of "2024-01-31" or "2024-01-31T20:15:00.000Z".
fn seconds_of(date: &str) -> Option<i64> {
    let number = |from: usize, to: usize| date.get(from..to)?.parse::<i64>().ok();
    let (y, m, d) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from the civil calendar (years starting in March).
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y / 400;
    let year = y - era * 400;
    let days = era * 146_097 + year * 365 + year / 4 - year / 100 + (153 * m + 2) / 5 + d - 1;
    let time = number(11, 13).unwrap_or(0) * 3600
        + number(14, 16).unwrap_or(0) * 60
        + number(17, 19).unwrap_or(0);
    Some((days - 719_468) * 86_400 + time)
}

/// One line of a CSV file as its fields: quoted ones may hold commas, and "" for a quote.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    let mut chars = line.trim_end_matches(['\r', '\n']).chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                out.last_mut().unwrap().push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out
}

/// A title named more than once (Trakt's history has an entry per episode) is one title.
fn one_per_title(found: Vec<ImportedTitle>) -> Vec<ImportedTitle> {
    let mut out: Vec<ImportedTitle> = Vec::new();
    let mut places: HashMap<(String, String), usize> = HashMap::new();
    for item in found.into_iter().filter(|i| !i.id.is_empty()) {
        let place = *places
            .entry((item.kind.clone(), item.id.clone()))
            .or_insert(out.len());
        let Some(first) = out.get_mut(place) else {
            out.push(item);
            continue;
        };
        first.watched |= item.watched;
        first.saved |= item.saved;
        first.at = first.at.max(item.at);
        if first.liked == 0 {
            first.liked = item.liked;
        }
        for v in item.videos {
            if !first.videos.iter().any(|x| x.id == v.id) {
                first.videos.push(v);
            }
        }
    }
    out
}

/// The titles one JSON text names: a Veylo export, or Trakt's lists (watched, history, watchlist,
/// collection), bare or by name in one object.
fn json_titles(v: &Value, found: &mut Vec<ImportedTitle>) {
    let number = |v: &Value, k: &str| v[k].as_i64().unwrap_or(0).max(0);
    // Veylo JSON export
    if let Some(items) = v.get("items").and_then(Value::as_array) {
        for e in items {
            found.push(ImportedTitle {
                id: s(e, "id"),
                kind: Some(s(e, "type"))
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| "movie".into()),
                name: s(e, "name"),
                year: s(e, "year"),
                watched: e["watched"].as_bool().unwrap_or(true),
                saved: e["saved"].as_bool().unwrap_or(false),
                liked: e["liked"].as_i64().unwrap_or(0).clamp(-1, 1),
                position_ms: number(e, "position_ms"),
                duration_ms: number(e, "duration_ms"),
                watched_ms: number(e, "watched_ms"),
                video_id: s(e, "video_id"),
                at: e["updated"].as_i64(),
                videos: e["videos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| ImportedVideo {
                        id: s(v, "id"),
                        watched: v["watched"] == true,
                        position_ms: number(v, "position_ms"),
                        duration_ms: number(v, "duration_ms"),
                        watched_ms: number(v, "watched_ms"),
                        at: v["updated"].as_i64(),
                    })
                    .collect(),
            });
        }
        return;
    }
    if let Some(lists) = v.as_object() {
        // {"movies": [...], "shows": [...]}
        for list in lists.values().filter(|l| l.is_array()) {
            json_titles(list, found);
        }
        return;
    }
    for e in v.as_array().into_iter().flatten() {
        let (kind, title) = if e["movie"].is_object() {
            ("movie", &e["movie"])
        } else if e["show"].is_object() {
            ("series", &e["show"])
        } else {
            continue;
        };
        let id = s(&title["ids"], "imdb");
        let date = |v: &Value| {
            [
                "last_watched_at",
                "watched_at",
                "rated_at",
                "listed_at",
                "collected_at",
                "last_collected_at",
            ]
            .iter()
            .find_map(|k| seconds_of(v[*k].as_str()?))
        };
        let episode = |season: &Value, e: &Value, at: Option<i64>| {
            Some(ImportedVideo {
                id: format!("{id}:{}:{}", season.as_i64()?, e["number"].as_i64()?),
                watched: true,
                at,
                ..ImportedVideo::default()
            })
        };
        // The episodes seen, when the file names them (each season's, or this entry's one).
        let mut videos: Vec<ImportedVideo> = Vec::new();
        for season in e["seasons"].as_array().into_iter().flatten() {
            for ep in season["episodes"].as_array().into_iter().flatten() {
                videos.extend(episode(&season["number"], ep, date(ep).or(date(e))));
            }
        }
        let one = &e["episode"];
        videos.extend(episode(&one["season"], one, date(e)));
        // On a list, or in a collection: wanted or owned, which is not seen.
        let has = |k: &str| e.get(k).is_some_and(|v| !v.is_null());
        let kept = ["listed_at", "collected_at", "last_collected_at"];
        let seen = ["last_watched_at", "watched_at", "rated_at"];
        let saved = kept.iter().any(|k| has(k)) && !seen.iter().any(|k| has(k));
        found.push(ImportedTitle {
            kind: kind.into(),
            name: s(title, "title"),
            year: title["year"]
                .as_i64()
                .map(|y| y.to_string())
                .unwrap_or_default(),
            // A series is watched whole only when nothing says which episodes were.
            watched: !saved && videos.is_empty(),
            saved,
            at: date(e),
            videos: if saved { Vec::new() } else { videos },
            id,
            ..ImportedTitle::default()
        });
    }
}

/// Parse a Trakt JSON export (`[{"movie":{...}}]` / `[{"show":{...}}]`), a Veylo JSON export
/// (`{"veylo_export":1,"items":[...]}`), or an IMDb CSV / plain list of `tt...` IDs.
pub fn parse_watch_history_import(raw: &str) -> Vec<ImportedTitle> {
    let mut found: Vec<ImportedTitle> = Vec::new();
    let text = raw.trim().trim_start_matches('\u{feff}');
    if text.starts_with(['[', '{']) {
        // One JSON text, or several pasted one after the other (Trakt has a file for films and
        // one for series). Half a file is refused: taken for a list of ids, its series and
        // episodes would become films somebody watched.
        let parts: std::result::Result<Vec<Value>, _> = serde_json::Deserializer::from_str(text)
            .into_iter()
            .collect();
        for part in parts.unwrap_or_default() {
            json_titles(&part, &mut found);
        }
        return one_per_title(found);
    }

    // Fallback: IMDb CSV export or plain text containing `tt1234567` IDs. A CSV says in its first
    // line which column is which; they differ between IMDb's exports and over the years.
    static_re!(imdb_re, r"\b(tt\d{7,9})\b");
    let header: Vec<String> = raw
        .trim_start_matches('\u{feff}')
        .lines()
        .next()
        .map(csv_fields)
        .unwrap_or_default()
        .iter()
        .map(|h| h.trim().to_lowercase())
        .collect();
    let known = header.iter().any(|h| h == "const");
    for line in raw.lines() {
        let Some(caps) = imdb_re().captures(line) else {
            continue;
        };
        let fields = if known { csv_fields(line) } else { Vec::new() };
        let column = |name: &str| {
            header
                .iter()
                .position(|h| h == name)
                .and_then(|i| fields.get(i))
                .map(|v| v.trim().to_owned())
                .unwrap_or_default()
        };
        let kind = match column("title type") {
            t if t.is_empty() => line.to_lowercase(),
            t => t.to_lowercase(),
        };
        // An episode's own id says neither its series nor its number.
        if known && kind.contains("episode") {
            continue;
        }
        // A watchlist or another list has the same columns, and nothing in the ones of the
        // rating: wanted, not seen.
        let listed = header.iter().any(|h| h == "position" || h == "your rating")
            && column("your rating").is_empty();
        found.push(ImportedTitle {
            id: Some(column("const"))
                .filter(|c| imdb_re().is_match(c))
                .unwrap_or_else(|| caps[1].to_owned()),
            kind: if kind.contains("series") {
                "series".into()
            } else {
                "movie".into()
            },
            name: column("title"),
            year: column("year"),
            watched: !listed,
            saved: listed,
            at: seconds_of(&column("date rated")).or_else(|| seconds_of(&column("created"))),
            ..ImportedTitle::default()
        });
    }
    one_per_title(found)
}

/// The export of these rows (as the core's `sync_changes` lists them).
fn export_json(media: &[Value], playback: &[Value], now: i64) -> Value {
    let key = |v: &Value| v["key"].as_str().unwrap_or_default().to_owned();
    let mut items: Vec<Value> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    let mut item = |row: &Value| -> usize {
        let place = *places.entry(key(row)).or_insert(items.len());
        if place == items.len() {
            items.push(json!({
                "id": row["id"],
                "type": row["type"],
                "name": s(&row["meta"], "name"),
                "year": s(&row["meta"], "releaseInfo"),
                "watched": row["watched"] == true && row.get("history").is_some(),
                "saved": row["saved"] == true,
                "liked": row["liked"].as_i64().unwrap_or(0),
            }));
        }
        place
    };
    // (Not the add-on a title came from: its link can carry a token.)
    let titles: Vec<(usize, &Value)> = media
        .iter()
        .filter(|m| m["history"] == true)
        .map(|m| (item(m), m))
        .collect();
    let videos: Vec<(usize, &Value)> = playback
        .iter()
        .filter(|p| {
            p["watched"] == true
                || p["position_ms"].as_i64() > Some(0)
                || p["watched_ms"].as_i64() > Some(0)
        })
        .map(|p| (item(p), p))
        .collect();
    let copy = |to: &mut Value, from: &Value, fields: &[&str]| {
        for f in fields.iter().filter(|f| !from[**f].is_null()) {
            to[*f] = from[*f].clone();
        }
    };
    const PLACE: [&str; 4] = ["position_ms", "duration_ms", "watched_ms", "updated"];
    for (place, m) in titles {
        copy(&mut items[place], m, &PLACE);
        copy(&mut items[place], m, &["video_id"]);
    }
    for (place, p) in videos {
        let mut video = json!({"id": p["video_id"], "watched": p["watched"]});
        copy(&mut video, p, &PLACE);
        match items[place]["videos"].as_array_mut() {
            Some(list) => list.push(video),
            None => items[place]["videos"] = json!([video]),
        }
    }
    json!({"veylo_export": 1, "exported_at": now, "items": items})
}

/// Export your history as a portable JSON backup (zero keys or add-on secrets): saved, liked and
/// watched titles, where you are in them, and the episodes seen. Where the file is.
pub async fn export_watch_history() -> Result<String> {
    let (mut media, mut playback) = (Vec::new(), Vec::new());
    let mut req = json!({"op": "sync_changes", "since": 0});
    loop {
        let page = exec(req.clone()).await?;
        let rows = |k: &str| page[k].as_array().cloned().unwrap_or_default();
        let (titles, videos) = (rows("media"), rows("playback"));
        // Past the end of a table that has no more pages.
        const DONE: i64 = i64::MAX - 1;
        req["media_since"] = json!(DONE);
        req["playback_since"] = json!(DONE);
        if let Some(last) = titles.last().filter(|_| page["media_more"] == true) {
            req["media_since"] = last["updated"].clone();
            req["media_after_key"] = last["key"].clone();
        }
        if let Some(last) = videos.last().filter(|_| page["playback_more"] == true) {
            req["playback_since"] = last["updated"].clone();
            req["playback_after_media"] = last["key"].clone();
            req["playback_after_video"] = last["video_id"].clone();
        }
        media.extend(titles);
        playback.extend(videos);
        if page["media_more"] != true && page["playback_more"] != true {
            break;
        }
    }
    let now = now_secs();
    let text = export_json(&media, &playback, now).to_string();
    let (y, m, d, _) = civil(now + local_offset(now));
    let name = format!("veylo-history-{y:04}-{m:02}-{d:02}.json");
    let save = move || save_for_viewer(&name, "application/json", text.as_bytes());
    tokio::task::spawn_blocking(save).await?
}
/// [`import_watch_history`] of a file.
pub async fn import_history_file(path: PathBuf) -> Result<usize> {
    let text = tokio::task::spawn_blocking(move || read_text(&path)).await??;
    import_watch_history(&text).await
}

/// Import titles from Trakt JSON, Veylo JSON, or IMDb CSV into the local library & Picks taste.
/// Returns how many changed something here.
pub async fn import_watch_history(raw: &str) -> Result<usize> {
    let parsed = parse_watch_history_import(raw);
    anyhow::ensure!(
        !parsed.is_empty(),
        tr!("No titles found. Paste a Trakt watched JSON, Veylo export JSON, or IMDb CSV.")
    );
    let items: Vec<Value> = parsed.iter().map(ImportedTitle::request).collect();
    let done = exec(json!({"op": "import_history", "addon_url": CINEMETA, "items": items}))
        .await
        .context(tr!(
            "Couldn't save the imported titles to your local library."
        ))?;
    let count = done["imported"].as_u64().unwrap_or(0) as usize;
    if count > 0 {
        resend_library().await;
    }
    Ok(count)
}

/// Change one or more settings; returns them as they are now. They count at once, and the file
/// follows behind: the interface, which calls this, never waits for a disk.
pub fn update_settings(change: impl FnOnce(&mut Settings)) -> Settings {
    let _guard = SETTINGS_LOCK.lock();
    let mut settings = current_settings();
    change(&mut settings);
    write_soon(settings_path(), settings_json(&settings).to_string());
    apply_settings(&settings);
    settings
}
/// (Under `SETTINGS_LOCK`.)
fn current_settings() -> Settings {
    let cached = SETTINGS_CACHE.lock().ok();
    let cached = cached.and_then(|g| g.as_deref().cloned());
    cached.unwrap_or_else(read_settings_file)
}

/// Like `update_settings`, but the file is written first: nothing changes when it cannot be (the
/// error carries the settings in force). Not for the interface's thread.
// A settings save is rare and the caller wants the settings back by value on failure too.
#[allow(clippy::result_large_err)]
pub fn try_update_settings(
    change: impl FnOnce(&mut Settings),
) -> std::result::Result<Settings, (Settings, std::io::Error)> {
    let _guard = SETTINGS_LOCK.lock();
    let current = current_settings();
    let mut settings = current.clone();
    change(&mut settings);
    match write_now(&settings_path(), &settings_json(&settings).to_string()) {
        Ok(()) => {
            apply_settings(&settings);
            Ok(settings)
        }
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

/// A title as JSON that `Media::from_json` reads back unchanged, without a series' episode list
/// (hundreds of entries nothing reads back from here).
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

/// Write a file now; what `write_soon` still holds for it is older.
fn write_now(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let _turn = WRITING.lock();
    if let Ok(mut held) = PENDING_WRITES.lock() {
        held.as_mut().and_then(|p| p.remove(path));
    }
    write_private_file(path, text.as_bytes())
}
/// Write what `write_soon` still holds, now: before a file is read back or the app exits.
pub fn flush_writes() {
    let _turn = WRITING.lock();
    let batch = PENDING_WRITES
        .lock()
        .ok()
        .and_then(|mut p| p.take())
        .unwrap_or_default();
    for (path, text) in batch {
        if let Err(e) = write_private_file(&path, text.as_bytes()) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            record_diag_line(&format!("{name} not saved: {:?}", e.kind()));
        }
    }
}

// ---------------------------------------------------------------- search history

/// App-private search history: recorded on submit or opening a result, never per keystroke.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct History {
    pub queries: Vec<String>,
    /// Those of `queries` that were asked of the vibe search, and are asked of it again.
    pub vibes: HashSet<String>,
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
    let words = |key: &str| {
        let list = v[key].as_array().cloned().unwrap_or_default();
        list.into_iter().filter_map(|q| q.as_str().map(str::to_owned))
    };
    History {
        queries: words("queries").collect(),
        vibes: words("vibes").collect(),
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
        json!({"queries":h.queries,"vibes":h.vibes,"items":items}).to_string(),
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

pub fn remember_query(h: &mut History, query: &str, vibe: bool) {
    h.queries = recent_queries(query, &h.queries);
    let query = query.trim();
    if vibe {
        h.vibes.insert(query.to_owned());
    } else {
        h.vibes.remove(query);
    }
    let kept = &h.queries;
    h.vibes.retain(|q| kept.contains(q));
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
                ..TrackPref::default()
            },
        );
        std::fs::write(&path, track_prefs_json(&map).to_string()).unwrap();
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
        // One there is no more reads as the default.
        assert_eq!(
            parse_settings(&json!({ "rust_hdr_tone_map": "passthrough" })).rust_hdr_tone_map,
            "spline"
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
            scenes: false,
            say_again: false,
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
            ("hable", "p3"),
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

    #[test]
    fn imports_keep_dates_episodes_and_quoted_titles() {
        assert_eq!(seconds_of("1970-01-02"), Some(86_400));
        assert_eq!(seconds_of("2024-02-29T01:02:03.000Z"), Some(1_709_168_523));
        assert_eq!((seconds_of("soon"), seconds_of("2024-13-01")), (None, None));
        for secs in [951_782_400, 1_735_603_200, 4_102_444_800] {
            let (y, m, d, _) = civil(secs);
            assert_eq!(seconds_of(&format!("{y:04}-{m:02}-{d:02}")), Some(secs));
        }
        // IMDb's own column order, a comma inside a title, and an episode's rating.
        let csv = "Const,Your Rating,Date Rated,Title,Original Title,URL,Title Type,IMDb Rating,Runtime (mins),Year,Genres\r\n\
            tt0060196,9,2023-05-01,\"The Good, the Bad and the Ugly\",\"Il buono, il brutto, il cattivo\",https://www.imdb.com/title/tt0060196,Movie,8.8,161,1966,Western\r\n\
            tt0959621,9,2023-05-02,Breaking Bad: Pilot,Pilot,https://www.imdb.com/title/tt0959621,TV Episode,9,58,2008,Drama\r\n";
        let c = parse_watch_history_import(csv);
        assert_eq!(c.len(), 1);
        assert_eq!(
            (c[0].name.as_str(), c[0].year.as_str(), c[0].at),
            (
                "The Good, the Bad and the Ugly",
                "1966",
                seconds_of("2023-05-01")
            )
        );
        // A plain list names nothing, so nothing is made up.
        let plain = parse_watch_history_import("tt0468569, one, two, three, four, Not A Title");
        assert_eq!((plain[0].name.as_str(), plain[0].watched), ("", true));
        // Trakt: one episode seen is one episode, not the series.
        let trakt = r#"[
            {"plays":2,"last_watched_at":"2024-01-02T00:00:00.000Z","show":{"title":"Severance","year":2022,"ids":{"imdb":"tt11280740"}},
             "seasons":[{"number":1,"episodes":[{"number":1,"plays":1,"last_watched_at":"2024-01-01T00:00:00.000Z"}]}]},
            {"watched_at":"2024-01-03T00:00:00.000Z","episode":{"season":1,"number":2},"show":{"title":"Severance","ids":{"imdb":"tt11280740"}}},
            {"listed_at":"2024-01-04T00:00:00.000Z","movie":{"title":"Dune","ids":{"imdb":"tt1160419"}}}
        ]"#;
        let t = parse_watch_history_import(trakt);
        assert_eq!(t.len(), 2);
        assert!(!t[0].watched && t[1].saved && !t[1].watched);
        let seen: Vec<(&str, Option<i64>)> =
            t[0].videos.iter().map(|v| (v.id.as_str(), v.at)).collect();
        assert_eq!(
            seen,
            [
                ("tt11280740:1:1", seconds_of("2024-01-01")),
                ("tt11280740:1:2", seconds_of("2024-01-03"))
            ]
        );
    }

    #[test]
    fn an_exported_history_comes_back_whole_in_an_empty_store() {
        let dir = std::env::temp_dir().join(format!("veylo-store-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let from = Core::open(dir.join("a")).unwrap();
            let to = Core::open(dir.join("b")).unwrap();
            for op in [
                json!({"op":"set_library","type":"movie","id":"tt1","addon_url":CINEMETA,"saved":true,"meta":{"name":"Saved","releaseInfo":"1999"}}),
                json!({"op":"feedback","type":"movie","id":"tt1","addon_url":CINEMETA,"value":-1}),
                json!({"op":"progress","type":"movie","id":"tt2","addon_url":CINEMETA,"position_ms":900_000,"duration_ms":6_000_000,"watched_add_ms":800_000,"meta":{"name":"Half seen"}}),
                json!({"op":"mark_videos","type":"series","id":"tt3","addon_url":CINEMETA,"video_ids":["tt3:1:1","tt3:1:2"],"watched":true,"meta":{"name":"By episode"}}),
                json!({"op":"progress","type":"series","id":"tt3","addon_url":CINEMETA,"video_id":"tt3:1:3","position_ms":60_000,"duration_ms":3_000_000}),
            ] {
                from.execute(op).await.unwrap();
            }
            let all = |core: Core| async move {
                let v = core
                    .execute(json!({"op":"sync_changes","since":0}))
                    .await
                    .unwrap();
                (
                    v["media"].as_array().unwrap().clone(),
                    v["playback"].as_array().unwrap().clone(),
                )
            };
            let (media, playback) = all(from.clone()).await;
            let text = export_json(&media, &playback, 5).to_string();
            assert!(!text.contains("strem.io"), "no add-on's link");
            let items: Vec<Value> = parse_watch_history_import(&text)
                .iter()
                .map(ImportedTitle::request)
                .collect();
            let done = to
                .execute(json!({"op":"import_history","addon_url":CINEMETA,"items":items}))
                .await
                .unwrap();
            assert_eq!(done["imported"], json!(3));
            let (media2, playback2) = all(to.clone()).await;
            assert_eq!(playback2, playback);
            assert_eq!(media2, media);
            for core in [&from, &to] {
                let seen = core
                    .execute(json!({"op":"watched_videos","type":"series","id":"tt3"}))
                    .await
                    .unwrap();
                assert_eq!(seen["video_ids"], json!(["tt3:1:1", "tt3:1:2"]));
            }
            // An export of an earlier version (no places, dates or episodes) still reads.
            let old = r#"{"veylo_export":1,"exported_at":1,"items":[{"id":"tt9","type":"movie","name":"Old","year":"2001","watched":true,"saved":false,"liked":1}]}"#;
            let items: Vec<Value> = parse_watch_history_import(old)
                .iter()
                .map(ImportedTitle::request)
                .collect();
            let done = to
                .execute(json!({"op":"import_history","addon_url":CINEMETA,"items":items}))
                .await
                .unwrap();
            assert_eq!(done["imported"], json!(1));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_list_of_films_to_watch_is_saved_and_not_watched() {
        let list = "Position,Const,Created,Modified,Description,Title,URL,Title Type,Year,Your Rating,Date Rated\n\
            1,tt0133093,2024-01-01,2024-01-01,,The Matrix,u,Movie,1999,,\n\
            2,tt0468569,2024-01-02,2024-01-02,,The Dark Knight,u,Movie,2008,9,2024-02-01\n";
        let t = parse_watch_history_import(list);
        assert_eq!((t[0].saved, t[0].watched), (true, false), "wanted");
        assert_eq!(t[0].at, seconds_of("2024-01-01"));
        assert_eq!((t[1].saved, t[1].watched), (false, true), "rated, so seen");
        let ratings = "Const,Your Rating,Date Rated,Title,Title Type\ntt0133093,8,2024-01-01,The Matrix,Movie\n";
        assert!(parse_watch_history_import(ratings)[0].watched);
        let owned = r#"[{"collected_at":"2024-01-01T00:00:00Z","movie":{"title":"Dune","ids":{"imdb":"tt1160419"}}}]"#;
        let t = parse_watch_history_import(owned);
        assert_eq!((t[0].saved, t[0].watched), (true, false), "in a collection");
    }

    #[test]
    fn two_files_pasted_together_are_read_and_half_a_file_is_refused() {
        let films = "[\n {\n \"last_watched_at\": \"2024-01-01T00:00:00Z\",\n \"movie\": {\"title\":\"Dune\",\"ids\":{\"imdb\":\"tt1160419\"}}\n }\n]";
        let shows = "[\n {\n \"last_watched_at\": \"2024-01-01T00:00:00Z\",\n \"show\": {\"title\":\"Severance\",\"ids\":{\n\"imdb\": \"tt11280740\"}}\n }\n]";
        let both = parse_watch_history_import(&format!("{films}\n{shows}"));
        let kinds: Vec<(&str, &str)> = both
            .iter()
            .map(|t| (t.kind.as_str(), t.id.as_str()))
            .collect();
        assert_eq!(kinds, [("movie", "tt1160419"), ("series", "tt11280740")]);
        let named = format!(r#"{{"movies":{films},"shows":{shows}}}"#);
        assert_eq!(parse_watch_history_import(&named).len(), 2);
        // Cut short by the clipboard: nothing, rather than series as films somebody watched.
        assert!(parse_watch_history_import(&shows[..shows.len() - 9]).is_empty());
        // A plain list of ids is still one.
        assert_eq!(parse_watch_history_import("tt1160419\ntt0133093").len(), 2);
    }

    #[test]
    fn settings_that_cannot_be_read_are_kept_aside_and_known_as_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let (settings, lost) = read_settings_from(dir.path());
        assert!(!lost && settings == Settings::default(), "none yet");
        std::fs::write(&path, r#"{"sub_scale": 1.4, "subtitle_language": "french""#).unwrap();
        let (settings, lost) = read_settings_from(dir.path());
        assert!(lost && settings == Settings::default());
        let kept = std::fs::read_to_string(dir.path().join("settings.json.unreadable")).unwrap();
        assert!(kept.contains("1.4"));
        std::fs::write(&path, r#"{"sub_scale": 1.4}"#).unwrap();
        assert_eq!(read_settings_from(dir.path()).0.sub_scale, 1.4);
    }

    #[test]
    fn the_subtitle_language_moves_into_the_settings_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("subtitle-language"), "italian\n").unwrap();
        let (mut settings, _) = read_settings_from(dir.path());
        assert_eq!(settings.subtitle_language.as_deref(), Some("italian"));
        // Put back on the audio's language, the old file has nothing to say any more.
        settings.subtitle_language = None;
        let text = settings_json(&settings).to_string();
        std::fs::write(dir.path().join("settings.json"), text).unwrap();
        assert_eq!(read_settings_from(dir.path()).0.subtitle_language, None);
        assert_eq!(spoken(&json!("klingon")), None);
    }

    #[test]
    fn the_oldest_choice_of_tracks_goes_when_there_are_too_many() {
        let pref = |at: i64| TrackPref {
            sub_off: true,
            at,
            ..TrackPref::default()
        };
        let mut map: HashMap<String, TrackPref> = (0..=TRACK_PREFS_MAX as i64)
            .map(|n| (format!("series|tt{n}|x"), pref(1000 - n)))
            .collect();
        drop_oldest_prefs(&mut map, None);
        assert_eq!(map.len(), TRACK_PREFS_MAX);
        assert!(!map.contains_key(&format!("series|tt{TRACK_PREFS_MAX}|x")));
        assert!(map.contains_key("series|tt0|x"));
    }

    #[test]
    fn a_report_holds_no_folder_key_or_title() {
        let clean = |line: &str| redact_diagnostic(line);
        let folders = [r"C:\Users\Mario Rossi".to_owned()];
        let line =
            r#"open C:\Users\Mario Rossi\AppData\x and path: "C:\\Users\\Mario Rossi\\AppData""#;
        let out = without_folders(line, &folders);
        assert!(!out.contains("Rossi"), "{out}");
        let out = clean(r#"path: "C:\\Users\\mrossi\\AppData\\Veylo""#);
        assert!(!out.contains("mrossi"), "{out}");
        for line in [
            "x|torbox=abcdef0123456789|y",
            "premiumize=abcdefgh12345678",
            "|debridlink%3Dqwerty12",
        ] {
            let out = clean(line);
            assert!(!out.contains("abcdef") && !out.contains("qwerty"), "{out}");
        }
        let panic = "byte index 5 is not a char boundary; it is inside 'é' (bytes 4..6) of `Amélie from Montmartre`";
        assert!(!clean(panic).contains("Montmartre"), "{}", clean(panic));
        let panic = "begin <= end (4 <= 2) when slicing `Some Film 2024`[...]";
        assert!(!clean(panic).contains("Some Film"), "{}", clean(panic));
    }
}
