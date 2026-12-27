//! Playback profile (`VEYLO_PROFILE`).
use super::*;

// One fixed line of numbers on stderr about every [`PROFILE_EVERY`] while
// playing. Counters run from the first picture handed to the UI. Nothing here
// exists without `VEYLO_PROFILE`. Never a URL, file name, header, error or
// other text: numbers and one fixed draw-path word.

/// How often the profile line is printed while playing.
pub(super) const PROFILE_EVERY: Duration = Duration::from_secs(2);
/// Upload timings kept for one line at most.
pub(super) const PROFILE_SAMPLES: usize = 4096;

/// Counters that are totals since the engine or session started.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Totals {
    pub(super) decoded: u64,
    pub(super) late: u64,
    pub(super) error: u64,
    pub(super) host: u64,
    pub(super) coalesced: u64,
    pub(super) uploaded: u64,
    pub(super) drawn: u64,
    pub(super) dmabuf_draws: u64,
    pub(super) cpu_draws: u64,
    pub(super) import_failures: u64,
    pub(super) rebuffers: u64,
    pub(super) underruns: u64,
}

impl Totals {
    pub(super) fn read(s: &EngineState, d: &PlaybackDiagnostics, c: PresenterCounters) -> Self {
        Self {
            decoded: s.decoded_frames,
            late: d.drops.late_sync,
            error: d.drops.decode_error,
            host: d.drops.host_overflow,
            coalesced: c.coalesced,
            uploaded: c.uploaded,
            drawn: c.drawn,
            dmabuf_draws: c.dmabuf_draws,
            cpu_draws: c.cpu_draws,
            import_failures: c.import_failures + c.unsupported,
            rebuffers: u64::from(d.rebuffer.count),
            underruns: d.audio.underruns,
        }
    }

    /// Growth since `base` (an engine restart never goes negative).
    pub(super) fn since(self, base: Self) -> Self {
        Self {
            decoded: self.decoded.saturating_sub(base.decoded),
            late: self.late.saturating_sub(base.late),
            error: self.error.saturating_sub(base.error),
            host: self.host.saturating_sub(base.host),
            coalesced: self.coalesced.saturating_sub(base.coalesced),
            uploaded: self.uploaded.saturating_sub(base.uploaded),
            drawn: self.drawn.saturating_sub(base.drawn),
            dmabuf_draws: self.dmabuf_draws.saturating_sub(base.dmabuf_draws),
            cpu_draws: self.cpu_draws.saturating_sub(base.cpu_draws),
            import_failures: self.import_failures.saturating_sub(base.import_failures),
            rebuffers: self.rebuffers.saturating_sub(base.rebuffers),
            underruns: self.underruns.saturating_sub(base.underruns),
        }
    }
}

/// One profile line's figures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ProfileSample {
    pub(super) time_ms: u64,
    pub(super) pos_secs: f64,
    pub(super) target_fps: f64,
    pub(super) hardware: bool,
    pub(super) counts: Totals,
    pub(super) upload_p50_us: u32,
    pub(super) upload_p95_us: u32,
    pub(super) av_offset_ms: f64,
    /// Direct output (Android): pictures released to the display and dropped as late in this
    /// session, and whether the picture leaves as HDR.
    pub(super) direct_shown: u64,
    pub(super) direct_late: u64,
    pub(super) hdr_out: bool,
    pub(super) path: &'static str,
}

#[derive(Default)]
pub(super) struct Profile {
    /// The first picture handed to the UI and the totals just before it.
    pub(super) start: Option<(Instant, Totals)>,
    pub(super) last_line: Option<Instant>,
    /// Import / upload times (µs) of new pictures since the last line.
    pub(super) upload_us: Vec<u32>,
    /// The presenter's upload count at the last sample.
    pub(super) last_uploaded: u64,
}

impl Profile {
    /// Called at the first picture; only the first call sets the start.
    pub(super) fn begin(&mut self, handle: &PlayerHandle, s: &EngineState) {
        if self.start.is_none() {
            let d = handle.diagnostics();
            self.start = Some((
                Instant::now(),
                Totals::read(s, &d, PresenterCounters::default()),
            ));
            self.upload_us.reserve(256);
        }
    }

    /// Records the last draw's import + upload time when a new picture went up.
    pub(super) fn sample(&mut self, presenter: &VideoPresenter, uploaded: u64) {
        if uploaded == self.last_uploaded {
            return;
        }
        self.last_uploaded = uploaded;
        let d = presenter.draw_info();
        let ms = d.import_ms + d.upload_ms;
        if self.upload_us.len() < PROFILE_SAMPLES && ms.is_finite() && ms >= 0. {
            self.upload_us
                .push((ms * 1000.).round().min(u32::MAX as f32) as u32);
        }
    }

