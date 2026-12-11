part of 'rust_player.dart';

// Playback-quality diagnostics from `rust_player_state` with `{"diag": true}`.
//
// Every string the engine sends here is parsed through an allow-list, so a model can be
// serialised into a shared report without carrying a URL, path, title or free text.

/// [RustPlayerState] under the name the diagnostics report uses.
typedef RustPlayerStats = RustPlayerState;

double? _doubleOrNull(Object? value) {
  if (value == null) return null;
  final v = value is num ? value.toDouble() : double.tryParse('$value');
  return v == null || !v.isFinite ? null : v;
}

Map<String, dynamic> _map(Object? value) =>
    value is Map<String, dynamic> ? value : const {};

/// [value] when it is one of [allowed] (case-insensitive), otherwise [fallback].
String _oneOf(Object? value, List<String> allowed, String fallback) {
  final v = _enumName(value).toLowerCase();
  return allowed.contains(v) ? v : fallback;
}

/// Rounds for display and reports (two decimals).
double _r2(double v) => (v * 100).roundToDouble() / 100;

/// A short lowercase identifier (`vaapi-hevc`, `p010`): anything else becomes `other`. No dots,
/// slashes or colons get through, so a host, path or URL never does.
String diagToken(String value) {
  final v = value.trim().toLowerCase();
  if (v.isEmpty) return '';
  return RegExp(r'^[a-z0-9][a-z0-9_-]{0,31}$').hasMatch(v) ? v : 'other';
}

/// Percentiles of one measurement over the engine's recent window.
@immutable
class RustWindowStats {
  const RustWindowStats({
    this.p50 = 0,
    this.p95 = 0,
    this.max = 0,
    this.mean = 0,
    this.n = 0,
  });

  static const empty = RustWindowStats();

  factory RustWindowStats.fromJson(Object? json) {
    final m = _map(json);
    if (m.isEmpty) return empty;
    return RustWindowStats(
      p50: _double(m['p50']),
      p95: _double(m['p95']),
      max: _double(m['max']),
      mean: _double(m['mean']),
      n: _int(m['n']),
    );
  }

  /// Null when the engine sends none (`null` or missing).
  static RustWindowStats? maybe(Object? json) =>
      json is Map<String, dynamic> ? RustWindowStats.fromJson(json) : null;

  final double p50;
  final double p95;
  final double max;
  final double mean;
  final int n;

  bool get hasData => n > 0;

  Map<String, dynamic> toJson() => {
    'p50': _r2(p50),
    'p95': _r2(p95),
    'max': _r2(max),
    'mean': _r2(mean),
    'n': n,
  };
}

/// Frames the engine threw away, by reason.
@immutable
class RustDropCounters {
  const RustDropCounters({
    this.lateSync = 0,
    this.hostOverflow = 0,
    this.decodeError = 0,
    this.fallbackFlush = 0,
    this.prerollDiscarded = 0,
  });

  factory RustDropCounters.fromJson(Object? json) {
    final m = _map(json);
    return RustDropCounters(
      lateSync: _int(m['late_sync']),
      hostOverflow: _int(m['host_overflow']),
      decodeError: _int(m['decode_error']),
      fallbackFlush: _int(m['fallback_flush']),
      prerollDiscarded: _int(m['preroll_discarded']),
    );
  }

  final int lateSync;
  final int hostOverflow;
  final int decodeError;
  final int fallbackFlush;
  final int prerollDiscarded;

  Map<String, dynamic> toJson() => {
    'late_sync': lateSync,
    'host_overflow': hostOverflow,
    'decode_error': decodeError,
    'fallback_flush': fallbackFlush,
    'preroll_discarded': prerollDiscarded,
  };
}

/// Waits for data: how often, how long and why.
@immutable
class RustRebufferStats {
  const RustRebufferStats({
    this.count = 0,
    this.totalMs = 0,
    this.currentMs = 0,
    this.lastCause = 'none',
    this.startupMs,
    this.lastSeekMs,
    this.reconnectAttempts = 0,
    this.reconnectSuccesses = 0,
  });

  static const causes = ['none', 'video', 'audio', 'network'];

  factory RustRebufferStats.fromJson(Object? json) {
    final m = _map(json);
    return RustRebufferStats(
      count: _int(m['count']),
      totalMs: _double(m['total_ms']),
      currentMs: _double(m['current_ms']),
      lastCause: _oneOf(m['last_cause'], causes, 'none'),
      startupMs: _doubleOrNull(m['startup_ms']),
      lastSeekMs: _doubleOrNull(m['last_seek_ms']),
      reconnectAttempts: _int(m['reconnect_attempts']),
      reconnectSuccesses: _int(m['reconnect_successes']),
    );
  }

  final int count;
  final double totalMs;

  /// How long the current wait has lasted (0 = not waiting).
  final double currentMs;

  /// `none`, `video`, `audio` or `network`.
  final String lastCause;
  final double? startupMs;
  final double? lastSeekMs;
  final int reconnectAttempts;
  final int reconnectSuccesses;

