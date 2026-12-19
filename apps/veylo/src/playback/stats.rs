//! The player's stats overlay: engine diagnostics, the published state, the last draw and the
//! host's own frame counters, as typed figures and as English lines. Numbers and fixed names
//! only: never a link, host, header, path or title.

use veylo_player::diag::PlaybackDiagnostics;
use veylo_player::engine::EngineState;
use veylo_player::render::{DmaBufImportPath, DrawInfo, DrawPath};
use veylo_player::TransferFunction;

/// Frame counters the host keeps itself (the engine's `decoded_frames` counts engine-side).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HostCounters {
    /// Frames received from the engine.
    pub decoded: u64,
    /// Frames whose pixels were uploaded (CPU path) or imported (DMA-BUF).
    pub uploaded: u64,
    /// Frames presented.
    pub drawn: u64,
    /// Frames replaced by a newer one before they were drawn.
    pub coalesced: u64,
    /// Peak brightness measured in the picture (HDR), if measured.
    pub dynamic_peak_nits: Option<f32>,
    /// Which output shows the picture, where the platform has more than one (Android).
    pub video_output: Option<VideoOutput>,
}

/// The video output of a stream: the GPU renderer, or the decoder straight into a display layer
/// under the interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoOutput {
    /// The decoder renders into the display's own layer (no copy, no draw).
    pub direct: bool,
    /// The picture reaches the display as HDR (not tone-mapped).
    pub hdr: bool,
    /// What reaches the display, in words: "Dolby Vision", "HDR10", "HDR10+", "HLG", "SDR",
    /// or "SDR tone-mapped" (HDR made SDR by the GPU renderer).
    pub signal: &'static str,
    /// Why this output (fixed words from the player's policy), e.g. why direct was declined.
    pub reason: &'static str,
    /// Direct output: pictures released to the display in this session, and dropped as late.
    pub rendered: u64,
    pub late: u64,
}

/// Every figure of the overlay, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackStats {
    pub width: u32,
    pub height: u32,
    pub codec: String,
    pub bit_depth: u8,
    pub transfer: &'static str,
    pub hw_decoder: bool,
    /// The decoder's name as the engine reports it (`vaapi`, `mediacodec`, `software`, ...).
    pub decoder_name: String,
    /// `DMA-BUF (...)`, `CPU upload` or `none`.
    pub draw_path: String,
    pub import_ms: f32,
    pub upload_ms: f32,
    pub gpu_ms: Option<f32>,
    pub decode_ms_p50: f32,
    pub decode_ms_p95: f32,
    pub av_sync_offset_ms: f64,
    pub rebuffer_count: u32,
    pub rebuffer_total_ms: u64,
    pub audio_buffered_ms: f32,
    pub audio_underruns: u64,
    pub buffered_ahead_secs: f64,
    /// `None` for local sources.
    pub http_mbit_s: Option<f64>,
    pub read_stalls: u64,
    pub decoded: u64,
    pub dropped_late: u64,
    pub uploaded: u64,
    pub drawn: u64,
    pub coalesced: u64,
    pub dynamic_peak_nits: Option<f32>,
}

impl PlaybackStats {
    pub fn collect(
        diag: &PlaybackDiagnostics,
        state: &EngineState,
        draw: Option<DrawInfo>,
        host: HostCounters,
    ) -> Self {
        let draw = draw.unwrap_or_default();
        // The source's own colour description when the engine has read it, else the state's.
        let transfer = if diag.source.bit_depth > 0 {
            diag.source.transfer
        } else {
            state.transfer
        };
        let decoder_name = match state.hwdec.trim() {
            "" if diag.decoder.hw_active => "hardware".to_owned(),
            "" => "software".to_owned(),
            name => name.to_owned(),
        };
        Self {
            width: state.width,
            height: state.height,
            codec: if state.codec.trim().is_empty() {
                "unknown".into()
            } else {
                state.codec.clone()
            },
            bit_depth: diag.source.bit_depth,
            transfer: transfer_name(transfer),
            hw_decoder: diag.decoder.hw_active,
            decoder_name,
            draw_path: draw_path_name(draw.path),
            import_ms: draw.import_ms,
            upload_ms: draw.upload_ms,
            gpu_ms: draw.gpu_ms,
            decode_ms_p50: diag.decode_ms.p50,
            decode_ms_p95: diag.decode_ms.p95,
            av_sync_offset_ms: state.audio_sync_offset_ms,
            rebuffer_count: diag.rebuffer.count,
            rebuffer_total_ms: diag.rebuffer.total_ms,
            audio_buffered_ms: diag.audio.buffered_ms,
            audio_underruns: diag.audio.underruns,
            buffered_ahead_secs: state.buffered_ahead_secs,
            http_mbit_s: state
                .http_stats
                .map(|h| h.throughput_bps as f64 * 8.0 / 1_000_000.0),
            read_stalls: state.http_stats.map_or(0, |h| h.read_stalls),
            decoded: host.decoded,
            dropped_late: diag.drops.late_sync,
            uploaded: host.uploaded,
            drawn: host.drawn,
            coalesced: host.coalesced,
            dynamic_peak_nits: host.dynamic_peak_nits.filter(|n| n.is_finite() && *n > 0.0),
        }
    }

