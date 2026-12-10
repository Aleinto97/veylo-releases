import 'dart:async';
import 'dart:convert' show JsonEncoder, base64Decode;
import 'dart:io' show Platform;
import 'dart:ui' show Color;

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart' show BoxFit;

import '../bridge/veylo_bridge.dart';
import 'native_video.dart';

part 'rust_player_diagnostics.dart';

/// The picture's transfer function as the native engine reports it.
enum RustTransfer {
  sdr,
  pq,
  hlg;

  static RustTransfer parse(Object? value) =>
      switch (_enumName(value).toLowerCase()) {
        'pq' || 'smpte2084' || 'st2084' || 'hdr10' => RustTransfer.pq,
        'hlg' || 'arib-std-b67' => RustTransfer.hlg,
        _ => RustTransfer.sdr,
      };

  bool get hdr => this != RustTransfer.sdr;
}

/// A Rust enum serialised as `"Name"`, `{"Unknown": "name"}` or a bare string.
String _enumName(Object? value) {
  if (value is String) return value;
  if (value is Map && value.length == 1) {
    final inner = value.values.first;
    return inner is String ? inner : value.keys.first.toString();
  }
  return '';
}

double _double(Object? value, [double fallback = 0]) {
  final v = value is num ? value.toDouble() : double.tryParse('$value');
  return v == null || !v.isFinite ? fallback : v;
}

int _int(Object? value, [int fallback = 0]) =>
    value is num ? value.toInt() : int.tryParse('$value') ?? fallback;

int? _intOrNull(Object? value) =>
    value is num ? value.toInt() : int.tryParse('${value ?? ''}');

Duration _secs(double secs) =>
    Duration(microseconds: (secs * Duration.microsecondsPerSecond).round());

String _string(Object? value) => value is String ? value : '';

@immutable
class RustAudioTrack {
  const RustAudioTrack({
    required this.id,
    this.codec = '',
    this.language = '',
    this.title = '',
    this.channels = 0,
    this.sampleRate = 0,
    this.isDefault = false,
    this.forced = false,
  });

  factory RustAudioTrack.fromJson(Map<String, dynamic> json) => RustAudioTrack(
    id: _int(json['track_id'] ?? json['id']),
    codec: _enumName(json['codec']).toLowerCase(),
    language: _string(json['lang'] ?? json['language']),
    title: _string(json['title'] ?? json['name']),
    channels: _int(json['channels']),
    sampleRate: _int(json['sample_rate']),
    isDefault: json['default'] == true,
    forced: json['forced'] == true,
  );

  final int id;
  final String codec;
  final String language;
  final String title;
  final int channels;
  final int sampleRate;

  /// The container marks this track as the default one.
  final bool isDefault;

  /// The container marks this track as forced.
  final bool forced;

  @override
  bool operator ==(Object other) =>
      other is RustAudioTrack &&
      other.id == id &&
      other.codec == codec &&
      other.language == language &&
      other.title == title &&
      other.channels == channels &&
      other.sampleRate == sampleRate &&
      other.isDefault == isDefault &&
      other.forced == forced;

  @override
  int get hashCode => Object.hash(
    id,
    codec,
    language,
    title,
    channels,
    sampleRate,
    isDefault,
    forced,
  );
}

@immutable
class RustSubtitleTrack {
  const RustSubtitleTrack({
    required this.id,
    this.codec = '',
    this.language = '',
    this.title = '',
    this.isDefault = false,
    this.forced = false,
  });

  factory RustSubtitleTrack.fromJson(Map<String, dynamic> json) =>
      RustSubtitleTrack(
        id: _int(json['track_id'] ?? json['id']),
        codec: _enumName(json['codec']).toLowerCase(),
        language: _string(json['lang'] ?? json['language']),
        title: _string(json['title'] ?? json['name']),
        isDefault: json['default'] == true,
        forced: json['forced'] == true,
      );

  final int id;
  final String codec;
  final String language;
  final String title;

  /// The container marks this track as the default one.
  final bool isDefault;

  /// The container marks this track as forced (foreign-dialogue only).
  final bool forced;

  @override
  bool operator ==(Object other) =>
      other is RustSubtitleTrack &&
      other.id == id &&
      other.codec == codec &&
      other.language == language &&
      other.title == title &&
      other.isDefault == isDefault &&
      other.forced == forced;

  @override
  int get hashCode =>
      Object.hash(id, codec, language, title, isDefault, forced);
}

/// A chapter of the file, as the engine reads it from the container.
@immutable
class RustChapter {
  const RustChapter({required this.startSecs, this.endSecs, this.title = ''});

  factory RustChapter.fromJson(Map<String, dynamic> json) {
    final end = _double(json['end'] ?? json['end_secs'], -1);
    return RustChapter(
      startSecs: _double(json['time'] ?? json['start_secs']).clamp(0, 1e9),
      endSecs: end < 0 ? null : end,
      title: _string(json['title']),
    );
  }

  final double startSecs;
  final double? endSecs;
  final String title;

  @override
  bool operator ==(Object other) =>
      other is RustChapter &&
      other.startSecs == startSecs &&
      other.endSecs == endSecs &&
      other.title == title;

  @override
  int get hashCode => Object.hash(startSecs, endSecs, title);
}

/// Where a styled cue sits on the picture.
enum RustSubtitleAlign {
  top,
  middle,
  bottom;

  static RustSubtitleAlign parse(Object? value) =>
      switch (_enumName(value).toLowerCase()) {
        'top' => RustSubtitleAlign.top,
        'middle' || 'center' => RustSubtitleAlign.middle,
        _ => RustSubtitleAlign.bottom,
      };
}

/// A run of cue text with one style.
@immutable
class RustSubtitleSpan {
  const RustSubtitleSpan({
    required this.text,
    this.bold = false,
    this.italic = false,
    this.underline = false,
    this.colorRgba,
  });

  factory RustSubtitleSpan.fromJson(Map<String, dynamic> json) =>
      RustSubtitleSpan(
        text: _string(json['text']),
        bold: json['bold'] == true,
        italic: json['italic'] == true,
        underline: json['underline'] == true,
        colorRgba: _intOrNull(json['color_rgba']),
      );

  final String text;
  final bool bold;
  final bool italic;
  final bool underline;

  /// `0xRRGGBBAA`, or null for the viewer's subtitle colour.
  final int? colorRgba;

  /// [colorRgba] as a Flutter colour.
  Color? get flutterColor {
    final c = colorRgba;
    if (c == null) return null;
    return Color.fromARGB(
      c & 0xFF,
      (c >> 24) & 0xFF,
      (c >> 16) & 0xFF,
      (c >> 8) & 0xFF,
    );
  }

  @override
  bool operator ==(Object other) =>
      other is RustSubtitleSpan &&
      other.text == text &&
      other.bold == bold &&
      other.italic == italic &&
      other.underline == underline &&
      other.colorRgba == colorRgba;

  @override
  int get hashCode => Object.hash(text, bold, italic, underline, colorRgba);
}

/// A cue with inline styling (SRT/WebVTT tags, ASS overrides) and its placement.
@immutable
class RustStyledSubtitle {
  const RustStyledSubtitle({
    this.align = RustSubtitleAlign.bottom,
    this.spans = const [],
  });

  static RustStyledSubtitle? fromJson(Object? json) {
    if (json is! Map<String, dynamic>) return null;
    return RustStyledSubtitle(
      align: RustSubtitleAlign.parse(json['align']),
      spans: [
        for (final s in json['spans'] as List? ?? const [])
          if (s is Map<String, dynamic>) RustSubtitleSpan.fromJson(s),
      ],
    );
  }

  final RustSubtitleAlign align;
  final List<RustSubtitleSpan> spans;

  /// The cue's text without styling.
  String get plainText => spans.map((s) => s.text).join();

  @override
  bool operator ==(Object other) =>
      other is RustStyledSubtitle &&
      other.align == align &&
      listEquals(other.spans, spans);

  @override
  int get hashCode => Object.hash(align, Object.hashAll(spans));
}

/// The text subtitle on screen now: [RustPlayerController.subtitleCue] changes only
/// when this does, not on every poll.
@immutable
class RustSubtitleCue {
  const RustSubtitleCue({this.text = '', this.styled, this.regions = const []});

  static const empty = RustSubtitleCue();

  final String text;
  final RustStyledSubtitle? styled;

  /// Every styled region on screen at once (e.g. a top sign and bottom dialogue).
  final List<RustStyledSubtitle> regions;

  @override
  bool operator ==(Object other) =>
      other is RustSubtitleCue &&
      other.text == text &&
      other.styled == styled &&
      listEquals(other.regions, regions);

  @override
  int get hashCode => Object.hash(text, styled, Object.hashAll(regions));
}

/// A bitmap subtitle (PGS) as RGBA pixels, placed in the video's own coordinates.
@immutable
class RustSubtitleBitmap {
  const RustSubtitleBitmap({
    required this.id,
    required this.width,
    required this.height,
    required this.x,
    required this.y,
    required this.videoWidth,
    required this.videoHeight,
    required this.rgba,
  });

