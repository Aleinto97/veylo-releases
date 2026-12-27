//! Interactive, expandable "Stats for nerds" playback diagnostics HUD (parity with
//! Flutter's `RustStatsHud`).
//!
//! Compact mode shows a single clickable glass strip with quality badge, FPS, drops,
//! buffer, HW/SW chip and colour summary. Expanding (`Shift+I` or clicking the bar)
//! opens four tabs (`Timing`, `Drops`, `Buffers`, `Pipeline`) with live sparklines,
//! queue meters, and a redacted `Copy Report` button.
//!
//! Security: never carries URLs, host names, headers, tokens, file paths, or titles.

use crate::{
    glass::{divider, edge, sheen, strong, white, AMBER, GREY as DUST, WHITE as PEARL},
    icons,
    lang::say,
    playback::HostCounters,
    presenter::VideoPresenter,
};
use egui::{self, Align2, Color32 as C};
use std::time::{Duration, Instant};
use veylo_player::{
    audio::AudioDspSettings,
    diag::{FallbackReason, PlaybackDiagnostics, RebufferCause, WindowStats},
    engine::EngineState,
    render::{
        DmaBufImportPath, DrawInfo, DrawPath, HdrToneMapMode, OutputGamut, VideoRenderSettings,
    },
    AudioCodec, ColorSpace, SubtitleCodec, TransferFunction,
};

const HW_GREEN: C = C::from_rgb(0x34, 0xD3, 0x99);
const ORANGE_RED: C = C::from_rgb(0xFF, 0x7A, 0x45);
const RED: C = C::from_rgb(0xFF, 0x5A, 0x5F);
const DECODE_BLUE: C = C::from_rgb(0x7A, 0xB8, 0xFF);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatsTab {
    #[default]
    Timing,
    Drops,
    Buffers,
    Pipeline,
}

impl StatsTab {
    const ALL: [Self; 4] = [Self::Timing, Self::Drops, Self::Buffers, Self::Pipeline];

    fn label(self) -> &'static str {
        match self {
            Self::Timing => word!("Timing##stats"),
            Self::Drops => word!("Drops"),
            Self::Buffers => word!("Buffers"),
            Self::Pipeline => word!("Pipeline"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityLevel {
    Smooth,
    MinorJudder,
    Dropping,
    Stalled,
}

impl QualityLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Smooth => "Smooth",
            Self::MinorJudder => "Judder",
            Self::Dropping => "Dropping",
            Self::Stalled => "Stalled",
        }
    }

    fn color(self) -> C {
        match self {
            Self::Smooth => HW_GREEN,
            Self::MinorJudder => AMBER,
            Self::Dropping => ORANGE_RED,
            Self::Stalled => RED,
        }
    }
}

/// Interactive state for the player's diagnostics HUD.
#[derive(Debug, Default)]
pub struct StatsHud {
    pub visible: bool,
    pub expanded: bool,
    pub tab: StatsTab,
    copy_status: Option<(&'static str, Instant)>,
}

impl StatsHud {
    /// Toggle visibility (`I`).
    pub fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    /// Expand or compact (`Shift+I`). If hidden, reveals it expanded.
    pub fn toggle_expanded(&mut self) {
        if !self.visible {
            self.visible = true;
            self.expanded = true;
        } else {
            self.expanded = !self.expanded;
        }
    }

    /// Open directly in expanded diagnostic mode (from Details sheet).
    pub fn open_expanded(&mut self) {
        self.visible = true;
        self.expanded = true;
    }

    /// Whether the HUD still has a timed feedback chip to clear.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.copy_status.map(|(_, at)| at)
    }

