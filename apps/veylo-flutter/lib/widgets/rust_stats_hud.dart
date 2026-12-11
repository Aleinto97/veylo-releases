import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../player/rust_player.dart';
import '../theme/veylo_theme.dart';
import 'veylo_icons.dart';

/// The expanded HUD's tabs, in order (Left/Right steps through them).
enum RustHudTab {
  timing('Timing'),
  drops('Drops'),
  buffers('Buffers'),
  pipeline('Pipeline');

  const RustHudTab(this.label);

  final String label;
}

/// "Stats for nerds" for the native Rust player, live from [state].
///
/// Without [diagnosticsListenable] and [historyListenable] it is the classic panel (engine,
/// picture, audio, network and cache, subtitles). With them it is the playback-quality HUD: a
/// compact bar with a quality badge that expands into Timing, Drops, Buffers and Pipeline tabs
/// and copies a redacted report. When focused, OK/Enter expands or compacts it, Left/Right
/// switch tabs and Down/Up move to and from Copy Report, so it works from a remote as well as
/// a mouse.
class RustStatsHud extends StatefulWidget {
  const RustStatsHud({
    super.key,
    required this.state,
    this.onClose,
    this.maxWidth = 380,
    this.diagnosticsListenable,
    this.historyListenable,
    this.initialExpanded = false,
    this.initialTab = RustHudTab.timing,
    this.expanded,
    this.onToggleExpanded,
    this.focusNode,
    this.appVersion = 'dev',
    this.clock,
    this.blur = true,
  });

  final RustPlayerState state;

  /// Shows a close button when set; without it the classic panel ignores the pointer.
  final VoidCallback? onClose;
  final double maxWidth;

  /// The engine's latest diagnostics (null values on native builds without them).
  final ValueListenable<RustDiagnostics?>? diagnosticsListenable;

  /// The last seconds of diagnostics: the quality badge and sparklines.
  final ValueListenable<RustDiagHistory>? historyListenable;

  /// Starts expanded (when [expanded] does not control it).
  final bool initialExpanded;
  final RustHudTab initialTab;

  /// Controls expanded/compact from outside; null lets the HUD keep its own.
  final bool? expanded;

  /// Called when the user asks to expand or compact the HUD.
  final VoidCallback? onToggleExpanded;

  /// The HUD's focus; when given, the owner moves focus to and from it.
  final FocusNode? focusNode;

  /// Shown in the copied report.
  final String appVersion;

  /// The time the quality badge is judged at (tests); defaults to now.
  final DateTime Function()? clock;

  /// Frosts what lies under the HUD. Off when the video is not part of Flutter's picture
  /// (a native surface below the window) or on TV: the blur would only cost GPU time there,
  /// so the card uses a denser fill instead.
  final bool blur;

  static const _mib = 1024 * 1024;

  static const _orangeRed = Color(0xFFFF7A45);
  static const _red = Color(0xFFFF5A5F);
  static const _decodeColor = Color(0xFF7AB8FF);
  static const _renderColor = Color(0xFFC79BFF);

  /// `HEVC`, `E-AC-3`, ... for a codec id.
  static String codecName(String codec) => switch (codec.toLowerCase()) {
    '' => '',
    'h264' || 'avc' || 'avc1' => 'H.264',
    'hevc' || 'h265' => 'HEVC',
    'av1' => 'AV1',
    'vp9' => 'VP9',
    'vp8' => 'VP8',
    'eac3' || 'e-ac-3' => 'E-AC-3',
    'ac3' || 'ac-3' => 'AC-3',
    'aac' => 'AAC',
    'truehd' => 'TrueHD',
    'dts' => 'DTS',
    'flac' => 'FLAC',
    'opus' => 'Opus',
    'mp3' => 'MP3',
    'vorbis' => 'Vorbis',
    'pcm' => 'PCM',
    'pgs' || 'hdmv_pgs_subtitle' => 'PGS',
    'srt' || 'subrip' => 'SRT',
    'ass' || 'ssa' => 'ASS',
    'webvtt' || 'vtt' => 'WebVTT',
    final other => other.toUpperCase(),
  };

  static String channelsLabel(int channels) => switch (channels) {
    <= 0 => '',
    1 => 'Mono',
    2 => 'Stereo',
    6 => '5.1',
    8 => '7.1',
    final n => '$n ch',
  };

  static String sampleRateLabel(int hz) {
    if (hz <= 0) return '';
    final khz = hz / 1000;
    return khz == khz.roundToDouble()
        ? '${khz.round()} kHz'
        : '${khz.toStringAsFixed(1)} kHz';
  }

  static String engineLine(RustPlayerState s) {
    final engine = s.zeroCopyActive
        ? 'Pure Rust (Zero-Copy DMA-BUF)'
        : 'Pure Rust (CPU)';
    final decoder = s.hwdec.isNotEmpty
        ? s.hwdec
        : (s.codec.isEmpty ? 'starting' : 'software');
    return '$engine · $decoder';
  }

  static String videoLine(RustPlayerState s) => [
    if (s.width > 0 && s.height > 0) '${s.width}×${s.height}',
    if (s.codec.isNotEmpty) codecName(s.codec),
    if (s.pixelFormat.isNotEmpty) s.pixelFormat.toUpperCase(),
    switch (s.transfer) {
      RustTransfer.pq => 'HDR (PQ)',
      RustTransfer.hlg => 'HDR (HLG)',
      RustTransfer.sdr => 'SDR',
    },
    ?peakLabel(s),
  ].join(' · ');

  /// `peak 640 nit`: the HDR peak the engine measures live (null for SDR or none measured).
  static String? peakLabel(RustPlayerState s) {
    final peak = s.detectedPeakNits;
    if (peak == null || !s.transfer.hdr) return null;
    return 'peak ${peak.round()} nit';
  }

  static String audioLine(RustPlayerState s) {
    final track = s.selectedAudio;
    if (track == null) return s.audioTracks.isEmpty ? 'None' : 'Starting';
    final parts = [
      codecName(track.codec),
      channelsLabel(track.channels),
      sampleRateLabel(track.sampleRate),
      if (track.language.isNotEmpty) track.language,
    ].where((p) => p.isNotEmpty);
    return parts.isEmpty ? 'Track ${track.id}' : parts.join(' · ');
  }

  static String signedMs(double ms) =>
      '${ms >= 0 ? '+' : '−'}${ms.abs().toStringAsFixed(1)} ms';

  static String mib(int bytes) =>
      (bytes / _mib).toStringAsFixed(bytes >= 100 * _mib ? 0 : 1);

  static String mbps(int bytesPerSecond) =>
      '${(bytesPerSecond * 8 / 1e6).toStringAsFixed(1)} Mbps';

