import 'dart:async';
import 'dart:convert';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:veylo_flutter/bridge/veylo_bridge.dart';
import 'package:veylo_flutter/player/native_video.dart';
import 'package:veylo_flutter/player/rust_player.dart';
import 'package:veylo_flutter/widgets/rust_stats_hud.dart';
import 'package:veylo_flutter/screens/settings_screen.dart'
    show nativePlayerAbout;
import 'package:veylo_flutter/screens/player_screen.dart'
    show
        rustAudioNeedsFallback,
        rustAudioStartError,
        ChapterSpanCursor,
        RustTextureView,
        rustErrorNeedsFallback,
        rustStreamDropped;

/// Records what the controller asks of the bridge and the runner.
class FakeBackend implements RustPlayerBackend {
  FakeBackend({
    this.hooks = 0x1000,
    this.attachResult = const NativeAttach(
      ok: true,
      path: 'wayland-subsurface-rust',
    ),
    Map<String, dynamic>? openResponse,
    Map<String, dynamic>? stateResponse,
  }) : openResponse = openResponse ?? {'opened': true, 'fallback': false},
       stateResponse =
           stateResponse ??
           {
             'active': true,
             'state': {'loaded': true, 'position_secs': 12.5},
           };

  int? hooks;
  NativeAttach attachResult;
  Map<String, dynamic> openResponse;
  Map<String, dynamic> stateResponse;
  Object? openError;

  final calls = <String>[];
  final commands = <(String, Map<String, dynamic>?)>[];
  Map<String, String>? openedHeaders;
  double? openedStart;
  int? openedDiskCache;
  int? openedConnections;
  Map<String, dynamic> bitmapResponse = const {};
  int bitmapFetches = 0;
  Completer<void>? bitmapGate;
  Object? prewarmError;
  final prewarms = <(String, Map<String, String>, int)>[];
  bool? attachedHdr;
  int? attachedHooks;
  bool? openedPreferDmaBuf;
  bool? openedPreferHwdec;
  String? openedAudioUrl;
  Map<String, dynamic> probeResponse = const {'supported': true};
  Object? probeError;
  int probes = 0;

  /// The answer to the next command (default: ok with a small state); an error is thrown.
  Map<String, dynamic>? commandResponse;
  Object? commandError;

  @override
  Future<Map<String, dynamic>> probe() async {
    probes++;
    calls.add('probe');
    if (probeError != null) throw probeError!;
    return probeResponse;
  }

  @override
  int? renderHooksPtr() {
    calls.add('hooks');
    return hooks;
  }

  @override
  Future<NativeAttach> attach(int hooksPtr, {required bool hdrOutput}) async {
    calls.add('attach');
    attachedHdr = hdrOutput;
    attachedHooks = hooksPtr;
    return attachResult;
  }

  @override
  Future<void> detach() async => calls.add('detach');

  @override
  Future<bool> setFit(BoxFit fit) async {
    calls.add('fit:${NativeVideo.fitModeToInt(fit)}');
    return true;
  }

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
  }) async {
    calls.add('open');
    openedAudioUrl = audioUrl;
    openedPreferHwdec = preferHwdec;
    openedPreferDmaBuf = preferDmaBuf;
    openedHeaders = headers;
    openedStart = startSecs;
    openedDiskCache = diskCacheBytes;
    openedConnections = parallelConnections;
    if (openError != null) throw openError!;
    return openResponse;
  }

  /// The `diag` flag of every state poll, in order.
  final stateDiagFlags = <bool>[];

  @override
  Future<Map<String, dynamic>> state({bool diag = false}) async {
    calls.add('state');
    stateDiagFlags.add(diag);
    return stateResponse;
  }

  @override
  Future<Map<String, dynamic>> subtitleBitmap() async {
    bitmapFetches++;
    await bitmapGate?.future;
    return bitmapResponse;
  }

  @override
  Future<Map<String, dynamic>> prewarm({
    required String url,
    required Map<String, String> headers,
    required int bytes,
  }) async {
    prewarms.add((url, headers, bytes));
    if (prewarmError != null) throw prewarmError!;
    return {'ok': true};
  }

  @override
  Future<Map<String, dynamic>> command(
    String cmd, [
    Map<String, dynamic>? extra,
  ]) async {
    commands.add((cmd, extra));
    if (commandError != null) throw commandError!;
    if (commandResponse != null) return commandResponse!;
    return {
      'ok': true,
      'state': {'loaded': true, 'paused': cmd == 'pause'},
    };
  }

  @override
  Future<void> close() async => calls.add('close');
}

/// A revision-aware backend (like the bridge): remembers what each poll asked for and answers
/// from [script] (the last answer repeats).
class RevisionBackend extends FakeBackend
    implements RustPlayerRevisionBackend {
  RevisionBackend({super.openResponse});

  /// (diag, since, metaRev, session) of every `stateSince` poll.
  final polls = <({bool diag, int? since, int? metaRev, int? session})>[];
  final script = <Map<String, dynamic>>[];
  int _next = 0;

  @override
  Future<Map<String, dynamic>> stateSince({
    bool diag = false,
    int? since,
    int? metaRev,
    int? session,
  }) async {
    polls.add((diag: diag, since: since, metaRev: metaRev, session: session));
    final answer = script[_next < script.length ? _next : script.length - 1];
    _next++;
    return answer;
  }
}

Map<String, dynamic> _revAnswer({
  required int session,
  required int rev,
  required int metaRev,
  double position = 1,
  bool withTracks = true,
  bool metaUnchanged = false,
}) => {
  'active': true,
  'session': session,
  'rev': rev,
  'meta_rev': metaRev,
  'meta_unchanged': ?(metaUnchanged ? true : null),
  'state': {
    'loaded': true,
    'position_secs': position,
    if (withTracks)
      'audio_tracks': [
        {'id': 1, 'codec': 'aac', 'channels': 2, 'sample_rate': 48000},
      ],
  },
};