  Map<String, dynamic> toJson() => {
    'count': count,
    'total_ms': _r2(totalMs),
    'current_ms': _r2(currentMs),
    'last_cause': lastCause,
    'startup_ms': startupMs == null ? null : _r2(startupMs!),
    'last_seek_ms': lastSeekMs == null ? null : _r2(lastSeekMs!),
    'reconnect_attempts': reconnectAttempts,
    'reconnect_successes': reconnectSuccesses,
  };
}

/// The video decoder: hardware or software, and whether it fell back.
@immutable
class RustDecoderDiag {
  const RustDecoderDiag({
    this.hw = false,
    this.hwFaults = 0,
    this.initialHwFailures = 0,
    this.fallbackReason = 'none',
    this.fallbackAtSecs = 0,
    this.fallbackAfterFrames = 0,
    this.zcTight = false,
  });

  static const reasons = [
    'none',
    'session_dead',
    'initial_failures',
    'no_software_decoder',
  ];

  factory RustDecoderDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustDecoderDiag(
      hw: m['hw'] == true,
      hwFaults: _int(m['hw_faults']),
      initialHwFailures: _int(m['initial_hw_failures']),
      fallbackReason: _oneOf(m['fallback_reason'], reasons, 'none'),
      fallbackAtSecs: _double(m['fallback_at_secs']),
      fallbackAfterFrames: _int(m['fallback_after_frames']),
      zcTight: m['zc_tight'] == true,
    );
  }

  final bool hw;
  final int hwFaults;
  final int initialHwFailures;

  /// `none`, `session_dead`, `initial_failures` or `no_software_decoder`.
  final String fallbackReason;
  final double fallbackAtSecs;
  final int fallbackAfterFrames;

  /// Zero-copy surfaces are scarce (the decoder waits on the display for them).
  final bool zcTight;

  /// The hardware decoder gave up and software took over.
  bool get fellBack => fallbackReason != 'none';

  Map<String, dynamic> toJson() => {
    'hw': hw,
    'hw_faults': hwFaults,
    'initial_hw_failures': initialHwFailures,
    'fallback_reason': fallbackReason,
    'fallback_at_secs': _r2(fallbackAtSecs),
    'fallback_after_frames': fallbackAfterFrames,
    'zc_tight': zcTight,
  };
}

/// The audio output's health.
@immutable
class RustAudioDiag {
  const RustAudioDiag({
    this.underruns = 0,
    this.shortCallbacks = 0,
    this.underrunMs = 0,
    this.clockSnaps = 0,
    this.gapFills = 0,
    this.gapFillMs = 0,
    this.deviceLatencyMs = 0,
    this.outputLatencyMs = 0,
    this.bufferedMs = 0,
    this.callbackIntervalMs = RustWindowStats.empty,
    this.serverNearUnderruns = 0,
  });

  factory RustAudioDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustAudioDiag(
      underruns: _int(m['underruns']),
      shortCallbacks: _int(m['short_callbacks']),
      underrunMs: _double(m['underrun_ms']),
      clockSnaps: _int(m['clock_snaps']),
      gapFills: _int(m['gap_fills']),
      gapFillMs: _double(m['gap_fill_ms']),
      deviceLatencyMs: _double(m['device_latency_ms']),
      outputLatencyMs: _double(m['output_latency_ms']),
      bufferedMs: _double(m['buffered_ms']),
      callbackIntervalMs: RustWindowStats.fromJson(m['callback_interval_ms']),
      serverNearUnderruns: _int(m['server_near_underruns']),
    );
  }

  final int underruns;
  final int shortCallbacks;
  final double underrunMs;
  final int clockSnaps;
  final int gapFills;
  final double gapFillMs;
  final double deviceLatencyMs;
  final double outputLatencyMs;
  final double bufferedMs;
  final RustWindowStats callbackIntervalMs;
  final int serverNearUnderruns;

  Map<String, dynamic> toJson() => {
    'underruns': underruns,
    'short_callbacks': shortCallbacks,
    'underrun_ms': _r2(underrunMs),
    'clock_snaps': clockSnaps,
    'gap_fills': gapFills,
    'gap_fill_ms': _r2(gapFillMs),
    'device_latency_ms': _r2(deviceLatencyMs),
    'output_latency_ms': _r2(outputLatencyMs),
    'buffered_ms': _r2(bufferedMs),
    'callback_interval_ms': callbackIntervalMs.toJson(),
    'server_near_underruns': serverNearUnderruns,
  };
}

/// How full the engine's queues are.
@immutable
class RustQueueDiag {
  const RustQueueDiag({
    this.video = 0,
    this.videoMax = 0,
    this.pendingPackets = 0,
    this.pendingMax = 0,
    this.frameChannel = 0,
    this.audioMs = 0,
    this.audioHighWaterMs = 0,
    this.httpAheadSecs = 0,
  });

  factory RustQueueDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustQueueDiag(
      video: _int(m['video']),
      videoMax: _int(m['video_max']),
      pendingPackets: _int(m['pending_packets']),
      pendingMax: _int(m['pending_max']),
      frameChannel: _int(m['frame_channel']),
      audioMs: _double(m['audio_ms']),
      audioHighWaterMs: _double(m['audio_high_water_ms']),
      httpAheadSecs: _double(m['http_ahead_secs']),
    );
  }

  final int video;
  final int videoMax;
  final int pendingPackets;
  final int pendingMax;
  final int frameChannel;
  final double audioMs;
  final double audioHighWaterMs;
  final double httpAheadSecs;

  Map<String, dynamic> toJson() => {
    'video': video,
    'video_max': videoMax,
    'pending_packets': pendingPackets,
    'pending_max': pendingMax,
    'frame_channel': frameChannel,
    'audio_ms': _r2(audioMs),
    'audio_high_water_ms': _r2(audioHighWaterMs),
    'http_ahead_secs': _r2(httpAheadSecs),
  };
}