  static String subtitleLine(RustPlayerState s) {
    if (s.subtitleBitmapId != 0) return 'PGS bitmap (on screen)';
    if (!s.subtitleEnabled) return 'Off';
    if (s.usingExternalSubtitle) return 'External file';
    final track = s.selectedSubtitle;
    if (track == null) return 'None';
    return [
      codecName(track.codec),
      if (track.language.isNotEmpty) track.language,
      if (track.title.isNotEmpty) track.title,
    ].where((p) => p.isNotEmpty).join(' · ');
  }

  /// `Buffering · buf 4.2s`, `buf 12.0s`, or empty before anything is read ahead.
  static String bufferLine(RustPlayerState s) => [
    if (s.buffering) 'Buffering',
    if (s.bufferedAheadSecs > 0 || s.buffering)
      'buf ${s.bufferedAheadSecs.toStringAsFixed(1)}s',
  ].join(' · ');

  static List<String> dspBadges(RustAudioDsp dsp) => [
    if (dsp.dialogueBoostDb != 0)
      'Dialogue ${dsp.dialogueBoostDb > 0 ? '+' : '−'}'
          '${dsp.dialogueBoostDb.abs().toStringAsFixed(dsp.dialogueBoostDb == dsp.dialogueBoostDb.roundToDouble() ? 0 : 1)}dB',
    if (dsp.nightMode) 'Night Mode',
    if (dsp.spatialAudio) 'Spatial',
  ];

  /// The quality badge's colour: green, amber, orange-red, red.
  static Color qualityColor(RustQualityLevel q) => switch (q) {
    RustQualityLevel.smooth => VeyloColors.hwGreen,
    RustQualityLevel.minorJudder => VeyloColors.amber,
    RustQualityLevel.dropping => _orangeRed,
    RustQualityLevel.stalled => _red,
  };

  /// `FPS 23.98→23.97` (source → screen), or the measured rate alone without diagnostics.
  static String fpsLabel(RustPlayerState s, RustDiagnostics? d) {
    final input = d?.contentFps ?? 0;
    final presented = d?.present.presentedFps ?? 0;
    final output = presented > 0 ? presented : s.fps;
    String f(double v) => v > 0 ? v.toStringAsFixed(2) : '–';
    if (input <= 0) return 'FPS ${f(output)}';
    return 'FPS ${f(input)}→${f(output)}';
  }

  /// Frames lost to timing or the display (the engine's dropped count without diagnostics).
  static int dropTotal(RustPlayerState s, RustDiagnostics? d) =>
      d?.qualityDrops ?? s.droppedFrames;

  /// `HDR PQ→SDR 203n`, `PQ pass`, `DV P5→SDR`, `SDR`: what happens to the picture's colour.
  static String colorSummary(RustPlayerState s, RustDiagnostics? d) {
    if (d == null) {
      return switch (s.transfer) {
        RustTransfer.pq => 'HDR PQ',
        RustTransfer.hlg => 'HDR HLG',
        RustTransfer.sdr => 'SDR',
      };
    }
    final src = d.source;
    final r = d.render;
    final outHdr = d.surface.hdrActive;
    if (src.dolbyVision) {
      final dv = src.primaries == 'dv_ipt' ? 'DV P5' : 'DV';
      return outHdr ? '$dv→HDR' : '$dv→SDR';
    }
    final transfer = src.hdr
        ? src.transfer
        : (s.transfer.hdr ? s.transfer.name : 'sdr');
    if (transfer == 'sdr') return r.outputGamut == 'p3' ? 'SDR P3' : 'SDR';
    final name = transfer.toUpperCase();
    if (r.passthrough) return '$name pass';
    if (outHdr) return 'HDR $name→${d.surface.transfer.toUpperCase()}';
    final target = r.targetNits > 0 ? ' ${r.targetNits.round()}n' : '';
    return 'HDR $name→SDR$target';
  }

  /// `4.2` / `120` ms without the unit.
  static String msValue(double v) =>
      v >= 100 ? '${v.round()}' : v.toStringAsFixed(1);

  static String primariesLabel(String p) => switch (p) {
    'bt601' => 'BT.601',
    'bt2020' => 'BT.2020',
    'dv_ipt' => 'DV IPT',
    _ => 'BT.709',
  };

  static String transferLabel(String t) => switch (t) {
    'pq' => 'PQ',
    'hlg' => 'HLG',
    _ => 'SDR',
  };

  static String gamutLabel(String g) => g == 'p3' ? 'P3' : 'BT.709';

  static String toneMapLabel(String t) => switch (t) {
    'spline' => 'Spline',
    'bt2390' => 'BT.2390',
    'hable' => 'Hable',
    'reinhard' => 'Reinhard',
    _ => 'None',
  };

  /// `DMA-BUF nv12`, `CPU upload`, `None`; Android's AHardwareBuffer paths
  /// by name.
  static String renderPathLabel(String path) {
    switch (path) {
      case 'dmabuf_ahb_yuv':
        return 'Zero-copy (AHardwareBuffer, YUV)';
      case 'dmabuf_ahb_driver':
        return 'Zero-copy (AHardwareBuffer, driver YUV)';
    }
    if (path.startsWith('dmabuf')) {
      final rest = path.substring(6).replaceAll('_', ' ').trim();
      return rest.isEmpty ? 'DMA-BUF' : 'DMA-BUF $rest';
    }
    return switch (path) {
      'mediacodec_surface' => 'Direct to display (MediaCodec surface)',
      'cpu_upload' => 'CPU upload',
      'none' => 'None',
      _ => 'Other',
    };
  }

  static String fallbackReasonLabel(String reason) => switch (reason) {
    'session_dead' => 'HW session died',
    'initial_failures' => 'HW failed at start',
    'no_software_decoder' => 'No software decoder',
    _ => 'None',
  };

  static String causeLabel(String cause) => switch (cause) {
    'video' => 'Video',
    'audio' => 'Audio',
    'network' => 'Network',
    _ => 'None',
  };

  @override
  State<RustStatsHud> createState() => _RustStatsHudState();
}

class _RustStatsHudState extends State<RustStatsHud> {
  late bool _localExpanded = widget.initialExpanded;
  late RustHudTab _tab = widget.initialTab;
  FocusNode? _ownFocus;
  final FocusNode _copyFocus = FocusNode(debugLabel: 'Copy Report');
  bool _focused = false;
  String? _copyStatus;
  Timer? _copyTimer;

  FocusNode get _focusNode =>
      widget.focusNode ?? (_ownFocus ??= FocusNode(debugLabel: 'Stats HUD'));

  bool get _expanded => widget.expanded ?? _localExpanded;

  bool get _classic =>
      widget.diagnosticsListenable == null && widget.historyListenable == null;

  @override
  void dispose() {
    _copyTimer?.cancel();
    _ownFocus?.dispose();
    _copyFocus.dispose();
    super.dispose();
  }