  /// The bitmap in a `rust_player_subtitle_bitmap` answer (bare, or under `bitmap`);
  /// null when there is none or its pixels do not match its size.
  static RustSubtitleBitmap? fromJson(Map<String, dynamic> json) {
    final inner = json['bitmap'];
    final map = inner is Map<String, dynamic> ? inner : json;
    final id = _int(map['id']);
    final width = _int(map['width']);
    final height = _int(map['height']);
    final encoded = map['rgba_base64'];
    if (id == 0 || width <= 0 || height <= 0 || encoded is! String) {
      return null;
    }
    final Uint8List rgba;
    try {
      rgba = base64Decode(encoded);
    } on FormatException {
      return null;
    }
    if (rgba.length != width * height * 4) return null;
    return RustSubtitleBitmap(
      id: id,
      width: width,
      height: height,
      x: _int(map['x']),
      y: _int(map['y']),
      videoWidth: _int(map['video_width']),
      videoHeight: _int(map['video_height']),
      rgba: rgba,
    );
  }

  final int id;
  final int width;
  final int height;
  final int x;
  final int y;
  final int videoWidth;
  final int videoHeight;

  /// `width * height * 4` bytes, row by row.
  final Uint8List rgba;
}

/// The engine's audio processing.
@immutable
class RustAudioDsp {
  const RustAudioDsp({
    this.dialogueBoostDb = 0,
    this.nightMode = false,
    this.spatialAudio = false,
  });

  factory RustAudioDsp.fromJson(Object? json) {
    if (json is! Map<String, dynamic>) return const RustAudioDsp();
    return RustAudioDsp(
      dialogueBoostDb: _double(json['dialogue_boost_db']),
      nightMode: json['night_mode'] == true,
      spatialAudio: json['spatial_audio'] == true,
    );
  }

  /// Centre-channel lift in dB (0 = off).
  final double dialogueBoostDb;

  /// Dynamic range compression for quiet listening.
  final bool nightMode;

  /// Headphone virtualisation of surround channels.
  final bool spatialAudio;

  bool get anyActive => dialogueBoostDb != 0 || nightMode || spatialAudio;

  RustAudioDsp copyWith({
    double? dialogueBoostDb,
    bool? nightMode,
    bool? spatialAudio,
  }) => RustAudioDsp(
    dialogueBoostDb: dialogueBoostDb ?? this.dialogueBoostDb,
    nightMode: nightMode ?? this.nightMode,
    spatialAudio: spatialAudio ?? this.spatialAudio,
  );

  Map<String, dynamic> toJson() => {
    'dialogue_boost_db': dialogueBoostDb,
    'night_mode': nightMode,
    'spatial_audio': spatialAudio,
  };

  @override
  bool operator ==(Object other) =>
      other is RustAudioDsp &&
      other.dialogueBoostDb == dialogueBoostDb &&
      other.nightMode == nightMode &&
      other.spatialAudio == spatialAudio;

  @override
  int get hashCode => Object.hash(dialogueBoostDb, nightMode, spatialAudio);
}

/// How HDR is mapped onto an SDR or dimmer display.
///
/// [spline] is the engine's default: a luminance-preserving curve that keeps
/// mid-tones close to the source and rolls highlights off smoothly.
enum RustHdrToneMapMode { spline, bt2390, hable, reinhard, passthrough }

/// The colour space the engine encodes the picture for.
///
/// [p3] is Display P3 and only for displays (or a compositor colour
/// pipeline) that take it; [bt709] is sRGB/BT.709 for everything else.
enum RustOutputGamut {
  bt709,
  p3;

  /// The value sent to the engine (`"bt709"` or `"p3"`).
  String get wire => name;

  static RustOutputGamut parse(Object? value) =>
      switch ('${value ?? ''}'.toLowerCase()) {
        'p3' || 'display-p3' || 'display_p3' => RustOutputGamut.p3,
        _ => RustOutputGamut.bt709,
      };
}

/// Picture adjustments the engine applies while presenting.
@immutable
class RustVideoSettings {
  const RustVideoSettings({
    this.brightness = 0,
    this.contrast = 1,
    this.saturation = 1,
    this.gamma = 1,
    this.sharpness = 0,
    this.deband = 0,
    this.hdrTargetNits = 203,
    this.hdrToneMap = RustHdrToneMapMode.spline,
    this.outputGamut = RustOutputGamut.bt709,
    this.dynamicPeak = true,
    this.contrastRecovery = 0.3,
    this.perceptualGamut = true,
    this.highQualityScaling = true,
    this.zoom = 1.0,
    this.panX = 0.0,
    this.panY = 0.0,
    this.aspectOverride,
  });

  final double brightness;
  final double contrast;
  final double saturation;
  final double gamma;
  final double sharpness;
  final double deband;
  final double hdrTargetNits;
  final RustHdrToneMapMode hdrToneMap;

  /// The colour space the picture is encoded for.
  final RustOutputGamut outputGamut;

  /// Tone map against the measured per-scene peak instead of the stream's metadata.
  final bool dynamicPeak;

  /// 0..1: how much local contrast is restored after tone mapping.
  final double contrastRecovery;

  /// Map out-of-gamut colours in Oklab (keeps hue) instead of clipping per channel.
  final bool perceptualGamut;

  /// Higher-quality (slower) scaling filters when resizing the picture.
  final bool highQualityScaling;

  /// 1.0 = fit; larger crops into the picture.
  final double zoom;

  /// Pan offsets, in fractions of the picture (0 = centred).
  final double panX;
  final double panY;

  /// Forced display aspect ratio (width / height); null = the stream's own.
  final double? aspectOverride;

  RustVideoSettings copyWith({
    double? brightness,
    double? contrast,
    double? saturation,
    double? gamma,
    double? sharpness,
    double? deband,
    double? hdrTargetNits,
    RustHdrToneMapMode? hdrToneMap,
    RustOutputGamut? outputGamut,
    bool? dynamicPeak,
    double? contrastRecovery,
    bool? perceptualGamut,
    bool? highQualityScaling,
    double? zoom,
    double? panX,
    double? panY,
    double? aspectOverride,
    bool clearAspectOverride = false,
  }) => RustVideoSettings(
    brightness: brightness ?? this.brightness,
    contrast: contrast ?? this.contrast,
    saturation: saturation ?? this.saturation,
    gamma: gamma ?? this.gamma,
    sharpness: sharpness ?? this.sharpness,
    deband: deband ?? this.deband,
    hdrTargetNits: hdrTargetNits ?? this.hdrTargetNits,
    hdrToneMap: hdrToneMap ?? this.hdrToneMap,
    outputGamut: outputGamut ?? this.outputGamut,
    dynamicPeak: dynamicPeak ?? this.dynamicPeak,
    contrastRecovery: contrastRecovery ?? this.contrastRecovery,
    perceptualGamut: perceptualGamut ?? this.perceptualGamut,
    highQualityScaling: highQualityScaling ?? this.highQualityScaling,
    zoom: zoom ?? this.zoom,
    panX: panX ?? this.panX,
    panY: panY ?? this.panY,
    aspectOverride: clearAspectOverride
        ? null
        : aspectOverride ?? this.aspectOverride,
  );

  Map<String, dynamic> toJson() => {
    'brightness': brightness,
    'contrast': contrast,
    'saturation': saturation,
    'gamma': gamma,
    'sharpness': sharpness,
    'deband': deband,
    'hdr_target_nits': hdrTargetNits,
    'hdr_tone_map': hdrToneMap.name,
    'output_gamut': outputGamut.wire,
    'dynamic_peak': dynamicPeak,
    'contrast_recovery': contrastRecovery,
    'perceptual_gamut': perceptualGamut,
    'high_quality_scaling': highQualityScaling,
    'zoom': zoom,
    'pan_x': panX,
    'pan_y': panY,
    'aspect_override': aspectOverride,
  };

  @override
  bool operator ==(Object other) =>
      other is RustVideoSettings &&
      other.brightness == brightness &&
      other.contrast == contrast &&
      other.saturation == saturation &&
      other.gamma == gamma &&
      other.sharpness == sharpness &&
      other.deband == deband &&
      other.hdrTargetNits == hdrTargetNits &&
      other.hdrToneMap == hdrToneMap &&
      other.outputGamut == outputGamut &&
      other.dynamicPeak == dynamicPeak &&
      other.contrastRecovery == contrastRecovery &&
      other.perceptualGamut == perceptualGamut &&
      other.highQualityScaling == highQualityScaling &&
      other.zoom == zoom &&
      other.panX == panX &&
      other.panY == panY &&
      other.aspectOverride == aspectOverride;

  @override
  int get hashCode => Object.hash(
    brightness,
    contrast,
    saturation,
    gamma,
    sharpness,
    deband,
    hdrTargetNits,
    hdrToneMap,
    outputGamut,
    dynamicPeak,
    contrastRecovery,
    perceptualGamut,
    highQualityScaling,
    zoom,
    panX,
    panY,
    aspectOverride,
  );
}

