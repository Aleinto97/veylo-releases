import 'dart:async';
import 'dart:io' show Platform;
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:media_kit/media_kit.dart';

import 'hdr_policy.dart';
import 'rust_player.dart'
    show RustStyledSubtitle, RustSubtitleAlign, RustSubtitleBitmap;

export 'hdr_policy.dart' show NativeScreen;

class NativeAttach {
  const NativeAttach({
    this.ok = false,
    this.path = '',
    this.error,
    this.textureId,
  });

  /// The Rust player's picture drawn by Flutter as a GL texture (X11 / XWayland, where the
  /// Wayland subsurface can't attach): show it with `Texture(textureId: textureId!)`.
  static const rustTexturePath = 'flutter-gl-texture-rust';

  /// Windows: the Rust player's Direct3D 11 picture shared with Flutter as a GPU texture
  /// (where the video window can't sit behind a see-through Flutter window).
  static const rustWindowsTexturePath = 'windows-gpu-texture-rust';

  /// The paths where the runner presents the Rust player's picture natively, behind a
  /// transparent Flutter view: Linux's Wayland subsurface, macOS's Core Animation layer,
  /// Windows' video window and Android's SurfaceView.
  static const rustNativePaths = {
    'wayland-subsurface',
    'wayland-subsurface-rust',
    'rust-wayland',
    'macos-layer-rust',
    'windows-window-rust',
    'android-surface-rust',
  };

  /// The paths where Flutter draws the Rust player's picture as a [Texture].
  static const rustTexturePaths = {rustTexturePath, rustWindowsTexturePath};

  /// Whether [path] is one of the Rust player's Flutter texture paths (Linux GL, Windows D3D).
  static bool isRustTexturePath(String path) => rustTexturePaths.contains(path);

  final bool ok;
  final String path;
  final String? error;

  /// The Flutter texture to show when [path] is one of [rustTexturePaths]; null for the
  /// native paths (the picture is behind a transparent Flutter window there).
  final int? textureId;

  /// Whether Flutter itself must draw the picture (a [Texture]) instead of leaving a hole.
  bool get isTexture => ok && textureId != null;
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

/// What the Rust player's Wayland video asked the compositor for, as
/// [NativeVideo.setRustColor] reports it.
@immutable
class RustColorResult {
  const RustColorResult({
    required this.hdrActive,
    required this.p3Active,
    required this.wideGamut,
    required this.transfer,
  });

  /// A plain SDR BT.709 picture: no colour management, unsupported runner or an error.
  static const none = RustColorResult(
    hdrActive: false,
    p3Active: false,
    wideGamut: false,
    transfer: 'bt.1886',
  );

  /// The compositor shows HDR natively.
  final bool hdrActive;

  /// The compositor takes a Display P3 picture.
  final bool p3Active;

  /// The surface's colour space is wider than BT.709 (P3 or BT.2020).
  final bool wideGamut;

  /// The transfer function the surface was described with (`pq`, `hlg`, `bt.1886`, ...).
  final String transfer;

  @override
  bool operator ==(Object other) =>
      other is RustColorResult &&
      other.hdrActive == hdrActive &&
      other.p3Active == p3Active &&
      other.wideGamut == wideGamut &&
      other.transfer == transfer;

  @override
  int get hashCode => Object.hash(hdrActive, p3Active, wideGamut, transfer);

  @override
  String toString() =>
      'RustColorResult(hdrActive: $hdrActive, p3Active: $p3Active, '
      'wideGamut: $wideGamut, transfer: $transfer)';
}

class NativeVideo {
  static const _channel = MethodChannel('veylo/video');
  static int? _textureId;

  /// The Rust player's Flutter texture while it is attached as one (see
  /// [NativeAttach.rustTexturePaths]: Linux's GL texture, Windows' D3D texture); null
  /// otherwise.
  static int? get textureId => _textureId;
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

  /// Hands the runner's video the native Rust player instead of an mpv handle. [hooksPtr] is
  /// `VeyloBridge.rustPlayerRenderHooksPtr`: the render hooks vtable on Linux
  /// (`wayland-subsurface` / [NativeAttach.rustTexturePath]) and macOS (`macos-layer-rust`),
  /// the Direct3D 11 presenter on Windows (`windows-window-rust` /
  /// [NativeAttach.rustWindowsTexturePath]), and `0` on Android (`android-surface-rust`), whose
  /// runner reaches the engine over JNI and ignores it.
  static Future<NativeAttach> attachRust(
    int hooksPtr, {
    required bool hdrOutput,
  }) async {
    _textureId = null;
    final result = await _invoke('attachRust', {
      'hooks': hooksPtr,
      'hdrOutput': hdrOutput,
    });
    if (result is bool) {
      return NativeAttach(ok: result, path: result ? 'rust-wayland' : '');
    }
    if (result is! Map) return const NativeAttach(error: 'unavailable');
    final ok = result['ok'] == true;
    final textureId = ok ? (result['textureId'] as num?)?.toInt() : null;
    _textureId = textureId;
    return NativeAttach(
      ok: ok,
      path: result['path'] as String? ?? '',
      error: result['error'] as String?,
      textureId: textureId,
    );
  }