  void _toggleExpanded() {
    final next = !_expanded;
    if (widget.expanded == null) setState(() => _localExpanded = next);
    widget.onToggleExpanded?.call();
    // With its own focus node the HUD moves focus itself; an owner's node is the owner's job.
    if (widget.focusNode != null) return;
    if (next) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _focusNode.requestFocus();
      });
    } else if (_focusNode.hasFocus) {
      _focusNode.unfocus(
        disposition: UnfocusDisposition.previouslyFocusedChild,
      );
    }
  }

  void _stepTab(int delta) {
    const tabs = RustHudTab.values;
    setState(
      () => _tab = tabs[(_tab.index + delta + tabs.length) % tabs.length],
    );
  }

  RustQualityLevel _quality() {
    final s = widget.state;
    final h = widget.historyListenable?.value;
    if (h == null) {
      return s.buffering && !s.paused
          ? RustQualityLevel.stalled
          : RustQualityLevel.smooth;
    }
    return classifyQuality(
      h,
      playing: s.playing,
      buffering: s.buffering,
      paused: s.paused,
      now: widget.clock?.call(),
    );
  }

  Future<void> _copyReport() async {
    final report = buildRedactedDiagnosticReport(
      stats: widget.state,
      diag: widget.diagnosticsListenable?.value,
      quality: _quality(),
      appVersion: widget.appVersion,
    );
    String status;
    try {
      await Clipboard.setData(ClipboardData(text: report));
      status = 'Copied';
    } catch (_) {
      status = 'Copy failed';
    }
    if (!mounted) return;
    setState(() => _copyStatus = status);
    _copyTimer?.cancel();
    _copyTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _copyStatus = null);
    });
  }

  KeyEventResult _onKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    final k = event.logicalKey;
    final down = event is KeyDownEvent;
    if (down &&
        (k == LogicalKeyboardKey.select ||
            k == LogicalKeyboardKey.enter ||
            k == LogicalKeyboardKey.numpadEnter ||
            k == LogicalKeyboardKey.gameButtonA)) {
      if (_copyFocus.hasPrimaryFocus) {
        unawaited(_copyReport());
      } else {
        _toggleExpanded();
      }
      return KeyEventResult.handled;
    }
    if (!_expanded) return KeyEventResult.ignored;
    if (k == LogicalKeyboardKey.arrowLeft ||
        k == LogicalKeyboardKey.arrowRight) {
      _stepTab(k == LogicalKeyboardKey.arrowRight ? 1 : -1);
      return KeyEventResult.handled;
    }
    if (down && k == LogicalKeyboardKey.arrowDown && node.hasPrimaryFocus) {
      _copyFocus.requestFocus();
      return KeyEventResult.handled;
    }
    if (down && k == LogicalKeyboardKey.arrowUp && _copyFocus.hasPrimaryFocus) {
      node.requestFocus();
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    // Its own layer: the HUD redraws on every poll without dirtying the player's controls.
    if (_classic) return RepaintBoundary(child: _buildClassic());
    return RepaintBoundary(
      child: Focus(
        focusNode: _focusNode,
        onKeyEvent: _onKey,
        onFocusChange: (focused) => setState(() => _focused = focused),
        child: ListenableBuilder(
          listenable: Listenable.merge([
            ?widget.diagnosticsListenable,
            ?widget.historyListenable,
          ]),
          builder: (context, _) => _buildHud(context),
        ),
      ),
    );
  }

  // ---------------------------------------------------------------- quality HUD

  Widget _buildHud(BuildContext context) {
    final s = widget.state;
    final d = widget.diagnosticsListenable?.value;
    final h = widget.historyListenable?.value;
    final expanded = _expanded;
    final screenHeight = MediaQuery.maybeSizeOf(context)?.height;
    final bodyMax = screenHeight == null
        ? 360.0
        : (screenHeight * 0.55).clamp(180.0, 440.0);
    return ConstrainedBox(
      constraints: BoxConstraints(
        maxWidth: expanded ? math.max(widget.maxWidth, 440) : widget.maxWidth,
      ),
      child: _Glass(
        blur: widget.blur,
        focused: _focused,
        child: Padding(
          padding: EdgeInsets.fromLTRB(10, 8, 8, expanded ? 10 : 8),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              _compactBar(s, d, _quality(), expanded),
              if (expanded) ...[
                const SizedBox(height: 8),
                _tabBar(),
                const SizedBox(height: 8),
                ConstrainedBox(
                  constraints: BoxConstraints(maxHeight: bodyMax),
                  child: SingleChildScrollView(
                    child: switch (_tab) {
                      RustHudTab.timing => _timingTab(d, h),
                      RustHudTab.drops => _dropsTab(s, d),
                      RustHudTab.buffers => _buffersTab(s, d),
                      RustHudTab.pipeline => _pipelineTab(s, d),
                    },
                  ),
                ),
                const SizedBox(height: 8),
                _footer(),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _compactBar(
    RustPlayerState s,
    RustDiagnostics? d,
    RustQualityLevel q,
    bool expanded,
  ) {
    final hw = d?.decoder.hw ?? s.hardwareDecoding;
    final fellBack = d?.decoder.fellBack ?? false;
    final drops = RustStatsHud.dropTotal(s, d);
    return GestureDetector(
      onTap: _toggleExpanded,
      behavior: HitTestBehavior.opaque,
      child: Semantics(
        button: true,
        label: expanded ? 'Compact stats' : 'Expand stats',
        child: Row(
          children: [
            Expanded(
              child: Wrap(
                spacing: 6,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  _QualityBadge(q),
                  _metric(RustStatsHud.fpsLabel(s, d)),
                  _metric(
                    'Drops $drops',
                    color: drops > 0 ? VeyloColors.amber : null,
                  ),
                  _metric('Buf ${s.bufferedAheadSecs.toStringAsFixed(1)}s'),
                  _chip(
                    hw ? 'HW' : 'SW',
                    fellBack
                        ? VeyloColors.amber
                        : hw
                        ? VeyloColors.hwGreen
                        : VeyloColors.dust,
                  ),
                  _metric(RustStatsHud.colorSummary(s, d)),
                ],
              ),
            ),
            const SizedBox(width: 4),
            RotatedBox(
              quarterTurns: expanded ? 2 : 0,
              child: const VeyloIcon(
                'Chevron',
                size: 16,
                color: VeyloColors.dust,
              ),
            ),
            if (widget.onClose != null)
              GestureDetector(
                onTap: widget.onClose,
                behavior: HitTestBehavior.opaque,
                child: Semantics(
                  button: true,
                  label: 'Close stats',
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(6, 2, 2, 2),
                    child: Text(
                      '✕',
                      style: VeyloText.ui(12, color: VeyloColors.dust),
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }

  Widget _tabBar() => Row(
    children: [
      for (final t in RustHudTab.values)
        Expanded(
          child: GestureDetector(
            onTap: () => setState(() => _tab = t),
            behavior: HitTestBehavior.opaque,
            child: Semantics(
              button: true,
              selected: t == _tab,
              label: '${t.label} tab',
              excludeSemantics: true,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 2),
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    color: t == _tab
                        ? VeyloColors.amber.withValues(alpha: 0.16)
                        : const Color(0x0AFFFFFF),
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(
                      color: t == _tab && _focused
                          ? VeyloColors.amber.withValues(alpha: 0.7)
                          : const Color(0x00000000),
                    ),
                  ),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 5),
                    child: Text(
                      t.label,
                      textAlign: TextAlign.center,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: VeyloText.ui(
                        11,
                        weight: t == _tab ? 700 : 500,
                        color: t == _tab ? VeyloColors.amber : VeyloColors.dust,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
    ],
  );

  Widget _footer() => Wrap(
    spacing: 6,
    runSpacing: 6,
    crossAxisAlignment: WrapCrossAlignment.center,
    children: [
      _HudButton(
        label: 'Compact',
        icon: 'Chevron',
        flipIcon: true,
        onTap: _toggleExpanded,
      ),
      Focus(
        focusNode: _copyFocus,
        onFocusChange: (_) => setState(() {}),
        child: _HudButton(
          label: 'Copy Report',
          icon: 'Copy',
          focused: _copyFocus.hasPrimaryFocus,
          onTap: () => unawaited(_copyReport()),
        ),
      ),
      if (_copyStatus case final status?)
        _chip(
          status,
          status == 'Copied' ? VeyloColors.hwGreen : VeyloColors.amber,
        ),
      if (_focused)
        Text(
          '← → tabs · ↓ copy',
          maxLines: 1,
          style: VeyloText.ui(10, color: VeyloColors.dust),
        ),
    ],
  );

  Widget _noDiagnostics() => Padding(
    padding: const EdgeInsets.symmetric(vertical: 6),
    child: Text(
      'No detailed diagnostics from the native player yet.',
      style: VeyloText.ui(11, color: VeyloColors.dust),
    ),
  );

  Widget _timingTab(RustDiagnostics? d, RustDiagHistory? h) {
    if (d == null) return _noDiagnostics();
    final budget = d.contentFrameMs;
    final refresh = d.present.refreshMs;
    final p = d.present;
    final interval = p.effectiveInterval;
    final hasDisplay = p.displayIntervalMs?.hasData ?? false;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        if (h != null) ...[
          _chartTitle(
            hasDisplay ? 'Frame interval (display)' : 'Frame interval (swap)',
            [
              (VeyloColors.hwGreen, 'interval'),
              if (budget > 0)
                (VeyloColors.amber, 'frame ${RustStatsHud.msValue(budget)}'),
              if (refresh > 0)
                (VeyloColors.dust, 'refresh ${RustStatsHud.msValue(refresh)}'),
            ],
          ),
          _Sparkline(
            series: [h.intervalMs],
            colors: const [VeyloColors.hwGreen],
            guides: [
              if (budget > 0) (budget, VeyloColors.amber),
              if (refresh > 0) (refresh, VeyloColors.dust),
            ],
            version: h.version,
          ),
          const SizedBox(height: 8),
          _chartTitle('Decode + render', [
            (RustStatsHud._decodeColor, 'decode'),
            (RustStatsHud._renderColor, 'render'),
            if (budget > 0) (VeyloColors.amber, 'budget'),
          ]),
          _Sparkline(
            series: [h.decodeMs, h.renderMs],
            colors: const [
              RustStatsHud._decodeColor,
              RustStatsHud._renderColor,
            ],
            guides: [if (budget > 0) (budget, VeyloColors.amber)],
            version: h.version,
          ),
          const SizedBox(height: 8),
        ],
        _statsHeader(),
        _statsRow('Decode', d.decodeMs),
        _statsRow('Late', d.lateMs, warnOver: 20),
        _statsRow('Render CPU', d.render.ms, warnOver: budget),
        if (d.render.gpuMs case final gpu?)
          _statsRow('Render GPU', gpu, warnOver: budget),
        _statsRow('Swap', p.swapMs),
        _statsRow('Interval', interval),
        if (p.latencyMs case final latency?)
          _statsRow(p.estimated ? 'Latency (est.)' : 'Latency', latency),
      ],
    );
  }

  Widget _dropsTab(RustPlayerState s, RustDiagnostics? d) {
    if (d == null) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          _line(
            'Frames',
            '${s.decodedFrames} decoded / ${s.droppedFrames} dropped',
          ),
          _noDiagnostics(),
        ],
      );
    }
    final r = d.rebuffer;
    String count(int n) => '$n';
    String ms(double? v) => v == null ? '–' : '${RustStatsHud.msValue(v)} ms';
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        _section('Dropped frames'),
        _pairs([
          ('Sync late', count(d.drops.lateSync), d.drops.lateSync > 0),
          (
            'Host overflow',
            count(d.drops.hostOverflow),
            d.drops.hostOverflow > 0,
          ),
          ('Superseded', count(d.present.superseded), d.present.superseded > 0),
          (
            'Compositor discarded',
            count(d.present.discarded),
            d.present.discarded > 0,
          ),
          ('Decode err', count(d.drops.decodeError), d.drops.decodeError > 0),
          (
            'Fallback flush',
            count(d.drops.fallbackFlush),
            d.drops.fallbackFlush > 0,
          ),
          ('Preroll', count(d.drops.prerollDiscarded), false),
        ]),
        _section('Rebuffering'),
        _pairs([
          ('Count', count(r.count), r.count > 0),
          ('Total', ms(r.totalMs), false),
          ('Current', ms(r.currentMs), r.currentMs > 0),
          ('Last cause', RustStatsHud.causeLabel(r.lastCause), false),
          ('Startup', ms(r.startupMs), false),
          ('Last seek', ms(r.lastSeekMs), false),
          (
            'Reconnects',
            '${r.reconnectSuccesses}/${r.reconnectAttempts}',
            r.reconnectAttempts > r.reconnectSuccesses,
          ),
        ]),
        _section('Cadence'),
        _pairs([
          (
            'Irregular holds',
            count(d.present.irregularHolds),
            d.present.irregularHolds > 0,
          ),
          (
            'Swap blocked',
            count(d.present.swapBlocked),
            d.present.swapBlocked > 0,
          ),
        ]),
      ],
    );
  }

  Widget _buffersTab(RustPlayerState s, RustDiagnostics? d) {
    final http = s.httpStats;
    final q = d?.queues;
    final a = d?.audio;
    final n = d?.net;
    String ms(double v) => '${RustStatsHud.msValue(v)} ms';
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        if (q != null) ...[
          _meter(
            'Video queue',
            q.video.toDouble(),
            q.videoMax.toDouble(),
            '${q.video}/${q.videoMax}',
          ),
          _meter(
            'Pending packets',
            q.pendingPackets.toDouble(),
            q.pendingMax.toDouble(),
            '${q.pendingPackets}/${q.pendingMax}',
          ),
          _meter(
            'Audio buffer',
            q.audioMs,
            q.audioHighWaterMs,
            '${q.audioMs.round()} / ${q.audioHighWaterMs.round()} ms',
          ),
          _meter(
            'HTTP ahead',
            q.httpAheadSecs,
            math.max(30, q.httpAheadSecs),
            '${q.httpAheadSecs.toStringAsFixed(1)} s',
          ),
        ] else
          _meter(
            'Read ahead',
            s.bufferedAheadSecs,
            math.max(30, s.bufferedAheadSecs),
            '${s.bufferedAheadSecs.toStringAsFixed(1)} s',
          ),
        _section('Network'),
        _pairs([
          if (http != null) ...[
            ('Throughput', RustStatsHud.mbps(http.throughputBps), false),
            ('Cache hits', '${http.diskHits}', false),
            (
              'RAM cache',
              '${RustStatsHud.mib(http.ramCachedBytes)} MiB',
              false,
            ),
          ],
          if (n != null) ...[
            ('Retries', '${n.retries}', n.retries > 0),
            ('Resets', '${n.connectionResets}', n.connectionResets > 0),
            (
              'Read stalls',
              '${n.readStalls} · ${ms(n.readStallMs)}',
              n.readStalls > 0,
            ),
            ('Failed', '${n.failedRequests}', n.failedRequests > 0),
          ],
        ]),
        if (http == null && n == null)
          _line('Source', 'Local file or no network data'),
        if (a != null) ...[
          _section('Audio output'),
          _pairs([
            (
              'Underruns',
              '${a.underruns} · ${ms(a.underrunMs)}',
              a.underruns > 0,
            ),
            ('Short callbacks', '${a.shortCallbacks}', a.shortCallbacks > 0),
            ('Clock snaps', '${a.clockSnaps}', a.clockSnaps > 0),
            ('Gap fills', '${a.gapFills} · ${ms(a.gapFillMs)}', a.gapFills > 0),
            ('Device latency', ms(a.deviceLatencyMs), false),
            ('Output latency', ms(a.outputLatencyMs), false),
            (
              'Near-xruns',
              '${a.serverNearUnderruns}',
              a.serverNearUnderruns > 0,
            ),
            ('Callback p95', ms(a.callbackIntervalMs.p95), false),
          ]),
        ],
        if (d == null) _noDiagnostics(),
      ],
    );
  }

  Widget _pipelineTab(RustPlayerState s, RustDiagnostics? d) {
    final src = d?.source;
    final dec = d?.decoder;
    final r = d?.render;
    final p = d?.present;
    final sf = d?.surface;
    final badges = RustStatsHud.dspBadges(s.audioDsp);
    final pixel = s.pixelFormat.isEmpty ? null : s.pixelFormat.toUpperCase();
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        _Stage(
          title: 'Source',
          children: [
            _line(
              'Video',
              [
                if (s.codec.isNotEmpty) RustStatsHud.codecName(s.codec),
                if (s.width > 0 && s.height > 0) '${s.width}×${s.height}',
              ].join(' · '),
            ),
            _line(
              'Format',
              [if (src != null) '${src.bitDepth}-bit', ?pixel].join(' · '),
            ),
            if (src != null) ...[
              _line(
                'Colour',
                '${src.range == 'full' ? 'Full' : 'Limited'} · '
                    '${RustStatsHud.primariesLabel(src.primaries)} · '
                    '${RustStatsHud.transferLabel(src.transfer)}',
              ),
              if (src.maxCll > 0 || src.maxFall > 0 || src.masteringMaxNits > 0)
                _line(
                  'HDR meta',
                  'MaxCLL ${src.maxCll.round()} · MaxFALL ${src.maxFall.round()} · '
                      'Mastering ${src.masteringMaxNits.round()} nits',
                ),
              if (src.dolbyVision) _line('Dolby Vision', 'Yes', accent: true),
            ] else
              _line('Colour', RustStatsHud.colorSummary(s, null)),
          ],
        ),
        _Stage(
          title: 'Decoder',
          children: [
            _line(
              'Engine',
              RustStatsHud.engineLine(s),
              accent: s.zeroCopyActive,
            ),
            if (dec != null) ...[
              _line(
                'Backend',
                dec.hw
                    ? 'Hardware${s.hwdec.isEmpty ? '' : ' (${s.hwdec})'}'
                    : 'Software',
                accent: dec.hw,
                warn: dec.fellBack,
              ),
              _line(
                'HW faults',
                '${dec.hwFaults} · ${dec.initialHwFailures} at start',
                warn: dec.hwFaults > 0,
              ),
              if (dec.fellBack)
                _line(
                  'Fallback',
                  '${RustStatsHud.fallbackReasonLabel(dec.fallbackReason)} at '
                      '${dec.fallbackAtSecs.toStringAsFixed(1)} s '
                      '(after ${dec.fallbackAfterFrames} frames)',
                  warn: true,
                ),
              if (dec.zcTight) _line('Zero-copy', 'Surfaces tight', warn: true),
            ],
          ],
        ),
        if (r != null)
          _Stage(
            title: 'Renderer',
            children: [
              _line(
                'Import',
                RustStatsHud.renderPathLabel(r.path),
                accent: r.zeroCopy,
              ),
              _line(
                'Tone map',
                r.passthrough
                    ? 'Passthrough'
                    : '${RustStatsHud.toneMapLabel(r.toneMap)}'
                          '${r.targetNits > 0 ? ' · target ${r.targetNits.round()} nits' : ''}',
              ),
              if (r.sourcePeakNits > 0 || r.detectedPeakNits != null)
                _line(
                  'Peak',
                  '${[if (r.sourcePeakNits > 0) 'source ${r.sourcePeakNits.round()}', if (r.detectedPeakNits case final peak?) 'detected ${peak.round()}'].join(' · ')} nits',
                ),
              _line(
                'Gamut',
                '${RustStatsHud.gamutLabel(r.outputGamut)}${r.perceptualGamut ? ' · perceptual' : ''}',
              ),
              _line('Upload', r.tenBitUpload ? '10-bit' : '8-bit'),
              if (r.errors > 0) _line('Errors', '${r.errors}', warn: true),
            ],
          ),
        if (p != null && sf != null)
          _Stage(
            title: 'Surface',
            children: [
              _line(
                'Present',
                '${switch (p.path) {
                  'x11_texture' => 'X11 texture',
                  'wayland' => 'Wayland',
                  'macos_layer' => 'macOS layer',
                  'windows_window' => 'Windows D3D11',
                  'android_surface' => 'Android Surface',
                  'windows_texture' => 'Windows texture',
                  _ => 'None',
                }} · ${sf.depth}-bit',
              ),
              _line(
                'Colour mgmt',
                sf.colorManagement
                    ? (p.path == 'wayland'
                          ? 'wp_color_management on'
                          : 'Active')
                    : 'Off',
                accent: sf.colorManagement,
              ),
              _line(
                'Feedback',
                p.feedback ? 'wp_presentation on' : 'Off (estimated)',
                accent: p.feedback,
                warn: !p.feedback,
              ),
              _line(
                'Output',
                [
                  if (sf.hdrActive)
                    'HDR ${RustStatsHud.transferLabel(sf.transfer)}'
                        '${sf.peakNits > 0 ? ' ${sf.peakNits.round()} nits' : ''}'
                  else
                    'SDR',
                  if (sf.p3Active) 'P3',
                ].join(' · '),
                accent: sf.hdrActive || sf.p3Active,
              ),
              _line(
                'Display',
                [
                  if (sf.canPq) 'PQ',
                  if (sf.canHlg) 'HLG',
                  if (sf.canP3) 'P3',
                  if (sf.wideGamut) 'Wide gamut',
                ].join(' · ').ifEmpty('SDR only'),
              ),
              if (sf.rejectedDescriptions > 0)
                _line(
                  'Rejected',
                  '${sf.rejectedDescriptions} descriptions',
                  warn: true,
                ),
            ],
          ),
        if (d == null) _noDiagnostics(),
        _Stage(
          title: 'Audio and subtitles',
          last: true,
          children: [
            _line('Track', RustStatsHud.audioLine(s)),
            if (s.audioError case final error?)
              _line('Problem', redactReason(error), warn: true),
            _line(
              'A/V sync',
              s.audioDelaySecs != 0
                  ? '${RustStatsHud.signedMs(s.audioSyncOffsetMs)} · delay ${RustStatsHud.signedMs(s.audioDelaySecs * 1000)}'
                  : RustStatsHud.signedMs(s.audioSyncOffsetMs),
            ),
            if (badges.isNotEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 2, bottom: 2, left: 96),
                child: Wrap(
                  spacing: 4,
                  runSpacing: 4,
                  children: [for (final b in badges) _badge(b)],
                ),
              ),
            _line('Subtitles', RustStatsHud.subtitleLine(s)),
          ],
        ),
      ],
    );
  }

  Widget _chartTitle(String title, List<(Color, String)> legend) => Padding(
    padding: const EdgeInsets.only(bottom: 3),
    child: Wrap(
      spacing: 8,
      runSpacing: 2,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        Text(
          title,
          style: VeyloText.ui(10.5, weight: 700, color: VeyloColors.bone),
        ),
        for (final (color, label) in legend)
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              SizedBox(
                width: 8,
                height: 2,
                child: DecoratedBox(decoration: BoxDecoration(color: color)),
              ),
              const SizedBox(width: 3),
              Text(
                label,
                style: VeyloText.ui(
                  9.5,
                  color: VeyloColors.dust,
                  tabular: true,
                ),
              ),
            ],
          ),
      ],
    ),
  );

  static const _cell = 52.0;

  Widget _statsHeader() => Padding(
    padding: const EdgeInsets.only(bottom: 2),
    child: Row(
      children: [
        Expanded(
          child: Text('ms', style: VeyloText.ui(9.5, color: VeyloColors.dust)),
        ),
        for (final h in const ['p50', 'p95', 'max'])
          SizedBox(
            width: _cell,
            child: Text(
              h,
              textAlign: TextAlign.right,
              style: VeyloText.ui(
                9.5,
                weight: 700,
                letterSpacing: 0.6,
                color: VeyloColors.dust,
              ),
            ),
          ),
      ],
    ),
  );

  Widget _statsRow(String label, RustWindowStats w, {double warnOver = 0}) {
    String v(double x) => w.hasData ? RustStatsHud.msValue(x) : '–';
    Color c(double x) => w.hasData && warnOver > 0 && x > warnOver
        ? VeyloColors.amber
        : VeyloColors.bone;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 1),
      child: Row(
        children: [
          Expanded(
            child: Text(
              label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: VeyloText.ui(11, color: VeyloColors.dust),
            ),
          ),
          for (final x in [w.p50, w.p95, w.max])
            SizedBox(
              width: _cell,
              child: Text(
                v(x),
                textAlign: TextAlign.right,
                style: VeyloText.ui(
                  11,
                  weight: 600,
                  tabular: true,
                  color: c(x),
                ),
              ),
            ),
        ],
      ),
    );
  }

  /// Label/value pairs two to a row.
  Widget _pairs(List<(String, String, bool)> items) {
    Widget cell((String, String, bool) item) => Row(
      children: [
        Expanded(
          child: Text(
            item.$1,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: VeyloText.ui(11, color: VeyloColors.dust),
          ),
        ),
        const SizedBox(width: 4),
        Text(
          item.$2,
          maxLines: 1,
          style: VeyloText.ui(
            11,
            weight: 600,
            tabular: true,
            color: item.$3 ? VeyloColors.amber : VeyloColors.bone,
          ),
        ),
      ],
    );
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        for (var i = 0; i < items.length; i += 2)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 1),
            child: Row(
              children: [
                Expanded(child: cell(items[i])),
                const SizedBox(width: 14),
                Expanded(
                  child: i + 1 < items.length
                      ? cell(items[i + 1])
                      : const SizedBox.shrink(),
                ),
              ],
            ),
          ),
      ],
    );
  }

  Widget _meter(String label, double value, double max, String text) {
    final fill = max > 0 ? (value / max).clamp(0.0, 1.0) : 0.0;
    final color = fill >= 0.98
        ? VeyloColors.amber
        : fill <= 0.05
        ? RustStatsHud._orangeRed
        : VeyloColors.hwGreen;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 3),
      child: Row(
        children: [
          SizedBox(
            width: 104,
            child: Text(
              label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: VeyloText.ui(11, color: VeyloColors.dust),
            ),
          ),
          Expanded(
            child: ClipRRect(
              borderRadius: BorderRadius.circular(3),
              child: SizedBox(
                height: 6,
                child: Stack(
                  fit: StackFit.expand,
                  children: [
                    const DecoratedBox(
                      decoration: BoxDecoration(color: Color(0x1FFFFFFF)),
                    ),
                    FractionallySizedBox(
                      alignment: Alignment.centerLeft,
                      widthFactor: fill,
                      child: DecoratedBox(
                        decoration: BoxDecoration(color: color),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
          SizedBox(
            width: 96,
            child: Text(
              text,
              textAlign: TextAlign.right,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: VeyloText.ui(11, weight: 600, tabular: true),
            ),
          ),
        ],
      ),
    );
  }

  Widget _metric(String text, {Color? color}) => Text(
    text,
    maxLines: 1,
    style: VeyloText.ui(
      11,
      weight: 600,
      tabular: true,
      color: color ?? VeyloColors.bone,
    ),
  );

  Widget _chip(String text, Color color) => DecoratedBox(
    decoration: BoxDecoration(
      color: color.withValues(alpha: 0.16),
      borderRadius: BorderRadius.circular(6),
    ),
    child: Padding(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
      child: Text(text, style: VeyloText.ui(10, weight: 700, color: color)),
    ),
  );

  // ---------------------------------------------------------------- classic panel

  Widget _buildClassic() {
    final s = widget.state;
    final onClose = widget.onClose;
    final http = s.httpStats;
    final badges = RustStatsHud.dspBadges(s.audioDsp);
    final fps = s.fps > 0 ? '${s.fps.toStringAsFixed(2)} fps · ' : '';
    final buffer = RustStatsHud.bufferLine(s);
    final panel = ConstrainedBox(
      constraints: BoxConstraints(maxWidth: widget.maxWidth),
      child: _Glass(
        blur: widget.blur,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(14, 10, 10, 12),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      'Stats for nerds',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: VeyloText.ui(
                        12,
                        weight: 700,
                        color: VeyloColors.amber,
                      ),
                    ),
                  ),
                  if (s.buffering)
                    Padding(
                      padding: const EdgeInsets.only(right: 6),
                      child: _badge('Buffering', warn: true),
                    ),
                  if (onClose != null)
                    GestureDetector(
                      onTap: onClose,
                      behavior: HitTestBehavior.opaque,
                      child: Semantics(
                        button: true,
                        label: 'Close stats',
                        child: Padding(
                          padding: const EdgeInsets.all(4),
                          child: Text(
                            '✕',
                            style: VeyloText.ui(12, color: VeyloColors.dust),
                          ),
                        ),
                      ),
                    ),
                ],
              ),
              const SizedBox(height: 6),
              _section('Engine'),
              _line(
                'Player',
                RustStatsHud.engineLine(s),
                accent: s.zeroCopyActive,
                labelWidth: 76,
              ),
              _section('Video'),
              _line('Picture', RustStatsHud.videoLine(s), labelWidth: 76),
              _line(
                'Frames',
                '$fps${s.decodedFrames} decoded / ${s.droppedFrames} dropped',
                labelWidth: 76,
              ),
              if (buffer.isNotEmpty) _line('Buffer', buffer, labelWidth: 76),
              _section('Audio'),
              _line('Track', RustStatsHud.audioLine(s), labelWidth: 76),
              if (s.audioError case final error?)
                _line(
                  'Problem',
                  redactReason(error),
                  warn: true,
                  labelWidth: 76,
                ),
              _line(
                'A/V sync',
                s.audioDelaySecs != 0
                    ? '${RustStatsHud.signedMs(s.audioSyncOffsetMs)} · delay ${RustStatsHud.signedMs(s.audioDelaySecs * 1000)}'
                    : RustStatsHud.signedMs(s.audioSyncOffsetMs),
                labelWidth: 76,
              ),
              if (badges.isNotEmpty)
                Padding(
                  padding: const EdgeInsets.only(top: 4, left: 76),
                  child: Wrap(
                    spacing: 4,
                    runSpacing: 4,
                    children: [for (final b in badges) _badge(b)],
                  ),
                ),
              if (http != null) ...[
                _section('Network / Cache'),
                _line(
                  'Throughput',
                  RustStatsHud.mbps(http.throughputBps),
                  labelWidth: 76,
                ),
                _line(
                  'RAM',
                  '${RustStatsHud.mib(http.ramCachedBytes)} / ${RustStatsHud.mib(http.ramCapacityBytes)} MiB · '
                      '${RustStatsHud.mib(http.prefetchAheadBytes)} MiB ahead',
                  labelWidth: 76,
                ),
                if (http.diskCapacityBytes > 0)
                  _line(
                    'SSD',
                    '${RustStatsHud.mib(http.diskCachedBytes)} / ${RustStatsHud.mib(http.diskCapacityBytes)} MiB · '
                        '${http.diskHits} hits',
                    labelWidth: 76,
                  ),
                _line(
                  'HTTP',
                  '${http.httpRequests} requests · '
                      '${RustStatsHud.mib(http.totalDownloadedBytes)} MiB fetched',
                  labelWidth: 76,
                ),
              ],
              _section('Subtitles'),
              _line('Showing', RustStatsHud.subtitleLine(s), labelWidth: 76),
            ],
          ),
        ),
      ),
    );
    return onClose == null ? IgnorePointer(child: panel) : panel;
  }
}