    /// Draw the interactive HUD anchored at `at`, within `max_w` × `max_h`.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        at: egui::Pos2,
        max_w: f32,
        max_h: f32,
        u: f32,
        diag: &PlaybackDiagnostics,
        state: &EngineState,
        presenter: &VideoPresenter,
        host: HostCounters,
    ) {
        if !self.visible {
            return;
        }
        let now = Instant::now();
        self.copy_status = self.copy_status.filter(|(_, until)| now < *until);

        let mut draw = presenter.draw_info();
        if !presenter.has_gl_renderer() && presenter.counters().cpu_draws > 0 {
            draw.path = DrawPath::CpuUpload;
        }
        let mut render = presenter.settings();
        // A direct HDR picture (Android layer) or an HDR swap chain / EDR layer (Windows, macOS)
        // is not tone-mapped: the stream's signal goes to the display.
        if host.video_output.is_some_and(|o| o.hdr) || presenter.hdr_output_active() {
            render.hdr_tone_map = HdrToneMapMode::Passthrough;
        }
        // Windows: how the picture reaches the screen and why not a better way.
        #[cfg(windows)]
        let video_path = Some(presenter.video_path(state.transfer));
        #[cfg(not(windows))]
        let video_path: Option<(String, String)> = None;
        let quality = classify_quality(diag, state);

        let target_w = if self.expanded { 440. * u } else { 390. * u };
        let card_w = target_w.min(max_w.max(240.));
        let area_id = egui::Id::unique("veylo-stats-hud");
        let dense = crate::glass::sheet(0).fill;
        let radius = 14. * u;
        let body_max = (max_h - 116. * u).clamp(160., 420. * u);

        egui::Area::new(area_id)
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .show(ui.ctx(), |ui| {
                let frame = egui::Frame::new()
                    .fill(dense)
                    .corner_radius(radius)
                    .inner_margin(egui::Margin {
                        left: (10. * u).round() as i8,
                        right: (10. * u).round() as i8,
                        top: (8. * u).round() as i8,
                        bottom: (if self.expanded { 10. } else { 8. } * u).round() as i8,
                    })
                    .show(ui, |ui| {
                        ui.set_width(card_w - 20. * u);
                        ui.spacing_mut().item_spacing = egui::vec2(6. * u, 6. * u);

                        self.show_compact_bar(ui, u, diag, state, &render, quality);

                        if self.expanded {
                            self.show_tab_bar(ui, u);
                            ui.painter().hline(
                                ui.available_rect_before_wrap().x_range(),
                                ui.cursor().top(),
                                egui::Stroke::new(1.0_f32, divider()),
                            );
                            ui.add_space(2. * u);
                            egui::ScrollArea::vertical()
                                .id_salt(area_id.with("scroll"))
                                .max_height(body_max)
                                .show(ui, |ui| {
                                    ui.set_width(card_w - 22. * u);
                                    match self.tab {
                                        StatsTab::Timing => {
                                            show_timing_tab(ui, u, diag, &draw);
                                        }
                                        StatsTab::Drops => {
                                            show_drops_tab(ui, u, diag, state, host);
                                        }
                                        StatsTab::Buffers => {
                                            show_buffers_tab(ui, u, diag, state);
                                        }
                                        StatsTab::Pipeline => {
                                            show_pipeline_tab(
                                                ui,
                                                u,
                                                diag,
                                                state,
                                                &draw,
                                                &render,
                                                host,
                                                video_path.as_ref(),
                                            );
                                        }
                                    }
                                });
                            ui.add_space(2. * u);
                            self.show_footer(ui, u, diag, state, &draw, &render, host, quality);
                        }
                    });
                crate::glass::rim(
                    ui.painter(),
                    frame.response.rect,
                    radius,
                    edge(),
                    sheen(),
                    1.,
                );
            });
    }

    fn show_compact_bar(
        &mut self,
        ui: &mut egui::Ui,
        u: f32,
        diag: &PlaybackDiagnostics,
        state: &EngineState,
        render: &VideoRenderSettings,
        quality: QualityLevel,
    ) {
        let drops = drop_total(diag, state);
        // (`hwdec` is the decoder's name, whatever decoder that is.)
        let hw = diag.decoder.hw_active;
        let fell_back = diag.decoder.fallback_reason != FallbackReason::None;
        let fps = fps_label(state, diag);
        let color_txt = color_summary(state, diag, render);

        let mut toggle = false;
        let mut close = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6. * u, 4. * u);
            let avail_w = (ui.available_width() - 44. * u).max(120.);
            let bar_resp = ui
                .allocate_ui_with_layout(
                    egui::vec2(avail_w, 22. * u),
                    egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                    |ui| {
                        quality_badge(ui, u, quality);
                        metric_text(ui, u, &fps, PEARL);
                        metric_text(
                            ui,
                            u,
                            &tr!("Drops {drops}"),
                            if drops > 0 { AMBER } else { PEARL },
                        );
                        metric_text(ui, u, &tr!("Buf {:.1}s", state.buffered_ahead_secs), PEARL);
                        let hw_col = if fell_back {
                            AMBER
                        } else if hw {
                            HW_GREEN
                        } else {
                            DUST
                        };
                        small_chip(ui, u, if hw { "HW" } else { "SW" }, hw_col);
                        metric_text(ui, u, &color_txt, PEARL);
                    },
                )
                .response
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if bar_resp.clicked() {
                toggle = true;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Close button
                let (cr, cresp) =
                    ui.allocate_exact_size(egui::Vec2::splat(20. * u), egui::Sense::click());
                let cresp = cresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if cresp.hovered() {
                    ui.painter()
                        .circle_filled(cr.center(), cr.width() * 0.5, white(0.10));
                }
                icons::paint(
                    ui.painter(),
                    egui::Rect::from_center_size(cr.center(), egui::Vec2::splat(13. * u)),
                    &icons::CLOSE,
                    if cresp.hovered() { PEARL } else { DUST },
                    false,
                );
                if cresp.clicked() {
                    close = true;
                }

                // Expand / compact chevron
                let (er, eresp) =
                    ui.allocate_exact_size(egui::Vec2::splat(20. * u), egui::Sense::click());
                let eresp = eresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                if eresp.hovered() {
                    ui.painter()
                        .circle_filled(er.center(), er.width() * 0.5, white(0.10));
                }
                paint_chevron(
                    ui.painter(),
                    er.center(),
                    4.5 * u,
                    self.expanded,
                    if eresp.hovered() { PEARL } else { DUST },
                );
                if eresp.clicked() {
                    toggle = true;
                }
            });
        });

        if close {
            self.visible = false;
        } else if toggle {
            self.expanded = !self.expanded;
        }
    }

    fn show_tab_bar(&mut self, ui: &mut egui::Ui, u: f32) {
        let total = ui.available_width();
        let gap = 4. * u;
        let btn_w = ((total - gap * 3.) / 4.).max(48.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(gap, 0.);
            for tab in StatsTab::ALL {
                let active = self.tab == tab;
                let (r, resp) =
                    ui.allocate_exact_size(egui::vec2(btn_w, 24. * u), egui::Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let fill = if active {
                    AMBER.gamma_multiply(0.18)
                } else if resp.hovered() {
                    white(0.08)
                } else {
                    white(0.04)
                };
                ui.painter().rect_filled(r, 8. * u, fill);
                let col = if active { AMBER } else { DUST };
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    say(tab.label()),
                    if active {
                        strong(11. * u)
                    } else {
                        egui::FontId::proportional(11. * u)
                    },
                    col,
                );
                if resp.clicked() {
                    self.tab = tab;
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn show_footer(
        &mut self,
        ui: &mut egui::Ui,
        u: f32,
        diag: &PlaybackDiagnostics,
        state: &EngineState,
        draw: &DrawInfo,
        render: &VideoRenderSettings,
        host: HostCounters,
        quality: QualityLevel,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6. * u, 4. * u);
            if hud_pill(ui, u, "Compact", None).clicked() {
                self.expanded = false;
            }
            if hud_pill(ui, u, "Copy Report", Some(&icons::COPY)).clicked() {
                let report = build_redacted_report(diag, state, draw, render, host, quality);
                let ok = copy_to_clipboard(ui.ctx(), &report);
                self.copy_status = Some((
                    if ok { "Copied" } else { "Copy failed" },
                    Instant::now() + Duration::from_secs(2),
                ));
            }
            if let Some((status, _)) = self.copy_status {
                let col = if status == "Copied" { HW_GREEN } else { AMBER };
                small_chip(ui, u, status, col);
            }
        });
    }
}

// ------------------------------------------------------------------ tabs

fn show_timing_tab(ui: &mut egui::Ui, u: f32, diag: &PlaybackDiagnostics, draw: &DrawInfo) {
    let budget = diag.content_frame_ms;

    // Frame deliver interval sparkline
    chart_header(
        ui,
        u,
        "Frame interval",
        &[
            (HW_GREEN, "interval".to_owned()),
            if budget > 0. {
                (AMBER, format!("budget {}", ms_val(budget)))
            } else {
                (C::TRANSPARENT, String::new())
            },
        ],
    );
    let (deliver_vals, deliver_len, _) = diag.spark_deliver.tail();
    sparkline(
        ui,
        u,
        &deliver_vals[..usize::from(deliver_len)],
        HW_GREEN,
        (budget > 0.).then_some((budget, AMBER)),
    );
    ui.add_space(6. * u);

    // Decode sparkline
    chart_header(
        ui,
        u,
        "Decode time",
        &[
            (DECODE_BLUE, "decode".to_owned()),
            if budget > 0. {
                (AMBER, "budget".to_owned())
            } else {
                (C::TRANSPARENT, String::new())
            },
        ],
    );
    let (decode_vals, decode_len, _) = diag.spark_decode.tail();
    sparkline(
        ui,
        u,
        &decode_vals[..usize::from(decode_len)],
        DECODE_BLUE,
        (budget > 0.).then_some((budget, AMBER)),
    );
    ui.add_space(6. * u);

    // Table header
    stats_table_header(ui, u);
    stats_table_row(ui, u, "Decode", diag.decode_ms, budget);
    stats_table_row(ui, u, "Late", diag.late_ms, 20.0);
    stats_table_row(
        ui,
        u,
        "Interval",
        diag.deliver_interval_ms,
        if budget > 0. { budget * 1.35 } else { 0. },
    );

    ui.add_space(4. * u);
    let gpu = draw
        .gpu_ms
        .filter(|g| g.is_finite())
        .map_or_else(|| "n/a".to_owned(), |g| format!("{} ms", ms_val(g)));
    pairs_grid(
        ui,
        u,
        &[
            ("Import", format!("{} ms", ms_val(draw.import_ms)), false),
            ("Upload", format!("{} ms", ms_val(draw.upload_ms)), false),
            ("GPU draw", gpu, false),
            (
                "Budget",
                if budget > 0. {
                    format!("{} ms", ms_val(budget))
                } else {
                    "–".to_owned()
                },
                false,
            ),
        ],
    );
}