  /// The Rust player's texture size in physical pixels (the [Texture] widget's size times the
  /// device pixel ratio), so the picture is drawn at the size it is shown. False when no
  /// texture is attached.
  static Future<bool> setTextureSize(int width, int height) async {
    if (_textureId == null || width <= 0 || height <= 0) return false;
    return await _invoke('setSize', {'width': width, 'height': height}) == true;
  }

  /// The native picture's fit mode: 0 contain, 1 cover (crop), 2 fill (stretch).
  static int fitModeToInt(BoxFit fit) => switch (fit) {
    BoxFit.cover => 1,
    BoxFit.fill => 2,
    _ => 0,
  };

  /// Sets how the native picture fills the window (the Rust player's Wayland video).
  static Future<bool> setFit(BoxFit fit) async =>
      await _invoke('setFit', fitModeToInt(fit)) == true;

  /// Tells the Rust player's Wayland video what the picture is: [hdr] with its [transfer]
  /// (`pq`, `hlg`) asks the compositor for native HDR, `sdr` for a plain picture. [gamut] is
  /// the user's output-gamut choice (`auto`, `bt709`, `p3`): with `auto` or `p3` the runner
  /// asks the compositor for Display P3 where its colour management offers it.
  ///
  /// [RustColorResult.hdrActive] means the compositor now shows HDR natively (the engine should
  /// pass HDR through instead of tone mapping it); [RustColorResult.p3Active] means it takes a
  /// Display P3 picture. Both are false where that isn't supported (other platforms, old
  /// runners).
  static Future<RustColorResult> setRustColor({
    required bool hdr,
    required String transfer,
    String gamut = 'auto',
  }) async {
    final result = await _invoke('setRustColor', {
      'hdr': hdr,
      'transfer': hdr ? transfer : 'sdr',
      'gamut': gamut,
    });
    if (result is bool) {
      final active = hdr && result;
      return active
          ? RustColorResult(
              hdrActive: true,
              p3Active: false,
              wideGamut: true,
              transfer: transfer,
            )
          : RustColorResult.none;
    }
    if (result is! Map) return RustColorResult.none;
    final hdrActive = hdr && result['hdrActive'] == true;
    final p3Active = result['p3Active'] == true;
    final wideGamut = result['wideGamut'] == true || hdrActive || p3Active;
    if (!hdrActive && !p3Active && !wideGamut) return RustColorResult.none;
    final name = result['transfer'];
    return RustColorResult(
      hdrActive: hdrActive,
      p3Active: p3Active,
      wideGamut: wideGamut,
      transfer: name is String && name.isNotEmpty
          ? name
          : (hdrActive ? transfer : RustColorResult.none.transfer),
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
    _textureId = null;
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
    return IgnorePointer(
      child: StreamBuilder<List<String>>(
        stream: player.stream.subtitle,
        initialData: player.state.subtitle,
        builder: (context, snapshot) => SubtitleTextView(
          text: (snapshot.data ?? []).where((s) => s.isNotEmpty).join('\n'),
          color: color,
          scale: scale,
          position: position,
          background: background,
        ),
      ),
    );
  }
}

/// One subtitle cue drawn by Flutter, with the player's subtitle appearance settings.
///
/// With [styled] spans it draws the engine's inline styling (bold, italic, underline,
/// colour) and placement; otherwise the plain [text] at the bottom. With [regions] it
/// draws every region at once, each at its own placement (a sign at the top while the
/// dialogue stays at the viewer's subtitle position).
class SubtitleTextView extends StatelessWidget {
  const SubtitleTextView({
    super.key,
    required this.text,
    required this.color,
    required this.scale,
    required this.position,
    required this.background,
    this.styled,
    this.regions = const [],
  });

  final String text;
  final String color;
  final double scale;
  final int position;
  final bool background;
  final RustStyledSubtitle? styled;
  final List<RustStyledSubtitle> regions;