extension on String {
  String ifEmpty(String fallback) => isEmpty ? fallback : this;
}

Widget _section(String title) => Padding(
  padding: const EdgeInsets.only(top: 6, bottom: 2),
  child: Text(
    title.toUpperCase(),
    maxLines: 1,
    style: VeyloText.ui(
      9.5,
      weight: 700,
      letterSpacing: 0.8,
      color: VeyloColors.dust,
    ),
  ),
);

Widget _line(
  String label,
  String value, {
  bool accent = false,
  bool warn = false,
  double labelWidth = 96,
}) => Padding(
  padding: const EdgeInsets.symmetric(vertical: 1),
  child: Row(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      SizedBox(
        width: labelWidth,
        child: Text(
          label,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: VeyloText.ui(11, color: VeyloColors.dust),
        ),
      ),
      Expanded(
        child: Text(
          value,
          style: VeyloText.ui(
            11,
            weight: 600,
            tabular: true,
            color: warn
                ? VeyloColors.amber
                : accent
                ? VeyloColors.hwGreen
                : VeyloColors.bone,
          ),
        ),
      ),
    ],
  ),
);

Widget _badge(String text, {bool warn = false}) => DecoratedBox(
  decoration: BoxDecoration(
    color: warn
        ? VeyloColors.amber.withValues(alpha: 0.16)
        : VeyloColors.hwGreenBg,
    borderRadius: BorderRadius.circular(6),
  ),
  child: Padding(
    padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
    child: Text(
      text,
      style: VeyloText.ui(
        10,
        weight: 700,
        color: warn ? VeyloColors.amber : VeyloColors.hwGreen,
      ),
    ),
  ),
);