fn show_drops_tab(
    ui: &mut egui::Ui,
    u: f32,
    diag: &PlaybackDiagnostics,
    state: &EngineState,
    host: HostCounters,
) {
    let d = &diag.drops;
    let r = &diag.rebuffer;
    section_heading(ui, u, "Dropped frames");
    pairs_grid(
        ui,
        u,
        &[
            ("Sync late", d.late_sync.to_string(), d.late_sync > 0),
            (
                "Host overflow",
                d.host_overflow.to_string(),
                d.host_overflow > 0,
            ),
            ("Coalesced", host.coalesced.to_string(), host.coalesced > 0),
            ("Decode err", d.decode_error.to_string(), d.decode_error > 0),
            (
                "Fallback flush",
                d.fallback_flush.to_string(),
                d.fallback_flush > 0,
            ),
            ("Preroll", d.preroll_discarded.to_string(), false),
        ],
    );

    section_heading(ui, u, "Rebuffering");
    let opt_ms = |v: Option<u32>| v.map_or_else(|| "–".to_owned(), |x| format!("{x} ms"));
    pairs_grid(
        ui,
        u,
        &[
            ("Count", r.count.to_string(), r.count > 0),
            ("Total", format!("{} ms", r.total_ms), false),
            ("Current", format!("{} ms", r.current_ms), r.current_ms > 0),
            ("Last cause", cause_label(r.last_cause).to_owned(), false),
            ("Startup", opt_ms(r.startup_ms), false),
            ("Last seek", opt_ms(r.last_seek_ms), false),
            (
                "Reconnects",
                format!("{}/{}", r.reconnect_successes, r.reconnect_attempts),
                r.reconnect_attempts > r.reconnect_successes,
            ),
            (
                "Frames",
                format!("{} / {}", state.decoded_frames, host.drawn),
                false,
            ),
        ],
    );
}

fn show_buffers_tab(ui: &mut egui::Ui, u: f32, diag: &PlaybackDiagnostics, state: &EngineState) {
    let q = &diag.queues;
    meter_row(
        ui,
        u,
        "Video queue",
        f32::from(q.video),
        f32::from(q.video_max.max(1)),
        &format!("{}/{}", q.video, q.video_max),
    );
    meter_row(
        ui,
        u,
        "Pending packets",
        f32::from(q.pending_packets),
        f32::from(q.pending_max.max(1)),
        &format!("{}/{}", q.pending_packets, q.pending_max),
    );
    meter_row(
        ui,
        u,
        "Audio buffer",
        q.audio_ms,
        q.audio_high_water_ms.max(1.),
        &format!(
            "{} / {} ms",
            q.audio_ms.round() as i64,
            q.audio_high_water_ms.round() as i64
        ),
    );
    let ahead = if q.http_ahead_secs > 0. {
        q.http_ahead_secs
    } else {
        state.buffered_ahead_secs as f32
    };
    meter_row(
        ui,
        u,
        "HTTP ahead",
        ahead,
        ahead.max(30.),
        &format!("{ahead:.1} s"),
    );

    section_heading(ui, u, "Network");
    if let Some(http) = state.http_stats {
        let mut net = vec![
            (
                "Throughput",
                format!("{:.1} Mbps", http.throughput_bps as f64 * 8. / 1e6),
                false,
            ),
            (
                "RAM cache",
                format!("{} MiB", mib(http.ram_cached_bytes)),
                false,
            ),
            ("Disk hits", http.disk_hits.to_string(), false),
            (
                "Read stalls",
                http.read_stalls.to_string(),
                http.read_stalls > 0,
            ),
            ("Requests", http.http_requests.to_string(), false),
            (
                "Fetched",
                format!("{} MiB", mib(http.total_downloaded_bytes)),
                false,
            ),
        ];
        if http.disk_capacity_bytes > 0 {
            net.push((
                "SSD cache",
                format!(
                    "{} / {} MiB",
                    mib(http.disk_cached_bytes),
                    mib(http.disk_capacity_bytes)
                ),
                false,
            ));
        }
        pairs_grid(ui, u, &net);
    } else {
        kv_line(ui, u, "Source", "Local file or no network data", PEARL);
    }

    let a = &diag.audio;
    section_heading(ui, u, "Audio output");
    pairs_grid(
        ui,
        u,
        &[
            (
                "Underruns",
                format!("{} · {} ms", a.underruns, ms_val(a.underrun_ms)),
                a.underruns > 0,
            ),
            (
                "Short callbacks",
                a.short_callbacks.to_string(),
                a.short_callbacks > 0,
            ),
            ("Clock snaps", a.clock_snaps.to_string(), a.clock_snaps > 0),
            (
                "Gap fills",
                format!("{} · {} ms", a.gap_fills, ms_val(a.gap_fill_ms)),
                a.gap_fills > 0,
            ),
            (
                "Device latency",
                format!("{} ms", ms_val(a.device_latency_ms)),
                false,
            ),
            (
                "Output latency",
                format!("{} ms", ms_val(a.output_latency_ms)),
                false,
            ),
            (
                "Near-xruns",
                a.server_near_underruns.to_string(),
                a.server_near_underruns > 0,
            ),
            (
                "Callback p95",
                format!("{} ms", ms_val(a.callback_interval.p95)),
                false,
            ),
        ],
    );
}