/// The HTTP reader's cache and network counters.
@immutable
class RustHttpStats {
  const RustHttpStats({
    this.ramCachedBytes = 0,
    this.ramCapacityBytes = 0,
    this.prefetchAheadBytes = 0,
    this.diskCachedBytes = 0,
    this.diskCapacityBytes = 0,
    this.diskHits = 0,
    this.totalDownloadedBytes = 0,
    this.throughputBps = 0,
    this.httpRequests = 0,
  });

  static RustHttpStats? fromJson(Object? json) {
    if (json is! Map<String, dynamic>) return null;
    return RustHttpStats(
      ramCachedBytes: _int(json['ram_cached_bytes']),
      ramCapacityBytes: _int(json['ram_capacity_bytes']),
      prefetchAheadBytes: _int(json['prefetch_ahead_bytes']),
      diskCachedBytes: _int(json['disk_cached_bytes']),
      diskCapacityBytes: _int(json['disk_capacity_bytes']),
      diskHits: _int(json['disk_hits']),
      totalDownloadedBytes: _int(json['total_downloaded_bytes']),
      throughputBps: _int(json['throughput_bps']),
      httpRequests: _int(json['http_requests']),
    );
  }

  final int ramCachedBytes;
  final int ramCapacityBytes;
  final int prefetchAheadBytes;
  final int diskCachedBytes;
  final int diskCapacityBytes;
  final int diskHits;
  final int totalDownloadedBytes;

  /// Bytes per second.
  final int throughputBps;
  final int httpRequests;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is RustHttpStats &&
          other.ramCachedBytes == ramCachedBytes &&
          other.ramCapacityBytes == ramCapacityBytes &&
          other.prefetchAheadBytes == prefetchAheadBytes &&
          other.diskCachedBytes == diskCachedBytes &&
          other.diskCapacityBytes == diskCapacityBytes &&
          other.diskHits == diskHits &&
          other.totalDownloadedBytes == totalDownloadedBytes &&
          other.throughputBps == throughputBps &&
          other.httpRequests == httpRequests;

  @override
  int get hashCode => Object.hash(
    ramCachedBytes,
    ramCapacityBytes,
    prefetchAheadBytes,
    diskCachedBytes,
    diskCapacityBytes,
    diskHits,
    totalDownloadedBytes,
    throughputBps,
    httpRequests,
  );
}

/// One snapshot of the native engine (`EngineState`), polled by [RustPlayerController].
@immutable
class RustPlayerState {
  const RustPlayerState({
    this.loaded = false,
    this.position = Duration.zero,
    this.duration = Duration.zero,
    this.paused = false,
    this.ended = false,
    this.speed = 1.0,
    this.volumePercent = 100,
    this.muted = false,
    this.codec = '',
    this.hwdec = '',
    this.width = 0,
    this.height = 0,
    this.pixelFormat = '',
    this.transfer = RustTransfer.sdr,
    this.audioTracks = const [],
    this.selectedAudioId,
    this.subtitleTracks = const [],
    this.selectedSubtitleId,
    this.hasExternalSubtitle = false,
    this.usingExternalSubtitle = false,
    this.subtitleEnabled = true,
    this.subtitleDelaySecs = 0,
    this.subtitleText,
    this.decodedFrames = 0,
    this.droppedFrames = 0,
    this.zeroCopyActive = false,
    this.error,
    this.subtitleStyled,
    this.subtitleRegions = const [],
    this.subtitleBitmapId = 0,
    this.audioDelaySecs = 0,
    this.audioDsp = const RustAudioDsp(),
    this.audioSyncOffsetMs = 0,
    this.fps = 0,
    this.videoFps = 0,
    this.httpStats,
    this.chapters = const [],
    this.buffering = false,
    this.bufferedAheadSecs = 0,
    this.audioError,
    this.detectedPeakNits,
  });

  static const empty = RustPlayerState();

  /// The state carried by a bridge answer: `{"active": true, "state": {...}}` from
  /// `rust_player_state`, `{"ok": true, "state": {...}}` from a command, or the bare state.
  /// Null when the answer has none (no session).
  ///
  /// [previous] lends its list instances when the new ones are equal, so equality checks
  /// stay cheap; with [reuseMeta] it also lends its track and chapter lists to an answer
  /// that leaves them out (a revision-aware bridge omits them while its metadata revision
  /// is unchanged).
  static RustPlayerState? fromResponse(
    Map<String, dynamic> resp, {
    RustPlayerState? previous,
    bool reuseMeta = false,
  }) {
    final inner = resp['state'];
    final json = inner is Map<String, dynamic>
        ? inner
        : (resp.containsKey('loaded') ? resp : null);
    if (json == null) return null;
    return RustPlayerState.fromJson(
      json,
      previous: previous,
      reuseMeta: reuseMeta,
    );
  }

  /// [fresh] unless it equals [old], in which case [old] (one shared instance).
  static List<T> _reuse<T>(List<T> fresh, List<T>? old) =>
      old != null && listEquals(fresh, old) ? old : fresh;

  /// The engine's volume ceiling (150%).
  static const maxVolumePercent = 150.0;

  factory RustPlayerState.fromJson(
    Map<String, dynamic> json, {
    RustPlayerState? previous,
    bool reuseMeta = false,
  }) {
    // `volume` is linear (1.0 = 100%); a bridge may also send the percentage itself.
    final percent = json.containsKey('volume_percent')
        ? _double(json['volume_percent'], 100)
        : _double(json['volume'], 1) * 100;
    final speed = _double(json['speed'], 1);
    final text = json['subtitle_text'];
    final error = json['error'];
    final audioError = json['audio_error'];
    final peak = _double(json['detected_peak_nits']);
    final audioJson = json['audio_tracks'];
    final subtitleJson = json['subtitle_tracks'];
    final chapterJson = json['chapters'];
    final keep = reuseMeta ? previous : null;
    return RustPlayerState(
      loaded: json['loaded'] == true,
      position: _secs(
        _double(json['position_secs'] ?? json['position']).clamp(0, 1e9),
      ),
      duration: _secs(
        _double(json['duration_secs'] ?? json['duration']).clamp(0, 1e9),
      ),
      paused: json['paused'] == true,
      ended: json['ended'] == true,
      speed: speed > 0 ? speed : 1.0,
      volumePercent: percent.clamp(0.0, maxVolumePercent),
      muted: json['muted'] == true,
      codec: _enumName(json['codec']).toLowerCase(),
      hwdec: _string(json['hwdec']),
      width: _int(json['width']),
      height: _int(json['height']),
      pixelFormat: _string(json['pixel_format']).toLowerCase(),
      transfer: RustTransfer.parse(json['transfer']),
      audioTracks: audioJson is! List && keep != null
          ? keep.audioTracks
          : _reuse([
              for (final t in audioJson as List? ?? const [])
                if (t is Map<String, dynamic>) RustAudioTrack.fromJson(t),
            ], previous?.audioTracks),
      selectedAudioId: _intOrNull(json['selected_audio_id']),
      subtitleTracks: subtitleJson is! List && keep != null
          ? keep.subtitleTracks
          : _reuse([
              for (final t in subtitleJson as List? ?? const [])
                if (t is Map<String, dynamic>) RustSubtitleTrack.fromJson(t),
            ], previous?.subtitleTracks),
      selectedSubtitleId: _intOrNull(json['selected_subtitle_id']),
      hasExternalSubtitle: json['has_external_subtitle'] == true,
      usingExternalSubtitle: json['using_external_subtitle'] == true,
      subtitleEnabled: json['subtitle_enabled'] != false,
      subtitleDelaySecs: _double(json['subtitle_delay_secs']),
      subtitleText: text is String && text.isNotEmpty ? text : null,
      decodedFrames: _int(json['decoded_frames']),
      droppedFrames: _int(json['dropped_frames']),
      zeroCopyActive: json['zero_copy_active'] == true,
      error: error is String && error.isNotEmpty ? error : null,
      subtitleStyled: RustStyledSubtitle.fromJson(json['subtitle_styled']),
      subtitleRegions: [
        for (final r in json['subtitle_regions'] as List? ?? const [])
          ?RustStyledSubtitle.fromJson(r),
      ],
      subtitleBitmapId: _int(json['subtitle_bitmap_id']),
      audioDelaySecs: _double(json['audio_delay_secs']),
      audioDsp: RustAudioDsp.fromJson(json['audio_dsp']),
      audioSyncOffsetMs: _double(json['audio_sync_offset_ms']),
      fps: _double(json['fps']),
      videoFps: _double(json['video_fps']),
      httpStats: RustHttpStats.fromJson(json['http_stats']),
      chapters: chapterJson is! List && keep != null
          ? keep.chapters
          : _reuse([
              for (final c in chapterJson as List? ?? const [])
                if (c is Map<String, dynamic>) RustChapter.fromJson(c),
            ], previous?.chapters),
      buffering: json['buffering'] == true,
      bufferedAheadSecs: _double(json['buffered_ahead_secs']).clamp(0, 1e9),
      audioError: audioError is String && audioError.isNotEmpty
          ? audioError
          : null,
      detectedPeakNits: peak > 0 ? peak : null,
    );
  }