/// The HUD's frosted glass card; an amber edge shows it has the focus.
class _Glass extends StatelessWidget {
  const _Glass({required this.child, this.focused = false, this.blur = true});

  final Widget child;
  final bool focused;

  /// Without the blur the fill is a touch denser, so text keeps its contrast on bright video.
  final bool blur;

  static const _flatFill = Color.fromRGBO(16, 17, 21, 0.88);

  @override
  Widget build(BuildContext context) {
    final card = DecoratedBox(
      decoration: BoxDecoration(
        color: blur ? VeyloColors.glassStrong : _flatFill,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(
          color: focused
              ? VeyloColors.amber.withValues(alpha: 0.75)
              : VeyloColors.edge,
          width: focused ? 1.5 : 1,
        ),
      ),
      child: child,
    );
    return ClipRRect(
      borderRadius: BorderRadius.circular(14),
      child: blur
          ? BackdropFilter(
              filter: ImageFilter.blur(sigmaX: 18, sigmaY: 18),
              child: card,
            )
          : card,
    );
  }
}

class _QualityBadge extends StatelessWidget {
  const _QualityBadge(this.level);

  final RustQualityLevel level;

  @override
  Widget build(BuildContext context) {
    final c = RustStatsHud.qualityColor(level);
    return Semantics(
      label: 'Playback quality: ${level.label}',
      excludeSemantics: true,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: c.withValues(alpha: 0.16),
          borderRadius: BorderRadius.circular(999),
          border: Border.all(color: c.withValues(alpha: 0.45)),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              SizedBox(
                width: 6,
                height: 6,
                child: DecoratedBox(
                  decoration: BoxDecoration(color: c, shape: BoxShape.circle),
                ),
              ),
              const SizedBox(width: 5),
              Text(
                level.label,
                style: VeyloText.ui(10.5, weight: 700, color: c),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _HudButton extends StatelessWidget {
  const _HudButton({
    required this.label,
    required this.icon,
    required this.onTap,
    this.flipIcon = false,
    this.focused = false,
  });

  final String label;
  final String icon;
  final VoidCallback onTap;
  final bool flipIcon;
  final bool focused;

  @override
  Widget build(BuildContext context) => GestureDetector(
    onTap: onTap,
    behavior: HitTestBehavior.opaque,
    child: Semantics(
      button: true,
      label: label,
      excludeSemantics: true,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: focused
              ? VeyloColors.amber.withValues(alpha: 0.18)
              : const Color(0x14FFFFFF),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: focused
                ? VeyloColors.amber.withValues(alpha: 0.8)
                : VeyloColors.edge,
          ),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              RotatedBox(
                quarterTurns: flipIcon ? 2 : 0,
                child: VeyloIcon(
                  icon,
                  size: 13,
                  color: focused ? VeyloColors.amber : VeyloColors.dust,
                ),
              ),
              const SizedBox(width: 5),
              Text(
                label,
                style: VeyloText.ui(
                  11,
                  weight: 600,
                  color: focused ? VeyloColors.amber : VeyloColors.bone,
                ),
              ),
            ],
          ),
        ),
      ),
    ),
  );
}

