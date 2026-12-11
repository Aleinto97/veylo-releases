import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart' show listEquals, visibleForTesting;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:material_ui/material_ui.dart'
    show CircularProgressIndicator, InputDecoration, TextField;
import 'package:media_kit/media_kit.dart';
import 'package:media_kit_video/media_kit_video.dart';

import '../bridge/veylo_bridge.dart';
import '../platform/app_channel.dart';
import '../platform/media_session.dart';
import '../player/mpv_profile.dart';
import '../player/native_video.dart';
import '../player/partial_file.dart';
import '../player/rust_player.dart';
import '../player/decode_health.dart';
import '../player/subtitle_languages.dart';
import '../state/app_state.dart';
import '../theme/veylo_theme.dart';
import '../widgets/finding_runner.dart';
import '../widgets/glass.dart';
import '../widgets/rust_stats_hud.dart';
import '../widgets/veylo_focus.dart';
import '../widgets/veylo_icons.dart';

enum _PlayerSheet {
  audio,
  subtitles,
  sources,
  episodes,
  clips,
  chapters,
  speed,
  sleep,
  picture,
  info,
  shortcuts,
}

typedef _Chapter = ({double start, String title});

/// What the skip pill and the Up Next card show: the skippable segment, the undo offer,
/// whether the card is up and its whole-second countdown (0 when the card is not).
typedef _SkipBanner = ({
  Map<String, dynamic>? segment,
  Map<String, dynamic>? undo,
  bool upNext,
  int countdown,
});

const _SkipBanner _noSkipBanner = (
  segment: null,
  undo: null,
  upNext: false,
  countdown: 0,
);

int _chapterIndexAt(List<_Chapter> chapters, double seconds) {
  for (var i = chapters.length - 1; i >= 0; i--) {
    if (seconds >= chapters[i].start) return i;
  }
  return -1;
}

/// Finds the chapter at a position without scanning the list on every tick: it remembers the
/// current chapter's `[start, end)` span, so a position still inside it (nearly every tick of
/// a playing video) answers at once. A new chapter list, a seek or a scrub out of the span
/// falls back to one scan (and the span is learned again).
@visibleForTesting
class ChapterSpanCursor {
  Object? _list;
  int _index = -1;
  double _start = double.infinity;
  double _end = double.negativeInfinity;

  /// How many full scans the cursor had to make.
  int scans = 0;

  /// Forgets the span (the chapter list changed under the same identity).
  void reset() {
    _list = null;
    _start = double.infinity;
    _end = double.negativeInfinity;
  }

  /// The index of the chapter at [seconds] (as [_chapterIndexAt]), -1 before the first.
  int indexAt(List<({double start, String title})> chapters, double seconds) {
    if (identical(chapters, _list) && seconds >= _start && seconds < _end) {
      return _index;
    }
    scans++;
    final index = _chapterIndexAt(chapters, seconds);
    // Every later chapter starts after [seconds]; the span ends at the earliest of them.
    var end = double.infinity;
    for (var i = index + 1; i < chapters.length; i++) {
      if (chapters[i].start < end) end = chapters[i].start;
    }
    _list = chapters;
    _index = index;
    _start = index < 0 ? double.negativeInfinity : chapters[index].start;
    _end = end;
    return index;
  }
}

/// Whether a native-player state should give up on the source right away: the engine
/// stopped on an error, or it reported one before decoding any picture (a hardware decoder that
/// died on frame 0 never shows one, so waiting for "no picture in time" only wastes seconds).
/// Errors during working playback are left alone, and an error already acted on is not repeated.
@visibleForTesting
bool rustErrorNeedsFallback(
  RustPlayerState s,
  RustPlayerState previous, {
  required bool firstFrame,
}) {
  final error = s.error;
  if (error == null) return false;
  // Audio output or codec limits are handled by rustAudioNeedsFallback; the engine continues
  // video-only instead of aborting playback fatally before frame 1.
  if (rustAudioStartError(error)) return false;
  final fatal = !s.loaded || (!firstFrame && s.decodedFrames == 0);
  if (!fatal) return false;
  return previous.error != error || previous.loaded != s.loaded;
}

/// Whether a native-player error during playback is the stream itself failing (connection,
/// HTTP or demux), which another source can fix, rather than a decoder problem.
@visibleForTesting
bool rustStreamDropped(RustPlayerState s) {
  final error = s.error;
  if (error == null) return false;
  // Audio that could not start is the engine's limit, not the stream's: it is handled by
  // rustAudioNeedsFallback rather than counted as the stream dropping.
  if (rustAudioStartError(error)) return false;
  if (!s.loaded) return true;
  final lower = error.toLowerCase();
  return const [
    'network',
    'demux',
    'http',
    'timed out',
    'connection',
  ].any(lower.contains);
}

/// Whether an engine message says audio could not start: a codec the engine can't decode, or
/// no output to play it on.
@visibleForTesting
bool rustAudioStartError(String message) {
  final lower = message.toLowerCase();
  if (!lower.contains('audio')) return false;
  return const [
    'codec',
    'unsupported',
    'not supported',
    'decoder',
    'output',
    'device',
  ].any(lower.contains);
}

/// Whether the native player's audio error should move on to another source: a codec the engine
/// can't decode (TrueHD, DTS-HD, ...), at start or after a track switch. A missing output device
/// is not (no source fixes that): the screen only says so. Once per error.
@visibleForTesting
bool rustAudioNeedsFallback(RustPlayerState s, RustPlayerState previous) {
  final error = s.audioError;
  if (error == null || error == previous.audioError) return false;
  final lower = error.toLowerCase();
  final output =
      lower.contains('output') ||
      lower.contains('device') ||
      lower.contains('no audio sink');
  if (output) return false;
  return const [
    'codec',
    'unsupported',
    'not supported',
    'decoder',
  ].any(lower.contains);
}

/// The release the diagnostics report names (`veylo-flutter@0.14.8` → `0.14.8`).
final String _appVersion = const String.fromEnvironment(
  'VEYLO_RELEASE',
  defaultValue: 'dev',
).split('@').last;

class PlayerScreen extends StatefulWidget {
  const PlayerScreen({super.key, required this.session});
  final PlaySession session;

  /// The mpv player of the screen currently open, for runtime tests (codec/size/drop metrics).
  @visibleForTesting
  static final ValueNotifier<Player?> debugActivePlayer =
      ValueNotifier<Player?>(null);

  /// The native Rust player of the screen currently open, for runtime tests.
  @visibleForTesting
  static final ValueNotifier<RustPlayerController?> debugRust =
      ValueNotifier<RustPlayerController?>(null);

  /// Number of player teardowns still closing their native engine/surface, for runtime tests.
  @visibleForTesting
  static int debugPendingShutdowns = 0;

  /// Engine events (open failures, libmpv fallbacks), oldest first, for runtime tests.
  @visibleForTesting
  static final List<String> debugEngineLog = <String>[];

  /// Fatal playback error shown on screen when no source could play, for runtime tests.
  @visibleForTesting
  static final ValueNotifier<String?> debugFatalError = ValueNotifier<String?>(
    null,
  );

  /// Active playback engine name ('rust', 'mpv', or 'none'), for runtime tests.
  @visibleForTesting
  static String get debugEngine => debugRust.value != null
      ? 'rust'
      : (debugActivePlayer.value != null ? 'mpv' : 'none');

  @visibleForTesting
  static NativeVideoPlayback? debugVideo;

  /// The reasons of automatic source switches, oldest first, for runtime tests.
  @visibleForTesting
  static final List<String> debugFailovers = <String>[];

  /// The last decode-health readings (inputs and skips), for runtime tests.
  @visibleForTesting
  static final List<String> debugDecodeLog = <String>[];

  static void _decodeNote(String line) {
    debugDecodeLog.add(line);
    if (debugDecodeLog.length > 24) debugDecodeLog.removeAt(0);
  }

  @override
  State<PlayerScreen> createState() => _PlayerScreenState();
}

class _PlayerScreenState extends State<PlayerScreen> {
  static const MethodChannel _windowChannel = MethodChannel('veylo/window');
  static Future<void> _videoTeardown = Future.value();

  // libmpv, created only off Linux when a source plays on it. Linux plays every source through
  // the native Rust player and never creates (or loads) libmpv.
  Player? _player;
  Future<Player?>? _playerReady;
  final _mediaSession = MediaSession.instance;
  late final int _mediaToken;
  bool _playOnOpen = true;
  int _mediaUpdatedAt = 0;
  bool _checkingFrameRate = false;
  // Frame drops while the picture plays: a device that can't decode this file in time.
  final _decodeHealth = DecodeHealth();
  bool _checkingDecode = false;
  int _openedAt = 0;
  bool _decodeVerdict = false;
  int _decodeCheckedAt = 0;
  double? _decodeFps;
  bool _reportedFrameRate = false;
  int _audioDeviceGraceUntil = 0;
  Set<String>? _audioDevices;
  VideoController? _controller;
  NativeVideoPlayback? _video;
  String _hwdecMode = 'auto';
  bool _hdrOutput = true;
  // libmpv's picture output has started (it then owns the native picture for this screen).
  bool _mpvVideoStarted = false;
  // Audio choices applied to libmpv when it is created.
  bool _audioPassthrough = false;
  String _streamLang = 'english';
  // Subtitle style changes are saved once the steppers settle, not on every press.
  final Map<String, dynamic> _pendingSubPrefs = {};
  Timer? _subPrefsSave;

  // Veylo's native Rust player. Linux: the only player (libmpv never loads). Windows, macOS,
  // Android (and Android TV): tried first on every source, and libmpv plays the same source
  // when it can't attach, can't open it, or fails during playback.
  static final RustEnginePolicy _enginePolicy = RustEnginePolicy.current;
  static bool get _rustWanted => _enginePolicy.triesRust;
  static bool get _rustOnly => _enginePolicy == RustEnginePolicy.rustOnly;
  // libmpv took over on this screen (Windows, macOS, Android): later sources play there too,
  // so the native picture never has to be taken back from libmpv's.
  bool _mpvTookOver = false;
  RustPlayerController? _rustPlayer;
  bool _useRustPlayer = false;
  bool _rustAttaching = false;
  RustPlayerState _rustState = RustPlayerState.empty;
  // Why the native player last could not play a source (shown in the telemetry HUD).
  String? _rustErrorReason;
  // The native player's picture went to the compositor as HDR (its own tone mapping is off).
  bool _rustNativeHdrActive = false;
  // The compositor takes a Display P3 picture (Wayland colour management).
  bool _rustP3Active = false;
  // The transfer last told to the Wayland video (null until the first picture of a source).
  RustTransfer? _rustColorTransfer;
  // The audio problem already shown for this source.
  String? _rustAudioErrorShown;
  // The next item's stream was already warmed for this screen.
  bool _prewarmedNext = false;
  bool _closing = false;
  final FocusNode _focus = FocusNode(debugLabel: 'Player');
  final FocusNode _tvPlayFocus = FocusNode(debugLabel: 'Player play/pause');
  final FocusNode _tvBackFocus = FocusNode(debugLabel: 'Player back');

  bool _playing = true;
  bool _loaded = false;
  // Android picture-in-picture: the activity shows a small window when you leave while playing.
  bool _inPip = false;
  bool _pipSupported = false;
  AppState? _pipApp;
  bool _fullscreen = false;
  final ValueNotifier<Duration> _posN = ValueNotifier<Duration>(Duration.zero);
  final ValueNotifier<Duration> _durN = ValueNotifier<Duration>(Duration.zero);
  final ValueNotifier<Duration> _bufN = ValueNotifier<Duration>(Duration.zero);
  late final Listenable _timelineListenable = Listenable.merge([
    _posN,
    _durN,
    _bufN,
  ]);
  static final Listenable _timelineIdle = Listenable.merge(const []);

  /// The seek bar's drag position in seconds (null when not scrubbing). A notifier, so a
  /// 60-120 Hz drag repaints the seek bar alone instead of the whole screen.
  final ValueNotifier<double?> _scrubN = ValueNotifier<double?>(null);
  late final Listenable _seekBarListenable = Listenable.merge([
    _posN,
    _durN,
    _bufN,
    _scrubN,
  ]);
  double? get _scrubValue => _scrubN.value;

  /// The skip intro/recap pill and the Up Next card, derived from the clock: changes only
  /// when the segment, the undo offer, the card or its whole-second countdown does, so a
  /// playing video with hidden controls draws no Flutter frames at all.
  final ValueNotifier<_SkipBanner> _skipBannerN = ValueNotifier<_SkipBanner>(
    _noSkipBanner,
  );

  /// The chapter the clock is in, for the Chapters sheet's highlight.
  final ValueNotifier<int> _chapterIndexN = ValueNotifier<int>(-1);

  /// The on-screen message (null when none).
  final ValueNotifier<String?> _osdN = ValueNotifier<String?>(null);

  /// The sleep timer's remaining time on its badge (ticks only while the controls show).
  final ValueNotifier<String?> _sleepLabelN = ValueNotifier<String?>(null);

  /// Mouse movement pokes the chrome at most this often, not on every pixel.
  final Stopwatch _hoverClock = Stopwatch()..start();
  int _lastHoverPokeMs = -1000;

  /// What the effects that follow the chrome (poll cadence, sleep badge tick) last saw.
  (bool, bool, bool)? _chromeEffectsKey;
  Duration get _position => _posN.value;
  Duration get _duration => _durN.value;
  Duration get _buffered => _bufN.value;
  double _volume = 100;
  double _lastNonZeroVolume = 100;
  bool _muted = false;
  double _speed = 1.0;
  BoxFit _fit = BoxFit.contain;
  String? _error;
  SourceItem? _source;
  String get _sourceUrl => _source?.url ?? widget.session.url;
  String? get _sourceQuality =>
      _source?.quality ?? (_source == null ? widget.session.quality : null);
  String? get _sourceHdr =>
      _source?.hdr ?? (_source == null ? widget.session.hdr : null);
  String? get _sourceSize =>
      _source?.size ?? (_source == null ? widget.session.size : null);
  int? get _sourceBytes =>
      _source?.sizeBytes ?? (_source == null ? widget.session.fileSize : null);

  String? _defaultUserAgent;
  String? _reconnectOptions;
  int _sourceGeneration = 0;
  bool _monitorSource = false;
  bool _firstFrame = false;
  Timer? _firstFrameTimer;
  Timer? _stallTimer;
  Duration _sourcePosition = Duration.zero;
  Duration _resumePosition = Duration.zero;
  final _sourceClock = Stopwatch()..start();
  final List<int> _decodeFailures = [];
  final Set<String> _failedSources = {};
  int _automaticSwitches = 0;
  bool _lengthChecked = false;
  AudioTrack? _carriedAudio;
  SubtitleTrack? _carriedSubtitle;
  bool _restoredSubtitle = false;

  List<AudioTrack> _audioTracks = [];
  AudioTrack _activeAudio = AudioTrack.auto();
  String _preferredAudioLang = 'english';
  bool _preferredAudioApplied = false;
  String? _subtitleFallbackLanguage;
  Timer? _subtitleFallbackTimer;
  bool _manualTrackSelected = false;
  List<SubtitleTrack> _subTracks = [];
  SubtitleTrack _activeSub = SubtitleTrack.auto();
  List<Map<String, dynamic>> _onlineSubs = [];
  Future<void>? _onlineSubsRequest;
  Object? _subtitleDownload;
  final _subSearch = TextEditingController();
  final _subSearchFocus = FocusNode();
  bool _externalAudioAttached = false;
  List<Map<String, dynamic>> _segments = [];
  List<Map<String, dynamic>> _onlineSegments = [];
  bool _segmentsRequested = false;
  bool _chaptersReady = false;
  bool _autoSkipIntro = true;
  final Set<(String, int)> _skippedSegments = {};
  final List<double> _backwardSeekTargets = [];
  Map<String, dynamic>? _undoSegment;
  Timer? _undoTimer;
  List<_Chapter> _chapters = const [];
  bool _chaptersRequested = false;
  Timer? _chapterRetry;

  bool _chromeVisible = true;
  bool _showStatsHud = false;

  /// The native player's stats HUD shows its tabs (Shift+I), not just the compact bar.
  bool _statsHudExpanded = false;
  final FocusNode _statsHudFocus = FocusNode(debugLabel: 'Stats HUD');
  Timer? _hideTimer;
  _PlayerSheet? _sheet;
  Timer? _osdTimer;
  Timer? _progressTimer;
  int _watchedAccumMs = 0;
  int _lastRecordedMs = 0;
  bool _sentProgress = false;
  Duration _recordPosition = Duration.zero;
  Duration _recordDuration = Duration.zero;
  bool _seekPending = false;
  // The native player's last seek target and when it was sent: until a reported position lands
  // near it, older polled positions do not pull the scrub bar back.
  Duration? _rustSeekTarget;
  int _rustSeekAt = 0;
  Future<void>? _progressWrite;
  Future<void>? _finalProgress;
  AppState? _appRef;

  // Sleep timer
  DateTime? _sleepUntil;
  bool _sleepEndOfItem = false;
  // Ends playback when the sleep timer runs out.
  Timer? _sleepExpiry;
  // Refreshes the badge's countdown once a second, only while the controls show.
  Timer? _sleepTick;

  // Subtitle appearance, sync delays, audio night mode & picture adjustments
  double _subScale = 1.0;
  int _subPos = 95;
  bool _subBg = false;
  String _subColor = '#F2EFEA';
  bool _nightMode = false;
  double _audioDelay = 0.0;
  double _subDelay = 0.0;
  int _brightness = 0;
  int _contrast = 0;
  int _saturation = 0;
  int _gamma = 0;
  // Native-player-only audio and picture processing.
  double _dialogueBoostDb = 0.0;
  bool _spatialAudio = false;
  double _sharpness = 0.0;
  double _deband = 0.0;
  RustHdrToneMapMode _hdrToneMap = RustHdrToneMapMode.spline;
  double _hdrTargetNits = 203.0;
  bool _dynamicPeak = true;
  double _contrastRecovery = 0.3;
  bool _perceptualGamut = true;
  // `auto` (Display P3 only where the compositor confirms it), `p3` or `bt709`.
  String _outputGamutPref = 'auto';
  // Streaming for the native player, applied when a source opens.
  bool _ssdCacheEnabled = true;
  // Off by default: a helper connection competes with the persistent stream on high-bitrate
  // sources and stutters; the SSD cache's look-ahead covers a single connection.
  bool _parallelHttp = false;
  // A mid-playback stream drop already moved on from this source.
  String? _droppedSource;
  bool _autoNext = true;
  bool _upNextDismissed = false;

  // Center button kick animation counters
  // (ValueNotifiers: a press animates only its own button, not the whole screen).
  final ValueNotifier<int> _rewKickN = ValueNotifier<int>(0);
  final ValueNotifier<int> _fwdKickN = ValueNotifier<int>(0);

  final List<StreamSubscription<dynamic>> _subs = [];