  final bool loaded;
  final Duration position;
  final Duration duration;
  final bool paused;
  final bool ended;
  final double speed;

  /// 0..150.
  final double volumePercent;
  final bool muted;

  /// `h264`, `hevc`, `vp9`, ... (empty without video).
  final String codec;

  /// The decoder in use, e.g. `vaapi-hevc` (empty without video).
  final String hwdec;
  final int width;
  final int height;

  /// `nv12`, `p010` or `rgba8` once a picture is decoded.
  final String pixelFormat;
  final RustTransfer transfer;
  final List<RustAudioTrack> audioTracks;
  final int? selectedAudioId;
  final List<RustSubtitleTrack> subtitleTracks;
  final int? selectedSubtitleId;
  final bool hasExternalSubtitle;
  final bool usingExternalSubtitle;
  final bool subtitleEnabled;
  final double subtitleDelaySecs;

  /// The cue on screen now (null between cues or when subtitles are off).
  final String? subtitleText;
  final int decodedFrames;
  final int droppedFrames;

  /// The newest frame reached the screen as a DMA-BUF (no copy through system memory).
  final bool zeroCopyActive;
  final String? error;

  /// The cue on screen with its styling (null when the engine sends plain text only).
  final RustStyledSubtitle? subtitleStyled;

  /// Every styled region on screen now (e.g. a top sign and bottom dialogue).
  final List<RustStyledSubtitle> subtitleRegions;

  /// The bitmap subtitle on screen (0 = none); fetch it with `rust_player_subtitle_bitmap`.
  final int subtitleBitmapId;
  final double audioDelaySecs;
  final RustAudioDsp audioDsp;

  /// How far the audio clock is from the picture, in milliseconds (positive = audio ahead).
  final double audioSyncOffsetMs;

  /// Frames presented per second, measured.
  final double fps;

  /// The video's nominal frame rate (the container's, else the one the engine's per-picture
  /// budget implies; 0 when unknown), for matching the display's refresh rate to it. See
  /// [snapVideoFrameRate].
  final double videoFps;

  /// Network and cache counters (null for local files).
  final RustHttpStats? httpStats;

  /// The file's chapters, in order (empty when it has none).
  final List<RustChapter> chapters;

  /// The engine waits for data (start, seek or a slow stream) instead of playing.
  final bool buffering;

  /// Seconds of media read ahead of [position].
  final double bufferedAheadSecs;

  /// Why audio did not start or stopped (an unsupported codec, no output device); the picture
  /// may still play. Null when audio is fine.
  final String? audioError;

  /// The HDR peak the engine measures in the current scene, in nits (null when it
  /// measures none: SDR, passthrough or dynamic peak off).
  final double? detectedPeakNits;

  /// How far the stream is read: [position] plus [bufferedAheadSecs], within [duration].
  Duration get bufferedUntil {
    final until = position + _secs(bufferedAheadSecs);
    return duration > Duration.zero && until > duration ? duration : until;
  }

  /// The selected audio track, if the engine lists it.
  RustAudioTrack? get selectedAudio {
    for (final t in audioTracks) {
      if (t.id == selectedAudioId) return t;
    }
    return null;
  }

  /// The selected embedded subtitle track, if the engine lists it.
  RustSubtitleTrack? get selectedSubtitle {
    for (final t in subtitleTracks) {
      if (t.id == selectedSubtitleId) return t;
    }
    return null;
  }

  /// Playing: loaded, not paused and not at the end.
  bool get playing => loaded && !paused && !ended;

  /// The decoder runs on the GPU (VA-API).
  bool get hardwareDecoding => hwdec.startsWith('vaapi');

  /// `vaapi-hevc · zero-copy`, `h264 (software)`, ... for the stats HUD.
  String get engineLabel {
    final decoder = hwdec.isNotEmpty
        ? hwdec
        : (codec.isEmpty ? 'starting' : '$codec (software)');
    return zeroCopyActive ? '$decoder · zero-copy' : decoder;
  }

  /// `3840×2160 · p010 · PQ` for the stats HUD.
  String get pictureLabel => [
    if (width > 0 && height > 0) '$width×$height',
    if (pixelFormat.isNotEmpty) pixelFormat,
    switch (transfer) {
      RustTransfer.pq => 'PQ',
      RustTransfer.hlg => 'HLG',
      RustTransfer.sdr => 'SDR',
    },
  ].join(' · ');

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is RustPlayerState &&
          // The fields that change on every poll first, so most misses end early.
          other.position == position &&
          other.decodedFrames == decodedFrames &&
          other.droppedFrames == droppedFrames &&
          other.fps == fps &&
          other.videoFps == videoFps &&
          other.bufferedAheadSecs == bufferedAheadSecs &&
          other.audioSyncOffsetMs == audioSyncOffsetMs &&
          other.httpStats == httpStats &&
          other.loaded == loaded &&
          other.duration == duration &&
          other.paused == paused &&
          other.ended == ended &&
          other.speed == speed &&
          other.volumePercent == volumePercent &&
          other.muted == muted &&
          other.codec == codec &&
          other.hwdec == hwdec &&
          other.width == width &&
          other.height == height &&
          other.pixelFormat == pixelFormat &&
          other.transfer == transfer &&
          other.selectedAudioId == selectedAudioId &&
          other.selectedSubtitleId == selectedSubtitleId &&
          other.hasExternalSubtitle == hasExternalSubtitle &&
          other.usingExternalSubtitle == usingExternalSubtitle &&
          other.subtitleEnabled == subtitleEnabled &&
          other.subtitleDelaySecs == subtitleDelaySecs &&
          other.subtitleText == subtitleText &&
          other.zeroCopyActive == zeroCopyActive &&
          other.error == error &&
          other.subtitleStyled == subtitleStyled &&
          other.subtitleBitmapId == subtitleBitmapId &&
          other.audioDelaySecs == audioDelaySecs &&
          other.audioDsp == audioDsp &&
          other.buffering == buffering &&
          other.audioError == audioError &&
          other.detectedPeakNits == detectedPeakNits &&
          listEquals(other.subtitleRegions, subtitleRegions) &&
          listEquals(other.audioTracks, audioTracks) &&
          listEquals(other.subtitleTracks, subtitleTracks) &&
          listEquals(other.chapters, chapters);

  @override
  int get hashCode => Object.hash(
    Object.hash(
      loaded,
      position,
      duration,
      paused,
      ended,
      speed,
      volumePercent,
      muted,
      codec,
      hwdec,
      width,
      height,
      pixelFormat,
      transfer,
      selectedAudioId,
      selectedSubtitleId,
      hasExternalSubtitle,
      usingExternalSubtitle,
      subtitleEnabled,
    ),
    Object.hash(
      subtitleDelaySecs,
      subtitleText,
      decodedFrames,
      droppedFrames,
      zeroCopyActive,
      error,
      subtitleStyled,
      subtitleBitmapId,
      audioDelaySecs,
      audioDsp,
      audioSyncOffsetMs,
      fps,
      videoFps,
      httpStats,
      buffering,
      bufferedAheadSecs,
      audioError,
      detectedPeakNits,
    ),
    Object.hashAll(subtitleRegions),
    Object.hashAll(audioTracks),
    Object.hashAll(subtitleTracks),
    Object.hashAll(chapters),
  );
}

/// The standard video frame rates a display mode can match.
const standardVideoFrameRates = <double>[
  24000 / 1001,
  24,
  25,
  30000 / 1001,
  30,
  50,
  60000 / 1001,
  60,
];

/// [fps] as the frame rate to ask the display for: the standard rate within 0.5 % of it
/// (23.976, 24, 25, 29.97, 30, 50, 59.94 or 60, so a container's 23.98 or a measured 24.0004
/// lands on the rate a display mode actually has), else [fps] itself; 0 when [fps] is unknown or
/// implausible (outside 1 to 1000).
double snapVideoFrameRate(double fps) {
  if (!fps.isFinite || fps < 1 || fps > 1000) return 0;
  double? best;
  for (final rate in standardVideoFrameRates) {
    final error = (fps - rate).abs() / rate;
    if (error <= 0.005 && (best == null || error < (fps - best).abs() / best)) {
      best = rate;
    }
  }
  return best ?? fps;
}

/// The outcome of [RustPlayerController.open]: active, or why the source could not be opened.
typedef RustOpenResult = ({bool active, String? fallbackReason});