#[allow(clippy::too_many_arguments)]
fn show_pipeline_tab(
    ui: &mut egui::Ui,
    u: f32,
    diag: &PlaybackDiagnostics,
    state: &EngineState,
    draw: &DrawInfo,
    render: &VideoRenderSettings,
    host: HostCounters,
    video_path: Option<&(String, String)>,
) {
    let src = &diag.source;
    let dec = &diag.decoder;

    section_heading(ui, u, "Source");
    let video = [
        (!state.codec.is_empty()).then(|| codec_name(&state.codec)),
        (state.width > 0 && state.height > 0).then(|| format!("{}×{}", state.width, state.height)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    if !video.is_empty() {
        kv_line(ui, u, "Video", &video, PEARL);
    }
    let fmt = [
        (src.bit_depth > 0).then(|| format!("{}-bit", src.bit_depth)),
        (!state.pixel_format.is_empty()).then(|| state.pixel_format.to_uppercase()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    if !fmt.is_empty() {
        kv_line(ui, u, "Format", &fmt, PEARL);
    }
    let colour = format!(
        "{} · {} · {}",
        if src.full_range { "Full" } else { "Limited" },
        primaries_label(src.primaries),
        transfer_label(if src.bit_depth > 0 {
            src.transfer
        } else {
            state.transfer
        }),
    );
    kv_line(ui, u, "Colour", &colour, PEARL);
    if src.max_cll > 0 || src.max_fall > 0 || src.mastering_max_nits > 0 {
        kv_line(
            ui,
            u,
            "HDR meta",
            &format!(
                "MaxCLL {} · MaxFALL {} · Mastering {} nits",
                src.max_cll, src.max_fall, src.mastering_max_nits
            ),
            PEARL,
        );
    }
    if src.dolby_vision {
        kv_line(ui, u, "Dolby Vision", "Yes", HW_GREEN);
    }

    section_heading(ui, u, "Decoder");
    let zc = matches!(
        draw.path,
        DrawPath::DmaBuf(_) | DrawPath::MetalTexture | DrawPath::SystemLayer { zero_copy: true }
    );
    let engine_desc = match draw.path {
        DrawPath::SystemLayer { zero_copy: true } => "Pure Rust (Zero-Copy IOSurface)",
        #[cfg(windows)]
        DrawPath::DmaBuf(_) => "Pure Rust (zero-copy Direct3D 11 texture)",
        #[cfg(not(windows))]
        DrawPath::DmaBuf(_) => "Pure Rust (Zero-Copy DMA-BUF)",
        DrawPath::MetalTexture => "Pure Rust (zero-copy Metal texture)",
        _ => "Pure Rust (CPU)",
    };
    kv_line(
        ui,
        u,
        "Engine",
        engine_desc,
        if zc { HW_GREEN } else { PEARL },
    );
    if let Some((path, output)) = video_path {
        kv_line(
            ui,
            u,
            "Picture path",
            path,
            if zc { HW_GREEN } else { PEARL },
        );
        kv_line(ui, u, "Output", output, PEARL);
    }
    let backend = if dec.hw_active {
        if state.hwdec.is_empty() {
            "Hardware".to_owned()
        } else {
            format!("Hardware ({})", state.hwdec)
        }
    } else {
        "Software".to_owned()
    };
    let fell_back = dec.fallback_reason != FallbackReason::None;
    kv_line(
        ui,
        u,
        "Backend",
        &backend,
        if fell_back {
            AMBER
        } else if dec.hw_active {
            HW_GREEN
        } else {
            PEARL
        },
    );
    kv_line(
        ui,
        u,
        "HW faults",
        &format!("{} · {} at start", dec.hw_faults, dec.initial_hw_failures),
        if dec.hw_faults > 0 { AMBER } else { PEARL },
    );
    if fell_back {
        kv_line(
            ui,
            u,
            "Fallback",
            &format!(
                "{} at {:.1} s ({} frames)",
                fallback_reason_label(dec.fallback_reason),
                dec.fallback_at_secs,
                dec.fallback_after_frames
            ),
            AMBER,
        );
    }
    if dec.zc_allocation_tight {
        kv_line(ui, u, "Zero-copy", "Surfaces tight", AMBER);
    }

    section_heading(ui, u, "Renderer");
    if let Some(gpu) = crate::presenter::VideoPresenter::current() {
        kv_line(ui, u, "GPU", gpu.backend_label(), PEARL);
        // macOS: what the output is, and why the better path was declined.
        if let Some(note) = gpu.output_note() {
            let (output, declined) = match note.split_once("; declined: ") {
                Some((output, why)) => (output, Some(why)),
                None => (note.as_str(), None),
            };
            let good = declined.is_none();
            kv_line(ui, u, "Output", output, if good { HW_GREEN } else { PEARL });
            if let Some(why) = declined {
                kv_line(ui, u, "Declined", why, AMBER);
            }
        }
    }
    let direct = host.video_output.is_some_and(|o| o.direct);
    if let Some(out) = host.video_output {
        kv_line(
            ui,
            u,
            "Output",
            &video_output_label(out),
            if out.direct { HW_GREEN } else { PEARL },
        );
        // Why this output: for the GPU, why direct output was declined.
        kv_line(ui, u, "Reason", out.reason, PEARL);
    }
    kv_line(
        ui,
        u,
        "Import",
        &if direct {
            "Display layer (no copy)".to_owned()
        } else {
            render_path_label(draw.path)
        },
        if zc || direct { HW_GREEN } else { PEARL },
    );
    let tm = if render.hdr_tone_map == HdrToneMapMode::Passthrough {
        "Passthrough".to_owned()
    } else {
        format!(
            "{} · target {} nits",
            tone_map_label(render.hdr_tone_map),
            render.hdr_target_nits.round() as i32
        )
    };
    kv_line(ui, u, "Tone map", &tm, PEARL);
    if let Some(peak) = host.dynamic_peak_nits.filter(|p| p.is_finite() && *p > 0.) {
        kv_line(
            ui,
            u,
            "Peak",
            &format!("detected {} nits", peak.round() as i32),
            PEARL,
        );
    }
    let gamut = format!(
        "{}{}",
        gamut_label(render.output_gamut),
        if render.perceptual_gamut {
            " · Oklab"
        } else {
            ""
        }
    );
    kv_line(ui, u, "Gamut", &gamut, PEARL);
    if render.sharpness > 0. || render.deband > 0. {
        kv_line(
            ui,
            u,
            "Filters",
            &format!(
                "CAS {}% · Deband {}%",
                (render.sharpness * 100.).round() as i32,
                (render.deband * 100.).round() as i32
            ),
            PEARL,
        );
    }

    section_heading(ui, u, "Audio and subtitles");
    kv_line(ui, u, "Track", &audio_line(state), PEARL);
    if let Some(err) = state.audio_error.as_deref() {
        kv_line(
            ui,
            u,
            "Problem",
            &crate::playback::redact_message(err),
            AMBER,
        );
    }
    let sync = if state.audio_delay_secs.abs() > 1e-4 {
        format!(
            "{} · delay {}",
            signed_ms(state.audio_sync_offset_ms),
            signed_ms(state.audio_delay_secs * 1000.)
        )
    } else {
        signed_ms(state.audio_sync_offset_ms)
    };
    kv_line(ui, u, "A/V sync", &sync, PEARL);
    let badges = dsp_badges(state.audio_dsp);
    if !badges.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(92. * u);
            for b in badges {
                small_chip(ui, u, &b, HW_GREEN);
            }
        });
    }
    kv_line(ui, u, "Subtitles", &subtitle_line(state), PEARL);
}

// ------------------------------------------------------------------ drawing primitives

fn quality_badge(ui: &mut egui::Ui, u: f32, q: QualityLevel) {
    let col = q.color();
    let label = say(q.label());
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(10. * u), col);
    let w = 6. * u + 6. * u + 4. * u + g.size().x + 6. * u;
    let h = 18. * u;
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    ui.painter()
        .rect_filled(r, 6. * u, col.gamma_multiply(0.18));
    ui.painter()
        .circle_filled(egui::pos2(r.left() + 8. * u, r.center().y), 3. * u, col);
    ui.painter().galley(
        egui::pos2(r.left() + 15. * u, r.center().y - g.size().y / 2.),
        g,
        col,
    );
}

