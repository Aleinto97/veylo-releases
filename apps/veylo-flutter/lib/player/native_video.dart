import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:media_kit/media_kit.dart';

import 'hdr_policy.dart';

export 'hdr_policy.dart' show NativeScreen;

class NativeAttach {
  const NativeAttach({this.ok = false, this.path = '', this.error});

  final bool ok;
  final String path;
  final String? error;
}

class NativePicture {
  const NativePicture({
    required this.hdr,
    required this.transfer,
    required this.peakNits,
    required this.framesPresented,
  });

  final bool hdr;
  final String transfer;
  final int peakNits;
  final int framesPresented;

  Map<String, Object> toJson() => {
    'hdr': hdr,
    'transfer': transfer,
    'peakNits': peakNits,
    'framesPresented': framesPresented,
  };
}

class NativeVideo {
  static const _channel = MethodChannel('veylo/video');
  static final _changes = StreamController<void>.broadcast();
  static bool _listening = false;

  static Stream<void> get changed {
    if (!_listening) {
      _channel.setMethodCallHandler((call) async {
        if (call.method == 'changed') _changes.add(null);
      });
      _listening = true;
    }
    return _changes.stream;
  }

  static Future<Object?> _invoke(String method, [Object? args]) async {
    try {
      return await _channel.invokeMethod<Object>(method, args);
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  static Future<NativeScreen> screen() async {
    final result = await _invoke('screen');
    if (result is! Map) return const NativeScreen();
    return NativeScreen(
      known: result['known'] == true,
      hdr10: result['hdr10'] == true,
      hlg: result['hlg'] == true,
      hdr10Plus: result['hdr10Plus'] == true,
      dolbyVision: result['dolbyVision'] == true,
      peakNits: (result['peakNits'] as num?)?.toInt() ?? 0,
      headroom: (result['headroom'] as num?)?.toDouble() ?? 0,
    );
  }

  static Future<NativeAttach> attach(
    int handle, {
    required bool hdrOutput,
  }) async {
    var result = await _invoke('attach', {
      'handle': handle,
      'hdrOutput': hdrOutput,
    });
    if (Platform.isLinux && result is bool) {
      // The original runner returns false when the argument isn't a bare handle.
      if (!result) result = await _invoke('attach', handle);
      return NativeAttach(ok: result == true, path: 'wayland-subsurface');
    }
    if (result is! Map) return const NativeAttach();
    return NativeAttach(
      ok: result['ok'] == true,
      path: result['path'] as String? ?? '',
      error: result['error'] as String?,
    );
  }

  static Future<NativePicture?> refresh() async {
    final result = await _invoke('refresh');
    if (result is! Map) return null;
    return NativePicture(
      hdr: result['hdr'] == true,
      transfer: result['transfer'] as String? ?? '',
      peakNits: (result['peakNits'] as num?)?.toInt() ?? 0,
      framesPresented: (result['framesPresented'] as num?)?.toInt() ?? -1,
    );
  }

  static Future<bool> setMode({
    required bool direct,
    required bool software,
  }) async =>
      await _invoke('setMode', {'direct': direct, 'software': software}) ==
      true;

  static Future<void> layout({
    required double aspect,
    required BoxFit fit,
  }) async {
    await _invoke('layout', {'aspect': aspect, 'fit': fit.name});
  }

  static Future<bool> setRect(Rect? rect) async =>
      await _invoke(
        'setRect',
        rect == null
            ? null
            : {
                'x': rect.left,
                'y': rect.top,
                'w': rect.width,
                'h': rect.height,
              },
      ) ==
      true;

  static Future<void> detach() async {
    await _invoke('detach');
  }
}

/// Keeps native output decisions and recovery together for the lifetime of one mpv player.
class NativeVideoPlayback {
  NativeVideoPlayback({
    required this.player,
    required this.onUpdate,
    required this.onFallback,
    required this.onScreen,
    required this.sourceLabel,
    this.pictureAdjusted = _notAdjusted,
  });

  static bool _notAdjusted() => false;

  final Player player;
  final VoidCallback onUpdate;
  final VoidCallback onFallback;
  final Future<void> Function(NativeScreen) onScreen;
  final String? Function() sourceLabel;

  /// Whether brightness, contrast, saturation or gamma differ from neutral (only mpv's renderer
  /// applies them, so Android leaves direct output).
  final bool Function() pictureAdjusted;
  final _subscriptions = <StreamSubscription<dynamic>>[];
  final _textureOptions = <String, String>{};
  NativeScreen _screen = const NativeScreen();
  AndroidModeDecision? _mode;
  Stopwatch? _modeSince;
  bool _directFailed = false;
  bool _hdrOutput = true;
  BoxFit _fit = BoxFit.contain;
  (double, BoxFit)? _layout;
  Timer? _poll;
  Future<void>? _pending;
  Future<NativeAttach>? _attaching;
  bool _refreshRequested = false;
  bool _screenRequested = false;
  bool _closed = false;
  int _generation = 0;
  Duration? _lastPosition;
  Duration _advanced = Duration.zero;
  // The presentation watchdog checks each source once, early in playback: later the surface can
  // legitimately go away (Android in the background sets vo=null until it comes back).
  bool _verified = false;

  String? _path;
  String? get path => _path;
  String? _attachedPath;
  String? get attachedPath => _attachedPath;
  bool _attachingNative = false;

  /// Why the native picture path didn't attach (null when it did, or before trying).
  String? attachError;

  /// Whether the player must paint transparent: a native picture is (or is about to be) below
  /// it. While attaching, Windows checks that the window really is see-through.
  bool get transparent => _path != null || _attachingNative;
  NativePicture? _picture;
  NativePicture? get picture => _picture;
  String _label = '';
  String get label => _label;
  bool get direct => _path == 'android-surface' && _mode?.direct == true;

  NativePlayer? get _mpv {
    final platform = player.platform;
    return platform is NativePlayer ? platform : null;
  }

  /// The user's hardware decoding setting: 'auto', 'copy' (mpv always draws) or 'no' (software).
  String hwdecMode = 'auto';

  Future<NativeAttach> start({required bool hdrOutput, required BoxFit fit}) =>
      _attaching = _attach(hdrOutput, fit);

  Future<NativeAttach> _attach(bool hdrOutput, BoxFit fit) async {
    _hdrOutput = hdrOutput;
    _fit = fit;
    _screen = await NativeVideo.screen();
    await onScreen(_screen);
    if (_closed) return const NativeAttach();

    final mpv = _mpv;
    var attach = const NativeAttach();
    if (mpv != null &&
        (Platform.isAndroid ||
            Platform.isWindows ||
            Platform.isMacOS ||
            Platform.isLinux)) {
      // A native VO can change these options. Restore the texture profile before handing
      // the running player to media_kit, whose controller only sets its own subset.
      for (final name in [
        'wid',
        'gpu-api',
        'gpu-context',
        'opengl-es',
        'force-window',
        'keepaspect',
        'panscan',
        'target-colorspace-hint',
        'target-trc',
        'target-prim',
        'target-peak',
      ]) {
        final value = await _property('options/$name');
        if (value.isNotEmpty) _textureOptions[name] = value;
      }
      final handle = await mpv.handle;
      if (_closed) return const NativeAttach();
      _attachingNative = true;
      onUpdate();
      try {
        // Let the transparent player reach the screen before the native side looks behind it.
        // Bounded: under a test binding frames only run while the test pumps.
        for (var i = 0; i < 2; i++) {
          await Future.any([
            WidgetsBinding.instance.endOfFrame,
            Future<void>.delayed(const Duration(milliseconds: 250)),
          ]);
        }
        if (_closed) return const NativeAttach();
        attach = await NativeVideo.attach(handle, hdrOutput: hdrOutput);
      } finally {
        _attachingNative = false;
      }
      if (attach.ok) {
        _path = attach.path;
        _attachedPath = attach.path;
      } else {
        attachError =
            attach.error ?? (attach.path.isEmpty ? 'unavailable' : 'refused');
      }
    }
    if (_closed) return attach;

    _subscriptions.add(
      player.stream.videoParams.listen((_) {
        _tracks = null;
        unawaited(refresh());
      }),
    );
    _subscriptions.add(
      player.stream.tracks.listen((_) {
        _tracks = null;
        unawaited(refresh());
      }),
    );
    _subscriptions.add(
      player.stream.track.listen((_) {
        _tracks = null;
        unawaited(refresh());
      }),
    );
    if (_path != null) {
      _subscriptions.add(player.stream.position.listen(_trackProgress));
      _subscriptions.add(player.stream.playing.listen(_updatePolling));
      _subscriptions.add(
        NativeVideo.changed.listen((_) {
          unawaited(refresh(readScreen: true));
        }),
      );
    }
    return attach;
  }

  /// mpv's track list, read again only when the tracks, the selection or the video change (the
  /// 2 s refresh doesn't re-parse it).
  List<Map<String, dynamic>>? _tracks;

  void beginSource() {
    _tracks = null;
    _generation++;
    _directFailed = false;
    _lastPosition = null;
    _advanced = Duration.zero;
    _verified = false;
    _label = '';
    _picture = null;
  }

  void setFit(BoxFit fit) {
    _fit = fit;
    unawaited(refresh());
  }

  void _trackProgress(Duration position) {
    final previous = _lastPosition;
    if (previous == null &&
        (player.state.width ?? 0) <= 0 &&
        (player.state.videoParams.w ?? 0) <= 0) {
      return;
    }
    _lastPosition = position;
    if (previous == null || !player.state.playing || player.state.buffering) {
      return;
    }
    final step = position - previous;
    // Ignore seeks and the initial resume position.
    if (step > Duration.zero &&
        step.inMilliseconds <= 2000 * player.state.rate.clamp(1.0, 3.0)) {
      _advanced += step;
    }
  }

  void _updatePolling(bool playing) {
    if (!playing) {
      _poll?.cancel();
      _poll = null;
    } else if (!_closed && _path != null) {
      _poll ??= Timer.periodic(const Duration(seconds: 2), (_) {
        unawaited(refresh(readScreen: _path == 'android-surface'));
      });
    }
  }

  Future<String> _property(String name) async {
    try {
      return await _mpv?.getProperty(name) ?? '';
    } catch (_) {
      return '';
    }
  }

  /// Coalesce mpv and native notifications while a refresh is in flight.
  Future<void> refresh({bool readScreen = false}) {
    if (_closed) return Future.value();
    _refreshRequested = true;
    _screenRequested |= readScreen;
    return _pending ??= _refreshLoop();
  }

  Future<void> _refreshLoop() async {
    try {
      while (_refreshRequested && !_closed) {
        _refreshRequested = false;
        final readScreen = _screenRequested;
        _screenRequested = false;
        await _refresh(readScreen);
      }
    } finally {
      _pending = null;
    }
  }

  Future<void> _refresh(bool readScreen) async {
    final generation = _generation;
    bool current() => !_closed && generation == _generation;
    if (readScreen && _path != null) {
      final screen = await NativeVideo.screen();
      if (!current()) return;
      // Polled every 2 s on Android: tell the backend only when the screen really changed.
      if (screen != _screen) {
        _screen = screen;
        await onScreen(screen);
        if (!current()) return;
      }
    }
    final params = player.state.videoParams;
    final transfer = params.gamma ?? '';
    final tracks = _tracks ??= decodeMpvTracks(await _property('track-list'));
    if (!current()) return;
    final dvProfile = dolbyVisionProfile(tracks, params.colormatrix);

    final wasDirect = direct;
    if (_path == 'android-surface') {
      await _updateAndroid(params, transfer, tracks, dvProfile, current);
      if (!current()) return;
    }

    if (_path != null) {
      final picture = await NativeVideo.refresh();
      if (!current()) return;
      _picture = picture;
    }

    final picture = _picture;
    final reportedHdr = _path != null && picture?.hdr == true;
    final effectiveTransfer = transfer.isEmpty && dvProfile == 5
        ? 'pq'
        : transfer;
    final newLabel = pictureLabel(
      effectiveTransfer,
      label: sourceLabel(),
      dvProfile: dvProfile,
      screen: reportedHdr && !direct && picture?.transfer == 'hlg'
          ? const NativeScreen(hlg: true)
          : _screen,
      direct:
          (direct && (picture == null || reportedHdr)) ||
          (reportedHdr && picture?.transfer == 'hlg'),
      target: reportedHdr ? picture!.transfer : '',
    );
    if (_label != newLabel || wasDirect != direct) {
      _label = newLabel;
      onUpdate();
    }

    final modeSettled =
        _modeSince == null || _modeSince!.elapsed >= const Duration(seconds: 2);
    if (_path != null &&
        !_verified &&
        modeSettled &&
        _advanced >= const Duration(seconds: 4)) {
      final configured = await _property('vo-configured');
      if (!current()) return;
      if (picture?.framesPresented == 0 ||
          (configured == 'no' || configured == 'false')) {
        await _fallback();
      } else {
        _verified = true;
      }
    }
  }

  Future<void> _updateAndroid(
    VideoParams params,
    String transfer,
    List<Map<String, dynamic>> tracks,
    int dvProfile,
    bool Function() current,
  ) async {
    if (_mode?.direct == true &&
        (_modeSince?.elapsed ?? Duration.zero) >= const Duration(seconds: 2)) {
      final hwdec = await _property('hwdec-current');
      if (!current()) return;
      if (hwdec.isEmpty || hwdec == 'no') _directFailed = true;
    }

    final subtitle = player.state.track.subtitle;
    final imageSubtitle =
        subtitle.image == true ||
        isImageSubtitleCodec(subtitle.codec) ||
        tracks.any(
          (track) =>
              track['type'] == 'sub' &&
              track['selected'] == true &&
              (track['image'] == true ||
                  isImageSubtitleCodec(track['codec'] as String?)),
        );
    final styledSubtitle =
        isStyledSubtitleCodec(subtitle.codec) ||
        tracks.any(
          (track) =>
              track['type'] == 'sub' &&
              track['selected'] == true &&
              isStyledSubtitleCodec(track['codec'] as String?),
        );
    final wanted = androidMode(
      transfer: transfer,
      dvProfile: dvProfile,
      screen: _screen,
      hdrOutput: _hdrOutput,
      imageSubtitle: imageSubtitle,
      pictureAdjusted: pictureAdjusted(),
      directAllowed: !_directFailed && hwdecMode == 'auto',
      softwareDecoding: hwdecMode == 'no',
      styledSubtitle: styledSubtitle,
    );
    if (_mode != wanted) {
      final applied = await NativeVideo.setMode(
        direct: wanted.direct,
        software: wanted.software,
      );
      if (!current()) {
        _mode = null;
        return;
      }
      if (applied) {
        _mode = wanted;
        _modeSince = Stopwatch()..start();
      }
    }

    var aspect = params.aspect ?? 0;
    if (params.rotate == 90 || params.rotate == 270) {
      if (aspect > 0) aspect = 1 / aspect;
    }
    final layout = (aspect, _fit);
    if (aspect.isFinite && aspect > 0 && _layout != layout) {
      await NativeVideo.layout(aspect: aspect, fit: _fit);
      _layout = layout;
    }
  }

  Future<void> _fallback() async {
    debugPrint('Veylo native video: $_path failed the presentation watchdog');
    _path = null;
    _updatePolling(false);
    await NativeVideo.detach();
    if (_closed) return;
    if (!Platform.isMacOS) await restoreTextureOptions();
    if (!_closed) {
      onFallback();
      _refreshRequested = true;
    }
  }

  Future<void> restoreTextureOptions() async {
    for (final entry in _textureOptions.entries) {
      if (_closed) return;
      try {
        await _mpv?.setProperty(entry.key, entry.value);
      } catch (_) {}
    }
  }

  Future<void> close() async {
    _closed = true;
    _updatePolling(false);
    for (final subscription in _subscriptions) {
      await subscription.cancel();
    }
    try {
      // Never let a stuck native call hold up the next player's start.
      await _attaching?.timeout(const Duration(seconds: 5));
      await _pending?.timeout(const Duration(seconds: 5));
    } catch (_) {
    } finally {
      await NativeVideo.detach();
    }
  }
}

class NativeTextSubtitles extends StatelessWidget {
  const NativeTextSubtitles({
    super.key,
    required this.player,
    required this.color,
    required this.scale,
    required this.position,
    required this.background,
  });

  final Player player;
  final String color;
  final double scale;
  final int position;
  final bool background;

  @override
  Widget build(BuildContext context) {
    final rgb =
        int.tryParse(color.replaceFirst('#', ''), radix: 16) ?? 0xF2EFEA;
    return IgnorePointer(
      child: StreamBuilder<List<String>>(
        stream: player.stream.subtitle,
        initialData: player.state.subtitle,
        builder: (context, snapshot) {
          final text = (snapshot.data ?? [])
              .where((s) => s.isNotEmpty)
              .join('\n');
          if (text.isEmpty) return const SizedBox.shrink();
          return LayoutBuilder(
            builder: (context, constraints) => Padding(
              padding: EdgeInsets.fromLTRB(
                16,
                0,
                16,
                constraints.maxHeight * (100 - position) / 100,
              ),
              child: Align(
                alignment: Alignment.bottomCenter,
                child: ColoredBox(
                  color: background
                      ? const Color(0xA8000000)
                      : const Color(0x00000000),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 2,
                    ),
                    child: Text(
                      text,
                      textAlign: TextAlign.center,
                      style: TextStyle(
                        color: Color(0xFF000000 | rgb),
                        fontSize: constraints.maxHeight * 0.05 * scale,
                        shadows: const [
                          Shadow(color: Color(0xDD000000), blurRadius: 4),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
          );
        },
      ),
    );
  }
}