void main() {
  group('RustPlayerState.fromJson', () {
    test('reads the bridge state with tracks', () {
      final state = RustPlayerState.fromJson({
        'loaded': true,
        'position_secs': 61.25,
        'duration_secs': 5400.0,
        'paused': false,
        'ended': false,
        'speed': 1.5,
        'volume': 0.8,
        'muted': false,
        'codec': 'hevc',
        'hwdec': 'vaapi-hevc',
        'width': 3840,
        'height': 2160,
        'pixel_format': 'p010',
        'transfer': 'pq',
        'hdr': true,
        'audio_tracks': [
          {'id': 1, 'codec': 'eac3', 'channels': 6, 'sample_rate': 48000},
          {'id': 2, 'codec': 'aac', 'channels': 2, 'sample_rate': 44100},
        ],
        'selected_audio_id': 1,
        'subtitle_tracks': [
          {'id': 3, 'codec': 'srt', 'lang': 'eng', 'title': 'English'},
          {'id': 4, 'codec': 'ass', 'lang': 'ita', 'title': ''},
        ],
        'selected_subtitle_id': 4,
        'subtitle_enabled': true,
        'subtitle_delay_secs': -0.5,
        'subtitle_text': 'Hello\nthere',
        'decoded_frames': 1440,
        'dropped_frames': 3,
        'zero_copy_active': true,
        'error': null,
      });
      expect(state.loaded, isTrue);
      expect(state.playing, isTrue);
      expect(state.position, const Duration(milliseconds: 61250));
      expect(state.duration, const Duration(minutes: 90));
      expect(state.speed, 1.5);
      expect(state.volumePercent, closeTo(80, 1e-9));
      expect(state.codec, 'hevc');
      expect(state.hwdec, 'vaapi-hevc');
      expect(state.hardwareDecoding, isTrue);
      expect(state.width, 3840);
      expect(state.height, 2160);
      expect(state.pixelFormat, 'p010');
      expect(state.transfer, RustTransfer.pq);
      expect(state.audioTracks, hasLength(2));
      expect(state.audioTracks.first.id, 1);
      expect(state.audioTracks.first.codec, 'eac3');
      expect(state.audioTracks.first.channels, 6);
      expect(state.audioTracks.last.sampleRate, 44100);
      expect(state.selectedAudioId, 1);
      expect(state.subtitleTracks.map((t) => t.id), [3, 4]);
      expect(state.subtitleTracks.first.language, 'eng');
      expect(state.subtitleTracks.first.title, 'English');
      expect(state.selectedSubtitleId, 4);
      expect(state.subtitleDelaySecs, -0.5);
      expect(state.subtitleText, 'Hello\nthere');
      expect(state.decodedFrames, 1440);
      expect(state.droppedFrames, 3);
      expect(state.zeroCopyActive, isTrue);
      expect(state.error, isNull);
      expect(state.engineLabel, 'vaapi-hevc · zero-copy');
      expect(state.pictureLabel, '3840×2160 · p010 · PQ');
    });

    test('accepts the engine field names (track_id, Rust enum codecs)', () {
      final state = RustPlayerState.fromJson({
        'audio_tracks': [
          {
            'track_id': 7,
            'codec': {'Unknown': 'DTS'},
          },
        ],
        'subtitle_tracks': [
          {'track_id': 8, 'codec': 'Srt', 'language': 'fr'},
        ],
      });
      expect(state.audioTracks.single.id, 7);
      expect(state.audioTracks.single.codec, 'dts');
      expect(state.subtitleTracks.single.codec, 'srt');
      expect(state.subtitleTracks.single.language, 'fr');
    });

    test('clamps the volume to 0..150 and accepts a percentage', () {
      expect(RustPlayerState.fromJson({'volume': 9.0}).volumePercent, 150);
      expect(RustPlayerState.fromJson({'volume': -1}).volumePercent, 0);
      expect(RustPlayerState.fromJson({'volume': 1.5}).volumePercent, 150);
      expect(
        RustPlayerState.fromJson({'volume_percent': 130}).volumePercent,
        130,
      );
      expect(
        RustPlayerState.fromJson({'volume_percent': 400}).volumePercent,
        150,
      );
      // Missing: the engine's default (100%).
      expect(RustPlayerState.fromJson({}).volumePercent, 100);
    });

    test('reads every transfer spelling', () {
      RustTransfer t(Object? v) =>
          RustPlayerState.fromJson({'transfer': v}).transfer;
      expect(t('sdr'), RustTransfer.sdr);
      expect(t('Sdr'), RustTransfer.sdr);
      expect(t('pq'), RustTransfer.pq);
      expect(t('Pq'), RustTransfer.pq);
      expect(t('hlg'), RustTransfer.hlg);
      expect(t('HLG'), RustTransfer.hlg);
      expect(t(null), RustTransfer.sdr);
      expect(t(42), RustTransfer.sdr);
      expect(RustTransfer.pq.hdr, isTrue);
      expect(RustTransfer.sdr.hdr, isFalse);
    });

    test('empty subtitle text and errors read as none', () {
      final state = RustPlayerState.fromJson({
        'subtitle_text': '',
        'error': '',
        'subtitle_enabled': false,
      });
      expect(state.subtitleText, isNull);
      expect(state.error, isNull);
      expect(state.subtitleEnabled, isFalse);
      expect(RustPlayerState.fromJson({}).subtitleEnabled, isTrue);
    });

    test('software decoding and copy paths are labelled', () {
      final state = RustPlayerState.fromJson({
        'codec': 'vp9',
        'zero_copy_active': false,
      });
      expect(state.zeroCopyActive, isFalse);
      expect(state.hardwareDecoding, isFalse);
      expect(state.engineLabel, 'vp9 (software)');
      expect(RustPlayerState.empty.engineLabel, 'starting');
    });

    test('guards odd numbers', () {
      final state = RustPlayerState.fromJson({
        'position_secs': -3,
        'duration_secs': 'NaN',
        'speed': 0,
      });
      expect(state.position, Duration.zero);
      expect(state.duration, Duration.zero);
      expect(state.speed, 1.0);
      expect(state.playing, isFalse);
    });

    test('fromResponse unwraps bridge answers', () {
      expect(
        RustPlayerState.fromResponse({
          'active': true,
          'state': {'loaded': true},
        })!.loaded,
        isTrue,
      );
      expect(
        RustPlayerState.fromResponse({'active': false, 'state': null}),
        isNull,
      );
      expect(RustPlayerState.fromResponse({'loaded': true})!.loaded, isTrue);
    });

    test('equal snapshots compare equal (no redundant rebuilds)', () {
      Map<String, dynamic> json() => {
        'loaded': true,
        'position_secs': 1.0,
        'audio_tracks': [
          {'id': 1, 'codec': 'aac'},
        ],
      };
      expect(
        RustPlayerState.fromJson(json()),
        RustPlayerState.fromJson(json()),
      );
      expect(
        RustPlayerState.fromJson(json()).hashCode,
        RustPlayerState.fromJson(json()).hashCode,
      );
      expect(
        RustPlayerState.fromJson(json()),
        isNot(RustPlayerState.fromJson({...json(), 'position_secs': 2.0})),
      );
    });
  });

  group('track flags and chapters', () {
    test('audio tracks carry language, title, default and forced', () {
      final s = RustPlayerState.fromJson({
        'loaded': true,
        'audio_tracks': [
          {
            'id': 1,
            'codec': 'eac3',
            'lang': 'eng',
            'title': 'English 5.1',
            'default': true,
            'forced': false,
            'channels': 6,
            'sample_rate': 48000,
          },
          {'id': 2, 'codec': 'aac', 'lang': '', 'title': ''},
          {'id': 3, 'lang': 'ita', 'forced': true, 'default': 'yes'},
        ],
      });
      final first = s.audioTracks[0];
      expect(first.language, 'eng');
      expect(first.title, 'English 5.1');
      expect(first.isDefault, isTrue);
      expect(first.forced, isFalse);
      expect(first.channels, 6);
      expect(first.sampleRate, 48000);
      expect(s.audioTracks[1].language, isEmpty);
      expect(s.audioTracks[1].isDefault, isFalse);
      // Only a JSON `true` counts.
      expect(s.audioTracks[2].isDefault, isFalse);
      expect(s.audioTracks[2].forced, isTrue);
    });

    test('flags take part in track equality', () {
      const a = RustAudioTrack(id: 1, language: 'eng', isDefault: true);
      expect(a, const RustAudioTrack(id: 1, language: 'eng', isDefault: true));
      expect(
        a.hashCode,
        const RustAudioTrack(id: 1, language: 'eng', isDefault: true).hashCode,
      );
      expect(a, isNot(const RustAudioTrack(id: 1, language: 'eng')));
      expect(
        const RustAudioTrack(id: 1, forced: true),
        isNot(const RustAudioTrack(id: 1)),
      );
      expect(
        const RustSubtitleTrack(id: 1, forced: true),
        isNot(const RustSubtitleTrack(id: 1)),
      );
      expect(
        const RustSubtitleTrack(id: 1, isDefault: true),
        isNot(const RustSubtitleTrack(id: 1)),
      );
    });

    test('subtitle tracks carry default and forced', () {
      final s = RustPlayerState.fromJson({
        'loaded': true,
        'subtitle_tracks': [
          {
            'id': 4,
            'codec': 'hdmv_pgs_subtitle',
            'lang': 'eng',
            'title': 'Signs',
            'default': false,
            'forced': true,
          },
          {'id': 5, 'codec': 'subrip', 'lang': 'ita', 'default': true},
        ],
      });
      expect(s.subtitleTracks[0].forced, isTrue);
      expect(s.subtitleTracks[0].isDefault, isFalse);
      expect(s.subtitleTracks[0].title, 'Signs');
      expect(s.subtitleTracks[1].forced, isFalse);
      expect(s.subtitleTracks[1].isDefault, isTrue);
      expect(s.subtitleTracks[1].language, 'ita');
    });

    test('chapters parse with optional end and title', () {
      final s = RustPlayerState.fromJson({
        'loaded': true,
        'chapters': [
          {'time': 0.0, 'end': 90.5, 'title': 'Intro'},
          {'time': 90.5, 'end': null, 'title': ''},
          {'start_secs': 1200, 'end_secs': 1300, 'title': 'Credits'},
          'not a chapter',
        ],
      });
      expect(s.chapters, const [
        RustChapter(startSecs: 0, endSecs: 90.5, title: 'Intro'),
        RustChapter(startSecs: 90.5),
        RustChapter(startSecs: 1200, endSecs: 1300, title: 'Credits'),
      ]);
      expect(RustPlayerState.fromJson({'loaded': true}).chapters, isEmpty);
    });

    test('chapters take part in state equality', () {
      Map<String, dynamic> json(String title) => {
        'loaded': true,
        'chapters': [
          {'time': 0.0, 'end': 60.0, 'title': title},
        ],
      };
      expect(
        RustPlayerState.fromJson(json('Intro')),
        RustPlayerState.fromJson(json('Intro')),
      );
      expect(
        RustPlayerState.fromJson(json('Intro')).hashCode,
        RustPlayerState.fromJson(json('Intro')).hashCode,
      );
      expect(
        RustPlayerState.fromJson(json('Intro')),
        isNot(RustPlayerState.fromJson(json('Opening'))),
      );
      expect(
        RustPlayerState.fromJson(json('Intro')),
        isNot(RustPlayerState.fromJson({'loaded': true})),
      );
    });
  });

  group('rustErrorNeedsFallback', () {
    const fatalAvd =
        'video decode at 0.000 s: hardware decode error: '
        'vaSyncSurface failed: internal decoding error (VAStatus 0x17)';
    const playing = RustPlayerState(loaded: true, decodedFrames: 120);

    test('an error before the first picture falls back at once', () {
      const s = RustPlayerState(loaded: true, error: fatalAvd);
      expect(
        rustErrorNeedsFallback(s, RustPlayerState.empty, firstFrame: false),
        isTrue,
      );
    });

    test('the engine stopping on an error falls back', () {
      const s = RustPlayerState(error: fatalAvd);
      const before = RustPlayerState(loaded: true, error: fatalAvd);
      expect(rustErrorNeedsFallback(s, before, firstFrame: false), isTrue);
      expect(rustErrorNeedsFallback(s, playing, firstFrame: true), isTrue);
    });

    test('an error already acted on is not repeated', () {
      const s = RustPlayerState(loaded: true, error: fatalAvd);
      expect(rustErrorNeedsFallback(s, s, firstFrame: false), isFalse);
      const stopped = RustPlayerState(error: fatalAvd);
      expect(
        rustErrorNeedsFallback(stopped, stopped, firstFrame: false),
        isFalse,
      );
    });

    test('a decode error during working playback keeps playing', () {
      const s = RustPlayerState(
        loaded: true,
        decodedFrames: 121,
        error: 'video decode at 4.800 s: hardware decode error: corrupt slice',
      );
      expect(rustErrorNeedsFallback(s, playing, firstFrame: true), isFalse);
      // Pictures decoded but not shown yet: the first-frame timer still guards it.
      expect(rustErrorNeedsFallback(s, playing, firstFrame: false), isFalse);
    });

    test('no error, no fallback', () {
      expect(
        rustErrorNeedsFallback(
          const RustPlayerState(loaded: true),
          RustPlayerState.empty,
          firstFrame: false,
        ),
        isFalse,
      );
      expect(
        rustErrorNeedsFallback(
          RustPlayerState.empty,
          playing,
          firstFrame: true,
        ),
        isFalse,
      );
    });

    test('audio start/output errors do not fatally abort before first frame', () {
      const s = RustPlayerState(
        loaded: true,
        decodedFrames: 0,
        error:
            'no audio output: audio error: querying default output config: '
            'The requested device is no longer available.',
      );
      expect(
        rustErrorNeedsFallback(s, RustPlayerState.empty, firstFrame: false),
        isFalse,
      );
    });
  });

  group('buffering and audio state', () {
    test('parses buffering, buffered ahead and audio error', () {
      final s = RustPlayerState.fromJson({
        'loaded': true,
        'position_secs': 10.0,
        'duration_secs': 12.0,
        'buffering': true,
        'buffered_ahead_secs': 4.25,
        'audio_error': 'audio codec truehd is not supported',
      });
      expect(s.buffering, isTrue);
      expect(s.bufferedAheadSecs, 4.25);
      expect(s.audioError, 'audio codec truehd is not supported');
      // Position + ahead, within the duration.
      expect(s.bufferedUntil, const Duration(seconds: 12));
      final short = RustPlayerState.fromJson({
        'position_secs': 10.0,
        'duration_secs': 100.0,
        'buffered_ahead_secs': 4.5,
      });
      expect(short.bufferedUntil, const Duration(milliseconds: 14500));
    });

    test('missing or odd values keep safe defaults', () {
      final s = RustPlayerState.fromJson({
        'loaded': true,
        'buffered_ahead_secs': -3,
        'audio_error': '',
      });
      expect(s.buffering, isFalse);
      expect(s.bufferedAheadSecs, 0);
      expect(s.audioError, isNull);
      expect(RustPlayerState.fromJson({'audio_error': 7}).audioError, isNull);
      expect(
        RustPlayerState.fromJson({'buffered_ahead_secs': 'NaN'})
            .bufferedAheadSecs,
        0,
      );
    });

    test('take part in equality and hashCode', () {
      Map<String, dynamic> json() => {
        'loaded': true,
        'buffering': true,
        'buffered_ahead_secs': 2.0,
        'audio_error': 'no audio output device',
      };
      expect(
        RustPlayerState.fromJson(json()),
        RustPlayerState.fromJson(json()),
      );
      expect(
        RustPlayerState.fromJson(json()).hashCode,
        RustPlayerState.fromJson(json()).hashCode,
      );
      for (final change in <String, Object?>{
        'buffering': false,
        'buffered_ahead_secs': 2.5,
        'audio_error': null,
      }.entries) {
        expect(
          RustPlayerState.fromJson(json()),
          isNot(
            RustPlayerState.fromJson({...json(), change.key: change.value}),
          ),
          reason: change.key,
        );
      }
    });
  });

  group('rustErrorIsHwDecodeCrash', () {
    test('VA-API decoder crashes during playback', () {
      for (final reason in [
        'hardware decode error: vaSyncSurface failed: internal decoding error (VAStatus 0x17)',
        'vaSyncSurface failed',
        'VAStatus 0x17',
        'internal decoding error',
        'hardware decode error: decoder session lost',
        'VA-API decode error on frame 12',
        'VAAPI decoding failed',
      ]) {
        expect(rustErrorIsHwDecodeCrash(reason), isTrue, reason: reason);
      }
    });

    test('codec, container, network and probe errors are not crashes', () {
      for (final reason in [
        null,
        '',
        'unsupported codec: av1',
        'unsupported codec: Dolby Vision profile 5',
        'hardware decode error: unsupported profile',
        'no VA-API decoder',
        'network: connection reset',
        'demux: unexpected end of stream',
        'HTTP 403',
        'no picture in time',
        'audio: unsupported codec truehd',
      ]) {
        expect(rustErrorIsHwDecodeCrash(reason), isFalse, reason: reason);
      }
    });
  });

  group('rustStreamDropped', () {
    test('no error is no drop', () {
      expect(rustStreamDropped(const RustPlayerState(loaded: true)), isFalse);
    });

    test('the engine stopping on an error is a drop', () {
      expect(
        rustStreamDropped(const RustPlayerState(error: 'something broke')),
        isTrue,
      );
    });

    test('network, HTTP and demux errors during playback are drops', () {
      for (final error in const [
        'Network error: connection reset',
        'HTTP 403 from server',
        'demux: truncated packet',
        'read timed out',
        'Connection refused',
      ]) {
        expect(
          rustStreamDropped(RustPlayerState(loaded: true, error: error)),
          isTrue,
          reason: error,
        );
      }
    });

    test('decoder errors during playback are not drops', () {
      expect(
        rustStreamDropped(
          const RustPlayerState(
            loaded: true,
            error: 'hardware decode error: corrupt slice',
          ),
        ),
        isFalse,
      );
    });

    test('audio that could not start is never blamed on the stream', () {
      expect(
        rustStreamDropped(
          const RustPlayerState(error: 'audio: no output device available'),
        ),
        isFalse,
      );
      expect(
        rustStreamDropped(
          const RustPlayerState(
            loaded: true,
            error: 'audio codec dts is not supported (connection kept)',
          ),
        ),
        isFalse,
      );
    });
  });

  group('audio errors', () {
    test('rustAudioStartError recognises audio start failures', () {
      expect(rustAudioStartError('Unsupported audio codec truehd'), isTrue);
      expect(rustAudioStartError('No audio output device'), isTrue);
      expect(rustAudioStartError('audio decoder failed to open'), isTrue);
      expect(rustAudioStartError('HTTP 500'), isFalse);
      expect(rustAudioStartError('video decoder failed'), isFalse);
    });

    test('an unsupported codec hands the source to libmpv once', () {
      const s = RustPlayerState(
        loaded: true,
        audioError: 'audio codec truehd is not supported',
      );
      expect(rustAudioNeedsFallback(s, RustPlayerState.empty), isTrue);
      expect(rustAudioNeedsFallback(s, s), isFalse);
    });

    test('a missing output device only warns', () {
      const s = RustPlayerState(
        loaded: true,
        audioError: 'no audio output device (unsupported config)',
      );
      expect(rustAudioNeedsFallback(s, RustPlayerState.empty), isFalse);
      expect(
        rustAudioNeedsFallback(
          const RustPlayerState(loaded: true),
          RustPlayerState.empty,
        ),
        isFalse,
      );
    });
  });

  group('rustCanPlayWithSettings', () {
    test('auto decodes in hardware with zero-copy', () {
      final r = rustCanPlayWithSettings(
        hwdecMode: 'auto',
        audioPassthrough: false,
      );
      expect(r.tryRust, isTrue);
      expect(r.preferHwdec, isTrue);
      expect(r.preferDmaBuf, isTrue);
      expect(r.skipReason, isNull);
    });

    test('an unknown mode routes like auto', () {
      final r = rustCanPlayWithSettings(
        hwdecMode: 'vaapi',
        audioPassthrough: false,
      );
      expect(r.tryRust, isTrue);
      expect(r.preferHwdec, isTrue);
      expect(r.preferDmaBuf, isTrue);
    });

    test('copy decodes in hardware without DMA-BUF', () {
      final r = rustCanPlayWithSettings(
        hwdecMode: 'copy',
        audioPassthrough: false,
      );
      expect(r.tryRust, isTrue);
      expect(r.preferHwdec, isTrue);
      expect(r.preferDmaBuf, isFalse);
      expect(r.skipReason, isNull);
    });

    test('off uses the engine\'s software decoders', () {
      final r = rustCanPlayWithSettings(
        hwdecMode: 'no',
        audioPassthrough: false,
      );
      expect(r.tryRust, isTrue);
      expect(r.preferHwdec, isFalse);
      expect(r.preferDmaBuf, isFalse);
      expect(r.skipReason, isNull);
    });

    test('audio passthrough does not change the route', () {
      for (final mode in const ['auto', 'copy', 'no']) {
        final r = rustCanPlayWithSettings(
          hwdecMode: mode,
          audioPassthrough: true,
        );
        final plain = rustCanPlayWithSettings(
          hwdecMode: mode,
          audioPassthrough: false,
        );
        expect(r.tryRust, isTrue, reason: mode);
        expect(r, plain, reason: mode);
      }
    });

    test('open forwards audioUrl and preferHwdec', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(backend: backend);
      await controller.open(url: 'https://example.invalid/v');
      expect(backend.openedAudioUrl, isNull);
      expect(backend.openedPreferHwdec, isTrue);
      await controller.open(
        url: 'https://example.invalid/v',
        audioUrl: 'https://example.invalid/a',
        preferHwdec: false,
      );
      expect(backend.openedAudioUrl, 'https://example.invalid/a');
      expect(backend.openedPreferHwdec, isFalse);
      // An empty audio URL means no separate audio stream.
      await controller.open(url: 'https://example.invalid/v', audioUrl: '');
      expect(backend.openedAudioUrl, isNull);
      await controller.close();
      controller.dispose();
    });

    test('open forwards preferDmaBuf', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(backend: backend);
      await controller.open(url: 'https://example.invalid/v');
      expect(backend.openedPreferDmaBuf, isTrue);
      await controller.open(
        url: 'https://example.invalid/v',
        preferDmaBuf: false,
      );
      expect(backend.openedPreferDmaBuf, isFalse);
      await controller.close();
      controller.dispose();
    });
  });

  group('probeOnce', () {
    setUp(RustPlayerController.resetProbeCache);
    tearDown(RustPlayerController.resetProbeCache);

    test('asks the bridge once and caches the answer', () async {
      final backend = FakeBackend();
      final a = RustPlayerController(backend: backend);
      final b = RustPlayerController(backend: backend);
      final first = await a.probeOnce();
      final second = await a.probeOnce();
      final third = await b.probeOnce();
      expect(first.supported, isTrue);
      expect(second.supported, isTrue);
      expect(third.supported, isTrue);
      expect(backend.probes, 1);
      a.dispose();
      b.dispose();
    });

    test('concurrent callers share one probe', () async {
      final backend = FakeBackend();
      final c = RustPlayerController(backend: backend);
      await Future.wait([c.probeOnce(), c.probeOnce(), c.probeOnce()]);
      expect(backend.probes, 1);
      c.dispose();
    });

    test('no VA-API: unsupported with a redacted reason, cached', () async {
      final backend = FakeBackend()
        ..probeResponse = {
          'supported': false,
          'vaapi_error': 'vaInitialize failed for https://x.invalid/?k=SECRET',
        };
      final c = RustPlayerController(backend: backend);
      final r = await c.probeOnce();
      expect(r.supported, isFalse);
      expect(r.reason, isNot(contains('SECRET')));
      expect(r.reason, contains('vaInitialize failed'));
      await c.probeOnce();
      expect(backend.probes, 1);
      // The probe never attaches or opens anything.
      expect(backend.calls, ['probe']);
      c.dispose();
    });

    test('a failing probe counts as unsupported', () async {
      final backend = FakeBackend()..probeError = StateError('no bridge');
      final c = RustPlayerController(backend: backend);
      final r = await c.probeOnce();
      expect(r.supported, isFalse);
      expect(r.reason, contains('probe failed'));
      c.dispose();
    });

    test('resetProbeCache asks again', () async {
      final backend = FakeBackend();
      final c = RustPlayerController(backend: backend);
      await c.probeOnce();
      RustPlayerController.resetProbeCache();
      await c.probeOnce();
      expect(backend.probes, 2);
      c.dispose();
    });
  });

  group('loadSubtitle and stepFrame', () {
    Future<(FakeBackend, RustPlayerController)> opened() async {
      final backend = FakeBackend();
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      final r = await controller.open(url: 'https://example.invalid/v');
      expect(r.active, isTrue);
      return (backend, controller);
    }

    test('success returns null and sends the path and headers', () async {
      final (backend, controller) = await opened();
      final error = await controller.loadSubtitle(
        'https://example.invalid/s.srt',
        headers: {'Authorization': 'Bearer t'},
      );
      expect(error, isNull);
      final (cmd, extra) = backend.commands.last;
      expect(cmd, 'load_subtitle');
      expect(extra!['path'], 'https://example.invalid/s.srt');
      expect(extra['headers'], [
        ['Authorization', 'Bearer t'],
      ]);
      await controller.close();
      controller.dispose();
    });

    test('no headers sends none', () async {
      final (backend, controller) = await opened();
      expect(await controller.loadSubtitle('/tmp/a.srt'), isNull);
      expect(backend.commands.last.$2!.containsKey('headers'), isFalse);
      await controller.close();
      controller.dispose();
    });

    test('a bridge error is returned, not swallowed', () async {
      final (backend, controller) = await opened();
      backend.commandError = Exception(
        'Could not download https://example.invalid/s.srt?token=SECRET',
      );
      final error = await controller.loadSubtitle(
        'https://example.invalid/s.srt?token=SECRET',
      );
      expect(error, isNotNull);
      expect(error, contains('Could not download'));
      expect(error, isNot(contains('SECRET')));
      await controller.close();
      controller.dispose();
    });

    test('an ok:false answer is a failure', () async {
      final (backend, controller) = await opened();
      backend.commandResponse = {'ok': false, 'error': 'bad subtitle file'};
      expect(await controller.loadSubtitle('/tmp/a.srt'), 'bad subtitle file');
      await controller.close();
      controller.dispose();
    });

    test('without a session it fails without calling the bridge', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(backend: backend);
      expect(await controller.loadSubtitle('/tmp/a.srt'), isNotNull);
      expect(backend.commands, isEmpty);
      controller.dispose();
    });

    test('other commands stay fire-and-forget on errors', () async {
      final (backend, controller) = await opened();
      backend.commandError = Exception('engine busy');
      await controller.play();
      await controller.stepFrame();
      expect(
        backend.commands.map((c) => c.$1),
        containsAll(['play', 'step_frame']),
      );
      await controller.close();
      controller.dispose();
    });

    test('stepFrame sends step_frame', () async {
      final (backend, controller) = await opened();
      await controller.stepFrame();
      expect(backend.commands.last.$1, 'step_frame');
      expect(backend.commands.last.$2, isNull);
      await controller.close();
      controller.dispose();
    });
  });

  group('NativeVideo.setRustColor', () {
    TestWidgetsFlutterBinding.ensureInitialized();
    const channel = MethodChannel('veylo/video');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    tearDown(() => messenger.setMockMethodCallHandler(channel, null));

    test('reports native HDR from the runner', () async {
      Object? args;
      messenger.setMockMethodCallHandler(channel, (call) async {
        expect(call.method, 'setRustColor');
        args = call.arguments;
        return {'hdrActive': true, 'transfer': 'pq'};
      });
      final res = await NativeVideo.setRustColor(hdr: true, transfer: 'pq');
      expect(res.hdrActive, isTrue);
      expect(res.p3Active, isFalse);
      expect(res.wideGamut, isTrue);
      expect(res.transfer, 'pq');
      expect(args, {'hdr': true, 'transfer': 'pq', 'gamut': 'auto'});
    });

    test('reports a Display P3 surface for SDR', () async {
      Object? args;
      messenger.setMockMethodCallHandler(channel, (call) async {
        args = call.arguments;
        return {
          'hdrActive': false,
          'p3Active': true,
          'wideGamut': true,
          'transfer': 'srgb',
        };
      });
      final res = await NativeVideo.setRustColor(
        hdr: false,
        transfer: 'sdr',
        gamut: 'p3',
      );
      expect(
        res,
        const RustColorResult(
          hdrActive: false,
          p3Active: true,
          wideGamut: true,
          transfer: 'srgb',
        ),
      );
      expect(args, {'hdr': false, 'transfer': 'sdr', 'gamut': 'p3'});
    });

    test('SDR is sent as sdr and never HDR-active', () async {
      Object? args;
      messenger.setMockMethodCallHandler(channel, (call) async {
        args = call.arguments;
        return {'hdrActive': true, 'transfer': 'sdr'};
      });
      expect(
        await NativeVideo.setRustColor(
          hdr: false,
          transfer: 'pq',
          gamut: 'bt709',
        ),
        RustColorResult.none,
      );
      expect(args, {'hdr': false, 'transfer': 'sdr', 'gamut': 'bt709'});
    });

    test('old runners answering a bool still report HDR', () async {
      messenger.setMockMethodCallHandler(channel, (call) async => true);
      final res = await NativeVideo.setRustColor(hdr: true, transfer: 'hlg');
      expect(res.hdrActive, isTrue);
      expect(res.p3Active, isFalse);
      expect(res.transfer, 'hlg');
    });

    test('unsupported runners read as plain SDR', () async {
      const none = RustColorResult(
        hdrActive: false,
        p3Active: false,
        wideGamut: false,
        transfer: 'bt.1886',
      );
      expect(RustColorResult.none, none);
      expect(RustColorResult.none.hashCode, none.hashCode);
      messenger.setMockMethodCallHandler(channel, null);
      expect(await NativeVideo.setRustColor(hdr: true, transfer: 'hlg'), none);
      messenger.setMockMethodCallHandler(channel, (call) async {
        throw PlatformException(code: 'nope');
      });
      expect(await NativeVideo.setRustColor(hdr: true, transfer: 'hlg'), none);
    });
  });

  group('NativeVideo.fitModeToInt', () {
    test('maps BoxFit to the runner modes', () {
      expect(NativeVideo.fitModeToInt(BoxFit.contain), 0);
      expect(NativeVideo.fitModeToInt(BoxFit.cover), 1);
      expect(NativeVideo.fitModeToInt(BoxFit.fill), 2);
      expect(NativeVideo.fitModeToInt(BoxFit.fitWidth), 0);
      expect(NativeVideo.fitModeToInt(BoxFit.none), 0);
    });
  });

  group('redactReason', () {
    test('drops URLs and keeps the reason', () {
      expect(
        redactReason('cannot open https://host.example/a/b?token=secret'),
        'cannot open <url>',
      );
      expect(redactReason(null), 'unavailable');
      expect(redactReason('  '), 'unavailable');
      expect(redactReason('x' * 300).length, lessThanOrEqualTo(161));
    });
  });

  group('RustPlayerController fallback', () {
    test('no render hooks: libmpv plays, nothing attached', () async {
      final backend = FakeBackend(hooks: null);
      final controller = RustPlayerController(backend: backend);
      final result = await controller.open(url: 'https://example.invalid/v');
      expect(result.active, isFalse);
      expect(result.fallbackReason, 'render hooks unavailable');
      expect(backend.calls, ['hooks']);
      expect(controller.active, isFalse);
      controller.dispose();
    });

    test('no Wayland subsurface: falls back with the runner reason', () async {
      final backend = FakeBackend(
        attachResult: const NativeAttach(error: 'X11 session'),
      );
      final controller = RustPlayerController(backend: backend);
      final result = await controller.open(url: 'https://example.invalid/v');
      expect(result.active, isFalse);
      expect(result.fallbackReason, 'X11 session');
      expect(backend.calls, ['hooks', 'attach']);
      controller.dispose();
    });

    test('engine refuses the source: detaches and passes the reason', () async {
      final backend = FakeBackend(
        openResponse: {
          'opened': false,
          'fallback': true,
          'kind': 'unsupported',
          'reason': 'unsupported codec: av1',
        },
      );
      final controller = RustPlayerController(backend: backend);
      final result = await controller.open(
        url: 'https://example.invalid/v',
        hdrOutput: false,
      );
      expect(result.active, isFalse);
      expect(result.fallbackReason, 'unsupported codec: av1');
      expect(backend.attachedHdr, isFalse);
      expect(backend.calls, ['hooks', 'attach', 'open', 'detach']);
      expect(controller.active, isFalse);
      controller.dispose();
    });

    test('a bridge error falls back without leaking the URL', () async {
      final backend = FakeBackend()
        ..openError = Exception('failed https://host.example/x?key=1');
      final controller = RustPlayerController(backend: backend);
      final result = await controller.open(url: 'https://host.example/x?key=1');
      expect(result.active, isFalse);
      expect(result.fallbackReason, isNot(contains('host.example')));
      expect(backend.calls.last, 'detach');
      controller.dispose();
    });

    test('opens, polls, sends commands and closes cleanly', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(milliseconds: 5),
      );
      final result = await controller.open(
        url: 'https://example.invalid/v',
        headers: {'User-Agent': 'Veylo'},
        startSecs: 42,
      );
      expect(result.active, isTrue);
      expect(result.fallbackReason, isNull);
      expect(controller.active, isTrue);
      expect(backend.openedHeaders, {'User-Agent': 'Veylo'});
      expect(backend.openedStart, 42);

      await Future<void>.delayed(const Duration(milliseconds: 30));
      expect(backend.calls, contains('state'));
      expect(
        controller.state.value.position,
        const Duration(milliseconds: 12500),
      );

      await controller.pause();
      expect(controller.state.value.paused, isTrue);
      await controller.seekTo(const Duration(seconds: 90));
      await controller.seekBy(const Duration(seconds: -10));
      await controller.setSpeed(9);
      await controller.setVolume(130);
      await controller.setMuted(true);
      await controller.selectAudio(2);
      await controller.selectSubtitle(null);
      await controller.setSubtitleEnabled(false);
      await controller.setSubtitleDelay(0.3);
      await controller.loadExternalSubtitle('/tmp/sub.srt');
      expect(await controller.setFit(BoxFit.cover), isTrue);
      expect(backend.commands.map((c) => '${c.$1} ${c.$2}'), [
        'pause null',
        'seek {secs: 90.0}',
        'seek_by {delta: -10.0}',
        'speed {speed: 4.0}',
        'volume {volume: 1.3}',
        'muted {muted: true}',
        'select_audio {id: 2}',
        'select_subtitle {id: null}',
        'subtitle_enabled {enabled: false}',
        'subtitle_delay {secs: 0.3}',
        'load_subtitle {path: /tmp/sub.srt}',
      ]);
      expect(backend.calls, contains('fit:1'));

      await controller.close();
      expect(controller.active, isFalse);
      expect(backend.calls.reversed.take(2).toList(), ['detach', 'close']);
      expect(controller.state.value, RustPlayerState.empty);

      // Polling stopped and commands are ignored once closed.
      final polls = backend.calls.where((c) => c == 'state').length;
      await Future<void>.delayed(const Duration(milliseconds: 30));
      expect(backend.calls.where((c) => c == 'state').length, polls);
      await controller.play();
      expect(backend.commands.length, 11);
      controller.dispose();
    });

    test('a vanished session reads as an error', () async {
      final backend = FakeBackend(
        stateResponse: {'active': false, 'state': null},
      );
      final controller = RustPlayerController(backend: backend);
      await controller.open(url: 'https://example.invalid/v');
      await controller.refresh();
      expect(controller.state.value.error, isNotNull);
      expect(controller.state.value.loaded, isFalse);
      await controller.close();
      controller.dispose();
    });

    test('opening again closes the previous session first', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(backend: backend);
      await controller.open(url: 'https://example.invalid/a');
      backend.calls.clear();
      await controller.open(url: 'https://example.invalid/b');
      expect(backend.calls.take(2), ['close', 'detach']);
      await controller.close();
      controller.dispose();
    });
  });

  group('RustPlayerState new fields', () {
    test('reads styled subtitles, bitmap id, audio, fps and HTTP stats', () {
      final state = RustPlayerState.fromJson({
        'loaded': true,
        'subtitle_styled': {
          'align': 'top',
          'spans': [
            {'text': 'Hi ', 'bold': true},
            {'text': 'there', 'italic': true, 'color_rgba': 0xFF000080},
            {'text': '!', 'underline': true, 'color_rgba': null},
          ],
        },
        'subtitle_bitmap_id': 7,
        'audio_delay_secs': -0.25,
        'audio_dsp': {
          'dialogue_boost_db': 6.0,
          'night_mode': true,
          'spatial_audio': false,
        },
        'audio_sync_offset_ms': 0.4,
        'fps': 23.976,
        'http_stats': {
          'ram_cached_bytes': 10,
          'ram_capacity_bytes': 20,
          'prefetch_ahead_bytes': 30,
          'disk_cached_bytes': 40,
          'disk_capacity_bytes': 50,
          'disk_hits': 6,
          'total_downloaded_bytes': 70,
          'throughput_bps': 80,
          'http_requests': 9,
        },
      });
      final styled = state.subtitleStyled!;
      expect(styled.align, RustSubtitleAlign.top);
      expect(styled.spans.map((s) => s.text), ['Hi ', 'there', '!']);
      expect(styled.plainText, 'Hi there!');
      expect(styled.spans[0].bold, isTrue);
      expect(styled.spans[1].italic, isTrue);
      expect(styled.spans[1].colorRgba, 0xFF000080);
      expect(
        styled.spans[1].flutterColor,
        const Color.fromARGB(0x80, 0xFF, 0x00, 0x00),
      );
      expect(styled.spans[2].underline, isTrue);
      expect(styled.spans[2].flutterColor, isNull);
      expect(state.subtitleBitmapId, 7);
      expect(state.audioDelaySecs, -0.25);
      expect(
        state.audioDsp,
        const RustAudioDsp(dialogueBoostDb: 6, nightMode: true),
      );
      expect(state.audioSyncOffsetMs, 0.4);
      expect(state.fps, closeTo(23.976, 1e-9));
      expect(
        state.httpStats,
        const RustHttpStats(
          ramCachedBytes: 10,
          ramCapacityBytes: 20,
          prefetchAheadBytes: 30,
          diskCachedBytes: 40,
          diskCapacityBytes: 50,
          diskHits: 6,
          totalDownloadedBytes: 70,
          throughputBps: 80,
          httpRequests: 9,
        ),
      );
    });

    test('missing fields keep safe defaults', () {
      final state = RustPlayerState.fromJson({'loaded': true});
      expect(state.subtitleStyled, isNull);
      expect(state.subtitleBitmapId, 0);
      expect(state.audioDelaySecs, 0);
      expect(state.audioDsp, const RustAudioDsp());
      expect(state.audioSyncOffsetMs, 0);
      expect(state.fps, 0);
      expect(state.httpStats, isNull);
    });

    test('new fields take part in equality', () {
      final a = RustPlayerState.fromJson({'loaded': true, 'fps': 24});
      final b = RustPlayerState.fromJson({'loaded': true, 'fps': 24});
      final c = RustPlayerState.fromJson({'loaded': true, 'fps': 25});
      expect(a, b);
      expect(a.hashCode, b.hashCode);
      expect(a, isNot(c));
    });

    test('bitmap decodes base64 RGBA and rejects mismatched sizes', () {
      final pixels = Uint8List.fromList(List.filled(2 * 3 * 4, 9));
      final bitmap = RustSubtitleBitmap.fromJson({
        'id': 3,
        'width': 2,
        'height': 3,
        'x': 100,
        'y': 900,
        'video_width': 1920,
        'video_height': 1080,
        'rgba_base64': base64Encode(pixels),
      })!;
      expect(bitmap.id, 3);
      expect((bitmap.x, bitmap.y), (100, 900));
      expect((bitmap.videoWidth, bitmap.videoHeight), (1920, 1080));
      expect(bitmap.rgba, pixels);
      expect(
        RustSubtitleBitmap.fromJson({
          'id': 3,
          'width': 4,
          'height': 4,
          'rgba_base64': base64Encode(pixels),
        }),
        isNull,
      );
    });

    test('video settings serialise with the engine keys', () {
      expect(const RustVideoSettings().toJson(), {
        'brightness': 0.0,
        'contrast': 1.0,
        'saturation': 1.0,
        'gamma': 1.0,
        'sharpness': 0.0,
        'deband': 0.0,
        'hdr_target_nits': 203.0,
        'hdr_tone_map': 'spline',
        'output_gamut': 'bt709',
        'dynamic_peak': true,
        'contrast_recovery': 0.3,
        'perceptual_gamut': true,
        'high_quality_scaling': true,
        'zoom': 1.0,
        'pan_x': 0.0,
        'pan_y': 0.0,
        'aspect_override': null,
      });
      final tuned = const RustVideoSettings().copyWith(
        brightness: 0.1,
        hdrToneMap: RustHdrToneMapMode.hable,
      );
      expect(tuned.brightness, 0.1);
      expect(tuned.contrast, 1);
      expect(tuned.hdrToneMap, RustHdrToneMapMode.hable);
    });
  });

  group('RustPlayerController.subtitleCue', () {
    test('notifies only when the cue changes, empties on close', () async {
      Map<String, dynamic> poll(
        double pos,
        int frames, {
        String? text,
        Map<String, dynamic>? styled,
      }) => {
        'active': true,
        'state': {
          'loaded': true,
          'position_secs': pos,
          'decoded_frames': frames,
          'subtitle_text': ?text,
          'subtitle_styled': ?styled,
        },
      };
      Map<String, dynamic> styledJson(bool italic) => {
        'align': 'bottom',
        'spans': [
          {'text': 'Hello', 'italic': italic},
        ],
      };

      final backend = FakeBackend(stateResponse: poll(1, 10));
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      var stateHits = 0;
      var cueHits = 0;
      controller.state.addListener(() => stateHits++);
      controller.subtitleCue.addListener(() => cueHits++);

      await controller.open(url: 'https://example.invalid/v');
      await controller.refresh();
      expect(controller.subtitleCue.value, RustSubtitleCue.empty);
      expect(cueHits, 0);

      // Position and frame counts move; no cue: the state notifies, the cue does not.
      for (var i = 2; i < 6; i++) {
        backend.stateResponse = poll(i.toDouble(), i * 10);
        await controller.refresh();
      }
      expect(stateHits, greaterThan(3));
      expect(cueHits, 0);

      backend.stateResponse = poll(6, 60, text: 'Hello');
      await controller.refresh();
      expect(cueHits, 1);
      expect(controller.subtitleCue.value.text, 'Hello');

      // The same cue across several polls.
      for (var i = 7; i < 10; i++) {
        backend.stateResponse = poll(i.toDouble(), i * 10, text: 'Hello');
        await controller.refresh();
      }
      expect(cueHits, 1);

      backend.stateResponse = poll(
        10,
        100,
        text: 'Hello',
        styled: styledJson(false),
      );
      await controller.refresh();
      expect(cueHits, 2);
      expect(controller.subtitleCue.value.styled?.plainText, 'Hello');

      // An equal styled cue parsed afresh does not notify; a new span style does.
      backend.stateResponse = poll(
        11,
        110,
        text: 'Hello',
        styled: styledJson(false),
      );
      await controller.refresh();
      expect(cueHits, 2);
      backend.stateResponse = poll(
        12,
        120,
        text: 'Hello',
        styled: styledJson(true),
      );
      await controller.refresh();
      expect(cueHits, 3);

      backend.stateResponse = poll(13, 130, text: 'Bye');
      await controller.refresh();
      expect(cueHits, 4);
      expect(controller.subtitleCue.value.text, 'Bye');
      expect(controller.subtitleCue.value.styled, isNull);

      await controller.close();
      expect(cueHits, 5);
      expect(controller.subtitleCue.value, RustSubtitleCue.empty);
      controller.dispose();
    });
  });

  group('RustPlayerController extras', () {
    Map<String, dynamic> bitmapJson(int id) => {
      'id': id,
      'width': 1,
      'height': 1,
      'x': 0,
      'y': 0,
      'video_width': 1920,
      'video_height': 1080,
      'rgba_base64': base64Encode([1, 2, 3, 4]),
    };

    test('fetches a bitmap only when its id changes, clears it at 0', () async {
      final backend = FakeBackend(
        stateResponse: {
          'active': true,
          'state': {'loaded': true, 'subtitle_bitmap_id': 0},
        },
      );
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      await controller.open(url: 'https://example.invalid/v');
      await controller.refresh();
      expect(backend.bitmapFetches, 0);
      expect(controller.subtitleBitmap.value, isNull);

      backend
        ..bitmapResponse = bitmapJson(5)
        ..stateResponse = {
          'active': true,
          'state': {'loaded': true, 'subtitle_bitmap_id': 5},
        };
      await controller.refresh();
      await pumpEventQueue();
      expect(backend.bitmapFetches, 1);
      expect(controller.subtitleBitmap.value?.id, 5);

      await controller.refresh();
      await controller.refresh();
      await pumpEventQueue();
      expect(backend.bitmapFetches, 1);

      backend
        ..bitmapResponse = bitmapJson(6)
        ..stateResponse = {
          'active': true,
          'state': {'loaded': true, 'subtitle_bitmap_id': 6},
        };
      await controller.refresh();
      await pumpEventQueue();
      expect(backend.bitmapFetches, 2);
      expect(controller.subtitleBitmap.value?.id, 6);

      backend.stateResponse = {
        'active': true,
        'state': {'loaded': true, 'subtitle_bitmap_id': 0},
      };
      await controller.refresh();
      expect(controller.subtitleBitmap.value, isNull);
      expect(backend.bitmapFetches, 2);

      await controller.close();
      expect(controller.subtitleBitmap.value, isNull);
      controller.dispose();
    });

    test('a bitmap fetched after its cue ended is dropped', () async {
      final gate = Completer<void>();
      final backend =
          FakeBackend(
              stateResponse: {
                'active': true,
                'state': {'loaded': true, 'subtitle_bitmap_id': 9},
              },
            )
            ..bitmapResponse = bitmapJson(9)
            ..bitmapGate = gate;
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      await controller.open(url: 'https://example.invalid/v');
      await controller.refresh();
      expect(backend.bitmapFetches, 1);

      // The cue ends while the fetch is still in flight.
      backend.stateResponse = {
        'active': true,
        'state': {'loaded': true, 'subtitle_bitmap_id': 0},
      };
      await controller.refresh();
      gate.complete();
      await pumpEventQueue();
      expect(controller.subtitleBitmap.value, isNull);

      await controller.close();
      controller.dispose();
    });

    test('open passes the disk cache and connection count', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(backend: backend);
      await controller.open(
        url: 'https://example.invalid/v',
        diskCacheBytes: 512 * 1024 * 1024,
        parallelConnections: 4,
      );
      expect(backend.openedDiskCache, 512 * 1024 * 1024);
      expect(backend.openedConnections, 4);
      await controller.close();
      controller.dispose();
    });

    test('audio and picture commands send the expected payloads', () async {
      final backend = FakeBackend();
      final controller = RustPlayerController(
        backend: backend,
        pollInterval: const Duration(hours: 1),
      );
      await controller.open(url: 'https://example.invalid/v');
      await controller.setAudioDelay(-0.2);
      await controller.setAudioDsp(
        const RustAudioDsp(dialogueBoostDb: 6, spatialAudio: true),
      );
      await controller.setVideoSettings(
        const RustVideoSettings(
          brightness: 0.05,
          hdrTargetNits: 400,
          hdrToneMap: RustHdrToneMapMode.reinhard,
        ),
      );
      expect(backend.commands.map((c) => [c.$1, c.$2]), [
        [
          'audio_delay',
          {'secs': -0.2},
        ],
        [
          'audio_dsp',
          {
            'dialogue_boost_db': 6.0,
            'night_mode': false,
            'spatial_audio': true,
          },
        ],
        [
          'video_settings',
          {
            'brightness': 0.05,
            'contrast': 1.0,
            'saturation': 1.0,
            'gamma': 1.0,
            'sharpness': 0.0,
            'deband': 0.0,
            'hdr_target_nits': 400.0,
            'hdr_tone_map': 'reinhard',
            'output_gamut': 'bt709',
            'dynamic_peak': true,
            'contrast_recovery': 0.3,
            'perceptual_gamut': true,
            'high_quality_scaling': true,
            'zoom': 1.0,
            'pan_x': 0.0,
            'pan_y': 0.0,
            'aspect_override': null,
          },
        ],
      ]);
      await controller.close();
      controller.dispose();
    });

    test('prewarm forwards the request and swallows errors', () async {
      final backend = FakeBackend()..prewarmError = StateError('offline');
      final controller = RustPlayerController(backend: backend);
      await controller.prewarmNext(
        'https://example.invalid/next',
        headers: {'Referer': 'x'},
      );
      expect(backend.prewarms.map((p) => [p.$1, p.$2, p.$3]), [
        [
          'https://example.invalid/next',
          {'Referer': 'x'},
          4 * 1024 * 1024,
        ],
      ]);
      controller.dispose();
    });
  });

  group('subtitle regions', () {
    Map<String, dynamic> region(String align, String text) => {
      'align': align,
      'spans': [
        {'text': text},
      ],
    };

    test('parse every region, default to none', () {
      expect(RustPlayerState.fromJson(const {}).subtitleRegions, isEmpty);
      expect(
        RustPlayerState.fromJson(const {'subtitle_regions': null})
            .subtitleRegions,
        isEmpty,
      );
      final state = RustPlayerState.fromJson({
        'subtitle_regions': [
          region('top', 'SIGN'),
          'junk',
          region('bottom', 'Hello there'),
        ],
      });
      expect(state.subtitleRegions.map((r) => r.align), [
        RustSubtitleAlign.top,
        RustSubtitleAlign.bottom,
      ]);
      expect(state.subtitleRegions.map((r) => r.plainText), [
        'SIGN',
        'Hello there',
      ]);
    });

    test('regions take part in equality', () {
      RustPlayerState parse(List<Map<String, dynamic>> regions) =>
          RustPlayerState.fromJson({'subtitle_regions': regions});
      final a = parse([region('top', 'A'), region('bottom', 'B')]);
      final b = parse([region('top', 'A'), region('bottom', 'B')]);
      final c = parse([region('top', 'A'), region('bottom', 'C')]);
      expect(a, b);
      expect(a.hashCode, b.hashCode);
      expect(a, isNot(c));
      expect(a, isNot(RustPlayerState.empty));

      const cue = RustSubtitleCue(
        regions: [
          RustStyledSubtitle(spans: [RustSubtitleSpan(text: 'x')]),
        ],
      );
      expect(
        cue,
        const RustSubtitleCue(
          regions: [
            RustStyledSubtitle(spans: [RustSubtitleSpan(text: 'x')]),
          ],
        ),
      );
      expect(cue, isNot(RustSubtitleCue.empty));
    });

    test(
      'the cue notifier carries the regions and notifies on change',
      () async {
        Map<String, dynamic> poll(double pos, List<Map<String, dynamic>> r) => {
          'active': true,
          'state': {
            'loaded': true,
            'position_secs': pos,
            'subtitle_regions': r,
          },
        };
        final backend = FakeBackend(stateResponse: poll(1, const []));
        final controller = RustPlayerController(
          backend: backend,
          pollInterval: const Duration(hours: 1),
        );
        var cueHits = 0;
        controller.subtitleCue.addListener(() => cueHits++);
        await controller.open(url: 'https://example.invalid/v');
        await controller.refresh();
        expect(cueHits, 0);

        backend.stateResponse = poll(2, [
          region('top', 'SIGN'),
          region('bottom', 'Hi'),
        ]);
        await controller.refresh();
        expect(cueHits, 1);
        expect(controller.subtitleCue.value.regions.map((r) => r.plainText), [
          'SIGN',
          'Hi',
        ]);

        // The same regions parsed afresh do not notify.
        backend.stateResponse = poll(3, [
          region('top', 'SIGN'),
          region('bottom', 'Hi'),
        ]);
        await controller.refresh();
        expect(cueHits, 1);

        backend.stateResponse = poll(4, [region('bottom', 'Hi')]);
        await controller.refresh();
        expect(cueHits, 2);
        expect(controller.subtitleCue.value.regions, hasLength(1));

        await controller.close();
        expect(controller.subtitleCue.value, RustSubtitleCue.empty);
        controller.dispose();
      },
    );
  });

  group('RustVideoSettings picture controls', () {
    test('serialise scaling, zoom, pan and aspect', () {
      const tuned = RustVideoSettings(
        highQualityScaling: false,
        zoom: 1.25,
        panX: 0.1,
        panY: -0.2,
        aspectOverride: 16 / 9,
      );
      final json = tuned.toJson();
      expect(json['high_quality_scaling'], false);
      expect(json['zoom'], 1.25);
      expect(json['pan_x'], 0.1);
      expect(json['pan_y'], -0.2);
      expect(json['aspect_override'], 16 / 9);
    });

    test('equality and copyWith, including clearing the aspect', () {
      const base = RustVideoSettings();
      expect(base.highQualityScaling, isTrue);
      expect(base.zoom, 1.0);
      expect(base.aspectOverride, isNull);
      final wide = base.copyWith(aspectOverride: 2.39, zoom: 1.5, panX: 0.3);
      expect(wide, isNot(base));
      expect(wide.aspectOverride, 2.39);
      expect(
        wide,
        const RustVideoSettings(aspectOverride: 2.39, zoom: 1.5, panX: 0.3),
      );
      expect(
        wide.hashCode,
        const RustVideoSettings(
          aspectOverride: 2.39,
          zoom: 1.5,
          panX: 0.3,
        ).hashCode,
      );
      // Unrelated changes keep the aspect; clearing drops it.
      expect(wide.copyWith(panY: 0.1).aspectOverride, 2.39);
      final cleared = wide.copyWith(clearAspectOverride: true);
      expect(cleared.aspectOverride, isNull);
      expect(cleared.zoom, 1.5);
      expect(cleared.copyWith(zoom: 1, panX: 0), base);
      expect(base.copyWith(highQualityScaling: false), isNot(base));
      expect(base.copyWith(panY: 0.5), isNot(base));
    });

    test('HDR→SDR controls: defaults, JSON, copyWith and equality', () {
      const base = RustVideoSettings();
      expect(base.hdrToneMap, RustHdrToneMapMode.spline);
      expect(base.outputGamut, RustOutputGamut.bt709);
      expect(base.dynamicPeak, isTrue);
      expect(base.contrastRecovery, 0.3);
      expect(base.perceptualGamut, isTrue);

      final tuned = base.copyWith(
        outputGamut: RustOutputGamut.p3,
        dynamicPeak: false,
        contrastRecovery: 0.7,
        perceptualGamut: false,
        hdrToneMap: RustHdrToneMapMode.bt2390,
      );
      final json = tuned.toJson();
      expect(json['output_gamut'], 'p3');
      expect(json['dynamic_peak'], false);
      expect(json['contrast_recovery'], 0.7);
      expect(json['perceptual_gamut'], false);
      expect(json['hdr_tone_map'], 'bt2390');
      expect(
        tuned,
        const RustVideoSettings(
          outputGamut: RustOutputGamut.p3,
          dynamicPeak: false,
          contrastRecovery: 0.7,
          perceptualGamut: false,
          hdrToneMap: RustHdrToneMapMode.bt2390,
        ),
      );
      expect(
        tuned.hashCode,
        const RustVideoSettings(
          outputGamut: RustOutputGamut.p3,
          dynamicPeak: false,
          contrastRecovery: 0.7,
          perceptualGamut: false,
          hdrToneMap: RustHdrToneMapMode.bt2390,
        ).hashCode,
      );
      for (final changed in [
        base.copyWith(outputGamut: RustOutputGamut.p3),
        base.copyWith(dynamicPeak: false),
        base.copyWith(contrastRecovery: 0.0),
        base.copyWith(perceptualGamut: false),
        base.copyWith(hdrToneMap: RustHdrToneMapMode.hable),
      ]) {
        expect(changed, isNot(base));
      }
      // Unrelated changes keep the new fields.
      expect(tuned.copyWith(zoom: 1.2).outputGamut, RustOutputGamut.p3);
      expect(tuned.copyWith(zoom: 1.2).contrastRecovery, 0.7);
    });

    test('tone map and output gamut wire values', () {
      expect(RustHdrToneMapMode.spline.name, 'spline');
      expect(RustHdrToneMapMode.values.first, RustHdrToneMapMode.spline);
      expect(RustHdrToneMapMode.values.map((m) => m.name), [
        'spline',
        'bt2390',
        'hable',
        'reinhard',
        'passthrough',
      ]);
      expect(RustOutputGamut.bt709.wire, 'bt709');
      expect(RustOutputGamut.p3.wire, 'p3');
      expect(RustOutputGamut.parse('p3'), RustOutputGamut.p3);
      expect(RustOutputGamut.parse('Display-P3'), RustOutputGamut.p3);
      expect(RustOutputGamut.parse('bt709'), RustOutputGamut.bt709);
      expect(RustOutputGamut.parse(null), RustOutputGamut.bt709);
      expect(RustOutputGamut.parse('auto'), RustOutputGamut.bt709);
    });
  });

  group('RustPlayerState.detectedPeakNits', () {
    test('parses the live peak; absent or non-positive is null', () {
      expect(
        RustPlayerState.fromJson({'loaded': true, 'detected_peak_nits': 640.5})
            .detectedPeakNits,
        640.5,
      );
      expect(
        RustPlayerState.fromJson({'loaded': true}).detectedPeakNits,
        isNull,
      );
      expect(
        RustPlayerState.fromJson({'loaded': true, 'detected_peak_nits': 0})
            .detectedPeakNits,
        isNull,
      );
      expect(
        RustPlayerState.fromJson({'loaded': true, 'detected_peak_nits': -3})
            .detectedPeakNits,
        isNull,
      );
      expect(
        RustPlayerState.fromJson({'loaded': true, 'detected_peak_nits': 'nope'})
            .detectedPeakNits,
        isNull,
      );
    });

    test('takes part in equality and hashCode', () {
      const a = RustPlayerState(loaded: true, detectedPeakNits: 640);
      const b = RustPlayerState(loaded: true, detectedPeakNits: 640);
      const c = RustPlayerState(loaded: true, detectedPeakNits: 800);
      const none = RustPlayerState(loaded: true);
      expect(a, b);
      expect(a.hashCode, b.hashCode);
      expect(a, isNot(c));
      expect(a, isNot(none));
    });
  });

  group('NativeAttach texture path', () {
    test('a texture attach carries its id', () {
      const attach = NativeAttach(
        ok: true,
        path: NativeAttach.rustTexturePath,
        textureId: 7,
      );
      expect(NativeAttach.rustTexturePath, 'flutter-gl-texture-rust');
      expect(attach.isTexture, isTrue);
      expect(attach.textureId, 7);
      expect(
        const NativeAttach(ok: true, path: 'wayland-subsurface-rust').isTexture,
        isFalse,
      );
      expect(const NativeAttach(textureId: 7).isTexture, isFalse);
    });

    test('attachRust parses the runner answer', () async {
      const channel = MethodChannel('veylo/video');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final sizes = <Object?>[];
      Object? answer = {
        'ok': true,
        'path': 'flutter-gl-texture-rust',
        'textureId': 42,
      };
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'attachRust') return answer;
        if (call.method == 'setSize') {
          sizes.add(call.arguments);
          return true;
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));

      final attach = await NativeVideo.attachRust(0x1000, hdrOutput: false);
      expect(attach.ok, isTrue);
      expect(attach.path, NativeAttach.rustTexturePath);
      expect(attach.isTexture, isTrue);
      expect(attach.textureId, 42);
      expect(NativeVideo.textureId, 42);
      expect(await NativeVideo.setTextureSize(1920, 1080), isTrue);
      expect(sizes, [
        {'width': 1920, 'height': 1080},
      ]);

      answer = {'ok': true, 'path': 'wayland-subsurface-rust'};
      final wayland = await NativeVideo.attachRust(0x1000, hdrOutput: false);
      expect(wayland.isTexture, isFalse);
      expect(NativeVideo.textureId, isNull);
      expect(await NativeVideo.setTextureSize(1920, 1080), isFalse);

      answer = {'ok': false, 'error': 'no GL', 'textureId': 3};
      final failed = await NativeVideo.attachRust(0x1000, hdrOutput: false);
      expect(failed.textureId, isNull);
      expect(NativeVideo.textureId, isNull);
    });
  });

  group('widgets', () {
    testWidgets('SubtitleTextView draws styled spans at the top', (
      tester,
    ) async {
      await tester.pumpWidget(
        const Directionality(
          textDirection: TextDirection.ltr,
          child: SizedBox(
            width: 800,
            height: 450,
            child: SubtitleTextView(
              text: 'Bold italic',
              color: '#F2EFEA',
              scale: 1,
              position: 90,
              background: false,
              styled: RustStyledSubtitle(
                align: RustSubtitleAlign.top,
                spans: [
                  RustSubtitleSpan(text: 'Bold ', bold: true),
                  RustSubtitleSpan(
                    text: 'italic',
                    italic: true,
                    colorRgba: 0x00FF00FF,
                  ),
                ],
              ),
            ),
          ),
        ),
      );
      final rich = tester.widget<RichText>(find.byType(RichText));
      // Text.rich wraps our span in one carrying the inherited style.
      final root = (rich.text as TextSpan).children!.single as TextSpan;
      final children = root.children!.cast<TextSpan>();
      expect(children[0].text, 'Bold ');
      expect(children[0].style!.fontWeight, FontWeight.w700);
      expect(children[1].style!.fontStyle, FontStyle.italic);
      expect(children[1].style!.color, const Color(0xFF00FF00));
      expect(
        tester.widget<Align>(find.byType(Align)).alignment,
        Alignment.topCenter,
      );
      expect(tester.getTopLeft(find.byType(RichText)).dy, lessThan(100));
      expect(tester.takeException(), isNull);
    });

    testWidgets('SubtitleTextView without styling keeps plain bottom text', (
      tester,
    ) async {
      await tester.pumpWidget(
        const Directionality(
          textDirection: TextDirection.ltr,
          child: SizedBox(
            width: 800,
            height: 450,
            child: SubtitleTextView(
              text: 'Plain',
              color: '#FFFFFF',
              scale: 1,
              position: 90,
              background: true,
            ),
          ),
        ),
      );
      expect(find.text('Plain'), findsOneWidget);
      expect(
        tester.widget<Align>(find.byType(Align)).alignment,
        Alignment.bottomCenter,
      );
    });

    testWidgets(
      'SubtitleTextView draws a top sign and bottom dialogue at once',
      (tester) async {
        await tester.pumpWidget(
          const Directionality(
            textDirection: TextDirection.ltr,
            child: Center(
              child: SizedBox(
                width: 800,
                height: 450,
                child: SubtitleTextView(
                  text: 'ignored',
                  color: '#F2EFEA',
                  scale: 1,
                  position: 90,
                  background: false,
                  styled: RustStyledSubtitle(
                    spans: [RustSubtitleSpan(text: 'ignored')],
                  ),
                  regions: [
                    RustStyledSubtitle(
                      align: RustSubtitleAlign.top,
                      spans: [RustSubtitleSpan(text: 'SIGN', bold: true)],
                    ),
                    RustStyledSubtitle(
                      spans: [RustSubtitleSpan(text: 'Dialogue')],
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
        final sign = find.text('SIGN', findRichText: true);
        final dialogue = find.text('Dialogue', findRichText: true);
        expect(sign, findsOneWidget);
        expect(dialogue, findsOneWidget);
        expect(find.text('ignored', findRichText: true), findsNothing);
        // The 800x450 box is centred in the 800x600 test screen.
        final boxTop = tester.getTopLeft(find.byType(SubtitleTextView)).dy;
        final signTop = tester.getTopLeft(sign).dy - boxTop;
        final dialogueBottom = tester.getBottomLeft(dialogue).dy - boxTop;
        // Sign near the top (6% + 2 px box padding), dialogue at the 90% position.
        expect(signTop, closeTo(450 * 0.06 + 2, 1));
        expect(dialogueBottom, closeTo(450 - 45 - 2, 1));
        expect(signTop, lessThan(tester.getTopLeft(dialogue).dy - 200));
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets('SubtitleTextView stacks regions sharing a placement', (
      tester,
    ) async {
      await tester.pumpWidget(
        const Directionality(
          textDirection: TextDirection.ltr,
          child: SizedBox(
            width: 800,
            height: 450,
            child: SubtitleTextView(
              text: '',
              color: '#FFFFFF',
              scale: 1,
              position: 100,
              background: true,
              regions: [
                RustStyledSubtitle(spans: [RustSubtitleSpan(text: 'One')]),
                RustStyledSubtitle(spans: [RustSubtitleSpan(text: 'Two')]),
                RustStyledSubtitle(spans: [RustSubtitleSpan(text: '')]),
              ],
            ),
          ),
        ),
      );
      final one = find.text('One', findRichText: true);
      final two = find.text('Two', findRichText: true);
      expect(
        tester.getBottomLeft(one).dy,
        lessThanOrEqualTo(tester.getTopLeft(two).dy),
      );
      expect(tester.takeException(), isNull);
    });

    testWidgets('RustTextureView shows the texture and reports sizes once', (
      tester,
    ) async {
      final sizes = <(int, int)>[];
      Future<bool> record(int w, int h) async {
        sizes.add((w, h));
        return true;
      }

      Widget view(double width, double height) => MediaQuery(
        data: const MediaQueryData(devicePixelRatio: 2),
        child: Directionality(
          textDirection: TextDirection.ltr,
          child: Center(
            child: SizedBox(
              width: width,
              height: height,
              child: RustTextureView(textureId: 5, onResize: record),
            ),
          ),
        ),
      );

      await tester.pumpWidget(view(400, 225));
      final texture = tester.widget<Texture>(find.byType(Texture));
      expect(texture.textureId, 5);
      expect(texture.filterQuality, FilterQuality.low);
      expect(sizes, [(800, 450)]);

      // Rebuilds at the same size send nothing more.
      await tester.pumpWidget(view(400, 225));
      await tester.pump();
      expect(sizes, [(800, 450)]);

      await tester.pumpWidget(view(640, 360));
      expect(sizes, [(800, 450), (1280, 720)]);
    });

    testWidgets('RustStatsHud renders every section without overflow', (
      tester,
    ) async {
      final state = RustPlayerState.fromJson({
        'loaded': true,
        'codec': 'hevc',
        'hwdec': 'vaapi-hevc',
        'width': 3840,
        'height': 2160,
        'pixel_format': 'p010',
        'transfer': 'pq',
        'zero_copy_active': true,
        'decoded_frames': 1200,
        'dropped_frames': 2,
        'fps': 23.976,
        'audio_tracks': [
          {'id': 1, 'codec': 'eac3', 'channels': 6, 'sample_rate': 48000},
        ],
        'selected_audio_id': 1,
        'audio_sync_offset_ms': 0.4,
        'audio_dsp': {
          'dialogue_boost_db': 6,
          'night_mode': true,
          'spatial_audio': true,
        },
        'subtitle_bitmap_id': 4,
        'http_stats': {
          'ram_cached_bytes': 64 * 1024 * 1024,
          'ram_capacity_bytes': 256 * 1024 * 1024,
          'prefetch_ahead_bytes': 48 * 1024 * 1024,
          'disk_cached_bytes': 1024 * 1024 * 1024,
          'disk_capacity_bytes': 4096 * 1024 * 1024,
          'disk_hits': 12,
          'total_downloaded_bytes': 900 * 1024 * 1024,
          'throughput_bps': 12500000,
          'http_requests': 31,
        },
      });
      var closed = false;
      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: 320,
              child: RustStatsHud(state: state, onClose: () => closed = true),
            ),
          ),
        ),
      );
      expect(tester.takeException(), isNull);
      expect(
        find.text('Pure Rust (Zero-Copy DMA-BUF) · vaapi-hevc'),
        findsOneWidget,
      );
      expect(find.text('3840×2160 · HEVC · P010 · HDR (PQ)'), findsOneWidget);
      expect(find.text('E-AC-3 · 5.1 · 48 kHz'), findsOneWidget);
      expect(find.text('+0.4 ms'), findsOneWidget);
      expect(find.text('Dialogue +6dB'), findsOneWidget);
      expect(find.text('Night Mode'), findsOneWidget);
      expect(find.text('Spatial'), findsOneWidget);
      expect(find.text('100.0 Mbps'), findsOneWidget);
      expect(find.text('PGS bitmap (on screen)'), findsOneWidget);
      await tester.tap(find.text('✕'));
      expect(closed, isTrue);
    });
    testWidgets(
      'RustStatsHud shows buffering, buffered ahead and audio errors',
      (tester) async {
        final state = RustPlayerState.fromJson({
          'loaded': true,
          'codec': 'h264',
          'buffering': true,
          'buffered_ahead_secs': 4.2,
          'audio_error':
              'Unsupported audio codec at https://x.invalid/?k=SECRET',
        });
        await tester.pumpWidget(
          Directionality(
            textDirection: TextDirection.ltr,
            child: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(width: 320, child: RustStatsHud(state: state)),
            ),
          ),
        );
        expect(tester.takeException(), isNull);
        expect(find.text('Buffering'), findsOneWidget);
        expect(find.text('Buffering · buf 4.2s'), findsOneWidget);
        expect(find.textContaining('Unsupported audio codec'), findsOneWidget);
        expect(find.textContaining('SECRET'), findsNothing);
      },
    );

    testWidgets('RustStatsHud hides the buffer line and badge when idle', (
      tester,
    ) async {
      await tester.pumpWidget(
        const Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: 320,
              child: RustStatsHud(state: RustPlayerState(loaded: true)),
            ),
          ),
        ),
      );
      expect(find.text('Buffering'), findsNothing);
      expect(find.textContaining('buf '), findsNothing);
      expect(find.text('Problem'), findsNothing);
    });

    testWidgets('RustStatsHud shows the live detected HDR peak', (
      tester,
    ) async {
      final state = RustPlayerState.fromJson({
        'loaded': true,
        'codec': 'hevc',
        'width': 3840,
        'height': 2160,
        'pixel_format': 'p010',
        'transfer': 'pq',
        'detected_peak_nits': 640.4,
      });
      await tester.pumpWidget(
        Directionality(
          textDirection: TextDirection.ltr,
          child: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(width: 320, child: RustStatsHud(state: state)),
          ),
        ),
      );
      expect(tester.takeException(), isNull);
      expect(
        find.text('3840×2160 · HEVC · P010 · HDR (PQ) · peak 640 nit'),
        findsOneWidget,
      );
      // SDR never shows a peak, even if the engine sends one.
      expect(
        RustStatsHud.peakLabel(
          const RustPlayerState(loaded: true, detectedPeakNits: 300),
        ),
        isNull,
      );
      expect(
        RustStatsHud.videoLine(
          const RustPlayerState(transfer: RustTransfer.hlg),
        ),
        'HDR (HLG)',
      );
    });

    test('bufferLine formats', () {
      expect(RustStatsHud.bufferLine(RustPlayerState.empty), '');
      expect(
        RustStatsHud.bufferLine(const RustPlayerState(bufferedAheadSecs: 12)),
        'buf 12.0s',
      );
      expect(
        RustStatsHud.bufferLine(const RustPlayerState(buffering: true)),
        'Buffering · buf 0.0s',
      );
    });

    test('renderPathLabel names the import paths', () {
      expect(
        RustStatsHud.renderPathLabel('dmabuf_two_plane'),
        'DMA-BUF two plane',
      );
      expect(
        RustStatsHud.renderPathLabel('dmabuf_ahb_yuv'),
        'Zero-copy (AHardwareBuffer, YUV)',
      );
      expect(
        RustStatsHud.renderPathLabel('dmabuf_ahb_driver'),
        'Zero-copy (AHardwareBuffer, driver YUV)',
      );
      expect(RustRenderDiag.parsePath('dmabuf_ahb_yuv'), 'dmabuf_ahb_yuv');
      expect(RustRenderDiag.parsePath('dmabuf_ahb_driver'), 'dmabuf_ahb_driver');
      expect(RustStatsHud.renderPathLabel('cpu_upload'), 'CPU upload');
      // Android's direct-to-display output: nothing is drawn, MediaCodec renders.
      expect(
        RustRenderDiag.parsePath('mediacodec_surface'),
        'mediacodec_surface',
      );
      expect(
        RustStatsHud.renderPathLabel('mediacodec_surface'),
        'Direct to display (MediaCodec surface)',
      );
    });
  });

  group('RustPlayerProbe.fromJson', () {
    test('reads the cross-platform fields', () {
      final p = RustPlayerProbe.fromJson({
        'supported': true,
        'platform': 'windows',
        'hw_backend': 'mediafoundation',
        'hw_codecs': ['h264', 'hevc', 'av1'],
        'swdec_codecs': ['vp9'],
        'zero_copy': true,
      });
      expect(p.supported, isTrue);
      expect(p.reason, isNull);
      expect(p.platform, 'windows');
      expect(p.hwBackend, 'mediafoundation');
      expect(p.hwCodecs, ['h264', 'hevc', 'av1']);
      expect(p.swdecCodecs, ['vp9']);
      expect(p.zeroCopy, isTrue);
      expect(p.vaapiDevice, isNull);
    });

    test('each OS backend round-trips', () {
      for (final (os, backend) in const [
        ('linux', 'vaapi'),
        ('macos', 'videotoolbox'),
        ('windows', 'mediafoundation'),
        ('android', 'mediacodec'),
      ]) {
        final p = RustPlayerProbe.fromJson({
          'supported': true,
          'platform': os,
          'hw_backend': backend,
          'hw_codecs': const [],
          'swdec_codecs': const ['h264'],
          'zero_copy': false,
        });
        expect(p.platform, os);
        expect(p.hwBackend, backend);
        expect(p.swdecCodecs, ['h264']);
        expect(p.zeroCopy, isFalse);
      }
    });

    test('an older Linux bridge maps its vaapi_* answer', () {
      final p = RustPlayerProbe.fromJson({
        'supported': true,
        'sw_codecs': ['h264', 'vp9'],
        'vaapi_device': '/dev/dri/renderD128',
        'vaapi_vendor': 'Mesa Gallium driver',
        'vaapi_error': null,
        'profiles': ['H264High', 'HEVCMain10'],
        'egl_renderer': 'AMD',
        'egl_error': null,
        'zero_copy_ready': true,
      });
      expect(p.supported, isTrue);
      expect(p.platform, 'linux');
      expect(p.hwBackend, 'vaapi');
      expect(p.hwCodecs, ['H264High', 'HEVCMain10']);
      expect(p.swdecCodecs, ['h264', 'vp9']);
      expect(p.zeroCopy, isTrue);
      expect(p.vaapiDevice, '/dev/dri/renderD128');
      expect(p.vaapiVendor, 'Mesa Gallium driver');
    });

    test('Linux without VA-API: software only, the VA-API error as reason', () {
      final p = RustPlayerProbe.fromJson({
        'supported': false,
        'sw_codecs': <String>[],
        'vaapi_device': null,
        'vaapi_error': 'vaInitialize failed at https://x.invalid/?t=SECRET',
        'profiles': <String>[],
        'zero_copy_ready': false,
      });
      expect(p.supported, isFalse);
      expect(p.platform, 'linux');
      expect(p.hwBackend, isEmpty);
      expect(p.reason, contains('vaInitialize failed'));
      expect(p.reason, isNot(contains('SECRET')));
    });

    test('the new fields win over the legacy ones', () {
      final p = RustPlayerProbe.fromJson({
        'supported': true,
        'platform': 'linux',
        'hw_backend': 'vaapi',
        'vaapi_device': '/dev/dri/renderD129',
        'hw_codecs': ['av1'],
        'profiles': ['H264High'],
        'swdec_codecs': ['hevc'],
        'sw_codecs': ['h264'],
        'zero_copy': false,
        'zero_copy_ready': true,
      });
      expect(p.hwCodecs, ['av1']);
      expect(p.swdecCodecs, ['hevc']);
      expect(p.zeroCopy, isFalse);
      expect(p.vaapiDevice, '/dev/dri/renderD129');
    });

    test('the non-Linux stub answer is unsupported with a reason', () {
      final p = RustPlayerProbe.fromJson({'supported': false});
      expect(p.supported, isFalse);
      expect(p.reason, 'no video decoder');
      expect(p.platform, isEmpty);
      expect(p.hwCodecs, isEmpty);
      expect(p.swdecCodecs, isEmpty);
    });

    test('hw_error and reason name an unsupported machine', () {
      expect(
        RustPlayerProbe.fromJson({
          'supported': false,
          'platform': 'android',
          'hw_error': 'no MediaCodec decoder',
        }).reason,
        'no MediaCodec decoder',
      );
      expect(
        RustPlayerProbe.fromJson({
          'supported': false,
          'reason': 'D3D11 device unavailable',
        }).reason,
        'D3D11 device unavailable',
      );
    });

    test('ignores junk in the lists and wrong types', () {
      final p = RustPlayerProbe.fromJson({
        'supported': 'yes',
        'platform': 3,
        'hw_backend': '',
        'hw_codecs': ['h264', null, '', 7],
        'swdec_codecs': 'vp9',
        'zero_copy': 'true',
      });
      expect(p.supported, isFalse);
      expect(p.platform, isEmpty);
      expect(p.hwBackend, isEmpty);
      expect(p.hwCodecs, ['h264', '7']);
      expect(p.swdecCodecs, isEmpty);
      expect(p.zeroCopy, isFalse);
    });

    test('equality covers every field', () {
      Map<String, dynamic> json() => {
        'supported': true,
        'platform': 'macos',
        'hw_backend': 'videotoolbox',
        'hw_codecs': ['hevc'],
        'swdec_codecs': ['vp9'],
        'zero_copy': true,
      };
      expect(
        RustPlayerProbe.fromJson(json()),
        RustPlayerProbe.fromJson(json()),
      );
      expect(
        RustPlayerProbe.fromJson(json()).hashCode,
        RustPlayerProbe.fromJson(json()).hashCode,
      );
      expect(
        RustPlayerProbe.fromJson(json()),
        isNot(
          RustPlayerProbe.fromJson({
            ...json(),
            'hw_codecs': ['av1'],
          }),
        ),
      );
    });

    test('probeOnce hands over the parsed probe', () async {
      RustPlayerController.resetProbeCache();
      addTearDown(RustPlayerController.resetProbeCache);
      final backend = FakeBackend()
        ..probeResponse = {
          'supported': true,
          'platform': 'android',
          'hw_backend': 'mediacodec',
          'hw_codecs': ['hevc', 'av1'],
          'swdec_codecs': <String>[],
          'zero_copy': true,
        };
      final c = RustPlayerController(backend: backend);
      final p = await c.probeOnce();
      expect(p.supported, isTrue);
      expect(p.platform, 'android');
      expect(p.hwBackend, 'mediacodec');
      expect(p.hwCodecs, ['hevc', 'av1']);
      expect(p.zeroCopy, isTrue);
      c.dispose();
    });
  });

  group('RustEnginePolicy', () {
    test('Linux is Rust-only, the others try Rust first', () {
      expect(RustEnginePolicy.forOs('linux'), RustEnginePolicy.rustOnly);
      expect(RustEnginePolicy.forOs('windows'), RustEnginePolicy.rustFirst);
      expect(RustEnginePolicy.forOs('macos'), RustEnginePolicy.rustFirst);
      expect(RustEnginePolicy.forOs('android'), RustEnginePolicy.rustFirst);
      expect(RustEnginePolicy.forOs('ios'), RustEnginePolicy.mpvOnly);
      expect(RustEnginePolicy.forOs('fuchsia'), RustEnginePolicy.mpvOnly);
    });

    test('what each policy does', () {
      expect(RustEnginePolicy.rustOnly.triesRust, isTrue);
      expect(RustEnginePolicy.rustOnly.fallsBackToMpv, isFalse);
      expect(RustEnginePolicy.rustFirst.triesRust, isTrue);
      expect(RustEnginePolicy.rustFirst.fallsBackToMpv, isTrue);
      expect(RustEnginePolicy.mpvOnly.triesRust, isFalse);
      expect(RustEnginePolicy.mpvOnly.fallsBackToMpv, isFalse);
    });

    test('current follows the host OS', () {
      expect(
        RustEnginePolicy.current,
        RustEnginePolicy.forOs(Platform.operatingSystem),
      );
    });

    test('the default routing is Linux\'s (passthrough keeps Rust)', () {
      final linux = rustCanPlayWithSettings(
        hwdecMode: 'auto',
        audioPassthrough: true,
        policy: RustEnginePolicy.rustOnly,
      );
      expect(
        rustCanPlayWithSettings(hwdecMode: 'auto', audioPassthrough: true),
        linux,
      );
      expect(linux.tryRust, isTrue);
      expect(linux.skipReason, isNull);
    });

    test('Rust-first: audio passthrough goes straight to libmpv', () {
      for (final mode in const ['auto', 'copy', 'no']) {
        final r = rustCanPlayWithSettings(
          hwdecMode: mode,
          audioPassthrough: true,
          policy: RustEnginePolicy.rustFirst,
        );
        expect(r.tryRust, isFalse, reason: mode);
        expect(r.skipReason, 'audio passthrough', reason: mode);
      }
    });

    test('Rust-first without passthrough routes like Linux', () {
      for (final mode in const ['auto', 'copy', 'no', 'vaapi']) {
        final r = rustCanPlayWithSettings(
          hwdecMode: mode,
          audioPassthrough: false,
          policy: RustEnginePolicy.rustFirst,
        );
        final linux = rustCanPlayWithSettings(
          hwdecMode: mode,
          audioPassthrough: false,
        );
        expect(r, linux, reason: mode);
        expect(r.tryRust, isTrue, reason: mode);
      }
    });

    test('mpv-only never tries Rust', () {
      final r = rustCanPlayWithSettings(
        hwdecMode: 'auto',
        audioPassthrough: false,
        policy: RustEnginePolicy.mpvOnly,
      );
      expect(r.tryRust, isFalse);
      expect(r.skipReason, isNotNull);
    });

    test('only Rust-first falls back to libmpv, and only once per screen', () {
      expect(
        rustShouldFallBackToMpv(policy: RustEnginePolicy.rustOnly),
        isFalse,
      );
      expect(
        rustShouldFallBackToMpv(policy: RustEnginePolicy.rustFirst),
        isTrue,
      );
      expect(
        rustShouldFallBackToMpv(
          policy: RustEnginePolicy.rustFirst,
          alreadyOnMpv: true,
        ),
        isFalse,
      );
      expect(
        rustShouldFallBackToMpv(policy: RustEnginePolicy.mpvOnly),
        isFalse,
      );
    });

    test(
      'an unsupported probe on Rust-first falls back; on Linux it fails',
      () async {
        RustPlayerController.resetProbeCache();
        addTearDown(RustPlayerController.resetProbeCache);
        final backend = FakeBackend()
          ..probeResponse = {
            'supported': false,
            'platform': 'windows',
            'reason': 'no D3D11 video decoder',
          };
        final c = RustPlayerController(backend: backend);
        final probe = await c.probeOnce();
        expect(probe.supported, isFalse);
        expect(
          !probe.supported &&
              rustShouldFallBackToMpv(policy: RustEnginePolicy.rustFirst),
          isTrue,
        );
        expect(
          !probe.supported &&
              rustShouldFallBackToMpv(policy: RustEnginePolicy.rustOnly),
          isFalse,
        );
        c.dispose();
      },
    );

    test(
      'a fallback answer from rust_player_open leaves nothing attached',
      () async {
        final backend = FakeBackend(
          attachResult: const NativeAttach(
            ok: true,
            path: 'android-surface-rust',
          ),
          openResponse: {
            'opened': false,
            'fallback': true,
            'reason': 'no MediaCodec decoder for dvhe.08',
          },
        );
        final controller = RustPlayerController(backend: backend);
        final r = await controller.open(url: 'https://example.invalid/v');
        expect(r.active, isFalse);
        expect(r.fallbackReason, contains('no MediaCodec decoder'));
        // The surface is released before libmpv takes the same source.
        expect(backend.calls, ['hooks', 'attach', 'open', 'detach']);
        expect(controller.active, isFalse);
        controller.dispose();
      },
    );
  });

  group('presenter handle', () {
    test('which symbol each runner takes', () {
      expect(
        VeyloBridge.rustPresenterSymbol('linux'),
        'veylo_rust_player_render_hooks',
      );
      expect(
        VeyloBridge.rustPresenterSymbol('macos'),
        'veylo_rust_player_render_hooks',
      );
      expect(
        VeyloBridge.rustPresenterSymbol('windows'),
        'veylo_rust_player_win_presenter',
      );
      expect(VeyloBridge.rustPresenterSymbol('android'), isNull);
      expect(VeyloBridge.rustPresenterSymbol('ios'), isNull);
    });

    test('only Android attaches over JNI', () {
      expect(VeyloBridge.rustPresenterViaJni('android'), isTrue);
      for (final os in const ['linux', 'macos', 'windows', 'ios']) {
        expect(VeyloBridge.rustPresenterViaJni(os), isFalse, reason: os);
      }
    });

    test('Android: a 0 handle still attaches and opens', () async {
      final backend = FakeBackend(
        hooks: 0,
        attachResult: const NativeAttach(
          ok: true,
          path: 'android-surface-rust',
        ),
      );
      final controller = RustPlayerController(backend: backend);
      final r = await controller.open(url: 'https://example.invalid/v');
      expect(r.active, isTrue);
      expect(backend.attachedHooks, 0);
      expect(backend.calls.take(3), ['hooks', 'attach', 'open']);
      await controller.close();
      controller.dispose();
    });

    test('Windows: the presenter address goes to the runner', () async {
      final backend = FakeBackend(
        hooks: 0x7ff612340000,
        attachResult: const NativeAttach(ok: true, path: 'windows-window-rust'),
      );
      final controller = RustPlayerController(backend: backend);
      final r = await controller.open(url: 'https://example.invalid/v');
      expect(r.active, isTrue);
      expect(backend.attachedHooks, 0x7ff612340000);
      await controller.close();
      controller.dispose();
    });
  });

  group('NativeAttach texture paths', () {
    test('Linux GL and Windows D3D textures are Flutter textures', () {
      expect(NativeAttach.rustTexturePath, 'flutter-gl-texture-rust');
      expect(NativeAttach.rustWindowsTexturePath, 'windows-gpu-texture-rust');
      for (final path in NativeAttach.rustTexturePaths) {
        expect(NativeAttach.isRustTexturePath(path), isTrue, reason: path);
        expect(
          NativeAttach(ok: true, path: path, textureId: 7).isTexture,
          isTrue,
          reason: path,
        );
        // A failed attach is never shown.
        expect(
          NativeAttach(path: path, textureId: 7).isTexture,
          isFalse,
          reason: path,
        );
      }
    });

    test('the native paths are no textures', () {
      for (final path in NativeAttach.rustNativePaths) {
        expect(NativeAttach.isRustTexturePath(path), isFalse, reason: path);
        expect(NativeAttach(ok: true, path: path).isTexture, isFalse);
      }
      expect(
        NativeAttach.rustNativePaths,
        containsAll(const [
          'wayland-subsurface-rust',
          'macos-layer-rust',
          'windows-window-rust',
          'android-surface-rust',
        ]),
      );
    });

    test('attachRust reads the Windows texture answer', () async {
      TestWidgetsFlutterBinding.ensureInitialized();
      const channel = MethodChannel('veylo/video');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      Object? sentHooks;
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'attachRust') {
          sentHooks = (call.arguments as Map)['hooks'];
          return {
            'ok': true,
            'path': 'windows-gpu-texture-rust',
            'textureId': 42,
          };
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      final a = await NativeVideo.attachRust(0x1234, hdrOutput: false);
      expect(sentHooks, 0x1234);
      expect(a.ok, isTrue);
      expect(a.path, NativeAttach.rustWindowsTexturePath);
      expect(a.isTexture, isTrue);
      expect(NativeVideo.textureId, 42);
      await NativeVideo.detach();
      expect(NativeVideo.textureId, isNull);
    });

    test('attachRust reads the Android surface answer', () async {
      TestWidgetsFlutterBinding.ensureInitialized();
      const channel = MethodChannel('veylo/video');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'attachRust') {
          return {'ok': true, 'path': 'android-surface-rust'};
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      final a = await NativeVideo.attachRust(0, hdrOutput: true);
      expect(a.ok, isTrue);
      expect(a.path, 'android-surface-rust');
      expect(a.isTexture, isFalse);
      expect(NativeVideo.textureId, isNull);
    });
  });

  group('settings copy', () {
    test('every native-player platform says how it plays', () {
      expect(nativePlayerAbout('linux'), contains('VA-API zero-copy'));
      expect(
        nativePlayerAbout('windows'),
        'Direct3D 11 native rendering with Media Foundation hardware decoding and automatic libmpv fallback.',
      );
      expect(
        nativePlayerAbout('macos'),
        'VideoToolbox hardware decoding with Core Animation EDR rendering and automatic libmpv fallback.',
      );
      expect(
        nativePlayerAbout('android'),
        'MediaCodec decoding with native OpenGL ES 3 / AAudio playback and automatic libmpv fallback.',
      );
      expect(nativePlayerAbout('ios'), isNull);
    });
  });

  group('session-scoped delta polling', () {
    RustPlayerController make(RevisionBackend b, {Duration? diagEvery}) =>
        RustPlayerController(
          backend: b,
          pollInterval: const Duration(hours: 1),
          diagInterval: diagEvery ?? RustPlayerController.diagEvery,
        );

    test('sends since, meta_rev and session; unchanged answers are skipped', () async {
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 7})
        ..script.addAll([
          _revAnswer(session: 7, rev: 1, metaRev: 1),
          {'unchanged': true, 'session': 7, 'rev': 1},
          {'unchanged': true, 'session': 7, 'rev': 1},
        ]);
      final c = make(b);
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      // The open's own first poll knows the session but no revision yet.
      expect(b.polls.first.since, isNull);
      expect(b.polls.first.metaRev, isNull);
      expect(b.polls.first.session, 7);
      expect(c.state.value.audioTracks, hasLength(1));

      var notified = 0;
      c.state.addListener(() => notified++);
      await c.refresh();
      await c.refresh();
      expect(b.polls[1], (diag: false, since: 1, metaRev: 1, session: 7));
      expect(b.polls[2], (diag: false, since: 1, metaRev: 1, session: 7));
      expect(notified, 0, reason: 'unchanged polls notify nobody');
      await c.close();
      c.dispose();
    });

    test('meta_unchanged keeps the track list instance', () async {
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 3})
        ..script.addAll([
          _revAnswer(session: 3, rev: 1, metaRev: 5),
          _revAnswer(
            session: 3,
            rev: 2,
            metaRev: 5,
            position: 2,
            withTracks: false,
            metaUnchanged: true,
          ),
        ]);
      final c = make(b);
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      final tracks = c.state.value.audioTracks;
      expect(tracks, hasLength(1));
      await c.refresh();
      expect(c.state.value.position, const Duration(seconds: 2));
      expect(identical(c.state.value.audioTracks, tracks), isTrue);
      await c.close();
      c.dispose();
    });

    test('a new session resets the revisions and never reuses old metadata', () async {
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 1})
        ..script.addAll([
          _revAnswer(session: 1, rev: 4, metaRev: 4),
          // The engine was reopened underneath: session 2 restarts its counters.
          _revAnswer(
            session: 2,
            rev: 1,
            metaRev: 4,
            position: 9,
            withTracks: false,
            metaUnchanged: true,
          ),
          _revAnswer(session: 2, rev: 2, metaRev: 4),
        ]);
      final c = make(b);
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      expect(c.state.value.audioTracks, hasLength(1));
      await c.refresh();
      expect(c.state.value.position, const Duration(seconds: 9));
      expect(
        c.state.value.audioTracks,
        isEmpty,
        reason: 'metadata of the previous session must not survive',
      );
      // The poll after the switch starts from the new session's own revision.
      await c.refresh();
      expect(b.polls[2].session, 2);
      expect(b.polls[2].since, 1);
      expect(b.polls[2].metaRev, isNull, reason: 'meta_rev was reset');
      expect(c.state.value.audioTracks, hasLength(1));
      await c.close();
      c.dispose();
    });

    test('an unchanged answer from another session is not trusted', () async {
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 1})
        ..script.addAll([
          _revAnswer(session: 1, rev: 3, metaRev: 3),
          {'unchanged': true, 'session': 2, 'rev': 3},
          _revAnswer(session: 2, rev: 3, metaRev: 3, position: 5),
        ]);
      final c = make(b);
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      await c.refresh();
      // Nothing was applied, and the next poll asks in full.
      expect(c.state.value.position, const Duration(seconds: 1));
      await c.refresh();
      expect(b.polls[2], (diag: false, since: null, metaRev: null, session: null));
      expect(c.state.value.position, const Duration(seconds: 5));
      await c.close();
      c.dispose();
    });

    test('a backend that ignores session still works (no session sent)', () async {
      final b = RevisionBackend()
        ..script.addAll([
          {
            'active': true,
            'rev': 1,
            'state': {'loaded': true, 'position_secs': 1.0},
          },
          {'unchanged': true, 'rev': 1},
        ]);
      final c = make(b);
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      await c.refresh();
      expect(b.polls[1].since, 1);
      expect(b.polls[1].session, isNull);
      await c.close();
      c.dispose();
    });

    test('a plain backend is polled with state() as before', () async {
      final b = FakeBackend();
      final c = RustPlayerController(
        backend: b,
        pollInterval: const Duration(hours: 1),
      );
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      await c.refresh();
      expect(b.calls.where((x) => x == 'state'), isNotEmpty);
      await c.close();
      c.dispose();
    });
  });

  group('diagnostics throttle', () {
    test('full diagnostics about once a second, deltas in between', () async {
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 1})
        ..script.add(_revAnswer(session: 1, rev: 1, metaRev: 1));
      final c = RustPlayerController(
        backend: b,
        pollInterval: const Duration(hours: 1),
        diagInterval: const Duration(milliseconds: 120),
      );
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      b.polls.clear();

      // Turning the HUD on asks at once.
      c.wantDiagnostics = true;
      await pumpEventQueue();
      expect(b.polls.map((p) => p.diag), [true]);
      expect(b.polls.first.since, isNull, reason: 'diagnostics come with a full answer');

      // Fast ticks inside the interval are lightweight delta polls.
      for (var i = 0; i < 4; i++) {
        await c.refresh();
      }
      expect(b.polls.skip(1).every((p) => !p.diag && p.since != null), isTrue);
      expect(b.polls.where((p) => p.diag), hasLength(1));

      // Past the interval the next tick asks again.
      await Future<void>.delayed(const Duration(milliseconds: 150));
      await c.refresh();
      expect(b.polls.where((p) => p.diag), hasLength(2));

      // Off and on again: instant first fetch.
      c.wantDiagnostics = false;
      c.wantDiagnostics = true;
      await pumpEventQueue();
      expect(b.polls.where((p) => p.diag), hasLength(3));
      await c.close();
      c.dispose();
    });

    test('default cadence is one full fetch per second', () async {
      final b = RevisionBackend(openResponse: {'opened': true})
        ..script.add(_revAnswer(session: 1, rev: 1, metaRev: 1));
      final c = RustPlayerController(
        backend: b,
        pollInterval: const Duration(hours: 1),
      );
      expect(RustPlayerController.diagEvery, const Duration(seconds: 1));
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      c.wantDiagnostics = true;
      await pumpEventQueue();
      for (var i = 0; i < 20; i++) {
        await c.refresh();
      }
      expect(b.polls.where((p) => p.diag), hasLength(1));
      await c.close();
      c.dispose();
    });
  });

  group('chapter span cursor', () {
    final chapters = <({double start, String title})>[
      for (var i = 0; i < 40; i++) (start: i * 120.0, title: 'C$i'),
    ];

    int naive(double secs) {
      for (var i = chapters.length - 1; i >= 0; i--) {
        if (secs >= chapters[i].start) return i;
      }
      return -1;
    }

    test('ticks inside a chapter never rescan', () {
      final cursor = ChapterSpanCursor();
      // 10 minutes of 200 ms ticks across 5 chapters.
      var ticks = 0;
      for (var t = 0.0; t < 600; t += 0.2) {
        expect(cursor.indexAt(chapters, t), naive(t));
        ticks++;
      }
      expect(ticks, greaterThan(2900));
      // One scan to learn the first chapter, one per chapter boundary crossed.
      expect(cursor.scans, 5);
    });

    test('matches a plain scan for seeks, scrubs and odd positions', () {
      final cursor = ChapterSpanCursor();
      var seed = 12345;
      double next() {
        seed = (seed * 1103515245 + 12345) & 0x7fffffff;
        return (seed % 6000) - 100.0;
      }

      for (var i = 0; i < 5000; i++) {
        final t = next();
        expect(cursor.indexAt(chapters, t), naive(t), reason: 't=$t');
      }
      expect(cursor.indexAt(chapters, double.nan), -1);
      expect(cursor.indexAt(chapters, double.infinity), chapters.length - 1);
    });

    test('a new list (or none) is never answered from the old span', () {
      final cursor = ChapterSpanCursor();
      expect(cursor.indexAt(chapters, 130), 1);
      const other = <({double start, String title})>[
        (start: 0, title: 'a'),
        (start: 500, title: 'b'),
      ];
      expect(cursor.indexAt(other, 130), 0);
      expect(cursor.indexAt(const [], 130), -1);
      expect(cursor.indexAt(other, 130), 0);
      cursor.reset();
      final before = cursor.scans;
      cursor.indexAt(other, 130);
      expect(cursor.scans, before + 1);
    });

    test('unsorted starts still agree with the plain scan', () {
      const odd = <({double start, String title})>[
        (start: 100, title: 'a'),
        (start: 0, title: 'b'),
        (start: 50, title: 'c'),
      ];
      final cursor = ChapterSpanCursor();
      for (var t = -10.0; t < 200; t += 5) {
        var want = -1;
        for (var i = odd.length - 1; i >= 0; i--) {
          if (t >= odd[i].start) {
            want = i;
            break;
          }
        }
        expect(cursor.indexAt(odd, t), want, reason: 't=$t');
      }
    });
  });

  group('state polling cost', () {
    test('delta polls and metadata reuse are cheaper than full parses', () async {
      final tracks = [
        for (var i = 0; i < 12; i++)
          {'id': i + 1, 'codec': 'aac', 'lang': 'eng', 'title': 'Track $i'},
      ];
      final full = {
        'active': true,
        'session': 1,
        'rev': 1,
        'meta_rev': 1,
        'state': {
          'loaded': true,
          'position_secs': 10.0,
          'audio_tracks': tracks,
          'subtitle_tracks': tracks,
          'chapters': [
            for (var i = 0; i < 40; i++)
              {'start_secs': i * 60.0, 'title': 'Chapter $i'},
          ],
        },
      };
      final light = {
        'active': true,
        'session': 1,
        'rev': 2,
        'meta_rev': 1,
        'meta_unchanged': true,
        'state': {'loaded': true, 'position_secs': 11.0},
      };
      final first = RustPlayerState.fromResponse(full)!;
      const n = 3000;
      final sw = Stopwatch()..start();
      for (var i = 0; i < n; i++) {
        RustPlayerState.fromResponse(full, previous: first);
      }
      final fullUs = sw.elapsedMicroseconds;
      sw
        ..reset()
        ..start();
      RustPlayerState? last;
      for (var i = 0; i < n; i++) {
        last = RustPlayerState.fromResponse(
          light,
          previous: first,
          reuseMeta: true,
        );
      }
      final lightUs = sw.elapsedMicroseconds;
      // ignore: avoid_print
      print(
        'fromResponse x$n: full ${fullUs / n} us, '
        'metadata reused ${lightUs / n} us',
      );
      expect(identical(last!.audioTracks, first.audioTracks), isTrue);
      expect(identical(last.chapters, first.chapters), isTrue);
      expect(lightUs, lessThan(fullUs));

      // And 100 unchanged polls cost no state notification at all.
      final b = RevisionBackend(openResponse: {'opened': true, 'session': 1})
        ..script.addAll([
          full,
          {'unchanged': true, 'session': 1, 'rev': 1},
        ]);
      final c = RustPlayerController(
        backend: b,
        pollInterval: const Duration(hours: 1),
      );
      await c.open(url: 'https://example.invalid/v');
      await pumpEventQueue();
      var notified = 0;
      c.state.addListener(() => notified++);
      for (var i = 0; i < 100; i++) {
        await c.refresh();
      }
      expect(notified, 0);
      expect(b.polls.length, greaterThanOrEqualTo(100));
      await c.close();
      c.dispose();
    });
  });
}