/// Network trouble the HTTP reader met.
@immutable
class RustNetDiag {
  const RustNetDiag({
    this.retries = 0,
    this.connectionResets = 0,
    this.readStalls = 0,
    this.readStallMs = 0,
    this.failedRequests = 0,
  });

  factory RustNetDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustNetDiag(
      retries: _int(m['retries']),
      connectionResets: _int(m['connection_resets']),
      readStalls: _int(m['read_stalls']),
      readStallMs: _double(m['read_stall_ms']),
      failedRequests: _int(m['failed_requests']),
    );
  }

  final int retries;
  final int connectionResets;
  final int readStalls;
  final double readStallMs;
  final int failedRequests;

  Map<String, dynamic> toJson() => {
    'retries': retries,
    'connection_resets': connectionResets,
    'read_stalls': readStalls,
    'read_stall_ms': _r2(readStallMs),
    'failed_requests': failedRequests,
  };
}

/// The source picture's colour description.
@immutable
class RustSourceColor {
  const RustSourceColor({
    this.bitDepth = 8,
    this.range = 'limited',
    this.primaries = 'bt709',
    this.transfer = 'sdr',
    this.maxCll = 0,
    this.maxFall = 0,
    this.masteringMaxNits = 0,
    this.dolbyVision = false,
  });

  factory RustSourceColor.fromJson(Object? json) {
    final m = _map(json);
    return RustSourceColor(
      bitDepth: _int(m['bit_depth'], 8),
      range: _oneOf(m['range'], const ['limited', 'full'], 'limited'),
      primaries: _oneOf(m['primaries'], const [
        'bt709',
        'bt601',
        'bt2020',
        'dv_ipt',
      ], 'bt709'),
      transfer: _oneOf(m['transfer'], const ['sdr', 'pq', 'hlg'], 'sdr'),
      maxCll: _double(m['max_cll']),
      maxFall: _double(m['max_fall']),
      masteringMaxNits: _double(m['mastering_max_nits']),
      dolbyVision: m['dolby_vision'] == true,
    );
  }

  final int bitDepth;

  /// `limited` or `full`.
  final String range;

  /// `bt709`, `bt601`, `bt2020` or `dv_ipt`.
  final String primaries;

  /// `sdr`, `pq` or `hlg`.
  final String transfer;
  final double maxCll;
  final double maxFall;
  final double masteringMaxNits;
  final bool dolbyVision;

  bool get hdr => transfer != 'sdr';

  Map<String, dynamic> toJson() => {
    'bit_depth': bitDepth,
    'range': range,
    'primaries': primaries,
    'transfer': transfer,
    'max_cll': _r2(maxCll),
    'max_fall': _r2(maxFall),
    'mastering_max_nits': _r2(masteringMaxNits),
    'dolby_vision': dolbyVision,
  };
}

/// The renderer: how frames are imported, tone mapped and encoded.
@immutable
class RustRenderDiag {
  const RustRenderDiag({
    this.ms = RustWindowStats.empty,
    this.gpuMs,
    this.uploadMs,
    this.importMs,
    this.handoffMs = RustWindowStats.empty,
    this.path = 'none',
    this.toneMap = 'none',
    this.passthrough = false,
    this.targetNits = 0,
    this.sourcePeakNits = 0,
    this.detectedPeakNits,
    this.outputGamut = 'bt709',
    this.perceptualGamut = false,
    this.tenBitUpload = false,
    this.errors = 0,
  });

  static const toneMaps = ['spline', 'bt2390', 'hable', 'reinhard', 'none'];

  /// `dmabuf_*`, `cpu_upload`, `mediacodec_surface` (Android's direct-to-display output:
  /// MediaCodec renders into the display's window, nothing is drawn) or `none`; anything else
  /// is `other`.
  static String parsePath(Object? value) {
    final v = _enumName(value).toLowerCase();
    if (v == 'cpu_upload' ||
        v == 'mediacodec_surface' ||
        v == 'none' ||
        v.isEmpty) {
      return v.isEmpty ? 'none' : v;
    }
    return RegExp(r'^dmabuf(_[a-z0-9]{1,16}){0,3}$').hasMatch(v) ? v : 'other';
  }