    /// The line due now, if one is (call only while playing).
    pub(super) fn tick(
        &mut self,
        handle: &PlayerHandle,
        s: &EngineState,
        presenter: &VideoPresenter,
        output: Option<playback::VideoOutput>,
    ) -> Option<String> {
        let (start, base) = self.start?;
        let now = Instant::now();
        let since = self.last_line.unwrap_or(start);
        if now.saturating_duration_since(since) < PROFILE_EVERY {
            return None;
        }
        self.last_line = Some(now);
        let d = handle.diagnostics();
        let c = presenter.counters();
        self.upload_us.sort_unstable();
        let sample = ProfileSample {
            time_ms: u64::try_from(now.saturating_duration_since(start).as_millis())
                .unwrap_or(u64::MAX),
            pos_secs: s.position_secs,
            target_fps: target_fps(s.video_fps, d.content_frame_ms),
            hardware: d.decoder.hw_active,
            counts: Totals::read(s, &d, c).since(base),
            upload_p50_us: percentile(&self.upload_us, 0.50),
            upload_p95_us: percentile(&self.upload_us, 0.95),
            av_offset_ms: s.audio_sync_offset_ms,
            direct_shown: output.map_or(0, |o| o.rendered),
            direct_late: output.map_or(0, |o| o.late),
            hdr_out: output.is_some_and(|o| o.hdr),
            path: if output.is_some_and(|o| o.direct) {
                // The decoder renders into the display's layer: nothing is drawn here.
                "direct"
            } else {
                draw_path_word(
                    presenter.draw_info().path,
                    presenter.has_gl_renderer(),
                    c.cpu_draws,
                )
            },
        };
        self.upload_us.clear();
        Some(profile_line(&sample))
    }
}

/// The profile line's draw-path word: `dmabuf`, `layer` (macOS: the decoder's pixel buffer on
/// the system video layer), `layer_copied` (a CPU picture copied into one), `cpu`,
/// `cpu_fallback` (the RGBA texture without the GL presenter) or `none`.
pub(super) fn draw_path_word(path: DrawPath, gl_renderer: bool, cpu_draws: u64) -> &'static str {
    match path {
        #[cfg(windows)]
        DrawPath::DmaBuf(veylo_player::render::DmaBufImportPath::D3d11Texture) => "d3d11_texture",
        #[cfg(windows)]
        DrawPath::DmaBuf(veylo_player::render::DmaBufImportPath::D3d11GpuCopy) => "d3d11_gpu_copy",
        DrawPath::DmaBuf(_) => "dmabuf",
        DrawPath::MetalTexture => "texture",
        DrawPath::SystemLayer { zero_copy: true } => "layer",
        DrawPath::SystemLayer { zero_copy: false } => "layer_copied",
        DrawPath::CpuUpload => "cpu",
        DrawPath::None if !gl_renderer && cpu_draws > 0 => "cpu_fallback",
        DrawPath::None => "none",
    }
}

/// The container's frame rate, else the one the packet durations give.
pub(super) fn target_fps(video_fps: f64, content_frame_ms: f32) -> f64 {
    if video_fps.is_finite() && video_fps > 0. {
        video_fps
    } else if content_frame_ms.is_finite() && content_frame_ms > 0. {
        1000. / f64::from(content_frame_ms)
    } else {
        0.
    }
}

/// Nearest-rank percentile of sorted samples, 0 when there are none.
pub(super) fn percentile(sorted: &[u32], q: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q.clamp(0., 1.) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// A finite number with `places` decimals (anything else prints as 0).
pub(super) fn fixed(v: f64, places: usize) -> String {
    format!("{:.*}", places, if v.is_finite() { v } else { 0. })
}

/// The profile line: a fixed prefix and fixed `key=number` fields only.
pub(super) fn profile_line(p: &ProfileSample) -> String {
    let c = &p.counts;
    format!(
        "Veylo playback time_ms={} pos_s={} target_fps={} hw={} decoded={} \
         drop_late={} drop_error={} drop_host={} coalesced={} uploaded={} drawn={} \
         dmabuf_draws={} cpu_draws={} import_failures={} \
         upload_p50_us={} upload_p95_us={} rebuffers={} audio_underruns={} av_offset_ms={} \
         direct_shown={} direct_late={} hdr_out={} path={}",
        p.time_ms,
        fixed(p.pos_secs, 3),
        fixed(p.target_fps, 3),
        u8::from(p.hardware),
        c.decoded,
        c.late,
        c.error,
        c.host,
        c.coalesced,
        c.uploaded,
        c.drawn,
        c.dmabuf_draws,
        c.cpu_draws,
        c.import_failures,
        p.upload_p50_us,
        p.upload_p95_us,
        c.rebuffers,
        c.underruns,
        fixed(p.av_offset_ms, 1),
        p.direct_shown,
        p.direct_late,
        u8::from(p.hdr_out),
        p.path,
    )
}