/// What `rust_player_probe` says about this machine: whether the native player can run at
/// all, and through which decoders.
///
/// Every platform answers `supported`, `platform`, `hw_backend` (`vaapi`, `videotoolbox`,
/// `mediafoundation`, `mediacodec`), `hw_codecs`, `swdec_codecs` and `zero_copy`. Older Linux
/// bridges answer only `supported`, `vaapi_device`, `vaapi_vendor`, `vaapi_error`, `profiles`,
/// `sw_codecs` and `zero_copy_ready`; those map onto the same fields.
@immutable
class RustPlayerProbe {
  const RustPlayerProbe({
    required this.supported,
    this.reason,
    this.platform = '',
    this.hwBackend = '',
    this.hwCodecs = const [],
    this.swdecCodecs = const [],
    this.zeroCopy = false,
    this.vaapiDevice,
    this.vaapiVendor,
  });

  /// A machine (or a probe that failed) where the native player can't run, and why.
  const RustPlayerProbe.unsupported(String this.reason)
    : supported = false,
      platform = '',
      hwBackend = '',
      hwCodecs = const [],
      swdecCodecs = const [],
      zeroCopy = false,
      vaapiDevice = null,
      vaapiVendor = null;

  factory RustPlayerProbe.fromJson(Map<String, dynamic> json) {
    List<String> strings(Object? value) => value is List
        ? [
            for (final v in value)
              if (v != null && '$v'.isNotEmpty) '$v',
          ]
        : const [];
    String? text(Object? value) =>
        value is String && value.isNotEmpty ? value : null;

    final vaapiDevice = text(json['vaapi_device']);
    final legacyLinux =
        json.containsKey('vaapi_device') ||
        json.containsKey('vaapi_error') ||
        json.containsKey('vaapi_vendor');
    final supported = json['supported'] == true;
    final error =
        json['vaapi_error'] ??
        json['hw_error'] ??
        json['reason'] ??
        json['error'];
    return RustPlayerProbe(
      supported: supported,
      reason: supported ? null : redactReason(error ?? 'no video decoder'),
      platform: text(json['platform']) ?? (legacyLinux ? 'linux' : ''),
      hwBackend:
          text(json['hw_backend']) ?? (vaapiDevice != null ? 'vaapi' : ''),
      hwCodecs: json.containsKey('hw_codecs')
          ? strings(json['hw_codecs'])
          : strings(json['profiles']),
      swdecCodecs: json.containsKey('swdec_codecs')
          ? strings(json['swdec_codecs'])
          : strings(json['sw_codecs']),
      zeroCopy: json.containsKey('zero_copy')
          ? json['zero_copy'] == true
          : json['zero_copy_ready'] == true,
      vaapiDevice: vaapiDevice,
      vaapiVendor: text(json['vaapi_vendor']),
    );
  }

  /// The native player can run here (a hardware or a software decoder is available).
  final bool supported;

  /// Why it can't (redacted), null when [supported].
  final String? reason;

  /// The engine's OS: `linux`, `macos`, `windows`, `android` (empty when not reported).
  final String platform;

  /// The hardware decoding API: `vaapi`, `videotoolbox`, `mediafoundation`, `mediacodec`
  /// (empty without one: software decoding only).
  final String hwBackend;

  /// What [hwBackend] decodes (codecs, or VA-API profiles from older Linux bridges).
  final List<String> hwCodecs;

  /// The engine's own software decoders.
  final List<String> swdecCodecs;

  /// Decoded frames reach the screen without a copy (DMA-BUF, IOSurface, shared D3D11, ...).
  final bool zeroCopy;

  /// Linux: the VA-API render node and driver vendor (null elsewhere).
  final String? vaapiDevice;
  final String? vaapiVendor;

  @override
  bool operator ==(Object other) =>
      other is RustPlayerProbe &&
      other.supported == supported &&
      other.reason == reason &&
      other.platform == platform &&
      other.hwBackend == hwBackend &&
      listEquals(other.hwCodecs, hwCodecs) &&
      listEquals(other.swdecCodecs, swdecCodecs) &&
      other.zeroCopy == zeroCopy &&
      other.vaapiDevice == vaapiDevice &&
      other.vaapiVendor == vaapiVendor;

  @override
  int get hashCode => Object.hash(
    supported,
    reason,
    platform,
    hwBackend,
    Object.hashAll(hwCodecs),
    Object.hashAll(swdecCodecs),
    zeroCopy,
    vaapiDevice,
    vaapiVendor,
  );

  @override
  String toString() =>
      'RustPlayerProbe(supported: $supported, platform: $platform, '
      'hwBackend: $hwBackend, hwCodecs: $hwCodecs, swdecCodecs: $swdecCodecs, '
      'zeroCopy: $zeroCopy${reason == null ? '' : ', reason: $reason'})';
}

/// Whether the machine can run the native player at all (`rust_player_probe`).
typedef RustProbeResult = RustPlayerProbe;

/// Which engine plays a source on this platform.
enum RustEnginePolicy {
  /// Linux: the native Rust player is the only player (libmpv is never loaded). A source it
  /// can't play gives way to the next source.
  rustOnly,

  /// Windows, macOS, Android (and Android TV): the native player is tried first; when it
  /// can't attach, can't open the source, or fails before its first picture, libmpv plays
  /// the same source.
  rustFirst,

  /// Elsewhere: libmpv only.
  mpvOnly;

  /// The policy for an OS as `Platform.operatingSystem` names it.
  static RustEnginePolicy forOs(String os) => switch (os) {
    'linux' => RustEnginePolicy.rustOnly,
    'windows' || 'macos' || 'android' => RustEnginePolicy.rustFirst,
    _ => RustEnginePolicy.mpvOnly,
  };

  /// The policy for the OS this app runs on.
  static final RustEnginePolicy current = forOs(Platform.operatingSystem);

  /// The native player may play sources here.
  bool get triesRust => this != RustEnginePolicy.mpvOnly;

  /// A source the native player can't play is played by libmpv instead.
  bool get fallsBackToMpv => this == RustEnginePolicy.rustFirst;
}

/// Whether a source the native player could not play goes to libmpv (same source) under
/// [policy]. [probe] unsupported, an attach or open failure (`fallback: true`) and an early
/// playback failure all count: only [RustEnginePolicy.rustFirst] falls back, and only while
/// the screen hasn't already handed playback to libmpv.
bool rustShouldFallBackToMpv({
  required RustEnginePolicy policy,
  bool alreadyOnMpv = false,
}) => policy.fallsBackToMpv && !alreadyOnMpv;

/// How the player's settings route a source through the native player.
typedef RustRouting = ({
  bool tryRust,
  bool preferHwdec,
  bool preferDmaBuf,
  String? skipReason,
});

/// How the settings route a source under [policy] (default: Linux's, where the native player
/// is the only player). `hwdec_mode` `auto` decodes in hardware with zero-copy (DMA-BUF on
/// Linux), `copy` decodes in hardware without zero-copy, and `no` uses the engine's own
/// software decoders.
///
/// On Linux audio passthrough doesn't change the route. Where libmpv is the fallback
/// ([RustEnginePolicy.rustFirst]) audio passthrough goes straight to libmpv, which owns the
/// S/PDIF / HDMI bitstream path; [RustEnginePolicy.mpvOnly] never tries the native player.
RustRouting rustCanPlayWithSettings({
  required String hwdecMode,
  required bool audioPassthrough,
  RustEnginePolicy policy = RustEnginePolicy.rustOnly,
}) {
  final (preferHwdec, preferDmaBuf) = switch (hwdecMode) {
    'no' => (false, false),
    'copy' => (true, false),
    _ => (true, true),
  };
  final String? skipReason = switch (policy) {
    RustEnginePolicy.mpvOnly => 'native player unavailable on this platform',
    RustEnginePolicy.rustFirst when audioPassthrough => 'audio passthrough',
    _ => null,
  };
  return (
    tryRust: skipReason == null,
    preferHwdec: preferHwdec,
    preferDmaBuf: preferDmaBuf,
    skipReason: skipReason,
  );
}

/// Everything [RustPlayerController] needs from the bridge and the runner, so tests can fake it.
abstract class RustPlayerBackend {
  int? renderHooksPtr();
  Future<NativeAttach> attach(int hooksPtr, {required bool hdrOutput});
  Future<void> detach();
  Future<bool> setFit(BoxFit fit);
  Future<Map<String, dynamic>> probe();
  Future<Map<String, dynamic>> open({
    required String url,
    required Map<String, String> headers,
    required double startSecs,
    String? externalSub,
    String? audioUrl,
    bool preferHwdec = true,
    bool preferDmaBuf = true,
    int diskCacheBytes = 0,
    int parallelConnections = 1,
  });

  /// The engine's state; [diag] asks for the playback-quality `diag` object as well (a
  /// native build without it simply leaves it out).
  Future<Map<String, dynamic>> state({bool diag = false});
  Future<Map<String, dynamic>> subtitleBitmap();
  Future<Map<String, dynamic>> prewarm({
    required String url,
    required Map<String, String> headers,
    required int bytes,
  });
  Future<Map<String, dynamic>> command(
    String cmd, [
    Map<String, dynamic>? extra,
  ]);
  Future<void> close();
}