/// A stage of the Pipeline tab: a title and its lines along a vertical rail.
class _Stage extends StatelessWidget {
  const _Stage({
    required this.title,
    required this.children,
    this.last = false,
  });

  final String title;
  final List<Widget> children;
  final bool last;

  @override
  Widget build(BuildContext context) => Padding(
    padding: EdgeInsets.only(bottom: last ? 0 : 6),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        Row(
          children: [
            const SizedBox(
              width: 8,
              height: 8,
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: VeyloColors.amber,
                  shape: BoxShape.circle,
                ),
              ),
            ),
            const SizedBox(width: 8),
            Text(
              title.toUpperCase(),
              style: VeyloText.ui(
                9.5,
                weight: 700,
                letterSpacing: 0.8,
                color: VeyloColors.amber,
              ),
            ),
          ],
        ),
        Padding(
          padding: const EdgeInsets.only(left: 3.25),
          child: DecoratedBox(
            decoration: BoxDecoration(
              border: Border(
                left: BorderSide(
                  color: last ? const Color(0x00000000) : VeyloColors.edge,
                  width: 1.5,
                ),
              ),
            ),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 3, 0, 2),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: children,
              ),
            ),
          ),
        ),
      ],
    ),
  );
}

/// A 120-sample sparkline with dashed guides; repaints only when [version] moves.
class _Sparkline extends StatelessWidget {
  const _Sparkline({
    required this.series,
    required this.colors,
    required this.guides,
    required this.version,
  });

