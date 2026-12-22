//! Playback integration for the native player: what an open asks the engine for, the session
//! lifecycle helpers (superseded opens, deferred memory trims, zero-copy frame release, temporary
//! subtitle files), subtitle fetching, the stats overlay text, error classification for source
//! fallback, and small extras (prewarming the next stream, listing audio outputs).
//!
//! Ported from the Flutter bridge's `rust_player.rs`, without its JSON layer: everything here is
//! typed. Nothing in this module logs or returns a stream URL, header, token or key.

pub mod config;
pub mod extras;
pub mod fallback;
pub mod lifecycle;
pub mod stats;
pub mod subtitle_fetch;

pub use config::{build_engine_config, PlaybackConfig, DISK_CACHE_BYTES, PARALLEL_CONNECTIONS};
pub use extras::{list_audio_devices, prewarm_blocking, prewarm_next, PREWARM_BYTES};
pub use fallback::{
    classify_error, classify_player_error, redact_message, should_try_next_source, ErrorKind,
};
pub use lifecycle::{
    frame_kind, retain_after_present, DeferredTrim, FrameKind, OpenTicket, StillWatch,
    TempSubCleanup, TEARDOWN_TRIM_DELAY,
};
pub use stats::{format_stats_lines, HostCounters, PlaybackStats, VideoOutput};
pub use subtitle_fetch::{
    fetch_subtitle, subtitle_ext, subtitle_ext_from_name, subtitle_temp_dir, LocalSubtitle,
    MAX_SUBTITLE_BYTES,
};