    /// The overlay's lines, in English.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(12);
        let depth = if self.bit_depth > 0 {
            format!(" {}-bit", self.bit_depth)
        } else {
            String::new()
        };
        out.push(format!(
            "Picture: {}x{} {}{depth} {}",
            self.width, self.height, self.codec, self.transfer
        ));
        out.push(format!(
            "Decoder: {} ({})",
            if self.hw_decoder {
                "hardware"
            } else {
                "software"
            },
            self.decoder_name,
        ));
        let gpu = self
            .gpu_ms
            .filter(|g| g.is_finite())
            .map_or_else(|| "n/a".to_owned(), |g| format!("{g:.2} ms"));
        out.push(format!(
            "Draw: {}  import {:.2} ms  upload {:.2} ms  GPU {gpu}",
            self.draw_path, self.import_ms, self.upload_ms,
        ));
        out.push(format!(
            "Decode: p50 {:.2} ms  p95 {:.2} ms",
            self.decode_ms_p50, self.decode_ms_p95
        ));
        out.push(format!("A/V sync: {:+.1} ms", self.av_sync_offset_ms));
        out.push(format!(
            "Rebuffers: {} ({} ms total)",
            self.rebuffer_count, self.rebuffer_total_ms
        ));
        out.push(format!(
            "Audio: {:.0} ms buffered  {} underruns",
            self.audio_buffered_ms, self.audio_underruns
        ));
        out.push(format!("Buffered ahead: {:.1} s", self.buffered_ahead_secs));
        if let Some(mbit) = self.http_mbit_s {
            out.push(format!(
                "Network: {mbit:.1} Mbit/s  {} read stalls",
                self.read_stalls
            ));
        }
        out.push(format!(
            "Frames: decoded {}  dropped late {}  uploaded {}  drawn {}  coalesced {}",
            self.decoded, self.dropped_late, self.uploaded, self.drawn, self.coalesced,
        ));
        if let Some(nits) = self.dynamic_peak_nits {
            out.push(format!("Measured peak: {nits:.0} nits"));
        }
        out
    }
}

/// The stats overlay's lines for the current figures.
pub fn format_stats_lines(
    diag: &PlaybackDiagnostics,
    state: &EngineState,
    draw: Option<DrawInfo>,
    host: HostCounters,
) -> Vec<String> {
    PlaybackStats::collect(diag, state, draw, host).lines()
}

fn transfer_name(t: TransferFunction) -> &'static str {
    match t {
        TransferFunction::Sdr => "SDR",
        TransferFunction::Pq => "HDR10 (PQ)",
        TransferFunction::Hlg => "HLG",
    }
}