fn small_chip(ui: &mut egui::Ui, u: f32, text: &str, col: C) {
    let g = ui
        .painter()
        .layout_no_wrap(say(text).to_owned(), strong(10. * u), col);
    let (r, _) = ui.allocate_exact_size(
        egui::vec2(g.size().x + 12. * u, 18. * u),
        egui::Sense::hover(),
    );
    ui.painter()
        .rect_filled(r, 6. * u, col.gamma_multiply(0.18));
    ui.painter().galley(r.center() - g.size() / 2., g, col);
}

fn metric_text(ui: &mut egui::Ui, u: f32, text: &str, col: C) {
    ui.label(egui::RichText::new(text).font(strong(11. * u)).color(col));
}

fn paint_chevron(p: &egui::Painter, c: egui::Pos2, r: f32, up: bool, col: C) {
    let dy = if up { -r * 0.45 } else { r * 0.45 };
    let pts = vec![
        egui::pos2(c.x - r, c.y - dy),
        egui::pos2(c.x, c.y + dy),
        egui::pos2(c.x + r, c.y - dy),
    ];
    p.add(egui::Shape::line(pts, egui::Stroke::new(1.6_f32, col)));
}

fn hud_pill(
    ui: &mut egui::Ui,
    u: f32,
    label: &str,
    icon: Option<&'static icons::Icon>,
) -> egui::Response {
    let g = ui
        .painter()
        .layout_no_wrap(say(label).to_owned(), strong(11. * u), PEARL);
    let ico_w = if icon.is_some() { 13. * u + 5. * u } else { 0. };
    let (r, resp) = ui.allocate_exact_size(
        egui::vec2(ico_w + g.size().x + 18. * u, 26. * u),
        egui::Sense::click(),
    );
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter()
        .rect_filled(r, 13. * u, white(if resp.hovered() { 0.14 } else { 0.08 }));
    ui.painter().rect_stroke(
        r,
        13. * u,
        egui::Stroke::new(1.0_f32, edge()),
        egui::StrokeKind::Inside,
    );
    let mut x = r.left() + 9. * u;
    if let Some(ico) = icon {
        icons::paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(x + 6.5 * u, r.center().y),
                egui::Vec2::splat(13. * u),
            ),
            ico,
            PEARL,
            false,
        );
        x += 18. * u;
    }
    ui.painter()
        .galley(egui::pos2(x, r.center().y - g.size().y / 2.), g, PEARL);
    resp
}

fn section_heading(ui: &mut egui::Ui, u: f32, title: &str) {
    ui.add_space(4. * u);
    let mut job = egui::text::LayoutJob::default();
    let mut fmt = egui::TextFormat::simple(strong(9.5 * u), DUST);
    fmt.extra_letter_spacing = 0.8 * u;
    job.append(&say(title).to_uppercase(), 0., fmt);
    ui.label(job);
}

fn kv_line(ui: &mut egui::Ui, u: f32, key: &str, val: &str, val_color: C) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6. * u;
        ui.allocate_ui_with_layout(
            egui::vec2(88. * u, 16. * u),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(
                    egui::RichText::new(say(key))
                        .font(egui::FontId::proportional(11. * u))
                        .color(DUST),
                );
            },
        );
        ui.label(
            egui::RichText::new(say(val))
                .font(strong(11. * u))
                .color(val_color),
        );
    });
}

fn pairs_grid(ui: &mut egui::Ui, u: f32, items: &[(&str, String, bool)]) {
    let half = ((ui.available_width() - 12. * u) / 2.).max(80.);
    for chunk in items.chunks(2) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12. * u;
            for (k, v, warn) in chunk {
                let (r, _) =
                    ui.allocate_exact_size(egui::vec2(half, 17. * u), egui::Sense::hover());
                ui.painter().text(
                    egui::pos2(r.left(), r.center().y),
                    Align2::LEFT_CENTER,
                    say(k),
                    egui::FontId::proportional(11. * u),
                    DUST,
                );
                ui.painter().text(
                    egui::pos2(r.right(), r.center().y),
                    Align2::RIGHT_CENTER,
                    say(v),
                    strong(11. * u),
                    if *warn { AMBER } else { PEARL },
                );
            }
        });
    }
}

fn chart_header(ui: &mut egui::Ui, u: f32, title: &str, legend: &[(C, String)]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8. * u, 2. * u);
        ui.label(
            egui::RichText::new(say(title))
                .font(strong(10.5 * u))
                .color(PEARL),
        );
        for (col, label) in legend {
            if label.is_empty() {
                continue;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3. * u;
                let (r, _) =
                    ui.allocate_exact_size(egui::vec2(8. * u, 10. * u), egui::Sense::hover());
                ui.painter()
                    .hline(r.x_range(), r.center().y, egui::Stroke::new(2. * u, *col));
                ui.label(
                    egui::RichText::new(say(label))
                        .font(egui::FontId::proportional(9.5 * u))
                        .color(DUST),
                );
            });
        }
    });
}

fn sparkline(ui: &mut egui::Ui, u: f32, samples: &[f32], color: C, guide: Option<(f32, C)>) {
    let w = ui.available_width().max(120.);
    let h = 36. * u;
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 6. * u, white(0.04));
    let mut peak = guide.map_or(0.0_f32, |(g, _)| g * 1.25);
    for &v in samples {
        if v.is_finite() {
            peak = peak.max(v);
        }
    }
    let scale = (peak * 1.1).max(1.0);
    let inner = r.shrink2(egui::vec2(4. * u, 4. * u));
    if let Some((g, gcol)) = guide {
        let y = inner.bottom() - (g / scale).clamp(0., 1.) * inner.height();
        p.hline(
            inner.x_range(),
            y,
            egui::Stroke::new(1.0_f32, gcol.gamma_multiply(0.6)),
        );
    }
    if samples.len() >= 2 {
        let n = (samples.len() - 1) as f32;
        let pts: Vec<egui::Pos2> = samples
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let x = inner.left() + (i as f32 / n) * inner.width();
                let y = inner.bottom() - (v.max(0.) / scale).clamp(0., 1.) * inner.height();
                egui::pos2(x, y)
            })
            .collect();
        p.add(egui::Shape::line(pts, egui::Stroke::new(1.5 * u, color)));
    }
}

fn stats_table_header(ui: &mut egui::Ui, u: f32) {
    let w = ui.available_width().max(160.);
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 15. * u), egui::Sense::hover());
    let cell = 52. * u;
    let p = ui.painter();
    p.text(
        egui::pos2(r.left(), r.center().y),
        Align2::LEFT_CENTER,
        "ms",
        egui::FontId::proportional(9.5 * u),
        DUST,
    );
    for (idx, h) in ["p50", "p95", "max"].iter().enumerate() {
        let rx = r.right() - (2 - idx) as f32 * cell;
        p.text(
            egui::pos2(rx, r.center().y),
            Align2::RIGHT_CENTER,
            *h,
            strong(9.5 * u),
            DUST,
        );
    }
}