/// A backend that can ask for the engine's state relative to the revisions it last saw.
///
/// [since] is the last state revision (`rev`) the controller applied; a bridge that knows it
/// may answer `{"unchanged": true}`. [metaRev] is the last metadata revision (`meta_rev`); a
/// bridge may then leave the track and chapter lists out, or say `"meta_unchanged": true`.
/// [session] is the id of the session those revisions belong to (`session`, sent by `open`
/// and every state answer): a bridge whose session differs answers in full instead of
/// `unchanged`, so a revision from an earlier session never hides a new one's state.
/// A bridge that does not know these fields ignores them and answers in full.
abstract interface class RustPlayerRevisionBackend {
  Future<Map<String, dynamic>> stateSince({
    bool diag = false,
    int? since,
    int? metaRev,
    int? session,
  });
}

class _BridgeBackend implements RustPlayerBackend, RustPlayerRevisionBackend {
  const _BridgeBackend();

  @override
  int? renderHooksPtr() => VeyloBridge.instance.rustPlayerRenderHooksPtr();

  @override
  Future<NativeAttach> attach(int hooksPtr, {required bool hdrOutput}) =>
      NativeVideo.attachRust(hooksPtr, hdrOutput: hdrOutput);

  @override
  Future<void> detach() => NativeVideo.detach();

  @override
  Future<bool> setFit(BoxFit fit) => NativeVideo.setFit(fit);

  @override
  Future<Map<String, dynamic>> probe() =>
      VeyloBridge.instance.rustPlayerProbe();

  @override
  Future<Map<String, dynamic>> open({
    required String url,
    required Map<String, String> headers,
    required double startSecs,
    String? externalSub,
    String? audioUrl,
    bool preferHwdec = true,
    bool preferDmaBuf = true,
    int diskCacheBytes = 0,
    int parallelConnections = 1,
  }) => VeyloBridge.instance.rustPlayerOpen(
    url: url,
    headers: headers,
    startSecs: startSecs,
    externalSub: externalSub,
    audioUrl: audioUrl,
    preferHwdec: preferHwdec,
    preferDmabuf: preferDmaBuf,
    diskCacheBytes: diskCacheBytes,
    parallelConnections: parallelConnections,
  );

  @override
  Future<Map<String, dynamic>> state({bool diag = false}) =>
      VeyloBridge.instance.rustPlayerState(diag: diag);

  @override
  Future<Map<String, dynamic>> stateSince({
    bool diag = false,
    int? since,
    int? metaRev,
    int? session,
  }) {
    if (since == null && metaRev == null) return state(diag: diag);
    return VeyloBridge.instance.call('rust_player_state', {
      if (diag) 'diag': true,
      'since': ?since,
      'meta_rev': ?metaRev,
      'session': ?session,
    });
  }

  @override
  Future<Map<String, dynamic>> subtitleBitmap() =>
      VeyloBridge.instance.rustPlayerSubtitleBitmap();

  @override
  Future<Map<String, dynamic>> prewarm({
    required String url,
    required Map<String, String> headers,
    required int bytes,
  }) => VeyloBridge.instance.rustPlayerPrewarm(
    url: url,
    headers: headers,
    bytes: bytes,
  );

  @override
  Future<Map<String, dynamic>> command(
    String cmd, [
    Map<String, dynamic>? extra,
  ]) => VeyloBridge.instance.rustPlayerCommand(cmd, extra);

  @override
  Future<void> close() => VeyloBridge.instance.rustPlayerClose();
}

/// Removes anything URL-shaped from a reason before it is shown or logged.
String redactReason(Object? reason) {
  final text = (reason ?? '').toString().trim();
  if (text.isEmpty) return 'unavailable';
  final clean = text.replaceAll(
    RegExp(r'[a-zA-Z][a-zA-Z0-9+.-]*://\S+'),
    '<url>',
  );
  return clean.length > 160 ? '${clean.substring(0, 160)}…' : clean;
}

/// Whether a native-player failure reason is the VA-API hardware decoder failing during
/// playback (vaSyncSurface, "internal decoding error", a VAStatus code, the engine's
/// "hardware decode error: ..."), rather than a codec, container or network problem. libmpv
/// would hit the same driver fault with its own VA-API decoding, so it should decode that
/// source in software instead. An unsupported codec or profile is not a crash: libmpv's
/// hardware decoding may still handle it, or falls back to software by itself.
bool rustErrorIsHwDecodeCrash(String? reason) {
  if (reason == null) return false;
  final lower = reason.toLowerCase();
  // The driver's own failure markers are decisive.
  if (const [
    'vasyncsurface',
    'vastatus',
    'internal decoding error',
  ].any(lower.contains)) {
    return true;
  }
  if (lower.contains('unsupported') || lower.contains('not supported')) {
    return false;
  }
  return lower.contains('hardware decode error') ||
      RegExp(r'va-?api decod(e|ing) (error|fail)').hasMatch(lower);
}

/// Drives Veylo's native Rust player (Linux, VA-API, Wayland subsurface) for the player
/// screen: opens a source (or says why libmpv should play it), polls the engine's state and
/// sends the user's commands.
///
/// Commands sent to `rust_player_command` (arguments in brackets), as `rust/src/rust_player.rs`
/// reads them: `play`, `pause`, `toggle_pause`, `seek` [secs], `seek_by` [delta],
/// `speed` [speed], `volume` [volume: linear, 1.0 = 100%], `muted` [muted], `toggle_mute`,
/// `select_audio` [id], `select_subtitle` [id or null = off], `subtitle_enabled` [enabled],
/// `subtitle_delay` [secs], `load_subtitle` [path, headers], `step_frame`, `audio_delay` [secs],
/// `audio_dsp` [dialogue_boost_db, night_mode, spatial_audio],
/// `video_settings` [brightness, contrast, saturation, gamma, sharpness, deband,
/// hdr_target_nits, hdr_tone_map, output_gamut, dynamic_peak, contrast_recovery,
/// perceptual_gamut].
class RustPlayerController {
  /// Without [pollInterval] the controller polls adaptively (see [setPollProfile]); with one
  /// it polls at exactly that interval.
  RustPlayerController({
    RustPlayerBackend? backend,
    Duration? pollInterval,
    this.diagInterval = diagEvery,
  }) : _backend = backend ?? const _BridgeBackend(),
       _fixedPollInterval = pollInterval;

  final RustPlayerBackend _backend;
  final Duration? _fixedPollInterval;

  /// The least time between two full diagnostics answers while the stats HUD shows.
  final Duration diagInterval;

  /// How often the stats HUD gets a full diagnostics answer; the polls in between are
  /// ordinary `since` deltas.
  static const diagEvery = Duration(seconds: 1);

  /// Playing with the controls or the stats HUD on screen (the engine's own state cadence).
  static const pollVisible = Duration(milliseconds: 200);

  /// Playing with nothing but the picture (and subtitles) on screen.
  static const pollHidden = Duration(milliseconds: 450);

  /// Paused or ended: commands answer with the new state at once, so a slow poll is enough.
  static const pollPaused = Duration(milliseconds: 1000);

  bool _controlsVisible = true;
  bool _hudVisible = false;
  bool _scrubbing = false;

  /// The interval the poll timer runs at now.
  Duration get pollInterval => _fixedPollInterval ?? _adaptiveInterval();

  Duration _adaptiveInterval() {
    final s = state.value;
    // Starting, buffering or seeking: keep the fast cadence so the first frame,
    // the end of a stall and a seek's landing show without delay.
    if (!s.loaded || s.buffering) return pollVisible;
    if ((s.paused || s.ended) && !_scrubbing) return pollPaused;
    if (_controlsVisible || _hudVisible || _scrubbing) return pollVisible;
    // Subtitle cues ride on the state poll: keep them on time while a track is on.
    final subtitlesOn =
        s.subtitleEnabled &&
        (s.selectedSubtitleId != null || s.usingExternalSubtitle);
    return subtitlesOn ? pollVisible : pollHidden;
  }

  /// Tells the controller what the screen shows, so it polls only as often as that needs.
  /// Ignored when the controller was given a fixed [pollInterval].
  void setPollProfile({
    required bool controlsVisible,
    required bool hudVisible,
    bool scrubbing = false,
  }) {
    if (controlsVisible == _controlsVisible &&
        hudVisible == _hudVisible &&
        scrubbing == _scrubbing) {
      return;
    }
    final wasSlow = _pollEvery != null && _pollEvery! > pollVisible;
    _controlsVisible = controlsVisible;
    _hudVisible = hudVisible;
    _scrubbing = scrubbing;
    _rearmPoll();
    // Coming back from a slow cadence (controls shown): show fresh numbers now.
    if (wasSlow && _pollEvery != null && _pollEvery! <= pollVisible) {
      unawaited(refresh());
    }
  }

  /// The interval the running timer was armed with (null when not polling).
  Duration? _pollEvery;

  /// (Re)arms the poll timer when the wanted cadence differs from the running one.
  void _rearmPoll() {
    if (!_active || _disposed) return;
    final every = pollInterval;
    if (_poll != null && _pollEvery == every) return;
    _poll?.cancel();
    _pollEvery = every;
    _poll = Timer.periodic(every, (_) => unawaited(refresh()));
  }