  @override
  void initState() {
    super.initState();
    if (Platform.isAndroid) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          unawaited(
            SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky),
          );
        }
      });
    }
    for (final source in widget.session.sources) {
      if (source.url == widget.session.url) {
        _source = source;
        break;
      }
    }
    _resumePosition = Duration(
      milliseconds: widget.session.startMs > 5000 ? widget.session.startMs : 0,
    );
    _onlineSubs = List<Map<String, dynamic>>.from(
      widget.session.initialSubtitles,
    );

    final session = widget.session;
    final episodeIndex = _episodeIndex;
    final episode = episodeIndex < 0 ? null : session.episodes[episodeIndex];
    final title =
        session.media?.name ?? session.clipContextTitle ?? session.title;
    final subtitle = episode != null
        ? [
            episode.label,
            episode.title,
          ].where((part) => part.isNotEmpty).join(' · ')
        : (session.videoId != null && session.title != title
              ? session.title
              : '');
    _mediaToken = _mediaSession.start(
      title: title,
      subtitle: subtitle,
      hasNext: _hasNextMedia,
      hasPrev: _hasPreviousEpisode,
    );
    _subs.add(_mediaSession.commands.listen(_onMediaCommand));
    _posN.addListener(_onClockChanged);
    _durN.addListener(_onClockChanged);
    _scrubN.addListener(_onClockChanged);
    _pokeChrome();
    unawaited(_configureAndOpen());
    _progressTimer = Timer.periodic(
      const Duration(seconds: 15),
      (_) => _checkpointProgress(),
    );
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      _appRef = AppStateScope.read(context);
      _appRef!
        ..onBeforeClosePlayer = _finishProgress
        ..onPlayerBack = _back;
      _focus.requestFocus();
      if (Platform.isAndroid) _initPip(_appRef!);
    });
  }

  /// libmpv for this screen, created on first use (never on Linux, where the native Rust player
  /// plays every source; elsewhere only once libmpv plays a source). Null once the screen is
  /// closing.
  Future<Player?> _ensureMpvPlayer() {
    if (_rustOnly) return Future.value();
    if (_player == null && (_closing || !mounted)) return Future.value();
    return _playerReady ??= _createMpvPlayer();
  }

  Future<Player?> _createMpvPlayer() async {
    // The screen's current choices, from before libmpv's own initial values arrive.
    final volume = _muted ? 0.0 : _volume;
    final speed = _speed;
    final player = _player = Player(
      configuration: const PlayerConfiguration(
        title: 'Veylo',
        vo: 'libmpv',
        osc: false,
        bufferSize: 256 << 20,
        libass: true,
        logLevel: MPVLogLevel.warn,
      ),
    );
    final video = _video = NativeVideoPlayback(
      player: player,
      onUpdate: () {
        if (mounted && !_closing) setState(() {});
      },
      onFallback: () {
        if (mounted && !_closing) setState(_useTexture);
      },
      onScreen: (screen) async {
        try {
          await VeyloBridge.instance.setScreen(screen);
        } catch (_) {}
      },
      sourceLabel: () => _sourceHdr,
      pictureAdjusted: () =>
          _brightness != 0 || _contrast != 0 || _saturation != 0 || _gamma != 0,
    )..hwdecMode = _hwdecMode;
    PlayerScreen.debugVideo = video;
    PlayerScreen.debugActivePlayer.value = player;

    if (Platform.isLinux || Platform.isWindows || Platform.isMacOS) {
      // media_kit already observes mpv's audio-device-list and emits typed devices.
      _subs.add(player.stream.audioDevices.listen(_onAudioDevices));
    }

    _subs.add(
      player.stream.playing.listen((p) {
        if (!mounted || !_monitorSource) return;
        if (p) {
          _attachExternalAudio();
          _watchFirstFrame(_sourceGeneration);
        } else {
          _firstFrameTimer?.cancel();
          _firstFrameTimer = null;
        }
        if (_playing != p) setState(() => _playing = p);
        _updateMediaSession();
        unawaited(_syncPip());
        _updateStallWatchdog();
      }),
    );
    _subs.add(player.stream.position.listen(_onPosition));
    _subs.add(player.stream.buffering.listen((_) => _updateStallWatchdog()));
    _subs.add(
      player.stream.duration.listen((d) {
        if (!mounted || !_monitorSource) return;
        _onDuration(d);
      }),
    );
    _subs.add(
      player.stream.completed.listen((done) {
        if (done) _onCompleted();
      }),
    );
    _subs.add(
      player.stream.buffer.listen((b) {
        if (mounted && _monitorSource) _bufN.value = b;
      }),
    );
    _subs.add(
      player.stream.volume.listen((v) {
        if (mounted) {
          setState(() {
            _volume = v;
            if (v > 0) {
              _lastNonZeroVolume = v;
              _muted = false;
            }
          });
        }
      }),
    );
    _subs.add(
      player.stream.rate.listen((r) {
        if (!mounted) return;
        setState(() => _speed = r);
        if (_monitorSource) _updateMediaSession();
      }),
    );
    _subs.add(
      player.stream.tracks.listen((t) {
        if (mounted && _monitorSource) _onTracks(t.audio, t.subtitle);
      }),
    );
    _subs.add(
      player.stream.track.listen((t) {
        if (mounted && _monitorSource) {
          setState(() {
            _activeAudio = t.audio;
            _activeSub = t.subtitle;
          });
          if (!_preferredAudioApplied && _audioTracks.isNotEmpty) {
            _ensurePreferredAudioTrack(_audioTracks);
          }
        }
      }),
    );
    _subs.add(
      player.stream.error.listen((error) {
        if (!mounted ||
            !_monitorSource ||
            error.isEmpty ||
            _isDecodeFailure(error)) {
          return;
        }
        if (isFatalPlayerError(error)) _failSource('fatal playback error');
      }),
    );
    _subs.add(
      player.stream.log.listen((log) {
        if (!mounted || !_monitorSource || !_isDecodeFailure(log.text)) return;
        final now = _sourceClock.elapsedMilliseconds;
        _decodeFailures.removeWhere((at) => now - at > 10000);
        _decodeFailures.add(now);
        if (_decodeFailures.length >= 10) _failSource('repeated decode errors');
      }),
    );

    final platform = player.platform;
    if (platform is NativePlayer) {
      await applyMpvProfile(
        platform,
        hwdecMode: _hwdecMode,
        fit: _fit,
        subColor: _subColor,
        subScale: _subScale,
        subPos: _subPos,
        subBg: _subBg,
      );
      Future<void> setProp(String k, String v) async {
        try {
          await platform.setProperty(k, v);
        } catch (_) {}
      }

      // Audio policy: prefer configured language, then fall back to the film's original language
      // (so a Korean film with French+Korean tracks plays Korean rather than a French default dub).
      await setProp(
        'audio-spdif',
        _audioPassthrough ? 'ac3,eac3,dts,dts-hd,truehd' : '',
      );
      if (_nightMode) {
        await setProp('af', 'lavfi=[dynaudnorm=f=150:g=15:p=0.9]');
      }
      final alangParts = <String>[
        ..._langCodeList(_streamLang).where((c) => c.length <= 6),
        ..._langCodeList(widget.session.originalLanguage)
            .where((c) => c.length <= 6),
      ];
      final uniqueAlang = <String>{...alangParts}.toList();
      if (uniqueAlang.isNotEmpty) {
        await setProp('alang', uniqueAlang.join(','));
      }
      // Choices made on the screen before libmpv existed (e.g. while the native player played).
      if (_audioDelay != 0) {
        await setProp('audio-delay', _audioDelay.toStringAsFixed(2));
      }
      if (_subDelay != 0) {
        await setProp('sub-delay', _subDelay.toStringAsFixed(1));
      }
      if (_brightness != 0) await setProp('brightness', '$_brightness');
      if (_contrast != 0) await setProp('contrast', '$_contrast');
      if (_saturation != 0) await setProp('saturation', '$_saturation');
      if (_gamma != 0) await setProp('gamma', '$_gamma');
      try {
        _defaultUserAgent = await platform.getProperty('user-agent');
        _reconnectOptions = await platform.getProperty('stream-lavf-o');
      } catch (_) {}
    }
    if (volume != 100) await player.setVolume(volume).catchError((_) {});
    if (speed != 1.0) await player.setRate(speed).catchError((_) {});
    return player;
  }

  void _onDuration(Duration d) {
    _durN.value = d;
    _updateMediaSession();
    if (d <= Duration.zero) return;
    if (_checkFilmLength(d)) return;
    unawaited(_readFrameRate());
    _attachExternalAudio();
    if (!_chaptersRequested) {
      _chaptersRequested = true;
      unawaited(_readChapters(_sourceGeneration));
    } else if (_chaptersReady) {
      _mergeSegments();
    }
    final videoId = widget.session.videoId ?? widget.session.media?.id;
    if (!_segmentsRequested && videoId != null) {
      _segmentsRequested = true;
      unawaited(
        _fetchSegments(videoId, d.inMilliseconds / 1000, _sourceGeneration),
      );
    }
  }

  void _onCompleted() {
    if (!mounted || !_monitorSource || !_firstFrame) return;
    _updateMediaSession(playing: false);
    if (_sleepEndOfItem) {
      unawaited(_pause());
      _say('Sleep timer finished');
      setState(() => _sleepEndOfItem = false);
      _sleepLabelN.value = _sleepBadgeLabel();
      return;
    }
    if (_autoNext) _playNextMedia(automatic: true);
  }

  void _onTracks(List<AudioTrack> audio, List<SubtitleTrack> subtitle) {
    setState(() {
      _audioTracks = audio;
      _subTracks = subtitle;
    });
    _ensurePreferredAudioTrack(audio);
    _restoreSubtitle(subtitle);
    // media_kit includes the synthetic Auto and Off tracks in every update.
    if (_subtitleFallbackTimer == null &&
        !_manualTrackSelected &&
        _carriedSubtitle == null &&
        audio.any((track) => _isMediaTrack(track.id))) {
      final generation = _sourceGeneration;
      _subtitleFallbackTimer = Timer(const Duration(milliseconds: 800), () {
        unawaited(_applySubtitleFallback(generation));
      });
    }
  }

  // Engine routing: the native Rust player when it plays this source, libmpv otherwise.

  bool get _enginePlaying => _useRustPlayer ? _rustState.playing : _mpvPlaying;

  bool get _engineBuffering =>
      _useRustPlayer ? _rustState.buffering : _mpvBuffering;

  int get _engineWidth =>
      _useRustPlayer ? _rustState.width : (_player?.state.width ?? 0);

  bool get _mpvPlaying => _player?.state.playing ?? false;

  bool get _mpvBuffering => _player?.state.buffering ?? false;

  /// A native picture is (or is about to be) below the Flutter surface.
  bool get _pictureBelow =>
      (_video?.transparent ?? false) || _useRustPlayer || _rustAttaching;

  Future<void> _play() async {
    if (_useRustPlayer) return _rustPlayer!.play();
    await _player?.play().catchError((_) {});
  }

  Future<void> _pause() async {
    if (_useRustPlayer) return _rustPlayer!.pause();
    await _player?.pause().catchError((_) {});
  }

  Future<void> _playOrPause() async {
    if (_useRustPlayer) return _rustPlayer!.togglePause();
    await _player?.playOrPause().catchError((_) {});
  }

  void _setVolume(double percent) {
    if (_useRustPlayer) {
      final rust = _rustPlayer!;
      unawaited(rust.setVolume(percent));
      if (percent > 0 && _rustState.muted) unawaited(rust.setMuted(false));
    } else if (_player case final mpv?) {
      unawaited(mpv.setVolume(percent));
    }
  }

  void _setSpeed(double rate) {
    if (_useRustPlayer) {
      unawaited(_rustPlayer!.setSpeed(rate));
    } else if (_player case final mpv?) {
      unawaited(mpv.setRate(rate));
    }
  }

  Future<void> _setAudioTrack(AudioTrack track) async {
    if (!_useRustPlayer) return _player?.setAudioTrack(track);
    final id = int.tryParse(track.id);
    if (id != null) await _rustPlayer!.selectAudio(id);
  }

  Future<void> _setSubtitleTrack(SubtitleTrack track) async {
    if (!_useRustPlayer) return _player?.setSubtitleTrack(track);
    final rust = _rustPlayer!;
    if (track.id == 'no') {
      await rust.selectSubtitle(null);
    } else if (track.uri) {
      final error = await rust.loadSubtitle(
        track.id,
        headers: _subtitleHeaders(track.id),
      );
      if (error != null) throw StateError(error);
    } else if (int.tryParse(track.id) case final id?) {
      await rust.selectSubtitle(id);
    }
  }

  /// The stream's request headers for a subtitle served from the stream's own origin (they may
  /// carry credentials, so no other host gets them).
  Map<String, String>? _subtitleHeaders(String path) {
    final sub = Uri.tryParse(path);
    final src = Uri.tryParse(_sourceUrl);
    bool web(Uri? u) =>
        u != null &&
        (u.scheme == 'http' || u.scheme == 'https') &&
        u.host != '';
    if (!web(sub) || !web(src)) return null;
    if (sub!.scheme != src!.scheme ||
        sub.host != src.host ||
        sub.port != src.port) {
      return null;
    }
    final headers = _source?.headers ?? widget.session.headers;
    return headers.isEmpty ? null : headers;
  }

  /// The player settings' routing for the native player (hwdec_mode, audio passthrough).
  RustRouting get _rustRouting => rustCanPlayWithSettings(
    hwdecMode: _hwdecMode,
    audioPassthrough: _audioPassthrough,
    policy: _enginePolicy,
  );

  /// Whether this screen is still the one the app shows as playing: a screen the app replaced
  /// with a newer one (another episode, a clip) is not. Screens the app does not track (no
  /// active session at all) count as active.
  bool get _isActiveSession {
    final app = _appRef ?? AppStateScope.read(context);
    final active = app.activePlayer;
    return active == null || identical(active, widget.session);
  }

  /// The screen's native controller, made on first use.
  RustPlayerController _ensureRust() => _rustPlayer ??= RustPlayerController()
    ..state.addListener(_onRustState)
    ..wantDiagnostics = _showStatsHud;

  /// Opens the source in the native Rust player; false (with [_rustErrorReason] set) means it
  /// could not, and the caller moves on to the next source.
  Future<bool> _openRust(
    int generation,
    String url,
    Map<String, String> headers,
  ) async {
    // A screen that was replaced (rapid clip switching) must not spend 150-300 ms opening and
    // tearing down an engine nobody will watch, nor publish it as the active one.
    bool current() =>
        mounted &&
        !_closing &&
        _finalProgress == null &&
        generation == _sourceGeneration &&
        _isActiveSession;
    if (!current()) return false;
    // Settings that only libmpv serves (audio passthrough where libmpv is the fallback).
    final skip = _rustRouting.skipReason;
    if (skip != null) {
      _rustErrorReason = skip;
      return false;
    }
    final rust = _ensureRust();
    _syncPollProfile();
    // A machine with no usable decoder at all (asked once per run).
    final probe = await rust.probeOnce();
    if (!current()) return false;
    if (!probe.supported) {
      _rustErrorReason = probe.reason ?? 'unsupported';
      debugPrint('veylo: native player unavailable ($_rustErrorReason)');
      return false;
    }
    _rustNativeHdrActive = false;
    _rustP3Active = false;
    _rustColorTransfer = null;
    _rustAudioErrorShown = null;
    setState(() => _rustAttaching = true);
    try {
      // `_rustAttaching` makes the player transparent, so these frames have to follow it.
      // Bounded: under a test binding frames only run while the test pumps.
      for (var i = 0; i < 2; i++) {
        await Future.any([
          WidgetsBinding.instance.endOfFrame,
          Future<void>.delayed(const Duration(milliseconds: 250)),
        ]);
      }
      if (!current()) return false;
      final routing = _rustRouting;
      final audioUrl = _source == null
          ? widget.session.audioUrl
          : _source!.audioUrl;
      final result = await rust.open(
        url: url,
        headers: headers,
        // A separate audio stream plays alongside the picture in the engine.
        audioUrl: audioUrl,
        startSecs: _resumePosition.inMilliseconds / 1000,
        hdrOutput: _hdrOutput,
        preferHwdec: routing.preferHwdec,
        preferDmaBuf: routing.preferDmaBuf,
        diskCacheBytes: _ssdCacheEnabled ? 256 * 1024 * 1024 : 0,
        parallelConnections: _parallelHttp ? 2 : 1,
      );
      if (!current()) {
        if (result.active) await rust.close();
        return false;
      }
      if (!result.active) {
        _rustErrorReason = result.fallbackReason ?? 'unavailable';
        PlayerScreen.debugEngineLog.add('open-fail: $_rustErrorReason');
        debugPrint('veylo: native player could not open ($_rustErrorReason)');
        return false;
      }
      _rustErrorReason = null;
      _rustState = RustPlayerState.empty;
      _monitorSource = true;
      _audioDeviceGraceUntil = _sourceClock.elapsedMilliseconds + 2000;
      PlayerScreen.debugFatalError.value = null;
      PlayerScreen.debugRust.value = rust;
      setState(() {
        _useRustPlayer = true;
        _playing = _playOnOpen;
      });
      if (_playOnOpen) {
        _watchFirstFrame(generation);
      } else {
        unawaited(rust.pause());
      }
      // Carry the screen's choices over (they persist across sources with libmpv too).
      if (_fit != BoxFit.contain) unawaited(rust.setFit(_fit));
      if (_speed != 1.0) unawaited(rust.setSpeed(_speed));
      if (_volume != 100) unawaited(rust.setVolume(_volume));
      if (_muted) unawaited(rust.setMuted(true));
      if (_subDelay != 0) unawaited(rust.setSubtitleDelay(_subDelay));
      if (_audioDelay != 0) unawaited(rust.setAudioDelay(_audioDelay));
      _pushRustAudioDsp();
      _pushRustVideoSettings();
      return true;
    } finally {
      if (mounted && _rustAttaching) setState(() => _rustAttaching = false);
    }
  }

  /// The native player can't play this source after all. On Linux the next source takes over,
  /// or the screen says why nothing plays; elsewhere libmpv plays the same source.
  void _rustGiveUp(String reason) {
    if (!mounted || !_useRustPlayer || _finalProgress != null) return;
    _rustErrorReason = redactReason(reason);
    debugPrint('veylo: native player failed ($_rustErrorReason)');
    if (rustShouldFallBackToMpv(
      policy: _enginePolicy,
      alreadyOnMpv: _mpvTookOver,
    )) {
      unawaited(_rustFallBackToMpv());
      return;
    }
    _failSource('native player failed', detail: _rustErrorReason);
  }

  /// Hands the playing source over to libmpv (Windows, macOS, Android): from where it was if
  /// its picture had started, with the same audio and subtitle choices.
  Future<void> _rustFallBackToMpv() async {
    final generation = _sourceGeneration;
    _monitorSource = false;
    _firstFrameTimer?.cancel();
    _firstFrameTimer = null;
    _stallTimer?.cancel();
    _stallTimer = null;
    _rememberSourceChoices();
    await _handOverToMpv();
    if (!mounted ||
        _closing ||
        _finalProgress != null ||
        generation != _sourceGeneration) {
      return;
    }
    await _openStream();
  }

  /// From now on libmpv plays this screen's sources. The native session closes and the
  /// runner's video detaches first, so a single-instance hardware decoder (Android TV's
  /// MediaCodec) and the video surface are free before libmpv opens anything.
  Future<void> _handOverToMpv() async {
    _mpvTookOver = true;
    final why = _rustErrorReason ?? 'unavailable';
    PlayerScreen.debugEngineLog.add('fallback-mpv: $why');
    debugPrint('veylo: libmpv plays this source (native player: $why)');
    final tried = _rustPlayer != null;
    await _closeRust();
    // Also after a half-finished attach (Android keeps its SurfaceView until detached).
    if (tried) await NativeVideo.detach();
  }

  Future<void> _closeRust() async {
    final rust = _rustPlayer;
    if (rust == null) return;
    if (identical(PlayerScreen.debugRust.value, rust)) {
      PlayerScreen.debugRust.value = null;
    }
    if (_useRustPlayer && mounted && !_closing) {
      setState(() => _useRustPlayer = false);
    } else {
      _useRustPlayer = false;
    }
    _rustState = RustPlayerState.empty;
    await rust.close();
  }

  static AudioTrack _audioTrackOf(RustAudioTrack t) => AudioTrack(
    '${t.id}',
    t.title.isEmpty ? null : t.title,
    t.language.isEmpty ? null : t.language,
    codec: t.codec.isEmpty ? null : t.codec,
    channelscount: t.channels > 0 ? t.channels : null,
    samplerate: t.sampleRate > 0 ? t.sampleRate : null,
  );

  static SubtitleTrack _subtitleTrackOf(RustSubtitleTrack t) => SubtitleTrack(
    '${t.id}',
    t.title.isEmpty ? null : t.title,
    t.language.isEmpty ? null : t.language,
    codec: t.codec.isEmpty ? null : t.codec,
  );

  /// Mirrors one polled engine state into the screen, like media_kit's streams do for libmpv.
  void _onRustState() {
    final rust = _rustPlayer;
    if (!mounted || _closing || rust == null || !_useRustPlayer) return;
    final s = rust.state.value;
    final previous = _rustState;
    _rustState = s;
    if (!_monitorSource) return;

    // The stream died mid-playback (network or demux): a backup source takes over from the
    // same position instead of the picture freezing. Once per source; _failSource caps the
    // number of automatic switches.
    if (_firstFrame &&
        s.error != null &&
        s.error != previous.error &&
        rustStreamDropped(s) &&
        _droppedSource != _sourceUrl &&
        _nextSourceIndex() >= 0) {
      _droppedSource = _sourceUrl;
      _failSource('stream dropped');
      return;
    }

    // The engine stopped on an error, or failed before its first picture (it already retried
    // in software when the hardware decoder crashed): the next source takes over.
    if (s.error != null &&
        (!s.loaded || (!_firstFrame && s.decodedFrames == 0))) {
      if (rustErrorNeedsFallback(s, previous, firstFrame: _firstFrame)) {
        _rustGiveUp(s.error!);
      }
      return;
    }
    // Audio in a codec the engine lacks: another source may carry one it plays. Anything else
    // (no output device, or no other source) is said once while the picture goes on.
    if (rustAudioNeedsFallback(s, previous) &&
        (_nextSourceIndex() >= 0 ||
            rustShouldFallBackToMpv(
              policy: _enginePolicy,
              alreadyOnMpv: _mpvTookOver,
            ))) {
      _rustGiveUp('audio: ${s.audioError}');
      return;
    }
    if (s.audioError case final audio? when audio != _rustAudioErrorShown) {
      _rustAudioErrorShown = audio;
      _say('Audio problem: ${redactReason(audio)}');
    }

    if (!s.loaded) {
      if (s.ended && !previous.ended) _onCompleted();
      return;
    }

    if (s.duration != _durN.value) _onDuration(s.duration);
    // The frame rate can arrive after the duration (estimated from the picture timing).
    if (s.videoFps != previous.videoFps && s.videoFps > 0) {
      unawaited(_readFrameRate());
    }
    final buffered = s.bufferedUntil;
    if (buffered != _bufN.value) _bufN.value = buffered;
    // The picture's colour, once decoded: native HDR on the compositor, or tone mapping.
    if (s.width > 0 && s.transfer != _rustColorTransfer) {
      unawaited(_syncRustColor(s.transfer));
    }

    // Chapters come with the container: markers, the Chapters sheet and chapter-based
    // intro/credits skips follow at once instead of waiting for the retry.
    if (s.chapters.isNotEmpty && !listEquals(previous.chapters, s.chapters)) {
      _chapterRetry?.cancel();
      _chapters = _chaptersOfRust(s.chapters);
      _chaptersReady = true;
      _mergeSegments();
    }

    final playing = s.playing;
    if (playing != _playing ||
        s.speed != _speed ||
        s.volumePercent != _volume ||
        s.muted != _muted) {
      setState(() {
        _playing = playing;
        _speed = s.speed;
        _volume = s.volumePercent;
        _muted = s.muted;
        if (s.volumePercent > 0) _lastNonZeroVolume = s.volumePercent;
      });
      if (playing != previous.playing) {
        if (playing) {
          _watchFirstFrame(_sourceGeneration);
        } else {
          _firstFrameTimer?.cancel();
          _firstFrameTimer = null;
        }
      }
      _updateMediaSession();
    }

    final tracksChanged =
        !listEquals(previous.audioTracks, s.audioTracks) ||
        !listEquals(previous.subtitleTracks, s.subtitleTracks);
    if (tracksChanged ||
        previous.selectedAudioId != s.selectedAudioId ||
        previous.selectedSubtitleId != s.selectedSubtitleId ||
        previous.subtitleEnabled != s.subtitleEnabled ||
        previous.usingExternalSubtitle != s.usingExternalSubtitle) {
      final audio = [for (final t in s.audioTracks) _audioTrackOf(t)];
      final subtitles = [for (final t in s.subtitleTracks) _subtitleTrackOf(t)];
      final carried = _carriedSubtitle;
      setState(() {
        _activeAudio = audio.firstWhere(
          (t) => t.id == '${s.selectedAudioId}',
          orElse: AudioTrack.auto,
        );
        _activeSub = !s.subtitleEnabled
            ? SubtitleTrack.no()
            : s.usingExternalSubtitle
            ? (carried != null && carried.uri
                  ? carried
                  : SubtitleTrack('external', 'External', null, uri: true))
            : subtitles.firstWhere(
                (t) => t.id == '${s.selectedSubtitleId}',
                orElse: SubtitleTrack.no,
              );
      });
      if (tracksChanged) {
        _onTracks(audio, subtitles);
      } else if (!_preferredAudioApplied && _audioTracks.isNotEmpty) {
        _ensurePreferredAudioTrack(_audioTracks);
      }
    }

    _onPosition(s.position);
    if (s.ended && !previous.ended) _onCompleted();
    if (s.duration > Duration.zero &&
        s.duration - s.position <= const Duration(minutes: 2)) {
      _prewarmNext();
    }
  }

  /// Tells the Wayland video the native player's transfer. With HDR output on and an HDR
  /// picture the compositor gets it natively when it can (the engine then passes HDR through);
  /// otherwise the picture is SDR and the viewer's tone mapping applies.
  Future<void> _syncRustColor(RustTransfer transfer) async {
    _rustColorTransfer = transfer;
    final generation = _sourceGeneration;
    final hdr = _hdrOutput && transfer.hdr;
    final gamut = _outputGamutPref;
    final res = await NativeVideo.setRustColor(
      hdr: hdr,
      transfer: hdr ? transfer.name : 'sdr',
      gamut: gamut,
    );
    if (!mounted ||
        _closing ||
        !_useRustPlayer ||
        generation != _sourceGeneration ||
        _rustColorTransfer != transfer ||
        _outputGamutPref != gamut) {
      return;
    }
    if (res.hdrActive == _rustNativeHdrActive &&
        res.p3Active == _rustP3Active) {
      return;
    }
    setState(() {
      _rustNativeHdrActive = res.hdrActive;
      _rustP3Active = res.p3Active;
    });
    _pushRustVideoSettings();
  }

  /// Warms the cache with the start of the next item's stream, when its URL is known (the next
  /// clip; a next episode's stream is chosen only when it starts). Once per screen; never
  /// blocks or disturbs playback.
  void _prewarmNext() {
    if (_prewarmedNext || !_useRustPlayer) return;
    final rust = _rustPlayer;
    if (rust == null) return;
    _prewarmedNext = true;
    if (!_hasNextClip || _sleepEndOfItem) return;
    final session = widget.session;
    final url = session.clips[session.clipIndex + 1].url ?? '';
    if (url.isEmpty) return;
    unawaited(rust.prewarmNext(url));
  }

  int get _episodeIndex {
    final session = widget.session;
    return session.episodes.indexWhere(
      (episode) => episode.id == session.videoId,
    );
  }

  bool get _hasPreviousEpisode =>
      widget.session.media != null && _episodeIndex > 0;

  bool get _hasNextClip {
    final session = widget.session;
    final next = session.clipIndex + 1;
    if (next >= session.clips.length) return false;
    final clip = session.clips[next];
    return (clip.youtube?.isEmpty ?? true) && (clip.url?.isNotEmpty ?? false);
  }

  bool get _hasNextMedia =>
      (widget.session.nextEpisode != null && widget.session.media != null) ||
      _hasNextClip;

  void _playEpisode(EpisodeItem episode) {
    final session = widget.session;
    unawaited(
      AppStateScope.read(context).autoplayMedia(
        session.media!,
        videoId: episode.id,
        episodeLabel: episode.label,
        seasonEpisodes: session.episodes,
      ),
    );
  }

  void _playNextMedia({bool automatic = false}) {
    final session = widget.session;
    if (session.media != null &&
        session.nextEpisode != null &&
        (!automatic || !_upNextDismissed)) {
      _playEpisode(session.nextEpisode!);
    } else if (_hasNextClip) {
      unawaited(
        AppStateScope.read(context).playTrailer(
          title: session.clipContextTitle ?? session.title,
          clips: session.clips,
          startIndex: session.clipIndex + 1,
        ),
      );
    }
  }

  void _onMediaCommand(MediaCommand command) {
    if (!mounted ||
        _finalProgress != null ||
        !_mediaSession.isCurrent(_mediaToken)) {
      return;
    }
    switch (command.kind) {
      case MediaCommandKind.play:
      case MediaCommandKind.pause:
      case MediaCommandKind.toggle:
        final playing = switch (command.kind) {
          MediaCommandKind.play => true,
          MediaCommandKind.pause => false,
          _ => !(_monitorSource ? _enginePlaying : _playOnOpen),
        };
        _playOnOpen = playing;
        if (_monitorSource) {
          unawaited(playing ? _play() : _pause());
        }
      case MediaCommandKind.seekFwd:
        _seekBy(10);
      case MediaCommandKind.seekBack:
        _seekBy(-10);
      case MediaCommandKind.seekTo:
        final position = Duration(milliseconds: command.positionMs!);
        _seekTo(
          _duration > Duration.zero && position > _duration
              ? _duration
              : position,
        );
      case MediaCommandKind.next:
        _playNextMedia();
      case MediaCommandKind.prev:
        if (_hasPreviousEpisode) {
          _playEpisode(widget.session.episodes[_episodeIndex - 1]);
        }
      case MediaCommandKind.stop:
        _back(closePlayer: true);
    }
  }

  void _updateMediaSession({bool? playing}) {
    _mediaUpdatedAt = _sourceClock.elapsedMilliseconds;
    _mediaSession.update(
      _mediaToken,
      playing: playing ?? _playing,
      positionMs: _sourcePosition.inMilliseconds,
      durationMs: _duration.inMilliseconds,
      speed: _speed,
    );
  }

  Future<void> _readFrameRate() async {
    if (!Platform.isAndroid || _checkingFrameRate || _reportedFrameRate) {
      return;
    }
    if (_useRustPlayer) {
      // The native engine's state carries the video's frame rate (the container's, or the one
      // its picture timing implies), snapped to the standard rate a display mode has.
      final fps = snapVideoFrameRate(_rustState.videoFps);
      if (fps > 0 && mounted && _monitorSource) {
        _reportedFrameRate = true;
        _mediaSession.setFrameRate(_mediaToken, fps);
      }
      return;
    }
    final platform = _player?.platform;
    if (platform is! NativePlayer) return;
    final generation = _sourceGeneration;
    _checkingFrameRate = true;
    bool current() =>
        mounted && _monitorSource && generation == _sourceGeneration;
    try {
      var fps = double.tryParse(await platform.getProperty('container-fps'));
      if (!current()) return;
      if (fps == null || !fps.isFinite || fps <= 0) {
        fps = double.tryParse(await platform.getProperty('estimated-vf-fps'));
      }
      if (current() && fps != null && fps.isFinite && fps > 0) {
        _reportedFrameRate = true;
        _mediaSession.setFrameRate(_mediaToken, fps);
      }
    } catch (_) {
      // mpv may not have frame-rate information for every source.
    } finally {
      if (current()) _checkingFrameRate = false;
    }
  }

  void _onAudioDevices(List<AudioDevice> devices) {
    if (!mounted || !_mediaSession.isCurrent(_mediaToken)) return;
    final names = {
      for (final device in devices)
        if (device.name != 'auto') device.name,
    };
    final previous = _audioDevices;
    _audioDevices = names;
    if (previous == null ||
        !_monitorSource ||
        _useRustPlayer ||
        !_mpvPlaying ||
        _sourceClock.elapsedMilliseconds < _audioDeviceGraceUntil ||
        names.containsAll(previous)) {
      return;
    }
    unawaited(_player?.pause().catchError((_) {}));
    _say('Paused: audio output disconnected');
  }

  void _initPip(AppState app) {
    _pipApp = app;
    app.pipNotifier.addListener(_onPipChanged);
    app.pipDismissedNotifier.addListener(_onPipDismissed);
    _inPip = app.pipNotifier.value;
    unawaited(
      AppChannel.pipSupported().then((ok) {
        if (!mounted) return;
        setState(() => _pipSupported = ok);
        if (ok) unawaited(_syncPip());
      }),
    );
  }

  void _onPipChanged() {
    if (!mounted) return;
    final now = _pipApp?.pipNotifier.value ?? false;
    if (now == _inPip) return;
    setState(() {
      _inPip = now;
      if (now) _sheet = null;
    });
    if (!now) _pokeChrome();
  }

  /// The user closed the picture-in-picture window: stop the video cleanly.
  void _onPipDismissed() {
    if (!mounted) return;
    unawaited(_pause());
    _inPip = false;
    unawaited(_syncPip());
  }

  /// The display aspect ratio of the picture (anamorphic and overridden pictures included).
  Future<double> _pipAspectRatio() async {
    if (_useRustPlayer) {
      final w = _rustState.width;
      final h = _rustState.height;
      return w > 0 && h > 0 ? w / h : 0;
    }
    final p = _player?.platform;
    if (p is NativePlayer) {
      try {
        final a = double.tryParse(await p.getProperty('video-params/aspect'));
        if (a != null && a > 0) return a;
      } catch (_) {}
    }
    final w = _player?.state.width ?? 0;
    final h = _player?.state.height ?? 0;
    return w > 0 && h > 0 ? w / h : 0;
  }

  /// Tells the activity whether a video is playing and its aspect, so leaving the app enters PiP.
  Future<void> _syncPip() async {
    if (!Platform.isAndroid || !_pipSupported) return;
    final playing =
        _playing &&
        _loaded &&
        _error == null &&
        !(_useRustPlayer
            ? _rustState.ended
            : _player?.state.completed ?? false);
    await AppChannel.setPlayback(
      playing: playing,
      aspect: playing ? await _pipAspectRatio() : 0,
    );
  }

  Future<void> _enterPipNow() async {
    final ok = await AppChannel.enterPip(await _pipAspectRatio());
    if (!ok && mounted) _say("Picture-in-picture isn't available");
  }

  static List<String> _langCodeList(String? lang) => switch (lang
      ?.toLowerCase()
      .trim()) {
    'english' || 'en' || 'eng' => const ['en', 'eng', 'english'],
    'italian' || 'it' || 'ita' => const ['it', 'ita', 'italian', 'italiano'],
    'spanish' || 'es' || 'spa' => const ['es', 'spa', 'spanish', 'castellano'],
    'latino' => const ['es-419', 'es-mx', 'es', 'spa', 'latino'],
    'french' ||
    'fr' ||
    'fre' ||
    'fra' => const ['fr', 'fre', 'fra', 'french', 'français', 'francais'],
    'german' ||
    'de' ||
    'ger' ||
    'deu' => const ['de', 'ger', 'deu', 'german', 'deutsch'],
    'portuguese' ||
    'pt' ||
    'por' => const ['pt', 'por', 'pt-br', 'pob', 'portuguese'],
    'dutch' || 'nl' || 'dut' || 'nld' => const ['nl', 'dut', 'nld', 'dutch'],
    'polish' || 'pl' || 'pol' => const ['pl', 'pol', 'polish'],
    'russian' || 'ru' || 'rus' => const ['ru', 'rus', 'russian'],
    'ukrainian' || 'uk' || 'ukr' => const ['uk', 'ukr', 'ukrainian'],
    'turkish' || 'tr' || 'tur' => const ['tr', 'tur', 'turkish'],
    'greek' || 'el' || 'gre' || 'ell' => const ['el', 'gre', 'ell', 'greek'],
    'swedish' || 'sv' || 'swe' => const ['sv', 'swe', 'swedish'],
    'danish' || 'da' || 'dan' => const ['da', 'dan', 'danish'],
    'norwegian' ||
    'no' ||
    'nor' => const ['no', 'nor', 'nob', 'nb', 'norwegian'],
    'finnish' || 'fi' || 'fin' => const ['fi', 'fin', 'finnish'],
    'czech' || 'cs' || 'cze' || 'ces' => const ['cs', 'cze', 'ces', 'czech'],
    'hungarian' || 'hu' || 'hun' => const ['hu', 'hun', 'hungarian'],
    'romanian' ||
    'ro' ||
    'rum' ||
    'ron' => const ['ro', 'rum', 'ron', 'romanian'],
    'arabic' || 'ar' || 'ara' => const ['ar', 'ara', 'arabic'],
    'hebrew' || 'he' || 'heb' => const ['he', 'heb', 'hebrew'],
    'hindi' || 'hi' || 'hin' => const ['hi', 'hin', 'hindi'],
    'japanese' || 'ja' || 'jpn' => const ['ja', 'jpn', 'japanese'],
    'korean' || 'ko' || 'kor' => const ['ko', 'kor', 'korean'],
    'chinese' ||
    'zh' ||
    'chi' ||
    'zho' => const ['zh', 'chi', 'zho', 'chinese', 'mandarin'],
    _ => const [],
  };

  static bool _isMediaTrack(String id) => id != 'auto' && id != 'no';

  static bool _isExtraAudioTrack(AudioTrack t) {
    final hay = (t.title ?? '').toLowerCase();
    if (hay.isEmpty) return false;
    const markers = [
      'commentary',
      'commento',
      'comentario',
      'commentaire',
      'kommentar',
      'audio description',
      'audio-description',
      'audiodescription',
      'descriptive',
      'visually impaired',
      'isolated score',
      'music only',
    ];
    return markers.any(hay.contains);
  }

  static bool _isExtraAudioForSubtitles(AudioTrack track) {
    if (_isExtraAudioTrack(track)) return true;
    final title = (track.title ?? '').toLowerCase();
    if (title.isEmpty) return false;
    const markers = [
      'description',
      'visual impaired',
      '(ad)',
      '[ad]',
      '(vi)',
      '[vi]',
      '(comm)',
      '[comm]',
      'audio comm',
      'cast & crew',
      'cast and crew',
      'cast/crew',
      'film historian',
      'trivia track',
      "director's track",
      'directors track',
      'with director',
      'with the director',
      'by director',
      'by the director',
      'score only',
      'music & effects',
      'music and effects',
      'm&e',
      'commenti',
      'audiodescrizione',
      'audio descrizione',
      'audiodescripcion',
      'audiodescripción',
      'audio descripcion',
      'audio descripción',
      'audiodeskription',
      'hörfilm',
      'hoerfilm',
      'bildbeschreibung',
      'comentário',
      'audiodescrição',
      'audiodescricao',
      'commentaar',
      'audiobeschrijving',
      'komentarz',
      'audiodeskrypcja',
      'комментар',
      'тифлокоммент',
      'コメンタリー',
      '音声解説',
      '副音声',
      '코멘터리',
      '음성 해설',
      '评论音轨',
      '評論音軌',
      '导评',
      '導評',
      '口述影像',
      'sesli betimleme',
      'yönetmen yorumu',
    ];
    if (markers.any(title.contains)) return true;
    final words = title
        .split(RegExp(r'[^\p{L}\p{N}]+', unicode: true))
        .where((word) => word.isNotEmpty)
        .toList();
    const adSuffixes = {
      'stereo',
      'mono',
      'surround',
      'dolby',
      'ac3',
      'eac3',
      'aac',
      'dd',
      'ddp',
      'track',
      'audio',
    };
    for (var i = 0; i < words.length; i++) {
      final word = words[i];
      if (word == 'comm' || word == 'comment' || word == 'dvs') return true;
      if (word == 'ad' &&
          (i + 1 == words.length ||
              adSuffixes.contains(words[i + 1]) ||
              RegExp(r'^\d').hasMatch(words[i + 1]))) {
        return true;
      }
    }
    return false;
  }

  static bool _trackMatchesLang(AudioTrack t, String langKey) {
    final codes = _langCodeList(langKey);
    if (codes.isEmpty) return false;
    final rawLang = (t.language ?? '').trim().toLowerCase().replaceAll(
      '_',
      '-',
    );
    final baseLang = rawLang.split('-').first;
    if (rawLang.isNotEmpty &&
        codes.any((c) => c == rawLang || (!c.contains('-') && c == baseLang))) {
      return true;
    }
    final title = (t.title ?? '').toLowerCase();
    if (title.isEmpty) return false;
    final words = title
        .split(RegExp(r'[^a-z0-9à-ÿ]+'))
        .where((w) => w.isNotEmpty)
        .toList();
    return words.any((w) => codes.contains(w));
  }

  /// Ensures libmpv lands on the user's preferred audio language (e.g. English), or the film's
  /// original language (e.g. Korean for Parasite) when no preferred track exists — instead of
  /// falling back to a foreign dub marked default (e.g. French VFF in a MULTI release).
  void _ensurePreferredAudioTrack(List<AudioTrack> tracks) {
    if (_preferredAudioApplied) return;
    final real = tracks.where((t) => _isMediaTrack(t.id)).toList();
    if (real.isEmpty) return;
    _preferredAudioApplied = true;
    final main = real.where((t) => !_isExtraAudioTrack(t)).toList();
    final pool = main.isNotEmpty ? main : real;

    AudioTrack? pickFor(String? lang) {
      if (lang == null || lang.isEmpty) return null;
      for (final t in pool) {
        if (_trackMatchesLang(t, lang)) return t;
      }
      return null;
    }

    AudioTrack? carried;
    if (_carriedAudio case final previous?) {
      for (final track in real) {
        if (_sameTrackLanguage(track.language, previous.language) ||
            _trackMatchesLang(track, previous.language ?? '')) {
          carried ??= track;
          if (track.title != null && track.title == previous.title) {
            carried = track;
            break;
          }
        }
      }
    }
    final want =
        carried ??
        pickFor(_preferredAudioLang) ??
        pickFor(widget.session.originalLanguage);
    if (want != null && want.id != _activeAudio.id) {
      unawaited(_setAudioTrack(want));
    } else if (_isExtraAudioTrack(_activeAudio) && main.isNotEmpty) {
      final fallback = main.firstWhere(
        (t) => _rustAudioOf(t.id)?.isDefault ?? false,
        orElse: () => main.first,
      );
      if (fallback.id != _activeAudio.id) {
        unawaited(_setAudioTrack(fallback));
      }
    }
  }

  /// The native engine's track behind a screen track id (null on libmpv).
  RustAudioTrack? _rustAudioOf(String id) {
    if (!_useRustPlayer) return null;
    for (final t in _rustState.audioTracks) {
      if ('${t.id}' == id) return t;
    }
    return null;
  }

  RustSubtitleTrack? _rustSubtitleOf(String id) {
    if (!_useRustPlayer) return null;
    for (final t in _rustState.subtitleTracks) {
      if ('${t.id}' == id) return t;
    }
    return null;
  }

  static const _languageNames = {
    'en': 'English',
    'eng': 'English',
    'it': 'Italian',
    'ita': 'Italian',
    'es': 'Spanish',
    'spa': 'Spanish',
    'es-419': 'Spanish (Latin America)',
    'fr': 'French',
    'fre': 'French',
    'fra': 'French',
    'de': 'German',
    'ger': 'German',
    'deu': 'German',
    'pt': 'Portuguese',
    'por': 'Portuguese',
    'pt-br': 'Portuguese (Brazil)',
    'ja': 'Japanese',
    'jpn': 'Japanese',
    'ko': 'Korean',
    'kor': 'Korean',
    'zh': 'Chinese',
    'chi': 'Chinese',
    'zho': 'Chinese',
    'ru': 'Russian',
    'rus': 'Russian',
    'nl': 'Dutch',
    'dut': 'Dutch',
    'nld': 'Dutch',
    'pl': 'Polish',
    'pol': 'Polish',
    'sv': 'Swedish',
    'swe': 'Swedish',
    'da': 'Danish',
    'dan': 'Danish',
    'no': 'Norwegian',
    'nor': 'Norwegian',
    'nb': 'Norwegian',
    'nob': 'Norwegian',
    'fi': 'Finnish',
    'fin': 'Finnish',
    'tr': 'Turkish',
    'tur': 'Turkish',
    'ar': 'Arabic',
    'ara': 'Arabic',
    'hi': 'Hindi',
    'hin': 'Hindi',
    'el': 'Greek',
    'gre': 'Greek',
    'ell': 'Greek',
    'he': 'Hebrew',
    'heb': 'Hebrew',
    'cs': 'Czech',
    'cze': 'Czech',
    'ces': 'Czech',
    'hu': 'Hungarian',
    'hun': 'Hungarian',
    'ro': 'Romanian',
    'rum': 'Romanian',
    'ron': 'Romanian',
    'uk': 'Ukrainian',
    'ukr': 'Ukrainian',
    'th': 'Thai',
    'tha': 'Thai',
    'vi': 'Vietnamese',
    'vie': 'Vietnamese',
    'id': 'Indonesian',
    'ind': 'Indonesian',
  };

  /// `English` for `eng`, the code itself in capitals when unknown, null when empty.
  static String? _languageName(String? code) {
    final key = (code ?? '').trim().toLowerCase().replaceAll('_', '-');
    if (key.isEmpty) return null;
    return _languageNames[key] ??
        _languageNames[key.split('-').first] ??
        key.toUpperCase();
  }

  static String? _audioCodecLabel(String? codec) {
    final c = (codec ?? '').toLowerCase().replaceAll(RegExp('[^a-z0-9]'), '');
    if (c.isEmpty) return null;
    if (c.contains('truehd') || c == 'mlp') return 'TrueHD';
    if (c.startsWith('eac3') || c == 'ec3') return 'E-AC-3';
    if (c.startsWith('ac3')) return 'AC-3';
    if (c.startsWith('dts')) {
      return c.contains('hd') || c.contains('ma') ? 'DTS-HD' : 'DTS';
    }
    if (c.startsWith('aac')) return 'AAC';
    if (c == 'flac') return 'FLAC';
    if (c == 'opus') return 'Opus';
    if (c == 'vorbis') return 'Vorbis';
    if (c.startsWith('mp3') || c == 'mp2') return c.toUpperCase();
    if (c.startsWith('pcm')) return 'PCM';
    return c.toUpperCase();
  }

  static String? _channelLabel(int? channels) => switch (channels) {
    null || <= 0 => null,
    1 => 'Mono',
    2 => 'Stereo',
    6 => '5.1',
    8 => '7.1',
    final n => '$n ch',
  };

  /// What an audio track is called in the sheet: its title, else its language, never blank.
  static String _audioTrackLabel(AudioTrack t) {
    final title = (t.title ?? '').trim();
    if (title.isNotEmpty) return title;
    return _languageName(t.language) ?? 'Track ${t.id}';
  }

  /// `ENG · E-AC-3 · 5.1` under an audio track's label.
  String _audioTrackAbout(AudioTrack t) {
    final rust = _rustAudioOf(t.id);
    final lang = (t.language ?? '').trim();
    return [
      if (lang.isNotEmpty) lang.toUpperCase(),
      ?_audioCodecLabel(t.codec),
      ?_channelLabel(t.channelscount),
      if (rust?.isDefault ?? false) 'Default',
    ].join(' · ');
  }

  static String? _subtitleCodecLabel(SubtitleTrack t) {
    final c = (t.codec ?? '').toLowerCase().replaceAll(RegExp('[^a-z0-9]'), '');
    if (c.isEmpty) return t.image == true ? 'Image' : null;
    if (c.contains('pgs')) return 'PGS';
    if (c.contains('dvb')) return 'DVB';
    if (c.contains('dvd') || c.contains('vobsub')) return 'VobSub';
    if (c == 'ass' || c == 'ssa') return 'ASS';
    if (c == 'subrip' || c == 'srt') return 'SRT';
    if (c.contains('webvtt') || c == 'vtt') return 'WebVTT';
    if (c == 'movtext' || c == 'text' || c == 'tx3g') return 'Text';
    return c.toUpperCase();
  }

  /// What an embedded subtitle track is called in the sheet, never blank.
  static String _subtitleTrackLabel(SubtitleTrack t) {
    final title = (t.title ?? '').trim();
    if (title.isNotEmpty) return title;
    return _languageName(t.language) ?? 'Subtitle ${t.id}';
  }

  /// `ENG · PGS · Forced` under a subtitle track's label.
  String _subtitleTrackAbout(SubtitleTrack t) {
    final rust = _rustSubtitleOf(t.id);
    final lang = (t.language ?? '').trim();
    final parts = [
      if (lang.isNotEmpty) lang.toUpperCase(),
      ?_subtitleCodecLabel(t),
      if (rust?.forced ?? false) 'Forced',
      if (rust?.isDefault ?? false) 'Default',
    ];
    return parts.isEmpty ? 'Embedded' : parts.join(' · ');
  }

  /// A / S: the next audio or subtitle track, so the keyboard reaches them without the sheet.
  void _cycleAudioTrack() {
    final tracks = _audioTracks.where((t) => _isMediaTrack(t.id)).toList();
    if (tracks.length < 2) {
      _say(tracks.isEmpty ? 'No audio tracks' : 'Only one audio track');
      return;
    }
    final index = tracks.indexWhere((t) => t.id == _activeAudio.id);
    _selectAudioTrack(tracks[(index + 1) % tracks.length]);
  }

  void _cycleSubtitleTrack() {
    final tracks = [
      SubtitleTrack.no(),
      ..._subTracks.where((t) => _isMediaTrack(t.id)),
    ];
    if (tracks.length < 2) {
      _say('No subtitle tracks');
      return;
    }
    final index = tracks.indexWhere((t) => t.id == _activeSub.id);
    final next = tracks[(index + 1) % tracks.length];
    setState(() => _activeSub = next);
    _chooseSubtitle(next);
    _say(
      next.id == 'no'
          ? 'Subtitles off'
          : 'Subtitles: ${_subtitleTrackLabel(next)}',
    );
  }

  void _selectAudioTrack(AudioTrack t) {
    _manualTrackSelected = true;
    _preferredAudioApplied = true;
    _carriedAudio = t;
    setState(() => _activeAudio = t);
    unawaited(_setAudioTrack(t));
    _say('Audio: ${_audioTrackLabel(t)}');
  }

  Future<void> _configureAndOpen() async {
    // The machine probe (asked once per run) overlaps the settings read and the previous
    // screen's teardown instead of following them.
    if (_rustWanted && _isActiveSession) unawaited(_ensureRust().probeOnce());
    bool hdrOutput = true;
    bool passthrough = false;
    bool nightMode = false;
    String streamLang = 'english';
    try {
      final res = await VeyloBridge.instance.settingsGet();
      final st = (res['settings'] as Map<String, dynamic>?) ?? {};
      _hwdecMode = st['hwdec_mode']?.toString() ?? 'auto';
      hdrOutput = st['hdr_output'] as bool? ?? true;
      passthrough = st['audio_passthrough'] as bool? ?? false;
      nightMode = st['audio_night_mode'] as bool? ?? false;
      final savedLang = st['stream_language']?.toString();
      _subtitleFallbackLanguage = savedLang;
      if (savedLang != null && savedLang.isNotEmpty) {
        streamLang = savedLang;
      }
      _preferredAudioLang = streamLang;
      if (mounted) {
        setState(() {
          _subScale =
              (st['sub_scale'] as num?)?.toDouble().clamp(0.6, 2.0) ?? 1.0;
          _subPos = (st['sub_pos'] as num?)?.toInt().clamp(70, 100) ?? 95;
          _subBg = st['sub_bg'] as bool? ?? false;
          _subColor = st['sub_color']?.toString() ?? '#F2EFEA';
          _nightMode = nightMode;
          _autoNext = st['auto_next'] as bool? ?? true;
          _autoSkipIntro = st['auto_skip_intro'] as bool? ?? true;
          double clampedNum(String key, double fallback, double lo, double hi) {
            final v = st[key];
            final d = v is num ? v.toDouble() : fallback;
            return d.isFinite ? d.clamp(lo, hi) : fallback;
          }

          _dialogueBoostDb = clampedNum('rust_dialogue_boost_db', 0, 0, 12);
          _spatialAudio = st['rust_spatial_audio'] == true;
          _sharpness = clampedNum('rust_sharpness', 0, 0, 1);
          _deband = clampedNum('rust_deband', 0, 0, 1);
          _hdrTargetNits = clampedNum('rust_hdr_target_nits', 203, 100, 1000);
          final toneMap = st['rust_hdr_tone_map']?.toString();
          _hdrToneMap = RustHdrToneMapMode.values.firstWhere(
            (m) => m.name == toneMap,
            orElse: () => RustHdrToneMapMode.spline,
          );
          _dynamicPeak = st['rust_dynamic_peak'] as bool? ?? true;
          _contrastRecovery = clampedNum('rust_contrast_recovery', 0.3, 0, 1);
          _perceptualGamut = st['rust_perceptual_gamut'] as bool? ?? true;
          final gamut = st['rust_output_gamut']?.toString();
          _outputGamutPref = const ['auto', 'bt709', 'p3'].contains(gamut)
              ? gamut!
              : 'auto';
          _ssdCacheEnabled = st['rust_ssd_cache'] as bool? ?? true;
          _parallelHttp = st['rust_parallel_http'] as bool? ?? false;
        });
      }
    } catch (_) {}

    if (!mounted) return;
    _audioPassthrough = passthrough;
    _streamLang = streamLang;
    _hdrOutput = hdrOutput;
    await _videoTeardown;
    if (!mounted || _closing) return;
    // The native Rust player attaches its own picture per source (Linux, Windows, macOS,
    // Android); libmpv's starts with the first source it plays (never on Linux).
    if (!_rustWanted && !await _startMpvVideo()) return;
    if (_error == null) await _openStream();
  }

  /// Starts libmpv's picture output (native, or the texture fallback); false once closed.
  Future<bool> _startMpvVideo() async {
    if (_rustOnly) return false;
    _mpvVideoStarted = true;
    await _ensureMpvPlayer();
    final video = _video;
    if (!mounted || _closing || video == null) return false;
    final attach = await video.start(hdrOutput: _hdrOutput, fit: _fit);
    if (!mounted || _closing) return false;
    if (!attach.ok && !Platform.isMacOS) await video.restoreTextureOptions();
    if (!mounted || _closing) return false;
    setState(() {
      if (!attach.ok) _useTexture();
    });
    return true;
  }

  void _useTexture() {
    final player = _player;
    if (player == null) return;
    if (Platform.isMacOS) {
      _error = 'Native video output is unavailable.';
      return;
    }
    final hwdec = switch (_hwdecMode) {
      'no' => 'no',
      _ when Platform.isAndroid || Platform.isIOS => null,
      'copy' => 'auto-copy',
      _ => 'auto-safe',
    };
    _controller = VideoController(
      player,
      configuration: VideoControllerConfiguration(hwdec: hwdec),
    );
  }

  void _attachExternalAudio() {
    final audioUrl = _source == null
        ? widget.session.audioUrl
        : _source!.audioUrl;
    if (_externalAudioAttached || audioUrl == null || audioUrl.isEmpty) return;
    final player = _player;
    if (_useRustPlayer || player == null) return;
    _externalAudioAttached = true;
    unawaited(
      player
          .setAudioTrack(AudioTrack.uri(audioUrl, title: 'Original'))
          .catchError((_) {}),
    );
  }

  Future<void> _openStream({SourceItem? source}) async {
    if (!mounted || _finalProgress != null) return;
    final replacing = _sourceGeneration != 0;
    final generation = ++_sourceGeneration;
    _monitorSource = false;
    if (replacing) {
      _playOnOpen = true;
      if (Platform.isAndroid) _mediaSession.setFrameRate(_mediaToken, 0);
    }
    _checkingFrameRate = false;
    _lengthChecked = false;
    _decodeHealth.reset();
    _checkingDecode = false;
    _decodeVerdict = false;
    _decodeCheckedAt = 0;
    _decodeFps = null;
    _openedAt = _sourceClock.elapsedMilliseconds;
    _reportedFrameRate = false;
    _firstFrame = false;
    _firstFrameTimer?.cancel();
    _firstFrameTimer = null;
    _stallTimer?.cancel();
    _stallTimer = null;
    _decodeFailures.clear();
    _sourcePosition = _resumePosition;
    _seekPending = false;
    _rustSeekTarget = null;
    _externalAudioAttached = false;
    _preferredAudioApplied = false;
    _restoredSubtitle = false;
    _subtitleFallbackTimer?.cancel();
    _subtitleFallbackTimer = null;
    _subtitleDownload = null;
    _chapterRetry?.cancel();
    _chaptersRequested = false;
    _chaptersReady = false;
    _segmentsRequested = false;
    _undoTimer?.cancel();
    setState(() {
      _source = source ?? _source;
      _error = null;
      _loaded = false;
      _playing = _playOnOpen;
      _audioTracks = [];
      _subTracks = [];
      _activeAudio = AudioTrack.auto();
      _activeSub = SubtitleTrack.auto();
      _chapters = const [];
      _onlineSegments = [];
      _segments = [];
      _undoSegment = null;
    });
    _posN.value = _resumePosition;
    _durN.value = Duration.zero;
    _bufN.value = Duration.zero;
    _updateMediaSession(playing: false);
    try {
      // Stop the old file before changing file-specific HTTP options or accepting its events.
      if (replacing) {
        await _closeRust();
        await _player?.stop();
      }
      if (!mounted ||
          _finalProgress != null ||
          generation != _sourceGeneration) {
        return;
      }
      final url = _sourceUrl;
      final headers = _source?.headers ?? widget.session.headers;
      if (_rustWanted && !_mpvTookOver) {
        if (Platform.isAndroid && !replacing) {
          await _mediaSession.waitForStart();
        }
        if (!mounted ||
            _finalProgress != null ||
            generation != _sourceGeneration) {
          return;
        }
        final opened = await _openRust(generation, url, headers);
        if (opened ||
            !mounted ||
            _finalProgress != null ||
            generation != _sourceGeneration) {
          return;
        }
        if (!rustShouldFallBackToMpv(policy: _enginePolicy)) {
          _failSource('native player failed', detail: _rustErrorReason);
          return;
        }
        // Windows, macOS, Android: libmpv plays this same source.
        await _handOverToMpv();
        if (!mounted ||
            _finalProgress != null ||
            generation != _sourceGeneration) {
          return;
        }
      }
      if (!_mpvVideoStarted) {
        if (!await _startMpvVideo()) return;
        if (_error != null || generation != _sourceGeneration) return;
      }
      final player = await _ensureMpvPlayer();
      if (player == null ||
          !mounted ||
          _finalProgress != null ||
          generation != _sourceGeneration) {
        return;
      }
      final platform = player.platform;
      if (platform is NativePlayer) {
        final ua =
            headers['User-Agent'] ?? headers['user-agent'] ?? _defaultUserAgent;
        if (ua != null) await platform.setProperty('user-agent', ua);
        // HLS's demuxer can deadlock with reconnect_streamed enabled.
        final isHls = url.contains('.m3u8') || url.contains('/hls_variant/');
        if (isHls || _reconnectOptions != null) {
          await platform.setProperty(
            'stream-lavf-o',
            isHls ? '' : _reconnectOptions!,
          );
        }
      }
      if (Platform.isAndroid && !replacing) await _mediaSession.waitForStart();
      if (!mounted ||
          _finalProgress != null ||
          generation != _sourceGeneration) {
        return;
      }
      _video?.beginSource();
      _monitorSource = true;
      _audioDeviceGraceUntil = _sourceClock.elapsedMilliseconds + 2000;
      if (_playing != _playOnOpen) setState(() => _playing = _playOnOpen);
      if (_playOnOpen) _watchFirstFrame(generation);
      await player.open(
        Media(
          url,
          httpHeaders: headers,
          start: _resumePosition > Duration.zero ? _resumePosition : null,
        ),
        play: _playOnOpen,
      );
    } catch (_) {
      if (mounted && generation == _sourceGeneration && _error == null) {
        _failSource('could not open source');
      }
    }
  }

  void _watchFirstFrame(int generation) {
    if (_firstFrame || _firstFrameTimer != null) return;
    final slowStart =
        (_sourceBytes ?? 0) > 40000000000 || (_source?.bitrateMbps ?? 0) > 60;
    _firstFrameTimer = Timer(Duration(seconds: slowStart ? 20 : 12), () {
      if (generation == _sourceGeneration && !_firstFrame) {
        if (_useRustPlayer) {
          _rustGiveUp('first frame timed out');
        } else {
          _failSource('first frame timed out');
        }
      }
    });
  }

  void _onPosition(Duration position) {
    if (!mounted || !_monitorSource) return;
    final step = position - _sourcePosition;
    final moved = step != Duration.zero;
    _sourcePosition = position;

    if (!_firstFrame &&
        step > Duration.zero &&
        position > _resumePosition &&
        _engineWidth > 0) {
      _firstFrame = true;
      _firstFrameTimer?.cancel();
      setState(() => _loaded = true);
      _reportPlaybackStart();
      unawaited(_readFrameRate());
      unawaited(_syncPip());
    }
    if (_firstFrame && _duration > Duration.zero) {
      if (_enginePlaying &&
          !_engineBuffering &&
          !_seekPending &&
          step > Duration.zero &&
          step.inMilliseconds <= 2000 * _speed.clamp(1.0, 3.0)) {
        _watchedAccumMs += step.inMilliseconds;
      }
      _recordPosition = position;
      _recordDuration = _duration;
    }
    if ((moved && _seekPending) ||
        (_firstFrame &&
            _sourceClock.elapsedMilliseconds - _mediaUpdatedAt >= 5000)) {
      _updateMediaSession();
    }
    if (moved) {
      _seekPending = false;
      _stallTimer?.cancel();
      _stallTimer = null;
    }
    _updateStallWatchdog();
    _checkDecodeSoon(position);

    if (_scrubValue != null) return;
    if (_rustSeekTarget case final target?) {
      final landed = (position - target).abs() <= const Duration(seconds: 2);
      if (!landed && _sourceClock.elapsedMilliseconds - _rustSeekAt < 3000) {
        return;
      }
      _rustSeekTarget = null;
    }
    if (_firstFrame) _posN.value = position;
    if (_firstFrame && _playing && moved) _maybeAutoSkip();
  }

  void _updateStallWatchdog() {
    if (!mounted ||
        !_monitorSource ||
        !_firstFrame ||
        !_enginePlaying ||
        !_engineBuffering) {
      _stallTimer?.cancel();
      _stallTimer = null;
      return;
    }
    _stallTimer ??= Timer(const Duration(seconds: 15), () {
      _stallTimer = null;
      if (mounted && _monitorSource && _enginePlaying && _engineBuffering) {
        _failSource('buffering stalled');
      }
    });
  }

  /// Whether the picture is on screen. "Inactive" counts: Android reports it during playback
  /// whenever a system overlay or immersive mode holds focus, and a desktop window stays visible
  /// unfocused. Only a hidden or paused app can drop frames for reasons that aren't the decoder's.
  static bool get _pictureVisible =>
      switch (WidgetsBinding.instance.lifecycleState) {
        AppLifecycleState.resumed || AppLifecycleState.inactive || null => true,
        _ => false,
      };

  /// Every 4 s of playback, read mpv's dropped frames. Only at normal speed with the picture on
  /// screen (see [_pictureVisible]).
  void _checkDecodeSoon(Duration position) {
    if (!_firstFrame || _checkingDecode || _decodeVerdict) return;
    final now = _sourceClock.elapsedMilliseconds;
    if (now - _decodeCheckedAt < 4000) return;
    _decodeCheckedAt = now;
    if (_useRustPlayer) {
      _checkRustDecode(position);
      return;
    }
    final platform = _player?.platform;
    if (platform is! NativePlayer ||
        !_mpvPlaying ||
        _mpvBuffering ||
        _inPip ||
        _speed != 1.0 ||
        !_pictureVisible) {
      PlayerScreen._decodeNote(
        'skip native=${platform is NativePlayer} playing=$_mpvPlaying '
        'buffering=$_mpvBuffering pip=$_inPip speed=$_speed '
        'life=${WidgetsBinding.instance.lifecycleState?.name}',
      );
      _decodeHealth.reset();
      return;
    }
    unawaited(_checkDecode(platform, position));
  }

  /// The native player's own frame counters, through the same health check as libmpv's.
  void _checkRustDecode(Duration position) {
    final s = _rustState;
    if (!s.playing ||
        s.buffering ||
        _inPip ||
        _speed != 1.0 ||
        !_pictureVisible) {
      PlayerScreen._decodeNote(
        'skip rust playing=${s.playing} buffering=${s.buffering} pip=$_inPip '
        'speed=$_speed life=${WidgetsBinding.instance.lifecycleState?.name}',
      );
      _decodeHealth.reset();
      return;
    }
    if (s.fps > 0 && (_decodeFps == null || s.fps > _decodeFps!)) {
      // The measured rate; its highest reading is the nearest to the file's own.
      _decodeFps = s.fps;
    }
    PlayerScreen._decodeNote(
      'read rust dropped=${s.droppedFrames} decoded=${s.decodedFrames} '
      'pos=${(position.inMilliseconds / 1000).toStringAsFixed(1)} fps=$_decodeFps',
    );
    final struggling = _decodeHealth.sample(
      dropped: s.droppedFrames,
      positionSeconds: position.inMilliseconds / 1000,
      wallSeconds: _sourceClock.elapsedMilliseconds / 1000,
      fps: _decodeFps ?? 0,
    );
    if (!struggling) return;
    _decodeVerdict = true;
    if (_nextSourceIndex() >= 0) {
      _failSource('too slow to decode');
    } else {
      _say('This device is dropping frames on this file');
    }
  }

  Future<void> _checkDecode(NativePlayer platform, Duration position) async {
    final generation = _sourceGeneration;
    _checkingDecode = true;
    bool current() =>
        mounted && _monitorSource && generation == _sourceGeneration;
    try {
      Future<int> count(String property) async =>
          int.tryParse(await platform.getProperty(property)) ?? 0;
      final dropped =
          await count('frame-drop-count') +
          await count('decoder-frame-drop-count');
      if (_decodeFps == null) {
        var fps = double.tryParse(await platform.getProperty('container-fps'));
        if (fps == null || !fps.isFinite || fps <= 0) {
          fps = double.tryParse(await platform.getProperty('estimated-vf-fps'));
        }
        if (fps != null && fps.isFinite && fps > 0) _decodeFps = fps;
      }
      if (!current()) return;
      PlayerScreen._decodeNote(
        'read dropped=$dropped pos=${(position.inMilliseconds / 1000).toStringAsFixed(1)} '
        'wall=${(_sourceClock.elapsedMilliseconds / 1000).toStringAsFixed(1)} fps=$_decodeFps',
      );
      final struggling = _decodeHealth.sample(
        dropped: dropped,
        positionSeconds: position.inMilliseconds / 1000,
        wallSeconds: _sourceClock.elapsedMilliseconds / 1000,
        fps: _decodeFps ?? 0,
      );
      if (!struggling) return;
      _decodeVerdict = true;
      if (_nextSourceIndex() >= 0) {
        _failSource('too slow to decode');
      } else {
        _say('This device is dropping frames on this file');
      }
    } catch (e) {
      // Not every output reports frame drops.
      PlayerScreen._decodeNote('error $e');
    } finally {
      if (generation == _sourceGeneration) _checkingDecode = false;
    }
  }

  static bool _isDecodeFailure(String message) {
    final lower = message.toLowerCase();
    return const [
      'hardware accelerator',
      'failed to end picture',
      'decode issue',
      'error while decoding',
    ].any(lower.contains);
  }

  void _rememberSourceChoices({bool keepPosition = true}) {
    if (!_firstFrame) return;
    if (keepPosition) _resumePosition = _sourcePosition;
    if (_isMediaTrack(_activeAudio.id)) _carriedAudio ??= _activeAudio;
    if (_manualTrackSelected || _isMediaTrack(_activeSub.id)) {
      _carriedSubtitle ??= _activeSub;
    }
  }

  /// A film file far shorter than the film (a second disc, a sample, the wrong file of a pack)
  /// gives way to the next source, keeping the original resume point. With nothing else to try
  /// it plays, with a notice. Checked once per source; true when it failed over.
  bool _checkFilmLength(Duration duration) {
    if (_lengthChecked) return false;
    _lengthChecked = true;
    final media = widget.session.media;
    if (media == null) return false;
    final expected =
        widget.session.expectedSeconds ?? parseRuntimeSeconds(media.runtime);
    if (!isPartialFilm(
      duration: duration,
      expectedSeconds: expected,
      kind: media.kind,
    )) {
      return false;
    }
    if (_nextSourceIndex() >= 0) {
      _failSource('partial file', keepPosition: false);
      return true;
    }
    _say('This file seems to hold only part of the film');
    return false;
  }

  int _nextSourceIndex() {
    if (_automaticSwitches >= 3) return -1;
    final candidates = widget.session.sources;
    final current = candidates.indexWhere((source) => source.url == _sourceUrl);
    return candidates.indexWhere(
      (source) => source.verified && !_failedSources.contains(source.url),
      current + 1,
    );
  }

  /// [detail] is the engine's own (redacted) reason, shown when no other source is left.
  void _failSource(String reason, {bool keepPosition = true, String? detail}) {
    if (!mounted || _error != null || _finalProgress != null) return;
    _monitorSource = false;
    _firstFrameTimer?.cancel();
    _stallTimer?.cancel();
    _stallTimer = null;
    _rememberSourceChoices(keepPosition: keepPosition);
    _failedSources.add(_sourceUrl);

    final candidates = widget.session.sources;
    final next = _nextSourceIndex();
    if (next >= 0) {
      _automaticSwitches++;
      PlayerScreen.debugFailovers.add(reason);
      _reportFailover(reason);
      final verified = candidates.where((source) => source.verified).toList();
      final replacement = candidates[next];
      final position =
          '${verified.indexOf(replacement) + 1}/${verified.length}';
      _say(switch (reason) {
        'stream dropped' => 'Stream dropped — switching to backup source…',
        'partial file' =>
          'That file held only part of the film — trying the next one ($position)',
        'too slow to decode' =>
          'This device can’t keep up with that file — trying the next one ($position)',
        _ => 'Source failed — trying the next one ($position)',
      });
      unawaited(_openStream(source: replacement));
      return;
    }

    final fatal = detail == null || detail.isEmpty
        ? 'This source could not be played.'
        : 'This source could not be played ($detail).';
    PlayerScreen.debugFatalError.value = fatal;
    setState(() {
      _error = fatal;
      _playing = false;
    });
    _updateMediaSession();
    unawaited(_closeRust());
    unawaited(_player?.stop().catchError((_) {}));
  }

  /// The playing source's codec and resolution in a fixed vocabulary (nothing from its name).
  String get _codecTag => switch (_source?.videoCodec) {
    'av1' => 'av1',
    'hevc' => 'hevc',
    'avc' => 'avc',
    'vp9' => 'vp9',
    _ => 'unknown',
  };

  String get _resolutionTag => switch (_sourceQuality) {
    '4K' || '2160p' => '4K',
    '1440p' => '1440p',
    '1080p' => '1080p',
    '720p' => '720p',
    '480p' || 'SD' => 'SD',
    _ => 'unknown',
  };

  /// How long this source took from opening to its first picture, for the opt-in diagnostics.
  void _reportPlaybackStart() {
    final ms = _sourceClock.elapsedMilliseconds - _openedAt;
    if (ms <= 0) return;
    unawaited(
      VeyloBridge.instance.reportPlayback(
        firstFrameMs: ms,
        codec: _codecTag,
        resolution: _resolutionTag,
        switches: _automaticSwitches,
        resumed: _resumePosition > Duration.zero,
      ),
    );
  }

  void _reportFailover(String reason) {
    final codec = _codecTag;
    final resolution = _resolutionTag;
    final bytes = _sourceBytes;
    final size = switch (bytes) {
      null => 'unknown',
      > 40000000000 => '>40 GB',
      >= 10000000000 => '10–40 GB',
      _ => '<10 GB',
    };
    unawaited(
      VeyloBridge.instance.reportError(
        'player:failover',
        '$reason · codec=$codec · resolution=$resolution · size=$size',
        null,
      ),
    );
  }

  static bool _sameTrackLanguage(String? a, String? b) {
    final lang = _baseLanguage(b);
    if (lang.isEmpty || lang == 'und') return false;
    final actual = _baseLanguage(a);
    return actual == lang ||
        _langCodeList(a).contains(lang) ||
        _langCodeList(b).contains(actual);
  }

  void _restoreSubtitle(List<SubtitleTrack> tracks) {
    final previous = _carriedSubtitle;
    if (previous == null ||
        _restoredSubtitle ||
        !tracks.any((track) => _isMediaTrack(track.id)) &&
            !_audioTracks.any((track) => _isMediaTrack(track.id))) {
      return;
    }
    if (previous.uri || previous.data || !_isMediaTrack(previous.id)) {
      _restoredSubtitle = true;
      unawaited(_setSubtitleTrack(previous).catchError((_) {}));
      return;
    }
    SubtitleTrack? match;
    for (final track in tracks) {
      if (!_isMediaTrack(track.id) ||
          !_sameTrackLanguage(track.language, previous.language)) {
        continue;
      }
      match ??= track;
      if (track.title == previous.title) {
        match = track;
        break;
      }
    }
    if (match != null) {
      _restoredSubtitle = true;
      unawaited(_setSubtitleTrack(match).catchError((_) {}));
    }
  }

  void _setAudioDelay(double next) {
    final clamped = (next.clamp(-5.0, 5.0) * 100).round() / 100.0;
    setState(() => _audioDelay = clamped);
    final p = _useRustPlayer ? null : _player?.platform;
    if (_useRustPlayer && _rustPlayer != null) {
      unawaited(_rustPlayer!.setAudioDelay(clamped));
    } else if (p is NativePlayer) {
      unawaited(
        p
            .setProperty('audio-delay', clamped.toStringAsFixed(2))
            .catchError((_) {}),
      );
    }
    _say('Audio delay ${(clamped * 1000).round()} ms');
  }

  void _setSubDelay(double next) {
    final clamped = (next.clamp(-10.0, 10.0) * 10).round() / 10.0;
    setState(() => _subDelay = clamped);
    final p = _useRustPlayer ? null : _player?.platform;
    if (_useRustPlayer) {
      unawaited(_rustPlayer!.setSubtitleDelay(clamped));
    } else if (p is NativePlayer) {
      unawaited(
        p
            .setProperty('sub-delay', clamped.toStringAsFixed(1))
            .catchError((_) {}),
      );
    }
    _say('Subtitle delay ${(clamped * 1000).round()} ms');
  }

  void _toggleNightMode() {
    final next = !_nightMode;
    setState(() => _nightMode = next);
    final p = _useRustPlayer ? null : _player?.platform;
    if (p is NativePlayer) {
      unawaited(
        p
            .setProperty(
              'af',
              next ? 'lavfi=[dynaudnorm=f=150:g=15:p=0.9]' : '',
            )
            .catchError((_) {}),
      );
    }
    _pushRustAudioDsp();
    unawaited(VeyloBridge.instance.settingsUpdate({'audio_night_mode': next}));
    _say(next ? 'Night mode on' : 'Night mode off');
  }

  void _setPicture({
    int? brightness,
    int? contrast,
    int? saturation,
    int? gamma,
  }) {
    // libmpv picks the values up when it is created (see _createMpvPlayer).
    final p = _useRustPlayer ? null : _player?.platform;
    setState(() {
      if (brightness != null) {
        _brightness = brightness.clamp(-50, 50);
        if (p is NativePlayer) {
          unawaited(
            p.setProperty('brightness', '$_brightness').catchError((_) {}),
          );
        }
      }
      if (contrast != null) {
        _contrast = contrast.clamp(-50, 50);
        if (p is NativePlayer) {
          unawaited(p.setProperty('contrast', '$_contrast').catchError((_) {}));
        }
      }
      if (saturation != null) {
        _saturation = saturation.clamp(-50, 50);
        if (p is NativePlayer) {
          unawaited(
            p.setProperty('saturation', '$_saturation').catchError((_) {}),
          );
        }
      }
      if (gamma != null) {
        _gamma = gamma.clamp(-50, 50);
        if (p is NativePlayer) {
          unawaited(p.setProperty('gamma', '$_gamma').catchError((_) {}));
        }
      }
    });
    _pushRustVideoSettings();
    // Android: adjustments need mpv's renderer (direct output can't apply them), and back.
    if (!_useRustPlayer) unawaited(_video?.refresh() ?? Future.value());
  }

  /// The native player's audio processing, from the screen's choices.
  void _pushRustAudioDsp() {
    if (!_useRustPlayer || _rustPlayer == null) return;
    unawaited(
      _rustPlayer!.setAudioDsp(
        RustAudioDsp(
          dialogueBoostDb: _dialogueBoostDb,
          nightMode: _nightMode,
          spatialAudio: _spatialAudio,
        ),
      ),
    );
  }

  /// The native player's picture settings: the shared -50..50 adjustments mapped onto the
  /// engine's scales, plus the controls only the native player has.
  void _pushRustVideoSettings() {
    if (!_useRustPlayer || _rustPlayer == null) return;
    unawaited(
      _rustPlayer!.setVideoSettings(
        RustVideoSettings(
          brightness: _brightness / 100.0,
          contrast: (1.0 + _contrast / 50.0).clamp(0.2, 2.0),
          saturation: (1.0 + _saturation / 50.0).clamp(0.0, 2.0),
          gamma: (1.0 + _gamma / 50.0).clamp(0.5, 2.0),
          sharpness: _sharpness,
          deband: _deband,
          hdrTargetNits: _hdrTargetNits,
          // The compositor shows HDR natively: tone mapping here would flatten it.
          hdrToneMap: _rustNativeHdrActive
              ? RustHdrToneMapMode.passthrough
              : _hdrToneMap,
          outputGamut: _rustOutputGamut,
          dynamicPeak: _dynamicPeak,
          contrastRecovery: _contrastRecovery,
          perceptualGamut: _perceptualGamut,
        ),
      ),
    );
  }

  /// Display P3 when the user picks it, or (on `auto`) when the compositor confirms it takes
  /// P3, so an sRGB monitor never gets an oversaturated picture. Never with native HDR, where
  /// the compositor gets the stream's own BT.2020 colours.
  RustOutputGamut get _rustOutputGamut =>
      _outputGamutPref != 'bt709' &&
          (_rustP3Active || _outputGamutPref == 'p3') &&
          !_rustNativeHdrActive
      ? RustOutputGamut.p3
      : RustOutputGamut.bt709;

  /// Saves the native player's own choices (debounced with the subtitle style).
  void _queueRustPrefs() {
    _pendingSubPrefs.addAll({
      'rust_dialogue_boost_db': _dialogueBoostDb,
      'rust_spatial_audio': _spatialAudio,
      'rust_sharpness': _sharpness,
      'rust_deband': _deband,
      'rust_hdr_tone_map': _hdrToneMap.name,
      'rust_hdr_target_nits': _hdrTargetNits,
      'rust_dynamic_peak': _dynamicPeak,
      'rust_contrast_recovery': _contrastRecovery,
      'rust_perceptual_gamut': _perceptualGamut,
      'rust_output_gamut': _outputGamutPref,
      'rust_ssd_cache': _ssdCacheEnabled,
      'rust_parallel_http': _parallelHttp,
    });
    _subPrefsSave?.cancel();
    _subPrefsSave = Timer(const Duration(milliseconds: 250), _saveSubPrefs);
  }

  void _setDialogueBoost(double db) {
    setState(() => _dialogueBoostDb = db.clamp(0.0, 12.0));
    _pushRustAudioDsp();
    _queueRustPrefs();
    _say(
      _dialogueBoostDb == 0
          ? 'Dialogue boost off'
          : 'Dialogue boost +${_dialogueBoostDb.round()} dB',
    );
  }

  void _toggleSpatialAudio() {
    setState(() => _spatialAudio = !_spatialAudio);
    _pushRustAudioDsp();
    _queueRustPrefs();
    _say(_spatialAudio ? 'Spatial audio on' : 'Spatial audio off');
  }

  static String _percentLabel(double v) =>
      v <= 0 ? 'Off' : '${(v * 100).round()}%';

  static String _toneMapLabel(RustHdrToneMapMode mode) => switch (mode) {
    RustHdrToneMapMode.spline => 'Spline',
    RustHdrToneMapMode.bt2390 => 'BT.2390',
    RustHdrToneMapMode.hable => 'Hable',
    RustHdrToneMapMode.reinhard => 'Reinhard',
    RustHdrToneMapMode.passthrough => 'Passthrough',
  };

  void _setRustPicture({
    double? sharpness,
    double? deband,
    RustHdrToneMapMode? toneMap,
    double? targetNits,
    bool? dynamicPeak,
    double? contrastRecovery,
    bool? perceptualGamut,
  }) {
    setState(() {
      if (sharpness != null) {
        _sharpness = (sharpness.clamp(0.0, 1.0) * 10).round() / 10.0;
      }
      if (deband != null) {
        _deband = (deband.clamp(0.0, 1.0) * 10).round() / 10.0;
      }
      if (toneMap != null) _hdrToneMap = toneMap;
      if (targetNits != null) _hdrTargetNits = targetNits.clamp(100.0, 1000.0);
      if (dynamicPeak != null) _dynamicPeak = dynamicPeak;
      if (contrastRecovery != null) {
        _contrastRecovery =
            (contrastRecovery.clamp(0.0, 1.0) * 10).round() / 10.0;
      }
      if (perceptualGamut != null) _perceptualGamut = perceptualGamut;
    });
    _pushRustVideoSettings();
    _queueRustPrefs();
  }

  /// The tone maps the user picks from (passthrough is chosen for them with native HDR).
  static const _toneMapChoices = [
    RustHdrToneMapMode.spline,
    RustHdrToneMapMode.bt2390,
    RustHdrToneMapMode.hable,
    RustHdrToneMapMode.reinhard,
  ];

  void _cycleToneMap(int step) {
    const modes = _toneMapChoices;
    final at = modes.indexOf(_hdrToneMap);
    final next = modes[((at < 0 ? 0 : at) + step) % modes.length];
    _setRustPicture(toneMap: next);
    _say('HDR tone map ${_toneMapLabel(next)}');
  }

  static const _outputGamutChoices = ['auto', 'p3', 'bt709'];

  static String _outputGamutLabel(String pref) => switch (pref) {
    'p3' => 'Display P3',
    'bt709' => 'BT.709',
    _ => 'Auto',
  };

  void _cycleOutputGamut(int step) {
    const choices = _outputGamutChoices;
    final at = choices.indexOf(_outputGamutPref);
    final next = choices[((at < 0 ? 0 : at) + step) % choices.length];
    setState(() => _outputGamutPref = next);
    _pushRustVideoSettings();
    _queueRustPrefs();
    // Ask the compositor again: `auto` and `p3` want its Display P3 surface, `bt709` doesn't.
    final transfer = _rustColorTransfer;
    if (transfer != null) unawaited(_syncRustColor(transfer));
    _say('Output gamut ${_outputGamutLabel(next)}');
  }

  void _stepTargetNits(bool up) {
    const steps = [100.0, 150.0, 203.0, 300.0, 400.0, 600.0, 1000.0];
    final next = up
        ? steps.firstWhere((n) => n > _hdrTargetNits, orElse: () => steps.last)
        : steps.lastWhere((n) => n < _hdrTargetNits, orElse: () => steps.first);
    _setRustPicture(targetNits: next);
    _say('HDR target ${next.round()} nits');
  }

  Future<void> _setFullscreen(bool enable) async {
    try {
      final actual =
          await _windowChannel.invokeMethod<bool>('setFullscreen', enable) ??
          enable;
      if (mounted) {
        setState(() => _fullscreen = actual);
        _say(actual ? 'Fullscreen' : 'Windowed');
      }
    } catch (_) {}
  }

  void _updateSubPrefs({double? scale, int? pos, bool? bg, String? color}) {
    final patch = <String, dynamic>{};
    // The native Rust player draws subtitles in Flutter (SubtitleTextView, rebuilt by setState);
    // an idle libmpv is left alone and picks the style up if it is created later.
    final platform = _useRustPlayer ? null : _player?.platform;
    final mpv = platform is NativePlayer ? platform : null;
    void setProp(String k, String v) {
      if (mpv != null) unawaited(mpv.setProperty(k, v).catchError((_) {}));
    }

    setState(() {
      if (scale != null) {
        _subScale = scale.clamp(0.6, 2.0);
        patch['sub_scale'] = double.parse(_subScale.toStringAsFixed(2));
        setProp('sub-scale', _subScale.toStringAsFixed(2));
      }
      if (pos != null) {
        _subPos = pos.clamp(70, 100);
        patch['sub_pos'] = _subPos;
        setProp('sub-pos', '$_subPos');
      }
      if (bg != null) {
        _subBg = bg;
        patch['sub_bg'] = _subBg;
        setProp('sub-back-color', _subBg ? '#A8000000' : '#00000000');
      }
      if (color != null) {
        _subColor = color;
        patch['sub_color'] = _subColor;
        setProp('sub-color', _subColor);
      }
    });
    if (patch.isEmpty) return;
    _pendingSubPrefs.addAll(patch);
    _subPrefsSave?.cancel();
    _subPrefsSave = Timer(const Duration(milliseconds: 250), _saveSubPrefs);
  }

  /// Writes the settled subtitle style to the settings once (rapid stepper presses coalesce).
  void _saveSubPrefs() {
    _subPrefsSave?.cancel();
    _subPrefsSave = null;
    if (_pendingSubPrefs.isEmpty) return;
    final patch = Map<String, dynamic>.of(_pendingSubPrefs);
    _pendingSubPrefs.clear();
    unawaited(
      VeyloBridge.instance.settingsUpdate(patch).then((_) {}, onError: (_) {}),
    );
  }

  Future<void> _shutdownPlayer(Future<void> previous) async {
    final player = _player;
    final video = _video;
    if (player != null &&
        identical(PlayerScreen.debugActivePlayer.value, player)) {
      PlayerScreen.debugVideo = null;
      PlayerScreen.debugActivePlayer.value = null;
    }
    // Cleared before any await, like the libmpv handles above: a test or a status read must
    // never find the controller of a screen that is already going away (a replaced screen
    // whose open finished late would otherwise shadow its successor for the whole teardown).
    final closing = _rustPlayer;
    if (closing != null && identical(PlayerScreen.debugRust.value, closing)) {
      PlayerScreen.debugRust.value = null;
    }
    PlayerScreen.debugPendingShutdowns++;
    try {
      await previous;
      final rust = _rustPlayer;
      if (rust != null) {
        try {
          await rust.close();
        } catch (_) {}
        if (identical(PlayerScreen.debugRust.value, rust)) {
          PlayerScreen.debugRust.value = null;
        }
        rust.dispose();
      }
      PlayerScreen.debugFatalError.value = null;
      try {
        await video?.close();
      } catch (_) {}
      // The next player waits for this one's picture to be released (the returned future), not
      // for mpv's shutdown: that can take long (a hardware decoder winding down) and needs nothing
      // from the screen.
      unawaited(player?.dispose().catchError((_) {}) ?? Future.value());
    } finally {
      PlayerScreen.debugPendingShutdowns--;
    }
  }

  @override
  void dispose() {
    _mediaSession.stop(_mediaToken);
    if (Platform.isAndroid) {
      unawaited(SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge));
      _pipApp?.pipNotifier.removeListener(_onPipChanged);
      _pipApp?.pipDismissedNotifier.removeListener(_onPipDismissed);
      if (_pipSupported) unawaited(AppChannel.setPlayback(playing: false));
    }
    if (_appRef?.onBeforeClosePlayer == _finishProgress) {
      _appRef?.onBeforeClosePlayer = null;
    }
    if (_fullscreen) {
      unawaited(
        _windowChannel
            .invokeMethod<bool>('setFullscreen', false)
            .catchError((_) => false),
      );
    }
    if (_finalProgress == null && widget.session.media != null) {
      unawaited(
        _finishProgress()
            .then((_) => VeyloBridge.instance.flushProgress())
            .catchError((_) {}),
      );
    }
    _monitorSource = false;
    _firstFrameTimer?.cancel();
    _stallTimer?.cancel();
    _progressTimer?.cancel();
    _hideTimer?.cancel();
    _osdTimer?.cancel();
    _undoTimer?.cancel();
    _sleepTick?.cancel();
    _sleepExpiry?.cancel();
    _chapterRetry?.cancel();
    _subtitleFallbackTimer?.cancel();
    _saveSubPrefs();
    _subSearch.dispose();
    _subSearchFocus.dispose();
    for (final s in _subs) {
      unawaited(s.cancel());
    }
    _posN.removeListener(_onClockChanged);
    _durN.removeListener(_onClockChanged);
    _scrubN.removeListener(_onClockChanged);
    _posN.dispose();
    _durN.dispose();
    _bufN.dispose();
    _scrubN.dispose();
    _skipBannerN.dispose();
    _chapterIndexN.dispose();
    _osdN.dispose();
    _rewKickN.dispose();
    _fwdKickN.dispose();
    _sleepLabelN.dispose();
    _closing = true;
    final rust = _rustPlayer;
    if (rust != null) {
      rust.state.removeListener(_onRustState);
      rust.wantDiagnostics = false;
    }
    _statsHudFocus.dispose();
    _videoTeardown = _shutdownPlayer(_videoTeardown);
    if (_appRef?.onPlayerBack == _back) _appRef?.onPlayerBack = null;
    _focus.dispose();
    _tvPlayFocus.dispose();
    _tvBackFocus.dispose();
    super.dispose();
  }

  /// Shows, hides, expands or compacts the stats HUD. The native player is asked for its
  /// diagnostics only while the HUD shows; an expanded HUD takes the focus so Left/Right switch
  /// its tabs, and the player gets it back when the HUD compacts or closes.
  void _setStatsHud({bool? show, bool? expanded}) {
    setState(() {
      _showStatsHud = show ?? _showStatsHud;
      _statsHudExpanded = _showStatsHud && (expanded ?? _statsHudExpanded);
    });
    _rustPlayer?.wantDiagnostics = _showStatsHud;
    _syncPollProfile();
    final focusHud = _showStatsHud && _statsHudExpanded;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _closing) return;
      if (focusHud) {
        if (_sheet == null && _useRustPlayer) _statsHudFocus.requestFocus();
      } else if (_statsHudFocus.hasFocus || !_focus.hasFocus) {
        _focus.requestFocus();
      }
    });
  }

  void _setSleepMinutes(int? minutes, {bool endOfItem = false}) {
    _sleepTick?.cancel();
    _sleepTick = null;
    _sleepExpiry?.cancel();
    _sleepExpiry = null;
    setState(() {
      _sleepEndOfItem = endOfItem;
      _sleepUntil = minutes != null
          ? DateTime.now().add(Duration(minutes: minutes))
          : null;
      _sheet = null;
    });
    _sleepLabelN.value = _sleepBadgeLabel();
    if (minutes != null) {
      _say('Sleep in $minutes min');
      _sleepExpiry = Timer(Duration(minutes: minutes), _onSleepExpired);
      _syncSleepTick();
    } else if (endOfItem) {
      _say('Sleep at end of video');
    } else {
      _say('Sleep timer off');
    }
  }

  void _onSleepExpired() {
    _sleepExpiry = null;
    _sleepTick?.cancel();
    _sleepTick = null;
    if (!mounted || _sleepUntil == null) return;
    setState(() => _sleepUntil = null);
    _sleepLabelN.value = _sleepBadgeLabel();
    unawaited(_pause());
    _say('Sleep timer paused playback');
  }

  /// Runs the badge's 1 Hz countdown only while the controls (and so the badge) show.
  void _syncSleepTick() {
    final wanted = _sleepUntil != null && (_chromeEffectsKey?.$1 ?? true);
    if (!wanted) {
      _sleepTick?.cancel();
      _sleepTick = null;
      return;
    }
    _sleepLabelN.value = _sleepBadgeLabel();
    _sleepTick ??= Timer.periodic(const Duration(seconds: 1), (_) {
      if (!mounted || _sleepUntil == null) return;
      _sleepLabelN.value = _sleepBadgeLabel();
    });
  }

  /// Tells the native player what the screen shows, so it polls only as often as needed.
  void _syncPollProfile() {
    _rustPlayer?.setPollProfile(
      controlsVisible: _chromeEffectsKey?.$1 ?? true,
      hudVisible: _showStatsHud,
      scrubbing: _scrubValue != null,
    );
  }

  /// Applies what follows the chrome's visibility once a frame has shown it.
  void _syncChromeEffects() {
    if (!mounted || _closing) return;
    _syncPollProfile();
    _syncSleepTick();
  }

  /// The clock moved (or the scrub, or the duration): the derived overlays follow.
  void _onClockChanged() {
    if (!mounted) return;
    _syncSkipBanner();
    _syncChapterIndex();
  }

  /// The chapter at the playhead. A position still inside the current chapter's span (nearly
  /// every tick) answers without scanning the list.
  final ChapterSpanCursor _chapterCursor = ChapterSpanCursor();

  void _syncChapterIndex() {
    if (_chapters.isEmpty && _chapterIndexN.value == -1) return;
    _chapterIndexN.value = _chapterCursor.indexAt(
      _chapters,
      _scrubValue ?? _position.inMilliseconds / 1000.0,
    );
  }

  /// What [_syncSkipBanner] last read; a rebuild that left all of it as it was has nothing
  /// to recompute.
  Object? _skipInputs;

  /// A rebuild may change what the skip pill, the Up Next card and the chapter highlight
  /// depend on (the sheet, an undo offer, a dismissal, new segments or chapters), so the
  /// derived notifiers follow it, but only when one of their inputs actually moved: a
  /// rebuild for anything else (an OSD, a button, the chrome) redoes no work.
  @override
  void setState(VoidCallback fn) {
    super.setState(fn);
    final inputs = (
      _closing,
      _sheet,
      _undoSegment,
      _upNextDismissed,
      _segments,
      _autoSkipIntro,
      _monitorSource,
      _firstFrame,
      _scrubValue,
      _position,
      _duration,
    );
    if (inputs != _skipInputs) {
      _skipInputs = inputs;
      _syncSkipBanner();
    }
    _syncChapterIndex();
  }

  /// Seconds left before the end, as the Up Next card counts them (the scrub wins).
  double _upNextRemainingSecs() =>
      _duration.inMilliseconds / 1000.0 -
      (_scrubValue ?? _position.inMilliseconds / 1000.0);

  /// A dense, crisp fill for glass surfaces drawn without the blur.
  static const _flatGlassFill = Color.fromRGBO(16, 17, 21, 0.86);

  /// Whether the player's glass surfaces blur what lies under them. Not on TV (GlassBox
  /// already drops it there) and not when the native player's picture is a surface below
  /// Flutter (Wayland subsurface, Android SurfaceView, a Windows child window, a macOS
  /// layer): there the blur would only frost transparent pixels while costing a full
  /// save-layer and blur pass per frame. On X11/Windows texture mode the video is inside
  /// Flutter's picture and the frosted look stays.
  bool get _useGlassBlur {
    if (AppStateScope.read(context).isTv) return false;
    return !(_useRustPlayer && NativeVideo.textureId == null);
  }

  void _syncSkipBanner() {
    if (_closing) return;
    final s = widget.session;
    final durSec = _duration.inMilliseconds / 1000.0;
    final posSec = _scrubValue ?? (_position.inMilliseconds / 1000.0);
    final seg = _activeSkip(credits: false);
    final undo = _sheet == null ? _undoSegment : null;
    final remaining = durSec - posSec;
    final upNext =
        !_upNextDismissed &&
        _sheet == null &&
        s.nextEpisode != null &&
        s.media != null &&
        durSec > 60 &&
        (remaining <= 25 && remaining > 0 ||
            _activeSkip(credits: true) != null);
    _skipBannerN.value = (
      segment: seg,
      undo: undo,
      upNext: upNext,
      countdown: upNext ? remaining.ceil().clamp(1, 99) : 0,
    );
  }

  String? _sleepBadgeLabel() {
    if (_sleepEndOfItem) return 'End';
    if (_sleepUntil == null) return null;
    final rem = _sleepUntil!.difference(DateTime.now());
    if (rem.isNegative) return null;
    final m = rem.inMinutes;
    final s = rem.inSeconds % 60;
    return m > 0 ? '${m}m' : '${s}s';
  }

  void _checkpointProgress() {
    final media = widget.session.media;
    final position = _recordPosition.inMilliseconds;
    final duration = _recordDuration.inMilliseconds;
    if (media == null ||
        !_monitorSource ||
        !_firstFrame ||
        !_playing ||
        _finalProgress != null ||
        _progressWrite != null ||
        duration <= 0 ||
        position <= 0 ||
        (_watchedAccumMs == 0 && (position - _lastRecordedMs).abs() < 1000)) {
      return;
    }
    _progressWrite = _writeProgress(
      media,
      position,
      duration,
    ).whenComplete(() => _progressWrite = null);
  }

  Future<void> _writeProgress(
    MediaItem media,
    int position,
    int duration, {
    bool last = false,
  }) async {
    final watched = _watchedAccumMs;
    _watchedAccumMs = 0;
    try {
      await VeyloBridge.instance.recordProgress(
        media,
        videoId: widget.session.videoId,
        positionMs: position,
        durationMs: duration,
        watchedMs: watched,
        withMeta: !_sentProgress || last,
      );
      _sentProgress = true;
      _lastRecordedMs = position;
    } catch (_) {
      _watchedAccumMs += watched;
    }
  }

  Future<void> _finishProgress() => _finalProgress ??= _flushFinalProgress();

  Future<void> _flushFinalProgress() async {
    _progressTimer?.cancel();
    _firstFrameTimer?.cancel();
    _stallTimer?.cancel();
    _monitorSource = false;
    final media = widget.session.media;
    final position = _recordPosition.inMilliseconds;
    final duration = _recordDuration.inMilliseconds;
    if (media == null || duration <= 0 || position <= 0) return;
    await _progressWrite;
    await _writeProgress(media, position, duration, last: true);
  }

  Future<void> _fetchSegments(
    String videoId,
    double durationSec,
    int generation,
  ) async {
    try {
      final segs = await VeyloBridge.instance.onlineSegments(
        videoId,
        durationSec,
      );
      if (!mounted || generation != _sourceGeneration || !_monitorSource) {
        return;
      }
      _onlineSegments = segs;
      if (_chaptersReady) _mergeSegments();
    } catch (_) {}
  }

  Future<List<Map<String, dynamic>>> _readMpvList(String property) async {
    final platform = _player?.platform;
    if (_useRustPlayer || platform is! NativePlayer) return const [];
    try {
      final raw = await platform.getProperty(property);
      final decoded = jsonDecode(raw);
      if (decoded is List) {
        return decoded.whereType<Map<String, dynamic>>().toList();
      }
    } catch (_) {}
    return const [];
  }

  /// The native engine's chapters in the screen's form, in order; untitled ones are numbered.
  static List<_Chapter> _chaptersOfRust(List<RustChapter> chapters) {
    final result = <_Chapter>[];
    for (final (index, chapter) in chapters.indexed) {
      if (!chapter.startSecs.isFinite) continue;
      final title = chapter.title.trim();
      result.add((
        start: chapter.startSecs < 0 ? 0.0 : chapter.startSecs,
        title: title.isEmpty ? 'Chapter ${index + 1}' : title,
      ));
    }
    return result..sort((a, b) => a.start.compareTo(b.start));
  }

  /// Track flags in libmpv's `track-list` shape; the native engine reports them in its state.
  Future<List<Map<String, dynamic>>> _readTrackMetadata() async {
    if (!_useRustPlayer) return _readMpvList('track-list');
    final s = _rustState;
    return [
      for (final t in s.audioTracks)
        {
          'type': 'audio',
          'id': t.id,
          'lang': t.language,
          'title': t.title,
          'default': t.isDefault,
          'forced': t.forced,
          'selected': t.id == s.selectedAudioId,
        },
      for (final t in s.subtitleTracks)
        {
          'type': 'sub',
          'id': t.id,
          'lang': t.language,
          'title': t.title,
          'codec': t.codec,
          'default': t.isDefault,
          'forced': t.forced,
          'external': false,
          'selected':
              s.subtitleEnabled &&
              !s.usingExternalSubtitle &&
              t.id == s.selectedSubtitleId,
        },
    ];
  }

  Future<void> _readChapters(int generation, {bool retry = true}) async {
    final List<_Chapter> chapters;
    if (_useRustPlayer) {
      chapters = _chaptersOfRust(_rustState.chapters);
    } else {
      final entries = await _readMpvList('chapter-list');
      chapters = <_Chapter>[];
      for (final (index, entry) in entries.indexed) {
        final time = entry['time'];
        if (time is! num || !time.isFinite) continue;
        final rawTitle = entry['title'];
        final title = rawTitle is String ? rawTitle.trim() : '';
        chapters.add((
          start: time < 0 ? 0.0 : time.toDouble(),
          title: title.isEmpty ? 'Chapter ${index + 1}' : title,
        ));
      }
    }
    if (!mounted || generation != _sourceGeneration || !_monitorSource) return;
    if (chapters.isEmpty && retry) {
      _chapterRetry = Timer(const Duration(seconds: 2), () {
        unawaited(_readChapters(generation, retry: false));
      });
      return;
    }
    chapters.sort((a, b) => a.start.compareTo(b.start));
    _chapters = chapters;
    _chaptersReady = true;
    _mergeSegments();
  }

  static String? _chapterKind(String title) {
    final lower = title.toLowerCase();
    final words = lower
        .split(RegExp(r'[^\p{L}\p{N}]+', unicode: true))
        .where((word) => word.isNotEmpty)
        .toList();
    if (words.isEmpty) return null;
    bool shortName(String prefix) =>
        RegExp('^$prefix[0-9]*\$').hasMatch(words.first) &&
        (words.length == 1 ||
            (words.length == 2 && RegExp(r'^[0-9]+$').hasMatch(words[1])));
    if (words.contains('recap') || words.first == 'previously') return 'recap';
    if (words.contains('intro') ||
        words.contains('opening') ||
        shortName('op') ||
        lower.contains('title sequence') ||
        lower.contains('main title')) {
      return 'intro';
    }
    if (words.contains('credits') ||
        words.contains('outro') ||
        words.contains('ending') ||
        shortName('ed') ||
        lower.contains('end titles')) {
      return 'credits';
    }
    return null;
  }

  void _mergeSegments() {
    final duration = _duration.inMilliseconds / 1000;
    final local = <Map<String, dynamic>>[];
    for (final (index, chapter) in _chapters.indexed) {
      final kind = _chapterKind(chapter.title);
      if (kind == null) continue;
      final end = index + 1 < _chapters.length
          ? _chapters[index + 1].start
          : duration;
      final length = end - chapter.start;
      final fits = switch (kind) {
        'intro' => length >= 5 && length <= 240,
        'recap' => length >= 5 && length <= 300,
        _ =>
          length >= 5 &&
              length <= 900 &&
              duration > 0 &&
              chapter.start >= duration / 2,
      };
      if (fits) local.add({'kind': kind, 'start': chapter.start, 'end': end});
    }
    final localKinds = local.map((segment) => segment['kind']).toSet();
    setState(() {
      _segments = [
        ...local,
        ..._onlineSegments.where(
          (segment) => !localKinds.contains(segment['kind']),
        ),
      ];
    });
  }

  static bool _segmentContains(
    Map<String, dynamic> segment,
    double position, {
    double tail = 0,
  }) =>
      position >= (segment['start'] as num) &&
      position < (segment['end'] as num) - tail;

  void _maybeAutoSkip() {
    if (!_autoSkipIntro || _seekPending) return;
    final position = _position.inMilliseconds / 1000;
    final indexes = <String, int>{};
    for (final segment in _segments) {
      final kind = segment['kind'] as String;
      if (kind == 'credits') continue;
      // The same intro may have different timestamps in an alternate encode.
      final index = indexes.update(kind, (i) => i + 1, ifAbsent: () => 0);
      if (!_segmentContains(segment, position) ||
          _backwardSeekTargets.any(
            (target) => _segmentContains(segment, target),
          ) ||
          !_skippedSegments.add((kind, index))) {
        continue;
      }
      _seekTo(_segmentBoundary(segment, 'end'), userInitiated: false);
      _undoTimer?.cancel();
      setState(() => _undoSegment = segment);
      _undoTimer = Timer(const Duration(seconds: 5), () {
        if (mounted) setState(() => _undoSegment = null);
      });
      break;
    }
  }

  static Duration _segmentBoundary(Map<String, dynamic> segment, String edge) =>
      Duration(milliseconds: ((segment[edge] as num) * 1000).round());

  void _undoSkip() {
    final segment = _undoSegment;
    if (segment == null) return;
    _undoTimer?.cancel();
    setState(() => _undoSegment = null);
    _seekTo(_segmentBoundary(segment, 'start'));
  }

  void _seekTo(Duration target, {bool userInitiated = true}) {
    if (!_monitorSource || !_firstFrame) return;
    if (userInitiated && target < _position) {
      _backwardSeekTargets.add(target.inMilliseconds / 1000);
    }
    _seekPending = true;
    if (_useRustPlayer) {
      // Shown at once, so the bar follows the remote or keys and repeated steps add up.
      _rustSeekTarget = target;
      _rustSeekAt = _sourceClock.elapsedMilliseconds;
      _posN.value = target;
      unawaited(_rustPlayer!.seekTo(target));
    } else if (_player case final mpv?) {
      unawaited(mpv.seek(target).catchError((_) {}));
    }
  }

  static String _baseLanguage(String? language) =>
      (language ?? '').trim().toLowerCase().split(RegExp(r'[-_]')).first;

  Future<void> _applySubtitleFallback(int generation) async {
    bool stillCurrent() =>
        mounted &&
        _monitorSource &&
        generation == _sourceGeneration &&
        !_manualTrackSelected &&
        _carriedSubtitle == null;
    final key = _subtitleFallbackLanguage?.trim().toLowerCase();
    final codes = _langCodeList(key).map(_baseLanguage).toSet();
    if (!stillCurrent() || key == null || codes.isEmpty) return;

    // media_kit provides the tracks but omits mpv's disposition and selection flags.
    final metadata = await _readTrackMetadata();
    if (!stillCurrent()) return;
    final audioFlags = {
      for (final track in metadata)
        if (track['type'] == 'audio') track['id'].toString(): track,
    };
    final subtitleFlags = {
      for (final track in metadata)
        if (track['type'] == 'sub') track['id'].toString(): track,
    };

    final mainAudio = _audioTracks.where((track) {
      final flags = audioFlags[track.id];
      return _isMediaTrack(track.id) &&
          !_isExtraAudioForSubtitles(track) &&
          flags?['visual-impaired'] != true &&
          flags?['commentary'] != true &&
          flags?['comment'] != true;
    });
    const unknown = {'', 'und', 'mul', 'zxx', 'mis'};
    if (mainAudio.isEmpty ||
        mainAudio.any((track) {
          final language = _baseLanguage(track.language);
          return unknown.contains(language) || codes.contains(language);
        })) {
      return;
    }

    SubtitleTrack? textTrack;
    SubtitleTrack? imageTrack;
    for (final track in _subTracks) {
      if (!_isMediaTrack(track.id) ||
          !codes.contains(_baseLanguage(track.language))) {
        continue;
      }
      final flags = subtitleFlags[track.id];
      final title = (track.title ?? '').toLowerCase();
      if (flags?['forced'] == true ||
          title.contains('forced') ||
          title.contains('signs')) {
        continue;
      }
      if (flags?['selected'] == true || _activeSub.id == track.id) return;
      if (flags?['external'] == true || track.uri || track.data) continue;
      final codec = (track.codec ?? '').toLowerCase();
      if (track.image == true ||
          const ['pgs', 'dvd', 'hdmv', 'dvb'].any(codec.contains)) {
        imageTrack ??= track;
      } else {
        textTrack ??= track;
      }
    }

    final label = key[0].toUpperCase() + key.substring(1);
    final embedded = textTrack ?? imageTrack;
    if (embedded != null) {
      try {
        await _setSubtitleTrack(embedded);
        if (stillCurrent()) {
          _say("Subtitles: $label (audio isn't in $label)");
        }
      } catch (_) {
        if (stillCurrent()) _say('Could not load subtitle');
      }
      return;
    }

    await _fetchOnlineSubs();
    if (!stillCurrent()) return;
    for (final sub in _onlineSubs) {
      if (!codes.contains(_baseLanguage(sub['code']?.toString()))) continue;
      await _loadOnlineSubtitle(sub, automatic: true);
      break;
    }
  }

  Future<void> _fetchOnlineSubs() async {
    final inFlight = _onlineSubsRequest;
    if (inFlight != null) return inFlight;
    final media = widget.session.media;
    if (media == null || _onlineSubs.isNotEmpty) return;

    final request = _requestOnlineSubs(media);
    setState(() => _onlineSubsRequest = request);
    await request;
    if (mounted) setState(() => _onlineSubsRequest = null);
  }

  Future<void> _requestOnlineSubs(MediaItem media) async {
    try {
      final list = await VeyloBridge.instance.onlineSubtitles(
        media.kind,
        widget.session.videoId ?? media.id,
        filename: _source == null ? widget.session.filename : _source!.filename,
        fileSize: _sourceBytes,
      );
      if (mounted) setState(() => _onlineSubs = list);
    } catch (_) {}
  }

  Future<void> _loadOnlineSubtitle(
    Map<String, dynamic> sub, {
    bool automatic = false,
  }) async {
    if (_subtitleDownload != null || (automatic && _manualTrackSelected)) {
      return;
    }
    if (!automatic) {
      _manualTrackSelected = true;
      _carriedSubtitle = null;
    }
    final download = Object();
    setState(() => _subtitleDownload = download);

    bool stillWanted() =>
        mounted &&
        identical(_subtitleDownload, download) &&
        (!automatic || !_manualTrackSelected);

    try {
      final url = sub['url']?.toString() ?? '';
      if (url.isEmpty) throw StateError('Missing subtitle source');
      final langHint = (sub['code'] ?? sub['language'])?.toString().trim();
      final path = await VeyloBridge.instance.fetchSubtitle(
        url,
        lang: (langHint != null && langHint.isNotEmpty) ? langHint : null,
      );
      if (!stillWanted()) return;
      final language = sub['language']?.toString() ?? 'Subtitle';
      final track = SubtitleTrack.uri(
        path,
        title: language,
        language: sub['code']?.toString(),
      );
      await _setSubtitleTrack(track);
      if (!stillWanted()) return;

      // media_kit can report a rejected sub-add command through its log alone.
      final platform = _useRustPlayer ? null : _player?.platform;
      if (platform is NativePlayer) {
        final activePath = await platform.getProperty(
          'current-tracks/sub/external-filename',
        );
        if (!stillWanted()) return;
        if (activePath != path) {
          throw StateError('Subtitle file was not selected');
        }
      }

      _carriedSubtitle = track;
      _say('Subtitles: $language (downloaded)');
      if (!automatic && _sheet == _PlayerSheet.subtitles) {
        setState(() => _sheet = null);
      }
    } catch (_) {
      if (stillWanted()) _say('Could not load subtitle');
    } finally {
      if (mounted && identical(_subtitleDownload, download)) {
        setState(() => _subtitleDownload = null);
      }
    }
  }

  void _chooseSubtitle(SubtitleTrack track) {
    _manualTrackSelected = true;
    _carriedSubtitle = track;
    _restoredSubtitle = true;
    unawaited(
      _setSubtitleTrack(track).catchError((_) {
        if (mounted) _say('Could not load subtitle');
      }),
    );
    setState(() {
      _subtitleDownload = null;
      _sheet = null;
    });
  }

  /// [_pokeChrome] for mouse movement: at most every 200 ms while the chrome already shows.
  void _pokeChromeFromHover() {
    final now = _hoverClock.elapsedMilliseconds;
    if (_chromeVisible && now - _lastHoverPokeMs < 200) return;
    _lastHoverPokeMs = now;
    _pokeChrome();
  }

  void _pokeChrome() {
    if (!_chromeVisible) setState(() => _chromeVisible = true);
    _hideTimer?.cancel();
    _hideTimer = Timer(const Duration(seconds: 3), () {
      if (mounted &&
          _playing &&
          _sheet == null &&
          _scrubValue == null &&
          (_appRef?.isTv != true || _focus.hasPrimaryFocus)) {
        setState(() => _chromeVisible = false);
      }
    });
  }

  void _say(String text) {
    if (!mounted) return;
    _osdN.value = text;
    _osdTimer?.cancel();
    _osdTimer = Timer(const Duration(milliseconds: 1400), () {
      if (mounted) _osdN.value = null;
    });
  }

  void _seekBy(int secs, {bool showChrome = true}) {
    final rawTarget = _position.inMilliseconds + secs * 1000;
    const maxPosition = 86400000;
    final limit = _duration > Duration.zero
        ? _duration.inMilliseconds.clamp(0, maxPosition)
        : maxPosition;
    _seekTo(Duration(milliseconds: rawTarget.clamp(0, limit)));
    if (secs < 0) {
      _rewKickN.value++;
    } else {
      _fwdKickN.value++;
    }
    _say(secs >= 0 ? '+$secs s' : '−${secs.abs()} s');
    if (showChrome) _pokeChrome();
  }

  /// One frame forward while paused.
  void _stepFrame() {
    if (_useRustPlayer) {
      unawaited(_rustPlayer!.stepFrame());
    } else if (_player?.platform case final NativePlayer mpv) {
      unawaited(mpv.command(['frame-step']).catchError((_) {}));
    }
  }

  void _toggleFit() {
    final next = _fit == BoxFit.contain ? BoxFit.cover : BoxFit.contain;
    setState(() => _fit = next);
    final platform = _player?.platform;
    if (_useRustPlayer) {
      unawaited(_rustPlayer!.setFit(next));
    } else {
      _video?.setFit(next);
    }
    // A libmpv created later (a fallback) starts with this fit (see _createMpvPlayer).
    if (!_useRustPlayer && platform is NativePlayer) {
      unawaited(
        platform
            .setProperty('panscan', next == BoxFit.cover ? '1.0' : '0.0')
            .catchError((_) {}),
      );
    }
    _say(next == BoxFit.cover ? 'Fill' : 'Fit');
  }

  void _toggleChapterSheet() {
    setState(
      () => _sheet = _sheet == _PlayerSheet.chapters
          ? null
          : _PlayerSheet.chapters,
    );
    _pokeChrome();
  }

  void _toggleMute() {
    if (_useRustPlayer) {
      final next = !_muted;
      setState(() => _muted = next);
      unawaited(_rustPlayer!.setMuted(next));
      _say(next ? 'Muted' : 'Volume ${_volume.round()}%');
      return;
    }
    setState(() => _muted = !_muted);
    final next = _muted
        ? 0.0
        : (_lastNonZeroVolume > 0 ? _lastNonZeroVolume : 100.0);
    if (_player case final mpv?) unawaited(mpv.setVolume(next));
    _say(_muted ? 'Muted' : 'Volume ${next.round()}%');
  }

  String _clock(Duration d) {
    final total = d.inSeconds.clamp(0, 999999);
    final h = total ~/ 3600;
    final m = (total % 3600) ~/ 60;
    final s = total % 60;
    final mm = m.toString().padLeft(2, '0');
    final ss = s.toString().padLeft(2, '0');
    return h > 0 ? '$h:$mm:$ss' : '$m:$ss';
  }

  Map<String, dynamic>? _activeSkip({required bool credits}) {
    if (!_monitorSource ||
        !_firstFrame ||
        _sheet != null ||
        (!credits && _autoSkipIntro)) {
      return null;
    }
    final position = _position.inMilliseconds / 1000;
    for (final segment in _segments) {
      if ((segment['kind'] == 'credits') == credits &&
          _segmentContains(segment, position, tail: 1)) {
        return segment;
      }
    }
    return null;
  }

  void _back({bool closePlayer = false}) {
    final app = _appRef;
    if (closePlayer) {
      unawaited((app ?? AppStateScope.read(context)).closePlayer());
    } else if (app == null) {
      return;
    } else if (_sheet != null) {
      setState(() => _sheet = null);
    } else if (app.isTv && _chromeVisible) {
      _hideTimer?.cancel();
      setState(() => _chromeVisible = false);
      _focus.requestFocus();
    } else if (_fullscreen) {
      unawaited(_setFullscreen(false));
    } else {
      unawaited(app.closePlayer());
    }
  }

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    final s = widget.session;
    final visible =
        _chromeVisible ||
        _sheet != null ||
        _scrubValue != null ||
        (!app.isTv && (!_playing || _error != null || !_loaded));
    final controlsFocusable = visible && _sheet == null;
    // The badge is there while a timer runs; its text ticks through [_sleepLabelN].
    final sleepBadgeShown = _sleepEndOfItem || _sleepUntil != null;
    final glassBlur = _useGlassBlur;
    final glassFill = glassBlur ? null : _flatGlassFill;
    // The poll cadence and the sleep badge's tick follow the chrome, after this frame.
    final effectsKey = (visible, _showStatsHud, _scrubValue != null);
    if (effectsKey != _chromeEffectsKey) {
      _chromeEffectsKey = effectsKey;
      WidgetsBinding.instance.addPostFrameCallback((_) => _syncChromeEffects());
    }
    final insets = MediaQuery.viewPaddingOf(context);
    final viewport = MediaQuery.sizeOf(context);
    final safeWidth = viewport.width - insets.horizontal;
    final compactControls = Platform.isAndroid && safeWidth < 660;
    final bottomRowOffset = compactControls ? 48.0 : 0.0;

    Widget centerOverlay(Widget child) => Positioned.fill(
      left: insets.left,
      top: insets.top,
      right: insets.right,
      bottom: insets.bottom,
      child: Center(child: child),
    );

    Widget scrollActions(List<Widget> actions) => SingleChildScrollView(
      scrollDirection: Axis.horizontal,
      child: Row(mainAxisSize: MainAxisSize.min, children: actions),
    );

    List<Widget> topActions(List<Widget> actions) => compactControls
        ? [Flexible(flex: 2, child: scrollActions(actions))]
        : actions;

    Widget bottomControls(Widget timeline, List<Widget> actions) {
      if (compactControls) {
        return Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.end,
          children: [timeline, scrollActions(actions)],
        );
      }
      return Row(
        children: [
          Expanded(child: timeline),
          ...actions,
        ],
      );
    }

    return Focus(
      focusNode: _focus,
      skipTraversal: true,
      autofocus: true,
      onKeyEvent: (node, event) {
        final isDown = event is KeyDownEvent;
        final isRepeat = event is KeyRepeatEvent;
        if (!isDown && !isRepeat) return KeyEventResult.ignored;

        final ctrl =
            HardwareKeyboard.instance.isControlPressed ||
            HardwareKeyboard.instance.isMetaPressed;
        final alt = HardwareKeyboard.instance.isAltPressed;
        if (ctrl || alt) return KeyEventResult.ignored;

        final k = event.logicalKey;
        if (k == LogicalKeyboardKey.mediaPlay) {
          if (isDown) {
            unawaited(_play());
            if (!app.isTv) _pokeChrome();
          }
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.mediaPause) {
          if (isDown) {
            unawaited(_pause());
            if (!app.isTv) _pokeChrome();
          }
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.mediaStop) {
          if (isDown) _back();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.mediaPlayPause) {
          if (isDown) {
            unawaited(_playOrPause());
            if (!app.isTv) _pokeChrome();
          }
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.mediaRewind ||
            k == LogicalKeyboardKey.mediaFastForward) {
          _seekBy(
            k == LogicalKeyboardKey.mediaRewind ? -10 : 10,
            showChrome: !app.isTv,
          );
          return KeyEventResult.handled;
        }
        if (app.isTv) {
          if ((_sheet == null && _focus.hasPrimaryFocus) &&
              (k == LogicalKeyboardKey.select ||
                  k == LogicalKeyboardKey.gameButtonA ||
                  k == LogicalKeyboardKey.enter)) {
            if (isDown) unawaited(_playOrPause());
            return KeyEventResult.handled;
          }
          if (k == LogicalKeyboardKey.arrowLeft ||
              k == LogicalKeyboardKey.arrowRight) {
            if (visible) return KeyEventResult.ignored;
            _seekBy(
              k == LogicalKeyboardKey.arrowLeft ? -10 : 10,
              showChrome: false,
            );
            return KeyEventResult.handled;
          }
          if (k == LogicalKeyboardKey.arrowUp ||
              k == LogicalKeyboardKey.arrowDown) {
            if (_sheet != null || (visible && !_focus.hasPrimaryFocus)) {
              return KeyEventResult.ignored;
            }
            _pokeChrome();
            final target = _loaded && _error == null
                ? _tvPlayFocus
                : _tvBackFocus;
            WidgetsBinding.instance.addPostFrameCallback((_) {
              if (mounted && _sheet == null && _chromeVisible && !_inPip) {
                target.requestFocus();
              }
            });
            return KeyEventResult.handled;
          }
        }
        if (_subSearchFocus.hasFocus) return KeyEventResult.ignored;

        if (k == LogicalKeyboardKey.arrowLeft ||
            (isDown && k == LogicalKeyboardKey.keyJ)) {
          _seekBy(-10);
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.arrowRight ||
            (isDown && k == LogicalKeyboardKey.keyL)) {
          _seekBy(10);
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.arrowUp) {
          final next = (_volume + 5).clamp(0.0, 130.0);
          _setVolume(next);
          _say('Volume ${next.round()}%');
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.arrowDown) {
          final next = (_volume - 5).clamp(0.0, 130.0);
          _setVolume(next);
          _say('Volume ${next.round()}%');
          return KeyEventResult.handled;
        }
        // Picture brightness, on mpv's own keys (3 darker, 4 brighter); repeats while held.
        if (k == LogicalKeyboardKey.digit3 ||
            k == LogicalKeyboardKey.digit4 ||
            k == LogicalKeyboardKey.numpad3 ||
            k == LogicalKeyboardKey.numpad4) {
          final up =
              k == LogicalKeyboardKey.digit4 || k == LogicalKeyboardKey.numpad4;
          _setPicture(brightness: _brightness + (up ? 5 : -5));
          _say('Brightness ${_brightness > 0 ? '+' : ''}$_brightness');
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.bracketLeft) {
          final next = (_speed - 0.25).clamp(0.25, 3.0);
          _setSpeed(next);
          _say('Speed $next×');
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.bracketRight) {
          final next = (_speed + 0.25).clamp(0.25, 3.0);
          _setSpeed(next);
          _say('Speed $next×');
          return KeyEventResult.handled;
        }

        if (!isDown) return KeyEventResult.ignored;

        if (_sheet == null &&
            (k == LogicalKeyboardKey.enter ||
                k == LogicalKeyboardKey.numpadEnter)) {
          if (_undoSegment != null) {
            _undoSkip();
            return KeyEventResult.handled;
          }
          if (_activeSkip(credits: false) case final segment?) {
            _seekTo(_segmentBoundary(segment, 'end'));
            return KeyEventResult.handled;
          }
        }
        if (k == LogicalKeyboardKey.space || k == LogicalKeyboardKey.keyK) {
          unawaited(_playOrPause());
          _pokeChrome();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.period && !_playing) {
          _stepFrame();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyF) {
          unawaited(_setFullscreen(!_fullscreen));
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyM) {
          _toggleMute();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyZ) {
          _toggleFit();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyI) {
          if (HardwareKeyboard.instance.isShiftPressed) {
            // Shift+I: compact ⇄ expanded (showing the HUD expanded if it was hidden).
            _setStatsHud(
              show: true,
              expanded: !_showStatsHud || !_statsHudExpanded,
            );
          } else {
            _setStatsHud(show: !_showStatsHud);
          }
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyA) {
          _cycleAudioTrack();
          _pokeChrome();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyS) {
          _cycleSubtitleTrack();
          _pokeChrome();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyC && _chapters.length >= 2) {
          _toggleChapterSheet();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyT) {
          setState(
            () => _sheet = _sheet == _PlayerSheet.sleep
                ? null
                : _PlayerSheet.sleep,
          );
          _pokeChrome();
          return KeyEventResult.handled;
        }
        if (k == LogicalKeyboardKey.keyH || event.character == '?') {
          setState(
            () => _sheet = _sheet == _PlayerSheet.shortcuts
                ? null
                : _PlayerSheet.shortcuts,
          );
          _pokeChrome();
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: ValueListenableBuilder<Color>(
        valueListenable: app.lampColorNotifier,
        builder: (_, lamp, _) => MouseRegion(
          cursor: visible ? SystemMouseCursors.basic : SystemMouseCursors.none,
          onHover: (_) => _pokeChromeFromHover(),
          child: ColoredBox(
            color: _pictureBelow
                ? const Color(0x00000000)
                : const Color(0xFF000000),
            child: Stack(
              fit: StackFit.expand,
              children: [
                if (_video?.path != null || _useRustPlayer || _rustAttaching)
                  GestureDetector(
                    behavior: HitTestBehavior.translucent,
                    onTap: () {
                      if (_sheet != null) {
                        setState(() => _sheet = null);
                      } else {
                        unawaited(_playOrPause());
                        _pokeChrome();
                      }
                    },
                    onDoubleTap: () => unawaited(_setFullscreen(!_fullscreen)),
                    // On X11 / XWayland the native Rust player hands Flutter a GL
                    // texture; otherwise its Wayland subsurface shows through.
                    child: _useRustPlayer && NativeVideo.textureId != null
                        ? RustTextureView(textureId: NativeVideo.textureId!)
                        : const ColoredBox(
                            color: Color(0x00000000),
                            child: SizedBox.expand(),
                          ),
                  )
                else if (_controller != null)
                  RepaintBoundary(
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () {
                        if (_sheet != null) {
                          setState(() => _sheet = null);
                        } else {
                          unawaited(_playOrPause());
                          _pokeChrome();
                        }
                      },
                      onDoubleTap: () =>
                          unawaited(_setFullscreen(!_fullscreen)),
                      child: Video(
                        controller: _controller!,
                        controls: NoVideoControls,
                        fit: _fit,
                        fill: const Color(0xFF000000),
                        subtitleViewConfiguration:
                            const SubtitleViewConfiguration(visible: false),
                      ),
                    ),
                  ),

                if (_useRustPlayer && _rustPlayer != null)
                  IgnorePointer(
                    // The cue notifier, not the whole state: the state changes on every
                    // poll and would repaint the full-screen overlay each time.
                    child: RepaintBoundary(
                      child: ValueListenableBuilder<RustSubtitleCue>(
                        valueListenable: _rustPlayer!.subtitleCue,
                        builder: (_, cue, _) => SubtitleTextView(
                          text: cue.text,
                          color: _subColor,
                          scale: _subScale,
                          position: _subPos,
                          background: _subBg,
                          styled: cue.styled,
                          regions: cue.regions,
                        ),
                      ),
                    ),
                  ),
                if (_useRustPlayer && _rustPlayer != null)
                  IgnorePointer(
                    child: RepaintBoundary(
                      child: ValueListenableBuilder<RustSubtitleBitmap?>(
                        valueListenable: _rustPlayer!.subtitleBitmap,
                        builder: (_, bitmap, _) =>
                            PgsSubtitleOverlay(bitmap: bitmap, fit: _fit),
                      ),
                    ),
                  ),

                if (!_useRustPlayer &&
                    _player != null &&
                    (_video?.direct ?? false))
                  NativeTextSubtitles(
                    player: _player!,
                    color: _subColor,
                    scale: _subScale,
                    position: _subPos,
                    background: _subBg,
                  ),

                // Hide the playback controls in picture-in-picture.
                if (!_inPip)
                  Positioned.fill(
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        // Top & Bottom shade gradients when chrome visible
                        IgnorePointer(
                          child: AnimatedOpacity(
                            opacity: visible ? 1.0 : 0.0,
                            duration: const Duration(milliseconds: 280),
                            curve: VeyloCurves.out,
                            child: Column(
                              mainAxisAlignment: MainAxisAlignment.spaceBetween,
                              children: [
                                Container(
                                  height: 152,
                                  decoration: const BoxDecoration(
                                    gradient: LinearGradient(
                                      begin: Alignment.topCenter,
                                      end: Alignment.bottomCenter,
                                      colors: [
                                        Color.fromRGBO(0, 0, 0, 0.58),
                                        Color(0x00000000),
                                      ],
                                    ),
                                  ),
                                ),
                                Container(
                                  height: 152,
                                  decoration: const BoxDecoration(
                                    gradient: LinearGradient(
                                      begin: Alignment.topCenter,
                                      end: Alignment.bottomCenter,
                                      colors: [
                                        Color(0x00000000),
                                        Color.fromRGBO(0, 0, 0, 0.64),
                                      ],
                                    ),
                                  ),
                                ),
                              ],
                            ),
                          ),
                        ),

                        // Stats-for-Nerds HUD (toggle with I)
                        if (_showStatsHud &&
                            _useRustPlayer &&
                            _rustPlayer != null)
                          Positioned(
                            top: 86 + insets.top,
                            left: 24 + insets.left,
                            child: ValueListenableBuilder<RustPlayerState>(
                              valueListenable: _rustPlayer!.state,
                              builder: (_, state, _) => RustStatsHud(
                                state: state,
                                blur: glassBlur,
                                diagnosticsListenable: _rustPlayer!.diagnostics,
                                historyListenable: _rustPlayer!.diagHistory,
                                expanded: _statsHudExpanded,
                                onToggleExpanded: () =>
                                    _setStatsHud(expanded: !_statsHudExpanded),
                                focusNode: _statsHudFocus,
                                appVersion: _appVersion,
                                onClose: () => _setStatsHud(show: false),
                              ),
                            ),
                          ),
                        if (_showStatsHud && !_useRustPlayer)
                          Positioned(
                            top: 86 + insets.top,
                            left: 24 + insets.left,
                            child: IgnorePointer(
                              child: ListenableBuilder(
                                listenable: _timelineListenable,
                                builder: (_, _) => GlassBox(
                                  borderRadius: 16,
                                  strong: true,
                                  padding: const EdgeInsets.symmetric(
                                    horizontal: 14,
                                    vertical: 10,
                                  ),
                                  child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    mainAxisSize: MainAxisSize.min,
                                    children: [
                                      Text(
                                        'Playback telemetry (I)',
                                        style: VeyloText.ui(
                                          12,
                                          weight: 700,
                                          color: lamp,
                                        ),
                                      ),
                                      const SizedBox(height: 6),
                                      _hudLine(
                                        'Engine',
                                        _rustWanted
                                            ? 'Veylo native player (idle)'
                                            : 'libmpv (${_video?.path ?? (_controller != null ? 'GPU / media_kit' : 'unavailable')})',
                                      ),
                                      if (_rustErrorReason != null)
                                        _hudLine(
                                          'Native player',
                                          'Failed: $_rustErrorReason',
                                        ),
                                      if (_video?.label.isNotEmpty ?? false)
                                        _hudLine('Picture', _video!.label),
                                      _hudLine(
                                        'Position',
                                        '${_clock(_position)} / ${_clock(_duration)}',
                                      ),
                                      _hudLine(
                                        'Buffered',
                                        '${(_buffered - _position).inSeconds.clamp(0, 9999)}s ahead',
                                      ),
                                      _hudLine(
                                        'Rate / Vol',
                                        '$_speed×  ·  ${_muted ? 0 : _volume.round()}%',
                                      ),
                                      if (_sourceQuality != null)
                                        _hudLine(
                                          'Quality',
                                          '$_sourceQuality${_sourceHdr != null ? ' · $_sourceHdr' : ''}',
                                        ),
                                      if (_sourceSize != null)
                                        _hudLine('Size', _sourceSize!),
                                      _hudLine(
                                        'Audio',
                                        _audioTrackLabel(_activeAudio),
                                      ),
                                      _hudLine(
                                        'Subtitles',
                                        _activeSub.id == 'no'
                                            ? 'Off'
                                            : (_activeSub.title ??
                                                  _activeSub.language ??
                                                  _activeSub.id),
                                      ),
                                    ],
                                  ),
                                ),
                              ),
                            ),
                          ),

                        // Center error panel
                        if (_error != null)
                          centerOverlay(
                            ConstrainedBox(
                              constraints: const BoxConstraints(maxWidth: 520),
                              child: GlassBox(
                                borderRadius: 24,
                                strong: true,
                                blur: glassBlur,
                                backgroundOverride: glassFill,
                                padding: const EdgeInsets.all(28),
                                child: Column(
                                  mainAxisSize: MainAxisSize.min,
                                  children: [
                                    const VeyloIcon(
                                      'Alert',
                                      size: 30,
                                      color: VeyloColors.amber,
                                    ),
                                    const SizedBox(height: 10),
                                    Text(
                                      _error!,
                                      textAlign: TextAlign.center,
                                      style: VeyloText.bodyStrong,
                                    ),
                                    const SizedBox(height: 16),
                                    Wrap(
                                      spacing: 10,
                                      runSpacing: 10,
                                      children: [
                                        VeyloPill(
                                          label: 'Retry',
                                          icon: 'Refresh',
                                          accent: true,
                                          onTap: () => unawaited(_openStream()),
                                        ),
                                        if (s.sources.length > 1)
                                          VeyloPill(
                                            label: 'Switch source',
                                            icon: 'Layers',
                                            onTap: () => setState(
                                              () =>
                                                  _sheet = _PlayerSheet.sources,
                                            ),
                                          ),
                                        VeyloPill(
                                          label: 'Close',
                                          icon: 'Close',
                                          onTap: () => app.closePlayer(),
                                        ),
                                      ],
                                    ),
                                  ],
                                ),
                              ),
                            ),
                          ),

                        // OSD pill with smooth enter & exit
                        Positioned(
                          top:
                              insets.top +
                              (viewport.height - insets.vertical) * 0.18,
                          left: insets.left,
                          right: insets.right,
                          child: IgnorePointer(
                            child: RepaintBoundary(
                              child: ValueListenableBuilder<String?>(
                                valueListenable: _osdN,
                                builder: (_, osd, _) => Center(
                                  child: AnimatedSwitcher(
                                    duration: const Duration(milliseconds: 170),
                                    reverseDuration: const Duration(
                                      milliseconds: 130,
                                    ),
                                    switchInCurve: VeyloCurves.out,
                                    switchOutCurve: Curves.easeIn,
                                    transitionBuilder: (child, anim) =>
                                        FadeTransition(
                                          opacity: anim,
                                          child: ScaleTransition(
                                            scale: Tween<double>(
                                              begin: 0.94,
                                              end: 1.0,
                                            ).animate(anim),
                                            child: child,
                                          ),
                                        ),
                                    child: osd != null
                                        ? GlassBox(
                                            key: ValueKey(osd),
                                            borderRadius: 18,
                                            strong: true,
                                            blur: glassBlur,
                                            backgroundOverride: glassFill,
                                            padding: const EdgeInsets.symmetric(
                                              horizontal: 16,
                                              vertical: 8,
                                            ),
                                            child: Text(
                                              osd,
                                              style: VeyloText.bodyStrong,
                                            ),
                                          )
                                        : const SizedBox.shrink(),
                                  ),
                                ),
                              ),
                            ),
                          ),
                        ),

                        // Skip Intro / Recap pill + Floating Up Next countdown card. Driven by
                        // the derived banner, not the clock: nothing redraws while neither shows.
                        RepaintBoundary(
                          child: ValueListenableBuilder<_SkipBanner>(
                            valueListenable: _skipBannerN,
                            builder: (_, banner, _) {
                              final seg = banner.segment;
                              final undo = banner.undo;
                              final showUpNext = banner.upNext;
                              if (seg == null && undo == null && !showUpNext) {
                                return const SizedBox.shrink();
                              }
                              return Stack(
                                fit: StackFit.expand,
                                children: [
                                  if (undo != null || seg != null)
                                    Positioned(
                                      right: 24 + insets.right,
                                      bottom:
                                          insets.bottom +
                                          (visible ? 86 + bottomRowOffset : 32),
                                      child: VeyloPill(
                                        label: undo != null
                                            ? 'Undo'
                                            : seg!['kind'] == 'recap'
                                            ? 'Skip recap'
                                            : 'Skip intro',
                                        icon: undo != null ? 'Undo' : 'Next',
                                        onTap: undo != null
                                            ? _undoSkip
                                            : () => _seekTo(
                                                _segmentBoundary(seg!, 'end'),
                                              ),
                                      ),
                                    ),
                                  if (showUpNext)
                                    Positioned(
                                      right: 24 + insets.right,
                                      bottom:
                                          insets.bottom +
                                          (visible
                                              ? 88 + bottomRowOffset
                                              : 32) +
                                          (seg != null || undo != null
                                              ? 58.0
                                              : 0.0),
                                      child: LiftIn(
                                        offsetY: 12,
                                        duration: const Duration(
                                          milliseconds: 220,
                                        ),
                                        child: SizedBox(
                                          width: (safeWidth - 48).clamp(
                                            0.0,
                                            336.0,
                                          ),
                                          child: GlassBox(
                                            borderRadius: 20,
                                            strong: true,
                                            blur: glassBlur,
                                            backgroundOverride: glassFill,
                                            padding: const EdgeInsets.fromLTRB(
                                              16,
                                              14,
                                              16,
                                              14,
                                            ),
                                            child: Column(
                                              mainAxisSize: MainAxisSize.min,
                                              crossAxisAlignment:
                                                  CrossAxisAlignment.start,
                                              children: [
                                                Text(
                                                  _autoNext
                                                      ? 'UP NEXT · ${banner.countdown}S'
                                                      : 'UP NEXT',
                                                  style: VeyloText.ui(
                                                    12,
                                                    weight: 700,
                                                    color: lamp,
                                                    letterSpacing: 0.7,
                                                    tabular: true,
                                                  ),
                                                ),
                                                const SizedBox(height: 5),
                                                Text(
                                                  '${s.nextEpisode!.label}${s.nextEpisode!.title.isNotEmpty ? ' · ${s.nextEpisode!.title}' : ''}',
                                                  maxLines: 2,
                                                  overflow:
                                                      TextOverflow.ellipsis,
                                                  style: VeyloText.ui(
                                                    16,
                                                    weight: 700,
                                                    height: 1.25,
                                                  ),
                                                ),
                                                const SizedBox(height: 10),
                                                Wrap(
                                                  spacing: 8,
                                                  runSpacing: 8,
                                                  children: [
                                                    // Only the ring follows the clock, and only
                                                    // while the card shows.
                                                    ListenableBuilder(
                                                      listenable: _autoNext
                                                          ? _seekBarListenable
                                                          : _timelineIdle,
                                                      builder: (_, child) =>
                                                          LampCountdownBorder(
                                                            progress: _autoNext
                                                                ? (_upNextRemainingSecs() /
                                                                          25.0)
                                                                      .clamp(
                                                                        0.0,
                                                                        1.0,
                                                                      )
                                                                : 0.0,
                                                            lamp: lamp,
                                                            child: child!,
                                                          ),
                                                      child: VeyloPill(
                                                        label: 'Play now',
                                                        icon: 'Play',
                                                        accent: true,
                                                        small: true,
                                                        onTap: () =>
                                                            app.autoplayMedia(
                                                              s.media!,
                                                              videoId: s
                                                                  .nextEpisode!
                                                                  .id,
                                                              episodeLabel: s
                                                                  .nextEpisode!
                                                                  .label,
                                                              seasonEpisodes:
                                                                  s.episodes,
                                                            ),
                                                      ),
                                                    ),
                                                    VeyloPill(
                                                      label: 'Dismiss',
                                                      small: true,
                                                      onTap: () => setState(
                                                        () => _upNextDismissed =
                                                            true,
                                                      ),
                                                    ),
                                                  ],
                                                ),
                                              ],
                                            ),
                                          ),
                                        ),
                                      ),
                                    ),
                                ],
                              );
                            },
                          ),
                        ),

                        // Top Chrome (.player-top: edge-slides -12px when hiding)
                        Positioned(
                          top: 20 + insets.top,
                          left: 20 + insets.left,
                          right: 20 + insets.right,
                          child: IgnorePointer(
                            ignoring: !visible,
                            child: ExcludeFocus(
                              excluding: !controlsFocusable,
                              child: AnimatedSlide(
                                offset: visible
                                    ? Offset.zero
                                    : const Offset(0, -0.35),
                                duration: const Duration(milliseconds: 260),
                                curve: VeyloCurves.out,
                                child: AnimatedOpacity(
                                  opacity: visible ? 1.0 : 0.0,
                                  duration: const Duration(milliseconds: 240),
                                  child: Row(
                                    children: [
                                      VeyloOrb(
                                        icon: 'ArrowLeft',
                                        focusNode: _tvBackFocus,
                                        glass: false,
                                        tooltip: 'Back (Esc)',
                                        onTap: () => app.closePlayer(),
                                      ),
                                      const SizedBox(width: 10),
                                      Expanded(
                                        child: Column(
                                          crossAxisAlignment:
                                              CrossAxisAlignment.start,
                                          mainAxisSize: MainAxisSize.min,
                                          children: [
                                            Text(
                                              s.title,
                                              maxLines: 1,
                                              overflow: TextOverflow.ellipsis,
                                              style: VeyloText.display(
                                                22,
                                                weight: 700,
                                                height: 1.15,
                                              ),
                                            ),
                                            const SizedBox(height: 2),
                                            Wrap(
                                              spacing: 8,
                                              children: [
                                                if (s.subtitle.isNotEmpty)
                                                  Text(
                                                    s.subtitle,
                                                    style: VeyloText.ui(
                                                      13,
                                                      weight: 500,
                                                      color:
                                                          const Color.fromRGBO(
                                                            242,
                                                            239,
                                                            234,
                                                            0.72,
                                                          ),
                                                    ),
                                                  ),
                                                if (_sourceQuality != null)
                                                  Text(
                                                    '· $_sourceQuality',
                                                    style: VeyloText.ui(
                                                      13,
                                                      weight: 500,
                                                      color:
                                                          const Color.fromRGBO(
                                                            242,
                                                            239,
                                                            234,
                                                            0.72,
                                                          ),
                                                    ),
                                                  ),
                                                if (_sourceHdr != null)
                                                  Text(
                                                    '· $_sourceHdr',
                                                    style: VeyloText.ui(
                                                      13,
                                                      weight: 700,
                                                      color: lamp,
                                                    ),
                                                  ),
                                                if (_sourceSize != null)
                                                  Text(
                                                    '· $_sourceSize',
                                                    style: VeyloText.ui(
                                                      13,
                                                      weight: 500,
                                                      color:
                                                          const Color.fromRGBO(
                                                            242,
                                                            239,
                                                            234,
                                                            0.72,
                                                          ),
                                                      tabular: true,
                                                    ),
                                                  ),
                                              ],
                                            ),
                                          ],
                                        ),
                                      ),
                                      ...topActions([
                                        if (sleepBadgeShown) ...[
                                          MouseRegion(
                                            cursor: SystemMouseCursors.click,
                                            child: GestureDetector(
                                              onTap: () => setState(
                                                () => _sheet =
                                                    _sheet == _PlayerSheet.sleep
                                                    ? null
                                                    : _PlayerSheet.sleep,
                                              ),
                                              child: GlassBox(
                                                borderRadius: 999,
                                                lamp: lamp,
                                                blur: glassBlur,
                                                backgroundOverride: glassFill,
                                                padding:
                                                    const EdgeInsets.symmetric(
                                                      horizontal: 12,
                                                      vertical: 7,
                                                    ),
                                                child: Row(
                                                  mainAxisSize:
                                                      MainAxisSize.min,
                                                  children: [
                                                    // Faded-out chrome keeps no animation
                                                    // ticking (and drawing frames).
                                                    TickerMode(
                                                      enabled: visible,
                                                      child: BreathingMoonIcon(
                                                        lamp: lamp,
                                                        size: 16,
                                                      ),
                                                    ),
                                                    const SizedBox(width: 6),
                                                    ValueListenableBuilder<
                                                      String?
                                                    >(
                                                      valueListenable:
                                                          _sleepLabelN,
                                                      builder: (_, label, _) =>
                                                          Text(
                                                            label ?? '',
                                                            style: VeyloText.ui(
                                                              13,
                                                              weight: 650,
                                                              color: VeyloColors
                                                                  .bone,
                                                              tabular: true,
                                                            ),
                                                          ),
                                                    ),
                                                  ],
                                                ),
                                              ),
                                            ),
                                          ),
                                          const SizedBox(width: 8),
                                        ],
                                        // Top right: what you reach for occasionally — navigation (episodes,
                                        // clips, sources, chapters), then playback settings (speed, sleep, picture), then
                                        // help/info. The bottom bar keeps only what you use while watching.
                                        if (s.episodes.isNotEmpty)
                                          VeyloOrb(
                                            icon: 'Stack',
                                            glass: false,
                                            active:
                                                _sheet == _PlayerSheet.episodes,
                                            tooltip: 'Episodes',
                                            onTap: () => setState(
                                              () => _sheet =
                                                  _sheet ==
                                                      _PlayerSheet.episodes
                                                  ? null
                                                  : _PlayerSheet.episodes,
                                            ),
                                          ),
                                        if (s.clips.length > 1)
                                          VeyloOrb(
                                            icon: 'Film',
                                            glass: false,
                                            active:
                                                _sheet == _PlayerSheet.clips,
                                            tooltip: 'Trailers & Clips',
                                            onTap: () => setState(
                                              () => _sheet =
                                                  _sheet == _PlayerSheet.clips
                                                  ? null
                                                  : _PlayerSheet.clips,
                                            ),
                                          ),
                                        if (s.sources.length > 1)
                                          VeyloOrb(
                                            icon: 'Layers',
                                            glass: false,
                                            active:
                                                _sheet == _PlayerSheet.sources,
                                            tooltip: 'Switch source',
                                            onTap: () => setState(
                                              () => _sheet =
                                                  _sheet == _PlayerSheet.sources
                                                  ? null
                                                  : _PlayerSheet.sources,
                                            ),
                                          ),
                                        if (_chapters.length >= 2)
                                          VeyloOrb(
                                            icon: 'List',
                                            glass: false,
                                            active:
                                                _sheet == _PlayerSheet.chapters,
                                            tooltip: 'Chapters',
                                            onTap: _toggleChapterSheet,
                                          ),
                                        if (s.episodes.isNotEmpty ||
                                            s.clips.length > 1 ||
                                            s.sources.length > 1 ||
                                            _chapters.length >= 2)
                                          const SizedBox(width: 12),
                                        VeyloOrb(
                                          icon: 'Gauge',
                                          glass: false,
                                          active: _sheet == _PlayerSheet.speed,
                                          tooltip: 'Playback speed ([ / ])',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.speed
                                                ? null
                                                : _PlayerSheet.speed,
                                          ),
                                        ),
                                        if (Platform.isAndroid && _pipSupported)
                                          VeyloOrb(
                                            icon: 'Pip',
                                            glass: false,
                                            tooltip: 'Picture in picture',
                                            onTap: () =>
                                                unawaited(_enterPipNow()),
                                          ),
                                        VeyloOrb(
                                          icon: 'Moon',
                                          glass: false,
                                          active:
                                              _sheet == _PlayerSheet.sleep ||
                                              sleepBadgeShown,
                                          tooltip: 'Sleep timer (T)',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.sleep
                                                ? null
                                                : _PlayerSheet.sleep,
                                          ),
                                        ),
                                        VeyloOrb(
                                          icon: 'Sliders',
                                          glass: false,
                                          active:
                                              _sheet == _PlayerSheet.picture ||
                                              _brightness != 0 ||
                                              _contrast != 0 ||
                                              _saturation != 0 ||
                                              _gamma != 0 ||
                                              (_useRustPlayer &&
                                                  (_sharpness != 0 ||
                                                      _deband != 0)),
                                          tooltip: 'Picture',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.picture
                                                ? null
                                                : _PlayerSheet.picture,
                                          ),
                                        ),
                                        const SizedBox(width: 12),
                                        VeyloOrb(
                                          icon: 'Keyboard',
                                          glass: false,
                                          active:
                                              _sheet == _PlayerSheet.shortcuts,
                                          tooltip: 'Shortcuts (H)',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.shortcuts
                                                ? null
                                                : _PlayerSheet.shortcuts,
                                          ),
                                        ),
                                        const SizedBox(width: 4),
                                        VeyloOrb(
                                          icon: 'Info',
                                          glass: false,
                                          active: _sheet == _PlayerSheet.info,
                                          tooltip: 'Details & Stats (I)',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.info
                                                ? null
                                                : _PlayerSheet.info,
                                          ),
                                        ),
                                      ]),
                                    ],
                                  ),
                                ),
                              ),
                            ),
                          ),
                        ),

                        // Center transport (.player-mid: scales 0.94 when hiding, icon-turn on play/pause, kick on ±10s)
                        if (_loaded && _error == null)
                          centerOverlay(
                            IgnorePointer(
                              ignoring: !visible,
                              child: ExcludeFocus(
                                excluding: !controlsFocusable,
                                child: AnimatedScale(
                                  scale: visible ? 1.0 : 0.94,
                                  duration: const Duration(milliseconds: 240),
                                  curve: VeyloCurves.out,
                                  child: AnimatedOpacity(
                                    opacity: visible ? 1.0 : 0.0,
                                    duration: const Duration(milliseconds: 220),
                                    child: Row(
                                      mainAxisSize: MainAxisSize.min,
                                      children: [
                                        ValueListenableBuilder<int>(
                                          valueListenable: _rewKickN,
                                          builder: (_, kick, orb) =>
                                              _KickIconButton(
                                                kick: kick,
                                                direction: -1,
                                                child: orb!,
                                              ),
                                          child: VeyloOrb(
                                            icon: 'Rewind10',
                                            glass: false,
                                            size: 54,
                                            iconSize: 30,
                                            tooltip: 'Back 10s (←)',
                                            onTap: () => _seekBy(-10),
                                          ),
                                        ),
                                        const SizedBox(width: 52),
                                        _CenterPlayButton(
                                          focusNode: _tvPlayFocus,
                                          playing: _playing,
                                          onTap: () {
                                            unawaited(_playOrPause());
                                            _pokeChrome();
                                          },
                                        ),
                                        const SizedBox(width: 52),
                                        ValueListenableBuilder<int>(
                                          valueListenable: _fwdKickN,
                                          builder: (_, kick, orb) =>
                                              _KickIconButton(
                                                kick: kick,
                                                direction: 1,
                                                child: orb!,
                                              ),
                                          child: VeyloOrb(
                                            icon: 'Forward10',
                                            glass: false,
                                            size: 54,
                                            iconSize: 30,
                                            tooltip: 'Forward 10s (→)',
                                            onTap: () => _seekBy(10),
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                ),
                              ),
                            ),
                          ),

                        // Bottom bar (.player-bottom: edge-slides +12px when hiding)
                        Positioned(
                          left: 24 + insets.left,
                          right: 20 + insets.right,
                          bottom: 16 + insets.bottom,
                          child: IgnorePointer(
                            ignoring: !visible,
                            child: ExcludeFocus(
                              excluding: !controlsFocusable,
                              child: RepaintBoundary(
                                child: AnimatedSlide(
                                  offset: visible
                                      ? Offset.zero
                                      : const Offset(0, 0.35),
                                  duration: const Duration(milliseconds: 260),
                                  curve: VeyloCurves.out,
                                  child: AnimatedOpacity(
                                    opacity: visible ? 1.0 : 0.0,
                                    duration: const Duration(milliseconds: 240),
                                    child: bottomControls(
                                      ListenableBuilder(
                                        // Hidden chrome stops following the clock: a faded-out
                                        // seek bar would still repaint on every poll. Showing the
                                        // chrome rebuilds this with the current position.
                                        listenable: visible
                                            ? _seekBarListenable
                                            : _timelineIdle,
                                        builder: (_, _) {
                                          final durSec =
                                              _duration.inMilliseconds / 1000.0;
                                          final posSec =
                                              _scrubValue ??
                                              (_position.inMilliseconds /
                                                  1000.0);
                                          final playedPct = durSec > 0
                                              ? (posSec / durSec).clamp(
                                                  0.0,
                                                  1.0,
                                                )
                                              : 0.0;
                                          final bufPct = durSec > 0
                                              ? (_buffered.inMilliseconds /
                                                        1000.0 /
                                                        durSec)
                                                    .clamp(0.0, 1.0)
                                              : 0.0;
                                          return Row(
                                            children: [
                                              SizedBox(
                                                width: 58,
                                                child: Text(
                                                  _clock(
                                                    Duration(
                                                      milliseconds:
                                                          (posSec * 1000)
                                                              .round(),
                                                    ),
                                                  ),
                                                  textAlign: TextAlign.center,
                                                  style: VeyloText.ui(
                                                    13,
                                                    weight: 600,
                                                    color: VeyloColors.bone,
                                                    tabular: true,
                                                  ),
                                                ),
                                              ),
                                              const SizedBox(width: 8),
                                              Expanded(
                                                child: _ScrubberBar(
                                                  played: playedPct,
                                                  buffered: bufPct,
                                                  durationSec: durSec,
                                                  segments: _segments,
                                                  chapters: _chapters,
                                                  lamp: lamp,
                                                  formatClock: (sec) => _clock(
                                                    Duration(
                                                      seconds: sec.round(),
                                                    ),
                                                  ),
                                                  onScrub: (pct) {
                                                    // Only the start of a drag rebuilds the
                                                    // screen (the chrome stays while scrubbing).
                                                    final starting =
                                                        _scrubValue == null;
                                                    _scrubN.value =
                                                        pct * durSec;
                                                    if (starting) {
                                                      setState(() {});
                                                      _pokeChrome();
                                                    }
                                                  },
                                                  onCommit: (pct) {
                                                    final targetMs =
                                                        (pct * durSec * 1000)
                                                            .round();
                                                    _scrubN.value = null;
                                                    setState(() {});
                                                    _seekTo(
                                                      Duration(
                                                        milliseconds: targetMs,
                                                      ),
                                                    );
                                                    _pokeChrome();
                                                  },
                                                ),
                                              ),
                                              const SizedBox(width: 8),
                                              SizedBox(
                                                width: 62,
                                                child: Text(
                                                  durSec > 0
                                                      ? '-${_clock(Duration(milliseconds: ((durSec - posSec) * 1000).round()))}'
                                                      : '',
                                                  textAlign: TextAlign.center,
                                                  style: VeyloText.ui(
                                                    13,
                                                    weight: 600,
                                                    color: VeyloColors.dust,
                                                    tabular: true,
                                                  ),
                                                ),
                                              ),
                                            ],
                                          );
                                        },
                                      ),
                                      [
                                        const SizedBox(width: 6),
                                        VeyloOrb(
                                          icon: 'Headphones',
                                          glass: false,
                                          size: 42,
                                          active: _sheet == _PlayerSheet.audio,
                                          tooltip: 'Audio tracks',
                                          onTap: () => setState(
                                            () => _sheet =
                                                _sheet == _PlayerSheet.audio
                                                ? null
                                                : _PlayerSheet.audio,
                                          ),
                                        ),
                                        VeyloOrb(
                                          icon: 'Subtitles',
                                          glass: false,
                                          size: 42,
                                          active:
                                              _sheet == _PlayerSheet.subtitles,
                                          tooltip: 'Subtitles',
                                          onTap: () {
                                            final next =
                                                _sheet == _PlayerSheet.subtitles
                                                ? null
                                                : _PlayerSheet.subtitles;
                                            setState(() => _sheet = next);
                                            if (next ==
                                                _PlayerSheet.subtitles) {
                                              unawaited(_fetchOnlineSubs());
                                            }
                                          },
                                        ),
                                        VeyloOrb(
                                          icon: 'Resize',
                                          glass: false,
                                          size: 42,
                                          tooltip: 'Fit / Fill (Z)',
                                          onTap: _toggleFit,
                                        ),
                                        VeyloOrb(
                                          icon: 'Expand',
                                          glass: false,
                                          size: 42,
                                          active: _fullscreen,
                                          tooltip: _fullscreen
                                              ? 'Exit fullscreen (F)'
                                              : 'Fullscreen (F)',
                                          onTap: () => unawaited(
                                            _setFullscreen(!_fullscreen),
                                          ),
                                        ),
                                        VeyloOrb(
                                          icon: _muted || _volume <= 0
                                              ? 'Muted'
                                              : 'Audio',
                                          glass: false,
                                          size: 42,
                                          tooltip: 'Mute (M)',
                                          onTap: _toggleMute,
                                        ),
                                        _VolumeSlider(
                                          value: _muted ? 0 : _volume,
                                          lamp: lamp,
                                          onChanged: (v) {
                                            _muted = v <= 0;
                                            _setVolume(v);
                                            _pokeChrome();
                                          },
                                        ),
                                        if (s.nextEpisode != null &&
                                            s.media != null) ...[
                                          const SizedBox(width: 8),
                                          VeyloPill(
                                            label: 'Next',
                                            icon: 'Next',
                                            small: true,
                                            onTap: () => app.autoplayMedia(
                                              s.media!,
                                              videoId: s.nextEpisode!.id,
                                              episodeLabel:
                                                  s.nextEpisode!.label,
                                              seasonEpisodes: s.episodes,
                                            ),
                                          ),
                                        ] else if (s.clips.length > 1 &&
                                            s.clipIndex + 1 <
                                                s.clips.length) ...[
                                          const SizedBox(width: 8),
                                          VeyloPill(
                                            label: 'Next clip',
                                            icon: 'Next',
                                            small: true,
                                            onTap: () => app.playTrailer(
                                              title:
                                                  s.clipContextTitle ?? s.title,
                                              clips: s.clips,
                                              startIndex: s.clipIndex + 1,
                                            ),
                                          ),
                                        ],
                                      ],
                                    ),
                                  ),
                                ),
                              ),
                            ),
                          ),
                        ),

                        // Floating glass player sheet (.player-sheet) with smooth enter & exit
                        Positioned(
                          right: 20 + insets.right,
                          bottom: 74 + insets.bottom + bottomRowOffset,
                          child: AnimatedSwitcher(
                            duration: const Duration(milliseconds: 180),
                            reverseDuration: const Duration(milliseconds: 130),
                            switchInCurve: VeyloCurves.out,
                            switchOutCurve: Curves.easeIn,
                            layoutBuilder: (current, previous) => Stack(
                              alignment: Alignment.bottomRight,
                              children: [
                                for (final old in previous)
                                  ExcludeFocus(child: old),
                                ?current,
                              ],
                            ),
                            transitionBuilder: (child, anim) => FadeTransition(
                              opacity: anim,
                              child: ScaleTransition(
                                scale: Tween<double>(
                                  begin: 0.96,
                                  end: 1.0,
                                ).animate(anim),
                                alignment: Alignment.bottomRight,
                                child: SlideTransition(
                                  position: Tween<Offset>(
                                    begin: const Offset(0, 0.05),
                                    end: Offset.zero,
                                  ).animate(anim),
                                  child: child,
                                ),
                              ),
                            ),
                            child: _sheet != null
                                ? VeyloModalFocus(
                                    key: ValueKey(_sheet),
                                    child: ConstrainedBox(
                                      constraints: BoxConstraints(
                                        maxWidth: (safeWidth - 40).clamp(
                                          0.0,
                                          420.0,
                                        ),
                                        maxHeight:
                                            (viewport.height -
                                                    insets.vertical -
                                                    180 -
                                                    bottomRowOffset)
                                                .clamp(0.0, double.infinity),
                                      ),
                                      child: GlassBox(
                                        borderRadius: 24,
                                        strong: true,
                                        blur: glassBlur,
                                        backgroundOverride: glassFill,
                                        child: Column(
                                          mainAxisSize: MainAxisSize.min,
                                          children: [
                                            Container(
                                              padding:
                                                  const EdgeInsets.fromLTRB(
                                                    20,
                                                    12,
                                                    14,
                                                    12,
                                                  ),
                                              decoration: const BoxDecoration(
                                                border: Border(
                                                  bottom: BorderSide(
                                                    color: VeyloColors.divider,
                                                  ),
                                                ),
                                              ),
                                              child: Row(
                                                children: [
                                                  Expanded(
                                                    child: Text(
                                                      _sheetTitle(_sheet!),
                                                      style:
                                                          VeyloText.groupName,
                                                    ),
                                                  ),
                                                  if (_sheet ==
                                                          _PlayerSheet
                                                              .subtitles &&
                                                      _subtitleDownload != null)
                                                    const Padding(
                                                      padding:
                                                          EdgeInsets.symmetric(
                                                            horizontal: 8,
                                                          ),
                                                      child: SizedBox.square(
                                                        dimension: 16,
                                                        child:
                                                            CircularProgressIndicator(
                                                              strokeWidth: 2,
                                                              semanticsLabel: 'Downloading subtitle',
                                                            ),
                                                      ),
                                                    ),
                                                  VeyloOrb(
                                                    icon: 'Close',
                                                    size: 38,
                                                    autofocus: true,
                                                    onTap: () => setState(
                                                      () => _sheet = null,
                                                    ),
                                                  ),
                                                ],
                                              ),
                                            ),
                                            Flexible(
                                              child: SingleChildScrollView(
                                                padding: const EdgeInsets.all(
                                                  8,
                                                ),
                                                child: _buildSheetBody(app),
                                              ),
                                            ),
                                          ],
                                        ),
                                      ),
                                    ),
                                  )
                                : const SizedBox.shrink(),
                          ),
                        ),
                      ],
                    ),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _hudLine(String k, String v) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 1.5),
    child: Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        SizedBox(
          width: 74,
          child: Text(
            k,
            style: VeyloText.ui(12, weight: 500, color: VeyloColors.dust),
          ),
        ),
        Text(
          v,
          style: VeyloText.ui(
            12,
            weight: 600,
            color: VeyloColors.bone,
            tabular: true,
          ),
        ),
      ],
    ),
  );

  /// `HEVC · 3840×2160 · HDR10 · 23.976 fps` for the Details sheet.
  static String _rustVideoInfo(RustPlayerState s) {
    // The stream's own rate, never the measured one (which dips while paused or seeking).
    final fps = s.videoFps > 0 ? snapVideoFrameRate(s.videoFps) : 0.0;
    return [
      if (s.codec.isNotEmpty) s.codec.toUpperCase(),
      '${s.width}×${s.height}',
      switch (s.transfer) {
        RustTransfer.pq => 'HDR10 (PQ)',
        RustTransfer.hlg => 'HLG',
        RustTransfer.sdr => 'SDR',
      },
      if (fps > 0) '${fps.toStringAsFixed(fps % 1 == 0 ? 0 : 3)} fps',
    ].join(' · ');
  }

  String _sheetTitle(_PlayerSheet s) => switch (s) {
    _PlayerSheet.audio => 'Audio',
    _PlayerSheet.subtitles => 'Subtitles',
    _PlayerSheet.sources => 'Sources',
    _PlayerSheet.episodes => 'Episodes',
    _PlayerSheet.clips => 'Trailers & Clips',
    _PlayerSheet.chapters => 'Chapters',
    _PlayerSheet.speed => 'Speed',
    _PlayerSheet.sleep => 'Sleep timer',
    _PlayerSheet.picture => 'Picture',
    _PlayerSheet.info => 'Details',
    _PlayerSheet.shortcuts => 'Player shortcuts',
  };

  Widget _buildSheetBody(AppState app) {
    final s = widget.session;
    return switch (_sheet!) {
      _PlayerSheet.audio => Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          for (final t in _audioTracks.where(
            (x) => x.id != 'auto' && x.id != 'no',
          ))
            _PlayerOptionRow(
              label: _audioTrackLabel(t),
              about: _audioTrackAbout(t),
              selected: _activeAudio.id == t.id,
              onTap: () {
                _selectAudioTrack(t);
                setState(() => _sheet = null);
              },
            ),
          const Padding(
            padding: EdgeInsets.fromLTRB(12, 12, 12, 4),
            child: Text('Sound & Sync', style: VeyloText.micro),
          ),
          _PlayerToggleRow(
            label: 'Night mode (leveling)',
            enabled: _nightMode,
            onToggle: _toggleNightMode,
          ),
          _PlayerStepperRow(
            label: 'Audio delay',
            valueLabel: '${(_audioDelay * 1000).round()} ms',
            onMinus: () => _setAudioDelay(_audioDelay - 0.05),
            onPlus: () => _setAudioDelay(_audioDelay + 0.05),
          ),
          if (_useRustPlayer) ...[
            _PlayerStepperRow(
              label: 'Dialogue boost',
              valueLabel: _dialogueBoostDb == 0
                  ? 'Off'
                  : '+${_dialogueBoostDb.round()} dB',
              onMinus: () => _setDialogueBoost(_dialogueBoostDb - 3),
              onPlus: () => _setDialogueBoost(_dialogueBoostDb + 3),
            ),
            _PlayerToggleRow(
              label: 'Spatial audio (headphones)',
              enabled: _spatialAudio,
              onToggle: _toggleSpatialAudio,
            ),
          ],
        ],
      ),
      _PlayerSheet.subtitles => Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          _PlayerOptionRow(
            label: 'Off',
            selected: _activeSub.id == 'no',
            onTap: () => _chooseSubtitle(SubtitleTrack.no()),
          ),
          for (final t in _subTracks.where(
            (x) => x.id != 'auto' && x.id != 'no',
          ))
            _PlayerOptionRow(
              label: _subtitleTrackLabel(t),
              about: _subtitleTrackAbout(t),
              selected: _activeSub.id == t.id,
              onTap: () => _chooseSubtitle(t),
            ),
          if (s.media != null || _onlineSubs.isNotEmpty)
            _buildOnlineSubtitles(),
          const Padding(
            padding: EdgeInsets.fromLTRB(12, 14, 12, 4),
            child: Text('Timing & Appearance', style: VeyloText.micro),
          ),
          _PlayerStepperRow(
            label: 'Subtitle delay',
            valueLabel: '${(_subDelay * 1000).round()} ms',
            onMinus: () => _setSubDelay(_subDelay - 0.1),
            onPlus: () => _setSubDelay(_subDelay + 0.1),
          ),
          _PlayerStepperRow(
            label: 'Size',
            valueLabel: '${(_subScale * 100).round()}%',
            onMinus: () => _updateSubPrefs(scale: _subScale - 0.1),
            onPlus: () => _updateSubPrefs(scale: _subScale + 0.1),
          ),
          _PlayerStepperRow(
            label: 'Position',
            valueLabel: '$_subPos%',
            minusLabel: 'Higher',
            plusLabel: 'Lower',
            onMinus: () => _updateSubPrefs(pos: _subPos - 2),
            onPlus: () => _updateSubPrefs(pos: _subPos + 2),
          ),
          _PlayerToggleRow(
            label: 'Background box',
            enabled: _subBg,
            onToggle: () => _updateSubPrefs(bg: !_subBg),
          ),
          Container(
            margin: const EdgeInsets.symmetric(vertical: 3),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            decoration: BoxDecoration(
              color: const Color.fromRGBO(255, 255, 255, 0.04),
              borderRadius: BorderRadius.circular(16),
            ),
            child: Row(
              children: [
                Expanded(
                  child: Text('Color', style: VeyloText.ui(14, weight: 600)),
                ),
                for (final (hex, label) in const [
                  ('#F2EFEA', 'Bone'),
                  ('#FFFFFF', 'White'),
                  ('#F5C518', 'Yellow'),
                  ('#7DD3FC', 'Cyan'),
                ])
                  Padding(
                    padding: const EdgeInsets.only(left: 6),
                    child: VeyloTooltip(
                      message: label,
                      child: MouseRegion(
                        cursor: SystemMouseCursors.click,
                        child: GestureDetector(
                          onTap: () => _updateSubPrefs(color: hex),
                          child: AnimatedContainer(
                            duration: const Duration(milliseconds: 140),
                            width: 24,
                            height: 24,
                            decoration: BoxDecoration(
                              shape: BoxShape.circle,
                              color: VeyloColors.parseHex(hex),
                              border: Border.all(
                                color: _subColor.toUpperCase() == hex
                                    ? VeyloColors.bone
                                    : const Color.fromRGBO(255, 255, 255, 0.2),
                                width: _subColor.toUpperCase() == hex ? 2.5 : 1,
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
      _PlayerSheet.picture => Column(
        children: [
          _PlayerStepperRow(
            label: 'Brightness',
            valueLabel: '$_brightness',
            onMinus: () => _setPicture(brightness: _brightness - 5),
            onPlus: () => _setPicture(brightness: _brightness + 5),
          ),
          _PlayerStepperRow(
            label: 'Contrast',
            valueLabel: '$_contrast',
            onMinus: () => _setPicture(contrast: _contrast - 5),
            onPlus: () => _setPicture(contrast: _contrast + 5),
          ),
          _PlayerStepperRow(
            label: 'Saturation',
            valueLabel: '$_saturation',
            onMinus: () => _setPicture(saturation: _saturation - 5),
            onPlus: () => _setPicture(saturation: _saturation + 5),
          ),
          _PlayerStepperRow(
            label: 'Gamma',
            valueLabel: '$_gamma',
            onMinus: () => _setPicture(gamma: _gamma - 5),
            onPlus: () => _setPicture(gamma: _gamma + 5),
          ),
          if (_useRustPlayer) ...[
            _PlayerStepperRow(
              label: 'Sharpness (CAS)',
              valueLabel: _percentLabel(_sharpness),
              onMinus: () => _setRustPicture(sharpness: _sharpness - 0.1),
              onPlus: () => _setRustPicture(sharpness: _sharpness + 0.1),
            ),
            _PlayerStepperRow(
              label: 'Deband',
              valueLabel: _percentLabel(_deband),
              onMinus: () => _setRustPicture(deband: _deband - 0.1),
              onPlus: () => _setRustPicture(deband: _deband + 0.1),
            ),
            _PlayerStepperRow(
              label: 'HDR tone map',
              valueLabel: _toneMapLabel(_hdrToneMap),
              onMinus: () => _cycleToneMap(-1),
              onPlus: () => _cycleToneMap(1),
            ),
            _PlayerStepperRow(
              label: 'HDR target',
              valueLabel: '${_hdrTargetNits.round()} nits',
              onMinus: () => _stepTargetNits(false),
              onPlus: () => _stepTargetNits(true),
            ),
            _PlayerToggleRow(
              label: 'Dynamic peak',
              enabled: _dynamicPeak,
              onToggle: () {
                _setRustPicture(dynamicPeak: !_dynamicPeak);
                _say(_dynamicPeak ? 'Dynamic peak on' : 'Dynamic peak off');
              },
            ),
            _PlayerStepperRow(
              label: 'Contrast recovery',
              valueLabel: _percentLabel(_contrastRecovery),
              onMinus: () =>
                  _setRustPicture(contrastRecovery: _contrastRecovery - 0.1),
              onPlus: () =>
                  _setRustPicture(contrastRecovery: _contrastRecovery + 0.1),
            ),
            _PlayerToggleRow(
              label: 'Perceptual gamut (Oklab)',
              enabled: _perceptualGamut,
              onToggle: () {
                _setRustPicture(perceptualGamut: !_perceptualGamut);
                _say(
                  _perceptualGamut
                      ? 'Perceptual gamut on'
                      : 'Perceptual gamut off',
                );
              },
            ),
            _PlayerStepperRow(
              label: 'Output gamut',
              valueLabel: _outputGamutLabel(_outputGamutPref),
              onMinus: () => _cycleOutputGamut(-1),
              onPlus: () => _cycleOutputGamut(1),
            ),
          ],
          const SizedBox(height: 8),
          Align(
            alignment: Alignment.centerRight,
            child: VeyloPill(
              label: 'Reset picture',
              icon: 'Undo',
              small: true,
              disabled:
                  _brightness == 0 &&
                  _contrast == 0 &&
                  _saturation == 0 &&
                  _gamma == 0 &&
                  _sharpness == 0 &&
                  _deband == 0 &&
                  _hdrToneMap == RustHdrToneMapMode.spline &&
                  _hdrTargetNits == 203 &&
                  _dynamicPeak &&
                  _contrastRecovery == 0.3 &&
                  _perceptualGamut &&
                  _outputGamutPref == 'auto',
              onTap: () {
                final gamutChanged = _outputGamutPref != 'auto';
                _sharpness = 0;
                _deband = 0;
                _hdrToneMap = RustHdrToneMapMode.spline;
                _hdrTargetNits = 203;
                _dynamicPeak = true;
                _contrastRecovery = 0.3;
                _perceptualGamut = true;
                _outputGamutPref = 'auto';
                final transfer = _rustColorTransfer;
                if (gamutChanged && transfer != null) {
                  unawaited(_syncRustColor(transfer));
                }
                _setPicture(
                  brightness: 0,
                  contrast: 0,
                  saturation: 0,
                  gamma: 0,
                );
                _queueRustPrefs();
                _say('Picture reset');
              },
            ),
          ),
          if (_useRustPlayer) ...[
            const Padding(
              padding: EdgeInsets.fromLTRB(12, 12, 12, 4),
              child: Text('Streaming', style: VeyloText.micro),
            ),
            _PlayerToggleRow(
              label: 'SSD ring cache (256 MiB)',
              enabled: _ssdCacheEnabled,
              onToggle: () {
                setState(() => _ssdCacheEnabled = !_ssdCacheEnabled);
                _queueRustPrefs();
                _say('Applies from the next source');
              },
            ),
            _PlayerToggleRow(
              label: 'Parallel HTTP boost (2x)',
              enabled: _parallelHttp,
              onToggle: () {
                setState(() => _parallelHttp = !_parallelHttp);
                _queueRustPrefs();
                _say('Applies from the next source');
              },
            ),
          ],
        ],
      ),
      _PlayerSheet.speed => Column(
        children: [
          for (final r in const [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0])
            _PlayerOptionRow(
              label: r == 1.0 ? 'Normal (1×)' : '$r×',
              selected: (_speed - r).abs() < 0.02,
              onTap: () {
                _setSpeed(r);
                setState(() => _sheet = null);
              },
            ),
        ],
      ),
      _PlayerSheet.sleep => Column(
        children: [
          _PlayerOptionRow(
            label: 'Off',
            selected: _sleepUntil == null && !_sleepEndOfItem,
            onTap: () => _setSleepMinutes(null),
          ),
          for (final mins in const [15, 30, 45, 60, 90])
            _PlayerOptionRow(
              label: '$mins minutes',
              selected: false,
              onTap: () => _setSleepMinutes(mins),
            ),
          _PlayerOptionRow(
            label: 'End of current video',
            selected: _sleepEndOfItem,
            onTap: () => _setSleepMinutes(null, endOfItem: true),
          ),
        ],
      ),
      _PlayerSheet.sources => Column(
        children: [
          for (final src in s.sources)
            _PlayerOptionRow(
              label: src.filename.isNotEmpty ? src.filename : src.name,
              about: [
                if (src.quality != null) src.quality!,
                if (src.hdr != null) src.hdr!,
                if (src.size != null) src.size!,
                src.addon,
              ].join(' · '),
              selected: src.url == _sourceUrl,
              onTap: () {
                setState(() => _sheet = null);
                if (src.url == _sourceUrl && _error == null) return;
                if (_monitorSource) _rememberSourceChoices();
                unawaited(_openStream(source: src));
              },
            ),
        ],
      ),
      _PlayerSheet.episodes => Column(
        children: [
          for (final ep in s.episodes)
            _PlayerOptionRow(
              label: '${ep.label} · ${ep.title}',
              selected: ep.id == s.videoId,
              onTap: () {
                setState(() => _sheet = null);
                if (ep.id == s.videoId) return;
                if (s.media != null) {
                  unawaited(
                    app.autoplayMedia(
                      s.media!,
                      videoId: ep.id,
                      episodeLabel: ep.label,
                      seasonEpisodes: s.episodes,
                    ),
                  );
                }
              },
            ),
        ],
      ),
      _PlayerSheet.clips => Column(
        children: [
          for (int i = 0; i < s.clips.length; i++)
            _PlayerOptionRow(
              label: s.clips[i].name.isNotEmpty
                  ? s.clips[i].name
                  : s.clips[i].label,
              about: s.clips[i].label,
              selected: i == s.clipIndex,
              onTap: () {
                setState(() => _sheet = null);
                if (i == s.clipIndex) return;
                unawaited(
                  app.playTrailer(
                    title: s.clipContextTitle ?? s.title,
                    clips: s.clips,
                    startIndex: i,
                  ),
                );
              },
            ),
        ],
      ),
      // The highlight follows the derived chapter index: rows rebuild when the chapter
      // changes, not on every clock tick.
      _PlayerSheet.chapters => ValueListenableBuilder<int>(
        valueListenable: _chapterIndexN,
        builder: (_, current, _) => Column(
          children: [
            for (final (index, chapter) in _chapters.indexed)
              _PlayerOptionRow(
                label: chapter.title,
                about: _clock(
                  Duration(milliseconds: (chapter.start * 1000).round()),
                ),
                selected: index == current,
                onTap: () {
                  _seekTo(
                    Duration(milliseconds: (chapter.start * 1000).round()),
                  );
                  setState(() => _sheet = null);
                  _pokeChrome();
                },
              ),
          ],
        ),
      ),
      _PlayerSheet.info => Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _infoLine('Title', s.title),
            if (_sourceQuality != null) _infoLine('Quality', _sourceQuality!),
            if (_sourceHdr != null) _infoLine('Picture', _sourceHdr!),
            if (_sourceSize != null) _infoLine('Size', _sourceSize!),
            if (_useRustPlayer && _rustState.width > 0)
              _infoLine('Video', _rustVideoInfo(_rustState)),
            if (_isMediaTrack(_activeAudio.id))
              _infoLine(
                'Audio',
                [
                  _audioTrackLabel(_activeAudio),
                  _audioTrackAbout(_activeAudio),
                ].where((part) => part.isNotEmpty).join(' · '),
              ),
            if (_isMediaTrack(_activeSub.id))
              _infoLine(
                'Subtitles',
                _activeSub.uri
                    ? (_activeSub.title ?? 'External')
                    : _subtitleTrackLabel(_activeSub),
              ),
            if (_chapters.isNotEmpty)
              _infoLine('Chapters', '${_chapters.length}'),
            _infoLine(
              'Backend',
              _useRustPlayer
                  ? 'Veylo Rust player (${_rustState.engineLabel})'
                  : _rustWanted
                  ? 'Veylo Rust player'
                  : 'libmpv (media_kit)',
            ),
            const SizedBox(height: 12),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [
                VeyloPill(
                  label: _showStatsHud
                      ? 'Hide live stats HUD'
                      : 'Show live stats HUD',
                  icon: 'Gauge',
                  active: _showStatsHud,
                  small: true,
                  onTap: () => _setStatsHud(show: !_showStatsHud),
                ),
                if (_useRustPlayer)
                  VeyloPill(
                    label: 'Playback diagnostics',
                    icon: 'Expand',
                    small: true,
                    onTap: () {
                      // Straight to the expanded HUD with the focus on it (few remote presses).
                      setState(() => _sheet = null);
                      _setStatsHud(show: true, expanded: true);
                    },
                  ),
              ],
            ),
          ],
        ),
      ),
      _PlayerSheet.shortcuts => Padding(
        padding: const EdgeInsets.all(10),
        child: Column(
          children: [
            for (final (k, desc) in const [
              ('Space / K', 'Play or pause'),
              ('← / →  (J / L)', 'Seek back / forward 10s'),
              ('↑ / ↓', 'Volume up / down'),
              ('M', 'Mute / unmute'),
              ('F / Double-click', 'Toggle fullscreen'),
              ('[ / ]', 'Decrease / increase speed'),
              ('.', 'Next frame (while paused)'),
              ('3 / 4', 'Picture brightness down / up'),
              ('Z', 'Toggle fit / fill crop'),
              ('A', 'Next audio track'),
              ('S', 'Next subtitle track (or off)'),
              ('C', 'Toggle chapters sheet'),
              ('T', 'Sleep timer'),
              ('I', 'Toggle live stats HUD'),
              ('Shift+I', 'Expand or compact the stats HUD'),
              ('H / ?', 'Toggle shortcuts sheet'),
              ('Esc', 'Close sheet, leave fullscreen, or exit'),
            ])
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 5, horizontal: 6),
                child: Row(
                  children: [
                    Keycap(k, small: true),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Text(desc, style: VeyloText.ui(13.5, weight: 500)),
                    ),
                  ],
                ),
              ),
          ],
        ),
      ),
    };
  }

  static bool _subtitleMatches(Map<String, dynamic> sub, String query) =>
      subtitleLanguageMatches(
        language: sub['language']?.toString() ?? '',
        code: sub['code']?.toString() ?? '',
        query: query,
      );

  Widget _buildOnlineSubtitles() {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Padding(
          padding: EdgeInsets.fromLTRB(12, 12, 12, 6),
          child: Text('Online subtitles', style: VeyloText.micro),
        ),
        Container(
          margin: const EdgeInsets.fromLTRB(8, 0, 8, 8),
          padding: const EdgeInsets.symmetric(horizontal: 12),
          height: 40,
          decoration: BoxDecoration(
            color: const Color.fromRGBO(255, 255, 255, 0.075),
            border: Border.all(color: VeyloColors.edge),
            borderRadius: BorderRadius.circular(20),
          ),
          child: Row(
            children: [
              const VeyloIcon('Search', size: 16, color: VeyloColors.dust),
              const SizedBox(width: 8),
              Expanded(
                child: TextField(
                  controller: _subSearch,
                  focusNode: _subSearchFocus,
                  style: VeyloText.ui(14, weight: 500, color: VeyloColors.bone),
                  decoration: InputDecoration.collapsed(
                    hintText: 'Search by language',
                    hintStyle: VeyloText.ui(
                      13.5,
                      weight: 500,
                      color: VeyloColors.dust,
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
        if (_onlineSubsRequest != null)
          const Padding(
            padding: EdgeInsets.all(12),
            child: Text('Searching online subtitles…', style: VeyloText.credit),
          )
        else ...[
          // Every language the providers returned, most subtitles first: one tap filters to it
          // (the list below shows the first 60, which the preferred language usually fills).
          ValueListenableBuilder<TextEditingValue>(
            valueListenable: _subSearch,
            builder: (_, value, _) {
              final counts = <String, int>{};
              for (final sub in _onlineSubs) {
                final language = sub['language']?.toString().trim() ?? '';
                if (language.isNotEmpty) {
                  counts[language] = (counts[language] ?? 0) + 1;
                }
              }
              if (counts.length < 2) return const SizedBox.shrink();
              final languages = counts.keys.toList()
                ..sort((a, b) {
                  final byCount = counts[b]!.compareTo(counts[a]!);
                  return byCount != 0 ? byCount : a.compareTo(b);
                });
              final query = value.text.trim().toLowerCase();
              return Padding(
                padding: const EdgeInsets.fromLTRB(8, 0, 8, 8),
                child: Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: [
                    for (final language in languages)
                      VeyloPill(
                        label: '$language · ${counts[language]}',
                        small: true,
                        active: query == language.toLowerCase(),
                        onTap: () {
                          final selected = query == language.toLowerCase();
                          _subSearch.text = selected ? '' : language;
                        },
                      ),
                  ],
                ),
              );
            },
          ),
          ValueListenableBuilder<TextEditingValue>(
            valueListenable: _subSearch,
            builder: (_, value, _) {
              final query = value.text.trim().toLowerCase();
              // A chip names a language exactly: "Portuguese" then leaves out "Portuguese (Brazil)".
              bool named(Map<String, dynamic> sub) =>
                  sub['language']?.toString().trim().toLowerCase() == query;
              final exact = query.isNotEmpty && _onlineSubs.any(named);
              final matches = _onlineSubs
                  .where(
                    (sub) => exact ? named(sub) : _subtitleMatches(sub, query),
                  )
                  .take(60)
                  .toList();
              if (matches.isEmpty) {
                return Padding(
                  padding: const EdgeInsets.all(12),
                  child: Text(
                    query.isEmpty
                        ? 'No online subtitles available'
                        : 'No subtitles in that language for this video',
                    style: VeyloText.credit,
                  ),
                );
              }
              return Column(
                children: [
                  for (final sub in matches)
                    _PlayerOptionRow(
                      label: sub['language']?.toString() ?? 'Subtitle',
                      about: sub['release']?.toString() ?? '',
                      selected: false,
                      onTap: _subtitleDownload == null
                          ? () => unawaited(_loadOnlineSubtitle(sub))
                          : null,
                    ),
                ],
              );
            },
          ),
        ],
      ],
    );
  }

  Widget _infoLine(String k, String v) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 5),
    child: Row(
      children: [
        SizedBox(
          width: 96,
          child: Text(
            k,
            style: VeyloText.ui(14, weight: 500, color: VeyloColors.dust),
          ),
        ),
        Expanded(child: Text(v, style: VeyloText.ui(14.5, weight: 600))),
      ],
    ),
  );
}

class _KickIconButton extends StatelessWidget {
  const _KickIconButton({
    required this.kick,
    required this.direction,
    required this.child,
  });
  final int kick;
  final int direction;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    return TweenAnimationBuilder<double>(
      key: ValueKey(kick),
      tween: Tween(begin: kick == 0 ? 0.0 : 1.0, end: 0.0),
      duration: const Duration(milliseconds: 260),
      curve: VeyloCurves.out,
      builder: (_, v, c) =>
          Transform.rotate(angle: direction * v * 0.34, child: c),
      child: child,
    );
  }
}

class _VolumeSlider extends StatefulWidget {
  const _VolumeSlider({
    required this.value,
    required this.lamp,
    required this.onChanged,
  });
  final double value; // 0..130
  final Color lamp;
  final ValueChanged<double> onChanged;

  @override
  State<_VolumeSlider> createState() => _VolumeSliderState();
}

class _VolumeSliderState extends State<_VolumeSlider> {
  /// Commands go out at most this often while dragging (about 30 a second).
  static const _sendEvery = Duration(milliseconds: 33);

  /// After the last change the slider keeps its own value this long, so a poll that
  /// still carries the old volume does not snap the knob back.
  static const _holdFor = Duration(milliseconds: 600);

  bool _hovered = false;

  /// What the slider shows: the user's value while they drag, the player's otherwise.
  late final ValueNotifier<double> _local = ValueNotifier(widget.value);
  final Stopwatch _clock = Stopwatch()..start();
  int _lastSentAt = -1 << 30;
  double? _lastSent;
  double? _pending;
  Timer? _sendTimer;
  Timer? _holdTimer;

  bool get _holding => _holdTimer?.isActive ?? false;

  @override
  void didUpdateWidget(_VolumeSlider old) {
    super.didUpdateWidget(old);
    if (!_holding && _pending == null) _local.value = widget.value;
  }

  @override
  void dispose() {
    _sendTimer?.cancel();
    _holdTimer?.cancel();
    _local.dispose();
    super.dispose();
  }

  void _updateFromLocal(BuildContext ctx, Offset local) {
    final box = ctx.findRenderObject() as RenderBox?;
    if (box == null || box.size.width <= 0) return;
    final pct = (local.dx / box.size.width).clamp(0.0, 1.0);
    final v = (pct * 130.0).roundToDouble();
    _local.value = v;
    _hold();
    _queue(v);
  }

  /// Keeps the local value for [_holdFor], then follows the player again.
  void _hold() {
    _holdTimer?.cancel();
    _holdTimer = Timer(_holdFor, () {
      if (mounted && _pending == null) _local.value = widget.value;
    });
  }

  /// Sends [v] now, or once [_sendEvery] has passed since the last send; repeats are dropped.
  void _queue(double v) {
    if (v == _lastSent && _pending == null) return;
    final since = _clock.elapsedMilliseconds - _lastSentAt;
    if (since >= _sendEvery.inMilliseconds) {
      _send(v);
      return;
    }
    _pending = v;
    _sendTimer ??= Timer(
      Duration(milliseconds: _sendEvery.inMilliseconds - since),
      _flush,
    );
  }

  void _flush() {
    _sendTimer?.cancel();
    _sendTimer = null;
    final v = _pending;
    _pending = null;
    if (v != null && mounted && v != _lastSent) _send(v);
  }

  void _send(double v) {
    _lastSent = v;
    _lastSentAt = _clock.elapsedMilliseconds;
    widget.onChanged(v);
  }

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (e) => _updateFromLocal(context, e.localPosition),
        onHorizontalDragUpdate: (e) =>
            _updateFromLocal(context, e.localPosition),
        onHorizontalDragEnd: (_) => _flush(),
        onTapUp: (_) => _flush(),
        child: SizedBox(
          width: 78,
          height: 36,
          child: Center(
            child: ValueListenableBuilder<double>(
              valueListenable: _local,
              builder: (_, value, _) {
                final frac = (value / 130.0).clamp(0.0, 1.0);
                return Stack(
                  clipBehavior: Clip.none,
                  alignment: Alignment.centerLeft,
                  children: [
                    Container(
                      width: 78,
                      height: _hovered ? 4.5 : 3.0,
                      decoration: BoxDecoration(
                        color: const Color.fromRGBO(255, 255, 255, 0.22),
                        borderRadius: BorderRadius.circular(3),
                      ),
                    ),
                    Container(
                      width: 78 * frac,
                      height: _hovered ? 4.5 : 3.0,
                      decoration: BoxDecoration(
                        color: value > 100 ? VeyloColors.amber : widget.lamp,
                        borderRadius: BorderRadius.circular(3),
                      ),
                    ),
                    Positioned(
                      left: (78 * frac - 5.5).clamp(0.0, 67.0),
                      child: AnimatedScale(
                        scale: _hovered ? 1.2 : 1.0,
                        duration: const Duration(milliseconds: 120),
                        child: Container(
                          width: 11,
                          height: 11,
                          decoration: const BoxDecoration(
                            shape: BoxShape.circle,
                            color: VeyloColors.bone,
                            boxShadow: [
                              BoxShadow(
                                color: Color.fromRGBO(0, 0, 0, 0.55),
                                blurRadius: 4,
                              ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  ],
                );
              },
            ),
          ),
        ),
      ),
    );
  }
}

class _PlayerStepperRow extends StatelessWidget {
  const _PlayerStepperRow({
    required this.label,
    required this.valueLabel,
    required this.onMinus,
    required this.onPlus,
    this.minusLabel = '−',
    this.plusLabel = '+',
  });

  final String label;
  final String valueLabel;
  final VoidCallback onMinus;
  final VoidCallback onPlus;
  final String minusLabel;
  final String plusLabel;

  @override
  Widget build(BuildContext context) {
    return Container(
      margin: const EdgeInsets.symmetric(vertical: 3),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      decoration: BoxDecoration(
        color: const Color.fromRGBO(255, 255, 255, 0.04),
        borderRadius: BorderRadius.circular(16),
      ),
      child: Row(
        children: [
          Expanded(child: Text(label, style: VeyloText.ui(14, weight: 600))),
          _StepBtn(label: minusLabel, onTap: onMinus),
          SizedBox(
            width: 58,
            child: Text(
              valueLabel,
              textAlign: TextAlign.center,
              style: VeyloText.ui(13, weight: 650, tabular: true),
            ),
          ),
          _StepBtn(label: plusLabel, onTap: onPlus),
        ],
      ),
    );
  }
}

class _PlayerToggleRow extends StatelessWidget {
  const _PlayerToggleRow({
    required this.label,
    required this.enabled,
    required this.onToggle,
  });
  final String label;
  final bool enabled;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    return ValueListenableBuilder<Color>(
      valueListenable: app.lampColorNotifier,
      builder: (_, lamp, _) => Container(
        margin: const EdgeInsets.symmetric(vertical: 3),
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        decoration: BoxDecoration(
          color: const Color.fromRGBO(255, 255, 255, 0.04),
          borderRadius: BorderRadius.circular(16),
        ),
        child: Row(
          children: [
            Expanded(child: Text(label, style: VeyloText.ui(14, weight: 600))),
            _StepBtn(
              label: enabled ? 'On' : 'Off',
              pressed: enabled,
              lamp: lamp,
              onTap: onToggle,
            ),
          ],
        ),
      ),
    );
  }
}

class _StepBtn extends StatefulWidget {
  const _StepBtn({
    required this.label,
    required this.onTap,
    this.pressed = false,
    this.lamp,
  });
  final String label;
  final VoidCallback onTap;
  final bool pressed;
  final Color? lamp;

  @override
  State<_StepBtn> createState() => _StepBtnState();
}

class _StepBtnState extends State<_StepBtn> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final bg = widget.pressed
        ? (widget.lamp ?? VeyloColors.defaultLamp)
        : (_hovered
              ? const Color.fromRGBO(255, 255, 255, 0.16)
              : const Color.fromRGBO(255, 255, 255, 0.09));
    final fg = widget.pressed ? const Color(0xFF000000) : VeyloColors.bone;
    return VeyloFocus(
      onActivate: widget.onTap,
      radius: 10,
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: GestureDetector(
          onTap: widget.onTap,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            constraints: const BoxConstraints(minWidth: 36),
            height: 34,
            padding: const EdgeInsets.symmetric(horizontal: 10),
            alignment: Alignment.center,
            decoration: BoxDecoration(
              color: bg,
              borderRadius: BorderRadius.circular(10),
            ),
            child: Text(
              widget.label,
              style: VeyloText.ui(13, weight: 650, color: fg, height: 1.0),
            ),
          ),
        ),
      ),
    );
  }
}