fn stats_table_row(ui: &mut egui::Ui, u: f32, label: &str, w: WindowStats, warn_over: f32) {
    let avail = ui.available_width().max(160.);
    let (r, _) = ui.allocate_exact_size(egui::vec2(avail, 17. * u), egui::Sense::hover());
    let cell = 52. * u;
    let p = ui.painter();
    p.text(
        egui::pos2(r.left(), r.center().y),
        Align2::LEFT_CENTER,
        say(label),
        egui::FontId::proportional(11. * u),
        DUST,
    );
    let vals = [w.p50, w.p95, w.max];
    for (idx, v) in vals.iter().enumerate() {
        let rx = r.right() - (2 - idx) as f32 * cell;
        let text = if w.n > 0 {
            ms_val(*v)
        } else {
            "–".to_owned()
        };
        let col = if w.n > 0 && warn_over > 0. && *v > warn_over {
            AMBER
        } else {
            PEARL
        };
        p.text(
            egui::pos2(rx, r.center().y),
            Align2::RIGHT_CENTER,
            text,
            strong(11. * u),
            col,
        );
    }
}

fn meter_row(ui: &mut egui::Ui, u: f32, label: &str, val: f32, max: f32, text: &str) {
    let avail = ui.available_width().max(180.);
    let (r, _) = ui.allocate_exact_size(egui::vec2(avail, 19. * u), egui::Sense::hover());
    let p = ui.painter();
    let label_w = 96. * u;
    let right_w = 88. * u;
    p.text(
        egui::pos2(r.left(), r.center().y),
        Align2::LEFT_CENTER,
        say(label),
        egui::FontId::proportional(11. * u),
        DUST,
    );
    let bar_x0 = r.left() + label_w;
    let bar_x1 = (r.right() - right_w - 6. * u).max(bar_x0 + 20.);
    let bar = egui::Rect::from_min_max(
        egui::pos2(bar_x0, r.center().y - 3. * u),
        egui::pos2(bar_x1, r.center().y + 3. * u),
    );
    let fill = if max > 0. {
        (val / max).clamp(0., 1.)
    } else {
        0.
    };
    let col = if fill >= 0.98 {
        AMBER
    } else if fill <= 0.05 {
        ORANGE_RED
    } else {
        HW_GREEN
    };
    p.rect_filled(bar, 3. * u, white(0.12));
    if fill > 0.005 {
        p.rect_filled(
            egui::Rect::from_min_max(
                bar.min,
                egui::pos2(bar.left() + bar.width() * fill, bar.bottom()),
            ),
            3. * u,
            col,
        );
    }
    p.text(
        egui::pos2(r.right(), r.center().y),
        Align2::RIGHT_CENTER,
        text,
        strong(11. * u),
        PEARL,
    );
}

// ------------------------------------------------------------------ formatting & classification

pub fn classify_quality(diag: &PlaybackDiagnostics, state: &EngineState) -> QualityLevel {
    if state.buffering && !state.paused {
        return QualityLevel::Stalled;
    }
    if (diag.drops.late_sync > 0 || diag.drops.host_overflow > 0 || diag.drops.decode_error > 0)
        && diag.late_ms.n > 0
        && diag.late_ms.p95 > 25.0
    {
        return QualityLevel::Dropping;
    }
    if diag.content_frame_ms > 0.
        && diag.deliver_interval_ms.n > 0
        && diag.deliver_interval_ms.p95 > diag.content_frame_ms * 1.45
    {
        return QualityLevel::MinorJudder;
    }
    QualityLevel::Smooth
}

pub fn drop_total(diag: &PlaybackDiagnostics, state: &EngineState) -> u64 {
    let diag_drops = diag.drops.late_sync + diag.drops.host_overflow + diag.drops.decode_error;
    diag_drops.max(state.dropped_frames)
}

pub fn fps_label(state: &EngineState, diag: &PlaybackDiagnostics) -> String {
    let input = if state.video_fps.is_finite() && state.video_fps > 0. {
        state.video_fps
    } else if diag.content_frame_ms.is_finite() && diag.content_frame_ms > 0. {
        1000. / f64::from(diag.content_frame_ms)
    } else {
        0.
    };
    let output = if diag.deliver_interval_ms.n > 0 && diag.deliver_interval_ms.mean > 0. {
        1000. / f64::from(diag.deliver_interval_ms.mean)
    } else {
        state.fps
    };
    let fmt = |v: f64| {
        if v > 0. {
            format!("{v:.2}")
        } else {
            "–".to_owned()
        }
    };
    if input <= 0. {
        format!("FPS {}", fmt(output))
    } else {
        format!("FPS {}\u{203a}{}", fmt(input), fmt(output))
    }
}

pub fn color_summary(
    state: &EngineState,
    diag: &PlaybackDiagnostics,
    render: &VideoRenderSettings,
) -> String {
    if diag.source.dolby_vision {
        return if render.hdr_tone_map == HdrToneMapMode::Passthrough {
            "DV\u{203a}HDR".to_owned()
        } else {
            "DV\u{203a}SDR".to_owned()
        };
    }
    let transfer = if diag.source.bit_depth > 0 {
        diag.source.transfer
    } else {
        state.transfer
    };
    match transfer {
        TransferFunction::Sdr => {
            if render.output_gamut == OutputGamut::DisplayP3 {
                "SDR P3".to_owned()
            } else {
                "SDR".to_owned()
            }
        }
        TransferFunction::Pq | TransferFunction::Hlg => {
            let name = transfer_label(transfer);
            if render.hdr_tone_map == HdrToneMapMode::Passthrough {
                format!("{name} pass")
            } else {
                let target = if render.hdr_target_nits > 0. {
                    format!(" {}n", render.hdr_target_nits.round() as i32)
                } else {
                    String::new()
                };
                format!("HDR {name}\u{203a}SDR{target}")
            }
        }
    }
}

fn ms_val(v: f32) -> String {
    if !v.is_finite() {
        return "–".to_owned();
    }
    if v.abs() >= 100. {
        format!("{:.0}", v)
    } else {
        format!("{v:.1}")
    }
}

fn signed_ms(ms: f64) -> String {
    if !ms.is_finite() {
        return "0.0 ms".to_owned();
    }
    if ms >= 0. {
        format!("+{ms:.1} ms")
    } else {
        format!("−{:.1} ms", ms.abs())
    }
}