  factory RustRenderDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustRenderDiag(
      ms: RustWindowStats.fromJson(m['ms']),
      gpuMs: RustWindowStats.maybe(m['gpu_ms']),
      uploadMs: RustWindowStats.maybe(m['upload_ms']),
      importMs: RustWindowStats.maybe(m['import_ms']),
      handoffMs: RustWindowStats.fromJson(m['handoff_ms']),
      path: parsePath(m['path']),
      toneMap: _oneOf(m['tone_map'], toneMaps, 'none'),
      passthrough: m['passthrough'] == true,
      targetNits: _double(m['target_nits']),
      sourcePeakNits: _double(m['source_peak_nits']),
      detectedPeakNits: _doubleOrNull(m['detected_peak_nits']),
      outputGamut: _oneOf(m['output_gamut'], const ['bt709', 'p3'], 'bt709'),
      perceptualGamut: m['perceptual_gamut'] == true,
      tenBitUpload: m['ten_bit_upload'] == true,
      errors: _int(m['errors']),
    );
  }

  /// CPU time to render one frame.
  final RustWindowStats ms;
  final RustWindowStats? gpuMs;
  final RustWindowStats? uploadMs;
  final RustWindowStats? importMs;
  final RustWindowStats handoffMs;
  final String path;
  final String toneMap;
  final bool passthrough;
  final double targetNits;
  final double sourcePeakNits;
  final double? detectedPeakNits;
  final String outputGamut;
  final bool perceptualGamut;
  final bool tenBitUpload;
  final int errors;

  bool get zeroCopy =>
      path.startsWith('dmabuf') || path == 'mediacodec_surface';

  Map<String, dynamic> toJson() => {
    'ms': ms.toJson(),
    'gpu_ms': gpuMs?.toJson(),
    'upload_ms': uploadMs?.toJson(),
    'import_ms': importMs?.toJson(),
    'handoff_ms': handoffMs.toJson(),
    'path': path,
    'tone_map': toneMap,
    'passthrough': passthrough,
    'target_nits': _r2(targetNits),
    'source_peak_nits': _r2(sourcePeakNits),
    'detected_peak_nits': detectedPeakNits == null
        ? null
        : _r2(detectedPeakNits!),
    'output_gamut': outputGamut,
    'perceptual_gamut': perceptualGamut,
    'ten_bit_upload': tenBitUpload,
    'errors': errors,
  };
}

/// How frames reach the display.
@immutable
class RustPresentDiag {
  const RustPresentDiag({
    this.path = 'none',
    this.feedback = false,
    this.estimated = false,
    this.swapMs = RustWindowStats.empty,
    this.intervalMs = RustWindowStats.empty,
    this.displayIntervalMs,
    this.refreshMs = 0,
    this.latencyMs,
    this.presented = 0,
    this.discarded = 0,
    this.superseded = 0,
    this.swapBlocked = 0,
    this.irregularHolds = 0,
    this.vsync = false,
    this.zeroCopyScanout = false,
  });

  factory RustPresentDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustPresentDiag(
      path: _oneOf(
        m['path'],
        const [
          'wayland',
          'x11_texture',
          'macos_layer',
          'windows_window',
          'android_surface',
          'windows_texture',
          'none',
        ],
        'none',
      ),
      feedback: m['feedback'] == true,
      estimated: m['estimated'] == true,
      swapMs: RustWindowStats.fromJson(m['swap_ms']),
      intervalMs: RustWindowStats.fromJson(m['interval_ms']),
      displayIntervalMs: RustWindowStats.maybe(m['display_interval_ms']),
      refreshMs: _double(m['refresh_ms']),
      latencyMs: RustWindowStats.maybe(m['latency_ms']),
      presented: _int(m['presented']),
      discarded: _int(m['discarded']),
      superseded: _int(m['superseded']),
      swapBlocked: _int(m['swap_blocked']),
      irregularHolds: _int(m['irregular_holds']),
      vsync: m['vsync'] == true,
      zeroCopyScanout: m['zero_copy_scanout'] == true,
    );
  }

  /// `wayland` or `x11_texture`.
  final String path;

  /// The compositor reports presentation times (`wp_presentation`).
  final bool feedback;

  /// Times are estimated, not reported by the compositor.
  final bool estimated;
  final RustWindowStats swapMs;
  final RustWindowStats intervalMs;
  final RustWindowStats? displayIntervalMs;
  final double refreshMs;
  final RustWindowStats? latencyMs;
  final int presented;
  final int discarded;
  final int superseded;
  final int swapBlocked;
  final int irregularHolds;
  final bool vsync;
  final bool zeroCopyScanout;

  /// The display-side interval when the compositor reports one, else the swap interval.
  RustWindowStats get effectiveInterval =>
      displayIntervalMs != null && displayIntervalMs!.hasData
      ? displayIntervalMs!
      : intervalMs;

  /// Frames per second reaching the screen (0 when unknown).
  double get presentedFps {
    final s = effectiveInterval;
    return s.n > 0 && s.mean > 0 ? 1000 / s.mean : 0;
  }

  Map<String, dynamic> toJson() => {
    'path': path,
    'feedback': feedback,
    'estimated': estimated,
    'swap_ms': swapMs.toJson(),
    'interval_ms': intervalMs.toJson(),
    'display_interval_ms': displayIntervalMs?.toJson(),
    'refresh_ms': _r2(refreshMs),
    'latency_ms': latencyMs?.toJson(),
    'presented': presented,
    'discarded': discarded,
    'superseded': superseded,
    'swap_blocked': swapBlocked,
    'irregular_holds': irregularHolds,
    'vsync': vsync,
    'zero_copy_scanout': zeroCopyScanout,
  };
}