  final List<RustSparkRing> series;
  final List<Color> colors;
  final List<(double, Color)> guides;
  final int version;

  @override
  Widget build(BuildContext context) => SizedBox(
    height: 48,
    width: double.infinity,
    child: CustomPaint(
      painter: _SparklinePainter(
        series: series,
        colors: colors,
        guides: guides,
        version: version,
      ),
    ),
  );
}

class _SparklinePainter extends CustomPainter {
  _SparklinePainter({
    required this.series,
    required this.colors,
    required this.guides,
    required this.version,
  });

  final List<RustSparkRing> series;
  final List<Color> colors;
  final List<(double, Color)> guides;
  final int version;

  static final _background = Paint()..color = const Color(0x12FFFFFF);
  static final _guide = Paint()..strokeWidth = 1;
  static final _stroke = Paint()
    ..style = PaintingStyle.stroke
    ..strokeWidth = 1.4
    ..strokeJoin = StrokeJoin.round
    ..strokeCap = StrokeCap.round;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.drawRRect(
      RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(6)),
      _background,
    );
    var top = 0.0;
    for (final ring in series) {
      top = math.max(top, ring.max);
    }
    for (final (value, _) in guides) {
      top = math.max(top, value);
    }
    if (top <= 0) return;
    top *= 1.15;
    double y(double v) =>
        size.height - 2 - (v / top).clamp(0.0, 1.0) * (size.height - 4);

    for (final (value, color) in guides) {
      final gy = y(value);
      _guide.color = color.withValues(alpha: 0.7);
      for (var x = 0.0; x < size.width; x += 7) {
        canvas.drawLine(
          Offset(x, gy),
          Offset(math.min(x + 4, size.width), gy),
          _guide,
        );
      }
    }
    for (var si = 0; si < series.length; si++) {
      final ring = series[si];
      if (ring.length < 2) continue;
      final step = size.width / (ring.capacity - 1);
      final x0 = size.width - (ring.length - 1) * step;
      final path = Path()..moveTo(x0, y(ring[0]));
      for (var i = 1; i < ring.length; i++) {
        path.lineTo(x0 + i * step, y(ring[i]));
      }
      _stroke.color = colors[si % colors.length];
      canvas.drawPath(path, _stroke);
    }
  }

  @override
  bool shouldRepaint(_SparklinePainter old) =>
      old.version != version ||
      !identical(old.series, series) && !listEquals(old.series, series) ||
      !listEquals(old.guides, guides) ||
      !listEquals(old.colors, colors);
}