fn mib(bytes: u64) -> String {
    const MIB: f64 = 1024. * 1024.;
    let v = bytes as f64 / MIB;
    if v >= 100. {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

fn codec_name(codec: &str) -> String {
    match codec.to_ascii_lowercase().as_str() {
        "" => String::new(),
        "h264" | "avc" | "avc1" => "H.264".into(),
        "hevc" | "h265" => "HEVC".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "vp8" => "VP8".into(),
        other => other.to_uppercase(),
    }
}

fn audio_codec_label(c: &AudioCodec) -> String {
    match c {
        AudioCodec::Aac => "AAC".into(),
        AudioCodec::Mp3 => "MP3".into(),
        AudioCodec::Flac => "FLAC".into(),
        AudioCodec::Opus => "Opus".into(),
        AudioCodec::Vorbis => "Vorbis".into(),
        AudioCodec::Ac3 => "AC-3".into(),
        AudioCodec::Eac3 => "E-AC-3".into(),
        AudioCodec::Pcm => "PCM".into(),
        AudioCodec::Unknown(s) => s.to_uppercase(),
    }
}

fn sub_codec_label(c: &SubtitleCodec) -> String {
    match c {
        SubtitleCodec::Srt => "SRT".into(),
        SubtitleCodec::WebVtt => "WebVTT".into(),
        SubtitleCodec::Ass => "ASS".into(),
        SubtitleCodec::Tx3g => "TX3G".into(),
        SubtitleCodec::Pgs => "PGS".into(),
        SubtitleCodec::VobSub => "VobSub".into(),
        SubtitleCodec::Unknown(s) => s.to_uppercase(),
    }
}

fn audio_line(s: &EngineState) -> String {
    let Some(t) = s
        .audio_tracks
        .iter()
        .find(|t| Some(t.track_id) == s.selected_audio_id)
    else {
        return if s.audio_tracks.is_empty() {
            "None".into()
        } else {
            "Starting".into()
        };
    };
    let ch = match t.channels {
        0 => String::new(),
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    };
    let sr = if t.sample_rate > 0 {
        let khz = t.sample_rate as f64 / 1000.;
        if (khz - khz.round()).abs() < 0.05 {
            format!("{} kHz", khz.round() as i64)
        } else {
            format!("{khz:.1} kHz")
        }
    } else {
        String::new()
    };
    let parts: Vec<String> = [audio_codec_label(&t.codec), ch, sr, t.lang.clone()]
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect();
    if parts.is_empty() {
        format!("Track {}", t.track_id)
    } else {
        parts.join(" · ")
    }
}

fn subtitle_line(s: &EngineState) -> String {
    if s.subtitle_enabled && s.subtitle_bitmap_id != 0 {
        return "PGS bitmap (on screen)".into();
    }
    if !s.subtitle_enabled {
        return "Off".into();
    }
    if s.using_external_subtitle {
        return "External file".into();
    }
    let Some(t) = s
        .subtitle_tracks
        .iter()
        .find(|t| Some(t.track_id) == s.selected_subtitle_id)
    else {
        return "None".into();
    };
    [sub_codec_label(&t.codec), t.lang.clone(), t.title.clone()]
        .into_iter()
        .filter(|p| !p.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn dsp_badges(dsp: AudioDspSettings) -> Vec<String> {
    let mut out = Vec::new();
    if dsp.dialogue_boost_db > 0. {
        out.push(format!(
            "Dialogue +{}dB",
            dsp.dialogue_boost_db.round() as i32
        ));
    }
    if dsp.night_mode {
        out.push("Night Mode".into());
    }
    if dsp.spatial_audio {
        out.push("Spatial".into());
    }
    if dsp.replay_gain_db.abs() > 0.05 {
        out.push(format!("RG {:+.1}dB", dsp.replay_gain_db));
    }
    if dsp.eq_gains_db.iter().any(|g| g.abs() > 0.05) {
        out.push("EQ".into());
    }
    out
}

fn primaries_label(cs: ColorSpace) -> &'static str {
    match cs {
        ColorSpace::Bt601 => "BT.601",
        ColorSpace::Bt709 => "BT.709",
        ColorSpace::Bt2020 => "BT.2020",
        ColorSpace::DolbyVisionIpt => "DV IPT",
    }
}

fn transfer_label(t: TransferFunction) -> &'static str {
    match t {
        TransferFunction::Sdr => "SDR",
        TransferFunction::Pq => "PQ",
        TransferFunction::Hlg => "HLG",
    }
}

fn tone_map_label(m: HdrToneMapMode) -> &'static str {
    match m {
        HdrToneMapMode::Spline => "Spline",
        HdrToneMapMode::Bt2390 => "BT.2390",
        HdrToneMapMode::Hable => "Hable",
        HdrToneMapMode::Reinhard => "Reinhard",
        HdrToneMapMode::Passthrough => "Passthrough",
    }
}

fn gamut_label(g: OutputGamut) -> &'static str {
    match g {
        OutputGamut::Bt709 => "Rec.709",
        OutputGamut::DisplayP3 => "Display P3",
    }
}

/// `"Direct to display · Dolby Vision"`, `"GPU · SDR tone-mapped"`: which output shows the
/// picture and what reaches the display, with direct output's own counters.
fn video_output_label(out: crate::playback::VideoOutput) -> String {
    if out.direct {
        format!(
            "Direct to display \u{b7} {} \u{b7} {} shown, {} late",
            out.signal, out.rendered, out.late
        )
    } else {
        format!("GPU \u{b7} {}", out.signal)
    }
}

fn render_path_label(p: DrawPath) -> String {
    match p {
        DrawPath::None => "None".into(),
        DrawPath::CpuUpload => "CPU upload".into(),
        DrawPath::DmaBuf(DmaBufImportPath::TwoPlaneTexture2D) => "DMA-BUF (2-plane)".into(),
        DrawPath::DmaBuf(DmaBufImportPath::ExternalOes) => "DMA-BUF (OES)".into(),
        DrawPath::DmaBuf(DmaBufImportPath::HardwareBufferYuv) => {
            "Zero-copy (AHardwareBuffer YUV)".into()
        }
        DrawPath::DmaBuf(DmaBufImportPath::HardwareBufferExternal) => {
            "Zero-copy (AHardwareBuffer OES)".into()
        }
        #[cfg(windows)]
        DrawPath::DmaBuf(DmaBufImportPath::D3d11Texture) => {
            "Zero-copy (Direct3D 11 decoder texture)".into()
        }
        #[cfg(windows)]
        DrawPath::DmaBuf(DmaBufImportPath::D3d11GpuCopy) => {
            "Zero-copy (Direct3D 11 GPU copy)".into()
        }
        DrawPath::MetalTexture => "Zero-copy (Metal decoder texture)".into(),
        DrawPath::SystemLayer { zero_copy: true } => "Zero-copy (system video layer)".into(),
        DrawPath::SystemLayer { zero_copy: false } => "Copied (system video layer)".into(),
    }
}

fn fallback_reason_label(r: FallbackReason) -> &'static str {
    match r {
        FallbackReason::None => "None",
        FallbackReason::SessionDead => "HW session died",
        FallbackReason::InitialFailures => "HW failed at start",
        FallbackReason::NoSoftwareDecoder => "No software decoder",
        FallbackReason::HwReadbackTooSlow => "HW readback too slow",
    }
}

fn cause_label(c: RebufferCause) -> &'static str {
    match c {
        RebufferCause::None => "None",
        RebufferCause::VideoStarved => "Video",
        RebufferCause::AudioStarved => "Audio",
        RebufferCause::Network => "Network",
    }
}