class _PlayerOptionRow extends StatefulWidget {
  const _PlayerOptionRow({
    required this.label,
    this.about = '',
    required this.selected,
    required this.onTap,
  });
  final String label;
  final String about;
  final bool selected;
  final VoidCallback? onTap;

  @override
  State<_PlayerOptionRow> createState() => _PlayerOptionRowState();
}

class _PlayerOptionRowState extends State<_PlayerOptionRow> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final app = AppStateScope.read(context);
    return ValueListenableBuilder<Color>(
      valueListenable: app.lampColorNotifier,
      builder: (_, lamp, _) => VeyloFocus(
        onActivate: widget.onTap,
        child: MouseRegion(
          cursor: widget.onTap == null
              ? SystemMouseCursors.basic
              : SystemMouseCursors.click,
          onEnter: (_) => setState(() => _hovered = true),
          onExit: (_) => setState(() => _hovered = false),
          child: GestureDetector(
            onTap: widget.onTap,
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
              decoration: BoxDecoration(
                color: widget.selected
                    ? lamp.withValues(alpha: 0.16)
                    : (_hovered && widget.onTap != null
                          ? const Color.fromRGBO(255, 255, 255, 0.07)
                          : const Color(0x00000000)),
                borderRadius: BorderRadius.circular(16),
              ),
              child: Row(
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          widget.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: VeyloText.ui(
                            15,
                            weight: 600,
                            color: widget.onTap == null
                                ? VeyloColors.dust
                                : VeyloColors.bone,
                          ),
                        ),
                        if (widget.about.isNotEmpty)
                          Text(
                            widget.about,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: VeyloText.ui(
                              13,
                              weight: 400,
                              color: VeyloColors.dust,
                            ),
                          ),
                      ],
                    ),
                  ),
                  if (widget.selected)
                    VeyloIcon('Check', size: 18, color: lamp),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _CenterPlayButton extends StatefulWidget {
  const _CenterPlayButton({
    required this.playing,
    required this.onTap,
    required this.focusNode,
  });
  final FocusNode focusNode;
  final bool playing;
  final VoidCallback onTap;

  @override
  State<_CenterPlayButton> createState() => _CenterPlayButtonState();
}

class _CenterPlayButtonState extends State<_CenterPlayButton> {
  bool _hovered = false;
  bool _pressed = false;

  @override
  Widget build(BuildContext context) {
    return VeyloTooltip(
      message: widget.playing ? 'Pause (Space)' : 'Play (Space)',
      child: VeyloFocus(
        onActivate: widget.onTap,
        focusNode: widget.focusNode,
        radius: 42,
        child: MouseRegion(
          cursor: SystemMouseCursors.click,
          onEnter: (_) => setState(() => _hovered = true),
          onExit: (_) => setState(() {
            _hovered = false;
            _pressed = false;
          }),
          child: GestureDetector(
            onTapDown: (_) => setState(() => _pressed = true),
            onTapUp: (_) => setState(() => _pressed = false),
            onTapCancel: () => setState(() => _pressed = false),
            onTap: widget.onTap,
            child: AnimatedScale(
              scale: _pressed ? 0.91 : (_hovered ? 1.06 : 1.0),
              duration: Duration(milliseconds: _pressed ? 70 : 240),
              curve: _pressed ? Curves.easeOut : VeyloCurves.spring,
              child: AnimatedContainer(
                duration: const Duration(milliseconds: 160),
                width: 84,
                height: 84,
                decoration: BoxDecoration(
                  shape: BoxShape.circle,
                  color: _hovered
                      ? const Color.fromRGBO(18, 19, 24, 0.58)
                      : const Color.fromRGBO(10, 11, 15, 0.42),
                  border: Border.all(
                    color: _hovered ? VeyloColors.sheen : VeyloColors.edge,
                  ),
                ),
                alignment: Alignment.center,
                child: AnimatedSwitcher(
                  duration: const Duration(milliseconds: 200),
                  transitionBuilder: (child, anim) => RotationTransition(
                    turns: Tween(begin: 0.92, end: 1.0).animate(
                      CurvedAnimation(parent: anim, curve: VeyloCurves.out),
                    ),
                    child: ScaleTransition(
                      scale: Tween(begin: 0.84, end: 1.0).animate(anim),
                      child: FadeTransition(opacity: anim, child: child),
                    ),
                  ),
                  child: VeyloIcon(
                    widget.playing ? 'Pause' : 'Play',
                    key: ValueKey(widget.playing),
                    size: 44,
                    color: VeyloColors.bone,
                    filled: true,
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ScrubberBar extends StatefulWidget {
  const _ScrubberBar({
    required this.played,
    required this.buffered,
    required this.durationSec,
    this.segments = const [],
    required this.chapters,
    required this.lamp,
    required this.formatClock,
    required this.onScrub,
    required this.onCommit,
  });

  final double played;
  final double buffered;
  final double durationSec;
  final List<Map<String, dynamic>> segments;
  final List<_Chapter> chapters;
  final Color lamp;
  final String Function(double) formatClock;
  final ValueChanged<double> onScrub;
  final ValueChanged<double> onCommit;

  @override
  State<_ScrubberBar> createState() => _ScrubberBarState();
}

class _ScrubberBarState extends State<_ScrubberBar> {
  final ValueNotifier<double?> _hoverPct = ValueNotifier<double?>(null);
  bool _hovered = false;
  bool _dragging = false;

  @override
  void dispose() {
    _hoverPct.dispose();
    super.dispose();
  }

  double _pctAt(BuildContext ctx, Offset local) {
    final box = ctx.findRenderObject() as RenderBox?;
    if (box == null || box.size.width <= 0) return 0;
    return (local.dx / box.size.width).clamp(0.0, 1.0);
  }

  Widget _hoverTooltip(double pct, double width) {
    final seconds = pct * widget.durationSec;
    final index = _chapterIndexAt(widget.chapters, seconds);
    final chapter = index < 0 ? null : widget.chapters[index];
    final maxWidth = width.clamp(0.0, chapter == null ? 96.0 : 200.0);
    final left = (width * pct - maxWidth / 2).clamp(0.0, width - maxWidth);
    return Positioned(
      left: left,
      bottom: 30,
      width: maxWidth,
      child: Center(
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
          decoration: BoxDecoration(
            color: const Color.fromRGBO(12, 12, 15, 0.90),
            borderRadius: BorderRadius.circular(10),
            border: Border.all(
              color: const Color.fromRGBO(242, 239, 234, 0.18),
            ),
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (chapter != null)
                Text(
                  chapter.title,
                  textAlign: TextAlign.center,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: VeyloText.ui(12, weight: 600, color: VeyloColors.bone),
                ),
              Text(
                widget.formatClock(seconds),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: VeyloText.ui(
                  12,
                  weight: 600,
                  color: VeyloColors.bone,
                  tabular: true,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final active = _hovered || _dragging;
    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) {
        _hoverPct.value = null;
        setState(() => _hovered = false);
      },
      onHover: (e) => _hoverPct.value = _pctAt(context, e.localPosition),
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onHorizontalDragStart: (e) {
          setState(() => _dragging = true);
          widget.onScrub(_pctAt(context, e.localPosition));
        },
        onHorizontalDragUpdate: (e) {
          final pct = _pctAt(context, e.localPosition);
          _hoverPct.value = pct;
          widget.onScrub(pct);
        },
        onHorizontalDragEnd: (_) {
          setState(() => _dragging = false);
          widget.onCommit(widget.played);
        },
        onTapUp: (e) => widget.onCommit(_pctAt(context, e.localPosition)),
        child: SizedBox(
          height: 36,
          child: LayoutBuilder(
            builder: (ctx, c) {
              final w = c.maxWidth;
              return TweenAnimationBuilder<double>(
                tween: Tween<double>(end: active ? 5.5 : 3.0),
                duration: const Duration(milliseconds: 120),
                curve: VeyloCurves.out,
                builder: (_, trackH, _) => ValueListenableBuilder<double?>(
                  valueListenable: _hoverPct,
                  builder: (_, hoverPct, _) => Stack(
                    clipBehavior: Clip.none,
                    alignment: Alignment.centerLeft,
                    children: [
                      Positioned.fill(
                        child: CustomPaint(
                          painter: _ScrubberTrackPainter(
                            played: widget.played,
                            buffered: widget.buffered,
                            hoverPct: hoverPct,
                            durationSec: widget.durationSec,
                            segments: widget.segments,
                            chapters: widget.chapters,
                            trackHeight: trackH,
                            lamp: widget.lamp,
                          ),
                        ),
                      ),
                      Positioned(
                        left: (w * widget.played - 7).clamp(
                          0.0,
                          (w - 14).clamp(0.0, double.infinity),
                        ),
                        child: AnimatedScale(
                          scale: _dragging ? 1.35 : (_hovered ? 1.2 : 0.85),
                          duration: const Duration(milliseconds: 150),
                          curve: VeyloCurves.spring,
                          child: Container(
                            width: 14,
                            height: 14,
                            decoration: BoxDecoration(
                              shape: BoxShape.circle,
                              color: VeyloColors.bone,
                              boxShadow: [
                                const BoxShadow(
                                  color: Color.fromRGBO(0, 0, 0, 0.6),
                                  blurRadius: 6,
                                ),
                                if (active)
                                  BoxShadow(
                                    color: widget.lamp.withValues(alpha: 0.45),
                                    blurRadius: 10,
                                    spreadRadius: 2,
                                  ),
                              ],
                            ),
                          ),
                        ),
                      ),
                      if (hoverPct != null && widget.durationSec > 0)
                        _hoverTooltip(hoverPct, w),
                    ],
                  ),
                ),
              );
            },
          ),
        ),
      ),
    );
  }
}

class _ScrubberTrackPainter extends CustomPainter {
  const _ScrubberTrackPainter({
    required this.played,
    required this.buffered,
    required this.hoverPct,
    required this.durationSec,
    required this.segments,
    required this.chapters,
    required this.trackHeight,
    required this.lamp,
  });

  final double played;
  final double buffered;
  final double? hoverPct;
  final double durationSec;
  final List<Map<String, dynamic>> segments;
  final List<_Chapter> chapters;
  final double trackHeight;
  final Color lamp;

  @override
  void paint(Canvas canvas, Size size) {
    final cy = size.height / 2;
    final top = cy - trackHeight / 2;
    final r = Radius.circular(trackHeight / 2);

    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromLTWH(0, top, size.width, trackHeight),
        r,
      ),
      Paint()..color = const Color.fromRGBO(255, 255, 255, 0.18),
    );
    if (buffered > 0) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(
            0,
            top,
            size.width * buffered.clamp(0.0, 1.0),
            trackHeight,
          ),
          r,
        ),
        Paint()..color = const Color.fromRGBO(242, 239, 234, 0.36),
      );
    }
    if (hoverPct != null && hoverPct! > played) {
      final x1 = size.width * played.clamp(0.0, 1.0);
      final x2 = size.width * hoverPct!.clamp(0.0, 1.0);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(x1, top, (x2 - x1).clamp(0.0, size.width), trackHeight),
          r,
        ),
        Paint()..color = const Color.fromRGBO(242, 239, 234, 0.22),
      );
    }
    if (played > 0) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(
            0,
            top,
            size.width * played.clamp(0.0, 1.0),
            trackHeight,
          ),
          r,
        ),
        Paint()..color = lamp,
      );
    }
    if (durationSec > 0 && segments.isNotEmpty) {
      final segPaint = Paint()
        ..color = const Color.fromRGBO(242, 239, 234, 0.58);
      for (final seg in segments) {
        final st = (((seg['start'] as num?)?.toDouble() ?? 0) / durationSec)
            .clamp(0.0, 1.0);
        final en = (((seg['end'] as num?)?.toDouble() ?? 0) / durationSec)
            .clamp(0.0, 1.0);
        final left = st * size.width;
        final segW = ((en - st) * size.width).clamp(2.0, size.width);
        canvas.drawRRect(
          RRect.fromRectAndRadius(
            Rect.fromLTWH(left, top, segW, trackHeight),
            r,
          ),
          segPaint,
        );
      }
    }
    if (durationSec > 0) {
      final tick = Paint()
        ..color = const Color.fromRGBO(12, 12, 15, 0.74)
        ..strokeWidth = 1.5;
      for (final chapter in chapters) {
        if (chapter.start <= 0.5 || chapter.start >= durationSec) continue;
        final x = size.width * chapter.start / durationSec;
        canvas.drawLine(Offset(x, top), Offset(x, top + trackHeight), tick);
      }
    }
  }

  @override
  bool shouldRepaint(_ScrubberTrackPainter old) =>
      old.played != played ||
      old.buffered != buffered ||
      old.hoverPct != hoverPct ||
      old.trackHeight != trackHeight ||
      old.lamp != lamp ||
      old.durationSec != durationSec ||
      old.segments != segments ||
      old.chapters != chapters;
}

/// The native Rust player's picture as a Flutter GL texture (X11 / XWayland), drawn at the
/// physical size it is shown: the engine is told each new size once.
class RustTextureView extends StatefulWidget {
  const RustTextureView({
    super.key,
    required this.textureId,
    this.onResize = NativeVideo.setTextureSize,
  });

  final int textureId;

  /// Sends the physical pixel size to the engine (overridable for tests).
  final Future<bool> Function(int width, int height) onResize;

  @override
  State<RustTextureView> createState() => _RustTextureViewState();
}

class _RustTextureViewState extends State<RustTextureView> {
  int? _sentTexture;
  int _sentWidth = 0;
  int _sentHeight = 0;

  void _report(int width, int height) {
    if (width <= 0 || height <= 0) return;
    if (_sentTexture == widget.textureId &&
        width == _sentWidth &&
        height == _sentHeight) {
      return;
    }
    _sentTexture = widget.textureId;
    _sentWidth = width;
    _sentHeight = height;
    unawaited(widget.onResize(width, height));
  }

  @override
  Widget build(BuildContext context) {
    final dpr = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        if (constraints.maxWidth.isFinite && constraints.maxHeight.isFinite) {
          _report(
            (constraints.maxWidth * dpr).round(),
            (constraints.maxHeight * dpr).round(),
          );
        }
        return ColoredBox(
          color: const Color(0xFF000000),
          child: SizedBox.expand(
            child: Texture(
              textureId: widget.textureId,
              filterQuality: FilterQuality.low,
            ),
          ),
        );
      },
    );
  }
}