/// The output surface and what the display can take.
@immutable
class RustSurfaceDiag {
  const RustSurfaceDiag({
    this.depth = 8,
    this.colorManagement = false,
    this.hdrActive = false,
    this.transfer = 'sdr',
    this.peakNits = 0,
    this.p3Active = false,
    this.wideGamut = false,
    this.canPq = false,
    this.canHlg = false,
    this.canP3 = false,
    this.rejectedDescriptions = 0,
  });

  factory RustSurfaceDiag.fromJson(Object? json) {
    final m = _map(json);
    return RustSurfaceDiag(
      depth: _int(m['depth'], 8),
      colorManagement: m['color_management'] == true,
      hdrActive: m['hdr_active'] == true,
      transfer: _oneOf(m['transfer'], const ['sdr', 'pq', 'hlg'], 'sdr'),
      peakNits: _double(m['peak_nits']),
      p3Active: m['p3_active'] == true,
      wideGamut: m['wide_gamut'] == true,
      canPq: m['can_pq'] == true,
      canHlg: m['can_hlg'] == true,
      canP3: m['can_p3'] == true,
      rejectedDescriptions: _int(m['rejected_descriptions']),
    );
  }

  final int depth;
  final bool colorManagement;
  final bool hdrActive;
  final String transfer;
  final double peakNits;
  final bool p3Active;
  final bool wideGamut;
  final bool canPq;
  final bool canHlg;
  final bool canP3;
  final int rejectedDescriptions;

  Map<String, dynamic> toJson() => {
    'depth': depth,
    'color_management': colorManagement,
    'hdr_active': hdrActive,
    'transfer': transfer,
    'peak_nits': _r2(peakNits),
    'p3_active': p3Active,
    'wide_gamut': wideGamut,
    'can_pq': canPq,
    'can_hlg': canHlg,
    'can_p3': canP3,
    'rejected_descriptions': rejectedDescriptions,
  };
}

/// The newest per-frame samples for the HUD's sparklines; [seq] counts every sample the
/// engine ever took, so a poll that sees the same samples again adds nothing.
@immutable
class RustSparkSlice {
  const RustSparkSlice({
    this.seq = 0,
    this.intervalMs = const [],
    this.decodeMs = const [],
    this.renderMs = const [],
  });

  static List<double> _list(Object? value) => [
    for (final v in value is List ? value : const []) _double(v),
  ];

  factory RustSparkSlice.fromJson(Object? json) {
    final m = _map(json);
    return RustSparkSlice(
      seq: _int(m['seq']),
      intervalMs: _list(m['interval_ms']),
      decodeMs: _list(m['decode_ms']),
      renderMs: _list(m['render_ms']),
    );
  }

  final int seq;
  final List<double> intervalMs;
  final List<double> decodeMs;
  final List<double> renderMs;
}

/// One `diag` snapshot from the engine.
@immutable
class RustDiagnostics {
  const RustDiagnostics({
    this.version = 1,
    this.seq = 0,
    this.uptimeMs = 0,
    this.contentFrameMs = 0,
    this.decodeMs = RustWindowStats.empty,
    this.lateMs = RustWindowStats.empty,
    this.deliverIntervalMs = RustWindowStats.empty,
    this.drops = const RustDropCounters(),
    this.rebuffer = const RustRebufferStats(),
    this.decoder = const RustDecoderDiag(),
    this.audio = const RustAudioDiag(),
    this.queues = const RustQueueDiag(),
    this.net = const RustNetDiag(),
    this.source = const RustSourceColor(),
    this.render = const RustRenderDiag(),
    this.present = const RustPresentDiag(),
    this.surface = const RustSurfaceDiag(),
    this.spark = const RustSparkSlice(),
  });

  /// The `diag` object of a `rust_player_state` answer (top level or inside `state`); null
  /// when the native build sends none.
  static RustDiagnostics? fromResponse(Map<String, dynamic> resp) {
    final diag = resp['diag'] ?? _map(resp['state'])['diag'];
    return diag is Map<String, dynamic> ? RustDiagnostics.fromJson(diag) : null;
  }

  factory RustDiagnostics.fromJson(Map<String, dynamic> json) {
    final engine = _map(json['engine']);
    return RustDiagnostics(
      version: _int(json['v'], 1),
      seq: _int(json['seq']),
      uptimeMs: _double(json['uptime_ms']),
      contentFrameMs: _double(engine['content_frame_ms']),
      decodeMs: RustWindowStats.fromJson(engine['decode_ms']),
      lateMs: RustWindowStats.fromJson(engine['late_ms']),
      deliverIntervalMs: RustWindowStats.fromJson(
        engine['deliver_interval_ms'],
      ),
      drops: RustDropCounters.fromJson(engine['drops']),
      rebuffer: RustRebufferStats.fromJson(engine['rebuffer']),
      decoder: RustDecoderDiag.fromJson(engine['decoder']),
      audio: RustAudioDiag.fromJson(engine['audio']),
      queues: RustQueueDiag.fromJson(engine['queues']),
      net: RustNetDiag.fromJson(engine['net']),
      source: RustSourceColor.fromJson(engine['source']),
      render: RustRenderDiag.fromJson(json['render']),
      present: RustPresentDiag.fromJson(json['present']),
      surface: RustSurfaceDiag.fromJson(json['surface']),
      spark: RustSparkSlice.fromJson(json['spark']),
    );
  }