  @override
  Widget build(BuildContext context) {
    final shown = [
      for (final r in regions)
        if (r.spans.any((s) => s.text.isNotEmpty)) r,
    ];
    if (shown.isNotEmpty) return _buildRegions(shown);
    final rich = styled != null && styled!.spans.isNotEmpty ? styled : null;
    if (rich == null && text.isEmpty) return const SizedBox.shrink();
    final baseColor = _baseColor;
    final align = rich?.align ?? RustSubtitleAlign.bottom;
    return LayoutBuilder(
      builder: (context, constraints) {
        final height = _height(context, constraints);
        final baseStyle = _baseStyle(height, baseColor);
        final Widget label = rich == null
            ? Text(text, textAlign: TextAlign.center, style: baseStyle)
            : _richLabel(rich, baseStyle, baseColor);
        return _place(align, height, _boxed(label));
      },
    );
  }

  /// Every region at once; regions sharing a placement stack in reading order.
  Widget _buildRegions(List<RustStyledSubtitle> shown) {
    final baseColor = _baseColor;
    return LayoutBuilder(
      builder: (context, constraints) {
        final height = _height(context, constraints);
        final baseStyle = _baseStyle(height, baseColor);
        return Stack(
          fit: StackFit.expand,
          children: [
            for (final align in RustSubtitleAlign.values)
              if (shown.any((r) => r.align == align))
                _place(
                  align,
                  height,
                  Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      for (final r in shown)
                        if (r.align == align)
                          _boxed(_richLabel(r, baseStyle, baseColor)),
                    ],
                  ),
                ),
          ],
        );
      },
    );
  }

  Color get _baseColor {
    final rgb =
        int.tryParse(color.replaceFirst('#', ''), radix: 16) ?? 0xF2EFEA;
    return Color(0xFF000000 | rgb);
  }

  static double _height(BuildContext context, BoxConstraints constraints) =>
      constraints.maxHeight.isFinite
      ? constraints.maxHeight
      : MediaQuery.sizeOf(context).height;

  TextStyle _baseStyle(double height, Color baseColor) => TextStyle(
    color: baseColor,
    fontSize: height * 0.05 * scale,
    shadows: const [Shadow(color: Color(0xDD000000), blurRadius: 4)],
  );

  static Widget _richLabel(
    RustStyledSubtitle rich,
    TextStyle baseStyle,
    Color baseColor,
  ) => Text.rich(
    TextSpan(
      style: baseStyle,
      children: [
        for (final span in rich.spans)
          TextSpan(
            text: span.text,
            style: TextStyle(
              fontWeight: span.bold ? FontWeight.w700 : null,
              fontStyle: span.italic ? FontStyle.italic : null,
              decoration: span.underline ? TextDecoration.underline : null,
              decorationColor: span.underline
                  ? span.flutterColor ?? baseColor
                  : null,
              color: span.flutterColor ?? baseColor,
            ),
          ),
      ],
    ),
    textAlign: TextAlign.center,
  );

  Widget _boxed(Widget label) => ColoredBox(
    color: background ? const Color(0xA8000000) : const Color(0x00000000),
    child: Padding(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
      child: label,
    ),
  );

  /// Places [child] at [align]: signs near the top, dialogue at the viewer's position.
  Widget _place(RustSubtitleAlign align, double height, Widget child) {
    final (alignment, padding) = switch (align) {
      RustSubtitleAlign.top => (
        Alignment.topCenter,
        EdgeInsets.fromLTRB(16, height * 0.06, 16, 0),
      ),
      RustSubtitleAlign.middle => (
        Alignment.center,
        const EdgeInsets.symmetric(horizontal: 16),
      ),
      RustSubtitleAlign.bottom => (
        Alignment.bottomCenter,
        EdgeInsets.fromLTRB(16, 0, 16, height * (100 - position) / 100),
      ),
    };
    return Padding(
      padding: padding,
      child: Align(alignment: alignment, child: child),
    );
  }
}

/// A bitmap subtitle (Blu-ray PGS) drawn over the picture where the disc placed it.
///
/// [fit] must match the video's fit so the bitmap lands on the displayed video rectangle.
class PgsSubtitleOverlay extends StatefulWidget {
  const PgsSubtitleOverlay({
    super.key,
    required this.bitmap,
    this.fit = BoxFit.contain,
  });

  final RustSubtitleBitmap? bitmap;
  final BoxFit fit;

  @override
  State<PgsSubtitleOverlay> createState() => _PgsSubtitleOverlayState();
}

class _PgsSubtitleOverlayState extends State<PgsSubtitleOverlay> {
  static final _noPixels = Uint8List(0);