  void _stopPoll() {
    _poll?.cancel();
    _poll = null;
    _pollEvery = null;
  }

  /// The last state revision (`rev`) and metadata revision (`meta_rev`) the bridge sent;
  /// null until a revision-aware bridge sends them, and reset with every session.
  int? _lastRev;
  int? _lastMetaRev;

  /// The bridge's id of the session the revisions above belong to (`session`); null until a
  /// bridge that numbers its sessions says so.
  int? _sessionId;

  void _resetRevisions() {
    _lastRev = null;
    _lastMetaRev = null;
    _sessionId = null;
  }

  /// The latest engine state; listeners hear every change.
  final ValueNotifier<RustPlayerState> state = ValueNotifier(
    RustPlayerState.empty,
  );

  /// The bitmap subtitle (PGS) on screen now, fetched when the engine's id changes.
  final ValueNotifier<RustSubtitleBitmap?> subtitleBitmap = ValueNotifier(null);

  /// The text subtitle on screen now. Unlike [state], which changes on every poll
  /// (position, frame counts), this notifies only when the cue itself changes.
  final ValueNotifier<RustSubtitleCue> subtitleCue = ValueNotifier(
    RustSubtitleCue.empty,
  );

  /// The latest playback-quality diagnostics while [wantDiagnostics] is on (null otherwise,
  /// or on a native build without them).
  final ValueNotifier<RustDiagnostics?> diagnostics = ValueNotifier(null);

  /// The last few seconds of diagnostics, for the HUD's quality badge and sparklines.
  final RustDiagHistoryNotifier diagHistory = RustDiagHistoryNotifier(
    RustDiagHistory(),
  );

  bool _wantDiagnostics = false;

  /// Asks the engine for diagnostics on every poll (only while the stats HUD shows them).
  bool get wantDiagnostics => _wantDiagnostics;
  set wantDiagnostics(bool want) {
    if (want == _wantDiagnostics) return;
    _wantDiagnostics = want;
    if (_disposed) return;
    _resetDiagnostics();
    if (want) unawaited(refresh());
  }

  /// When the last full diagnostics answer was asked for (null: none yet, so the next poll
  /// asks at once).
  int? _lastDiagMs;
  final Stopwatch _diagClock = Stopwatch()..start();

  void _resetDiagnostics() {
    _lastDiagMs = null;
    if (_disposed) return;
    diagnostics.value = null;
    diagHistory.value.reset();
    diagHistory.touch();
  }

  /// The bitmap id last fetched (or being fetched); 0 = none.
  int _fetchedBitmapId = 0;

  Timer? _poll;
  bool _polling = false;
  bool _active = false;
  bool _attached = false;
  bool _opening = false;
  bool _disposed = false;
  int _generation = 0;

  /// Monotonic owner token across all bridge-backed controllers so a stale open from a
  /// previous screen never closes or detaches a newer screen's session/surface.
  static int _globalOwnerSeq = 0;
  int _ownerToken = 0;

  bool get _isBridge => _backend is _BridgeBackend;
  bool _ownsGlobal(int token) => !_isBridge || _globalOwnerSeq == token;

  /// A source is playing through the native engine.
  bool get active => _active;

  /// The machine's probe, asked once per app run (hardware decoders do not come and go).
  static Future<RustProbeResult>? _probe;

  /// Forgets the cached probe (tests).
  @visibleForTesting
  static void resetProbeCache() => _probe = null;

  /// Whether this machine can run the native player at all, from `rust_player_probe`. Asked
  /// once and cached, so a machine without any usable decoder reports it on every source
  /// instead of attaching and opening first. A probe that fails counts as unsupported.
  Future<RustProbeResult> probeOnce() => _probe ??= _runProbe(_backend);

  static Future<RustProbeResult> _runProbe(RustPlayerBackend backend) async {
    try {
      return RustPlayerProbe.fromJson(await backend.probe());
    } catch (e) {
      return RustPlayerProbe.unsupported(redactReason('probe failed: $e'));
    }
  }

  Future<RustOpenResult> open({
    required String url,
    Map<String, String> headers = const {},
    double startSecs = 0,
    String? externalSub,
    String? audioUrl,
    bool hdrOutput = true,
    bool preferHwdec = true,
    bool preferDmaBuf = true,
    int diskCacheBytes = 0,
    int parallelConnections = 1,
  }) async {
    if (_active || _attached || _opening) await close();
    final generation = ++_generation;
    final owner = _isBridge ? ++_globalOwnerSeq : 0;
    _ownerToken = owner;
    _opening = true;
    bool stale() =>
        _disposed || generation != _generation || !_ownsGlobal(owner);

    try {
      // The runner's presenter: an address on Linux, macOS and Windows, `0` on Android (its
      // runner reaches the engine over JNI). Only null means there is none.
      final hooks = _backend.renderHooksPtr();
      if (hooks == null) {
        return (active: false, fallbackReason: 'render hooks unavailable');
      }
      final NativeAttach attach;
      try {
        attach = await _backend.attach(hooks, hdrOutput: hdrOutput);
      } catch (_) {
        return (active: false, fallbackReason: 'attach failed');
      }
      if (!attach.ok) {
        return (
          active: false,
          fallbackReason: redactReason(attach.error ?? 'no Wayland subsurface'),
        );
      }
      _attached = true;
      if (stale()) {
        if (_ownsGlobal(owner)) await _detach();
        _attached = false;
        return (active: false, fallbackReason: 'closed');
      }

      Map<String, dynamic> resp;
      try {
        resp = await _backend.open(
          url: url,
          headers: headers,
          startSecs: startSecs.isFinite && startSecs > 0 ? startSecs : 0,
          externalSub: externalSub,
          audioUrl: audioUrl == null || audioUrl.isEmpty ? null : audioUrl,
          preferHwdec: preferHwdec,
          preferDmaBuf: preferDmaBuf,
          diskCacheBytes: diskCacheBytes < 0 ? 0 : diskCacheBytes,
          parallelConnections: parallelConnections < 1
              ? 1
              : parallelConnections,
        );
      } catch (e) {
        resp = {'opened': false, 'reason': 'open failed: $e'};
      }
      if (resp['opened'] != true || stale()) {
        if (_ownsGlobal(owner)) {
          if (resp['opened'] == true) await _closeEngine();
          await _detach();
        }
        _attached = false;
        return (
          active: false,
          fallbackReason: stale()
              ? 'closed'
              : redactReason(resp['reason'] ?? 'not opened'),
        );
      }

      _active = true;
      _resetDiagnostics();
      _resetRevisions();
      _sessionId = _revOf(resp, 'session');
      _setState(RustPlayerState.fromResponse(resp) ?? RustPlayerState.empty);
      _syncBitmap(state.value.subtitleBitmapId);
      _stopPoll();
      _rearmPoll();
      unawaited(refresh());
      return (active: true, fallbackReason: null);
    } finally {
      if (generation == _generation) _opening = false;
    }
  }

  /// Reads the engine's state now (the timer does this every [pollInterval]).
  ///
  /// While the stats HUD wants diagnostics, a full diagnostics answer is asked for at most
  /// once per [diagEvery] (at once when the HUD turns on); the polls in between are the
  /// ordinary lightweight `since` deltas.
  Future<void> refresh() async {
    if (!_active || _polling) return;
    _polling = true;
    final generation = _generation;
    final nowMs = _diagClock.elapsedMilliseconds;
    final diag =
        _wantDiagnostics &&
        (_lastDiagMs == null ||
            nowMs - _lastDiagMs! >= diagInterval.inMilliseconds);
    if (diag) _lastDiagMs = nowMs;
    try {
      final resp = switch (_backend) {
        final RustPlayerRevisionBackend revisions => await revisions.stateSince(
          diag: diag,
          // Diagnostics need a full answer.
          since: diag ? null : _lastRev,
          metaRev: _lastMetaRev,
          session: _sessionId,
        ),
        final backend => await backend.state(diag: diag),
      };
      if (_active && !_disposed && generation == _generation) {
        if (resp['unchanged'] == true && !diag) {
          // Nothing moved since the revision we hold: no parsing, no notification. An
          // answer from another session says nothing about ours, though: start over.
          final session = _revOf(resp, 'session');
          if (session != null && _sessionId != null && session != _sessionId) {
            _resetRevisions();
          }
          return;
        }
        _apply(resp);
        if (diag && _wantDiagnostics) _recordDiagnostics(resp);
      }
    } catch (_) {
      // A missed poll is retried on the next tick.
    } finally {
      _polling = false;
    }
  }

  void _recordDiagnostics(Map<String, dynamic> resp) {
    final d = RustDiagnostics.fromResponse(resp);
    final s = state.value;
    diagnostics.value = d;
    diagHistory.value.add(
      d,
      decoded: s.decodedFrames,
      droppedFrames: s.droppedFrames,
      playing: s.playing,
      buffering: s.buffering,
      paused: s.paused,
      at: DateTime.now(),
    );
    diagHistory.touch();
  }