  final int version;
  final int seq;
  final double uptimeMs;

  /// One source frame's duration (41.7 ms at 23.976 fps; 0 when unknown).
  final double contentFrameMs;
  final RustWindowStats decodeMs;

  /// How late frames reached the presenter.
  final RustWindowStats lateMs;
  final RustWindowStats deliverIntervalMs;
  final RustDropCounters drops;
  final RustRebufferStats rebuffer;
  final RustDecoderDiag decoder;
  final RustAudioDiag audio;
  final RustQueueDiag queues;
  final RustNetDiag net;
  final RustSourceColor source;
  final RustRenderDiag render;
  final RustPresentDiag present;
  final RustSurfaceDiag surface;
  final RustSparkSlice spark;

  /// The source's frame rate (0 when unknown).
  double get contentFps => contentFrameMs > 0 ? 1000 / contentFrameMs : 0;

  /// Frames lost to timing or the display: late, overflowing, undecodable, superseded before
  /// they were shown, or discarded by the compositor.
  int get qualityDrops =>
      drops.lateSync +
      drops.hostOverflow +
      drops.decodeError +
      present.superseded +
      present.discarded;

  /// Everything without the sparkline samples (numbers, flags and allow-listed names only).
  Map<String, dynamic> toJson() => {
    'v': version,
    'seq': seq,
    'uptime_ms': _r2(uptimeMs),
    'engine': {
      'content_frame_ms': _r2(contentFrameMs),
      'decode_ms': decodeMs.toJson(),
      'late_ms': lateMs.toJson(),
      'deliver_interval_ms': deliverIntervalMs.toJson(),
      'drops': drops.toJson(),
      'rebuffer': rebuffer.toJson(),
      'decoder': decoder.toJson(),
      'audio': audio.toJson(),
      'queues': queues.toJson(),
      'net': net.toJson(),
      'source': source.toJson(),
    },
    'render': render.toJson(),
    'present': present.toJson(),
    'surface': surface.toJson(),
  };
}

/// How smooth playback looks right now, best to worst.
enum RustQualityLevel {
  smooth('Smooth'),
  minorJudder('Minor judder'),
  dropping('Dropping'),
  stalled('Stalled');

  const RustQualityLevel(this.label);

  final String label;

  RustQualityLevel worst(RustQualityLevel other) =>
      other.index > index ? other : this;
}

/// A fixed ring of the newest [capacity] samples, without allocating per sample.
class RustSparkRing {
  RustSparkRing([this.capacity = 120]) : _data = Float32List(capacity);

  final int capacity;
  final Float32List _data;
  int _head = 0;
  int _length = 0;

  int get length => _length;
  bool get isEmpty => _length == 0;

  /// The [i]th sample, oldest first.
  double operator [](int i) {
    final start = (_head - _length + capacity) % capacity;
    return _data[(start + i) % capacity];
  }

  void push(double v) {
    _data[_head] = v.isFinite ? v : 0;
    _head = (_head + 1) % capacity;
    if (_length < capacity) _length++;
  }

  double get max {
    var m = 0.0;
    for (var i = 0; i < _length; i++) {
      if (_data[i] > m) m = _data[i];
    }
    return m;
  }

  void clear() {
    _head = 0;
    _length = 0;
  }
}

/// One poll's counters, kept by [RustDiagHistory] for the 5 s window.
@immutable
class RustDiagSample {
  const RustDiagSample({
    required this.at,
    this.presented = 0,
    this.decoded = 0,
    this.drops = 0,
    this.irregularHolds = 0,
    this.underruns = 0,
    this.playing = false,
    this.buffering = false,
    this.paused = false,
    this.level = RustQualityLevel.smooth,
  });

  final DateTime at;
  final int presented;
  final int decoded;

  /// [RustDiagnostics.qualityDrops], or the state's dropped frames without diagnostics.
  final int drops;
  final int irregularHolds;
  final int underruns;
  final bool playing;
  final bool buffering;
  final bool paused;

  /// The instantaneous (no hysteresis) level when this sample was taken.
  final RustQualityLevel level;
}

/// A sliding ~5 s window of diagnostic counters and the sparkline rings, fed on every poll
/// while the HUD wants diagnostics. [classifyQuality] reads it.
class RustDiagHistory {
  RustDiagHistory({int sparkCapacity = 120})
    : intervalMs = RustSparkRing(sparkCapacity),
      decodeMs = RustSparkRing(sparkCapacity),
      renderMs = RustSparkRing(sparkCapacity);

  /// How far back counter deltas look.
  static const window = Duration(seconds: 5);

  /// How long a better level must hold before the badge shows it.
  static const recovery = Duration(seconds: 3);

  /// How long without a new frame while playing counts as stalled.
  static const stallAfter = Duration(milliseconds: 500);

  /// How long playback must run before a missing frame counts as a stall.
  static const warmup = Duration(seconds: 1);

  final RustSparkRing intervalMs;
  final RustSparkRing decodeMs;
  final RustSparkRing renderMs;