fn draw_path_name(p: DrawPath) -> String {
    match p {
        DrawPath::None => "none".into(),
        DrawPath::CpuUpload => "CPU upload".into(),
        #[cfg(windows)]
        DrawPath::DmaBuf(DmaBufImportPath::D3d11Texture) => "Direct3D 11 decoder texture".into(),
        #[cfg(windows)]
        DrawPath::DmaBuf(DmaBufImportPath::D3d11GpuCopy) => {
            "Direct3D 11 GPU copy of the decoder texture".into()
        }
        DrawPath::SystemLayer { zero_copy: true } => "system video layer (zero-copy)".into(),
        DrawPath::SystemLayer { zero_copy: false } => "system video layer (copied)".into(),
        DrawPath::DmaBuf(path) => format!(
            "DMA-BUF ({})",
            match path {
                DmaBufImportPath::TwoPlaneTexture2D => "two-plane texture",
                DmaBufImportPath::ExternalOes => "external OES",
                DmaBufImportPath::HardwareBufferYuv => "HardwareBuffer YUV",
                DmaBufImportPath::HardwareBufferExternal => "HardwareBuffer external",
                #[cfg(windows)]
                DmaBufImportPath::D3d11Texture | DmaBufImportPath::D3d11GpuCopy => "Direct3D 11",
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_player::diag::{
        AudioDiag, DecoderDiag, DropCounters, RebufferStats, SourceColor, WindowStats,
    };
    use veylo_player::io::HttpStats;

    fn playing() -> (PlaybackDiagnostics, EngineState) {
        let diag = PlaybackDiagnostics {
            source: SourceColor {
                bit_depth: 10,
                transfer: TransferFunction::Pq,
                ..SourceColor::default()
            },
            decoder: DecoderDiag {
                hw_active: true,
                ..DecoderDiag::default()
            },
            decode_ms: WindowStats {
                p50: 1.25,
                p95: 3.5,
                ..WindowStats::default()
            },
            rebuffer: RebufferStats {
                count: 2,
                total_ms: 1800,
                ..RebufferStats::default()
            },
            audio: AudioDiag {
                buffered_ms: 180.4,
                underruns: 1,
                ..AudioDiag::default()
            },
            drops: DropCounters {
                late_sync: 7,
                ..DropCounters::default()
            },
            ..PlaybackDiagnostics::default()
        };
        let state = EngineState {
            width: 3840,
            height: 2160,
            codec: "hevc".into(),
            hwdec: "vaapi".into(),
            audio_sync_offset_ms: -12.34,
            buffered_ahead_secs: 31.25,
            http_stats: Some(HttpStats {
                throughput_bps: 5_000_000,
                read_stalls: 3,
                ..HttpStats::default()
            }),
            ..EngineState::default()
        };
        (diag, state)
    }

    #[test]
    fn collects_every_figure() {
        let (diag, state) = playing();
        let draw = DrawInfo {
            path: DrawPath::DmaBuf(DmaBufImportPath::TwoPlaneTexture2D),
            import_ms: 0.4,
            gpu_ms: Some(1.1),
            ..DrawInfo::default()
        };
        let host = HostCounters {
            decoded: 100,
            uploaded: 98,
            drawn: 97,
            coalesced: 1,
            dynamic_peak_nits: Some(812.0),
            video_output: None,
        };
        let s = PlaybackStats::collect(&diag, &state, Some(draw), host);
        assert_eq!((s.width, s.height), (3840, 2160));
        assert_eq!(s.codec, "hevc");
        assert_eq!(s.bit_depth, 10);
        assert_eq!(s.transfer, "HDR10 (PQ)");
        assert!(s.hw_decoder);
        assert_eq!(s.decoder_name, "vaapi");
        assert_eq!(s.draw_path, "DMA-BUF (two-plane texture)");
        assert_eq!(s.http_mbit_s, Some(40.0));
        assert_eq!(s.read_stalls, 3);
        assert_eq!(
            (s.decoded, s.dropped_late, s.uploaded, s.drawn, s.coalesced),
            (100, 7, 98, 97, 1)
        );
        assert_eq!(s.dynamic_peak_nits, Some(812.0));
    }

    #[test]
    fn formats_lines() {
        let (diag, state) = playing();
        let host = HostCounters {
            decoded: 10,
            uploaded: 9,
            drawn: 8,
            coalesced: 1,
            dynamic_peak_nits: None,
            video_output: None,
        };
        let draw = DrawInfo {
            path: DrawPath::CpuUpload,
            upload_ms: 2.0,
            ..DrawInfo::default()
        };
        let lines = format_stats_lines(&diag, &state, Some(draw), host);
        let all = lines.join("\n");
        assert!(
            lines.contains(&"Picture: 3840x2160 hevc 10-bit HDR10 (PQ)".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(&"Decoder: hardware (vaapi)".to_string()),
            "{all}"
        );
        assert!(
            lines
                .contains(&"Draw: CPU upload  import 0.00 ms  upload 2.00 ms  GPU n/a".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(&"Decode: p50 1.25 ms  p95 3.50 ms".to_string()),
            "{all}"
        );
        assert!(lines.contains(&"A/V sync: -12.3 ms".to_string()), "{all}");
        assert!(
            lines.contains(&"Rebuffers: 2 (1800 ms total)".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(&"Audio: 180 ms buffered  1 underruns".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(&"Buffered ahead: 31.2 s".to_string())
                || lines.contains(&"Buffered ahead: 31.3 s".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(&"Network: 40.0 Mbit/s  3 read stalls".to_string()),
            "{all}"
        );
        assert!(
            lines.contains(
                &"Frames: decoded 10  dropped late 7  uploaded 9  drawn 8  coalesced 1".to_string()
            ),
            "{all}"
        );
        assert!(!all.contains("Measured peak"));
    }

    #[test]
    fn idle_session_formats_without_panicking() {
        let lines = format_stats_lines(
            &PlaybackDiagnostics::default(),
            &EngineState::default(),
            None,
            HostCounters {
                dynamic_peak_nits: Some(f32::NAN),
                ..HostCounters::default()
            },
        );
        let all = lines.join("\n");
        assert!(all.contains("Picture: 0x0 unknown SDR"), "{all}");
        assert!(all.contains("Decoder: software (software)"), "{all}");
        assert!(all.contains("Draw: none"), "{all}");
        // Local source: no network line; NaN peak: no peak line.
        assert!(
            !all.contains("Network:") && !all.contains("Measured peak"),
            "{all}"
        );
    }

    #[test]
    fn names_every_draw_path() {
        assert_eq!(draw_path_name(DrawPath::None), "none");
        assert_eq!(draw_path_name(DrawPath::CpuUpload), "CPU upload");
        for p in [
            DmaBufImportPath::TwoPlaneTexture2D,
            DmaBufImportPath::ExternalOes,
            DmaBufImportPath::HardwareBufferYuv,
            DmaBufImportPath::HardwareBufferExternal,
        ] {
            assert!(draw_path_name(DrawPath::DmaBuf(p)).starts_with("DMA-BUF ("));
        }
        assert_eq!(
            draw_path_name(DrawPath::SystemLayer { zero_copy: true }),
            "system video layer (zero-copy)"
        );
        assert_eq!(
            draw_path_name(DrawPath::SystemLayer { zero_copy: false }),
            "system video layer (copied)"
        );
        assert_eq!(transfer_name(TransferFunction::Hlg), "HLG");
    }
}