  static int? _revOf(Map<String, dynamic> resp, String key) {
    final top = resp[key];
    if (top is num) return top.toInt();
    final inner = resp['state'];
    if (inner is Map<String, dynamic>) {
      final v = inner[key];
      if (v is num) return v.toInt();
    }
    return null;
  }

  void _apply(Map<String, dynamic> resp) {
    final session = _revOf(resp, 'session');
    var newSession = false;
    if (session != null) {
      // Another session's state: its revisions mean nothing for the one held, so stale
      // metadata and "unchanged" answers can never carry over.
      newSession = _sessionId != null && session != _sessionId;
      if (newSession) _resetRevisions();
      _sessionId = session;
    }
    final rev = _revOf(resp, 'rev');
    final metaRev = _revOf(resp, 'meta_rev');
    final reuseMeta =
        !newSession &&
        (resp['meta_unchanged'] == true ||
            (metaRev != null && metaRev == _lastMetaRev));
    final next = RustPlayerState.fromResponse(
      resp,
      previous: state.value,
      reuseMeta: reuseMeta,
    );
    if (next != null) {
      _lastRev = rev;
      // A new session's "metadata unchanged" came without the metadata: the revision names
      // lists this controller does not hold, so it must not be echoed back.
      if (metaRev != null && !(newSession && resp['meta_unchanged'] == true)) {
        _lastMetaRev = metaRev;
      }
      _setState(next);
      _syncBitmap(next.subtitleBitmapId);
    } else if (resp['active'] == false) {
      // The session ended underneath us (closed elsewhere, or the engine stopped).
      _resetRevisions();
      _setState(const RustPlayerState(error: 'The native player stopped.'));
      _syncBitmap(0);
    }
  }

  /// Publishes [next] and its text cue; [subtitleCue] notifies only on a new cue.
  void _setState(RustPlayerState next) {
    final prev = state.value;
    state.value = next;
    // Playing, pausing, loading and buffering change the cadence the poll needs.
    if (_poll != null &&
        _fixedPollInterval == null &&
        (prev.paused != next.paused ||
            prev.ended != next.ended ||
            prev.loaded != next.loaded ||
            prev.buffering != next.buffering ||
            prev.subtitleEnabled != next.subtitleEnabled ||
            prev.selectedSubtitleId != next.selectedSubtitleId ||
            prev.usingExternalSubtitle != next.usingExternalSubtitle)) {
      _rearmPoll();
    }
    subtitleCue.value = RustSubtitleCue(
      text: next.subtitleText ?? '',
      styled: next.subtitleStyled,
      regions: next.subtitleRegions,
    );
  }

  /// Follows the engine's bitmap subtitle: clears it at 0, fetches a new id once.
  void _syncBitmap(int id) {
    if (_disposed) return;
    if (id == 0) {
      _fetchedBitmapId = 0;
      subtitleBitmap.value = null;
      return;
    }
    if (id == _fetchedBitmapId) return;
    _fetchedBitmapId = id;
    unawaited(_fetchBitmap(id, _generation));
  }

  Future<void> _fetchBitmap(int id, int generation) async {
    bool stale() =>
        _disposed ||
        !_active ||
        generation != _generation ||
        _fetchedBitmapId != id;
    RustSubtitleBitmap? bitmap;
    try {
      bitmap = RustSubtitleBitmap.fromJson(await _backend.subtitleBitmap());
    } catch (_) {
      bitmap = null;
    }
    if (stale()) return;
    if (bitmap == null) {
      // Let the next poll try again.
      _fetchedBitmapId = 0;
      subtitleBitmap.value = null;
      return;
    }
    // The engine may already be on a newer cue; only show what the state still names.
    if (bitmap.id != id) {
      _fetchedBitmapId = 0;
      return;
    }
    subtitleBitmap.value = bitmap;
  }

  Future<void> _command(String cmd, [Map<String, dynamic>? extra]) async {
    if (!_active) return;
    final generation = _generation;
    try {
      final resp = await _backend.command(cmd, extra);
      if (_active && !_disposed && generation == _generation) _apply(resp);
    } catch (_) {
      // A rejected command leaves the engine as it was; the next poll shows it.
    }
  }

  Future<void> play() => _command('play');
  Future<void> pause() => _command('pause');
  Future<void> togglePause() => _command('toggle_pause');

  Future<void> seekTo(Duration position) => _command('seek', {
    'secs': position.isNegative ? 0.0 : position.inMicroseconds / 1e6,
  });

  Future<void> seekBy(Duration offset) =>
      _command('seek_by', {'delta': offset.inMicroseconds / 1e6});

  Future<void> setSpeed(double speed) =>
      _command('speed', {'speed': speed.clamp(0.25, 4.0)});

  /// [percent] 0..130 from the player's controls (the engine allows up to 150).
  Future<void> setVolume(double percent) => _command('volume', {
    'volume': percent.clamp(0.0, RustPlayerState.maxVolumePercent) / 100,
  });

  Future<void> setMuted(bool muted) => _command('muted', {'muted': muted});
  Future<void> toggleMute() => _command('toggle_mute');
  Future<void> selectAudio(int id) => _command('select_audio', {'id': id});

  /// An embedded subtitle track, or none.
  Future<void> selectSubtitle(int? id) =>
      _command('select_subtitle', {'id': id});

  Future<void> setSubtitleEnabled(bool enabled) =>
      _command('subtitle_enabled', {'enabled': enabled});

  Future<void> setSubtitleDelay(double secs) =>
      _command('subtitle_delay', {'secs': secs});

  /// Loads a subtitle file (a path, `file://` or `http(s)://` URL; [headers] for the request).
  /// Null once the engine shows it, otherwise why it could not (never throws). Unlike the other
  /// commands a failure is reported, so the screen does not claim subtitles it doesn't show.
  Future<String?> loadSubtitle(
    String path, {
    Map<String, String>? headers,
  }) async {
    if (!_active) return 'The native player is not playing anything.';
    if (path.trim().isEmpty) return 'No subtitle file was given.';
    final generation = _generation;
    try {
      final resp = await _backend.command('load_subtitle', {
        'path': path,
        if (headers != null && headers.isNotEmpty)
          'headers': headers.entries.map((e) => [e.key, e.value]).toList(),
      });
      if (resp['ok'] == false) {
        return redactReason(resp['error'] ?? resp['reason'] ?? 'not loaded');
      }
      if (_active && !_disposed && generation == _generation) _apply(resp);
      return null;
    } catch (e) {
      return redactReason(e.toString().replaceFirst('Exception: ', ''));
    }
  }

  /// [loadSubtitle] under its older name.
  Future<String?> loadExternalSubtitle(String path) => loadSubtitle(path);

  /// Shows the next frame while paused.
  Future<void> stepFrame() => _command('step_frame');

  /// Delays (positive) or advances (negative) the audio against the picture.
  Future<void> setAudioDelay(double secs) =>
      _command('audio_delay', {'secs': secs});

  Future<void> setAudioDsp(RustAudioDsp dsp) =>
      _command('audio_dsp', dsp.toJson());

  Future<void> setVideoSettings(RustVideoSettings settings) =>
      _command('video_settings', settings.toJson());

  /// Warms the cache with the start of the next source. Never disturbs playback: errors
  /// are ignored.
  Future<void> prewarmNext(
    String url, {
    Map<String, String> headers = const {},
    int bytes = 4 * 1024 * 1024,
  }) async {
    if (_disposed || url.isEmpty || bytes <= 0) return;
    try {
      await _backend.prewarm(url: url, headers: headers, bytes: bytes);
    } catch (_) {}
  }

  Future<bool> setFit(BoxFit fit) async {
    if (!_attached) return false;
    try {
      return await _backend.setFit(fit);
    } catch (_) {
      return false;
    }
  }

  Future<void> _closeEngine() async {
    try {
      await _backend.close();
    } catch (_) {}
  }

  Future<void> _detach() async {
    _attached = false;
    try {
      await _backend.detach();
    } catch (_) {}
  }

  /// Stops polling, closes the engine and releases the native video surface.
  Future<void> close() async {
    _generation++;
    _stopPoll();
    _resetRevisions();
    final wasActive = _active;
    final wasAttached = _attached;
    final wasOpening = _opening;
    final owns = _ownsGlobal(_ownerToken);
    _active = false;
    _opening = false;
    if (owns) {
      if (wasActive || (wasOpening && _isBridge)) await _closeEngine();
      if (wasAttached) await _detach();
    } else {
      _attached = false;
    }
    _fetchedBitmapId = 0;
    if (!_disposed) {
      _setState(RustPlayerState.empty);
      subtitleBitmap.value = null;
      _resetDiagnostics();
    }
  }

  /// Releases the state notifier; call after [close].
  void dispose() {
    _disposed = true;
    _stopPoll();
    state.dispose();
    subtitleBitmap.dispose();
    subtitleCue.dispose();
    diagnostics.dispose();
    diagHistory.dispose();
  }
}