  final List<RustDiagSample> _samples = [];
  List<RustDiagSample> get samples => List.unmodifiable(_samples);

  RustDiagnostics? _latest;
  RustDiagnostics? get latest => _latest;

  int? _sparkSeq;
  DateTime? _playingSince;
  DateTime? _lastProgressAt;
  bool _sawProgress = false;

  /// Bumped on every [add] and [reset].
  int version = 0;

  void reset() {
    _samples.clear();
    _latest = null;
    _sparkSeq = null;
    _playingSince = null;
    _lastProgressAt = null;
    _sawProgress = false;
    intervalMs.clear();
    decodeMs.clear();
    renderMs.clear();
    version++;
  }

  /// Records one poll: [diag] (null on a native build without diagnostics) and the state's
  /// counters and flags at [at].
  void add(
    RustDiagnostics? diag, {
    int decoded = 0,
    int droppedFrames = 0,
    bool playing = false,
    bool buffering = false,
    bool paused = false,
    required DateTime at,
  }) {
    if (diag != null) {
      _latest = diag;
      _addSpark(diag.spark);
    }
    final prev = _samples.isEmpty ? null : _samples.last;
    final presented = diag?.present.presented ?? 0;
    final active = playing && !buffering && !paused;
    if (!active) {
      // No frames are expected; the stall clock starts again when playback does.
      _playingSince = null;
      _lastProgressAt = at;
    } else {
      _playingSince ??= at;
      _lastProgressAt ??= at;
      if (prev != null &&
          (presented > prev.presented || decoded > prev.decoded)) {
        _lastProgressAt = at;
        _sawProgress = true;
      }
    }
    final partial = RustDiagSample(
      at: at,
      presented: presented,
      decoded: decoded,
      drops: diag?.qualityDrops ?? droppedFrames,
      irregularHolds: diag?.present.irregularHolds ?? 0,
      underruns: diag?.audio.underruns ?? 0,
      playing: playing,
      buffering: buffering,
      paused: paused,
    );
    _samples.add(partial);
    final level = _rawLevel(
      playing: playing,
      buffering: buffering,
      paused: paused,
      now: at,
    );
    _samples[_samples.length - 1] = RustDiagSample(
      at: at,
      presented: partial.presented,
      decoded: partial.decoded,
      drops: partial.drops,
      irregularHolds: partial.irregularHolds,
      underruns: partial.underruns,
      playing: playing,
      buffering: buffering,
      paused: paused,
      level: level,
    );
    // Keep a little more than the window so deltas have a baseline.
    final horizon = at.subtract(window + const Duration(seconds: 1));
    while (_samples.length > 2 && _samples.first.at.isBefore(horizon)) {
      _samples.removeAt(0);
    }
    version++;
  }

  void _addSpark(RustSparkSlice spark) {
    final last = _sparkSeq;
    var available = spark.intervalMs.length;
    if (spark.decodeMs.length > available) available = spark.decodeMs.length;
    if (spark.renderMs.length > available) available = spark.renderMs.length;
    if (available == 0) {
      _sparkSeq = spark.seq;
      return;
    }
    // A lower seq means the engine started over: take everything it sends.
    final fresh = last == null || spark.seq < last
        ? available
        : (spark.seq - last).clamp(0, available);
    _sparkSeq = spark.seq;
    void take(List<double> from, RustSparkRing into) {
      final n = fresh.clamp(0, from.length);
      for (var i = from.length - n; i < from.length; i++) {
        into.push(from[i]);
      }
    }

    take(spark.intervalMs, intervalMs);
    take(spark.decodeMs, decodeMs);
    take(spark.renderMs, renderMs);
  }

  /// The level right now without hysteresis.
  RustQualityLevel _rawLevel({
    required bool playing,
    required bool buffering,
    required bool paused,
    required DateTime now,
  }) {
    final d = _latest;
    if ((buffering && !paused) || (d != null && d.rebuffer.currentMs > 0)) {
      return RustQualityLevel.stalled;
    }
    final since = _playingSince;
    final progress = _lastProgressAt;
    if (playing &&
        !paused &&
        _sawProgress &&
        since != null &&
        progress != null &&
        now.difference(since) >= warmup &&
        now.difference(progress) > stallAfter) {
      return RustQualityLevel.stalled;
    }
    if (_samples.isEmpty) return RustQualityLevel.smooth;

    final from = now.subtract(window);
    final last = _samples.last;
    var first = last;
    for (final s in _samples) {
      if (!s.at.isBefore(from)) {
        first = s;
        break;
      }
    }
    int delta(int Function(RustDiagSample s) of) {
      final v = of(last) - of(first);
      return v < 0 ? 0 : v;
    }

    final drops = delta((s) => s.drops);
    final frames = delta((s) => s.presented) + drops;
    if (drops >= 2 || (frames >= 50 && drops / frames > 0.01)) {
      return RustQualityLevel.dropping;
    }
    if (delta((s) => s.irregularHolds) >= 2 || delta((s) => s.underruns) > 0) {
      return RustQualityLevel.minorJudder;
    }
    if (d != null) {
      if (d.lateMs.hasData && d.lateMs.p95 > 20) {
        return RustQualityLevel.minorJudder;
      }
      final interval = d.present.effectiveInterval;
      if (d.contentFrameMs > 0 &&
          d.present.refreshMs > 0 &&
          interval.hasData &&
          interval.p95 > d.contentFrameMs + 0.5 * d.present.refreshMs) {
        return RustQualityLevel.minorJudder;
      }
    }
    return RustQualityLevel.smooth;
  }
}