/// Redacted diagnostic report: numbers and fixed labels only, never URLs/titles/keys.
pub fn build_redacted_report(
    diag: &PlaybackDiagnostics,
    state: &EngineState,
    draw: &DrawInfo,
    render: &VideoRenderSettings,
    host: HostCounters,
    quality: QualityLevel,
) -> String {
    let mut lines = vec![
        format!("Veylo {} — Playback Diagnostics", env!("CARGO_PKG_VERSION")),
        format!("Quality: {}", quality.label()),
        format!(
            "Video: {}x{} {} {}-bit {} ({})",
            state.width,
            state.height,
            codec_name(&state.codec),
            diag.source.bit_depth,
            transfer_label(if diag.source.bit_depth > 0 {
                diag.source.transfer
            } else {
                state.transfer
            }),
            color_summary(state, diag, render),
        ),
        format!(
            "Decoder: {} (hw_faults={}, fallback={})",
            if diag.decoder.hw_active { "HW" } else { "SW" },
            diag.decoder.hw_faults,
            fallback_reason_label(diag.decoder.fallback_reason),
        ),
        format!(
            "Render: {} (import={}ms, upload={}ms, tone_map={}, target={}nits)",
            render_path_label(draw.path),
            ms_val(draw.import_ms),
            ms_val(draw.upload_ms),
            tone_map_label(render.hdr_tone_map),
            render.hdr_target_nits.round() as i32,
        ),
        format!(
            "GPU: {}",
            crate::presenter::VideoPresenter::current()
                .map_or_else(|| "none".to_owned(), |p| p.backend_label().to_owned())
        ),
        host.video_output.map_or_else(
            || "Output: GPU".to_owned(),
            |out| format!("Output: {} ({})", video_output_label(out), out.reason),
        ),
        format!(
            "Output: {}",
            crate::presenter::VideoPresenter::current()
                .and_then(|p| p.output_note())
                .unwrap_or_else(|| "drawn by the renderer".to_owned())
        ),
        format!(
            "Timing: decode p50/p95/max = {}/{}/{} ms; late p95 = {} ms; interval p95 = {} ms",
            ms_val(diag.decode_ms.p50),
            ms_val(diag.decode_ms.p95),
            ms_val(diag.decode_ms.max),
            ms_val(diag.late_ms.p95),
            ms_val(diag.deliver_interval_ms.p95),
        ),
        format!(
            "Drops: late={} host={} coalesced={} decode_err={} rebuffers={} ({}ms)",
            diag.drops.late_sync,
            diag.drops.host_overflow,
            host.coalesced,
            diag.drops.decode_error,
            diag.rebuffer.count,
            diag.rebuffer.total_ms,
        ),
        format!(
            "Buffers: video={}/{} packets={}/{} audio={}ms ahead={:.1}s",
            diag.queues.video,
            diag.queues.video_max,
            diag.queues.pending_packets,
            diag.queues.pending_max,
            diag.queues.audio_ms.round() as i64,
            state.buffered_ahead_secs,
        ),
        format!(
            "Audio: {} | sync {} | underruns={}",
            audio_line(state),
            signed_ms(state.audio_sync_offset_ms),
            diag.audio.underruns,
        ),
    ];
    if let Some(http) = state.http_stats {
        lines.push(format!(
            "Network: {:.1} Mbps | ram={} MiB | disk_hits={} | stalls={}",
            http.throughput_bps as f64 * 8. / 1e6,
            mib(http.ram_cached_bytes),
            http.disk_hits,
            http.read_stalls,
        ));
    }
    lines.join("\n")
}

fn copy_to_clipboard(ctx: &egui::Context, text: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android::copy_text("Veylo diagnostics", text).is_ok()
    }
    #[cfg(not(target_os = "android"))]
    {
        ctx.copy_text(text.to_owned());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_output_labels_say_what_reaches_the_display() {
        let dv = crate::playback::VideoOutput {
            direct: true,
            hdr: true,
            signal: "Dolby Vision",
            reason: "Dolby Vision on a Dolby Vision display",
            rendered: 240,
            late: 1,
        };
        assert_eq!(
            video_output_label(dv),
            "Direct to display \u{b7} Dolby Vision \u{b7} 240 shown, 1 late"
        );
        let gpu = crate::playback::VideoOutput {
            direct: false,
            hdr: false,
            signal: "SDR tone-mapped",
            ..dv
        };
        assert_eq!(video_output_label(gpu), "GPU \u{b7} SDR tone-mapped");
    }

    #[test]
    fn quality_classifies_stalled_dropping_judder_and_smooth() {
        let mut diag = PlaybackDiagnostics::default();
        let mut state = EngineState::default();
        assert_eq!(classify_quality(&diag, &state), QualityLevel::Smooth);

        state.buffering = true;
        assert_eq!(classify_quality(&diag, &state), QualityLevel::Stalled);
        state.paused = true;
        assert_eq!(classify_quality(&diag, &state), QualityLevel::Smooth);
        state.buffering = false;
        state.paused = false;

        diag.content_frame_ms = 41.7;
        diag.deliver_interval_ms = WindowStats {
            p95: 70.0,
            n: 20,
            ..Default::default()
        };
        assert_eq!(classify_quality(&diag, &state), QualityLevel::MinorJudder);

        diag.drops.late_sync = 3;
        diag.late_ms = WindowStats {
            p95: 40.0,
            n: 20,
            ..Default::default()
        };
        assert_eq!(classify_quality(&diag, &state), QualityLevel::Dropping);
    }

    #[test]
    fn color_summary_names_hdr_dv_and_sdr_gamuts() {
        let mut state = EngineState::default();
        let mut diag = PlaybackDiagnostics::default();
        let mut render = VideoRenderSettings::default();
        assert_eq!(color_summary(&state, &diag, &render), "SDR");

        render.output_gamut = OutputGamut::DisplayP3;
        assert_eq!(color_summary(&state, &diag, &render), "SDR P3");

        state.transfer = TransferFunction::Pq;
        render.hdr_target_nits = 203.0;
        assert_eq!(
            color_summary(&state, &diag, &render),
            "HDR PQ\u{203a}SDR 203n"
        );

        diag.source.dolby_vision = true;
        assert_eq!(color_summary(&state, &diag, &render), "DV\u{203a}SDR");
    }

    #[test]
    fn redacted_report_contains_figures_and_no_links() {
        let diag = PlaybackDiagnostics {
            content_frame_ms: 41.7,
            ..Default::default()
        };
        let state = EngineState {
            width: 3840,
            height: 2160,
            codec: "hevc".into(),
            transfer: TransferFunction::Pq,
            ..Default::default()
        };
        let report = build_redacted_report(
            &diag,
            &state,
            &DrawInfo::default(),
            &VideoRenderSettings::default(),
            HostCounters::default(),
            QualityLevel::Smooth,
        );
        assert!(report.contains("3840x2160 HEVC"));
        assert!(report.contains("Quality: Smooth"));
        assert!(!report.contains("http://") && !report.contains("https://"));
    }

    #[test]
    fn toggle_and_shift_i_state_machine() {
        let mut hud = StatsHud::default();
        assert!(!hud.visible && !hud.expanded);
        hud.toggle_expanded();
        assert!(hud.visible && hud.expanded);
        hud.toggle_expanded();
        assert!(hud.visible && !hud.expanded);
        hud.toggle();
        assert!(!hud.visible);
    }
}