  ui.Image? _image;

  /// The placement of [_image] only: once the pixels are uploaded the raw RGBA (megabytes
  /// for a full-frame sign) is not kept next to the GPU image.
  RustSubtitleBitmap? _shown;

  /// The id of the bitmap [_image] shows (0 = none).
  int _shownId = 0;
  int _decoding = 0;

  @override
  void initState() {
    super.initState();
    _decode(widget.bitmap);
  }

  @override
  void didUpdateWidget(PgsSubtitleOverlay old) {
    super.didUpdateWidget(old);
    if (widget.bitmap?.id != old.bitmap?.id) _decode(widget.bitmap);
  }

  void _decode(RustSubtitleBitmap? bitmap) {
    final token = ++_decoding;
    // Already on screen (the same cue handed back): nothing to upload again.
    if (bitmap != null && bitmap.id == _shownId && _image != null) return;
    if (bitmap == null ||
        bitmap.width <= 0 ||
        bitmap.height <= 0 ||
        bitmap.rgba.length < bitmap.width * bitmap.height * 4) {
      _replace(null, null);
      return;
    }
    ui.decodeImageFromPixels(
      bitmap.rgba,
      bitmap.width,
      bitmap.height,
      ui.PixelFormat.rgba8888,
      (image) {
        if (!mounted || token != _decoding) {
          image.dispose();
          return;
        }
        _replace(image, _geometryOf(bitmap));
      },
    );
  }

  static RustSubtitleBitmap _geometryOf(RustSubtitleBitmap b) =>
      RustSubtitleBitmap(
        id: b.id,
        width: b.width,
        height: b.height,
        x: b.x,
        y: b.y,
        videoWidth: b.videoWidth,
        videoHeight: b.videoHeight,
        rgba: _noPixels,
      );

  void _replace(ui.Image? image, RustSubtitleBitmap? bitmap) {
    final old = _image;
    _shownId = bitmap?.id ?? 0;
    if (old == null && image == null) {
      _shown = null;
      return;
    }
    if (mounted) {
      setState(() {
        _image = image;
        _shown = bitmap;
      });
    } else {
      _image = image;
      _shown = bitmap;
    }
    old?.dispose();
  }

  @override
  void dispose() {
    _decoding++;
    _image?.dispose();
    _image = null;
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final image = _image;
    final bitmap = _shown;
    if (image == null || bitmap == null) return const SizedBox.expand();
    return IgnorePointer(
      child: CustomPaint(
        size: Size.infinite,
        painter: _PgsPainter(image: image, bitmap: bitmap, fit: widget.fit),
      ),
    );
  }
}

class _PgsPainter extends CustomPainter {
  _PgsPainter({required this.image, required this.bitmap, required this.fit});

  final ui.Image image;
  final RustSubtitleBitmap bitmap;
  final BoxFit fit;

  /// Where [bitmap] lands in a [size] box showing the video with [fit].
  static Rect? placement(RustSubtitleBitmap bitmap, BoxFit fit, Size size) {
    if (size.isEmpty) return null;
    final video = bitmap.videoWidth > 0 && bitmap.videoHeight > 0
        ? Size(bitmap.videoWidth.toDouble(), bitmap.videoHeight.toDouble())
        : size;
    final fitted = applyBoxFit(fit, video, size);
    if (fitted.source.isEmpty || fitted.destination.isEmpty) return null;
    final source = Alignment.center.inscribe(
      fitted.source,
      Offset.zero & video,
    );
    final dest = Alignment.center.inscribe(
      fitted.destination,
      Offset.zero & size,
    );
    final sx = dest.width / source.width;
    final sy = dest.height / source.height;
    return Rect.fromLTWH(
      dest.left + (bitmap.x - source.left) * sx,
      dest.top + (bitmap.y - source.top) * sy,
      bitmap.width * sx,
      bitmap.height * sy,
    );
  }

  @override
  void paint(Canvas canvas, Size size) {
    final dst = placement(bitmap, fit, size);
    if (dst == null) return;
    canvas.save();
    canvas.clipRect(Offset.zero & size);
    canvas.drawImageRect(
      image,
      Rect.fromLTWH(0, 0, image.width.toDouble(), image.height.toDouble()),
      dst,
      Paint()
        ..filterQuality = FilterQuality.medium
        ..isAntiAlias = true,
    );
    canvas.restore();
  }

  @override
  bool shouldRepaint(_PgsPainter old) =>
      old.image != image || old.bitmap.id != bitmap.id || old.fit != fit;
}