/// The playback-quality level for the HUD's badge. A worse level shows at once; a better one
/// only after [RustDiagHistory.recovery] of samples at least that good, so the badge does not
/// flicker. [playing], [buffering] and [paused] describe the player at [now].
RustQualityLevel classifyQuality(
  RustDiagHistory h, {
  required bool playing,
  required bool buffering,
  required bool paused,
  DateTime? now,
}) {
  final at = now ?? DateTime.now();
  var level = h._rawLevel(
    playing: playing,
    buffering: buffering,
    paused: paused,
    now: at,
  );
  final since = at.subtract(RustDiagHistory.recovery);
  for (final s in h._samples.reversed) {
    if (!s.at.isAfter(since)) break;
    level = level.worst(s.level);
  }
  return level;
}

/// A notifier for [RustDiagHistory], which changes in place.
class RustDiagHistoryNotifier extends ValueNotifier<RustDiagHistory> {
  RustDiagHistoryNotifier(super.value);

  /// Tells listeners the history changed.
  void touch() => notifyListeners();
}

/// A diagnostics report safe to paste anywhere: a one-line summary and pretty JSON built from
/// an allow-list of numbers, flags and known names. The player's error texts, URLs, paths,
/// titles and subtitle text never appear.
String buildRedactedDiagnosticReport({
  required RustPlayerStats stats,
  RustDiagnostics? diag,
  RustQualityLevel? quality,
  String appVersion = 'dev',
}) {
  final version =
      RegExp(r'^[A-Za-z0-9][A-Za-z0-9+_-]{0,31}$')
          .hasMatch(appVersion.replaceAll('.', '_'))
      ? appVersion
      : 'other';
  final codec = diagToken(stats.codec);
  final hwdec = diagToken(stats.hwdec);
  final pixel = diagToken(stats.pixelFormat);
  final audio = stats.selectedAudio;
  final http = stats.httpStats;
  final fpsIn = diag?.contentFps ?? 0;
  final fpsOut = diag != null && diag.present.presentedFps > 0
      ? diag.present.presentedFps
      : stats.fps;
  final drops = diag?.qualityDrops ?? stats.droppedFrames;

  final summary = [
    'Veylo $version',
    quality?.label ?? 'Unknown',
    [
      if (codec.isNotEmpty) codec.toUpperCase(),
      if (stats.width > 0 && stats.height > 0) '${stats.width}x${stats.height}',
      if (pixel.isNotEmpty) pixel,
      stats.transfer.name.toUpperCase(),
    ].join(' '),
    if (hwdec.isNotEmpty) hwdec else 'software',
    'fps ${fpsIn > 0 ? fpsIn.toStringAsFixed(2) : '-'}/'
        '${fpsOut > 0 ? fpsOut.toStringAsFixed(2) : '-'}',
    'drops $drops',
    'rebuffers ${diag?.rebuffer.count ?? 0}',
  ].join(' | ');

  final body = <String, dynamic>{
    'report': 'veylo-playback-diagnostics',
    'app': version,
    'quality': quality?.name,
    'player': {
      'loaded': stats.loaded,
      'paused': stats.paused,
      'ended': stats.ended,
      'buffering': stats.buffering,
      'buffered_ahead_secs': _r2(stats.bufferedAheadSecs),
      'speed': _r2(stats.speed),
      'codec': codec,
      'hwdec': hwdec,
      'width': stats.width,
      'height': stats.height,
      'pixel_format': pixel,
      'transfer': stats.transfer.name,
      'zero_copy': stats.zeroCopyActive,
      'fps': _r2(stats.fps),
      'decoded_frames': stats.decodedFrames,
      'dropped_frames': stats.droppedFrames,
      'audio_sync_offset_ms': _r2(stats.audioSyncOffsetMs),
      'detected_peak_nits': stats.detectedPeakNits == null
          ? null
          : _r2(stats.detectedPeakNits!),
      'has_error': stats.error != null,
      'has_audio_error': stats.audioError != null,
    },
    'audio_track': audio == null
        ? null
        : {
            'codec': diagToken(audio.codec),
            'channels': audio.channels,
            'sample_rate': audio.sampleRate,
          },
    'http': http == null
        ? null
        : {
            'throughput_bps': http.throughputBps,
            'ram_cached_bytes': http.ramCachedBytes,
            'ram_capacity_bytes': http.ramCapacityBytes,
            'prefetch_ahead_bytes': http.prefetchAheadBytes,
            'disk_cached_bytes': http.diskCachedBytes,
            'disk_capacity_bytes': http.diskCapacityBytes,
            'disk_hits': http.diskHits,
            'total_downloaded_bytes': http.totalDownloadedBytes,
            'http_requests': http.httpRequests,
          },
    'diag': diag?.toJson(),
  };
  return '$summary\n${const JsonEncoder.withIndent('  ').convert(body)}';
}
